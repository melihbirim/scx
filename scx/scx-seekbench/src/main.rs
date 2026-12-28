//! Measures reading single frames of grouped sequences. See ../README.md.
//!
//! seekbench prep SRC OUT [-j jobs] [--rot r] [--only a,b]   code every .scxq under SRC each way; sizes, CPU
//! seekbench seqdec DIR [--mode m] [-j jobs]                 decode every file in order; CPU
//! seekbench run OUT PLAN [-j jobs] [--self-as NAME=BIN]     run a plan of single seeks, one process each
//! seekbench seek FILE K [--mode m] [--io read|nocache|mmap] [--hash h]   one seek (what `run` starts)
//! seekbench uncached SRC DST                                copy files so that macOS holds none of DST in memory
//! seekbench warm FILE N SEED [--mode m] [--hashes FILE]     one reader, N seeks after the first
use scx_core::seq::{SeqDecoder, SeqEncoder};
use scx_core::Options;
use std::hash::Hasher;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

type R<T> = Result<T, String>;

// ---------------------------------------------------------------- the system, without a crate
#[repr(C)]
struct Timespec {
    s: i64,
    n: i64,
}
extern "C" {
    fn clock_gettime(id: i32, t: *mut Timespec) -> i32;
    fn getrusage(who: i32, r: *mut [i64; 18]) -> i32;
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
}
const MAC: bool = cfg!(target_os = "macos");
fn clock(id: i32) -> u64 {
    let mut t = Timespec { s: 0, n: 0 };
    unsafe { clock_gettime(id, &mut t) };
    t.s as u64 * 1_000_000_000 + t.n as u64
}
fn cpu_process() -> u64 {
    clock(if MAC { 12 } else { 2 })
}
fn cpu_thread() -> u64 {
    clock(if MAC { 16 } else { 3 })
}
/// Peak resident memory of this process, bytes.
fn peak_rss() -> u64 {
    let mut r = [0i64; 18];
    unsafe { getrusage(0, &mut r) };
    r[4] as u64 * if MAC { 1 } else { 1024 }
}

fn hash(px: &[u8]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    h.write(px);
    h.finish()
}
fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}
fn num(args: &[String], name: &str, d: usize) -> usize {
    arg(args, name).map_or(d, |v| v.parse().expect(name))
}
fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut e: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    e.sort();
    for p in e {
        if p.is_dir() {
            files(&p, out);
        } else if p.extension().is_some_and(|x| x == "scxq") {
            out.push(p);
        }
    }
}
/// Run `f` on every item with `jobs` threads.
fn each<T: Sync>(items: &[T], jobs: usize, f: impl Fn(usize, &T) + Sync) {
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..jobs.max(1) {
            s.spawn(|| loop {
                let k = next.fetch_add(1, Ordering::Relaxed);
                if k >= items.len() {
                    break;
                }
                f(k, &items[k]);
            });
        }
    });
}

