# SCX file format

This document is enough to write a decoder. It covers every file that SCX 0.1.0 to 0.5.1 writes, except for a
mistake of versions before 0.3.1 (section 7).

- `spec/decode.py` is a small decoder that follows this text. It is slow and needs only Python's standard library.
- `spec/samples/` has small files and their pixels as PNG (section 9).

[`DESIGN.md`](DESIGN.md) says why the format is like this and how the encoder makes its choices.

## 1. Overview

SCX stores 8-bit pixels with 1 to 4 channels, without loss. The first four bytes tell what follows:

| First bytes | What it is | Extension | Written since |
|---|---|---|---|
| `SCX7` | one image (section 3) | `.scx` | 0.1.0 |
| `SCXQ` | a sequence, each frame coded against the one before (section 5) | `.scxq` | 0.1.0 |
| `SCXG` | a sequence, up to `group` frames coded together (section 5) | `.scxq` | 0.3.0 |
| `SCXA` | an archive: a sequence whose groups can be saved one by one when a part of the file is damaged (section 5) | `.scxq` | not released yet |
| `SCH1` | a block of RGB frames inside an `SCXG` or `SCXA` file (section 4) | | 0.5.0 |

**How the format changes.** A new layout gets new first bytes. Files with the first bytes above stay readable as
described here. A reader must refuse first bytes it does not know.

**Errors.** Where this text says that something *must* hold, a reader refuses the file if it does not. Ranges and limits given in a
layout are musts too. A reader also refuses a file that ends too early or that has bytes left over, and a block with a wrong checksum.

**What checksums do not cover.** The headers of `SCXQ` and `SCXG` files (section 5) have none; those of `SCXA` have. And nothing in a frame says which frame came before
it: if a frame of an `SCXQ` file or of a live stream is lost, the frames after it, up to the next key frame, may decode to wrong pixels without
an error. Whoever cuts or sends a sequence must take care of that.

**Untrusted files.** A file of a few hundred bytes can describe an image of 65535 × 65535 pixels. Set a limit that fits your use, and check the
dimensions before you allocate memory. The Python package refuses more than 2^28 pixels at once unless told otherwise.

### Notation

- `u8` and `u32` are unsigned integers, `u32` with the lowest byte first. Use 64-bit numbers for pixel numbers and distances.
- `a >> n` on a negative number rounds down (arithmetic shift).
- `bitlen(v)` is the number of bits needed to write `v`: `bitlen(0)` = 0, `bitlen(1)` = 1, `bitlen(255)` = 8, `bitlen(256)` = 9.
- `[c]` is 1 if the condition c holds, else 0.
- Pixels are numbered row by row from the top left: pixel (x, y) of an image of width w has number y·w + x. A *distance* is
  a difference of two such numbers. The left neighbour is at distance 1, the pixel above at distance w. For
  x = 0, distance 1 is the last pixel of the row above.
- Channels: 1 = gray, 2 = gray and alpha, 3 = red, green, blue, 4 = red, green, blue, alpha. Alpha is not premultiplied.

## 2. Building blocks

### 2.1 Varint

7 bits per byte, lowest bits first. The top bit of a byte is 1 if another byte follows. At most 10 bytes, and the value must fit where it is used.

### 2.2 Stream

A `u32` length and that many bytes.

### 2.3 Checksum

A `u32` over the bytes it covers. All arithmetic is modulo 2^64:

```
K = 0x9E3779B97F4A7C15
h = (number of bytes · K) xor 0x5CA1AB1E
for each whole group of 8 bytes, v = the group as a number, lowest byte first:
    h = rotate_left((h xor v) · K, 29)
t = the 0 to 7 bytes left, as a number, lowest byte first
h = (h xor t) · K
h = h xor (h >> 32)
h = h · K
checksum = h >> 32
```

Checksums of no bytes: `0x60188D61`; of the 4 bytes `SCX7`: `0xD83980BB`; of the 20 bytes 0, 1, … 19: `0x68610405`.

It finds damage. It does not protect against someone who changes a file on purpose.

### 2.4 Bit stream

