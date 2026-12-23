"""Check every WebP in OUTDIR decodes (libwebp, via imagecodecs) to the matching PNG in PNGDIR.
usage: python3 webp_verify.py PNGDIR OUTDIR"""
import glob, os, sys
import imagecodecs as ic
import numpy as np
from PIL import Image

png_dir, out_dir = sys.argv[1], sys.argv[2]
files = sorted(glob.glob(os.path.join(out_dir, "*.webp")))
bad = 0
for f in files:
    src = np.asarray(Image.open(os.path.join(png_dir, os.path.basename(f)[:-5] + ".png")).convert("RGBA"))
    d = ic.webp_decode(open(f, "rb").read())
    if d.shape[2] == 3:
        d = np.dstack([d, np.full(d.shape[:2], 255, np.uint8)])
    if not np.array_equal(d, src):
        bad += 1
        print("MISMATCH", f)
print(f"libwebp {ic.webp_version()}: {len(files)} files, {bad} mismatches")
sys.exit(1 if bad or not files else 0)
