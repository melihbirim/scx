#![no_main]
// Arbitrary bytes into the sequence decoder (checksums off): frames chained with the previous
// frame's pixels, palette and tables. Grouped files go through SeqDecoder, checksums on: their
// blocks are plain images, which the decode target covers with checksums off. Archives (SCXA) go through recovery, once
// as they are and once with the hashes of their headers made right, or no changed header would be looked at.
use libfuzzer_sys::fuzz_target;
use scx_core::{archive::recover, bits::hash32, seq::SeqDecoder};

fn archive(data: &[u8]) {
    let limit = 1 << 20;
    let r = recover(data, limit, 1);
    let mut next = 0;
    for g in &r.groups {
        assert!(g.header.first_frame >= next && g.offset + g.bytes() <= data.len());
        next = g.header.first_frame + g.header.frames;
    }
    assert!(r.damage.iter().all(|d| d.offset + d.bytes <= data.len()));
    let missing: u64 = r.missing.iter().map(|m| m.1 as u64).sum();
    assert_eq!(r.frames() as u64 + missing, r.archive.map_or(0, |a| a.total_frames as u64));
    let _ = r.to_json();
    // what recovery makes can be read: every group it saved, and nothing else
    if let Ok(new) = r.rebuild(data) {
        let mut d = SeqDecoder::new(&new, 1).unwrap();
        for g in &r.groups {
            assert!(d.frame(g.header.first_frame as usize).is_ok());
        }
        for m in &r.missing {
            assert!(d.frame(m.0 as usize).is_err());
        }
    }
    if let Ok(mut d) = SeqDecoder::new(data, 1) {
        let mut k = 0;
        while let Some((first, n, present)) = d.span(k) {
            if (d.dims.0 * d.dims.1 * d.dims.2).saturating_mul(n) <= limit {
                assert!(d.frame(first).is_ok() <= present);
            }
            k = first + n;
        }
    }
}

fuzz_target!(|data: &[u8]| {
    if data.starts_with(b"SCXA") {
        archive(data);
        let mut fixed = data.to_vec();
        for at in 0..fixed.len().saturating_sub(47) {
            if fixed[at..].starts_with(b"SCXA") {
                let sum = hash32(&fixed[at..at + 44]);
                fixed[at + 44..at + 48].copy_from_slice(&sum.to_le_bytes());
            }
        }
        archive(&fixed);
        return;
    }
    if data.starts_with(b"SCXG") {
        let Ok(mut d) = SeqDecoder::new(data, 1) else { return };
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
