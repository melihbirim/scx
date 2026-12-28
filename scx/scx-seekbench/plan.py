#!/usr/bin/env python3
"""Write the plan of single seeks for `seekbench run`.

usage: plan.py OUT [--runs 3] [--seeks 20] [--seed 1] [--cells FILE] > plan.tsv

OUT is the folder `seekbench prep` wrote. Per run and session: the first, middle and last frame and
`--seeks` random ones, each read by every cell in a fresh process. The order of the cells rotates from
line to line, so no cell always runs first or after the same neighbour.
A cell is name:mode:io:variant. mode: 0 whole group, 1 group up to the frame, 2 in place without logs,
3 in place with logs. io: read, nocache (macOS: straight from the disk), mmap. variant: a folder of OUT.
The cell named `main` is run by the binary given to `seekbench run --bin main=PATH` (built from main)."""
import os, random, struct, sys

CELLS = """main:0:read:g60 prefix:1:read:g60 inplace:2:read:g60 logs:3:read:g60
g30-group:0:read:g30 g16-group:0:read:g16 g12-group:0:read:g12 g8-group:0:read:g8 g4-group:0:read:g4
g30-logs:3:read:g30 g16-logs:3:read:g16 g12-logs:3:read:g12 g8-logs:3:read:g8 g4-logs:3:read:g4
w1-inplace:2:read:w1 w1-logs:3:read:w1
a50-60-group:0:read:a50-60 a50-60-logs:3:read:a50-60 a60-30-logs:3:read:a60-30 a30-12-logs:3:read:a30-12
dstar-logs:3:read:dstar dstar12-logs:3:read:dstar12
main-disk:0:nocache:g60-disk logs-disk:3:nocache:g60-disk logs-mmap:3:mmap:g60""".split()


def opt(name, default):
    return type(default)(sys.argv[sys.argv.index(name) + 1]) if name in sys.argv else default


def main():
    out = sys.argv[1]
    runs, seeks, seed = opt("--runs", 3), opt("--seeks", 20), opt("--seed", 1)
    cells = open(opt("--cells", "")).read().split() if "--cells" in sys.argv else CELLS
    truth = os.path.join(out, "truth")
    line = 0
    for run in range(runs):
        for name in sorted(os.listdir(truth)):
            session = name[: -len(".hashes")]
            data = open(os.path.join(truth, name), "rb").read()
            hashes = struct.unpack(f"<{len(data) // 8}Q", data)
            n = len(hashes)
            rng = random.Random(f"{seed}/{run}/{session}")
            picks = [("first", 0), ("middle", n // 2), ("last", n - 1)] + [("random", rng.randrange(n)) for _ in range(seeks)]
            for kind, k in picks:
                order = cells[line % len(cells):] + cells[: line % len(cells)]
                print(f"{run}|{session}|{n}|{kind}", session + ".scxq", k, hashes[k], ",".join(order), sep="\t")
                line += 1


main()
