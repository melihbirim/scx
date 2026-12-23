"""scx pack: step order, names, size changes, PNGs it must refuse, and that it never loses anything."""
import json
import os

import numpy as np
import pytest

pytest.importorskip("PIL")
from PIL import Image

import scx
from scx import pack


def shot(t, w=120, h=80, ch=3):
    y, x = np.mgrid[0:h, 0:w]
    a = np.repeat(np.where((x // 6 + y // 9) % 5 == 0, 30, 230).astype(np.uint8)[:, :, None], ch, 2)
    a[5:20, 3 * t:3 * t + 20] = (np.arange(ch) * 50 + t * 23) % 256
    return a


def write_run(folder, frames, name="step_{}_20250722@1641.png"):
    folder.mkdir(parents=True)
    for i, f in enumerate(frames, 1):
        Image.fromarray(f).save(folder / name.format(i))


def read_run(out):
    """{png name: pixels}, in the order of the .json"""
    images = json.loads((out.parent / (out.name + ".json")).read_text())["images"]
    readers = {m["file"]: scx.SequenceReader(out.with_name(m["file"])) for m in images}
    assert sum(len(r) for r in readers.values()) == len(images)
    return {m["name"]: readers[m["file"]][m["frame"]] for m in images}


def tree(folder):
    return {p: p.read_bytes() for p in sorted(folder.rglob("*")) if p.is_file()}


def test_step_order_names_and_places(tmp_path, capsys):
    frames = [shot(t) for t in range(12)]
    write_run(tmp_path / "runs/chrome/a.b", frames)
    write_run(tmp_path / "runs/os", frames[:3], "{}.PNG")
    (tmp_path / "runs/os/._1.png").write_bytes(b"macOS metadata")
    (tmp_path / "runs/os/traj.jsonl").write_text("{}")
    before = tree(tmp_path / "runs")
    assert pack.main(["pack", str(tmp_path / "runs")]) == 0
    got = read_run(tmp_path / "runs/chrome/a.b.scxq")
    assert list(got) == [f"step_{i}_20250722@1641.png" for i in range(1, 13)]
    assert all(np.array_equal(a, b) for a, b in zip(got.values(), frames))
    assert list(read_run(tmp_path / "runs/os.scxq")) == ["1.PNG", "2.PNG", "3.PNG"]
    after = tree(tmp_path / "runs")
    assert {p: b for p, b in after.items() if p in before} == before
    assert sorted(p.name for p in after.keys() - before.keys()) == ["a.b.scxq", "a.b.scxq.json", "os.scxq", "os.scxq.json"]
    assert "2 runs, 15 frames" in capsys.readouterr().out
    # another place; one run given directly
    assert pack.main(["pack", str(tmp_path / "runs"), "-o", str(tmp_path / "out"), "-t", "1"]) == 0
    assert (tmp_path / "out/chrome/a.b.scxq").read_bytes() == (tmp_path / "runs/chrome/a.b.scxq").read_bytes()
    assert pack.main(["pack", str(tmp_path / "runs/os"), "-o", str(tmp_path / "one")]) == 0
    assert (tmp_path / "one/os.scxq").exists()


def test_size_and_channel_changes(tmp_path):
    frames = [shot(0), shot(1), shot(2, 90, 60), shot(3), shot(4, ch=4), shot(5, 90, 60), shot(6)[:, :, 0]]
    write_run(tmp_path / "r", frames)
    assert pack.main(["pack", str(tmp_path / "r")]) == 0
    got = list(read_run(tmp_path / "r.scxq").values())
    assert all(np.array_equal(a, b) for a, b in zip(got, frames))
    assert len(list(tmp_path.glob("r*.scxq"))) == 4


def test_existing_files_are_kept(tmp_path, capsys):
    write_run(tmp_path / "r", [shot(t) for t in range(3)])
    assert pack.main(["pack", str(tmp_path / "r")]) == 0
    packed = tree(tmp_path)
    assert pack.main(["pack", str(tmp_path / "r")]) == 0 and "already packed" in capsys.readouterr().out
    Image.fromarray(shot(9)).save(tmp_path / "r/step_4_x.png")  # the run grew: not "already packed"
    assert pack.main(["pack", str(tmp_path / "r")]) == 1
    assert {p: b for p, b in tree(tmp_path).items() if p in packed} == packed
    assert pack.main(["pack", str(tmp_path / "r"), "-f"]) == 0 and len(read_run(tmp_path / "r.scxq")) == 4
    # someone else's file, and one that a second size would overwrite
    write_run(tmp_path / "s", [shot(0), shot(1, 90, 60)])
    (tmp_path / "s.part2.scxq").write_bytes(b"other")
    assert pack.main(["pack", str(tmp_path / "s")]) == 1
    assert (tmp_path / "s.part2.scxq").read_bytes() == b"other" and not (tmp_path / "s.scxq").exists()


def test_pngs_it_cannot_keep_exactly(tmp_path, capsys):
    good = [shot(0), shot(1)]
    write_run(tmp_path / "runs/good", good)
    for name in ("deep", "deepgray", "cut", "anim", "nopng"):
        write_run(tmp_path / f"runs/{name}", good)
    f = "step_3.png"
    Image.fromarray((shot(2)[:, :, 0].astype(np.uint16) * 257)).save(tmp_path / "runs/deepgray" / f)
    # 16-bit RGB: Pillow cannot write one, but reads it as 8-bit
    import struct
    import zlib
    chunk = lambda k, d: struct.pack(">I", len(d)) + k + d + struct.pack(">I", zlib.crc32(k + d))
    deep = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 4, 2, 16, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress((b"\0" + bytes(range(24))) * 2)) + chunk(b"IEND", b"")
    (tmp_path / "runs/deep" / f).write_bytes(deep)
    assert Image.open(tmp_path / "runs/deep" / f).mode == "RGB"
    data = (tmp_path / "runs/good/step_1_20250722@1641.png").read_bytes()
    (tmp_path / "runs/cut" / f).write_bytes(data[:len(data) // 2])
    Image.fromarray(good[0]).save(tmp_path / "runs/anim" / f, save_all=True, append_images=[Image.fromarray(good[1])])
    (tmp_path / "runs/nopng" / f).write_bytes(b"not a png")
    before = tree(tmp_path)
    assert pack.main(["pack", str(tmp_path / "runs")]) == 1
    err = capsys.readouterr().err
    assert err.count("FAILED  ") == 5 and err.count("step_3.png:") == 5
    new = sorted(p.name for p in tree(tmp_path).keys() - before.keys())
    assert new == ["good.scxq", "good.scxq.json"]


def test_palette_and_transparent_pngs(tmp_path):
    (tmp_path / "r").mkdir()
    rgb = Image.fromarray(shot(3))
    rgb.quantize(8).save(tmp_path / "r/1.png")
    rgb.quantize(8).save(tmp_path / "r/2.png", transparency=0)
    rgb.save(tmp_path / "r/3.png", transparency=(30, 30, 30))
    rgb.convert("1").save(tmp_path / "r/4.png")
    assert pack.main(["pack", str(tmp_path / "r")]) == 0
    for name, a in read_run(tmp_path / "r.scxq").items():
        im = Image.open(tmp_path / "r" / name).convert("RGBA")
        assert np.array_equal(np.asarray(Image.fromarray(a).convert("RGBA")), np.asarray(im)), name


def test_failed_check_writes_nothing(tmp_path, monkeypatch, capsys):
    write_run(tmp_path / "r", [shot(t) for t in range(3)])
    before = tree(tmp_path)

    class Wrong(scx.SequenceReader):
        def __getitem__(self, k):
            a = super().__getitem__(k)
            a[0, 0] ^= k == 2
            return a

    monkeypatch.setattr(pack, "SequenceReader", Wrong)
    assert pack.main(["pack", str(tmp_path / "r")]) == 1
    assert "same pixels" in capsys.readouterr().err and tree(tmp_path) == before


def test_already_packed_means_the_same_pixels(tmp_path, capsys):
    write_run(tmp_path / "r", [shot(t) for t in range(3)])
    assert pack.main(["pack", str(tmp_path / "r")]) == 0
    out, png = tmp_path / "r.scxq", tmp_path / "r/step_2_20250722@1641.png"
    data, old = out.read_bytes(), png.read_bytes()
    Image.fromarray(shot(7)).save(png)  # same name, other pixels
    assert pack.main(["pack", str(tmp_path / "r")]) == 1 and "step_2_" in capsys.readouterr().err
    png.write_bytes(old)
    for broken in (b"", data[:-9], data[:-9] + bytes(9)):
        out.write_bytes(broken)
        assert pack.main(["pack", str(tmp_path / "r")]) == 1, len(broken)
        assert out.read_bytes() == broken
    out.write_bytes(data)
    assert pack.main(["pack", str(tmp_path / "r")]) == 0


def test_force_never_takes_a_file_of_another_run(tmp_path, capsys):
    write_run(tmp_path / "runs/a", [shot(0), shot(1, 90, 60)])  # writes a.scxq and a.part2.scxq
    write_run(tmp_path / "runs/a.part2", [shot(5)])
    a, other = tmp_path / "runs/a", tmp_path / "runs/a.part2"
    assert pack.main(["pack", str(tmp_path / "runs"), "-f"]) == 1 and "FAILED  runs/a.part2" in capsys.readouterr().err.replace(os.sep, "/")
    assert np.array_equal(list(read_run(tmp_path / "runs/a.scxq").values())[1], shot(1, 90, 60))
    # the other order, one run at a time
    for p in (tmp_path / "runs").glob("a*.scxq*"):
        p.unlink()
    assert pack.main(["pack", str(other), "-f"]) == 0
    assert pack.main(["pack", str(a), "-f"]) == 1
    assert np.array_equal(list(read_run(tmp_path / "runs/a.part2.scxq").values())[0], shot(5))
    assert not (tmp_path / "runs/a.scxq").exists()


def test_force_removes_parts_the_run_no_longer_has(tmp_path, monkeypatch):
    sizes = [shot(0), shot(1, 90, 60), shot(2, 60, 90)]  # r.scxq, r.part2.scxq, r.part3.scxq
    write_run(tmp_path / "r", sizes)
    assert pack.main(["pack", str(tmp_path / "r")]) == 0
    other = tmp_path / "r.part4.scxq"
    other.write_bytes(b"not from this run")
    png = lambda k: tmp_path / f"r/step_{k}_20250722@1641.png"
    left = lambda: sorted(p.name for p in tmp_path.iterdir() if p.is_file())
    Image.fromarray(shot(3)).save(png(3))
    before, real = tree(tmp_path), os.replace

    def replace(a, b):  # r.part3.scxq cannot be moved away: everything must come back
        if str(a).endswith("r.part3.scxq"):
            raise OSError("in use")
        real(a, b)

    monkeypatch.setattr(pack.os, "replace", replace)
    assert pack.main(["pack", str(tmp_path / "r"), "-f"]) == 1 and tree(tmp_path) == before
    monkeypatch.setattr(pack.os, "replace", real)
    assert pack.main(["pack", str(tmp_path / "r"), "-f"]) == 0
    assert left() == ["r.part2.scxq", "r.part4.scxq", "r.scxq", "r.scxq.json"]
    Image.fromarray(shot(4)).save(png(2))
    assert pack.main(["pack", str(tmp_path / "r"), "-f"]) == 0
    assert left() == ["r.part4.scxq", "r.scxq", "r.scxq.json"] and other.read_bytes() == b"not from this run"
    assert all(np.array_equal(a, b) for a, b in zip(read_run(tmp_path / "r.scxq").values(), [shot(0), shot(4), shot(3)]))


def test_failed_publication_changes_nothing(tmp_path, monkeypatch):
    write_run(tmp_path / "r", [shot(0), shot(1, 90, 60)])
    (tmp_path / "r.scxq.json").mkdir()  # the .json cannot be written
    before = tree(tmp_path)
    assert pack.main(["pack", str(tmp_path / "r"), "-f"]) == 1 and tree(tmp_path) == before
    (tmp_path / "r.scxq.json").rmdir()
    assert pack.main(["pack", str(tmp_path / "r")]) == 0
    Image.fromarray(shot(4)).save(tmp_path / "r/step_1_20250722@1641.png")
    before, real = tree(tmp_path), os.replace

    def replace(a, b):  # the new .json cannot take its name; the old one can come back
        if str(b).endswith("r.scxq.json") and not str(a).endswith(".old"):
            raise OSError("disk full")
        real(a, b)

    monkeypatch.setattr(pack.os, "replace", replace)
    assert pack.main(["pack", str(tmp_path / "r"), "-f"]) == 1 and tree(tmp_path) == before


def test_nothing_to_pack(tmp_path):
    assert pack.main(["pack", str(tmp_path)]) == 1
    assert pack.main(["pack", str(tmp_path / "missing")]) == 1