// ---------------------------------------------------------------- a file of several sequences
// "SCXM" | u32 frames | u32 parts | parts x u32 length | frames x (u32 part, u32 frame in it) | parts
// Each part is a whole SCXG file. Only this tool reads it: it stands in for containers that do not exist.
const MULTI: &[u8; 4] = b"SCXM";
fn u32at(d: &[u8], p: usize) -> usize {
    u32::from_le_bytes(d[p..p + 4].try_into().unwrap()) as usize
}
fn multi(parts: &[Vec<u8>], map: &[(usize, usize)]) -> Vec<u8> {
    let mut out = MULTI.to_vec();
    let put = |out: &mut Vec<u8>, v: usize| out.extend_from_slice(&(v as u32).to_le_bytes());
    put(&mut out, map.len());
    put(&mut out, parts.len());
    parts.iter().for_each(|p| put(&mut out, p.len()));
    map.iter().for_each(|&(a, b)| {
        put(&mut out, a);
        put(&mut out, b);
    });
    parts.iter().for_each(|p| out.extend_from_slice(p));
    out
}
/// (frames, the byte range that holds frame k, k in that range)
fn locate(d: &[u8], k: usize) -> (usize, (usize, usize), usize) {
    if &d[..4] != MULTI {
        return (u32at(d, 4), (0, d.len()), k);
    }
    let (frames, parts) = (u32at(d, 4), u32at(d, 8));
    let (part, local) = (u32at(d, 12 + 4 * parts + 8 * k), u32at(d, 16 + 4 * parts + 8 * k));
    let start = 12 + 4 * parts + 8 * frames + (0..part).map(|i| u32at(d, 12 + 4 * i)).sum::<usize>();
    (frames, (start, start + u32at(d, 12 + 4 * part)), local)
}
/// Bytes of the file that a seek to frame k has to read: headers, index, and the block of the frame.
fn needed(d: &[u8], k: usize) -> usize {
    let (_, (a, b), local) = locate(d, k);
    let part = &d[a..b];
    let head = if &d[..4] == MULTI { 12 + 4 * u32at(d, 8) + 8 * u32at(d, 4) } else { 0 };
    if &part[..4] != b"SCXG" {
        return d.len();
    }
    let (frames, group) = (u32at(part, 4), u32at(part, 8));
    let blocks = frames.div_ceil(group);
    head + 16 + 4 * blocks + u32at(part, 16 + 4 * (local / group))
}
#[allow(unused_variables)]
fn reader(d: &[u8], mode: u8) -> R<SeqDecoder<'_>> {
    #[allow(unused_mut)]
    let mut r = SeqDecoder::new(d, 1)?;
    #[cfg(feature = "experiments")]
    r.set_seek_mode(mode);
    Ok(r)
}

