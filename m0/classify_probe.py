"""Find a cheap photo/text tile rule: label tiles by actual cost (photo coder vs zstd-on-index proxy,
as M0 does), compute cheap features, report how well simple thresholds separate them."""
import glob, sys, numpy as np, imagecodecs as ic
from PIL import Image
from m0_estimate import photo_tile

T = 128
rows = []
for f in sorted(glob.glob(sys.argv[1] + "/*.png")):
    rgb = np.ascontiguousarray(np.asarray(Image.open(f).convert("RGB")))
    key = (rgb[..., 0].astype(np.int64) << 16) | (rgb[..., 1].astype(np.int64) << 8) | rgb[..., 2]
    Y = rgb.astype(np.int32) @ np.array([1, 2, 1]) // 4
    H, W = key.shape
    for y0 in range(0, H, T):
        for x0 in range(0, W, T):
            k = key[y0:y0 + T, x0:x0 + T]; yy = Y[y0:y0 + T, x0:x0 + T]
            n = k.size
            if k.shape[0] < 2 or k.shape[1] < 2:
                continue
            nov = (k[1:, 1:] != k[1:, :-1]) & (k[1:, 1:] != k[:-1, 1:])
            novel = nov.sum() / n
            col = len(np.unique(k)) / n
            if novel < 0.03:
                continue
            Nn, Ww, NW = yy[:-1, 1:], yy[1:, :-1], yy[:-1, :-1]
            pred = np.clip(Nn + Ww - NW, np.minimum(Nn, Ww), np.maximum(Nn, Ww))
            res = np.abs(yy[1:, 1:] - pred)
            smooth = (res[nov] <= 6).mean() if nov.any() else 1.0
            pb, _ = photo_tile(np.ascontiguousarray(rgb[y0:y0 + T, x0:x0 + T]))
            lz = 8 * len(ic.zstd_encode(np.ascontiguousarray(k).astype(np.uint32).tobytes(), level=3)) * 0.75
            rows.append((f.split('/')[-1].split('_')[0], novel, col, smooth, pb < lz, pb / n, lz / n))
a = np.array([(r[1], r[2], r[3], r[4]) for r in rows])
lab = a[:, 3] > 0
print(f"candidate tiles {len(a)}, photo-better {lab.sum()}")
for name, i in (("novel", 0), ("col", 1), ("smooth", 2)):
    print(f"{name:7} photo median {np.median(a[lab, i]):.3f}  text median {np.median(a[~lab, i]):.3f}")
best = None
for nv in (0.05, 0.1, 0.15, 0.2, 0.3):
    for sm in (0.3, 0.4, 0.5, 0.6, 0.7, 0.8):
        for cl in (0.0, 0.01, 0.03):
            pred = (a[:, 0] >= nv) & (a[:, 2] >= sm) & (a[:, 1] >= cl)
            # cost of mistakes (bits) using each tile's two costs
            loss = sum(abs(r[5] - r[6]) for r, p, l in zip(rows, pred, lab) if p != l)
            if best is None or loss < best[0]:
                best = (loss, nv, sm, cl, (pred != lab).sum())
print("best rule novel>=%.2f smooth>=%.2f col>=%.2f  errors=%d" % best[1:])
