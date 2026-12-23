"""SCX: fast lossless codec for screenshots and screenshot sequences.

Images are numpy uint8 arrays: (h, w) gray, or (h, w, c) with c = 1 gray, 2 gray+alpha,
3 RGB, 4 RGBA. Decoding returns (h, w) for one channel, (h, w, c) otherwise.

    data = scx.encode(img)                  # one image
    img = scx.decode(data)
    webp = scx.encode_webp(img, level=1)    # standard lossless WebP, fast encoder

    with scx.SequenceWriter("run.scxq") as w:   # screenshots of one size, e.g. an agent run
        for shot in shots:
            w.add(shot)

    r = scx.SequenceReader("run.scxq")
    len(r), r.shape, r[17], r[-1]           # random access
    for frame in r: ...                     # in order

The native library is called through ctypes, which releases the GIL during each call.
"""
from __future__ import annotations

import ctypes as C
import os
import sys
from pathlib import Path
from typing import Iterator, Optional, Union

import numpy as np

__all__ = ["encode", "decode", "info", "encode_webp", "SequenceWriter", "SequenceReader", "StreamEncoder", "ScxError"]
__version__ = "0.3.2"

_OK, _ERR_ARG, _ERR_CORRUPT, _ERR_INTERNAL, _END = 0, 1, 2, 3, 4


class ScxError(Exception):
    """Corrupt or unsupported data, or an internal error."""


def _load() -> C.CDLL:
    name = {"darwin": "libscx.dylib", "win32": "scx.dll"}.get(sys.platform, "libscx.so")
    path = os.environ.get("SCX_LIBRARY") or str(Path(__file__).with_name(name))
    lib = C.CDLL(path)
    u8p, u8pp, szp, u32p = C.POINTER(C.c_uint8), C.POINTER(C.POINTER(C.c_uint8)), C.POINTER(C.c_size_t), C.POINTER(C.c_uint32)
    cu8pp = C.POINTER(C.POINTER(C.c_uint8))  # const uint8_t ** (ctypes has no const)
    sig = {
        "scx_encode_options_default": (_Options, []),
        "scx_encode": (C.c_int, [u8p, C.c_uint32, C.c_uint32, C.c_uint32, C.c_size_t, C.POINTER(_Options), u8pp, szp]),
        "scx_info": (C.c_int, [u8p, C.c_size_t, u32p, u32p, u32p]),
        "scx_webp_encode": (C.c_int, [u8p, C.c_uint32, C.c_uint32, C.c_uint32, C.c_size_t, C.c_uint32, C.c_uint32, u8pp, szp]),
        "scx_decode": (C.c_int, [u8p, C.c_size_t, C.c_uint32, u8pp, szp, u32p, u32p, u32p]),
        "scx_free": (None, [u8p, C.c_size_t]),
        "scx_last_error": (C.c_char_p, []),
        "scx_seq_encoder_new": (C.c_int, [C.c_uint32, C.c_uint32, C.c_uint32, C.c_uint32, C.POINTER(_Options), C.POINTER(C.c_void_p)]),
        "scx_seq_encoder_new_grouped": (C.c_int, [C.c_uint32, C.c_uint32, C.c_uint32, C.c_uint32, C.POINTER(_Options), C.POINTER(C.c_void_p)]),
        "scx_seq_encoder_add": (C.c_int, [C.c_void_p, u8p, C.c_size_t]),
        "scx_seq_encoder_finish": (C.c_int, [C.c_void_p, u8pp, szp]),
        "scx_seq_encoder_free": (None, [C.c_void_p]),
        "scx_seq_decoder_new": (C.c_int, [u8p, C.c_size_t, C.c_uint32, C.POINTER(C.c_void_p), u32p, u32p, u32p, u32p]),
        "scx_seq_decoder_next": (C.c_int, [C.c_void_p, cu8pp, szp]),
        "scx_seq_decoder_frame": (C.c_int, [C.c_void_p, C.c_uint32, cu8pp, szp]),
        "scx_seq_decoder_free": (None, [C.c_void_p]),
        "scx_stream_encoder_new": (C.c_int, [C.c_uint32, C.c_uint32, C.c_uint32, C.c_uint32, C.POINTER(_Options), C.POINTER(C.c_void_p)]),
        "scx_stream_encoder_encode": (C.c_int, [C.c_void_p, u8p, C.c_size_t, C.c_int, cu8pp, szp, C.POINTER(C.c_int)]),
        "scx_stream_encoder_free": (None, [C.c_void_p]),
    }
    for fn, (res, args) in sig.items():
        f = getattr(lib, fn)
        f.restype, f.argtypes = res, args
    return lib


