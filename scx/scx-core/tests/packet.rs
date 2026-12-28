//! SCXP packets over bad networks: whatever is lost, repeated, reordered, damaged or mixed in, a
//! decoder must give either the sender's exact frame or no frame.
//!
//! `packet_vectors.txt` holds one scripted session, one packet per line: the status a decoder must
//! return, the packet in hex and, for OK, the XXH64 of the pixels. The Python and JS tests read the
//! same file. If `vectors_are_stable` fails, packets on the wire changed: that needs a new protocol
//! version, not new vectors (`SCX_WRITE_VECTORS=1 cargo test` writes the file).

use scx_core::packet::{parse, xxh64, PacketDecoder, PacketEncoder, Status, HEADER_LEN};
use scx_core::Options;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

/// `n` screens of `w` x `h`: a flat page with a few coloured boxes, one small change per frame.
fn frames(n: usize, w: usize, h: usize, ch: usize, seed: u64) -> Vec<Vec<u8>> {
    let mut r = Rng(seed | 1);
    let mut f = vec![240u8; w * h * ch];
    (0..n)
        .map(|_| {
            let (bw, bh) = (1 + r.next() as usize % (w / 2), 1 + r.next() as usize % (h / 2));
            let (x, y) = (r.next() as usize % (w - bw + 1), r.next() as usize % (h - bh + 1));
            let colour = r.next().to_le_bytes();
            for row in y..y + bh {
                for px in f[(row * w + x) * ch..(row * w + x + bw) * ch].chunks_mut(ch) {
                    px.copy_from_slice(&colour[..ch]);
                }
            }
            f.clone()
        })
        .collect()
}

const W: usize = 96;
const H: usize = 64;

#[derive(Default)]
struct Report {
    ok: usize,
    wrong: usize,
    status: [usize; 9],
    keys: usize,
}

/// Send `frames` through `channel` (what arrives for each packet sent, in order) to one decoder.
/// With `feedback` the sender codes a key frame as soon as the decoder waits for one. Every OK is
/// compared with the source frame of that sequence number; every other status must leave the
/// decoder's frame as it was.
fn run(frames: &[Vec<u8>], key_interval: usize, feedback: bool, mut channel: impl FnMut(&[u8]) -> Vec<Vec<u8>>) -> Report {
    let mut enc = PacketEncoder::new(7, key_interval, &Options::default());
    let mut dec = PacketDecoder::new(0, 1);
    let mut rep = Report::default();
    for f in frames {
        let p = enc.encode(f, W, H, 3, feedback && dec.needs_keyframe()).unwrap();
        rep.keys += parse(p).unwrap().0.key as usize;
        for got in channel(p) {
            let before = dec.frame().map(|f| (f.seq, xxh64(f.pixels, 0)));
            let st = dec.push(&got);
            rep.status[st as usize] += 1;
            let now = dec.frame().map(|f| (f.seq, xxh64(f.pixels, 0)));
            if st == Status::Ok {
                let fr = dec.frame().unwrap();
                rep.ok += 1;
                rep.wrong += (fr.pixels != &frames[fr.seq as usize][..] || fr.stream_id != 7) as usize;
            } else {
                rep.wrong += (now != before) as usize;
            }
        }
    }
    rep
}

#[test]
fn clean_channel_decodes_every_frame() {
    let fr = frames(200, W, H, 3, 1);
    let rep = run(&fr, 30, false, |p| vec![p.to_vec()]);
    assert_eq!((rep.ok, rep.wrong, rep.keys), (200, 0, 7));
}

#[test]
fn loss_never_gives_a_wrong_frame() {
    let fr = frames(600, W, H, 3, 2);
    for percent in [1, 5, 10, 20] {
        for feedback in [false, true] {
            let mut r = Rng(percent * 2 + feedback as u64 + 1);
            let mut lost = 0;
            let rep = run(&fr, 30, feedback, |p| {
                if r.chance(percent) {
                    lost += 1;
                    vec![]
                } else {
                    vec![p.to_vec()]
                }
            });
            assert_eq!(rep.wrong, 0);
            assert!(lost > 0 && rep.ok > 0 && rep.ok + rep.status[Status::NeedKeyframe as usize] == 600 - lost);
            if feedback {
                // a loss shows at the next packet, and the one after is the key frame asked for
                assert!(rep.status[Status::NeedKeyframe as usize] <= lost);
            }
        }
    }
}

