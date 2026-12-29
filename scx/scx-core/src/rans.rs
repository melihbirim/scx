//! Static rANS (32-bit state, byte renormalisation) with compact, quantised frequency tables.
//! Tables are shared image-wide; each stream may mix tables of different precision.

use crate::bits::{put_varint, ByteReader};

const RANS_L: u32 = 1 << 23;

#[derive(Clone, Debug, Default)]
pub struct Table {
    pub scale: u32,
    pub freq: Vec<u32>,
    pub start: Vec<u32>,
    slot: Vec<u16>,
    enc: Vec<EncSym>,
}

/// Precomputed encoder constants (division-free encoding, after ryg_rans).
#[derive(Clone, Copy, Debug, Default)]
pub struct EncSym {
    x_max: u32,
    rcp: u32,
    bias: u32,
    cmpl: u32,
    shift: u32,
}

/// Choose table precision: enough resolution for the symbols present, but small enough to stay in cache.
pub fn pick_scale(counts: &[u64], min: u32, max: u32) -> u32 {
    let nnz = counts.iter().filter(|&&c| c > 0).count().max(1);
    let total: u64 = counts.iter().sum::<u64>().max(1);
    let need = (usize::BITS - (nnz - 1).leading_zeros()) + 5; // ~32 slots per symbol on average
    let cap = 64 - total.leading_zeros() + 1; // no point exceeding the data size
    need.min(cap).clamp(min, max)
}

/// 8-bit float code for frequencies: 4-bit exponent, 4-bit mantissa.
#[inline]
fn dequant(q: u8) -> u32 {
    let q = q as u32;
    if q < 16 { q } else { (16 + (q & 15)) << ((q >> 4) - 1) }
}

/// Largest code whose value is <= f (f >= 1).
#[inline]
fn quant_floor(f: u32) -> u8 {
    if f < 16 {
        return f as u8;
    }
    let n = 31 - f.leading_zeros();
    let shift = n - 4;
    let mant = (f >> shift) - 16;
    (((shift + 1) << 4) | mant) as u8
}

/// Next lower representable value below a representable f > 1.
fn quant_step_down(f: u32) -> u32 {
    let q = quant_floor(f);
    dequant(q - 1)
}

impl Table {
    pub fn is_empty(&self) -> bool {
        self.freq.iter().all(|&f| f == 0)
    }

    /// Build a normalised table (sum = 2^scale) from symbol counts.
    pub fn from_counts(counts: &[u64], scale: u32) -> Table {
        let m = 1u64 << scale;
        let alphabet = counts.len();
        let mut freq = vec![0u32; alphabet];
        let total: u64 = counts.iter().sum();
        if total == 0 {
            return Table { scale, freq, start: vec![0; alphabet], slot: vec![], enc: vec![] };
        }
        let nz: Vec<usize> = (0..alphabet).filter(|&s| counts[s] > 0).collect();
        assert!((nz.len() as u64) < m, "alphabet too large for scale");
        // largest symbol (lowest index on ties) takes the remainder
        let largest = *nz.iter().max_by(|&&a, &&b| counts[a].cmp(&counts[b]).then(b.cmp(&a))).unwrap();
        let mut sum_others = 0u64;
        for &s in &nz {
            if s == largest {
                continue;
            }
            let f = ((counts[s] as u128 * m as u128) / total as u128).max(1) as u32;
            let f = dequant(quant_floor(f));
            freq[s] = f;
            sum_others += f as u64;
        }
        // keep at least 1 for the largest symbol: shave the biggest others if needed
        while sum_others >= m {
            let s = *nz.iter().filter(|&&s| s != largest).max_by_key(|&&s| freq[s]).unwrap();
            let nf = quant_step_down(freq[s]);
            sum_others -= (freq[s] - nf) as u64;
            freq[s] = nf;
        }
        freq[largest] = (m - sum_others) as u32;
        let mut t = Table { scale, freq, start: vec![], slot: vec![], enc: vec![] };
        t.finish(false);
        t.enc = (0..alphabet)
            .map(|s| {
                let (f, st) = (t.freq[s], t.start[s]);
                if f == 0 {
                    return EncSym::default();
                }
                let x_max = ((RANS_L >> scale) << 8) * f;
                let cmpl = (1u32 << scale) - f;
                if f < 2 {
                    EncSym { x_max, rcp: !0, shift: 0, bias: st + (1 << scale) - 1, cmpl }
                } else {
                    let mut sh = 0;
                    while f > (1u32 << sh) {
                        sh += 1;
                    }
                    let rcp = (((1u64 << (sh + 31)) + f as u64 - 1) / f as u64) as u32;
                    EncSym { x_max, rcp, shift: sh - 1, bias: st, cmpl }
                }
            })
            .collect();
        t
    }