class _Options(C.Structure):
    _fields_ = [("threads", C.c_uint32), ("level", C.c_uint32), ("photo", C.c_uint32)]


_lib = _load()


def _check(rc: int) -> None:
    if rc == _OK:
        return
    msg = (_lib.scx_last_error() or b"").decode("utf-8", "replace")
    if rc == _ERR_ARG:
        raise ValueError(msg)
    raise ScxError(msg if rc != _ERR_INTERNAL else f"internal error (please report): {msg}")


def _options(level: int, threads: int, photo: bool) -> _Options:
    if not 0 <= level <= 9:
        raise ValueError("level must be 0..9")
    o = _lib.scx_encode_options_default()
    o.level, o.threads, o.photo = level, max(1, threads), int(photo)
    return o


def _pixels(img) -> tuple[np.ndarray, int, int, int, int]:
    """(array, width, height, channels, row stride); rows may be padded, pixels must be packed."""
    a = np.asarray(img)
    if a.dtype != np.uint8:
        raise ValueError(f"pixels must be uint8, not {a.dtype}")
    if a.ndim == 2:
        a = a[:, :, None]
    if a.ndim != 3 or not 1 <= a.shape[2] <= 4:
        raise ValueError(f"shape must be (h, w) or (h, w, 1..4), not {np.shape(img)}")
    h, w, ch = a.shape
    if h == 0 or w == 0 or h > 65535 or w > 65535:
        raise ValueError("width and height must be 1..65535")
    if a.strides[2] != 1 or a.strides[1] != ch or a.strides[0] < ch * w:
        a = np.ascontiguousarray(a)
    return a, w, h, ch, a.strides[0] if h > 1 else ch * w  # NumPy lets a single row have any stride


def _ptr(a: np.ndarray):
    return a.ctypes.data_as(C.POINTER(C.c_uint8))


def _take(p, n: int) -> bytes:
    try:
        return C.string_at(p, n)
    finally:
        _lib.scx_free(p, n)


def _copy_out(p, n: int, w: int, h: int, ch: int) -> np.ndarray:
    """A new array holding the n bytes at p (one copy)."""
    if n != w * h * ch:
        raise ScxError("decoded size does not match the header")
    a = np.empty((h, w) if ch == 1 else (h, w, ch), dtype=np.uint8)
    C.memmove(a.ctypes.data, p, n)
    return a


def encode(img, level: int = 5, threads: int = 1, photo: bool = True) -> bytes:
    """Encode one image losslessly. level 0 (fastest) .. 9 (smallest); output does not depend
    on threads."""
    a, w, h, ch, stride = _pixels(img)
    out, n = C.POINTER(C.c_uint8)(), C.c_size_t()
    o = _options(level, threads, photo)
    _check(_lib.scx_encode(_ptr(a), w, h, ch, stride, C.byref(o), C.byref(out), C.byref(n)))
    return _take(out, n.value)


def encode_webp(img, level: int = 1, threads: int = 1) -> bytes:
    """Encode one image as a standard lossless WebP file (any WebP decoder or browser reads it).
    level 0 (fastest) .. 4 (smallest); level 1 is about libwebp's default size at ~3x its speed.
    Width and height at most 16384."""
    if not 0 <= level <= 4:
        raise ValueError("level must be 0..4")
    a, w, h, ch, stride = _pixels(img)
    if w > 16384 or h > 16384:
        raise ValueError("WebP width and height are at most 16384")
    out, n = C.POINTER(C.c_uint8)(), C.c_size_t()
    _check(_lib.scx_webp_encode(_ptr(a), w, h, ch, stride, level, max(1, threads), C.byref(out), C.byref(n)))
    return _take(out, n.value)


def _buf(data) -> tuple[bytes, object]:
    b = bytes(data) if not isinstance(data, bytes) else data
    return b, C.cast(C.c_char_p(b), C.POINTER(C.c_uint8))


