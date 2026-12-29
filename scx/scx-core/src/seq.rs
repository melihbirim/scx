//! Screenshot sequences (format SCXQ): frames coded against the previous frame, with a keyframe
//! every `key_interval` frames so any frame decodes from at most `key_interval` frames.
//!
//! "SCXQ" | u32 frame count N | u32 key_interval | N x u32 frame length | N frames (SCX7 each)
//! A frame whose SCX7 header has the reference flag set needs the previous frame decoded first;
//! it may also reuse that frame's palette and tables.
//! Frames are all the same size and channel count.
//!
//! Group mode (format SCXG), for finished runs: up to `group` frames are stacked into one tall SCX7
//! image, so a frame can copy from every earlier frame of its group, and they share one palette and
//! one set of tables. Smaller, but a group is held in memory by the encoder, and a frame decodes
//! only after the frames of its group before it. The decoder reads SCH1 blocks one frame at a time
//! (`predictive::Seeker`); it decodes other blocks whole and holds them.
//!
//! "SCXG" | u32 frame count N | u32 group | u32 frame height | ceil(N / group) x u32 block length |
//! blocks (SCX7 images, each `group` frames high, the last one what is left)
//!
//! The same blocks can be written as an archive whose groups can be recovered one by one: format SCXA, see
//! `archive`.

use crate::{archive, bits::hash32, decode_frame_ctx, decode_next, encode_checked_rows, info, needs_reference, FrameCtx, Image, Options};

const SEQ_MAGIC: &[u8; 4] = b"SCXQ";
const GROUP_MAGIC: &[u8; 4] = b"SCXG";
/// Most pixels in a block of more than one frame (60 frames of 1080p are half of it).
pub(crate) const MAX_BLOCK_PIXELS: usize = 1 << 28;

/// Frames of `w` x `h` that fit in one block (an SCX7 image has at most 65535 rows).
fn max_group(w: usize, h: usize) -> usize {
    (65535 / h).min(MAX_BLOCK_PIXELS / (w * h)).max(1)
}

/// Live encoder: each frame in, its coded SCX7 frame out, nothing kept but the previous frame. Every
/// frame is decoded again and compared before it is returned (`encode_checked`).
/// For streaming (send each frame as it is coded); a key frame comes every `key_interval` frames
/// or when asked for (e.g. when a viewer joins). Decode each frame in order with
/// `decode_frame_ctx`.
pub struct StreamEncoder {
    w: usize,
    h: usize,
    ch: usize,
    key: usize,
    opt: Options,
    /// the previous frame; while a frame is coded against it, that frame below it
    prev: Vec<u8>,
    ctx: Option<(FrameCtx, FrameCtx)>, // the encoder's and the decoder's
    since_key: usize,
    out: Vec<u8>,
}

impl StreamEncoder {
    /// Frames are `w*h*channels` bytes, packed. `key_interval` = 1 codes every frame alone.
    pub fn new(w: usize, h: usize, channels: usize, key_interval: usize, opt: &Options) -> Result<StreamEncoder, String> {
        if w == 0 || h == 0 || w > 65535 || h > 65535 || !(1..=4).contains(&channels) {
            return Err("bad frame size or channel count".into());
        }
        Ok(StreamEncoder { w, h, ch: channels, key: key_interval.max(1), opt: opt.clone(), prev: Vec::new(), ctx: None, since_key: 0, out: Vec::new() })
    }

    /// Code one frame (a key frame when `force_key`, the first frame, or every key_interval);
    /// returns the coded frame, valid until the next call.
    pub fn encode(&mut self, px: &[u8], force_key: bool) -> Result<&[u8], String> {
        if px.len() != self.w * self.h * self.ch {
            return Err("frame size does not match the stream".into());
        }
        self.prev.truncate(px.len()); // without a frame that was refused
        let key = force_key || self.prev.is_empty() || self.since_key >= self.key;
        let (rows, top) = if key {
            (px, 0)
        } else {
            self.prev.extend_from_slice(px);
            (&self.prev[..], self.h)
        };
        let (out, c) = encode_checked_rows(rows, top, self.ctx.as_ref(), self.w, self.h, self.ch, &self.opt);
        self.ctx = Some(c);
        self.since_key = if key { 1 } else { self.since_key + 1 };
        self.prev.clear();
        self.prev.extend_from_slice(px);
        self.out = out;
        Ok(&self.out)
    }
}

