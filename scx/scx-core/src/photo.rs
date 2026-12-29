//! PHOTO mode: reversible YCoCg-R, clamped-gradient predictor, residuals coded with
//! context = (local activity x neighbour residual size), per channel. Each channel has its own
//! rANS state and raw-bit stream, so the three channel chains decode in parallel (ILP).
//! Tiles are coded with tile-local neighbours; tables are shared image-wide.

use crate::bits::{hybrid_encode, BitReader, BitWriter};
use crate::rans::{FlatTables, MultiDecoder};
use crate::Pix;

pub const PH_CTX: usize = 48;
pub const PH_TABLES: usize = 3 * PH_CTX;
pub const PH_ALPHA: usize = 64;
/// First symbol of the second channel (see the end of `encode_tile`); less than 2^12.
const CH: u16 = (PH_CTX * PH_ALPHA) as u16;

#[inline]
pub(crate) fn to_ycocg(k: u32) -> [i32; 3] {
    // encoder packing: r | g << 8 | b << 16
    let r = k as i32 & 255;
    let g = (k >> 8) as i32 & 255;
    let b = (k >> 16) as i32 & 255;
    let co = r - b;
    let t = b + (co >> 1);
    let cg = g - t;
    [t + (cg >> 1), co, cg]
}

/// Wraps, like all sums of residuals in `decode_tile`: in a damaged file they can have any value.
#[inline]
pub(crate) fn from_ycocg(y: i32, co: i32, cg: i32) -> u32 {
    let t = y.wrapping_sub(cg >> 1);
    let g = cg.wrapping_add(t);
    let b = t.wrapping_sub(co >> 1);
    let r = b.wrapping_add(co);
    (((r & 255) as u32) << 16) | (((g & 255) as u32) << 8) | (b & 255) as u32
}

#[inline]
fn q_act(a: i32) -> usize {
    // branchless: photo data makes these comparisons unpredictable
    (a != 0) as usize + (a >= 4) as usize + (a >= 16) as usize
}
#[inline]
fn q_err(e: i32) -> usize {
    (e != 0) as usize + (e >= 3) as usize + (e >= 10) as usize
}
#[inline]
fn q_y(e: i32) -> usize {
    (e != 0) as usize + (e >= 4) as usize
}

/// Hybrid-uint decode tables: value = BASE[token] | raw(BITS[token]).
pub(crate) const HY_BASE: [u32; 64] = {
    let mut t = [0u32; 64];
    let mut k = 0;
    while k < 64 {
        t[k] = if k < 16 { k as u32 } else {
            let n = (k as u32 - 16) / 2 + 4;
            if n < 32 { (1 << n) | (((k as u32 - 16) & 1) << (n - 1)) } else { 0 }
        };
        k += 1;
    }
    t
};
pub(crate) const HY_BITS: [u32; 64] = {
    let mut t = [0u32; 64];
    let mut k = 0;
    while k < 64 {
        t[k] = if k < 16 { 0 } else { let n = (k as u32 - 16) / 2 + 3; if n < 32 { n } else { 0 } };
        k += 1;
    }
    t
};


pub struct TileRect {
    pub x0: usize,
    pub y0: usize,
    pub tw: usize,
    pub th: usize,
}




