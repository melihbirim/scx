"""Writes raw RGBA pixels of each PNG and the native encoders' output, for enc_test.mjs.
usage: python3 enc_ref.py PNGDIR OUTDIR [LEVELS]   (LEVELS e.g. 0,1,2; default 0,1)"""
import glob, hashlib, json, os, sys
import numpy as np
from PIL import Image
import scx

png_dir, out_dir = sys.argv[1], sys.argv[2]
levels = [int(x) for x in (sys.argv[3] if len(sys.argv) > 3 else "0,1").split(",")]
os.makedirs(out_dir, exist_ok=True)
ref = {}
for f in sorted(glob.glob(os.path.join(png_dir, "*.png"))):
    name = os.path.basename(f)[:-4]
    a = np.ascontiguousarray(np.asarray(Image.open(f).convert("RGBA")))
    open(os.path.join(out_dir, name + ".rgba"), "wb").write(a.tobytes())
    md5 = lambda b: hashlib.md5(b).hexdigest()
    ref[name] = {
        "w": a.shape[1], "h": a.shape[0],
        "webp": {l: md5(scx.encode_webp(a, level=l)) for l in levels},
        "scx": md5(scx.encode(a, level=1)),
    }
json.dump({"levels": levels, "files": ref}, open(os.path.join(out_dir, "enc_ref.json"), "w"))
print(f"{len(ref)} images, levels {levels}")
