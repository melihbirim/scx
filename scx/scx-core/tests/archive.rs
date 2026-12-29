//! Damaged archives (SCXA): every group that is intact comes back, with its own frame numbers and exact pixels.
//! Everything else is reported, never guessed.

use scx_core::archive::{recover, Recovery};
use scx_core::bits::hash32;
use scx_core::seq::{SeqDecoder, SeqEncoder};
use scx_core::Options;

const HEADER: usize = 48;
const ALL: usize = 1 << 28;

fn noise(seed: &mut u32) -> u32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 17;
    *seed ^= *seed << 5;
    *seed
}

/// Small desktops: a moving box on a pattern, a different one for every frame and `seed`.
fn frames(n: usize, (w, h, ch): (usize, usize, usize), seed: usize) -> Vec<Vec<u8>> {
    let px = |t: usize, x: usize, y: usize, c: usize| {
        if (t * 3..t * 3 + 9).contains(&x) && (5..20).contains(&y) { (t * 23 + c * 50 + seed) as u8 }
        else if y > 24 && seed == 0 { (x * 7 + y * (c + 2) * 5 + t) as u8 } // many colours
        else if (x / 6 + y / 9) % 5 == 0 { 30 } else { 230 }
    };
    (0..n).map(|t| (0..w * h * ch).map(|i| px(t, i / ch % w, i / ch / w, i % ch)).collect()).collect()
}

fn encoder(frames: &[Vec<u8>], (w, h, ch): (usize, usize, usize), group: usize) -> SeqEncoder {
    let mut e = SeqEncoder::grouped(w, h, ch, group, &Options::level(5)).unwrap();
    for f in frames {
        e.add(f).unwrap();
    }
    e
}

const DIMS: (usize, usize, usize) = (40, 33, 3);

/// 11 frames in groups of 3, 3, 3 and 2: the archive, its frames, and where each group and the index start.
fn small() -> (Vec<u8>, Vec<Vec<u8>>, Vec<usize>) {
    let f = frames(11, DIMS, 0);
    let data = encoder(&f, DIMS, 3).finish_archive().unwrap();
    let mut at = vec![0];
    for _ in 0..4 {
        let p = *at.last().unwrap();
        at.push(p + HEADER + u32::from_le_bytes(data[p + 36..p + 40].try_into().unwrap()) as usize);
    }
    assert!(data[at[4]..].starts_with(b"SCXA\x01\x01") && data[HEADER..].starts_with(b"SCH1"));
    (data, f, at)
}

/// Recover, and check all that must hold whatever the damage was. Returns the numbers of the groups.
fn checked(data: &[u8], want: &[Vec<u8>]) -> (Vec<u32>, Recovery) {
    let before = hash32(data);
    let r = recover(data, ALL, 1);
    assert_eq!(hash32(data), before);
    let mut have = vec![false; want.len()];
    for g in &r.groups {
        for k in g.header.first_frame..g.header.first_frame + g.header.frames {
            assert!(!std::mem::replace(&mut have[k as usize], true), "frame {k} twice");
        }
    }
    let mut gaps = vec![true; want.len()];
    for &(first, n) in &r.missing {
        assert!(n > 0);
        gaps[first as usize..(first + n) as usize].fill(false);
    }
    if r.archive.is_some() {
        assert_eq!(have, gaps, "every frame is recovered or missing");
        assert_eq!(r.archive.unwrap().total_frames as usize, want.len());
        assert_eq!(r.percent() == Some(100.0), r.missing.is_empty());
    } else {
        assert!(r.groups.is_empty() && r.percent().is_none());
    }
    // every byte is in a recovered group, in the index or in the report
    let mut told = vec![false; data.len()];
    for (at, n) in r.damage.iter().map(|d| (d.offset, d.bytes)).chain(r.groups.iter().map(|g| (g.offset, g.bytes()))) {
        told[at..at + n].fill(true);
    }
    let rest: Vec<usize> = (0..data.len()).filter(|&k| !told[k]).collect();
    match rest[..] {
        [] => assert_ne!(r.index, "intact"),
        [a, .., b] => assert!(r.index == "intact" && b - a + 1 == rest.len() && data[a..].starts_with(b"SCXA\x01\x01"), "{} bytes from {a} are not in the report", rest.len()),
        _ => panic!("a byte is not in the report"),
    }
    if r.groups.is_empty() {
        assert!(r.rebuild(data).is_err());
        return (vec![], r);
    }
    let fixed = r.rebuild(data).unwrap();
    let mut d = SeqDecoder::new(&fixed, 1).unwrap();
    assert_eq!((d.len(), d.dims), (want.len(), DIMS));
    for (k, f) in want.iter().enumerate() {
        match d.frame(k) {
            Ok(img) => assert!(have[k] && img.data == *f, "frame {k}: other pixels"),
            Err(e) => assert!(!have[k] && e.contains("missing"), "frame {k}: {e}"),
        }
    }
    let again = recover(&fixed, ALL, 1);
    assert!(again.damage.is_empty() && again.index == "intact" && again.missing == r.missing);
    (r.groups.iter().map(|g| g.header.number).collect(), r)
}

