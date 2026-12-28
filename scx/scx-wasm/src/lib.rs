//! SCX decoder plus SCX and lossless-WebP encoders for browsers: plain WebAssembly exports, no
//! bindgen; JS glue in `examples/stream/static/scx.js`.
//!
//! A decoder decodes frames in order: single images, frames of a live stream (each coded against
//! the previous one), the frames of an SCXQ file or the blocks of an SCXG file. It keeps the previous frame, palette and
//! tables, and gives every frame as RGBA for a canvas. Single-threaded.
//!
//! Memory: JS gets a buffer with `scx_alloc`, copies the frame bytes in, calls
//! `scx_dec_frame`, then reads `scx_dec_rgba` (width*height*4 bytes, valid until the next call).

use scx_core::{decode_frame_ctx, needs_reference, FrameCtx};

pub struct Decoder {
    prev: Option<Vec<u8>>, // previous frame, as decoded (its channels)
    block: Vec<u8>, // group mode: the decoded group, `scx_dec_block`
    ctx: Option<FrameCtx>,
    dims: (usize, usize, usize),
    rgba: Vec<u8>,
    err: Vec<u8>,
    max_pixels: usize,
}

pub const OK: i32 = 0;
pub const ERR: i32 = 1; // corrupt frame or frame too large; see scx_dec_error
pub const NEED_KEY: i32 = 2; // a frame that needs the previous one, with none decoded: wait for a key frame

/// Buffer for JS to fill. Free with `scx_dealloc(p, n)`.
#[no_mangle]
pub extern "C" fn scx_alloc(n: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(n.max(1));
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

/// # Safety
/// `p`, `n` from `scx_alloc`.
#[no_mangle]
pub unsafe extern "C" fn scx_dealloc(p: *mut u8, n: usize) {
    if !p.is_null() {
        drop(Vec::from_raw_parts(p, 0, n.max(1)));
    }
}

/// New decoder; frames larger than `max_pixels` (0 = 2^26) are refused.
#[no_mangle]
pub extern "C" fn scx_dec_new(max_pixels: u32) -> *mut Decoder {
    let max_pixels = if max_pixels == 0 { 1 << 26 } else { max_pixels as usize };
    Box::into_raw(Box::new(Decoder { prev: None, block: Vec::new(), ctx: None, dims: (0, 0, 0), rgba: Vec::new(), err: Vec::new(), max_pixels }))
}

/// # Safety
/// `d` from `scx_dec_new`, not used afterwards.
#[no_mangle]
pub unsafe extern "C" fn scx_dec_free(d: *mut Decoder) {
    if !d.is_null() {
        drop(Box::from_raw(d));
    }
}

/// Forget the previous frame (the next frame must be a key frame).
///
/// # Safety
/// `d` from `scx_dec_new`.
#[no_mangle]
pub unsafe extern "C" fn scx_dec_reset(d: *mut Decoder) {
    let d = &mut *d;
    d.prev = None;
    d.ctx = None;
    d.block = Vec::new();
}

impl Decoder {
    fn frame(&mut self, data: &[u8]) -> Result<i32, String> {
        self.block = Vec::new();
        // taken, not borrowed: a frame refused for any reason breaks the chain, and nothing after
        // it decodes until the next key frame
        let (prev, ctx) = (self.prev.take(), self.ctx.take());
        let (w, h, c) = scx_core::info(data)?;
        if w * h > self.max_pixels {
            return Err(format!("frame {w}x{h} is over the decoder's limit"));
        }
        let reference = if needs_reference(data) {
            match &prev {
                Some(p) if self.dims == (w, h, c) => Some(&p[..]),
                _ => return Ok(NEED_KEY),
            }
        } else {
            None
        };
        let (img, ctx) = decode_frame_ctx(data, reference, ctx.as_ref(), 1)?;
        self.dims = (w, h, c);
        to_rgba(&img.data, c, &mut self.rgba);
        self.prev = Some(img.data);
        self.ctx = Some(ctx);
        Ok(OK)
    }

    /// A block of a grouped sequence: a stack of frames `fh` rows high.
    fn decode_block(&mut self, data: &[u8], fh: usize) -> Result<(), String> {
        self.block = Vec::new(); // before decoding the next one: never two groups in memory
        self.prev = None;
        self.ctx = None;
        let (w, h, c) = scx_core::info(data)?;
        if fh == 0 || h % fh != 0 {
            return Err("block does not match the sequence header".into());
        }
        if w * fh > self.max_pixels || (h > fh && w * h > 1 << 28) {
            return Err(format!("block {w}x{h} is over the decoder's limit"));
        }
        self.block = decode_frame_ctx(data, None, None, 1)?.0.data;
        self.dims = (w, fh, c);
        Ok(())
    }
}

fn to_rgba(src: &[u8], c: usize, rgba: &mut Vec<u8>) {
    rgba.resize(src.len() / c * 4, 0);
    match c {
        1 => for (o, &g) in rgba.chunks_exact_mut(4).zip(src) {
            o.copy_from_slice(&[g, g, g, 255]);
        },
        2 => for (o, p) in rgba.chunks_exact_mut(4).zip(src.chunks_exact(2)) {
            o.copy_from_slice(&[p[0], p[0], p[0], p[1]]);
        },
        3 => for (o, p) in rgba.chunks_exact_mut(4).zip(src.chunks_exact(3)) {
            o.copy_from_slice(&[p[0], p[1], p[2], 255]);
        },
        _ => rgba.copy_from_slice(src),
    }
}

/// Decode a block of a grouped sequence (SCXG): `len` bytes at `p`, a stack of frames `fh` rows
/// high. Then `scx_dec_block_frame` gives each frame. Returns OK or ERR.
///
/// # Safety
/// `d` from `scx_dec_new`; `p` points to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn scx_dec_block(d: *mut Decoder, p: *const u8, len: usize, fh: u32) -> i32 {
    let d = &mut *d;
    match d.decode_block(std::slice::from_raw_parts(p, len), fh as usize) {
        Ok(()) => OK,
        Err(e) => {
            d.err = e.into_bytes();
            ERR
        }
    }
}