/// Encode one photo tile, channels interleaved per pixel (Y, Co, Cg; nch = 1 codes Y only, for gray
/// images where Co = Cg = 0). Mirrors decode_tile row by row.
pub fn encode_tile(px: &Pix, w: usize, r: &TileRect, nch: usize, syms: &mut Vec<u16>, raw: &mut [BitWriter; 3]) {
    let tw = r.tw;
    let mut pa = vec![[0i32; 3]; tw];
    let mut pc = vec![[0i32; 3]; tw];
    let mut ra = vec![[0i32; 3]; tw];
    let mut rc = vec![[0i32; 3]; tw];
    let mut base = vec![[0usize; 3]; tw];
    let mut en = vec![[0i32; 3]; tw];
    syms.reserve(nch * tw * r.th);
    for y in 0..r.th {
        let row = (r.y0 + y) * w + r.x0;
        for x in 0..tw {
            pc[x] = to_ycocg(px.c(row + x));
        }
        // residuals (clamped gradient, tile-local edges)
        for ch in 0..nch {
            if y > 0 {
                rc[0][ch] = pc[0][ch] - pa[0][ch];
                for x in 1..tw {
                    let (n, wv, nw) = (pa[x][ch], pc[x - 1][ch], pa[x - 1][ch]);
                    rc[x][ch] = pc[x][ch] - (n + wv - nw).clamp(n.min(wv), n.max(wv));
                }
            } else {
                rc[0][ch] = pc[0][ch];
                for x in 1..tw {
                    rc[x][ch] = pc[x][ch] - pc[x - 1][ch];
                }
            }
        }
        let mut e0 = [0i32; 3];
        let wmul = if y == 0 { 2 } else { 1 };
        if y > 0 {
            for x in 0..tw {
                let ie = if x + 1 < tw { x + 1 } else { x };
                let iw = if x > 0 { x - 1 } else { x };
                for ch in 0..nch {
                    let nn = pa[x][ch];
                    let act = (nn - pa[iw][ch]).abs() + (pa[ie][ch] - nn).abs();
                    base[x][ch] = q_act(act) * 4;
                    en[x][ch] = ra[x][ch].abs();
                }
            }
            let ie = if tw > 1 { 1 } else { 0 };
            for ch in 0..nch {
                e0[ch] = ra[ie][ch].abs();
            }
        }
        for x in 0..tw {
            for ch in 0..nch {
                let ew = if x > 0 { rc[x - 1][ch].abs() * wmul } else { e0[ch] };
                let mut c = base[x][ch] + q_err(en[x][ch] + ew);
                if ch > 0 {
                    c = c * 3 + q_y(rc[x][0].abs());
                }
                let d = rc[x][ch];
                let u = ((d << 1) ^ (d >> 31)) as u32; // zigzag
                let (tok, nb, ex) = hybrid_encode(u);
                syms.push(((ch * PH_CTX + c) * PH_ALPHA + tok as usize) as u16); // table * alpha + symbol
                raw[ch].put(ex, nb);
            }
        }
        std::mem::swap(&mut pa, &mut pc);
        std::mem::swap(&mut ra, &mut rc);
    }
}

/// The symbols of `encode_tile` in 12 bits each, for the time they wait to be coded: the channel, which takes the
/// other bits, is the symbol's index modulo nch.
pub fn pack(syms: &mut [u16], nch: usize) -> Vec<u8> {
    if nch == 3 {
        for px in syms.chunks_exact_mut(3) {
            px[1] -= CH;
            px[2] -= 2 * CH;
        }
    }
    let mut out = vec![0u8; syms.len().div_ceil(2) * 3];
    let pairs = syms.chunks_exact(2);
    if let ([a], Some(o)) = (pairs.remainder(), out.last_chunk_mut::<3>()) {
        o[..2].copy_from_slice(&a.to_le_bytes());
    }
    for (o, p) in out.chunks_exact_mut(3).zip(pairs) {
        (o[0], o[1], o[2]) = (p[0] as u8, (p[0] >> 8) as u8 | (p[1] << 4) as u8, (p[1] >> 4) as u8);
    }
    out
}

/// The `n` symbols that `pack` got.
pub fn unpack(packed: &[u8], n: usize, nch: usize) -> Vec<u16> {
    let mut out = vec![0u16; packed.len() / 3 * 2];
    for (o, p) in out.chunks_exact_mut(2).zip(packed.chunks_exact(3)) {
        let (a, b, c) = (p[0] as u16, p[1] as u16, p[2] as u16);
        (o[0], o[1]) = (a | (b & 15) << 8, b >> 4 | c << 4);
    }
    out.truncate(n);
    if nch == 3 {
        for px in out.chunks_exact_mut(3) {
            px[1] += CH;
            px[2] += 2 * CH;
        }
    }
    out
}

