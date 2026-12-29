//! C ABI for SCX. See include/scx.h. Panics never cross the boundary: they become SCX_ERR_INTERNAL.

use std::cell::RefCell;
use std::ffi::{c_char, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};

pub const SCX_OK: i32 = 0;
pub const SCX_ERR_ARG: i32 = 1;
pub const SCX_ERR_CORRUPT: i32 = 2;
pub const SCX_ERR_INTERNAL: i32 = 3;
pub const SCX_END: i32 = 4;

/// Encoder options. Get defaults from scx_encode_options_default().
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ScxEncodeOptions {
    /// Worker threads (output is identical for any value). 0 = 1.
    pub threads: u32,
    /// Effort level 0 (fastest) to 9 (smallest). Default 5.
    pub level: u32,
    /// 1 = photo tiles enabled (default), 0 = off.
    pub photo: u32,
}

thread_local! {
    static LAST_ERR: RefCell<CString> = RefCell::new(CString::default());
}

fn set_err(msg: &str) {
    LAST_ERR.with(|e| *e.borrow_mut() = CString::new(msg.replace('\0', " ")).unwrap_or_default());
}

fn give(v: Vec<u8>, out: *mut *mut u8, out_len: *mut usize) {
    let b = v.into_boxed_slice();
    unsafe {
        *out_len = b.len();
        *out = Box::into_raw(b) as *mut u8;
    }
}

fn core_options(opt: *const ScxEncodeOptions) -> scx_core::Options {
    let o = if opt.is_null() { scx_encode_options_default() } else { unsafe { *opt } };
    scx_core::Options { threads: o.threads.max(1) as usize, photo: o.photo != 0, ..scx_core::Options::level(o.level) }
}

/// Rows `stride` bytes apart, packed to channels*width bytes per row (borrowed when already packed).
fn packed(src: &[u8], w: usize, h: usize, ch: usize, stride: usize) -> std::borrow::Cow<'_, [u8]> {
    if stride == ch * w {
        src.into()
    } else {
        let mut v = Vec::with_capacity(ch * w * h);
        for y in 0..h {
            v.extend_from_slice(&src[y * stride..y * stride + ch * w]);
        }
        v.into()
    }
}

/// Runs `f`, turning a panic into SCX_ERR_INTERNAL and an Err into `code`.
fn guard(code: i32, f: impl FnOnce() -> Result<i32, String>) -> i32 {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(rc)) => rc,
        Ok(Err(e)) => {
            set_err(&e);
            code
        }
        Err(_) => {
            set_err("internal error");
            SCX_ERR_INTERNAL
        }
    }
}

#[no_mangle]
pub extern "C" fn scx_encode_options_default() -> ScxEncodeOptions {
    let d = scx_core::Options::default();
    ScxEncodeOptions { threads: 1, level: 5, photo: d.photo as u32 }
}

/// Last error message of this thread (valid until the next SCX call on this thread).
#[no_mangle]
pub extern "C" fn scx_last_error() -> *const c_char {
    LAST_ERR.with(|e| e.borrow().as_ptr())
}

