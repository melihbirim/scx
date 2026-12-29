"""Run: python -m pytest tests (or python tests/test_scx.py)."""
import gc
import itertools
import mmap
import os
import shutil
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor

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
        # an exception inside the block keeps the frames added before it
        path2 = os.path.join(d, "failed.scxq")
        try:
            with scx.SequenceWriter(path2) as w:
                w.add(frames[0])
                raise RuntimeError
        except RuntimeError:
            pass
        assert np.array_equal(scx.SequenceReader(path2)[0], frames[0])
        # close() discards, and so does a block without frames
        w = scx.SequenceWriter(os.path.join(d, "no.scxq"))
        w.add(frames[0])
        w.close()
        with scx.SequenceWriter(os.path.join(d, "no.scxq")):
            pass
        assert sorted(os.listdir(d)) == ["failed.scxq", "run.scxq"]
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


def test_a_killed_run_is_recovered():
    code = """if 1:
        import os, sys
        sys.path[:0] = [%r]
        import scx, test_scx
        w = scx.SequenceWriter(sys.argv[1], key_interval=4, group=int(sys.argv[2]))
        for t in range(10):
            w.add(test_scx.ui(t=t))
        os._exit(9)
    """ % os.path.dirname(os.path.abspath(__file__))
    frames = [ui(t=t) for t in range(10)]
    for group in (0, 60):
        with tempfile.TemporaryDirectory() as d:
            path, part = os.path.join(d, "run.scxq"), os.path.join(d, "run.scxq.part")
            for _ in range(2):  # the second run leaves the .part file of the first alone
                assert subprocess.run([sys.executable, "-c", code, path, str(group)]).returncode == 9
            assert sorted(os.listdir(d)) == ["run.scxq.2.part", "run.scxq.part"]
            for bad in (lambda: scx.SequenceReader(part), lambda: scx.recover(__file__, path)):
                try:
                    bad()
                    raise AssertionError("accepted")
                except scx.ScxError:
                    pass
            assert scx.recover(part, path) == 10
            with scx.SequenceReader(path) as r:
                assert len(r) == 10 and all(np.array_equal(a, b) for a, b in zip(r, frames))
            try:
                scx.recover(part, path)
                raise AssertionError("an existing file was replaced")
            except FileExistsError:
                pass
            # cut anywhere, or damaged: every whole frame before that place, exact
            data = open(part, "rb").read()
            sizes = [len(f) + 4 for f in scx._part_frames(data)[0]]
            for at in (9, 40, sizes[0] + 8, sum(sizes[:6]) + 7, len(data) - 1):
                for cut in (data[:at], data[:at] + bytes(len(data) - at)):
                    open(part, "wb").write(cut)
                    want = sum(sum(sizes[:k + 1]) + 8 <= at for k in range(10))
                    os.unlink(path) if os.path.exists(path) else None
                    try:
                        assert scx.recover(part, path) == want > 0, at
                        assert all(np.array_equal(a, b) for a, b in zip(scx.SequenceReader(path), frames))
                    except scx.ScxError:
                        assert want == 0 and not os.path.exists(path)


def test_a_call_inside_a_call_is_refused():
    """As a signal handler makes it. The with block then saves the frames added before."""
    class Interrupted:
        def __init__(self, call):
            self.call = call

        def __array__(self, *_, **__):
            self.call()
            return ui(t=2)

    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "run.scxq")
        for group, name in itertools.product((0, 60), ("finish", "close")):
            try:
                with scx.SequenceWriter(path, group=group) as w:
                    w.add(ui(t=0))
                    w.add(ui(t=1))
                    w.add(Interrupted(getattr(w, name)))
                raise AssertionError("accepted")
            except RuntimeError as e:
                assert "signal handler" in str(e)
            assert [np.array_equal(f, ui(t=t)) for t, f in enumerate(scx.SequenceReader(path))] == [True, True]
            assert os.listdir(d) == ["run.scxq"]
    enc = scx.StreamEncoder()
    enc.encode(ui(t=0))
    try:
        enc.encode(Interrupted(enc.close))
        raise AssertionError("accepted")
    except RuntimeError:
        assert enc.encode(ui(t=1))
    r = scx.SequenceReader(scx._sequence([scx.encode(ui(t=0))], 1))
    copy_out = scx._copy_out
    for inside in (r.close, lambda: r[0]):  # while the pixels are the decoder's own
        scx._copy_out = lambda *a: (inside(), copy_out(*a))[1]
        try:
            r[0]
            raise AssertionError("accepted")
        except RuntimeError:
            pass
        finally:
            scx._copy_out = copy_out
        assert np.array_equal(r[0], ui(t=0))


