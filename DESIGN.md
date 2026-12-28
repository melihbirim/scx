# DESIGN — SCX v0 (draft)

How the format came to be, step by step. For the format as it is now, read [`SPEC.md`](SPEC.md).

## Core idea
Screenshots are mostly repeated pieces (glyphs, borders, flat fills) drawn from a few hundred to a few thousand colours.
**Map colours to small indices, then use LZ matching that knows the image is 2D, then a fast rANS entropy coder.**
The benchmark showed palette index + zstd-19 already reaches 0.163 bpp against WebP's 0.174, with no image-specific modelling.

## M0 changes (2026-12-20)
- **LZ matches reach the whole image**, not just the tile. Tiles are independent for entropy decoding only, which runs in parallel. Match copying is one sequential pass.
- **Entropy tables are shared image-wide** (in the header), for both LZ and photo mode.
- **Far match distances are coded as 2D (dy, dx)** with entropy coding, not raw bits.
- **Photo tiles form a mask:** decoded first; the LZ pass skips them but may copy across them. Photo contexts use (activity × neighbour-residual), and chroma also uses the Y residual.
- Dropped after testing: colour cache. Region decode is deferred (proposed change to F3).

## Bitstream layout
```
Header: magic, version, width, height, channels, tile size (default 256), flags
Global palette (optional): frequency-ranked colours, encoded with delta + rANS
Tile index: offset + size per tile (enables parallel and region decode)
Tiles[]: mode byte | payload | XXH3-32 checksum
```

## Tile modes
Each tile is classified by a cheap pass that counts colours and samples gradients.

| Mode | When | Method |
|---|---|---|
| SOLID | 1 colour | colour only |
| COPY | identical to an earlier tile | tile reference |
| PALETTE-LZ | ≤ 4096 colours, low gradient | see below (main path) |
| PHOTO | many colours, smooth gradients | see below |
| RAW | fallback | stored bytes |

### PALETTE-LZ (main path)
1. Map each pixel to its global palette index. The palette is ranked by frequency, so common colours get small numbers. If a tile uses 256 colours or fewer, a local remap gives 8-bit indices.
2. LZ over the index stream, with match sources:
   - **UP** (distance = width): row above. A 2-bit token, very cheap.
   - **LEFT-RUN**: repeat the previous pixel.
   - **Recent distances** cache (4 entries), which catches repeated glyph spacing.
   - **Hash-chain match** (4-pixel hash, window = 1–4 MB). The chain depth depends on the effort level.
3. Parsing: greedy at level 0–2, lazy at 3–6, optimal (forward DP) at 7–9.
4. Entropy coding: 8-way interleaved rANS with static per-tile tables. Literal context = (left == up ? 1 : 0, whether the previous token was a match). Literal lengths and matches use hybrid-uint tokens, as JPEG XL does.

### PHOTO
- Reversible YCoCg-R colour transform, then the clamped-gradient predictor (as in fjxl/HALIC).
- Residuals become hybrid-uint tokens, entropy-coded with rANS. Context = small/large neighbour activity.
- Design goal: about 3.3 bpp at 300+ Mpx/s, matching JXL e1.

### Alpha
Coded as a separate plane with the same tile mode logic. Fully opaque tiles set a flag and send nothing.

## Effort levels
| Level | Classifier | LZ search | Parse | Palette |
|---|---|---|---|---|
| 0 | heuristic, every 8th row | UP/LEFT/recent only, 128-row bands | greedy | global; photo tiles use FAST-PHOTO (static prefix codes) |
| 3 (default) | heuristic | hash chain, depth 8 | lazy | global + local remap |
| 9 | try modes, keep smallest | depth 128 | optimal | per-tile optimised |

## Speed plan
- Palette lookup uses an open-addressing hash, SIMD for runs of the same colour.
- rANS decode is interleaved and branch-light. Tables fit in L1 cache.
- Tiles are encoded and decoded independently, so threading is trivial.

## Risks
| Risk | Mitigation |
|---|---|
| Global palette too large (gradients, photos) | Classifier sends those tiles to PHOTO. Palette is capped at 4096 entries. |
| Matches across tiles are lost | 256 px tiles are large enough. Test 512 px. Add an optional cross-tile reference window at high levels. |
| Bias from Chromium-only screenshots | Real-world corpus required before tuning. |
| HALIC already does this | Benchmark it. Its README says screenshots need its slow levels, which is our opening. |

