"""Calibrate PHOTO-mode variants on pure photos vs WebP / JXL e1 / JXL e3 (bpp)."""
import numpy as np, imagecodecs as ic
from numba import njit
from skimage import data
from m0_estimate import hybrid, ent, ycocg, photo_code as code

def bits(rgb, v):
    cnt = np.zeros((3, 48, 64), np.int64)
    b = float(code(ycocg(rgb), v, cnt))
    return b + sum(ent(cnt[ch, c], 6) for ch in range(3) for c in range(48))

imgs = {"coffee": data.coffee(), "astronaut": data.astronaut(), "chelsea": data.chelsea(), "rocket": data.rocket()}
print(f"{'img':10} {'v0':>6} {'v1':>6} {'v2':>6} {'webp':>6} {'jxl-e1':>7} {'jxl-e3':>7}")
tot = np.zeros(6); px = 0
for k, im in imgs.items():
    im = np.ascontiguousarray(im[..., :3]); n = im.shape[0] * im.shape[1]; px += n
    r = [bits(im, v) for v in (0, 1, 2)]
    r += [8 * len(ic.webp_encode(im, level=75, lossless=True, method=4)),
          8 * len(ic.jpegxl_encode(im, lossless=True, effort=1)), 8 * len(ic.jpegxl_encode(im, lossless=True, effort=3))]
    tot += r
    print(f"{k:10} " + " ".join(f"{x/n:6.3f}" for x in r))
print(f"{'ALL':10} " + " ".join(f"{x/px:6.3f}" for x in tot))
