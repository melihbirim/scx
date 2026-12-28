"""Decodes SCX files as SPEC.md describes them. Slow, standard library only, and independent of the Rust code:
it is there to be read, and to check that SPEC.md and real files agree. It does not repair the files of section 7.

    python decode.py shot.scx shot.png        # one image
    python decode.py run.scxq run.png         # all frames, one below the other
"""
import struct
import sys
import zlib
from collections import namedtuple

Image = namedtuple("Image", "width height channels pixels")
M64 = (1 << 64) - 1
RANS_LOW = 1 << 23


class BadFile(ValueError):
    pass


def need(ok, what):
    if not ok:
        raise BadFile(what)


# ---------------------------------------------------------------- 2. Building blocks

def rotl64(v, n):
    return (v << n | v >> (64 - n)) & M64


def hash32(data):
    k = 0x9E3779B97F4A7C15
    h = (len(data) * k & M64) ^ 0x5CA1AB1E
    whole = len(data) // 8 * 8
    for (v,) in struct.iter_unpack("<Q", data[:whole]):
        h = rotl64((h ^ v) * k & M64, 29)
    h = (h ^ int.from_bytes(data[whole:], "little")) * k & M64
    h ^= h >> 32
    return (h * k & M64) >> 32


class Bytes:
    def __init__(self, data):
        self.data, self.pos = data, 0

    def take(self, n):
        need(self.pos + n <= len(self.data), "truncated")
        self.pos += n
        return self.data[self.pos - n:self.pos]

    def u8(self):
        return self.take(1)[0]

    def u32(self):
        return int.from_bytes(self.take(4), "little")

    def stream(self):
        return self.take(self.u32())

    def varint(self):
        v = 0
        for shift in range(0, 64, 7):
            b = self.u8()
            v |= (b & 127) << shift
            if b < 128:
                return v
        raise BadFile("varint")

    def check(self, start):
        """The checksum here covers everything from `start` on."""
        want = hash32(self.data[start:self.pos])
        need(self.u32() == want, "checksum")


class Bits:
    """Bit stream, lowest bit of each byte first."""

    def __init__(self, data):
        self.data, self.pos, self.acc, self.n = data, 0, 0, 0

    def get(self, count):
        while self.n < count:
            need(self.pos < len(self.data), "bit stream too short")
            self.acc |= self.data[self.pos] << self.n
            self.pos += 1
            self.n += 8
        v = self.acc & ((1 << count) - 1)
        self.acc >>= count
        self.n -= count
        return v


def hybrid(token, bits):
    if token < 16:
        return token
    n = (token - 16) // 2 + 3
    return (2 + (token & 1) << n) + bits.get(n)


def unzigzag(v):
    return -(v + 1 >> 1) if v & 1 else v >> 1


class Table:
    """Symbol frequencies that add up to 2^scale."""

    def __init__(self, r, alphabet):
        self.scale, self.alphabet = r.u8(), alphabet
        need(1 <= self.scale <= 16, "table scale")
        used = r.varint()
        need(used <= alphabet, "table size")
        freq = [0] * alphabet
        if used:
            rest = r.varint()
            need(rest < alphabet, "table symbol")
            s = -1
            for _ in range(used - 1):
                s += 1 + r.varint()
                need(s < alphabet and s != rest, "table symbol")
                q = r.u8()
                freq[s] = q if q < 16 else (16 + (q & 15)) << (q >> 4) - 1
                need(freq[s] > 0, "table frequency")
            freq[rest] = (1 << self.scale) - sum(freq)
            need(freq[rest] > 0, "table sum")
        # for every slot: its symbol, the frequency of that, and slot - start(symbol)
        self.slots = [(s, f, k) for s, f in enumerate(freq) for k in range(f)]


class Rans:
    def __init__(self, data, lanes=1):
        self.data, self.pos, self.n = data, 4 * lanes, 0
        need(len(data) >= 4 * lanes, "rANS stream too short")
        self.x = [int.from_bytes(data[4 * j:4 * j + 4], "big") for j in range(lanes)]

    def get(self, table):
        need(table.slots, "symbol from an empty table")
        lane = self.n % len(self.x)
        self.n += 1
        x = self.x[lane]
        symbol, freq, k = table.slots[x & (1 << table.scale) - 1]
        x = freq * (x >> table.scale) + k
        while x < RANS_LOW:
            need(self.pos < len(self.data), "rANS stream too short")
            x = x << 8 | self.data[self.pos]
            self.pos += 1
        self.x[lane] = x
        return symbol

    def end(self):
        need(self.pos == len(self.data) and all(x == RANS_LOW for x in self.x), "rANS stream does not end where it should")


