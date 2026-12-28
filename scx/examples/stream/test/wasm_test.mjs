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
  if (seq.missing.length) fail(`${name} has gaps`);
  if (name.endsWith("_archive")) {
    try { scxqFrames(file); fail("scxqFrames split an archive"); } catch { /* expected */ }
    for (let at = 0; at < file.length; at++) { // headers and index are checked when it is opened, a group when it is read
      if (at >= 48 && at < file.length - 200 && at % 1499) continue;
      const bad = Uint8Array.from(file); bad[at] ^= 1;
      let opened;
      try { opened = new ScxSequence(dec, bad); } catch { continue; }
      if (at < 48 || at >= file.length - 196) fail(`${name}: wrong byte ${at} in a header or the index accepted`);
      let refused = 0;
      for (const k of [0, 6, 12]) try { check(opened.frame(k), k, `byte ${at} wrong`); } catch { refused++; }
      if (refused !== 1) fail(`${name}: byte ${at} wrong, ${refused} groups refused`);
    }
    for (let n = 0; n < file.length; n += n < 200 ? 1 : 97) try { new ScxSequence(dec, file.subarray(0, n)); fail(`${name} cut at ${n} accepted`); } catch { /* expected */ }
    const saved = new ScxSequence(dec, readFileSync(`${dir}/${name.replace("_archive", "_saved")}`));
    if (saved.length !== 16 || JSON.stringify(saved.missing) !== "[[6,6]]") fail(`${name}: gaps ${JSON.stringify(saved.missing)}`);
    for (let k = 0; k < 16; k++) {
      if (k < 6 || k > 11) check(saved.frame(k), k, "saved");
      else try { saved.frame(k); fail(`missing frame ${k} shown`); } catch (e) { if (!/missing/.test(e.message)) fail(e.message); }
    }
  } else if (name.endsWith("_group")) {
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