/// Encode 8-bit pixels with `channels` interleaved channels (1 gray, 2 gray+alpha, 3 RGB, 4 RGBA),
/// rows `stride` bytes apart (stride >= channels*width). On success *out / *out_len hold the file;
/// free it with scx_free.
///
/// # Safety
/// `px` must point to at least stride*(height-1) + channels*width readable bytes; out pointers valid.
#[no_mangle]
pub unsafe extern "C" fn scx_encode(
    px: *const u8,
    width: u32,
    height: u32,
    channels: u32,
    stride: usize,
    opt: *const ScxEncodeOptions,
    out: *mut *mut u8,
    out_len: *mut usize,
) -> i32 {
    if px.is_null() || out.is_null() || out_len.is_null() || width == 0 || height == 0 || width > 65535 || height > 65535 || !(1..=4).contains(&channels) {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    let (w, h, ch) = (width as usize, height as usize, channels as usize);
    if stride < ch * w {
        set_err("stride < channels*width");
        return SCX_ERR_ARG;
    }
    let opts = core_options(opt);
    let src = std::slice::from_raw_parts(px, stride * (h - 1) + ch * w);
    let r = catch_unwind(AssertUnwindSafe(|| scx_core::encode_checked(&packed(src, w, h, ch, stride), None, None, w, h, ch, &opts).0));
    match r {
        Ok(v) => {
            give(v, out, out_len);
            SCX_OK
        }
        Err(_) => {
            set_err("internal error");
            SCX_ERR_INTERNAL
        }
    }
}

/// Encode 8-bit pixels as a standard lossless WebP file (any WebP decoder reads it). level 0
/// (fastest) to 4 (smallest); threads 0 = 1. Width and height at most 16384 (a WebP limit).
/// On success *out / *out_len hold the file; free it with scx_free.
///
/// # Safety
/// As scx_encode.
#[no_mangle]
pub unsafe extern "C" fn scx_webp_encode(
    px: *const u8,
    width: u32,
    height: u32,
    channels: u32,
    stride: usize,
    level: u32,
    threads: u32,
    out: *mut *mut u8,
    out_len: *mut usize,
) -> i32 {
    if px.is_null() || out.is_null() || out_len.is_null() || width == 0 || height == 0 || width > 16384 || height > 16384 || !(1..=4).contains(&channels) || level > 4 {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    let (w, h, ch) = (width as usize, height as usize, channels as usize);
    if stride < ch * w {
        set_err("stride < channels*width");
        return SCX_ERR_ARG;
    }
    let src = std::slice::from_raw_parts(px, stride * (h - 1) + ch * w);
    let opts = scx_webp::Options { threads: threads.max(1) as usize, ..scx_webp::Options::level(level) };
    let r = catch_unwind(AssertUnwindSafe(|| scx_webp::encode(&packed(src, w, h, ch, stride), w, h, ch, &opts)));
    match r {
        Ok(Ok(v)) => {
            give(v, out, out_len);
            SCX_OK
        }
        Ok(Err(e)) => {
            set_err(&e);
            SCX_ERR_ARG
        }
        Err(_) => {
            set_err("internal error");
            SCX_ERR_INTERNAL
        }
    }
}

/// Read width, height and channels from the header without decoding.
#[no_mangle]
pub unsafe extern "C" fn scx_info(data: *const u8, len: usize, width: *mut u32, height: *mut u32, channels: *mut u32) -> i32 {
    if data.is_null() || width.is_null() || height.is_null() || channels.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    match scx_core::info(std::slice::from_raw_parts(data, len)) {
        Ok((w, h, c)) => {
            *width = w as u32;
            *height = h as u32;
            *channels = c as u32;
            SCX_OK
        }
        Err(e) => {
            set_err(&e);
            SCX_ERR_CORRUPT
        }
    }
}

/// Decode an SCX file to packed pixels (channels*width bytes per row, channels as stored).
/// Free *px with scx_free.
///
/// # Safety
/// `data` must point to `len` readable bytes; output pointers must be valid.
#[no_mangle]
pub unsafe extern "C" fn scx_decode(
    data: *const u8,
    len: usize,
    threads: u32,
    px: *mut *mut u8,
    px_len: *mut usize,
    width: *mut u32,
    height: *mut u32,
    channels: *mut u32,
) -> i32 {
    if data.is_null() || px.is_null() || px_len.is_null() || width.is_null() || height.is_null() || channels.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    let src = std::slice::from_raw_parts(data, len);
    match catch_unwind(AssertUnwindSafe(|| scx_core::decode_threads(src, threads.max(1) as usize))) {
        Ok(Ok(img)) => {
            *width = img.width as u32;
            *height = img.height as u32;
            *channels = img.channels as u32;
            give(img.data, px, px_len);
            SCX_OK
        }
        Ok(Err(e)) => {
            set_err(&e);
            SCX_ERR_CORRUPT
        }
        Err(_) => {
            set_err("internal error");
            SCX_ERR_INTERNAL
        }
    }
}

/// Free a buffer returned by scx_encode or scx_decode. NULL is ignored.
///
/// # Safety
/// `p`/`len` must come from one of those calls, and be freed once.
#[no_mangle]
pub unsafe extern "C" fn scx_free(p: *mut u8, len: usize) {
    if !p.is_null() {
        drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(p, len)));
    }
}