## Milestones
1. **M0** Prototype in Python/NumPy: palette + LZ + entropy estimate. Confirms the size gain before writing fast code.
2. **M1** Fast PALETTE-LZ + SOLID + COPY + RAW in the chosen language. Meets P2 and P3 on text/UI.
3. **M2** PHOTO mode + classifier, speed, band-parallel LZ. Done (M2, M2b, M2c).
4. **M3** Checksums + fuzzing, C ABI, Gray/GrayA/RGBA, effort levels. Meets F1, F4, F6, F8, P5, P7.
5. **M4** SIMD tuning (ARM and x86), real-world corpus, public benchmark.

## M2b changes (format SCX1)
- LZ streams are split into bands of 2^band_log2 rows (default 512), each with its own S/D/DY/DX/RAWL streams. Tables and palette stay global.
- The S context is "previous token was a literal": no pixel dependency, so bands entropy-decode in parallel. The copies run afterwards in raster order, so matches can still reach the whole image.
- recent[] distances reset at each band start.
- Encoder hash chains are global and built band-parallel. Windows that are one colour, equal to the row above, or inside photo tiles are not chained.

## M3 changes (format SCX3)
- Header: u8 channels (1–4) and u8 alpha_mode after the dimensions. Gray is coded as R=G=B. With alpha_mode 1, a nested gray SCX3 file of the alpha plane follows the body.
- u32 checksums (multiply-mix hash) after the header and tables, after each LZ band and after each photo tile. Trailing bytes are rejected.
- The decoder runs photo tiles in place and LZ bands in groups of `threads`.

## Level 0 changes (format SCX4)
- Header: u8 photo_mode after band_log2. 0 = context rANS photo tiles (levels 1–9). 1 = FAST-PHOTO (level 0).
- FAST-PHOTO keeps the YCoCg-R transform and the clamped-gradient predictor, with the same tile-local edges as PHOTO.
  - Each channel gets one static canonical prefix code (max 12 bits) over the hybrid tokens (28 symbols), stored as 48 bytes of length nibbles in place of PH[144].
  - Every token gets a code: the encoder builds the histogram from every 4th row of each photo tile, with a floor count of 1.
  - Each tile is three bit streams (Y, Co, Cg), so the decoder has three independent dependency chains.
  - Decoding is one 21-bit peek per symbol: a 4096-entry table gives base value, code length and extra-bit count.
- The level-0 classifier samples every 8th row (`Options::class_step`; levels 1–9 use every 2nd).
- One decoder for all levels: the photo mode is a per-file header choice.

## Native channels (format SCX5)
- Pixels are coded with all their channels (1 gray, 2 gray+alpha, 3 RGB, 4 RGBA). An LZ literal or match covers whole pixels. Palette entries are `channels` bytes. The nested alpha image and the alpha_mode byte are gone.
- The decoder writes the output buffer directly; it no longer expands to RGB and converts at the end.
- Photo tiles stay RGB internally and convert at load and store:
  - in gray formats they code Y only (Co = Cg = 0 implied);
  - in alpha formats a tile can be photo only if its alpha is 255 throughout.
- The LZ hot paths are monomorphised over the pixel width (`const PW`). A runtime width cost 15–30% on text encode (variable division, loops that were not unrolled).
- Memory cuts:
  - S symbols are packed in u16 (context in bit 15);
  - the raw-bit queue keeps only bits that matches carry, and literal escapes are interleaved when RAWL is written by walking S, D, DY and DX;
  - per-band hash heads are returned sparsely;
  - with one thread, the decoder runs each LZ operation as soon as it is decoded (no operation buffer).

## Literal cut-off and classifier fix (format SCX6)
- Header gains `u32 L` after `u32 G`. Palette ranks < L are S symbols; ranks ≥ L are the escape symbol plus `bits_for(G - L - 1)` raw bits in RAWL. The encoder picks L by a cost model (`pick_litn`): table entry ≈ 16 bits per context, against escape cost. Before, L was min(G, 4095), so every colour had a table entry.
- Photo classifier: the "many colours" rule also needs the most common colour to cover < 50% of the tile, or novelty ≥ 30%. This stops subpixel-antialiased text being coded as photo.