/// Frame `k` of the decoded block, read with `scx_dec_rgba` and the others. Returns OK or ERR.
///
/// # Safety
/// `d` from `scx_dec_new`.
#[no_mangle]
pub unsafe extern "C" fn scx_dec_block_frame(d: *mut Decoder, k: u32) -> i32 {
    let d = &mut *d;
    let n = d.dims.0 * d.dims.1 * d.dims.2;
    match (k as usize).checked_mul(n).and_then(|a| d.block.get(a..a.checked_add(n)?)).filter(|s| !s.is_empty()) {
        Some(px) => {
            to_rgba(px, d.dims.2, &mut d.rgba);
            OK
        }
        None => {
            d.err = b"frame is not in the decoded block".to_vec();
            ERR
        }
    }
}

/// Decode the next frame from `len` bytes at `p`. Returns OK, ERR or NEED_KEY.
///
/// # Safety
/// `d` from `scx_dec_new`; `p` points to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn scx_dec_frame(d: *mut Decoder, p: *const u8, len: usize) -> i32 {
    let d = &mut *d;
    let data = std::slice::from_raw_parts(p, len);
    match d.frame(data) {
        Ok(rc) => rc,
        Err(e) => {
            d.err = e.into_bytes();
            ERR
        }
    }
}

/// # Safety
/// `d` from `scx_dec_new`.
#[no_mangle]
pub unsafe extern "C" fn scx_dec_width(d: *const Decoder) -> u32 {
    (*d).dims.0 as u32
}

/// # Safety
/// `d` from `scx_dec_new`.
#[no_mangle]
pub unsafe extern "C" fn scx_dec_height(d: *const Decoder) -> u32 {
    (*d).dims.1 as u32
}

/// Channels stored in the last frame (1-4); the RGBA output always has 4.
///
/// # Safety
/// `d` from `scx_dec_new`.
#[no_mangle]
pub unsafe extern "C" fn scx_dec_channels(d: *const Decoder) -> u32 {
    (*d).dims.2 as u32
}

/// The last decoded frame as RGBA, width*height*4 bytes; valid until the next call.
///
/// # Safety
/// `d` from `scx_dec_new`.
#[no_mangle]
pub unsafe extern "C" fn scx_dec_rgba(d: *const Decoder) -> *const u8 {
    (*d).rgba.as_ptr()
}

/// The last error message (UTF-8), `scx_dec_error_len` bytes.
///
/// # Safety
/// `d` from `scx_dec_new`.
#[no_mangle]
pub unsafe extern "C" fn scx_dec_error(d: *const Decoder) -> *const u8 {
    (*d).err.as_ptr()
}

