//! Live stream packets (protocol SCXP, version 1): one coded frame per packet, with what a receiver
//! needs to refuse it when it was dropped, repeated, reordered or damaged on the way, or when it
//! was coded against pixels the receiver does not hold. The codec is unchanged: the payload is the
//! SCX7 frame `StreamEncoder` writes. One packet is one message of any transport (a WebSocket
//! binary message, a WebTransport datagram or stream chunk, a length-prefixed TCP record); the
//! transport is the caller's. Full description: `scx/STREAM_PROTOCOL.md`.
//!
//! All integers little-endian. 60-byte header, then the payload:
//!
//! | offset | size | field |
//! |---|---|---|
//! | 0  | 4 | magic "SCXP" |
//! | 4  | 1 | version (1) |
//! | 5  | 1 | flags: bit 0 = key frame; other bits 0 |
//! | 6  | 1 | channels (1-4) |
//! | 7  | 1 | reserved, 0 |
//! | 8  | 2 | width (1-65535) |
//! | 10 | 2 | height (1-65535) |
//! | 12 | 4 | payload length |
//! | 16 | 8 | stream id |
//! | 24 | 8 | sequence number |
//! | 32 | 8 | reference sequence number (key frame: its own) |
//! | 40 | 8 | reference pixel checksum (key frame: 0) |
//! | 48 | 8 | reconstructed pixel checksum |
//! | 56 | 4 | packet checksum |
//!
//! Pixel checksum: XXH64, seed 0, of the packed pixels (`width*height*channels` bytes).
//! Packet checksum: the low 32 bits of XXH64(payload, seed = XXH64(header bytes 0..56, seed 0)).

use crate::seq::StreamEncoder;
use crate::{decode_frame_ctx, info, needs_reference, FrameCtx, Image, Options};

pub const MAGIC: &[u8; 4] = b"SCXP";
pub const VERSION: u8 = 1;
pub const HEADER_LEN: usize = 60;
/// Largest frame a decoder takes unless told otherwise (as scx-wasm).
pub const DEFAULT_MAX_PIXELS: usize = 1 << 26;

const P1: u64 = 0x9E37_79B1_85EB_CA87;
const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const P3: u64 = 0x1656_67B1_9E37_79F9;
const P4: u64 = 0x85EB_CA77_C2B2_AE63;
const P5: u64 = 0x27D4_EB2F_1656_67C5;

#[inline(always)]
fn round(acc: u64, x: u64) -> u64 {
    acc.wrapping_add(x.wrapping_mul(P2)).rotate_left(31).wrapping_mul(P1)
}

#[inline(always)]
fn le64(b: &[u8]) -> u64 {
    u64::from_le_bytes(b[..8].try_into().unwrap())
}

