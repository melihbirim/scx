//! SCH1: RGB blocks of a grouped sequence, coded as copies from earlier pixels and predicted literals.
//! Every later version must keep reading them (`h_*` in `tests/golden/hashes.txt`): a change to what they look
//! like needs a new magic.
use super::{
    bits::{
        hash32, hybrid_decode, hybrid_encode, hybrid_extra_bits, BitReader, BitWriter, ByteReader,
    },
    key,
    rans::{self, FlatTables, MultiDecoder, MultiEncoder, Table},
    Image, Stats,
};

// A packed block or independently allocated RGB frames. Offsets are in pixels.
trait Pixels: Copy {
    fn tail(&self, i: usize) -> &[u8];
    fn count(self) -> usize;
    #[inline(always)]
    fn pixel(self, i: usize) -> u32 {
        key::<3>(self.tail(i), 0)
    }
    #[inline(always)]
    fn word(self, i: usize) -> u64 {
        let a = self.tail(i);
        if a.len() >= 8 {
            return u64::from_le_bytes(a[..8].try_into().unwrap());
        }
        let mut x = [0u8; 8];
        x[..a.len()].copy_from_slice(a);
        x[a.len()..].copy_from_slice(&self.tail(i + a.len() / 3)[..8 - a.len()]);
        u64::from_le_bytes(x)
    }
    #[inline]
    fn equal(self, mut i: usize, mut j: usize, mut n: usize) -> bool {
        while n > 0 {
            let (a, b) = (self.tail(i), self.tail(j));
            let m = n.min(a.len().min(b.len()) / 3);
            if a[..3 * m] != b[..3 * m] {
                return false;
            }
            i += m;
            j += m;
            n -= m;
        }
        true
    }
    #[inline]
    fn span(self, i: usize, d: usize, limit: usize) -> usize {
        let mut k = 0;
        while k < limit {
            let (a, b) = (self.tail(i + k), self.tail(i + k - d));
            let n = (3 * (limit - k)).min(a.len()).min(b.len());
            let mut t = 0;
            while t + 8 <= n {
                let x = u64::from_le_bytes(a[t..t + 8].try_into().unwrap())
                    ^ u64::from_le_bytes(b[t..t + 8].try_into().unwrap());
                if x != 0 {
                    return k + (t + x.trailing_zeros() as usize / 8) / 3;
                }
                t += 8;
                if t == 96 {
                    while t + 1536 <= n && a[t..t + 1536] == b[t..t + 1536] {
                        t += 1536;
                    }
                }
            }
            while t < n && a[t] == b[t] {
                t += 1;
            }
            k += t / 3;
            if t < n {
                break;
            }
        }
        k
    }
}
impl Pixels for &[u8] {
    fn tail(&self, i: usize) -> &[u8] {
        &self[3 * i..]
    }
    fn count(self) -> usize {
        self.len() / 3
    }
}
#[derive(Clone, Copy)]
struct Frames<'a> {
    planes: &'a [&'a [u8]],
    stride: usize,
}
impl Pixels for Frames<'_> {
    #[inline(always)]
    fn tail(&self, i: usize) -> &[u8] {
        &self.planes[i / self.stride][3 * (i % self.stride)..]
    }
    fn count(self) -> usize {
        self.planes.len() * self.stride
    }
}
pub(super) fn batch(planes: &[&[u8]], w: usize, rows: usize) -> Option<Vec<u8>> {
    let p = Frames {
        planes,
        stride: w * rows,
    };
    let height = rows * planes.len();
    let (data, _) = encode_pixels(p, w, height, rows)?;
    if dims(&data).ok()? != (w, height, rows) {
        return None;
    }
    reconstruct::<true>(&data, p, true).ok()?;
    Some(data)
}
pub(super) const MAGIC: &[u8] = b"SCH1";
const LIMIT: usize = 32 << 20;
const NT: usize = 192;
const SCALE: u32 = 11;
pub(super) fn dims(data: &[u8]) -> Result<(usize, usize, usize), String> {
    let mut r = ByteReader::new(data);
    if r.bytes(4)? != MAGIC {
        return Err("wrong history block".into());
    }
    let (w, h, f) = (r.u32()? as usize, r.u32()? as usize, r.u32()? as usize);
    if !(32..=65535).contains(&w)
        || !(32..=65535).contains(&h)
        || f < 32
        || f >= h
        || h % f != 0
        || w * h > 1 << 28
    {
        return Err("bad dimensions".into());
    }
    Ok((w, h, f))
}

