"""GUI-360 sequences: SCX seq vs AV1 lossless (aomenc), fpnge, WebP lossless. KB = 1000 bytes per frame.
usage: python3 seqbench_av1.py SEQDIR SCXBIN FPNGEBIN WORKDIR   (needs ffmpeg, aomenc, aomdec, cwebp)
SEQDIR: corpus2/seq_desk, one folder per episode, frames 000.png... (action_stepN.png in step order;
step numbers have gaps, so frames are renumbered).
Every output is decoded and compared with the source pixels."""
import os, sys, glob, subprocess, time, re
import numpy as np
from PIL import Image

D, SCX, FPNGE, W = sys.argv[1:5]
os.makedirs(W, exist_ok=True)
run = lambda *a: subprocess.run(a, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

def timed(f):
    t = time.perf_counter(); f(); return time.perf_counter() - t

tot = {}
print(f"{'seq':8} {'n':>3} {'scx-seq':>8} {'av1-c0':>8} {'av1-c4':>8} {'webp-ll':>8} {'fpnge-4':>8} {'fpnge-5':>8}  (KB/frame)")
for s in sorted(os.listdir(D)):
    fs = sorted(glob.glob(os.path.join(D, s, "*.png")))
    n = len(fs)
    src = [np.asarray(Image.open(f).convert("RGB")) for f in fs]
    h, w, _ = src[0].shape
    r = {}

    # SCX sequence, one thread, key frame every 60 (checks every frame itself)
    out = subprocess.run([SCX, "seq", os.path.join(D, s), "-k", "60", "-t", "1"], capture_output=True, text=True, check=True).stdout
    m = re.search(r"([\d.]+) KB/frame\s+enc\s+([\d.]+) Mpx/s", out)
    assert "all bit-exact" in out, out
    r["scx-seq"] = (float(m.group(1)) * 1.024,  # the CLI prints KB of 1024 bytes
                     n * w * h / 1e6 / float(m.group(2)))

    # AV1 lossless on G,B,R planes as 4:4:4 (identity matrix), key frame every 60
    planes = os.path.join(W, "planes.raw")
    run("ffmpeg", "-v", "error", "-y", "-i", os.path.join(D, s, "%03d.png"), "-pix_fmt", "gbrp", "-f", "rawvideo", planes)
    for c in (0, 4):
        ivf, dec = os.path.join(W, "a.ivf"), os.path.join(W, "d.raw")
        t = timed(lambda: run("aomenc", "-q", planes, "--i444", "-w", str(w), "-h", str(h), "--fps=1/1", "--lossless=1",
                              "--kf-max-dist=60", f"--cpu-used={c}", "--ivf", "-o", ivf))
        run("aomdec", "--rawvideo", "-o", dec, ivf)
        a_, b_ = np.fromfile(planes, np.uint8).reshape(n, -1), np.fromfile(dec, np.uint8).reshape(n, -1)
        bad = [i for i in range(n) if not np.array_equal(a_[i], b_[i])]
        if bad: print(f"  ! av1-c{c} {s}: frames {bad} not exact ({int(np.count_nonzero(a_ != b_))} bytes differ)", flush=True)
        r[f"av1-c{c}"] = (os.path.getsize(ivf) / n / 1e3, t)

    # per-frame codecs
    for name, enc, ext in [("webp-ll", lambda i, o: run("cwebp", "-quiet", "-lossless", "-q", "75", "-m", "4", "-exact", i, "-o", o), "webp"),
                           ("fpnge-4", lambda i, o: run(FPNGE, "-4", i, o), "png"),
                           ("fpnge-5", lambda i, o: run(FPNGE, "-5", i, o), "png")]:
        size = tt = 0
        for f, a in zip(fs, src):
            o = os.path.join(W, "f." + ext)
            tt += timed(lambda: enc(f, o))
            assert np.array_equal(np.asarray(Image.open(o).convert("RGB")), a), f"{name} not exact on {f}"
            size += os.path.getsize(o)
        r[name] = (size / n / 1e3, tt)

    for k, (kb, t) in r.items():
        a = tot.setdefault(k, [0, 0, 0])
        a[0] += kb * n; a[1] += t; a[2] += n * w * h
    tot.setdefault("_n", [0])[0] += n
    print(f"{s:8} {n:3} " + " ".join(f"{r[k][0]:8.1f}" for k in ["scx-seq", "av1-c0", "av1-c4", "webp-ll", "fpnge-4", "fpnge-5"]), flush=True)

N = tot.pop("_n")[0]
print(f"\nALL {N} frames; every frame checked (AV1 mismatches listed above)")
for k, (kb, t, px) in tot.items():
    print(f"{k:8} {kb / N:7.1f} KB/frame   {kb / tot['scx-seq'][0]:5.1f}x scx   {px / t / 1e6:8.1f} Mpx/s (wall, incl. process start)")