#[test]
fn duplicates_are_dropped() {
    let fr = frames(100, W, H, 3, 3);
    let rep = run(&fr, 30, false, |p| vec![p.to_vec(), p.to_vec()]);
    assert_eq!((rep.ok, rep.wrong, rep.status[Status::Duplicate as usize]), (100, 0, 100));
}

#[test]
fn reordering_never_gives_a_wrong_frame() {
    let fr = frames(400, W, H, 3, 4);
    let mut r = Rng(5);
    let mut held: Option<Vec<u8>> = None;
    let rep = run(&fr, 20, false, |p| match held.take() {
        Some(h) => vec![p.to_vec(), h], // the held packet arrives after its successor
        None if r.chance(10) => {
            held = Some(p.to_vec());
            vec![]
        }
        None => vec![p.to_vec()],
    });
    assert_eq!(rep.wrong, 0);
    assert!(rep.ok > 0 && rep.status[Status::OutOfOrder as usize] > 0);
}

#[test]
fn corruption_never_gives_a_wrong_frame() {
    let fr = frames(400, W, H, 3, 6);
    let mut r = Rng(7);
    let mut damaged = 0;
    let rep = run(&fr, 20, true, |p| {
        let mut p = p.to_vec();
        if r.chance(10) {
            damaged += 1;
            let bit = r.next() as usize % (p.len() * 8);
            p[bit / 8] ^= 1 << (bit % 8);
        }
        vec![p]
    });
    assert_eq!(rep.wrong, 0);
    assert_eq!(rep.status[Status::CorruptPacket as usize] + rep.status[Status::UnsupportedVersion as usize], damaged);
    let waited = rep.status[Status::NeedKeyframe as usize];
    assert!(rep.ok + waited == 400 - damaged && waited <= damaged);
}

#[test]
fn every_bit_flip_and_truncation_is_refused() {
    let fr = frames(2, W, H, 3, 8);
    let mut enc = PacketEncoder::new(7, 30, &Options::default());
    let key = enc.encode(&fr[0], W, H, 3, false).unwrap().to_vec();
    let delta = enc.encode(&fr[1], W, H, 3, false).unwrap().to_vec();
    for p in [&key, &delta] {
        let mut dec = PacketDecoder::new(0, 1);
        assert_eq!(dec.push(&key), Status::Ok);
        for bit in 0..p.len() * 8 {
            let mut bad = p.to_vec();
            bad[bit / 8] ^= 1 << (bit % 8);
            let st = dec.push(&bad);
            assert!(st == Status::CorruptPacket || st == Status::UnsupportedVersion, "bit {bit}: {st:?}");
        }
        for len in 0..p.len() {
            assert_eq!(dec.push(&p[..len]), Status::CorruptPacket, "length {len}");
        }
        assert!(!dec.needs_keyframe() && dec.frame().unwrap().pixels == &fr[0][..]);
    }
}

#[test]
fn late_join_and_reconnect_wait_for_a_key_frame() {
    let fr = frames(60, W, H, 3, 9);
    let mut enc = PacketEncoder::new(7, 10, &Options::default());
    let packets: Vec<Vec<u8>> = fr.iter().map(|f| enc.encode(f, W, H, 3, false).unwrap().to_vec()).collect();
    let mut dec = PacketDecoder::new(0, 1);
    // joins at packet 7: 7, 8, 9 are deltas, 10 is the next key frame
    for k in 7..10 {
        assert_eq!(dec.push(&packets[k]), Status::NeedKeyframe);
        assert!(dec.frame().is_none());
    }
    for k in 10..25 {
        assert_eq!(dec.push(&packets[k]), Status::Ok);
    }
    // connection lost for packets 25..33; back at 33
    for k in 33..40 {
        assert_eq!(dec.push(&packets[k]), Status::NeedKeyframe);
        assert_eq!(dec.frame().unwrap().seq, 24); // the last good frame stays up
    }
    for k in 40..60 {
        assert_eq!(dec.push(&packets[k]), Status::Ok);
        assert!(dec.frame().unwrap().pixels == &fr[k][..]);
    }
    // an application that knows it reconnected may also reset: same result
    dec.reset();
    assert_eq!(dec.push(&packets[45]), Status::NeedKeyframe);
    assert_eq!(dec.push(&packets[50]), Status::Ok);
}

