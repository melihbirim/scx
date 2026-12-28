"""recover_archive() and `scx recover`: what is intact comes back under its own number, the source is never
changed, and no file is ever replaced. The damage itself is tested in scx-core/tests/archive.rs."""
import json
import os
import subprocess
import sys

import numpy as np
import pytest

import scx
from scx import pack


def shot(t, w=60, h=40, ch=3):
    y, x = np.mgrid[0:h, 0:w]
    a = np.repeat(np.where((x // 6 + y // 9) % 5 == 0, 30, 230).astype(np.uint8)[:, :, None], ch, 2)
    a[5:20, 3 * t:3 * t + 9] = (np.arange(ch) * 50 + t * 23) % 256
    return a


FRAMES = [shot(t) for t in range(11)]


def archive(frames=FRAMES, group=3, path=None):
    w = scx.SequenceWriter(path, group=group, recoverable=True)
    for f in frames:
        w.add(f)
    return w.finish()


def damaged(*groups, frames=FRAMES, index=True):
    """The archive with one wrong byte in the payload of these groups."""
    data = bytearray(archive(frames))
    for g in scx._recover(bytes(data))[0]["recovered_groups"]:
        if g["group"] in groups:
            data[g["offset"] + g["bytes"] - 9] ^= 4
    return bytes(data) if index else bytes(data[:-int.from_bytes(data[-4:], "little")])


def test_reads_and_writes_like_a_sequence(tmp_path):
    for ch in (1, 2, 3, 4):
        frames = [shot(t, ch=ch) for t in range(7)] if ch > 1 else [shot(t, ch=1)[:, :, 0] for t in range(7)]
        data = archive(frames, path=tmp_path / f"{ch}.scxq")
        assert data[:4] == b"SCXA" and (tmp_path / f"{ch}.scxq").read_bytes() == data == archive(frames)
        with scx.SequenceReader(tmp_path / f"{ch}.scxq") as r:
            assert (len(r), r.shape, r.missing) == (7, frames[0].shape, [])
            assert all(np.array_equal(a, b) for a, b in zip(r, frames))
            assert all(np.array_equal(a, b) for a, b in zip(r.iter_grouped(), frames))
            assert np.array_equal(r[-1], frames[6]) and np.array_equal(r[2], frames[2])
    h, w = FRAMES[0].shape[:2]
    scx.SequenceReader(archive(), max_pixels=3 * w * h).close()
    with pytest.raises(scx.ScxError):
        scx.SequenceReader(archive(), max_pixels=3 * w * h - 1)
    with pytest.raises(ValueError):
        scx.SequenceWriter(recoverable=True)


@pytest.mark.parametrize("index", [True, False])
def test_missing_frames_stay_missing(tmp_path, index):
    data = damaged(0, 2, index=index)
    source, out = tmp_path / "run.scxq", tmp_path / "saved.scxq"
    source.write_bytes(data)
    os.chmod(source, 0o400)
    if index:
        with scx.SequenceReader(source) as r, pytest.raises(scx.ScxError):  # found when the group is read
            r[0]
    else:
        with pytest.raises(scx.ScxError, match="scx recover"):
            scx.SequenceReader(source)
    report = scx.recover_archive(source, out)
    assert source.read_bytes() == data
    assert report["archive"] == {"width": 60, "height": 40, "channels": 3, "frames": 11}
    assert report["index"] == ("intact" if index else "missing")
    assert (report["recovered_frames"], report["recovery_percent"]) == (5, 45.45)
    assert [(g["group"], g["first_frame"], g["last_frame"]) for g in report["recovered_groups"]] == [(1, 3, 5), (3, 9, 10)]
    assert report["missing_frames"] == [{"first_frame": 0, "last_frame": 2, "frames": 3}, {"first_frame": 6, "last_frame": 8, "frames": 3}]
    assert [(d["group"], d["reason"]) for d in report["damage"]] == [(0, "payload is damaged"), (2, "payload is damaged")]
    assert report["verification"]["frames_decoded"] == 5
    with scx.SequenceReader(out) as r:
        assert len(r) == 11 and r.missing == [range(0, 3), range(6, 9)]
        for k in range(11):
            if any(k in m for m in r.missing):
                with pytest.raises(scx.ScxError, match=f"frame {k} is missing"):
                    r[k]
            else:
                assert np.array_equal(r[k], FRAMES[k])
        for read in (iter(r), r.iter_grouped()):  # never skips a gap in silence
            with pytest.raises(scx.ScxError, match="frame 0 is missing"):
                next(read)
    before = out.read_bytes()
    for path in (out, source):
        with pytest.raises(FileExistsError):
            scx.recover_archive(source, path)
    assert out.read_bytes() == before and source.read_bytes() == data and len(os.listdir(tmp_path)) == 2


def test_a_damaged_header_comes_from_the_index():
    data = bytearray(archive())
    data[scx.recover_archive(bytes(data))["recovered_groups"][2]["offset"] + 20] ^= 1
    report = scx.recover_archive(bytes(data))
    assert report["recovery_percent"] == 100 and [g["header_from_index"] for g in report["recovered_groups"]] == [False, False, True, False]
    assert report["verification"] == {"header_hashes_right": 3, "headers_from_index": 1, "payload_hashes_right": 4, "groups_decoded": 4, "frames_decoded": 11, "parts_refused": 0}


def test_nothing_to_save(tmp_path):
    out = tmp_path / "saved.scxq"
    with pytest.raises(scx.ScxError, match="no group"):
        scx.recover_archive(damaged(0, 1, 2, 3), out)
    report = scx.recover_archive(damaged(0, 1, 2, 3))
    assert report["recovered_frames"] == 0 and report["recovery_percent"] == 0 and report["missing_frames"][0]["frames"] == 11
    report = scx.recover_archive(b"not an archive")
    assert report["archive"] is None and report["recovery_percent"] is None
    assert scx.recover_archive(archive(), max_pixels=60 * 40 * 3 - 1)["recovered_frames"] == 2
    w = scx.SequenceWriter(group=3)
    w.add(FRAMES[0])
    for other in (w.finish(), scx.encode(FRAMES[0])):  # no frame numbers in these: nothing is guessed
        with pytest.raises(scx.ScxError, match="recoverable=True"):
            scx.recover_archive(other)
    assert not out.exists()


def test_writes_that_stop_half_way(tmp_path):
    # killed while the archive was written: what is on disk is recovered, wherever it ends
    data = archive()
    ends = [g["offset"] + g["bytes"] for g in scx.recover_archive(data)["recovered_groups"]]
    for cut in (47, 48, ends[0] - 1, ends[0], ends[2] + 5, ends[3], len(data) - 1):
        report = scx.recover_archive(data[:cut])
        assert [g["group"] for g in report["recovered_groups"]] == [g for g, end in enumerate(ends) if end <= cut]
        assert (report["archive"] or {"frames": 11})["frames"] == 11
    # killed before: every frame is in the .part file, as without recoverable
    code = """if 1:
        import os, sys
        sys.path[:0] = [%r]
        import scx, test_recovery
        w = scx.SequenceWriter(sys.argv[1], group=3, recoverable=True)
        for f in test_recovery.FRAMES:
            w.add(f)
        os._exit(9)
    """ % os.path.dirname(os.path.abspath(__file__))
    path = tmp_path / "run.scxq"
    assert subprocess.run([sys.executable, "-c", code, str(path)]).returncode == 9
    with pytest.raises(scx.ScxError, match=r"scx\.recover"):
        scx.recover_archive(str(path) + ".part")
    assert scx.recover(str(path) + ".part", path) == 11


def test_command(tmp_path, capsys):
    pytest.importorskip("PIL")
    from PIL import Image
    source, out, pngs, report = (tmp_path / n for n in ("run.scxq", "saved.scxq", "frames", "report.json"))
    data = damaged(1)
    source.write_bytes(data)
    assert pack.main(["recover", str(source)]) == 1
    said = capsys.readouterr()
    assert json.loads(said.out) == scx.recover_archive(data) and "8 of 11 frames" in said.err
    assert os.listdir(tmp_path) == ["run.scxq"]
    assert pack.main(["recover", str(source), "-o", str(out), "--png", str(pngs), "--report", str(report)]) == 1
    assert json.loads(report.read_text()) == scx.recover_archive(data) and capsys.readouterr().out == ""
    assert sorted(os.listdir(pngs)) == [f"frame_{k:06d}.png" for k in (0, 1, 2, 6, 7, 8, 9, 10)]
    assert all(np.array_equal(np.asarray(Image.open(p)), FRAMES[int(p.stem[6:])]) for p in pngs.iterdir())
    assert scx.SequenceReader(out).missing == [range(3, 6)] and source.read_bytes() == data
    # everything saved: exit code 0
    whole = tmp_path / "whole.scxq"
    whole.write_bytes(archive()[:-1])
    assert pack.main(["recover", str(whole)]) == 0
    for bad in ("missing.scxq", "report.json"):
        assert pack.main(["recover", str(tmp_path / bad)]) == 1


def test_pack_recoverable(tmp_path, capsys):
    pytest.importorskip("PIL")
    from PIL import Image
    (tmp_path / "r").mkdir()
    for t, f in enumerate(FRAMES):
        Image.fromarray(f).save(tmp_path / "r" / f"step_{t}.png")
    out, args = tmp_path / "r.scxq", ["pack", str(tmp_path / "r")]
    assert pack.main(args) == 0 and out.read_bytes()[:4] == b"SCXG"
    # what is there is not taken for an archive
    assert pack.main([*args, "--recoverable"]) == 1 and "without --recoverable" in capsys.readouterr().err
    assert pack.main([*args, "--recoverable", "-g", "3", "-f"]) == 0 and out.read_bytes() == archive()
    assert pack.main([*args, "--recoverable"]) == 0 and "already packed" in capsys.readouterr().out
    # the .json is right for the recovered archive too
    out.write_bytes(damaged(1))
    saved = tmp_path / "saved.scxq"
    assert pack.main(["recover", str(out), "-o", str(saved)]) == 1
    with scx.SequenceReader(saved) as r:
        for m in json.loads((tmp_path / "r.scxq.json").read_text())["images"]:
            if m["frame"] not in r.missing[0]:
                assert np.array_equal(r[m["frame"]], np.asarray(Image.open(tmp_path / "r" / m["name"])))
    with pytest.raises(SystemExit):
        pack.main([*args, "-g", "0"])


def test_names_that_are_taken(tmp_path, capsys):
    """Nothing is replaced and nothing is left half done, whatever has the name already."""
    pytest.importorskip("PIL")
    source, pngs = tmp_path / "run.scxq", tmp_path / "frames"
    source.write_bytes(damaged(1))
    pngs.mkdir()
    taken = [("frame_000008.png", lambda p: p.write_bytes(b"mine")), ("frame_000000.png", lambda p: p.mkdir())]
    if os.name == "posix":
        taken.append(("frame_000010.png", lambda p: p.symlink_to(tmp_path / "elsewhere")))
    for name, make in taken:
        make(pngs / name)
        assert pack.main(["recover", str(source), "--png", str(pngs), "-o", str(tmp_path / "saved.scxq")]) == 1
        assert os.listdir(pngs) == [name] and sorted(os.listdir(tmp_path)) == ["frames", "run.scxq"]
        (pngs / name).rmdir() if (pngs / name).is_dir() else (pngs / name).unlink()
    # the name of a missing frame, or another one, is not in the way
    (pngs / "frame_000004.png").write_bytes(b"mine")
    assert pack.main(["recover", str(source), "--png", str(pngs)]) == 1 and len(os.listdir(pngs)) == 9
    assert (pngs / "frame_000004.png").read_bytes() == b"mine"
    # a second archive into the same folder has the same names
    before = {p.name: p.read_bytes() for p in pngs.iterdir()}
    other = tmp_path / "other.scxq"
    other.write_bytes(archive(FRAMES[::-1]))
    assert pack.main(["recover", str(other), "--png", str(pngs)]) == 1
    assert {p.name: p.read_bytes() for p in pngs.iterdir()} == before
    # output on the source, on each other, or on what an earlier write left
    data = source.read_bytes()
    for args in (["-o", str(source)], ["--report", str(source)], ["-o", str(tmp_path / "x"), "--report", str(tmp_path / "x")]):
        assert pack.main(["recover", str(source), *args]) == 1
        assert source.read_bytes() == data
    left = tmp_path / "again.scxq.tmp"
    left.write_bytes(data)
    assert pack.main(["recover", str(left), "-o", str(tmp_path / "again.scxq")]) == 1
    assert left.read_bytes() == data and len(scx.SequenceReader(tmp_path / "again.scxq")) == 11


def test_a_failed_write_leaves_nothing(tmp_path, monkeypatch):
    pytest.importorskip("PIL")
    from PIL import Image
    source, pngs, out = tmp_path / "run.scxq", tmp_path / "frames", tmp_path / "saved.scxq"
    source.write_bytes(damaged(1))
    save, n = Image.Image.save, []

    def fails_later(self, *a, **k):
        n.append(1)
        if len(n) == 5:
            raise OSError("disk full")
        return save(self, *a, **k)
    monkeypatch.setattr(Image.Image, "save", fails_later)
    assert pack.main(["recover", str(source), "--png", str(pngs)]) == 1 and not pngs.exists()

    def fails(_):
        raise OSError("disk full")
    monkeypatch.setattr(os, "fsync", fails)
    with pytest.raises(OSError, match="disk full"):
        scx.recover_archive(source, out)
    assert os.listdir(tmp_path) == ["run.scxq"]


def test_pillow_reads_archives(tmp_path):
    pytest.importorskip("PIL")
    from PIL import Image

    import scx.pillow  # noqa: F401
    (tmp_path / "run.scxq").write_bytes(archive())
    with Image.open(tmp_path / "run.scxq") as im:
        assert im.n_frames == 11
        im.seek(7)
        assert np.array_equal(np.asarray(im), FRAMES[7])
