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

The native library is called through ctypes, which releases the GIL during each call. One object can
be used from several threads; its calls then run one at a time. A signal handler that comes in the middle of
a call can't use the same object: raise or call sys.exit() there, and a with block saves the run.
"""
from __future__ import annotations

import ctypes as C
import enum
import errno
import functools
import itertools
import json
import mmap
import os
import shutil
import struct
import sys
import tempfile
import threading
from pathlib import Path
from typing import Iterable, Iterator, NamedTuple, Optional, Union

import numpy as np

__all__ = ["encode", "decode", "info", "encode_webp", "encode_rgb_batch", "SequenceWriter", "SequenceReader", "StreamEncoder", "PacketEncoder", "PacketDecoder", "PacketStatus", "PacketInfo", "packet_info", "recover", "recover_archive", "ScxError"]
__version__ = "0.6.0"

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
        "scx_seq_encoder_finish_archive": (C.c_int, [C.c_void_p, u8pp, szp]),
        "scx_seq_encoder_take_group": (C.c_int, [C.c_void_p, u8pp, szp]),
        "scx_seq_encoder_free": (None, [C.c_void_p]),
        "scx_seq_decoder_new": (C.c_int, [u8p, C.c_size_t, C.c_uint32, C.POINTER(C.c_void_p), u32p, u32p, u32p, u32p]),
        "scx_seq_decoder_next": (C.c_int, [C.c_void_p, cu8pp, szp]),
        "scx_seq_decoder_frame": (C.c_int, [C.c_void_p, C.c_uint32, cu8pp, szp]),
        "scx_seq_decoder_span": (C.c_int, [C.c_void_p, C.c_uint32, u32p, u32p, C.POINTER(C.c_int)]),
        "scx_seq_decoder_free": (None, [C.c_void_p]),
        "scx_recover": (C.c_int, [u8p, C.c_size_t, C.c_uint32, C.c_size_t, u8pp, szp, u8pp, szp]),
        "scx_stream_encoder_new": (C.c_int, [C.c_uint32, C.c_uint32, C.c_uint32, C.c_uint32, C.POINTER(_Options), C.POINTER(C.c_void_p)]),
        "scx_stream_encoder_encode": (C.c_int, [C.c_void_p, u8p, C.c_size_t, C.c_int, cu8pp, szp, C.POINTER(C.c_int)]),
        "scx_stream_encoder_free": (None, [C.c_void_p]),
        "scx_rgb_batch": (C.c_int, [cu8pp, C.c_uint32, C.c_uint32, C.c_uint32, C.c_uint32, C.POINTER(_Options), u8pp, szp]),
        "scx_seq_decoder_take_group": (C.c_int, [C.c_void_p, C.c_uint32, u8pp, szp]),
        "scx_packet_info": (C.c_int, [u8p, C.c_size_t, C.POINTER(_PacketInfo)]),
        "scx_packet_encoder_new": (C.c_int, [C.c_uint64, C.c_uint32, C.POINTER(_Options), C.POINTER(C.c_void_p)]),
        "scx_packet_encoder_encode": (C.c_int, [C.c_void_p, u8p, C.c_uint32, C.c_uint32, C.c_uint32, C.c_size_t, C.c_int, cu8pp, szp, C.POINTER(C.c_int)]),
        "scx_packet_encoder_free": (None, [C.c_void_p]),
        "scx_packet_decoder_new": (C.c_int, [C.c_uint64, C.c_uint32, C.POINTER(C.c_void_p)]),
        "scx_packet_decoder_pin": (None, [C.c_void_p, C.c_uint64]),
        "scx_packet_decoder_push": (C.c_int, [C.c_void_p, u8p, C.c_size_t]),
        "scx_packet_decoder_frame": (C.c_int, [C.c_void_p, cu8pp, szp, C.POINTER(_PacketInfo)]),
        "scx_packet_decoder_needs_keyframe": (C.c_int, [C.c_void_p]),
        "scx_packet_decoder_reset": (None, [C.c_void_p]),
        "scx_packet_decoder_free": (None, [C.c_void_p]),
    }
    for fn, (res, args) in sig.items():
        f = getattr(lib, fn)
        f.restype, f.argtypes = res, args
    return lib


class _Options(C.Structure):
    _fields_ = [("threads", C.c_uint32), ("level", C.c_uint32), ("photo", C.c_uint32)]


class _PacketInfo(C.Structure):
    _fields_ = [("stream_id", C.c_uint64), ("seq", C.c_uint64), ("ref_seq", C.c_uint64), ("width", C.c_uint32), ("height", C.c_uint32),
                ("channels", C.c_uint32), ("key", C.c_uint32), ("payload_len", C.c_uint32)]


_lib = _load()


def _one_at_a_time(method):
    """Calls of other threads wait. A call inside a call, made by a signal handler, would wait for
    itself, or free or change the memory the outer call is reading: it is refused."""
    @functools.wraps(method)
    def call(self, *args, **kw):
        with self._lock:
            if self._busy:
                raise RuntimeError(f"{method.__name__}() inside another call on the same object: in a signal handler, raise or exit")
            self._busy = True
            try:
                return method(self, *args, **kw)
            finally:
                self._busy = False
    return call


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
    if getattr(img, "mode", None) in ("P", "PA"):  # a Pillow image: NumPy would give palette numbers, not colours
        raise ValueError('palette image: pass img.convert("RGB")')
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


def _buf(data) -> tuple[Union[bytes, mmap.mmap], object]:
    if isinstance(data, mmap.mmap):
        return data, _ptr(np.frombuffer(data, np.uint8))
    b = bytes(data) if not isinstance(data, bytes) else data
    return b, C.cast(C.c_char_p(b), C.POINTER(C.c_uint8))


_MAP_FROM = 1 << 26  # bytes; a mapped file stays open, so many small ones could reach the system's limit


def _contents(f, size: Optional[int] = None) -> Union[bytes, mmap.mmap]:
    """An open file's bytes, or the first `size` of them. A large file is mapped: only the parts that are used take
    memory, and the system can take that back."""
    n = os.fstat(f.fileno()).st_size
    n = n if size is None else min(n, size)
    if n >= _MAP_FROM:
        try:
            return mmap.mmap(f.fileno(), n, access=mmap.ACCESS_READ)
        except (OSError, ValueError):
            pass  # not every file system can
    data = f.read()  # one read(n) stops at 2 GB
    return data if size is None else data[:size]


def _source(source) -> Union[bytes, bytearray, memoryview, mmap.mmap]:
    if not isinstance(source, (str, os.PathLike)):
        return bytes(source) if isinstance(source, mmap.mmap) else source  # the caller may close its map
    with open(source, "rb") as f:
        return _contents(f)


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


_PART = b"SCXP"  # a .part file: "SCXP" | u32 key_interval | (u32 length, coded frame) for each frame


def _parts(coded: list, key_interval: int) -> list:
    """The pieces of an SCXQ file of these coded frames."""
    return [b"SCXQ", struct.pack(f"<{2 + len(coded)}I", len(coded), key_interval, *map(len, coded)), *coded]


def _sequence(coded: list, key_interval: int) -> bytes:
    return b"".join(_parts(coded, key_interval))


def _part_frames(data) -> tuple[list, int]:
    """The coded frames in a .part file (views of data), up to the first that is not whole, and its key_interval."""
    if data[:4] != _PART or len(data) < 8:
        raise ScxError("not a .part file of a SequenceWriter")
    data = memoryview(data)
    coded, pos = [], 8
    while pos + 4 <= len(data):
        end = pos + 4 + int.from_bytes(data[pos:pos + 4], "little")
        try:
            if end > len(data) or info(data[pos + 4:end]) != info(coded[0] if coded else data[pos + 4:end]):
                break
        except ScxError:
            break
        coded.append(data[pos + 4:end])
        pos = end
    return coded, int.from_bytes(data[4:8], "little")


def _decoded(coded: list) -> Iterator[np.ndarray]:
    """The frames of a .part file, decoded from one key frame to the next with only those coded frames in memory."""
    keys = [k for k, f in enumerate(coded) if k == 0 or not f[16] & 1]  # bit 0: made from the frame before
    for a, b in zip(keys, keys[1:] + [len(coded)]):
        with SequenceReader(_sequence(coded[a:b], b - a), max_pixels=None) as r:
            yield from r


def _write_file(path: str, parts: Iterable, tmp: str) -> None:
    """path holds all of the parts, or on an error what it held before."""
    try:
        with open(tmp, "wb") as f:
            if os.path.exists(path):
                shutil.copymode(path, tmp)
            f.writelines(parts)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, path)
    except BaseException:
        Path(tmp).unlink(missing_ok=True)
        raise


def recover(part: Union[str, os.PathLike], path: Union[str, os.PathLike]) -> int:
    """Make a sequence file at path from the .part file of a SequenceWriter that was killed. Returns
    the number of frames: every one whose add() had returned. The .part file is left as it is."""
    if os.path.exists(path):
        raise FileExistsError(errno.EEXIST, "already there", os.fspath(path))
    coded, key_interval = _part_frames(_source(part))
    n = 0
    try:
        for _ in _decoded(coded):
            n += 1
    except ScxError:
        pass  # damaged from here on
    if n == 0:
        raise ScxError("no whole frame in the .part file")
    _write_file(os.fspath(path), _parts(coded[:n], key_interval), os.fspath(path) + ".tmp")
    return n


def _recover(data, threads: int = 1, max_pixels: Optional[int] = 1 << 28) -> tuple[dict, bytes]:
    """(report, new archive); the archive is b"" when nothing could be saved."""
    b, p = _buf(data)
    report, n, new, m = C.POINTER(C.c_uint8)(), C.c_size_t(), C.POINTER(C.c_uint8)(), C.c_size_t()
    limit = C.c_size_t(-1).value if max_pixels is None else max(1, max_pixels)
    _check(_lib.scx_recover(p, len(b), max(1, threads), limit, C.byref(report), C.byref(n), C.byref(new), C.byref(m)))
    new = _take(new, m.value) if new else b""
    r = json.loads(_take(report, n.value))
    if r["archive"] is None and b[:4] in (_PART, b"SCXQ", b"SCXG", b"SCX7"):
        raise ScxError("a .part file: scx.recover(part, path) makes a sequence of it" if b[:4] == _PART else
                       "not written with recoverable=True: nothing in this file says which frames a damaged part had")
    return r, new


def _write_new(path, data: bytes) -> None:
    """Never over a file that is there."""
    with open(path, "xb") as f:
        try:
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
        except BaseException:
            f.close()
            os.unlink(path)
            raise


def recover_archive(source: Union[bytes, bytearray, memoryview, str, os.PathLike], path: Union[str, os.PathLike, None] = None, threads: int = 1, max_pixels: Optional[int] = 1 << 28) -> dict:
    """Save the intact groups of an archive (SequenceWriter with recoverable=True) that is damaged, cut short or was
    not written to its end. Returns a report (what json.loads gives; see README): recovered_frames,
    recovery_percent, missing_frames, recovered_groups, damage, ...

    With a path, the intact groups go to a new archive there. Frames keep their numbers: a missing frame is
    listed in SequenceReader.missing, and reading it is an error. The source is only read, and an existing file is never
    replaced. Groups over max_pixels are not decoded and count as missing (None = no limit)."""
    report, new = _recover(_source(source), threads, max_pixels)
    if path is not None:
        if not new:
            raise ScxError("no group could be recovered")
        _write_new(path, new)
    return report


class SequenceWriter:
    """Screenshots of one size, each coded against the previous one, with a key frame every
    key_interval frames (bounds random-access cost). Frames are coded as they are added, and each is
    decoded again and compared.

    With a path, every frame is in path + ".part" when add() returns. finish() makes the file from it,
    in one step, and removes it: a file that was at path is replaced. After a kill (not a power cut),
    recover("run.scxq.part", "run.scxq") saves every frame; then delete the .part file, because while
    it is there the next run writes run.scxq.2.part.

    group=N (e.g. 60) is for storing finished runs: N frames are held and coded together, so each
    can copy from all the ones before it. Smaller files, but the group's pixels stay in memory
    (60 frames of 1080p RGB: 373 MB), here and in the reader. key_interval is then not used. With a
    path, the .part file is coded at level 0 and the groups are coded from it in finish(). Groups of
    RGB desktops come out the same at levels 1 to 9, and use one thread.

    recoverable=True (with group) writes an archive: when a part of the file is damaged later, recover_archive()
    saves every group outside that part. A damaged group is lost whole, so a run of fewer than N frames needs a
    smaller group to gain from it. Versions up to 0.5.1 cannot read these files.

    finish() returns the file's bytes (and writes it to path, if given). As a context manager it
    finishes on exit, also when the block raised: a failed run is the one to keep. close() discards."""

    def __init__(self, path: Union[str, os.PathLike, None] = None, key_interval: int = 60, level: int = 5, threads: int = 1, photo: bool = True, group: int = 0, recoverable: bool = False):
        self._lock, self._busy = threading.RLock(), False
        self._enc = C.c_void_p()
        self._part = None  # with a path: the open .part file, the encoder of its frames and where each ends
        self._live: Optional[StreamEncoder] = None
        self._ends: list = []
        self._broken = False  # the encoder has seen a frame that is not in the .part file
        self._keep = False  # close() leaves the .part file
        self._folder = None  # set: groups go to a temporary file there as they are coded, and _pieces() gives the file
        self._stored = None  # that file, and the size of each group in it
        self._sizes: list = []
        self._done = False
        if key_interval < 1:
            raise ValueError("key_interval must be >= 1")
        if group < 0:
            raise ValueError("group must be >= 0")
        if recoverable and not group:
            raise ValueError("recoverable=True needs group=N")
        self.path, self.key_interval, self.group, self.recoverable = path, min(key_interval, 2**32 - 1), group, recoverable
        self._opt = _options(level, threads, photo)
        self._args = {"level": level, "threads": threads, "photo": photo}
        self.shape: Optional[tuple] = None
        self.frames = 0

    @_one_at_a_time
    def add(self, img) -> None:
        if self._done:
            raise ValueError("sequence already finished")
        a, w, h, ch, stride = _pixels(img)
        if self.shape is not None and (h, w, ch) != (self.shape[0], self.shape[1], 1 if len(self.shape) == 2 else self.shape[2]):
            raise ValueError(f"frame shape {np.shape(img)} differs from the sequence's {self.shape}")
        if self.path is not None:
            self._append(a)
        else:
            if not self._enc:
                new, every = (_lib.scx_seq_encoder_new_grouped, self.group) if self.group else (_lib.scx_seq_encoder_new, self.key_interval)
                _check(new(w, h, ch, every, C.byref(self._opt), C.byref(self._enc)))
            _check(_lib.scx_seq_encoder_add(self._enc, _ptr(a), stride))
            if self._folder is not None:
                self._store_group()
        if self.shape is None:
            self.shape = np.shape(img)
        self.frames = len(self._ends) or self.frames + 1

    def _append(self, a: np.ndarray) -> None:
        """Code a frame and put it at the end of the .part file."""
        if self._part is None:
            self._live = StreamEncoder(self.key_interval, **{**self._args, "level": 0} if self.group else self._args)
            self._target = os.path.realpath(self.path)
            for n in itertools.count(1):  # never over the .part file of another run
                try:
                    self._part = open(self._target + (".part" if n == 1 else f".{n}.part"), "x+b", buffering=0)
                    break
                except FileExistsError:
                    pass
            if os.path.exists(self._target):
                shutil.copymode(self._target, self._part.name)
        # readers look for a key frame every key_interval frames; and nothing may refer to a frame
        # that was coded but not stored
        key = self._broken or len(self._ends) % self.key_interval == 0
        self._broken = True
        coded = self._live.encode(a, key=key)
        end = self._ends[-1] if self._ends else 0
        rec = (b"" if end else _PART + struct.pack("<I", self.key_interval)) + struct.pack("<I", len(coded)) + coded
        self._part.seek(end)  # over what a failed write left
        if self._part.write(rec) != len(rec):
            raise OSError(errno.ENOSPC, "the frame was not written whole", self._part.name)
        self._ends.append(end + len(rec))
        self._broken = False

    def _store_group(self) -> None:
        """Move the group that the last frame completed, if it did, to the temporary file."""
        out, n = C.POINTER(C.c_uint8)(), C.c_size_t()
        _check(_lib.scx_seq_encoder_take_group(self._enc, C.byref(out), C.byref(n)))
        if out:
            block = _take(out, n.value)
            if self._stored is None:
                self._stored = tempfile.TemporaryFile(dir=self._folder)
            self._stored.write(block)
            self._sizes.append(len(block))

    def _pieces(self) -> Iterator[bytes]:
        """The file, one group in memory at a time. scx.h says how it is put together."""
        rest = self.finish()
        at, header = (0, 48) if self.recoverable else (16 + 4 * -(-self.frames // int.from_bytes(rest[8:12], "little")), 0)
        yield rest[:at]
        if self._stored is not None:
            self._stored.seek(0)
        for n in self._sizes:
            yield rest[at:at + header]
            at += header
            yield self._stored.read(n)
        yield rest[at:]

    def finish(self) -> bytes:
        """The file. When writing it to path fails, the frames stay in the .part file and finish()
        can be called again. Leaving a with block writes the same file without holding it in memory."""
        return self._finish(True)

    @_one_at_a_time
    def _finish(self, wanted: bool) -> Optional[bytes]:
        """finish(); when the bytes are not wanted, a file at path is written without having them in memory."""
        if self._done:
            raise ValueError("sequence already finished")
        if self.frames == 0:
            raise ValueError("no frames added")
        if self._part is None:
            self._done = True
            out, n = C.POINTER(C.c_uint8)(), C.c_size_t()
            enc, self._enc = self._enc, C.c_void_p()
            _check((_lib.scx_seq_encoder_finish_archive if self.recoverable else _lib.scx_seq_encoder_finish)(enc, C.byref(out), C.byref(n)))
            return _take(out, n.value)
        self._keep = True
        self._part.seek(0)
        coded, _ = _part_frames(_contents(self._part, self._ends[-1]))
        if len(coded) != len(self._ends):
            raise ScxError(f"{self._part.name} was changed: {len(coded)} of {len(self._ends)} frames are left")
        tmp = self._part.name[:-4] + "tmp"
        if self.group:
            with SequenceWriter(group=self.group, recoverable=self.recoverable, **self._args) as g:
                g._folder = os.path.dirname(self._target)
                for frame in _decoded(coded):
                    g.add(frame)
                _write_file(self._target, g._pieces(), tmp)
        else:
            _write_file(self._target, _parts(coded, self.key_interval), tmp)
        data = Path(self._target).read_bytes() if wanted else None
        del coded  # Windows does not remove a file that is mapped
        self._keep = False
        self._close()
        return data

    @_one_at_a_time
    def close(self) -> None:
        """Discard without writing (after a finish() that failed, the .part file stays)."""
        self._close()

    def _close(self) -> None:
        self._done = True
        old, self._enc = self._enc, C.c_void_p()  # an exception may come after any line: never free twice
        if old:
            _lib.scx_seq_encoder_free(old)
        if self._live is not None:
            self._live.close()
        if self._stored is not None:
            self._stored.close()  # and it is gone
        if self._part is not None:
            self._part.close()
            if not self._keep:
                try:
                    os.unlink(self._part.name)
                except OSError:
                    pass  # gone, or held by another program
            self._part = None

    def __enter__(self):
        return self

    def __exit__(self, *_):
        if self.frames and not self._done:
            self._finish(False)
        else:
            self.close()

    def __del__(self):
        try:
            self._keep = self.frames > 0  # neither finished nor discarded
            self.close()
        except Exception:
            pass


def encode_rgb_batch(frames, *, group=60, level=5, threads=1, photo=True) -> bytes:
    """Encode equal-size RGB frames. Keep all inputs unchanged until return.
    Noncontiguous arrays are packed. Use SequenceWriter for streaming."""
    arrays = []
    for frame in frames:
        a, w, h, ch, _ = _pixels(frame)
        if ch != 3 or (arrays and arrays[0].shape != a.shape):
            raise ValueError("expected equal-sized RGB frames")
        arrays.append(np.ascontiguousarray(a))
    if not 0 < len(arrays) < 2**32 or not 0 < group < 2**32:
        raise ValueError("expected a nonempty batch and positive uint32 group")
    pointers = (C.POINTER(C.c_uint8) * len(arrays))(*map(_ptr, arrays))
    opt = _options(level, threads, photo)
    out, size = C.POINTER(C.c_uint8)(), C.c_size_t()
    _check(_lib.scx_rgb_batch(pointers, len(arrays), w, h, group, C.byref(opt),
                              C.byref(out), C.byref(size)))
    return _take(out, size.value)


class SequenceReader:
    """Frames of a sequence (bytes or a file path). r[k] decodes frame k (from the nearest
    key frame, or on from the last frame read when that is closer); iterating decodes in order.
    A file written with group=N: r[k] decodes the frames of the group before k once, and keeps one
    frame and what each later frame changed in it, so reading other frames of the group afterwards
    is cheap (groups of screenshots with few colours are decoded whole and kept). Frames are returned
    as new arrays. max_pixels limits what is decoded at once: a frame, or a group.
    missing lists the frames that an archive made by recover_archive() lacks, as ranges. They count in len(r), and
    reading one raises ScxError.
    A file of 64 MB or more is read from disk as needed: it may be replaced or deleted while the reader is open (on
    Windows only after close()), but a program that shortens it or writes into it breaks the reader."""

    def __init__(self, source: Union[bytes, bytearray, memoryview, str, os.PathLike], threads: int = 1, max_pixels: Optional[int] = 1 << 28):
        self._lock, self._busy = threading.RLock(), False  # a decoder is for one thread at a time
        self._data, p = _buf(_source(source))  # kept alive: the decoder reads from it
        self._dec = C.c_void_p()
        if self._data[:4] == _PART:
            raise ScxError("the .part file of a SequenceWriter that did not finish: scx.recover() makes a sequence of it")
        n, w, h, c = C.c_uint32(), C.c_uint32(), C.c_uint32(), C.c_uint32()
        _check(_lib.scx_seq_decoder_new(p, len(self._data), max(1, threads), C.byref(self._dec), C.byref(n), C.byref(w), C.byref(h), C.byref(c)))
        self._n, self._dims = n.value, (w.value, h.value, c.value)
        self._groups: Optional[list] = None  # (first frame, frames, present) of every group and every gap
        if self._data[:4] in (b"SCXG", b"SCXA"):
            self._groups = list(self._spans())
        self.missing = [range(k, k + m) for k, m, present in self._groups or () if not present]
        at_once = max((m for _, m, present in self._groups or () if present), default=1)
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

    def _spans(self) -> Iterator[tuple[int, int, bool]]:
        k, first, frames, present = 0, C.c_uint32(), C.c_uint32(), C.c_int()
        while k < self._n:
            _check(_lib.scx_seq_decoder_span(self._dec, k, C.byref(first), C.byref(frames), C.byref(present)))
            yield first.value, frames.value, bool(present.value)
            k = first.value + frames.value

    def _get(self, rc: int, p, n) -> np.ndarray:
        _check(rc)
        w, h, c = self._dims
        return _copy_out(p, n.value, w, h, c)

    @_one_at_a_time
    def __getitem__(self, k: int) -> np.ndarray:
        if not isinstance(k, (int, np.integer)):
            raise TypeError("frame index must be an integer")
        if k < 0:
            k += self._n
        if not 0 <= k < self._n:
            raise IndexError("frame index out of range")
        p, n = C.POINTER(C.c_uint8)(), C.c_size_t()
        return self._get(_lib.scx_seq_decoder_frame(self._dec, int(k), C.byref(p), C.byref(n)), p, n)

    @_one_at_a_time
    def _take_group(self, k, count):
        import weakref
        p, n = C.POINTER(C.c_uint8)(), C.c_size_t()
        _check(_lib.scx_seq_decoder_take_group(self._dec, k, C.byref(p), C.byref(n)))
        try:
            if n.value != count * np.prod(self.shape):
                raise ScxError("group size mismatch")
            owner = (C.c_uint8 * n.value).from_address(C.addressof(p.contents))
        except BaseException:
            _lib.scx_free(p, n.value)
            raise
        weakref.finalize(owner, _lib.scx_free, p, n.value)
        return np.frombuffer(owner, dtype=np.uint8).reshape((count,) + self.shape)

    def iter_grouped(self) -> Iterator[np.ndarray]:
        """Iterate without a second pixel copy. Keeping one frame retains
        its group. Use ordinary iteration for sparse retention."""
        if self._groups is None:
            yield from self
            return
        for k, count, present in self._groups:
            yield from self._take_group(k, count) if present else [self[k]]  # a missing frame: raises

    def __iter__(self) -> Iterator[np.ndarray]:
        # r[k] after r[k - 1] continues from it, so this decodes each frame once, and a lookup of
        # another frame inside the loop cannot shift what the loop yields
        for k in range(self._n):
            yield self[k]

    @_one_at_a_time
    def close(self) -> None:
        old, self._dec = self._dec, C.c_void_p()
        if old:
            _lib.scx_seq_decoder_free(old)
        self._data = b""  # and a mapped file is closed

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
        self._lock, self._busy = threading.RLock(), False
        self.key_interval = key_interval
        self._opt = _options(level, threads, photo)
        self._enc = C.c_void_p()
        self.shape: Optional[tuple] = None
        self.last_was_key = False

    @_one_at_a_time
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

    @_one_at_a_time
    def close(self) -> None:
        old, self._enc = self._enc, C.c_void_p()
        if old:
            _lib.scx_stream_encoder_free(old)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()

    def __del__(self):
        try:
            self.close()
        except Exception:
            pass


# ---- stream packets (SCXP, STREAM_PROTOCOL.md) ----

class PacketStatus(enum.IntEnum):
    """What PacketDecoder.push did with a packet. Only OK gives a new frame."""
    OK = 0                   # decoded and verified
    NEED_KEYFRAME = 1        # a packet is missing, or no key frame yet: ask the sender for one
    DUPLICATE = 2            # the last packet again; dropped
    OUT_OF_ORDER = 3         # older than one already received; dropped
    CORRUPT_PACKET = 4       # not a packet, truncated, or checksum mismatch; dropped
    INVALID_REFERENCE = 5    # intact delta, but not for the frame the decoder holds: ask for a key frame
    UNSUPPORTED_VERSION = 6  # dropped
    WRONG_STREAM = 7         # from another stream; dropped
    TOO_LARGE = 8            # frame over the decoder's max_pixels; dropped


class PacketInfo(NamedTuple):
    stream_id: int
    seq: int
    ref_seq: int
    width: int
    height: int
    channels: int
    key: bool
    payload_len: int


def _info(i: _PacketInfo) -> PacketInfo:
    return PacketInfo(i.stream_id, i.seq, i.ref_seq, i.width, i.height, i.channels, bool(i.key), i.payload_len)


def packet_info(packet) -> tuple[PacketStatus, Optional[PacketInfo]]:
    """Check a packet without decoding it: (OK, its header) or (why not, None). For relays that
    route by stream id."""
    b, p = _buf(packet)
    i = _PacketInfo()
    st = PacketStatus(_lib.scx_packet_info(p, len(b), C.byref(i)))
    return st, _info(i) if st == PacketStatus.OK else None


class PacketEncoder:
    """Live stream over a network that may drop, repeat, reorder or damage messages:
    encode(frame) returns one packet (bytes: one message of your transport). stream_id names this
    run of the encoder (default: random). A key frame comes every key_interval frames, when the
    frame's shape changes, and when encode(frame, key=True) asks (a PacketDecoder returned
    NEED_KEYFRAME or INVALID_REFERENCE)."""

    def __init__(self, stream_id: Optional[int] = None, key_interval: int = 60, level: int = 5, threads: int = 1, photo: bool = True):
        if key_interval < 1:
            raise ValueError("key_interval must be >= 1")
        self._lock, self._busy = threading.RLock(), False
        self.stream_id = int.from_bytes(os.urandom(8), "little") if stream_id is None else stream_id
        self._enc = C.c_void_p()
        opt = _options(level, threads, photo)
        _check(_lib.scx_packet_encoder_new(self.stream_id, key_interval, C.byref(opt), C.byref(self._enc)))
        self.last_was_key = False

    @_one_at_a_time
    def encode(self, img, key: bool = False) -> bytes:
        if not self._enc:
            raise ValueError("encoder is closed")
        a, w, h, ch, stride = _pixels(img)
        p, n, k = C.POINTER(C.c_uint8)(), C.c_size_t(), C.c_int()
        _check(_lib.scx_packet_encoder_encode(self._enc, _ptr(a), w, h, ch, stride, int(key), C.byref(p), C.byref(n), C.byref(k)))
        self.last_was_key = bool(k.value)
        return C.string_at(p, n.value)

    @_one_at_a_time
    def close(self) -> None:
        old, self._enc = self._enc, C.c_void_p()
        if old:
            _lib.scx_packet_encoder_free(old)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()

    def __del__(self):
        try:
            self.close()
        except Exception:
            pass


class PacketDecoder:
    """push(packet) returns a PacketStatus; after OK, frame() is the sender's exact frame. Frames
    over max_pixels are refused. With stream_id, packets of other streams are refused
    (WRONG_STREAM); without, the decoder follows the stream of the last key frame."""

    def __init__(self, max_pixels: int = 1 << 26, threads: int = 1, stream_id: Optional[int] = None):
        self._lock, self._busy = threading.RLock(), False
        self._dec = C.c_void_p()
        _check(_lib.scx_packet_decoder_new(max_pixels, max(1, threads), C.byref(self._dec)))
        if stream_id is not None:
            _lib.scx_packet_decoder_pin(self._dec, stream_id)

    def _open(self):
        if not self._dec:
            raise ValueError("decoder is closed")
        return self._dec

    @_one_at_a_time
    def push(self, packet) -> PacketStatus:
        b, p = _buf(packet)
        rc = _lib.scx_packet_decoder_push(self._open(), p, len(b))
        if rc < 0:
            _check(_ERR_INTERNAL)
        return PacketStatus(rc)

    @_one_at_a_time
    def frame(self) -> Optional[np.ndarray]:
        """The last verified frame as a new array (yours to change), or None before the first."""
        p, n, i = C.POINTER(C.c_uint8)(), C.c_size_t(), _PacketInfo()
        if _lib.scx_packet_decoder_frame(self._open(), C.byref(p), C.byref(n), C.byref(i)) != _OK:
            return None
        return _copy_out(p, n.value, i.width, i.height, i.channels)

    @_one_at_a_time
    def frame_info(self) -> Optional[PacketInfo]:
        """Stream, sequence number and shape of frame() (ref_seq and payload_len are 0)."""
        p, n, i = C.POINTER(C.c_uint8)(), C.c_size_t(), _PacketInfo()
        return _info(i) if _lib.scx_packet_decoder_frame(self._open(), C.byref(p), C.byref(n), C.byref(i)) == _OK else None

    @property
    def needs_keyframe(self) -> bool:
        return bool(_lib.scx_packet_decoder_needs_keyframe(self._open()))

    @_one_at_a_time
    def reset(self) -> None:
        """Forget the stream position and the reference (after connecting to another source)."""
        _lib.scx_packet_decoder_reset(self._open())

    @_one_at_a_time
    def close(self) -> None:
        old, self._dec = self._dec, C.c_void_p()
        if old:
            _lib.scx_packet_decoder_free(old)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()

    def __del__(self):
        try:
            self.close()
        except Exception:
            pass
