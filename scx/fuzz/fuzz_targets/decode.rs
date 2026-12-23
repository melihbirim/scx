#![no_main]
// Arbitrary bytes into the decoder with checksums off, so the parsers behind them get exercised.
// Frames that need a reference get a flat one of the size the header claims (and no palette or
// tables of a previous frame: those paths are fuzzed by the seq target).
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // a valid header may describe a huge flat image; callers are told to check scx_core::info first
    let Ok((w, h, c)) = scx_core::info(data) else {
        let _ = scx_core::decode_unchecked(data);
        return;
    };
    if w * h * c > 1 << 24 {
        return;
    }
    if scx_core::needs_reference(data) {
        let reference: Vec<u8> = (0..w * h * c).map(|i| (i * 7 % 251) as u8).collect();
        let _ = scx_core::decode_frame_unchecked(data, Some(&reference), None);
    } else {
        let _ = scx_core::decode_unchecked(data);
    }
});