struct Write {
    syms: Vec<u16>,
    counts: Vec<[u64; 64]>,
    bits: BitWriter,
}
impl Write {
    #[inline(always)]
    fn put(&mut self, t: usize, v: usize) {
        let (k, n, x) = hybrid_encode(v as u32);
        self.syms.push((64 * t + k as usize) as u16);
        self.counts[t][k as usize] += 1;
        if n > 0 {
            self.bits.put(x, n);
        }
    }
    fn finish(self, w: usize, h: usize, f: usize) -> Vec<u8> {
        let mut data = MAGIC.to_vec();
        for v in [w, h, f] {
            data.extend_from_slice(&(v as u32).to_le_bytes());
        }
        let tabs: Vec<_> = self
            .counts
            .iter()
            .map(|a| Table::from_counts(a, SCALE))
            .collect();
        for t in &tabs {
            t.write(&mut data);
        }
        let codes =
            MultiEncoder::<4>::default().encode_all_flat(&rans::flat_enc(&tabs, 64), &self.syms);
        super::put_stream(&mut data, &codes);
        super::put_stream(&mut data, &self.bits.finish());
        data.extend_from_slice(&hash32(&data).to_le_bytes());
        data
    }
}
struct Read<'a> {
    codes: MultiDecoder<'a, 4>,
    bits: BitReader<'a>,
    flat: FlatTables,
    k: usize,
}
impl Read<'_> {
    #[inline(always)]
    fn get(&mut self, t: usize) -> usize {
        let v = self.codes.get_flat(self.k & 3, &self.flat, t) as u32;
        self.k += 1;
        if v < 16 {
            v as usize
        } else {
            hybrid_decode(v, self.bits.get(hybrid_extra_bits(v))) as usize
        }
    }
}
#[inline(always)]
fn g(x: u32) -> i32 {
    ((x >> 8) & 255) as i32
}
#[inline(always)]
fn wrap(x: i32) -> i32 {
    x as i8 as i32
}
#[inline(always)]
fn zig(x: i32) -> usize {
    ((x << 1) ^ (x >> 31)) as usize
}
#[inline(always)]
fn unzig(x: usize) -> i32 {
    (x >> 1) as i32 ^ -(x as i32 & 1)
}

