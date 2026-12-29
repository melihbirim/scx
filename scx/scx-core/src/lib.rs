//! SCX: fast lossless codec for screenshots and UI images (prototype M1).
//!
//! Bitstream v5 (little endian):
//! ```text
//! "SCX7" | u32 width | u32 height | u8 channels(1-4) | u8 tile_log2 | u8 band_log2
//! u8 photo_mode (0 = context rANS, 1 = fast static prefix codes)
//! u32 G | u32 L (palette ranks < L are rANS symbols, ranks >= L are escapes with raw bits) |
//! G x palette entry (channels bytes each, frequency rank order)
//! photo tile bitmap (ceil(ntiles/8) bytes)
//! tables: S[2] D DY DX, then PH[144] (mode 0) or 3 x 16 bytes of code-length nibbles (mode 1)
//! u32 checksum of everything above
//! per LZ band (2^band_log2 rows): S D DY DX (rANS) | RAWL (bits)   (u32 len + bytes each) | u32 checksum
//! per photo tile, mode 0: rANS, raw0, raw1, raw2 | u32 checksum;  mode 1: bits Y, Co, Cg | u32 checksum
//! ```
//! Pixels are coded natively with all their channels (an LZ symbol is a whole pixel). Photo tiles are
//! coded as RGB (gray: R=G=B) and are only used where alpha is 255 throughout the tile.
//! Decode order: photo tiles (parallel), then LZ bands entropy-decoded in parallel into operations
//! (the S context is "previous token was a literal", so no pixels are needed), then the operations run
//! in raster order. Matches may reach anywhere earlier in the image, across bands and photo pixels.

pub mod archive;
pub mod bits;
pub mod packet;
mod fastphoto;
mod photo;
mod predictive;
pub mod rans;
pub mod seq;

use std::borrow::Cow;

use bits::{hash32, hybrid_decode, hybrid_encode, hybrid_extra_bits, BitReader, BitWriter, ByteReader};
use photo::{TileRect, PH_ALPHA, PH_CTX, PH_TABLES};
use rans::{pick_scale, Decoder, Encoder, Table};

const MAGIC: &[u8; 4] = b"SCX7";
const LITN_MAX: usize = 4095;
const D_ALPHA: usize = 7; // 0 left, 1 up, 2..5 recent, 6 far
const DY_ESC: usize = 2047;
const DX_ESC: usize = 4095;
const MAX_LEN: usize = 65535;
const HASH_BITS: u32 = 17;
/// rawq entry: value | nbits << 24 (value < 2^24). Only bits that matches carry (extra length bits,
/// distance escapes); literal escape bits are added when the palette is known.
/// S symbol entry: context in bit 15; before the palette is known, S_LIT = literal, S_MATCH | token = match.
const S_CTX: u16 = 0x8000;
const S_LIT: u16 = 0x7FFF;
const S_MATCH: u16 = 0x4000;
const S_SCALE_MAX: u32 = 15;
const PH_SCALE: u32 = 10;

#[derive(Clone, Debug)]
pub struct Options {
    /// Hash-chain search depth (0 = only left/up/recent matches).
    pub depth: u32,
    /// Enable photo tiles.
    pub photo: bool,
    pub tile_log2: u8,
    /// Photo classifier: min % of pixels unlike left and up, min distinct colours as % of pixels.
    pub novel_pct: usize,
    pub col_pct: usize,
    /// Skip the hash search when a left/up/recent match is already this long.
    pub good_len: usize,
    /// Worker threads (output is identical for any value).
    pub threads: usize,
    /// Rows per LZ band = 2^band_log2 (bands decode in parallel; >= 16 means one band).
    pub band_log2: u8,
    /// Code photo tiles with the fast static-prefix coder instead of context rANS (level 0).
    pub fast_photo: bool,
    /// Photo classifier samples every class_step-th row of a tile.
    pub class_step: usize,
    /// Only every link_step-th position (power of two) goes into the match index; searches at other
    /// positions use the next indexed position's chain, shifted back. 0 or 1 = every position.
    /// Saves index memory but costs size: step 2 on gray text +11-15%.
    pub link_step: usize,
    /// Rows per frame when the image is a stack of screenshots of one size (`seq` group mode), so
    /// the encoder looks for unchanged content in the frames above. 0 = not a stack. Encoder only.
    pub frame_rows: usize,
}

impl Options {
    /// Effort level 0 (fastest) to 9 (smallest); 5 is the default. Every level uses the same decoder.
    pub fn level(l: u32) -> Options {
        let d = Options::default();
        let (depth, good_len) = match l.min(9) {
            0 => (0, 256),
            1 => (2, 64),
            2 => (4, 128),
            3 => (8, 256),
            4 => (12, 256),
            5 => (16, 256),
            6 => (32, 512),
            7 => (64, 1024),
            8 => (128, 4096),
            _ => (512, 65535),
        };
        if l == 0 {
            return Options { depth, good_len, fast_photo: true, class_step: 8, band_log2: 7, ..d };
        }
        Options { depth, good_len, ..d }
    }
}

impl Default for Options {
    fn default() -> Self {
        Options { depth: 16, photo: true, tile_log2: 7, novel_pct: 10, col_pct: 6, good_len: 256, threads: 1, band_log2: 9, fast_photo: false, class_step: 2, link_step: 0, frame_rows: 0 }
    }
}

#[derive(Debug, Default, Clone)]
pub struct Stats {
    pub colors: usize,
    pub photo_tiles: usize,
    pub tiles: usize,
    pub literals: usize,
    pub matches: usize,
    pub far: usize,
}

// ---------------------------------------------------------------- colour map
struct ColorMap {
    keys: Vec<u64>,
    vals: Vec<u32>,
    len: usize,
}
const EMPTY: u64 = u64::MAX;
impl ColorMap {
    fn new() -> Self {
        ColorMap { keys: vec![EMPTY; 1024], vals: vec![0; 1024], len: 0 }
    }
    #[inline]
    fn slot(&self, k: u32) -> usize {
        let mask = self.keys.len() - 1;
        let mut h = (k.wrapping_mul(0x9E37_79B1) as usize ^ (k as usize >> 7)) & mask;
        let k = k as u64;
        loop {
            let kk = self.keys[h];
            if kk == k || kk == EMPTY {
                return h;
            }
            h = (h + 1) & mask;
        }
    }
    #[inline]
    fn add(&mut self, k: u32) {
        let h = self.slot(k);
        if self.keys[h] == EMPTY {
            self.keys[h] = k as u64;
            self.len += 1;
            if self.len * 2 > self.keys.len() {
                self.grow();
            }
            let h = self.slot(k);
            self.vals[h] += 1;
        } else {
            self.vals[h] += 1;
        }
    }
    fn grow(&mut self) {
        let old_k = std::mem::take(&mut self.keys);
        let old_v = std::mem::take(&mut self.vals);
        self.keys = vec![EMPTY; old_k.len() * 2];
        self.vals = vec![0; old_k.len() * 2];
        for (k, v) in old_k.into_iter().zip(old_v) {
            if k != EMPTY {
                let h = self.slot(k as u32);
                self.keys[h] = k;
                self.vals[h] = v;
            }
        }
    }
    #[inline]
    fn get(&self, k: u32) -> u32 {
        self.vals[self.slot(k)]
    }
    fn set(&mut self, k: u32, v: u32) {
        let h = self.slot(k);
        self.vals[h] = v;
    }
}

// ---------------------------------------------------------------- helpers
/// Ordered parallel map over 0..n with a work-stealing counter (std threads only).
// Profiling clock (SCX_PROF): browsers' WebAssembly has no clock in std, so it reads zero there.
#[cfg(not(target_arch = "wasm32"))]
fn tick() -> std::time::Instant {
    std::time::Instant::now()
}
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy)]
struct Tick;
#[cfg(target_arch = "wasm32")]
impl Tick {
    fn elapsed(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
}
#[cfg(target_arch = "wasm32")]
fn tick() -> Tick {
    Tick
}

fn par_map<T: Send, F: Fn(usize) -> T + Sync>(n: usize, threads: usize, f: F) -> Vec<T> {
    if threads <= 1 || n <= 1 {
        return (0..n).map(f).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut out: Vec<Option<T>> = (0..n).map(|_| None).collect();
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads.min(n))
            .map(|_| {
                s.spawn(|| {
                    let mut v = Vec::new();
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if i >= n {
                            break;
                        }
                        v.push((i, f(i)));
                    }
                    v
                })
            })
            .collect();
        for h in hs {
            for (i, t) in h.join().expect("worker panicked") {
                out[i] = Some(t);
            }
        }
    });
    out.into_iter().map(|x| x.expect("missing result")).collect()
}

/// Photo pixel mask as a bitset (empty = no photo pixels).
#[derive(Default)]
pub(crate) struct Mask {
    bits: Vec<u64>,
}
impl Mask {
    fn new(n: usize) -> Mask {
        Mask { bits: vec![0; n.div_ceil(64)] }
    }
    #[inline(always)]
    fn get(&self, i: usize) -> bool {
        !self.bits.is_empty() && (self.bits[i >> 6] >> (i & 63)) & 1 == 1
    }
    fn is_empty(&self) -> bool {
        self.bits.is_empty()
    }
    fn set_rect(&mut self, w: usize, r: &TileRect) {
        for y in r.y0..r.y0 + r.th {
            for i in y * w + r.x0..y * w + r.x0 + r.tw {
                self.bits[i >> 6] |= 1 << (i & 63);
            }
        }
    }
}

/// Output buffer shared by photo-tile workers. Each tile writes only its own rectangle, and tile
/// rectangles are disjoint, so concurrent writes never overlap.
struct SharedOut {
    ptr: *mut u8,
    len: usize,
}
unsafe impl Sync for SharedOut {}
impl SharedOut {
    fn write(&self, off: usize, src: &[u8]) {
        assert!(off + src.len() <= self.len);
        // SAFETY: in bounds (checked above); callers write disjoint ranges (one tile rectangle each).
        unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), self.ptr.add(off), src.len()) }
    }
}

/// Encoder view of interleaved pixels with pw (1..4) bytes each.
pub(crate) struct Pix<'a> {
    pub rgb: &'a [u8],
    pub pw: usize,
}
const KMASK: [u32; 5] = [0, 0xFF, 0xFFFF, 0xFF_FFFF, u32::MAX];
impl Pix<'_> {
    /// Pixel key: its pw bytes, little endian (one unaligned load).
    #[inline(always)]
    pub fn k(&self, i: usize) -> u32 {
        let o = self.pw * i;
        if let Some(b) = self.rgb.get(o..o + 4) {
            u32::from_le_bytes(b.try_into().unwrap()) & KMASK[self.pw]
        } else {
            (0..self.pw).fold(0, |a, c| a | (self.rgb[o + c] as u32) << (8 * c))
        }
    }
    /// Colour as r | g<<8 | b<<16 (gray formats: r = g = b), for the photo coders.
    #[inline(always)]
    pub fn c(&self, i: usize) -> u32 {
        match self.pw {
            1 | 2 => self.rgb[self.pw * i] as u32 * 0x01_0101,
            _ => self.k(i) & 0xFF_FFFF,
        }
    }
}

/// Pixel key: its PW bytes, little endian (one unaligned load when in bounds).
#[inline(always)]
pub(crate) fn key<const PW: usize>(rgb: &[u8], i: usize) -> u32 {
    let o = PW * i;
    if let Some(b) = rgb.get(o..o + 4) {
        let v = u32::from_le_bytes(b.try_into().unwrap());
        if PW == 4 { v } else { v & ((1u32 << (8 * PW)) - 1) }
    } else {
        (0..PW).fold(0, |a, c| a | (rgb[o + c] as u32) << (8 * c))
    }
}

/// 8 pixels (8 * PW bytes) of a and b are equal. Unrolled: `(0..PW).all(..)` stays a loop.
#[inline(always)]
pub(crate) fn eq8px<const PW: usize>(a: &[u8], b: &[u8]) -> bool {
    let ld = |s: &[u8], k: usize| u64::from_le_bytes(s[8 * k..8 * k + 8].try_into().unwrap());
    let mut d = ld(a, 0) ^ ld(b, 0);
    if PW > 1 {
        d |= ld(a, 1) ^ ld(b, 1);
    }
    if PW > 2 {
        d |= ld(a, 2) ^ ld(b, 2);
    }
    if PW > 3 {
        d |= ld(a, 3) ^ ld(b, 3);
    }
    d == 0
}

/// Colour as r | g<<8 | b<<16 (gray formats: r = g = b), for the photo coders.
#[inline(always)]
pub(crate) fn colour<const PW: usize>(rgb: &[u8], i: usize) -> u32 {
    if PW <= 2 { rgb[PW * i] as u32 * 0x01_0101 } else { key::<PW>(rgb, i) & 0xFF_FFFF }
}

/// Match length in pixels between positions i and j < i (compares 8 bytes at a time).
#[inline]
fn match_len<const PW: usize>(rgb: &[u8], i: usize, j: usize, n: usize) -> usize {
    let pw = PW;
    let maxb = pw * (n - i).min(MAX_LEN);
    let a = &rgb[pw * i..pw * i + maxb];
    let b = &rgb[pw * j..pw * j + maxb];
    let mut l = 0;
    while l + 8 <= maxb {
        let x = u64::from_le_bytes(a[l..l + 8].try_into().unwrap()) ^ u64::from_le_bytes(b[l..l + 8].try_into().unwrap());
        if x != 0 {
            return (l + (x.trailing_zeros() / 8) as usize) / pw;
        }
        l += 8;
    }
    while l < maxb && a[l] == b[l] {
        l += 1;
    }
    l / pw
}

