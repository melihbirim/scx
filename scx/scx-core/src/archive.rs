//! Recoverable archives (format SCXA): a grouped sequence whose groups can be found, numbered and checked
//! without the rest of the file. The blocks are the same as in SCXG.
//!
//! A file is groups and then an index, each a 48-byte header and its payload:
//!
//! "SCXA" | u8 version 1 | u8 kind: 0 group, 1 index | u8 channels | u8 0 | u32 archive id | u32 group number |
//! u32 first frame | u32 frames | u32 frames of the archive | u32 width | u32 frame height |
//! u32 payload length | u32 hash32 of the payload | u32 hash32 of the 44 bytes before
//!
//! The payload of a group is its block (SCX7 without reference, or SCH1). The archive id is the payload hash
//! of group 0. The payload of the index: for each group, u64 offset and bytes 4 to 43 of its header (without the
//! magic, so that a search for headers does not find them here); then u32 length of the index with its header,
//! which is where a reader starts. The index's own group number is the number of groups, its first frame
//! and frames are 0.
//!
//! An archive can lack groups (`recover` could not save them). The numbers of the others do not change.

use crate::bits::hash32;
use crate::{decode_frame_ctx, info, needs_reference, seq::MAX_BLOCK_PIXELS};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

pub(crate) const MAGIC: &[u8; 4] = b"SCXA";
const VERSION: u8 = 1;
const HEADER: usize = 48;
/// An index entry: offset, and the header without magic and hash.
const ENTRY: usize = 8 + HEADER - 8;

/// The header of a group (or of the index).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Header {
    index: bool,
    pub channels: u32,
    /// Same in all groups of an archive.
    pub archive: u32,
    pub number: u32,
    pub first_frame: u32,
    pub frames: u32,
    /// Frames of the whole archive, missing ones included.
    pub total_frames: u32,
    pub width: u32,
    /// Of one frame.
    pub height: u32,
    len: u32,
    sum: u32,
}

impl Header {
    fn write(&self) -> [u8; HEADER] {
        let mut b = [0; HEADER];
        b[..4].copy_from_slice(MAGIC);
        (b[4], b[5], b[6]) = (VERSION, self.index as u8, self.channels as u8);
        let v = [self.archive, self.number, self.first_frame, self.frames, self.total_frames, self.width, self.height, self.len, self.sum];
        for (o, v) in b[8..44].chunks_exact_mut(4).zip(v) {
            o.copy_from_slice(&v.to_le_bytes());
        }
        let sum = hash32(&b[..44]);
        b[44..].copy_from_slice(&sum.to_le_bytes());
        b
    }

    /// The header at the start of `b`, if there is one, its hash is right and its numbers are possible.
    fn read(b: &[u8]) -> Option<Header> {
        let b = b.get(..HEADER).filter(|b| b.starts_with(MAGIC) && b[4] == VERSION && b[5] <= 1 && b[7] == 0)?;
        let u = |k: usize| u32::from_le_bytes(b[8 + 4 * k..12 + 4 * k].try_into().unwrap());
        if hash32(&b[..44]) != u(9) {
            return None;
        }
        let h = Header {
            index: b[5] == 1,
            channels: b[6] as u32,
            archive: u(0),
            number: u(1),
            first_frame: u(2),
            frames: u(3),
            total_frames: u(4),
            width: u(5),
            height: u(6),
            len: u(7),
            sum: u(8),
        };
        let size = 1..=65535;
        let ok = (1..=4).contains(&h.channels) && size.contains(&h.width) && size.contains(&h.height)
            && if h.index {
                h.first_frame == 0 && h.frames == 0 && h.number <= h.total_frames && h.len as u64 == h.number as u64 * ENTRY as u64 + 4
            } else {
                h.frames > 0
                    && h.first_frame as u64 + h.frames as u64 <= h.total_frames as u64
                    // every group before this one has at least one frame
                    && h.number <= h.first_frame && (h.number > 0 || h.first_frame == 0 && h.archive == h.sum)
                    && h.height as u64 * h.frames as u64 <= 65535
                    && (h.frames == 1 || h.pixels() <= MAX_BLOCK_PIXELS as u64)
            };
        ok.then_some(h)
    }