Bits are taken from the lowest bit of the first byte upwards. A number of n bits has its lowest bit first. The last byte is
filled up with zeros. Reading 0 bits gives 0. A reader need not check that all bits were used.

### 2.5 Hybrid number

A number coded as a token (0 to 63) and extra bits from a bit stream:

- token < 16: the number is the token.
- else: n = (token − 16) div 2 + 3. The number is (2 + (token and 1)) · 2^n + the next n bits.

So token 16 is 16 to 23 (3 extra bits), 17 is 24 to 31, 18 is 32 to 47 (4 extra bits).

### 2.6 Zigzag

Signed numbers as unsigned ones: 0, −1, 1, −2, 2, … become 0, 1, 2, 3, 4, … An even v stands for v / 2, an odd v for
−(v + 1) / 2.

### 2.7 Frequency table

How often each symbol of an alphabet occurs, scaled to a sum of 2^scale. The size of the alphabet is known from where the table is used.

```
u8      scale (1 to 16)
varint  number of symbols with a frequency above 0
if that number is not 0:
    varint  the symbol `rest`
    for each other symbol with a frequency above 0, in ascending order:
        varint  this symbol − the one before it in this list − 1   (the first: the symbol itself)
        u8      frequency code q
```

The frequency for q is q if q < 16, else (16 + (q and 15)) · 2^((q >> 4) − 1). It must not be 0. The symbol `rest` gets
2^scale minus the sum of the others, which must be at least 1. Every symbol must be inside the alphabet, and `rest` must not be in the list.

`start(s)` is the sum of the frequencies of all symbols below s. Symbol s owns the *slots* start(s) to start(s) + freq(s) − 1.

A table without symbols is allowed; it still has its scale. Where this text gives the scale of a table, the byte is there and must have that value. No stream may take a symbol from it.

### 2.8 rANS stream

Symbols coded with frequency tables, in K lanes. K is known from where the stream is used, mostly 1. Each lane has a state x.

The stream begins with K states of 4 bytes each, **highest byte first**, lane 0 first. The bytes after them are shared by all
lanes. Symbol number n of the stream (from 0) uses lane n mod K. To take a symbol from a table:

```
slot = x mod 2^scale
s    = the symbol that owns slot
x    = freq(s) · (x >> scale) + slot − start(s)
while x < 2^23:
    x = x · 256 + the next byte
```

After the last symbol every state must be 2^23 and all bytes must be used. This finds damage that a wrong table
or a wrong context causes. A stream without symbols is K times `00 80 00 00`.

*Writing:* start with all states at 2^23 and go through the symbols from the last to the first. For each,
while x ≥ freq(s) · 2^(31 − scale), output x mod 256 and set x = x >> 8; then
x = (x div freq(s)) · 2^scale + x mod freq(s) + start(s). At the end output the states, last lane first, each lowest byte first. The stream is the
output in reverse.

### 2.9 Clamped gradient

The guess for a pixel value from the values to the left (a), above (b) and above left (c):

```
gradient(a, b, c) = a + b − c, limited to the range min(a, b) … max(a, b)
```

### 2.10 Copy

Copying n pixels from distance d is defined pixel by pixel: pixel i gets the value of pixel i − d, then i + 1, and so on. If n > d,
the copy reads pixels that it wrote itself, and the last d pixels repeat.

## 3. SCX7 image

### 3.1 Layout

```
"SCX7"
u32     width w        (1 to 65535)
u32     height h       (1 to 65535)
u8      channels       (1 to 4)
u8      tile_log2      (3 to 12)
u8      band_log2
u8      photo_mode     (0 or 1)
u8      flags
u32     G, colours in the palette   (at most w · h)
u32     L, colours with a symbol of their own   (at most G and at most 4095)
        palette, G entries                      (3.2)
        photo tile bitmap                       (3.3)
        tables                                  (3.4)
u32     checksum of everything above
for each band, from the top:                    (3.6)
    5 streams: S, D, DY, DX, RAW
    u32 checksum of these 5 streams with their lengths
for each photo tile, in tile order:             (3.7, 3.8)
    4 streams (photo_mode 0) or 3 streams (photo_mode 1)
    u32 checksum of these streams with their lengths
```

