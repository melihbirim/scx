"""SPEC.md, its samples and this decoder must agree. spec/decode.py is a second decoder that follows SPEC.md."""
import sys
from pathlib import Path

import numpy as np
import pytest

pytest.importorskip("PIL")
from PIL import Image

import scx

SPEC = Path(__file__).parents[3] / "spec"
if not SPEC.is_dir():
    pytest.skip("needs the repository", allow_module_level=True)
sys.path.insert(0, str(SPEC))
import decode as by_the_spec

SAMPLES = sorted(p for p in (SPEC / "samples").iterdir() if p.suffix != ".png")


@pytest.mark.parametrize("path", SAMPLES, ids=lambda p: p.name)
def test_both_decoders_read_the_sample(path):
    data = path.read_bytes()
    want = np.asarray(Image.open(path.with_name(path.stem.replace("_level0", "") + ".png")))
    ours = [scx.decode(data)] if path.suffix == ".scx" else list(scx.SequenceReader(data))
    theirs = list(by_the_spec.frames(data))
    assert np.array_equal(np.concatenate(ours), want)
    assert [(f.height, f.width) for f in theirs] == [f.shape[:2] for f in ours]
    assert b"".join(f.pixels for f in theirs) == want.tobytes()


def test_new_files_follow_the_spec():
    y, x = np.mgrid[0:70, 0:90]
    for ch in (1, 2, 3, 4):
        frames = [np.stack([(x * (c + 2) + y * y // 9 + 40 * t) % 256 if c != 3 else 255 + 0 * x for c in range(ch)], -1).astype(np.uint8) for t in range(3)]
        for f in frames:
            f[10:30, 5:60] = 200
        for kind in ({"key_interval": 3}, {"group": 3}, {"key_interval": 3, "level": 0}, {"group": 2, "recoverable": True}):
            w = scx.SequenceWriter(**kind)
            for f in frames:
                w.add(f)
            assert [f.pixels for f in by_the_spec.frames(w.finish())] == [f.tobytes() for f in frames]


def test_a_recovered_archive_follows_the_spec():
    data = bytearray((SPEC / "samples" / "archive.scxq").read_bytes())
    whole = [f.pixels for f in by_the_spec.frames(bytes(data))]
    data[scx.recover_archive(bytes(data))["recovered_groups"][1]["offset"] + 60] ^= 1
    with pytest.raises(by_the_spec.BadFile):
        list(by_the_spec.frames(bytes(data)))
    _, saved = scx._recover(bytes(data))
    assert [f and f.pixels for f in by_the_spec.frames(saved)] == [None if 3 <= k < 6 else p for k, p in enumerate(whole)]
