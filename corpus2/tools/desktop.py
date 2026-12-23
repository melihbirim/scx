"""Compose full-desktop screenshots: wallpaper + overlapping windows with shadows + taskbar.

usage: python3 desktop.py SHOTDIR N
Windows are crops (not rescales) of existing shots, so text stays pixel-exact.
Wallpapers: smooth gradient blobs (like OS defaults) or an upscaled photo with sensor grain.
"""
import os, sys, glob, random
import numpy as np
from PIL import Image, ImageDraw, ImageFilter
from skimage import data as skdata

D, N = sys.argv[1], int(sys.argv[2])
rng = np.random.default_rng(11); random.seed(11)
src = [f for f in sorted(glob.glob(os.path.join(D, "*.png"))) if not os.path.basename(f).startswith("desk_")]

def wallpaper(w, h, k):
    if k % 2 == 0:
        y, x = np.mgrid[0:h, 0:w].astype(np.float32)
        img = np.zeros((h, w, 3), np.float32) + rng.uniform(20, 80, 3)
        for _ in range(5):
            cx, cy, r = rng.uniform(0, w), rng.uniform(0, h), rng.uniform(.2, .6) * w
            img += np.exp(-((x - cx) ** 2 + (y - cy) ** 2) / (2 * r * r))[..., None] * rng.uniform(40, 170, 3)
        img += rng.normal(0, 1.2, img.shape)  # dithering, as real wallpapers have
        return Image.fromarray(np.clip(img, 0, 255).astype(np.uint8))
    ph = [skdata.astronaut, skdata.coffee, skdata.chelsea, skdata.rocket][k // 2 % 4]()
    im = Image.fromarray(ph).convert("RGB").resize((w, h), Image.BICUBIC)
    a = np.asarray(im).astype(np.float32) + rng.normal(0, 3, (h, w, 3))
    return Image.fromarray(np.clip(a, 0, 255).astype(np.uint8))

def window(shot, ww, wh, dark):
    im = Image.open(shot).convert("RGB")
    x0 = random.randint(0, max(0, im.width - ww)); y0 = random.randint(0, max(0, im.height - wh))
    body = im.crop((x0, y0, x0 + ww, y0 + wh))
    win = Image.new("RGB", (ww, wh + 32), (45, 45, 48) if dark else (236, 236, 236))
    d = ImageDraw.Draw(win)
    for i, c in enumerate([(255, 95, 87), (254, 188, 46), (40, 200, 64)]):
        d.ellipse((12 + 20 * i, 10, 24 + 20 * i, 22), fill=c)
    d.text((ww // 2 - 60, 9), os.path.basename(shot)[:-4], fill=(200, 200, 200) if dark else (60, 60, 60))
    win.paste(body, (0, 32))
    mask = Image.new("L", win.size, 0); ImageDraw.Draw(mask).rounded_rectangle((0, 0, ww - 1, wh + 31), 10, fill=255)
    return win, mask

for k in range(N):
    W, H = [(1920, 1080), (2560, 1440), (2880, 1800), (1920, 1200)][k % 4]
    desk = wallpaper(W, H, k).convert("RGBA")
    for _ in range(random.randint(2, 4)):
        ww, wh = random.randint(W // 3, int(W * .7)), random.randint(H // 3, int(H * .75))
        x, y = random.randint(0, W - ww), random.randint(30, H - wh - 80)
        win, mask = window(random.choice(src), ww, wh, k % 3 == 0)
        sh = Image.new("RGBA", desk.size, (0, 0, 0, 0))
        ImageDraw.Draw(sh).rounded_rectangle((x - 4, y + 6, x + ww + 4, y + wh + 44), 12, fill=(0, 0, 0, 110))
        desk = Image.alpha_composite(desk, sh.filter(ImageFilter.GaussianBlur(18)))
        desk.paste(win, (x, y), mask)
    d = ImageDraw.Draw(desk)
    d.rectangle((0, 0, W, 26), fill=(20, 20, 20, 255) if k % 2 else (240, 240, 240, 255))  # menu bar
    d.text((W - 120, 7), "Sun 14:%02d" % random.randint(0, 59), fill=(220, 220, 220) if k % 2 else (20, 20, 20))
    dx = W // 2 - 300
    d.rounded_rectangle((dx, H - 70, dx + 600, H - 8), 16, fill=(60, 60, 70, 255))  # dock
    for i in range(10):
        d.rounded_rectangle((dx + 14 + 58 * i, H - 62, dx + 60 + 58 * i, H - 16), 10,
                            fill=tuple(int(c) for c in rng.integers(40, 250, 3)))
    desk.convert("RGB").save(os.path.join(D, f"desk_{k}.png"))
    print("shot", f"desk_{k}")
