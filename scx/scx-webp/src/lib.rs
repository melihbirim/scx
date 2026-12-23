//! Fast WebP lossless (VP8L) encoder tuned for screenshots. The output is a standard WebP file:
//! every WebP decoder (browsers, libwebp, OS image viewers) reads it.
//!
//! Pipeline: palette (<= 256 colours, with pixel bundling) or subtract-green + predictor
//! transform; then LZ77 with 2D distance codes and a colour cache; one canonical prefix-code group.
//! Bitstream reference: RFC 9649 (WebP lossless bitstream).

pub mod anim;

/// Encoder knobs (defaults are the tuned values; the rest are for experiments).
#[derive(Clone, Debug)]
pub struct Options {
    /// Predictor: -1 none (subtract green only), 0..=13 one mode for the whole image, -2 chosen
    /// per block by residual size, -3 per block: flat (UI) blocks unpredicted, the rest by residual size.
    pub pred: i32,
    /// For pred -3: a block with at least this percentage of pixels equal to their left or top
    /// neighbour is left unpredicted (mode 0).
    pub flat_pct: u32,
    /// Candidate modes for blocks chosen by residual size.
    pub modes: Vec<u32>,
    /// Predictor block size, log2 (2..=9).
    pub pred_bits: u32,
    /// Colour cache size, log2 (0 = off, 1..=11).
    pub cache_bits: u32,
    /// Colour cache size for palette images.
    pub cache_bits_pal: u32,
    /// Shortest LZ77 copy.
    pub min_len: usize,
    /// Hash table size, log2.
    pub hash_bits: u32,
    /// Separate prefix codes for unpredicted (UI) and predicted (photo) blocks.
    pub groups: bool,
    /// Prefix-code groups for predicted blocks (by residual activity).
    pub photo_groups: u32,
    /// Hash chain depth (1 = one candidate per hash).
    pub chain: usize,
    /// Stop searching once a match is this long.
    pub nice: usize,
    /// Lazy matching: take a literal when the next position has a longer match.
    pub lazy: bool,
    /// Matches this long or longer are taken without the lazy check.
    pub lazy_max: usize,
    /// Cost-based parse (shortest path over a bit-cost model from a greedy pass).
    pub optimal: bool,
    /// Rounds of the cost-based parse (each re-estimates costs from the last).
    pub parse_iters: u32,
    /// In the cost-based parse, matches this long are taken directly.
    pub long_match: usize,
    /// Choose photo-block predictors by bits under the running residual statistics (else by
    /// residual size).
    pub entropy_pick: bool,
    /// Prefix-code groups found by clustering blocks (0/1: the UI/photo split instead).
    pub clusters: u32,
    /// Block size of the clustering, log2.
    pub histo_bits: u32,
    /// Reassignment rounds of the clustering.
    pub cluster_rounds: usize,
    /// After this many literals in a row, search one match candidate until a copy is found.
    pub accel: usize,
    /// In that mode, look up the hash only every this many positions.
    pub accel_step: usize,
    /// Hash-chain matches: extra length a match needs per doubling of distance (0 = longest wins).
    pub dist_pen: usize,
    /// Choose the colour-cache size per image from the parse (cache_bits is then only the start).
    pub cache_auto: bool,
    /// Colour transform: 0 least squares, n > 0 entropy search over estimate +- (n - 1) and neighbours.
    pub ct_search: usize,
    /// For pred -3: a block with at least this percentage of pixels repeating earlier content is
    /// left unpredicted too (over 100: off).
    pub rep_pct: u32,
    /// Merge prefix-code groups while it pays, counting this many bits per used symbol for a
    /// code's description (0: no merging).
    pub merge_hdr: f32,
    /// Per-image trials of transform variants: 0 none, 1 chosen by fast encodes, 2 all encoded.
    pub trials: u32,
    /// Pixels in a match-finder hash key (3..=8).
    pub hash_len: usize,
    /// Cost-based parse: take a match this long without examining the positions it covers.
    pub skip_long: usize,
    /// Cost-based parse match finder: chain depth, nice length, hash length (the greedy parse
    /// that seeds it uses chain, nice and hash_len).
    pub parse_chain: usize,
    pub parse_nice: usize,
    pub parse_hash_len: usize,
    /// Also write the greedy parse and keep whichever is smaller.
    pub keep_greedy: bool,
    /// Threads for the parse (bands of rows) and for trials.
    pub threads: usize,
    /// Parse in bands of rows over prebuilt hash chains (needed for threads).
    pub bands: bool,
    /// Rows sampled when scoring predictor modes (1 = every row).
    pub pick_step: usize,
    /// Subtract-green transform: 0 off, 1 on, 2 when a sample says it lowers red/blue entropy.
    pub sub_green: u32,
    /// Colour transform (red/blue from green) on predicted blocks.
    pub color_tx: bool,
    /// Use the colour-indexing transform when the image has <= 256 colours.
    pub palette: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { pred: -3, flat_pct: 60, modes: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13], pred_bits: 5, cache_bits: 10, cache_bits_pal: 0, min_len: 4, hash_bits: 16, palette: true, groups: true, color_tx: true, photo_groups: 8, chain: 1, nice: 4096, lazy: false, lazy_max: 32, optimal: false, parse_iters: 1, long_match: 32, sub_green: 2, entropy_pick: true, clusters: 16, histo_bits: 5, cluster_rounds: 3, pick_step: 2, accel: 64, accel_step: 4, dist_pen: 4, cache_auto: true, ct_search: 2, rep_pct: 90, merge_hdr: 4.0, trials: 0, hash_len: 3, skip_long: 32, parse_chain: 16, parse_nice: 64, parse_hash_len: 3, keep_greedy: false, threads: 1, bands: true }
    }
}

impl Options {
    /// 0: fastest (one match candidate per position). 1 (default for files): hash chains of 16
    /// and lazy matching, about 4% smaller and half the speed.
    pub fn level(level: u32) -> Options {
        let d = Options::default();
        match level {
            0 => Options { modes: vec![2, 5, 10, 11], rep_pct: 101, ..d },
            1 => Options { chain: 32, nice: 256, hash_len: 6, lazy: true, ..d },
            // greedy seed with a deep 6-pixel hash, cost-based parse with a 3-pixel one; the
            // smaller of the two is written
            2 => Options { chain: 64, nice: 256, hash_len: 6, lazy: true, optimal: true, keep_greedy: true, ..d },
            3 => Options { chain: 64, nice: 256, hash_len: 6, lazy: true, optimal: true, keep_greedy: true, trials: 1, ..d },
            _ => Options { chain: 64, nice: 256, hash_len: 6, lazy: true, optimal: true, keep_greedy: true, parse_chain: 64, parse_nice: 128, parse_iters: 2, cluster_rounds: 6, trials: 2, ..d },
        }
    }
}

// ---------------------------------------------------------------- bit writer

#[derive(Clone)]
struct Bw {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bw {
    fn new() -> Self {
        Bw { out: Vec::new(), acc: 0, n: 0 }
    }
    /// Append the low `nb` (<= 32) bits of v, least significant first.
    #[inline(always)]
    fn put(&mut self, v: u32, nb: u32) {
        debug_assert!(nb <= 32 && (nb == 32 || v >> nb == 0));
        self.acc |= (v as u64) << self.n;
        self.n += nb;
        if self.n >= 32 {
            self.out.extend_from_slice(&(self.acc as u32).to_le_bytes());
            self.acc >>= 32;
            self.n -= 32;
        }
    }
    fn finish(mut self) -> Vec<u8> {
        while self.n > 0 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n = self.n.saturating_sub(8);
        }
        self.out
    }
}

// ---------------------------------------------------------------- prefix codes

/// Code lengths (<= limit) for the given symbol counts. One used symbol gets length 1.
fn code_lengths(freq: &[u32], limit: u32) -> Vec<u8> {
    let mut lens = vec![0u8; freq.len()];
    let syms: Vec<usize> = (0..freq.len()).filter(|&s| freq[s] > 0).collect();
    match syms.len() {
        0 => return lens,
        1 => {
            lens[syms[0]] = 1;
            return lens;
        }
        _ => {}
    }
    let m = syms.len();
    let mut floor = 1u32;
    loop {
        let mut leaves: Vec<(u32, usize)> = syms.iter().map(|&s| (freq[s].max(floor), s)).collect();
        leaves.sort_unstable();
        let mut weight: Vec<u64> = leaves.iter().map(|l| l.0 as u64).collect();
        weight.reserve(m);
        let mut parent = vec![0usize; 2 * m - 1];
        let (mut li, mut ii) = (0usize, m);
        for _ in 0..m - 1 {
            let mut pick = [0usize; 2];
            for p in &mut pick {
                if li < m && (ii >= weight.len() || weight[li] <= weight[ii]) {
                    *p = li;
                    li += 1;
                } else {
                    *p = ii;
                    ii += 1;
                }
            }
            let k = weight.len();
            weight.push(weight[pick[0]] + weight[pick[1]]);
            parent[pick[0]] = k;
            parent[pick[1]] = k;
        }
        let mut depth = vec![0u32; 2 * m - 1];
        for k in (0..2 * m - 2).rev() {
            depth[k] = depth[parent[k]] + 1;
        }
        if depth[..m].iter().all(|&d| d <= limit) {
            for k in 0..m {
                lens[leaves[k].1] = depth[k] as u8;
            }
            return lens;
        }
        floor = floor.saturating_mul(2);
    }
}

struct Code {
    lens: Vec<u8>,
    codes: Vec<u16>,
    /// Bits written per symbol: 0 when one symbol (or none) is used.
    single: bool,
}

impl Code {
    fn new(freq: &[u32], limit: u32) -> Code {
        let lens = code_lengths(freq, limit);
        let used = lens.iter().filter(|&&l| l > 0).count();
        let mut bl = [0u32; 16];
        for &l in &lens {
            if l > 0 {
                bl[l as usize] += 1;
            }
        }
        let mut next = [0u32; 16];
        let mut code = 0u32;
        for b in 1..16 {
            code = (code + bl[b - 1]) << 1;
            next[b] = code;
        }
        let codes = lens
            .iter()
            .map(|&l| {
                if l == 0 {
                    return 0;
                }
                let c = next[l as usize];
                next[l as usize] += 1;
                (c.reverse_bits() >> (32 - l as u32)) as u16
            })
            .collect();
        Code { lens, codes, single: used <= 1 }
    }
    #[inline(always)]
    fn put(&self, bw: &mut Bw, s: usize) {
        if !self.single {
            bw.put(self.codes[s] as u32, self.lens[s] as u32);
        }
    }
}