    fn finish(&mut self, build_slots: bool) {
        let mut acc = 0u32;
        self.start = self
            .freq
            .iter()
            .map(|&f| {
                let s = acc;
                acc += f;
                s
            })
            .collect();
        if build_slots && !self.is_empty() {
            let mut slot = vec![0u16; 1 << self.scale];
            for (s, (&st, &f)) in self.start.iter().zip(&self.freq).enumerate() {
                slot[st as usize..(st + f) as usize].fill(s as u16);
            }
            self.slot = slot;
        }
    }

    pub fn write(&self, out: &mut Vec<u8>) {
        out.push(self.scale as u8);
        let nz: Vec<usize> = (0..self.freq.len()).filter(|&s| self.freq[s] > 0).collect();
        put_varint(out, nz.len() as u64);
        if nz.is_empty() {
            return;
        }
        // The reader gives this symbol whatever the others leave, so it has to be the one from_counts gave the
        // remainder: the only frequency the 8-bit code may not hold exactly. When the two top symbols are
        // nearly tied, it is not the most frequent one.
        let rest = nz.iter().find(|&&s| dequant(quant_floor(self.freq[s])) != self.freq[s]);
        let largest = *rest.unwrap_or_else(|| nz.iter().max_by(|&&a, &&b| self.freq[a].cmp(&self.freq[b]).then(b.cmp(&a))).unwrap());
        #[cfg(test)]
        NEAR_TIES.set(NEAR_TIES.get() + nz.iter().any(|&s| self.freq[s] > self.freq[largest]) as usize);
        put_varint(out, largest as u64);
        let mut prev: i64 = -1;
        for &s in &nz {
            if s == largest {
                continue;
            }
            put_varint(out, (s as i64 - prev - 1) as u64);
            out.push(quant_floor(self.freq[s]));
            prev = s as i64;
        }
    }

    pub fn read(r: &mut ByteReader, alphabet: usize) -> Result<Table, String> {
        Self::read_opt(r, alphabet, true)
    }

    /// Read a table; `slots` = false skips the slot array (for tables only used via FlatTables).
    pub fn read_opt(r: &mut ByteReader, alphabet: usize, slots: bool) -> Result<Table, String> {
        let scale = r.u8()? as u32;
        if !(1..=16).contains(&scale) {
            return Err("bad table scale".into());
        }
        let m = 1u64 << scale;
        let nnz = r.varint()? as usize;
        let mut freq = vec![0u32; alphabet];
        if nnz > 0 {
            if nnz > alphabet {
                return Err("bad table size".into());
            }
            let largest = r.varint()? as usize;
            if largest >= alphabet {
                return Err("bad table symbol".into());
            }
            let mut prev: i64 = -1;
            let mut sum = 0u64;
            for _ in 0..nnz - 1 {
                let s = (prev + 1).wrapping_add(r.varint()? as i64);
                if s < 0 || s as usize >= alphabet || s as usize == largest {
                    return Err("bad table symbol".into());
                }
                let f = dequant(r.u8()?);
                if f == 0 {
                    return Err("bad table freq".into());
                }
                freq[s as usize] = f;
                sum += f as u64;
                prev = s;
            }
            if sum >= m {
                return Err("bad table sum".into());
            }
            freq[largest] = (m - sum) as u32;
        }
        let mut t = Table { scale, freq, start: vec![], slot: vec![], enc: vec![] };
        t.finish(slots);
        Ok(t)
    }

    /// The tables this one may stand for if a version before 0.3.1 wrote it; empty for most tables.
    /// Those versions left out the most frequent symbol instead of the one with the remainder (see `write`) when
    /// the two were nearly tied. The remainder was then rounded down, and the reader gave the difference to the
    /// symbol left out. That one is now the only frequency the 8-bit code cannot hold, which tells the difference.
    pub fn before_0_3_1(&self) -> Vec<Table> {
        let floor = |f: u32| dequant(quant_floor(f));
        let Some(top) = self.freq.iter().position(|&f| f > 0 && floor(f) != f) else { return vec![] };
        let f_top = floor(self.freq[top]);
        let diff = self.freq[top] - f_top;
        // rare symbols raised to 1 are all that can push the remainder below a less frequent symbol
        let ones = self.freq.iter().filter(|&&f| f == 1).count() as u32;
        let tied = |s: usize| {
            let rest = self.freq[s] + diff;
            s != top && self.freq[s] > 0 && floor(rest) == self.freq[s] && rest < f_top && f_top - rest < ones
        };
        (0..self.freq.len()).filter(|&s| tied(s)).map(|s| {
            let mut t = Table { scale: self.scale, freq: self.freq.clone(), ..Table::default() };
            t.freq[top] = f_top;
            t.freq[s] += diff;
            t.finish(false);
            t
        }).collect()
    }
}

