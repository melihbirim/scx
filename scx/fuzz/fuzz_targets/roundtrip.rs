#![no_main]
// Arbitrary small image must round-trip. Bytes 0-5 choose size, options, channel count and
// reference mode; the rest are the pixels (repeated to fill the image). In reference mode a
// second frame (the first, shifted and partly overwritten) is coded against the first; else the
// image may be coded as a stack of frames (group mode).
use libfuzzer_sys::fuzz_target;
use scx_core::{decode, decode_frame_ctx, encode_frame_ctx, encode_pixels, Options};

fuzz_target!(|data: &[u8]| {
    if data.len() < 7 {
        return;
    }
    let w = 1 + data[0] as usize % 300;
    let h = 1 + data[1] as usize % 300;
    let ch = 1 + (data[4] >> 1) as usize % 4;
    let opt = Options { tile_log2: 3 + data[2] % 5, band_log2: 3 + data[3] % 6, photo: data[4] & 1 == 0, fast_photo: data[4] & 2 != 0, class_step: 1 + (data[4] as usize >> 2) % 8, ..Default::default() };
    let src = &data[6..];
    let px: Vec<u8> = (0..w * h * ch).map(|i| src[i % src.len()]).collect();
    if data[5] & 1 == 0 {
        let opt = Options { frame_rows: (data[5] >> 1) as usize, ..opt };
        let (enc, _) = encode_pixels(&px, w, h, ch, &opt);
        let img = decode(&enc).expect("decode of own output failed");
        assert_eq!((img.width, img.height, img.channels), (w, h, ch));
        assert!(img.data == px, "round trip mismatch");
        return;
    }
    // second frame: shift by (data[5] >> 1) pixels, overwrite a stripe from the tail of the input
    let n = px.len();
    let shift = ((data[5] >> 1) as usize * ch) % n;
    let mut cur: Vec<u8> = (0..n).map(|i| px[(i + shift) % n]).collect();
    let stripe = (data[5] as usize * 31 * ch) % n;
    for (i, b) in src.iter().rev().take(n - stripe).enumerate() {
        cur[stripe + i] = *b;
    }
    // the first frame is coded alone; the second against it, reusing its palette and tables
    let (e0, _, c0) = encode_frame_ctx(&px, None, None, w, h, ch, &opt);
    let (enc, _, _) = encode_frame_ctx(&cur, Some(&px), Some(&c0), w, h, ch, &opt);
    let (i0, d0) = decode_frame_ctx(&e0, None, None, 2).expect("decode of own first frame failed");
    assert!(i0.data == px, "first frame mismatch");
    let (img, _) = decode_frame_ctx(&enc, Some(&px), Some(&d0), 2).expect("decode of own reference frame failed");
    assert!(img.data == cur, "reference round trip mismatch");
});