/// Hash of 4 pixels (4 * pw bytes) starting at pixel i; requires i + 4 <= n.
#[inline]
fn hash4<const PW: usize>(rgb: &[u8], i: usize) -> usize {
    let pw = PW;
    let o = pw * i;
    let ld8 = |o: usize| u64::from_le_bytes(rgb[o..o + 8].try_into().unwrap());
    let ld4 = |o: usize| u32::from_le_bytes(rgb[o..o + 4].try_into().unwrap()) as u64;
    let (a, b) = match pw {
        1 => (ld4(o), 0),
        2 => (ld8(o), 0),
        3 => (ld8(o), ld4(o + 8)),
        _ => (ld8(o), ld8(o + 8)),
    };
    let h = a.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (b as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    (h >> (64 - HASH_BITS)) as usize
}

#[inline]
fn band_rows(h: usize, band_log2: u8) -> usize {
    if band_log2 >= 16 { h.max(1) } else { 1usize << band_log2 }
}

#[inline]
fn init_recent(w: usize, refd: usize) -> [usize; 4] {
    // with a reference frame, "same pixel in the previous frame" starts as a recent distance
    [2usize, w + 1, w.saturating_sub(1).max(3), if refd > 0 { refd } else { 2 * w }]
}

#[inline]
fn bits_for(v: usize) -> u32 {
    if v == 0 { 0 } else { usize::BITS - v.leading_zeros() }
}

fn tiles(w: usize, h: usize, tl: u8) -> Vec<TileRect> {
    let t = 1usize << tl;
    let mut v = vec![];
    for y0 in (0..h).step_by(t) {
        for x0 in (0..w).step_by(t) {
            v.push(TileRect { x0, y0, tw: t.min(w - x0), th: t.min(h - y0) });
        }
    }
    v
}

fn counts_of(alpha: usize, it: impl Iterator<Item = usize>) -> Vec<u64> {
    let mut c = vec![0u64; alpha];
    for s in it {
        c[s] += 1;
    }
    c
}

fn put_stream(out: &mut Vec<u8>, s: &[u8]) {
    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
    out.extend_from_slice(s);
}


#[derive(Default)]
struct BandSyms {
    s: Vec<u16>,
    d: Vec<u8>,
    dy: Vec<u16>,
    dx: Vec<u16>,
    /// match raw bits in decode order (value | nbits << 24); literal escapes are interleaved later
    rawq: Vec<u32>,
    lit: Vec<u32>,
    literals: usize,
    matches: usize,
    far: usize,
}

const NONE: u32 = u32::MAX;

/// Hash chains for the whole image, built band-parallel, stored compactly: one entry (pos, prev) per
/// chained position in raster order, prev = index of the latest earlier entry with the same 4-pixel hash.
/// The chained positions are marked first, one bit each, so the entries (the most memory an encoder
/// needs) are allocated once, at their exact size.
/// Windows that are one colour, or equal to the window one row up, are not chained (left/up cover them).
/// `stack` (distance to the same pixel one frame up, 0 = not a stack): photo pixels are chained too,
/// as later frames copy from them, and windows unchanged from the frame above are not (`lz_band`
/// tries that distance itself; chained, they would fill the chains with copies of one place).
/// Returns the entries and each band's first entry index (plus the total at the end).
#[allow(clippy::too_many_arguments)]
fn build_links<const PW: usize>(rgb: &[u8], step: usize, mask: &Mask, n: usize, w: usize, stack: usize, ranges: &[(usize, usize)], threads: usize) -> (Vec<(u32, u32)>, Vec<usize>) {
    let nbands = ranges.len();
    let pw = PW;
    let lim = n.saturating_sub(3); // hash4 needs 4 pixels
    let from = |b: usize| (ranges[b].0 * w).min(lim);
    // pass 1: mark each band's chained positions
    let marks: Vec<Vec<u64>> = par_map(nbands, threads, |b| {
        let p0 = from(b);
        let p1 = (ranges[b].1 * w).min(lim);
        let mut marks = vec![0u64; (p1 - p0).div_ceil(64)];
        // dif[x] != 0: pixel x of this row differs from the pixel above; padded so windows read past the row
        let mut dif = vec![1u8; w + 16];
        let mut p = p0;
        while p < p1 {
            let y = p / w;
            let row_end = ((y + 1) * w).min(p1);
            if y == 0 {
                dif[..w].fill(1);
            } else {
                let (cur, up) = (&rgb[pw * y * w..pw * y * w + pw * w], &rgb[pw * (y - 1) * w..pw * (y - 1) * w + pw * w]);
                let mut x = 0;
                while x + 8 <= w {
                    let (c, u) = (&cur[pw * x..pw * x + 8 * pw], &up[pw * x..pw * x + 8 * pw]);
                    let e = eq8px::<PW>(c, u);
                    if e {
                        dif[x..x + 8].fill(0);
                    } else {
                        for q in x..x + 8 {
                            dif[q] = (c[pw * (q - x)..pw * (q - x) + pw] != u[pw * (q - x)..pw * (q - x) + pw]) as u8;
                        }
                    }
                    x += 8;
                }
                for q in x..w {
                    dif[q] = (cur[pw * q..pw * q + pw] != up[pw * q..pw * q + pw]) as u8;
                }
            }
            let xe = row_end - y * w;
            let mut x = p - y * w;
            while x < xe {
                // skip 8 windows at once when none of them touches a changed pixel
                if u64::from_le_bytes(dif[x..x + 8].try_into().unwrap()) == 0 && u32::from_le_bytes(dif[x + 8..x + 12].try_into().unwrap()) == 0 {
                    x += 8;
                    continue;
                }
                if dif[x] | dif[x + 1] | dif[x + 2] | dif[x + 3] == 0 {
                    x += 1;
                    continue;
                }
                let q = y * w + x;
                if q & (step - 1) != 0 || (stack == 0 && mask.get(q)) {
                    x += 1;
                    continue;
                }
                if stack > 0 && q >= stack && match_len::<PW>(rgb, q, q - stack, (q + 8).min(n)) >= 8.min(n - q) {
                    x += 1;
                    continue;
                }
                if !(key::<PW>(rgb, q) == key::<PW>(rgb, q + 3) && key::<PW>(rgb, q) == key::<PW>(rgb, q + 1)) {
                    marks[(q - p0) >> 6] |= 1 << ((q - p0) & 63);
                }
                x += 1;
            }
            p = row_end;
        }
        marks
    });
    let mut starts = vec![0];
    for m in &marks {
        starts.push(starts[starts.len() - 1] + m.iter().map(|x| x.count_ones() as usize).sum::<usize>());
    }
    let mut ent = vec![(0u32, 0u32); starts[nbands]];
    // pass 2: write a band's entries. `head` has the latest entry of every bucket; `first` is called with
    // each entry whose bucket had none.
    let link = |b: usize, ent: &mut [(u32, u32)], head: &mut [u32], first: &mut dyn FnMut(u32, usize)| {
        let mut k = 0;
        for (i, &word) in marks[b].iter().enumerate() {
            let mut left = word;
            while left != 0 {
                let q = from(b) + 64 * i + left.trailing_zeros() as usize;
                left &= left - 1;
                let hh = hash4::<PW>(rgb, q);
                let at = (starts[b] + k) as u32;
                if head[hh] == NONE {
                    first(at, hh);
                }
                ent[k] = (q as u32, head[hh]);
                head[hh] = at;
                k += 1;
            }
        }
    };
    let mut head = vec![NONE; 1 << HASH_BITS];
    if threads.min(nbands) <= 1 {
        for b in 0..nbands {
            link(b, &mut ent[starts[b]..starts[b + 1]], &mut head, &mut |_, _| ());
        }
        return (ent, starts);
    }
    let mut rest = &mut ent[..];
    let mut parts = Vec::with_capacity(nbands);
    for b in 0..nbands {
        let (part, r) = std::mem::take(&mut rest).split_at_mut(starts[b + 1] - starts[b]);
        parts.push(std::sync::Mutex::new(part));
        rest = r;
    }
    let ends: Vec<(Vec<(u32, u32)>, Vec<(u32, u32)>)> = par_map(nbands, threads, |b| {
        let (mut head, mut first) = (vec![NONE; 1 << HASH_BITS], Vec::new());
        link(b, &mut parts[b].lock().unwrap(), &mut head, &mut |e, hh| first.push((e, hh as u32)));
        // heads as a sparse list: a dense 2^HASH_BITS array per band would take much memory
        // (sequential scan: random lookups per used bucket cost more than reading the whole array)
        let heads = head.iter().enumerate().filter(|(_, &hd)| hd != NONE).map(|(hh, &hd)| (hh as u32, hd)).collect();
        (heads, first)
    });
    drop(parts);
    // pass 3 (sequential): link each band's first entry of a bucket to the bands above
    for (heads, first) in ends {
        for (e, hh) in first {
            ent[e as usize].1 = head[hh as usize];
        }
        for (hh, hd) in heads {
            head[hh as usize] = hd;
        }
    }
    (ent, starts)
}

/// LZ pass over one band (rows y0..y1): sources never reach outside the band, so bands decode in parallel.
fn lz_band<const PW: usize>(rgb: &[u8], step: usize, mask: &Mask, ent: &[(u32, u32)], mut cur: usize, w: usize, y0: usize, y1: usize, refd: usize, stack: usize, opt: &Options) -> BandSyms {
    let n = y1 * w;
    let start = y0 * w;
    let mut b = BandSyms::default();
    let mut s_syms: Vec<u16> = Vec::with_capacity((n - start) / 8);
    let mut d_syms: Vec<u8> = Vec::new();
    let mut dy_syms: Vec<u16> = Vec::new();
    let mut dx_syms: Vec<u16> = Vec::new();
    // match raw bits in decode order (value | nbits << 24)
    let mut rawq: Vec<u32> = Vec::with_capacity((n - start) / 16);
    let mut lit_keys: Vec<u32> = Vec::new();
    let mut recent = init_recent(w, refd);
    let depth = opt.depth;
    let mut last_lit = true;
    let mut i = start;
    while i < n {
        if mask.get(i) {
            i += 1;
            continue;
        }
        let (mut bl, mut bd, mut bcode) = (0usize, 0usize, -1i32);
        if i >= 1 {
            let l = match_len::<PW>(rgb, i, i - 1, n);
            if l > bl {
                (bl, bd, bcode) = (l, 1, 0);
            }
        }
        if i >= w {
            let l = match_len::<PW>(rgb, i, i - w, n);
            if l > bl {
                (bl, bd, bcode) = (l, w, 1);
            }
        }
        for (k, &d) in recent.iter().enumerate() {
            if i >= d && d != 1 && d != w && i + bl + 1 < n && key::<PW>(rgb, i + bl + 1) == key::<PW>(rgb, i - d + bl + 1) {
                let l = match_len::<PW>(rgb, i, i - d, n);
                if l > bl + 1 {
                    (bl, bd, bcode) = (l, d, 2 + k as i32);
                }
            }
        }
        if stack > 0 && i >= stack {
            let l = match_len::<PW>(rgb, i, i - stack, n);
            if l >= 4 && l > bl + 2 {
                (bl, bd, bcode) = (l, stack, -1);
            }
        }
        if depth > 0 && i + 4 <= n && bl < opt.good_len {
            // chain of the next indexed position `base`; candidates shift back by `off`
            let base = (i + step - 1) & !(step - 1);
            let off = base - i;
            while cur < ent.len() && (ent[cur].0 as usize) < base {
                cur += 1;
            }
            let mut e = if cur < ent.len() && ent[cur].0 as usize == base { ent[cur].1 } else { NONE };
            let mut c = 0;
            while e != NONE && c < depth {
                let jb = ent[e as usize].0 as usize;
                if jb < off {
                    break; // chains run to earlier positions only
                }
                let j = jb - off;
                let need = (bl + 2).max(3);
                if i + need >= n || key::<PW>(rgb, i + need) != key::<PW>(rgb, j as usize + need) {
                    e = ent[e as usize].1;
                    c += 1;
                    continue;
                }
                let l = match_len::<PW>(rgb, i, j as usize, n);
                if l >= 4 && l > bl + 2 {
                    (bl, bd, bcode) = (l, i - j as usize, -1);
                    if bl >= 256 {
                        break;
                    }
                }
                e = ent[e as usize].1;
                c += 1;
            }
        }
        let minlen = match bcode {
            0 | 1 => 1,
            -1 => 4,
            _ => 2,
        };
        if bl < minlen {
            bl = 0;
        }
        // lazy: literal now if 'up' gives a much longer match at i+1
        if bl > 0 && bl < 8 && i + 1 < n && i + 1 >= w && match_len::<PW>(rgb, i + 1, i + 1 - w, n) > bl + 2 {
            bl = 0;
        }
        let ctx = last_lit as u8;
        let step;
        if bl == 0 {
            s_syms.push((ctx as u16) << 15 | S_LIT);
            last_lit = true;
            lit_keys.push(key::<PW>(rgb, i));
            b.literals += 1;
            step = 1;
        } else {
            let (tok, nb, ex) = hybrid_encode(bl as u32);
            s_syms.push((ctx as u16) << 15 | S_MATCH | tok as u16); // resolved once the palette is known
            last_lit = false;
            if nb > 0 {
                rawq.push(ex | nb << 24);
            }
            if bcode >= 0 {
                d_syms.push(bcode as u8);
            } else {
                d_syms.push(6);
                let dy = (bd + w / 2) / w;
                let dx = (dy * w) as i64 - bd as i64;
                if dy < DY_ESC {
                    dy_syms.push(dy as u16);
                } else {
                    dy_syms.push(DY_ESC as u16);
                    rawq.push(dy as u32 | 16 << 24);
                }
                let z = if dx >= 0 { (2 * dx) as usize } else { (-2 * dx - 1) as usize };
                if z < DX_ESC {
                    dx_syms.push(z as u16);
                } else {
                    dx_syms.push(DX_ESC as u16);
                    rawq.push(z as u32 | 17 << 24);
                }
                recent = [bd, recent[0], recent[1], recent[2]];
                b.far += 1;
            }
            b.matches += 1;
            step = bl;
        }
        i += step;
    }
    b.s = s_syms;
    b.d = d_syms;
    b.dy = dy_syms;
    b.dx = dx_syms;
    b.rawq = rawq;
    b.lit = lit_keys;
    b
}

// ---------------------------------------------------------------- encoder
/// Encode packed RGB (3 bytes per pixel, row-major).
pub fn encode(rgb: &[u8], w: usize, h: usize, opt: &Options) -> (Vec<u8>, Stats) {
    encode_pixels(rgb, w, h, 3, opt)
}

/// Encode 8-bit pixels with 1 (gray), 2 (gray+alpha), 3 (RGB) or 4 (RGBA) interleaved channels.
/// Pixels are coded natively: an LZ pixel is all of its channels; photo tiles must be opaque.
pub fn encode_pixels(px: &[u8], w: usize, h: usize, channels: usize, opt: &Options) -> (Vec<u8>, Stats) {
    assert!((1..=4).contains(&channels) && px.len() == w * h * channels);
    let (out, st, _) = encode_body(px, w, h, 0, None, opt, channels);
    (out, st)
}

/// Encode a frame that may copy from `reference`, the previous frame (same size and channels).
/// Decode it with `decode_frame` and the same reference.
pub fn encode_frame(px: &[u8], reference: Option<&[u8]>, w: usize, h: usize, channels: usize, opt: &Options) -> (Vec<u8>, Stats) {
    let (out, st, _) = encode_frame_ctx(px, reference, None, w, h, channels, opt);
    (out, st)
}

/// `encode_frame` that may also reuse the previous frame's palette and tables (`ctx`, from the
/// previous call); returns this frame's context for the next one. `ctx` is used only with a
/// reference. Decode with `decode_frame_ctx`.
pub fn encode_frame_ctx(px: &[u8], reference: Option<&[u8]>, ctx: Option<&FrameCtx>, w: usize, h: usize, channels: usize, opt: &Options) -> (Vec<u8>, Stats, FrameCtx) {
    assert!((1..=4).contains(&channels) && px.len() == w * h * channels);
    match reference {
        None => encode_body(px, w, h, 0, None, opt, channels),
        Some(r) => {
            assert_eq!(r.len(), px.len(), "reference must match the frame's size and channels");
            // the reference is placed above the frame: LZ copies reach into it like into earlier rows
            let mut all = Vec::with_capacity(2 * px.len());
            all.extend_from_slice(r);
            all.extend_from_slice(px);
            encode_body(&all, w, h, h, ctx, opt, channels)
        }
    }
}

/// `encode_frame_ctx` for output that is kept or sent: the frame is decoded again and compared with
/// `px`, so a bug in the encoder cannot end in a file that nothing can read. When it does not match,
/// it is coded as a key frame at other settings. `ctx` holds the previous frame's encoder and decoder
/// contexts, kept apart so that a difference between them shows. Returns the coded frame and both
/// contexts for the next one. Panics if no setting gives a frame that decodes to `px`.
pub fn encode_checked(px: &[u8], reference: Option<&[u8]>, ctx: Option<&(FrameCtx, FrameCtx)>, w: usize, h: usize, channels: usize, opt: &Options) -> (Vec<u8>, (FrameCtx, FrameCtx)) {
    match reference {
        None => encode_checked_rows(px, 0, None, w, h, channels, opt),
        Some(r) => encode_checked_rows(&[r, px].concat(), h, ctx, w, h, channels, opt),
    }
}

/// `encode_checked` of the last `h` rows of `rows`; the `top` rows before them (0 or h) are the reference.
pub(crate) fn encode_checked_rows(rows: &[u8], top: usize, ctx: Option<&(FrameCtx, FrameCtx)>, w: usize, h: usize, channels: usize, opt: &Options) -> (Vec<u8>, (FrameCtx, FrameCtx)) {
    assert!((1..=4).contains(&channels) && (top == 0 || top == h) && rows.len() == w * (top + h) * channels);
    let px = &rows[top * w * channels..];
    let other = |l| Options { photo: false, threads: opt.threads, frame_rows: opt.frame_rows, ..Options::level(l) };
    for (rows, top, opt) in [(rows, top, opt), (px, 0, &other(0)), (px, 0, &other(9))] {
        let (out, _, enc) = encode_body(rows, w, h, top, ctx.map(|c| &c.0), opt, channels);
        let dec = check_rows(&out, rows, ctx.map(|c| &c.1), w, h, channels, opt.threads.max(1));
        #[cfg(test)]
        let dec = tests::spoil(dec);
        match dec {
            Ok(dec) => return (out, (enc, dec)),
            Err(_) => {
                #[cfg(test)]
                assert!(tests::SPOIL.get().is_some(), "the encoder wrote a frame that does not decode");
                // not eprintln, which panics when nobody reads stderr
                let _ = std::io::Write::write_all(&mut std::io::stderr(), b"scx: a coded frame did not decode to its pixels; coding it another way (please report this)\n");
            }
        }
    }
    panic!("no setting codes this frame correctly");
}

/// Ok when `data` decodes to the last `h` rows of `rows` (see `encode_checked_rows`), with the decoder's context
/// for the next frame. Every decoded pixel and every copy is compared with `rows` in place of being written: a
/// copy is right when its source is, and that was compared before it.
fn check_rows(data: &[u8], rows: &[u8], ctx: Option<&FrameCtx>, w: usize, h: usize, channels: usize, threads: usize) -> Result<FrameCtx, String> {
    if info(data)? != (w, h, channels) {
        return Err("coded with another size".into());
    }
    let (_, end, ctx) = decode_body(data, None, Some(rows), ctx, threads, true)?;
    if end != data.len() {
        return Err("trailing bytes after image".into());
    }
    Ok(ctx)
}

/// pw = bytes (channels) per pixel, 1..4. `rgb` holds `top` reference rows, then the h rows coded.
fn encode_body(rgb: &[u8], w: usize, h: usize, top: usize, prev: Option<&FrameCtx>, opt: &Options, pw: usize) -> (Vec<u8>, Stats, FrameCtx) {
    if top==0 && pw==3 && opt.depth>0 && opt.photo && opt.frame_rows>=32 && opt.frame_rows<h && h%opt.frame_rows==0 && (32..=65535).contains(&w) && h<=65535 && w*h<=1<<28 {
        if let Some((bytes,stats))=predictive::encode(rgb,w,h,opt.frame_rows) {return (bytes,stats,FrameCtx::default());}
    }
    encode_body_prof(rgb, w, h, top, prev, opt, pw, std::env::var_os("SCX_PROF").is_some())
}

/// A candidate photo tile is also coded by the LZ coder, to compare, when the photo coder needs
/// fewer bits a pixel than TRIAL_BPP and the palette entries of the tile's new colours are less
/// than 1/TRIAL_PAL of the photo size.
const TRIAL_BPP: usize = 6;
const TRIAL_PAL: usize = 3;

/// log2(x) in 1/256 bit, in integers so that every platform takes the same decisions.
fn log2_q8(x: u32) -> u64 {
    let e = 31 - x.leading_zeros();
    let mut y = ((x as u64) << 16) >> e; // x / 2^e in [1, 2), 16 fraction bits
    let mut frac = 0u64;
    for _ in 0..8 {
        y = (y * y) >> 16;
        frac <<= 1;
        if y >= 1 << 17 {
            y >>= 1;
            frac |= 1;
        }
    }
    ((e as u64) << 8) | frac
}

/// Size in bytes of a photo tile's streams: the entropy of its symbols per table, its raw bits,
/// stream lengths and checksum.
fn photo_tile_bytes(cnt: &[u32], raw: &[Vec<u8>; 3]) -> usize {
    let mut q8 = 0u64;
    for t in cnt.chunks_exact(PH_ALPHA) {
        let tot: u32 = t.iter().sum();
        if tot > 0 {
            let lt = log2_q8(tot);
            q8 += t.iter().filter(|&&c| c > 0).map(|&c| c as u64 * (lt - log2_q8(c))).sum::<u64>();
        }
    }
    (q8 >> 11) as usize + raw.iter().map(|r| r.len()).sum::<usize>() + 20
}

/// The reference row a tile's first row matches best (the same position, or where a scroll moved it
/// from), and whether at least half of the tile is found there. None without a reference frame.
fn tile_ref_row(rgb: &[u8], w: usize, r: &TileRect, top: usize, refs: &[usize], pw: usize) -> Option<(usize, bool)> {
    if top == 0 {
        return None;
    }
    let row = |y: usize| {
        let a = pw * (y * w + r.x0);
        &rgb[a..a + pw * r.tw]
    };
    let mut best = (0usize, r.y0 - top);
    for &d in refs {
        let back = d / w;
        if back > r.y0 || r.y0 - back + r.th > top {
            continue;
        }
        let y0 = r.y0 - back;
        let same: usize = (0..r.th).step_by(4).map(|y| row(r.y0 + y).chunks_exact(pw).zip(row(y0 + y).chunks_exact(pw)).filter(|(a, b)| a == b).count()).sum();
        if same > best.0 {
            best = (same, y0);
        }
    }
    Some((best.1, 2 * best.0 >= r.th.div_ceil(4) * r.tw))
}

/// True if the tile has more than `limit` distinct colours among the pixels that differ from the
/// reference rows starting at `src` (all its pixels without a reference). Each of those colours
/// costs the LZ coder a palette entry.
fn new_colours_exceed(rgb: &[u8], w: usize, r: &TileRect, src: Option<usize>, pw: usize, limit: usize) -> bool {
    let cap = (2 * (limit + 2)).next_power_of_two();
    let mut seen = vec![u32::MAX; cap]; // colours of 1-3 channels are below 2^24; with alpha, a set bit keeps them apart from MAX
    let mut n = 0;
    for y in 0..r.th {
        let a = pw * ((r.y0 + y) * w + r.x0);
        let cur = &rgb[a..a + pw * r.tw];
        let old = src.map(|s| {
            let b = pw * ((s + y) * w + r.x0);
            &rgb[b..b + pw * r.tw]
        });
        for x in 0..r.tw {
            let p = &cur[pw * x..pw * x + pw];
            if old.is_some_and(|o| &o[pw * x..pw * x + pw] == p) {
                continue;
            }
            let k = p.iter().fold(0u32, |k, &c| k << 8 | c as u32) & 0x7FFF_FFFF;
            let mut h = (k.wrapping_mul(0x9E37_79B1) >> 12) as usize & (cap - 1);
            while seen[h] != u32::MAX && seen[h] != k {
                h = (h + 1) & (cap - 1);
            }
            if seen[h] != k {
                seen[h] = k;
                n += 1;
                if n > limit {
                    return true;
                }
            }
        }
    }
    false
}

/// Size in bytes of one tile coded alone by the LZ coder, with the reference rows from `src` above it.
fn lz_tile_bytes(rgb: &[u8], w: usize, r: &TileRect, src: Option<usize>, pw: usize, opt: &Options) -> usize {
    let row = |y: usize| {
        let a = pw * (y * w + r.x0);
        &rgb[a..a + pw * r.tw]
    };
    let mut buf = Vec::with_capacity(2 * pw * r.tw * r.th);
    for y0 in src.into_iter().chain([r.y0]) {
        for y in 0..r.th {
            buf.extend_from_slice(row(y0 + y));
        }
    }
    let o = Options { photo: false, threads: 1, ..opt.clone() };
    encode_body_prof(&buf, r.tw, r.th, if src.is_some() { r.th } else { 0 }, None, &o, pw, false).0.len()
}

/// Row offsets at which the frame repeats the reference (a scroll), as LZ distances, the most
/// common first, at most 2. Rows are matched per column block by a hash of a few pixels, so a fixed
/// sidebar does not hide a scrolling pane. The classifier compares real pixels afterwards: a wrong
/// guess costs time, never size.
fn scroll_dists(rgb: &[u8], w: usize, h: usize, top: usize, pw: usize) -> Vec<usize> {
    const SEG: usize = 8;
    const SAMP: usize = 12;
    if top != h || w < SEG * SAMP || h < 32 {
        return vec![];
    }
    let (sw, stride) = (w / SEG, w / SEG / SAMP);
    let mut votes = vec![0u32; 2 * h]; // index h + (reference row - frame row)
    let (mut a, mut b): (Vec<(u64, u32)>, Vec<(u64, u32)>) = (Vec::with_capacity(h), Vec::with_capacity(h));
    for s in 0..SEG {
        // (hash, row) of every row of this block that is not one flat colour, sorted
        let hashes = |y0: usize, out: &mut Vec<(u64, u32)>| {
            out.clear();
            for y in 0..h {
                let base = pw * ((y0 + y) * w + s * sw);
                let first = &rgb[base..base + pw];
                let (mut hash, mut flat) = (0xcbf2_9ce4_8422_2325u64, true);
                for i in 0..SAMP {
                    let o = base + pw * i * stride;
                    let p = &rgb[o..o + pw];
                    flat &= p == first;
                    for &c in p {
                        hash = (hash ^ c as u64).wrapping_mul(0x100_0000_01b3);
                    }
                }
                if !flat {
                    out.push((hash, y as u32));
                }
            }
            out.sort_unstable();
        };
        hashes(0, &mut a);
        hashes(top, &mut b);
        // rows whose hash occurs once in the reference and once in the frame vote for their offset
        let (mut i, mut j) = (0, 0);
        while i < a.len() && j < b.len() {
            let (ha, hb) = (a[i].0, b[j].0);
            let ie = i + a[i..].iter().take_while(|e| e.0 == ha).count();
            let je = j + b[j..].iter().take_while(|e| e.0 == hb).count();
            if ha < hb {
                i = ie;
            } else if hb < ha {
                j = je;
            } else {
                if ie - i == 1 && je - j == 1 {
                    votes[h + a[i].1 as usize - b[j].1 as usize] += 1;
                }
                (i, j) = (ie, je);
            }
        }
    }
    votes[h] = 0; // the same position is always tried
    let min = (h / 16).max(16) as u32;
    let mut out = vec![];
    for _ in 0..2 {
        let (k, &v) = votes.iter().enumerate().max_by_key(|&(k, &v)| (v, std::cmp::Reverse(k))).unwrap();
        if v < min {
            break;
        }
        votes[k] = 0;
        // frame row y holds reference row y + k - h: (top + y) - (y + k - h) rows back
        out.push((top + h - k) * w);
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn encode_body_prof(rgb: &[u8], w: usize, h: usize, top: usize, prev: Option<&FrameCtx>, opt: &Options, pw: usize, prof: bool) -> (Vec<u8>, Stats, FrameCtx) {
    // the previous frame's context is only used together with its pixels
    let prev = if top > 0 { prev } else { None };
    assert!(w > 0 && h > 0 && w <= 65535 && h <= 65535 && rgb.len() == w * (top + h) * pw);
    let n = w * (top + h);
    // distance to the same pixel in the reference (0 = no reference)
    let refd = top * w;
    // distance to the same pixel one frame up in a stack of frames (0 = not a stack)
    let stack = if top == 0 && opt.frame_rows > 0 && opt.frame_rows < h { opt.frame_rows * w } else { 0 };
    let px = Pix { rgb, pw };
    // photo channels: gray formats code Y only (Co = Cg = 0)
    let nch = if pw <= 2 { 1 } else { 3 };
    let mut st = Stats::default();
    let mut tp = tick();
    let mut lap = |name: &str| {
        if prof {
            eprintln!("  {name:10} {:7.2} ms", tp.elapsed().as_secs_f64() * 1e3);
            tp = tick();
        }
    };

    // 1. classify tiles
    let mut tl = tiles(w, h, opt.tile_log2);
    for r in tl.iter_mut() {
        r.y0 += top;
    }
    st.tiles = tl.len();
    let mut photo_tile = vec![false; tl.len()];
    let mut mask = Mask::default();
    // distances back to the reference pixels a tile may copy: the same position, then scroll offsets
    // (in a stack: the same position in every frame above, all of it already decoded)
    let mut refs: Vec<usize> = if refd > 0 { vec![refd] } else if stack > 0 { (1..h.div_ceil(opt.frame_rows)).map(|k| k * stack).collect() } else { vec![] };
    let ref_px = if stack > 0 { n } else { refd };
    if opt.photo {
        // with alpha, photo tiles must be fully opaque (the photo coders carry colour only)
        let opaque = |r: &TileRect| pw % 2 == 1 || (r.y0..r.y0 + r.th).all(|y| (0..r.tw).all(|x| rgb[pw * (y * w + r.x0 + x) + pw - 1] == 255));
        let class = |ti: usize, refs: &[usize]| {
            (match pw {
                1 => photo::is_photo::<1>(rgb, w, &tl[ti], opt.novel_pct, opt.col_pct, opt.class_step.max(1), refs, ref_px),
                2 => photo::is_photo::<2>(rgb, w, &tl[ti], opt.novel_pct, opt.col_pct, opt.class_step.max(1), refs, ref_px),
                3 => photo::is_photo::<3>(rgb, w, &tl[ti], opt.novel_pct, opt.col_pct, opt.class_step.max(1), refs, ref_px),
                _ => photo::is_photo::<4>(rgb, w, &tl[ti], opt.novel_pct, opt.col_pct, opt.class_step.max(1), refs, ref_px),
            }) && opaque(&tl[ti])
        };
        photo_tile = par_map(tl.len(), opt.threads, |ti| class(ti, &refs));
        // a photo that only scrolled is in the reference at another row, where the LZ pass can copy
        // it (it needs the hash search for that, so not at depth 0)
        if top > 0 && opt.depth > 0 && photo_tile.iter().any(|&p| p) {
            let moved = scroll_dists(rgb, w, h, top, pw);
            if !moved.is_empty() {
                refs.extend(moved);
                let ph: Vec<usize> = (0..tl.len()).filter(|&t| photo_tile[t]).collect();
                let again = par_map(ph.len(), opt.threads, |k| class(ph[k], &refs));
                for (k, &t) in ph.iter().enumerate() {
                    photo_tile[t] = again[k];
                }
            }
        }
        // the same in a stack, for each frame against the one above it
        if stack > 0 && opt.depth > 0 {
            let fh = opt.frame_rows;
            let ph: Vec<usize> = (0..tl.len()).filter(|&t| photo_tile[t] && tl[t].y0 >= fh).collect();
            let mut fr: Vec<usize> = ph.iter().map(|&t| tl[t].y0 / fh).filter(|f| (f + 1) * fh <= h).collect();
            fr.dedup();
            let moved = par_map(fr.len(), opt.threads, |i| scroll_dists(&rgb[pw * w * fh * (fr[i] - 1)..pw * w * fh * (fr[i] + 1)], w, fh, fh, pw));
            let again = par_map(ph.len(), opt.threads, |k| match fr.binary_search(&(tl[ph[k]].y0 / fh)) {
                Ok(i) if !moved[i].is_empty() => class(ph[k], &[&refs[..], &moved[i][..]].concat()),
                _ => true,
            });
            for (k, &t) in ph.iter().enumerate() {
                photo_tile[t] = again[k];
            }
        }
    }

    lap("key+class");
    // 3. photo tiles
    // each photo tile is its own (rANS, raw) stream pair: tiles encode/decode in parallel
    let mut all_ph: Vec<usize> = (0..tl.len()).filter(|&t| photo_tile[t]).collect();
    let fast = opt.fast_photo && !all_ph.is_empty();
    // fast photo: residuals + global histograms, then one static prefix code per channel
    let (fast_lens, fast_bytes) = if fast {
        let hs: Vec<[[u32; fastphoto::FP_ALPHA]; 3]> = par_map(all_ph.len(), opt.threads, |k| {
            let r = &tl[all_ph[k]];
            let mut hist = [[0u32; fastphoto::FP_ALPHA]; 3];
            fastphoto::sample_hist(&px, w, r.x0, r.y0, r.tw, r.th, nch, &mut hist);
            hist
        });
        // every token gets a code: the histogram is sampled, so unseen tokens may still occur
        let mut hist = [[1u32; fastphoto::FP_ALPHA]; 3];
        for hh in &hs {
            for ch in 0..3 {
                for s in 0..fastphoto::FP_ALPHA {
                    hist[ch][s] += hh[ch][s];
                }
            }
        }
        for h in hist.iter_mut() {
            h[28..].fill(0);
        }
        lap("fp-hist");
        let lens = [fastphoto::code_lengths(&hist[0]), fastphoto::code_lengths(&hist[1]), fastphoto::code_lengths(&hist[2])];
        let codes = fastphoto::EncCodes::new(&lens);
        let bytes = par_map(all_ph.len(), opt.threads, |k| {
            let r = &tl[all_ph[k]];
            fastphoto::encode_tile(&px, w, r.x0, r.y0, r.tw, r.th, nch, &codes)
        });
        lap("fp-emit");
        (lens, bytes)
    } else {
        ([[0u8; fastphoto::FP_ALPHA]; 3], vec![])
    };
    // symbol counts go straight into one shared total (a count array per tile cost 36 KB each)
    let ph_total = std::sync::Mutex::new(vec![0u64; PH_TABLES * PH_ALPHA]);
    // Each candidate is measured both ways where the LZ pass can search (depth > 0): the photo
    // coder's size from its symbols, the LZ coder's by coding the tile alone. The LZ size is an
    // upper bound (alone, a tile has its own tables and cannot copy from its neighbours), so a tile
    // leaves the photo coder only when that is a gain.
    let trial = opt.depth > 0;
    let coded: Vec<Option<(Vec<u8>, [Vec<u8>; 3])>> = par_map(if fast { 0 } else { all_ph.len() }, opt.threads, |k| {
        let r = &tl[all_ph[k]];
        let mut syms = Vec::new();
        let mut raw: [BitWriter; 3] = Default::default();
        photo::encode_tile(&px, w, r, nch, &mut syms, &mut raw);
        let mut cnt = vec![0u32; PH_TABLES * PH_ALPHA];
        for &ts in &syms {
            cnt[ts as usize] += 1;
        }
        let [a, b, c] = raw;
        let mut raw = [a.finish(), b.finish(), c.finish()];
        raw.iter_mut().for_each(Vec::shrink_to_fit); // kept until the file is put together
        if trial {
            // Two cheap tests spare most trials (thresholds measured, DESIGN.md "Coder choice per
            // tile"): the LZ coder did not win where the photo coder itself needs 6 bits a pixel or
            // more, and hardly ever where the tile's new colours, as palette entries of pw bytes
            // each, come to a third of the photo size.
            // A tile mostly found in the reference (the edge of a scroll) is tried whatever the
            // photo coder needs: the LZ coder copies the old part and pays only for the new rows.
            let ph = photo_tile_bytes(&cnt, &raw);
            let found = tile_ref_row(rgb, w, r, top, &refs, pw);
            let src = found.map(|f| f.0);
            if (ph * 8 < TRIAL_BPP * r.tw * r.th || found.is_some_and(|f| f.1))
                && !new_colours_exceed(rgb, w, r, src, pw, ph / (TRIAL_PAL * pw))
                && lz_tile_bytes(rgb, w, r, src, pw, opt) < ph
            {
                return None;
            }
        }
        let mut tot = ph_total.lock().unwrap();
        for (t, &c) in tot.iter_mut().zip(&cnt) {
            *t += c as u64;
        }
        drop(tot);
        Some((photo::pack(&mut syms, nch), raw))
    });
    let mut ph_tiles: Vec<(Vec<u8>, [Vec<u8>; 3])> = Vec::with_capacity(coded.len());
    if !fast {
        for (t, c) in std::mem::take(&mut all_ph).into_iter().zip(coded) {
            match c {
                Some(p) => {
                    all_ph.push(t);
                    ph_tiles.push(p);
                }
                None => photo_tile[t] = false,
            }
        }
    }
    let ph_total = ph_total.into_inner().unwrap();
    // photo tables use one fixed precision so the decoder can flatten them
    let t_ph: Vec<Table> = ph_total.chunks_exact(PH_ALPHA).map(|c| Table::from_counts(c, PH_SCALE)).collect();
    let ph_enc = rans::flat_enc(&t_ph, PH_ALPHA);
    // coded before the LZ pass, each tile's symbols freed as soon as it is: they take up to 1.5x raw
    let ph_syms: Vec<std::sync::Mutex<Vec<u8>>> = ph_tiles.iter_mut().map(|p| std::sync::Mutex::new(std::mem::take(&mut p.0))).collect();
    let ph_bytes: Vec<Vec<u8>> = par_map(ph_syms.len(), opt.threads, |k| {
        let r = &tl[all_ph[k]];
        let syms = photo::unpack(&std::mem::take(&mut *ph_syms[k].lock().unwrap()), r.tw * r.th * nch, nch);
        rans::MultiEncoder::<3>::default().encode_all_flat(&ph_enc, &syms)
    });
    // the LZ pass skips photo tiles
    for &t in &all_ph {
        st.photo_tiles += 1;
        if mask.is_empty() {
            mask = Mask::new(n);
        }
        mask.set_rect(w, &tl[t]);
    }

    lap("photo");
    // 4. LZ pass, band by band
    let br = band_rows(h, opt.band_log2);
    let nbands = h.div_ceil(br);
    let step = opt.link_step.max(1).next_power_of_two();
    // link ranges: the reference rows in band-sized chunks, then the coded bands
    let mut ranges: Vec<(usize, usize)> = (0..top).step_by(br).map(|y| (y, (y + br).min(top))).collect();
    let nref = ranges.len();
    ranges.extend((0..nbands).map(|bi| (top + bi * br, top + ((bi + 1) * br).min(h))));
    let (ent, starts) = if opt.depth > 0 {
        match pw {
            1 => build_links::<1>(rgb, step, &mask, n, w, stack, &ranges, opt.threads),
            2 => build_links::<2>(rgb, step, &mask, n, w, stack, &ranges, opt.threads),
            3 => build_links::<3>(rgb, step, &mask, n, w, stack, &ranges, opt.threads),
            _ => build_links::<4>(rgb, step, &mask, n, w, stack, &ranges, opt.threads),
        }
    } else {
        (Vec::new(), vec![0; ranges.len() + 1])
    };
    lap("links");
    let mut bands: Vec<BandSyms> = par_map(nbands, opt.threads, |bi| {
        let (y0, y1) = ranges[nref + bi];
        let cur = starts[nref + bi];
        match pw {
            1 => lz_band::<1>(rgb, step, &mask, &ent, cur, w, y0, y1, refd, stack, opt),
            2 => lz_band::<2>(rgb, step, &mask, &ent, cur, w, y0, y1, refd, stack, opt),
            3 => lz_band::<3>(rgb, step, &mask, &ent, cur, w, y0, y1, refd, stack, opt),
            _ => lz_band::<4>(rgb, step, &mask, &ent, cur, w, y0, y1, refd, stack, opt),
        }
    });
    drop(ent);
    for b in &bands {
        st.literals += b.literals;
        st.matches += b.matches;
        st.far += b.far;
    }

    lap("lz");
    // palette from literals only, ranked by literal frequency
    let mut cmap = ColorMap::new();
    for &k in bands.iter().flat_map(|b| b.lit.iter()) {
        cmap.add(k);
    }
    let mut pal: Vec<(u32, u32)> = cmap.keys.iter().zip(&cmap.vals).filter(|(&k, _)| k != EMPTY).map(|(&k, &v)| (k as u32, v)).collect();
    pal.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    for (r, &(k, _)) in pal.iter().enumerate() {
        cmap.set(k, r as u32);
    }
    let g = pal.len();
    st.colors = g;
    let litn = pick_litn(&pal, st.literals + st.matches);
    let esc_bits = bits_for(g.saturating_sub(litn + 1));
    let s_alpha = litn + 1 + 64;
    let (dyb, dxb) = dist_esc_bits(w, top + h);
    let keep_dy = pick_kept(bands.iter().flat_map(|b| b.dy.iter()).map(|&v| v as usize), DY_ESC, dyb);
    let keep_dx = pick_kept(bands.iter().flat_map(|b| b.dx.iter()).map(|&v| v as usize), DX_ESC, dxb);
    let rawls: Vec<Vec<u8>> = bands
        .iter_mut()
        .map(|b| {
            // resolve S symbols and write RAWL in decode order: walking S, D, DY and DX tells where
            // each literal escape and each match's raw bits go
            let lit = std::mem::take(&mut b.lit);
            let rawq = std::mem::take(&mut b.rawq);
            let mut rawl = BitWriter::default();
            let (mut li, mut q, mut di, mut dyi, mut dxi) = (0, 0, 0, 0, 0);
            let raw = |rawl: &mut BitWriter, q: &mut usize| {
                let e = rawq[*q];
                rawl.put(e & 0xFF_FFFF, e >> 24);
                *q += 1;
            };
            for s in b.s.iter_mut() {
                let (ctx, v) = (*s & S_CTX, *s & !S_CTX);
                if v == S_LIT {
                    let r = cmap.get(lit[li]) as usize;
                    li += 1;
                    if r >= litn {
                        rawl.put((r - litn) as u32, esc_bits);
                    }
                    *s = ctx | r.min(litn) as u16;
                } else {
                    let tok = (v & 0x3F) as u32;
                    *s = ctx | (litn + 1 + tok as usize) as u16;
                    if hybrid_extra_bits(tok) > 0 {
                        raw(&mut rawl, &mut q);
                    }
                    if b.d[di] == 6 {
                        // rare distance values are sent as escapes too (raw bits, no table entry)
                        // escaped values use the width the image size allows
                        let vy = b.dy[dyi] as usize;
                        if vy == DY_ESC {
                            rawl.put(rawq[q] & 0xFF_FFFF, dyb);
                            q += 1;
                        } else if !keep_dy[vy] {
                            rawl.put(vy as u32, dyb);
                            b.dy[dyi] = DY_ESC as u16;
                        }
                        let vx = b.dx[dxi] as usize;
                        if vx == DX_ESC {
                            rawl.put(rawq[q] & 0xFF_FFFF, dxb);
                            q += 1;
                        } else if !keep_dx[vx] {
                            rawl.put(vx as u32, dxb);
                            b.dx[dxi] = DX_ESC as u16;
                        }
                        dyi += 1;
                        dxi += 1;
                    }
                    di += 1;
                }
            }
            debug_assert_eq!(q, rawq.len());
            rawl.finish()
        })
        .collect();
    // 5. tables (shared by all bands)
    let mut cnts: Vec<Vec<u64>> = (0..2u8)
        .map(|c| counts_of(s_alpha, bands.iter().flat_map(|b| b.s.iter()).filter(|&&s| (s >> 15) as u8 == c).map(|&s| (s & !S_CTX) as usize)))
        .collect();
    cnts.push(counts_of(D_ALPHA, bands.iter().flat_map(|b| b.d.iter()).map(|&s| s as usize)));
    cnts.push(counts_of(DY_ESC + 1, bands.iter().flat_map(|b| b.dy.iter()).map(|&s| s as usize)));
    cnts.push(counts_of(DX_ESC + 1, bands.iter().flat_map(|b| b.dx.iter()).map(|&s| s as usize)));
    let scales = [(10, S_SCALE_MAX), (10, S_SCALE_MAX), (8, 12), (10, 15), (10, 15)];
    let mut flags = if top > 0 { F_REF } else { 0 };
    let mut tabs: Vec<Table> = Vec::with_capacity(5);
    for (i, c) in cnts.iter().enumerate() {
        let t = Table::from_counts(c, pick_scale(c, scales[i].0, scales[i].1));
        // reuse the previous frame's table when that codes this frame's symbols in fewer bits
        // than a new table plus its description
        if let Some(pt) = prev.map(|p| &p.tabs[i]) {
            let mut tb = Vec::new();
            t.write(&mut tb);
            if table_cost(pt, c) <= table_cost(&t, c) + 8.0 * tb.len() as f64 {
                flags |= F_TAB0 << i;
                tabs.push(pt.clone());
                continue;
            }
        }
        tabs.push(t);
    }
    let t_dx = tabs.pop().unwrap();
    let t_dy = tabs.pop().unwrap();
    let t_d = tabs.pop().unwrap();
    let t_s = tabs;

    // 6. rANS streams (reverse order), per band; those of the photo tiles were made in step 3
    let band_bytes: Vec<[Vec<u8>; 4]> = par_map(nbands, opt.threads, |bi| {
        let b = &bands[bi];
        let mut e = Encoder::default();
        for &s in b.s.iter().rev() {
            e.put(&t_s[(s >> 15) as usize], (s & !S_CTX) as usize);
        }
        let s_bytes = e.finish();
        let mut e = Encoder::default();
        for &s in b.d.iter().rev() {
            e.put(&t_d, s as usize);
        }
        let d_bytes = e.finish();
        let mut e = Encoder::default();
        for &s in b.dy.iter().rev() {
            e.put(&t_dy, s as usize);
        }
        let dy_bytes = e.finish();
        let mut e = Encoder::default();
        for &s in b.dx.iter().rev() {
            e.put(&t_dx, s as usize);
        }
        [s_bytes, d_bytes, dy_bytes, e.finish()]
    });

    lap("tables+rans");
    // 7. container
    let mut out = Vec::with_capacity(1024 + band_bytes.iter().map(|b| b[0].len()).sum::<usize>());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(w as u32).to_le_bytes());
    out.extend_from_slice(&(h as u32).to_le_bytes());
    out.push(pw as u8);
    out.push(opt.tile_log2);
    out.push(opt.band_log2);
    out.push(fast as u8);
    // palette: raw, or against the previous frame's palette when that is smaller
    let mut pal_bytes: Vec<u8> = pal.iter().flat_map(|&(k, _)| k.to_le_bytes()[..pw].to_vec()).collect();
    if let Some(p) = prev {
        let mut d = Vec::new();
        write_pal_delta(&mut d, &pal, &p.pal, pw);
        if d.len() < pal_bytes.len() {
            pal_bytes = d;
            flags |= F_PAL;
        }
    }
    out.push(flags); // F_REF: needs the previous frame; F_PAL, F_TAB0..: needs its context
    out.extend_from_slice(&(g as u32).to_le_bytes());
    out.extend_from_slice(&(litn as u32).to_le_bytes());
    out.extend_from_slice(&pal_bytes);
    let mut bm = vec![0u8; tl.len().div_ceil(8)];
    for (ti, &p) in photo_tile.iter().enumerate() {
        if p {
            bm[ti / 8] |= 1 << (ti % 8);
        }
    }
    out.extend_from_slice(&bm);
    for (i, t) in t_s.iter().chain([&t_d, &t_dy, &t_dx]).enumerate() {
        if flags & (F_TAB0 << i) == 0 {
            t.write(&mut out);
        }
    }
    // photo tables only when there are photo tiles (the decoder knows from the bitmap)
    if fast {
        fastphoto::write_lengths(&mut out, &fast_lens);
    } else if !all_ph.is_empty() {
        for t in &t_ph {
            t.write(&mut out);
        }
    }
    // checksums: header+tables, then each band group and each photo tile group (F6)
    let c = hash32(&out);
    out.extend_from_slice(&c.to_le_bytes());
    for (bb, rl) in band_bytes.iter().zip(&rawls) {
        let g0 = out.len();
        for s in bb.iter().chain([rl]) {
            put_stream(&mut out, s);
        }
        let c = hash32(&out[g0..]);
        out.extend_from_slice(&c.to_le_bytes());
    }
    for (k, b) in ph_bytes.iter().enumerate() {
        let g0 = out.len();
        put_stream(&mut out, b);
        for raw in &ph_tiles[k].1 {
            put_stream(&mut out, raw);
        }
        let c = hash32(&out[g0..]);
        out.extend_from_slice(&c.to_le_bytes());
    }
    for bs in &fast_bytes {
        let g0 = out.len();
        for b in bs {
            put_stream(&mut out, b);
        }
        let c = hash32(&out[g0..]);
        out.extend_from_slice(&c.to_le_bytes());
    }
    lap("container");
    if prof {
        let sum = |k: usize| band_bytes.iter().map(|b| b[k].len()).sum::<usize>();
        let mut tb = Vec::new();
        let mut parts = Vec::new();
        for t in t_s.iter().chain([&t_d, &t_dy, &t_dx]) {
            let l0 = tb.len();
            t.write(&mut tb);
            parts.push(tb.len() - l0);
        }
        let tb_len: usize = parts.iter().enumerate().filter(|(i, _)| flags & (F_TAB0 << i) == 0).map(|(_, l)| l).sum();
        eprintln!(
            "  bytes: total {} palette {} (G={g}) lz-tables {} flags {flags:#04x} S {} D {} DY {} DX {} RAWL {} photo {} literals {} matches {}",
            out.len(), pal_bytes.len(), tb_len, sum(0), sum(1), sum(2), sum(3),
            rawls.iter().map(|r| r.len()).sum::<usize>(),
            ph_bytes.iter().map(|b| b.len()).sum::<usize>() + fast_bytes.iter().flatten().map(|b| b.len()).sum::<usize>(),
            st.literals, st.matches
        );
    }
    // remembered as the pixel bytes only, as the decoder sees them
    let pmask = if pw == 4 { u32::MAX } else { (1u32 << (8 * pw)) - 1 };
    let ctx = FrameCtx { pal: next_dict(pal.iter().map(|&(k, _)| k & pmask), prev), tabs: t_s.into_iter().chain([t_d, t_dy, t_dx]).collect() };
    (out, st, ctx)
}

/// What a frame leaves for the next one in a sequence: its palette (rank order) and its LZ tables
/// (S0, S1, D, DY, DX). A frame may code its palette against the previous palette and reuse
/// any of the previous tables instead of sending them.
#[derive(Clone, Debug, Default)]
pub struct FrameCtx {
    pal: Vec<u32>,
    tabs: Vec<Table>,
}

// frame flag bits (header byte 16)
const F_REF: u8 = 1; // copies from the previous frame's pixels
const F_PAL: u8 = 2; // palette coded against the previous frame's palette
const F_TAB0: u8 = 4; // bits 2..6: table S0, S1, D, DY, DX reused from the previous frame

/// Bits to code symbols with `counts` using table `t` (infinite if a used symbol has no slot).
fn table_cost(t: &Table, counts: &[u64]) -> f64 {
    if t.freq.len() != counts.len() {
        return f64::INFINITY;
    }
    let mut bits = 0.0;
    for (s, &c) in counts.iter().enumerate() {
        if c > 0 {
            if t.freq[s] == 0 {
                return f64::INFINITY;
            }
            bits += c as f64 * (t.scale as f64 - (t.freq[s] as f64).log2());
        }
    }
    bits
}

/// Colours a sequence remembers: this frame's palette, then the remembered colours it lacks.
const DICT_MAX: usize = 1 << 14;
fn next_dict(cur: impl Iterator<Item = u32>, prev: Option<&FrameCtx>) -> Vec<u32> {
    let mut v: Vec<u32> = cur.collect();
    if let Some(p) = prev {
        let set: std::collections::HashSet<u32> = v.iter().copied().collect();
        v.extend(p.pal.iter().filter(|k| !set.contains(k)).take(DICT_MAX.saturating_sub(set.len())));
    }
    v.truncate(DICT_MAX);
    v
}

/// Palette against the previous one: per entry varint 0 = new colour (raw bytes follow),
/// else 1 + zigzag(previous index - (last previous index + 1)).
fn write_pal_delta(out: &mut Vec<u8>, pal: &[(u32, u32)], prev: &[u32], pw: usize) {
    let mut idx = std::collections::HashMap::with_capacity(prev.len());
    for (i, &k) in prev.iter().enumerate() {
        idx.insert(k, i as i64);
    }
    let mut last = -1i64;
    let pmask = if pw == 4 { u32::MAX } else { (1u32 << (8 * pw)) - 1 };
    for &(k, _) in pal {
        match idx.get(&(k & pmask)) {
            Some(&p) => {
                let d = p - (last + 1);
                crate::bits::put_varint(out, 1 + ((d << 1) ^ (d >> 63)) as u64);
                last = p;
            }
            None => {
                out.push(0);
                out.extend_from_slice(&k.to_le_bytes()[..pw]);
            }
        }
    }
}

/// Raw bits of an escaped dy and zigzag dx: dy < rows, |dx| <= w / 2 + 1.
fn dist_esc_bits(w: usize, rows: usize) -> (u32, u32) {
    (bits_for(rows), bits_for(2 * w + 2))
}

/// Which values of a distance alphabet (escape symbol `esc`, escapes carry `raw_bits`) get a table
/// entry; the rest are sent as escapes. Same cost model as `pick_litn`.
fn pick_kept(vals: impl Iterator<Item = usize>, esc: usize, raw_bits: u32) -> Vec<bool> {
    let mut cnt = vec![0u32; esc + 1];
    for v in vals {
        cnt[v] += 1;
    }
    let total: f64 = cnt.iter().map(|&c| c as f64).sum::<f64>().max(1.0);
    let mut order: Vec<usize> = (0..esc).filter(|&v| cnt[v] > 0).collect();
    order.sort_unstable_by(|&a, &b| cnt[b].cmp(&cnt[a]).then(a.cmp(&b)));
    let mut esc_n: f64 = order.iter().map(|&v| cnt[v] as f64).sum::<f64>() + cnt[esc] as f64;
    let (mut in_cost, mut best, mut best_cost) = (0.0f64, order.len(), f64::MAX);
    for k in 0..=order.len() {
        let e = esc_n;
        let esc_cost = if e > 0.0 { e * ((total / e).log2() + raw_bits as f64) + 16.0 } else { 0.0 };
        if in_cost + esc_cost < best_cost {
            best = k;
            best_cost = in_cost + esc_cost;
        }
        if k < order.len() {
            let c = cnt[order[k]] as f64;
            in_cost += c * (total / c).log2() + 20.0;
            esc_n -= c;
        }
    }
    let mut keep = vec![false; esc];
    for &v in &order[..best] {
        keep[v] = true;
    }
    keep
}

/// Number of palette ranks that get their own rANS symbol; rarer colours are escapes with raw
/// rank bits. A table entry costs about 16 bits per context, so colours seen once or twice are
/// usually cheaper as escapes. `pal` is (colour, literal count), sorted by count descending.
fn pick_litn(pal: &[(u32, u32)], total: usize) -> usize {
    let g = pal.len();
    let lmax = g.min(LITN_MAX);
    let t = total.max(1) as f64;
    let (mut best, mut best_cost) = (lmax, f64::MAX);
    let (mut in_cost, mut esc) = (0.0f64, pal.iter().map(|p| p.1 as f64).sum::<f64>());
    for l in 0..=lmax {
        // ranks < l are in the table, the rest escape
        let esc_cost = if esc > 0.0 { esc * ((t / esc).log2() + bits_for((g - l).saturating_sub(1)) as f64) + 16.0 } else { 0.0 };
        if in_cost + esc_cost < best_cost {
            best = l;
            best_cost = in_cost + esc_cost;
        }
        if l < lmax {
            let c = pal[l].1 as f64;
            in_cost += c * (t / c).log2() + 16.0 * c.min(2.0);
            esc -= c;
        }
    }
    best
}

// ---------------------------------------------------------------- decoder
/// LZ copy of `len` bytes from `dst - dist` (may overlap: the pattern repeats with period `dist`).
/// Uses doubling block copies instead of a byte loop.
#[inline]
fn copy_periodic(buf: &mut [u8], dst: usize, dist: usize, len: usize) {
    let src = dst - dist;
    if dist >= len {
        buf.copy_within(src..src + len, dst);
        return;
    }
    let mut done = 0;
    while done < len {
        let c = (len - done).min(dist + done);
        buf.copy_within(src..src + c, dst + done);
        done += c;
    }
}

#[derive(Clone, Debug)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    /// 1 gray, 2 gray+alpha, 3 RGB, 4 RGBA (interleaved, 8 bits each)
    pub channels: usize,
    pub data: Vec<u8>,
}

struct LzTables<'a> {
    s: &'a [Table; 2],
    d: &'a Table,
    dy: &'a Table,
    dx: &'a Table,
    pal: &'a [[u8; 4]],
    litn: usize,
    esc_bits: u32,
    dyb: u32,
    dxb: u32,
}

