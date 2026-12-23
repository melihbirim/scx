---
title: OSWorld agent runs, step by step
emoji: 🖥️
colorFrom: gray
colorTo: blue
sdk: static
app_file: index.html
license: bsd-3-clause
datasets:
- m1im/osworld-verified-scx
short_description: Step through 361 computer-use agent runs
---

Pick a run and step through its screenshots and actions. Nothing to install.

The runs come from [m1im/osworld-verified-scx](https://huggingface.co/datasets/m1im/osworld-verified-scx),
one lossless `.scxq` file each, decoded in the page by
[scx-codec](https://www.npmjs.com/package/scx-codec) 0.3.0 (`scx.js` and `scx_wasm.wasm`, BSD-3-Clause).
