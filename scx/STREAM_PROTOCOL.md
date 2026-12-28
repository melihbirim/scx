# SCXP: packets for live SCX streams (version 1)

A live SCX stream is a chain: each frame is coded against the one before it. A receiver that
misses one frame, gets one twice, or gets two in the wrong order would apply a delta to pixels the
sender never had, and show a wrong screen without knowing. SCXP puts each coded frame in a packet
with a 60-byte header that lets the receiver tell, before decoding, whether the packet is intact,
which stream it belongs to, where it sits in the stream, and which frame it was coded against; and
after decoding, whether the result is the sender's frame.

The codec is not changed. The payload of a packet is the SCX7 frame `StreamEncoder` writes.

One implementation, `scx-core/src/packet.rs`, is behind every binding:

| | sender | receiver |
|---|---|---|
| Rust | `scx_core::packet::PacketEncoder` | `PacketDecoder`, `parse` |
| C | `scx_packet_encoder_*` | `scx_packet_decoder_*`, `scx_packet_info` |
| Python | `scx.PacketEncoder` | `scx.PacketDecoder`, `scx.packet_info` |
| Browser / Node (wasm) | `ScxPacketEncoder` | `ScxPacketDecoder` |

## Transport

SCXP has no transport. One packet is one message: a WebSocket binary message, a WebTransport
datagram or one length-prefixed record on a WebTransport or TCP stream, a WebRTC data channel
message, a UDP datagram (fragmentation is the transport's). The library takes and gives byte
buffers and does no I/O.

What the application adds:

- **Message boundaries.** A packet is not self-delimiting on a byte stream beyond its length
  field (`60 + payload length`); use the transport's framing where it has one.
- **The key frame request.** When the decoder reports `NEED_KEYFRAME` or `INVALID_REFERENCE`, send
  the sender any message of your own ("key"); the sender passes `force_key` to its next `encode`.
  Without a back channel, the next periodic key frame (`key_interval`) recovers.
- **Secrecy and authenticity.** The checksums catch accidents, not attackers: anyone who can write
  to the transport can send valid packets. Use TLS (wss, WebTransport) for that.

## Packet

All integers are little-endian. A packet is the header followed by the payload, nothing after.

| offset | size | field | |
|---:|---:|---|---|
| 0 | 4 | magic | `SCXP` (53 43 58 50) |
| 4 | 1 | version | 1 |
| 5 | 1 | flags | bit 0: 1 = key frame, 0 = delta. Bits 1-7 are 0 |
| 6 | 1 | channels | 1 gray, 2 gray+alpha, 3 RGB, 4 RGBA |
| 7 | 1 | reserved | 0 |
| 8 | 2 | width | 1 to 65535 |
| 10 | 2 | height | 1 to 65535 |
| 12 | 4 | payload length | bytes after the header |
| 16 | 8 | stream id | names one run of one encoder |
| 24 | 8 | sequence number | 0 for the first packet of a stream, then +1 per packet |
| 32 | 8 | reference sequence number | the sequence number of the frame this one was coded against; a key frame carries its own |
| 40 | 8 | reference pixel checksum | pixel checksum of that frame; 0 in a key frame |
| 48 | 8 | reconstructed pixel checksum | pixel checksum of this frame |
| 56 | 4 | packet checksum | over header bytes 0-55 and the payload |
| 60 | | payload | one SCX7 frame (`SCX7` or `SCH1` block), same width, height and channels as the header |

- **Pixel checksum**: XXH64 with seed 0 of the frame's packed pixels (`width * height * channels`
  bytes, rows top to bottom, no padding).
- **Packet checksum**: the low 32 bits of `XXH64(payload, seed = XXH64(header[0..56], seed 0))`.

XXH64 is the public xxHash 64-bit function; any xxHash library computes both.

A packet is malformed (`CORRUPT_PACKET`) when it is shorter than 60 bytes, the magic differs, a flag
bit other than 0 or the reserved byte is set, channels is not 1-4, width or height is 0, the payload
length is not the number of bytes after the header, a key frame's reference sequence number is not
its own or its reference checksum is not 0, a delta's reference sequence number is not below its
own, the packet checksum differs, or the payload's own SCX header gives another size or channel
count than the packet header.

