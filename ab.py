#!/usr/bin/env python3
# usage: ab.py DIR ROUNDS 'bench args' BIN1 BIN2 ...
# Runs the binaries interleaved ROUNDS times; prints best enc/dec per category per binary.
import collections, re, subprocess, sys

d, rounds, args, bins = sys.argv[1], int(sys.argv[2]), sys.argv[3].split(), sys.argv[4:]
best = {b: collections.defaultdict(lambda: [0.0, 0.0, 0.0]) for b in bins}
pat = re.compile(r'^\s+(\w+)\s+([\d.]+) bpp\s+enc\s+([\d.]+) Mpx/s\s+dec\s+([\d.]+)', re.M)
for _ in range(rounds):
    for b in bins:
        r = subprocess.run([b, 'bench', d] + args, capture_output=True, text=True)
        for m in pat.finditer(r.stdout + r.stderr):
            c = best[b][m.group(1)]
            c[0] = float(m.group(2))
            c[1] = max(c[1], float(m.group(3)))
            c[2] = max(c[2], float(m.group(4)))
for b in bins:
    print(b)
    for k, (bpp, e, dd) in best[b].items():
        print(f'  {k:6} {bpp:.3f} bpp  enc {e:7.1f}  dec {dd:7.1f}')