#[test]
fn mixed_streams_never_mix_pixels() {
    let (fa, fb) = (frames(120, W, H, 3, 10), frames(120, W, H, 3, 11));
    let o = Options::default();
    let (mut ea, mut eb) = (PacketEncoder::new(0xA, 15, &o), PacketEncoder::new(0xB, 15, &o));
    let (mut free, mut only_a, mut only_b) = (PacketDecoder::new(0, 1), PacketDecoder::new(0, 1), PacketDecoder::new(0, 1));
    only_a.pin(0xA);
    only_b.pin(0xB);
    let (mut ok_a, mut ok_b, mut ok_free) = (0, 0, 0);
    for k in 0..120 {
        let pa = ea.encode(&fa[k], W, H, 3, false).unwrap().to_vec();
        let pb = eb.encode(&fb[k], W, H, 3, false).unwrap().to_vec();
        for (p, src, id) in [(&pa, &fa, 0xA), (&pb, &fb, 0xB)] {
            // a decoder for one stream takes all of it and nothing else
            let (mine, other) = if id == 0xA { (&mut only_a, &mut only_b) } else { (&mut only_b, &mut only_a) };
            assert_eq!(mine.push(p), Status::Ok);
            assert!(mine.frame().unwrap().pixels == &src[k][..]);
            assert_eq!(other.push(p), Status::WrongStream);
            *(if id == 0xA { &mut ok_a } else { &mut ok_b }) += 1;
            // a decoder for any stream follows key frames; what it shows is always a true frame
            if free.push(p) == Status::Ok {
                let f = free.frame().unwrap();
                assert!(f.stream_id == id && f.pixels == &src[f.seq as usize][..]);
                ok_free += 1;
            }
        }
    }
    assert_eq!((ok_a, ok_b), (120, 120));
    assert!(ok_free >= 16); // at least the key frames
}

/// Rewrite header fields of an intact packet and give it a matching checksum again.
fn forge(p: &[u8], edit: impl FnOnce(&mut [u8])) -> Vec<u8> {
    let mut p = p.to_vec();
    edit(&mut p);
    let sum = xxh64(&p[HEADER_LEN..], xxh64(&p[..56], 0)) as u32;
    p[56..60].copy_from_slice(&sum.to_le_bytes());
    p
}

#[test]
fn intact_delta_on_wrong_reference_is_refused() {
    // noise that stays: a delta can only get it from the reference
    let noisy = |seed: u64| -> Vec<Vec<u8>> {
        let mut r = Rng(seed);
        let base: Vec<u8> = (0..W * H * 3).map(|_| r.next() as u8).collect();
        (0..4).map(|k| { let mut f = base.clone(); f[k] ^= 255; f }).collect()
    };
    let (fa, fb) = (noisy(12), noisy(13));
    let o = Options::default();
    // two senders that (wrongly) share a stream id: their packets are intact and in sequence
    let (mut ea, mut eb) = (PacketEncoder::new(7, 30, &o), PacketEncoder::new(7, 30, &o));
    let pa: Vec<Vec<u8>> = fa.iter().map(|f| ea.encode(f, W, H, 3, false).unwrap().to_vec()).collect();
    let pb: Vec<Vec<u8>> = fb.iter().map(|f| eb.encode(f, W, H, 3, false).unwrap().to_vec()).collect();

    let mut dec = PacketDecoder::new(0, 1);
    assert_eq!(dec.push(&pa[0]), Status::Ok);
    assert_eq!(dec.push(&pb[1]), Status::InvalidReference); // caught by the reference checksum, before decoding
    assert!(dec.needs_keyframe() && dec.frame().unwrap().pixels == &fa[0][..]);
    assert_eq!(dec.push(&pa[2]), Status::NeedKeyframe);

    // the same delta with the reference checksum forged to match: it is decoded, beside the
    // reference, and the result is thrown away when it is not the sender's frame
    let mut dec = PacketDecoder::new(0, 1);
    assert_eq!(dec.push(&pa[0]), Status::Ok);
    let a_sum = parse(&pa[0]).unwrap().0.px_sum;
    let forged = forge(&pb[1], |p| p[40..48].copy_from_slice(&a_sum.to_le_bytes()));
    assert_eq!(dec.push(&forged), Status::InvalidReference);
    assert!(dec.needs_keyframe() && dec.frame().unwrap().pixels == &fa[0][..]);

    // a delta that claims to be a key frame, and a key frame with the wrong pixel checksum
    let mut dec = PacketDecoder::new(0, 1);
    assert_eq!(dec.push(&pa[0]), Status::Ok);
    let fake_key = forge(&pa[1], |p| {
        p[5] = 1;
        p[32..40].copy_from_slice(&1u64.to_le_bytes());
        p[40..48].fill(0);
    });
    assert_eq!(dec.push(&fake_key), Status::CorruptPacket);
    assert!(dec.frame().unwrap().seq == 0);
    let mut dec = PacketDecoder::new(0, 1);
    assert_eq!(dec.push(&forge(&pa[0], |p| p[48] ^= 1)), Status::CorruptPacket);
    assert!(dec.frame().is_none());
}