### Sender rules

- A **stream id** names one run of one encoder. Pick a new one (random 64 bits) every time an
  encoder is created: sequence numbers start at 0 again, and a receiver tells the two runs apart
  only by the id.
- Send a **key frame** first, then every `key_interval` frames, whenever the size or channel count
  changes, and when a receiver asks.
- A delta names the frame it was coded against. The encoder here always codes against the frame
  before (`reference = sequence - 1`); the format allows any earlier frame.
- The pixel checksum is taken from the pixels the encoder was given. `StreamEncoder` has decoded
  every coded frame again and compared it with those pixels before the packet leaves.

### Versions

A receiver checks the magic and the version before anything else and returns
`UNSUPPORTED_VERSION` for a version it does not read; the first five bytes keep their meaning in
every version. Anything that changes the bytes of a version 1 packet or the meaning of a field is a
new version. The reserved byte and flag bits 1-7 must be 0 in version 1, so a version 1 receiver
refuses a packet that uses them.

## Receiver

### State

- the stream id it follows (none at the start, or fixed by the application: "pinned");
- the highest sequence number of an intact packet of that stream;
- one frame, the last that passed every check, with its sequence number and pixel checksum;
- `synced`: whether that frame may serve as the reference of the next delta;
- the palette and tables the codec carries from one frame to the next.

Two states: **NEED_KEYFRAME** (`synced` false; at the start) and **SYNCED**.

```
                      key frame, verified
   ┌──────────────────────────────────────────────────┐
   │                                                  ▼
NEED_KEYFRAME ◄────────────────────────────────── SYNCED ──┐ delta on the held frame, verified
   │    ▲        delta names another frame            │  ▲ │ key frame, verified
   └────┘        reference checksum or size differs   │  └─┘
 delta: refused  decoded pixels differ                │
                 key frame fails to decode            └──► dropped, no change:
                 reset()                                   corrupt, duplicate, out of order,
                                                           wrong stream, unsupported, too large
```

### Steps for one packet

Each step either returns a status or goes on. Only step 5 can return `OK`.

1. **Integrity.** Magic, version, fields, packet checksum (see "Packet"). Then the size limit: a
   frame of more than `max_pixels` pixels gives `TOO_LARGE`. Nothing is allocated and no state
   changes before this step has passed. → `CORRUPT_PACKET`, `UNSUPPORTED_VERSION`, `TOO_LARGE`
2. **Stream.** A packet of another stream than the one followed is dropped (`WRONG_STREAM`), with
   one exception: a key frame, when the decoder is not pinned, starts the new stream (a sender that
   restarted). It replaces the old stream only if it passes step 5. With no stream yet, a delta
   gives `NEED_KEYFRAME`.
3. **Order.** Within the stream, a sequence number equal to the highest seen is `DUPLICATE`, a lower
   one `OUT_OF_ORDER`; both are dropped. Otherwise it becomes the highest seen.
4. **Reference** (deltas only). Not synced → `NEED_KEYFRAME`. The reference sequence number is not
   that of the held frame → a packet is missing: leave SYNCED, `NEED_KEYFRAME`. The held frame has
   another size or channel count, or another pixel checksum than the packet names → leave SYNCED,
   `INVALID_REFERENCE`. A delta is never decoded against any other frame than the one it names.
5. **Decode and verify.** The payload is decoded into a buffer of its own, against the held frame
   for a delta. If decoding fails, or the pixel checksum of the result is not the packet's: the
   result is discarded, a packet of the followed stream leaves SYNCED, and the status is
   `CORRUPT_PACKET` for a key frame, `INVALID_REFERENCE` for a delta. Otherwise the result replaces
   the held frame, the decoder is SYNCED, and the status is `OK`.

### Status values

| value | name | frame changed | state after | what to do |
|---:|---|---|---|---|
| 0 | `OK` | yes | SYNCED | show the frame |
| 1 | `NEED_KEYFRAME` | no | NEED_KEYFRAME | ask the sender for a key frame |
| 2 | `DUPLICATE` | no | unchanged | nothing |
| 3 | `OUT_OF_ORDER` | no | unchanged | nothing |
| 4 | `CORRUPT_PACKET` | no | unchanged¹ | nothing; the gap shows at the next packet |
| 5 | `INVALID_REFERENCE` | no | NEED_KEYFRAME | ask the sender for a key frame |
| 6 | `UNSUPPORTED_VERSION` | no | unchanged | nothing (or update the receiver) |
| 7 | `WRONG_STREAM` | no | unchanged | nothing (or route the packet elsewhere) |
| 8 | `TOO_LARGE` | no | unchanged | nothing (or raise `max_pixels`) |