/// One decoded LZ operation: literal (d == 0, a = palette rank) or copy (a = length, d = distance), at pixel i.
#[derive(Clone, Copy)]
struct Op {
    i: u32,
    a: u32,
    d: u32,
}

/// Phase 1: entropy-decode one band (rows y0..y1) into operations. Needs no pixels, so bands run in parallel.
/// Entropy-decode one band into operations, passed to `emit` in raster order.
fn decode_band_ops(mask: &Mask, w: usize, y0: usize, y1: usize, refd: usize, st: &[&[u8]; 5], t: &LzTables, mut emit: impl FnMut(Op)) -> Result<(), String> {
    let n = y1 * w;
    let litn = t.litn;
    let mut ds = Decoder::new(st[0]);
    let mut dd = Decoder::new(st[1]);
    let mut ddy = Decoder::new(st[2]);
    let mut ddx = Decoder::new(st[3]);
    let mut rawl = BitReader::new(st[4]);
    let any_photo = !mask.is_empty();
    let mut recent = init_recent(w, refd);
    let mut last_lit = true;
    let mut i = y0 * w;
    while i < n {
        if any_photo && mask.get(i) {
            i += 1;
            continue;
        }
        let s = ds.get(&t.s[last_lit as usize]);
        if s <= litn {
            let rk = if s < litn { s } else { litn + rawl.get(t.esc_bits) as usize };
            if rk >= t.pal.len() {
                return Err("bad literal".into());
            }
            emit(Op { i: i as u32, a: rk as u32, d: 0 });
            last_lit = true;
            i += 1;
        } else {
            let tok = (s - litn - 1) as u32;
            let len = hybrid_decode(tok, rawl.get(hybrid_extra_bits(tok))) as usize;
            let d = match dd.get(t.d) {
                0 => 1,
                1 => w,
                c @ 2..=5 => recent[c - 2],
                _ => {
                    let mut dy = ddy.get(t.dy);
                    if dy == DY_ESC {
                        dy = rawl.get(t.dyb) as usize;
                    }
                    let mut z = ddx.get(t.dx);
                    if z == DX_ESC {
                        z = rawl.get(t.dxb) as usize;
                    }
                    let dx = if z & 1 == 0 { (z >> 1) as i64 } else { -(((z + 1) >> 1) as i64) };
                    let d = (dy * w) as i64 - dx;
                    if d <= 0 {
                        return Err("bad distance".into());
                    }
                    let d = d as usize;
                    recent = [d, recent[0], recent[1], recent[2]];
                    d
                }
            };
            if len == 0 || d > i || len > n - i {
                return Err("bad match".into());
            }
            emit(Op { i: i as u32, a: len as u32, d: d as u32 });
            last_lit = false;
            i += len;
        }
    }
    if ds.overrun || dd.overrun || ddy.overrun || ddx.overrun || rawl.overrun {
        return Err("truncated or corrupt stream".into());
    }
    Ok(())
}