/// Decode one photo tile straight into packed RGB. Per row: (A) tokens and residuals, whose contexts
/// need only the row above and residuals; (B) reconstruction with the clamped-gradient predictor.
/// Only two rows of state are kept.
/// Rows go to `sink(y, row)` (y counted from the tile's top, row = tw packed RGB pixels).
/// nch as in encode_tile. rANS state = symbol index mod 3, which is the channel when nch = 3.
pub fn decode_tile(tw: usize, th: usize, nch: usize, dec: &mut MultiDecoder<3>, tables: &FlatTables, raw: &mut [BitReader; 3], mut sink: impl FnMut(usize, &[u8])) {
    let r = TileRect { x0: 0, y0: 0, tw, th };
    let mut rowbuf = vec![0u8; 3 * tw];
    let mut pa = vec![[0i32; 3]; tw]; // pixels, row above
    let mut pc = vec![[0i32; 3]; tw]; // pixels, current row
    let mut ra = vec![[0i32; 3]; tw]; // residuals, row above
    let mut rc = vec![[0i32; 3]; tw];
    let mut base = vec![[0usize; 3]; tw];
    let mut en = vec![[0i32; 3]; tw];
    let mut j = 0usize; // rANS state for nch = 1: symbol index mod 3, across the whole tile
    for y in 0..r.th {
        let mut e0 = [0i32; 3];
        let wmul = if y == 0 { 2 } else { 1 };
        if y > 0 {
            for x in 0..tw {
                let ie = if x + 1 < tw { x + 1 } else { x };
                let iw = if x > 0 { x - 1 } else { x };
                for ch in 0..nch {
                    let nn = pa[x][ch];
                    let act = nn.wrapping_sub(pa[iw][ch]).wrapping_abs().wrapping_add(pa[ie][ch].wrapping_sub(nn).wrapping_abs());
                    base[x][ch] = q_act(act) * 4;
                    en[x][ch] = ra[x][ch].wrapping_abs();
                }
            }
            let ie = if tw > 1 { 1 } else { 0 };
            for ch in 0..nch {
                e0[ch] = ra[ie][ch].wrapping_abs();
            }
        }
        // (A) tokens
        for x in 0..tw {
            for ch in 0..nch {
                let ew = if x > 0 { rc[x - 1][ch].wrapping_abs().wrapping_mul(wmul) } else { e0[ch] };
                let mut c = base[x][ch] + q_err(en[x][ch].wrapping_add(ew));
                if ch > 0 {
                    c = c * 3 + q_y(rc[x][0].wrapping_abs());
                }
                let st = if nch == 3 { ch } else { j };
                j = if j == 2 { 0 } else { j + 1 };
                let tok = dec.get_flat(st, tables, ch * PH_CTX + c) as usize & 63;
                let u = HY_BASE[tok] | raw[ch].get(HY_BITS[tok]);
                rc[x][ch] = ((u >> 1) as i32) ^ -((u & 1) as i32); // zigzag, branchless
            }
        }
        // (B) reconstruction
        for x in 0..tw {
            for ch in 0..nch {
                let pred = if y > 0 && x > 0 {
                    let (n, wv, nw) = (pa[x][ch], pc[x - 1][ch], pa[x - 1][ch]);
                    n.wrapping_add(wv).wrapping_sub(nw).clamp(n.min(wv), n.max(wv))
                } else if y > 0 {
                    pa[x][ch]
                } else if x > 0 {
                    pc[x - 1][ch]
                } else {
                    0
                };
                pc[x][ch] = pred.wrapping_add(rc[x][ch]);
            }
            let k = from_ycocg(pc[x][0], pc[x][1], pc[x][2]);
            rowbuf[3 * x] = (k >> 16) as u8;
            rowbuf[3 * x + 1] = (k >> 8) as u8;
            rowbuf[3 * x + 2] = k as u8;
        }
        sink(y, &rowbuf);
        std::mem::swap(&mut pa, &mut pc);
        std::mem::swap(&mut ra, &mut rc);
    }
}