// ---------------------------------------------------------------- prep
/// Share of the pixels of `b` that differ from `a`, from every 16th row.
fn changed(a: &[u8], b: &[u8], w: usize) -> f64 {
    let (mut n, mut all) = (0usize, 0usize);
    for (x, y) in a.chunks_exact(3 * w).zip(b.chunks_exact(3 * w)).step_by(16) {
        n += x.chunks_exact(3).zip(y.chunks_exact(3)).filter(|(p, q)| p != q).count();
        all += w;
    }
    n as f64 / all as f64
}
fn group(frames: &[&[u8]], w: usize, h: usize, g: usize) -> Vec<u8> {
    SeqEncoder::rgb_batch(w, h, g, &Options::level(5), frames).unwrap()
}
/// Groups cut where the screen changes: a new group starts at a frame that differs from the one before in
/// more than `cut` of its pixels, or when the group has `max` frames.
fn adaptive(frames: &[&[u8]], w: usize, h: usize, cut: f64, max: usize) -> Vec<u8> {
    let mut starts = vec![0];
    for k in 1..frames.len() {
        if k - starts.last().unwrap() >= max || changed(frames[k - 1], frames[k], w) > cut {
            starts.push(k);
        }
    }
    starts.push(frames.len());
    let (mut parts, mut map) = (Vec::new(), Vec::new());
    for s in starts.windows(2) {
        map.extend((0..s[1] - s[0]).map(|i| (parts.len(), i)));
        parts.push(group(&frames[s[0]..s[1]], w, h, 60));
    }
    multi(&parts, &map)
}
/// Every frame coded against one key frame only (the first of each `span` frames): any frame decodes from
/// two. The key frame is stored again with every frame, so the second number is the size without those
/// copies, taken from the size of the key frame coded against itself.
fn star(frames: &[&[u8]], w: usize, h: usize, span: usize) -> (Vec<u8>, usize) {
    let (mut parts, mut map, mut spare) = (Vec::new(), Vec::new(), 0);
    for (c, chunk) in frames.chunks(span).enumerate() {
        let key = chunk[0];
        if chunk.len() == 1 {
            map.push((parts.len(), 0));
            parts.push(group(chunk, w, h, 2));
            continue;
        }
        let alone = group(&[key, key], w, h, 2).len();
        map.push((parts.len(), 0));
        for f in &chunk[1..] {
            map.push((parts.len(), 1));
            parts.push(group(&[key, f], w, h, 2));
        }
        spare += (chunk.len() - 2) * alone;
        let _ = c;
    }
    let out = multi(&parts, &map);
    let ideal = out.len() - spare;
    (out, ideal)
}
const VARIANTS: &[&str] = &["g60", "g30", "g16", "g12", "g8", "g4", "w1", "a50-60", "a60-30", "a30-12", "dstar", "dstar12"];
fn encode(v: &str, frames: &[&[u8]], w: usize, h: usize) -> (Vec<u8>, usize) {
    let plain = |d: Vec<u8>| {
        let n = d.len();
        (d, n)
    };
    match v {
        "w1" => {
            #[cfg(feature = "experiments")]
            scx_core::seq::experiment_far_copies(false);
            let d = group(frames, w, h, 60);
            #[cfg(feature = "experiments")]
            scx_core::seq::experiment_far_copies(true);
            plain(d)
        }
        "a50-60" => plain(adaptive(frames, w, h, 0.5, 60)),
        "a60-30" => plain(adaptive(frames, w, h, 0.6, 30)),
        "a30-12" => plain(adaptive(frames, w, h, 0.3, 12)),
        "dstar" => star(frames, w, h, usize::MAX),
        "dstar12" => star(frames, w, h, 12),
        _ => plain(group(frames, w, h, v[1..].parse().unwrap())),
    }
}
/// Decode every frame in order, compare with `truth` if given; CPU ns.
fn decode_all(d: &[u8], mode: u8, truth: Option<&[Vec<u8>]>) -> R<u64> {
    let t = cpu_thread();
    let (n, _, _) = locate(d, 0);
    let mut k = 0;
    while k < n {
        let (_, (a, b), local) = locate(d, k);
        let mut r = reader(&d[a..b], mode)?;
        let mut j = local;
        // frames of one part follow each other in the file
        while k < n && locate(d, k).1 == (a, b) {
            let px = r.frame_bytes(Some(j))?.unwrap();
            if truth.is_some_and(|t| t[k] != px) {
                return Err(format!("frame {k} differs"));
            }
            std::hint::black_box(px);
            k += 1;
            j += 1;
        }
    }
    Ok(cpu_thread() - t)
}
fn prep(src: &Path, out: &Path, args: &[String]) -> R<()> {
    let only: Option<Vec<String>> = arg(args, "--only").map(|s| s.split(',').map(String::from).collect());
    let rot = num(args, "--rot", 0);
    let mut list = Vec::new();
    files(src, &mut list);
    let vars: Vec<&str> = VARIANTS.iter().copied().filter(|v| only.as_ref().is_none_or(|o| o.iter().any(|x| x == v))).collect();
    for v in vars.iter().chain(&["truth"]) {
        std::fs::create_dir_all(out.join(v)).unwrap();
    }
    let log = Mutex::new(std::fs::File::create(out.join(format!("prep_{rot}.tsv"))).unwrap());
    writeln!(log.lock().unwrap(), "session\tframes\tvariant\tbytes\tbytes_ideal\tenc_cpu_ns\tdec_group_cpu_ns\tdec_inplace_cpu_ns").unwrap();
    each(&list, num(args, "-j", 4), |si, path| {
        let id = format!("{}__{}", path.parent().unwrap().file_name().unwrap().to_str().unwrap(), path.file_stem().unwrap().to_str().unwrap());
        let data = std::fs::read(path).unwrap();
        let mut r = SeqDecoder::new(&data, 1).unwrap();
        let (w, h, ch) = r.dims;
        assert_eq!(ch, 3, "{id}");
        let mut truth = Vec::new();
        while let Some(px) = r.frame_bytes(None).unwrap() {
            truth.push(px.to_vec());
        }
        drop(r);
        let frames: Vec<&[u8]> = truth.iter().map(|f| &f[..]).collect();
        let hashes: Vec<u8> = truth.iter().flat_map(|f| hash(f).to_le_bytes()).collect();
        std::fs::write(out.join("truth").join(format!("{id}.hashes")), hashes).unwrap();
        for i in 0..vars.len() {
            let v = vars[(i + si + rot) % vars.len()];
            let t = cpu_thread();
            let (d, ideal) = encode(v, &frames, w, h);
            let enc = cpu_thread() - t;
            // rotate the two readers too
            let mut dec = [0; 2];
            for m in 0..2 {
                let m = (m + si + rot) % 2;
                dec[m] = decode_all(&d, [0, 3][m], Some(&truth)).unwrap_or_else(|e| panic!("{id} {v}: {e}"));
            }
            std::fs::write(out.join(v).join(format!("{id}.scxq")), &d).unwrap();
            writeln!(log.lock().unwrap(), "{id}\t{}\t{v}\t{}\t{ideal}\t{enc}\t{}\t{}", frames.len(), d.len(), dec[0], dec[1]).unwrap();
        }
        eprintln!("{si} {id} {}", frames.len());
    });
    Ok(())
}
fn seqdec(dir: &Path, args: &[String]) -> R<()> {
    let mut list = Vec::new();
    files(dir, &mut list);
    let mode = num(args, "--mode", 3) as u8;
    let total = AtomicUsize::new(0);
    each(&list, num(args, "-j", 1), |_, p| {
        let d = std::fs::read(p).unwrap();
        let t = decode_all(&d, mode, None).unwrap();
        println!("{}\t{t}", p.file_stem().unwrap().to_str().unwrap());
        total.fetch_add(t as usize, Ordering::Relaxed);
    });
    eprintln!("total {:.2} s", total.load(Ordering::Relaxed) as f64 / 1e9);
    Ok(())
}

