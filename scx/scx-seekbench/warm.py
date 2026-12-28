#!/usr/bin/env python3
"""Seeks after the first one, with one reader per session: `seekbench warm` for every session and cell.

usage: warm.py OUT SEEKBENCH MAIN_SEEKBENCH [--runs 3] [--seeks 20] [-j 5] > warm.tsv

Cells: main (the binary built from main), group (mode 0) and logs (mode 3) of this branch, all on OUT/g60.
The order of the cells rotates with the session and the run. Seek 0 of a reader is its first, cold one."""
import os, subprocess, sys
from concurrent.futures import ThreadPoolExecutor

out, bench, main_bench = sys.argv[1:4]
opt = lambda name, d: int(sys.argv[sys.argv.index(name) + 1]) if name in sys.argv else d
runs, seeks, jobs = opt("--runs", 3), opt("--seeks", 20), opt("-j", 5)
CELLS = [("main", main_bench, 0), ("group", bench, 0), ("logs", bench, 3)]
sessions = sorted(f[:-5] for f in os.listdir(os.path.join(out, "g60")) if f.endswith(".scxq"))


def job(a):
    run, si, s = a
    rows = []
    for i in range(len(CELLS)):
        name, binary, mode = CELLS[(i + si + run) % len(CELLS)]
        r = subprocess.run([binary, "warm", f"{out}/g60/{s}.scxq", str(seeks), str(1000 * run + si + 1), "--mode", str(mode), "--hashes", f"{out}/truth/{s}.hashes"], capture_output=True, text=True, check=True)
        rows += [f"{run}\t{s}\t{name}\t{line}" for line in r.stdout.splitlines()]
    return rows


print("run\tsession\tcell\tseek\tframe\twall_ns\tpeak_rss\tok")
with ThreadPoolExecutor(jobs) as ex:
    for rows in ex.map(job, [(r, si, s) for r in range(runs) for si, s in enumerate(sessions)]):
        print("\n".join(rows), flush=True)
