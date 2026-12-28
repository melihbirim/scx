#!/usr/bin/env python3
"""The Python package end to end, as scx/SPRINT.md measured it: bytes in memory, numpy arrays out.

usage: pybench.py OUT PYTHON_DIR name=LIBSCX [name=LIBSCX ...] [--runs 3] [-j 5] > python.tsv

Per session and library, in a fresh process: the first access (open the reader, read one random frame),
20 more random frames with the same reader, then every frame in order with a new reader. Every frame is
compared with the frame the first library returned for it. Times in ns; CPU is the process's."""
import os, subprocess, sys
from concurrent.futures import ThreadPoolExecutor

CHILD = r'''
import sys, time, random, hashlib
sys.path.insert(0, sys.argv[1])
import scx
blob = open(sys.argv[2], "rb").read()
rng = random.Random(sys.argv[3])
t, c = time.perf_counter_ns(), time.process_time_ns()
r = scx.SequenceReader(blob)
n = len(r)
k = rng.randrange(n)
a = r[k]
cold = (time.perf_counter_ns() - t, time.process_time_ns() - c)
h = hashlib.blake2b(digest_size=8)
h.update(bytes([k])); h.update(a)
warm = []
for _ in range(20):
    k = rng.randrange(n)
    t = time.perf_counter_ns()
    a = r[k]
    warm.append(time.perf_counter_ns() - t)
    h.update(bytes([k])); h.update(a)
r.close()
t, c = time.perf_counter_ns(), time.process_time_ns()
for a in scx.SequenceReader(blob):
    h.update(a)
full = (time.perf_counter_ns() - t - 0, time.process_time_ns() - c)
import resource
print(n, *cold, *full, resource.getrusage(resource.RUSAGE_SELF).ru_maxrss, h.hexdigest(), *warm, sep="\t")
'''

out, pydir = sys.argv[1:3]
libs = [a.split("=", 1) for a in sys.argv[3:] if "=" in a]
opt = lambda name, d: int(sys.argv[sys.argv.index(name) + 1]) if name in sys.argv else d
runs, jobs = opt("--runs", 3), opt("-j", 5)
sessions = sorted(f[:-5] for f in os.listdir(os.path.join(out, "g60")) if f.endswith(".scxq"))


def job(a):
    run, si, s = a
    rows, first = [], None
    for i in range(len(libs)):
        name, lib = libs[(i + si + run) % len(libs)]
        r = subprocess.run([sys.executable, "-c", CHILD, pydir, f"{out}/g60/{s}.scxq", f"{run}/{s}"], env={**os.environ, "SCX_LIBRARY": lib}, capture_output=True, text=True, check=True)
        f = r.stdout.split("\t")
        first = first or f[6]
        rows.append(f"{run}\t{s}\t{name}\t" + "\t".join(f[:6]) + f"\t{int(f[6] == first)}\t" + ",".join(f[7:]).strip())
    return rows


print("run\tsession\tlib\tframes\tcold_wall_ns\tcold_cpu_ns\tfull_wall_ns\tfull_cpu_ns\tpeak_rss\tsame\twarm_ns")
with ThreadPoolExecutor(jobs) as ex:
    for rows in ex.map(job, [(r, si, s) for r in range(runs) for si, s in enumerate(sessions)]):
        print("\n".join(rows), flush=True)
