//! Files written by released versions must decode to the same pixels for good.
//!
//! `golden/hashes.txt` has an FNV-1a hash of the pixels in each file: `golden/v*` were written by the
//! released versions, `spec/samples` belong to SPEC.md, the rest are the fuzz seeds (`h_*` have SCH1 blocks). `v0.3.0_bad_table*` have the tables that versions before 0.3.1
//! wrote wrong (one, and two in one tile), with hashes of the source pixels. If this test fails, the decoder can no longer
//! read files that people have stored: fix the decoder. Add files and hashes, never replace one.

use scx_core::{decode, decode_frame, decode_unchecked, seq, Image};
use std::path::Path;

fn add(h: &mut u64, img: &Image) {
    let dims = [img.width, img.height, img.channels].map(|v| (v as u32).to_le_bytes());
    for b in dims.iter().flatten().chain(&img.data) {
        *h = (*h ^ *b as u64).wrapping_mul(0x100000001b3);
    }
}

#[test]
fn stored_files_decode_to_the_same_pixels() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let list = include_str!("golden/hashes.txt");
    assert_eq!(list.lines().count(), 93);
    let mut bad = Vec::new();
    for (want, name) in list.lines().map(|l| l.split_once(' ').unwrap()) {
        let data = std::fs::read(dir.join(name)).expect(name);
        let mut h = 0xcbf29ce484222325;
        let ok = if name.ends_with(".scxq") {
            seq::decode_sequence(&data, 2, |_, img| add(&mut h, img))
        } else if let Some((at, file)) = name.rsplit_once("/seeds/r") {
            // seed r1_* was coded against image i2_*, the other r* against i0_*
            let of = format!("{at}/seeds/{}{}", if file.starts_with('1') { "i2" } else { "i0" }, &file[1..]);
            let reference = decode(&std::fs::read(dir.join(of)).unwrap()).unwrap();
            decode_frame(&data, Some(&reference.data), 1).map(|img| add(&mut h, &img))
        } else {
            decode(&data).map(|img| add(&mut h, &img))
        };
        if ok.is_err() || format!("{h:016x}") != want {
            bad.push(format!("{name}: {}", ok.err().unwrap_or("other pixels".into())));
        }
    }
    assert!(bad.is_empty(), "files from released versions no longer decode:\n{}", bad.join("\n"));
}

/// Repairing the tables of old files must not turn a corrupt photo tile into wrong pixels.
#[test]
fn a_corrupt_tile_with_a_bad_table_still_fails() {
    let good = include_bytes!("golden/v0.3.0_bad_table.scx");
    for at in good.len() / 2..good.len() / 2 + 200 {
        let mut data = good.to_vec();
        data[at] ^= 0x10;
        assert!(decode(&data).is_err(), "byte {at}");
        assert_eq!(decode_unchecked(&data).err().as_deref(), Some("corrupt photo tile"), "byte {at}, checksums off");
    }
}
