//! FAST-PHOTO tiles (effort level 0): YCoCg-R, clamped-gradient predictor (as PHOTO), and one static
//! prefix code per channel over hybrid tokens. No contexts, no rANS: encoding is a residual pass plus
//! branchless bit emission; decoding is one table lookup per token.

use crate::bits::BitReader;
use crate::photo::{from_ycocg, HY_BASE, HY_BITS};
use crate::Pix;

/// Token alphabet: zigzag residuals are < 1024, so tokens are < 16 + 2*(9-4) + 2 = 28.
pub const FP_ALPHA: usize = 32;
/// Longest prefix code (also the decoder's table index width).
pub const FP_MAXLEN: u32 = 12;

/// (token, extra bit count) for every zigzag value u < 1024.
const TOK: [(u8, u8); 1024] = {
    let mut t = [(0u8, 0u8); 1024];
    let mut v = 0;
    while v < 1024 {
        t[v] = if v < 16 {
            (v as u8, 0)
        } else {
            let n = 31 - (v as u32).leading_zeros();
            let m = (v as u32 >> (n - 1)) & 1;
            ((16 + (n - 4) * 2 + m) as u8, (n - 1) as u8)
        };
        v += 1;
    }
    t
};

/// One pixel as YCoCg-R lanes (4th lane unused) so the predictor can run as one vector op.
type L = [i16; 4];

/// Clamped gradient: N + W - NW, clamped to [min(N, W), max(N, W)].
#[inline(always)]
fn grad(n: L, w: L, nw: L) -> L {
    let mut p = [0i16; 4];
    for i in 0..4 {
        let g = n[i].wrapping_add(w[i]).wrapping_sub(nw[i]);
        p[i] = g.max(n[i].min(w[i])).min(n[i].max(w[i]));
    }
    p
}

#[inline(always)]
fn zig(d: i16) -> usize {
    ((d << 1) ^ (d >> 15)) as u16 as usize & 1023
}

/// Rows of a tile as YCoCg lanes.
fn load_row(px: &Pix, row: usize, cur: &mut [L]) {
    #[inline(always)]
    fn ycc(r: i16, g: i16, b: i16) -> L {
        let co = r - b;
        let t = b + (co >> 1);
        let cg = g - t;
        [t + (cg >> 1), co, cg, 0]
    }
    let pw = px.pw;
    let src = &px.rgb[pw * row..pw * (row + cur.len())];
    match pw {
        3 => {
            for (c, p) in cur.iter_mut().zip(src.chunks_exact(3)) {
                *c = ycc(p[0] as i16, p[1] as i16, p[2] as i16);
            }
        }
        4 => {
            for (c, p) in cur.iter_mut().zip(src.chunks_exact(4)) {
                *c = ycc(p[0] as i16, p[1] as i16, p[2] as i16);
            }
        }
        _ => {
            // gray: Y = g, Co = Cg = 0
            for (c, p) in cur.iter_mut().zip(src.chunks_exact(pw)) {
                *c = [p[0] as i16, 0, 0, 0];
            }
        }
    }
}

/// Token histogram of a tile from every 4th row (the code only needs the distribution).
pub fn sample_hist(px: &Pix, w: usize, x0: usize, y0: usize, tw: usize, th: usize, nch: usize, hist: &mut [[u32; FP_ALPHA]; 3]) {
    let mut pa = vec![[0i16; 4]; tw];
    let mut pc = vec![[0i16; 4]; tw];
    // 2 copies per channel (even / odd x) halve the store-to-load chains on repeated bins
    let mut h2 = [[[0u32; FP_ALPHA]; 3]; 2];
    for y in (1..th).step_by(4) {
        load_row(px, (y0 + y - 1) * w + x0, &mut pa);
        load_row(px, (y0 + y) * w + x0, &mut pc);
        for x in 1..tw {
            let p = grad(pa[x], pc[x - 1], pa[x - 1]);
            let hh = &mut h2[x & 1];
            for ch in 0..nch {
                hh[ch][TOK[zig(pc[x][ch].wrapping_sub(p[ch]))].0 as usize] += 1;
            }
        }
    }
    for hh in &h2 {
        for ch in 0..3 {
            for t in 0..FP_ALPHA {
                hist[ch][t] += hh[ch][t];
            }
        }
    }
}