#[derive(Copy, Clone)]
struct Near(u32, u32, u32);
impl Near {
    #[inline(always)]
    fn read(p: impl Pixels, i: usize, w: usize) -> Self {
        let at = |d| if i >= d { p.pixel(i - d) } else { 0 };
        Self(at(1), at(w), at(w + 1))
    }
    #[inline(always)]
    fn ctx(self, last: usize) -> usize {
        let Self(l, u, d) = self;
        let a = (g(l) - g(d)).abs() + (g(u) - g(d)).abs();
        let level = if a == 0 {
            0
        } else if a < 12 {
            1
        } else if a < 90 {
            2
        } else {
            3
        };
        level
            + 4 * (if l == u {
                0
            } else if l == d || u == d {
                1
            } else {
                2
            })
            + 12 * last
    }
    // Reversible green, red-minus-green, blue-minus-green prediction.
    #[inline(always)]
    fn pred<const C: usize>(self, eg: usize, er: usize) -> (i32, usize) {
        let val = |v| {
            if C == 1 {
                g(v)
            } else {
                ((v >> (8 * C)) & 255u32) as i32 - g(v)
            }
        };
        let d = val(self.2);
        let side = |v| if C == 1 { val(v) } else { d + wrap(val(v) - d) };
        let (l, u) = (side(self.0), side(self.1));
        let a = ((l - d).abs() + (u - d).abs() + 1).ilog2() as usize;
        let ctx = if C == 1 {
            60 + a
                + 9 * (if l == u {
                    0
                } else if l == d || u == d {
                    1
                } else if (l - d) * (u - d) > 0 {
                    2
                } else {
                    3
                })
        } else {
            let base = if C == 0 {
                96
            } else if er == 0 {
                128
            } else {
                160
            };
            base + a.min(7)
                + 8 * (if eg == 0 {
                    0
                } else if eg < 6 {
                    1
                } else if eg < 38 {
                    2
                } else {
                    3
                })
        };
        ((l + u - d).clamp(l.min(u), l.max(u)), ctx)
    }
}
fn label(t: usize) -> usize {
    match t {
        0 => 0,
        1 | 2 => 1,
        3 | 4 => 2,
        _ => 3,
    }
}
#[derive(Default)]
struct History {
    recent: [usize; 12],
    older: usize,
}
impl History {
    fn update(&mut self, t: usize, d: usize, r: usize) {
        if t == 6 {
            self.older = d;
        }
        if t == 8 || t == 7 && r > 0 {
            let k = if t == 8 { 11 } else { r };
            self.recent[..=k].rotate_right(1);
            self.recent[0] = d;
        }
    }
}
type Slots = [[u32; 4]];
#[inline(always)]
fn insert(index: &mut Slots, p: impl Pixels, i: usize) -> [u32; 4] {
    let x = p.word(i);
    let k = ((x ^ (x >> 31)).wrapping_mul(0x9e3779b97f4a7c15) >> 47) as usize;
    let old = index[k];
    index[k] = [i as u32 + 1, old[0], old[1], old[2]];
    old
}
// Return length, distance, command and history rank. Never rely on a hash alone.
#[inline]
fn choose(
    index: &mut Slots,
    p: impl Pixels,
    i: usize,
    w: usize,
    frame: usize,
    h: &History,
    nb: Near,
) -> (usize, usize, usize, usize) {
    let n = p.count();
    let len = |d| p.span(i, d, (n - i).min(65535));
    let prefix = |d| p.word(i) == p.word(i - d);
    let mut a = (0, 0, 0, 0);
    if i >= frame && i + 4 <= n && prefix(frame) {
        let l = len(frame);
        if l >= 4 {
            a = (l, frame, 5, 0);
            if l >= 96 {
                return a;
            }
        }
    }
    let v = p.pixel(i);
    if i > 0 && v == nb.0 {
        let l = len(1);
        if l >= a.0 {
            a = (l, 1, if l == 1 { 1 } else { 3 }, 0);
        }
    }
    if i >= w && v == nb.1 {
        let l = len(w);
        if l > a.0 {
            a = (l, w, if l == 1 { 2 } else { 4 }, 0);
        }
    }
    if a.0 >= 96 || i + 3 > n {
        return a;
    }
    // Scrolling and repeated UI elements often alternate offsets. Spend
    // extra probes only where the row and previous frame explain little.
    let probes = if a.0 < 4 && i >= frame { 4 } else { 1 };
    for (rank, &d) in h.recent[..probes].iter().enumerate() {
        if d == 0 {
            break;
        }
        if !prefix(d) {
            continue;
        }
        let l = len(d);
        if l >= 4 && l > a.0 {
            a = (l, d, 7, rank);
            if l >= 48 {
                return a;
            }
            break;
        }
    }
    if i >= 2 * frame && a.0 < 96 {
        for d in [
            h.older,
            if h.older == 2 * frame {
                3 * frame
            } else {
                2 * frame
            },
        ] {
            if d > 0
                && d <= i
                && i + a.0 + 3 < n
                && prefix(d)
                && p.pixel(i + a.0 + 3) == p.pixel(i + a.0 + 3 - d)
            {
                let l = len(d);
                if l >= 6 && l > a.0 + 2 {
                    a = (l, d, 6, d / frame - 2);
                    if l >= 96 {
                        return a;
                    }
                }
            }
        }
    }
    if a.0 >= 96 {
        return a;
    }
    // Thin the index in textured areas where prediction is cheaper.
    if a.0 == 0 && i & 3 != 0 && (g(nb.0) - g(nb.1)).abs() >= 5 {
        return a;
    }
    for pos in insert(index, p, i) {
        if pos == 0 {
            break;
        }
        let d = i + 1 - pos as usize;
        if d == a.1 || d == 1 || d == w || d == frame || !prefix(d) {
            continue;
        }
        // A candidate must improve the current span.
        if i + a.0 >= n || (a.0 >= 4 && p.pixel(i + a.0) != p.pixel(i + a.0 - d)) {
            continue;
        }
        let l = len(d);
        if l < 4 || l <= a.0 {
            continue;
        }
        if let Some(k) = h.recent.iter().position(|&v| v == d) {
            a = (l, d, 7, k);
        } else if l >= a.0 + 3 {
            if d % frame == 0 {
                a = (l, d, 6, d / frame - 2);
            } else if l >= 6 || d <= w * 8 || nb.0 != nb.1 {
                a = (l, d, 8, 0);
            }
        }
        if l >= 256 {
            break;
        }
    }
    a
}
pub(super) fn encode(p: &[u8], w: usize, height: usize, rows: usize) -> Option<(Vec<u8>, Stats)> {
    encode_pixels(p, w, height, rows)
}
/// App windows and web pages: SCH1 made all 15 such recordings larger than SCX7, by 3 to 51%. None has over 2,000
/// colours; full desktops, which SCH1 makes smaller, have over 10,000. Below 256x256 pixels the limit is lower.
/// Looks at the first, middle and last frame.
fn few_colours(p: impl Pixels, frame: usize) -> bool {
    let limit = (frame / 16).min(4096);
    let mut seen = vec![0u64; 1 << 18];
    let (mut n, mut last) = (0, u32::MAX);
    let frames = p.count() / frame;
    for i in [0, frames / 2, frames - 1].into_iter().flat_map(|f| f * frame..(f + 1) * frame) {
        let c = p.pixel(i);
        if c != last {
            last = c;
            let (word, bit) = (&mut seen[c as usize >> 6], 1 << (c & 63));
            n += (*word & bit == 0) as usize;
            *word |= bit;
            if n > limit {
                return false;
            }
        }
    }
    true
}