// ---------------------------------------------------------------- one seek
fn load(path: &str, io: &str) -> R<&'static [u8]> {
    use std::os::fd::AsRawFd;
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let len = f.metadata().map_err(|e| e.to_string())?.len() as usize;
    if io == "mmap" {
        let p = unsafe { mmap(std::ptr::null_mut(), len, 1, 2, f.as_raw_fd(), 0) };
        if p as isize == -1 {
            return Err("mmap".into());
        }
        return Ok(unsafe { std::slice::from_raw_parts(p, len) });
    }
    if io == "nocache" && MAC {
        unsafe { fcntl(f.as_raw_fd(), 48, 1i32) }; // F_NOCACHE: read from the disk, leave nothing cached
    }
    let mut d = Vec::with_capacity(len);
    std::io::Read::read_to_end(&mut f, &mut d).map_err(|e| e.to_string())?;
    Ok(d.leak())
}
fn seek(args: &[String]) -> R<()> {
    let (path, k) = (&args[0], args[1].parse::<usize>().unwrap());
    let mode = num(args, "--mode", 3) as u8;
    let io = arg(args, "--io").unwrap_or("read".into());
    let (t, c) = (std::time::Instant::now(), cpu_process());
    let d = load(path, &io)?;
    let (_, (a, b), local) = locate(d, k);
    let mut r = reader(&d[a..b], mode)?;
    let px = r.frame_bytes(Some(local))?.unwrap();
    std::hint::black_box(px[px.len() / 2]);
    let (wall, cpu, rss) = (t.elapsed().as_nanos(), cpu_process() - c, peak_rss());
    let ok = arg(args, "--hash").is_none_or(|h| h.parse::<u64>().unwrap() == hash(px));
    println!("{wall}\t{cpu}\t{rss}\t{}\t{}", needed(d, k), ok as u8);
    Ok(())
}
/// One reader: the first seek, then `n` more to random frames, each timed. Prints one line per seek.
fn warm(args: &[String]) -> R<()> {
    let (path, n, mut seed) = (&args[0], args[1].parse::<usize>().unwrap(), args[2].parse::<u64>().unwrap() | 1);
    let mode = num(args, "--mode", 3) as u8;
    let hashes = arg(args, "--hashes").map(|p| std::fs::read(p).unwrap());
    let d = load(path, "read")?;
    let frames = locate(d, 0).0;
    let mut cur: Option<((usize, usize), SeqDecoder)> = None;
    for i in 0..=n {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let k = (seed % frames as u64) as usize;
        let t = std::time::Instant::now();
        let (_, range, local) = locate(d, k);
        if cur.as_ref().map(|c| c.0) != Some(range) {
            drop(cur.take()); // never two readers
            cur = Some((range, reader(&d[range.0..range.1], mode)?));
        }
        let px = cur.as_mut().unwrap().1.frame_bytes(Some(local))?.unwrap();
        std::hint::black_box(px[px.len() / 2]);
        let wall = t.elapsed().as_nanos();
        let ok = hashes.as_ref().is_none_or(|h| u64::from_le_bytes(h[8 * k..8 * k + 8].try_into().unwrap()) == hash(px));
        println!("{i}\t{k}\t{wall}\t{}\t{}", peak_rss(), ok as u8);
    }
    Ok(())
}