/// LSB-first bit writer into a preallocated buffer (same layout as BitWriter).
struct W {
    out: Vec<u8>,
    pos: usize,
    acc: u64,
    n: u32,
}
impl W {
    fn new(cap: usize) -> W {
        W { out: vec![0u8; cap], pos: 0, acc: 0, n: 0 }
    }
    #[inline(always)]
    fn put(&mut self, bits: u64, len: u32) {
        self.acc |= bits << self.n;
        self.n += len;
        let p = self.pos;
        self.out[p..p + 8].copy_from_slice(&self.acc.to_le_bytes());
        let k = self.n >> 3;
        self.pos = p + k as usize;
        self.acc = if k == 8 { 0 } else { self.acc >> (8 * k) };
        self.n &= 7;
    }
    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.out[self.pos] = self.acc as u8;
            self.pos += 1;
        }
        self.out.truncate(self.pos);
        self.out.shrink_to_fit();
        self.out
    }
}

#[inline(always)]
fn put_px<const NCH: usize>(ws: &mut [W; 3], c: &EncCodes, cur: L, p: L) {
    for ch in 0..NCH {
        let e = c.e[ch][zig(cur[ch].wrapping_sub(p[ch]))];
        ws[ch].put((e & 0xFF_FFFF) as u64, e >> 24);
    }
}

/// Encode one tile as three bit streams, one per channel (Y, Co, Cg). Separate streams give the
/// decoder three independent dependency chains.
/// nch = 1 (gray: Co = Cg = 0, their streams stay empty) or 3.
pub fn encode_tile(px: &Pix, w: usize, x0: usize, y0: usize, tw: usize, th: usize, nch: usize, c: &EncCodes) -> [Vec<u8>; 3] {
    if nch == 1 { encode_tile_n::<1>(px, w, x0, y0, tw, th, c) } else { encode_tile_n::<3>(px, w, x0, y0, tw, th, c) }
}

fn encode_tile_n<const NCH: usize>(px: &Pix, w: usize, x0: usize, y0: usize, tw: usize, th: usize, c: &EncCodes) -> [Vec<u8>; 3] {
    // worst case per symbol: 12 code bits + 9 extra bits
    let cap = tw * th * 21 / 8 + 16;
    let c2 = if NCH == 3 { cap } else { 8 };
    let mut ws = [W::new(cap), W::new(c2), W::new(c2)];
    let mut pa = vec![[0i16; 4]; tw];
    let mut pc = vec![[0i16; 4]; tw];
    for y in 0..th {
        load_row(px, (y0 + y) * w + x0, &mut pc);
        if y == 0 {
            put_px::<NCH>(&mut ws, c, pc[0], [0; 4]);
            for x in 1..tw {
                put_px::<NCH>(&mut ws, c, pc[x], pc[x - 1]);
            }
        } else {
            put_px::<NCH>(&mut ws, c, pc[0], pa[0]);
            for x in 1..tw {
                put_px::<NCH>(&mut ws, c, pc[x], grad(pa[x], pc[x - 1], pa[x - 1]));
            }
        }
        std::mem::swap(&mut pa, &mut pc);
    }
    let [a, b, d] = ws;
    [a.finish(), b.finish(), d.finish()]
}

