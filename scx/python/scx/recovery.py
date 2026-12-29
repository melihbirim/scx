"""Save what is intact in a damaged archive (a sequence written with recoverable=True).

    scx recover run.scxq                      # a report, as JSON; nothing is written
    scx recover run.scxq -o saved.scxq        # and a new archive of the intact groups
    scx recover run.scxq --png frames/        # and their frames, as PNG. Needs Pillow

Frames keep their numbers: when frames 60 to 119 are lost, frame 120 is still frame 120 in the new archive,
and its PNG is frame_000120.png. The .json that `scx pack` wrote next to a file stays right.
The damaged file is only read. No existing file is ever replaced.
Exit code: 0 when every frame was saved, else 1.
"""
from __future__ import annotations

import argparse
import json
import os
import sys
from pathlib import Path

from . import ScxError, SequenceReader, _recover, _source, _write_new


def add_command(sub) -> None:
    p = sub.add_parser("recover", help="save the intact groups of a damaged archive", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("file", type=Path)
    p.add_argument("-o", metavar="OUT.scxq", type=Path, help="write the intact groups to a new archive")
    p.add_argument("--png", metavar="DIR", type=Path, help="write each saved frame to DIR/frame_<number>.png")
    p.add_argument("--report", metavar="FILE.json", type=Path, help="write the report to a file, not to the screen")
    p.add_argument("--max-pixels", metavar="N", type=int, default=1 << 28, help="do not decode groups with more pixels (default: 2^28)")
    p.set_defaults(run=run)


def _write_pngs(data: bytes, folder: Path) -> int:
    """All frames or none. The number in the name is the frame's, so no two frames can want the same name."""
    from PIL import Image
    made: list[Path] = []
    with SequenceReader(data, max_pixels=None) as r:
        names = {k: folder / f"frame_{k:06d}.png" for first, n, present in r._groups if present for k in range(first, first + n)}
        for p in names.values():
            if os.path.lexists(p):
                raise FileExistsError(f"{p} is already there")
        new_folder = not folder.exists()
        folder.mkdir(parents=True, exist_ok=True)
        try:
            for k, p in names.items():
                with open(p, "xb") as f:
                    made.append(p)
                    Image.fromarray(r[k]).save(f, "PNG")
        except BaseException:
            for p in made:
                p.unlink()
            if new_folder:
                folder.rmdir()
            raise
    return len(made)


def run(a) -> int:
    try:
        if a.png:
            import PIL  # noqa: F401
        for p in (a.o, a.report):
            if p and os.path.lexists(p):
                raise FileExistsError(f"{p} is already there")
        report, new = _recover(_source(a.file), os.cpu_count() or 1, a.max_pixels)
        if new and a.png:  # first: here a name can be taken, and then nothing is written
            _write_pngs(new, a.png)
        if new and a.o:
            _write_new(a.o, new)
        text = json.dumps(report, indent=2) + "\n"
        if a.report:
            _write_new(a.report, text.encode())
        else:
            sys.stdout.write(text)
    except ImportError:
        print('--png needs Pillow: pip install "scx-codec[pillow]"', file=sys.stderr)
        return 1
    except (ScxError, OSError) as e:
        print(f"{a.file}: {e}", file=sys.stderr)
        return 1
    total = report["archive"] and report["archive"]["frames"]
    if total is None:
        print(f"{a.file}: no group of an archive found", file=sys.stderr)
        return 1
    print(f"{a.file}: {report['recovered_frames']} of {total} frames saved ({report['recovery_percent']}%)", file=sys.stderr)
    return 0 if report["recovered_frames"] == total else 1
