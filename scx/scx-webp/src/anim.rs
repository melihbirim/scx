//! Animated lossless WebP for screenshot sequences. Each frame stores only the rectangle that
//! changed since the frame before, coded with this crate's VP8L encoder, in the standard
//! container (RIFF: VP8X, ANIM, one ANMF per stored frame), so every WebP decoder plays it.
//!
//! A frame equal to the previous one is not stored: the previous frame is shown longer. A changed
//! rectangle is coded twice, as it is and with its unchanged pixels made transparent (blended over
//! the canvas), and the smaller is kept. There are no key frames: decoding starts at frame 0.
//! Container reference: <https://developers.google.com/speed/webp/docs/riff_container>.

use crate::{encode, Options};

/// Longest frame duration the container holds (24 bits, milliseconds).
const MAX_DUR: u32 = 0x00FF_FFFF;

struct Frame {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    dur: u32,
    /// alpha-blend over the canvas (else the rectangle replaces it)
    blend: bool,
    /// the frame's VP8L chunk: tag, size, data, padding
    chunk: Vec<u8>,
}

/// Streaming encoder: frames in, one animated WebP file out. Keeps the previous frame and the
/// coded frames.
pub struct AnimEncoder {
    w: usize,
    h: usize,
    ch: usize,
    opt: Options,
    prev: Vec<u8>,
    frames: Vec<Frame>,
    alpha: bool,
    count: usize,
}

/// The VP8L chunk of a file written by `encode` ("RIFF" size "WEBP" then the chunk).
fn vp8l_chunk(mut file: Vec<u8>) -> Vec<u8> {
    debug_assert!(&file[..4] == b"RIFF" && &file[8..16] == b"WEBPVP8L");
    file.split_off(12)
}

fn has_alpha(px: &[u8], ch: usize) -> bool {
    ch % 2 == 0 && px.chunks_exact(ch).any(|p| p[ch - 1] != 255)
}

fn u24(out: &mut Vec<u8>, v: usize) {
    out.extend_from_slice(&(v as u32).to_le_bytes()[..3]);
}

impl AnimEncoder {
    /// Frames of `w` x `h` pixels with `ch` channels (1 gray, 2 gray + alpha, 3 RGB, 4 RGBA).
    pub fn new(w: usize, h: usize, ch: usize, opt: &Options) -> Result<AnimEncoder, String> {
        if w == 0 || h == 0 || w > 16384 || h > 16384 {
            return Err("bad animation size (1..=16384)".into());
        }
        if !(1..=4).contains(&ch) {
            return Err("bad channel count (1..=4)".into());
        }
        Ok(AnimEncoder { w, h, ch, opt: opt.clone(), prev: Vec::new(), frames: Vec::new(), alpha: false, count: 0 })
    }

    /// Frames added so far.
    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Frames stored so far (repeats of the previous frame are not stored).
    pub fn stored(&self) -> usize {
        self.frames.len()
    }