// ---------------------------------------------------------------- sequences (SCXQ)

/// Streaming sequence encoder (opaque to C).
pub struct ScxSeqEncoder {
    enc: scx_core::seq::SeqEncoder,
    w: usize,
    h: usize,
    ch: usize,
}

/// Create a sequence encoder for frames of one size; a key frame every `key_interval` frames
/// (0 = 60). Free with scx_seq_encoder_finish or scx_seq_encoder_free.
///
/// # Safety
/// `enc` must be a valid pointer; `opt` may be NULL.
#[no_mangle]
pub unsafe extern "C" fn scx_seq_encoder_new(width: u32, height: u32, channels: u32, key_interval: u32, opt: *const ScxEncodeOptions, enc: *mut *mut ScxSeqEncoder) -> i32 {
    if enc.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    *enc = std::ptr::null_mut();
    let opts = core_options(opt);
    let key = if key_interval == 0 { 60 } else { key_interval as usize };
    guard(SCX_ERR_ARG, || {
        let (w, h, ch) = (width as usize, height as usize, channels as usize);
        let e = scx_core::seq::SeqEncoder::new(w, h, ch, key, &opts)?;
        *enc = Box::into_raw(Box::new(ScxSeqEncoder { enc: e, w, h, ch }));
        Ok(SCX_OK)
    })
}

