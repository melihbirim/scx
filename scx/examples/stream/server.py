"""SCX screen streamer: captures a screen (or replays a folder of PNGs), codes each changed frame
against the previous one and sends it over a WebSocket; browsers decode it with scx-wasm.

    pip install websockets mss pillow numpy  (+ the scx package: scx/python)
    cargo build --release --target wasm32-unknown-unknown -p scx-wasm
    cp ../../target/wasm32-unknown-unknown/release/scx_wasm.wasm static/
    python server.py                    # your primary screen
    python server.py --dir PNGDIR       # replay a folder of same-size PNGs
    open http://127.0.0.1:8000

Lossless: the browser shows exactly the captured pixels (--verify checks it per frame).
Binds to 127.0.0.1: it streams your screen. Use --host only on a network you trust.
"""
import argparse
import asyncio
import concurrent.futures
import glob
import hashlib
import json
import mimetypes
import os
import sys
import time
from pathlib import Path

import numpy as np
from websockets.asyncio.server import serve
from websockets.datastructures import Headers
from websockets.http11 import Response

import scx

STATIC = Path(__file__).resolve().parent / "static"
FILES = {"/": "index.html", "/index.html": "index.html", "/encode.html": "encode.html", "/scx.js": "scx.js", "/scx_wasm.wasm": "scx_wasm.wasm"}
mimetypes.add_type("application/wasm", ".wasm")
mimetypes.add_type("text/javascript", ".js")


class ScreenSource:
    """Primary screen (or --screen N) via mss; on Linux the X display in $DISPLAY."""

    def __init__(self, n):
        import mss  # imported here so --dir works without it

        self.sct = mss.MSS() if hasattr(mss, "MSS") else mss.mss()
        self.mon = self.sct.monitors[n]
        self.size = (self.mon["width"], self.mon["height"])

    def grab(self):
        shot = self.sct.grab(self.mon)
        bgra = np.frombuffer(shot.raw, np.uint8).reshape(shot.height, shot.width, 4)
        return np.ascontiguousarray(bgra[:, :, 2::-1])  # RGB


class DirSource:
    """Same-size PNGs in name order, looped."""

    def __init__(self, d):
        from PIL import Image

        files = sorted(glob.glob(os.path.join(d, "*.png")))
        if not files:
            sys.exit(f"no PNGs in {d}")
        self.frames = [np.asarray(Image.open(f).convert("RGB")) for f in files]
        if len({f.shape for f in self.frames}) != 1:
            sys.exit("PNGs differ in size")
        self.size = (self.frames[0].shape[1], self.frames[0].shape[0])
        self.k = 0

    def grab(self):
        f = self.frames[self.k % len(self.frames)]
        self.k += 1
        return f


class Viewer:
    def __init__(self, ws):
        self.ws = ws
        self.q = asyncio.Queue(maxsize=8)
        self.synced = False  # has had a key frame since joining or since its last drop