def info(data) -> tuple[int, int, int]:
    """(width, height, channels) from an image's header, without decoding."""
    b, p = _buf(data)
    w, h, c = C.c_uint32(), C.c_uint32(), C.c_uint32()
    _check(_lib.scx_info(p, len(b), C.byref(w), C.byref(h), C.byref(c)))
    return w.value, h.value, c.value


def decode(data, threads: int = 1, max_pixels: Optional[int] = 1 << 28) -> np.ndarray:
    """Decode one image. Refuses images over max_pixels (a small file can describe a huge flat
    image); None = no limit."""
    w, h, c = info(data)
    if max_pixels is not None and w * h > max_pixels:
        raise ScxError(f"image {w}x{h} is over max_pixels")
    b, p = _buf(data)
    out, n = C.POINTER(C.c_uint8)(), C.c_size_t()
    dw, dh, dc = C.c_uint32(), C.c_uint32(), C.c_uint32()
    _check(_lib.scx_decode(p, len(b), max(1, threads), C.byref(out), C.byref(n), C.byref(dw), C.byref(dh), C.byref(dc)))
    try:
        return _copy_out(out, n.value, dw.value, dh.value, dc.value)
    finally:
        _lib.scx_free(out, n.value)


class SequenceWriter:
    """Screenshots of one size, each coded against the previous one, with a key frame every
    key_interval frames (bounds random-access cost). Frames are coded as they are added.

    group=N (e.g. 60) is for storing finished runs: N frames are held and coded together, so each
    can copy from all the ones before it. Smaller files, but the group's pixels stay in memory
    (60 frames of 1080p RGB: 373 MB), here and in the reader. key_interval is then not used.

    finish() returns the file's bytes (and writes it to path, if given). As a context manager it
    finishes on a clean exit and discards on an exception."""

    def __init__(self, path: Union[str, os.PathLike, None] = None, key_interval: int = 60, level: int = 5, threads: int = 1, photo: bool = True, group: int = 0):
        if key_interval < 1:
            raise ValueError("key_interval must be >= 1")
        if group < 0:
            raise ValueError("group must be >= 0")
        self.path, self.key_interval, self.group = path, key_interval, group
        self._opt = _options(level, threads, photo)
        self._enc = C.c_void_p()
        self.shape: Optional[tuple] = None
        self.frames = 0
        self._done = False

    def add(self, img) -> None:
        if self._done:
            raise ValueError("sequence already finished")
        a, w, h, ch, stride = _pixels(img)
        if self.shape is None:
            new, every = (_lib.scx_seq_encoder_new_grouped, self.group) if self.group else (_lib.scx_seq_encoder_new, self.key_interval)
            _check(new(w, h, ch, every, C.byref(self._opt), C.byref(self._enc)))
            self.shape = np.shape(img)
        elif (h, w, ch) != (self.shape[0], self.shape[1], 1 if len(self.shape) == 2 else self.shape[2]):
            raise ValueError(f"frame shape {np.shape(img)} differs from the sequence's {self.shape}")
        _check(_lib.scx_seq_encoder_add(self._enc, _ptr(a), stride))
        self.frames += 1

    def finish(self) -> bytes:
        if self._done:
            raise ValueError("sequence already finished")
        if self.shape is None:
            raise ValueError("no frames added")
        self._done = True
        out, n = C.POINTER(C.c_uint8)(), C.c_size_t()
        enc, self._enc = self._enc, C.c_void_p()
        _check(_lib.scx_seq_encoder_finish(enc, C.byref(out), C.byref(n)))
        data = _take(out, n.value)
        if self.path is not None:
            Path(self.path).write_bytes(data)
        return data

    def close(self) -> None:
        """Discard without writing."""
        self._done = True
        if self._enc:
            _lib.scx_seq_encoder_free(self._enc)
            self._enc = C.c_void_p()

    def __enter__(self):
        return self

    def __exit__(self, exc_type, *_):
        if exc_type is None and not self._done and self.shape is not None:
            self.finish()
        else:
            self.close()

    def __del__(self):
        try:
            self.close()
        except Exception:
            pass