/// Encode a borrowed array of packed RGB frames.
///
/// # Safety
/// Each of count valid pointers must address width*height*3 immutable
/// bytes until return. Options null or valid. Output pointers writable.
#[no_mangle]
pub unsafe extern "C" fn scx_rgb_batch(
    frames: *const *const u8,
    count: u32,
    width: u32,
    height: u32,
    group: u32,
    opt: *const ScxEncodeOptions,
    out: *mut *mut u8,
    len: *mut usize,
) -> i32 {
    if frames.is_null() || out.is_null() || len.is_null() || count == 0 || group == 0 {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    guard(SCX_ERR_ARG, || {
        let (w, h) = (width as usize, height as usize);
        let size = w
            .checked_mul(h)
            .and_then(|n| n.checked_mul(3))
            .filter(|&n| n > 0 && n <= isize::MAX as usize)
            .ok_or("invalid dimensions")?;
        if count as usize > isize::MAX as usize / std::mem::size_of::<*const u8>() {
            return Err("too many frames".into());
        }
        let mut inputs = Vec::new();
        for &p in std::slice::from_raw_parts(frames, count as usize) {
            if p.is_null() {
                return Err("null frame".into());
            }
            inputs.push(std::slice::from_raw_parts(p, size));
        }
        let data = scx_core::seq::SeqEncoder::rgb_batch(
            w,
            h,
            group as usize,
            &core_options(opt),
            &inputs,
        )?;
        give(data, out, len);
        Ok(SCX_OK)
    })
}

/// As scx_seq_encoder_new, but in group mode: `group` frames (0 = 60) are held and coded together.
///
/// # Safety
/// `opt` null or valid; `enc` a valid pointer.
#[no_mangle]
pub unsafe extern "C" fn scx_seq_encoder_new_grouped(width: u32, height: u32, channels: u32, group: u32, opt: *const ScxEncodeOptions, enc: *mut *mut ScxSeqEncoder) -> i32 {
    if enc.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    *enc = std::ptr::null_mut();
    let opts = core_options(opt);
    let group = if group == 0 { 60 } else { group as usize };
    guard(SCX_ERR_ARG, || {
        let (w, h, ch) = (width as usize, height as usize, channels as usize);
        let e = scx_core::seq::SeqEncoder::grouped(w, h, ch, group, &opts)?;
        *enc = Box::into_raw(Box::new(ScxSeqEncoder { enc: e, w, h, ch }));
        Ok(SCX_OK)
    })
}

/// Add the next frame (rows `stride` bytes apart, stride >= channels*width). It is coded now;
/// the encoder keeps a copy of it as the next frame's reference.
///
/// # Safety
/// `px` must point to at least stride*(height-1) + channels*width readable bytes.
#[no_mangle]
pub unsafe extern "C" fn scx_seq_encoder_add(enc: *mut ScxSeqEncoder, px: *const u8, stride: usize) -> i32 {
    if enc.is_null() || px.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    let e = &mut *enc;
    let (w, h, ch) = (e.w, e.h, e.ch);
    if stride < ch * w {
        set_err("stride < channels*width");
        return SCX_ERR_ARG;
    }
    let src = std::slice::from_raw_parts(px, stride * (h - 1) + ch * w);
    guard(SCX_ERR_ARG, || {
        e.enc.add(&packed(src, w, h, ch, stride))?;
        Ok(SCX_OK)
    })
}

/// Group mode: take the coded group out of the encoder when the last add completed one (else *out = NULL and
/// *out_len = 0), to store it now and not keep it in memory. See scx.h for the file it belongs in.
///
/// # Safety
/// `enc`, `out` and `out_len` must be valid pointers.
#[no_mangle]
pub unsafe extern "C" fn scx_seq_encoder_take_group(enc: *mut ScxSeqEncoder, out: *mut *mut u8, out_len: *mut usize) -> i32 {
    if enc.is_null() || out.is_null() || out_len.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    (*out, *out_len) = (std::ptr::null_mut(), 0);
    guard(SCX_ERR_INTERNAL, || {
        if let Some(block) = (*enc).enc.take_group() {
            give(block, out, out_len);
        }
        Ok(SCX_OK)
    })
}

/// Write the sequence file to *out / *out_len (free with scx_free) and free the encoder,
/// whatever the result.
///
/// # Safety
/// `enc` must come from scx_seq_encoder_new and not be used afterwards.
#[no_mangle]
pub unsafe extern "C" fn scx_seq_encoder_finish(enc: *mut ScxSeqEncoder, out: *mut *mut u8, out_len: *mut usize) -> i32 {
    if enc.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    let e = Box::from_raw(enc);
    if out.is_null() || out_len.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    guard(SCX_ERR_INTERNAL, || {
        give(e.enc.finish(), out, out_len);
        Ok(SCX_OK)
    })
}

/// As scx_seq_encoder_finish, for a group-mode encoder: the file is an archive (SCXA) whose intact groups
/// scx_recover can save when a part of it is damaged. SCX_ERR_ARG when not in group mode.
///
/// # Safety
/// As scx_seq_encoder_finish.
#[no_mangle]
pub unsafe extern "C" fn scx_seq_encoder_finish_archive(enc: *mut ScxSeqEncoder, out: *mut *mut u8, out_len: *mut usize) -> i32 {
    if enc.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    let e = Box::from_raw(enc);
    if out.is_null() || out_len.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    guard(SCX_ERR_ARG, || {
        give(e.enc.finish_archive()?, out, out_len);
        Ok(SCX_OK)
    })
}

/// Free an encoder without writing the file. NULL is ignored.
///
/// # Safety
/// `enc` must come from scx_seq_encoder_new and not be used afterwards.
#[no_mangle]
pub unsafe extern "C" fn scx_seq_encoder_free(enc: *mut ScxSeqEncoder) {
    if !enc.is_null() {
        drop(Box::from_raw(enc));
    }
}

/// Sequence decoder (opaque to C). Borrows the caller's buffer.
pub struct ScxSeqDecoder {
    dec: scx_core::seq::SeqDecoder<'static>,
}

/// Open a sequence held in memory; `data` must stay valid and unchanged until
/// scx_seq_decoder_free. Reports the frame count and the size every frame has (check it before
/// decoding untrusted input). Free with scx_seq_decoder_free.
///
/// # Safety
/// `data` must point to `len` readable bytes that outlive the decoder; output pointers valid.
#[no_mangle]
pub unsafe extern "C" fn scx_seq_decoder_new(
    data: *const u8,
    len: usize,
    threads: u32,
    dec: *mut *mut ScxSeqDecoder,
    frames: *mut u32,
    width: *mut u32,
    height: *mut u32,
    channels: *mut u32,
) -> i32 {
    if data.is_null() || dec.is_null() || frames.is_null() || width.is_null() || height.is_null() || channels.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    *dec = std::ptr::null_mut();
    let src: &'static [u8] = std::slice::from_raw_parts(data, len);
    guard(SCX_ERR_CORRUPT, || {
        let d = scx_core::seq::SeqDecoder::new(src, threads.max(1) as usize)?;
        *frames = d.len() as u32;
        (*width, *height, *channels) = (d.dims.0 as u32, d.dims.1 as u32, d.dims.2 as u32);
        *dec = Box::into_raw(Box::new(ScxSeqDecoder { dec: d }));
        Ok(SCX_OK)
    })
}

unsafe fn lend(img: &[u8], px: *mut *const u8, px_len: *mut usize) {
    *px = img.as_ptr();
    *px_len = img.len();
}

/// Decode the next frame (the first, after open; frame k + 1 after scx_seq_decoder_frame(k)).
/// *px (channels*width bytes per row) is owned by the decoder and valid until its next call.
/// Returns SCX_END after the last frame.
///
/// # Safety
/// `dec` from scx_seq_decoder_new; output pointers valid.
#[no_mangle]
pub unsafe extern "C" fn scx_seq_decoder_next(dec: *mut ScxSeqDecoder, px: *mut *const u8, px_len: *mut usize) -> i32 {
    if dec.is_null() || px.is_null() || px_len.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    let d = &mut *dec;
    guard(SCX_ERR_CORRUPT, || match d.dec.frame_bytes(None)? {
        Some(img) => {
            lend(img, px, px_len);
            Ok(SCX_OK)
        }
        None => Ok(SCX_END),
    })
}

/// Decode frame `k` (from the nearest earlier key frame, or onward from the current frame).
/// *px as for scx_seq_decoder_next.
///
/// # Safety
/// `dec` from scx_seq_decoder_new; output pointers valid.
#[no_mangle]
pub unsafe extern "C" fn scx_seq_decoder_frame(dec: *mut ScxSeqDecoder, k: u32, px: *mut *const u8, px_len: *mut usize) -> i32 {
    if dec.is_null() || px.is_null() || px_len.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    let d = &mut *dec;
    if k as usize >= d.dec.len() {
        set_err("frame index out of range");
        return SCX_ERR_ARG;
    }
    guard(SCX_ERR_CORRUPT, || {
        lend(d.dec.frame_bytes(Some(k as usize))?.ok_or("frame index out of range")?, px, px_len);
        Ok(SCX_OK)
    })
}

/// The frames that are decoded together with frame k: *first, *frames, and *present = 1. In an archive that was
/// recovered without frame k: the gap it is in, and *present = 0. SCX_END when k is after the last frame.
///
/// # Safety
/// `dec` from scx_seq_decoder_new; output pointers valid.
#[no_mangle]
pub unsafe extern "C" fn scx_seq_decoder_span(dec: *const ScxSeqDecoder, k: u32, first: *mut u32, frames: *mut u32, present: *mut i32) -> i32 {
    if dec.is_null() || first.is_null() || frames.is_null() || present.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    match (*dec).dec.span(k as usize) {
        Some((a, n, there)) => {
            (*first, *frames, *present) = (a as u32, n as u32, there as i32);
            SCX_OK
        }
        None => SCX_END,
    }
}

/// Transfer a group starting at frame k. Release the result with scx_free.
///
/// # Safety
/// Valid decoder handle and writable output pointers required.
#[no_mangle]
pub unsafe extern "C" fn scx_seq_decoder_take_group(
    dec: *mut ScxSeqDecoder,
    k: u32,
    px: *mut *mut u8,
    px_len: *mut usize,
) -> i32 {
    if dec.is_null() || px.is_null() || px_len.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    guard(SCX_ERR_CORRUPT, || {
        give((*dec).dec.take_group(k as usize)?, px, px_len);
        Ok(SCX_OK)
    })
}

/// Free a decoder. NULL is ignored.
///
/// # Safety
/// `dec` must come from scx_seq_decoder_new and not be used afterwards.
#[no_mangle]
pub unsafe extern "C" fn scx_seq_decoder_free(dec: *mut ScxSeqDecoder) {
    if !dec.is_null() {
        drop(Box::from_raw(dec));
    }
}

// ---------------------------------------------------------------- recovery

/// Find the intact groups of a damaged archive (see scx.h).
///
/// # Safety
/// `data` must point to `len` readable bytes; `report` and `report_len` valid; `archive` and `archive_len` valid or
/// both NULL.
#[no_mangle]
pub unsafe extern "C" fn scx_recover(
    data: *const u8,
    len: usize,
    threads: u32,
    max_pixels: usize,
    report: *mut *mut u8,
    report_len: *mut usize,
    archive: *mut *mut u8,
    archive_len: *mut usize,
) -> i32 {
    if data.is_null() || report.is_null() || report_len.is_null() || archive.is_null() != archive_len.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    let src = std::slice::from_raw_parts(data, len);
    guard(SCX_ERR_INTERNAL, || {
        let r = scx_core::archive::recover(src, if max_pixels == 0 { 1 << 28 } else { max_pixels }, threads.max(1) as usize);
        if !archive.is_null() {
            (*archive, *archive_len) = (std::ptr::null_mut(), 0);
            if let Ok(a) = r.rebuild(src) {
                give(a, archive, archive_len);
            }
        }
        give(r.to_json().into_bytes(), report, report_len);
        Ok(SCX_OK)
    })
}

// ---------------------------------------------------------------- live streams

/// Live stream encoder (opaque to C): frame in, coded frame out, nothing kept but the previous
/// frame.
pub struct ScxStreamEncoder {
    enc: scx_core::seq::StreamEncoder,
    w: usize,
    h: usize,
    ch: usize,
}

/// Create a stream encoder; a key frame every `key_interval` frames (0 = 60) or on request.
///
/// # Safety
/// `enc` must be a valid pointer; `opt` may be NULL.
#[no_mangle]
pub unsafe extern "C" fn scx_stream_encoder_new(width: u32, height: u32, channels: u32, key_interval: u32, opt: *const ScxEncodeOptions, enc: *mut *mut ScxStreamEncoder) -> i32 {
    if enc.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    *enc = std::ptr::null_mut();
    let opts = core_options(opt);
    let key = if key_interval == 0 { 60 } else { key_interval as usize };
    guard(SCX_ERR_ARG, || {
        let (w, h, ch) = (width as usize, height as usize, channels as usize);
        let e = scx_core::seq::StreamEncoder::new(w, h, ch, key, &opts)?;
        *enc = Box::into_raw(Box::new(ScxStreamEncoder { enc: e, w, h, ch }));
        Ok(SCX_OK)
    })
}

/// Code the next frame (rows `stride` bytes apart); a key frame when `force_key` != 0. *frame
/// holds the coded frame, owned by the encoder and valid until its next call; *is_key is set to
/// 1 for a key frame.
///
/// # Safety
/// `px` must point to at least stride*(height-1) + channels*width readable bytes; out pointers valid.
#[no_mangle]
pub unsafe extern "C" fn scx_stream_encoder_encode(enc: *mut ScxStreamEncoder, px: *const u8, stride: usize, force_key: i32, frame: *mut *const u8, frame_len: *mut usize, is_key: *mut i32) -> i32 {
    if enc.is_null() || px.is_null() || frame.is_null() || frame_len.is_null() || is_key.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    let e = &mut *enc;
    let (w, h, ch) = (e.w, e.h, e.ch);
    if stride < ch * w {
        set_err("stride < channels*width");
        return SCX_ERR_ARG;
    }
    let src = std::slice::from_raw_parts(px, stride * (h - 1) + ch * w);
    guard(SCX_ERR_ARG, || {
        let out = e.enc.encode(&packed(src, w, h, ch, stride), force_key != 0)?;
        *frame = out.as_ptr();
        *frame_len = out.len();
        *is_key = !scx_core::needs_reference(out) as i32;
        Ok(SCX_OK)
    })
}

/// NULL is ignored.
///
/// # Safety
/// `enc` must come from scx_stream_encoder_new and not be used afterwards.
#[no_mangle]
pub unsafe extern "C" fn scx_stream_encoder_free(enc: *mut ScxStreamEncoder) {
    if !enc.is_null() {
        drop(Box::from_raw(enc));
    }
}

// ---------------------------------------------------------------- stream packets (SCXP)

pub const SCX_PACKET_OK: i32 = 0;
pub const SCX_PACKET_NEED_KEYFRAME: i32 = 1;
pub const SCX_PACKET_DUPLICATE: i32 = 2;
pub const SCX_PACKET_OUT_OF_ORDER: i32 = 3;
pub const SCX_PACKET_CORRUPT_PACKET: i32 = 4;
pub const SCX_PACKET_INVALID_REFERENCE: i32 = 5;
pub const SCX_PACKET_UNSUPPORTED_VERSION: i32 = 6;
pub const SCX_PACKET_WRONG_STREAM: i32 = 7;
pub const SCX_PACKET_TOO_LARGE: i32 = 8;
/// Not a packet status: a NULL argument, or a bug (see scx_last_error).
pub const SCX_PACKET_ERR: i32 = -1;

/// A packet's header, or the frame a decoder holds (then payload_len and ref_seq are 0).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ScxPacketInfo {
    pub stream_id: u64,
    pub seq: u64,
    pub ref_seq: u64,
    pub width: u32,
    pub height: u32,
    pub channels: u32,
    pub key: u32,
    pub payload_len: u32,
}