/// Groups stored by the caller as they are coded give the same files.
#[test]
fn groups_can_be_taken_as_they_are_coded() {
    for (n, group) in [(1, 3), (3, 3), (7, 3), (9, 3), (5, 1)] {
        let f = frames(n, DIMS, 0);
        for archive in [false, true] {
            let mut e = SeqEncoder::grouped(DIMS.0, DIMS.1, DIMS.2, group, &Options::level(5)).unwrap();
            let mut taken = Vec::new();
            for f in &f {
                e.add(f).unwrap();
                taken.extend(e.take_group());
                assert!(e.take_group().is_none());
            }
            assert_eq!(taken.len(), n / group);
            let whole = encoder(&f, DIMS, group);
            let (rest, want) = if archive { (e.finish_archive().unwrap(), whole.finish_archive().unwrap()) } else { (e.finish(), whole.finish()) };
            let (mut at, step) = if archive { (0, HEADER) } else { (16 + 4 * n.div_ceil(group), 0) };
            let mut file = rest[..at].to_vec();
            for block in &taken {
                file.extend_from_slice(&rest[at..at + step]);
                file.extend_from_slice(block);
                at += step;
            }
            file.extend_from_slice(&rest[at..]);
            assert!(file == want, "{n} frames in groups of {group}, archive {archive}");
        }
    }
    let mut e = SeqEncoder::new(DIMS.0, DIMS.1, DIMS.2, 60, &Options::level(5)).unwrap();
    e.add(&frames(1, DIMS, 0)[0]).unwrap();
    assert!(e.take_group().is_none());
}

fn refused(data: &[u8]) -> bool {
    SeqDecoder::new(data, 1).is_err()
}

#[test]
fn an_intact_archive_reads_like_any_sequence() {
    for dims in [(40, 33, 1), (40, 33, 2), DIMS, (40, 33, 4), (1, 1, 3), (300, 7, 3)] {
        for (n, group) in [(0, 3), (1, 1), (1, 60), (6, 3), (7, 3), (7, 60)] {
            let f = frames(n, dims, 0);
            let (plain, data) = (encoder(&f, dims, group).finish(), encoder(&f, dims, group).finish_archive().unwrap());
            let mut d = SeqDecoder::new(&data, 1).unwrap();
            assert_eq!((d.len(), d.dims), (n, dims));
            for f in &f {
                assert_eq!(d.frame_bytes(None).unwrap().unwrap(), &f[..]);
            }
            assert!(d.next().unwrap().is_none());
            let mut k = 0;
            while let Some((first, frames, present)) = d.span(k) {
                assert!(first == k && present);
                assert_eq!(d.take_group(k).unwrap(), f[k..k + frames].concat());
                k += frames;
            }
            let r = recover(&data, ALL, 1);
            assert!(k == n && r.damage.is_empty() && r.missing.is_empty() && r.percent() == Some(100.0));
            assert_eq!(r.rebuild(&data).unwrap(), data);
            // the same blocks as in SCXG, and what the container costs
            let blocks = n.div_ceil(group);
            assert_eq!(data.len() + 16 + 4 * blocks, plain.len() + 52 + 96 * blocks);
        }
    }
    assert!(SeqEncoder::new(8, 8, 3, 60, &Options::level(5)).unwrap().finish_archive().is_err());
}

