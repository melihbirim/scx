//! SCH1: RGB blocks of a grouped sequence, coded as copies from earlier pixels and predicted literals.
//! Every later version must keep reading them (`h_*` in `tests/golden/hashes.txt`): a change to what they look
//! like needs a new magic.
use super::{
    bits::{
        hash32, hybrid_decode, hybrid_encode, hybrid_extra_bits, BitReader, BitWriter, ByteReader,
    },
    key,
    rans::{self, MultiEncoder, QuadDecoder, Table},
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
    reconstruct::<true>(&data, p, true, usize::MAX).ok()?;
    Some(data)
}
pub(super) const MAGIC: &[u8] = b"SCH1";
const LIMIT: usize = 32 << 20;
const NT: usize = 192;
const SCALE: u32 = rans::QUAD_SCALE;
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
    codes: QuadDecoder<'a>,
    bits: BitReader<'a>,
    k: usize,
}
impl Read<'_> {
    /// The next value; `codes.load()` once per four.
    #[inline(always)]
    fn get(&mut self, t: usize) -> usize {
        let v = self.lane(0, t);
        self.codes.turn();
        v
    }
    /// `lane(0)`, `lane(1)`, ... give the same values as calls of `get`; turn the lanes as often afterwards.
    #[inline(always)]
    fn lane(&mut self, j: usize, t: usize) -> usize {
        let v = self.codes.get(j, t) as u32;
        self.k += 1;
        if v < 16 {
            v as usize
        } else {
            large(&mut self.bits, v)
        }
    }
}
/// A value of 16 or more. Out of line: these are the rare ones, and the bit reader would take the loop's registers.
#[inline(never)]
fn large(bits: &mut BitReader, v: u32) -> usize {
    hybrid_decode(v, bits.get(hybrid_extra_bits(v))) as usize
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

/// A pixel, and its green, red minus green and blue minus green.
#[derive(Copy, Clone, Default)]
struct Colour {
    key: u32,
    g: i32,
    r: i32,
    b: i32,
}
impl Colour {
    #[inline(always)]
    fn of(key: u32) -> Self {
        let g = g(key);
        Self { key, g, r: (key & 255) as i32 - g, b: (key >> 16) as i32 - g }
    }
}
/// The pixels left, above and above left.
#[derive(Copy, Clone, Default)]
struct Near {
    l: Colour,
    u: Colour,
    d: Colour,
}
impl Near {
    #[inline(always)]
    fn read(p: impl Pixels, i: usize, w: usize) -> Self {
        let at = |d| Colour::of(if i >= d { p.pixel(i - d) } else { 0 });
        Self { l: at(1), u: at(w), d: at(w + 1) }
    }
    // Sums of comparisons, not branches: most outcomes are close to random.
    #[inline(always)]
    fn ctx(self, last: usize) -> usize {
        let Self { l, u, d } = self;
        let a = (l.g - d.g).abs() + (u.g - d.g).abs();
        let level = (a > 0) as usize + (a >= 12) as usize + (a >= 90) as usize;
        // 0: l is u. 1: one of them is d. 2: three colours.
        let edge = (l.key != u.key) as usize * (1 + ((l.key != d.key) & (u.key != d.key)) as usize);
        level + 4 * edge + 12 * last
    }
    // Reversible green, red-minus-green, blue-minus-green prediction.
    #[inline(always)]
    fn pred<const C: usize>(self, eg: usize, er: usize) -> (i32, usize) {
        let val = |c: Colour| [c.r, c.g, c.b][C];
        let d = val(self.d);
        let side = |c| if C == 1 { val(c) } else { d + wrap(val(c) - d) };
        let (l, u) = (side(self.l), side(self.u));
        let a = 31 - (((l - d).abs() + (u - d).abs() + 1) as u32).leading_zeros() as usize;
        let ctx = if C == 1 {
            // 0: l is u. 1: one of them is d. 2: both on one side of d. 3: d is between them.
            let apart = ((l != d) & (u != d)) as usize;
            60 + a + 9 * (l != u) as usize * (1 + apart * (1 + ((l > d) != (u > d)) as usize))
        } else {
            let base = if C == 0 { 96 } else { 128 + 32 * (er != 0) as usize };
            base + a.min(7) + 8 * ((eg > 0) as usize + (eg >= 6) as usize + (eg >= 38) as usize)
        };
        ((l + u - d).max(l.min(u)).min(l.max(u)), ctx)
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
        // The usual shift has a fixed size.
        if t == 8 {
            self.recent.copy_within(..11, 1);
            self.recent[0] = d;
        } else if t == 7 && r > 0 {
            self.recent.copy_within(..r, 1);
            self.recent[0] = d;
        }
    }
}
#[cfg(feature = "seek-experiments")]
thread_local! {
    /// For measurements: false keeps every copy within one frame's distance.
    pub(super) static FAR: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}
fn far() -> bool {
    #[cfg(feature = "seek-experiments")]
    return FAR.get();
    #[cfg(not(feature = "seek-experiments"))]
    true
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
    far: bool,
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
    if i > 0 && v == nb.l.key {
        let l = len(1);
        if l >= a.0 {
            a = (l, 1, if l == 1 { 1 } else { 3 }, 0);
        }
    }
    if i >= w && v == nb.u.key {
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
        if !prefix(d) || (d > frame && !far) {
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
    if i >= 2 * frame && a.0 < 96 && far {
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
    if a.0 == 0 && i & 3 != 0 && (nb.l.g - nb.u.g).abs() >= 5 {
        return a;
    }
    for pos in insert(index, p, i) {
        if pos == 0 {
            break;
        }
        let d = i + 1 - pos as usize;
        if d == a.1 || d == 1 || d == w || d == frame || !prefix(d) || (d > frame && !far) {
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
            } else if l >= 6 || d <= w * 8 || nb.l.key != nb.u.key {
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
    let n = w * height;
    let mut out = Write {
        syms: Vec::with_capacity((LIMIT + 5).min(4 * n)), // it never grows, see decode_body
        counts: vec![[0; 64]; NT],
        bits: BitWriter::default(),
    };
    let mut h = History::default();
    let mut index = vec![[0; 4]; 1 << 17];
    let far = far();
    let mut st = Stats::default();
    let mut i = 0;
    let mut last = 0;
    while i < n {
        if out.syms.len() >= LIMIT {
            return None;
        }
        let nb = Near::read(p, i, w);
        let (l, d, t, r) = choose(&mut index, p, i, w, w * rows, &h, nb, far);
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
    reconstruct::<true>(data, expected, true, usize::MAX).map(|_| ())
}
/// `verify` = false skips the checksum, for fuzzing.
pub(super) fn decode(data: &[u8], verify: bool) -> Result<Image, String> {
    reconstruct::<false>(data, &[][..], verify, usize::MAX)
}
/// The first `frames` frames of the block, as one image.
#[cfg(feature = "seek-experiments")]
pub(super) fn decode_first(data: &[u8], frames: usize) -> Result<Image, String> {
    reconstruct::<false>(data, &[][..], true, frames)
}
/// The block's size and its streams, after the checksum.
fn open(data: &[u8], verify: bool) -> Result<(usize, usize, usize, Read<'_>), String> {
    let (w, height, rows) = dims(data)?;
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
    let m = rd.u32()? as usize;
    let codes = QuadDecoder::new(rd.bytes(m)?, &tabs)?;
    let m = rd.u32()? as usize;
    let bits = BitReader::new(rd.bytes(m)?);
    if rd.pos != payload.len() {
        return Err("trailing history bytes".into());
    }
    Ok((w, height, rows, Read { codes, bits, k: 0 }))
}
/// `frames` below the block's count stops there: nothing after it is decoded or checked.
fn reconstruct<const CHECK: bool>(data: &[u8], expected: impl Pixels, verify: bool, frames: usize) -> Result<Image, String> {
    let (w, height, rows, mut s) = open(data, verify)?;
    let all = w * height;
    let frame = w * rows;
    let height = height.min(rows.saturating_mul(frames.max(1)));
    let n = w * height;
    let mut h = History::default();
    let mut p: Vec<u8> = Vec::with_capacity(if CHECK { 0 } else { n * 3 });
    let mut room = 0; // up to this pixel, `p` has space for a short copy
    let mut i = 0;
    let mut last = 0;
    let mut nb = Near::default();
    while i < n {
        if !CHECK && i >= room {
            // In small steps, so that the zeroing stays in the cache.
            p.resize((3 * i + 4096).min(3 * n), 0);
            room = if p.len() == 3 * n { n } else { p.len() / 3 - 16 };
        }
        s.codes.load();
        let t = s.lane(0, nb.ctx(last));
        if t < 3 {
            let px = if t == 0 {
                last = 0;
                let (pr, c) = nb.pred::<1>(0, 0);
                let eg = s.lane(1, c);
                let g = (pr.wrapping_add(unzig(eg)) & 255) as i32;
                let (pr, c) = nb.pred::<0>(eg, 0);
                let er = s.lane(2, c);
                let r = (g + pr).wrapping_add(unzig(er)) & 255;
                let (pr, c) = nb.pred::<2>(eg, er);
                let eb = s.lane(3, c);
                let b = (g + pr).wrapping_add(unzig(eb)) & 255;
                if (eg | er | eb) > 255 {
                    return Err("invalid residual".into());
                }
                Colour { key: (r | g << 8 | b << 16) as u32, g, r: r - g, b: b - g }
            } else {
                last = 1;
                s.codes.turn();
                if i < if t == 1 { 1 } else { w } {
                    return Err("invalid match".into());
                }
                if t == 1 { nb.l } else { nb.u }
            };
            if CHECK {
                if expected.pixel(i) != px.key {
                    return Err("pixel mismatch".into());
                }
            } else {
                p[3 * i..3 * i + 3].copy_from_slice(&px.key.to_le_bytes()[..3]);
            }
            i += 1;
            // The next pixel's neighbours: two are at hand. Reading back what was just written is slow.
            let above = match i.checked_sub(w) {
                Some(j) if CHECK => expected.pixel(j),
                Some(j) => p.as_slice().pixel(j),
                None => 0,
            };
            nb = Near { l: px, u: Colour::of(above), d: nb.u };
        } else {
            if t > 8 {
                return Err("invalid copy".into());
            }
            last = label(t);
            s.codes.turn();
            let l = s.get(48 + t).saturating_add(2);
            let r = if t == 6 || t == 7 { s.get(43 + t) } else { 0 };
            let d = match t {
                3 => 1,
                4 => w,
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
            if d == 0 || d > i || l > all - i || l > 65535 {
                return Err("invalid match".into());
            }
            let l = l.min(n - i); // a copy can run into the frames that are not asked for
            h.update(t, d, r);
            if CHECK {
                // Prefix [0,i) is verified. Equality at distance d proves
                // the next l pixels by induction, including overlapping runs.
                if !expected.equal(i, i - d, l) {
                    return Err("copy mismatch".into());
                }
            } else {
                let (from, to, end) = (3 * (i - d), 3 * i, 3 * (i + l));
                if l <= 16 && (d >= 16 || t == 3) && to + 48 <= p.len() {
                    // Most copies are short. A fixed size is faster; what is too much gets overwritten.
                    let mut px = [0u8; 48];
                    if t == 3 {
                        for x in px.chunks_exact_mut(3) {
                            x.copy_from_slice(&nb.l.key.to_le_bytes()[..3]);
                        }
                    } else {
                        px.copy_from_slice(&p[from..from + 48]);
                    }
                    p[to..to + 48].copy_from_slice(&px);
                } else if l <= d && end <= p.len() {
                    p.copy_within(from..from + 3 * l, to);
                } else {
                    // Each iteration can double the source span for an
                    // overlapping periodic copy.
                    p.truncate(to);
                    while p.len() < end {
                        let take = (end - p.len()).min(p.len() - from);
                        p.extend_from_within(from..from + take);
                    }
                    room = 0;
                }
            }
            i += l;
            if i < n {
                nb = if CHECK { Near::read(expected, i, w) } else { Near::read(p.as_slice(), i, w) };
            }
        }
        if !s.codes.ok() || s.bits.overrun || s.k >= LIMIT + 4 {
            return Err("damaged entropy stream".into());
        }
    }
    if n == all && !s.codes.at_end() {
        return Err("damaged entropy stream".into());
    }
    Ok(Image {
        width: w,
        height,
        channels: 3,
        data: p,
    })
}

/// Why a `Seeker` stopped.
pub(super) enum Stop {
    /// The block is sound, but this reader cannot go on: decode the whole block instead.
    Far,
    Bad(String),
}
impl From<&str> for Stop {
    fn from(e: &str) -> Self {
        Stop::Bad(e.into())
    }
}
/// What a frame replaced in the frame before it: with it, a frame becomes its neighbour and back.
#[derive(Default)]
struct Log {
    /// first pixel, pixels, byte offset in `px`; in pixel order
    spans: Vec<[u32; 3]>,
    px: Vec<u8>,
    /// where the last span ends
    end: usize,
}
impl Log {
    /// Before pixels `j..j + n` of `p` are written. Called in rising order of `j`, so `end`, the end of the
    /// last span, tells whether there is anything to do. Saves `AHEAD` pixels at least: a pixel that follows
    /// a new one is mostly new too, and one that is not is saved as what it stays.
    #[inline(always)]
    fn save(&mut self, p: &[u8], j: usize, n: usize, frame: usize) {
        if j + n > self.end {
            self.save_from(p, j.max(self.end), (j + n).max(j + Self::AHEAD).min(frame));
        }
    }
    #[inline(never)]
    fn save_from(&mut self, p: &[u8], a: usize, b: usize) {
        match self.spans.last_mut() {
            Some(s) if self.end == a => s[1] += (b - a) as u32,
            _ => self.spans.push([a as u32, (b - a) as u32, self.px.len() as u32]),
        }
        self.px.extend_from_slice(&p[3 * a..3 * b]);
        self.end = b;
    }
    const AHEAD: usize = 32;
}
/// Reads single frames of a block without building the block: one frame of memory, written over by the next
/// frame. A pixel that a frame copies from the same place one frame up is already there, so it costs nothing.
/// The frames must be asked for in rising order unless `keep` is set; then the reader also holds what each
/// frame replaced (`Log`), can go back, and can follow copies from further up than one frame.
pub(super) struct Seeker<'a> {
    s: Read<'a>,
    h: History,
    w: usize,
    frame: usize,
    frames: usize,
    /// The frame `view`; the pixel that a copy starts with can be read four bytes wide.
    p: Vec<u8>,
    done: usize,
    view: usize,
    last: usize,
    nb: Near,
    /// distance and pixels left of a copy that ran into the next frame
    rest: (usize, usize),
    keep: bool,
    logs: Vec<Log>,
    tmp: Vec<u8>,
    todo: Vec<(usize, usize, usize, usize)>,
    /// steps spent on looking up old pixels; a damaged block must not make this reader slower than a full decode
    work: usize,
}
impl<'a> Seeker<'a> {
    pub(super) fn new(data: &'a [u8], verify: bool, keep: bool) -> Result<Self, String> {
        let (w, height, rows, s) = open(data, verify)?;
        Ok(Seeker {
            s,
            h: History::default(),
            w,
            frame: w * rows,
            frames: height / rows,
            p: vec![0; 3 * w * rows + 1],
            done: 0,
            view: 0,
            last: 0,
            nb: Near::default(),
            rest: (0, 0),
            keep,
            logs: Vec::new(),
            tmp: Vec::new(),
            todo: Vec::new(),
            work: 0,
        })
    }
    /// Bytes held besides the block: the frame and the logs.
    #[cfg(feature = "seek-experiments")]
    pub(super) fn held(&self) -> usize {
        self.p.len() + self.logs.iter().map(|l| l.px.len() + 12 * l.spans.len()).sum::<usize>()
    }
    /// The frame last asked for.
    pub(super) fn pixels(&self) -> &[u8] {
        &self.p[..3 * self.frame]
    }
    /// Frame `k`. After an error the reader is of no more use.
    pub(super) fn frame(&mut self, k: usize) -> Result<&[u8], Stop> {
        if k >= self.frames {
            return Err("frame index out of range".into());
        }
        if k >= self.done {
            self.show(self.done.saturating_sub(1))?;
            while self.done <= k {
                self.step()?;
            }
        }
        self.show(k)?;
        Ok(self.pixels())
    }
    fn show(&mut self, k: usize) -> Result<(), Stop> {
        if k != self.view && !self.keep {
            return Err(Stop::Far);
        }
        while self.view > k {
            self.swap(self.view);
            self.view -= 1;
        }
        while self.view < k {
            self.view += 1;
            self.swap(self.view);
        }
        Ok(())
    }
    fn swap(&mut self, f: usize) {
        let log = &mut self.logs[f];
        for &[j, n, at] in &log.spans {
            let (j, n, at) = (3 * j as usize, 3 * n as usize, at as usize);
            self.p[j..j + n].swap_with_slice(&mut log.px[at..at + n]);
        }
    }
    /// Decode the next frame over the one before it.
    fn step(&mut self) -> Result<(), Stop> {
        // Each field on its own: the loop keeps them in registers, and a copy can borrow some of them.
        let Seeker { s, h, p, logs, tmp, todo, work, .. } = self;
        let (w, frame, f) = (self.w, self.frame, self.done);
        let (base, n) = (f * frame, self.frames * frame);
        let keep = self.keep && f > 0;
        let p = &mut p[..];
        let mut log = Log::default();
        let mut copy = |p: &mut [u8], log: &mut Log, j: usize, d: usize, m: usize| -> Result<(), Stop> {
            if d == frame {
                return Ok(()); // the same place one frame up: it is there
            }
            if keep {
                log.save(p, j, m, frame);
            }
            if d < frame {
                copy_near(p, frame, j, d, m);
                return Ok(());
            }
            if !keep {
                return Err(Stop::Far);
            }
            logs.push(std::mem::take(log));
            let r = copy_far(p, logs, tmp, todo, work, n, frame, j, d, m);
            *log = logs.pop().unwrap();
            r
        };
        let mut j = 0;
        if self.rest.1 > 0 {
            let (d, l) = self.rest;
            j = l.min(frame);
            copy(p, &mut log, 0, d, j)?;
            self.rest.1 = l - j;
            if self.rest.1 == 0 {
                self.nb = near(p, frame, w, j % frame);
            }
        }
        let mut nb = self.nb;
        let mut last = self.last;
        while j < frame {
            let i = base + j;
            s.codes.load();
            let t = s.lane(0, nb.ctx(last));
            if t < 3 {
                let px = if t == 0 {
                    last = 0;
                    let (pr, c) = nb.pred::<1>(0, 0);
                    let eg = s.lane(1, c);
                    let g = (pr.wrapping_add(unzig(eg)) & 255) as i32;
                    let (pr, c) = nb.pred::<0>(eg, 0);
                    let er = s.lane(2, c);
                    let r = (g + pr).wrapping_add(unzig(er)) & 255;
                    let (pr, c) = nb.pred::<2>(eg, er);
                    let eb = s.lane(3, c);
                    let b = (g + pr).wrapping_add(unzig(eb)) & 255;
                    if (eg | er | eb) > 255 {
                        return Err("invalid residual".into());
                    }
                    Colour { key: (r | g << 8 | b << 16) as u32, g, r: r - g, b: b - g }
                } else {
                    last = 1;
                    s.codes.turn();
                    if i < if t == 1 { 1 } else { w } {
                        return Err("invalid match".into());
                    }
                    if t == 1 { nb.l } else { nb.u }
                };
                if keep {
                    log.save(p, j, 1, frame);
                }
                p[3 * j..3 * j + 3].copy_from_slice(&px.key.to_le_bytes()[..3]);
                j += 1;
                let above = (&*p).pixel(if j >= w { j - w } else { j + frame - w });
                nb = Near { l: px, u: Colour::of(above), d: nb.u };
            } else {
                if t > 8 {
                    return Err("invalid copy".into());
                }
                last = label(t);
                s.codes.turn();
                let l = s.get(48 + t).saturating_add(2);
                let r = if t == 6 || t == 7 { s.get(43 + t) } else { 0 };
                let d = match t {
                    3 => 1,
                    4 => w,
                    5 => frame,
                    6 if r.saturating_add(2) <= f => (r + 2) * frame,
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
                let m = l.min(frame - j);
                copy(p, &mut log, j, d, m)?;
                self.rest = (d, l - m);
                j += m;
                if l == m {
                    nb = near(p, frame, w, j % frame);
                }
            }
            if !s.codes.ok() || s.bits.overrun || s.k >= LIMIT + 4 {
                return Err("damaged entropy stream".into());
            }
        }
        drop(copy);
        logs.push(log);
        (self.nb, self.last) = (nb, last);
        self.done += 1;
        self.view = f;
        if self.done == self.frames && !self.s.codes.at_end() {
            return Err("damaged entropy stream".into());
        }
        Ok(())
    }
}
/// The pixels left, above and above left of pixel `j` of the frame being decoded. Before `j`, `p` holds this
/// frame; from `j` on the frame before it, or zeros in the first frame, as before the start of the block.
#[inline(always)]
fn near(p: &[u8], frame: usize, w: usize, j: usize) -> Near {
    let at = |d: usize| Colour::of(p.pixel(if j >= d { j - d } else { j + frame - d }));
    Near { l: at(1), u: at(w), d: at(w + 1) }
}
/// Pixels `j..j + m` of the frame in `p` from `d` pixels back, `d` below a frame. They end with the frame.
#[inline(always)]
fn copy_near(p: &mut [u8], frame: usize, mut j: usize, d: usize, mut m: usize) {
    if j < d {
        // From the frame before: its place is further on, and not written yet.
        let (from, c) = (j + frame - d, m.min(d - j));
        p.copy_within(3 * from..3 * (from + c), 3 * j);
        j += c;
        m -= c;
    }
    if m > 0 {
        // From this frame. A copy longer than its distance repeats what it wrote.
        let mut have = m.min(d);
        p.copy_within(3 * (j - d)..3 * (j - d + have), 3 * j);
        while have < m {
            let c = have.min(m - have);
            p.copy_within(3 * j..3 * (j + c), 3 * (j + have));
            have += c;
        }
    }
}
/// The same from more than one frame back: those pixels are in `p` unless a later frame replaced them, and
/// then in the log of the first frame that did. `logs` are those of the frames up to the one being decoded.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn copy_far(
    p: &mut [u8],
    logs: &[Log],
    tmp: &mut Vec<u8>,
    todo: &mut Vec<(usize, usize, usize, usize)>,
    work: &mut usize,
    limit: usize,
    frame: usize,
    j: usize,
    d: usize,
    m: usize,
) -> Result<(), Stop> {
    let f = logs.len() - 1;
    let from = f * frame + j - d;
    tmp.clear();
    tmp.resize(3 * m, 0);
    // (the first frame whose log to look in, pixels a..b of a frame, their place in `tmp`)
    let (k, a) = (from / frame, from % frame);
    let c = m.min(frame - a);
    todo.push((k + 1, a, a + c, 0));
    if c < m {
        todo.push((k + 2, 0, m - c, c));
    }
    while let Some((mut k, a, b, o)) = todo.pop() {
        loop {
            *work += 1;
            if *work > limit {
                todo.clear();
                return Err(Stop::Far);
            }
            if k > f {
                tmp[3 * o..3 * (o + b - a)].copy_from_slice(&p[3 * a..3 * b]);
                break;
            }
            let log = &logs[k];
            let x = log.spans.partition_point(|s| (s[0] + s[1]) as usize <= a);
            if x == log.spans.len() || log.spans[x][0] as usize >= b {
                k += 1;
                continue;
            }
            let [s, len, at] = log.spans[x].map(|v| v as usize);
            let (lo, hi) = (a.max(s), b.min(s + len));
            let (src, dst) = (at + 3 * (lo - s), 3 * (o + lo - a));
            tmp[dst..dst + 3 * (hi - lo)].copy_from_slice(&log.px[src..src + 3 * (hi - lo)]);
            if s > a {
                todo.push((k + 1, a, s, o));
            }
            if hi < b {
                todo.push((k, hi, b, o + hi - a));
            }
            break;
        }
    }
    p[3 * j..3 * (j + m)].copy_from_slice(tmp);
    Ok(())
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

/// Six 64x64 frames: A, A with a patch, B, A again (a copy from three frames up), B moved by a row and
/// three pixels (a copy from further than one frame), and that once more.
#[cfg(test)]
fn test_frames() -> Vec<u8> {
    let size = 64 * 64 * 3;
    let noise = |seed: usize| -> Vec<u8> { (0..size).map(|i| ((i * 2654435761 + seed * 40503) >> 7) as u8).collect() };
    let (a, b) = (noise(1), noise(2));
    let mut a2 = a.clone();
    a2[3000..3300].fill(9);
    let mut moved = b.clone();
    moved.rotate_right(3 * 67);
    [a.clone(), a2, b, a, moved.clone(), moved].concat()
}

#[cfg(test)]
#[test]
fn single_frames_in_any_order() {
    let group = test_frames();
    let (bytes, _) = encode(&group, 64, 6 * 64, 64).unwrap();
    let frame = |k: usize| &group[k * 64 * 64 * 3..(k + 1) * 64 * 64 * 3];
    let mut s = Seeker::new(&bytes, true, true).unwrap();
    for k in [3, 3, 0, 5, 1, 4, 2, 5, 0, 1, 2, 3, 4, 5, 4, 3, 2, 1, 0] {
        assert!(s.frame(k).ok().unwrap() == frame(k), "frame {k}");
    }
    assert!(s.work > 0, "no copy from further up than one frame: the test frames no longer test it");
    assert!(s.frame(6).is_err());
    // Without logs: rising order only, and not past a copy from further up.
    let mut s = Seeker::new(&bytes, true, false).unwrap();
    assert!(s.frame(1).ok().unwrap() == frame(1));
    assert!(matches!(s.frame(0), Err(Stop::Far)));
    let mut s = Seeker::new(&bytes, true, false).unwrap();
    assert!(matches!(s.frame(5), Err(Stop::Far)));
    // The first frames of the block, decoded the old way.
    for k in 1..=6 {
        assert!(reconstruct::<false>(&bytes, &[][..], true, k).unwrap().data == group[..k * 64 * 64 * 3]);
    }
}

/// A damaged block (checksum not looked at) gives the pixels the whole-block decoder gives, or an error
/// where that gives one: never a panic, never other pixels.
#[cfg(test)]
#[test]
fn damaged_blocks_read_like_the_whole_block() {
    let group = test_frames();
    let (bytes, _) = encode(&group, 64, 6 * 64, 64).unwrap();
    let size = 64 * 64 * 3;
    let mut x = 12345u64;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x as usize
    };
    let (mut same, mut refused) = (0, 0);
    for _ in 0..3000 {
        let mut bad = bytes.clone();
        for _ in 0..1 + next() % 3 {
            let at = next() % bad.len();
            bad[at] ^= 1 << (next() % 8);
        }
        let whole = decode(&bad, false);
        let Ok(mut s) = Seeker::new(&bad, false, true) else {
            assert!(whole.is_err());
            continue;
        };
        let mut far = false;
        for k in [5, 2, 0, 4] {
            match (s.frame(k), &whole) {
                (Ok(px), Ok(img)) => {
                    assert!(px == &img.data[k * size..(k + 1) * size]);
                    same += 1;
                }
                (Err(Stop::Far), _) => far = true,
                (Err(Stop::Bad(_)), w) => {
                    assert!(w.is_err());
                    refused += 1;
                }
                (Ok(_), Err(_)) => panic!("read a frame of a block that does not decode"),
            }
            if far || whole.is_err() {
                break;
            }
        }
    }
    assert!(same > 100 && refused > 100, "{same} {refused}");
}