/// Code lengths (<= FP_MAXLEN) for a histogram: Huffman, with counts halved until the limit holds.
pub fn code_lengths(h: &[u32; FP_ALPHA]) -> [u8; FP_ALPHA] {
    let mut f: Vec<u64> = h.iter().map(|&c| c as u64).collect();
    loop {
        let syms: Vec<usize> = (0..FP_ALPHA).filter(|&s| f[s] > 0).collect();
        let mut len = [0u8; FP_ALPHA];
        if syms.len() == 1 {
            len[syms[0]] = 1;
            return len;
        }
        if syms.is_empty() {
            return len;
        }
        // simple O(n^2) Huffman over <= 32 symbols: nodes = (weight, members)
        let mut nodes: Vec<(u64, Vec<usize>)> = syms.iter().map(|&s| (f[s], vec![s])).collect();
        while nodes.len() > 1 {
            nodes.sort_by(|a, b| b.0.cmp(&a.0));
            let (wa, ma) = nodes.pop().unwrap();
            let (wb, mb) = nodes.pop().unwrap();
            for &s in ma.iter().chain(&mb) {
                len[s] += 1;
            }
            nodes.push((wa + wb, ma.into_iter().chain(mb).collect()));
        }
        if len.iter().all(|&l| l as u32 <= FP_MAXLEN) {
            return len;
        }
        for x in f.iter_mut() {
            if *x > 0 {
                *x = (*x >> 1).max(1);
            }
        }
    }
}

/// Canonical codes, bit-reversed for the LSB-first bit stream.
fn canonical(len: &[u8; FP_ALPHA]) -> [u32; FP_ALPHA] {
    let mut code = [0u32; FP_ALPHA];
    let mut next = 0u32;
    for l in 1..=FP_MAXLEN as u8 {
        for s in 0..FP_ALPHA {
            if len[s] == l {
                code[s] = next.reverse_bits() >> (32 - l as u32);
                next += 1;
            }
        }
        next <<= 1;
    }
    code
}

/// Encoder table per channel: entry = (code | extra-bit placeholder) and total length per token.
/// Per channel, for every zigzag value: code and extra bits together (low 24 bits) | total length << 24.
pub struct EncCodes {
    e: [Vec<u32>; 3],
}
impl EncCodes {
    pub fn new(lens: &[[u8; FP_ALPHA]; 3]) -> EncCodes {
        let mk = |len: &[u8; FP_ALPHA]| {
            let code = canonical(len);
            (0..1024usize)
                .map(|v| {
                    let (tok, nb) = TOK[v];
                    let l = len[tok as usize] as u32;
                    let extra = v as u32 & ((1 << nb) - 1);
                    (code[tok as usize] | extra << l) | (l + nb as u32) << 24
                })
                .collect::<Vec<u32>>()
        };
        EncCodes { e: [mk(&lens[0]), mk(&lens[1]), mk(&lens[2])] }
    }
}

/// Write the three code-length tables (nibbles).
pub fn write_lengths(out: &mut Vec<u8>, lens: &[[u8; FP_ALPHA]; 3]) {
    for l in lens {
        for p in l.chunks_exact(2) {
            out.push(p[0] | p[1] << 4);
        }
    }
}

/// Decoder lookup tables, indexed by the next 12 bits:
/// entry = token base value | code length << 16 | extra bit count << 24 (code length 0 = invalid).
pub struct DecTables {
    t: [Vec<u32>; 3],
}
impl DecTables {
    pub fn read(bytes: &[u8]) -> Result<DecTables, String> {
        let mut t: [Vec<u32>; 3] = Default::default();
        for (ch, tc) in t.iter_mut().enumerate() {
            let mut len = [0u8; FP_ALPHA];
            for (i, &b) in bytes[ch * FP_ALPHA / 2..(ch + 1) * FP_ALPHA / 2].iter().enumerate() {
                len[2 * i] = b & 15;
                len[2 * i + 1] = b >> 4;
            }
            let mut kraft = 0u64;
            for &l in &len {
                if l as u32 > FP_MAXLEN {
                    return Err("bad prefix code".into());
                }
                if l > 0 {
                    kraft += 1 << (FP_MAXLEN - l as u32);
                }
            }
            if kraft > 1 << FP_MAXLEN {
                return Err("bad prefix code".into());
            }
            let code = canonical(&len);
            *tc = vec![0u32; 1 << FP_MAXLEN];
            for s in 0..FP_ALPHA.min(28) {
                let l = len[s] as u32;
                if l == 0 {
                    continue;
                }
                let e = HY_BASE[s] | l << 16 | HY_BITS[s] << 24;
                let mut k = code[s] as usize;
                while k < 1 << FP_MAXLEN {
                    tc[k] = e;
                    k += 1 << l;
                }
            }
        }
        Ok(DecTables { t })
    }
}