const CL_ORDER: [usize; 19] = [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

/// Write a prefix code's lengths (simple code when possible, else the normal code length code).
fn write_code(bw: &mut Bw, c: &Code) {
    let used: Vec<usize> = (0..c.lens.len()).filter(|&s| c.lens[s] > 0).collect();
    if used.len() <= 2 && used.iter().all(|&s| s < 256) {
        bw.put(1, 1);
        if used.is_empty() {
            bw.put(0, 3); // one symbol, 1-bit symbol field, symbol 0
            return;
        }
        bw.put(used.len() as u32 - 1, 1);
        let s0 = used[0] as u32;
        if s0 < 2 {
            bw.put(0, 1);
            bw.put(s0, 1);
        } else {
            bw.put(1, 1);
            bw.put(s0, 8);
        }
        if used.len() == 2 {
            bw.put(used[1] as u32, 8);
        }
        return;
    }
    bw.put(0, 1);
    // run-length tokens: (symbol, extra bits value)
    let mut toks: Vec<(u8, u8)> = Vec::new();
    let lens = &c.lens;
    let mut prev = 8u8; // code 16 repeats the previous non-zero length (8 before any)
    let mut i = 0;
    while i < lens.len() {
        let v = lens[i];
        let mut run = 1;
        while i + run < lens.len() && lens[i + run] == v {
            run += 1;
        }
        i += run;
        let mut r = run;
        if v == 0 {
            while r >= 11 {
                let k = r.min(138);
                toks.push((18, (k - 11) as u8));
                r -= k;
            }
            if r >= 3 {
                toks.push((17, (r - 3) as u8));
                r = 0;
            }
            for _ in 0..r {
                toks.push((0, 0));
            }
        } else {
            if v != prev {
                toks.push((v, 0));
                prev = v;
                r -= 1;
            }
            while r >= 3 {
                let k = r.min(6);
                toks.push((16, (k - 3) as u8));
                r -= k;
            }
            for _ in 0..r {
                toks.push((v, 0));
            }
        }
    }
    let mut f = [0u32; 19];
    for &(t, _) in &toks {
        f[t as usize] += 1;
    }
    let cl = Code::new(&f, 7);
    let mut num = 19;
    while num > 4 && cl.lens[CL_ORDER[num - 1]] == 0 {
        num -= 1;
    }
    bw.put(num as u32 - 4, 4);
    for &o in &CL_ORDER[..num] {
        bw.put(cl.lens[o] as u32, 3);
    }
    bw.put(0, 1); // max_symbol = alphabet size
    for &(t, e) in &toks {
        cl.put(bw, t as usize);
        match t {
            16 => bw.put(e as u32, 2),
            17 => bw.put(e as u32, 3),
            18 => bw.put(e as u32, 7),
            _ => {}
        }
    }
}

/// LZ77 prefix coding of a length or distance value (>= 1): (prefix code, extra bit count, extra bits).
#[inline(always)]
fn prefix(v: u32) -> (u32, u32, u32) {
    let v = v - 1;
    if v < 4 {
        return (v, 0, 0);
    }
    let hb = 31 - v.leading_zeros();
    let second = (v >> (hb - 1)) & 1;
    let eb = hb - 1;
    (2 * hb + second, eb, v & ((1 << eb) - 1))
}

// ---------------------------------------------------------------- symbols

#[derive(Clone, Copy)]
enum Tok {
    Lit(u32),
    Cache(u32),
    /// length, distance code
    Copy(u32, u32),
}

const NUM_LEN: usize = 24;
const NUM_DIST: usize = 40;

/// Write one image's data: cache info, (for the main image) meta prefix codes, the prefix code
/// groups, then the symbols. `gid[k]` is the group of token k (empty: all group 0); `meta` is
/// (prefix_bits, entropy image) for the main image with several groups, or None.
fn write_image(bw: &mut Bw, toks: &[Tok], gid: &[u16], cache_bits: u32, main: bool, meta: Option<(u32, &[u32])>) {
    if cache_bits > 0 {
        bw.put(1, 1);
        bw.put(cache_bits, 4);
    } else {
        bw.put(0, 1);
    }
    let ngroups = match meta {
        Some((bits, img)) => {
            debug_assert!(main);
            bw.put(1, 1);
            bw.put(bits - 2, 3);
            write_sub_image(bw, img);
            img.iter().map(|&q| (q >> 8 & 0xffff) as usize + 1).max().unwrap_or(1)
        }
        None => {
            if main {
                bw.put(0, 1);
            }
            1
        }
    };
    let gsize = 256 + NUM_LEN + if cache_bits > 0 { 1 << cache_bits } else { 0 };
    let mut fg = vec![vec![0u32; gsize]; ngroups];
    let mut fr = vec![[0u32; 256]; ngroups];
    let mut fb = vec![[0u32; 256]; ngroups];
    let mut fa = vec![[0u32; 256]; ngroups];
    let mut fd = vec![[0u32; NUM_DIST]; ngroups];
    let g_of = |k: usize| if gid.is_empty() { 0 } else { gid[k] as usize };
    for (k, t) in toks.iter().enumerate() {
        let g = g_of(k);
        match *t {
            Tok::Lit(p) => {
                fg[g][(p >> 8 & 255) as usize] += 1;
                fr[g][(p >> 16 & 255) as usize] += 1;
                fb[g][(p & 255) as usize] += 1;
                fa[g][(p >> 24) as usize] += 1;
            }
            Tok::Cache(c) => fg[g][256 + NUM_LEN + c as usize] += 1,
            Tok::Copy(l, d) => {
                fg[g][256 + prefix(l).0 as usize] += 1;
                fd[g][prefix(d).0 as usize] += 1;
            }
        }
    }
    let codes: Vec<[Code; 5]> = (0..ngroups)
        .map(|g| [Code::new(&fg[g], 15), Code::new(&fr[g], 15), Code::new(&fb[g], 15), Code::new(&fa[g], 15), Code::new(&fd[g], 15)])
        .collect();
    for set in &codes {
        for c in set {
            write_code(bw, c);
        }
    }
    let prof = main && std::env::var_os("SCXW_PROF").is_some();
    let mut acct = [0u64; 6]; // header, literal, cache, length, distance code, distance extra
    if prof {
        acct[0] = (bw.out.len() * 8) as u64 + bw.n as u64;
        for (k, t) in toks.iter().enumerate() {
            let [cg, cr, cb, ca, cd] = &codes[g_of(k)];
            let b = |c: &Code, s: usize| if c.single { 0 } else { c.lens[s] as u64 };
            match *t {
                Tok::Lit(p) => acct[1] += b(cg, (p >> 8 & 255) as usize) + b(cr, (p >> 16 & 255) as usize) + b(cb, (p & 255) as usize) + b(ca, (p >> 24) as usize),
                Tok::Cache(c) => acct[2] += b(cg, 256 + NUM_LEN + c as usize),
                Tok::Copy(l, d) => {
                    acct[3] += b(cg, 256 + prefix(l).0 as usize) + prefix(l).1 as u64;
                    acct[4] += b(cd, prefix(d).0 as usize);
                    acct[5] += prefix(d).1 as u64;
                }
            }
        }
        let tot: u64 = acct.iter().sum();
        let nl = toks.iter().filter(|t| matches!(t, Tok::Lit(_))).count();
        let nc = toks.iter().filter(|t| matches!(t, Tok::Cache(_))).count();
        let nm = toks.len() - nl - nc;
        eprintln!("  bits: header {:.1}% lit {:.1}% ({nl}) cache {:.1}% ({nc}) len {:.1}% dist {:.1}% + extra {:.1}% ({nm} copies)",
            acct[0] as f64 * 100.0 / tot as f64, acct[1] as f64 * 100.0 / tot as f64, acct[2] as f64 * 100.0 / tot as f64,
            acct[3] as f64 * 100.0 / tot as f64, acct[4] as f64 * 100.0 / tot as f64, acct[5] as f64 * 100.0 / tot as f64);
    }
    for (k, t) in toks.iter().enumerate() {
        let [cg, cr, cb, ca, cd] = &codes[g_of(k)];
        match *t {
            Tok::Lit(p) => {
                cg.put(bw, (p >> 8 & 255) as usize);
                cr.put(bw, (p >> 16 & 255) as usize);
                cb.put(bw, (p & 255) as usize);
                ca.put(bw, (p >> 24) as usize);
            }
            Tok::Cache(c) => cg.put(bw, 256 + NUM_LEN + c as usize),
            Tok::Copy(l, d) => {
                let (lc, le, lv) = prefix(l);
                cg.put(bw, 256 + lc as usize);
                bw.put(lv, le);
                let (dc, de, dv) = prefix(d);
                cd.put(bw, dc as usize);
                bw.put(dv, de);
            }
        }
    }
}

/// A small sub-image (palette, predictor modes) as literals.
fn write_sub_image(bw: &mut Bw, px: &[u32]) {
    let toks: Vec<Tok> = px.iter().map(|&p| Tok::Lit(p)).collect();
    write_image(bw, &toks, &[], 0, false, None);
}

// ---------------------------------------------------------------- LZ77 + colour cache

const NEAR: [(i32, i32); 120] = [
    (0, 1), (1, 0), (1, 1), (-1, 1), (0, 2), (2, 0), (1, 2), (-1, 2), (2, 1), (-2, 1), (2, 2), (-2, 2), (0, 3), (3, 0),
    (1, 3), (-1, 3), (3, 1), (-3, 1), (2, 3), (-2, 3), (3, 2), (-3, 2), (0, 4), (4, 0), (1, 4), (-1, 4), (4, 1), (-4, 1),
    (3, 3), (-3, 3), (2, 4), (-2, 4), (4, 2), (-4, 2), (0, 5), (3, 4), (-3, 4), (4, 3), (-4, 3), (5, 0), (1, 5), (-1, 5),
    (5, 1), (-5, 1), (2, 5), (-2, 5), (5, 2), (-5, 2), (4, 4), (-4, 4), (3, 5), (-3, 5), (5, 3), (-5, 3), (0, 6), (6, 0),
    (1, 6), (-1, 6), (6, 1), (-6, 1), (2, 6), (-2, 6), (6, 2), (-6, 2), (4, 5), (-4, 5), (5, 4), (-5, 4), (3, 6), (-3, 6),
    (6, 3), (-6, 3), (0, 7), (7, 0), (1, 7), (-1, 7), (5, 5), (-5, 5), (7, 1), (-7, 1), (4, 6), (-4, 6), (6, 4), (-6, 4),
    (2, 7), (-2, 7), (7, 2), (-7, 2), (3, 7), (-3, 7), (7, 3), (-7, 3), (5, 6), (-5, 6), (6, 5), (-6, 5), (8, 0), (4, 7),
    (-4, 7), (7, 4), (-7, 4), (8, 1), (8, 2), (6, 6), (-6, 6), (8, 3), (5, 7), (-5, 7), (7, 5), (-7, 5), (8, 4), (6, 7),
    (-6, 7), (7, 6), (-7, 6), (8, 5), (7, 7), (-7, 7), (8, 6), (8, 7),
];

/// Largest distance a distance code can hold (prefix codes reach 1048576, offset by 120).
const MAX_DIST: usize = 1048576 - 120;
const MAX_LEN: usize = 4096;

#[inline(always)]
fn cache_key(p: u32, bits: u32) -> usize {
    (p.wrapping_mul(0x1e35a7bd) >> (32 - bits)) as usize
}

#[inline(always)]
fn match_len(p: &[u32], a: usize, b: usize, max: usize) -> usize {
    let mut l = 0;
    while l < max && p[a + l] == p[b + l] {
        l += 1;
    }
    l
}

struct Matcher<'a> {
    head: Vec<u32>,
    prev: Vec<u32>,
    hb: u32,
    chain: usize,
    nice: usize,
    /// Length worth of one doubling of distance (0: longest match wins).
    pen: usize,
    /// pixels hashed (3..=8)
    hl: usize,
    /// first position prev covers
    base: usize,
    /// chains for the whole image built in advance (prelinked[i] = previous position with i's
    /// hash): then insert does nothing and head/prev are unused
    pre: Option<&'a [u32]>,
}

impl Matcher<'_> {
    #[inline(always)]
    fn hash(&self, p: &[u32], i: usize) -> usize {
        let mut x = p[i].wrapping_mul(0x9E3779B1) ^ p[i + 1].wrapping_mul(0x85EBCA77) ^ p[i + 2].wrapping_mul(0xC2B2AE3D);
        for k in 3..self.hl {
            x = x.rotate_left(5) ^ p[i + k].wrapping_mul(0x27D4EB2F);
        }
        (x.wrapping_mul(0x9E3779B1) >> (32 - self.hb)) as usize
    }
    #[inline(always)]
    fn insert(&mut self, p: &[u32], i: usize) {
        if self.pre.is_none() && i + self.hl - 1 < p.len() {
            let h = self.hash(p, i);
            if !self.prev.is_empty() {
                self.prev[i - self.base] = self.head[h];
            }
            self.head[h] = i as u32;
        }
    }
    /// Longest match at i (length, distance): row above, left, last distance, then the hash chain.
    fn find(&self, p: &[u32], i: usize, w: usize, last_d: usize) -> (usize, usize) {
        let max = (p.len() - i).min(MAX_LEN);
        let (mut bl, mut bd) = (0usize, 0usize);
        #[inline(always)]
        fn try_d(p: &[u32], i: usize, max: usize, d: usize, bl: &mut usize, bd: &mut usize) {
            let k = (*bl).min(max - 1);
            if d >= 1 && d <= i && d <= MAX_DIST && p[i] == p[i - d] && p[i + k] == p[i - d + k] {
                let l = match_len(p, i, i - d, max);
                if l > *bl {
                    *bl = l;
                    *bd = d;
                }
            }
        }
        try_d(p, i, max, w, &mut bl, &mut bd);
        try_d(p, i, max, 1, &mut bl, &mut bd);
        if last_d != w && last_d != 1 {
            try_d(p, i, max, last_d, &mut bl, &mut bd);
        }
        if self.chain > 0 && i + self.hl - 1 < p.len() && bl < max && bl < self.nice {
            let mut c = match self.pre { Some(pl) => pl[i], None => self.head[self.hash(p, i)] };
            for _ in 0..self.chain {
                if c == u32::MAX || (c as usize) >= i {
                    break;
                }
                let d = i - c as usize;
                if d > MAX_DIST {
                    break;
                }
                if self.pen == 0 {
                    try_d(p, i, max, d, &mut bl, &mut bd);
                } else {
                    let k = bl.min(max - 1);
                    if p[i] == p[i - d] && p[i + k] == p[i - d + k] {
                        let l = match_len(p, i, i - d, max);
                        // distance bits ~ log2(d); a far match must be longer to win
                        let lg = |x: usize| (usize::BITS - x.leading_zeros()) as usize;
                        if l > bl && (bl == 0 || (l - bl) * 4 >= lg(d).saturating_sub(lg(bd)) * self.pen) {
                            bl = l;
                            bd = d;
                        }
                    }
                }
                if bl >= max || bl >= self.nice || (self.prev.is_empty() && self.pre.is_none()) {
                    break;
                }
                c = match self.pre { Some(pl) => pl[c as usize], None => self.prev[c as usize - self.base] };
            }
        }
        (bl, bd)
    }
}