/// Encoder for an SCXQ file: add frames as they are captured, then `finish` for the file. Holds
/// the previous frame's pixels (group mode: the group's) and the coded frames (small) until then.
pub struct SeqEncoder {
    s: StreamEncoder,
    coded: Vec<Vec<u8>>,
    /// length and hash of the blocks that `take_group` gave away; they come before those in `coded`
    taken: Vec<(usize, u32)>,
    n: usize,
    /// frames per block; 0 = each frame coded on its own (SCXQ)
    group: usize,
    pending: Vec<u8>,
}

impl SeqEncoder {
    /// Frames are `w*h*channels` bytes, packed. `key_interval` = 1 codes every frame alone.
    pub fn new(w: usize, h: usize, channels: usize, key_interval: usize, opt: &Options) -> Result<SeqEncoder, String> {
        Ok(SeqEncoder { s: StreamEncoder::new(w, h, channels, key_interval, opt)?, coded: Vec::new(), taken: Vec::new(), n: 0, group: 0, pending: Vec::new() })
    }

    /// Group mode: blocks of `group` frames (fewer when that many do not fit in one block).
    pub fn grouped(w: usize, h: usize, channels: usize, group: usize, opt: &Options) -> Result<SeqEncoder, String> {
        let mut e = SeqEncoder::new(w, h, channels, 1, opt)?;
        e.group = group.clamp(1, max_group(w, h));
        e.s.opt.frame_rows = h;
        Ok(e)
    }

    /// Encode equally sized packed RGB frames without staging a tall image.
    pub fn rgb_batch(
        w: usize,
        h: usize,
        group: usize,
        opt: &Options,
        frames: &[&[u8]],
    ) -> Result<Vec<u8>, String> {
        let mut e = Self::grouped(w, h, 3, group, opt)?;
        if frames.is_empty()
            || frames.len() > u32::MAX as usize
            || frames.iter().any(|f| f.len() != w * h * 3)
        {
            return Err("invalid RGB batch".into());
        }
        for chunk in frames.chunks(e.group) {
            if opt.depth > 0 && opt.photo && w >= 32 && h >= 32 && chunk.len() > 1 {
                if let Some(data) = crate::predictive::batch(chunk, w, h) {
                    e.coded.push(data);
                    e.n += chunk.len();
                    continue;
                }
            }
            for frame in chunk {
                e.add(frame)?;
            }
        }
        Ok(e.finish())
    }

    fn flush(&mut self) {
        let rows = self.pending.len() / (self.s.w * self.s.ch);
        self.coded.push(encode_checked_rows(&self.pending, 0, None, self.s.w, rows, self.s.ch, &self.s.opt).0);
        self.pending.clear();
    }

    /// Code one frame; returns its coded size in bytes (group mode: the block's size when this frame
    /// completes one, else 0).
    pub fn add(&mut self, px: &[u8]) -> Result<usize, String> {
        if self.n >= u32::MAX as usize {
            return Err("too many frames".into());
        }
        if self.group > 0 {
            if px.len() != self.s.w * self.s.h * self.s.ch {
                return Err("frame size does not match the stream".into());
            }
            self.pending.truncate(self.n % self.group * px.len()); // without a frame that was refused
            self.pending.reserve_exact(self.group * px.len() - self.pending.len()); // once: it never grows, see decode_body
            self.pending.extend_from_slice(px);
            let full = self.pending.len() == self.group * px.len();
            if full {
                self.flush();
            }
            self.n += 1;
            return Ok(if full { self.coded.last().map_or(0, |c| c.len()) } else { 0 });
        }
        let c = self.s.encode(px, false)?.to_vec();
        let n = c.len();
        self.coded.push(c);
        self.n += 1;
        Ok(n)
    }

    /// Frames added so far.
    pub fn len(&self) -> usize {
        self.n
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }

