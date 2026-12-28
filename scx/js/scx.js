// SCX decoder and lossless WebP/SCX encoders for browsers and Node (ES module) over
// scx_wasm.wasm (crate scx-wasm). npm package "scx-codec". BSD-3-Clause.
//
// load() with no argument uses the scx_wasm.wasm next to this file (Node reads it from disk;
// browsers and bundlers fetch it); or pass a URL, the bytes or a compiled WebAssembly.Module.
//
//   const dec = await ScxDecoder.load();
//   const r = dec.decode(frameBytes);   // Uint8Array holding one coded frame
//   if (r.status === "ok") ctx.putImageData(new ImageData(r.rgba, r.width, r.height), 0, 0);
//
// Encoders (same .wasm):
//
//   const enc = await ScxEncoder.load();
//   const img = ctx.getImageData(0, 0, w, h);
//   const webp = enc.webp(img.data, w, h, 4, 1);   // Uint8Array: a standard lossless .webp file
//   const scx = enc.scx(img.data, w, h, 4, 1);      // Uint8Array: an SCX image
//
// Frames decode in order; each may be coded against the previous one. After a broken frame, decode
// returns "need-key" until the next key frame. It cannot see that a frame never arrived: if your
// transport can lose frames, number them and call reset() after a gap. r.rgba is a view into the
// decoder's memory, valid until the next call: copy it to keep it.

const OK = 0, ERR = 1, NEED_KEY = 2;

async function instantiate(source) {
  source ??= new URL("./scx_wasm.wasm", import.meta.url);
  if (source instanceof URL && source.protocol === "file:") {
    const { readFile } = await import("node:fs/promises");
    source = await readFile(source);
  }
  let mod;
  if (source instanceof WebAssembly.Module) mod = source;
  else if (source instanceof ArrayBuffer || ArrayBuffer.isView(source)) mod = await WebAssembly.compile(source);
  else if (typeof WebAssembly.compileStreaming === "function" && typeof fetch === "function") mod = await WebAssembly.compileStreaming(fetch(source));
  else mod = await WebAssembly.compile(await (await fetch(source)).arrayBuffer());
  return (await WebAssembly.instantiate(mod, {})).exports;
}

export class ScxDecoder {
  static async load(source = undefined, maxPixels = 0) {
    return new ScxDecoder(await instantiate(source), maxPixels);
  }

  constructor(exports, maxPixels = 0) {
    this.x = exports;
    this.d = exports.scx_dec_new(maxPixels >>> 0);
    this.buf = 0;
    this.cap = 0;
  }

  /** Decode one frame. Returns {status: "ok", width, height, channels, rgba} or
   *  {status: "need-key"}; throws on a corrupt frame (the next key frame recovers). */
  decode(bytes) {
    this.put(bytes);
    return this.result(this.x.scx_dec_frame(this.d, this.buf, bytes.length));
  }

  // copy bytes to the decoder's memory, at this.buf
  put(bytes) {
    const x = this.x;
    if (bytes.length > this.cap) {
      if (this.buf) x.scx_dealloc(this.buf, this.cap);
      this.cap = Math.max(bytes.length, 2 * this.cap, 1 << 16);
      this.buf = x.scx_alloc(this.cap);
    }
    new Uint8Array(x.memory.buffer, this.buf, bytes.length).set(bytes);
  }

  result(rc) {
    const x = this.x;
    if (rc === NEED_KEY) return { status: "need-key" };
    if (rc === ERR) {
      const msg = new TextDecoder().decode(new Uint8Array(x.memory.buffer, x.scx_dec_error(this.d), x.scx_dec_error_len(this.d)));
      throw new Error("SCX: " + msg);
    }
    const width = x.scx_dec_width(this.d), height = x.scx_dec_height(this.d);
    // views are made after the call: decoding may grow (and so move) the memory
    const rgba = new Uint8ClampedArray(x.memory.buffer, x.scx_dec_rgba(this.d), width * height * 4);
    return { status: "ok", width, height, channels: x.scx_dec_channels(this.d), rgba };
  }

  /** Forget the previous frame: after a reconnect, or when a frame was lost. */
  reset() { this.x.scx_dec_reset(this.d); }

  free() {
    if (this.buf) this.x.scx_dealloc(this.buf, this.cap);
    this.x.scx_dec_free(this.d);
    this.buf = this.cap = this.d = 0;
  }
}