¹ NEED_KEYFRAME when an intact key frame of the followed stream failed to decode in step 5.

`DUPLICATE` means the packet received last, again. A repeat of an older packet is `OUT_OF_ORDER`:
the decoder keeps one sequence number, not a history.

### Guarantees

- **A frame the decoder gives is the sender's frame**, bit for bit, of the stream and sequence
  number it reports. It passed the packet checksum, was decoded against the frame its sender
  named (same sequence number, same pixel checksum), and its own pixel checksum matched.
- **No partial frames.** A frame is decoded beside the held frame and swapped in whole after it
  verified. Every other status leaves the held frame untouched, and it stays readable: a viewer
  keeps showing the last good frame while it waits.
- **The reference is the decoder's.** Rust lends it as `&[u8]`; C lends a `const` pointer and
  documents that writing to it is not allowed; Python returns a copy; wasm gives an RGBA copy and
  never the reference. If the reference were damaged all the same, the next delta would fail its
  pixel checksum in step 5 and not be shown.
- **Bounded memory.** The held frame, the frame being decoded, and the previous frame's palette
  and tables. No queue, no reordering buffer, no history. Frames over `max_pixels` (default 2^26)
  are refused from the header alone.
- **No panic, no exception on any input**: every outcome is one of the nine values.

### Recovery

| event | what the receiver sees | recovers at |
|---|---|---|
| packet lost | `NEED_KEYFRAME` at the next delta | the next key frame |
| packet repeated | `DUPLICATE` | no loss |
| two packets swapped | the later one: `NEED_KEYFRAME`; the earlier one: `OUT_OF_ORDER` | the next key frame |
| packet damaged | `CORRUPT_PACKET`, then `NEED_KEYFRAME` at the next delta | the next key frame |
| viewer joins late | `NEED_KEYFRAME` until a key frame | the next key frame |
| viewer reconnects to the same sender | as a lost packet (or call `reset()`) | the next key frame |
| sender restarts (new stream id) | old stream's packets: `WRONG_STREAM`; its first packet is a key frame: `OK` | at once |
| size or channels change | the sender codes a key frame: `OK` | at once |
| two streams on one channel | pinned: the other stream is `WRONG_STREAM`. Not pinned: the decoder moves to whichever stream sent a key frame last; pin the decoder, or use one decoder per stream id (`parse` reads it) | |
| sender coded against other pixels | `INVALID_REFERENCE` | the next key frame |

No reordering buffer: a receiver that wants to survive reordering without a key frame holds back
packets itself, by the sequence number `parse` gives, and feeds them in order. On an ordered
transport (WebSocket, a WebTransport stream) there is nothing to reorder.

With a back channel, recovery takes one round trip plus one frame: the receiver asks on the first
refused packet, the sender's next frame is a key frame. Without one, it takes until the next
periodic key frame, half of `key_interval` on average.

A sender should not restart a stream under the same id: a decoder that has seen sequence number
100 of a stream drops a new packet 0 of it as `OUT_OF_ORDER`.

## Test vectors

`scx-core/tests/packet_vectors.txt`: one scripted session, one packet per line, for a decoder
created with `max_pixels` 4096 and not pinned:

```
STATUS hex-of-the-whole-packet [XXH64 of the decoded pixels, 16 hex digits, when STATUS is OK]
```

Feed the packets in order to one decoder; each must give the status on its line, and the frame
after an `OK` must hash to the value given. The 19 lines cover every status: a late join, a key
frame and a delta, a duplicate, a gap, a late packet, a key frame after loss, a flipped bit, a
truncated packet, version 2, another stream's delta, an intact delta coded against other pixels,
a change of size and channels, a frame over the limit, a sender restart and a straggler of the old
stream. The Rust (`tests/packet.rs`, which also regenerates and compares the file), Python
(`tests/test_packet.py`) and wasm (`js/test.mjs`) tests all run it; the C test
(`scx-capi/tests/smoke.c`) runs a lossy session of its own.