**Flags:**

| Bit | Meaning |
|---|---|
| 0 | The image needs the frame before it. |
| 1 | The palette refers to remembered colours. |
| 2 to 6 | Table S0, S1, D, DY, DX is the one the frame before used. It is not in the file. |
| 7 | Must be 0. |

Bits 1 to 6 must be 0 if bit 0 is 0. Bit 0 is only set in `SCXQ` files and in live streams (section 5). The frame before must have the same width, height
and channels.

**The canvas.** If bit 0 is set, the canvas is the frame before with this image below it: 2h rows, and `top` = h. Otherwise it
is this image alone: h rows, and `top` = 0. Pixel numbers and distances count on the canvas. Only the rows from `top` on are written.

**Order of decoding:** first all photo tiles, then the bands from the top.

### 3.2 Palette

Without flag bit 1: G times the bytes of one pixel (`channels` bytes).

With flag bit 1, for each entry a varint v:

- v = 0: a new colour. The bytes of the pixel follow.
- v > 0: a remembered colour. Its index is `last` + 1 + zigzag number (v − 1), where `last` is the index that the previous entry with v > 0
  used, or −1 for the first. The index must be inside the list of remembered colours (3.9).

The place of a colour in the palette, from 0, is its *rank*. Writers list no colour twice; a reader need not check.

### 3.3 Tiles

The image is cut into squares of 2^tile_log2 pixels, row by row from the top left. Tiles at the right and bottom edge may be smaller. The bitmap has one
bit per tile, 1 for a photo tile: tile k is bit k mod 8 (0 = lowest) of byte k div 8. It has as many bytes as needed. Unused bits are 0.

The pixels of photo tiles are coded in 3.7 or 3.8. All others are coded in the bands.

### 3.4 Tables

First five tables for the bands. A table whose flag bit is set is left out:

| Table | Alphabet | Used for |
|---|---|---|
| S0 | L + 65 | tokens, when the token before was a copy |
| S1 | L + 65 | tokens, when the token before was a literal |
| D | 7 | kind of distance |
| DY | 2048 | rows of a new distance |
| DX | 4096 | columns of a new distance |

A reused S0 or S1 must have the same alphabet, so the same L.

Then, only if there is a photo tile:

- photo_mode 0: 144 tables with an alphabet of 64 and scale 10.
- photo_mode 1: 3 × 16 bytes of code lengths (3.8).

### 3.5 Bands

A band is 2^band_log2 rows of the image, the last one what is left. If band_log2 is 16 or more, the whole image is one band. Copies may
reach back into earlier bands, and into the frame before. A copy never goes past the end of its band.

S, D, DY and DX are rANS streams with one lane. RAW is a bit stream.

### 3.6 Decoding a band

Set at the start of every band:

- the token before counts as a literal
- the *recent distances* r0 to r3 are 2, w + 1, max(3, w − 1), and w · h if the image needs the frame before, else 2w

Then go through the pixels of the band in order. Let i be the number of the pixel on the canvas. If it belongs to a photo tile, go on to the next pixel.
Otherwise take a symbol s from stream S, with table S1 if the token before was a literal, else S0.

**s ≤ L: a literal, one pixel.**

- s < L: the colour with rank s.
- s = L: the colour with rank L + (bitlen(max(0, G − L − 1)) bits from RAW).

The rank must be below G.

**s > L: a copy.**

1. Its length is the hybrid number with token s − L − 1 and extra bits from RAW.
2. Take a symbol from stream D:

   | Symbol | Distance |
   |---|---|
   | 0 | 1 |
   | 1 | w |
   | 2 to 5 | r0 to r3 |
   | 6 | a new one |

3. For a new distance, take y from stream DY. If y is 2047, y is instead the next bitlen(rows of the canvas) bits from RAW. Then take z
   from stream DX. If z is 4095, z is instead the next bitlen(2w + 2) bits from RAW. Such a y or z may also be small. The distance is **y · w − (the zigzag number z)**. Then r3 = r2, r2 = r1, r1 = r0,
   and r0 = the new distance. Symbols 0 to 5 do not change the recent distances.