    /// Add the next frame, shown for `duration_ms` milliseconds.
    pub fn add(&mut self, px: &[u8], duration_ms: u32) -> Result<(), String> {
        let (w, h, ch) = (self.w, self.h, self.ch);
        if px.len() != w * h * ch {
            return Err("frame size does not match".into());
        }
        if duration_ms > MAX_DUR {
            return Err("frame duration over 16777215 ms".into());
        }
        if self.frames.is_empty() {
            self.alpha |= has_alpha(px, ch);
            let chunk = vp8l_chunk(encode(px, w, h, ch, &self.opt)?);
            self.frames.push(Frame { x: 0, y: 0, w, h, dur: duration_ms, blend: false, chunk });
            self.prev = px.to_vec();
            self.count += 1;
            return Ok(());
        }
        // bounding box of the pixels that changed
        let row = w * ch;
        let differs = |y: usize| px[y * row..(y + 1) * row] != self.prev[y * row..(y + 1) * row];
        let Some(mut y0) = (0..h).find(|&y| differs(y)) else {
            // same picture: show the last stored frame longer
            let last = self.frames.last_mut().unwrap();
            if last.dur as u64 + duration_ms as u64 <= MAX_DUR as u64 {
                last.dur += duration_ms;
            } else {
                // the duration field is full: store the top-left pixel again as a 1x1 frame
                let chunk = vp8l_chunk(encode(&px[..ch], 1, 1, ch, &self.opt)?);
                self.frames.push(Frame { x: 0, y: 0, w: 1, h: 1, dur: duration_ms, blend: false, chunk });
            }
            self.count += 1;
            return Ok(());
        };
        let y1 = (0..h).rfind(|&y| differs(y)).unwrap();
        let (mut x0, mut x1) = (w, 0);
        for y in y0..=y1 {
            let (a, b) = (&px[y * row..(y + 1) * row], &self.prev[y * row..(y + 1) * row]);
            if let Some(i) = a.iter().zip(b).position(|(p, q)| p != q) {
                x0 = x0.min(i / ch);
                x1 = x1.max(a.iter().zip(b).rposition(|(p, q)| p != q).unwrap() / ch);
            }
        }
        // frame offsets are stored halved
        x0 &= !1;
        y0 &= !1;
        let (fw, fh) = (x1 + 1 - x0, y1 + 1 - y0);

        // candidate 1: the rectangle as it is, replacing the canvas
        let mut rect = Vec::with_capacity(fw * fh * ch);
        for y in y0..=y1 {
            rect.extend_from_slice(&px[(y * w + x0) * ch..(y * w + x1 + 1) * ch]);
        }
        let rect_alpha = has_alpha(&rect, ch);
        let mut best = vp8l_chunk(encode(&rect, fw, fh, ch, &self.opt)?);
        let mut blend = false;

        // candidate 2: unchanged pixels transparent, blended over the canvas. Blending keeps a
        // pixel exactly only when it is opaque, so every changed pixel must be.
        let mut rgba = vec![0u8; fw * fh * 4];
        let (mut kept, mut opaque) = (0usize, true);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let i = (y * w + x) * ch;
                let p = &px[i..i + ch];
                if p == &self.prev[i..i + ch] {
                    kept += 1;
                    continue;
                }
                let o = ((y - y0) * fw + (x - x0)) * 4;
                let (rgb, a) = match ch {
                    1 => ([p[0], p[0], p[0]], 255),
                    2 => ([p[0], p[0], p[0]], p[1]),
                    3 => ([p[0], p[1], p[2]], 255),
                    _ => ([p[0], p[1], p[2]], p[3]),
                };
                opaque &= a == 255;
                rgba[o..o + 3].copy_from_slice(&rgb);
                rgba[o + 3] = 255;
            }
        }
        if kept > 0 && opaque {
            let c = vp8l_chunk(encode(&rgba, fw, fh, 4, &self.opt)?);
            if c.len() < best.len() {
                best = c;
                blend = true;
            }
        }
        self.alpha |= blend || rect_alpha;
        self.frames.push(Frame { x: x0, y: y0, w: fw, h: fh, dur: duration_ms, blend, chunk: best });
        self.prev.copy_from_slice(px);
        self.count += 1;
        Ok(())
    }

    /// The animated WebP file (it loops forever when played).
    pub fn finish(self) -> Result<Vec<u8>, String> {
        if self.frames.is_empty() {
            return Err("no frames".into());
        }
        let body: usize = self.frames.iter().map(|f| 8 + 16 + f.chunk.len()).sum();
        let size = 4 + (8 + 10) + (8 + 6) + body;
        if size > u32::MAX as usize - 8 {
            return Err("animation over 4 GB".into());
        }
        let mut out = Vec::with_capacity(size + 8);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(size as u32).to_le_bytes());
        out.extend_from_slice(b"WEBPVP8X");
        out.extend_from_slice(&10u32.to_le_bytes());
        // flags: animation, and alpha when a frame carries it
        out.extend_from_slice(&[0x02 | if self.alpha { 0x10 } else { 0 }, 0, 0, 0]);
        u24(&mut out, self.w - 1);
        u24(&mut out, self.h - 1);
        out.extend_from_slice(b"ANIM");
        out.extend_from_slice(&6u32.to_le_bytes());
        out.extend_from_slice(&[0; 4]); // background colour (decoders may ignore it)
        out.extend_from_slice(&0u16.to_le_bytes()); // loop count: 0 = forever
        for f in &self.frames {
            out.extend_from_slice(b"ANMF");
            out.extend_from_slice(&((16 + f.chunk.len()) as u32).to_le_bytes());
            u24(&mut out, f.x / 2);
            u24(&mut out, f.y / 2);
            u24(&mut out, f.w - 1);
            u24(&mut out, f.h - 1);
            u24(&mut out, f.dur as usize);
            // bit 1: do not blend; bit 0: dispose to background (never)
            out.push(if f.blend { 0 } else { 2 });
            out.extend_from_slice(&f.chunk);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decode every frame as RGBA with its duration.
    fn decode(data: &[u8]) -> Vec<(Vec<u8>, u32)> {
        let mut d = image_webp::WebPDecoder::new(std::io::Cursor::new(data)).expect("header");
        assert!(d.is_animated());
        let oc = if d.has_alpha() { 4 } else { 3 };
        let mut buf = vec![0u8; d.output_buffer_size().unwrap()];
        (0..d.num_frames())
            .map(|_| {
                let dur = d.read_frame(&mut buf).expect("frame");
                let rgba = buf.chunks_exact(oc).flat_map(|p| [p[0], p[1], p[2], if oc == 4 { p[3] } else { 255 }]).collect();
                (rgba, dur)
            })
            .collect()
    }

    fn to_rgba(px: &[u8], ch: usize) -> Vec<u8> {
        px.chunks_exact(ch)
            .flat_map(|p| match ch {
                1 => [p[0], p[0], p[0], 255],
                2 => [p[0], p[0], p[0], p[1]],
                3 => [p[0], p[1], p[2], 255],
                _ => [p[0], p[1], p[2], p[3]],
            })
            .collect()
    }

    /// Encode, decode, and compare every input frame (a stored frame of n x 100 ms stands for n).
    fn check(frames: &[Vec<u8>], w: usize, h: usize, ch: usize, level: u32) -> usize {
        let mut e = AnimEncoder::new(w, h, ch, &Options::level(level)).unwrap();
        for f in frames {
            e.add(f, 100).unwrap();
        }
        assert_eq!(e.len(), frames.len());
        let stored = e.stored();
        let out = decode(&e.finish().unwrap());
        assert_eq!(out.len(), stored);
        let mut k = 0;
        for (rgba, dur) in &out {
            assert!(*dur >= 100 && dur % 100 == 0);
            for _ in 0..dur / 100 {
                assert!(*rgba == to_rgba(&frames[k], ch), "{w}x{h}x{ch} level {level} frame {k}");
                k += 1;
            }
        }
        assert_eq!(k, frames.len());
        stored
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 16) as usize
        }
    }

    /// A UI-like frame, then frames that repeat it, change small rectangles (odd offsets too),
    /// scroll it, or replace it.
    fn session(w: usize, h: usize, ch: usize, n: usize, seed: u64) -> Vec<Vec<u8>> {
        let mut r = Rng(seed | 1);
        let opaque = |px: &mut Vec<u8>| {
            if ch % 2 == 0 {
                px.chunks_exact_mut(ch).for_each(|p| p[ch - 1] = 255);
            }
        };
        let mut cur: Vec<u8> = (0..w * h * ch).map(|i| ((i / ch / 5 % 7) * 36) as u8).collect();
        opaque(&mut cur);
        let mut frames = vec![cur.clone()];
        for k in 1..n {
            match k % 5 {
                0 => {}
                1 | 2 => {
                    let (rw, rh) = (1 + r.next() % w.min(9), 1 + r.next() % h.min(7));
                    let (x, y) = (r.next() % (w - rw + 1), r.next() % (h - rh + 1));
                    for yy in y..y + rh {
                        for xx in x..x + rw {
                            for c in 0..ch {
                                cur[(yy * w + xx) * ch + c] = (r.next() % 4 * 60) as u8;
                            }
                        }
                    }
                    opaque(&mut cur);
                }
                3 => cur.rotate_left(w * ch * (1 + r.next() % h.min(3))),
                _ => {
                    cur = (0..w * h * ch).map(|_| r.next() as u8).collect();
                    opaque(&mut cur);
                }
            }
            frames.push(cur.clone());
        }
        frames
    }

    #[test]
    fn roundtrip_sessions() {
        for &(w, h) in &[(1, 1), (2, 3), (9, 1), (17, 5), (64, 48), (130, 70)] {
            for ch in 1..=4 {
                for level in [0, 1, 2] {
                    check(&session(w, h, ch, 16, (w * 31 + h * 7 + ch) as u64), w, h, ch, level);
                }
            }
        }
    }

    #[test]
    fn repeats_are_not_stored() {
        let f = session(40, 30, 3, 1, 5).remove(0);
        let mut g = f.clone();
        g[3 * (40 * 11 + 7)] ^= 0x55;
        let frames = vec![f.clone(), f.clone(), f.clone(), g.clone(), g, f];
        assert_eq!(check(&frames, 40, 30, 3, 1), 3);
    }

    #[test]
    fn changed_pixels_with_alpha_are_exact() {
        // semi-transparent and fully transparent changes cannot be blended: the rectangle replaces
        for ch in [2, 4] {
            let mut frames = session(33, 21, ch, 2, 9);
            for (k, a) in [0u8, 1, 128, 254].into_iter().enumerate() {
                let mut f = frames.last().unwrap().clone();
                f[(33 * (4 + k) + 10 + k) * ch + ch - 1] = a;
                f[(33 * (9 + k) + 3) * ch] ^= 0x10;
                frames.push(f);
            }
            for level in [0, 1] {
                check(&frames, 33, 21, ch, level);
            }
        }
    }

    #[test]
    fn long_repeats_overflow_into_a_new_frame() {
        let f = session(8, 6, 3, 1, 3).remove(0);
        let mut e = AnimEncoder::new(8, 6, 3, &Options::level(0)).unwrap();
        e.add(&f, MAX_DUR - 50).unwrap();
        e.add(&f, 40).unwrap();
        e.add(&f, 40).unwrap();
        assert_eq!((e.len(), e.stored()), (3, 2));
        let out = decode(&e.finish().unwrap());
        assert_eq!(out.iter().map(|o| o.1).collect::<Vec<_>>(), [MAX_DUR - 10, 40]);
        assert!(out.iter().all(|o| o.0 == to_rgba(&f, 3)));
    }

    #[test]
    fn rejects_bad_input() {
        let o = Options::default();
        assert!(AnimEncoder::new(0, 1, 3, &o).is_err());
        assert!(AnimEncoder::new(16385, 1, 3, &o).is_err());
        assert!(AnimEncoder::new(1, 1, 5, &o).is_err());
        let mut e = AnimEncoder::new(2, 2, 3, &o).unwrap();
        assert!(e.add(&[0; 11], 100).is_err());
        assert!(e.add(&[0; 12], MAX_DUR + 1).is_err());
        assert!(e.is_empty());
        assert!(e.finish().is_err());
    }
}