// hash32 of SPEC.md. Only for headers and indexes, which are small: BigInt is slow.
function hash32(b) {
  const M = (1n << 64n) - 1n, K = 0x9e3779b97f4a7c15n;
  let h = ((BigInt(b.length) * K) & M) ^ 0x5ca1ab1en;
  const word = (at, end) => { let w = 0n; for (let i = end - 1; i >= at; i--) w = (w << 8n) | BigInt(b[i]); return w; };
  const whole = b.length - (b.length % 8);
  for (let at = 0; at < whole; at += 8) {
    h = ((h ^ word(at, at + 8)) * K) & M;
    h = ((h << 29n) | (h >> 35n)) & M;
  }
  h = ((h ^ word(whole, b.length)) * K) & M;
  h = ((h ^ (h >> 32n)) * K) & M;
  return Number(h >> 32n);
}

// An archive (SCXA): groups with a 48-byte header each, then an index with a copy of every header.
function archiveIndex(b, v) {
  if (b[4] > 1) throw new Error("this archive needs a newer version of SCX");
  const damaged = () => new Error("the archive is damaged or cut short; scx recover saves the groups that are intact");
  const u = (at) => v.getUint32(at, true);
  const start = b.length < 100 ? -1 : b.length - u(b.length - 4), n = start < 0 || start + 100 > b.length ? 0 : u(start + 12);
  // magic, version 1, kind 1 (index); its size; its two hashes
  if (start < 0 || start + 52 + 48 * n !== b.length || u(start) !== u(0) || b[start + 4] !== 1 || b[start + 5] !== 1 ||
      hash32(b.subarray(start, start + 44)) !== u(start + 44) || hash32(b.subarray(start + 48)) !== u(start + 40)) throw damaged();
  const length = u(start + 24), parts = [], first = [], frames = [], missing = [];
  let at = 0, next = 0;
  for (let e = start + 48; e < b.length - 4; e += 48) {
    // the header in the file is the one in the index, which has no magic and no hash
    if (Number(v.getBigUint64(e, true)) !== at || at + 48 > start || u(at) !== u(start) || b[at + 5] !== 0 ||
        hash32(b.subarray(at, at + 44)) !== u(at + 44)) throw damaged();
    for (let i = 4; i < 44; i++) if (b[at + i] !== b[e + 4 + i]) throw damaged();
    const from = u(at + 16), count = u(at + 20), end = at + 48 + u(at + 36);
    if (from < next || !count || from + count > length || end > start) throw damaged();
    if (from > next) missing.push([next, from - next]);
    parts.push(b.subarray(at + 48, end));
    first.push(from);
    frames.push(count);
    at = end;
    next = from + count;
  }
  if (at !== start) throw damaged();
  if (next < length) missing.push([next, length - next]);
  return { grouped: true, length, height: u(start + 32), parts, first, frames, missing };
}

// A sequence file's header and coded parts: frames (SCXQ) or groups of frames (SCXG, SCXA).
function sequenceIndex(bytes) {
  const b = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  const v = new DataView(b.buffer, b.byteOffset, b.byteLength);
  const magic = String.fromCharCode(...b.subarray(0, 4)), grouped = magic === "SCXG";
  if (magic === "SCXA") return archiveIndex(b, v);
  if (!(grouped && b.length >= 16) && !(magic === "SCXQ" && b.length >= 12)) throw new Error("not an SCX sequence");
  const length = v.getUint32(4, true), every = v.getUint32(8, true), height = grouped ? v.getUint32(12, true) : 0;
  if (grouped && (!every || !height)) throw new Error("bad sequence header");
  const n = grouped ? Math.ceil(length / every) : length, start = grouped ? 16 : 12;
  let pos = start + 4 * n;
  if (pos > b.length) throw new Error("truncated sequence index");
  const parts = [];
  for (let k = 0; k < n; k++) {
    const len = v.getUint32(start + 4 * k, true);
    if (pos + len > b.length) throw new Error("truncated sequence");
    parts.push(b.subarray(pos, pos + len));
    pos += len;
  }
  if (pos !== b.length) throw new Error("trailing bytes after sequence");
  const first = parts.map((_, k) => k * every), frames = first.map((f) => Math.min(every, length - f));
  return { grouped, length, every, height, parts, first, frames, missing: [] };
}

/** Split an SCXQ sequence file into its coded frames (decode them in order). Files written in
 *  group mode have no single coded frames: use ScxSequence, which reads both. */