/// # Safety
/// `d` from `scx_dec_new`.
#[no_mangle]
pub unsafe extern "C" fn scx_dec_error_len(d: *const Decoder) -> usize {
    (*d).err.len()
}

/// 1 if the frame at `p` is coded against the previous frame.
///
/// # Safety
/// `p` points to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn scx_needs_reference(p: *const u8, len: usize) -> u32 {
    needs_reference(std::slice::from_raw_parts(p, len)) as u32
}

// ---- Encoders -------------------------------------------------------------------------------
//
// `scx_webp_encode` writes standard lossless WebP that every browser decodes; `scx_encode`
// writes SCX. Both take packed pixels (1-4 channels; canvas getImageData gives 4), run on one
// thread, and keep the result in one output buffer: read it with `scx_enc_out`/`scx_enc_out_len`
// (valid until the next encode) or, on failure, the message with `scx_enc_error`.

thread_local! {
    static ENC_OUT: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    static ENC_ERR: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn enc_result(r: Result<Vec<u8>, String>) -> i32 {
    match r {
        Ok(v) => {
            ENC_OUT.with(|o| *o.borrow_mut() = v);
            OK
        }
        Err(e) => {
            ENC_OUT.with(|o| o.borrow_mut().clear());
            ENC_ERR.with(|x| *x.borrow_mut() = e.into_bytes());
            ERR
        }
    }
}

fn enc_check(len: usize, w: u32, h: u32, ch: u32) -> Result<(usize, usize, usize), String> {
    let (w, h, ch) = (w as usize, h as usize, ch as usize);
    if w == 0 || h == 0 || !(1..=4).contains(&ch) {
        return Err("bad size or channel count".into());
    }
    if w.checked_mul(h).and_then(|n| n.checked_mul(ch)) != Some(len) {
        return Err("pixel buffer size does not match width*height*channels".into());
    }
    Ok((w, h, ch))
}

/// Encode `len` bytes of packed pixels at `p` (`channels` per pixel) as lossless WebP at
/// `level` 0-4 (0 fastest, 1 default, 4 smallest). Returns OK or ERR.
///
/// # Safety
/// `p` points to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn scx_webp_encode(p: *const u8, len: usize, width: u32, height: u32, channels: u32, level: u32) -> i32 {
    let px = std::slice::from_raw_parts(p, len);
    enc_result(enc_check(len, width, height, channels).and_then(|(w, h, ch)| {
        if level > 4 {
            return Err("WebP level is 0..4".into());
        }
        let opt = scx_webp::Options { threads: 1, ..scx_webp::Options::level(level) };
        scx_webp::encode(px, w, h, ch, &opt)
    }))
}

/// Encode packed pixels as an SCX image at `level` (as `scx encode -l`). Returns OK or ERR.
///
/// # Safety
/// `p` points to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn scx_encode(p: *const u8, len: usize, width: u32, height: u32, channels: u32, level: u32) -> i32 {
    let px = std::slice::from_raw_parts(p, len);
    enc_result(enc_check(len, width, height, channels).map(|(w, h, ch)| {
        let opt = scx_core::Options { threads: 1, ..scx_core::Options::level(level) };
        scx_core::encode_checked(px, None, None, w, h, ch, &opt).0
    }))
}

/// The last encoder output, `scx_enc_out_len` bytes; valid until the next encode.
#[no_mangle]
pub extern "C" fn scx_enc_out() -> *const u8 {
    ENC_OUT.with(|o| o.borrow().as_ptr())
}

#[no_mangle]
pub extern "C" fn scx_enc_out_len() -> usize {
    ENC_OUT.with(|o| o.borrow().len())
}

/// The last encoder error message (UTF-8), `scx_enc_error_len` bytes.
#[no_mangle]
pub extern "C" fn scx_enc_error() -> *const u8 {
    ENC_ERR.with(|x| x.borrow().as_ptr())
}

#[no_mangle]
pub extern "C" fn scx_enc_error_len() -> usize {
    ENC_ERR.with(|x| x.borrow().len())
}

// ---- Stream packets (SCXP) --------------------------------------------------------------------
//
// The protocol of `scx_core::packet` (STREAM_PROTOCOL.md): the same decoder state machine as
// native, plus the RGBA copy a canvas needs. JS never sees the reference frame.

use scx_core::packet::{PacketDecoder, PacketEncoder, Status};

pub struct PacketDec {
    dec: PacketDecoder,
    rgba: Vec<u8>,
}