/// Read width, height and channels from the header without decoding. Check these before
/// decoding untrusted files: a few hundred bytes can describe a flat 65535 x 65535 image.
pub fn info(data: &[u8]) -> Result<(usize, usize, usize), String> {
    if data.starts_with(predictive::MAGIC) {
        return predictive::dims(data).map(|(w, h, _)| (w, h, 3));
    }
    let mut r = ByteReader::new(data);
    if r.bytes(4)? != MAGIC {
        return Err("not an SCX7 file".into());
    }
    let (w, h) = (r.u32()? as usize, r.u32()? as usize);
    let pw = r.u8()? as usize;
    if w == 0 || h == 0 || w > 65535 || h > 65535 || !(1..=4).contains(&pw) {
        return Err("bad header".into());
    }
    Ok((w, h, pw))
}

/// Decode a frame from `encode_frame`; `reference` is the previous frame's pixels, needed when the
/// frame was coded against it (ignored otherwise).
pub fn decode_frame(data: &[u8], reference: Option<&[u8]>, threads: usize) -> Result<Image, String> {
    decode_impl_ref(data, reference, None, threads, true).map(|r| r.0)
}

/// Decode a frame from `encode_frame_ctx`: `reference` and `ctx` come from the previous frame
/// (`ctx` from the previous call). Returns this frame's context for the next one.
pub fn decode_frame_ctx(data: &[u8], reference: Option<&[u8]>, ctx: Option<&FrameCtx>, threads: usize) -> Result<(Image, FrameCtx), String> {
    decode_impl_ref(data, reference, ctx, threads, true)
}