export function scxqFrames(bytes) {
  const s = sequenceIndex(bytes);
  if (s.grouped) throw new Error("a grouped sequence has no single coded frames: use ScxSequence");
  return s.parts;
}

/** A sequence file (any kind) read with a ScxDecoder, which it keeps for itself:
 *    const seq = new ScxSequence(await ScxDecoder.load(), fileBytes);
 *    for (let k = 0; k < seq.length; k++) show(seq.frame(k)); */
export class ScxSequence {
  constructor(decoder, bytes) {
    this.dec = decoder;
    this.s = sequenceIndex(bytes);
    this.length = this.s.length;
    /** Gaps in an archive that scx recover made: [first frame, frames] of each. */
    this.missing = this.s.missing;
    this.at = -1; // last frame decoded, or the group held (grouped)
    decoder.reset();
  }

  /** Frame k, in any order; in order is cheapest. Same result as ScxDecoder.decode. */
  frame(k) {
    const { dec, s } = this, x = dec.x;
    if (!(Number.isInteger(k) && k >= 0 && k < this.length)) throw new Error("frame index out of range");
    if (s.grouped) {
      const inside = (g) => g >= 0 && k >= s.first[g] && k < s.first[g] + s.frames[g];
      const g = inside(this.at) ? this.at : s.first.findIndex((_, g) => inside(g));
      if (g < 0) throw new Error(`frame ${k} is missing: this archive was recovered without it`);
      if (this.at !== g) {
        const part = s.parts[g];
        this.at = -1;
        dec.put(part);
        dec.result(x.scx_dec_block(dec.d, dec.buf, part.length, s.height));
        this.at = g;
      }
      return dec.result(x.scx_dec_block_frame(dec.d, k - s.first[g]));
    }
    const key = k - k % Math.max(1, s.every);
    let from = this.at + 1, r;
    if (this.at < key || this.at >= k) { dec.reset(); from = key; }
    this.at = -1;
    for (let i = from; i <= k; i++) r = dec.decode(s.parts[i]);
    this.at = k;
    return r;
  }
}

/** Lossless encoders on one thread: WebP (any browser shows it) and SCX. */
export class ScxEncoder {
  static async load(source = undefined) { return new ScxEncoder(await instantiate(source)); }

  constructor(exports) { this.x = exports; }

  /** Lossless WebP of packed pixels (Uint8Array or Uint8ClampedArray, `channels` 1-4 per
   *  pixel; ImageData.data has 4). level 0 fastest .. 4 smallest. Returns a new Uint8Array. */
  webp(pixels, width, height, channels = 4, level = 1) {
    return this.run("scx_webp_encode", pixels, width, height, channels, level);
  }

  /** SCX image of packed pixels; level as `scx encode -l`. Returns a new Uint8Array. */
  scx(pixels, width, height, channels = 4, level = 1) {
    return this.run("scx_encode", pixels, width, height, channels, level);
  }

  run(fn, pixels, width, height, channels, level) {
    return runEncoder(this.x, pixels, (p, n) => this.x[fn](p, n, width >>> 0, height >>> 0, channels >>> 0, level >>> 0));
  }
}

// copy pixels in, call(pointer, length), copy the encoder's output out
function runEncoder(x, pixels, call) {
  const n = pixels.length;
  const p = x.scx_alloc(n);
  try {
    new Uint8Array(x.memory.buffer, p, n).set(pixels);
    const rc = call(p, n);
    // views are made after the call: encoding may grow (and so move) the memory
    if (rc !== OK) {
      const msg = new TextDecoder().decode(new Uint8Array(x.memory.buffer, x.scx_enc_error(), x.scx_enc_error_len()));
      throw new Error("SCX encoder: " + msg);
    }
    return new Uint8Array(x.memory.buffer, x.scx_enc_out(), x.scx_enc_out_len()).slice();
  } finally {
    x.scx_dealloc(p, n);
  }
}

// ---- Stream packets (SCXP, STREAM_PROTOCOL.md) ----
//
// A live stream over a network that may drop, repeat, reorder or damage messages. One packet is
// one message (a WebSocket binary message, a WebTransport datagram, ...); sending it is yours.
//
//   const dec = await ScxPacketDecoder.load();
//   ws.onmessage = (m) => {
//     const r = dec.push(new Uint8Array(m.data));
//     if (r.status === "ok") ctx.putImageData(new ImageData(r.rgba, r.width, r.height), 0, 0);
//     else if (dec.needsKeyframe) ws.send("key");   // your own message: the sender then calls encode(..., true)
//   };

