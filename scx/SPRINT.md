# Sprint grouped RGB experiment

Build from the scx directory.

```sh
cargo build --release -p scx-capi --features predictive-history --target-dir target/history
cargo test --release -p scx-core --features predictive-history --target-dir target/history
cargo test --release -p scx-core
```

For the Python adapter, set SCX_LIBRARY to the absolute path of the resulting shared library before importing scx. Use SequenceWriter with group=60, level=5, threads=1 and photo=True for the benchmark settings.

**Reading.** Every build reads SCH1: Python, C and npm, in every release after 0.4.1. Version 0.4.1 and earlier stop with "not an SCX7 file".

**Writing.** Only a build with the feature writes SCH1, so the released packages never do. It uses SCH1 for the groups of an RGB recording (SequenceWriter with group) and SCX7 for the rest. Files on disk must stay readable: a change to what SCH1 blocks look like needs a new name. Keep the original recordings while you evaluate it.

The matcher checks the previous frame first, takes long matches early and checks recent distances and older frames for shorter matches. It compares long equal spans in batches of 512 pixels and measures the tail exactly. The maximum copy is 65,535 pixels. The checked writer verifies reconstructed tokens against the source pixels before accepting the block.

Both builds let the C sequence reader borrow a frame directly from a cached group. The pointer expires on the next decoder call or when the decoder is freed. Copy it before retaining a frame. Python still returns independent arrays. The Rust frame and next methods retain their original signatures.

## Original Sprint benchmark

One Linux run on 361 sessions from m1im/osworld-verified-scx at a904141d114dda3c9da772e734f915a6d9e340ec used five workers with rotating codec order, BBM Compact 0.2.0 with group 60 and span 32, and the SCX settings above. Times sum process CPU for the Python adapters including native work, excluding input loading and external comparisons.

| Build | Bytes | Encode seconds | Decode seconds | Median warm seek ms |
| --- | ---: | ---: | ---: | ---: |
| BBM Compact | 378,878,256 | 186.76 | 104.90 | 1.532 |
| Sprint f7b330e | 349,553,678 | 178.51 | 98.56 | 1.275 |
| Sprint with borrowed frames | 349,553,678 | 182.23 | 98.05 | 0.666 |

Every build reproduced 8,748 frames and 3,971 indexed reads exactly. Both Sprint builds produced identical hashes in all sessions. The new build beat BBM on all three of size, encode CPU and full decode CPU in 82 sessions. BBM had lower median encode and decode latency. The clearest gain over the first Sprint build was repeated indexed access. Encoding took 2.1% more CPU than the first build. Repeat timings on target hardware before drawing conclusions about small differences.

## Adaptive matching and RGB batches

encode_rgb_batch and iter_grouped exist only when the library was built with the feature. In C, define SCX_PREDICTIVE_HISTORY before including scx.h. Build the Python wrapper and native library from the same revision. With SCX_LIBRARY set as above, run `PYTHONPATH=python python -m pytest python/tests` from scx.

```python
blob = scx.encode_rgb_batch(frames, group=60, threads=1, level=5, photo=True)
with scx.SequenceReader(blob) as reader:
    for frame in reader.iter_grouped():
        consume(frame)
```

Keep all input RGB arrays unchanged until encoding returns. The encoder borrows contiguous frames and packs strided inputs. Use SequenceWriter for streaming. The optional iterator transfers decoded groups to NumPy. Retaining one frame keeps its whole group alive. For sparse retention use ordinary iteration or copy the selected frames.

A separate five-worker run on the same corpus compared the batch APIs against BBM Compact with alternating order. SCX used 346.33 MB, 214.78 CPU seconds encoding and 103.74 CPU seconds decoding. BBM used 378.88 MB, 271.65 seconds and 141.63 seconds respectively. All 8,748 frames and 3,971 indexed reads matched the input. Median first access took 199.94 ms for SCX and 111.49 ms for BBM. Median warm access took 0.69 ms and 1.60 ms respectively. These are end-to-end in-memory Python timings and include adapter costs. The experiment used the pre-formatting build. Timing varies with load.