class SequenceReader:
    """Frames of an SCXQ sequence (bytes or a file path). r[k] decodes frame k (from the nearest
    key frame, or on from the last frame read when that is closer); iterating decodes in order.
    A file written with group=N decodes a whole group at once and keeps it. Frames are returned as
    new arrays. max_pixels limits what is decoded at once: a frame, or a group."""

    def __init__(self, source: Union[bytes, bytearray, memoryview, str, os.PathLike], threads: int = 1, max_pixels: Optional[int] = 1 << 28):
        data = Path(source).read_bytes() if isinstance(source, (str, os.PathLike)) else source
        self._data, p = _buf(data)  # kept alive: the decoder reads from it
        self._dec = C.c_void_p()
        n, w, h, c = C.c_uint32(), C.c_uint32(), C.c_uint32(), C.c_uint32()
        _check(_lib.scx_seq_decoder_new(p, len(self._data), max(1, threads), C.byref(self._dec), C.byref(n), C.byref(w), C.byref(h), C.byref(c)))
        self._n, self._dims = n.value, (w.value, h.value, c.value)
        at_once = min(self._n, int.from_bytes(self._data[8:12], "little")) if bytes(self._data[:4]) == b"SCXG" else 1
        if max_pixels is not None and self._n and w.value * h.value * at_once > max_pixels:
            self.close()
            raise ScxError(f"{at_once} x {w.value}x{h.value} pixels at once are over max_pixels")

    @property
    def shape(self) -> tuple:
        """Shape of each frame: (h, w) or (h, w, c)."""
        w, h, c = self._dims
        return (h, w) if c == 1 else (h, w, c)

    def __len__(self) -> int:
        return self._n

    def _get(self, rc: int, p, n) -> np.ndarray:
        _check(rc)
        w, h, c = self._dims
        return _copy_out(p, n.value, w, h, c)

    def __getitem__(self, k: int) -> np.ndarray:
        if not isinstance(k, (int, np.integer)):
            raise TypeError("frame index must be an integer")
        if k < 0:
            k += self._n
        if not 0 <= k < self._n:
            raise IndexError("frame index out of range")
        p, n = C.POINTER(C.c_uint8)(), C.c_size_t()
        return self._get(_lib.scx_seq_decoder_frame(self._dec, int(k), C.byref(p), C.byref(n)), p, n)

    def __iter__(self) -> Iterator[np.ndarray]:
        # r[k] after r[k - 1] continues from it, so this decodes each frame once, and a lookup of
        # another frame inside the loop cannot shift what the loop yields
        for k in range(self._n):
            yield self[k]

    def close(self) -> None:
        if self._dec:
            _lib.scx_seq_decoder_free(self._dec)
            self._dec = C.c_void_p()

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()

    def __del__(self):
        try:
            self.close()
        except Exception:
            pass


class StreamEncoder:
    """Live stream: encode(frame) returns that frame coded against the previous one (bytes to send
    now); nothing else is kept. A key frame comes every key_interval frames, or when
    encode(frame, key=True) asks for one (a viewer joined, or dropped frames). Receivers decode the
    frames in order (scx-wasm in browsers)."""

    def __init__(self, key_interval: int = 60, level: int = 5, threads: int = 1, photo: bool = True):
        if key_interval < 1:
            raise ValueError("key_interval must be >= 1")
        self.key_interval = key_interval
        self._opt = _options(level, threads, photo)
        self._enc = C.c_void_p()
        self.shape: Optional[tuple] = None
        self.last_was_key = False

    def encode(self, img, key: bool = False) -> bytes:
        a, w, h, ch, stride = _pixels(img)
        if self.shape is None:
            _check(_lib.scx_stream_encoder_new(w, h, ch, self.key_interval, C.byref(self._opt), C.byref(self._enc)))
            self.shape = np.shape(img)
        elif (h, w, ch) != (self.shape[0], self.shape[1], 1 if len(self.shape) == 2 else self.shape[2]):
            raise ValueError(f"frame shape {np.shape(img)} differs from the stream's {self.shape}")
        p, n, k = C.POINTER(C.c_uint8)(), C.c_size_t(), C.c_int()
        _check(_lib.scx_stream_encoder_encode(self._enc, _ptr(a), stride, int(key), C.byref(p), C.byref(n), C.byref(k)))
        self.last_was_key = bool(k.value)
        return C.string_at(p, n.value)

    def close(self) -> None:
        if self._enc:
            _lib.scx_stream_encoder_free(self._enc)
            self._enc = C.c_void_p()

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()

    def __del__(self):
        try:
            self.close()
        except Exception:
            pass