impl Matcher<'_> {
    /// Every distinct match at i of length >= min_len: (length, distance), row above and left first,
    /// then the hash chain.
    fn find_all(&self, p: &[u32], i: usize, w: usize, min_len: usize, out: &mut Vec<(usize, usize)>, prev: &[(usize, usize)]) {
        out.clear();
        let max = (p.len() - i).min(MAX_LEN);
        if max < min_len {
            return;
        }
        let add = |d: usize, out: &mut Vec<(usize, usize)>| {
            if d >= 1 && d <= i && d <= MAX_DIST && p[i] == p[i - d] && !out.iter().any(|&(_, e)| e == d) {
                // a match found one position earlier at the same distance continues here
                let l = match prev.iter().find(|x| x.1 == d) {
                    Some(&(pl, _)) if pl > 16 => pl - 1,
                    _ => match_len(p, i, i - d, max),
                };
                if l >= min_len {
                    out.push((l, d));
                }
            }
        };
        add(w, out);
        add(1, out);
        if i + self.hl - 1 < p.len() {
            let mut c = match self.pre { Some(pl) => pl[i], None => self.head[self.hash(p, i)] };
            let mut best = out.iter().map(|m| m.0).max().unwrap_or(0);
            for _ in 0..self.chain {
                if c == u32::MAX || (c as usize) >= i || best >= self.nice {
                    break;
                }
                let d = i - c as usize;
                if d > MAX_DIST {
                    break;
                }
                // farther candidates only help if longer than the best so far
                let k = best.min(max - 1);
                if best < min_len || p[i + k] == p[i - d + k] {
                    add(d, out);
                    best = best.max(out.last().map_or(0, |m| m.0));
                }
                if self.prev.is_empty() && self.pre.is_none() {
                    break;
                }
                c = match self.pre { Some(pl) => pl[c as usize], None => self.prev[c as usize - self.base] };
            }
        }
    }
}

/// Bit costs of each symbol from counts (-log2 of its share; unseen symbols a little more than
/// the rarest).
fn bit_costs(freq: &[u32]) -> Vec<f64> {
    let total: u64 = freq.iter().map(|&f| f as u64).sum();
    if total == 0 {
        return vec![8.0; freq.len()];
    }
    let lt = (total as f64).log2();
    freq.iter().map(|&f| if f > 0 { lt - (f as f64).log2() } else { lt + 2.0 }).collect()
}

struct CostModel {
    green: Vec<f64>,
    red: Vec<f64>,
    blue: Vec<f64>,
    alpha: Vec<f64>,
    dist: Vec<f64>,
    /// cost of a copy length 1..=MAX_LEN (prefix symbol + extra bits)
    len: Vec<f64>,
}

impl CostModel {
    fn lit(&self, q: u32) -> f64 {
        self.green[(q >> 8 & 255) as usize] + self.red[(q >> 16 & 255) as usize] + self.blue[(q & 255) as usize] + self.alpha[(q >> 24) as usize]
    }
    fn dist(&self, code: u32) -> f64 {
        let (c, e, _) = prefix(code);
        self.dist[c as usize] + e as f64
    }
}

/// One cost model per prefix-code group, from a parse.
fn cost_models(toks: &[Tok], starts: &[u32], grp: &(dyn Fn(usize) -> usize + Sync), ngroups: usize, cache_bits: u32) -> Vec<CostModel> {
    let gsize = 256 + NUM_LEN + if cache_bits > 0 { 1 << cache_bits } else { 0 };
    let mut fg = vec![vec![0u32; gsize]; ngroups];
    let mut fr = vec![vec![0u32; 256]; ngroups];
    let mut fb = vec![vec![0u32; 256]; ngroups];
    let mut fa = vec![vec![0u32; 256]; ngroups];
    let mut fd = vec![vec![0u32; NUM_DIST]; ngroups];
    for (t, &st) in toks.iter().zip(starts) {
        let g = grp(st as usize);
        match *t {
            Tok::Lit(q) => {
                fg[g][(q >> 8 & 255) as usize] += 1;
                fr[g][(q >> 16 & 255) as usize] += 1;
                fb[g][(q & 255) as usize] += 1;
                fa[g][(q >> 24) as usize] += 1;
            }
            Tok::Cache(c) => fg[g][256 + NUM_LEN + c as usize] += 1,
            Tok::Copy(l, d) => {
                fg[g][256 + prefix(l).0 as usize] += 1;
                fd[g][prefix(d).0 as usize] += 1;
            }
        }
    }
    (0..ngroups)
        .map(|g| {
            let green = bit_costs(&fg[g]);
            let len = (0..=MAX_LEN as u32).map(|l| if l == 0 { 0.0 } else { let (c, e, _) = prefix(l); green[256 + c as usize] + e as f64 }).collect();
            CostModel { red: bit_costs(&fr[g]), blue: bit_costs(&fb[g]), alpha: bit_costs(&fa[g]), dist: bit_costs(&fd[g]), len, green }
        })
        .collect()
}

/// Shortest-path parse of positions a0..p.len() (matches stay inside); returns the steps
/// (start, length, distance) in order.
#[allow(clippy::too_many_arguments)]
fn dp_range(p: &[u32], w: usize, a0: usize, opt: &Options, models: &[CostModel], grp: &(dyn Fn(usize) -> usize + Sync), hit: &[u32], cache_bits: u32, pre: Option<&[u32]>, near: &[u8]) -> Vec<(usize, usize, u32)> {
    let n = p.len();
    let dist_code = |d: usize| -> u32 { if d < near.len() && near[d] != 0 { near[d] as u32 } else { d as u32 + 120 } };
    let chain = opt.parse_chain.max(1);
    let min_len = opt.min_len.max(2);
    let mut m = Matcher { head: if pre.is_some() { vec![] } else { vec![u32::MAX; 1 << opt.hash_bits] }, prev: if chain > 1 && pre.is_none() { vec![u32::MAX; n] } else { vec![] }, hb: opt.hash_bits, chain, nice: opt.parse_nice, pen: opt.dist_pen, hl: opt.parse_hash_len.clamp(3, 8), base: 0, pre };
    let mut cost = vec![f64::INFINITY; n - a0 + 1];
    let mut step = vec![0u16; n - a0 + 1]; // length of the step that reaches this position (1 = literal)
    let mut sdist = vec![0u32; n - a0 + 1];
    cost[0] = 0.0;
    let mut skip_until = a0;
    let mut cands: Vec<(usize, usize)> = Vec::new();
    let mut dc: Vec<(f64, usize, usize)> = Vec::new();
    let mut pcands: Vec<(usize, usize)> = Vec::new();
    let mut pcands_at = usize::MAX - 1;
    let mut misses = 0usize;
    for i in a0..n {
        if i < skip_until {
            m.insert(p, i);
            continue;
        }
        // shallow search in photo areas, as in the greedy parse
        m.chain = if misses > opt.accel { (misses % opt.accel_step.max(1) == 0) as usize } else { chain };
        let c0 = cost[i - a0];
        if c0 == f64::INFINITY {
            // not reachable (inside a long match taken above)
            m.insert(p, i);
            continue;
        }
        let cm = &models[grp(i)];
        let lc = if cache_bits > 0 && hit[i] != u32::MAX { cm.green[256 + NUM_LEN + hit[i] as usize] } else { cm.lit(p[i]) };
        if c0 + lc < cost[i - a0 + 1] {
            cost[i - a0 + 1] = c0 + lc;
            step[i - a0 + 1] = 1;
        }
        std::mem::swap(&mut cands, &mut pcands);
        m.find_all(p, i, w, min_len, &mut cands, if pcands_at + 1 == i { &pcands } else { &[] });
        pcands_at = i;
        m.insert(p, i);
        if cands.is_empty() {
            misses += 1;
            continue;
        }
        misses = 0;
        let longest = cands.iter().copied().max().unwrap();
        if longest.0 >= opt.skip_long {
            // long match: relax its short lengths and its last long_match ones, skip the
            // positions in between (the parse may still leave it near its end)
            let (l, d) = longest;
            let dcost = cm.dist(dist_code(d));
            let k = opt.skip_long;
            for len in (min_len..=k.min(l)).chain((l - k).max(k + 1)..=l) {
                let c = c0 + cm.len[len] + dcost;
                if c < cost[i - a0 + len] {
                    cost[i - a0 + len] = c;
                    step[i - a0 + len] = len as u16;
                    sdist[i - a0 + len] = d as u32;
                }
            }
            skip_until = i + l - k;
            continue;
        }
        // cheapest distance first; each candidate only adds lengths no cheaper one reaches
        dc.clear();
        dc.extend(cands.iter().map(|&(l, d)| (cm.dist(dist_code(d)), l, d)));
        if dc.len() > 1 {
            dc.sort_unstable_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        }
        let mut covered = min_len - 1;
        for &(dcost, l, d) in &dc {
            if l <= covered {
                continue;
            }
            // a long match continuing from the previous position: its far ends were relaxed
            // from there; only its short lengths can start a better split here
            let cont = l > opt.long_match && pcands_at == i && pcands.iter().any(|&(pl, pd)| pd == d && pl == l + 1);
            let top = if cont { opt.long_match.max(covered) } else { l };
            for len in covered + 1..=top {
                let c = c0 + cm.len[len] + dcost;
                if c < cost[i - a0 + len] {
                    cost[i - a0 + len] = c;
                    step[i - a0 + len] = len as u16;
                    sdist[i - a0 + len] = d as u32;
                }
            }
            covered = if cont { top } else { l };
        }
    }

    let mut path = Vec::new();
    let mut j = n;
    while j > a0 {
        let l = step[j - a0] as usize;
        assert!(l >= 1, "no step at {j} of {n}");
        path.push((j - l, l, sdist[j - a0]));
        j -= l;
    }
    path.reverse();
    path
}

/// Cost-based parse: a greedy pass gives symbol costs, then a shortest path over pixels picks
/// literals, cache hits and copies (any length up to the match) with the fewest bits. The colour
/// cache sees every pixel in order whatever the parse, so cache hits are fixed in advance.
fn tokenize_optimal(p: &[u32], w: usize, cache_bits: u32, opt: &Options, grp: &(dyn Fn(usize) -> usize + Sync), ngroups: usize, starts: &mut Vec<u32>, init: Option<Vec<Tok>>) -> Vec<Tok> {
    let n = p.len();
    // a greedy parse (given, with its starts, or made here) seeds the symbol costs
    let mut toks = match init {
        Some(t) => t,
        None => tokenize(p, w, cache_bits, opt, starts),
    };
    let mut near = vec![0u8; 8 * w + 9];
    for c in (0..120).rev() {
        let (xi, yi) = NEAR[c];
        let d = (xi + yi * w as i32).max(1) as usize;
        if d < near.len() {
            near[d] = c as u8 + 1;
        }
    }
    let dist_code = |d: usize| -> u32 { if d < near.len() && near[d] != 0 { near[d] as u32 } else { d as u32 + 120 } };
    // cache hit per pixel (parse-independent)
    let mut hit = vec![u32::MAX; if cache_bits > 0 { n } else { 0 }];
    if cache_bits > 0 {
        let mut cache = vec![0u32; 1 << cache_bits];
        for (i, &q) in p.iter().enumerate() {
            let k = cache_key(q, cache_bits);
            if cache[k] == q {
                hit[i] = k as u32;
            }
            cache[k] = q;
        }
    }
    let h_img = n / w.max(1);
    for _ in 0..opt.parse_iters.max(1) {
        let models = cost_models(&toks, starts, grp, ngroups, cache_bits);
        let nb = (h_img + BAND_ROWS - 1) / BAND_ROWS;
        let path: Vec<(usize, usize, u32)> = if opt.bands && nb > 1 {
            let chains = build_chains(p, w, opt.hash_bits, opt.parse_hash_len, opt.threads);
            let pre: &[u32] = &chains;
            let models = &models;
            let hit = &hit;
            let near = &near;
            run_bands(nb, opt.threads, |k| {
                let (a, b) = (k * BAND_ROWS * w, ((k + 1) * BAND_ROWS).min(h_img) * w);
                dp_range(&p[..b], w, a, opt, models, grp, hit, cache_bits, Some(pre), near)
            })
            .concat()
        } else {
            dp_range(p, w, 0, opt, &models, grp, &hit, cache_bits, None, &near)
        };
        toks.clear();
        starts.clear();
        let mut cache = vec![0u32; if cache_bits > 0 { 1 << cache_bits } else { 0 }];
        for &(i, l, d) in path.iter() {
            starts.push(i as u32);
            if l == 1 {
                let q = p[i];
                if cache_bits > 0 {
                    let k = cache_key(q, cache_bits);
                    if cache[k] == q {
                        toks.push(Tok::Cache(k as u32));
                        continue;
                    }
                    cache[k] = q;
                }
                toks.push(Tok::Lit(q));
            } else {
                toks.push(Tok::Copy(l as u32, dist_code(d as usize)));
                if cache_bits > 0 {
                    for &q in &p[i..i + l] {
                        cache[cache_key(q, cache_bits)] = q;
                    }
                }
            }
        }
    }
    toks
}