pub struct ScxPacketEncoder(scx_core::packet::PacketEncoder);
pub struct ScxPacketDecoder(scx_core::packet::PacketDecoder);

/// Check a packet without decoding it and read its header. Returns a packet status.
///
/// # Safety
/// `packet` must point to `len` readable bytes; `info` may be NULL.
#[no_mangle]
pub unsafe extern "C" fn scx_packet_info(packet: *const u8, len: usize, info: *mut ScxPacketInfo) -> i32 {
    if packet.is_null() {
        set_err("bad argument");
        return SCX_PACKET_ERR;
    }
    match scx_core::packet::parse(std::slice::from_raw_parts(packet, len)) {
        Ok((h, _)) => {
            if !info.is_null() {
                *info = ScxPacketInfo { stream_id: h.stream_id, seq: h.seq, ref_seq: h.ref_seq, width: h.width as u32, height: h.height as u32, channels: h.channels as u32, key: h.key as u32, payload_len: h.payload_len as u32 };
            }
            SCX_PACKET_OK
        }
        Err(s) => s as i32,
    }
}

/// Create a packet encoder for stream `stream_id`; key_interval 0 = 60; `opt` may be NULL.
///
/// # Safety
/// `enc` must be a valid pointer.
#[no_mangle]
pub unsafe extern "C" fn scx_packet_encoder_new(stream_id: u64, key_interval: u32, opt: *const ScxEncodeOptions, enc: *mut *mut ScxPacketEncoder) -> i32 {
    if enc.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    let key = if key_interval == 0 { 60 } else { key_interval as usize };
    *enc = Box::into_raw(Box::new(ScxPacketEncoder(scx_core::packet::PacketEncoder::new(stream_id, key, &core_options(opt)))));
    SCX_OK
}