fn encode_pixels(p: impl Pixels, w: usize, height: usize, rows: usize) -> Option<(Vec<u8>, Stats)> {
    if few_colours(p, w * rows) {
        return None;
    }
    let mut out = Write {
        syms: Vec::new(),
        counts: vec![[0; 64]; NT],
        bits: BitWriter::default(),
    };
    let mut h = History::default();
    let mut index = vec![[0; 4]; 1 << 17];
    let mut st = Stats::default();
    let n = w * height;
    let mut i = 0;
    let mut last = 0;
    while i < n {
        if out.syms.len() >= LIMIT {
            return None;
        }
        let nb = Near::read(p, i, w);
        let (l, d, t, r) = choose(&mut index, p, i, w, w * rows, &h, nb);
        out.put(nb.ctx(last), t);
        last = label(t);
        if t == 0 {
            let v = p.pixel(i);
            let (pr, c) = nb.pred::<1>(0, 0);
            let eg = zig(wrap(g(v) - pr));
            out.put(c, eg);
            let (pr, c) = nb.pred::<0>(eg, 0);
            let er = zig(wrap(v as u8 as i32 - g(v) - pr));
            out.put(c, er);
            let (pr, c) = nb.pred::<2>(eg, er);
            out.put(c, zig(wrap((v >> 16) as i32 - g(v) - pr)));
            i += 1;
            st.literals += 1;
        } else {
            if t >= 3 {
                out.put(48 + t, l - 2);
            }
            if t == 6 || t == 7 {
                out.put(43 + t, r);
            }
            if t == 8 {
                let y = (d + w / 2) / w;
                out.put(57, y);
                out.put(58, zig(d as i32 - (y * w) as i32));
                st.far += 1;
            }
            h.update(t, d, r);
            if t != 5 && t != 6 {
                let mut k = i + 1;
                let step = if l >= 96 {
                    48
                } else if l >= 12 {
                    4
                } else {
                    1
                };
                while k < i + l && k + 3 <= n {
                    insert(&mut index, p, k);
                    k += step;
                }
            }
            i += l;
            st.matches += 1;
        }
    }
    Some((out.finish(w, height, rows), st))
}