/// rANS encoder. Symbols must be fed in REVERSE decoding order.
pub struct Encoder {
    x: u32,
    out: Vec<u8>,
}

impl Default for Encoder {
    fn default() -> Self {
        Encoder { x: RANS_L, out: Vec::new() }
    }
}

impl Encoder {
    #[inline]
    pub fn put(&mut self, t: &Table, s: usize) {
        let e = t.enc[s];
        debug_assert!(t.freq[s] > 0, "symbol with zero frequency");
        let mut x = self.x;
        while x >= e.x_max {
            self.out.push(x as u8);
            x >>= 8;
        }
        let q = (((x as u64) * (e.rcp as u64)) >> 32) as u32 >> e.shift;
        self.x = x.wrapping_add(e.bias).wrapping_add(q.wrapping_mul(e.cmpl));
    }
    pub fn finish(mut self) -> Vec<u8> {
        let x = self.x;
        self.out.extend_from_slice(&x.to_le_bytes());
        self.out.reverse();
        self.out
    }
}

pub struct Decoder<'a> {
    x: u32,
    buf: &'a [u8],
    pos: usize,
    pub overrun: bool,
}

impl<'a> Decoder<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        let mut d = Decoder { x: 0, buf, pos: 0, overrun: false };
        for _ in 0..4 {
            d.x = (d.x << 8) | d.byte() as u32;
        }
        d
    }
    #[inline]
    fn byte(&mut self) -> u8 {
        if self.pos < self.buf.len() {
            let b = self.buf[self.pos];
            self.pos += 1;
            b
        } else {
            self.overrun = true;
            0
        }
    }
    /// Decode one symbol. Never panics on corrupt input (bad tables yield symbol 0).
    #[inline]
    pub fn get(&mut self, t: &Table) -> usize {
        if t.slot.is_empty() {
            self.overrun = true;
            return 0;
        }
        let mask = (1u32 << t.scale) - 1;
        let slot = self.x & mask;
        let s = t.slot[slot as usize] as usize;
        self.x = t.freq[s].wrapping_mul(self.x >> t.scale).wrapping_add(slot).wrapping_sub(t.start[s]);
        while self.x < RANS_L {
            if self.pos >= self.buf.len() {
                self.overrun = true;
                break;
            }
            self.x = (self.x << 8) | self.byte() as u32;
        }
        s
    }
}

#[cfg(test)]
thread_local! {
    /// Tables written on this thread whose remainder is not with the most frequent symbol (see `Table::write`).
    pub static NEAR_TIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quant() {
        for f in 1..70000u32 {
            let q = quant_floor(f);
            assert!(dequant(q) <= f && dequant(q) >= 1);
            if q < 255 {
                assert!(dequant(q + 1) > f || q == 255);
            }
        }
    }
    /// A written table must read back equal, also when the two top symbols are nearly tied.
    #[test]
    fn tables_read_back_equal() {
        let mut st = 7u64;
        let mut rnd = |n: u64| {
            st = st.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (st >> 33) % n
        };
        for _ in 0..50_000 {
            let mut c = vec![0u64; 64];
            for k in 0..2 + rnd(20) as usize {
                c[k] = 1 + rnd(6);
            }
            c[0] = 1 + rnd(4000);
            c[1] = c[0] + rnd(4);
            for scale in [8, 10, 12] {
                let t = Table::from_counts(&c, scale);
                let mut b = vec![];
                t.write(&mut b);
                assert_eq!(Table::read(&mut ByteReader::new(&b), 64).unwrap().freq, t.freq, "{c:?} scale {scale}");
            }
        }
    }
    #[test]
    fn roundtrip_mixed_tables() {
        let mut c1 = vec![0u64; 3000];
        let mut c2 = vec![0u64; 64];
        let mut syms = vec![];
        let mut st = 12345u64;
        for i in 0..200_000 {
            st = st.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let r = (st >> 33) as usize;
            if i % 3 == 0 {
                let s = (r % 64).min(r % 7);
                c2[s] += 1;
                syms.push((1, s));
            } else {
                let s = (r % 2995) * (r % 2) + (r % 5);
                c1[s] += 1;
                syms.push((0, s));
            }
        }
        let t = [Table::from_counts(&c1, 16), Table::from_counts(&c2, 12)];
        let mut e = Encoder::default();
        for &(ti, s) in syms.iter().rev() {
            e.put(&t[ti], s);
        }
        let bytes = e.finish();
        let mut ser = vec![];
        t[0].write(&mut ser);
        t[1].write(&mut ser);
        let mut br = ByteReader::new(&ser);
        let d0 = Table::read(&mut br, 3000).unwrap();
        let d1 = Table::read(&mut br, 64).unwrap();
        let dt = [d0, d1];
        let mut d = Decoder::new(&bytes);
        for &(ti, s) in &syms {
            assert_eq!(d.get(&dt[ti]), s);
        }
        assert!(!d.overrun);
    }
}

