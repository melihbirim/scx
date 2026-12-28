# scx-codec

Lossless image encoding in WebAssembly. Browser and Node 18+. No dependencies.

- **WebP encoder.** Writes standard lossless WebP, the same file in every browser and in Node.
  `canvas.toBlob("image/webp")` is lossy by default; Chromium is lossless at quality 1. On 90
  screenshots: 0.523 vs 0.529 bpp for libwebp's default, ~27 Mpx/s, 2.4x libwebp native. App
  windows can come out up to 9% larger.
- **SCX encoder and decoder.** Lossless codec for screenshots and screenshot sequences.

Output is byte-identical to the native Rust encoders.

**Alpha.** The API may change before 1.0. Stored SCX files stay readable: every release reads what earlier
releases wrote. WebP output is standard WebP.

```sh
npm i scx-codec
```

**Use 0.3.2 or later.** Versions before 0.3.1 can write an `.scx` or `.scxq` file that only 0.4.1 and later can decode,
without an error: about 1 in 1,000 desktop screenshots. Good files written by them still read fine.
Before 0.3.2, the stream decoder can show old pixels after a damaged frame, and `optimize()` can change
the colors of transparent PNG pixels.

## Encode WebP

```js
import { ScxEncoder } from "scx-codec";

// loads the bundled scx_wasm.wasm
const enc = await ScxEncoder.load();

// any RGBA, RGB or gray bytes
const img = ctx.getImageData(0, 0, w, h);

// arguments: pixels, width, height, channels (4 = RGBA), level 0 (fast) to 4 (small)
// returns a Uint8Array
const webp = enc.webp(img.data, w, h, 4, 1);
```

## Decode SCX

```js
import { ScxDecoder, ScxSequence } from "scx-codec";

const dec = await ScxDecoder.load();
// { status: "ok", width, height, rgba }
const r = dec.decode(bytes);

// a sequence file: any frame, in any order
const seq = new ScxSequence(await ScxDecoder.load(), fileBytes);
const f = seq.frame(seq.length - 1);
```

A file saved by `scx recover` can lack frames. `seq.missing` lists the gaps as `[first frame, count]`, and `seq.frame(k)` throws
for a frame in one. The others keep their numbers.

Frames of a stream decode in order. After a damaged frame, `decode` returns `need-key` until the next key
frame. It can't see that a frame never arrived. If your transport can lose, repeat or reorder
frames, use packets:

```js
import { ScxPacketDecoder, ScxPacketEncoder } from "scx-codec";

const dec = await ScxPacketDecoder.load();            // { streamId: 7n } decodes only that stream
ws.onmessage = (m) => {
  const r = dec.push(new Uint8Array(m.data));         // one packet = one message
  if (r.status === "ok") ctx.putImageData(new ImageData(r.rgba, r.width, r.height), 0, 0);
  else if (dec.needsKeyframe) ws.send("key");         // your own message to the sender
};

const enc = await ScxPacketEncoder.load(undefined, { keyInterval: 60, level: 0 });
ws.send(enc.encode(imageData.data, width, height, 4, viewerAskedForKey));
```

`push` never throws on bad data and gives a frame only when it is exactly the sender's; any other
status (`need-keyframe`, `duplicate`, `out-of-order`, `corrupt-packet`, `invalid-reference`,
`unsupported-version`, `wrong-stream`, `too-large`) leaves the last frame up. The packets are the
ones the Rust, C and Python packet encoders write: [STREAM_PROTOCOL.md](../STREAM_PROTOCOL.md).

## Show SCX in a page

Browsers don't read SCX. These decode it to a PNG a normal `<img>` shows.

```js
import { defineScxImg, scxToURL } from "scx-codec";

defineScxImg();                                 // then: <scx-img src="shot.scx" alt="...">
img.src = await scxToURL("shot.scx");           // or set any <img> yourself
```

## Shrink images before upload

```js
import { optimize } from "scx-codec";

const { blob, type, before, after } = await optimize(file);
```

- PNG: lossless WebP, same pixels.
- JPEG: the browser's lossy WebP (`quality`, default 0.85), only if smaller.
- SVG and anything else: returned as is.
- Never returns a bigger file.
- A PNG with transparency is returned as is: a canvas would change its colors.

## Notes

- Encoding runs on the calling thread. Use a Web Worker for large images.
- `scxToURL`, `<scx-img>` and `optimize` need a browser. The codecs run in Node too.
- `load()` takes nothing (bundled file), a URL, the bytes, or a `WebAssembly.Module`.

Source and benchmarks: https://github.com/melihbirim/scx. Python: `pip install scx-codec`.
BSD-3-Clause.
