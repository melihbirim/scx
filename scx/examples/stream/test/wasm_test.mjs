// Checks the WebAssembly decoder against frames coded natively (make_ref.py):
//   python test/make_ref.py DIR && node test/wasm_test.mjs DIR
import { readFileSync } from "fs";
import { createHash } from "crypto";
import { ScxDecoder, ScxSequence, scxqFrames } from "../static/scx.js";

const dir = process.argv[2];
const ref = JSON.parse(readFileSync(`${dir}/ref.json`));
const dec = await ScxDecoder.load(readFileSync(new URL("../static/scx_wasm.wasm", import.meta.url)));
let bad = 0;
const fail = msg => { bad++; console.log("FAIL", msg); };
for (const [name, hashes] of Object.entries(ref)) {
  const file = readFileSync(`${dir}/${name}.scxq`), seq = new ScxSequence(dec, file);
  const check = (r, k, how) => { if (r.status !== "ok" || createHash("md5").update(r.rgba).digest("hex") !== hashes[k]) fail(`${name} frame ${k} (${how})`); };
  if (seq.length !== hashes.length) fail(`${name} has ${seq.length} frames`);
  for (let k = 0; k < seq.length; k++) check(seq.frame(k), k, "in order");
  for (const k of [15, 0, 7, 8, 3, 3, 12]) check(seq.frame(k), k, "jump");
  for (const k of [-1, 16, 1.5]) try { seq.frame(k); fail(`${name} frame ${k} accepted`); } catch { /* expected */ }
  if (name.endsWith("_group")) {
    try { scxqFrames(file); fail("scxqFrames split a grouped file"); } catch { /* expected */ }
    const bad = Uint8Array.from(file); bad[bad.length - 20] ^= 1;
    const broken = new ScxSequence(dec, bad);
    check(broken.frame(0), 0, "undamaged group");
    for (let i = 0; i < 2; i++) try { broken.frame(15); fail("corrupt group accepted"); } catch { /* expected */ }
    check(broken.frame(1), 1, "after a damaged group");
  } else {
    dec.reset();
    scxqFrames(file).forEach((f, k) => check(dec.decode(f), k, "scxqFrames"));
  }
  console.log(`${name}: ${seq.length} frames checked`);
}
const frames = scxqFrames(readFileSync(`${dir}/rgb.scxq`));
dec.reset();
const joined = frames.slice(2, 8).map(f => dec.decode(f).status).join(" ");
if (joined !== "need-key need-key need-key need-key ok ok") fail("join mid-stream: " + joined);
const broken = frames[8].slice();
broken[broken.length - 20] ^= 1;
dec.reset();
dec.decode(frames[6]); dec.decode(frames[7]);
try { dec.decode(broken); fail("corruption not detected"); } catch { /* expected */ }
if (dec.decode(frames[9]).status !== "need-key" || dec.decode(frames[12]).status !== "ok") fail("recovery at the next key frame");
// a frame refused before its pixels are read must break the chain too, never leave older pixels in it
for (const at of [0, 4]) { // magic; width
  const damaged = frames[8].slice();
  damaged[at] ^= 255;
  dec.reset();
  dec.decode(frames[6]); dec.decode(frames[7]);
  try { if (dec.decode(damaged).status !== "need-key") fail(`damaged header byte ${at} accepted`); } catch { /* expected */ }
  if (dec.decode(frames[9]).status !== "need-key" || dec.decode(frames[12]).status !== "ok") fail(`recovery after damaged header byte ${at}`);
}
try { scxqFrames(Buffer.concat([readFileSync(`${dir}/rgb.scxq`), Buffer.from([0])])); fail("trailing byte accepted"); } catch { /* expected */ }
console.log(bad ? `${bad} failures` : "wasm decoder: all bit-exact, join and recovery ok");
process.exit(bad ? 1 : 0);
