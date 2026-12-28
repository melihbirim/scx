# SCX benchmarks

Every output below was decoded and compared with its source pixels. KB is 1000 bytes. Scripts and raw
outputs: `corpus2/`, `bench.py`.

## Stored agent runs

**OSWorld:** all 361 runs of `claude-4-sonnet-20250514-50steps.zip`
([source](https://huggingface.co/datasets/xlangai/ubuntu_osworld_verified_trajs)), 8,748 screenshots,
1920×1080, 1 to 50 steps. **GUI-360:** 12 Excel runs, 278 screenshots, 1040×736. SCX level 5.

| KB per screenshot | OSWorld | GUI-360 | OSWorld runs where SCX group mode is smaller |
|---|---|---|---|
| **SCX, group mode** (`-g 60`, `scx pack`) | **39.6** | **3.17** | |
| SCX, key frames (`-k 60`, the default) | 58.5 | 4.52 | 350 of 361 |
| zstd -19 with a long window, raw pixels | 53.4 | 3.47 | 310 of 361 |
| Animated WebP, libwebp `minimize_size` | 59.1 | | 346 of 361 |
| AV1 lossless, slowest preset | | 12.7 | |
| One lossless WebP per screenshot | 283 | 22.4 | |
| The original PNGs | 405 | 82.0 | |

- As files: 3.54 GB of PNG to 351 MB, 10x smaller, action logs included. Screenshots alone: 1.3x to 71.5x
  smaller per run, median 9.2x.
- Long runs: the 38 runs of `claude-4-sonnet-20250514-100steps.zip` with 60 or more screenshots, 3,091 in all.
  922 MB of PNG to 59 MB, 15.7x smaller. Per run 2.6x to 63.3x, median 21.0x.
- Both are published, 399 runs in 411 MB: [dataset](https://huggingface.co/datasets/m1im/osworld-verified-scx),
  [viewer](https://huggingface.co/spaces/m1im/osworld-agent-runs), scripts in `scx/examples/osworld`.
- One WebP per screenshot on OSWorld is measured on every 8th screenshot (1,094).
- Group mode codes full desktops as SCH1 blocks, recordings with few colours (all of GUI-360) as SCX7 blocks.
  SCH1 took OSWorld from 45.8 to 39.6 KB. 22 of the 361 runs got larger, by up to 20%.
- Encode, one thread, Apple M2 Pro, with the check (every frame is decoded again and compared):

  | Mpx/s | Six OSWorld runs, 98 screenshots | GUI-360 |
  |---|---|---|
  | Group mode | 267 (62 with SCX7 blocks) | 164 |
  | Key frames | 39 | 115 |
  | zstd -19 with a long window | 20x slower than group mode | 7x slower |

- What the check costs, measured before SCH1: 187 and 124 Mpx/s without it on GUI-360. On six OSWorld runs
  it adds 12–43% to the encode time at level 5 and 47–72% at level 0.
- Group mode keeps up to 60 frames in memory, 373 MB at 1080p, when writing and when reading frames in
  order. Peak while writing: 1.0x that for SCH1 blocks, 2.1x for SCX7 blocks, up to 10x when every screen
  is a new full-screen photo. Reading one frame of an SCH1 block takes less: see the next section.

## Single frames of a group

Reading one frame of a group used to decode the whole group. The reader now decodes an SCH1 block in one
frame buffer, up to the frame asked for, and keeps the pixels each frame overwrote so that it can move
between frames afterwards. The files do not change, and files written before read the same way.
Method, every table and the raw data: [scx/scx-seekbench](scx/scx-seekbench/README.md).

361 OSWorld runs, 8,748 frames, `group=60`, 346.34 MB. 20 random frames per run, each in a new process,
3 times with the order of the readers rotated, 5 workers, Apple M2 Pro. Time from opening the file to the
pixels, with the index. 622,725 seeks over all readers and ways of writing, every frame compared with
the source, none different.

| One frame, new reader | p50 ms | p90 | p95 | p99 | Peak RSS p50 MB | max MB |
|---|---:|---:|---:|---:|---:|---:|
| Whole group (before) | 40.4 | 89.6 | 112.8 | 208.2 | 121.4 | 320.3 |
| In place (now) | 17.5 | 65.7 | 82.6 | 141.9 | 23.8 | 195.1 |

- By length of run, p50 before and now: 1–10 frames 13.8 and 8.8 ms, 11–30 frames 32.5 and 18.3 ms,
  31–50 frames 58.0 and 25.0 ms (peak RSS p50 309 and 43.8 MB). First frame 39.9 and 4.8 ms, middle 39.7
  and 19.2, last 40.0 and 29.1.
- With the file out of the page cache (`F_NOCACHE`, not a purge): 40.9 and 17.9 ms. With `mmap`: 17.4 ms.
- From Python, first frame of a new `SequenceReader`: p50 39.6 to 17.5 ms, p99 214.8 to 144.9 ms,
  process RSS p50 167.2 to 101.0 MB.
- What it costs: later frames from the same reader. Before, the group was decoded and another frame
  was a pointer: 0.00 ms. Now p50 0.59 ms, p90 3.53, p99 15.12 (Python 0.23 to 0.81 ms, p90 0.66 to 3.72).
  Reading every frame in order: 16.5 and 16.8 CPU s for the corpus; from Python 112.6 and 113.0 s.
- Ways of writing that were measured and not taken, each read the fastest way it can be:

  | Written as | MB | against now | Seek p50 ms |
  |---|---:|---:|---:|
  | Groups of 30 | 381.30 | +10.1% | 14.5 |
  | Groups of 16 | 455.46 | +31.5% | 11.2 |
  | Groups of 12 | 504.53 | +45.7% | 9.8 |
  | Groups of 8 | 596.62 | +72.3% | 8.2 |
  | Groups of 4 | 858.09 | +147.8% | 6.2 |
  | No copies from more than one frame back | 473.12 | +36.6% | 14.5 |
  | Group size by run length (three rules) | 467.86–629.14 | +35–82% | 7.0–9.1 |
  | Every frame against a key frame only | 2,865.99–3,721.57 | 8–11x | 7.3–8.0 |

  Copies from far back are what makes the files small, so each of these gives up size for time.
  Choosing the group size per run with the measured times in hand, the best any encoder could do,
  gives 14.5 ms within 2% more bytes and 13.2 ms within 5%. Not worth a second container.
- Not measured: BBM (no build of it was at hand) and the machine of the 199.94 ms figure in
  `scx/SPRINT.md`. That figure, scaled by 17.5/40.4, would be 87 ms against BBM Compact's 111.49 ms.
  This is arithmetic, not a measurement.
- A block that needs a copy the logs cannot reach is decoded whole, as before. The reader in
  `scx-wasm` still decodes whole blocks.

## Recoverable archives

`recoverable=True` / `scx pack --recoverable`, measured against the same frames without it, on all 361 OSWorld runs (8,748 screenshots,
18.1 gigapixels). The frames come from the packed dataset, whose pixels were compared with the PNGs when it was made.

| One thread, Apple M2 Pro in Low Power Mode, CPU time, best of two | Group mode, 0.5.1 | Group mode, now | Recoverable |
|---|---|---|---|
| Size, groups of 60 | 346,337,674 bytes | the same bytes | 346,383,882 bytes, 0.013% more |
| Encode | 316 Mpx/s | 317 | 316 |
| Decode | 1,312 Mpx/s | 1,317 | 1,309 |

The container costs 128 bytes for one group and 92 for each further one. On the smallest run, 31 screenshots in 5,671 bytes, that
is 2.3%. It is the only run over 0.5%.

**What it saves depends on the group size.** A damaged group is lost whole, and these runs have at most 50 screenshots, so
with groups of 60 each run is one group: one wrong byte in it and nothing is left. Smaller groups lose less and store more. One random
wrong bit per run, index lost too; every recovered pixel compared with the source:

| Frames per group | 361 runs, 1 to 50 screenshots: size | Frames saved | 38 runs, 60 to 100 screenshots: size | Frames saved | Saved when cut at a random place |
|---|---|---|---|---|---|
| 60 | +0.01% | 0% | +0.01% | 43% | 23% |
| 30 | +10% | | | | |
| 20 | +21% | | +38% | 77% | 30% |
| 10 | +51% | 65% | +92% | 88% | 35% |
| 5 | +115% | | | | |

Sizes are against groups of 60 without `recoverable`. Recovery reads, checks and decodes 30 MB of archive a second on one thread.

## Single screenshots

| Bits per pixel | 28 web pages | 8 desktops with photo wallpaper | OSWorld, every 8th | GUI-360 (Excel) |
|---|---|---|---|---|
| SCX | 0.502 | 3.90 | 1.147 | 0.272 |
| WebP lossless (libwebp default) | 0.515 | 3.54 | 1.123 | 0.233 |
| SCX against WebP | 2% smaller | 10% larger | 2% larger | 17% larger |

Encode speed, one thread, Apple M2 Pro, with the check: 9x libwebp on 60 OSWorld screenshots (27 against
3.0 Mpx/s), 5x on 31 GUI-360 screenshots (130 against 25).

## The WebP encoder (`scx-webp`)

90 screenshots, 319 Mpx, one thread. Standard WebP files.

| | Bits per pixel | Encode Mpx/s |
|---|---|---|
| libwebp default (z6) | 0.529 | 11.3 |
| **scx-webp level 1** | **0.523** | **35** |
| libwebp z9 | 0.511 | 0.7 |
| **scx-webp level 4** | **0.507** | **1.5** |

Level 1 against libwebp's default depends on the content. One thread, the last two on an Apple M2 Pro:

| | Size | Encode speed |
|---|---|---|
| The 90 screenshots above | 1% smaller | 3x |
| OSWorld, every 8th (speed on 13) | 5% smaller, 1.070 bits per pixel | 12x |
| GUI-360 (speed on 31) | 9% larger, 0.254 bits per pixel | 2x |

## Recording a browser session

`scx.record`, one frame per screen change, 720p. Lossy H.264 is x264 veryfast, CRF 23.

| | Chat with streaming text, 58 s | Eight live websites, 143 s |
|---|---|---|
| **SCX, pixel-exact** | **0.50 MB** | **10.90 MB** |
| H.264, lossy | 1.6 MB | 4.46 MB |
| Animated WebP, lossless | | 11.18 MB |
| PNG frames from Chrome | 53.72 MB | 79.88 MB |

## Where SCX is not the best

- **Photos.** They have to be stored exactly. On news photos and maps, lossy H.264 is about 3.5x smaller.
- **Desktop screenshots, one at a time.** Larger than WebP, see above.
- **Some runs without photos.** zstd -19 with a long window is smaller on 51 of the 361 runs. 70% of SCX's lead
  comes from the 74 runs where zstd needs over 100 KB per screenshot. On the others SCX is 16% smaller.
- **Default mode on agent runs.** The size of animated WebP. Group mode is what makes it smaller.
- **Downscaled phone captures** gain about 1.1x over WebP, frames taken from video about 1.5x.

Measured on one agent and one operating system (OSWorld), one app (GUI-360) and generated pages.
