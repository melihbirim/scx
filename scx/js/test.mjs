// Package smoke test: npm test (needs scx_wasm.wasm next to scx.js).
import { ScxEncoder, ScxDecoder, ScxPacketEncoder, ScxPacketDecoder, optimize } from "./scx.js";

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
// optimize reads pixels through a canvas, which is exact only for opaque ones (browser parts replaced here)
let pixels = px;
globalThis.createImageBitmap = async () => ({ width: w, height: h, close() {} });
globalThis.OffscreenCanvas = class { width = w; height = h; getContext() { return { drawImage() {}, getImageData: () => ({ data: pixels }) }; } };
const png = new Blob([new Uint8Array(1 << 20)], { type: "image/png" });
ok((await optimize(png)).type === "image/webp", "optimize makes an opaque png a webp");
for (const alpha of [0, 1, 254]) {
  pixels = px.slice();
  pixels[4 * 777 + 3] = alpha;
  ok((await optimize(png)).blob === png, "optimize keeps a png with transparency as is");
}

// Stream packets: the scripted session every implementation must agree on (scx-core/tests/packet.rs)
{
  const { readFile } = await import("node:fs/promises");
  const hex = (s) => Uint8Array.from(s.match(/../g), (b) => parseInt(b, 16));
  const lines = (await readFile(new URL("../scx-core/tests/packet_vectors.txt", import.meta.url), "utf8")).trimEnd().split(/\r?\n/);
  ok(lines.length === 19, "vector count");
  const pd = await ScxPacketDecoder.load(undefined, { maxPixels: 4096 });
  const check = await ScxPacketEncoder.load(undefined, { streamId: 0n });
  for (const [k, line] of lines.entries()) {
    const [want, packet, sum] = line.split(" ");
    const r = pd.push(hex(packet));
    ok(r.status.toUpperCase().replaceAll("-", "_") === want, `vector ${k}: ${r.status}`);
    if (r.status !== "ok") continue;
    // the same pixels as native: coded again as a key frame, the pixel checksum in the header matches
    const raw = r.channels === 4 ? r.rgba : r.rgba.filter((_, i) => i % 4 < 3);
    const again = check.encode(raw, r.width, r.height, r.channels, true);
    ok(hex(sum).reverse().every((b, i) => b === again[48 + i]), `vector ${k}: pixels`);
  }
  // wasm to wasm with losses, repeats and damage: every frame shown is the frame sent
  const pe = await ScxPacketEncoder.load(undefined, { streamId: 5n, keyInterval: 7 });
  const live = await ScxPacketDecoder.load(undefined, { streamId: 5n });
  let shown = 0;
  for (let k = 0; k < 60; k++) {
    px.fill(k, 4 * w * (k % h), 4 * w * (k % h) + 64);
    const p = pe.encode(px, w, h, 4, live.needsKeyframe && k % 2 === 0);
    if (k % 6 === 5) continue;
    if (k % 9 === 4) { p[20 + k] ^= 4; ok(live.push(p).status === "corrupt-packet", "damaged packet"); continue; }
    const r = live.push(p);
    ok(live.push(p).status === "duplicate", "repeat");
    ok(r.status === "ok" || r.status === "need-keyframe", `live ${k}: ${r.status}`);
    if (r.status === "ok") { shown++; ok(r.seq === BigInt(k) && r.streamId === 5n && r.rgba.every((b, i) => b === px[i]), `live ${k}: pixels`); }
  }
  ok(shown > 20 && shown < 50, "live frames shown");
  pd.free(); live.free(); pe.free(); check.free();
}
console.log("scx-codec: webp L0-L4, scx round trip, optimize passthrough and stream packets ok");
