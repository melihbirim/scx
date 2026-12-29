# scx-codec

Lossless codec for screenshots and screenshot sequences, plus a fast lossless WebP encoder.
numpy in and out.

```sh
pip install scx-codec   # Linux x86_64/aarch64, macOS arm64/x86_64, Windows x64
```

**Alpha.** The API may change before 1.0. Stored files stay readable: every release reads what earlier
releases wrote.

**Use 0.3.2 or later.** Versions before 0.3.1 can write an `.scx` or `.scxq` file that only 0.4.1 and later can decode,
without an error: about 1 in 1,000 desktop screenshots. Good files written by them still read fine.
`scx pack` before 0.3.2 says "already packed" even when a PNG has changed since. Run it again before you
delete any PNGs.

## Images

```python
import scx

data = scx.encode(img)                            # uint8 (h, w) or (h, w, 1..4)
img2 = scx.decode(data)                           # bit-exact
webp = scx.encode_webp(img, level=1, threads=4)   # standard lossless WebP, levels 0-4
```

## Sequences

Screenshots of one size: agent runs, test runs, screen recordings. Each frame is coded
against the previous one. ~58 KB per 1080p frame (~4.5 KB for one app window): 5x smaller
than one lossless WebP per screenshot, about the size of animated WebP.

```python
with scx.SequenceWriter("run.scxq", key_interval=60) as w:
    for shot in shots:
        w.add(shot)

r = scx.SequenceReader("run.scxq")
r[17], r[-1]                                      # random access from nearest key frame
for frame in r: ...
```

Every frame is decoded again and compared, then written to `run.scxq.part`, before `add` returns.
Leaving the block makes `run.scxq` from it in one step, and replaces a file of that name. Also after an
exception: a failed run is the one to keep. `close()` discards. After a kill (not a power cut):

```python
scx.recover("run.scxq.part", "run.scxq")          # number of frames saved
```

Then delete the `.part` file. While it is there, the next run writes `run.scxq.2.part`.