/// K interleaved rANS states sharing one byte stream: symbol k uses state k % K.
/// Breaks the per-symbol dependency chain so consecutive symbols decode in parallel (ILP).
pub struct MultiEncoder<const K: usize> {
    x: [u32; K],
    out: Vec<u8>,
}

impl<const K: usize> Default for MultiEncoder<K> {
    fn default() -> Self {
        MultiEncoder { x: [RANS_L; K], out: Vec::new() }
    }
}

impl<const K: usize> MultiEncoder<K> {
    /// Like encode_all, with all tables in one flat array; each sym is a flat index (table * alpha + symbol);
    /// branchless renormalisation (at most 2 bytes per symbol for scale <= 15).
    pub fn encode_all_flat(mut self, flat: &[EncSym], syms: &[u16]) -> Vec<u8> {
        let mut out = vec![0u8; 2 * syms.len() + 4 * K];
        let mut pos = 0usize;
        for (k, &ts) in syms.iter().enumerate().rev() {
            let e = flat[ts as usize];
            let st = &mut self.x[k % K];
            let mut x = *st;
            for _ in 0..2 {
                let c = x >= e.x_max;
                out[pos] = x as u8;
                pos += c as usize;
                x = if c { x >> 8 } else { x };
            }
            let q = (((x as u64) * (e.rcp as u64)) >> 32) as u32 >> e.shift;
            *st = x.wrapping_add(e.bias).wrapping_add(q.wrapping_mul(e.cmpl));
        }
        out.truncate(pos);
        for j in (0..K).rev() {
            out.extend_from_slice(&self.x[j].to_le_bytes());
        }
        out.reverse();
        out.shrink_to_fit();
        out
    }
    /// Encode `syms` (table, symbol) in their natural order (reversal handled here).
    pub fn encode_all(mut self, tables: &[Table], syms: &[(u16, u16)]) -> Vec<u8> {
        for (k, &(t, s)) in syms.iter().enumerate().rev() {
            let e = tables[t as usize].enc[s as usize];
            let st = &mut self.x[k % K];
            let mut x = *st;
            while x >= e.x_max {
                self.out.push(x as u8);
                x >>= 8;
            }
            let q = (((x as u64) * (e.rcp as u64)) >> 32) as u32 >> e.shift;
            *st = x.wrapping_add(e.bias).wrapping_add(q.wrapping_mul(e.cmpl));
        }
        for j in (0..K).rev() {
            self.out.extend_from_slice(&self.x[j].to_le_bytes());
        }
        self.out.reverse();
        self.out
    }
}

pub struct MultiDecoder<'a, const K: usize> {
    x: [u32; K],
    buf: &'a [u8],
    pos: usize,
    pub overrun: bool,
}