/// XXH64 (the public xxHash 64-bit algorithm), so any language's xxHash library checks a packet.
// ponytail: scalar, about 11 GB/s; one pass per frame on each side is the protocol's whole CPU cost
// (STREAM_PROTOCOL.md "Measurements"). A SIMD hash (XXH3) would halve it and needs a new version.
pub fn xxh64(data: &[u8], seed: u64) -> u64 {
    let mut chunks = data.chunks_exact(32);
    let mut h = if data.len() >= 32 {
        let mut v = [seed.wrapping_add(P1).wrapping_add(P2), seed.wrapping_add(P2), seed, seed.wrapping_sub(P1)];
        for c in chunks.by_ref() {
            v[0] = round(v[0], le64(c));
            v[1] = round(v[1], le64(&c[8..]));
            v[2] = round(v[2], le64(&c[16..]));
            v[3] = round(v[3], le64(&c[24..]));
        }
        let mut h = v[0].rotate_left(1).wrapping_add(v[1].rotate_left(7)).wrapping_add(v[2].rotate_left(12)).wrapping_add(v[3].rotate_left(18));
        for x in v {
            h = (h ^ round(0, x)).wrapping_mul(P1).wrapping_add(P4);
        }
        h
    } else {
        seed.wrapping_add(P5)
    };
    h = h.wrapping_add(data.len() as u64);
    let mut rest = chunks.remainder();
    while rest.len() >= 8 {
        h = (h ^ round(0, le64(rest))).rotate_left(27).wrapping_mul(P1).wrapping_add(P4);
        rest = &rest[8..];
    }
    if rest.len() >= 4 {
        let x = u32::from_le_bytes(rest[..4].try_into().unwrap()) as u64;
        h = (h ^ x.wrapping_mul(P1)).rotate_left(23).wrapping_mul(P2).wrapping_add(P3);
        rest = &rest[4..];
    }
    for &b in rest {
        h = (h ^ (b as u64).wrapping_mul(P5)).rotate_left(11).wrapping_mul(P1);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(P2);
    h ^= h >> 29;
    h = h.wrapping_mul(P3);
    h ^ (h >> 32)
}

fn packet_sum(header: &[u8], payload: &[u8]) -> u32 {
    xxh64(payload, xxh64(&header[..56], 0)) as u32
}

/// What `PacketDecoder::push` did with a packet. Only `Ok` gives a new frame.
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Decoded and verified: `frame()` is this packet's frame.
    Ok = 0,
    /// A delta that cannot be decoded because a packet before it is missing, or none was decoded
    /// yet. The decoder waits for a key frame: ask the sender for one.
    NeedKeyframe = 1,
    /// The packet received last, again. Dropped.
    Duplicate = 2,
    /// Older than a packet already received. Dropped.
    OutOfOrder = 3,
    /// Not a packet, truncated, a field out of range, or a checksum mismatch. Dropped.
    CorruptPacket = 4,
    /// An intact delta whose reference is not the frame the decoder holds (other pixels, size or
    /// channels), or that did not decode to the pixels its sender had. The decoder waits for a key
    /// frame.
    InvalidReference = 5,
    /// A protocol version this decoder does not read. Dropped.
    UnsupportedVersion = 6,
    /// From a stream other than the one being decoded. Dropped.
    WrongStream = 7,
    /// A frame over the decoder's pixel limit. Dropped.
    TooLarge = 8,
}

/// A packet's header fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub key: bool,
    pub channels: usize,
    pub width: usize,
    pub height: usize,
    pub payload_len: usize,
    pub stream_id: u64,
    pub seq: u64,
    pub ref_seq: u64,
    pub ref_sum: u64,
    pub px_sum: u64,
}

/// Check a packet (framing, field ranges, checksum) without decoding it; gives the header and the
/// payload. For decoders, and for relays that route by stream id.
pub fn parse(packet: &[u8]) -> Result<(Header, &[u8]), Status> {
    if packet.len() < 5 || &packet[..4] != MAGIC {
        return Err(Status::CorruptPacket);
    }
    if packet[4] != VERSION {
        return Err(Status::UnsupportedVersion);
    }
    if packet.len() < HEADER_LEN {
        return Err(Status::CorruptPacket);
    }
    let (head, payload) = packet.split_at(HEADER_LEN);
    let u16_at = |p: usize| u16::from_le_bytes(head[p..p + 2].try_into().unwrap()) as usize;
    let u32_at = |p: usize| u32::from_le_bytes(head[p..p + 4].try_into().unwrap());
    let h = Header {
        key: head[5] & 1 != 0,
        channels: head[6] as usize,
        width: u16_at(8),
        height: u16_at(10),
        payload_len: u32_at(12) as usize,
        stream_id: le64(&head[16..]),
        seq: le64(&head[24..]),
        ref_seq: le64(&head[32..]),
        ref_sum: le64(&head[40..]),
        px_sum: le64(&head[48..]),
    };
    let fields_ok = head[5] & !1 == 0
        && head[7] == 0
        && (1..=4).contains(&h.channels)
        && h.width != 0
        && h.height != 0
        && h.payload_len == payload.len()
        && if h.key { h.ref_seq == h.seq && h.ref_sum == 0 } else { h.ref_seq < h.seq };
    if !fields_ok || u32_at(56) != packet_sum(head, payload) {
        return Err(Status::CorruptPacket);
    }
    Ok((h, payload))
}

/// Sender: pixels in, packet out. Wraps `StreamEncoder`, so every frame was decoded again and
/// compared before its packet is returned. Holds the previous frame and the last packet.
pub struct PacketEncoder {
    stream_id: u64,
    key_interval: usize,
    opt: Options,
    enc: Option<(StreamEncoder, (usize, usize, usize))>,
    seq: u64,
    prev_sum: u64,
    out: Vec<u8>,
}

