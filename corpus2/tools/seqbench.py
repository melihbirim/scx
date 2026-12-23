"""Compare codecs on screenshot sequences.

usage: python3 seqbench.py SEQDIR SCXBIN [seq ...]
Per sequence (all frames lossless and verified unless marked lossy), bytes per frame:
  png, webp-ll, scx         every frame coded alone
  scx-ref, webp-ref         frame coded with the previous frame available: size([prev; cur]) - size(prev),
                            i.e. a stacked image whose LZ can copy from the frame above. A proxy for a
                            real reference-frame mode (it pays some header/table overhead twice).
  x264rgb-ll, x265-ll       lossless video (keyframe every 60), round trip checked by frame md5
  ffv1                      lossless intra-only video (reference)
  jpeg-q90, webp-q90        lossy, for scale only
"""
import os, sys, glob, subprocess, tempfile, time, hashlib, io
import numpy as np, imagecodecs as ic
from PIL import Image

D, SCX = sys.argv[1], sys.argv[2]
seqs = sys.argv[3:] or sorted(os.listdir(D))
TMP = tempfile.mkdtemp()

def scx_size(a):
    p, o = os.path.join(TMP, "f.png"), os.path.join(TMP, "f.scx")
    Image.fromarray(a).save(p, compress_level=0)
    t = time.perf_counter(); subprocess.run([SCX, "enc", p, o], check=True, stdout=subprocess.DEVNULL); t = time.perf_counter() - t
    return os.path.getsize(o), t

def webp(a): return len(ic.webp_encode(a, level=75, lossless=True, method=4))

def video(frames_glob, n, args, pix, ext):
    out = os.path.join(TMP, "v." + ext)
    t = time.perf_counter()
    subprocess.run(["ffmpeg", "-v", "error", "-y", "-framerate", "1", "-i", frames_glob] + args + ["-pix_fmt", pix, out], check=True)
    t = time.perf_counter() - t
    md5 = lambda src: subprocess.run(["ffmpeg", "-v", "error", "-i", src, "-pix_fmt", "rgb24", "-f", "framemd5", "-"],
                                     capture_output=True, text=True).stdout.splitlines()
    strip = lambda ls: [l.split(",")[-1] for l in ls if not l.startswith("#")]
    ok = strip(md5(frames_glob)) == strip(md5(out))
    return os.path.getsize(out) / n, t / n, ok

rows = []
for s in seqs:
    fs = sorted(glob.glob(os.path.join(D, s, "*.png")))
    fr = [np.ascontiguousarray(np.asarray(Image.open(f).convert("RGB"))) for f in fs]
    n = len(fr); h, w, _ = fr[0].shape
    r = {"seq": s, "frames": n, "size": f"{w}x{h}"}
    r["png"] = np.mean([len(ic.png_encode(a, level=6)) for a in fr])
    r["webp-ll"] = np.mean([webp(a) for a in fr])
    sz = [scx_size(a) for a in fr]
    r["scx"] = np.mean([x[0] for x in sz]); r["scx_ms"] = 1e3 * np.mean([x[1] for x in sz])
    refs, wrefs = [], []
    for i in range(1, n):
        st = np.ascontiguousarray(np.vstack([fr[i - 1], fr[i]]))
        refs.append(scx_size(st)[0] - sz[i - 1][0])
        wrefs.append(webp(st) - webp(fr[i - 1]))
    r["scx-ref"] = (sz[0][0] + sum(refs)) / n
    r["webp-ref"] = (webp(fr[0]) + sum(wrefs)) / n
    g = os.path.join(D, s, "%03d.png")
    r["x264rgb-ll"], r["x264_s"], ok1 = video(g, n, ["-c:v", "libx264rgb", "-qp", "0", "-preset", "medium", "-g", "60"], "rgb24", "mkv")
    r["x265-ll"], _, ok2 = video(g, n, ["-c:v", "libx265", "-x265-params", "lossless=1:keyint=60:log-level=error"], "gbrp", "mkv")
    r["ffv1"], _, ok3 = video(g, n, ["-c:v", "ffv1", "-level", "3"], "bgr0", "mkv")
    r["video_ok"] = ok1 and ok2 and ok3
    r["jpeg-q90"] = np.mean([len(ic.jpeg8_encode(a, level=90)) for a in fr])
    r["webp-q90"] = np.mean([len(ic.webp_encode(a, level=90)) for a in fr])
    rows.append(r); print(s, "done", flush=True)

cols = ["png", "webp-ll", "scx", "webp-ref", "scx-ref", "ffv1", "x264rgb-ll", "x265-ll", "jpeg-q90", "webp-q90"]
print(f"\nKB per frame (lossless unless noted)\n{'sequence':18}{'frames':>7}{'size':>11}" + "".join(f"{c:>11}" for c in cols) + "  video-ok")
for r in rows:
    print(f"{r['seq']:18}{r['frames']:7}{r['size']:>11}" + "".join(f"{r[c]/1024:11.1f}" for c in cols) + f"  {r['video_ok']}")
tot = {c: sum(r[c] * r["frames"] for r in rows) / sum(r["frames"] for r in rows) for c in cols}
print(f"{'ALL':18}{sum(r['frames'] for r in rows):7}{'':>11}" + "".join(f"{tot[c]/1024:11.1f}" for c in cols))
print("\nratio vs webp-ll: " + "  ".join(f"{c} {tot[c]/tot['webp-ll']:.2f}" for c in cols))
print("ms per frame: scx enc (CLI, incl. PNG read) %.1f, x264rgb %.1f" % (np.mean([r['scx_ms'] for r in rows]), 1e3 * np.mean([r["x264_s"] for r in rows])))