impl<'a, const K: usize> MultiDecoder<'a, K> {
    pub fn new(buf: &'a [u8]) -> Self {
        let mut d = MultiDecoder { x: [0; K], buf, pos: 0, overrun: false };
        for j in 0..K {
            for _ in 0..4 {
                let b = d.byte();
                d.x[j] = (d.x[j] << 8) | b as u32;
            }
        }
        d
    }
    /// True if the stream ended where the encoder started: all bytes used, all states back at their first value.
    /// Decoding with a wrong table does not get there.
    pub fn at_end(&self) -> bool {
        !self.overrun && self.pos == self.buf.len() && self.x == [RANS_L; K]
    }
    #[inline(always)]
    fn byte(&mut self) -> u8 {
        if self.pos < self.buf.len() {
            let b = self.buf[self.pos];
            self.pos += 1;
            b
        } else {
            self.overrun = true;
            0
        }
    }
    /// Decode one symbol with state `j` (caller cycles j = 0..K).
    #[inline(always)]
    pub fn get(&mut self, j: usize, t: &Table) -> usize {
        if t.slot.is_empty() {
            self.overrun = true;
            return 0;
        }
        let x = self.x[j];
        let mask = (1u32 << t.scale) - 1;
        let slot = x & mask;
        let s = t.slot[slot as usize] as usize;
        let mut x = t.freq[s].wrapping_mul(x >> t.scale).wrapping_add(slot).wrapping_sub(t.start[s]);
        while x < RANS_L {
            if self.pos >= self.buf.len() {
                self.overrun = true;
                break;
            }
            x = (x << 8) | self.byte() as u32;
        }
        self.x[j] = x;
        s
    }
}

/// All tables of one stream group flattened at a fixed precision `scale`: one u32 per slot =
/// symbol (8 bits) | freq (12 bits) << 8 | offset-in-symbol (12 bits) << 20. One load per symbol.
/// All encoder tables of one alphabet size in one array (index = table * alpha + symbol).
pub fn flat_enc(tables: &[Table], alpha: usize) -> Vec<EncSym> {
    let mut v = vec![EncSym::default(); tables.len() * alpha];
    for (t, tb) in tables.iter().enumerate() {
        for (s, e) in tb.enc.iter().enumerate().take(alpha) {
            v[t * alpha + s] = *e;
        }
    }
    v
}

pub struct FlatTables {
    pub scale: u32,
    slots: Vec<u32>,
}

impl FlatTables {
    /// Checks all tables and holds the first `used`: a gray image's stream refers to the tables of one channel.
    pub fn new(tables: &[Table], scale: u32, used: usize) -> Result<Self, String> {
        let mut ft = FlatTables { scale, slots: vec![0u32; used << scale] };
        for (ti, t) in tables.iter().enumerate() {
            if t.is_empty() {
                continue; // never referenced by a valid stream; zeros decode as symbol 0, freq 0
            }
            if t.scale != scale || t.freq.len() > 256 {
                return Err("flat table precision mismatch".into());
            }
            if ti < used {
                ft.set(ti, t);
            }
        }
        Ok(ft)
    }

    /// Put `t` (not empty, same precision) in place of table `ti`.
    pub fn set(&mut self, ti: usize, t: &Table) {
        for (s, (&st, &f)) in t.start.iter().zip(&t.freq).enumerate() {
            for k in 0..f {
                self.slots[(ti << self.scale) + (st + k) as usize] = s as u32 | f << 8 | k << 20;
            }
        }
    }
}

impl<'a, const K: usize> MultiDecoder<'a, K> {
    /// Decode with state `j` from flat table `t`.
    #[inline(always)]
    pub fn get_flat(&mut self, j: usize, ft: &FlatTables, t: usize) -> usize {
        let x = self.x[j];
        let sc = ft.scale;
        let slot = x & ((1u32 << sc) - 1);
        let e = ft.slots[(t << sc) | slot as usize];
        let f = (e >> 8) & 0xFFF;
        if f == 0 {
            self.overrun = true; // empty table: corrupt stream
        }
        let x = f.wrapping_mul(x >> sc).wrapping_add(e >> 20);
        // branchless refill: 0, 1 or 2 bytes (scale <= 15 keeps x >= 2^8 after decoding)
        let nb = (x < RANS_L) as usize + (x < (RANS_L >> 8)) as usize;
        let two = match self.buf.get(self.pos..self.pos + 2) {
            Some(b) => (b[0] as u32) << 8 | b[1] as u32,
            None => {
                let b0 = *self.buf.get(self.pos).unwrap_or(&0) as u32;
                if self.pos + nb > self.buf.len() {
                    self.overrun = true;
                }
                b0 << 8
            }
        };
        let take = (two >> (16 - 8 * nb as u32)) & ((1u32 << (8 * nb as u32)) - 1);
        self.x[j] = (x << (8 * nb as u32)) | take;
        self.pos += nb;
        (e & 0xFF) as usize
    }
}