/// True if the frame was coded against the previous frame.
pub fn needs_reference(data: &[u8]) -> bool {
    data.len() > 16 && &data[..4] == MAGIC && data[16] & F_REF != 0
}

pub fn decode(data: &[u8]) -> Result<Image, String> {
    decode_threads(data, 1)
}

/// Decode using up to `threads` worker threads for photo tiles.
pub fn decode_threads(data: &[u8], threads: usize) -> Result<Image, String> {
    decode_impl(data, threads, true)
}

/// Decode without checksum verification. For fuzzing the parsers behind the checksums; no other use.
#[doc(hidden)]
pub fn decode_unchecked(data: &[u8]) -> Result<Image, String> {
    decode_impl(data, 1, false)
}

/// `decode_frame` with checksums off, for fuzzing.
#[doc(hidden)]
pub fn decode_frame_unchecked(data: &[u8], reference: Option<&[u8]>, ctx: Option<&FrameCtx>) -> Result<(Image, FrameCtx), String> {
    decode_impl_ref(data, reference, ctx, 1, false)
}

fn decode_impl(data: &[u8], threads: usize, verify: bool) -> Result<Image, String> {
    decode_impl_ref(data, None, None, threads, verify).map(|r| r.0)
}

fn decode_impl_ref(data: &[u8], reference: Option<&[u8]>, ctx: Option<&FrameCtx>, threads: usize, verify: bool) -> Result<(Image, FrameCtx), String> {
    decode_whole(data, reference.map(Cow::Borrowed), ctx, threads, verify)
}

/// `decode_frame_ctx` in the previous frame's buffer (empty = there is none): with a borrowed one, the frame, two
/// buffers for decoding and the previous frame are in memory together. On an error the previous frame is gone.
pub(crate) fn decode_next(data: &[u8], prev: Vec<u8>, ctx: Option<&FrameCtx>, threads: usize) -> Result<(Image, FrameCtx), String> {
    decode_whole(data, Some(Cow::Owned(prev)), ctx, threads, true)
}

fn decode_whole(data: &[u8], reference: Option<Cow<[u8]>>, ctx: Option<&FrameCtx>, threads: usize, verify: bool) -> Result<(Image, FrameCtx), String> {
    let (img, end, c) = decode_body(data, reference, None, ctx, threads, verify)?;
    if end != data.len() {
        return Err("trailing bytes after image".into());
    }
    Ok((img, c))
}