    /// The header in an index entry.
    fn of_entry(e: &[u8]) -> Option<Header> {
        let mut b = [0; HEADER];
        b[..4].copy_from_slice(MAGIC);
        b[4..44].copy_from_slice(&e[8..]);
        let sum = hash32(&b[..44]);
        b[44..].copy_from_slice(&sum.to_le_bytes());
        Header::read(&b)
    }

    /// Pixels of the group. At most 65535 x 65535: `read` checks the rows.
    fn pixels(&self) -> u64 {
        self.width as u64 * self.height as u64 * self.frames as u64
    }

    fn end_frame(&self) -> u32 {
        self.first_frame + self.frames
    }

    /// What all headers of one archive share.
    fn same(&self) -> [u32; 5] {
        [self.archive, self.total_frames, self.width, self.height, self.channels]
    }

    /// Where the payload ends when the header is at `at`; None if that is past `len`.
    fn end(&self, at: usize, len: usize) -> Option<usize> {
        at.checked_add(HEADER)?.checked_add(self.len as usize).filter(|&e| e <= len)
    }
}

/// Groups with their headers, and an index. `like` has what the headers share. A payload can be empty when the
/// caller puts it in later: the headers and the index say where it belongs.
fn assemble<'a>(like: Header, groups: impl Iterator<Item = (Header, &'a [u8])> + Clone) -> Result<Vec<u8>, String> {
    let bytes: usize = groups.clone().map(|(_, p)| HEADER + ENTRY + p.len()).sum();
    let mut out = Vec::with_capacity(bytes + HEADER + 4);
    let mut index = Vec::new();
    let mut at = 0u64;
    for (h, payload) in groups {
        index.extend_from_slice(&at.to_le_bytes());
        at += HEADER as u64 + h.len as u64;
        let h = h.write();
        index.extend_from_slice(&h[4..44]);
        out.extend_from_slice(&h);
        out.extend_from_slice(payload);
    }
    let number = (index.len() / ENTRY) as u32;
    let len = u32::try_from(HEADER + index.len() + 4).map_err(|_| "too many groups for one archive")?;
    index.extend_from_slice(&len.to_le_bytes());
    let h = Header { index: true, number, first_frame: 0, frames: 0, len: index.len() as u32, sum: hash32(&index), ..like };
    out.extend_from_slice(&h.write());
    out.extend_from_slice(&index);
    Ok(out)
}

/// An archive of the blocks `taken` (length and hash; their bytes are left out) and then `blocks`, each with `group`
/// frames of the `total`, the last one with what is left.
pub(crate) fn write(taken: &[(usize, u32)], blocks: &[Vec<u8>], total: usize, group: usize, (w, h, ch): (usize, usize, usize)) -> Result<Vec<u8>, String> {
    let all: Vec<(usize, u32, &[u8])> = taken.iter().map(|&(n, sum)| (n, sum, &[][..])).chain(blocks.iter().map(|b| (b.len(), hash32(b), &b[..]))).collect();
    let archive = all.first().map_or(hash32(&[]), |b| b.1);
    let like = Header { index: false, channels: ch as u32, archive, number: 0, first_frame: 0, frames: 0, total_frames: total as u32, width: w as u32, height: h as u32, len: 0, sum: 0 };
    let mut groups = Vec::with_capacity(all.len());
    for (k, (len, sum, bytes)) in all.into_iter().enumerate() {
        let len = u32::try_from(len).map_err(|_| "a group is over 4 GB")?;
        let h = Header { number: k as u32, first_frame: (k * group) as u32, frames: group.min(total - k * group) as u32, len, sum, ..like };
        groups.push((h, bytes));
    }
    assemble(like, groups.into_iter())
}