/** push() statuses, by number as the wasm module and the C library return them. */
export const PACKET_STATUS = ["ok", "need-keyframe", "duplicate", "out-of-order", "corrupt-packet", "invalid-reference", "unsupported-version", "wrong-stream", "too-large"];

export class ScxPacketDecoder {
  /** streamId (BigInt): decode only that stream; without it the decoder follows the stream of
   *  the last key frame. Frames over maxPixels (default 2^26) are refused. */
  static async load(source = undefined, { maxPixels = 0, streamId = undefined } = {}) {
    return new ScxPacketDecoder(await instantiate(source), { maxPixels, streamId });
  }

  constructor(exports, { maxPixels = 0, streamId = undefined } = {}) {
    this.x = exports;
    this.d = exports.scx_pkt_dec_new(maxPixels >>> 0);
    if (streamId !== undefined) exports.scx_pkt_dec_pin(this.d, BigInt.asUintN(64, BigInt(streamId)));
    this.buf = 0;
    this.cap = 0;
  }

  /** Take one packet. Returns {status}; with status "ok" also the verified frame: width, height,
   *  channels, rgba (a view valid until the next push), seq and streamId (BigInt), key. Any other
   *  status leaves the last frame as it was. Never throws on bad data. */
  push(bytes) {
    const x = this.x;
    ScxDecoder.prototype.put.call(this, bytes); // same fields: x, buf, cap
    const status = PACKET_STATUS[x.scx_pkt_dec_push(this.d, this.buf, bytes.length)];
    if (status !== "ok") return { status };
    const get = (k) => x.scx_pkt_dec_get(this.d, k);
    const width = Number(get(0)), height = Number(get(1));
    // the view is made after the call: decoding may grow (and so move) the memory
    const rgba = new Uint8ClampedArray(x.memory.buffer, x.scx_pkt_dec_rgba(this.d), width * height * 4);
    return { status, width, height, channels: Number(get(2)), key: get(3) === 1n, seq: BigInt.asUintN(64, get(4)), streamId: BigInt.asUintN(64, get(5)), rgba };
  }

  /** True while nothing decodes until a key frame arrives: ask the sender for one. */
  get needsKeyframe() { return this.x.scx_pkt_dec_get(this.d, 6) === 1n; }

  /** Forget the stream position and the reference: after connecting to another source. */
  reset() { this.x.scx_pkt_dec_reset(this.d); }

  free() {
    if (this.buf) this.x.scx_dealloc(this.buf, this.cap);
    this.x.scx_pkt_dec_free(this.d);
    this.buf = this.cap = this.d = 0;
  }
}

export class ScxPacketEncoder {
  /** streamId (BigInt) names this run of the encoder; default random. A key frame every
   *  keyInterval frames; level as ScxEncoder.scx. */
  static async load(source = undefined, options = {}) {
    return new ScxPacketEncoder(await instantiate(source), options);
  }

  constructor(exports, { streamId = undefined, keyInterval = 60, level = 1 } = {}) {
    this.x = exports;
    this.streamId = BigInt.asUintN(64, BigInt(streamId ?? crypto.getRandomValues(new BigUint64Array(1))[0]));
    this.e = exports.scx_pkt_enc_new(this.streamId, keyInterval >>> 0, level >>> 0);
  }

  /** Code packed pixels into the next packet (a new Uint8Array). A key frame when forceKey (a
   *  receiver asked), every keyInterval frames, and when the size or channels change. */
  encode(pixels, width, height, channels = 4, forceKey = false) {
    return runEncoder(this.x, pixels, (p, n) => this.x.scx_pkt_enc_encode(this.e, p, n, width >>> 0, height >>> 0, channels >>> 0, forceKey ? 1 : 0));
  }

  free() {
    this.x.scx_pkt_enc_free(this.e);
    this.e = 0;
  }
}

// ---- Browser helpers: show SCX in an <img>, shrink images before upload ----

let shared; // one decoder and encoder for the helpers below, loaded on first use
const tools = () => (shared ??= Promise.all([ScxDecoder.load(), ScxEncoder.load()]));

function canvas(w, h) {
  if (typeof OffscreenCanvas !== "undefined") return new OffscreenCanvas(w, h);
  const c = document.createElement("canvas");
  c.width = w; c.height = h;
  return c;
}

function toBlob(c, type, quality) {
  if (c.convertToBlob) return c.convertToBlob({ type, quality });
  return new Promise((ok) => c.toBlob(ok, type, quality));
}