/// Prefix-code groups by clustering blocks (2^bits square) on their symbol statistics: seed k
/// groups by each block's bits under one global model, then reassign every block to the group
/// that codes its symbols cheapest and recompute, a few rounds. Returns the group per block
/// (numbered densely) and the number of groups.
fn cluster_blocks(toks: &[Tok], starts: &[u32], mw: usize, h: usize, bits: u32, cache_bits: u32, k: usize, rounds: usize, merge_hdr: f32, threads: usize) -> (Vec<u32>, usize) {
    let bpr = (mw + (1 << bits) - 1) >> bits;
    let nb = bpr * ((h + (1 << bits) - 1) >> bits);
    let gsize = 256 + NUM_LEN + if cache_bits > 0 { 1 << cache_bits } else { 0 };
    // one index space for all five alphabets
    let (o_r, o_b, o_a, o_d) = (gsize, gsize + 256, gsize + 512, gsize + 768);
    let total = gsize + 768 + NUM_DIST;
    // per block: (symbol index, count), gathered with a stamp table
    let mut by_block: Vec<Vec<u32>> = vec![Vec::new(); nb];
    for (t, &i) in toks.iter().zip(starts) {
        let i = i as usize;
        let b = ((i / mw) >> bits) * bpr + ((i % mw) >> bits);
        let v = &mut by_block[b];
        match *t {
            Tok::Lit(q) => {
                v.push((q >> 8 & 255) as u32);
                v.push(o_r as u32 + (q >> 16 & 255));
                v.push(o_b as u32 + (q & 255));
                v.push(o_a as u32 + (q >> 24));
            }
            Tok::Cache(c) => v.push((256 + NUM_LEN) as u32 + c),
            Tok::Copy(l, d) => {
                v.push(256 + prefix(l).0);
                v.push(o_d as u32 + prefix(d).0);
            }
        }
    }
    let blocks: Vec<Vec<(u32, u32)>> = by_block
        .into_iter()
        .map(|mut v| {
            v.sort_unstable();
            let mut out: Vec<(u32, u32)> = Vec::new();
            for x in v {
                match out.last_mut() {
                    Some(e) if e.0 == x => e.1 += 1,
                    _ => out.push((x, 1)),
                }
            }
            out
        })
        .collect();
    let ranges = [(0, gsize), (o_r, o_r + 256), (o_b, o_b + 256), (o_a, o_a + 256), (o_d, total)];
    let costs_of = |assign: &[u32], ng: usize| -> Vec<Vec<f32>> {
        let mut hs = vec![vec![0u32; total]; ng];
        for (b, bl) in blocks.iter().enumerate() {
            let hg = &mut hs[assign[b] as usize];
            for &(x, c) in bl {
                hg[x as usize] += c;
            }
        }
        hs.iter()
            .map(|hg| {
                let mut c = vec![0f32; total];
                for &(lo, hi) in &ranges {
                    for (x, v) in bit_costs(&hg[lo..hi]).into_iter().enumerate() {
                        c[lo + x] = v as f32;
                    }
                }
                c
            })
            .collect()
    };
    let used: Vec<usize> = (0..nb).filter(|&b| !blocks[b].is_empty()).collect();
    let mut assign = vec![0u32; nb];
    let g0 = costs_of(&assign, 1);
    let mut seed: Vec<(f32, usize)> = used.iter().map(|&b| (blocks[b].iter().map(|&(x, c)| c as f32 * g0[0][x as usize]).sum(), b)).collect();
    let k = k.min(used.len()).max(1);
    seed.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    let n = seed.len().max(1);
    for (j, &(_, b)) in seed.iter().enumerate() {
        assign[b] = (j * k / n) as u32;
    }
    let mut ng = k;
    let reassign = |assign: &mut Vec<u32>, mut ng: usize, rounds: usize| -> usize {
    for _ in 0..rounds {
        let costs = costs_of(assign, ng);
        // cheapest group per block, in chunks on several threads
        let chunk = 1024;
        let nch = (used.len() + chunk - 1) / chunk;
        let picks = run_bands(nch, threads, |k| {
            used[k * chunk..((k + 1) * chunk).min(used.len())]
                .iter()
                .map(|&b| {
                    let mut best = (f32::MAX, 0u32);
                    for (g, c) in costs.iter().enumerate() {
                        let x: f32 = blocks[b].iter().map(|&(s, n)| n as f32 * c[s as usize]).sum();
                        if x < best.0 {
                            best = (x, g as u32);
                        }
                    }
                    best.1
                })
                .collect::<Vec<u32>>()
        });
        for (&b, g) in used.iter().zip(picks.into_iter().flatten()) {
            assign[b] = g;
        }
        let mut cnt = vec![0usize; ng];
        for &b in &used {
            cnt[assign[b] as usize] += 1;
        }
        let mut remap = vec![0u32; ng];
        let mut m = 0u32;
        for g in 0..ng {
            remap[g] = m;
            m += (cnt[g] > 0) as u32;
        }
        for a in assign.iter_mut() {
            *a = remap[*a as usize];
        }
        ng = (m as usize).max(1);
    }
    ng
    };
    ng = reassign(&mut assign, ng, rounds);
    if merge_hdr > 0.0 && ng > 1 {
        // merge groups while one more set of codes costs more than it saves (entropy plus a
        // rough code-description cost per used symbol), as libwebp does
        let mut hs = vec![vec![0u32; total]; ng];
        for &b in &used {
            let hg = &mut hs[assign[b] as usize];
            for &(x, c) in &blocks[b] {
                hg[x as usize] += c;
            }
        }
        let gcost = |h: &[u32]| -> f64 {
            ranges.iter().map(|&(lo, hi)| {
                let r = &h[lo..hi];
                let used = r.iter().filter(|&&v| v > 0).count();
                entropy(r) + if used <= 1 { 4.0 } else { merge_hdr as f64 * used as f64 + 16.0 }
            }).sum()
        };
        let mut cost: Vec<f64> = hs.iter().map(|h| gcost(h)).collect();
        let mut alive: Vec<bool> = vec![true; ng];
        let mut tmp = vec![0u32; total];
        loop {
            let mut best = (0.0f64, 0usize, 0usize);
            for a in 0..ng {
                for b in a + 1..ng {
                    if !alive[a] || !alive[b] {
                        continue;
                    }
                    for x in 0..total {
                        tmp[x] = hs[a][x] + hs[b][x];
                    }
                    let d = gcost(&tmp) - cost[a] - cost[b];
                    if d < best.0 {
                        best = (d, a, b);
                    }
                }
            }
            if best.0 >= 0.0 {
                break;
            }
            let (_, a, b) = best;
            let hb = std::mem::take(&mut hs[b]);
            for x in 0..total {
                hs[a][x] += hb[x];
            }
            cost[a] = gcost(&hs[a]);
            alive[b] = false;
            for g in assign.iter_mut() {
                if *g as usize == b {
                    *g = a as u32;
                }
            }
        }
        let mut remap = vec![0u32; ng];
        let mut m = 0u32;
        for g in 0..ng {
            remap[g] = m;
            m += alive[g] as u32;
        }
        for a in assign.iter_mut() {
            *a = remap[*a as usize];
        }
        ng = (m as usize).max(1);
        ng = reassign(&mut assign, ng, 2);
    }
    (assign, ng)
}