/// Decode the image; returns it and where the file ends. With `check` (the reference rows, if the frame has a
/// reference, then the frame's), the image is compared with that and not returned; see `check_rows`.
fn decode_body(data: &[u8], reference: Option<Cow<[u8]>>, check: Option<&[u8]>, ctx: Option<&FrameCtx>, threads: usize, verify: bool) -> Result<(Image, usize, FrameCtx), String> {
    if data.starts_with(predictive::MAGIC) {
        let img = match check {
            Some(px) => {
                let (w, h, _) = predictive::dims(data)?;
                predictive::verify(data, px, w, h)?;
                Image { width: w, height: h, channels: 3, data: Vec::new() }
            }
            None => predictive::decode(data, verify)?,
        };
        return Ok((img, data.len(), FrameCtx::default()));
    }
    let prof = std::env::var_os("SCX_PROF").is_some();
    let mut tp = tick();
    let mut lap = |name: &str| {
        if prof {
            eprintln!("  dec {name:10} {:7.2} ms", tp.elapsed().as_secs_f64() * 1e3);
            tp = tick();
        }
    };
    let mut r = ByteReader::new(data);
    if r.bytes(4)? != MAGIC {
        return Err("not an SCX7 file".into());
    }
    let w = r.u32()? as usize;
    let h = r.u32()? as usize;
    if w == 0 || h == 0 || w > 65535 || h > 65535 {
        return Err("bad dimensions".into());
    }
    let pw = r.u8()? as usize;
    if !(1..=4).contains(&pw) {
        return Err("bad channel format".into());
    }
    let nch = if pw <= 2 { 1 } else { 3 };
    let tlog = r.u8()?;
    if !(3..=12).contains(&tlog) {
        return Err("bad tile size".into());
    }
    let blog = r.u8()?;
    let fast = match r.u8()? {
        0 => false,
        1 => true,
        _ => return Err("bad photo mode".into()),
    };
    let flags = r.u8()?;
    if flags >= 0x80 || (flags & !F_REF != 0 && flags & F_REF == 0) {
        return Err("bad frame flags".into());
    }
    let has_ref = flags & F_REF != 0;
    // the previous frame's context: required when the frame reuses it, carried on with any reference
    if flags & !F_REF != 0 && ctx.is_none() {
        return Err("frame needs the previous frame's palette and tables (decode the sequence in order)".into());
    }
    let prev = if has_ref { ctx } else { None };
    let br = band_rows(h, blog);
    let nbands = h.div_ceil(br);
    let n = w * h;
    // a frame coded against the previous frame decodes below a copy of it
    let top = if has_ref { h } else { 0 };
    let refd = top * w;
    if check.is_some_and(|c| c.len() != (n + refd) * pw) {
        return Err("decodes to another size".into());
    }
    if has_ref && check.is_none() && reference.as_ref().map(|x| x.len()) != Some(n * pw) {
        return Err("frame needs the previous frame (same size and channels) to decode".into());
    }
    let g = r.u32()? as usize;
    if g > n {
        return Err("bad palette size".into());
    }
    let litn = r.u32()? as usize;
    if litn > g || litn > LITN_MAX {
        return Err("bad literal count".into());
    }
    let pal: Vec<[u8; 4]> = if flags & F_PAL != 0 {
        let pp = &prev.unwrap().pal;
        let mut v = Vec::with_capacity(g);
        let mut last = -1i64;
        for _ in 0..g {
            let c = r.varint()?;
            let mut e = [0u8; 4];
            if c == 0 {
                e[..pw].copy_from_slice(r.bytes(pw)?);
            } else {
                let z = (c - 1) as i64;
                let p = last + 1 + ((z >> 1) ^ -(z & 1));
                if p < 0 || p as usize >= pp.len() {
                    return Err("bad palette reference".into());
                }
                e = pp[p as usize].to_le_bytes();
                last = p;
            }
            v.push(e);
        }
        v
    } else {
        r.bytes(g * pw)?.chunks_exact(pw).map(|p| {
            let mut e = [0u8; 4];
            e[..pw].copy_from_slice(p);
            e
        }).collect()
    };
    let esc_bits = bits_for(g.saturating_sub(litn + 1));
    let s_alpha = litn + 1 + 64;
    // tile rects are computed on demand: a small file may claim a huge image, and a tile list
    // would be allocated before any data is checked
    let tsz = 1usize << tlog;
    let tcols = w.div_ceil(tsz);
    let ntiles = tcols * h.div_ceil(tsz);
    let bm = r.bytes(ntiles.div_ceil(8))?;
    let photo_tile = |ti: usize| bm[ti / 8] >> (ti % 8) & 1 == 1;
    let rect = |ti: usize| {
        let (x0, y0) = (ti % tcols * tsz, ti / tcols * tsz);
        TileRect { x0, y0: y0 + top, tw: tsz.min(w - x0), th: tsz.min(h - y0) }
    };

    let alphas = [s_alpha, s_alpha, D_ALPHA, DY_ESC + 1, DX_ESC + 1];
    let mut tabs: Vec<Table> = Vec::with_capacity(5);
    for (i, &a) in alphas.iter().enumerate() {
        if flags & (F_TAB0 << i) != 0 {
            let t = &prev.unwrap().tabs[i];
            if t.freq.len() != a {
                return Err("reused table does not fit".into());
            }
            tabs.push(t.clone());
        } else {
            tabs.push(Table::read(&mut r, a)?);
        }
    }
    let t_dx = tabs.pop().unwrap();
    let t_dy = tabs.pop().unwrap();
    let t_d = tabs.pop().unwrap();
    let t_s = [tabs.remove(0), tabs.remove(0)];
    let mut t_ph = Vec::with_capacity(PH_TABLES);
    let mut fast_tab = None;
    let any_ph = (0..ntiles).any(|t| photo_tile(t));
    if fast && any_ph {
        fast_tab = Some(fastphoto::DecTables::read(r.bytes(3 * fastphoto::FP_ALPHA / 2)?)?);
    } else if !fast && any_ph {
        for _ in 0..PH_TABLES {
            t_ph.push(Table::read_opt(&mut r, PH_ALPHA, false)?);
        }
    }
    if hash32(&data[..r.pos]) != r.u32()? && verify {
        return Err("corrupt header (checksum)".into());
    }
    let mut band_streams: Vec<[&[u8]; 5]> = Vec::with_capacity(nbands);
    for b in 0..nbands {
        let g0 = r.pos;
        let mut parts = [&[][..]; 5];
        for p in parts.iter_mut() {
            let len = r.u32()? as usize;
            *p = r.bytes(len)?;
        }
        if hash32(&data[g0..r.pos]) != r.u32()? && verify {
            return Err(format!("corrupt band {b} (checksum)"));
        }
        band_streams.push(parts);
    }
    let all_ph: Vec<usize> = (0..ntiles).filter(|&t| photo_tile(t)).collect();
    let ph_list: Vec<usize> = if fast { vec![] } else { all_ph.clone() };
    let mut ph_flat = if ph_list.is_empty() { None } else { Some(rans::FlatTables::new(&t_ph, PH_SCALE, nch * PH_CTX)?) };
    let mut ph_streams = Vec::with_capacity(ph_list.len());
    for &t in &ph_list {
        let g0 = r.pos;
        let mut parts = [&[][..]; 4];
        for p in parts.iter_mut() {
            let len = r.u32()? as usize;
            *p = r.bytes(len)?;
        }
        if hash32(&data[g0..r.pos]) != r.u32()? && verify {
            return Err(format!("corrupt photo tile {t} (checksum)"));
        }
        ph_streams.push(parts);
    }
    let fast_list: Vec<usize> = if fast { all_ph.clone() } else { vec![] };
    let mut fast_streams = Vec::with_capacity(fast_list.len());
    for &t in &fast_list {
        let g0 = r.pos;
        let mut parts = [&[][..]; 3];
        for p in parts.iter_mut() {
            let len = r.u32()? as usize;
            *p = r.bytes(len)?;
        }
        if hash32(&data[g0..r.pos]) != r.u32()? && verify {
            return Err(format!("corrupt photo tile {t} (checksum)"));
        }
        fast_streams.push(parts);
    }

    lap("header+tbl");
    let owned = matches!(reference, Some(Cow::Owned(_)));
    let mut rgb = match reference {
        _ if check.is_some() => Vec::new(),
        Some(Cow::Owned(mut r)) => {
            // One buffer, of two frames, for a whole sequence. One that grows after each key frame costs its size
            // every time on macOS, where realloc does not give the old pages back.
            let (need, two) = ((n + refd) * pw, 2 * n * pw);
            if r.capacity() < two {
                let mut v = vec![0u8; two.max(need)];
                if has_ref {
                    v[..r.len()].copy_from_slice(&r);
                }
                v.truncate(need);
                v
            } else {
                r.truncate(refd * pw);
                r.resize(need, 0);
                r
            }
        }
        r => {
            let mut rgb = vec![0u8; (n + refd) * pw];
            if let (true, Some(r)) = (has_ref, r) {
                rgb[..r.len()].copy_from_slice(&r);
            }
            rgb
        }
    };
    let any_photo = !all_ph.is_empty();
    let mut mask = Mask::default();
    if any_photo {
        mask = Mask::new(n + refd);
        // decode in place, one tile per work item; tiles are disjoint rectangles of rgb
        let out = SharedOut { ptr: rgb.as_mut_ptr(), len: rgb.len() };
        // a decoded row: kept, or compared; false when it is wrong
        let put = |at: usize, row: &[u8]| match check {
            Some(c) => c[at..at + row.len()] == *row,
            None => {
                out.write(at, row);
                true
            }
        };
        if let Some(tab) = &fast_tab {
            let ok: Vec<bool> = par_map(fast_list.len(), threads, |k| {
                let rect = &rect(fast_list[k]);
                let s = &fast_streams[k];
                let mut br = [BitReader::new(s[0]), BitReader::new(s[1]), BitReader::new(s[2])];
                let (mut tmp, mut right) = (Vec::new(), true);
                fastphoto::decode_tile(rect.tw, rect.th, nch, &mut br, tab, |y, row| {
                    right &= put(((rect.y0 + y) * w + rect.x0) * pw, rgb_to_pw(row, pw, &mut tmp));
                }) && right
            });
            if ok.iter().any(|&g| !g) {
                return Err("corrupt photo tile".into());
            }
        }
        let tile = |k: usize, ft: &rans::FlatTables| {
            let rect = &rect(ph_list[k]);
            let st = &ph_streams[k];
            let mut dec = rans::MultiDecoder::<3>::new(st[0]);
            let mut raw = [BitReader::new(st[1]), BitReader::new(st[2]), BitReader::new(st[3])];
            let (mut tmp, mut right) = (Vec::new(), true);
            photo::decode_tile(rect.tw, rect.th, nch, &mut dec, ft, &mut raw, |y, row| {
                right &= put(((rect.y0 + y) * w + rect.x0) * pw, rgb_to_pw(row, pw, &mut tmp));
            });
            right && dec.at_end() && !raw.iter().any(|r| r.overrun)
        };
        if let Some(ft) = &mut ph_flat {
            let ok = par_map(ph_list.len(), threads, |k| tile(k, ft));
            // the streams passed their checksums, so the tables may be ones that a version before 0.3.1 wrote wrong
            if ok.contains(&false) && (check.is_some() || !repair_tables(&t_ph[..nch * PH_CTX], ft, &ok, |k, ft| (tile(k, ft), rect(ph_list[k]).tw * rect(ph_list[k]).th))) {
                return Err("corrupt photo tile".into());
            }
        }
        for &t in &all_ph {
            mask.set_rect(w, &rect(t));
        }
    }
    lap("photo");
    let (dyb, dxb) = dist_esc_bits(w, top + h);
    let tabs = LzTables { s: &t_s, d: &t_d, dy: &t_dy, dx: &t_dx, pal: &pal, litn, esc_bits, dyb, dxb };
    let lz = LzRun { check, mask: &mask, w, h, top, br, nbands, streams: &band_streams, tabs: &tabs, threads };
    match pw {
        1 => run_lz::<1>(&mut rgb, &lz)?,
        2 => run_lz::<2>(&mut rgb, &lz)?,
        3 => run_lz::<3>(&mut rgb, &lz)?,
        _ => run_lz::<4>(&mut rgb, &lz)?,
    }
    lap("to_rgb");
    let data = if top == 0 || check.is_some() {
        rgb
    } else if owned {
        rgb.copy_within(refd * pw.., 0); // the caller gives the buffer back for the next frame
        rgb.truncate(n * pw);
        rgb
    } else {
        rgb.split_off(refd * pw)
    };
    drop(lz);
    drop(tabs);
    let [s0, s1] = t_s;
    let ctx = FrameCtx { pal: next_dict(pal.iter().map(|e| u32::from_le_bytes(*e)), prev), tabs: vec![s0, s1, t_d, t_dy, t_dx] };
    Ok((Image { width: w, height: h, channels: pw, data }, r.pos, ctx))
}

/// Pixels that `repair_tables` may decode before it gives up: bounds the time a corrupt file can take.
const REPAIR_PX: usize = 1 << 26;

/// Find the photo tables that a version before 0.3.1 wrote wrong (`Table::before_0_3_1`), and put the right ones in
/// `ft`. `ok` = tiles that decode already; `tile(k, ft)` decodes tile k in place and returns (it is right, its pixels).
/// Each other tile gets the fewest changes that make it decode. So a change is one that this tile needs, and the
/// tiles that decoded without it do not use what it changes.
fn repair_tables(tabs: &[Table], ft: &mut rans::FlatTables, ok: &[bool], tile: impl Fn(usize, &rans::FlatTables) -> (bool, usize)) -> bool {
    let mut alt: Vec<(usize, Table)> = tabs.iter().enumerate().flat_map(|(ti, t)| t.before_0_3_1().into_iter().map(move |a| (ti, a))).collect();
    let mut left = REPAIR_PX;
    for k in (0..ok.len()).filter(|&k| !ok[k]) {
        // damaged files have 1 to 4 such tables; every set of them is tried, the small ones first
        let mut sets: Vec<u32> = (0..1 << alt.len().min(12)).collect();
        sets.sort_by_key(|s| s.count_ones());
        let found = sets.into_iter().find(|set| {
            if left == 0 {
                return false;
            }
            for (ti, _) in &alt {
                ft.set(*ti, &tabs[*ti]);
            }
            for (_, (ti, t)) in alt.iter().enumerate().filter(|(i, _)| set >> i & 1 == 1) {
                ft.set(*ti, t);
            }
            let (good, px) = tile(k, ft);
            left = left.saturating_sub(px.max(1 << 14)); // a try on a tiny tile still costs its tables
            good
        });
        let Some(set) = found else { return false };
        let done: Vec<usize> = (0..alt.len()).filter(|i| set >> i & 1 == 1).map(|i| alt[i].0).collect();
        alt.retain(|a| !done.contains(&a.0)); // a changed table stays changed
    }
    true
}

struct LzRun<'a> {
    check: Option<&'a [u8]>,
    mask: &'a Mask,
    w: usize,
    h: usize,
    top: usize,
    br: usize,
    nbands: usize,
    streams: &'a [[&'a [u8]; 5]],
    tabs: &'a LzTables<'a>,
    threads: usize,
}

#[inline(always)]
fn exec_op<const PW: usize>(rgb: &mut [u8], pal: &[[u8; 4]], op: Op) {
    let i = op.i as usize;
    if op.d == 0 {
        rgb[PW * i..PW * i + PW].copy_from_slice(&pal[op.a as usize][..PW]);
    } else {
        copy_periodic(rgb, PW * i, PW * op.d as usize, PW * op.a as usize);
    }
}

/// True if `op` gives the pixels that `px` has at its place.
#[inline(always)]
fn same_op<const PW: usize>(px: &[u8], pal: &[[u8; 4]], op: Op) -> bool {
    let i = PW * op.i as usize;
    if op.d == 0 {
        px[i..i + PW] == pal[op.a as usize][..PW]
    } else {
        let (d, len) = (PW * op.d as usize, PW * op.a as usize);
        px[i..i + len] == px[i - d..i - d + len]
    }
}

fn run_lz<const PW: usize>(rgb: &mut [u8], z: &LzRun) -> Result<(), String> {
    let pal = z.tabs.pal;
    let Some(px) = z.check else {
        return each_op(z, |op| exec_op::<PW>(rgb, pal, op));
    };
    let mut same = true;
    each_op(z, |op| same &= same_op::<PW>(px, pal, op))?;
    if same { Ok(()) } else { Err("decodes to other pixels".into()) }
}