4. The distance must be 1 to i. The length must be at least 1 and must end inside the band.
5. Copy that many pixels (2.10) and go on after them.

A copy counts and writes every pixel in its way, also those of photo tiles. In a valid file those keep their value; a reader need not check.

### 3.7 Photo tiles, photo_mode 0

A tile has four streams: a rANS stream with 3 lanes, then three bit streams, one per channel.

A photo tile is coded in three channels Y, Co, Cg. Images with 1 or 2 channels only have Y, and Co = Cg = 0. The tile does not look at pixels outside it.

For each pixel, row by row, and for each channel c (0 = Y, 1 = Co, 2 = Cg):

1. **Context.** e is the difference (step 2) of a pixel near by, v its value (step 3) in this channel, tw the width of the tile. *Up* is the pixel above.

   | | activity | near |
   |---|---|---|
   | first row | 0 | 2 · abs(e left), or 0 for the first pixel |
   | other rows, x > 0 | abs(v up − v up left) + abs(v up right − v up) | abs(e up) + abs(e left) |
   | other rows, x = 0 | the same | abs(e up) + abs(e up right) |

   In the first column, *up left* is *up*. In the last column, *up right* is *up*.

   ```
   q = 4 · ([activity ≥ 1] + [activity ≥ 4] + [activity ≥ 16]) + [near ≥ 1] + [near ≥ 3] + [near ≥ 10]
   if c > 0:  q = 3 · q + [abs(e of Y in this pixel) ≥ 1] + [abs(e of Y in this pixel) ≥ 4]
   ```

2. **Difference.** Take a token from the rANS stream with table 48 · c + q. The hybrid number with extra bits from bit stream c is the difference e as a zigzag number.
3. **Value.** v = guess + e. The guess is 0 for the first pixel of the tile, the value to the left in the first row, the value above in the first column, and
   else gradient(left, up, up left).

Y never gets a q above 15, so tables 16 to 47 are not used.

In a valid file Y is 0 to 255, Co and Cg are −255 to 255. A reader need not check, but no value in a damaged file may make it crash.

The lanes of the rANS stream go on over the whole tile. With three channels, lane c is channel c. The three bit streams of a gray tile are there too, the last two empty.

**Back to pixels:**

```
t = Y − (Cg >> 1)
G = Cg + t
B = t − (Co >> 1)
R = B + Co         each modulo 256
```

An image with 1 or 2 channels takes R (which is Y). Alpha is 255.

*Writing:* Co = R − B, t = B + (Co >> 1), Cg = G − t, Y = t + (Cg >> 1). A tile with any alpha other than 255 cannot be a photo tile.

### 3.8 Photo tiles, photo_mode 1

The same channels, guesses and conversion as in 3.7, without contexts and with a prefix code in place of rANS. A tile has three bit streams, one per
channel. For images with 1 or 2 channels the last two are empty.

Each channel has one prefix code for all tiles. Its 16 bytes hold the code lengths of tokens 0 to 31, two per byte, the lower token in the low half.
Length 0 means that the token does not occur. No length may be above 12, and the sum of 2^−length must not be above 1. Tokens 28 to 31 must not be used in a tile.

The codes follow from the lengths: go through the lengths from 1 to 12, and for each through its tokens in ascending order. The first code is 0. The next
code is one more than the last, with zeros added at the end when the length grows. In the bit stream a code comes with its **highest** bit first; its extra
bits follow as in 2.4.

The token and its extra bits are the hybrid number of the difference, as a zigzag number.

### 3.9 What a frame leaves for the next one

- its pixels
- the *remembered colours*: its palette in order, then, if it needed the frame before, the colours that frame left which are not in this palette, in their order.
  Only the first 16384 are kept.
- its five band tables, sent or reused

## 4. SCH1 block

Two or more RGB frames on top of each other. Only found inside `SCXG` files.

### 4.1 Layout