pub(super) fn verify(data: &[u8], expected: &[u8], w: usize, h: usize) -> Result<(), String> {
    let (x, y, _) = dims(data)?;
    if (x, y) != (w, h) || expected.len() != 3 * w * h {
        return Err("verification geometry".into());
    }
    reconstruct::<true>(data, expected, true).map(|_| ())
}
/// `verify` = false skips the checksum, for fuzzing.
pub(super) fn decode(data: &[u8], verify: bool) -> Result<Image, String> {
    reconstruct::<false>(data, &[][..], verify)
}
fn reconstruct<const CHECK: bool>(data: &[u8], expected: impl Pixels, verify: bool) -> Result<Image, String> {
    let (w, height, rows) = dims(data)?;
    let n = w * height;
    let frame = w * rows;
    let (payload, sum) = data.split_at(data.len() - 4);
    if hash32(payload) != u32::from_le_bytes(sum.try_into().unwrap()) && verify {
        return Err("history checksum".into());
    }
    let mut rd = ByteReader::new(payload);
    rd.bytes(16)?;
    let mut tabs = Vec::new();
    for _ in 0..NT {
        let t = Table::read_opt(&mut rd, 64, false)?;
        if t.scale != SCALE {
            return Err("history precision".into());
        }
        tabs.push(t);
    }
    let flat = FlatTables::new(&tabs, SCALE)?;
    let m = rd.u32()? as usize;
    let codes = MultiDecoder::new(rd.bytes(m)?);
    let m = rd.u32()? as usize;
    let bits = BitReader::new(rd.bytes(m)?);
    if rd.pos != payload.len() {
        return Err("trailing history bytes".into());
    }
    let mut s = Read {
        codes,
        bits,
        flat,
        k: 0,
    };
    let mut h = History::default();
    let mut p = if CHECK {
        Vec::new()
    } else {
        Vec::with_capacity(n * 3)
    };
    let mut i = 0;
    let mut last = 0;
    while i < n {
        let nb = if CHECK {
            Near::read(expected, i, w)
        } else {
            Near::read(p.as_slice(), i, w)
        };
        let t = s.get(nb.ctx(last));
        last = label(t);
        if t == 0 {
            let (pr, c) = nb.pred::<1>(0, 0);
            let eg = s.get(c);
            let green = pr.wrapping_add(unzig(eg)) as u8;
            let (pr, c) = nb.pred::<0>(eg, 0);
            let er = s.get(c);
            let red = (green as i32 + pr).wrapping_add(unzig(er)) as u8;
            let (pr, c) = nb.pred::<2>(eg, er);
            let eb = s.get(c);
            if (eg | er | eb) > 255 {
                return Err("invalid residual".into());
            }
            let rgb = [red, green, (green as i32 + pr).wrapping_add(unzig(eb)) as u8];
            if CHECK {
                if expected.tail(i)[..3] != rgb {
                    return Err("literal mismatch".into());
                }
            } else {
                p.extend_from_slice(&rgb);
            }
            i += 1;
        } else {
            if t > 8 {
                return Err("invalid copy".into());
            }
            let l = if t < 3 { 1 } else { s.get(48 + t).saturating_add(2) };
            let r = if t == 6 || t == 7 { s.get(43 + t) } else { 0 };
            let d = match t {
                1 | 3 => 1,
                2 | 4 => w,
                5 => frame,
                6 if r.saturating_add(2) <= i / frame => (r + 2) * frame,
                7 if r < 12 => h.recent[r],
                8 => {
                    let y = s.get(57);
                    let x = unzig(s.get(58));
                    let d = (y as i64) * w as i64 + x as i64;
                    if d <= 0 || d > i as i64 {
                        return Err("bad distance".into());
                    }
                    d as usize
                }
                _ => return Err("history rank".into()),
            };
            if d == 0 || d > i || l > n - i || l > 65535 {
                return Err("invalid match".into());
            }
            h.update(t, d, r);
            if CHECK {
                // Prefix [0,i) is verified. Equality at distance d proves
                // the next l pixels by induction, including overlapping runs.
                if !expected.equal(i, i - d, l) {
                    return Err("copy mismatch".into());
                }
            } else {
                // Grow the initialized prefix. Each iteration can double
                // the source span for an overlapping periodic copy.
                let start = 3 * (i - d);
                let end = 3 * (i + l);
                if l <= d {
                    p.extend_from_within(start..start + 3 * l);
                } else if d == 1 && p[start] == p[start + 1] && p[start] == p[start + 2] {
                    p.resize(end, p[start]);
                }
                while p.len() < end {
                    let take = (end - p.len()).min(p.len() - start);
                    p.extend_from_within(start..start + take);
                }
            }
            i += l;
        }
        if s.codes.overrun || s.bits.overrun || s.k >= LIMIT + 4 {
            return Err("damaged entropy stream".into());
        }
    }
    if !s.codes.at_end() {
        return Err("damaged entropy stream".into());
    }
    Ok(Image {
        width: w,
        height,
        channels: 3,
        data: p,
    })
}

#[cfg(test)]
#[test]
fn check_each_kind_of_pixel() {
    let mut rgb = vec![0u8; 64 * 64 * 3];
    for (i, b) in rgb.iter_mut().enumerate() {
        *b = (i * 37 + i / 17) as u8;
    }
    let mut group = rgb.repeat(4);
    let (bytes, _) = encode(&group, 64, 256, 64).unwrap();
    verify(&bytes, &group, 64, 256).unwrap();
    for i in [0, 1, 3, 1024, 64 * 64 * 3 + 11, group.len() - 1] {
        group[i] ^= 1;
        assert!(verify(&bytes, &group, 64, 256).is_err());
        group[i] ^= 1;
    }
    assert_eq!(decode(&bytes, true).unwrap().data, group);
}
