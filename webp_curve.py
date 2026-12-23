import glob, time, sys, numpy as np, imagecodecs as ic
from PIL import Image
P = [(0,0),(1,20),(2,25),(3,30),(3,50),(4,50),(4,75),(4,90),(5,90)]  # libwebp lossless presets z0..z8 (method, quality)
imgs = [np.asarray(Image.open(f).convert("RGBA" if Image.open(f).mode in ("RGBA","LA","PA") else "RGB")) for f in sorted(glob.glob("corpus2/shots/*.png"))]
px = sum(a.shape[0]*a.shape[1] for a in imgs)
# usage: python3 webp_curve.py  (from the repo root; reads corpus2/shots)
print(f"{len(imgs)} images, {px/1e6:.1f} Mpx", flush=True)
print("preset  m   q    bpp    enc Mpx/s  dec Mpx/s", flush=True)
for z,(m,q) in enumerate(P):
    nbytes=0; te=td=0
    for a in imgs:
        t=time.perf_counter(); d=ic.webp_encode(a, level=q, lossless=True, method=m, numthreads=1); te+=time.perf_counter()-t
        t=time.perf_counter(); b=ic.webp_decode(d); td+=time.perf_counter()-t
        assert np.array_equal(b[..., :a.shape[2]], a) and (a.shape[2]==4 or b.shape[2]==3 or (b[...,3]==255).all())
        nbytes+=len(d)
    print(f"z{z}     {m}  {q:3d}  {nbytes*8/px:.3f}  {px/te/1e6:8.1f}  {px/td/1e6:8.1f}", flush=True)