/// The groups in an index: offset and header of each. They must follow each other from offset 0, in order.
fn entries(index: &Header, payload: &[u8]) -> Option<Vec<(usize, Header)>> {
    let list = &payload[..payload.len().checked_sub(4)?];
    let (mut at, mut frame) = (0usize, 0);
    let mut v: Vec<(usize, Header)> = Vec::with_capacity(list.len() / ENTRY);
    for e in list.chunks_exact(ENTRY) {
        let h = Header::of_entry(e).filter(|h| !h.index && h.same() == index.same() && h.first_frame >= frame)?;
        if u64::from_le_bytes(e[..8].try_into().unwrap()) != at as u64 || v.last().is_some_and(|l| l.1.number >= h.number) {
            return None;
        }
        v.push((at, h));
        at = h.end(at, usize::MAX)?;
        frame = h.end_frame();
    }
    Some(v)
}

/// What an intact archive holds: its size, and offset, length, first frame and frames of each block.
pub(crate) struct Contents {
    pub dims: (usize, usize, usize),
    pub total: usize,
    pub blocks: Vec<((usize, usize), (usize, usize))>,
}

/// Read the index of an archive. Everything in the file must be where the index says.
pub(crate) fn open(data: &[u8]) -> Result<Contents, String> {
    if data.get(4).is_some_and(|&v| v > VERSION) {
        return Err("this archive needs a newer version of SCX".into());
    }
    let read = || {
        let len = u32::from_le_bytes(data[data.len().checked_sub(4)?..].try_into().unwrap());
        let start = data.len().checked_sub(len as usize)?;
        let h = Header::read(&data[start..]).filter(|h| h.index && h.end(start, data.len()) == Some(data.len()))?;
        let payload = &data[start + HEADER..];
        let list = if hash32(payload) == h.sum { entries(&h, payload)? } else { return None };
        let end = list.last().map_or(Some(0), |(at, h)| h.end(*at, start))?;
        (end == start && list.iter().all(|(at, h)| data[*at..*at + HEADER] == h.write())).then_some((h, list))
    };
    let (h, list) = read().ok_or("the archive is damaged or cut short; scx recover saves the groups that are intact")?;
    let blocks = list.iter().map(|(at, h)| ((at + HEADER, at + HEADER + h.len as usize), (h.first_frame as usize, h.frames as usize))).collect();
    Ok(Contents { dims: (h.width as usize, h.height as usize, h.channels as usize), total: h.total_frames as usize, blocks })
}

/// A group that `recover` saved.
#[derive(Clone, Copy, Debug)]
pub struct Group {
    pub header: Header,
    /// Of its header in the damaged file.
    pub offset: usize,
    /// The header in the file is damaged; the index had a copy.
    pub header_from_index: bool,
}

impl Group {
    /// Size in the file, header included.
    pub fn bytes(&self) -> usize {
        HEADER + self.header.len as usize
    }

    fn end(&self) -> usize {
        self.offset + self.bytes()
    }
}

/// A part of the file that is not in the recovered archive.
#[derive(Clone, Debug)]
pub struct Damage {
    pub offset: usize,
    pub bytes: usize,
    /// The group of this archive that was there, if that is known.
    pub group: Option<u32>,
    pub reason: String,
}

/// What `recover` found.
#[derive(Clone, Debug)]
pub struct Recovery {
    pub source_bytes: usize,
    /// "intact", "damaged" or "missing"
    pub index: &'static str,
    /// A header with what is known of the archive: size, frames. None: no header was found.
    pub archive: Option<Header>,
    /// In order. Each passed the hashes of header and payload and was decoded.
    pub groups: Vec<Group>,
    /// First frame and number of frames of each gap.
    pub missing: Vec<(u32, u32)>,
    pub damage: Vec<Damage>,
}

