"""Sequences: SCX against zstd, and how much history (earlier frames) is worth. KB = 1000 bytes per frame.
usage: python3 seqbench_zstd.py SEQDIR SCXBIN speed|history   (needs zstd; SEQDIR as in seqbench_av1.py)
  speed    one job at a time, one thread: zstd over a whole episode (raw RGB, 128 MB window), scx seq,
           group mode (-g 60), and scx on the episode stacked into one tall image without group mode
  history  sizes only, parallel: zstd -19 with only the last k frames as history, scx seq levels
Every output is decoded and compared with the source pixels."""
import os, sys, glob, re, subprocess, tempfile, time
from concurrent.futures import ThreadPoolExecutor
import numpy as np
from PIL import Image

D, SCX, MODE = sys.argv[1:4]
Image.MAX_IMAGE_PIXELS = None
eps = [s for s in sorted(os.listdir(D)) if os.path.isdir(os.path.join(D, s))]
load = lambda s: [np.asarray(Image.open(f).convert("RGB")) for f in sorted(glob.glob(os.path.join(D, s, "*.png")))]
run = lambda *a: subprocess.run(a, check=True, capture_output=True, text=True).stdout
Z = ["zstd", "-q", "-f", "--single-thread", "--long=27"]
same = lambda path, arr: np.array_equal(np.fromfile(path, np.uint8), arr.reshape(-1))

def seq(s, level, mode=("-k", "60")):
    out = run(SCX, "seq", os.path.join(D, s), *mode, "-t", "1", "-l", str(level), "-o", f"{T}/{s}.{level}.q")
    assert "all bit-exact" in out, out
    m = re.search(r"(\d+) frames (\d+)x(\d+)\s+([\d.]+) KB/frame\s+enc\s+([\d.]+) Mpx/s\s+dec\s+([\d.]+)", out)
    n, px = int(m[1]), int(m[1]) * int(m[2]) * int(m[3]) / 1e6
    return n, os.path.getsize(f"{T}/{s}.{level}.q") / 1e3, px, px / float(m[5]), px / float(m[6])

def show(name, rows):  # rows: frames, KB, Mpx, encode s, decode s
    n, kb, px, e, d = map(sum, zip(*rows))
    print(f"{name:20} {kb / n:5.2f} KB/frame" + (f"  enc {px / e:7.1f}  dec {px / d:7.1f} Mpx/s" if e else "")
          + "  | " + " ".join(f"{r[1] / r[0]:.1f}" for r in rows), flush=True)

with tempfile.TemporaryDirectory() as T:
    if MODE == "speed":
        res = {}
        for s in eps:
            a = np.vstack(load(s)); n = len(glob.glob(os.path.join(D, s, "*.png"))); px = a.shape[0] * a.shape[1] / 1e6
            a.tofile(f"{T}/r")
            for k, lv in [("zstd -3", ["-3"]), ("zstd -9", ["-9"]), ("zstd -19", ["-19"]), ("zstd -22", ["--ultra", "-22"])]:
                t0 = time.perf_counter(); run(*Z, *lv, f"{T}/r", "-o", f"{T}/z")
                t1 = time.perf_counter(); run(*Z, "-d", f"{T}/z", "-o", f"{T}/d"); t2 = time.perf_counter()
                assert same(f"{T}/d", a), (s, k)
                res.setdefault(k, []).append((n, os.path.getsize(f"{T}/z") / 1e3, px, t1 - t0, t2 - t1))
            res.setdefault("scx seq -l5", []).append(seq(s, 5))
            for lv in (5, 9): res.setdefault(f"scx group -l{lv}", []).append(seq(s, lv, ("-g", "60")))
            os.makedirs(f"{T}/{s}"); Image.fromarray(a).save(f"{T}/{s}/i.png", compress_level=1)
            for lv in (5, 9):
                out = run(SCX, "bench", f"{T}/{s}", "-r", "1", "-t", "1", "-l", str(lv))
                assert "all round trips bit-exact" in out, out
                m = re.search(r"ALL.*?enc\s+([\d.]+) Mpx/s\s+dec\s+([\d.]+)", out)
                run(SCX, "enc", f"{T}/{s}/i.png", f"{T}/o.scx", "-l", str(lv), "-t", "1")
                res.setdefault(f"scx stacked -l{lv}", []).append((n, os.path.getsize(f"{T}/o.scx") / 1e3, px, px / float(m[1]), px / float(m[2])))
        for k, rows in res.items(): show(k, rows)
    else:
        def last(a):
            s, k = a; fr = load(s); kb = 0
            with tempfile.TemporaryDirectory(dir=T) as W:
                for i, f in enumerate(fr):
                    f.tofile(f"{W}/c"); ref = []
                    if i:
                        np.concatenate(fr[max(0, i - k):i]).tofile(f"{W}/r"); ref = [f"--patch-from={W}/r"]
                    run(*Z, "-19", *ref, f"{W}/c", "-o", f"{W}/z"); run(*Z, "-d", *ref, f"{W}/z", "-o", f"{W}/d")
                    assert same(f"{W}/d", f), (s, k, i)
                    kb += os.path.getsize(f"{W}/z") / 1e3
            return len(fr), kb, 0, 0, 0
        size = lambda a: (*seq(*a)[:2], 0, 0, 0)
        with ThreadPoolExecutor(6) as ex:
            jobs = [(f"zstd -19 last {k}", ex.map(last, [(s, k) for s in eps])) for k in (1, 2, 4)]
            jobs += [(f"scx seq -l{lv}", ex.map(size, [(s, lv) for s in eps])) for lv in (1, 5, 9)]
            for name, r in jobs: show(name, list(r))
print(f"{len(eps)} episodes, every round trip exact")
