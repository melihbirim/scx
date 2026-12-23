"""Lossless codec benchmark on screenshots: size (bpp) + single-thread enc/dec speed (Mpx/s)."""
import glob, os, sys, time, subprocess, tempfile, json
import numpy as np, imagecodecs as ic
from PIL import Image

shots = sorted(glob.glob(sys.argv[1] + "/*.png"))
HALIC = sys.argv[2]
REPS = 3

def best(fn):
    t = 1e9
    for _ in range(REPS):
        s = time.perf_counter(); r = fn(); t = min(t, time.perf_counter() - s)
    return r, t

def raw_zstd(lvl):
    return (lambda a: ic.zstd_encode(a.tobytes(), level=lvl),
            lambda b, a: np.frombuffer(ic.zstd_decode(b), np.uint8).reshape(a.shape))

codecs = {
    "png(zlib6)": (lambda a: ic.png_encode(a, level=6), lambda b, a: ic.png_decode(b)),
    "qoi": (lambda a: ic.qoi_encode(a), lambda b, a: ic.qoi_decode(b)),
    "webp-z0": (lambda a: ic.webp_encode(a, level=0, lossless=True, method=0), lambda b, a: ic.webp_decode(b)),
    "webp-z6(def)": (lambda a: ic.webp_encode(a, level=75, lossless=True, method=4), lambda b, a: ic.webp_decode(b)),
    "webp-z9": (lambda a: ic.webp_encode(a, level=100, lossless=True, method=6), lambda b, a: ic.webp_decode(b)),
    "jxl-e1": (lambda a: ic.jpegxl_encode(a, lossless=True, effort=1, numthreads=1), lambda b, a: ic.jpegxl_decode(b, numthreads=1)),
    "jxl-e3": (lambda a: ic.jpegxl_encode(a, lossless=True, effort=3, numthreads=1), lambda b, a: ic.jpegxl_decode(b, numthreads=1)),
    "jxl-e7(def)": (lambda a: ic.jpegxl_encode(a, lossless=True, effort=7, numthreads=1), lambda b, a: ic.jpegxl_decode(b, numthreads=1)),
    "zstd3(raw)": raw_zstd(3),
    "zstd19(raw)": raw_zstd(19),
}
skip_slow = {"webp-z9", "jxl-e7(def)", "zstd19(raw)"}  # 1 rep for slow ones

res = {}  # codec -> category -> [bytes, px, enc_s, dec_s]
for f in shots:
    cat = os.path.basename(f).split("_")[0]
    a = np.ascontiguousarray(np.asarray(Image.open(f).convert("RGB")))
    px = a.shape[0] * a.shape[1]
    for name, (enc, dec) in codecs.items():
        REPS = 1 if name in skip_slow else 3
        b, te = best(lambda: enc(a))
        d, td = best(lambda: dec(b, a))
        assert np.array_equal(np.asarray(d)[..., :3], a), (name, f)
        r = res.setdefault(name, {}).setdefault(cat, [0, 0, 0, 0])
        r[0] += len(b); r[1] += px; r[2] += te; r[3] += td
    # oxipng (max effort-ish, size only, timed)
    with tempfile.TemporaryDirectory() as td_:
        src = os.path.join(td_, "i.png"); Image.fromarray(a).save(src)
        s = time.perf_counter(); subprocess.run([os.path.expanduser("~/.cargo/bin/oxipng"), "-o", "4", "-t", "1", "-q", src], check=True); te = time.perf_counter() - s
        s = time.perf_counter(); Image.open(src).load(); tdd = time.perf_counter() - s
        r = res.setdefault("oxipng-o4", {}).setdefault(cat, [0, 0, 0, 0]); r[0] += os.path.getsize(src); r[1] += px; r[2] += te; r[3] += tdd
    print(".", end="", flush=True)
print()
json.dump(res, open("results.json", "w"), indent=1)

cats = sorted({c for v in res.values() for c in v})
print(f"{'codec':14}" + "".join(f"{c:>8}" for c in cats) + f"{'ALL bpp':>9}{'enc Mpx/s':>10}{'dec Mpx/s':>10}")
for name, v in res.items():
    tot = np.sum([v[c] for c in v], axis=0)
    print(f"{name:14}" + "".join(f"{8*v[c][0]/v[c][1]:8.3f}" if c in v else " " * 8 for c in cats)
          + f"{8*tot[0]/tot[1]:9.3f}{tot[1]/tot[2]/1e6:10.1f}{tot[1]/tot[3]/1e6:10.1f}")
