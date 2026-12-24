"""Pillow plugin tests (skipped without Pillow)."""
import io

import numpy as np
import pytest

PIL = pytest.importorskip("PIL")
from PIL import Image  # noqa: E402

import scx  # noqa: E402
import scx.pillow  # noqa: E402,F401


def shot(h=70, w=110, t=0):
    y, x = np.mgrid[0:h, 0:w]
    img = np.repeat(np.where((x // 7 + y // 5) % 4 == 0, 40, 235).astype(np.uint8)[:, :, None], 4, axis=2)
    img[10:30, 5 + 4 * t:35 + 4 * t] = (200, 30 + t * 20, 90, 255)
    img[:, :, 3] = np.where(x > 100, 128, 255)
    return img


def roundtrip(im, fmt="SCX", **kw):
    buf = io.BytesIO()
    im.save(buf, format=fmt, **kw)
    buf.seek(0)
    return buf, Image.open(buf)


def test_modes_roundtrip():
    rgba = Image.fromarray(shot(), "RGBA")
    for mode in ("L", "LA", "RGB", "RGBA"):
        im = rgba.convert(mode)
        buf, out = roundtrip(im, level=3, threads=2)
        assert out.format == "SCX" and out.mode == mode and out.size == im.size
        assert np.array_equal(np.asarray(out), np.asarray(im))
        assert buf.getvalue()[:4] == b"SCX7"


def test_palette_and_bilevel_keep_pixels():
    rgb = Image.fromarray(shot()[:, :, :3], "RGB")
    p = rgb.quantize(16)
    _, out = roundtrip(p)
    assert out.mode == "RGB" and np.array_equal(np.asarray(out), np.asarray(p.convert("RGB")))
    p.info["transparency"] = 0
    _, out = roundtrip(p)
    assert out.mode == "RGBA" and np.array_equal(np.asarray(out), np.asarray(p.convert("RGBA")))
    # given to scx itself, a palette image would come out as an array of palette numbers
    for add in (scx.encode, scx.encode_webp, scx.SequenceWriter().add, scx.StreamEncoder().encode):
        with pytest.raises(ValueError, match="palette"):
            add(p)
    bw = rgb.convert("1")
    _, out = roundtrip(bw)
    assert out.mode == "L" and np.array_equal(np.asarray(out), np.asarray(bw.convert("L")))


def test_refuses_lossy_modes():
    with pytest.raises(OSError):
        roundtrip(Image.new("I;16", (8, 8)))
    with pytest.raises(OSError):
        roundtrip(Image.new("CMYK", (8, 8)))


def test_files_and_extension(tmp_path):
    im = Image.fromarray(shot(), "RGBA")
    path = tmp_path / "a.scx"
    im.save(path)
    with Image.open(path) as out:
        assert out.format == "SCX"
        assert np.array_equal(np.asarray(out), np.asarray(im))
    assert scx.decode(path.read_bytes()).shape == (70, 110, 4)
    # identified by content, not the name
    other = tmp_path / "a.bin"
    other.write_bytes(path.read_bytes())
    with Image.open(other) as out:
        assert out.format == "SCX" and out.size == (110, 70)


def test_sequence(tmp_path):
    frames = [Image.fromarray(shot(t=t)[:, :, :3], "RGB") for t in range(7)]
    path = tmp_path / "run.scxq"
    frames[0].save(path, save_all=True, append_images=frames[1:], key_interval=3)
    with Image.open(path) as seq:
        assert seq.format == "SCXQ" and seq.n_frames == 7 and seq.is_animated
        for k in (0, 1, 5, 2, 6):
            seq.seek(k)
            assert seq.tell() == k
            assert np.array_equal(np.asarray(seq), np.asarray(frames[k]))
        with pytest.raises(EOFError):
            seq.seek(7)
    assert len(scx.SequenceReader(path)) == 7
    # a sequence re-saved frame by frame stays the same pixels
    with Image.open(path) as seq:
        again = tmp_path / "again.scxq"
        seq.save(again, save_all=True)
    with Image.open(again) as seq2:
        assert seq2.n_frames == 7
        seq2.seek(4)
        assert np.array_equal(np.asarray(seq2), np.asarray(frames[4]))


def test_sequence_group(tmp_path):
    frames = [Image.fromarray(np.roll(np.arange(90 * 70 * 3).reshape(70, 90, 3) // 40 % 256, 5 * t, 0).astype(np.uint8)) for t in range(9)]
    path = tmp_path / "g.scxq"
    frames[0].save(path, save_all=True, append_images=frames[1:], group=4)
    assert path.read_bytes()[:4] == b"SCXG"
    with Image.open(path) as im:
        assert (im.format, im.n_frames, im.size) == ("SCXQ", 9, (90, 70))
        for k in (0, 8, 3, 4):
            im.seek(k)
            assert np.array_equal(np.asarray(im), np.asarray(frames[k]))


def test_sequence_sizes_must_match(tmp_path):
    a = Image.new("RGB", (10, 10))
    with pytest.raises(ValueError):
        a.save(tmp_path / "x.scxq", save_all=True, append_images=[Image.new("RGB", (11, 10))])


def test_corrupt_and_bomb():
    buf = io.BytesIO()
    Image.fromarray(shot(), "RGBA").save(buf, format="SCX")
    d = bytearray(buf.getvalue())
    d[len(d) // 2] ^= 1
    with Image.open(io.BytesIO(bytes(d))) as im:
        with pytest.raises(scx.ScxError):
            im.load()
    with pytest.raises(Image.UnidentifiedImageError):
        Image.open(io.BytesIO(b"SCX7" + b"\0" * 20))
    huge = bytearray(d[:13])
    huge[4:12] = (60000).to_bytes(4, "little") * 2
    old = Image.MAX_IMAGE_PIXELS
    Image.MAX_IMAGE_PIXELS = 10**6
    try:
        with pytest.raises(Image.DecompressionBombError):
            Image.open(io.BytesIO(bytes(huge)))
    finally:
        Image.MAX_IMAGE_PIXELS = old


def test_save_scxwebp():
    from PIL import features
    if not features.check("webp"):
        import pytest
        pytest.skip("Pillow without WebP")
    import io
    im = Image.new("RGB", (64, 40), (250, 250, 250))
    im.paste((20, 90, 200), (5, 5, 30, 20))
    buf = io.BytesIO()
    im.save(buf, format="SCXWEBP", level=2)
    buf.seek(0)
    back = Image.open(buf)
    assert back.format == "WEBP"
    assert np.array_equal(np.asarray(back.convert("RGB")), np.asarray(im))


@pytest.mark.parametrize("fmt", ["SCX", "SCXQ", "SCXWEBP"])
@pytest.mark.parametrize("mode, color", [("RGB", (40, 40, 40)), ("L", 40), ("1", 0)])
def test_transparent_color_of_a_png_is_kept(fmt, mode, color):
    b = io.BytesIO()
    Image.fromarray(shot()[:, :, :3], "RGB").convert(mode).save(b, "PNG", transparency=color)
    im = Image.open(b)
    assert "transparency" in im.info
    want = np.asarray(im.convert("RGBA"))
    assert want[:, :, 3].min() == 0
    assert np.array_equal(np.asarray(roundtrip(im, fmt)[1].convert("RGBA")), want)


def test_16_bit_gray_with_a_transparent_color_is_refused():
    b = io.BytesIO()
    Image.fromarray(np.arange(64, dtype=np.uint16).reshape(8, 8) * 1000).save(b, "PNG", transparency=1000)
    im = Image.open(b)
    assert im.mode == "I;16" and "transparency" in im.info
    with pytest.raises(OSError):
        im.save(io.BytesIO(), "SCX")
