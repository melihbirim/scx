//! The command line tool: PNGs it must refuse, bad arguments, and the order of a run's frames.
use std::{fs, path::{Path, PathBuf}, process::{Command, Output}};

fn scx(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_scx")).current_dir(dir).args(args).output().unwrap()
}

/// Fails with a message, without a panic.
fn refuses(dir: &Path, args: &[&str]) {
    let o = scx(dir, args);
    assert_eq!(o.status.code(), Some(1), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stderr).starts_with("error: "), "{args:?}");
}

fn png(path: &Path, depth: png::BitDepth, frames: u32, data: &[u8]) {
    let mut e = png::Encoder::new(fs::File::create(path).unwrap(), 2, 2);
    e.set_color(png::ColorType::Grayscale);
    e.set_depth(depth);
    if frames > 1 {
        e.set_animated(frames, 0).unwrap();
    }
    let mut w = e.write_header().unwrap();
    for _ in 0..frames {
        w.write_image_data(data).unwrap();
    }
}

fn folder(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(d.join("empty")).unwrap();
    d
}

#[test]
fn refuses_pngs_it_cannot_keep() {
    let d = folder("refuse");
    png(&d.join("deep.png"), png::BitDepth::Sixteen, 1, &[0, 1, 0, 2, 1, 0, 255, 255]);
    png(&d.join("anim.png"), png::BitDepth::Eight, 2, &[1, 2, 3, 4]);
    for f in ["deep.png", "anim.png"] {
        refuses(&d, &["enc", f, "out.scx"]);
        refuses(&d, &["towebp", f, "out.webp"]);
    }
    assert!(!d.join("out.scx").exists() && !d.join("out.webp").exists());
}

#[test]
fn bad_arguments_are_errors() {
    let d = folder("args");
    png(&d.join("a.png"), png::BitDepth::Eight, 1, &[1, 2, 3, 4]);
    for cmd in ["bench", "seq", "webp", "webpanim"] {
        refuses(&d, &[cmd, "empty"]);
        assert!(scx(&d, &[cmd, "."]).status.success(), "{cmd} .");
    }
    refuses(&d, &["bench", ".", "-r", "0"]);
    refuses(&d, &["webp", ".", "-r", "0"]);
    refuses(&d, &["enc", "a.png"]);
    refuses(&d, &["dec", "a.png"]);
    refuses(&d, &["seq", ".", "-o"]);
}

#[test]
fn frames_are_in_step_order() {
    let d = folder("order");
    for (name, v) in [("step_10.png", 10u8), ("step_2.png", 2), ("step_1.PNG", 1)] {
        png(&d.join(name), png::BitDepth::Eight, 1, &[v; 4]);
    }
    fs::write(d.join("._step_1.png"), b"macOS metadata").unwrap();
    assert!(scx(&d, &["seq", ".", "-o", "run.scxq"]).status.success());
    let mut got = vec![];
    scx_core::seq::decode_sequence(&fs::read(d.join("run.scxq")).unwrap(), 1, |_, img| got.push(img.data[0])).unwrap();
    assert_eq!(got, [1, 2, 10]);
}