```
"SCH1"
u32     width w            (32 to 65535)
u32     rows h, all frames (up to 65535)
u32     rows f of one frame (at least 32, less than h, h is a multiple of f)
        192 tables, alphabet 64, scale 11
stream  codes: rANS with 4 lanes
stream  extra bits: a bit stream
u32     checksum of everything above
```

w · h must be at most 2^28. The codes have at most 2^25 + 3 tokens in all. "Take a value from table t" means: a token from the codes with table t, and the hybrid
number it makes with the extra bits.

### 4.2 Tokens

Go through all pixels of all frames in order; i is the number of the pixel, from 0. A token makes one or more pixels. At the start the *recent distances* r0 to r11 are 0 (not
set), and `last` is 0.

**Neighbours.** *Left* is pixel i − 1, *up* is i − w, *corner* is i − w − 1. A pixel with a negative number is black. Each is used as three numbers:
green, red − green, blue − green. The last two are differences of two bytes, −255 to 255.

**Kind of token.** Take a value from table 12 · last + 4 · edge + contrast:

- contrast: a = abs(green left − green corner) + abs(green up − green corner), then [a ≥ 1] + [a ≥ 12] + [a ≥ 90]
- edge: 0 if left and up are the same colour; else 1 if one of them is the same colour as corner; else 2

| Kind | Pixels | Distance | `last` becomes |
|---|---|---|---|
| 0 | 1, a literal (4.3) | | 0 |
| 1 | 1 | 1 | 1 |
| 2 | 1 | w | 1 |
| 3 | 2 + value from table 51 | 1 | 2 |
| 4 | 2 + value from table 52 | w | 2 |
| 5 | 2 + value from table 53 | w · f | 3 |
| 6 | 2 + value from table 54 | (2 + value from table 49) · w · f | 3 |
| 7 | 2 + value from table 55 | r[value from table 50], which must be below 12 | 3 |
| 8 | 2 + value from table 56 | y · w **+** (the zigzag number z), y from table 57, then z from table 58 | 3 |

Take the number of pixels first, then what the distance needs. Kinds above 8 must not occur.

- Kind 7 moves the distance it used to the front: r0 is that distance, and those before it move back by one.
- Kind 8 puts its distance in front: r11 = r10, … r1 = r0, r0 = the distance.

The distance must be 1 to i. A copy has at most 65535 pixels and must end inside the block. It may go over the end of a row or a frame.

Tables 48 and 59 are not used.

### 4.3 Literals

Three values, in the order green, red − green, blue − green. For each let a, b, d be the number of left, up and corner. For red − green and blue − green, first
bring a and b near d: a = d + wrap(a − d), b = d + wrap(b − d), where wrap(v) = ((v + 128) mod 256) − 128.

m = bitlen(abs(a − d) + abs(b − d) + 1) − 1.

| Number | Table |
|---|---|
| green | 60 + 9 · shape + m |
| red − green | 96 + 8 · size + min(m, 7) |
| blue − green | 128 + 32 · [the value taken for red − green is not 0] + 8 · size + min(m, 7) |

- shape: 0 if a = b; else 1 if a = d or b = d; else 3 if d is between a and b; else 2
- size: for v = the value taken for green, [v ≥ 1] + [v ≥ 6] + [v ≥ 38]

Take a value from that table. It must be below 256. As a zigzag number it is the difference e. Then:

```
green = (gradient(a, b, d) + e) mod 256
red   = (green + gradient(a, b, d) + e) mod 256       with a, b, d, e of red − green
blue  = (green + gradient(a, b, d) + e) mod 256       with a, b, d, e of blue − green
```

## 5. Sequences

All frames of a sequence must have the same width, height and channels. A sequence may have no frames.

### 5.1 SCXQ

```
"SCXQ"
u32     number of frames N
u32     key interval
N × u32 length of each frame
        N frames, each an SCX7 image
```

A frame without flag bit 0 is a *key frame*. The first frame must be one. To decode another frame, start at the last key frame before it and decode every
frame up to it. The key interval says how often the writer made a key frame. It is information only: go by the flags.

A live stream sends the same frames one by one, without this header. How a receiver finds the end of a frame is up to the transport: a
WebSocket sends one message per frame.

### 5.2 SCXG

