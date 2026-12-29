"""Pack folders of agent screenshots: one .scxq file per run. Needs Pillow.

    scx pack runs/               # runs/a/*.png -> runs/a.scxq and runs/a.scxq.json
    scx pack runs/ -o packed/    # the same tree under packed/

A run is a folder that holds PNG files, at any depth (links to folders are not followed). Frames are
in step order: step_10 comes after step_2. Up to 60 frames are coded together (SequenceWriter's
group mode; -g changes it). When the screen size changes inside a run, each size gets its own file (a.scxq,
a.part2.scxq, ...).

The .json lists every PNG in step order: {"images": [{"name": "step_1.png", "file": "a.scxq",
"frame": 0}, ...]}.

With --recoverable, `scx recover` can save the intact groups of a file that gets damaged later. A damaged
group is lost whole, and a run of up to 60 frames is one group: a smaller -g loses less, and makes larger
files. Versions up to 0.5.1 cannot read these files.

Every written file is read back and each frame compared with its PNG's pixels before the file gets
its name. A run that is already packed is compared the same way. PNGs are never changed or deleted.
Pixels and file names are kept; other PNG data (colour profile, text, time) is not.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Iterator, Optional

import numpy as np

from . import ScxError, SequenceReader, SequenceWriter

GROUP = 60


def _step_order(name: str):
    """Sort key: numbers in the name count as numbers."""
    return [int(t) if i % 2 else t for i, t in enumerate(re.split(r"([0-9]+)", name))], name


def find_runs(root: Path) -> Iterator[tuple[Path, list[Path]]]:
    """Every folder under root (root too) that holds PNGs, with its PNGs in step order."""
    def fail(e):  # os.walk skips folders it cannot read without a word
        raise e
    for d, dirs, names in os.walk(root, onerror=fail):
        dirs.sort(key=_step_order)
        pngs = [n for n in names if n.lower().endswith(".png") and not n.startswith(".")]
        if pngs:
            yield Path(d), [Path(d, n) for n in sorted(pngs, key=_step_order)]


def _load(path: Path) -> np.ndarray:
    from PIL import Image

    from .pillow import _pixels
    try:
        with open(path, "rb") as f:
            if f.read(26)[24:25] == b"\x10":  # Pillow would cut 16-bit colour to 8 bits
                raise ScxError("16 bits per channel, SCX holds 8")
        with Image.open(path, formats=("PNG",)) as im:
            if getattr(im, "n_frames", 1) > 1:
                raise ScxError("animated PNG")
            return _pixels(im)
    except (OSError, SyntaxError, ValueError, ScxError) as e:
        raise ScxError(f"{path.name}: {e}") from None


def _digest(a: np.ndarray) -> bytes:
    return hashlib.sha256(np.ascontiguousarray(a)).digest()


def _load_all(files: list[Path], pool: ThreadPoolExecutor, n: int) -> Iterator[np.ndarray]:
    for i in range(0, len(files), n):  # a few at a time: a long run does not fit in memory
        yield from pool.map(_load, files[i:i + n])


def _is_packed(files: list[Path], out: Path, meta: Path, threads: int, recoverable: bool = False) -> bool:
    """False: nothing there. True: out holds these files, pixel for pixel. Anything else there is an error."""
    if not out.exists() and not meta.exists():
        return False
    readers: dict = {}
    try:
        images = json.loads(meta.read_text(encoding="utf-8"))["images"]
        if [m["name"] for m in images] != [f.name for f in files]:
            raise ScxError("the folder has other PNGs")
        with ThreadPoolExecutor(threads) as pool:
            for m, a in zip(images, _load_all(files, pool, threads)):
                if m["file"] not in readers:
                    path = out.with_name(m["file"])
                    with open(path, "rb") as f:
                        if recoverable and f.read(4) != b"SCXA":
                            raise ScxError(f"{path.name} was packed without --recoverable")
                    readers[m["file"]] = SequenceReader(path, threads=threads, max_pixels=None)
                if not np.array_equal(readers[m["file"]][m["frame"]], a):
                    raise ScxError(f"{m['name']} has other pixels")
        return True
    except (OSError, ValueError, KeyError, TypeError, IndexError, ScxError) as e:
        raise ScxError(f"{out} is already there and does not match this folder: {e} (-f replaces it)") from None
    finally:
        for r in readers.values():
            r.close()


def _owner(path: Path) -> Optional[Path]:
    """The .json that lists path: its own, or that of the run it is a part of."""
    own = path.with_name(path.name + ".json")
    if own.exists():
        return own
    part = re.fullmatch(r"(.+)\.part[0-9]+\.scxq", path.name)
    if part:
        first = path.with_name(part[1] + ".scxq.json")
        try:
            if any(m["file"] == path.name for m in json.loads(first.read_text(encoding="utf-8"))["images"]):
                return first
        except (OSError, ValueError, KeyError, TypeError):
            pass
    return None


def _publish(paths: list[Path], stale: list[Path], tmp) -> None:
    """Give every finished file its name and remove the stale ones, or do nothing: on an error the
    files that were there come back."""
    old = lambda p: p.with_name(f".{p.name}.old")
    moved, placed = [], []
    try:
        for p in paths:
            if p.exists():
                os.replace(p, old(p))
                moved.append(p)
            os.replace(tmp(p), p)
            placed.append(p)
        for p in stale:
            if p.exists():
                os.replace(p, old(p))
                moved.append(p)
    except BaseException:
        for p in placed:
            p.unlink()
        for p in moved:
            os.replace(old(p), p)
        raise
    for p in moved:
        old(p).unlink()


def pack_run(files: list[Path], out: Path, threads: int = 1, force: bool = False, group: int = GROUP, recoverable: bool = False) -> Optional[list[Path]]:
    """Pack PNGs, in the order given, into out. Returns the files written, or None if out already
    holds them. Raises ScxError and leaves nothing behind when a PNG cannot be kept exactly."""
    meta = out.with_name(out.name + ".json")
    if not force and _is_packed(files, out, meta, threads, recoverable):
        return None
    out.parent.mkdir(parents=True, exist_ok=True)
    tmp = lambda p: p.with_name(f".{p.name}.tmp")
    parts: dict = {}  # frame shape -> (writer, its file, digest of each frame)
    index = []
    try:
        with ThreadPoolExecutor(threads) as pool:
            for f, a in zip(files, _load_all(files, pool, threads)):
                if a.shape not in parts:
                    path = out if not parts else out.with_name(f"{out.name[:-5]}.part{len(parts) + 1}.scxq")
                    parts[a.shape] = SequenceWriter(group=group, threads=threads, recoverable=recoverable), path, []
                    parts[a.shape][0]._folder = out.parent
                writer, path, digests = parts[a.shape]
                writer.add(a)
                index.append({"name": f.name, "file": path.name, "frame": len(digests)})
                digests.append(_digest(a))
        for writer, path, digests in parts.values():
            with open(tmp(path), "wb") as f:
                f.writelines(writer._pieces())
            with SequenceReader(tmp(path), threads=threads, max_pixels=None) as r:
                if [_digest(a) for a in r] != digests:
                    raise ScxError(f"{path.name} does not decode to the same pixels; please report this")
        tmp(meta).write_text(json.dumps({"images": index}, indent=0), encoding="utf-8")
        written = [path for _, path, _ in parts.values()] + [meta]
        for path in written:
            if path != meta and _owner(path) not in (None, meta):  # runs a (with two sizes) and a.part2
                raise ScxError(f"{path} belongs to another run ({_owner(path).name}): rename this folder")
            if path.is_dir():
                raise ScxError(f"{path} is a folder")
            if path.exists() and not force:
                raise ScxError(f"{path} is already there (-f replaces it)")
        stale, n = [], len(parts) + 1  # the run had more screen sizes when it was packed before
        while _owner(p := out.with_name(f"{out.name[:-5]}.part{n}.scxq")) == meta:
            stale.append(p)
            n += 1
        _publish(written, stale, tmp)
        return written
    finally:
        for writer, path, _ in parts.values():
            writer.close()
            tmp(path).unlink(missing_ok=True)
        tmp(meta).unlink(missing_ok=True)


def main(argv: Optional[list[str]] = None) -> int:
    ap = argparse.ArgumentParser(prog="scx")
    sub = ap.add_subparsers(dest="cmd", required=True)
    from . import recovery
    recovery.add_command(sub)
    p = sub.add_parser(
        "pack", help="folders of PNG screenshots -> one .scxq file per run", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("dir", type=Path, help="folder of runs, or one run")
    p.add_argument("-o", metavar="OUT", type=Path, help="write under this folder (default: next to each run's folder)")
    p.add_argument("-f", action="store_true", help="replace files that are already there")
    p.add_argument("-t", metavar="N", type=int, default=min(8, os.cpu_count() or 1), help="threads (default: %(default)s)")
    p.add_argument("-g", metavar="N", type=int, default=GROUP, help="code N frames together (default: %(default)s)")
    p.add_argument("--recoverable", action="store_true", help="write files that `scx recover` can save parts of")
    a = ap.parse_args(argv)
    if a.cmd == "recover":
        return a.run(a)
    if a.g < 1:
        ap.error("-g must be at least 1")
    try:
        import PIL  # noqa: F401
    except ImportError:
        print('scx pack needs Pillow: pip install "scx-codec[pillow]"', file=sys.stderr)
        return 1
    if not a.dir.is_dir():
        print(f"{a.dir} is not a folder", file=sys.stderr)
        return 1
    root = a.dir.resolve()
    runs = frames = before = after = skipped = failed = 0
    outs = set()
    mb = lambda n: f"{n / 1e6:.1f} MB"
    for folder, files in find_runs(root):
        rel = folder.relative_to(root.parent if a.o is None or folder == root else root)
        out = (root.parent if a.o is None else a.o) / rel.parent / f"{rel.name}.scxq"
        try:
            if out in outs:
                raise ScxError(f"another run was packed to {out}")
            outs.add(out)
            written = pack_run(files, out, max(1, a.t), a.f, a.g, a.recoverable)
        except (ScxError, OSError) as e:
            failed += 1
            print(f"FAILED  {rel}: {e}", file=sys.stderr, flush=True)
            continue
        if written is None:
            skipped += 1
            print(f"{rel}: already packed", flush=True)
            continue
        b, n = sum(f.stat().st_size for f in files), sum(f.stat().st_size for f in written)
        runs, frames, before, after = runs + 1, frames + len(files), before + b, after + n
        print(f"{rel}: {len(files)} frames, {mb(b)} -> {mb(n)}", flush=True)
    if not runs + skipped + failed:
        print(f"no PNG files under {a.dir}", file=sys.stderr)
        return 1
    if runs:
        print(f"{runs} runs, {frames} frames, {mb(before)} of PNG -> {mb(after)} ({before / after:.1f}x smaller). Every frame checked. PNGs kept.")
    if skipped:
        print(f"{skipped} runs were already packed")
    if failed:
        print(f"{failed} runs FAILED: nothing was written for them", file=sys.stderr)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
