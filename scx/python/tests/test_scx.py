"""Run: python -m pytest tests (or python tests/test_scx.py)."""
import gc
import os
import sys
import tempfile

import numpy as np

import scx


def ui(h=90, w=130, ch=3, t=0):
    y, x = np.mgrid[0:h, 0:w]
    base = np.where((x // 6 + y // 9) % 5 == 0, 30, 230).astype(np.uint8)
    img = np.repeat(base[:, :, None], ch, axis=2)
    img[20:50, 10 + 3 * t:40 + 3 * t] = (np.arange(ch) * 50 + t * 37) % 256
    img[:6] = ((x[:6, :, None] + t * 11) * 3 + np.arange(ch)) % 256
    return img


def test_images_all_shapes():
    for ch in (1, 2, 3, 4):
        img = ui(ch=ch)
        for level in (0, 5, 9):
            d = scx.encode(img, level=level, threads=2)
            assert scx.info(d) == (130, 90, ch)
            out = scx.decode(d, threads=2)
            want = img[:, :, 0] if ch == 1 else img
            assert out.shape == want.shape and np.array_equal(out, want)
    gray = ui(ch=1)[:, :, 0]
    assert np.array_equal(scx.decode(scx.encode(gray)), gray)


def test_views_and_noise():
    big = ui(h=100, w=200)
    view = big[5:95, 30:160]  # padded rows: passed with its stride, no copy
    assert np.array_equal(scx.decode(scx.encode(view)), view)
    flipped = big[::-1, ::2]  # not row-packed: copied first
    assert np.array_equal(scx.decode(scx.encode(flipped)), flipped)
    noise = np.random.default_rng(1).integers(0, 256, (64, 77, 4), dtype=np.uint8)
    assert np.array_equal(scx.decode(scx.encode(noise)), noise)


def test_errors():
    for bad in (np.zeros((4, 4, 5), np.uint8), np.zeros((4, 4), np.uint16), np.zeros((0, 4), np.uint8)):
        try:
            scx.encode(bad)
            raise AssertionError("accepted bad input")
        except ValueError:
            pass
    d = bytearray(scx.encode(ui()))
    d[len(d) // 2] ^= 1
    try:
        scx.decode(d)
        raise AssertionError("corruption not detected")
    except scx.ScxError as e:
        assert "checksum" in str(e)
    try:
        scx.decode(b"not scx at all")
        raise AssertionError("garbage accepted")
    except scx.ScxError:
        pass


def test_sequence_roundtrip_and_random_access():
    frames = [ui(t=t) for t in range(25)]
    w = scx.SequenceWriter(key_interval=7, threads=2)
    for f in frames:
        w.add(f)
    data = w.finish()
    singles = sum(len(scx.encode(f)) for f in frames)
    assert len(data) < singles / 2, (len(data), singles)  # tiny frames, key every 7: ~2.3x
    r = scx.SequenceReader(data, threads=2)
    assert len(r) == 25 and r.shape == (90, 130, 3)
    for k, f in enumerate(r):
        assert np.array_equal(f, frames[k]), k
        if k == 10:
            assert np.array_equal(r[3], frames[3])  # a lookup inside the loop
    for k in (13, 2, 7, 8, 24, 0, -1, -25):
        assert np.array_equal(r[k], frames[k]), k
    for k in (25, -26):
        try:
            r[k]
            raise AssertionError("bad index accepted")
        except IndexError:
            pass
    r.close()


def test_sequence_file_and_context_managers():
    frames = [ui(ch=4, t=t) for t in range(8)]
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "run.scxq")
        with scx.SequenceWriter(path) as w:
            for f in frames:
                w.add(f)
        with scx.SequenceReader(path) as r:
            assert [np.array_equal(a, b) for a, b in zip(r, frames)] == [True] * 8
        # an exception inside the block discards the sequence
        path2 = os.path.join(d, "no.scxq")
        try:
            with scx.SequenceWriter(path2) as w:
                w.add(frames[0])
                raise RuntimeError
        except RuntimeError:
            pass
        assert not os.path.exists(path2)
    w = scx.SequenceWriter()
    w.add(frames[0])
    try:
        w.add(frames[0][:, :, :3])
        raise AssertionError("shape change accepted")
    except ValueError:
        pass
    w.close()
    del w
    gc.collect()


def test_sequence_group():
    for ch in (1, 3, 4):
        frames = [ui(ch=ch, t=t) for t in range(10)]
        if ch == 1:
            frames = [f.reshape(f.shape[:2]) for f in frames]
        for group in (4, 60):
            w = scx.SequenceWriter(group=group)
            for f in frames:
                w.add(f)
            data = w.finish()
            assert data[:4] == b"SCXG"
            r = scx.SequenceReader(data, threads=2)
            assert len(r) == 10 and r.shape == frames[0].shape
            assert all(np.array_equal(a, b) for a, b in zip(r, frames))
            for k in (9, 0, -1, 3, 4):
                assert np.array_equal(r[k], frames[k])
    # max_pixels counts what is decoded at once
    h, w_ = frames[0].shape[:2]
    scx.SequenceReader(data, max_pixels=10 * h * w_).close()
    for bad in (lambda: scx.SequenceReader(data, max_pixels=10 * h * w_ - 1), lambda: scx.SequenceReader(data[:-5]), lambda: scx.SequenceReader(data[:14])):
        try:
            bad()
            raise AssertionError("accepted")
        except scx.ScxError:
            pass
    try:
        scx.SequenceWriter(group=-1)
        raise AssertionError("group=-1 accepted")
    except ValueError:
        pass


def test_sequence_corruption():
    frames = [ui(t=t) for t in range(10)]
    w = scx.SequenceWriter(key_interval=60)
    for f in frames:
        w.add(f)
    data = bytearray(w.finish())
    data[-30] ^= 0x10
    r = scx.SequenceReader(data)
    try:
        list(r)
        raise AssertionError("corruption not detected")
    except scx.ScxError:
        pass


def test_stream_encoder():
    frames = [ui(t=t) for t in range(12)]
    with scx.StreamEncoder(key_interval=5) as e:
        coded, keys = [], []
        for k, f in enumerate(frames):
            coded.append(e.encode(f, key=(k == 8)))
            keys.append(e.last_was_key)
    assert keys == [k in (0, 5, 8) for k in range(12)], keys
    assert max(map(len, coded[1:5])) < len(coded[0])  # each reference frame is smaller than a key frame
    # the frames of a stream form a valid sequence file
    import struct
    data = b"SCXQ" + struct.pack("<II", len(coded), 5) + b"".join(struct.pack("<I", len(c)) for c in coded) + b"".join(coded)
    assert all(np.array_equal(a, b) for a, b in zip(scx.SequenceReader(data), frames))


if __name__ == "__main__":
    for name, fn in list(globals().items()):
        if name.startswith("test_"):
            fn()
            print("ok", name)
    sys.exit(0)


def test_encode_webp_is_standard_lossless_webp():
    from PIL import Image, features
    import io
    if not features.check("webp"):
        import pytest
        pytest.skip("Pillow without WebP")
    rng = np.random.default_rng(3)
    ui = np.zeros((70, 90, 3), np.uint8)
    ui[::7] = 200
    ui[:, ::11, 1] = 90
    for img in [ui, rng.integers(0, 256, (33, 41, 4), dtype=np.uint8), ui[:, :, 0], np.ascontiguousarray(ui[:, :, :2])]:
        for level in range(5):
            data = scx.encode_webp(img, level=level, threads=2)
            assert data[:4] == b"RIFF" and data[8:16] == b"WEBPVP8L"
            back = np.asarray(Image.open(io.BytesIO(data)).convert("RGBA"))
            a = img if img.ndim == 3 else img[:, :, None]
            ch = a.shape[2]
            want = {1: lambda: np.dstack([a[..., 0]] * 3 + [np.full(a.shape[:2], 255, np.uint8)]),
                    2: lambda: np.dstack([a[..., 0]] * 3 + [a[..., 1]]),
                    3: lambda: np.dstack([a, np.full(a.shape[:2], 255, np.uint8)]),
                    4: lambda: a}[ch]()
            assert np.array_equal(back, want), (ch, level)
    import pytest
    with pytest.raises(ValueError):
        scx.encode_webp(ui, level=5)
    with pytest.raises(ValueError):
        scx.encode_webp(np.zeros((2, 16385), np.uint8))


def test_one_row_with_any_stride():
    row = np.arange(24, dtype=np.uint8).reshape(1, 8, 3)
    for stride in (0, 7, -24):
        a = np.lib.stride_tricks.as_strided(row, row.shape, (stride, 3, 1))
        assert np.array_equal(scx.decode(scx.encode(a)), row)
