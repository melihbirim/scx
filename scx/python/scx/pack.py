"""Pack folders of agent screenshots: one .scxq file per run. Needs Pillow.

    scx pack runs/               # runs/a/*.png -> runs/a.scxq and runs/a.scxq.json
    scx pack runs/ -o packed/    # the same tree under packed/

A run is a folder that holds PNG files, at any depth (links to folders are not followed). Frames are
in step order: step_10 comes after step_2. Up to 60 frames are coded together (SequenceWriter's
group mode). When the screen size changes inside a run, each size gets its own file (a.scxq,
a.part2.scxq, ...).

The .json lists every PNG in step order: {"images": [{"name": "step_1.png", "file": "a.scxq",
"frame": 0}, ...]}.

Every written file is read back and each frame compared with its PNG's pixels before the file gets
its name. PNGs are never changed or deleted. Pixels and file names are kept; other PNG data (colour
profile, text, time) is not.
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
            return _pixels(im.convert("RGBA") if "transparency" in im.info else im)
    except (OSError, SyntaxError, ValueError, ScxError) as e:
        raise ScxError(f"{path.name}: {e}") from None


def _digest(a: np.ndarray) -> bytes:
    return hashlib.sha256(np.ascontiguousarray(a)).digest()


def _is_packed(files: list[Path], out: Path, meta: Path) -> bool:
    """False: nothing there. True: out holds these files. Anything else there is an error."""
    if not out.exists() and not meta.exists():
        return False
    try:
        images = json.loads(meta.read_text(encoding="utf-8"))["images"]
        if [m["name"] for m in images] == [f.name for f in files] and all(out.with_name(m["file"]).exists() for m in images):
            return True
    except (OSError, ValueError, KeyError, TypeError):
        pass
    raise ScxError(f"{out} is already there and does not match this folder (-f replaces it)")


def pack_run(files: list[Path], out: Path, threads: int = 1, force: bool = False) -> Optional[list[Path]]:
    """Pack PNGs, in the order given, into out. Returns the files written, or None if out already
    holds them. Raises ScxError and leaves nothing behind when a PNG cannot be kept exactly."""
    meta = out.with_name(out.name + ".json")
    if not force and _is_packed(files, out, meta):
        return None
    out.parent.mkdir(parents=True, exist_ok=True)
    tmp = lambda p: p.with_name(f".{p.name}.tmp")
    parts: dict = {}  # frame shape -> (writer, its file, digest of each frame)
    index = []
    try:
        with ThreadPoolExecutor(threads) as pool:
            for i in range(0, len(files), threads):  # a few at a time: a long run does not fit in memory
                for f, a in zip(files[i:i + threads], pool.map(_load, files[i:i + threads])):
                    if a.shape not in parts:
                        path = out if not parts else out.with_name(f"{out.name[:-5]}.part{len(parts) + 1}.scxq")
                        parts[a.shape] = SequenceWriter(tmp(path), group=GROUP, threads=threads), path, []
                    writer, path, digests = parts[a.shape]
                    writer.add(a)
                    index.append({"name": f.name, "file": path.name, "frame": len(digests)})
                    digests.append(_digest(a))
        for writer, path, digests in parts.values():
            writer.finish()
            with SequenceReader(tmp(path), threads=threads, max_pixels=None) as r:
                if [_digest(a) for a in r] != digests:
                    raise ScxError(f"{path.name} does not decode to the same pixels; please report this")
        tmp(meta).write_text(json.dumps({"images": index}, indent=0), encoding="utf-8")
        written = [path for _, path, _ in parts.values()] + [meta]
        for path in written:
            if path.exists() and not force:  # e.g. a.part2.scxq, packed from a folder of that name
                raise ScxError(f"{path} is already there (-f replaces it)")
        for path in written:
            os.replace(tmp(path), path)
        return written
    finally:
        for writer, path, _ in parts.values():
            writer.close()
            tmp(path).unlink(missing_ok=True)
        tmp(meta).unlink(missing_ok=True)


def main(argv: Optional[list[str]] = None) -> int:
    ap = argparse.ArgumentParser(prog="scx")
    p = ap.add_subparsers(dest="cmd", required=True).add_parser(
        "pack", help="folders of PNG screenshots -> one .scxq file per run", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("dir", type=Path, help="folder of runs, or one run")
    p.add_argument("-o", metavar="OUT", type=Path, help="write under this folder (default: next to each run's folder)")
    p.add_argument("-f", action="store_true", help="replace files that are already there")
    p.add_argument("-t", metavar="N", type=int, default=min(8, os.cpu_count() or 1), help="threads (default: %(default)s)")
    a = ap.parse_args(argv)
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
            written = pack_run(files, out, max(1, a.t), a.f)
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
