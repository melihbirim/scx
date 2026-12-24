//! Files written by released versions must decode to the same pixels for good.
//!
//! `golden/hashes.txt` has an FNV-1a hash of the pixels in each file: `golden/v*` were written by the
//! released versions, the rest are the fuzz seeds. If this test fails, the decoder can no longer
//! read files that people have stored: fix the decoder. Add files and hashes, never replace one.

use scx_core::{decode, decode_frame, seq, Image};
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
    assert_eq!(list.lines().count(), 74);
    let mut bad = Vec::new();
    for (want, name) in list.lines().map(|l| l.split_once(' ').unwrap()) {
        let data = std::fs::read(dir.join(name)).expect(name);
        let mut h = 0xcbf29ce484222325;
        let ok = if name.ends_with(".scxq") {
            seq::decode_sequence(&data, 2, |_, img| add(&mut h, img))
        } else if let Some((at, file)) = name.rsplit_once("/r") {
            // seed r1_* was coded against image i2_*, the other r* against i0_*
            let of = format!("{at}/{}{}", if file.starts_with('1') { "i2" } else { "i0" }, &file[1..]);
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