/// Every place with a valid header.
fn headers(data: &[u8]) -> Vec<(usize, Header)> {
    let (mut v, mut at) = (Vec::new(), 0);
    while let Some(k) = data[at..].iter().position(|&b| b == MAGIC[0]) {
        at += k;
        v.extend(Header::read(&data[at..]).map(|h| (at, h)));
        at += 1;
    }
    v
}

/// Decode the block and compare its size with the header.
fn check(h: &Header, block: &[u8], max_pixels: usize, threads: usize) -> Result<(), String> {
    if h.pixels() > max_pixels as u64 {
        return Err(format!("not tried: {} pixels at once are over the limit", h.pixels()));
    }
    let dims = (h.width as usize, h.height as usize * h.frames as usize, h.channels as usize);
    if info(block)? != dims || needs_reference(block) {
        return Err("block does not match its header".into());
    }
    let (img, _) = decode_frame_ctx(block, None, None, threads.max(1))?;
    if (img.width, img.height, img.channels) != dims {
        return Err("block does not match its header".into());
    }
    Ok(())
}

/// Find the intact groups of a damaged archive. Reads `data` only. Groups of more than `max_pixels` pixels are
/// not decoded and count as missing.
///
/// A group is taken when the hashes of its header and payload are right, it belongs to this archive, and it
/// decodes to the size in its header. If two groups claim the same frames and no index says which is right, none
/// of them is taken.
pub fn recover(data: &[u8], max_pixels: usize, threads: usize) -> Recovery {
    let heads = headers(data);
    let mut damage: Vec<(usize, usize, Option<Header>, String)> = Vec::new(); // from, to, header, reason
    let mut found: Vec<Group> = Vec::new();
    let mut indexes: Vec<(usize, usize, Header, Option<Vec<(usize, Header)>>)> = Vec::new(); // from, to, header, groups if intact
    let mut used: Vec<(usize, usize)> = Vec::new(); // ranges with a right payload hash, in order
    let mut votes: HashMap<[u32; 5], (usize, bool, Reverse<usize>, Header)> = HashMap::new();
    let mut hashed = 0;
    for (k, &(at, h)) in heads.iter().enumerate() {
        if used.last().is_some_and(|u| at < u.1) {
            continue; // these bytes are part of an intact payload
        }
        let next = heads.get(k + 1).map_or(data.len(), |n| n.0);
        let end = h.end(at, data.len());
        // An intact payload has no other header in it. Without this limit, a file full of headers that each
        // claim the rest of the file would take (headers x size) steps.
        let right = end.is_some_and(|end| {
            let try_it = end <= next || hashed <= 4 * data.len();
            hashed += if try_it { end - at } else { 0 };
            try_it && hash32(&data[at + HEADER..end]) == h.sum
        });
        let list = if right && h.index { entries(&h, &data[at + HEADER..end.unwrap()]) } else { None };
        let vote = votes.entry(h.same()).or_insert((0, false, Reverse(at), h));
        (vote.0, vote.1) = (vote.0 + 1, vote.1 || list.is_some());
        let to = end.unwrap_or(data.len());
        if right {
            used.push((at, to));
        }
        if h.index {
            indexes.push((at, if right { to } else { to.min(next) }, h, list));
        } else if right {
            found.push(Group { header: h, offset: at, header_from_index: false });
        } else {
            damage.push((at, to.min(next), Some(h), if end.is_none() { "cut short" } else { "payload is damaged" }.into()));
        }
    }

    // Which archive is this? The one that most headers belong to; then one with an index; then the first.
    let archive = votes.into_values().max_by_key(|v| (v.0, v.1, v.2)).map(|v| v.3);
    let like = archive.map(|h| h.same());
    let (mut index, mut index_state) = (None, "missing");
    for (from, to, h, list) in indexes {
        let ours = Some(h.same()) == like;
        if ours && index_state != "intact" {
            index_state = if list.is_some() { "intact" } else { "damaged" };
        }
        if ours && list.is_some() && index.is_none() {
            index = list;
        } else {
            damage.push((from, to, None, if !ours { "index of another archive" } else if list.is_some() { "a second index" } else { "index is damaged" }.into()));
        }
    }
    if let Some(list) = &index {
        // groups whose header is damaged: the index has a copy
        for &(at, h) in list {
            let free = |end| used.get(used.partition_point(|u| u.1 <= at)).is_none_or(|u| end <= u.0);
            if let Some(end) = h.end(at, data.len()).filter(|&end| Header::read(&data[at..]).is_none() && free(end)) {
                if hash32(&data[at + HEADER..end]) == h.sum {
                    found.push(Group { header: h, offset: at, header_from_index: true });
                }
            }
        }
    }

    let mut groups: Vec<Group> = Vec::new();
    let mut seen = HashMap::new();
    for g in found {
        let h = &g.header;
        let end = g.end();
        let listed = |l: &Vec<(usize, Header)>| l.binary_search_by_key(&h.number, |e| e.1.number).is_ok_and(|k| l[k].1 == *h);
        let refused = if Some(h.same()) != like {
            Err("belongs to another archive".into())
        } else if index.as_ref().is_some_and(|l| !listed(l)) {
            Err("is not the group that the index lists".into())
        } else if seen.insert(*h, ()).is_some() {
            Err("a second copy of this group".into())
        } else {
            check(h, &data[g.offset + HEADER..end], max_pixels, threads)
        };
        match refused {
            Ok(()) => groups.push(g),
            Err(e) => damage.push((g.offset, end, Some(*h), e)),
        }
    }

    // two groups with the same number or the same frames, or in another order than their numbers
    groups.sort_by_key(|g| (g.header.first_frame, g.header.number));
    let mut clash = vec![false; groups.len()];
    let mut top = 0; // the group that reaches furthest so far
    for k in 1..groups.len() {
        let (a, b) = (&groups[top].header, &groups[k].header);
        if b.first_frame < a.end_frame() || b.number <= a.number {
            (clash[top], clash[k]) = (true, true);
        }
        if b.end_frame() > a.end_frame() {
            top = k;
        }
    }
    let mut k = 0;
    groups.retain(|g| {
        k += 1;
        if clash[k - 1] {
            damage.push((g.offset, g.end(), Some(g.header), "another group claims the same frames".into()));
        }
        !clash[k - 1]
    });

    let mut missing = Vec::new();
    let mut frame = 0;
    for (first, end) in groups.iter().map(|g| (g.header.first_frame, g.header.end_frame())).chain(archive.map(|h| (h.total_frames, 0))) {
        if first > frame {
            missing.push((frame, first - frame));
        }
        frame = end;
    }

    // groups that the index lists and nothing above explains, then bytes that nothing explains
    used.extend(groups.iter().map(|g| (g.offset, g.end())).chain(damage.iter().map(|d| (d.0, d.1))));
    used.sort_unstable();
    if let Some(list) = &index {
        let known: HashSet<u32> = groups.iter().map(|g| &g.header).chain(damage.iter().filter_map(|d| d.2.as_ref()).filter(|h| Some(h.same()) == like)).map(|h| h.number).collect();
        let lost: Vec<_> = list.iter().filter(|e| !known.contains(&e.1.number)).map(|&(at, h)| {
            // its bytes, unless other bytes are there now
            let (at, to) = (at.min(data.len()), h.end(at, data.len()).unwrap_or(data.len()));
            let taken = used.get(used.partition_point(|u| u.1 <= at)).is_some_and(|u| u.0 < to);
            (at, if taken { at } else { to }, Some(h), String::from("not found where the index has it"))
        }).collect();
        used.extend(lost.iter().map(|d| (d.0, d.1)));
        damage.extend(lost);
    }
    used.push((data.len(), data.len()));
    used.sort_unstable();
    let mut at = 0;
    for (from, to) in used {
        if from > at {
            damage.push((at, from, None, "bytes that belong to no group".into()));
        }
        at = at.max(to);
    }
    damage.sort_by_key(|d| (d.0, d.1));
    let damage = damage.into_iter().map(|(from, to, h, reason)| Damage { offset: from, bytes: to - from, group: h.filter(|h| Some(h.same()) == like).map(|h| h.number), reason }).collect();
    Recovery { source_bytes: data.len(), index: index_state, archive, groups, missing, damage }
}

