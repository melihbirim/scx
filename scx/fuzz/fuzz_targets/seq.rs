#![no_main]
// Arbitrary bytes into the sequence decoder (checksums off): frames chained with the previous
// frame's pixels, palette and tables. Grouped files go through SeqDecoder, checksums on: their
// blocks are plain images, which the decode target covers with checksums off.
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.starts_with(b"SCXG") {
        let Ok(mut d) = scx_core::seq::SeqDecoder::new(data, 1) else { return };
        // a block is `group` frames high: bound what one decode allocates
        let group = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
        if d.is_empty() || (d.dims.0 * d.dims.1 * d.dims.2).saturating_mul(group.min(d.len())) > 1 << 22 {
            return;
        }
        let last = d.len() - 1;
        let _ = d.frame(last);
        let _ = d.frame(0);
        while let Ok(Some(img)) = d.next() {
            assert_eq!(img.data.len(), img.width * img.height * img.channels);
        }
        return;
    }
    let Ok(frames) = scx_core::seq::frames(data) else { return };
    let mut prev: Option<scx_core::Image> = None;
    let mut ctx: Option<scx_core::FrameCtx> = None;
    for f in frames {
        match scx_core::info(f) {
            Ok((w, h, c)) if w * h * c <= 1 << 22 => {}
            _ => return,
        }
        let Ok((img, c)) = scx_core::decode_frame_unchecked(f, prev.as_ref().map(|p| &p.data[..]), ctx.as_ref()) else { return };
        prev = Some(img);
        ctx = Some(c);
    }
});