#[inline(always)]
fn sym(br: &mut BitReader, t: &[u32], bad: &mut bool) -> i16 {
    let b = br.peek(FP_MAXLEN + 9);
    let e = t[(b & ((1 << FP_MAXLEN) - 1)) as usize];
    let l = (e >> 16) & 255;
    let nb = e >> 24;
    *bad |= l == 0;
    let u = (e & 0xFFFF) | (b >> l) & ((1 << nb) - 1);
    br.skip(l + nb);
    ((u >> 1) as i16) ^ -((u & 1) as i16)
}

#[inline(always)]
fn add(p: L, d: [i16; 3]) -> L {
    [p[0].wrapping_add(d[0]), p[1].wrapping_add(d[1]), p[2].wrapping_add(d[2]), 0]
}

/// Decode one fast tile from its three channel streams; rows go to sink(y, packed RGB row).
/// Returns false on a corrupt stream.
/// nch as in encode_tile.
pub fn decode_tile(tw: usize, th: usize, nch: usize, br: &mut [BitReader; 3], tab: &DecTables, sink: impl FnMut(usize, &[u8])) -> bool {
    if nch == 1 { decode_tile_n::<1>(tw, th, br, tab, sink) } else { decode_tile_n::<3>(tw, th, br, tab, sink) }
}

fn decode_tile_n<const NCH: usize>(tw: usize, th: usize, br: &mut [BitReader; 3], tab: &DecTables, mut sink: impl FnMut(usize, &[u8])) -> bool {
    let mut pa = vec![[0i16; 4]; tw];
    let mut pc = vec![[0i16; 4]; tw];
    let mut row = vec![0u8; 3 * tw];
    let mut bad = false;
    let [b0, b1, b2] = br;
    let [t0, t1, t2] = &tab.t;
    macro_rules! d {
        () => {
            if NCH == 3 { [sym(b0, t0, &mut bad), sym(b1, t1, &mut bad), sym(b2, t2, &mut bad)] } else { [sym(b0, t0, &mut bad), 0, 0] }
        };
    }
    for y in 0..th {
        // W and NW stay in registers: re-reading pc[x - 1] right after storing it stalls the CPU
        if y == 0 {
            let mut wv = add([0; 4], d!());
            pc[0] = wv;
            for c in pc[1..].iter_mut() {
                wv = add(wv, d!());
                *c = wv;
            }
        } else {
            let mut wv = add(pa[0], d!());
            let mut nw = pa[0];
            pc[0] = wv;
            for (c, &n) in pc[1..].iter_mut().zip(&pa[1..]) {
                wv = add(grad(n, wv, nw), d!());
                *c = wv;
                nw = n;
            }
        }
        for (o, c) in row.chunks_exact_mut(3).zip(&pc) {
            let k = from_ycocg(c[0] as i32, c[1] as i32, c[2] as i32);
            o[0] = (k >> 16) as u8;
            o[1] = (k >> 8) as u8;
            o[2] = k as u8;
        }
        sink(y, &row);
        std::mem::swap(&mut pa, &mut pc);
    }
    !bad && !br.iter().any(|b| b.overrun)
}
