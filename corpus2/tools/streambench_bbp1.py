"""Live packets: SCXP (scx.PacketEncoder/PacketDecoder) against BBM's BBP1 (bbm.StreamEncoder/StreamDecoder).
usage: python3 streambench_bbp1.py BBMDIR RUN.scxq [HOLD=1] [KEY=60]   (BBMDIR holds bbm.py and a built libbbm.so)
Same frames (each source frame shown HOLD times under a small moving block, as `scx stream --hold`), same
lost packets, and for both a key frame one frame after the receiver refuses a packet. CPU is process time of the
Python adapters, native work included. Every frame a receiver shows is compared with the source."""
import random, sys, time
import numpy as np
import scx

sys.path.insert(0, sys.argv[1])
import bbm

RUN, HOLD, KEY = sys.argv[2], int(sys.argv[3]) if len(sys.argv) > 3 else 1, int(sys.argv[4]) if len(sys.argv) > 4 else 60
src = scx.SequenceReader(RUN)
N = len(src) * HOLD


def capture(k):
    f = src[k // HOLD].copy()
    if HOLD > 1:
        h, w = f.shape[:2]
        x, y = k * 7 % (w - 12), k * 5 % (h - 12)
        f[y:y + 12, x:x + 12] ^= 255
    return f


class Scxp:
    def __init__(self, level):
        self.name, self.header = f"SCXP level {level}", 60
        self.enc, self.dec = scx.PacketEncoder(1, KEY, level=level), scx.PacketDecoder()

    def encode(self, f, key):
        return self.enc.encode(f, key=key), self.enc.last_was_key

    def decode(self, p):
        return self.dec.frame() if self.dec.push(p) == scx.PacketStatus.OK else None


class Bbp1:
    def __init__(self, mode):
        self.name, self.header = f"BBP1 {mode}", 40
        self.enc, self.dec = bbm.StreamEncoder(KEY, mode), bbm.StreamDecoder()

    def encode(self, f, key):
        return self.enc.encode(f, key=key), self.enc.last_was_key

    def decode(self, p):
        try:
            return self.dec.decode(p)
        except bbm.BbmError:
            return None


def run(make, loss):
    c, rnd = make(), random.Random(loss)
    size = keys = shown = wrong = 0
    te = td = 0.0
    ask = False
    for k in range(N):
        f = capture(k)
        t = time.process_time()
        p, key = c.encode(f, ask)
        te += time.process_time() - t
        ask = False
        size += len(p)
        keys += key
        if rnd.randrange(100) < loss:
            continue
        t = time.process_time()
        out = c.decode(p)
        td += time.process_time() - t
        if out is None:
            ask = True
        else:
            shown += 1
            wrong += not np.array_equal(out, f)
    return c.name, size, keys, shown, wrong, te, td, c.header


print(f"{RUN.split('/')[-1]}: {N} frames {src.shape}, hold {HOLD}, key interval {KEY}")
print("loss  method          bytes/frame  header  key frames  shown  wrong  encode ms/frame  decode ms/frame")
for loss in (0, 1, 5, 10, 20):
    for make in (lambda: Scxp(5), lambda: Scxp(0), lambda: Bbp1("compact"), lambda: Bbp1("fast")):
        name, size, keys, shown, wrong, te, td, header = run(make, loss)
        print(f"{loss:3}%  {name:14} {size / N:12.0f} {header:7} {keys:11} {shown:6} {wrong:6} {te * 1e3 / N:16.2f} {td * 1e3 / max(1, shown):16.2f}", flush=True)
