// Package smoke test: npm test (needs scx_wasm.wasm next to scx.js).
import { deflateSync } from "node:zlib";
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
// optimize reads pixels through a canvas, which is exact only for opaque ones (browser parts replaced here)
let pixels = px;
globalThis.createImageBitmap = async () => ({ width: w, height: h, close() {} });
globalThis.OffscreenCanvas = class { width = w; height = h; getContext() { return { drawImage() {}, getImageData: () => ({ data: pixels }) }; } };
const png = new Blob([new Uint8Array(1 << 20)], { type: "image/png" });
ok((await optimize(png)).type === "image/webp", "optimize makes an opaque png a webp");
pixels = px.slice();
pixels[4 * 777 + 3] = 254;
ok((await optimize(png)).blob === png, "optimize keeps a transparent png it can't read as is");

// PNGs with transparency are read without the canvas, which here gives wrong colors, as a real one does
const be = (...v) => v.flatMap((n) => [n >>> 24, (n >> 16) & 255, (n >> 8) & 255, n & 255]);
const chunk = (type, d) => [...be(d.length), ...Buffer.from(type), ...d, 0, 0, 0, 0];
// rows: packed samples; every row is filtered another way (0-4). A big text chunk makes the file larger than its WebP.
function makePng(color, depth, bpp, rows, extra = [], interlaced = 0) {
  const raw = rows.flatMap((row, y) => [y % 5, ...row.map((s, i) => {
    const l = row[i - bpp] ?? 0, u = rows[y - 1]?.[i] ?? 0, c = (i >= bpp && rows[y - 1]?.[i - bpp]) || 0;
    const p = l + u - c, paeth = [l, u, c].reduce((a, b) => (Math.abs(p - b) < Math.abs(p - a) ? b : a));
    return (s - [0, l, u, (l + u) >> 1, paeth][y % 5]) & 255;
  })]);
  const z = deflateSync(Uint8Array.from(raw)), cut = z.length >> 1;
  return new Blob([Uint8Array.from([137, 80, 78, 71, 13, 10, 26, 10, ...chunk("IHDR", [...be(w, h), depth, color, 0, 0, interlaced]),
    ...extra.flat(), ...chunk("tEXt", new Array(50000).fill(65)), ...chunk("IDAT", [...z.subarray(0, cut)]), ...chunk("IDAT", [...z.subarray(cut)]), ...chunk("IEND", [])])], { type: "image/png" });
}
const grid = (f) => Array.from({ length: h }, (_, y) => Array.from({ length: w }, (_, x) => f(x, y)));
const pack = (row, depth) => { // samples of under 8 bits to bytes
  const o = new Array(Math.ceil((row.length * depth) / 8)).fill(0);
  row.forEach((s, x) => { o[(x * depth) >> 3] |= s << (8 - depth - ((x * depth) & 7)); });
  return o;
};
const rgba = grid((x, y) => [(x * 7) & 255, (x ^ y) & 255, (x * y) & 255, (x + 3 * y) & 255]);
const ga = grid((x, y) => [(x * y) & 255, (x + y) & 255]);
const rgb = grid((x, y) => (x % 9 ? [x, y, (x * y) & 255] : [1, 2, 3]));
const cases = [
  ["rgba", 6, 8, 4, rgba.map((r) => r.flat()), [], rgba],
  ["gray + alpha", 4, 8, 2, ga.map((r) => r.flat()), [], ga.map((r) => r.map(([g, a]) => [g, g, g, a]))],
  ["rgb + one clear color", 2, 8, 3, rgb.map((r) => r.flat()), [chunk("tRNS", [0, 1, 0, 2, 0, 3])], rgb.map((r) => r.map((p) => [...p, p.join() === "1,2,3" ? 0 : 255]))],
];
for (const depth of [1, 2, 4, 8]) {
  const s = grid((x, y) => (x * 5 + (y >> 1)) % (1 << depth)), rows = s.map((r) => pack(r, depth)), n = 1 << depth;
  const pal = Array.from({ length: n }, (_, i) => [(i * 37) & 255, 255 - i, i]);
  cases.push([`palette, ${depth} bits`, 3, depth, 1, rows, [chunk("PLTE", pal.flat()), chunk("tRNS", [128])], s.map((r) => r.map((i) => [...pal[i], i ? 255 : 128]))]);
  cases.push([`gray, ${depth} bits`, 0, depth, 1, rows, [chunk("tRNS", [0, 1])], s.map((r) => r.map((g) => [...new Array(3).fill((g * 255) / (n - 1)), g === 1 ? 0 : 255]))]);
}
for (const [name, color, depth, bpp, rows, extra, want] of cases) {
  const exact = Uint8Array.from(want.flat(2));
  pixels = exact.map((b, i) => (i % 4 === 3 ? b : b ^ 1));
  const r = await optimize(makePng(color, depth, bpp, rows, extra));
  ok(r.type === "image/webp" && r.after < r.before, `optimize shrinks a transparent png: ${name}`);
  ok(Buffer.from(await r.blob.arrayBuffer()).equals(enc.webp(exact, w, h, 4, 1)), `optimize keeps the exact pixels: ${name}`);
}
const flat = rgba.map((r) => r.flat());
pixels = Uint8Array.from(flat.flat());
ok((await optimize(makePng(6, 8, 4, flat, [chunk("gAMA", be(45455))]))).type === "image/webp", "the sRGB gamma is fine");
for (const type of ["iCCP", "cICP", "eXIf", "acTL", "gAMA"]) {
  const f = makePng(6, 8, 4, flat, [chunk(type, be(100000))]);
  ok((await optimize(f)).blob === f, `optimize keeps a transparent png with ${type} as is`);
}
for (const f of [makePng(6, 8, 4, flat, [], 1), makePng(6, 16, 8, flat), makePng(6, 8, 4, flat.slice(1))]) {
  ok((await optimize(f)).blob === f, "optimize keeps an interlaced, 16-bit or short transparent png as is");
}
console.log("scx-codec: webp L0-L4, scx round trip and optimize ok");
