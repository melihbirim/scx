"""Pillow plugin for SCX. Importing this module registers the formats:

    import scx.pillow
    from PIL import Image

    Image.open("shot.png").save("shot.scx")            # lossless; level=0..9, threads=N
    im = Image.open("shot.scx")                         # L, LA, RGB or RGBA

    first.save("run.scxq", save_all=True, append_images=rest, key_interval=60)  # or group=60
    seq = Image.open("run.scxq")                        # one frame per screenshot
    seq.n_frames; seq.seek(17); seq.load()

    im.save("shot.webp", format="SCXWEBP", level=1)    # standard lossless WebP, fast encoder

Modes "1" and "P"/"PA" are written as L or RGB(A) (same pixel values); modes SCX cannot hold
losslessly (16-bit, float, CMYK, ...) are refused rather than converted. Pillow's
decompression-bomb limit (Image.MAX_IMAGE_PIXELS) applies as for any format. Set
scx.pillow.DECODE_THREADS to decode with more threads.
"""
from __future__ import annotations

import numpy as np
from PIL import Image, ImageFile, ImageSequence

from . import ScxError, SequenceReader, SequenceWriter, decode, encode, encode_webp, info

__all__ = ["DECODE_THREADS", "WEBP_FORMAT", "register"]

WEBP_FORMAT = "SCXWEBP"

DECODE_THREADS = 1

_MODE = {1: "L", 2: "LA", 3: "RGB", 4: "RGBA"}
_HEADER = 13  # "SCX7" | u32 width | u32 height | u8 channels
_SEQ_HEADER = 12  # "SCXQ" | u32 frames | u32 key_interval


def _tile(name: str, size, args):
    t = getattr(ImageFile, "_Tile", None)  # Pillow >= 11
    return t(name, (0, 0) + size, 0, args) if t else (name, (0, 0) + size, 0, args)


def _set_pixels(decoder, a: np.ndarray) -> None:
    w, h = decoder.state.xsize, decoder.state.ysize
    if a.shape[:2] != (h, w):
        raise ScxError("decoded size does not match the header")
    decoder.set_as_raw(memoryview(np.ascontiguousarray(a)).cast("B"))


class ScxDecoder(ImageFile.PyDecoder):
    _pulls_fd = True

    def decode(self, buffer):
        _set_pixels(self, decode(self.fd.read(), threads=DECODE_THREADS, max_pixels=None))
        return -1, 0


class ScxqDecoder(ImageFile.PyDecoder):
    _pulls_fd = True

    def decode(self, buffer):
        reader, frame = self.args
        _set_pixels(self, reader[frame])
        return -1, 0


class ScxImageFile(ImageFile.ImageFile):
    format = "SCX"
    format_description = "SCX lossless screenshot image"

    def _open(self):
        head = self.fp.read(_HEADER)
        try:
            w, h, c = info(head)
        except ScxError as e:
            raise SyntaxError(f"not an SCX image: {e}") from None
        self._mode = _MODE[c]
        self._size = (w, h)
        self.tile = [_tile("scx", self.size, ())]


class ScxqImageFile(ImageFile.ImageFile):
    format = "SCXQ"
    format_description = "SCX lossless screenshot sequence"
    _close_exclusive_fp_after_loading = False

    def _open(self):
        if not _accept_scxq(self.fp.read(4)):
            raise SyntaxError("not an SCX sequence")
        self.fp.seek(0)
        try:
            self._reader = SequenceReader(self.fp.read(), threads=DECODE_THREADS, max_pixels=None)
        except ScxError as e:
            raise SyntaxError(f"bad SCX sequence: {e}") from None
        if len(self._reader) == 0:
            raise SyntaxError("SCX sequence has no frames")
        shape = self._reader.shape
        self._mode = _MODE[1 if len(shape) == 2 else shape[2]]
        self._size = (shape[1], shape[0])
        self.n_frames = len(self._reader)
        self.is_animated = self.n_frames > 1
        self._frame = 0
        self._fp = self.fp  # load() drops self.fp; seek() puts it back (as Pillow's GIF plugin)
        self.tile = [_tile("scxq", self.size, (self._reader, 0))]

    def seek(self, frame):
        if not self._seek_check(frame):
            return
        self._frame = frame
        self.fp = self._fp
        self.tile = [_tile("scxq", self.size, (self._reader, frame))]

    def tell(self):
        return self._frame


def _accept_scx(prefix: bytes) -> bool:
    return prefix[:4] == b"SCX7"


def _accept_scxq(prefix: bytes) -> bool:
    return prefix[:4] in (b"SCXQ", b"SCXG", b"SCXA")


def _pixels(im: Image.Image) -> np.ndarray:
    """The image as a uint8 array SCX can hold, with the same pixel values."""
    if "transparency" in im.info and im.mode in ("1", "L", "P", "RGB"):  # one see-through colour or palette entry
        im = im.convert("RGBA")
    mode = im.mode
    if mode == "1":
        im = im.convert("L")
    elif mode == "P":
        im = im.convert("RGB")
    elif mode == "PA":
        im = im.convert("RGBA")
    elif mode not in ("L", "LA", "RGB", "RGBA"):
        raise OSError(f"cannot write mode {mode} as SCX losslessly")
    return np.asarray(im)


def _options(im: Image.Image) -> dict:
    e = im.encoderinfo
    return {"level": int(e.get("level", 5)), "threads": int(e.get("threads", 1)), "photo": bool(e.get("photo", True))}


def _save(im, fp, filename):
    fp.write(encode(_pixels(im), **_options(im)))


def _frames(im):
    for frame in ImageSequence.Iterator(im):
        yield frame
    for extra in im.encoderinfo.get("append_images", []):
        for frame in ImageSequence.Iterator(extra):
            yield frame


def _save_seq(im, fp, filename, frames):
    opt = _options(im)
    w = SequenceWriter(None, key_interval=int(im.encoderinfo.get("key_interval", 60)), group=int(im.encoderinfo.get("group", 0)), **opt)
    try:
        for frame in frames:
            w.add(_pixels(frame))
        fp.write(w.finish())
    finally:
        w.close()


def _save_webp(im, fp, filename):
    e = im.encoderinfo
    fp.write(encode_webp(_pixels(im), level=int(e.get("level", 1)), threads=int(e.get("threads", 1))))


def _save_scxq(im, fp, filename):
    _save_seq(im, fp, filename, [im])


def _save_all_scxq(im, fp, filename):
    _save_seq(im, fp, filename, _frames(im))


def register() -> None:
    """Register .scx and .scxq with Pillow (done on import; safe to call again)."""
    Image.register_open(ScxImageFile.format, ScxImageFile, _accept_scx)
    Image.register_save(ScxImageFile.format, _save)
    Image.register_extension(ScxImageFile.format, ".scx")
    Image.register_mime(ScxImageFile.format, "image/x-scx")
    Image.register_decoder("scx", ScxDecoder)

    Image.register_open(ScxqImageFile.format, ScxqImageFile, _accept_scxq)
    Image.register_save(ScxqImageFile.format, _save_scxq)
    Image.register_save_all(ScxqImageFile.format, _save_all_scxq)
    Image.register_extension(ScxqImageFile.format, ".scxq")
    Image.register_mime(ScxqImageFile.format, "image/x-scx-sequence")
    Image.register_decoder("scxq", ScxqDecoder)

    # save-only: standard lossless WebP through the fast encoder (.webp files still open and
    # save with Pillow's own WebP plugin unless format="SCXWEBP" is given)
    Image.register_save(WEBP_FORMAT, _save_webp)


register()