    /// Group mode: the next coded group, for a caller that stores it; after each `add` there is at most one. `finish`
    /// and `finish_archive` then return the file without the bytes of these groups. They belong, one after the
    /// other, behind the header of an SCXG file (16 bytes and 4 for each group); in an archive each belongs
    /// behind its own 48-byte header, and those of the groups taken come first.
    pub fn take_group(&mut self) -> Option<Vec<u8>> {
        if self.group == 0 || self.coded.is_empty() {
            return None;
        }
        let block = self.coded.remove(0);
        self.taken.push((block.len(), hash32(&block)));
        Some(block)
    }

    /// Code what is left of a group.
    fn flush_rest(&mut self) {
        self.pending.truncate(self.n % self.group.max(1) * self.s.w * self.s.h * self.s.ch);
        if !self.pending.is_empty() {
            self.flush();
        }
    }

    /// Group mode only: the same groups as in `finish`, as an archive (SCXA). When a part of the file is damaged,
    /// `archive::recover` saves the groups that are not.
    pub fn finish_archive(mut self) -> Result<Vec<u8>, String> {
        if self.group == 0 {
            return Err("an archive needs group mode".into());
        }
        self.flush_rest();
        archive::write(&self.taken, &self.coded, self.n, self.group, (self.s.w, self.s.h, self.s.ch))
    }

    /// The SCXQ file (group mode: SCXG).
    pub fn finish(mut self) -> Vec<u8> {
        self.flush_rest();
        let blocks = self.taken.len() + self.coded.len();
        let mut out = Vec::with_capacity(16 + 4 * blocks + self.coded.iter().map(|c| c.len()).sum::<usize>());
        out.extend_from_slice(if self.group > 0 { GROUP_MAGIC } else { SEQ_MAGIC });
        out.extend_from_slice(&(self.n as u32).to_le_bytes());
        out.extend_from_slice(&(if self.group > 0 { self.group } else { self.s.key } as u32).to_le_bytes());
        if self.group > 0 {
            out.extend_from_slice(&(self.s.h as u32).to_le_bytes());
        }
        for n in self.taken.iter().map(|t| t.0).chain(self.coded.iter().map(|c| c.len())) {
            out.extend_from_slice(&(n as u32).to_le_bytes());
        }
        for c in self.coded {
            out.extend_from_slice(&c); // and c is freed
        }
        out
    }
}

/// For measurements: false makes this thread's SCH1 encoder keep every copy within one frame's distance.
#[cfg(feature = "seek-experiments")]
pub fn experiment_far_copies(on: bool) {
    crate::predictive::FAR.set(on);
}

/// Encode `frames` (each `w*h*channels` bytes). `key_interval` = 1 codes every frame alone.
pub fn encode_sequence(frames: &[&[u8]], w: usize, h: usize, channels: usize, key_interval: usize, opt: &Options) -> Vec<u8> {
    let mut e = SeqEncoder::new(w, h, channels, key_interval, opt).expect("bad sequence parameters");
    for f in frames {
        e.add(f).expect("frame size does not match");
    }
    e.finish()
}

/// A file's index.
struct Index {
    /// byte range of every coded frame (SCXQ) or block
    ranges: Vec<(usize, usize)>,
    frames: usize,
    /// frame height; 0 = SCXQ
    h: usize,
    /// first frame and number of frames of every block; empty for SCXQ
    spans: Vec<(usize, usize)>,
    /// SCXA: the size of every frame
    dims: Option<(usize, usize, usize)>,
}

impl Index {
    fn grouped(&self) -> bool {
        self.h > 0
    }

    /// The block that has frame `k`, or, when it is in none, the number of blocks before it.
    fn block(&self, k: usize) -> Result<usize, usize> {
        let g = self.spans.partition_point(|s| s.0 <= k);
        if g > 0 && k - self.spans[g - 1].0 < self.spans[g - 1].1 { Ok(g - 1) } else { Err(g) }
    }
}