/// Hash chains for the whole image, built in bands in parallel and then linked: entry i is the
/// previous position whose `hl` pixels hash like i's (u32::MAX: none).
fn build_chains(p: &[u32], w: usize, hb: u32, hl: usize, threads: usize) -> Vec<u32> {
    let n = p.len();
    let mut prev = vec![u32::MAX; n];
    let hl = hl.clamp(3, 8);
    let hash = |i: usize| -> usize {
        let mut x = p[i].wrapping_mul(0x9E3779B1) ^ p[i + 1].wrapping_mul(0x85EBCA77) ^ p[i + 2].wrapping_mul(0xC2B2AE3D);
        for k in 3..hl {
            x = x.rotate_left(5) ^ p[i + k].wrapping_mul(0x27D4EB2F);
        }
        (x.wrapping_mul(0x9E3779B1) >> (32 - hb)) as usize
    };
    let last = n.saturating_sub(hl - 1); // positions with a full key
    let h = n / w.max(1);
    let t = threads.max(1).min(h / 16).max(1);
    let bounds: Vec<usize> = (0..=t).map(|k| (h * k / t * w).min(last)).collect();
    // per band: chains inside it, and each hash's first and last position
    let band = |a: usize, b: usize, mine: &mut [u32]| {
        let mut head = vec![u32::MAX; 1 << hb];
        let mut first = vec![u32::MAX; 1 << hb];
        for i in a..b {
            let x = hash(i);
            mine[i - a] = head[x];
            if head[x] == u32::MAX {
                first[x] = i as u32;
            }
            head[x] = i as u32;
        }
        (first, head)
    };
    if t <= 1 {
        // no threads (also the path WebAssembly takes): one band is the whole chain
        let _ = band(0, last, &mut prev[..last]);
        return prev;
    }
    let ends: Vec<(Vec<u32>, Vec<u32>)> = std::thread::scope(|sc| {
        let mut rest: &mut [u32] = &mut prev[..];
        let mut hs = Vec::new();
        let mut off = 0;
        for k in 0..t {
            let (a, b) = (bounds[k], bounds[k + 1]);
            let (_, r) = std::mem::take(&mut rest).split_at_mut(a - off);
            let (mine, r) = r.split_at_mut(b - a);
            rest = r;
            off = b;
            let band = &band;
            hs.push(sc.spawn(move || band(a, b, mine)));
        }
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let mut glast = vec![u32::MAX; 1 << hb];
    for (first, head) in &ends {
        for x in 0..1usize << hb {
            if first[x] != u32::MAX {
                prev[first[x] as usize] = glast[x];
                glast[x] = head[x];
            }
        }
    }
    prev
}

/// Greedy parse. Without a colour cache (added afterwards) the image is parsed in bands of
/// BAND_ROWS rows, in parallel when threads > 1, over hash chains built for the whole image, so
/// matches reach back anywhere and the output does not depend on the number of threads.
fn tokenize(p: &[u32], w: usize, cache_bits: u32, opt: &Options, starts: &mut Vec<u32>) -> Vec<Tok> {
    let n = p.len();
    let h = n / w.max(1);
    let nb = (h + BAND_ROWS - 1) / BAND_ROWS;
    if nb <= 1 || cache_bits > 0 || !opt.bands {
        return tokenize_range(p, w, cache_bits, opt, 0, 0, None, starts);
    }
    let chains = build_chains(p, w, opt.hash_bits, opt.hash_len, opt.threads);
    let pre: &[u32] = &chains;
    let parts = run_bands(nb, opt.threads, |k| {
        let (a, b) = (k * BAND_ROWS * w, ((k + 1) * BAND_ROWS).min(h) * w);
        let mut st = Vec::new();
        let tk = tokenize_range(&p[..b], w, 0, opt, a, a, Some(pre), &mut st);
        (tk, st)
    });
    let mut toks = Vec::with_capacity(parts.iter().map(|x| x.0.len()).sum());
    for (tk, st) in parts {
        toks.extend(tk);
        starts.extend(st);
    }
    toks
}

const BAND_ROWS: usize = 128;

/// Runs f(0..n) on up to `threads` threads; results in order.
fn run_bands<T: Send>(n: usize, threads: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let t = threads.max(1).min(n);
    if t <= 1 {
        return (0..n).map(f).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut out: Vec<Option<T>> = (0..n).map(|_| None).collect();
    let done: Vec<Vec<(usize, T)>> = std::thread::scope(|sc| {
        let hs: Vec<_> = (0..t)
            .map(|_| {
                sc.spawn(|| {
                    let mut mine = Vec::new();
                    loop {
                        let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if k >= n {
                            break;
                        }
                        mine.push((k, f(k)));
                    }
                    mine
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    for v in done {
        for (k, x) in v {
            out[k] = Some(x);
        }
    }
    out.into_iter().map(|x| x.unwrap()).collect()
}

/// Greedy parse of positions start.. of p (matches may reach back anywhere; positions from warm
/// on are in the match finder).
fn tokenize_range(p: &[u32], w: usize, cache_bits: u32, opt: &Options, start: usize, warm: usize, pre: Option<&[u32]>, starts: &mut Vec<u32>) -> Vec<Tok> {
    let n = p.len();
    // distance -> smallest neighbourhood code
    let mut near = vec![0u8; 8 * w + 9];
    for c in (0..120).rev() {
        let (xi, yi) = NEAR[c];
        let d = (xi + yi * w as i32).max(1) as usize;
        if d < near.len() {
            near[d] = c as u8 + 1;
        }
    }
    let dist_code = |d: usize| -> u32 {
        if d < near.len() && near[d] != 0 {
            near[d] as u32
        } else {
            d as u32 + 120
        }
    };
    let chain = opt.chain.max(1);
    let mut m = Matcher { head: if pre.is_some() { vec![] } else { vec![u32::MAX; 1 << opt.hash_bits] }, prev: if chain > 1 && pre.is_none() { vec![u32::MAX; n - warm] } else { vec![] }, hb: opt.hash_bits, chain, nice: opt.nice, pen: opt.dist_pen, hl: opt.hash_len.clamp(3, 8), base: warm, pre };
    for k in warm..start {
        m.insert(p, k);
    }
    let mut cache = vec![0u32; if cache_bits > 0 { 1 << cache_bits } else { 0 }];
    let mut toks = Vec::with_capacity((n - start) / 4);
    let min_len = opt.min_len.max(1);
    let mut last_d = 1usize;
    let mut next: Option<(usize, usize)> = None;
    let mut i = start;
    let mut misses = 0usize;
    while i < n {
        // after a run of literals (photo areas) search shallowly until matches return
        m.chain = if misses > opt.accel { (misses % opt.accel_step.max(1) == 0) as usize } else { chain };
        let (mut bl, mut bd) = next.take().unwrap_or_else(|| m.find(p, i, w, last_d));
        m.insert(p, i);
        if bl >= min_len && opt.lazy && bl < opt.lazy_max && i + 1 < n {
            let (l2, d2) = m.find(p, i + 1, w, last_d);
            if l2 > bl + 1 {
                next = Some((l2, d2));
                bl = 0;
                bd = 0;
            }
        }
        if bl >= min_len {
            toks.push(Tok::Copy(bl as u32, dist_code(bd)));
            starts.push(i as u32);
            last_d = bd;
            misses = 0;
            let end = i + bl;
            if cache_bits > 0 {
                for &q in &p[i..end] {
                    cache[cache_key(q, cache_bits)] = q;
                }
            }
            for k in i + 1..end {
                m.insert(p, k);
            }
            i = end;
        } else {
            let _ = bd;
            misses += 1;
            let q = p[i];
            starts.push(i as u32);
            if cache_bits > 0 {
                let k = cache_key(q, cache_bits);
                if cache[k] == q {
                    toks.push(Tok::Cache(k as u32));
                } else {
                    cache[k] = q;
                    toks.push(Tok::Lit(q));
                }
            } else {
                toks.push(Tok::Lit(q));
            }
            i += 1;
        }
    }
    toks
}

// ---------------------------------------------------------------- transforms

#[inline(always)]
fn sub_px(a: u32, b: u32) -> u32 {
    let ag = 0x00ff00ffu32.wrapping_add(a & 0xff00ff00).wrapping_sub(b & 0xff00ff00);
    let rb = 0xff00ff00u32.wrapping_add(a & 0x00ff00ff).wrapping_sub(b & 0x00ff00ff);
    (ag & 0xff00ff00) | (rb & 0x00ff00ff)
}

#[inline(always)]
fn avg2(a: u32, b: u32) -> u32 {
    (((a ^ b) & 0xfefefefe) >> 1) + (a & b)
}

#[inline(always)]
fn ch(p: u32, s: u32) -> i32 {
    (p >> s & 255) as i32
}

fn select(l: u32, t: u32, tl: u32) -> u32 {
    let (mut pl, mut pt) = (0, 0);
    for s in [0, 8, 16, 24] {
        pl += (ch(t, s) - ch(tl, s)).abs();
        pt += (ch(l, s) - ch(tl, s)).abs();
    }
    if pl < pt {
        l
    } else {
        t
    }
}

fn clamp_full(a: u32, b: u32, c: u32) -> u32 {
    let mut o = 0;
    for s in [0, 8, 16, 24] {
        o |= ((ch(a, s) + ch(b, s) - ch(c, s)).clamp(0, 255) as u32) << s;
    }
    o
}

fn clamp_half(a: u32, b: u32) -> u32 {
    let mut o = 0;
    for s in [0, 8, 16, 24] {
        let (x, y) = (ch(a, s), ch(b, s));
        o |= ((x + (x - y) / 2).clamp(0, 255) as u32) << s;
    }
    o
}

#[inline(always)]
fn predict(mode: u32, l: u32, t: u32, tl: u32, tr: u32) -> u32 {
    match mode {
        0 => 0xff000000,
        1 => l,
        2 => t,
        3 => tr,
        4 => tl,
        5 => avg2(avg2(l, tr), t),
        6 => avg2(l, tl),
        7 => avg2(l, t),
        8 => avg2(tl, t),
        9 => avg2(t, tr),
        10 => avg2(avg2(l, tl), avg2(t, tr)),
        11 => select(l, t, tl),
        12 => clamp_full(l, t, tl),
        _ => clamp_half(avg2(l, t), tl),
    }
}

/// Residuals of block (bx, by) under `mode`. With `write`, stores them in res; otherwise returns
/// the sum of |signed residual| over every `step`-th row (to choose a mode).
fn predict_block(s: &[u32], res: &mut [u32], w: usize, h: usize, bits: u32, bx: usize, by: usize, mode: u32, write: bool, step: usize) -> u64 {
    macro_rules! go {
        ($($m:literal)*) => {
            match mode {
                $($m => block::<$m>(s, res, w, h, bits, bx, by, write, step),)*
                _ => unreachable!(),
            }
        };
    }
    go!(0 1 2 3 4 5 6 7 8 9 10 11 12 13)
}

fn block<const M: u32>(s: &[u32], res: &mut [u32], w: usize, h: usize, bits: u32, bx: usize, by: usize, write: bool, step: usize) -> u64 {
    let (x0, y0) = (bx << bits, by << bits);
    let (x1, y1) = ((x0 + (1 << bits)).min(w), (y0 + (1 << bits)).min(h));
    let mut cost = 0u64;
    let mut y = y0;
    while y < y1 {
        let row = y * w;
        // borders: top row predicts from the left, left column from the top, (0, 0) from black
        let xs = if x0 == 0 {
            let pr = if y == 0 { 0xff000000 } else { s[row - w] };
            let r = sub_px(s[row], pr);
            if write { res[row] = r } else { cost += lcost4(r) }
            1
        } else {
            x0
        };
        if y == 0 {
            for x in xs..x1 {
                let r = sub_px(s[x], s[x - 1]);
                if write { res[x] = r } else { cost += lcost4(r) }
            }
        } else if M == 0 {
            for i in row + xs..row + x1 {
                let r = s[i].wrapping_sub(0xff000000);
                if write { res[i] = r } else { cost += lcost4(r) }
            }
        } else {
            for i in row + xs..row + x1 {
                let r = sub_px(s[i], predict(M, s[i - 1], s[i - w], s[i - w - 1], s[i - w + 1]));
                if write { res[i] = r } else { cost += lcost4(r) }
            }
        }
        y += if write { 1 } else { step };
    }
    cost
}

#[inline(always)]
fn lcost4(r: u32) -> u64 {
    LOGC[(r as u8 as i8).unsigned_abs() as usize] as u64 + LOGC[((r >> 8) as u8 as i8).unsigned_abs() as usize] as u64
        + LOGC[((r >> 16) as u8 as i8).unsigned_abs() as usize] as u64 + LOGC[((r >> 24) as u8 as i8).unsigned_abs() as usize] as u64
}

/// 16 * log2(1 + k): a rough bit cost of a residual of size k.
static LOGC: [u16; 129] = {
    let mut t = [0u16; 129];
    // integer approximation of 16*log2(1+k) without floats in const context
    let mut k = 0;
    while k < 129 {
        let v = (k + 1) as u32;
        let lz = 31 - v.leading_zeros(); // floor(log2 v)
        let frac = ((v << (16 - lz)) & 0xffff) >> 12; // next 4 bits as a linear fraction
        t[k] = (lz * 16 + frac) as u16;
        k += 1;
    }
    t
};

#[inline(always)]
fn abs4(r: u32) -> u64 {
    (r as u8 as i8).unsigned_abs() as u64 + ((r >> 8) as u8 as i8).unsigned_abs() as u64
        + ((r >> 16) as u8 as i8).unsigned_abs() as u64 + ((r >> 24) as u8 as i8).unsigned_abs() as u64
}

/// Apply the predictor transform in place (block modes in `modes`). Rows are processed bottom-up
/// and right to left, so every neighbour read is still an original pixel.
fn predict_inplace(s: &mut [u32], w: usize, h: usize, bits: u32, modes: &[u32], threads: usize) {
    let bpr = (w + (1 << bits) - 1) >> bits;
    let nb = (h + BAND_ROWS - 1) / BAND_ROWS;
    if threads <= 1 || nb <= 1 {
        for y in (1..h).rev() {
            pred_row(s, w, y * w, y, bits, modes, bpr);
        }
    } else {
        // bands in parallel, bottom-up inside each; a band's first row is predicted from a copy
        // of the row above it, taken before that row changes
        let above: Vec<Vec<u32>> = (0..nb).map(|k| if k == 0 { Vec::new() } else { s[(k * BAND_ROWS - 1) * w..k * BAND_ROWS * w].to_vec() }).collect();
        let mut bands: Vec<(usize, &mut [u32])> = Vec::new();
        let mut rest: &mut [u32] = &mut s[..];
        for k in 0..nb {
            let rows = BAND_ROWS.min(h - k * BAND_ROWS);
            let (b, r) = std::mem::take(&mut rest).split_at_mut(rows * w);
            bands.push((k, b));
            rest = r;
        }
        let next = std::sync::atomic::AtomicUsize::new(0);
        let slots: Vec<std::sync::Mutex<Option<(usize, &mut [u32])>>> = bands.into_iter().map(|b| std::sync::Mutex::new(Some(b))).collect();
        std::thread::scope(|sc| {
            for _ in 0..threads.min(nb) {
                sc.spawn(|| loop {
                    let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if k >= nb {
                        break;
                    }
                    let (_, b) = slots[k].lock().unwrap().take().unwrap();
                    let y0 = k * BAND_ROWS;
                    let rows = b.len() / w;
                    for r in (1..rows).rev() {
                        pred_row(b, w, r * w, y0 + r, bits, modes, bpr);
                    }
                    if k > 0 {
                        let mut tmp = above[k].clone();
                        tmp.extend_from_slice(&b[..w]);
                        pred_row(&mut tmp, w, w, y0, bits, modes, bpr);
                        b[..w].copy_from_slice(&tmp[w..]);
                    }
                });
            }
        });
    }
    for x in (1..w).rev() {
        s[x] = sub_px(s[x], s[x - 1]);
    }
    s[0] = sub_px(s[0], 0xff000000);
}

/// Predicts one row (offset `row` in s, image row y >= 1) in place, right to left; the row above
/// must still hold pixels.
fn pred_row(s: &mut [u32], w: usize, row: usize, y: usize, bits: u32, modes: &[u32], bpr: usize) {
    for bx in (0..bpr).rev() {
        let xa = (bx << bits).max(1);
        let xb = ((bx + 1) << bits).min(w);
        let m = modes[(y >> bits) * bpr + bx];
        macro_rules! go {
            ($($k:literal)*) => {
                match m {
                    $($k => seg::<$k>(s, w, row, xa, xb),)*
                    _ => unreachable!(),
                }
            };
        }
        go!(0 1 2 3 4 5 6 7 8 9 10 11 12 13);
    }
    s[row] = sub_px(s[row], s[row - w]);
}

#[inline(always)]
fn seg<const M: u32>(s: &mut [u32], w: usize, row: usize, xa: usize, xb: usize) {
    for i in (row + xa..row + xb).rev() {
        let pr = if M == 0 { 0xff000000 } else { predict(M, s[i - 1], s[i - w], s[i - w - 1], s[i - w + 1]) };
        s[i] = sub_px(s[i], pr);
    }
}

#[inline(always)]
fn ct_delta(t: i8, c: i8) -> i32 {
    (t as i32 * c as i32) >> 5
}

#[inline(always)]
fn ct_apply(q: u32, g2r: i8, g2b: i8, r2b: i8) -> u32 {
    let g = (q >> 8) as u8 as i8;
    let r = (q >> 16) as u8 as i8;
    let b = q as u8 as i8;
    let nr = (r as i32 - ct_delta(g2r, g)) & 255;
    let nb = (b as i32 - ct_delta(g2b, g) - ct_delta(r2b, r)) & 255;
    (q & 0xff00ff00) | (nr as u32) << 16 | nb as u32
}

/// Colour transform for predicted blocks (unpredicted blocks keep the identity): per block, a
/// least-squares estimate of green-to-red, green-to-blue and red-to-blue, kept only if it shrinks
/// the residuals. Applies it to s; returns the transform image (one pixel per block).
fn color_transform(s: &mut [u32], w: usize, h: usize, bits: u32, modes: &[u32]) -> Vec<u32> {
    let bpr = (w + (1 << bits) - 1) >> bits;
    let mut img = vec![0xff000000u32; modes.len()];
    for (k, &m) in modes.iter().enumerate() {
        if m == 0 {
            continue;
        }
        let (bx, by) = (k % bpr, k / bpr);
        let (x0, y0) = (bx << bits, by << bits);
        let (x1, y1) = ((x0 + (1 << bits)).min(w), (y0 + (1 << bits)).min(h));
        let (mut gg, mut rg, mut bg, mut rr, mut br) = (0i64, 0i64, 0i64, 0i64, 0i64);
        for y in y0..y1 {
            for &q in &s[y * w + x0..y * w + x1] {
                let (g, r, b) = ((q >> 8) as u8 as i8 as i64, (q >> 16) as u8 as i8 as i64, q as u8 as i8 as i64);
                gg += g * g;
                rg += r * g;
                bg += b * g;
                rr += r * r;
                br += b * r;
            }
        }
        let est = |num: i64, den: i64| if den == 0 { 0 } else { ((num * 32) as f64 / den as f64).round().clamp(-128.0, 127.0) as i8 };
        let g2r = est(rg, gg);
        let g2b = est(bg, gg);
        // red-to-blue on what green leaves of blue
        let r2b = est(br - (g2b as i64 * rg) / 32, rr);
        if g2r == 0 && g2b == 0 && r2b == 0 {
            continue;
        }
        let (mut c0, mut c1) = (0u64, 0u64);
        for y in y0..y1 {
            for &q in &s[y * w + x0..y * w + x1] {
                c0 += lcost4(q);
                c1 += lcost4(ct_apply(q, g2r, g2b, r2b));
            }
        }
        if c1 >= c0 {
            continue;
        }
        for y in y0..y1 {
            for q in &mut s[y * w + x0..y * w + x1] {
                *q = ct_apply(*q, g2r, g2b, r2b);
            }
        }
        img[k] = 0xff000000 | (r2b as u8 as u32) << 16 | (g2b as u8 as u32) << 8 | g2r as u8 as u32;
    }
    img
}

/// Colour transform chosen by entropy: per predicted block, candidates around the least-squares
/// estimate plus the left and upper blocks' values, scored against the red and blue statistics of
/// the blocks done so far (as libwebp does). Equal neighbours get a bonus for the cheaper
/// transform image. Applies it to s; returns the transform image.
fn color_transform_search(s: &mut [u32], w: usize, h: usize, bits: u32, modes: &[u32], radius: i32, ui_sg: bool) -> Vec<u32> {
    let bpr = (w + (1 << bits) - 1) >> bits;
    let mut img = vec![0xff000000u32; modes.len()];
    let mut cf = vec![(0i8, 0i8, 0i8); modes.len()];
    // weak prior: small residuals are likely
    let mut acc = [[0u32; 256]; 2];
    for c in 0..2 {
        for v in 0..256usize {
            let a = (v as u8 as i8).unsigned_abs() as u32;
            acc[c][v] = 1 + (64 >> a.min(6));
        }
    }
    let mut px: Vec<(i32, i32, i32)> = Vec::with_capacity(1 << (2 * bits));
    let mut lc = [[0f32; 256]; 2];
    const BONUS: f32 = 6.0;
    for (k, &m) in modes.iter().enumerate() {
        let (bx, by) = (k % bpr, k / bpr);
        let (x0, y0) = (bx << bits, by << bits);
        let (x1, y1) = ((x0 + (1 << bits)).min(w), (y0 + (1 << bits)).min(h));
        if m == 0 {
            if ui_sg {
                cf[k] = (32, 32, 0);
                img[k] = 0xff000000 | 32 << 8 | 32;
                for y in y0..y1 {
                    for q in &mut s[y * w + x0..y * w + x1] {
                        *q = ct_apply(*q, 32, 32, 0);
                    }
                }
            }
            continue;
        }
        px.clear();
        let (mut gg, mut rg, mut bg, mut rr, mut br) = (0i64, 0i64, 0i64, 0i64, 0i64);
        for y in y0..y1 {
            for &q in &s[y * w + x0..y * w + x1] {
                let (g, r, b) = ((q >> 8) as u8 as i8 as i32, (q >> 16) as u8 as i8 as i32, q as u8 as i8 as i32);
                px.push((g, r, b));
                let (g, r, b) = (g as i64, r as i64, b as i64);
                gg += g * g;
                rg += r * g;
                bg += b * g;
                rr += r * r;
                br += b * r;
            }
        }
        for c in 0..2 {
            let lt = (acc[c].iter().map(|&v| v as f32).sum::<f32>()).log2();
            for v in 0..256 {
                lc[c][v] = lt - (acc[c][v] as f32).log2();
            }
        }
        let est = |num: i64, den: i64| if den == 0 { 0 } else { ((num * 32) as f64 / den as f64).round().clamp(-128.0, 127.0) as i32 };
        let nb: Vec<(i8, i8, i8)> = {
            let mut v = Vec::new();
            if bx > 0 && modes[k - 1] != 0 {
                v.push(cf[k - 1]);
            }
            if by > 0 && modes[k - bpr] != 0 {
                v.push(cf[k - bpr]);
            }
            v
        };
        let cands = |e: i32, pick: fn(&(i8, i8, i8)) -> i8| -> Vec<i32> {
            let mut c: Vec<i32> = (-radius..=radius).map(|d| (e + d).clamp(-128, 127)).collect();
            c.push(0);
            c.push(32);
            c.extend(nb.iter().map(|t| pick(t) as i32));
            c.sort_unstable();
            c.dedup();
            c
        };
        let bonus = |v: i32, pick: fn(&(i8, i8, i8)) -> i8| -> f32 { if nb.iter().any(|t| pick(t) as i32 == v) { BONUS } else { 0.0 } };
        // green to red
        let mut best = (f32::MAX, 0i32);
        for c in cands(est(rg, gg), |t| t.0) {
            let mut cost = -bonus(c, |t| t.0);
            for &(g, r, _) in &px {
                cost += lc[0][((r - ((c * g) >> 5)) & 255) as usize];
            }
            if cost < best.0 {
                best = (cost, c);
            }
        }
        let g2r = best.1;
        // green to blue (red to blue at its estimate), then red to blue
        let g2b_e = est(bg, gg);
        let r2b_e = est(br - (g2b_e as i64 * rg) / 32, rr);
        let blue_cost = |g2b: i32, r2b: i32| -> f32 {
            let mut cost = 0.0;
            for &(g, r, b) in &px {
                cost += lc[1][((b - ((g2b * g) >> 5) - ((r2b * r) >> 5)) & 255) as usize];
            }
            cost
        };
        let mut best = (f32::MAX, 0i32);
        for c in cands(g2b_e, |t| t.1) {
            let cost = blue_cost(c, r2b_e) - bonus(c, |t| t.1);
            if cost < best.0 {
                best = (cost, c);
            }
        }
        let g2b = best.1;
        let mut best = (f32::MAX, 0i32);
        for c in cands(r2b_e, |t| t.2) {
            let cost = blue_cost(g2b, c) - bonus(c, |t| t.2);
            if cost < best.0 {
                best = (cost, c);
            }
        }
        let r2b = best.1;
        let (g2r, g2b, r2b) = (g2r as i8, g2b as i8, r2b as i8);
        cf[k] = (g2r, g2b, r2b);
        for y in y0..y1 {
            for q in &mut s[y * w + x0..y * w + x1] {
                *q = ct_apply(*q, g2r, g2b, r2b);
                acc[0][(*q >> 16 & 255) as usize] += 1;
                acc[1][(*q & 255) as usize] += 1;
            }
        }
        img[k] = 0xff000000 | (r2b as u8 as u32) << 16 | (g2b as u8 as u32) << 8 | g2r as u8 as u32;
    }
    img
}

/// Prefix-code group per block: 0 for unpredicted (UI) blocks; predicted blocks split into up to
/// `k` groups by residual activity (equal-count buckets), so smooth and noisy regions get their
/// own codes. Groups are numbered densely from 0.
fn block_groups(s: &[u32], w: usize, h: usize, bits: u32, modes: &[u32], k: u32) -> Vec<u32> {
    let bpr = (w + (1 << bits) - 1) >> bits;
    let mut act: Vec<(u64, usize)> = Vec::new();
    for (i, &m) in modes.iter().enumerate() {
        if m == 0 {
            continue;
        }
        let (bx, by) = (i % bpr, i / bpr);
        let (x0, y0) = (bx << bits, by << bits);
        let (x1, y1) = ((x0 + (1 << bits)).min(w), (y0 + (1 << bits)).min(h));
        let mut a = 0u64;
        for y in y0..y1 {
            for &q in &s[y * w + x0..y * w + x1] {
                a += abs4(q);
            }
        }
        act.push((a * 256 / ((x1 - x0) * (y1 - y0)) as u64, i));
    }
    // fewer groups for few photo blocks: each group's codes cost a few hundred bytes
    let k = (k as usize).min(act.len() / 64).max(1);
    act.sort_unstable();
    let has_ui = modes.iter().any(|&m| m == 0);
    let base = has_ui as u32;
    let mut g = vec![0u32; modes.len()];
    let n = act.len();
    for (j, &(_, i)) in act.iter().enumerate() {
        g[i] = base + (j * k / n.max(1)) as u32;
    }
    g
}

/// Pick the mode whose residuals cost fewest bits under the statistics of the residuals chosen so
/// far (acc, per channel), then add them to acc. Consistent residual statistics across blocks
/// make the shared prefix codes cheaper.
fn pick_mode_entropy(s: &[u32], w: usize, h: usize, bits: u32, bx: usize, by: usize, modes: &[u32], acc: &mut [[u32; 256]; 4], tile: &mut Vec<u32>, step: usize) -> u32 {
    // bit cost of each residual value under the running statistics
    let mut lc = [[0f32; 256]; 4];
    for c in 0..4 {
        let lt = (acc[c].iter().map(|&v| v as f32).sum::<f32>() + 256.0).log2();
        for v in 0..256 {
            lc[c][v] = lt - (acc[c][v] as f32 + 1.0).log2();
        }
    }
    let mut best = (f32::MAX, modes[0]);
    for &m in modes {
        tile_residuals_fast(s, w, h, bits, bx, by, m, tile, step);
        let mut cost = 0f32;
        for &r in tile.iter() {
            cost += lc[0][(r & 255) as usize] + lc[1][(r >> 8 & 255) as usize] + lc[2][(r >> 16 & 255) as usize] + lc[3][(r >> 24) as usize];
        }
        if cost < best.0 {
            best = (cost, m);
        }
    }
    tile_residuals_fast(s, w, h, bits, bx, by, best.1, tile, 1);
    for &r in tile.iter() {
        acc[0][(r & 255) as usize] += 1;
        acc[1][(r >> 8 & 255) as usize] += 1;
        acc[2][(r >> 16 & 255) as usize] += 1;
        acc[3][(r >> 24) as usize] += 1;
    }
    best.1
}

/// Residuals of a block under `mode` (every `step`-th row), one compiled loop per mode.
fn tile_residuals_fast(s: &[u32], w: usize, h: usize, bits: u32, bx: usize, by: usize, mode: u32, out: &mut Vec<u32>, step: usize) {
    macro_rules! go {
        ($($k:literal)*) => {
            match mode {
                $($k => tres::<$k>(s, w, h, bits, bx, by, out, step),)*
                _ => unreachable!(),
            }
        };
    }
    go!(0 1 2 3 4 5 6 7 8 9 10 11 12 13)
}

fn tres<const M: u32>(s: &[u32], w: usize, h: usize, bits: u32, bx: usize, by: usize, out: &mut Vec<u32>, step: usize) {
    let (x0, y0) = (bx << bits, by << bits);
    let (x1, y1) = ((x0 + (1 << bits)).min(w), (y0 + (1 << bits)).min(h));
    out.clear();
    let mut y = y0;
    while y < y1 {
        let row = y * w;
        if y == 0 {
            for x in x0..x1 {
                out.push(sub_px(s[x], if x == 0 { 0xff000000 } else { s[x - 1] }));
            }
        } else {
            let xs = if x0 == 0 {
                out.push(sub_px(s[row], s[row - w]));
                1
            } else {
                x0
            };
            for i in row + xs..row + x1 {
                let pr = if M == 0 { 0xff000000 } else { predict(M, s[i - 1], s[i - w], s[i - w - 1], s[i - w + 1]) };
                out.push(sub_px(s[i], pr));
            }
        }
        y += step;
    }
}

/// Colour-cache size (0 = none) that minimises the estimated literal cost of a parse. The cache
/// holds every pixel in order, so hits at literal positions do not depend on the cache size the
/// parse was made with.
fn choose_cache(p: &[u32], w: usize, toks: &[Tok], starts: &[u32]) -> u32 {
    const CAND: [u32; 7] = [3, 5, 7, 8, 9, 10, 11];
    let mut caches: Vec<Vec<u32>> = CAND.iter().map(|&b| vec![0u32; 1 << b]).collect();
    let mut green: Vec<Vec<u32>> = CAND.iter().map(|&b| vec![0u32; 256 + 24 + (1 << b)]).collect();
    let mut rba: Vec<[[u32; 256]; 3]> = vec![[[0; 256]; 3]; CAND.len()];
    let mut g0 = vec![0u32; 256 + 24];
    let mut rba0 = [[0u32; 256]; 3];
    let mut pos = 0usize;
    let ins = |caches: &mut Vec<Vec<u32>>, q: u32| {
        let hq = q.wrapping_mul(0x1e35a7bd);
        for (c, &b) in caches.iter_mut().zip(CAND.iter()) {
            c[(hq >> (32 - b)) as usize] = q;
        }
    };
    // sample bands of 16 rows (at least 8 bands)
    let h = p.len() / w.max(1);
    let step = (h / 16 / 8).clamp(1, 8);
    for (t, &st) in toks.iter().zip(starts) {
        let i = st as usize;
        if (i / w / 16) % step != 0 {
            continue;
        }
        let _ = pos;
        match *t {
            Tok::Copy(len, _) => {
                let sym = 256 + prefix(len).0 as usize;
                g0[sym] += 1;
                for g in green.iter_mut() {
                    g[sym] += 1;
                }
                for &q in &p[i..i + len as usize] {
                    ins(&mut caches, q);
                }
                pos = i + len as usize;
            }
            _ => {
                let q = p[i];
                let (a, r, g, b) = ((q >> 24) as usize, (q >> 16 & 255) as usize, (q >> 8 & 255) as usize, (q & 255) as usize);
                g0[g] += 1;
                rba0[0][r] += 1;
                rba0[1][b] += 1;
                rba0[2][a] += 1;
                let hq = q.wrapping_mul(0x1e35a7bd);
                for k in 0..CAND.len() {
                    let key = (hq >> (32 - CAND[k])) as usize;
                    if caches[k][key] == q {
                        green[k][280 + key] += 1;
                    } else {
                        green[k][g] += 1;
                        rba[k][0][r] += 1;
                        rba[k][1][b] += 1;
                        rba[k][2][a] += 1;
                        caches[k][key] = q;
                    }
                }
                pos = i + 1;
            }
        }
    }
    // entropy plus a rough code-description cost per used symbol
    let cost = |g: &[u32], h: &[[u32; 256]; 3]| -> f64 {
        let used = |x: &[u32]| x.iter().filter(|&&v| v > 0).count() as f64;
        entropy(g) + 4.0 * used(g) + h.iter().map(|x| entropy(x) + 4.0 * used(x)).sum::<f64>()
    };
    let mut best = (cost(&g0, &rba0), 0u32);
    for k in 0..CAND.len() {
        let c = cost(&green[k], &rba[k]);
        if c < best.0 {
            best = (c, CAND[k]);
        }
    }
    if std::env::var_os("SCXW_CACHE").is_some() {
        eprintln!("cache {}", best.1);
    }
    best.1
}

/// Rewrites the literal tokens of a parse for another colour-cache size.
fn recache(p: &[u32], toks: &mut [Tok], starts: &[u32], bits: u32) {
    let mut cache = vec![0u32; if bits > 0 { 1 << bits } else { 0 }];
    for (t, &st) in toks.iter_mut().zip(starts) {
        let i = st as usize;
        match *t {
            Tok::Copy(len, _) => {
                if bits > 0 {
                    for &q in &p[i..i + len as usize] {
                        cache[cache_key(q, bits)] = q;
                    }
                }
            }
            _ => {
                let q = p[i];
                *t = Tok::Lit(q);
                if bits > 0 {
                    let k = cache_key(q, bits);
                    if cache[k] == q {
                        *t = Tok::Cache(k as u32);
                    }
                    cache[k] = q;
                }
            }
        }
    }
}

fn entropy(h: &[u32]) -> f64 {
    let t: u64 = h.iter().map(|&v| v as u64).sum();
    if t == 0 {
        return 0.0;
    }
    h.iter().filter(|&&v| v > 0).map(|&v| v as f64 * ((t as f64) / v as f64).log2()).sum()
}

/// Whether subtracting green lowers the entropy of red and blue differences between neighbours
/// (a sample of every 4th row; UI greys gain, photos often lose).
fn sub_green_pays(p: &[u32]) -> bool {
    let (mut a, mut b) = ([0u32; 256], [0u32; 256]);
    for (k, i) in (1..p.len()).step_by(4).enumerate() {
        let _ = k;
        let (q, l) = (p[i], p[i - 1]);
        let d = sub_px(q, l);
        let g = d >> 8 & 255;
        let (r, bl) = (d >> 16 & 255, d & 255);
        a[r as usize] += 1;
        a[bl as usize] += 1;
        b[(r.wrapping_sub(g) & 255) as usize] += 1;
        b[(bl.wrapping_sub(g) & 255) as usize] += 1;
    }
    entropy(&b) < entropy(&a)
}

/// Per block, the percentage of its non-flat pixels (not equal to the left or top neighbour) that
/// start a run of 3 seen earlier in the image: text blocks LZ77 codes well unpredicted.
fn repeat_pct(s: &[u32], w: usize, h: usize, bits: u32) -> Vec<u8> {
    let bpr = (w + (1 << bits) - 1) >> bits;
    let bh = (h + (1 << bits) - 1) >> bits;
    let mut cnt = vec![0u32; bpr * bh];
    let mut nfl = vec![0u32; bpr * bh];
    const HB: u32 = 18;
    let mut head = vec![u32::MAX; 1 << HB];
    let n = s.len();
    for y in 0..h {
        let brow = (y >> bits) * bpr;
        for x in 0..w {
            let i = y * w + x;
            let flat = x > 0 && s[i] == s[i - 1] || y > 0 && s[i] == s[i - w];
            if flat {
                continue;
            }
            let b = brow + (x >> bits);
            nfl[b] += 1;
            // only non-flat pixels are looked up and inserted (text edges against text edges)
            if i + 2 < n {
                let hsh = ((s[i].wrapping_mul(0x9E3779B1) ^ s[i + 1].wrapping_mul(0x85EBCA77) ^ s[i + 2].wrapping_mul(0xC2B2AE3D)) >> (32 - HB)) as usize;
                let c = head[hsh];
                head[hsh] = i as u32;
                if c != u32::MAX {
                    let c = c as usize;
                    if s[c] == s[i] && s[c + 1] == s[i + 1] && s[c + 2] == s[i + 2] {
                        let d = i - c;
                        // shifts of the rows just above are gradients, which the predictors handle
                        let near_row = d <= 8 * w + 8 && {
                            let dy = (d + 8) / w;
                            dy >= 1 && d.abs_diff(dy * w) <= 8
                        };
                        cnt[b] += (!near_row && d <= MAX_DIST) as u32;
                    }
                }
            }
        }
    }
    // share of the non-flat pixels that repeat (text edges do, photo noise does not)
    cnt.iter().zip(&nfl).map(|(&c, &f)| if f < 16 { 0 } else { (c * 100 / f) as u8 }).collect()
}

/// Percentage of a block's pixels equal to their left or top neighbour.
fn flat_pct(s: &[u32], w: usize, h: usize, bits: u32, bx: usize, by: usize) -> u32 {
    let (x0, y0) = (bx << bits, by << bits);
    let (x1, y1) = ((x0 + (1 << bits)).min(w), (y0 + (1 << bits)).min(h));
    let mut flat = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            let i = y * w + x;
            flat += (x > 0 && s[i] == s[i - 1] || y > 0 && s[i] == s[i - w]) as u32;
        }
    }
    (flat * 100 / ((x1 - x0) * (y1 - y0)) as u32) as u32
}

// ---------------------------------------------------------------- encoder

fn to_argb(px: &[u8], ch: usize) -> Vec<u32> {
    match ch {
        1 => px.iter().map(|&g| 0xff000000 | (g as u32) * 0x010101).collect(),
        2 => px.chunks_exact(2).map(|c| (c[1] as u32) << 24 | (c[0] as u32) * 0x010101).collect(),
        3 => px.chunks_exact(3).map(|c| 0xff000000 | (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32).collect(),
        _ => px.chunks_exact(4).map(|c| (c[3] as u32) << 24 | (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32).collect(),
    }
}

/// Up to 256 distinct colours, sorted; None if more.
fn find_palette(p: &[u32]) -> Option<Vec<u32>> {
    const SLOTS: usize = 1024;
    let mut tab = [0u32; SLOTS];
    let mut used = [false; SLOTS];
    let mut count = 0;
    let mut prev = None;
    for &q in p {
        if prev == Some(q) {
            continue;
        }
        prev = Some(q);
        let mut k = cache_key(q, 10);
        loop {
            if !used[k] {
                used[k] = true;
                tab[k] = q;
                count += 1;
                if count > 256 {
                    return None;
                }
                break;
            }
            if tab[k] == q {
                break;
            }
            k = (k + 1) & (SLOTS - 1);
        }
    }
    let mut pal: Vec<u32> = (0..SLOTS).filter(|&k| used[k]).map(|k| tab[k]).collect();
    pal.sort_unstable();
    Some(pal)
}

/// Encode packed 8-bit pixels (1 gray, 2 gray+alpha, 3 RGB, 4 RGBA; rows of w*ch bytes) as a
/// lossless WebP file.
/// Transform variants tried per image at levels 3 and 4: the default classifier, every block
/// predicted, no predictor, no subtract green.
fn variants(opt: &Options) -> Vec<Options> {
    let mut v = vec![opt.clone()];
    v.push(Options { flat_pct: 101, rep_pct: 101, ..opt.clone() });
    v.push(Options { pred: -1, ..opt.clone() });
    v.push(Options { sub_green: 0, ..opt.clone() });
    for o in &mut v {
        o.trials = 0;
    }
    v
}

pub fn encode(px: &[u8], w: usize, h: usize, ch: usize, opt: &Options) -> Result<Vec<u8>, String> {
    // the variants only differ for images without a palette
    let trials = if opt.trials > 0 && opt.palette && px.len() == w * h * ch && (1..=4).contains(&ch) && find_palette(&to_argb(px, ch)).is_some() { 0 } else { opt.trials };
    match trials {
        0 => encode_one(px, w, h, ch, opt),
        1 => {
            // choose the variant with fast greedy encodes, then encode it with the full options
            let mut best = (usize::MAX, 0);
            let mut vs = variants(opt);
            vs.truncate(3); // no-subtract-green rarely wins
            let l0 = Options::level(0);
            // trial on a sample: every 4th band of 64 rows
            let row = w * ch;
            let mut sample = Vec::new();
            for y in (0..h).filter(|y| (y / 64) % 4 == 0 || h <= 256) {
                sample.extend_from_slice(&px[y * row..(y + 1) * row]);
            }
            let sh = sample.len() / row;
            // trials in parallel, one thread each
            let tt = opt.threads.max(1);
            let sizes = run_bands(vs.len(), tt, |k| {
                let v = &vs[k];
                let fast = Options { pred: v.pred, flat_pct: v.flat_pct, rep_pct: v.rep_pct, sub_green: v.sub_green, threads: 1, ..l0.clone() };
                encode_one(&sample, w, sh, ch, &fast).map(|o| o.len())
            });
            for (k, n) in sizes.into_iter().enumerate() {
                let n = n?;
                if n < best.0 {
                    best = (n, k);
                }
            }
            if std::env::var_os("SCXW_TRIAL").is_some() {
                eprintln!("trial {}", best.1);
            }
            encode_one(px, w, h, ch, &vs[best.1])
        }
        _ => {
            let mut best: Option<Vec<u8>> = None;
            let mut bk = 0;
            // variants in parallel, the threads shared out between them
            let vs = variants(opt);
            let per = (opt.threads.max(1) / vs.len()).max(1);
            let outs = run_bands(vs.len(), opt.threads.max(1), |k| encode_one(px, w, h, ch, &Options { threads: per, ..vs[k].clone() }));
            for (k, out) in outs.into_iter().enumerate() {
                let out = out?;
                if best.as_ref().map_or(true, |b| out.len() < b.len()) {
                    best = Some(out);
                    bk = k;
                }
            }
            if std::env::var_os("SCXW_TRIAL").is_some() {
                eprintln!("trial {bk}");
            }
            Ok(best.unwrap())
        }
    }
}

fn encode_one(px: &[u8], w: usize, h: usize, ch: usize, opt: &Options) -> Result<Vec<u8>, String> {
    if !(1..=4).contains(&ch) {
        return Err("channels must be 1..4".into());
    }
    if w == 0 || h == 0 || w > 16384 || h > 16384 {
        return Err("WebP sizes are 1..16384".into());
    }
    if px.len() != w * h * ch {
        return Err("pixel buffer size does not match".into());
    }
    let prof = std::env::var_os("SCXW_PROF").is_some();
    // the clock is read only when profiling: wasm32-unknown-unknown has none
    let lap = |what: &str, t: &mut Clock| {
        if let Some(x) = t {
            eprintln!("  {what:10} {:7.2} ms", x.elapsed().as_secs_f64() * 1e3);
            *t = Some(std::time::Instant::now());
        }
    };
    let mut t: Clock = if prof { Some(std::time::Instant::now()) } else { None };
    let argb = to_argb(px, ch);
    lap("argb", &mut t);
    let alpha = argb.iter().any(|&q| q >> 24 != 255);
    let mut bw = Bw::new();
    bw.put(0x2f, 8);
    bw.put(w as u32 - 1, 14);
    bw.put(h as u32 - 1, 14);
    bw.put(alpha as u32, 1);
    bw.put(0, 3);

    let pal = if opt.palette { find_palette(&argb) } else { None };
    lap("palette?", &mut t);
    let mut groups: Option<(u32, usize, Vec<u32>)> = None; // (bits, blocks per row, entropy image)
    let (main, mw, cache_bits) = if let Some(pal) = pal {
        // colour indexing transform
        bw.put(1, 1);
        bw.put(3, 2);
        bw.put(pal.len() as u32 - 1, 8);
        let mut deltas = vec![pal[0]];
        deltas.extend(pal.windows(2).map(|x| sub_px(x[1], x[0])));
        write_sub_image(&mut bw, &deltas);
        let wb = match pal.len() {
            0..=2 => 3,
            3..=4 => 2,
            5..=16 => 1,
            _ => 0,
        };
        let pw = (w + (1 << wb) - 1) >> wb;
        let bpp = 8 >> wb;
        let mut idx_of = std::collections::HashMap::with_capacity(pal.len());
        for (k, &c) in pal.iter().enumerate() {
            idx_of.insert(c, k as u32);
        }
        let mut packed = vec![0u32; pw * h];
        let (mut pc, mut pi) = (argb[0], idx_of[&argb[0]]);
        for y in 0..h {
            for x in 0..w {
                let c = argb[y * w + x];
                if c != pc {
                    pc = c;
                    pi = idx_of[&c];
                }
                packed[y * pw + (x >> wb)] |= pi << (8 + (x & ((1 << wb) - 1)) * bpp);
            }
        }
        for q in &mut packed {
            *q |= 0xff000000;
        }
        (packed, pw, opt.cache_bits_pal)
    } else {
        // subtract green, in place
        let mut s = argb;
        let mut sub_green = match opt.sub_green {
            0 => false,
            1 => true,
            _ => sub_green_pays(&s),
        };
        // per block instead, through the colour transform (green-to-red = green-to-blue = 32 is
        // subtract green): UI blocks follow the image-wide choice, photo blocks pick their own
        let ui_sg = sub_green && opt.sub_green == 2 && opt.color_tx && opt.ct_search > 0 && opt.pred < 0;
        if ui_sg {
            sub_green = false;
        }
        if sub_green {
            bw.put(1, 1);
            bw.put(2, 2);
        }
        for q in s.iter_mut().filter(|_| sub_green) {
            let g = *q >> 8 & 255;
            *q = (*q & 0xff00ff00) | ((*q >> 16).wrapping_sub(g) & 255) << 16 | (q.wrapping_sub(g) & 255);
        }
        lap("subgreen", &mut t);
        if opt.pred != -1 {
            let bits = opt.pred_bits.clamp(2, 9);
            let (bw_, bh_) = ((w + (1 << bits) - 1) >> bits, (h + (1 << bits) - 1) >> bits);
            let rep = if opt.pred == -3 && opt.rep_pct <= 100 { repeat_pct(&s, w, h, bits) } else { Vec::new() };
            lap("repeat", &mut t);
            // per band of block rows (each with its own running statistics), in parallel
            let brows = if opt.bands { ((4 * BAND_ROWS) >> bits).max(1) } else { bh_ };
            let nbands = (bh_ + brows - 1) / brows;
            let sref = &s;
            let rep = &rep;
            let modes: Vec<u32> = run_bands(nbands, opt.threads, |k| {
                let mut acc = [[0u32; 256]; 4];
                let mut tile: Vec<u32> = Vec::new();
                let mut out = Vec::new();
                for by in k * brows..((k + 1) * brows).min(bh_) {
                    for bx in 0..bw_ {
                        out.push(if opt.pred >= 0 {
                            opt.pred as u32
                        } else if opt.pred == -3 && (!rep.is_empty() && rep[by * bw_ + bx] as u32 >= opt.rep_pct || flat_pct(sref, w, h, bits, bx, by) >= opt.flat_pct) {
                            0
                        } else if opt.entropy_pick {
                            pick_mode_entropy(sref, w, h, bits, bx, by, &opt.modes, &mut acc, &mut tile, opt.pick_step)
                        } else {
                            let mut best = (u64::MAX, 0);
                            for &m in &opt.modes {
                                let c = predict_block(sref, &mut [], w, h, bits, bx, by, m, false, 2);
                                if c < best.0 {
                                    best = (c, m);
                                }
                            }
                            best.1
                        });
                    }
                }
                out
            })
            .concat();
            lap("modes", &mut t);
            predict_inplace(&mut s, w, h, bits, &modes, opt.threads);
            lap("predict", &mut t);
            bw.put(1, 1);
            bw.put(0, 2);
            bw.put(bits - 2, 3);
            let img: Vec<u32> = modes.iter().map(|&m| 0xff000000 | m << 8).collect();
            write_sub_image(&mut bw, &img);
            if opt.color_tx && opt.pred < 0 && (ui_sg || modes.iter().any(|&m| m != 0)) {
                let cte = if opt.ct_search > 0 { color_transform_search(&mut s, w, h, bits, &modes, opt.ct_search as i32 - 1, ui_sg) } else { color_transform(&mut s, w, h, bits, &modes) };
                if cte.iter().any(|&e| e & 0xffffff != 0) {
                    bw.put(1, 1);
                    bw.put(1, 2);
                    bw.put(bits - 2, 3);
                    write_sub_image(&mut bw, &cte);
                }
            }
            if opt.groups && opt.pred < 0 {
                let gid = block_groups(&s, w, h, bits, &modes, opt.photo_groups.max(1));
                let img: Vec<u32> = gid.iter().map(|&g| g << 8).collect();
                if img.iter().any(|&q| q != img[0]) {
                    groups = Some((bits, bw_, img));
                }
            }
        }
        let res = s;
        (res, w, opt.cache_bits)
    };
    lap("transform", &mut t);
    bw.put(0, 1); // end of transforms
    let mut starts = Vec::new();
    let mut cache_bits = cache_bits;
    let mut greedy: Option<Vec<Tok>> = None;
    let mut greedy_kept: Option<(Vec<Tok>, Vec<u32>)> = None;
    if opt.clusters > 1 {
        let mut st = Vec::new();
        // with an automatic cache size, parse without the cache and add it afterwards
        let mut tk = tokenize(&main, mw, if opt.cache_auto { 0 } else { cache_bits }, opt, &mut st);
        lap("lz77", &mut t);
        if opt.cache_auto {
            cache_bits = choose_cache(&main, mw, &tk, &st);
            if cache_bits > 0 {
                recache(&main, &mut tk, &st, cache_bits);
            }
            lap("cache", &mut t);
        }
        let hb = opt.histo_bits.clamp(2, 9);
        let (assign, ng) = cluster_blocks(&tk, &st, mw, h, hb, cache_bits, opt.clusters as usize, opt.cluster_rounds, opt.merge_hdr, opt.threads);
        groups = if ng > 1 {
            Some((hb, (mw + (1 << hb) - 1) >> hb, assign.iter().map(|&g| g << 8).collect()))
        } else {
            None
        };
        starts = st;
        lap("clusters", &mut t);
        if !opt.optimal {
            write_main(&mut bw, &tk, &starts, mw, cache_bits, &groups);
            return Ok(finish_riff(bw, lap, t));
        }
        if opt.keep_greedy {
            greedy_kept = Some((tk.clone(), starts.clone()));
        }
        greedy = Some(tk);
    }
    let toks = if opt.optimal {
        match &groups {
            Some((bits, bpr, img)) => {
                let ng = img.iter().map(|&q| (q >> 8) as usize + 1).max().unwrap_or(1);
                let grp = |i: usize| (img[((i / mw) >> bits) * bpr + ((i % mw) >> bits)] >> 8) as usize;
                tokenize_optimal(&main, mw, cache_bits, opt, &grp, ng, &mut starts, greedy.take())
            }
            None => tokenize_optimal(&main, mw, cache_bits, opt, &|_| 0, 1, &mut starts, greedy.take()),
        }
    } else {
        tokenize(&main, mw, cache_bits, opt, &mut starts)
    };
    lap("lz77", &mut t);
    let mut alt = None;
    if let Some((gt, gs)) = greedy_kept {
        let mut b2 = bw.clone();
        write_main(&mut b2, &gt, &gs, mw, cache_bits, &groups);
        alt = Some(b2);
    }
    write_main(&mut bw, &toks, &starts, mw, cache_bits, &groups);
    // the greedy parse (deeper match search) wins on some text: keep the smaller
    if let Some(b2) = alt {
        if b2.out.len() < bw.out.len() {
            bw = b2;
        }
    }
    Ok(finish_riff(bw, lap, t))
}

fn write_main(bw: &mut Bw, toks: &[Tok], starts: &[u32], mw: usize, cache_bits: u32, groups: &Option<(u32, usize, Vec<u32>)>) {
    match groups {
        Some((bits, bpr, img)) => {
            let gid: Vec<u16> = starts.iter().map(|&i| {
                let (x, y) = (i as usize % mw, i as usize / mw);
                (img[(y >> bits) * bpr + (x >> bits)] >> 8) as u16
            }).collect();
            write_image(bw, toks, &gid, cache_bits, true, Some((*bits, img)));
        }
        None => write_image(bw, toks, &[], cache_bits, true, None),
    }
}

type Clock = Option<std::time::Instant>;

fn finish_riff(bw: Bw, lap: impl Fn(&str, &mut Clock), mut t: Clock) -> Vec<u8> {
    lap("write", &mut t);
    let data = bw.finish();
    let pad = data.len() & 1;
    let mut out = Vec::with_capacity(data.len() + 21);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((4 + 8 + data.len() + pad) as u32).to_le_bytes());
    out.extend_from_slice(b"WEBPVP8L");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    if pad == 1 {
        out.push(0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_roundtrip() {
        for v in 1..100000u32 {
            let (c, eb, ev) = prefix(v);
            let back = if c < 4 { c + 1 } else { let e = (c - 2) >> 1; ((2 + (c & 1)) << e) + ev + 1 };
            assert_eq!(e_check(c, eb), true);
            assert_eq!(back, v, "{v}");
        }
        fn e_check(c: u32, eb: u32) -> bool {
            c < 4 && eb == 0 || eb == (c - 2) >> 1
        }
    }

    #[test]
    fn lengths_are_limited_and_complete() {
        let freq: Vec<u32> = (0..300).map(|i| if i % 3 == 0 { 0 } else { 1 + (1u32 << (i % 25)) }).collect();
        let l = code_lengths(&freq, 15);
        assert!(l.iter().all(|&x| x <= 15));
        let kraft: f64 = l.iter().filter(|&&x| x > 0).map(|&x| 0.5f64.powi(x as i32)).sum();
        assert!((kraft - 1.0).abs() < 1e-12);
    }

    fn decode(data: &[u8]) -> (Vec<u8>, bool) {
        let mut d = image_webp::WebPDecoder::new(std::io::Cursor::new(data)).expect("header");
        let mut buf = vec![0u8; d.output_buffer_size().unwrap()];
        d.read_image(&mut buf).expect("decode");
        (buf, d.has_alpha())
    }

    /// Encode at both levels, decode, compare as RGBA.
    fn check(px: &[u8], w: usize, h: usize, ch: usize) {
        for level in [0, 1, 2, 3, 4] {
            let enc = encode(px, w, h, ch, &Options::level(level)).unwrap();
            let (out, alpha) = decode(&enc);
            let oc = if alpha { 4 } else { 3 };
            for i in 0..w * h {
                let want = match ch {
                    1 => [px[i], px[i], px[i], 255],
                    2 => [px[2 * i], px[2 * i], px[2 * i], px[2 * i + 1]],
                    3 => [px[3 * i], px[3 * i + 1], px[3 * i + 2], 255],
                    _ => [px[4 * i], px[4 * i + 1], px[4 * i + 2], px[4 * i + 3]],
                };
                let got = &out[oc * i..oc * i + oc];
                assert_eq!(&got[..3], &want[..3], "{w}x{h}x{ch} level {level} pixel {i}");
                assert_eq!(if alpha { got[3] } else { 255 }, want[3], "{w}x{h}x{ch} alpha, pixel {i}");
            }
        }
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 16) as u32
        }
    }

    /// UI-like image: flat panels, repeated "glyphs", a gradient (photo) area, `colors` limits the palette.
    fn ui(w: usize, h: usize, ch: usize, colors: u32, seed: u64) -> Vec<u8> {
        let mut r = Rng(seed | 1);
        let glyph: Vec<u32> = (0..48).map(|_| r.next() % colors.max(1)).collect();
        let mut px = vec![0u8; w * h * ch];
        for y in 0..h {
            for x in 0..w {
                let v = if y < h / 3 {
                    (x / 7 % 2) as u32 * (colors - 1).min(1)
                } else if y < 2 * h / 3 {
                    glyph[(x % 8) + 8 * (y % 6)]
                } else if colors > 256 {
                    ((x * 3 + y * 5) as u32 + r.next() % 3) & 0xffffff
                } else {
                    r.next() % colors
                };
                let c = v.wrapping_mul(0x9E3779B1);
                for k in 0..ch {
                    px[(y * w + x) * ch + k] = (c >> (8 * k)) as u8;
                }
            }
        }
        px
    }

    #[test]
    fn roundtrip_sizes_channels_palettes() {
        for &(w, h) in &[(1, 1), (1, 9), (9, 1), (2, 3), (17, 5), (33, 40), (64, 64), (130, 70)] {
            for ch in 1..=4 {
                for colors in [1, 2, 3, 4, 5, 16, 17, 255, 256, 257, 100000] {
                    check(&ui(w, h, ch, colors, (w * 31 + h + colors as usize) as u64), w, h, ch);
                }
            }
        }
    }

    #[test]
    fn roundtrip_noise_and_alpha() {
        let mut r = Rng(7);
        for ch in 1..=4 {
            let px: Vec<u8> = (0..200 * 150 * ch).map(|_| r.next() as u8).collect();
            check(&px, 200, 150, ch);
        }
        // mostly opaque with a few transparent pixels
        let mut px = ui(120, 90, 4, 100000, 3);
        for i in (0..120 * 90).step_by(97) {
            px[4 * i + 3] = (i % 256) as u8;
        }
        check(&px, 120, 90, 4);
    }

    #[test]
    fn long_distances_are_capped() {
        // a 2048x1024 image whose bottom half repeats the top: matches would reach past 2^20 pixels
        let (w, h) = (2048, 1024);
        let mut r = Rng(11);
        let half: Vec<u8> = (0..w * h / 2 * 3).map(|_| (r.next() % 7 * 40) as u8).collect();
        let mut px = half.clone();
        px.extend_from_slice(&half);
        check(&px, w, h, 3);
    }

    #[test]
    fn rejects_bad_sizes() {
        assert!(encode(&[0; 3], 0, 1, 3, &Options::default()).is_err());
        assert!(encode(&vec![0; 16385 * 3], 16385, 1, 3, &Options::default()).is_err());
        assert!(encode(&[0; 5], 1, 1, 5, &Options::default()).is_err());
        assert!(encode(&[0; 2], 1, 1, 3, &Options::default()).is_err());
    }

}