The first packet of the file, a delta (24 x 16 RGB, stream `0x1122334455667788`, sequence 1,
reference 0), header only:

```
53 43 58 50  01 00 03 00  18 00 10 00  5f 00 00 00    SCXP v1 delta 3ch 24x16, 95 payload bytes
88 77 66 55 44 33 22 11                               stream id
01 00 00 00 00 00 00 00                               sequence 1
00 00 00 00 00 00 00 00                               reference sequence 0
a9 ae 01 73 b0 01 45 a2                               reference pixel checksum
1f 88 53 6f 09 76 7b 9a                               reconstructed pixel checksum
a5 47 be ab                                           packet checksum
```

## Measurements

Apple M2 Pro, one thread. Two runs of `m1im/osworld-verified-scx` (1920 x 1080 RGB; "busy" =
`chrome/3299584d`, 15 screens with large changes; "quiet" = `chrome/030eeff7`, 26 screens that
mostly stay). To stand in for a live capture, every screen is shown 20 times under a 12 x 12 block
that moves each frame (`--hold 20`): 300 and 520 frames. Raw output: `corpus2/streambench_packets.txt`
(`scx stream RUN.scxq -k 60 --hold 20 -r 3 -l LEVEL`) and `corpus2/streambench_bbp1.txt`.
Repeat on the target machine before relying on small differences.

### Cost against plain `StreamEncoder` frames

| run, level | bytes per frame | header | encode ms/frame | | decode ms/frame | |
|---|---:|---:|---:|---:|---:|---:|
| busy, 0 | 31,898 | +0.19% | 4.54 → 5.12 | +12.9% | 1.32 → 1.87 | +41.7% |
| quiet, 0 | 4,442 | +1.35% | 2.28 → 2.85 | +25.0% | 0.76 → 1.30 | +70.0% |
| busy, 5 | 25,575 | +0.23% | 110.9 → 109.1 | −1.6% | 2.45 → 3.11 | +26.8% |
| quiet, 5 | 3,006 | +2.00% | 13.08 → 13.60 | +4.0% | 0.85 → 1.38 | +62.9% |
| busy, 5, every frame a new screen (`--hold 1`, 15 frames) | 203,604 | +0.03% | 128.7 → 128.1 | −0.5% | 10.72 → 11.27 | +5.1% |

- **Bytes**: 60 per packet. Target (under 64): met.
- **CPU**: the whole cost is one XXH64 pass over the frame on each side: 0.57 ms for 1080p RGB
  (10.9 GB/s), whatever the content. **The 5% target is met only where coding a frame costs over
  11 ms**: encoding at level 5 (and decoding screens that change completely is at the edge,
  +5.1%). It is missed at level 0 and for decoding frames that barely change, because SCX codes and decodes those in 1 to 5 ms and one pass
  over 6 MB of pixels is a large share of that. No full-frame checksum fits in 5% of a 0.8 ms
  decode (40 µs); a faster hash would halve the figure, not meet it. What would: not hashing pixels
  on the receiver, and trusting the chain instead (packet checksum, reference sequence number and
  reference checksum from the headers). That gives up the check on the decoder's own output and is
  not implemented.
- **Memory**: no full-frame copy was added. The encoder hashes the caller's pixels in place and
  copies the coded frame (not pixels) behind the header. The decoder hashes the frame the codec
  returned and keeps that buffer as the reference; it holds two frames at the peak, as
  `SeqDecoder` and the wasm decoder did.

### Loss

Level 0, the same lost packets for every method. "Wrong" counts frames shown that are not the
source frame. "Plain frames" is a receiver that decodes what arrives, as before this protocol.
"Asked": the receiver asks for a key frame when a packet is refused and the request reaches the
sender one frame later. Recovery is counted in frames from the first frame the viewer misses to
the next frame shown.