#[test]
fn cut_at_every_byte() {
    let (data, f, at) = small();
    for cut in 0..data.len() {
        let (got, r) = checked(&data[..cut], &f);
        let whole = at[1..].iter().filter(|&&end| end <= cut).count() as u32;
        assert_eq!(got, (0..whole).collect::<Vec<_>>(), "cut at {cut}");
        assert!(refused(&data[..cut]) && r.index != "intact");
        assert_eq!(r.archive.is_some(), cut >= HEADER); // from the first header on, all that is missing is known
    }
    // and from the front
    for cut in 1..at[4] {
        let whole = at[..4].iter().filter(|&&start| start >= cut).count() as u32;
        assert_eq!(checked(&data[cut..], &f).0, (4 - whole..4).collect::<Vec<_>>(), "without the first {cut}");
    }
}

#[test]
fn one_wrong_byte_anywhere() {
    let (data, f, at) = small();
    for p in 0..data.len() {
        let mut bad = data.clone();
        bad[p] ^= 1 << (p % 8);
        assert!(refused(&bad) || p < at[4] && SeqDecoder::new(&bad, 1).unwrap().frame(at.iter().rposition(|&a| a <= p).unwrap() * 3).is_err(), "byte {p}");
        let (got, r) = checked(&bad, &f);
        let g = at.iter().rposition(|&a| a <= p).unwrap();
        // a header has a copy in the index, and the index can be made again: only a damaged payload loses its group
        let lost = g < 4 && p >= at[g] + HEADER;
        assert_eq!(got, (0..4).filter(|&k| !lost || k != g as u32).collect::<Vec<_>>(), "byte {p}");
        assert_eq!(r.index, match (g, p - at[g] < HEADER) { (4, true) => "missing", (4, _) => "damaged", _ => "intact" });
        assert_eq!(r.groups.iter().filter(|g| g.header_from_index).count(), (g < 4 && !lost) as usize);
        assert_eq!(r.damage.iter().filter(|d| d.group.is_some()).map(|d| (d.group.unwrap(), d.offset)).collect::<Vec<_>>(), if lost { vec![(g as u32, at[g])] } else { vec![] });
        // the same without the index: a damaged header loses its group too
        let (got, _) = checked(&bad[..at[4]], &f);
        assert_eq!(got, (0..4).filter(|&k| k != g as u32).collect::<Vec<_>>(), "byte {p}, no index");
    }
}

#[test]
fn groups_cut_out_garbage_put_in_and_groups_moved() {
    let (data, f, at) = small();
    let part = |g: usize| &data[at[g]..at[g + 1]];
    let index = &data[at[4]..];
    let mut seed = 7;
    let mut garbage = |n: usize| (0..n).map(|_| noise(&mut seed) as u8).collect::<Vec<u8>>();
    for keep in 0..16u32 {
        let groups: Vec<u32> = (0..4).filter(|g| keep >> g & 1 == 1).collect();
        let cut: Vec<u8> = groups.iter().flat_map(|&g| part(g as usize)).copied().collect();
        // no index: the frames after the last group are missing too, since every header has the total
        assert_eq!(checked(&cut, &f).0, groups);
        let (got, r) = checked(&[&cut, index].concat(), &f);
        assert_eq!((got, r.index), (groups.clone(), "intact"));
        assert_eq!(r.damage.iter().filter_map(|d| d.group).collect::<Vec<_>>(), (0..4).filter(|g| keep >> g & 1 == 0).collect::<Vec<_>>());
        // bytes between groups, before the first and after the last
        for n in [1, 47, 48, 5000] {
            let mut noisy = garbage(n);
            for &g in &groups {
                noisy.extend_from_slice(part(g as usize));
                noisy.extend(garbage(n));
            }
            assert_eq!(checked(&noisy, &f).0, groups);
            noisy.extend_from_slice(index);
            noisy.extend(garbage(n));
            let (got, r) = checked(&noisy, &f);
            assert_eq!((got, r.index), (groups.clone(), "intact"));
        }
    }
    // another order, and copies: each group once, under its own number
    let moved = [part(2), part(0), part(2), part(3), part(1), part(0)].concat();
    let (got, r) = checked(&moved, &f);
    assert_eq!(got, [0, 1, 2, 3]);
    assert_eq!(r.damage.iter().map(|d| (d.group, &d.reason[..])).collect::<Vec<_>>(), [(Some(2), "a second copy of this group"), (Some(0), "a second copy of this group")]);
}