/// Code the next frame into a packet, owned by the encoder and valid until its next call.
///
/// # Safety
/// `px` must point to at least stride*(height-1) + channels*width readable bytes; out pointers
/// valid (`is_key` may be NULL).
#[no_mangle]
pub unsafe extern "C" fn scx_packet_encoder_encode(enc: *mut ScxPacketEncoder, px: *const u8, width: u32, height: u32, channels: u32, stride: usize, force_key: i32, packet: *mut *const u8, packet_len: *mut usize, is_key: *mut i32) -> i32 {
    let (w, h, ch) = (width as usize, height as usize, channels as usize);
    if enc.is_null() || px.is_null() || packet.is_null() || packet_len.is_null() || w == 0 || h == 0 || w > 65535 || h > 65535 || !(1..=4).contains(&ch) {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    if stride < ch * w {
        set_err("stride < channels*width");
        return SCX_ERR_ARG;
    }
    let src = std::slice::from_raw_parts(px, stride * (h - 1) + ch * w);
    guard(SCX_ERR_ARG, || {
        let out = (*enc).0.encode(&packed(src, w, h, ch, stride), w, h, ch, force_key != 0)?;
        *packet = out.as_ptr();
        *packet_len = out.len();
        if !is_key.is_null() {
            *is_key = (out[5] & 1) as i32;
        }
        Ok(SCX_OK)
    })
}

/// NULL is ignored.
///
/// # Safety
/// `enc` must come from scx_packet_encoder_new and not be used afterwards.
#[no_mangle]
pub unsafe extern "C" fn scx_packet_encoder_free(enc: *mut ScxPacketEncoder) {
    if !enc.is_null() {
        drop(Box::from_raw(enc));
    }
}

/// Create a packet decoder; max_pixels 0 = 2^26, threads 0 = 1.
///
/// # Safety
/// `dec` must be a valid pointer.
#[no_mangle]
pub unsafe extern "C" fn scx_packet_decoder_new(max_pixels: u64, threads: u32, dec: *mut *mut ScxPacketDecoder) -> i32 {
    if dec.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    let max = usize::try_from(max_pixels).unwrap_or(usize::MAX);
    *dec = Box::into_raw(Box::new(ScxPacketDecoder(scx_core::packet::PacketDecoder::new(max, threads as usize))));
    SCX_OK
}

/// Decode only stream `stream_id`.
///
/// # Safety
/// `dec` must come from scx_packet_decoder_new.
#[no_mangle]
pub unsafe extern "C" fn scx_packet_decoder_pin(dec: *mut ScxPacketDecoder, stream_id: u64) {
    if !dec.is_null() {
        (*dec).0.pin(stream_id);
    }
}

/// Take one packet. Returns a packet status (SCX_PACKET_OK: scx_packet_decoder_frame has the new
/// frame).
///
/// # Safety
/// `dec` must come from scx_packet_decoder_new; `packet` must point to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn scx_packet_decoder_push(dec: *mut ScxPacketDecoder, packet: *const u8, len: usize) -> i32 {
    if dec.is_null() || packet.is_null() {
        set_err("bad argument");
        return SCX_PACKET_ERR;
    }
    let data = std::slice::from_raw_parts(packet, len);
    match catch_unwind(AssertUnwindSafe(|| (*dec).0.push(data))) {
        Ok(s) => s as i32,
        Err(_) => {
            (*dec).0.reset();
            set_err("internal error");
            SCX_PACKET_ERR
        }
    }
}