/// Decoder of a 4-lane stream with up to 256 tables of up to 64 symbols at precision `QUAD_SCALE`, for a loop
/// that waits for every symbol. All fields fit in registers as long as nothing takes a reference to them.
pub struct QuadDecoder<'a> {
    x: [u32; 4],
    buf: &'a [u8],
    bits: usize, // position in `buf`, in bits
    next: u64,   // the bytes from there on, the first one on top
    seen: u8,    // all symbols together
    // Symbol and lane step apart: the next lookup waits for the symbol only, and a byte per slot fits the cache.
    syms: Box<[[u8; 1 << QUAD_SCALE]; 256]>,
    steps: Box<[[u32; 64]; 256]>, // freq | start << 16
}
pub const QUAD_SCALE: u32 = 11;
/// In `syms` of an empty table, which no valid stream uses.
const EMPTY: u8 = 64;

impl<'a> QuadDecoder<'a> {
    pub fn new(buf: &'a [u8], tables: &[Table]) -> Result<Self, String> {
        let mut d = QuadDecoder {
            x: [0; 4],
            buf,
            bits: 128,
            next: 0,
            seen: 0,
            syms: vec![[EMPTY; 1 << QUAD_SCALE]; 256].try_into().unwrap(),
            steps: vec![[0; 64]; 256].try_into().unwrap(),
        };
        for (x, b) in d.x.iter_mut().zip(buf.chunks_exact(4)) {
            *x = u32::from_be_bytes(b.try_into().unwrap());
        }
        // From here on every state stays in this range, so `get` needs no other check.
        if d.x.iter().any(|x| !(RANS_L..RANS_L << 8).contains(x)) || tables.len() > 256 {
            return Err("damaged entropy stream".into());
        }
        for (ti, t) in tables.iter().enumerate().filter(|(_, t)| !t.is_empty()) {
            if t.scale != QUAD_SCALE || t.freq.len() > 64 {
                return Err("table precision mismatch".into());
            }
            for (s, (&start, &f)) in t.start.iter().zip(&t.freq).enumerate() {
                d.syms[ti][start as usize..(start + f) as usize].fill(s as u8);
                d.steps[ti][s] = f | start << 16;
            }
        }
        Ok(d)
    }
    /// Get ready for up to four symbols: they take at most 8 bytes.
    #[inline(always)]
    pub fn load(&mut self) {
        let p = self.bits >> 3;
        self.next = match self.buf.get(p..p + 8) {
            Some(b) => u64::from_be_bytes(b.try_into().unwrap()),
            None => last_bytes(self.buf, p),
        };
    }
    /// Decode with lane `j` from table `t`.
    #[inline(always)]
    pub fn get(&mut self, j: usize, t: usize) -> usize {
        let x = self.x[j];
        let slot = x & ((1 << QUAD_SCALE) - 1);
        let s = self.syms[t & 255][slot as usize];
        let e = self.steps[t & 255][s as usize & 63];
        let x = (e & 0xFFFF).wrapping_mul(x >> QUAD_SCALE).wrapping_add(slot).wrapping_sub(e >> 16);
        // 0, 8 or 16 bits to get back to RANS_L or more
        let n = x.leading_zeros().wrapping_sub(1) & 24;
        self.x[j] = x << n | (self.next >> 1 >> (63 - n)) as u32;
        self.next <<= n;
        self.bits += n as usize;
        self.seen |= s;
        (s & 63) as usize
    }
    /// The next lane becomes lane 0: fixed lane numbers keep the states in registers.
    #[inline(always)]
    pub fn turn(&mut self) {
        let [a, b, c, d] = self.x;
        self.x = [b, c, d, a];
    }
    /// False after a symbol from an empty table or from behind the end.
    #[inline(always)]
    pub fn ok(&self) -> bool {
        self.seen & EMPTY == 0 && self.bits <= 8 * self.buf.len()
    }
    /// True if the stream ended where the encoder started, as in `MultiDecoder`.
    #[inline(always)]
    pub fn at_end(&self) -> bool {
        self.ok() && self.bits == 8 * self.buf.len() && self.x.iter().all(|&x| x == RANS_L)
    }
}

/// Up to 7 bytes from `p` on, then zeros. By value and out of line, for the registers' sake.
#[cold]
#[inline(never)]
fn last_bytes(buf: &[u8], p: usize) -> u64 {
    (0..8).fold(0, |v, k| v << 8 | *buf.get(p + k).unwrap_or(&0) as u64)
}