#[test]
fn damaged_packets_with_a_valid_checksum_never_give_a_wrong_frame() {
    // what a broken or hostile sender could send: any bytes, correctly checksummed
    let fr = frames(6, W, H, 3, 17);
    let mut enc = PacketEncoder::new(7, 3, &Options::default());
    let packets: Vec<Vec<u8>> = fr.iter().map(|f| enc.encode(f, W, H, 3, false).unwrap().to_vec()).collect();
    let mut r = Rng(18);
    let mut dec = PacketDecoder::new(0, 1);
    let mut ok = 0;
    for _ in 0..4000 {
        let p = &packets[r.next() as usize % packets.len()];
        let bad = forge(p, |p| {
            for _ in 0..1 + r.next() % 3 {
                let at = if r.chance(30) { r.next() as usize % 56 } else { HEADER_LEN + r.next() as usize % (p.len() - HEADER_LEN) };
                p[at] = r.next() as u8;
            }
        });
        if dec.push(&bad) == Status::Ok {
            // only when the pixels hash to what the header says, and the header's checksum field was not hit
            let f = dec.frame().unwrap();
            assert_eq!(xxh64(f.pixels, 0), parse(&bad).unwrap().0.px_sum);
            ok += 1;
        }
        if r.chance(20) {
            dec.push(&packets[0]); // a key frame, so deltas are tried against a real reference too
        }
    }
    assert!(ok < 4000);
}

#[test]
fn size_change_stream_restart_and_limits() {
    let o = Options::default();
    let mut enc = PacketEncoder::new(1, 30, &o);
    let mut dec = PacketDecoder::new(W * H, 1);
    let small = frames(3, W, H, 3, 14);
    let gray = frames(2, W / 2, H, 1, 15);
    let big = frames(1, W * 2, H, 3, 16);
    assert_eq!(dec.push(enc.encode(&small[0], W, H, 3, false).unwrap()), Status::Ok);
    assert_eq!(dec.push(enc.encode(&small[1], W, H, 3, false).unwrap()), Status::Ok);
    // a new size or channel count is a key frame without being asked
    let p = enc.encode(&gray[0], W / 2, H, 1, false).unwrap();
    assert!(parse(p).unwrap().0.key);
    assert_eq!(dec.push(p), Status::Ok);
    let f = dec.frame().unwrap();
    assert!((f.width, f.height, f.channels, f.seq) == (W / 2, H, 1, 2) && f.pixels == &gray[0][..]);
    assert_eq!(dec.push(enc.encode(&gray[1], W / 2, H, 1, false).unwrap()), Status::Ok);
    // over the decoder's limit: refused, and the frames after it wait for a key frame
    assert_eq!(dec.push(enc.encode(&big[0], W * 2, H, 3, false).unwrap()), Status::TooLarge);
    assert_eq!(dec.frame().unwrap().seq, 3);
    assert_eq!(dec.push(enc.encode(&small[2], W, H, 3, false).unwrap()), Status::Ok); // size changed back: a key frame

    // the sender restarts: new stream id, sequence numbers from 0
    let old_delta = enc.encode(&small[0], W, H, 3, false).unwrap().to_vec();
    let mut enc2 = PacketEncoder::new(2, 30, &o);
    assert_eq!(dec.push(enc2.encode(&small[1], W, H, 3, false).unwrap()), Status::Ok);
    let f = dec.frame().unwrap();
    assert!((f.stream_id, f.seq) == (2, 0) && f.pixels == &small[1][..]);
    assert_eq!(dec.push(&old_delta), Status::WrongStream); // a straggler of the old stream
    assert_eq!(dec.push(enc2.encode(&small[2], W, H, 3, false).unwrap()), Status::Ok);

    // a version this decoder does not know
    let p = enc2.encode(&small[0], W, H, 3, false).unwrap().to_vec();
    assert_eq!(dec.push(&forge(&p, |p| p[4] = 2)), Status::UnsupportedVersion);
    assert_eq!(dec.push(&p), Status::Ok);
}