def clamped_gradient(left, up, corner):
    return max(min(left, up), min(max(left, up), left + up - corner))


# ---------------------------------------------------------------- 3. SCX7 image

class State:
    """What a frame leaves for the next one: pixels, remembered colours, the five tables."""

    def __init__(self, image, colours, tables):
        self.image, self.colours, self.tables = image, colours, tables


def decode_scx7(data, prev=None):
    r = Bytes(data)
    need(r.take(4) == b"SCX7", "not an SCX7 image")
    w, h, ch, tile_log2, band_log2, photo_mode, flags = r.u32(), r.u32(), r.u8(), r.u8(), r.u8(), r.u8(), r.u8()
    need(0 < w < 65536 and 0 < h < 65536 and 1 <= ch <= 4, "dimensions")
    need(3 <= tile_log2 <= 12 and photo_mode < 2 and flags < 128, "header")
    has_ref = flags & 1
    need(has_ref or flags == 0, "flags without a reference")
    if has_ref:
        need(prev and prev.image[:3] == (w, h, ch), "needs the frame before it")
    else:
        prev = None

    # palette
    colours, coded = r.u32(), r.u32()
    need(colours <= w * h and coded <= min(colours, 4095), "palette size")
    palette, last = [], -1
    for _ in range(colours):
        v = r.varint() if flags & 2 else 0
        if v == 0:
            palette.append(r.take(ch))
        else:
            last += 1 + unzigzag(v - 1)
            need(0 <= last < len(prev.colours), "palette reference")
            palette.append(prev.colours[last])

    # which tiles are photo tiles
    size = 1 << tile_log2
    tiles = [(x, y, min(size, w - x), min(size, h - y)) for y in range(0, h, size) for x in range(0, w, size)]
    bitmap = r.take((len(tiles) + 7) // 8)
    photos = [t for k, t in enumerate(tiles) if bitmap[k // 8] >> k % 8 & 1]

    # tables
    tables = []
    for k, alphabet in enumerate((coded + 65, coded + 65, 7, 2048, 4096)):
        if flags & 4 << k:
            tables.append(prev.tables[k])
            need(tables[k].alphabet == alphabet, "reused table does not fit")
        else:
            tables.append(Table(r, alphabet))
    if photos:
        photo_tables = [Table(r, 64) for _ in range(144)] if photo_mode == 0 else [prefix_code(r.take(16)) for _ in range(3)]
    r.check(0)

    rows = h if h < 1 << min(band_log2, 16) else 1 << band_log2
    bands = []
    for y in range(0, h, rows):
        start = r.pos
        bands.append((y, min(h, y + rows), [r.stream() for _ in range(5)]))
        r.check(start)
    photo_streams = []
    for _ in photos:
        start = r.pos
        photo_streams.append([r.stream() for _ in range(4 - photo_mode)])
        r.check(start)
    need(r.pos == len(data), "bytes after the image")

    # The canvas has the reference above the image. All positions below count its pixels.
    top = h if has_ref else 0
    canvas = bytearray(prev.image.pixels if has_ref else b"") + bytearray(w * h * ch)
    is_photo = bytearray(w * (top + h))
    for (x0, y0, tw, th), streams in zip(photos, photo_streams):
        channels = 1 if ch < 3 else 3
        rows_of_tile = (photo_tile if photo_mode == 0 else fast_photo_tile)(tw, th, channels, streams, photo_tables)
        for y, row in enumerate(rows_of_tile):
            at = (top + y0 + y) * w + x0
            for x, (luma, co, cg) in enumerate(row):
                t = luma - (cg >> 1)
                b = t - (co >> 1)
                rgb = (b + co & 255, cg + t & 255, b & 255)
                pixel = (rgb[:1] if ch < 3 else rgb) + ((255,) if ch in (2, 4) else ())
                canvas[ch * (at + x):ch * (at + x + 1)] = bytes(pixel)
            is_photo[at:at + tw] = b"\1" * tw
    for y0, y1, streams in bands:
        lz_band(canvas, is_photo, w, ch, top, top + h, top + y0, top + y1, streams, palette, coded, tables)

    known = set(palette)
    remembered = palette + [c for c in (prev.colours if prev else []) if c not in known]
    return State(Image(w, h, ch, bytes(canvas[top * w * ch:])), remembered[:16384], tables)


def lz_band(canvas, is_photo, w, ch, top, canvas_rows, y0, y1, streams, palette, coded, tables):
    after_match, after_literal, table_d, table_dy, table_dx = tables
    s, d, dy, dx = (Rans(x) for x in streams[:4])
    raw = Bits(streams[4])
    rank_bits = max(0, len(palette) - coded - 1).bit_length()
    dy_bits, dx_bits = canvas_rows.bit_length(), (2 * w + 2).bit_length()
    recent = [2, w + 1, max(3, w - 1), top * w or 2 * w]
    table_s = after_literal
    i, end = y0 * w, y1 * w
    while i < end:
        if is_photo[i]:
            i += 1
            continue
        symbol = s.get(table_s)
        if symbol <= coded:
            rank = symbol if symbol < coded else coded + raw.get(rank_bits)
            need(rank < len(palette), "colour rank")
            canvas[ch * i:ch * (i + 1)] = palette[rank]
            table_s = after_literal
            i += 1
            continue
        length = hybrid(symbol - coded - 1, raw)
        kind = d.get(table_d)
        if kind == 0:
            distance = 1
        elif kind == 1:
            distance = w
        elif kind < 6:
            distance = recent[kind - 2]
        else:
            up = dy.get(table_dy)
            if up == 2047:
                up = raw.get(dy_bits)
            aside = dx.get(table_dx)
            if aside == 4095:
                aside = raw.get(dx_bits)
            distance = up * w - unzigzag(aside)
            recent = [distance] + recent[:3]
        need(0 < distance <= i and 0 < length <= end - i, "match")
        copy(canvas, ch * i, ch * distance, ch * length)
        table_s = after_match
        i += length
    for x in (s, d, dy, dx):
        x.end()


def copy(canvas, to, distance, length):
    """Byte by byte in effect: a copy may read what it has just written."""
    piece = canvas[to - distance:to][:length]
    while len(piece) < length:
        piece += piece[:length - len(piece)]
    canvas[to:to + length] = piece


def photo_tile(tw, th, channels, streams, tables):
    codes = Rans(streams[0], 3)
    raw = [Bits(x) for x in streams[1:]]
    above = above_diff = None
    for y in range(th):
        row, diff = [], []
        for x in range(tw):
            pixel, d = [0, 0, 0], [0, 0, 0]
            for c in range(channels):
                if y == 0:
                    activity = 0
                    near = 2 * abs(diff[x - 1][c]) if x else 0
                    guess = row[x - 1][c] if x else 0
                else:
                    up = above[x][c]
                    activity = abs(up - above[max(x - 1, 0)][c]) + abs(above[min(x + 1, tw - 1)][c] - up)
                    near = abs(above_diff[x][c]) + abs(diff[x - 1][c] if x else above_diff[min(1, tw - 1)][c])
                    guess = clamped_gradient(row[x - 1][c], up, above[x - 1][c]) if x else up
                context = 4 * sum(activity >= v for v in (1, 4, 16)) + sum(near >= v for v in (1, 3, 10))
                if c:
                    context = 3 * context + sum(abs(d[0]) >= v for v in (1, 4))
                d[c] = unzigzag(hybrid(codes.get(tables[48 * c + context]), raw[c]))
                pixel[c] = guess + d[c]
            row.append(pixel)
            diff.append(d)
        yield row
        above, above_diff = row, diff
    codes.end()


def prefix_code(nibbles):
    """Code lengths of 32 tokens, as {(length, code read first bit first): token}."""
    lengths = [n for b in nibbles for n in (b & 15, b >> 4)]
    need(max(lengths) <= 12 and sum(4096 >> n for n in lengths if n) <= 4096, "prefix code")
    codes, code = {}, 0
    for n in range(1, 13):
        for token in range(32):
            if lengths[token] == n:
                codes[n, code] = token
                code += 1
        code <<= 1
    return codes


def fast_photo_tile(tw, th, channels, streams, codes):
    bits = [Bits(x) for x in streams]
    above = None
    for y in range(th):
        row = []
        for x in range(tw):
            pixel = [0, 0, 0]
            for c in range(channels):
                if y == 0:
                    guess = row[x - 1][c] if x else 0
                else:
                    guess = clamped_gradient(row[x - 1][c], above[x][c], above[x - 1][c]) if x else above[x][c]
                n = code = 0
                while (n, code) not in codes[c]:
                    need(n < 12, "prefix code")
                    n, code = n + 1, code << 1 | bits[c].get(1)
                token = codes[c][n, code]
                need(token < 28, "prefix code")
                pixel[c] = guess + unzigzag(hybrid(token, bits[c]))
            row.append(pixel)
        yield row
        above = row


# ---------------------------------------------------------------- 4. SCH1 block

def signed8(v):
    return (v + 128 & 255) - 128


def decode_sch1(data):
    r = Bytes(data)
    need(r.take(4) == b"SCH1", "not an SCH1 block")
    w, h, frame_rows = r.u32(), r.u32(), r.u32()
    need(32 <= w < 65536 and 32 <= frame_rows < h < 65536 and h % frame_rows == 0 and w * h <= 1 << 28, "dimensions")
    tables = [Table(r, 64) for _ in range(192)]
    need(all(t.scale == 11 for t in tables), "table scale")
    codes, extra = Rans(r.stream(), 4), Bits(r.stream())
    r.check(0)
    need(r.pos == len(data), "bytes after the block")

    def value(table):
        return hybrid(codes.get(tables[table]), extra)

    def colour(at):
        """Green, red minus green, blue minus green."""
        if at < 0:
            return 0, 0, 0
        red, green, blue = out[3 * at:3 * at + 3]
        return green, red - green, blue - green

    out = bytearray(3 * w * h)
    frame, recent, last, i = w * frame_rows, [0] * 12, 0, 0
    while i < w * h:
        left, up, corner = colour(i - 1), colour(i - w), colour(i - w - 1)
        contrast = abs(left[0] - corner[0]) + abs(up[0] - corner[0])
        edge = 0 if left == up else 1 if corner in (left, up) else 2
        kind = value(12 * last + 4 * edge + sum(contrast >= v for v in (1, 12, 90)))
        need(kind <= 8, "token")
        if kind == 0:
            coded = []
            for c in range(3):
                a, b, d = left[c], up[c], corner[c]
                if c:
                    a, b = d + signed8(a - d), d + signed8(b - d)
                size = (abs(a - d) + abs(b - d) + 1).bit_length() - 1
                if c == 0:
                    shape = 0 if a == b else 1 if d in (a, b) else 3 if min(a, b) < d < max(a, b) else 2
                    table = 60 + 9 * shape + size
                else:
                    table = (96 if c == 1 else 160 if coded[1] else 128) + 8 * sum(coded[0] >= v for v in (1, 6, 38)) + min(size, 7)
                coded.append(value(table))
                need(coded[c] < 256, "literal")
                diff = clamped_gradient(a, b, d) + unzigzag(coded[c])
                if c == 0:
                    green = out[3 * i + 1] = diff & 255
                else:
                    out[3 * i + 2 * (c - 1)] = green + diff & 255
            last = 0
            i += 1
            continue
        length = 1 if kind < 3 else 2 + value(48 + kind)
        if kind in (1, 3):
            distance = 1
        elif kind in (2, 4):
            distance = w
        elif kind == 5:
            distance = frame
        elif kind == 6:
            distance = (2 + value(49)) * frame
        elif kind == 7:
            rank = value(50)
            need(rank < 12, "rank")
            distance = recent.pop(rank)
            recent.insert(0, distance)
        else:
            rows = value(57)
            distance = rows * w + unzigzag(value(58))
            recent = [distance] + recent[:11]
        need(0 < distance <= i and length <= min(65535, w * h - i), "copy")
        copy(out, 3 * i, 3 * distance, 3 * length)
        last = 1 if kind < 3 else 2 if kind < 5 else 3
        i += length
    codes.end()
    return Image(w, h, 3, bytes(out))


# ---------------------------------------------------------------- 5. Sequences

def archive_groups(data):
    """The groups of an SCXA file: (first frame, number of frames, rows of a frame, block), and the frames of the archive."""
    def header(at):
        need(0 <= at <= len(data) - 48, "truncated archive")
        h = struct.unpack("<4s4B10I", data[at:at + 48])
        need(h[0] == b"SCXA" and h[1] == 1 and h[4] == 0 and h[14] == hash32(data[at:at + 44]), "archive header")
        return h
    start = len(data) - int.from_bytes(data[-4:], "little")
    index = header(start)
    _, _, kind, channels, _, archive, number, _, _, total, w, rows, size, check, _ = index
    listed = data[start + 48:]
    need(kind == 1 and size == len(listed) == 48 * number + 4 and check == hash32(listed), "index")
    groups, at, frame = [], 0, 0
    for k in range(number):
        entry = listed[48 * k:48 * k + 48]
        need(int.from_bytes(entry[:8], "little") == at and entry[8:] == data[at + 4:at + 44], "index entry")
        h = header(at)
        need(h[2] == 0 and (h[3], h[5], h[9], h[10], h[11]) == (channels, archive, total, w, rows), "group of another archive")
        first, count, size = h[7], h[8], h[12]
        block = data[at + 48:at + 48 + size]
        need(first >= frame and count and first + count <= total and hash32(block) == h[13], "group")
        groups.append((first, count, rows, block))
        at, frame = at + 48 + size, first + count
    need(at == start, "bytes between the groups and the index")
    return groups, total


def block_frames(block, count, rows):
    tall = decode_sch1(block) if block[:4] == b"SCH1" else decode_scx7(block).image
    need(tall.height == rows * count, "block height")
    n = tall.width * rows * tall.channels
    for k in range(count):
        yield Image(tall.width, rows, tall.channels, tall.pixels[k * n:(k + 1) * n])


def frames(data):
    """All images in a file, in order. None for a frame that a recovered archive lacks."""
    magic = data[:4]
    if magic == b"SCX7":
        yield decode_scx7(data).image
        return
    if magic == b"SCXA":
        groups, total = archive_groups(data)
        at = 0
        for first, count, rows, block in groups:
            yield from [None] * (first - at)
            yield from block_frames(block, count, rows)
            at = first + count
        yield from [None] * (total - at)
        return
    r = Bytes(data)
    r.take(4)
    if magic == b"SCXQ":
        count, _ = r.u32(), r.u32()
        state = None
        for size in [r.u32() for _ in range(count)]:
            state = decode_scx7(r.take(size), state)
            yield state.image
    else:
        need(magic == b"SCXG", "not an SCX file")
        count, group, rows = r.u32(), r.u32(), r.u32()
        need(group and rows, "sequence header")
        for size in [r.u32() for _ in range((count + group - 1) // group)]:
            here = min(group, count)
            count -= here
            yield from block_frames(r.take(size), here, rows)
    need(r.pos == len(data), "bytes after the sequence")


def png(images):
    """Frames of one size, one below the other, as a PNG file."""
    w, h, ch = images[0][:3]
    def chunk(name, body):
        return struct.pack(">I", len(body)) + name + body + struct.pack(">I", zlib.crc32(name + body))
    rows = b"".join(b"\0" + f.pixels[y * w * ch:(y + 1) * w * ch] for f in images for y in range(h))
    head = struct.pack(">IIBBBBB", w, h * len(images), 8, (0, 4, 2, 6)[ch - 1], 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", head) + chunk(b"IDAT", zlib.compress(rows, 9)) + chunk(b"IEND", b"")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    with open(sys.argv[1], "rb") as f:
        images = list(frames(f.read()))
    if None in images:
        sys.exit(f"frames {[k for k, i in enumerate(images) if i is None]} are missing")
    with open(sys.argv[2], "wb") as f:
        f.write(png(images))
    print(f"{len(images)} x {images[0].width}x{images[0].height}, {images[0].channels} channels")