impl PacketEncoder {
    /// `stream_id` names this run of the encoder: pick a new one (random, or a counter) every time
    /// an encoder starts, since sequence numbers start at 0 again. `key_interval` as
    /// `StreamEncoder`.
    pub fn new(stream_id: u64, key_interval: usize, opt: &Options) -> PacketEncoder {
        PacketEncoder { stream_id, key_interval, opt: opt.clone(), enc: None, seq: 0, prev_sum: 0, out: Vec::new() }
    }

    pub fn stream_id(&self) -> u64 {
        self.stream_id
    }

    /// Sequence number of the next packet.
    pub fn next_seq(&self) -> u64 {
        self.seq
    }

    /// Code one frame (`w*h*channels` bytes, packed) into a packet, valid until the next call. A
    /// key frame when `force_key` (a receiver asked for one), on the first frame, every
    /// `key_interval` frames, and when the size or channel count changes.
    pub fn encode(&mut self, px: &[u8], w: usize, h: usize, channels: usize, force_key: bool) -> Result<&[u8], String> {
        let dims = (w, h, channels);
        if self.enc.as_ref().map(|e| e.1) != Some(dims) {
            self.enc = Some((StreamEncoder::new(w, h, channels, self.key_interval, &self.opt)?, dims));
        }
        let frame = self.enc.as_mut().unwrap().0.encode(px, force_key)?;
        if frame.len() > u32::MAX as usize {
            return Err("coded frame too large for a packet".into());
        }
        let key = !needs_reference(frame);
        let px_sum = xxh64(px, 0);
        let (ref_seq, ref_sum) = if key { (self.seq, 0) } else { (self.seq - 1, self.prev_sum) };
        let out = &mut self.out;
        out.clear();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&[VERSION, key as u8, channels as u8, 0]);
        out.extend_from_slice(&(w as u16).to_le_bytes());
        out.extend_from_slice(&(h as u16).to_le_bytes());
        out.extend_from_slice(&(frame.len() as u32).to_le_bytes());
        for v in [self.stream_id, self.seq, ref_seq, ref_sum, px_sum] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&packet_sum(out, frame).to_le_bytes());
        out.extend_from_slice(frame); // the coded frame, not pixels
        self.seq += 1;
        self.prev_sum = px_sum;
        Ok(&self.out)
    }
}

/// The last verified frame of a `PacketDecoder`.
#[derive(Clone, Copy, Debug)]
pub struct Frame<'a> {
    /// `width*height*channels` bytes, packed
    pub pixels: &'a [u8],
    pub width: usize,
    pub height: usize,
    pub channels: usize,
    pub stream_id: u64,
    pub seq: u64,
    pub key: bool,
}

/// Receiver: packets in, verified frames out. Two states: waiting for a key frame (at the start,
/// and after anything that breaks the chain of references), or in step with the sender.
///
/// It owns its reference frame and lends it read-only, so nothing a caller does changes what the
/// next delta is applied to. A frame is decoded into a buffer of its own and replaces the
/// reference only after its pixel checksum matched: `frame()` never shows a frame in part.
/// Memory: the reference, the frame being decoded, and the previous frame's palette and tables;
/// frames over `max_pixels` are refused before anything is allocated. Nothing is queued.
pub struct PacketDecoder {
    max_pixels: usize,
    threads: usize,
    pinned: bool,
    stream: Option<u64>,
    /// highest sequence number of an intact packet of `stream`
    last_seq: Option<u64>,
    /// `cur` is the frame the next delta must name
    synced: bool,
    cur: Option<Image>,
    cur_seq: u64,
    cur_sum: u64,
    cur_key: bool,
    cur_stream: u64,
    ctx: Option<FrameCtx>,
}

impl PacketDecoder {
    /// Follows the stream of the first key frame it gets, and moves to another stream when a key
    /// frame of one arrives (a sender that restarted). `max_pixels` 0 = 2^26; `threads` as
    /// `decode_frame`.
    pub fn new(max_pixels: usize, threads: usize) -> PacketDecoder {
        PacketDecoder {
            max_pixels: if max_pixels == 0 { DEFAULT_MAX_PIXELS } else { max_pixels },
            threads: threads.max(1),
            pinned: false,
            stream: None,
            last_seq: None,
            synced: false,
            cur: None,
            cur_seq: 0,
            cur_sum: 0,
            cur_key: false,
            cur_stream: 0,
            ctx: None,
        }
    }