```
"SCXG"
u32     number of frames N
u32     group, frames per block     (at least 1)
u32     rows f of one frame         (at least 1)
B × u32 length of each block        (B = N div group, rounded up)
        B blocks
```

Block k holds frames k · group and following, up to `group` of them, on top of each other, the first at the top. The last block has what is left. A block is an `SCX7`
image without flag bit 0, or an `SCH1` block. Its height must be f times the number of its frames. In an `SCH1` block, the rows of one frame are f too. One file may
have both kinds.

A block of more than one frame must have at most 2^28 pixels.

Every block can be decoded alone. Within a block the pixels come in order, except that the photo tiles of an SCX7 block come first.

### 5.3 SCXA

An `SCXG` sequence in which every group says itself what it is, so that the others can be read when a part of the file is lost. The file is groups, one after the other, and
then one index. Each has a header of 48 bytes and a payload:

```
"SCXA"
u8      version, 1
u8      kind: 0 = group, 1 = index
u8      channels
u8      0
u32     archive id
u32     group number
u32     first frame
u32     number of frames
u32     number of frames of the archive
u32     width
u32     rows f of one frame
u32     length of the payload
u32     checksum of the payload       (2.3)
u32     checksum of the 44 bytes before
        payload
```

The payload of a **group** is a block as in 5.2. Groups are numbered from 0, in the order of their frames. The archive id is the payload checksum of group 0, or the checksum
of no bytes when there are no frames. The archive id, channels, width, f and number of frames of the archive are the same in all headers of a file. A group has at least one
frame, its frames are below the number of frames of the archive, and its rows are at most 65535.

The **index** has the number of groups in the file as its group number, and 0 for first frame and number of frames. Its payload:

```
for each group, in order:
    u64     offset of its header in the file
    40 bytes    bytes 4 to 43 of its header
u32     length of the index, header included
```

So the last four bytes of a file say where the index starts. The first group is at offset 0, each other one starts where the one before ends, and the index where the last
one ends.

**Missing groups.** Group numbers and first frames must rise from group to group, but may skip some. The frames that no group has are *missing*: an archive made by recovery
lacks what could not be saved. A reader must say so when such a frame is asked for, and never give the other frames new numbers.

**Recovery.** When a file is not as described, its intact groups can be found without the index: look for headers with a right checksum everywhere. Accept a group only if the
checksum of its payload is right too, its header agrees with the others of the same archive, and it decodes to the size in its header. If the index is intact, a group
must be one that it lists, and its copy can replace a damaged header. If two groups claim the same number or frames and no index says which is right, accept neither. A file cut short
has no index, but every header has the number of frames of the archive, so the missing frames are known.

### 5.4 The .json files

`scx pack` and the recorder write a file `<name>.scxq.json` next to a sequence, with the names or times of the frames. It is not part of the format, and no
decoder needs it.

## 6. Limits

| | |
|---|---|
| Width and height of an image or block | 65535 |
| Pixels of a block with more than one frame | 2^28 |
| Frames of a sequence | 2^32 − 1 |
| Payload of a group in an `SCXA` file | 2^32 − 1 bytes |
| Palette ranks with their own symbol | 4095 |
| Remembered colours | 16384 |
| Length of a copy | SCX7: to the end of the band. SCH1: 65535 |

Encoders may choose everything that the layout leaves open: which tiles are photo tiles, which copies to make, tile and band size, table scales
where they are not fixed. No choice of the encoder changes how a file is decoded.

## 7. Files from before 0.3.1

Versions 0.1.0 to 0.3.0 sometimes wrote a table of photo_mode 0 wrong: they named the most frequent symbol as `rest`, although another symbol, almost as
frequent, had been given the remainder. The remainder was rounded down to a frequency that q can hold, and a reader gives what was lost to the wrong symbol.

It shows as an error in the rANS stream of a photo tile whose checksum is right: mostly the stream does not end as 2.8 says. The released
decoder then looks for the tables that may be wrong, moves the lost part back, and tries again until the stream ends right:
`before_0_3_1` in `scx/scx-core/src/rans.rs`, `repair_tables` in `lib.rs`. A decoder without this refuses such a file.

