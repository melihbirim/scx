// Package smoke test: npm test (needs scx_wasm.wasm next to scx.js).
import { ScxEncoder, ScxDecoder, optimize } from "./scx.js";

const enc = await ScxEncoder.load(), dec = await ScxDecoder.load();
const w = 211, h = 97, px = new Uint8Array(w * h * 4);
for (let i = 0; i < w * h; i++) {
  const x = i % w, y = (i / w) | 0;
  px.set([(x >> 3) * 20, (y >> 2) * 9, (x ^ y) & 255, 255], i * 4);
}
const ok = (c, m) => { if (!c) { console.error("FAIL", m); process.exit(1); } };
for (let level = 0; level <= 4; level++) {
  const webp = enc.webp(px, w, h, 4, level);
  const v = new DataView(webp.buffer, webp.byteOffset);
  ok(String.fromCharCode(...webp.subarray(0, 4)) === "RIFF" && String.fromCharCode(...webp.subarray(8, 16)) === "WEBPVP8L", "webp header");
  ok(v.getUint32(4, true) + 8 === webp.length && webp[20] === 0x2f, "webp size");
}
const s = enc.scx(px, w, h, 4, 1), r = dec.decode(s);
ok(r.status === "ok" && r.width === w && r.rgba.every((b, i) => b === px[i]), "scx round trip");
let threw = false;
try { enc.webp(px, w + 1, h); } catch { threw = true; }
ok(threw, "size mismatch rejected");
const svg = new Blob(["<svg xmlns='http://www.w3.org/2000/svg'/>"], { type: "image/svg+xml" });
const o = await optimize(svg);
ok(o.blob === svg && o.before === o.after, "optimize keeps svg as is");
console.log("scx-codec: webp L0-L4, scx round trip and optimize passthrough ok");