/// LZ bands: one thread runs each operation as soon as it is decoded (no operation buffer); with more
/// threads, bands are entropy-decoded in parallel in groups of `threads`, then run in raster order
/// (sources are always earlier pixels). Only one group's operations are alive at a time.
fn each_op(z: &LzRun, mut run: impl FnMut(Op)) -> Result<(), String> {
    let band = |bi: usize| (z.top + bi * z.br, z.top + ((bi + 1) * z.br).min(z.h));
    let refd = z.top * z.w;
    if z.threads <= 1 {
        for bi in 0..z.nbands {
            let (y0, y1) = band(bi);
            decode_band_ops(z.mask, z.w, y0, y1, refd, &z.streams[bi], z.tabs, &mut run)?;
        }
        return Ok(());
    }
    for g0 in (0..z.nbands).step_by(z.threads) {
        let g1 = (g0 + z.threads).min(z.nbands);
        let band_ops = par_map(g1 - g0, z.threads, |k| {
            let bi = g0 + k;
            let (y0, y1) = band(bi);
            let mut ops = Vec::with_capacity(z.streams[bi][0].len());
            decode_band_ops(z.mask, z.w, y0, y1, refd, &z.streams[bi], z.tabs, |op| ops.push(op)).map(|_| ops)
        });
        for ops in band_ops {
            for op in ops? {
                run(op);
            }
        }
    }
    Ok(())
}

/// A photo row (packed RGB) in the image's pixel format; photo tiles are opaque.
fn rgb_to_pw<'a>(row: &'a [u8], pw: usize, tmp: &'a mut Vec<u8>) -> &'a [u8] {
    if pw == 3 {
        return row;
    }
    tmp.clear();
    for p in row.chunks_exact(3) {
        match pw {
            1 => tmp.push(p[0]),
            2 => tmp.extend_from_slice(&[p[0], 255]),
            _ => tmp.extend_from_slice(&[p[0], p[1], p[2], 255]),
        }
    }
    tmp
}