def test_a_failed_write_loses_nothing():
    frames = [ui(t=t) for t in range(9)]
    want = scx.SequenceWriter(key_interval=4)
    for f in frames:
        want.add(f)
    want = want.finish()
    with tempfile.TemporaryDirectory() as d:
        try:
            scx.SequenceWriter(os.path.join(d, "missing", "run.scxq")).add(frames[0])
            raise AssertionError("a folder that does not exist was found only at the end")
        except FileNotFoundError:
            pass
        path = os.path.join(d, "run.scxq")
        open(path, "wb").write(b"an older file")
        w = scx.SequenceWriter(path, key_interval=4)
        for f in frames:
            w.add(f)
        real = os.replace

        def fail(*_):
            raise OSError("disk full")
        os.replace = fail
        try:
            w.finish()
            raise AssertionError("no error")
        except OSError as e:
            assert "disk full" in str(e)
        finally:
            os.replace = real
        assert open(path, "rb").read() == b"an older file" and sorted(os.listdir(d)) == ["run.scxq", "run.scxq.part"]
        assert w.finish() == want == open(path, "rb").read()  # the same bytes as without a path
        if os.name == "posix":
            os.chmod(path, 0o600)  # a private file stays private
            with scx.SequenceWriter(path) as w:
                w.add(frames[0])
                assert os.stat(path + ".part").st_mode & 0o777 == 0o600
            assert os.stat(path).st_mode & 0o777 == 0o600
        assert os.listdir(d) == ["run.scxq"]
        # finish() failed and close() followed, as in a finally: the frames are still there
        w = scx.SequenceWriter(path)
        w.add(frames[0])
        os.replace = fail
        try:
            w.finish()
        except OSError:
            w.close()
        finally:
            os.replace = real
        assert scx.recover(path + ".part", os.path.join(d, "again.scxq")) == 1
        os.unlink(path + ".part")

        # a frame that did not reach the disk: the ones after it do not refer to it
        class Full:
            def __init__(self, f):
                self.f, self.fail = f, False

            def __getattr__(self, k):
                return getattr(self.f, k)

            def write(self, b):
                return self.f.write(b[:len(b) // 2] if self.fail else b)
        for group in (0, 60):
            w = scx.SequenceWriter(path, group=group)
            w.add(frames[0])
            w._part = Full(w._part)
            w._part.fail = True
            try:
                w.add(frames[1])
                raise AssertionError("no error")
            except OSError:
                pass
            w._part.fail = False
            for f in frames[2:]:
                w.add(f)
            w.finish()
            with scx.SequenceReader(path) as r:
                assert len(r) == 8 and all(np.array_equal(a, b) for a, b in zip(r, frames[:1] + frames[2:]))


def test_large_files_are_not_read_whole():
    """From scx._MAP_FROM bytes on, files are mapped. The results are the same."""
    frames = [ui(t=t) for t in range(9)]
    old = scx._MAP_FROM
    try:
        for args in ({}, {"group": 4}, {"group": 4, "recoverable": True}):
            want = scx.SequenceWriter(key_interval=4, **args)
            for f in frames:
                want.add(f)
            want = want.finish()
            with tempfile.TemporaryDirectory() as d:
                path, again = os.path.join(d, "run.scxq"), os.path.join(d, "again.scxq")
                scx._MAP_FROM = 1
                with scx.SequenceWriter(path, key_interval=4, **args) as w:
                    for f in frames:
                        w.add(f)
                    shutil.copy(path + ".part", again + ".part")
                assert open(path, "rb").read() == want and os.listdir(d).count("run.scxq.part") == 0
                assert scx.recover(again + ".part", again) == 9
                r = scx.SequenceReader(path)
                assert isinstance(r._data, mmap.mmap)
                if os.name == "posix":
                    os.replace(again, path)  # the open file is still the old one
                for k in (8, 0, 3, 4, 7):
                    assert np.array_equal(r[k], frames[k]) and np.array_equal(scx.SequenceReader(path)[k], frames[k])
                r.close()
                if os.name != "posix":
                    os.replace(again, path)  # Windows allows it from here on
                # a map of the caller's own may be closed
                with open(path, "rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as m:
                    r = scx.SequenceReader(m)
                assert np.array_equal(r[5], frames[5])
                # a damaged key interval in a .part file costs no frame
                part = bytearray(open(again + ".part", "rb").read())
                part[4:8] = b"\0\0\0\0"
                open(again + ".part", "wb").write(part)
                assert scx.recover(again + ".part", again) == 9
                scx._MAP_FROM = old
    finally:
        scx._MAP_FROM = old


def test_threads_share_one_object():
    frames = [ui(h=300, w=400, t=t) for t in range(24)]
    for group in (0, 8):
        w = scx.SequenceWriter(key_interval=8, group=group)
        with ThreadPoolExecutor(4) as pool:
            list(pool.map(w.add, frames))
        r = scx.SequenceReader(w.finish())
        order = [k * 7 % 24 for k in range(300)]
        with ThreadPoolExecutor(4) as pool:
            got = list(pool.map(lambda k: r[k].tobytes(), order))
        want = [f.tobytes() for f in r]
        assert sorted(want) == sorted(f.tobytes() for f in frames)
        assert got == [want[k] for k in order]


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
