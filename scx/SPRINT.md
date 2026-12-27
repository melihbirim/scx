# SCH1: how it was built and measured

SCH1 is the block format for grouped RGB desktops. The layout and when it is used: `DESIGN.md`, "Blocks of RGB desktops". Current sizes and speed: `REPORT.md`. This file keeps the notes and measurements of the experiment.

The matcher checks the previous frame first, takes long matches early and checks recent distances and older frames for shorter matches. It compares long equal spans in batches of 512 pixels and measures the tail exactly. The maximum copy is 65,535 pixels. The checked writer verifies reconstructed tokens against the source pixels before accepting the block.

The C sequence reader can borrow a frame directly from a cached group. The pointer expires on the next decoder call or when the decoder is freed. Copy it before retaining a frame. Python still returns independent arrays. The Rust frame and next methods retain their original signatures.

## Original Sprint benchmark

One Linux run on 361 sessions from m1im/osworld-verified-scx at a904141d114dda3c9da772e734f915a6d9e340ec used five workers with rotating codec order, BBM Compact 0.2.0 with group 60 and span 32, and SCX with group 60, level 5, one thread and photo tiles on. Times sum process CPU for the Python adapters including native work, excluding input loading and external comparisons.

| Build | Bytes | Encode seconds | Decode seconds | Median warm seek ms |
| --- | ---: | ---: | ---: | ---: |
| BBM Compact | 378,878,256 | 186.76 | 104.90 | 1.532 |
| Sprint f7b330e | 349,553,678 | 178.51 | 98.56 | 1.275 |
| Sprint with borrowed frames | 349,553,678 | 182.23 | 98.05 | 0.666 |

Every build reproduced 8,748 frames and 3,971 indexed reads exactly. Both Sprint builds produced identical hashes in all sessions. The new build beat BBM on all three of size, encode CPU and full decode CPU in 82 sessions. BBM had lower median encode and decode latency. The clearest gain over the first Sprint build was repeated indexed access. Encoding took 2.1% more CPU than the first build. Repeat timings on target hardware before drawing conclusions about small differences.

## Adaptive matching and RGB batches

encode_rgb_batch codes frames that are already in memory. It writes the same bytes as SequenceWriter with group, in about the same time (7.9 against 8.1 ms per 1080p frame, Apple M2 Pro). iter_grouped reads without copying each frame (2.6 against 3.0 ms).

```python
blob = scx.encode_rgb_batch(frames, group=60, threads=1, level=5, photo=True)
with scx.SequenceReader(blob) as reader:
    for frame in reader.iter_grouped():
        consume(frame)
```

Keep all input RGB arrays unchanged until encoding returns. The encoder borrows contiguous frames and packs strided inputs. Use SequenceWriter for streaming. The optional iterator transfers decoded groups to NumPy. Retaining one frame keeps its whole group alive. For sparse retention use ordinary iteration or copy the selected frames.

A separate five-worker run on the same corpus compared the batch APIs against BBM Compact with alternating order. SCX used 346.33 MB, 214.78 CPU seconds encoding and 103.74 CPU seconds decoding. BBM used 378.88 MB, 271.65 seconds and 141.63 seconds respectively. All 8,748 frames and 3,971 indexed reads matched the input. Median first access took 199.94 ms for SCX and 111.49 ms for BBM. Median warm access took 0.69 ms and 1.60 ms respectively. These are end-to-end in-memory Python timings and include adapter costs. The experiment used the pre-formatting build. Timing varies with load.
