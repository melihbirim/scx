# SCX screen streamer

Streams a screen to browsers losslessly: the server codes each changed frame against the
previous one (SCX), sends it over a WebSocket, and the page decodes it with the SCX
WebAssembly decoder and draws it on a canvas. What the browser shows is exactly the captured
pixels.

```sh
pip install websockets mss pillow numpy
pip install ../../python                     # the scx package (or set PYTHONPATH and SCX_LIBRARY)
cargo build --release --target wasm32-unknown-unknown -p scx-wasm   # rustup target add wasm32-unknown-unknown
cp ../../target/wasm32-unknown-unknown/release/scx_wasm.wasm static/
python server.py                             # primary screen; --dir PNGDIR replays PNGs
# open http://127.0.0.1:8000
```

Options: `--fps 15`, `--key 300` (key frame interval), `--level`, `--threads`, `--verify` (the
page checks a SHA-256 of every frame against the server's), `--host` (default 127.0.0.1: it
streams your screen; expose it only on a network you trust).

How it works:

- Unchanged frames are not sent.
- A viewer that joins gets a key frame; a viewer that falls behind has its backlog dropped and
  is resynced with a key frame, so slow viewers do not hold back the others.
- `static/scx.js` (a link to `scx/js/scx.js`, the npm package `scx-codec`) wraps `scx_wasm.wasm` (no bindgen, no imports, ~620 KB, 180 KB gzipped):
  `ScxDecoder.load(url)`, `decode(bytes)` → RGBA for `ImageData`, `scxqFrames(file)` to play
  SCXQ files; `ScxEncoder.load(url)`, `webp(pixels, w, h, 4, level)` and `scx(...)` encode.

Measured in a headless Chromium (all frames verified bit-exact, two viewers, one joining late):

| Source | Sent | Per frame | Bandwidth | Raw RGB | Encode | Browser decode |
|---|---|---|---|---|---|---|
| Terminal running `top`, 1280×800 | 2 fps (screen changes) | 2.4–5.5 KB | 0.04–0.08 Mbit/s | 49 Mbit/s | 9 ms | 3–3.5 ms |
| Web page scrolling, 1920×1080 replay | 10.5 fps | 11–12 KB | ~1 Mbit/s | 520 Mbit/s | 11 ms | 6–7 ms |

Encode is before the check of every frame, which adds about 10% here.

Test of the decoder alone: `python test/make_ref.py DIR && node test/wasm_test.mjs DIR`.

## Encoding in the browser

`static/encode.html` (served at `/encode.html`, or by any static server from `static/`): drop,
paste or choose a screenshot and get a lossless WebP (levels 0-4) and an SCX file, made in the
page. The file is the same in every browser (`canvas.toBlob("image/webp")` is lossy by default).

```js
import { ScxEncoder } from "./scx.js";
const enc = await ScxEncoder.load("scx_wasm.wasm");
const img = ctx.getImageData(0, 0, w, h);
const webp = enc.webp(img.data, w, h, 4, 1);   // Uint8Array, a standard .webp file
```

The wasm encoders give the same bytes as the native ones (one thread). Test:
`python3 test/enc_ref.py PNGDIR DIR 0,1,2 && node test/enc_test.mjs DIR [WEBPDIR]`, then
`python3 webp_verify.py PNGDIR WEBPDIR` checks the files with libwebp.