Memory does not grow with the run: 108 MB to write 134 frames of 1080p, and 108 MB to write 1,005. Reading them: 74 and 59 MB.
With `group=60` (see below): 541 MB to write 120 frames, 578 MB to write 600.
(`finish()` returns the file's bytes, so it holds the file. Leaving the block does not.)

For finished runs, `group=60` codes up to 60 frames together. ~40 KB per 1080p frame: 7x smaller
than one WebP per screenshot. The group's pixels stay in memory (60 frames of 1080p: 373 MB), here
(1.1 to 2.2x that, up to 10x with full-screen photos) and in the reader. With a path, the groups are coded
at the end, from the `.part` file: 1.2–3.5x the time of `SequenceWriter(group=60)` without one. Until the file is
complete, the coded groups are in a temporary file in the same folder.
`reader[i]` decodes a group only up to frame `i`: 17.5 ms and 24 MB at the median on OSWorld, where the
whole group took 40.4 ms and 121 MB.
Versions up to 0.4.1 stop with an error on most of these files.

```python
with scx.SequenceWriter("run.scxq", group=60) as w: ...
r = scx.SequenceReader("run.scxq")                # reads both kinds
```

### Damaged files

```python
with scx.SequenceWriter("run.scxq", group=20, recoverable=True) as w: ...

report = scx.recover_archive("run.scxq", "saved.scxq")   # the source is only read
r = scx.SequenceReader("saved.scxq")
r.missing                                         # [range(20, 40)]: r[20] raises ScxError, r[40] is still frame 40
```

With `recoverable=True` every group has its own frame numbers and checksums. When the file is damaged or cut later, all intact
groups can be saved. A damaged group is lost whole: use a group smaller than the run. Versions up to 0.5.1 can't
read these files. `recover_archive` never replaces a file. Without a second path it only reports:

| | |
|---|---|
| `recovered_frames`, `recovery_percent` | 100 only when nothing is missing |
| `recovered_groups` | `group`, `first_frame`, `last_frame`, `frames`, `offset`, `bytes`, `header_from_index` |
| `missing_frames` | `first_frame`, `last_frame`, `frames` of each gap |
| `damage` | `offset`, `bytes`, `group` (`None`: not known), `reason` |
| `archive` | `width`, `height`, `channels`, `frames`, the missing ones included. `None`: no group was found |
| `index` | `"intact"`, `"damaged"` or `"missing"` |
| `verification` | what was checked: hashes that were right, groups and frames that were decoded, parts that were refused |

The same from the shell: `scx recover run.scxq [-o saved.scxq] [--png DIR] [--report FILE.json]`. PNGs are named by frame number
(`frame_000040.png`). Exit code 0 when every frame was saved, else 1.

## Live streams over a lossy network

`StreamEncoder` gives bare coded frames: a receiver that misses one cannot tell. `PacketEncoder`
wraps each frame in a packet ([STREAM_PROTOCOL.md](../STREAM_PROTOCOL.md), 60 bytes of header)
and `PacketDecoder` gives a frame only when it is exactly the sender's. One packet is one message
of your transport (WebSocket, WebTransport, UDP); sending it is yours.

```python
enc = scx.PacketEncoder(key_interval=60, level=0)      # sender; a new random stream id
packet = enc.encode(frame, key=viewer_asked)           # bytes

dec = scx.PacketDecoder(stream_id=None)                # receiver; stream_id pins one stream
status = dec.push(packet)                              # scx.PacketStatus
if status == scx.PacketStatus.OK:
    show(dec.frame())                                  # a new array, yours
elif dec.needs_keyframe:
    ask_sender_for_key()                               # your own message
```

Lost, repeated, reordered and damaged packets, packets of another stream and deltas coded against
other pixels each give their own status and never a frame. `scx.packet_info(packet)` reads a
header without decoding.

## Packing agent runs

```sh
pip install "scx-codec[pillow]"
scx pack runs/                # runs/a/*.png -> runs/a.scxq and runs/a.scxq.json
scx pack runs/ -o packed/     # the same tree somewhere else
scx pack runs/ --recoverable -g 20   # files that `scx recover` can save parts of
```

One file per folder of PNGs, in step order (`step_10` after `step_2`). Every frame is read back and
compared with its PNG before the file is written in place. PNGs are never changed or deleted. A PNG
it can't keep exactly (16-bit, animated, broken) fails that run and leaves nothing behind.

Run it again any time: a packed run is compared with its PNGs, frame by frame, and skipped if every
pixel matches. If not, that run fails until you pass `-f`, which replaces the file.

The `.json` maps names to frames:

```python
images = json.load(open("runs/a.scxq.json"))["images"]
# [{"name": "step_1.png", "file": "a.scxq", "frame": 0}, ...]
```

A run whose screen size changes gets one file per size (`a.scxq`, `a.part2.scxq`).

## Recording a browser

```python
from scx.record import Recorder                   # needs Pillow; a Chromium page, Playwright sync API

with Recorder(page, "run.scxq"):                  # written on exit, also when the block raises
    page.goto("https://example.com")
    page.click("text=More information")
```

One frame per screen change, pixel-exact, at most `max_fps` a second (default 5); frame times in
`run.scxq.json`. One minute of a chat with streaming text at 720p: 0.5 MB, against 1.6 MB for lossy
H.264 (x264 veryfast) and 54 MB for the PNG frames Chrome sends. On pages with photos or maps
lossy video is smaller (REPORT.md). Script and browser player: `examples/record` in the repository.

## Pillow

```sh
pip install "scx-codec[pillow]"
```

```python
import scx.pillow                                 # registers .scx and .scxq
from PIL import Image

Image.open("shot.png").save("shot.scx")           # level=0..9, threads=N
Image.open("shot.scx")                            # L, LA, RGB or RGBA
im.save("out.webp", format="SCXWEBP")             # fast lossless WebP
first.save("run.scxq", save_all=True, append_images=rest, key_interval=60)
```

P and 1 images are stored as RGB(A) or L, same pixels. (`scx.encode` and `SequenceWriter` refuse P: pass
`img.convert("RGB")`.) A PNG with one transparent color is stored as RGBA. 16-bit, float and CMYK are refused.

## Notes

- `level` 0 (fastest) to 9 (smallest), default 5. `threads` does not change the output.
- Decode refuses images over `max_pixels` (default 2^28).
- `ValueError` for bad arguments. `scx.ScxError` for corrupt data. Pixels are checksummed. The
  frame count and group size in a `.scxq` file are not, unless it was written with `recoverable=True`.
- Native calls release the GIL. One reader or writer can be shared by threads: its calls run one at a
  time. For parallel reads, open one reader per thread. After a fork, open the reader in the child.
- To stop on SIGTERM, raise or call `sys.exit()` in the handler: the `with` block then saves the run.
  Calling `finish()` there raises an error when the signal comes in the middle of an `add()`.

## Build

Needs Rust. `pip install .` or `pip wheel . -w dist`. Prebuilt library:
`SCX_LIB=/path/to/libscx.so pip wheel .`. Tests: `python -m pytest tests`.

Source and benchmarks: https://github.com/melihbirim/scx. BSD-3-Clause.