class Streamer:
    def __init__(self, args, source):
        self.args, self.source = args, source
        self.viewers = set()
        self.need_key = False
        self.pool = concurrent.futures.ThreadPoolExecutor(2)  # ctypes releases the GIL
        self.stats = {"frames": 0, "keys": 0, "bytes": 0, "skipped": 0, "enc_ms": 0.0}

    def hello(self):
        w, h = self.source.size
        return json.dumps({"type": "hello", "width": w, "height": h, "fps": self.args.fps, "verify": self.args.verify})

    async def handler(self, ws):
        v = Viewer(ws)
        self.viewers.add(v)
        self.need_key = True  # the newcomer needs a key frame
        print(f"viewer joined ({len(self.viewers)})", flush=True)
        try:
            await ws.send(self.hello())
            while True:
                for msg in await v.q.get():
                    await ws.send(msg)
        except Exception:
            pass
        finally:
            self.viewers.discard(v)
            print(f"viewer left ({len(self.viewers)})", flush=True)

    def broadcast(self, msgs, key):
        for v in list(self.viewers):
            if not v.synced and not key:
                continue  # a frame coded against one it never had: wait for a key frame
            try:
                v.q.put_nowait(msgs)
                v.synced = True
            except asyncio.QueueFull:
                # too slow: drop its backlog and resync it with a key frame
                while not v.q.empty():
                    v.q.get_nowait()
                v.synced = False
                self.need_key = True

    async def capture(self):
        loop = asyncio.get_running_loop()
        enc = scx.StreamEncoder(key_interval=self.args.key, level=self.args.level, threads=self.args.threads)
        prev, period, t_log = None, 1.0 / self.args.fps, time.monotonic()
        while True:
            t0 = time.monotonic()
            frame = await loop.run_in_executor(self.pool, self.source.grab)
            want_key = self.need_key
            if not self.viewers:
                prev = None  # nothing to send; the next viewer starts with a key frame
            elif want_key or prev is None or not np.array_equal(frame, prev):
                self.need_key = False
                te = time.perf_counter()
                data = await loop.run_in_executor(self.pool, enc.encode, frame, want_key)
                self.stats["enc_ms"] += (time.perf_counter() - te) * 1e3
                key = enc.last_was_key
                msgs = [data]
                if self.args.verify:  # hash of the RGBA the browser should draw
                    rgba = np.concatenate([frame, np.full(frame.shape[:2] + (1,), 255, np.uint8)], 2)
                    msgs.append(json.dumps({"type": "sha256", "hex": hashlib.sha256(rgba.tobytes()).hexdigest()}))
                self.broadcast(msgs, key)
                prev = frame
                s = self.stats
                s["frames"] += 1
                s["keys"] += key
                s["bytes"] += len(data)
            else:
                self.stats["skipped"] += 1
            if time.monotonic() - t_log >= 5:
                s, dt = self.stats, time.monotonic() - t_log
                if s["frames"]:
                    w, h = self.source.size
                    print(f"{s['frames'] / dt:5.1f} fps sent ({s['skipped']} unchanged skipped, {s['keys']} key)  "
                          f"{s['bytes'] / s['frames'] / 1024:6.1f} KB/frame  {s['bytes'] * 8 / dt / 1e6:6.2f} Mbit/s  "
                          f"(raw RGB {w * h * 3 * s['frames'] * 8 / dt / 1e6:.0f} Mbit/s)  encode {s['enc_ms'] / s['frames']:.1f} ms",
                          flush=True)
                self.stats = {k: 0 for k in s}
                t_log = time.monotonic()
            await asyncio.sleep(max(0.0, period - (time.monotonic() - t0)))


def static_files(connection, request):
    if request.headers.get("Upgrade", "").lower() == "websocket":
        return None
    name = FILES.get(request.path.split("?")[0])
    if name is None or not (STATIC / name).is_file():
        return connection.respond(404, "not found\n")
    body = (STATIC / name).read_bytes()
    ctype = mimetypes.guess_type(name)[0] or "application/octet-stream"
    return Response(200, "OK", Headers({"Content-Type": ctype, "Content-Length": str(len(body)), "Cache-Control": "no-store"}), body)


async def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--dir", help="replay the PNGs in this folder instead of the screen")
    ap.add_argument("--screen", type=int, default=1, help="mss monitor number (1 = primary)")
    ap.add_argument("--fps", type=float, default=15)
    ap.add_argument("--key", type=int, default=300, help="key frame interval, in sent frames")
    ap.add_argument("--level", type=int, default=5)
    ap.add_argument("--threads", type=int, default=4)
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=8000)
    ap.add_argument("--verify", action="store_true", help="send a hash per frame; the page checks it")
    args = ap.parse_args()
    if not (STATIC / "scx_wasm.wasm").is_file():
        sys.exit("static/scx_wasm.wasm missing: build scx-wasm first (see the top of this file)")
    source = DirSource(args.dir) if args.dir else ScreenSource(args.screen)
    st = Streamer(args, source)
    async with serve(st.handler, args.host, args.port, process_request=static_files, compression=None, max_size=None):
        print(f"streaming {source.size[0]}x{source.size[1]} at up to {args.fps} fps on http://{args.host}:{args.port}", flush=True)
        await st.capture()


if __name__ == "__main__":
    try:
        asyncio.run(main())
    except KeyboardInterrupt:
        pass
