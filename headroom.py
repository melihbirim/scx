"""Headroom probe: cheap reversible transforms + zstd on non-photo screenshots. Size only (+ rough speed)."""
import glob, os, sys, time
import numpy as np, imagecodecs as ic
from PIL import Image

def colors(a):
    v = (a[..., 0].astype(np.uint32) << 16) | (a[..., 1].astype(np.uint32) << 8) | a[..., 2]
    return v

def palette_idx(a):
    v = colors(a).ravel()
    pal, idx = np.unique(v, return_inverse=True)  # sorted palette
    # order palette by frequency so common colors get small indices
    cnt = np.bincount(idx); order = np.argsort(-cnt); rank = np.empty_like(order); rank[order] = np.arange(len(order))
    idx = rank[idx]
    dt = np.uint8 if len(pal) <= 256 else np.uint16 if len(pal) <= 65536 else np.uint32
    return idx.astype(dt), len(pal)

def subleft(a):
    b = a.astype(np.int16); b[:, 1:] -= a[:, :-1].astype(np.int16); return (b & 255).astype(np.uint8)

def planar(a):
    return np.ascontiguousarray(a.transpose(2, 0, 1))

tests = {
    "zstd3 rgb": lambda a: ic.zstd_encode(a.tobytes(), level=3),
    "zstd3 planar": lambda a: ic.zstd_encode(planar(a).tobytes(), level=3),
    "zstd3 palidx": lambda a: ic.zstd_encode(palette_idx(a)[0].tobytes(), level=3),
    "zstd9 palidx": lambda a: ic.zstd_encode(palette_idx(a)[0].tobytes(), level=9),
    "zstd19 palidx": lambda a: ic.zstd_encode(palette_idx(a)[0].tobytes(), level=19),
    "zstd3 subleft": lambda a: ic.zstd_encode(subleft(a).tobytes(), level=3),
    "lz4hc palidx": lambda a: ic.lz4_encode(palette_idx(a)[0].tobytes(), level=9),
    "webp-def": lambda a: ic.webp_encode(a, level=75, lossless=True, method=4),
}
tot = {k: [0, 0, 0] for k in tests}
for f in sorted(glob.glob(sys.argv[1] + "/*.png")):
    if os.path.basename(f).startswith("mixed"):
        continue
    a = np.ascontiguousarray(np.asarray(Image.open(f).convert("RGB")))
    n = a.shape[0] * a.shape[1]
    _, ncol = palette_idx(a)
    print(f"{os.path.basename(f):14} colors={ncol}")
    for k, fn in tests.items():
        s = time.perf_counter(); b = fn(a); t = time.perf_counter() - s
        tot[k][0] += len(b); tot[k][1] += n; tot[k][2] += t
for k, (b, n, t) in tot.items():
    print(f"{k:16} {8*b/n:6.3f} bpp  {n/t/1e6:7.1f} Mpx/s (python incl. transform)")