| loss | method | shown (busy / quiet) | wrong | recovery, mean | max | bytes vs no loss |
|---:|---|---:|---:|---:|---:|---:|
| 1% | plain frames | 299 / 513 | **5 / 30** | | | |
| | packets, key every 60 | 294 / 483 | 0 / 0 | 6.0 / 18.5 | 6 / 31 | +0% |
| | packets, asked | 298 / 516 | 0 / 0 | 2.0 / 2.0 | 2 / 2 | +20% / +21% |
| 5% | plain frames | 170 / 373 | **92 / 153** | | | |
| | packets, key every 60 | 65 / 189 | 0 / 0 | 46.5 / 47.3 | 56 / 56 | +0% |
| | packets, asked | 274 / 480 | 0 / 0 | 2.0 / 2.2 | 2 / 4 | +132% / +103% |
| 10% | plain frames | 164 / 235 | **107 / 159** | | | |
| | packets, key every 60 | 57 / 69 | 0 / 0 | 48.8 / 60.2 | 53 / 118 | +0% |
| | packets, asked | 262 / 435 | 0 / 0 | 2.4 / 2.2 | 4 / 4 | +212% / +237% |
| 20% | plain frames | 105 / 73 | **93 / 50** | | | |
| | packets, key every 60 | 12 / 18 | 0 / 0 | 77.0 / 67.3 | 120 / 120 | +0% |
| | packets, asked | 187 / 320 | 0 / 0 | 3.2 / 3.2 | 7 / 7 | +622% / +537% |

- **Zero wrong frames** with packets, in every run here and in every test (`tests/packet.rs`:
  loss at 1, 5, 10 and 20%, duplication, reordering, bit flips, truncation, late join, reconnect,
  mixed streams, deltas on wrong reference pixels, forged headers). Plain frames show wrong pixels
  in 2 to 89% of the frames they show.
- **Recovery latency**: with a request, 2 frames at 1 to 5% loss (the frame lost and the frame that
  reveals it; at 15 fps, 133 ms plus the round trip), up to 7 when the key frame itself is lost.
  Without one, the rest of the key interval: 6 to 77 frames on average at interval 60, 120 at
  worst.
- **Key frame cost**: a key frame is 133 times (busy) and 81 times (quiet) the size of a delta at
  level 0, and key frames are 69% and 59% of the bytes at interval 60 before any loss. Each recovery
  costs one: +20% bytes at 1% loss, +100 to 130% at 5%. On a transport that loses packets, a longer
  interval with requests is cheaper than a short interval.

### Against BBM 0.2.0 BBP1

Python adapters of both, `--hold 10` (150 and 260 frames), same lost packets, key frame asked one
frame after a refused packet (`corpus2/tools/streambench_bbp1.py`). Encode per frame sent, decode
per frame shown, process CPU ms.

| | bytes/frame, no loss | at 5% loss | encode | decode | wrong frames |
|---|---:|---:|---:|---:|---:|
| busy: SCXP level 5 | 35,616 | 87,891 | 89.9 | 3.6 | 0 |
| busy: SCXP level 0 | 45,504 | 108,690 | 6.4 | 2.5 | 0 |
| busy: BBP1 compact | 42,436 | 103,424 | 8.1 | 10.2 | 0 |
| busy: BBP1 fast | 60,608 | 158,304 | 3.6 | 4.7 | 0 |
| quiet: SCXP level 5 | 4,459 | 8,327 | 13.8 | 1.6 | 0 |
| quiet: SCXP level 0 | 6,513 | 12,329 | 3.1 | 1.5 | 0 |
| quiet: BBP1 compact | 6,225 | 10,769 | 2.4 | 5.1 | 0 |
| quiet: BBP1 fast | 7,705 | 13,836 | 2.8 | 4.6 | 0 |

Neither protocol showed a wrong frame at any loss rate. SCXP level 5 is the smallest and the
slowest to encode; BBP1 compact is 4 to 7% smaller than SCXP level 0, and encodes faster on the
quiet run and slower on the busy one; SCXP decodes 1.3 to 4 times faster. As protocols: BBP1's
header is 40 bytes against 60. It has no stream id (the transport must keep streams apart), CRC-32
pixel checksums against 64-bit ones, and a decoder that requires the exact next sequence number and
clears its reference on every refused packet: a repeated packet costs it a key frame (checked:
packet 1 sent twice gives `NeedKey`, and so does packet 2 after it), where SCXP answers
`DUPLICATE` and decodes packet 2.