async function bytesOf(src) {
  if (src instanceof Uint8Array) return src;
  if (src instanceof ArrayBuffer || ArrayBuffer.isView(src)) return new Uint8Array(src.buffer ?? src, src.byteOffset ?? 0, src.byteLength);
  if (typeof Blob !== "undefined" && src instanceof Blob) return new Uint8Array(await src.arrayBuffer());
  const res = await fetch(src);
  if (!res.ok) throw new Error(`SCX: ${res.status} fetching ${src}`);
  return new Uint8Array(await res.arrayBuffer());
}

/** Decode an SCX image (URL, Blob or bytes) to a PNG Blob any <img> can show. Browser only. */
export async function scxToBlob(src) {
  const [dec] = await tools();
  dec.reset();
  const r = dec.decode(await bytesOf(src));
  if (r.status !== "ok") throw new Error("SCX: not a key frame");
  const c = canvas(r.width, r.height);
  c.getContext("2d").putImageData(new ImageData(r.rgba, r.width, r.height), 0, 0);
  return toBlob(c, "image/png");
}

/** scxToBlob as an object URL for img.src. Call URL.revokeObjectURL(url) when done. */
export async function scxToURL(src) {
  return URL.createObjectURL(await scxToBlob(src));
}

/** Register <scx-img src="shot.scx" alt="..."> (default tag "scx-img"). Renders a real <img>
 *  inside, so alt, CSS and right-click save work. Call once in the page. Browser only. */
export function defineScxImg(tag = "scx-img") {
  if (customElements.get(tag)) return;
  customElements.define(tag, class extends HTMLElement {
    static observedAttributes = ["src", "alt"];
    connectedCallback() {
      if (!this.img) this.appendChild((this.img = document.createElement("img")));
      this.img.alt = this.getAttribute("alt") ?? "";
      this.load();
    }
    disconnectedCallback() { this.drop(); }
    attributeChangedCallback(name) {
      if (!this.img) return;
      if (name === "alt") this.img.alt = this.getAttribute("alt") ?? "";
      else this.load();
    }
    async load() {
      const src = this.getAttribute("src"), n = (this.n = (this.n ?? 0) + 1);
      if (!src) return;
      try {
        const url = await scxToURL(new URL(src, document.baseURI));
        if (n !== this.n) return URL.revokeObjectURL(url); // src changed while decoding
        this.drop();
        this.img.src = this.url = url;
        this.dispatchEvent(new Event("load"));
      } catch (e) {
        this.dispatchEvent(new CustomEvent("error", { detail: e }));
      }
    }
    drop() { if (this.url) URL.revokeObjectURL(this.url), (this.url = null); }
  });
}

/** Make an image file smaller for the web. Browser only. Never returns a bigger file.
 *  PNG: lossless WebP (same pixels); a PNG with transparency is returned as is. JPEG: the
 *  browser's lossy WebP at `quality`, kept only if smaller (Safari can't encode WebP: the JPEG
 *  stays). SVG and anything else: returned as is.
 *  Returns { blob, type, before, after }. */
export async function optimize(file, { quality = 0.85, level = 1 } = {}) {
  const keep = { blob: file, type: file.type, before: file.size, after: file.size };
  if (file.type !== "image/png" && file.type !== "image/jpeg") return keep;
  // ponytail: pixels come through a 2D canvas, which stores premultiplied alpha and so changes the
  // colors of transparent pixels. Only opaque PNGs are exact; the others stay PNG. A PNG decoder in
  // the wasm would let them shrink too.
  const bmp = await createImageBitmap(file, { premultiplyAlpha: "none", colorSpaceConversion: "none" });
  const c = canvas(bmp.width, bmp.height), ctx = c.getContext("2d");
  ctx.drawImage(bmp, 0, 0);
  bmp.close();
  let blob;
  if (file.type === "image/png") {
    const { data } = ctx.getImageData(0, 0, c.width, c.height);
    for (let i = 3; i < data.length; i += 4) if (data[i] !== 255) return keep;
    const [, enc] = await tools();
    blob = new Blob([enc.webp(data, c.width, c.height, 4, level)], { type: "image/webp" });
  } else {
    blob = await toBlob(c, "image/webp", quality);
    if (blob.type !== "image/webp") return keep;
  }
  return blob.size < file.size ? { blob, type: "image/webp", before: file.size, after: blob.size } : keep;
}
