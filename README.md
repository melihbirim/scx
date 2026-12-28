# SCX

Lossless screenshot codec. Fast WebP encoder. Rust. BSD-3-Clause.

## Why

| | Gain |
|---|---|
| Encode | 5–9x faster than WebP lossless. |
| Sequences | Stored runs: 7x smaller than one WebP per screenshot, 33% smaller than animated WebP. |
| WebP | Standard files, 2–12x faster than libwebp. 5% smaller to 9% larger, by content. |
| Browser | Lossless WebP from a canvas. The same file in every browser. |

Single images are close to WebP's size: 2% smaller on web pages, 2–17% larger on desktop
screenshots. The gain is speed.
Browsers don't read SCX. Serve WebP for viewing.

Bit-exact. Every SCX frame is decoded again and compared as it is written. Checksummed. Fuzzed.
Numbers: [`REPORT.md`](REPORT.md).

## Best for

Pixel-exact screens that change a lot, encoded fast.

- **Live screen streams.** One self-contained frame per message, key frames to recover, a wasm
  decoder in the browser. Animated WebP is a finished file, not a stream. Over a network that
  drops, repeats or reorders messages, the packet protocol
  ([STREAM_PROTOCOL.md](scx/STREAM_PROTOCOL.md)) shows a frame only when it is exactly the sender's.
- **Busy sessions.** At one screenshot a second: 23.8 KB per 1080p frame, against 28.7 for the
  best animated WebP.
- **Encode speed.** 32 ms per 1080p frame in a sequence, against 125 ms for libwebp's animation. The
  check of every frame adds 12–43% to that.
- **Recording a browser session.** `scx.record` stores every screen change of a Playwright page,
  pixel-exact. On text and UI screens the file is smaller than lossy video: one minute of a chat
  with streaming text at 720p is 0.5 MB, 3x smaller than lossy H.264 (x264 veryfast) and 107x smaller
  than the PNG frames Chrome sends. On real websites it depends on the page: across eight sites
  the recording was 7x smaller than the PNG frames but 2.4x larger than lossy H.264; smaller than
  H.264 on the text sites, 3.5x larger on news photos, a map and Hugging Face. Script and browser
  player in `scx/examples/record`.

Not the best choice for:

- **Single screenshots.** Often a little larger than WebP. The gain is encode speed.
- **Photos and video.** Lossy codecs are far smaller.

## Where to use

Anything that takes screenshots all the time.

- **AI agents.** Computer-use and browser agents screenshot every step. A 1,000-step run at
  1080p is ~40 MB instead of ~283 MB as one WebP per screenshot. Storing these runs is SCX's goal.
  - `scx pack runs/` makes one file per run, in step order, and checks every frame. 361
    [OSWorld runs](https://huggingface.co/datasets/m1im/osworld-verified-scx): 3.54 GB of PNG to
    351 MB. [Step through them](https://huggingface.co/spaces/m1im/osworld-agent-runs), and through 38 longer runs.
    From Python: `SequenceWriter(group=60)`.
  - Against `zstd -19 --long=30` on raw frames: 26% smaller in total, and smaller on 310 of the
    361 runs. SCX encodes 7 to 20x faster.
  - Needs memory: the pixels of 60 frames, 373 MB at 1080p (one frame of a run: 24 MB at the median,
    17.5 ms). While writing 1.1 to 2.2x that, up to 10x
    when every screen is a new full-screen photo.
  - The default mode codes each frame as it comes: ~58 MB, about the size of animated WebP.
  - Need a file that plays in every browser? `scx webpanim DIR -o run.webp` (Rust and CLI only).
- **Test runs.** Playwright or Selenium screenshots per step. Keep every run, not just failures.
- **Monitoring.** Dashboards and screens captured every few seconds.
- **Screen recording.** Lossless, frame-exact, random access.
- **Datasets.** GUI agent trajectories on Hugging Face. 5x less to store and download than one
  WebP per screenshot (7x with `group=60`), when the frames are direct captures.

Not for photos, vector art, downscaled phone captures (~1.1x gain) or frames taken from
video (~1.5x).

### Agent loop

```python
import io, numpy as np, scx
from PIL import Image

with scx.SequenceWriter("run.scxq", key_interval=60) as w:
    for step in agent.run():
        png = page.screenshot()                       # Playwright, or any screenshot
        w.add(np.asarray(Image.open(io.BytesIO(png)).convert("RGB")))  # "RGBA" if pages are transparent
```

Every step is in `run.scxq.part` when `add` returns. An exception in the loop still writes the file.
After a kill, `scx.recover("run.scxq.part", "run.scxq")` saves every step. Then delete the `.part` file.

### Files that survive damage

One wrong byte in the header of a `.scxq` file, or a cut download, can make all of it unreadable. With `--recoverable`
every group of frames carries its own numbers and checksums:

```sh
scx pack runs/ --recoverable -g 20
scx recover runs/a.scxq -o saved.scxq     # a report, and a new file with every intact group
```

Frames keep their numbers, and missing ones are listed, never invented. The damaged file is not changed.
It costs 0.01% in size. But a damaged group is lost whole, and a run of up to 60 frames is one group: with smaller groups you lose
less and store more. `-g 20` makes the OSWorld runs 21% larger. Versions up to 0.5.1 can't read these files.

### Hugging Face dataset

One `.scxq` file per trajectory.

```python
from huggingface_hub import HfApi, hf_hub_download
import scx

HfApi().upload_folder(folder_path="runs", repo_id="you/agent-runs", repo_type="dataset")

path = hf_hub_download("you/agent-runs", "run_0001.scxq", repo_type="dataset")
frames = scx.SequenceReader(path)
frames[17]                                            # numpy array, decoded from nearest key frame
```

The Hugging Face viewer can't show SCX. Users need `pip install scx-codec`.

## Install

```sh
npm i scx-codec                  # browser and Node 18+
pip install scx-codec            # Python 3
pip install "scx-codec[pillow]"  # Pillow plugin
```

**Use 0.3.2 or later.** Versions before 0.3.1 can write an `.scx` or `.scxq` file that only 0.4.1 and later can decode,
without an error: about 1 in 1,000 desktop screenshots. Good files written by them still read fine.
`scx pack` before 0.3.2 says "already packed" even when a PNG has changed since. Run it again before you
delete any PNGs.

Docs: [npm](scx/js/README.md), [Python](scx/python/README.md), [C](scx/scx-capi/include/scx.h).

## Build

```sh
cd scx && cargo test --release
RUSTFLAGS="-C target-cpu=native" cargo build --release
./target/release/scx towebp in.png out.webp -l 1 -t 4
```

File format: [`SPEC.md`](SPEC.md), with sample files and a second, small decoder in `spec/`.
Design: [`DESIGN.md`](DESIGN.md). Benchmark scripts: `bench.py`, `corpus2/tools`.

Alpha. The API may change before 1.0. Stored files stay readable: every release reads what earlier
releases wrote, and a test on files of earlier releases guards it.