fn name(s: Status) -> &'static str {
    ["OK", "NEED_KEYFRAME", "DUPLICATE", "OUT_OF_ORDER", "CORRUPT_PACKET", "INVALID_REFERENCE", "UNSUPPORTED_VERSION", "WRONG_STREAM", "TOO_LARGE"][s as usize]
}

/// The scripted session of `packet_vectors.txt`, for a decoder made with a limit of 4096 pixels.
fn vectors() -> Vec<(Status, Vec<u8>)> {
    let o = Options::default();
    let (w, h) = (24, 16);
    let fa = frames(9, w, h, 3, 21);
    let wide = frames(1, 2 * w, h, 4, 22);
    let huge = frames(1, 128, 64, 1, 25);
    let (mut a, mut b, mut c) = (PacketEncoder::new(0x1122334455667788, 60, &o), PacketEncoder::new(0xB, 60, &o), PacketEncoder::new(0x1122334455667788, 60, &o));
    let mut pa: Vec<Vec<u8>> = (0..9).map(|k| a.encode(&fa[k], w, h, 3, k == 5).unwrap().to_vec()).collect();
    pa.push(a.encode(&wide[0], 2 * w, h, 4, false).unwrap().to_vec());
    pa.push(a.encode(&huge[0], 128, 64, 1, false).unwrap().to_vec());
    let pb: Vec<Vec<u8>> = frames(2, w, h, 3, 23).iter().map(|f| b.encode(f, w, h, 3, false).unwrap().to_vec()).collect();
    let pc: Vec<Vec<u8>> = frames(8, w, h, 3, 24).iter().map(|f| c.encode(f, w, h, 3, false).unwrap().to_vec()).collect();
    let mut flipped = pa[6].clone();
    flipped[HEADER_LEN + 9] ^= 0x10;
    use Status::*;
    vec![
        (NeedKeyframe, pa[1].clone()),                   // joined late: a delta before any key frame
        (Ok, pa[0].clone()),                             // key frame
        (Ok, pa[1].clone()),                             // delta
        (Duplicate, pa[1].clone()),                      // the same packet again
        (NeedKeyframe, pa[3].clone()),                   // packet 2 is missing
        (OutOfOrder, pa[2].clone()),                     // packet 2, late
        (NeedKeyframe, pa[4].clone()),                   // still no key frame
        (Ok, pa[5].clone()),                             // key frame: decoding resumes
        (CorruptPacket, flipped),                        // packet 6 with one payload bit flipped
        (CorruptPacket, pa[6][..pa[6].len() - 1].to_vec()), // packet 6 truncated
        (Ok, pa[6].clone()),                             // packet 6 intact: the damaged copies changed nothing
        (UnsupportedVersion, forge(&pa[7], |p| p[4] = 2)), // version 2
        (WrongStream, pb[1].clone()),                    // a delta of another stream
        (InvalidReference, pc[7].clone()),               // intact, in sequence, coded against other pixels
        (NeedKeyframe, pa[8].clone()),                   // the chain is broken until a key frame
        (Ok, pa[9].clone()),                             // new size and channels: a key frame
        (TooLarge, pa[10].clone()),                      // 8192 pixels, over the limit of 4096
        (Ok, pb[0].clone()),                             // key frame of another stream: the sender restarted
        (WrongStream, pa[8].clone()),                    // a late delta of the old stream
    ]
}

#[test]
fn vectors_are_stable() {
    let mut dec = PacketDecoder::new(4096, 1);
    let mut text = String::new();
    for (k, (want, p)) in vectors().into_iter().enumerate() {
        let st = dec.push(&p);
        let hex: String = p.iter().map(|b| format!("{b:02x}")).collect();
        text += &format!("{} {hex}", name(st));
        if st == Status::Ok {
            text += &format!(" {:016x}", xxh64(dec.frame().unwrap().pixels, 0));
        }
        text.push('\n');
        assert_eq!(st, want, "vector {k}");
    }
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/packet_vectors.txt");
    if std::env::var_os("SCX_WRITE_VECTORS").is_some() {
        std::fs::write(&path, &text).unwrap();
    }
    // by lines: a Windows checkout may have turned the line ends into CR LF
    assert!(std::fs::read_to_string(&path).unwrap_or_default().lines().eq(text.lines()), "packets on the wire changed");
}
