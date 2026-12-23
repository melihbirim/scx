//! Raw bit streams, byte helpers and the hybrid-uint token scheme.

/// LSB-first bit writer.
#[derive(Default)]
pub struct BitWriter {
    acc: u64,
    n: u32,
    pub out: Vec<u8>,
}

impl BitWriter {
    #[inline]
    pub fn put(&mut self, v: u32, nbits: u32) {
        if nbits == 0 {
            return;
        }
        debug_assert!(nbits <= 32 && (nbits == 32 || v >> nbits == 0));
        self.acc |= (v as u64) << self.n;
        self.n += nbits;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }
    pub fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.out.push(self.acc as u8);
        }
        self.out
    }
}

/// LSB-first bit reader. Reading past the end yields zeros and sets `overrun`.
pub struct BitReader<'a> {
    buf: &'a [u8],
    pos: usize,
    acc: u64,
    n: u32,
    pub overrun: bool,
}

impl<'a> BitReader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        BitReader { buf, pos: 0, acc: 0, n: 0, overrun: false }
    }
    #[inline(always)]
    pub fn get(&mut self, nbits: u32) -> u32 {
        if self.n < nbits {
            self.refill();
            if self.n < nbits {
                // past the end: deliver zeros, flag corruption
                self.overrun = true;
                self.n = nbits;
            }
        }
        let v = (self.acc & ((1u64 << nbits) - 1)) as u32;
        self.acc >>= nbits;
        self.n -= nbits;
        v
    }
    /// Low `nbits` (<= 32) of the stream without consuming them; zeros past the end.
    #[inline(always)]
    pub fn peek(&mut self, nbits: u32) -> u32 {
        if self.n < nbits {
            self.refill();
        }
        (self.acc & ((1u64 << nbits) - 1)) as u32
    }
    /// Consume `nbits` previously peeked.
    #[inline(always)]
    pub fn skip(&mut self, nbits: u32) {
        if self.n < nbits {
            self.overrun = true;
            self.acc = 0;
            self.n = 0;
            return;
        }
        self.acc >>= nbits;
        self.n -= nbits;
    }
    /// Top up the accumulator to >= 56 bits (one 8-byte load in the common case).
    #[inline(always)]
    fn refill(&mut self) {
        if let Some(b) = self.buf.get(self.pos..self.pos + 8) {
            let v = u64::from_le_bytes(b.try_into().unwrap());
            self.acc |= v << self.n;
            let take = (63 - self.n) / 8;
            self.pos += take as usize;
            self.n += take * 8;
            // keep only the valid bits
            self.acc &= if self.n >= 64 { u64::MAX } else { (1u64 << self.n) - 1 };
        } else {
            while self.n <= 56 && self.pos < self.buf.len() {
                self.acc |= (self.buf[self.pos] as u64) << self.n;
                self.pos += 1;
                self.n += 8;
            }
        }
    }
}

/// Hybrid uint (as in JPEG XL): small values are a token, larger ones a token plus raw bits.
/// Returns (token, n_extra_bits, extra_value). Tokens stay < 64 for v < 2^25.
#[inline]
pub fn hybrid_encode(v: u32) -> (u32, u32, u32) {
    if v < 16 {
        return (v, 0, 0);
    }
    let n = 31 - v.leading_zeros(); // floor(log2 v) >= 4
    let m = (v >> (n - 1)) & 1;
    let nb = n - 1;
    (16 + (n - 4) * 2 + m, nb, v & ((1 << nb) - 1))
}

#[inline]
pub fn hybrid_extra_bits(token: u32) -> u32 {
    if token < 16 { 0 } else { (token - 16) / 2 + 3 }
}

#[inline]
pub fn hybrid_decode(token: u32, extra: u32) -> u32 {
    if token < 16 {
        return token;
    }
    let n = (token - 16) / 2 + 4;
    let m = (token - 16) & 1;
    (1 << n) | (m << (n - 1)) | extra
}

pub fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Bounds-checked byte reader for headers.
/// Fast non-cryptographic 32-bit checksum (multiply-mix over 8-byte words) for corruption detection.
pub fn hash32(data: &[u8]) -> u32 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut h = (data.len() as u64).wrapping_mul(K) ^ 0x5CA1_AB1E;
    let mut ch = data.chunks_exact(8);
    for c in &mut ch {
        let v = u64::from_le_bytes(c.try_into().unwrap());
        h = (h ^ v).wrapping_mul(K).rotate_left(29);
    }
    let mut t = 0u64;
    for (i, &x) in ch.remainder().iter().enumerate() {
        t |= (x as u64) << (8 * i);
    }
    h = (h ^ t).wrapping_mul(K);
    h ^= h >> 32;
    h = h.wrapping_mul(K);
    (h >> 32) as u32
}

pub struct ByteReader<'a> {
    pub buf: &'a [u8],
    pub pos: usize,
}

impl<'a> ByteReader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        ByteReader { buf, pos: 0 }
    }
    pub fn u8(&mut self) -> Result<u8, String> {
        let b = *self.buf.get(self.pos).ok_or("truncated")?;
        self.pos += 1;
        Ok(b)
    }
    pub fn u32(&mut self) -> Result<u32, String> {
        let s = self.bytes(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.pos.checked_add(n).ok_or("overflow")?;
        let s = self.buf.get(self.pos..end).ok_or("truncated")?;
        self.pos = end;
        Ok(s)
    }
    pub fn varint(&mut self) -> Result<u64, String> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.u8()?;
            v |= ((b & 0x7f) as u64) << shift;
            if b < 0x80 {
                return Ok(v);
            }
        }
        Err("bad varint".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hybrid_roundtrip() {
        for v in (0..100_000u32).chain([1 << 20, (1 << 24) - 1]) {
            let (t, nb, e) = hybrid_encode(v);
            assert!(t < 64);
            assert_eq!(nb, hybrid_extra_bits(t));
            assert_eq!(hybrid_decode(t, e), v);
        }
    }
    #[test]
    fn bits_roundtrip() {
        let mut w = BitWriter::default();
        for i in 0..1000u32 {
            w.put(i % (1 << (i % 17)), i % 17);
        }
        let b = w.finish();
        let mut r = BitReader::new(&b);
        for i in 0..1000u32 {
            assert_eq!(r.get(i % 17), i % (1 << (i % 17)));
        }
        assert!(!r.overrun);
    }
}