fn read_index(data: &[u8]) -> Result<Index, String> {
    if data.starts_with(archive::MAGIC) {
        let c = archive::open(data)?;
        let (ranges, spans) = c.blocks.into_iter().unzip();
        return Ok(Index { ranges, frames: c.total, h: c.dims.1, spans, dims: Some(c.dims) });
    }
    let grouped = data.len() >= 16 && &data[..4] == GROUP_MAGIC;
    if !grouped && (data.len() < 12 || &data[..4] != SEQ_MAGIC) {
        return Err("not an SCXQ sequence".into());
    }
    let u = |p: usize| u32::from_le_bytes(data[p..p + 4].try_into().unwrap()) as usize;
    let frames = u(4);
    let (group, h, start) = if grouped { (u(8), u(12), 16) } else { (0, 0, 12) };
    if grouped && (group == 0 || h == 0) {
        return Err("bad sequence header".into());
    }
    let n = if grouped { frames.div_ceil(group) } else { frames };
    let idx_end = n.checked_mul(4).and_then(|x| x.checked_add(start)).ok_or("bad frame count")?;
    if idx_end > data.len() {
        return Err("truncated sequence index".into());
    }
    let mut pos = idx_end;
    let mut ranges = Vec::with_capacity(n);
    for k in 0..n {
        let end = pos.checked_add(u(start + 4 * k)).filter(|&e| e <= data.len()).ok_or("truncated sequence")?;
        ranges.push((pos, end));
        pos = end;
    }
    if pos != data.len() {
        return Err("trailing bytes after sequence".into());
    }
    let spans = if grouped { (0..n).map(|k| (k * group, group.min(frames - k * group))).collect() } else { Vec::new() };
    Ok(Index { ranges, frames, h, spans, dims: None })
}

/// The coded frames of a sequence, in order (check each with `crate::info` before decoding
/// untrusted input). Not for group mode, whose frames are not coded one by one: use `SeqDecoder`.
pub fn frames(data: &[u8]) -> Result<Vec<&[u8]>, String> {
    let ix = read_index(data)?;
    if ix.grouped() {
        return Err("a grouped sequence has no single coded frames".into());
    }
    Ok(ix.ranges.into_iter().map(|(a, b)| &data[a..b]).collect())
}

/// Number of frames in a sequence.
pub fn sequence_len(data: &[u8]) -> Result<usize, String> {
    Ok(read_index(data)?.frames)
}

/// Frame-by-frame decoder over a sequence held in memory. `next` steps forward; `frame(k)` jumps
/// (decoding from the nearest earlier key frame, or onward from the current frame when that is
/// closer). Holds one decoded frame; in group mode also the group it is in, or, for an SCH1 block,
/// one frame and what each frame read so far changed in the frame before it.
pub struct SeqDecoder<'a> {
    data: &'a [u8],
    ix: Index,
    threads: usize,
    /// (width, height, channels) of every frame
    pub dims: (usize, usize, usize),
    pos: usize, // frames decoded so far in the current chain = index of the next frame
    cur: Option<Image>,
    ctx: Option<FrameCtx>,
    block: Option<(usize, Vec<u8>)>, // group mode: the decoded group and its number
    /// group mode, SCH1 blocks: the reader of single frames of a group and its number, in place of `block`
    seeker: Option<(usize, crate::predictive::Seeker<'a>)>,
    /// How a frame of an SCH1 block is read: 0 the whole group, 1 the group up to the frame, 2 in place
    /// without logs, 3 in place.
    mode: u8,
}