/// Cheap classifier: many pixels not predictable from left/up (or the reference frame), and either smooth changes or
/// many distinct colours without a dominant background colour. `refs` are distances back to where the reference
/// frame may hold the same pixel (the same position, and the positions a scroll moved it from); a source must lie
/// in the first `ref_px` pixels.
pub fn is_photo<const PW: usize>(rgb: &[u8], w: usize, r: &TileRect, novel_pct: usize, col_pct: usize, step: usize, refs: &[usize], ref_px: usize) -> bool {
    let n = r.tw * r.th;
    let mut ncol = 0usize;
    let mut novel = 0usize;
    let mut smooth = 0usize;
    #[inline]
    fn luma(k: u32) -> i32 {
        (((k >> 16) & 255) + 2 * ((k >> 8) & 255) + (k & 255)) as i32 >> 2
    }
    // sample every 2nd row: half the cost; every 4th row misclassified chart tiles
    let mut sampled = 0usize;
    for y in (1..r.th).step_by(step) {
        let row = (r.y0 + y) * w + r.x0;
        sampled += r.tw - 1;
        let mut x = 1;
        while x < r.tw {
            // 8 pixels equal to the row above cannot be novel
            if x + 8 <= r.tw {
                let (pw, a, b) = (PW, PW * (row + x), PW * (row + x - w));
                let c = &rgb[a..a + 8 * pw];
                let u = &rgb[b..b + 8 * pw];
                if crate::eq8px::<PW>(c, u) {
                    x += 8;
                    continue;
                }
            }
            let k = crate::colour::<PW>(rgb, row + x);
            let (kw, kn) = (crate::colour::<PW>(rgb, row + x - 1), crate::colour::<PW>(rgb, row + x - w));
            // with a reference frame, a pixel unchanged from it (or scrolled from it) is a cheap copy, not novel
            let p = row + x;
            if k != kw && k != kn && refs.iter().all(|&d| d > p || p - d >= ref_px || k != crate::colour::<PW>(rgb, p - d)) {
                novel += 1;
                let (yn, yw, ynw) = (luma(kn), luma(kw), luma(crate::colour::<PW>(rgb, row + x - w - 1)));
                let pred = (yn + yw - ynw).clamp(yn.min(yw), yn.max(yw));
                smooth += ((luma(k) - pred).abs() <= 6) as usize;
            }
            x += 1;
        }
    }
    if novel * 100 < novel_pct * sampled.max(1) {
        return false;
    }
    // photos are smooth where they change; text/UI edges are sharp
    if smooth * 10 >= 6 * novel {
        return true;
    }
    // only reached for a few tiles: count distinct colours (keys are < 2^24, so MAX = empty)
    let cap = (2 * n).next_power_of_two();
    let mask = cap - 1;
    let mut seen = vec![u32::MAX; cap];
    let mut cnt = vec![0u32; cap];
    let mut top = 0u32;
    for y in 0..r.th {
        let row = (r.y0 + y) * w + r.x0;
        for x in 0..r.tw {
            let k = crate::colour::<PW>(rgb, row + x);
            let mut h = (k.wrapping_mul(0x9E37_79B1) >> 15) as usize & mask;
            loop {
                if seen[h] == u32::MAX {
                    seen[h] = k;
                    ncol += 1;
                }
                if seen[h] == k {
                    cnt[h] += 1;
                    top = top.max(cnt[h]);
                    break;
                }
                h = (h + 1) & mask;
            }
        }
    }
    // antialiased (esp. subpixel) text has many colours too, but most of its tile is background
    ncol * 100 >= col_pct * n && ((top as usize) * 2 < n || novel * 100 >= 30 * sampled)
}