impl Recovery {
    /// Recovered frames.
    pub fn frames(&self) -> usize {
        self.groups.iter().map(|g| g.header.frames as usize).sum()
    }

    /// Recovered frames of all frames, in percent, rounded down to 0.01: 100 only when nothing is missing.
    /// None: it is not known how many there were.
    pub fn percent(&self) -> Option<f64> {
        let total = self.archive?.total_frames as u64;
        Some(if total == 0 { 100.0 } else { (self.frames() as u64 * 10000 / total) as f64 / 100.0 })
    }

    /// A new archive of the recovered groups, with their numbers and a new index. `data` is what `recover` read.
    pub fn rebuild(&self, data: &[u8]) -> Result<Vec<u8>, String> {
        let like = self.archive.filter(|a| !self.groups.is_empty() || a.total_frames == 0).ok_or("no group could be recovered")?;
        assemble(like, self.groups.iter().map(|g| (g.header, &data[g.offset + HEADER..g.end()])))
    }

    /// The report as JSON.
    pub fn to_json(&self) -> String {
        let list = |v: Vec<String>| if v.is_empty() { "[]".into() } else { format!("[\n    {}\n  ]", v.join(",\n    ")) };
        let or_null = |v: Option<String>| v.unwrap_or("null".into());
        let mut s = String::from("{\n  \"report\": \"scx recovery\",\n  \"report_version\": 1,\n");
        let _ = writeln!(s, "  \"source_bytes\": {},\n  \"index\": \"{}\",", self.source_bytes, self.index);
        let _ = writeln!(s, "  \"archive\": {},", or_null(self.archive.map(|a| format!("{{\"width\": {}, \"height\": {}, \"channels\": {}, \"frames\": {}}}", a.width, a.height, a.channels, a.total_frames))));
        let _ = writeln!(s, "  \"recovered_frames\": {},\n  \"recovery_percent\": {},", self.frames(), or_null(self.percent().map(|p| p.to_string())));
        let _ = writeln!(s, "  \"recovered_groups\": {},", list(self.groups.iter().map(|g| {
            let h = &g.header;
            format!("{{\"group\": {}, \"first_frame\": {}, \"last_frame\": {}, \"frames\": {}, \"offset\": {}, \"bytes\": {}, \"header_from_index\": {}}}",
                h.number, h.first_frame, h.end_frame() - 1, h.frames, g.offset, g.bytes(), g.header_from_index)
        }).collect()));
        let _ = writeln!(s, "  \"missing_frames\": {},", list(self.missing.iter().map(|&(a, n)| format!("{{\"first_frame\": {a}, \"last_frame\": {}, \"frames\": {n}}}", a + n - 1)).collect()));
        let _ = writeln!(s, "  \"damage\": {},", list(self.damage.iter().map(|d| {
            let reason: String = d.reason.chars().map(|c| if c == '"' || c == '\\' || c.is_control() { ' ' } else { c }).collect();
            format!("{{\"offset\": {}, \"bytes\": {}, \"group\": {}, \"reason\": \"{reason}\"}}", d.offset, d.bytes, or_null(d.group.map(|g| g.to_string())))
        }).collect()));
        let (n, copies) = (self.groups.len(), self.groups.iter().filter(|g| g.header_from_index).count());
        let _ = write!(s, "  \"verification\": {{\"header_hashes_right\": {}, \"headers_from_index\": {copies}, \"payload_hashes_right\": {n}, \"groups_decoded\": {n}, \"frames_decoded\": {}, \"parts_refused\": {}}}\n}}\n", n - copies, self.frames(), self.damage.len());
        s
    }
}