/// Copy the files of `src` to `dst` past the file cache, so that a later `--io nocache` read comes from the disk.
fn uncached(src: &Path, dst: &Path) -> R<()> {
    use std::os::fd::AsRawFd;
    std::fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    let mut list = Vec::new();
    files(src, &mut list);
    for p in list {
        let d = std::fs::read(&p).map_err(|e| e.to_string())?;
        let mut f = std::fs::File::create(dst.join(p.file_name().unwrap())).map_err(|e| e.to_string())?;
        if MAC {
            unsafe { fcntl(f.as_raw_fd(), 48, 1i32) };
        }
        f.write_all(&d).and_then(|_| f.sync_all()).map_err(|e| e.to_string())?;
    }
    Ok(())
}

// ---------------------------------------------------------------- many seeks
/// PLAN: lines of `tag <tab> file under OUT <tab> frame <tab> hash <tab> cell[,cell...]`, a cell being
/// `name:mode:io:variant` (variant = folder under OUT) run by this binary, or by another one given as `--bin name=PATH` (its mode is ignored).
/// The cells of a line run one after the other on one thread, in the order given. Output: one line per seek.
fn run(out: &Path, plan: &Path, args: &[String]) -> R<()> {
    let plan = std::fs::read_to_string(plan).map_err(|e| e.to_string())?;
    let lines: Vec<&str> = plan.lines().collect();
    let me = std::env::current_exe().unwrap();
    let bins: Vec<(String, String)> =
        args.windows(2).filter(|a| a[0] == "--bin").map(|a| a[1].split_once('=').map(|(a, b)| (a.to_string(), b.to_string())).unwrap()).collect();
    let stdout = Mutex::new(std::io::stdout());
    println!("tag\tcell\tframe\twall_ns\tcpu_ns\tpeak_rss\tbytes_needed\tok");
    each(&lines, num(args, "-j", 4), |_, line| {
        let f: Vec<&str> = line.split('\t').collect();
        for cell in f[4].split(',') {
            let c: Vec<&str> = cell.split(':').collect();
            let bin = bins.iter().find(|b| b.0 == c[0]).map_or(me.as_os_str(), |b| b.1.as_ref());
            let o = std::process::Command::new(bin)
                .args(["seek", out.join(c[3]).join(f[1]).to_str().unwrap(), f[2], "--hash", f[3], "--mode", c[1], "--io", c[2]])
                .output()
                .unwrap();
            let res = String::from_utf8_lossy(&o.stdout);
            let res = if o.status.success() { res.trim() } else { "0\t0\t0\t0\t0" };
            writeln!(stdout.lock().unwrap(), "{}\t{}\t{}\t{res}", f[0], c[0], f[2]).unwrap();
        }
    });
    Ok(())
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let r = match a.first().map(|s| &s[..]) {
        Some("prep") => prep(Path::new(&a[1]), Path::new(&a[2]), &a[3..]),
        Some("seqdec") => seqdec(Path::new(&a[1]), &a[2..]),
        Some("run") => run(Path::new(&a[1]), Path::new(&a[2]), &a[3..]),
        Some("seek") => seek(&a[1..]),
        Some("uncached") => uncached(Path::new(&a[1]), Path::new(&a[2])),
        Some("warm") => warm(&a[1..]),
        _ => Err("usage: seekbench prep|seqdec|run|seek|warm ... (see scx-seekbench/README.md)".into()),
    };
    if let Err(e) = r {
        eprintln!("seekbench: {e}");
        std::process::exit(1);
    }
}
