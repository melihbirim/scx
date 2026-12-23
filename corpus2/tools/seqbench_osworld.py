"""OSWorld runs: SCX (key frames, group mode) against zstd and WebP (animated, and one file per
screenshot). KB = 1000 bytes per frame.
usage: python3 seqbench_osworld.py RUNDIR SCXBIN   (needs zstd, Pillow with libwebp)
RUNDIR: one folder per run, <domain>__<id>/000.png... in step order. REPORT.md: OSWorld
xlangai/ubuntu_osworld_verified_trajs, claude-4-sonnet-20250514-50steps.zip, all 361 runs
(seqbench_osworld_full.txt); seqbench_osworld.txt: 3 random runs (seed 0) of 10 steps or more per app domain. Sizes only (jobs run in parallel).
Every output is decoded and compared with the source pixels."""
import io, os, sys, glob, subprocess, tempfile
from concurrent.futures import ProcessPoolExecutor
import numpy as np
from PIL import Image

D, SCX = sys.argv[1:3]
SCXS = {"scx seq -l5": ["-k", "60", "-l", "5"], "scx group -l5": ["-g", "60", "-l", "5"], "scx group -l9": ["-g", "60", "-l", "9"]}
ZSTD = {"zstd -19 --long=27": ["-19", "--long=27"], "zstd -19 --long=30": ["-19", "--long=30"], "zstd -22 --long=30": ["--ultra", "-22", "--long=30"]}
WEBP, WEBP1 = "libwebp anim, min size", "libwebp, one per image"
M = [*SCXS, *ZSTD, WEBP, WEBP1]
run = lambda *a: subprocess.run(a, check=True, capture_output=True, text=True).stdout

def job(a):
    s, m = a
    fs = sorted(glob.glob(os.path.join(D, s, "*.png"))); n = len(fs)
    with tempfile.TemporaryDirectory() as T:
        if m in SCXS:
            assert "all bit-exact" in run(SCX, "seq", os.path.join(D, s), *SCXS[m], "-t", "1", "-o", f"{T}/o"), a
            return n, os.path.getsize(f"{T}/o") / 1e3
        fr = np.stack([np.asarray(Image.open(f).convert("RGB")) for f in fs])
        if m == WEBP1:
            size = 0
            for f in fr:
                b = io.BytesIO(); Image.fromarray(f).save(b, "WEBP", lossless=True, quality=75, method=4)
                assert np.array_equal(np.asarray(Image.open(b).convert("RGB")), f), a
                size += b.tell()
            return n, size / 1e3
        if m in ZSTD:
            fr.tofile(f"{T}/r")
            run("zstd", "-q", "--single-thread", *ZSTD[m], f"{T}/r", "-o", f"{T}/o")
            run("zstd", "-q", "-d", "--long=30", f"{T}/o", "-o", f"{T}/d")
            assert np.array_equal(np.fromfile(f"{T}/d", np.uint8), fr.reshape(-1)), a
        else:
            ims = [Image.fromarray(f) for f in fr]
            ims[0].save(f"{T}/o", format="WEBP", save_all=True, append_images=ims[1:], duration=100, lossless=True, quality=75, method=4, kmin=0, kmax=0, minimize_size=True)
            w, seen = Image.open(f"{T}/o"), 0
            for i in range(getattr(w, "n_frames", 1)):  # a repeated frame is stored as a longer one
                w.seek(i); p = np.asarray(w.convert("RGB"))
                for _ in range(max(1, round(w.info.get("duration", 100) / 100))):
                    assert seen >= n or np.array_equal(p, fr[seen]), (a, seen)
                    seen += 1
            assert seen >= n, a
        return n, os.path.getsize(f"{T}/o") / 1e3

if __name__ == "__main__":
    runs = sorted(s for s in os.listdir(D) if os.path.isdir(os.path.join(D, s)))
    jobs = [(s, m) for m in M for s in sorted(runs, key=lambda s: -len(os.listdir(os.path.join(D, s))))]
    with ProcessPoolExecutor(6) as ex: R = dict(zip(jobs, ex.map(job, jobs)))
    kb = lambda q, m: sum(R[s, m][1] for s in q) / sum(R[s, m][0] for s in q)
    for m in M:
        print(f"{m:24} {kb(runs, m):6.2f} KB/frame   scx group -l5 is smaller on {sum(R[s, 'scx group -l5'][1] < R[s, m][1] for s in runs):2} of {len(runs)} runs")
    print("\nKB/frame by app\n" + " " * 28 + "".join(f"{m.replace('--', ''):>24}" for m in M))
    for d in sorted({s.split("__")[0] for s in runs}):
        q = [s for s in runs if s.split("__")[0] == d]
        print(f"{d:20} {sum(R[s, M[0]][0] for s in q):4} fr " + "".join(f"{kb(q, m):24.1f}" for m in M))
    print("\nKB/frame by run")
    for s in runs: print(f"{s:30} {R[s, M[0]][0]:3} fr " + "".join(f"{kb([s], m):9.1f}" for m in M))
    print(sum(R[s, M[0]][0] for s in runs), "frames, every round trip exact")