    /// Decode only stream `stream_id`: packets of any other give `WrongStream`. For transports that
    /// carry several streams, or to refuse a stream the application did not ask for.
    pub fn pin(&mut self, stream_id: u64) {
        if self.stream != Some(stream_id) {
            self.reset();
        }
        self.stream = Some(stream_id);
        self.pinned = true;
    }

    /// Forget the stream position and the reference (after a reconnect to another source, for
    /// one). The last frame stays readable; a pinned stream stays pinned.
    pub fn reset(&mut self) {
        if !self.pinned {
            self.stream = None;
        }
        self.last_seq = None;
        self.synced = false;
        self.ctx = None;
    }

    /// True while the decoder waits for a key frame.
    pub fn needs_keyframe(&self) -> bool {
        !self.synced
    }

    /// The last frame that passed every check; None before the first. It stays while later
    /// packets are refused.
    pub fn frame(&self) -> Option<Frame<'_>> {
        self.cur.as_ref().map(|img| Frame {
            pixels: &img.data,
            width: img.width,
            height: img.height,
            channels: img.channels,
            stream_id: self.cur_stream,
            seq: self.cur_seq,
            key: self.cur_key,
        })
    }

    /// Take one packet (one whole transport message). Returns `Status::Ok` when it gave a new
    /// frame, else why not; never panics on any input.
    pub fn push(&mut self, packet: &[u8]) -> Status {
        // 1. integrity: nothing below runs on a damaged packet, and it changes no state
        let (h, payload) = match parse(packet) {
            Ok(x) => x,
            Err(s) => return s,
        };
        if h.width * h.height > self.max_pixels {
            return Status::TooLarge;
        }
        if info(payload) != Ok((h.width, h.height, h.channels)) {
            return Status::CorruptPacket;
        }
        // 2. stream identity
        let same = self.stream == Some(h.stream_id);
        if !same && (self.pinned || (self.stream.is_some() && !h.key)) {
            return Status::WrongStream;
        }
        if self.stream.is_none() && !h.key {
            return Status::NeedKeyframe;
        }
        // 3. order
        if same {
            match self.last_seq {
                Some(last) if h.seq == last => return Status::Duplicate,
                Some(last) if h.seq < last => return Status::OutOfOrder,
                _ => self.last_seq = Some(h.seq),
            }
        }
        // 4. reference: a delta is decoded only against the very frame it names
        let reference = if h.key {
            None
        } else {
            if !self.synced {
                return Status::NeedKeyframe;
            }
            let cur = self.cur.as_ref().unwrap();
            if h.ref_seq != self.cur_seq {
                self.synced = false; // a packet between them is missing
                return Status::NeedKeyframe;
            }
            if (cur.width, cur.height, cur.channels) != (h.width, h.height, h.channels) || h.ref_sum != self.cur_sum {
                self.synced = false;
                return Status::InvalidReference;
            }
            Some(&cur.data[..])
        };
        // 5. decode beside the reference, publish only what matches the sender's pixels
        let ctx = if h.key { None } else { self.ctx.as_ref() };
        match decode_frame_ctx(payload, reference, ctx, self.threads) {
            Ok((img, ctx)) if (img.width, img.height, img.channels) == (h.width, h.height, h.channels) && xxh64(&img.data, 0) == h.px_sum => {
                self.cur = Some(img);
                self.ctx = Some(ctx);
                (self.cur_seq, self.cur_sum, self.cur_key, self.cur_stream) = (h.seq, h.px_sum, h.key, h.stream_id);
                (self.stream, self.last_seq, self.synced) = (Some(h.stream_id), Some(h.seq), true);
                Status::Ok
            }
            _ => {
                if same {
                    self.synced = false; // later deltas build on this frame
                }
                if h.key { Status::CorruptPacket } else { Status::InvalidReference }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xxh64_known_answers() {
        assert_eq!(xxh64(b"", 0), 0xEF46_DB37_51D8_E999);
        assert_eq!(xxh64(b"abc", 0), 0x44BC_2CF5_AD77_0999);
        assert_eq!(xxh64(b"Nobody inspects the spammish repetition", 0), 0xFBCE_A83C_8A37_8BF1);
    }
}