## Reference frames and sequences (format SCX7, container SCXQ)
- **Header:** byte 16 `ref_flag` (1 = the frame needs the previous frame of the same size and channels). Decoding without it is an error, never a guess.
- **Coding:** the encoder builds `[reference rows; frame rows]` (`top` = h). Link building covers both; bands cover only the frame rows. `recent` distance slots start at `top*w`. `is_photo` counts a pixel equal to the reference as not novel.
- **Decoding:** prefill the reference, decode the frame rows below it, split off.
- **Tables:** photo tables only if any photo tile exists. Rare dy/dx values are escaped (`pick_kept`, cost 20 bits per table entry); escaped dy uses `bits_for(top+h)` bits, zigzag dx `bits_for(2w+2)` bits.
- **Container SCXQ** (`scx-core/src/seq.rs`): `"SCXQ" | u32 N | u32 key_interval | N × u32 lengths | frames`. Every `key_interval`-th frame is a key frame (no reference). API: `encode_sequence`, `decode_sequence`, `decode_sequence_frame(k)` (decodes from the last key frame), `sequence_len`.
- **API:** `encode_frame(px, Option<reference>, …)`, `decode_frame(data, Option<reference>, threads)`, `needs_reference(data)`, `info(data)`.
- **Frame context** (`FrameCtx`, `encode_frame_ctx` / `decode_frame_ctx`): byte 16 holds flags: bit 0 `F_REF` (pixels), bit 1 `F_PAL` (palette coded against the colour dictionary), bits 2–6 (table S0, S1, D, DY, DX reused, not sent). Context bits are only valid with `F_REF`. The context is the colour dictionary (this frame's palette in rank order, then remembered colours it lacks, max 16K) and the five LZ tables in use. Key frames start a fresh dictionary. A dictionary palette entry is a varint: 0 = new colour (pw raw bytes follow), else 1 + zigzag(index − (last index + 1)).
- **Container SCXG (group mode):** `"SCXG" | u32 N | u32 group | u32 frame height h | ceil(N / group) × u32 block length | blocks`. A block is one image without reference, h × (frames in the block) rows, so it decodes like any image: SCX7, or SCH1 (below) for RGB desktops. The reader checks every block's size against the header before decoding; a block of more than one frame has at most 2^28 pixels, and any block 65535 rows. The encoder lowers `group` to fit. Encoder: `Options::frame_rows` = h tells it that the image is a stack (photo classifier looks at the same place in all frames above, photo pixels are indexed, the match one frame up is always tried, scrolls between neighbouring frames are searched). Files use the extension `.scxq` too.
- **Container SCXA (recoverable):** see "Recoverable archives".
- **C ABI:** `scx_seq_encoder_new/add/finish/free`, `scx_seq_encoder_new_grouped`, `scx_seq_decoder_new/next/frame/free`, return code `SCX_END`. The decoder borrows the caller's buffer and lends each frame until its next call.
- **Python:** `scx/python`, ctypes over the C ABI, numpy arrays in and out. `scx pack` (`pack.py`) writes one SCXG file per run and frame size, and `<run>.scxq.json`: `{"images": [{"name", "file", "frame"}, …]}`, one entry per PNG in step order. (The recorder's `.json` is another one: `width`, `height`, `frames`, `times`.)
- **Browser:** `scx-wasm` (plain exports: `scx_alloc`, `scx_dec_new/frame/reset/free`, `scx_dec_rgba/width/height`, `scx_dec_block` and `scx_dec_block_frame` for SCXG; status OK / ERR / NEED_KEY), RGBA out. JS `ScxSequence` reads all containers. Live streams: `StreamEncoder` (key frame every N or forced); frames are self-describing SCX7, sent one per message. Over a network that loses, repeats or reorders messages: `packet::PacketEncoder` / `PacketDecoder` (protocol SCXP, `scx/STREAM_PROTOCOL.md`), a 60-byte header per frame with stream id, sequence numbers and pixel checksums; the codec is unchanged.
- **Next:** cheaper raw escape bits (a third of a reference frame).

## Blocks of RGB desktops (format SCH1)
- **Where:** only blocks of a SCXG or SCXA file, 3 channels, 2 or more frames, width and frame height 32 to 65535, at most 2^28 pixels. The encoder uses it at levels 1–9 with photo tiles on, unless the first, middle and last frame of the block have at most min(4096, frame pixels / 16) colours together, or the block needs over 2^25 symbols. Then it writes SCX7. The limit comes from 376 recordings: 15 with 465 to 1,955 colours in a frame, all smaller as SCX7, and 361 OSWorld runs, all but one over 10,000. Nothing in between was measured. The level and the thread count change nothing.
- **Layout:** `"SCH1" | u32 w | u32 rows | u32 frame height | 192 tables | u32 length, codes | u32 length, extra bits | u32 hash32 of all before`. Tables have scale 11. The codes are 4-lane rANS, one lane per symbol in turn. Values are hybrid integers: below 16 the symbol itself, else the symbol plus extra bits.
- **Tokens**, in pixel order. The kind is coded in a context of the left, upper and upper-left pixel and the last kind (tables 0–47):

  | Kind | Copies from | Length |
  |---|---|---|
  | 0 | nothing: a literal | 1 |
  | 1, 2 | the left pixel, the pixel above | 1 |
  | 3, 4 | the same | 2 + value |
  | 5 | the same place one frame up | 2 + value |
  | 6 | the same place 2 + r frames up | 2 + value, then r |
  | 7 | one of the last 12 distances, r | 2 + value, then r |
  | 8 | y rows up and x pixels aside | 2 + value, then y and zigzag x |

  Lengths go up to 65535. Lengths, r, y and x use tables 49–58. Kind 8, and kind 7 with r > 0, move their distance to the front of the 12.
- **Literals:** G, then R − G, then B − G, each as the zigzag difference from the clamped gradient left + up − upper-left (tables 60–191).
- **Check:** the encoder reads the block back against the source pixels before it accepts it.
- **Compatibility:** 0.4.1 and older stop with "not an SCX7 file". Later versions must keep reading these blocks. A change to the layout needs a new magic.

## Single frames of an SCH1 block (reader only, format unchanged)
- **Why:** a frame of a group was read by decoding the whole group: 60 frames of 1080p are 373 MB written to read 6. Numbers: `REPORT.md`, "Single frames of a group".
- **One frame of memory** (`predictive::Seeker`). Frame k + 1 is decoded over frame k, pixel by pixel in the same order. While pixel j of the new frame is decoded, the buffer holds the new frame before j and the old frame from j on. So:
  - a copy from the same place one frame up (kind 5) is already there: no work, however long;
  - a copy from less than a frame back reads the new frame, or, where it reaches behind the frame's start, the end of the old one, which is not written yet;
  - the neighbours for the contexts are read the same way. The first frame starts on zeros, as the block does.
- **Logs.** Before a pixel is replaced, the old one goes into the log of the frame that replaces it (spans in pixel order; 32 pixels ahead at a time, since new pixels come in runs). With the logs the reader
  - follows a copy from more than one frame back (kind 6, far kinds 7 and 8): the old pixel is in the log of the first later frame that replaced it, else still in the buffer;
  - goes back: swapping a frame's spans with the buffer turns frame k into k − 1, and the log into its opposite, so the same swap goes forward again. No decoding for a frame read before.
- **Reading frame k** decodes frames 0 to k once. Memory: one frame and the replaced pixels. A recording where every screen is new holds as much as before.
- **Where:** `SeqDecoder` uses it for every SCH1 block (`frame`, `next`, `frame_bytes`, the C and Python readers). `take_group` and SCX7 blocks decode whole, as before.
- **Falls back to the whole block** when the block gives its frames another height than the file, or when looking up old pixels has taken more steps than the block has pixels (a damaged or hostile block must not cost more than a full decode).
- **Same pixels:** a block that fails to decode whole fails here at the latest when its last frame is read; the checksum is checked before the first frame. Tests: `single_frames_in_any_order`, `damaged_blocks_read_like_the_whole_block` (3,000 damaged blocks, checksum off, against the whole-block decoder).
- **Measured and dropped** (`scx/scx-seekbench`): groups that end every 4 to 30 frames, groups cut where the screen changes, blocks without copies from further up than one frame, frames coded against one key frame. All make single frames cheaper to read and the files 10% to 10x larger: copies from frames far back are what makes group mode small.

## Recoverable archives (container SCXA)
- **Why:** SCXG has one header and one table of lengths, both without a checksum. One wrong bit there, or a file cut short, and no group can be read, although each block decodes alone. And nothing in a block says which frames it has.
- **Why a new container:** 0.5.1 and older refuse an SCXG file with bytes they do not know, at its end too ("trailing bytes after sequence"). There is no place for an extension that they would skip. So SCXA has its own magic, and it is opt-in: `SequenceWriter(group=N, recoverable=True)`, `scx pack --recoverable`. SCXQ and SCXG are written as before, byte for byte.
- **Layout** (`scx-core/src/archive.rs`, SPEC.md 5.3): groups, then an index. Each has a 48-byte header: magic, version, kind, channels, archive id, group number, first frame, frames, frames of the archive, width, frame height, payload length, hash32 of the payload, hash32 of the header. The blocks are those of SCXG. The index repeats every header with its offset. One group makes the file 128 bytes larger than SCXG, each further one 92.
- **Reading** (`open`): only a file in which every byte is where the index says is read. Otherwise the error names `scx recover`. The reader never repairs in silence.
- **Recovery** (`recover`): finds every header with a right hash, at any offset. A group is taken when the hashes of header and payload are right, it belongs to the archive that most headers belong to, an intact index lists it, and it decodes to the size in its header. The index also replaces damaged headers. Two groups that claim the same number or frames are both refused if no index decides. The result is a report and a new archive with the same group and frame numbers; the frames between are missing, in the report and for every reader.
- **Archive id:** the payload hash of group 0. It keeps groups of another file out, such as what an overwritten file left on the disk. Two archives that begin with the same group, size and number of frames have the same id; then only an index can tell their other groups apart, and clashing ones are refused.
- **Limits:** header numbers are checked (sizes, rows, 2^28 pixels, frames inside the archive, no sum that overflows) before anything is allocated, and `max_pixels` limits what is decoded. A file full of headers that each claim the rest of it costs at most about 4 times its size in hashing.
- **What it cannot do:** save a part of a group. Smaller groups lose less and compress worse (REPORT.md). SCXQ and SCXG files stay as they are: they have no frame numbers to recover by.
- **Interrupted writes:** `SequenceWriter` with a path keeps each frame in the `.part` file and makes the archive at the end in one step, so a killed run is saved with `scx.recover`, as before. `recover_archive` is for archives that were damaged, or cut in a copy or download.
- **Compatibility:** new versions read all older files. 0.5.1 and older refuse an SCXA file with a clear error (Python "not an SCXQ sequence", npm "not an SCX sequence"). A later layout gets a higher version byte: this reader then says that the file needs a newer version, and recovery does not touch it.
- **Files:** recovery only reads its source and creates its outputs exclusively. PNGs are named by frame number, and all names are checked before the first one is written.

## Coder choice per tile (encoder only, format unchanged)
- **Why:** on real web pages the classifier sent tiles to the photo coder that the LZ coder codes 3–4× smaller (soft gradients, shadows, repeated cards), and a photo that only scrolled was coded again in full, because `is_photo` looked for it in the reference at the same position only.
- **Scrolled photos:** with a reference, `scroll_dists` looks for up to 2 row offsets at which the frame repeats the reference. Per 8 column blocks (so a fixed sidebar does not hide a scrolling pane) each row gets a hash of 12 sampled pixels; rows whose hash occurs once in the reference and once in the frame vote for their offset; an offset needs max(16, h/16) votes. `is_photo` then counts a pixel equal to the reference at the same position or at one of these offsets as not novel, so a photo that only moved goes to the LZ pass, which copies it. Real pixels are compared, so a wrong offset costs time, never size. Only when some tile is a photo candidate.
- **By size:** each candidate photo tile is coded by the photo coder as before. Its size is known from its symbol counts (entropy per table, with an integer log2 so that every platform, wasm included, takes the same decisions) plus its raw bits. The tile is then coded alone by the LZ coder, with the reference rows it matches best above it, and leaves the photo coder if that is smaller. Alone, a tile has its own tables and cannot copy from its neighbours, so the LZ size is an upper bound.
- **Two tests skip most trials** (measured on 792 real-site and 244 benchmark tiles): the photo coder needs 6 bits a pixel or more (unless at least half of the tile is found in the reference, the edge of a scroll); the tile's new colours, at pw bytes of palette each, come to a third of the photo size or more. Above half the photo size the LZ coder won no tile; between 0.3 and 0.5 it won 21 of 60, for 1.4% of the gain.
- **Not at depth 0** (level 0): the LZ pass has no hash search there, and FAST-PHOTO is the speed level.
