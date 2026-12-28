#![no_main]
// A receiver of live packets (SCXP) that gets anything a network or a hostile sender can send. The input is one
// session: the first byte has the options (bit 0: only stream `PINNED`), then messages, each `edits u8 | length u16 |
// packet`. Changed packets fail their checksums, so `edits` makes them right again, or little behind them would be
// tested: bit 0 sets the payload length, bit 1 makes the packet follow the frame the receiver has, bit 2 sets the
// packet checksum; bit 3 resets the receiver first. The payload keeps its own checksum: the seq target decodes frames
// without it.
use libfuzzer_sys::fuzz_target;
use scx_core::packet::{parse, xxh64, PacketDecoder, Status, HEADER_LEN};

const MAX_PIXELS: usize = 1 << 12; // one packet of the seeds is over it
const PINNED: u64 = 0x1122334455667788; // the stream of most seeds

fuzz_target!(|data: &[u8]| {
    let Some((&options, mut data)) = data.split_first() else { return };
    let mut dec = PacketDecoder::new(MAX_PIXELS, 1);
    if options & 1 != 0 {
        dec.pin(PINNED);
    }
    // the frame that must be there: size, stream, number, checksum of its pixels
    let mut held: Option<((usize, usize, usize), u64, u64, u64)> = None;
    while data.len() >= 3 {
        let (edits, n) = (data[0], u16::from_le_bytes([data[1], data[2]]) as usize);
        let (packet, rest) = data[3..].split_at(n.min(data.len() - 3));
        data = rest;
        let mut p = packet.to_vec();
        if p.len() >= HEADER_LEN {
            if edits & 1 != 0 {
                let n = (p.len() - HEADER_LEN) as u32;
                p[12..16].copy_from_slice(&n.to_le_bytes());
            }
            if let (true, Some((_, stream, seq, sum))) = (edits & 2 != 0, held) {
                for (at, v) in [(16, stream), (24, seq.wrapping_add(1)), (32, seq), (40, sum)] {
                    p[at..at + 8].copy_from_slice(&v.to_le_bytes());
                }
            }
            if edits & 4 != 0 {
                let sum = xxh64(&p[HEADER_LEN..], xxh64(&p[..56], 0)) as u32;
                p[56..60].copy_from_slice(&sum.to_le_bytes());
            }
        }
        if edits & 8 != 0 {
            dec.reset();
            assert!(dec.needs_keyframe());
        }
        let waiting = dec.needs_keyframe();
        let status = dec.push(&p);
        match parse(&p) {
            Err(s) => assert!(status == s && dec.needs_keyframe() == waiting, "a refused packet changed the receiver"),
            Ok((h, _)) if status == Status::Ok => {
                assert!(h.width * h.height <= MAX_PIXELS && !dec.needs_keyframe());
                assert!(options & 1 == 0 || h.stream_id == PINNED);
                let dims = (h.width, h.height, h.channels);
                assert!(h.key || (!waiting && held == Some((dims, h.stream_id, h.ref_seq, h.ref_sum))), "a delta on another frame");
                held = Some((dims, h.stream_id, h.seq, h.px_sum));
            }
            Ok(_) => {}
        }
        // whatever came: the last good frame, whole
        let now = dec.frame().map(|f| {
            assert_eq!(f.pixels.len(), f.width * f.height * f.channels);
            ((f.width, f.height, f.channels), f.stream_id, f.seq, xxh64(f.pixels, 0))
        });
        assert_eq!(now, held);
    }
});
