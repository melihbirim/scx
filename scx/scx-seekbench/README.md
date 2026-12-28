# seekbench: reading one frame of a grouped sequence

Measures what it costs to open a `.scxq` file written with `group=60` and read a single frame, and
compares ways to make that cheaper. Results: [results/RESULTS.md](results/RESULTS.md), raw data
beside it. Conclusions: `REPORT.md`, "Single frames of a group". How the reader works: `DESIGN.md`,
"Single frames of an SCH1 block".

Not a workspace member (unix only). No dependencies but `scx-core`.

## What is compared

Ways of writing (`seekbench prep` writes one folder per way):

| Name | What | Approach |
|---|---|---|
| `g60` | Groups of 60, as `scx pack` writes them. Byte-identical to main. | the baseline |
| `g30` `g16` `g12` `g8` `g4` | A new group every N frames: every group decodes alone. | B, restart points |
| `a50-60` `a60-30` `a30-12` | A new group where more than 50 / 60 / 30% of the pixels change, and after 60 / 30 / 12 frames at the latest. Needs a container with groups of different sizes: here a file of several SCXG files (`SCXM`, read by this tool only). | A, adaptive groups |
| `w1` | Groups of 60, but no copy from further up than one frame. Still plain SCH1. | C, a block that a reader without logs can read in place |
| `dstar` `dstar12` | Every frame coded against one key frame only (the first of the session, or of each 12 frames), so any frame decodes from two. The second size column leaves out the copies of the key frame that the prototype stores with every frame. | D, shared history, frames decodable alone |

Ways of reading an SCH1 block (`--mode`, `SeqDecoder::set_seek_mode` under the `seek-experiments` feature):

| Mode | Cell name | What |
|---|---|---|
| 0 | `main`, `*-group` | Decode the whole group, keep it. What main does. `main` is run by a binary built from main. |
| 1 | `prefix` | Decode the group up to the frame asked for, as one image. |
| 2 | `inplace`, `w1-inplace` | One frame of memory, each frame decoded over the one before. A copy from further up than one frame, or a seek backwards, falls back to mode 0 or starts again. |
| 3 | `logs`, `*-logs` | Mode 2, and the reader keeps what each frame replaced. Follows every copy, goes back without decoding. The default of this branch. |

## What is measured

- **Size, encode CPU, decode CPU** (`prep`): every session coded every way, three runs, the order
  of the ways rotated by session and run. Every frame is decoded by modes 0 and 3 and compared
  with the source. `main_prep_*` is the same from a binary built from main.
- **Cold seeks** (`run`): per run and session the first, middle and last frame and 20 random
  frames; each read by every cell in its own new process (`seek`), so nothing decoded is reused. Cells
  rotate from seek to seek. Wall time is taken inside the process, from before the file is opened
  until the pixels are there: reading the file, the index, the checksum, and the decode. Peak RSS and
  CPU time of the process. The pixels are hashed after the clock stops and compared with the source.
  `KB to read` is the headers, the index and the block of the frame, from the file's layout.
- **Disk-cold** (`*-disk`): the same from a copy of the files written past the file cache and read
  with `F_NOCACHE`. macOS only. A real cache purge needs root, which this run did not have.
- **Warm seeks** (`warm.py`): one reader per session, a first seek, then 20 random ones.
- **The Python package** (`pybench.py`): bytes in memory, numpy arrays out, as in `scx/SPRINT.md`.

## Run it

```sh
cd scx
cargo build --release -p scx-capi
cargo build --release --manifest-path scx-seekbench/Cargo.toml
B=scx-seekbench/target/release/seekbench

# the same tool against main, for the `main` cells
git worktree add /tmp/scx-main origin/main
cp -r scx-seekbench /tmp/scx-main/scx/
sed -i.bak 's|^experiments = .*|experiments = []|' /tmp/scx-main/scx/scx-seekbench/Cargo.toml
(cd /tmp/scx-main/scx && cargo build --release -p scx-capi &&
 cargo build --release --no-default-features --manifest-path scx-seekbench/Cargo.toml)
M=/tmp/scx-main/scx/scx-seekbench/target/release/seekbench

# SRC: the .scxq files of https://huggingface.co/datasets/m1im/osworld-verified-scx,
# folder claude-4-sonnet-20250514-50steps (361 sessions, 8,748 frames)
for r in 0 1 2; do
  $M prep SRC OUT_MAIN -j 5 --rot $r --only g60 && cp OUT_MAIN/prep_$r.tsv R/main_prep_$r.tsv
  $B prep SRC OUT -j 5 --rot $r && cp OUT/prep_$r.tsv R/
done
$B uncached OUT/g60 OUT/g60-disk
python3 scx-seekbench/plan.py OUT > plan.tsv
$B run OUT plan.tsv -j 5 --bin main=$M --bin main-disk=$M | gzip > R/seeks.tsv.gz
python3 scx-seekbench/warm.py OUT $B $M | gzip > R/warm.tsv.gz
python3 scx-seekbench/pybench.py OUT python main=/tmp/scx-main/scx/target/release/libscx.dylib \
    branch=target/release/libscx.dylib | gzip > R/python.tsv.gz
python3 scx-seekbench/report.py R > R/RESULTS.md
```

`prep` with the two `dstar` ways takes ten times as long as without; the stored results have them
from one run (`--only` leaves them out of the others).

## Not measured

- **BBM.** No BBM Compact or BBM Fast build was at hand, so there is no BBM cell. `plan.py` takes a
  cell list and `seekbench run --bin name=PATH` runs any binary that answers
  `seek FILE K --hash H --mode M --io IO` with `wall_ns cpu_ns peak_rss bytes ok`: a BBM adapter
  of that shape drops in.
- **The reference machine** of `scx/SPRINT.md` (Linux, five workers). These numbers are from one
  Apple M2 Pro. Compare cells with each other, not with the numbers there.