#[cfg(test)]
mod tests {
    use super::*;
    thread_local! {
        /// How many of the next checks in `encode_checked` fail; None = none, and a check that fails is a bug.
        pub static SPOIL: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    }
    pub fn spoil(check: Result<FrameCtx, String>) -> Result<FrameCtx, String> {
        if let Some(n) = SPOIL.get().filter(|&n| n > 0) {
            SPOIL.set(Some(n - 1));
            check.expect("the frame was right");
            return Err("spoiled".into());
        }
        check
    }
    #[test]
    fn a_frame_that_fails_its_check_is_coded_again() {
        let (w, h) = (160, 96);
        let fr: Vec<Vec<u8>> = (0..9).map(|t| (0..w * h * 3).map(|i| if (i / 3 % w + 5 * t) / 9 % 4 == 0 { 40 * t as u8 } else { 230 }).collect()).collect();
        let key = |f: &[u8]| !needs_reference(f);
        for bad in [1, 2] {
            let mut s = seq::SeqEncoder::new(w, h, 3, 4, &Options::default()).unwrap();
            let mut g = seq::SeqEncoder::grouped(w, h, 3, 9, &Options::default()).unwrap();
            for (k, f) in fr.iter().enumerate() {
                SPOIL.set(Some(if k == 2 { bad } else { 0 }));
                s.add(f).unwrap();
                SPOIL.set(Some(if k == 8 { bad } else { 0 })); // the group is coded with its last frame
                g.add(f).unwrap();
            }
            let (s, g) = (s.finish(), g.finish());
            // coded again as a key frame, and the regular ones (every 4th) stay where readers look for them
            assert_eq!(seq::frames(&s).unwrap().into_iter().map(key).collect::<Vec<_>>(), [0, 1, 2, 3, 4, 5, 6, 7, 8].map(|k| k % 4 == 0 || k == 2));
            for data in [s, g] {
                let mut n = 0;
                seq::decode_sequence(&data, 1, |k, img| {
                    assert!(img.data == fr[k], "frame {k}");
                    n += 1;
                }).unwrap();
                assert_eq!(n, fr.len());
            }
        }
        // nothing is returned when no setting gives the right pixels, and the encoder goes on after it
        let mut s = seq::StreamEncoder::new(w, h, 3, 60, &Options::default()).unwrap();
        let first = s.encode(&fr[0], false).unwrap().to_vec();
        SPOIL.set(Some(3));
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.encode(&fr[1], false).map(|_| ()))).is_err());
        let next = s.encode(&fr[2], false).unwrap().to_vec();
        SPOIL.set(None);
        let (a, ctx) = decode_frame_ctx(&first, None, None, 1).unwrap();
        assert!(decode_frame_ctx(&next, Some(&a.data), Some(&ctx), 1).unwrap().0.data == fr[2]);
        // group mode: a refused frame is not in the file, also when it is given again
        for again in [false, true] {
            let mut g = seq::SeqEncoder::grouped(w, h, 3, 4, &Options::default()).unwrap();
            let mut want = Vec::new();
            for (k, f) in fr.iter().enumerate() {
                SPOIL.set(Some(if k == 3 { 3 } else { 0 }));
                let mut ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| g.add(f).unwrap())).is_ok();
                assert_eq!(ok, k != 3);
                if again && !ok {
                    ok = g.add(f).is_ok();
                }
                if ok {
                    want.push(f);
                }
            }
            let mut n = 0;
            seq::decode_sequence(&g.finish(), 1, |k, img| {
                assert!(img.data == *want[k], "frame {k}");
                n += 1;
            }).unwrap();
            assert_eq!(n, want.len());
        }
        SPOIL.set(None);
    }
    fn roundtrip(rgb: &[u8], w: usize, h: usize) -> usize {
        for l in [0, 9] {
            let (enc, _) = encode(rgb, w, h, &Options::level(l));
            assert_eq!(decode(&enc).expect("decode").data, rgb, "level {l}");
        }
        let (enc, _) = encode(rgb, w, h, &Options::default());
        let img = decode(&enc).expect("decode");
        assert_eq!(img.data, rgb);
        enc.len()
    }
    #[test]
    fn synthetic_images() {
        // flat, stripes, noise, mixed, tiny, odd sizes
        let (w, h) = (300, 200);
        let mut st = 1u32;
        let mut rnd = || {
            st ^= st << 13;
            st ^= st >> 17;
            st ^= st << 5;
            st
        };
        let flat = vec![7u8; w * h * 3];
        roundtrip(&flat, w, h);
        let stripes: Vec<u8> = (0..w * h * 3).map(|i| ((i / 3 % w) / 7 * 40) as u8).collect();
        roundtrip(&stripes, w, h);
        let noise: Vec<u8> = (0..w * h * 3).map(|_| rnd() as u8).collect();
        roundtrip(&noise, w, h);
        let mut mixed = stripes.clone();
        for y in 50..180 {
            for x in 20..250 {
                for c in 0..3 {
                    mixed[(y * w + x) * 3 + c] = ((x * 3 + y * 2 + c * 50) as u32 + rnd() % 9) as u8;
                }
            }
        }
        roundtrip(&mixed, w, h);
        roundtrip(&[1, 2, 3], 1, 1);
        let small: Vec<u8> = (0..5 * 3 * 3).map(|_| (rnd() % 3) as u8 * 100).collect();
        roundtrip(&small, 5, 3);
        // many colours (> LITN_MAX) in text mode
        let many: Vec<u8> = (0..w * h).flat_map(|i| { let v = (i * 7919 % 9000) as u32; [(v >> 8) as u8, v as u8, 0] }).collect();
        roundtrip(&many, w, h);
    }
    #[test]
    fn sequences_with_reference_frames() {
        // a UI-like frame with a noisy "photo" block, then scroll, edit and photo-change steps
        let (w, h) = (320, 240);
        let mut st = 7u32;
        let mut rnd = || {
            st ^= st << 13;
            st ^= st >> 17;
            st ^= st << 5;
            st
        };
        let base: Vec<u8> = (0..w * h).flat_map(|i| { let (x, y) = (i % w, i / w); let v = if (x / 6 + y / 9) % 5 == 0 { 30 } else { 230 }; [v, v, v] }).collect();
        let mut frames = vec![base.clone()];
        let mut f = base.clone();
        for y in 60..160 {
            for x in 200..300 {
                for c in 0..3 {
                    f[(y * w + x) * 3 + c] = (x * 2 + y + c * 40) as u8 ^ (rnd() % 16) as u8;
                }
            }
        }
        frames.push(f.clone());
        let mut g = f.clone();
        g.copy_within(7 * w * 3.., 0); // scroll up 7 rows
        frames.push(g.clone());
        g[(10 * w + 10) * 3] ^= 0xFF; // one pixel edit
        frames.push(g.clone());
        for ch in [1usize, 3, 4] {
            let fr: Vec<Vec<u8>> = frames.iter().map(|f| f.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 200][..ch].to_vec()).collect()).collect();
            let refs: Vec<&[u8]> = fr.iter().map(|f| &f[..]).collect();
            for (key, lvl) in [(1usize, 5u32), (2, 0), (60, 5)] {
                let data = seq::encode_sequence(&refs, w, h, ch, key, &Options::level(lvl));
                let mut n = 0;
                seq::decode_sequence(&data, 2, |k, img| {
                    assert_eq!(img.data, refs[k], "channels {ch} key {key} frame {k}");
                    n += 1;
                })
                .unwrap();
                assert_eq!(n, refs.len());
                let last = seq::decode_sequence_frame(&data, refs.len() - 1, 1).unwrap();
                assert_eq!(last.data, refs[refs.len() - 1]);
            }
        }
        // longer chains: new colours appear and old ones return, so frames mix raw and
        // dictionary palettes and reused and new tables
        let mut chain = vec![base.clone()];
        let mut cur = base.clone();
        for t in 0..14usize {
            for y in (t * 13 % 200)..(t * 13 % 200 + 30) {
                for x in (t * 37 % 250)..(t * 37 % 250 + 60) {
                    let v = if (x + y) % 7 < 3 { (t * 40 + x) as u8 } else { (t % 3 * 90) as u8 };
                    cur[(y * w + x) * 3..(y * w + x) * 3 + 3].copy_from_slice(&[v, v ^ 0x55, (t * 17) as u8]);
                }
            }
            if t % 4 == 3 {
                cur = base.clone(); // back to colours seen frames ago
            }
            chain.push(cur.clone());
        }
        let refs: Vec<&[u8]> = chain.iter().map(|f| &f[..]).collect();
        let data = seq::encode_sequence(&refs, w, h, 3, 60, &Options::default());
        seq::decode_sequence(&data, 2, |k, img| assert_eq!(img.data, refs[k], "chain frame {k}")).unwrap();
        for k in [5, refs.len() - 1] {
            assert_eq!(seq::decode_sequence_frame(&data, k, 1).unwrap().data, refs[k]);
        }
        // group mode: whole run, groups with a short last one, one frame a group; every channel
        // count, level and thread count; jumps and steps across groups
        for ch in 1usize..=4 {
            let fr: Vec<Vec<u8>> = frames.iter().chain(&chain).map(|f| f.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 200][..ch].to_vec()).collect()).collect();
            for (group, lvl, threads) in [(60usize, 5u32, 1usize), (7, 5, 3), (7, 0, 1), (1, 1, 2)] {
                let opt = Options { threads, ..Options::level(lvl) };
                let mut e = seq::SeqEncoder::grouped(w, h, ch, group, &opt).unwrap();
                fr.iter().for_each(|f| { e.add(f).unwrap(); });
                assert_eq!(e.len(), fr.len());
                let data = e.finish();
                assert_eq!((&data[..4], seq::sequence_len(&data).unwrap()), (&b"SCXG"[..], fr.len()));
                assert!(seq::frames(&data).is_err());
                let mut n = 0;
                seq::decode_sequence(&data, 2, |k, img| {
                    assert_eq!((img.width, img.height, img.channels), (w, h, ch));
                    assert!(img.data == fr[k], "channels {ch} group {group} level {lvl} frame {k}");
                    n += 1;
                })
                .unwrap();
                assert_eq!(n, fr.len());
                let mut d = seq::SeqDecoder::new(&data, 1).unwrap();
                for k in [fr.len() - 1, 0, 8, 6, 7] {
                    assert!(d.frame(k).unwrap().data == fr[k], "group {group} jump to {k}");
                    if let Some(img) = d.next().unwrap() {
                        assert!(img.data == fr[k + 1], "group {group} after {k}");
                    }
                }
                assert!(d.frame(fr.len()).is_err());
                // damaged files: an error, never a wrong frame or a panic
                for at in (0..data.len()).step_by(data.len() / 60 + 1) {
                    let mut bad = data.clone();
                    bad[at] ^= 0x15;
                    let _ = seq::decode_sequence(&bad, 1, |k, img| assert!(img.data == fr[k], "byte {at} changed, frame {k} wrong"));
                    assert!(seq::decode_sequence(&data[..at], 1, |_, _| ()).is_err(), "cut at {at}");
                }
            }
        }
        // the frame decoder: jumps back and forward across key frames, then steps on
        let data4 = seq::encode_sequence(&refs, w, h, 3, 4, &Options::default());
        let mut d = seq::SeqDecoder::new(&data4, 2).unwrap();
        assert_eq!((d.len(), d.dims), (refs.len(), (w, h, 3)));
        for k in [10usize, 3, 4, 6, 14, 0, 9, 9, 8] {
            assert_eq!(d.frame(k).unwrap().data, refs[k], "jump to {k}");
            match d.next().unwrap() {
                Some(img) => assert_eq!(img.data, refs[k + 1], "after {k}"),
                None => assert_eq!(k, refs.len() - 1),
            }
        }
        assert!(d.frame(refs.len()).is_err());
        // random chains: stripes of colours from a pool, sometimes many new ones at once; checks
        // that frames with plain palettes, dictionary palettes and reused tables all occur
        let mut kinds = [0usize; 3];
        for seed in 1..6u32 {
            let mut st = seed * 2654435761;
            let mut rnd = |m: usize| {
                st ^= st << 13;
                st ^= st >> 17;
                st ^= st << 5;
                st as usize % m
            };
            let pool: Vec<[u8; 3]> = (0..400).map(|_| [rnd(256) as u8, rnd(256) as u8, rnd(256) as u8]).collect();
            let mut cur = base.clone();
            let mut fr = vec![cur.clone()];
            for _ in 0..24 {
                let stripes = if rnd(4) == 0 { 40 } else { 3 };
                for _ in 0..stripes {
                    let big = rnd(3) == 0;
                    let (y0, x0, c0, nc) = (rnd(h - 8), rnd(w - 40), rnd(400), 1 + rnd(if big { 300 } else { 12 }));
                    for y in y0..y0 + 8 {
                        for x in x0..x0 + 40 {
                            cur[(y * w + x) * 3..(y * w + x) * 3 + 3].copy_from_slice(&pool[(c0 + (x * 7 + y) % nc) % 400]);
                        }
                    }
                }
                fr.push(cur.clone());
            }
            let refs: Vec<&[u8]> = fr.iter().map(|f| &f[..]).collect();
            let data = seq::encode_sequence(&refs, w, h, 3, 60, &Options::default());
            let hdr = 12 + 4 * refs.len();
            let mut pos = hdr;
            for k in 0..refs.len() {
                let len = u32::from_le_bytes(data[12 + 4 * k..16 + 4 * k].try_into().unwrap()) as usize;
                let f = data[pos + 16];
                if k > 0 {
                    kinds[0] += (f == F_REF) as usize;
                    kinds[1] += (f & F_PAL != 0) as usize;
                    kinds[2] += (f >= F_TAB0) as usize;
                }
                pos += len;
            }
            seq::decode_sequence(&data, 2, |k, img| assert_eq!(img.data, refs[k], "seed {seed} frame {k}")).unwrap();
        }
        assert!(kinds.iter().all(|&c| c > 0), "frame kinds not all covered: {kinds:?}");
        // a frame coded against a reference cannot decode without it, or with the wrong size
        let (enc, _) = encode_frame(&frames[3], Some(&frames[2]), w, h, 3, &Options::default());
        assert!(needs_reference(&enc));
        assert!(decode_frame(&enc, None, 1).is_err());
        assert!(decode_frame(&enc, Some(&frames[2][..100]), 1).is_err());
        assert_eq!(decode_frame(&enc, Some(&frames[2]), 1).unwrap().data, frames[3]);
        // the unchanged frame costs almost nothing
        let (same, _) = encode_frame(&frames[2], Some(&frames[2]), w, h, 3, &Options::default());
        assert!(same.len() < 200, "identical frame took {} bytes", same.len());
    }
    /// Writes fuzz seeds (single images and reference frames) to $SCX_SEED_DIR.
    /// `SCX_SEED_DIR=/tmp/seeds cargo test --release -- --ignored write_fuzz_seeds`
    /// Do not write over the seeds in the repository: tests/golden.rs needs them as they are.
    #[test]
    #[ignore]
    fn write_fuzz_seeds() {
        let dir = std::env::var("SCX_SEED_DIR").expect("set SCX_SEED_DIR");
        let (w, h) = (96usize, 64usize);
        let ui: Vec<u8> = (0..w * h).flat_map(|i| { let (x, y) = (i % w, i / w); let v = if (x / 5 + y / 7) % 4 == 0 { 20 } else { 240 }; [v, v / 2, 255 - v] }).collect();
        let mut st = 1u32;
        let photo: Vec<u8> = (0..w * h * 3).map(|i| { st = st.wrapping_mul(1664525).wrapping_add(1013904223); (i / 3 % w + i / (3 * w)) as u8 ^ (st >> 28) as u8 }).collect();
        let mut scrolled = ui.clone();
        scrolled.copy_within(5 * w * 3.., 0);
        let mut edited = scrolled.clone();
        for x in 10..40 {
            edited[(30 * w + x) * 3] = 7;
        }
        let imgs = [&ui, &photo, &scrolled];
        let mut n = 0;
        for ch in [1usize, 2, 3, 4] {
            let conv = |f: &Vec<u8>| -> Vec<u8> { f.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 128][..ch].to_vec()).collect() };
            for lvl in [0u32, 5] {
                let opt = Options::level(lvl);
                for (i, f) in imgs.iter().enumerate() {
                    let (enc, _) = encode_pixels(&conv(f), w, h, ch, &opt);
                    std::fs::write(format!("{dir}/i{i}_c{ch}_l{lvl}.scx"), enc).unwrap();
                    n += 1;
                }
                for (i, (cur, prev)) in [(&scrolled, &ui), (&edited, &scrolled), (&photo, &ui), (&ui, &ui)].iter().enumerate() {
                    let (enc, _) = encode_frame(&conv(cur), Some(&conv(prev)), w, h, ch, &opt);
                    std::fs::write(format!("{dir}/r{i}_c{ch}_l{lvl}.scx"), enc).unwrap();
                    n += 1;
                }
            }
        }
        // sequences for the seq target: scroll, edits, a return to old colours, a photo change
        let fr: Vec<&[u8]> = vec![&ui, &scrolled, &edited, &ui, &photo, &edited];
        for ch in [1usize, 3, 4] {
            let conv: Vec<Vec<u8>> = fr.iter().map(|f| f.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 99][..ch].to_vec()).collect()).collect();
            let r: Vec<&[u8]> = conv.iter().map(|f| &f[..]).collect();
            for (key, lvl) in [(60usize, 5u32), (3, 0)] {
                std::fs::write(format!("{dir}/q_c{ch}_k{key}_l{lvl}.scxq"), seq::encode_sequence(&r, w, h, ch, key, &Options::level(lvl))).unwrap();
                n += 1;
            }
        }
        eprintln!("wrote {n} seeds to {dir}");
    }

    #[test]
    fn corrupt_input_never_panics() {
        let (w, h) = (64, 48);
        let img: Vec<u8> = (0..w * h * 3).map(|i| ((i * 31) % 251) as u8).collect();
        let (enc, _) = encode(&img, w, h, &Options::default());
        let mut st = 99u32;
        for k in 0..2000 {
            let mut c = enc.clone();
            st = st.wrapping_mul(1664525).wrapping_add(1013904223);
            let p = st as usize % c.len();
            c[p] ^= 1 << (k % 8);
            if k % 7 == 0 {
                c.truncate(p);
            }
            let _ = decode_unchecked(&c);
        }
    }

    #[test]
    fn channel_formats() {
        let (w, h) = (300, 200);
        for ch in 1..=4usize {
            // alpha: 0 = opaque, 1 = gradient everywhere, 2 = transparent only in the text half
            for alpha in 0..3 {
                let px: Vec<u8> = (0..w * h * ch)
                    .map(|i| {
                        let (p, c) = (i / ch, i % ch);
                        let (x, y) = (p % w, p / w);
                        let is_a = ch % 2 == 0 && c == ch - 1;
                        if is_a {
                            match alpha {
                                0 => 255,
                                1 => (x * 3) as u8,
                                _ => if x < 150 { (y % 7 * 30) as u8 } else { 255 },
                            }
                        } else if x < 150 {
                            ((y / 9 + x / 6) * 50 + c * 30) as u8
                        } else {
                            // noisy smooth region: photo tiles (gray formats: same value in every colour channel)
                            let cc = if ch < 3 { 0 } else { c };
                            ((x * 3 + y * 2 + cc * 50) as u32 + ((p * 2654435761usize) >> 20) as u32 % 9) as u8
                        }
                    })
                    .collect();
                for l in [0, 5] {
                    let (enc, st) = encode_pixels(&px, w, h, ch, &Options::level(l));
                    if alpha != 1 {
                        assert!(st.photo_tiles > 0, "channels {ch} alpha {alpha} level {l}: no photo tiles");
                    }
                    let img = decode(&enc).unwrap();
                    assert_eq!((img.channels, img.width, img.height), (ch, w, h));
                    assert!(img.data == px, "channels {ch} alpha {alpha} level {l}");
                }
            }
        }
    }

    /// A gradient with well-mixed grain of 9 levels, the same in every channel: photo-like content.
    fn grainy(x: usize, y: usize, c: usize) -> u8 {
        let mut h = (y * 65537 + x) as u64;
        h = (h ^ (h >> 33)).wrapping_mul(0xff51_afd7_ed55_8ccd);
        h = (h ^ (h >> 33)).wrapping_mul(0xc4ce_b9fe_1a85_ec53);
        ((x * 3 + y * 2 + c * 50) as u64 + (h >> 33) % 9) as u8
    }

    #[test]
    fn photo_tiles_go_to_the_smaller_coder() {
        let (w, h) = (384, 256);
        // grain on a gradient is smaller in the photo coder, white noise as LZ literals
        let grad: Vec<u8> = (0..w * h * 3).map(|i| grainy(i / 3 % w, i / 3 / w, i % 3)).collect();
        let noise: Vec<u8> = (0..w * h * 3).map(|i| ((i * 2654435761usize) >> 13) as u8).collect();
        let off = Options { photo: false, ..Options::default() };
        let (e, st) = encode(&grad, w, h, &Options::default());
        assert_eq!(st.photo_tiles, st.tiles);
        assert!(e.len() < encode(&grad, w, h, &off).0.len());
        assert_eq!(decode(&e).unwrap().data, grad);
        let (e, st) = encode(&noise, w, h, &Options::default());
        assert_eq!(st.photo_tiles, 0);
        assert_eq!(e, encode(&noise, w, h, &off).0);
        assert_eq!(decode(&e).unwrap().data, noise);
    }

    #[test]
    fn a_scrolled_photo_is_copied_not_coded_again() {
        let (w, h) = (384, 384);
        // a page with a flat margin and a "photo"; each frame shows it scrolled further
        let page: Vec<u8> = (0..w * (h + 216) * 3).map(|i| if i / 3 % w < 100 { 240 } else { grainy(i / 3 % w, i / 3 / w, i % 3) }).collect();
        let at = |y: usize| &page[y * w * 3..(y + h) * w * 3];
        let opt = Options::default();
        let (key, st) = encode_frame(at(200), None, w, h, 3, &opt);
        assert!(st.photo_tiles > 0);
        let key = key.len();
        // nothing new on screen: the first frame from row 16 on, then its first 16 rows again
        let mut same = at(0)[16 * w * 3..].to_vec();
        same.extend_from_slice(&at(0)[..16 * w * 3]);
        // then 16 new rows at the bottom, and 200 (more than a tile)
        for (cur, prev, max) in [(&same[..], at(0), key / 50), (at(16), at(0), key / 4), (at(216), at(16), key * 3 / 4)] {
            let (e, _) = encode_frame(cur, Some(prev), w, h, 3, &opt);
            assert!(e.len() < max, "{} bytes, limit {max} (key frame {key})", e.len());
            assert_eq!(decode_frame(&e, Some(prev), 1).unwrap().data, cur);
        }
    }

    /// A screen with a bar of text above a photo: soft light, sharp edges, fine grain (how much depends on
    /// `seed`) and a few specks of any size. The specks give the photo tables a long tail of rare symbols, as real
    /// photos do. Opaque. Integers only, so every platform tests the same pixels.
    fn photo_screen(w: usize, h: usize, ch: usize, seed: usize) -> Vec<u8> {
        let hash = |x: usize, y: usize, what: usize| {
            let h = ((x << 40 ^ y << 20 ^ what << 12 ^ seed) as u64).wrapping_mul(0xff51_afd7_ed55_8ccd);
            ((h ^ (h >> 33)).wrapping_mul(0xc4ce_b9fe_1a85_ec53) >> 33) as i32
        };
        // random values 2^log2 pixels apart, blended in between
        let soft = |x: usize, y: usize, what: usize, log2: usize| {
            let (gx, gy, m) = (x >> log2, y >> log2, 1i32 << log2);
            let (fx, fy) = (x as i32 & (m - 1), y as i32 & (m - 1));
            let v = |i, j| hash(gx + i, gy + j, what) & 255;
            ((v(0, 0) * (m - fx) + v(1, 0) * fx) * (m - fy) + (v(0, 1) * (m - fx) + v(1, 1) * fx) * fy) >> (2 * log2)
        };
        let grain = |x, y, what| (hash(x, y, what) % 1000 < 50 + (seed * 37 % 900) as i32) as i32;
        let speck = |x, y, what| if hash(x, y, what) % 4000 == 0 { (hash(x, y, what + 1) % 31 - 15) << (hash(x, y, what + 2) % 5) } else { 0 };
        let mut px = Vec::with_capacity(w * h * ch);
        for y in 0..h {
            for x in 0..w {
                let mut p = [if (x / 6 + y / 9) % 5 == 0 { 30 } else { 230 }; 4];
                if y >= h / 12 {
                    let edge = if soft(x, y, 2, 6) > 150 { 60 } else { 0 };
                    let light = 60 + soft(x, y, 0, 8) / 8 + soft(x, y, 1, 5) / 16 + edge + grain(x, y, 3) + speck(x, y, 4);
                    for (c, v) in p.iter_mut().enumerate() {
                        *v = (light + soft(x, y, 10 * c + 10, 7) / 16 + grain(x, y, 10 * c + 11) + speck(x, y, 10 * c + 12)).clamp(0, 255) as u8;
                    }
                }
                if ch % 2 == 0 {
                    p[ch - 1] = 255;
                }
                px.extend_from_slice(&p[..ch]);
            }
        }
        px
    }

    /// Versions before 0.3.1 wrote a wrong photo table when its two top symbols were nearly tied: about 1 in 1,000
    /// desktop screenshots. These seeds give such tables. `decode` repairs them and `encode_checked` codes such a frame
    /// another way, so either alone would hide the bug; in tests `encode_checked` panics instead.
    #[test]
    fn photo_screens_of_real_size() {
        let (w, h) = (1920, 1080);
        let opt = Options { threads: 4, ..Options::default() };
        for ch in [1, 3, 4] {
            let frames = par_map(3, 3, |k| photo_screen(w, h, ch, [27, 231, 548][k]));
            rans::NEAR_TIES.set(0);
            for (k, f) in frames.iter().enumerate() {
                let (out, _) = encode_checked(f, None, None, w, h, ch, &opt);
                assert!(decode(&out).unwrap().data == *f, "channels {ch} image {k}");
            }
            // when the encoder changes: look for seeds that give such tables again
            assert!(rans::NEAR_TIES.get() > 0, "channels {ch}: no table with nearly tied top symbols, this test needs other seeds");
            // each frame against the one before it, and all in one group
            let mut group = seq::SeqEncoder::grouped(w, h, ch, frames.len(), &opt).unwrap();
            frames.iter().for_each(|f| { group.add(f).unwrap(); });
            for data in [seq::encode_sequence(&frames.iter().map(|f| &f[..]).collect::<Vec<_>>(), w, h, ch, 60, &opt), group.finish()] {
                let mut n = 0;
                seq::decode_sequence(&data, 4, |k, img| {
                    assert!(img.data == frames[k], "channels {ch} frame {k}");
                    n += 1;
                }).unwrap();
                assert_eq!(n, frames.len());
            }
        }
    }

    /// `encode_checked` compares while it decodes: a wrong pixel anywhere, from any coder, must fail.
    #[test]
    fn the_check_sees_every_wrong_pixel() {
        let (w, h) = (288, 160);
        for ch in 1..=4 {
            let frame = |t: usize| -> Vec<u8> {
                (0..w * h * ch).map(|i| {
                    let (x, y, c) = (i / ch % w, i / ch / w, i % ch);
                    match c {
                        1 | 3 if ch % 2 == 0 && c == ch - 1 => 255,
                        _ if x < 128 => grainy(x + 5120 * t, y, c),
                        _ if x % 37 == 0 && y % 29 == 0 => (x + y) as u8,
                        _ => if (x + 7 * t) / 5 % 3 == y / 9 % 2 { 20 } else { 230 },
                    }
                }).collect()
            };
            let mut rows = [frame(0), frame(1)].concat();
            for (level, threads, top) in [(0, 1, 0), (5, 1, 0), (5, 3, 0), (0, 3, h), (5, 1, h)] {
                let from = (h - top) * w * ch;
                let rows = &mut rows[from..];
                let opt = Options { threads, ..Options::level(level) };
                let (out, st, _) = encode_body(rows, w, h, top, None, &opt, ch);
                assert!(st.photo_tiles > 0 && st.literals > 0 && st.matches > 0, "{ch} channels, level {level}, top {top}: {st:?}");
                check_rows(&out, rows, None, w, h, ch, threads).unwrap();
                for i in (top * w * ch..rows.len()).step_by(691) {
                    rows[i] ^= 1;
                    assert!(check_rows(&out, rows, None, w, h, ch, threads).is_err(), "{ch} channels, level {level}, byte {i}");
                    rows[i] ^= 1;
                }
                assert!(check_rows(&out, &rows[w * ch..], None, w, h, ch, threads).is_err());
            }
        }
    }

    #[test]
    fn every_bit_flip_is_detected() {
        let (w, h) = (300, 200);
        // text-like part plus a noisy gradient (photo tiles; white noise is smaller as LZ literals and
        // would leave no photo tile to flip bits in)
        let img: Vec<u8> = (0..w * h * 3)
            .map(|i| {
                let (p, c) = (i / 3, i % 3);
                let (x, y) = (p % w, p / w);
                if x < 150 { ((y / 7 + x / 5) % 3 * 90) as u8 } else { ((x * 3 + y * 2 + c * 50) as u32 + ((p * 2654435761usize) >> 20) as u32 % 9) as u8 }
            })
            .collect();
        for opt in [Options::default(), Options::level(0)] {
            let (enc, st) = encode(&img, w, h, &opt);
            assert!(st.photo_tiles > 0);
            assert_eq!(decode(&enc).unwrap().data, img);
            for p in 0..enc.len() {
                let mut c = enc.clone();
                c[p] ^= 1 << (p % 8);
                assert!(decode(&c).is_err(), "flip at byte {p} of {} not detected", enc.len());
            }
        }
    }
}