/// The last verified frame: *px is owned by the decoder, read-only, valid until its next push
/// that returns SCX_PACKET_OK or its free. Returns SCX_END before the first frame. `info` may be
/// NULL.
///
/// # Safety
/// `dec` must come from scx_packet_decoder_new; `px`, `px_len` valid.
#[no_mangle]
pub unsafe extern "C" fn scx_packet_decoder_frame(dec: *const ScxPacketDecoder, px: *mut *const u8, px_len: *mut usize, info: *mut ScxPacketInfo) -> i32 {
    if dec.is_null() || px.is_null() || px_len.is_null() {
        set_err("bad argument");
        return SCX_ERR_ARG;
    }
    let Some(f) = (*dec).0.frame() else { return SCX_END };
    *px = f.pixels.as_ptr();
    *px_len = f.pixels.len();
    if !info.is_null() {
        *info = ScxPacketInfo { stream_id: f.stream_id, seq: f.seq, width: f.width as u32, height: f.height as u32, channels: f.channels as u32, key: f.key as u32, ..Default::default() };
    }
    SCX_OK
}

/// 1 while the decoder waits for a key frame.
///
/// # Safety
/// `dec` must come from scx_packet_decoder_new.
#[no_mangle]
pub unsafe extern "C" fn scx_packet_decoder_needs_keyframe(dec: *const ScxPacketDecoder) -> i32 {
    dec.is_null() as i32 | (!dec.is_null() && (*dec).0.needs_keyframe()) as i32
}

/// Forget the stream position and the reference (the last frame stays readable).
///
/// # Safety
/// `dec` must come from scx_packet_decoder_new.
#[no_mangle]
pub unsafe extern "C" fn scx_packet_decoder_reset(dec: *mut ScxPacketDecoder) {
    if !dec.is_null() {
        (*dec).0.reset();
    }
}

/// NULL is ignored.
///
/// # Safety
/// `dec` must come from scx_packet_decoder_new and not be used afterwards.
#[no_mangle]
pub unsafe extern "C" fn scx_packet_decoder_free(dec: *mut ScxPacketDecoder) {
    if !dec.is_null() {
        drop(Box::from_raw(dec));
    }
}