#[test]
fn groups_of_another_archive_are_not_mixed_in() {
    let (data, f, at) = small();
    let other = encoder(&frames(11, DIMS, 9), DIMS, 3).finish_archive().unwrap(); // same sizes and numbers, other pixels
    let second = HEADER + u32::from_le_bytes(other[36..40].try_into().unwrap()) as usize;
    // written over the end of ours: its groups 1 to 3 would fit
    let (got, r) = checked(&[&data[..at[2]], &other[second..second + (other.len() - second) / 3]].concat(), &f);
    assert_eq!(got, [0, 1]);
    assert!(r.damage.iter().any(|d| d.group.is_none() && d.reason.contains("another archive")) || r.damage.iter().any(|d| d.reason == "cut short"));
    // ours complete, then the end of the other with its index
    let (got, r) = checked(&[&data[..], &other[other.len() / 2..]].concat(), &f);
    assert_eq!((got, r.index), (vec![0, 1, 2, 3], "intact"));
    // ours with a whole other file in the middle
    let mixed = [&data[..at[2]], &other[..], &data[at[2]..]].concat();
    assert_eq!(checked(&mixed, &f).0, [0, 1, 2, 3]);
}

/// A header with these numbers and a right hash, in front of `payload`.
fn chunk(like: &[u8], number: u32, first: u32, payload: &[u8]) -> Vec<u8> {
    let mut h = like[..HEADER].to_vec();
    for (at, v) in [(12, number), (16, first), (36, payload.len() as u32), (40, hash32(payload))] {
        h[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    let sum = hash32(&h[..44]);
    h[44..].copy_from_slice(&sum.to_le_bytes());
    [&h, payload].concat()
}

#[test]
fn two_groups_for_the_same_frames() {
    let (data, f, at) = small();
    let part = |g: usize| &data[at[g]..at[g + 1]];
    let fake = |number, first| chunk(part(1), number, first, &part(2)[HEADER..]);
    // same number; same frames; frames that overlap; numbers and frames in different orders
    for (clash, left) in [(fake(1, 3), vec![0, 2, 3]), (fake(2, 4), vec![0, 3]), (fake(1, 2), vec![2, 3])] {
        let (_, r) = (0, recover(&[&data[..at[4]], &clash].concat(), ALL, 1));
        assert_eq!(r.groups.iter().map(|g| g.header.number).collect::<Vec<_>>(), left);
        assert!(r.damage.iter().filter(|d| d.reason == "another group claims the same frames").count() >= 2);
        // an index says which one is right
        let (got, r) = checked(&[&data[..at[4]], &clash, &data[at[4]..]].concat(), &f);
        assert_eq!(got, [0, 1, 2, 3]);
        assert_eq!(r.damage.len(), 1);
    }
}

#[test]
fn damage_in_many_places() {
    let (data, f, at) = small();
    // payloads of two groups that are not next to each other, then a header as well
    let mut bad = data.clone();
    for g in [0, 2] {
        bad[at[g] + HEADER + 100] ^= 0xFF;
    }
    assert_eq!(checked(&bad, &f).0, [1, 3]);
    bad[at[3] + 20] ^= 0xFF;
    assert_eq!(checked(&bad, &f).0, [1, 3]);
    assert_eq!(checked(&bad[..at[4]], &f).0, [1]);
    bad[at[1]..at[4]].fill(0);
    assert_eq!(checked(&bad, &f).0, []);
    // anything: `checked` compares all that comes back with the source
    let mut seed = 1;
    let mut saved = 0;
    for _ in 0..3000 {
        let mut d = data.clone();
        for _ in 0..1 + noise(&mut seed) % 4 {
            let (a, n) = (noise(&mut seed) as usize % d.len(), 1 + noise(&mut seed) as usize % 400);
            let b = (a + n).min(d.len());
            match noise(&mut seed) % 5 {
                0 => d[a] ^= 1 << (noise(&mut seed) % 8),
                1 => drop(d.drain(a..b)),
                2 => d[a..b].iter_mut().for_each(|x| *x = noise(&mut seed) as u8),
                3 => drop(d.splice(a..a, (0..n).map(|_| noise(&mut seed) as u8).collect::<Vec<_>>())),
                _ => { let c = d[a..b].to_vec(); drop(d.splice(a..a, c)) }
            }
            if d.is_empty() { break; }
        }
        saved += checked(&d, &f).0.len();
    }
    assert!(saved > 3000, "{saved} groups in 3000 files");
}

#[test]
fn limits() {
    let (data, f, at) = small();
    // memory: a group over the limit is not decoded
    let r = recover(&data, 40 * 33 * 3 - 1, 1);
    assert_eq!(r.groups.iter().map(|g| g.header.number).collect::<Vec<_>>(), [3]);
    assert!(r.damage.iter().all(|d| d.reason.contains("over the limit")) && r.missing == [(0, 9)]);
    // headers whose numbers are not possible, with right hashes
    for (p, v) in [(24, 0), (20, 0), (20, 9), (20, u32::MAX), (16, u32::MAX), (28, 0), (28, 65536), (32, 0), (32, 65535), (12, 4), (36, u32::MAX)] {
        let mut bad = data[..at[4]].to_vec();
        bad[at[1] + p..at[1] + p + 4].copy_from_slice(&(v as u32).to_le_bytes());
        let sum = hash32(&bad[at[1]..at[1] + 44]);
        bad[at[1] + 44..at[1] + 48].copy_from_slice(&sum.to_le_bytes());
        assert_eq!(checked(&bad, &f).0, [0, 2, 3], "{v} at {p}");
    }
    // time: a file full of headers that each claim the rest of it
    let mut many = Vec::new();
    let n = 40_000;
    for k in 1..n as u32 {
        let mut h = data[at[1]..at[1] + HEADER].to_vec();
        h[36..40].copy_from_slice(&((n as u32 - 1 - k) * HEADER as u32).to_le_bytes());
        let sum = hash32(&h[..44]);
        h[44..].copy_from_slice(&sum.to_le_bytes());
        many.extend(h);
    }
    // and an index of groups that are not there
    let one = [&1u8.to_le_bytes()[..], &data[at[1] + 5..at[1] + 44]].concat();
    let mut index = Vec::new();
    for k in 0..n as u32 {
        let mut e = one.clone();
        for (p, v) in [(8, k), (12, k), (16, 1), (20, n as u32), (32, 0), (36, hash32(b""))] {
            e[p..p + 4].copy_from_slice(&v.to_le_bytes());
        }
        e[4..8].copy_from_slice(&hash32(b"").to_le_bytes());
        index.extend((k as u64 * HEADER as u64).to_le_bytes());
        index.extend(e);
    }
    index.extend((48 + index.len() as u32 + 4).to_le_bytes());
    let mut h = chunk(&data[at[4]..], n as u32, 0, &index);
    h[8..12].copy_from_slice(&hash32(b"").to_le_bytes());
    h[24..28].copy_from_slice(&(n as u32).to_le_bytes());
    let sum = hash32(&h[..44]);
    h[44..48].copy_from_slice(&sum.to_le_bytes());
    let r = recover(&h, ALL, 1);
    assert_eq!((r.index, r.damage.len(), r.missing[..].to_vec()), ("intact", n, vec![(0, n as u32)]));

    let t = std::time::Instant::now();
    assert!(recover(&many, ALL, 1).groups.is_empty() && recover(&h, ALL, 1).groups.is_empty());
    assert!(t.elapsed().as_secs() < 5, "{:?}", t.elapsed());
    // not archives
    for other in [&b""[..], b"SCXA", &encoder(&f, DIMS, 3).finish(), &vec![b'S'; 1000]] {
        let r = recover(other, ALL, 1);
        assert!(r.archive.is_none() && r.groups.is_empty() && r.percent().is_none() && r.rebuild(other).is_err());
    }
    let mut newer = data.clone();
    newer[4] = 2;
    assert!(SeqDecoder::new(&newer, 1).err().unwrap().contains("newer"));
}
