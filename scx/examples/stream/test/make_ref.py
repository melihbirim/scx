"""Writes synthetic sequences (RGB, RGBA, gray) and the md5 of each frame's RGBA, for wasm_test.mjs."""
import hashlib, json, os, sys
import numpy as np
import scx

out_dir = sys.argv[1]
rng = np.random.default_rng(7)
y, x = np.mgrid[0:200, 0:320]
refs = {}
for mode, ch in (("rgb", 3), ("rgba", 4), ("gray", 1)):
    base = np.where((x // 6 + y // 9) % 5 == 0, 30, 230).astype(np.uint8)
    frames = []
    for t in range(16):
        f = np.repeat(base[:, :, None], ch, 2).copy()
        f[40:90, 10 + 9 * t:90 + 9 * t] = (np.arange(ch) * 60 + t * 23) % 256
        f[150:190, 200:300] = rng.integers(0, 256, (40, 100, ch), dtype=np.uint8)  # photo-like block
        f[:8] = ((x[:8, :, None] + 5 * t) * 3 + np.arange(ch)) % 256
        frames.append(f[:, :, 0] if ch == 1 else f)
    for name, opt in ((mode, {"key_interval": 6}), (mode + "_group", {"group": 6}), (mode + "_archive", {"group": 6, "recoverable": True})):
        w = scx.SequenceWriter(**opt)
        for f in frames:
            w.add(f)
        data = w.finish()
        open(f"{out_dir}/{name}.scxq", "wb").write(data)
    # the archive again, saved without its middle group
    data = bytearray(data)
    data[scx.recover_archive(bytes(data))["recovered_groups"][1]["offset"] + 60] ^= 1
    open(f"{out_dir}/{mode}_damaged", "wb").write(data)
    os.path.exists(f"{out_dir}/{mode}_saved") and os.unlink(f"{out_dir}/{mode}_saved")
    scx.recover_archive(bytes(data), f"{out_dir}/{mode}_saved")

    def rgba(f):
        if f.ndim == 2:
            f = np.stack([f, f, f, np.full_like(f, 255)], -1)
        elif f.shape[2] == 3:
            f = np.concatenate([f, np.full(f.shape[:2] + (1,), 255, np.uint8)], -1)
        return hashlib.md5(f.tobytes()).hexdigest()

    refs[mode] = refs[mode + "_group"] = refs[mode + "_archive"] = [rgba(f) for f in frames]
json.dump(refs, open(f"{out_dir}/ref.json", "w"))