/// New packet decoder; frames larger than `max_pixels` (0 = 2^26) are refused.
#[no_mangle]
pub extern "C" fn scx_pkt_dec_new(max_pixels: u32) -> *mut PacketDec {
    Box::into_raw(Box::new(PacketDec { dec: PacketDecoder::new(max_pixels as usize, 1), rgba: Vec::new() }))
}

/// # Safety
/// `d` from `scx_pkt_dec_new`, not used afterwards.
#[no_mangle]
pub unsafe extern "C" fn scx_pkt_dec_free(d: *mut PacketDec) {
    if !d.is_null() {
        drop(Box::from_raw(d));
    }
}

/// Decode only stream `stream_id`.
///
/// # Safety
/// `d` from `scx_pkt_dec_new`.
#[no_mangle]
pub unsafe extern "C" fn scx_pkt_dec_pin(d: *mut PacketDec, stream_id: u64) {
    (*d).dec.pin(stream_id);
}

/// # Safety
/// `d` from `scx_pkt_dec_new`.
#[no_mangle]
pub unsafe extern "C" fn scx_pkt_dec_reset(d: *mut PacketDec) {
    (*d).dec.reset();
}

/// Take one packet: `len` bytes at `p`. Returns its status (`scx_core::packet::Status`); on 0 (OK)
/// the frame is read with `scx_pkt_dec_rgba` and the others.
///
/// # Safety
/// `d` from `scx_pkt_dec_new`; `p` points to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn scx_pkt_dec_push(d: *mut PacketDec, p: *const u8, len: usize) -> i32 {
    let d = &mut *d;
    let st = d.dec.push(std::slice::from_raw_parts(p, len));
    if st == Status::Ok {
        let f = d.dec.frame().unwrap();
        to_rgba(f.pixels, f.channels, &mut d.rgba);
    }
    st as i32
}

/// The last verified frame as RGBA, width*height*4 bytes; valid until the next push.
///
/// # Safety
/// `d` from `scx_pkt_dec_new`.
#[no_mangle]
pub unsafe extern "C" fn scx_pkt_dec_rgba(d: *const PacketDec) -> *const u8 {
    (*d).rgba.as_ptr()
}

/// What to read of the last verified frame: 0 width, 1 height, 2 channels, 3 key frame (0/1),
/// 4 sequence number, 5 stream id; 6 = 1 while the decoder waits for a key frame.
///
/// # Safety
/// `d` from `scx_pkt_dec_new`.
#[no_mangle]
pub unsafe extern "C" fn scx_pkt_dec_get(d: *const PacketDec, what: u32) -> u64 {
    let d = &(*d).dec;
    if what == 6 {
        return d.needs_keyframe() as u64;
    }
    let Some(f) = d.frame() else { return 0 };
    match what {
        0 => f.width as u64,
        1 => f.height as u64,
        2 => f.channels as u64,
        3 => f.key as u64,
        4 => f.seq,
        _ => f.stream_id,
    }
}

/// New packet encoder for stream `stream_id`; `key_interval` 0 = 60; `level` as `scx_encode`.
#[no_mangle]
pub extern "C" fn scx_pkt_enc_new(stream_id: u64, key_interval: u32, level: u32) -> *mut PacketEncoder {
    let opt = scx_core::Options { threads: 1, ..scx_core::Options::level(level) };
    Box::into_raw(Box::new(PacketEncoder::new(stream_id, if key_interval == 0 { 60 } else { key_interval as usize }, &opt)))
}

/// # Safety
/// `e` from `scx_pkt_enc_new`, not used afterwards.
#[no_mangle]
pub unsafe extern "C" fn scx_pkt_enc_free(e: *mut PacketEncoder) {
    if !e.is_null() {
        drop(Box::from_raw(e));
    }
}

/// Code packed pixels into the next packet (read it with `scx_enc_out`). Returns OK or ERR.
///
/// # Safety
/// `e` from `scx_pkt_enc_new`; `p` points to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn scx_pkt_enc_encode(e: *mut PacketEncoder, p: *const u8, len: usize, width: u32, height: u32, channels: u32, force_key: u32) -> i32 {
    let px = std::slice::from_raw_parts(p, len);
    enc_result(enc_check(len, width, height, channels).and_then(|(w, h, ch)| Ok((*e).encode(px, w, h, ch, force_key != 0)?.to_vec())))
}