## 8. Example

An image of 4 × 2 pixels, RGB: in both rows three white pixels, then a black one. 96 bytes:

| Offset | Bytes | |
|---|---|---|
| 0 | `53 43 58 37` | `SCX7` |
| 4 | `04 00 00 00` `02 00 00 00` | 4 wide, 2 high |
| 12 | `03` `07` `09` `00` `00` | 3 channels, tiles of 128, bands of 512 rows, photo_mode 0, no flags |
| 17 | `02 00 00 00` `00 00 00 00` | G = 2, L = 0 |
| 25 | `00 00 00` `ff ff ff` | rank 0 is black, rank 1 is white |
| 31 | `00` | no photo tile |
| 32 | `0a 01 00` | S0: scale 10, one symbol, `rest` = 0. Frequency 1024 |
| 35 | `0a 03 00 03 55 01 55` | S1: scale 10, 3 symbols, `rest` = 0. Then 3 and 5 with 336 each, so 0 has 352 |
| 42 | `08 02 00 01 40` | D: scale 8, 2 symbols, 0 and 1 with 128 each |
| 47 | `0a 00` `0a 00` | DY and DX: empty |
| 51 | `46 88 51 38` | checksum of bytes 0 to 50 |
| 55 | `04 00 00 00` `0d 82 99 20` | stream S |
| 63 | `04 00 00 00` `02 00 01 00` | stream D |
| 71 | `04 00 00 00` `00 80 00 00` | stream DY: no symbols |
| 79 | `04 00 00 00` `00 80 00 00` | stream DX: no symbols |
| 87 | `01 00 00 00` `01` | stream RAW |
| 92 | `c9 3c 77 60` | checksum of bytes 55 to 91 |

L is 0, so symbol 0 of S is a literal with bitlen(2 − 0 − 1) = 1 bit from RAW, and symbol s > 0 is a copy with length token s − 1.

| Pixel | Table | x of S before | Slot | Symbol | Meaning |
|---|---|---|---|---|---|
| 0 | S1 | 226662688 | 288 | 0 | literal, RAW bit 1: rank 1, white. x becomes 352 · 221350 + 288 |
| 1 | S1 | 77915488 | 352 | 3 | copy, length 2. D gives symbol 0: distance 1 |
| 3 | S0 | 25565904 | 720 | 0 | literal, RAW bit 0: rank 0, black |
| 4 | S1 | 25565904 | 720 | 5 | copy, length 4. D gives symbol 1: distance w = 4 |

## 9. Samples

`spec/samples/` has these files. The PNG with the same name has the pixels, for a sequence all frames on top of each other.
`rgb_photo_level0.scx` and `gray_photo_level0.scx` have the pixels of `rgb_photo.png` and `gray_photo.png`.

| File | Covers |
|---|---|
| `rgb_text.scx` | no photo tile, two bands, ranks above L |
| `rgb_photo.scx` | photo_mode 0, tiles of different size |
| `rgb_photo_level0.scx` | photo_mode 1 |
| `gray_photo.scx`, `gray_photo_level0.scx` | photo tiles with one channel |
| `gray_alpha.scx` | 2 channels |
| `gray_alpha_photo.scx` | 2 channels, photo tile |
| `narrow.scx` | 3 pixels wide, every distance symbol, first recent distances |
| `rgba_photo.scx` | 4 channels, photo tile and transparent pixels |
| `key_frames.scxq` | `SCXQ`, 8 frames, key frames 0 and 5: palettes with remembered colours, reused tables, photo tiles |
| `group_few_colours.scxq` | `SCXG`, two `SCX7` blocks of 3 and 2 frames |
| `archive.scxq` | `SCXA`, three `SCH1` groups of 3, 3 and 2 frames |
| `group_desktop.scxq` | `SCXG`, an `SCH1` block of 8 frames with every kind of token, then an `SCX7` block of one frame |

They were written by SCX 0.5.1, `archive.scxq` by the version after it. Encoders may write other bytes for the same pixels. Tests check that the released decoder and `spec/decode.py` both read them.
