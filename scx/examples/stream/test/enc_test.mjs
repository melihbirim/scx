// Checks the WebAssembly encoders against the native ones (enc_ref.py): every WebP and SCX
// output must be byte-identical. Also writes the WebP files (for webp_verify.py) and times them.
//   python3 test/enc_ref.py PNGDIR DIR && node test/enc_test.mjs DIR [OUTDIR]
import { readFileSync, writeFileSync, mkdirSync } from "fs";
import { createHash } from "crypto";
import { ScxEncoder, ScxDecoder } from "../static/scx.js";

const [dir, outDir] = process.argv.slice(2);
const { levels, files } = JSON.parse(readFileSync(`${dir}/enc_ref.json`));
const wasm = readFileSync(new URL("../static/scx_wasm.wasm", import.meta.url));
const enc = await ScxEncoder.load(wasm), dec = await ScxDecoder.load(wasm);
const md5 = b => createHash("md5").update(b).digest("hex");
let bad = 0, px = 0;
const ms = {}, bytes = {};
for (const [name, r] of Object.entries(files)) {
  const rgba = readFileSync(`${dir}/${name}.rgba`);
  px += r.w * r.h;
  for (const l of levels) {
    const t = performance.now();
    const webp = enc.webp(rgba, r.w, r.h, 4, l);
    ms[l] = (ms[l] || 0) + performance.now() - t;
    bytes[l] = (bytes[l] || 0) + webp.length;
    if (md5(webp) !== r.webp[l]) { bad++; console.log(`DIFF webp L${l} ${name}`); }
    if (outDir && l === levels[0]) { mkdirSync(outDir, { recursive: true }); writeFileSync(`${outDir}/${name}.webp`, webp); }
  }
  const s = enc.scx(rgba, r.w, r.h, 4, 1);
  if (md5(s) !== r.scx) { bad++; console.log(`DIFF scx ${name}`); }
  const d = dec.decode(s);
  if (d.status !== "ok" || md5(d.rgba) !== md5(rgba)) { bad++; console.log(`SCX round trip ${name}`); }
}
try { enc.webp(new Uint8Array(10), 3, 3, 4, 1); bad++; console.log("bad size accepted"); } catch { /* expected */ }
for (const l of levels)
  console.log(`webp L${l}: ${(bytes[l] * 8 / px).toFixed(4)} bpp, ${(px / 1e3 / ms[l]).toFixed(1)} Mpx/s`);
console.log(bad ? `${bad} failures` : `wasm encoders: ${Object.keys(files).length} images byte-identical to native, SCX round trip ok`);
process.exit(bad ? 1 : 0);