impl<'a> SeqDecoder<'a> {
    /// Reads the index and the first frame's header; checks that every frame header has the same
    /// size and channels (check `dims` before decoding untrusted input).
    pub fn new(data: &'a [u8], threads: usize) -> Result<SeqDecoder<'a>, String> {
        let ix = read_index(data)?;
        let mut dims = ix.dims.unwrap_or((0, 0, 0));
        for (k, &(a, b)) in ix.ranges.iter().enumerate() {
            let mut d = info(&data[a..b])?;
            if ix.grouped() {
                let m = ix.spans[k].1;
                if ix.h.checked_mul(m) != Some(d.1) || needs_reference(&data[a..b]) {
                    return Err("block does not match the sequence header".into());
                }
                if m > 1 && d.0 * d.1 > MAX_BLOCK_PIXELS {
                    return Err("block too large".into());
                }
                d.1 = ix.h;
            }
            if k == 0 && ix.dims.is_none() {
                dims = d;
            } else if d != dims {
                return Err("frame size changed inside a sequence".into());
            }
        }
        Ok(SeqDecoder { data, ix, threads: threads.max(1), dims, pos: 0, cur: None, ctx: None, block: None, seeker: None, mode: 3 })
    }

    pub fn len(&self) -> usize {
        self.ix.frames
    }

    pub fn is_empty(&self) -> bool {
        self.ix.frames == 0
    }

    /// Index of the next frame `next` returns.
    pub fn position(&self) -> usize {
        self.pos
    }

    /// For measurements: how frames of SCH1 blocks are read (see `mode`).
    #[cfg(feature = "seek-experiments")]
    pub fn set_seek_mode(&mut self, mode: u8) {
        self.reset();
        self.mode = mode;
    }

    /// For measurements: bytes of decoded pixels held now.
    #[cfg(feature = "seek-experiments")]
    pub fn held(&self) -> usize {
        self.block.as_ref().map_or(0, |b| b.1.len()) + self.seeker.as_ref().map_or(0, |s| s.1.held()) + self.cur.as_ref().map_or(0, |c| c.data.len())
    }

    /// Decode group `g` whole and keep it.
    fn load_group(&mut self, g: usize) -> Result<(), String> {
        if self.block.as_ref().map(|b| b.0) != Some(g) {
            self.block = None; // before decoding the next one: never two groups in memory
            self.seeker = None;
            let (a, b) = self.ix.ranges[g];
            match decode_frame_ctx(&self.data[a..b], None, None, self.threads) {
                Ok((img, _)) => self.block = Some((g, img.data)),
                Err(e) => {
                    self.reset();
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    /// Frame `k` of group `g` from its SCH1 block without decoding the group whole. False: decode it whole.
    fn seek(&mut self, g: usize, k: usize) -> Result<bool, String> {
        use crate::predictive::{Seeker, Stop};
        let (a, b) = self.ix.ranges[g];
        let data = &self.data[a..b];
        if self.mode == 0 || !data.starts_with(crate::predictive::MAGIC) || self.block.as_ref().map(|b| b.0) == Some(g) {
            return Ok(false);
        }
        #[cfg(feature = "seek-experiments")]
        if self.mode == 1 {
            self.reset();
            self.block = Some((usize::MAX, crate::predictive::decode_first(data, k + 1)?.data));
            return Ok(true);
        }
        for fresh in [false, true] {
            if fresh || self.seeker.as_ref().map(|s| s.0) != Some(g) {
                self.block = None;
                self.seeker = None;
                let s = Seeker::new(data, true, self.mode == 3)?;
                // A block may give its frames another height than the file does: then only the whole block will do.
                if s.pixels().len() != self.dims.0 * self.dims.1 * 3 {
                    return Ok(false);
                }
                self.seeker = Some((g, s));
            }
            match self.seeker.as_mut().unwrap().1.frame(k) {
                Ok(_) => return Ok(true),
                Err(Stop::Bad(e)) => {
                    self.reset();
                    return Err(e);
                }
                // without logs: a frame before the last one read, once more from the start
                Err(Stop::Far) if self.mode == 2 && !fresh => {}
                Err(Stop::Far) => break,
            }
        }
        self.seeker = None;
        Ok(false)
    }

    // Keep the group alive for the lifetime of the returned slice.
    fn group_bytes(&mut self, index: usize) -> Result<&[u8], String> {
        let g = self.ix.block(index).map_err(|_| format!("frame {index} is missing: this archive was recovered without it"))?;
        let k = index - self.ix.spans[g].0;
        let (w, h, ch) = self.dims;
        let size = w * h * ch;
        if self.seek(g, k)? {
            return Ok(match &self.seeker {
                Some(s) => s.1.pixels(),
                None => &self.block.as_ref().unwrap().1[k * size..],
            });
        }
        self.load_group(g)?;
        Ok(&self.block.as_ref().unwrap().1[k * size..(k + 1) * size])
    }

    /// Transfer an aligned group to the caller. Subsequent indexed reads
    /// decode afresh, so caller mutations never enter the reader cache.
    pub fn take_group(&mut self, k: usize) -> Result<Vec<u8>, String> {
        let g = self.ix.block(k).ok().filter(|&g| self.ix.spans[g].0 == k).ok_or("expected a group boundary")?;
        self.load_group(g)?;
        self.pos = k + self.ix.spans[g].1;
        Ok(self.block.take().unwrap().1)
    }

    /// The frames that are read together with frame `k`: the first, how many, and true. In a recovered archive,
    /// for a frame that is missing: the gap it is in, and false. None after the last frame.
    pub fn span(&self, k: usize) -> Option<(usize, usize, bool)> {
        if k >= self.ix.frames {
            return None;
        }
        if !self.ix.grouped() {
            return Some((k, 1, true));
        }
        Some(match self.ix.block(k) {
            Ok(g) => (self.ix.spans[g].0, self.ix.spans[g].1, true),
            Err(g) => {
                let from = if g > 0 { self.ix.spans[g - 1].0 + self.ix.spans[g - 1].1 } else { 0 };
                (from, self.ix.spans.get(g).map_or(self.ix.frames, |s| s.0) - from, false)
            }
        })
    }

    /// Borrow a packed frame without copying it out of a decoded group.
    /// Passing None advances to the next frame. The borrow ends before
    /// the next mutable access to the decoder.
    pub fn frame_bytes(&mut self, index: Option<usize>) -> Result<Option<&[u8]>, String> {
        let k = index.unwrap_or(self.pos);
        if k >= self.ix.frames {
            return if index.is_some() { Err("frame index out of range".into()) } else { Ok(None) };
        }
        if !self.ix.grouped() {
            return match index {
                Some(_) => Ok(Some(&self.frame(k)?.data)),
                None => Ok(self.next()?.map(|img| img.data.as_slice())),
            };
        }
        self.pos = k + 1;
        self.group_bytes(k).map(Some)
    }

    fn step(&mut self) -> Result<(), String> {
        if self.ix.grouped() {
            let (w, h, ch) = self.dims;
            let mut data = self.cur.take().map_or(Vec::new(), |c| c.data);
            let px = self.group_bytes(self.pos)?;
            data.clear();
            data.extend_from_slice(px);
            self.cur = Some(Image { width: w, height: h, channels: ch, data });
            self.pos += 1;
            return Ok(());
        }
        let (a, b) = self.ix.ranges[self.pos];
        let f = &self.data[a..b];
        let prev = self.cur.take().map_or(Vec::new(), |p| p.data);
        let (img, c) = decode_next(f, prev, self.ctx.as_ref(), self.threads)?;
        self.cur = Some(img);
        self.ctx = Some(c);
        self.pos += 1;
        Ok(())
    }

    /// The next frame, or None after the last.
    pub fn next(&mut self) -> Result<Option<&Image>, String> {
        if self.pos >= self.ix.frames {
            return Ok(None);
        }
        if let Err(e) = self.step() {
            self.reset();
            return Err(e);
        }
        Ok(self.cur.as_ref())
    }

    /// Frame `k`; afterwards `next` returns frame k + 1.
    pub fn frame(&mut self, k: usize) -> Result<&Image, String> {
        if k >= self.ix.frames {
            return Err("frame index out of range".into());
        }
        let mut s = k;
        while !self.ix.grouped() && needs_reference(&self.data[self.ix.ranges[s].0..self.ix.ranges[s].1]) {
            if s == 0 {
                return Err("first frame needs a reference".into());
            }
            s -= 1;
        }
        // continue from the current frame when it lies in the same chain at or before k
        if self.ix.grouped() {
            self.pos = k; // step keeps the group when k is in it
        } else if !(self.cur.is_some() && self.pos > s && self.pos <= k + 1) {
            self.reset();
            self.pos = s;
        }
        while self.pos <= k {
            if let Err(e) = self.step() {
                self.reset();
                return Err(e);
            }
        }
        Ok(self.cur.as_ref().unwrap())
    }

    fn reset(&mut self) {
        self.cur = None;
        self.ctx = None;
        self.block = None;
        self.seeker = None;
        self.pos = 0;
    }
}

/// Decode every frame, calling `sink` with each in order (only two frames are held at a time; in
/// group mode one group and one frame).
pub fn decode_sequence(data: &[u8], threads: usize, mut sink: impl FnMut(usize, &Image)) -> Result<(), String> {
    let mut d = SeqDecoder::new(data, threads)?;
    let mut k = 0;
    while let Some(img) = d.next()? {
        sink(k, img);
        k += 1;
    }
    Ok(())
}

/// Decode frame `k` alone: decodes from the nearest earlier frame that needs no reference (group
/// mode: the group it is in).
pub fn decode_sequence_frame(data: &[u8], k: usize, threads: usize) -> Result<Image, String> {
    let mut d = SeqDecoder::new(data, threads)?;
    Ok(d.frame(k)?.clone())
}

#[cfg(test)]
mod borrowed_tests {
    use super::*;

    /// Groups of full-colour frames are SCH1 blocks, read one frame at a time: any order gives the frames,
    /// and so does a whole group taken in between.
    #[test]
    fn single_frames_of_groups_in_any_order() {
        let size = 64 * 64 * 3;
        let noise = |seed: usize| -> Vec<u8> { (0..size).map(|i| ((i * 2654435761 + seed * 40503) >> 7) as u8).collect() };
        // 0 1 0 2 0 1 2: every group of three copies from two frames up
        let frames: Vec<Vec<u8>> = [0, 1, 0, 2, 0, 1, 2, 2].iter().map(|&k| noise(k)).collect();
        let refs: Vec<&[u8]> = frames.iter().map(|f| &f[..]).collect();
        let bytes = SeqEncoder::rgb_batch(64, 64, 3, &Options::default(), &refs).unwrap();
        assert!(bytes[16 + 4 * 3..].starts_with(b"SCH1"));
        let mut dec = SeqDecoder::new(&bytes, 1).unwrap();
        for k in [2, 0, 1, 7, 5, 3, 4, 6, 2, 2, 1, 0, 6, 7] {
            assert!(dec.frame_bytes(Some(k)).unwrap().unwrap() == frames[k], "frame {k}");
        }
        assert!(dec.take_group(3).unwrap() == frames[3..6].concat());
        assert!(dec.frame_bytes(None).unwrap().unwrap() == frames[6]);
        assert!(dec.frame(4).unwrap().data == frames[4]);
        assert!(dec.next().unwrap().unwrap().data == frames[5]);
        let mut k = 0;
        decode_sequence(&bytes, 1, |i, img| {
            assert!(img.data == frames[i]);
            k += 1;
        })
        .unwrap();
        assert_eq!(k, 8);
    }

    #[test]
    fn alternating_views_and_owned_frames_across_groups() {
        for group in [0, 1, 3] {
            let opt = Options::default();
            let mut enc = if group == 0 {
                SeqEncoder::new(65, 33, 3, 3, &opt).unwrap()
            } else {
                SeqEncoder::grouped(65, 33, 3, group, &opt).unwrap()
            };
            let mut frames = Vec::new();
            for k in 0..7 {
                let mut frame = vec![17; 65 * 33 * 3];
                frame[101 * k] = k as u8;
                enc.add(&frame).unwrap();
                frames.push(frame);
            }
            let bytes = enc.finish();
            let mut dec = SeqDecoder::new(&bytes, 1).unwrap();
            assert_eq!(dec.frame_bytes(None).unwrap().unwrap(), frames[0]);
            assert_eq!(dec.frame(2).unwrap().data, frames[2]);
            assert_eq!(dec.frame_bytes(None).unwrap().unwrap(), frames[3]);
            assert_eq!(dec.frame_bytes(Some(1)).unwrap().unwrap(), frames[1]);
            assert_eq!(dec.next().unwrap().unwrap().data, frames[2]);
            assert!(dec.frame_bytes(Some(7)).is_err());
            assert_eq!(dec.position(), 3);
            assert_eq!(dec.frame_bytes(Some(6)).unwrap().unwrap(), frames[6]);
            assert!(dec.frame_bytes(None).unwrap().is_none());
        }
    }
}
