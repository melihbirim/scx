//! scx CLI: `scx enc in.png out.scx [-d depth]`, `scx dec in.scx out.png`, `scx bench DIR [-r reps]`.

use scx_core::{decode_threads, encode_pixels, Options};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// Counting allocator: `bench` reports the codec's peak heap use above the input/output buffers.
struct Counting;
static CUR: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
unsafe impl std::alloc::GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 {
        let c = CUR.fetch_add(l.size(), Relaxed) + l.size();
        PEAK.fetch_max(c, Relaxed);
        std::alloc::System.alloc(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: std::alloc::Layout) {
        CUR.fetch_sub(l.size(), Relaxed);
        std::alloc::System.dealloc(p, l)
    }
    unsafe fn alloc_zeroed(&self, l: std::alloc::Layout) -> *mut u8 {
        let c = CUR.fetch_add(l.size(), Relaxed) + l.size();
        PEAK.fetch_max(c, Relaxed);
        std::alloc::System.alloc_zeroed(l)
    }
    unsafe fn realloc(&self, p: *mut u8, l: std::alloc::Layout, n: usize) -> *mut u8 {
        if n > l.size() {
            let c = CUR.fetch_add(n - l.size(), Relaxed) + n - l.size();
            PEAK.fetch_max(c, Relaxed);
        } else {
            CUR.fetch_sub(l.size() - n, Relaxed);
        }
        std::alloc::System.realloc(p, l, n)
    }
}
#[global_allocator]
static GLOBAL: Counting = Counting;

/// Peak heap (bytes) allocated while running f, above what was live before.
fn peak_of<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let base = CUR.load(Relaxed);
    PEAK.store(base, Relaxed);
    let r = f();
    (r, PEAK.load(Relaxed) - base)
}
use std::time::Instant;
use std::{env, fs, path::{Path, PathBuf}, process};

/// The PNGs of a folder in step order (step_10 after step_2), as `scx pack` sorts them.
fn png_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = vec![];
    for e in fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let e = e.map_err(|e| e.to_string())?;
        let name = e.file_name().to_string_lossy().into_owned();
        if name.to_ascii_lowercase().ends_with(".png") && !name.starts_with('.') {
            files.push((step_order(&name), e.path()));
        }
    }
    if files.is_empty() {
        return Err(format!("no PNG files in {}", dir.display()));
    }
    files.sort();
    Ok(files.into_iter().map(|(_, p)| p).collect())
}

/// Sort key: numbers in the name count as numbers (any length: compared by digits, then value).
fn step_order(name: &str) -> (Vec<(String, usize, String)>, String) {
    let (mut key, mut rest) = (vec![], name);
    while !rest.is_empty() {
        let (text, tail) = rest.split_at(rest.find(|c: char| c.is_ascii_digit()).unwrap_or(rest.len()));
        let (digits, tail) = tail.split_at(tail.find(|c: char| !c.is_ascii_digit()).unwrap_or(tail.len()));
        let n = digits.trim_start_matches('0');
        key.push((text.to_string(), n.len(), n.to_string()));
        rest = tail;
    }
    (key, name.to_string())
}

/// Load an 8-bit PNG as (pixels, width, height, channels 1..4). Refuses one that would lose something.
fn load_png(p: &Path) -> Result<(Vec<u8>, usize, usize, usize), String> {
    let f = std::fs::File::open(p).map_err(|e| e.to_string())?;
    let mut d = png::Decoder::new(std::io::BufReader::new(f));
    d.set_transformations(png::Transformations::EXPAND);
    let mut r = d.read_info().map_err(|e| e.to_string())?;
    if r.info().bit_depth == png::BitDepth::Sixteen {
        return Err(format!("{}: 16 bits per channel, only 8 can be kept", p.display()));
    }
    if r.info().animation_control.is_some_and(|a| a.num_frames > 1) {
        return Err(format!("{}: animated PNG", p.display()));
    }
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let px = &buf[..info.buffer_size()];
    let ch = match info.color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => return Err("unexpanded palette".into()),
    };
    Ok((px.to_vec(), info.width as usize, info.height as usize, ch))
}

fn save_png(p: &Path, px: &[u8], w: usize, h: usize, ch: usize) -> Result<(), String> {
    let f = std::fs::File::create(p).map_err(|e| e.to_string())?;
    let mut e = png::Encoder::new(std::io::BufWriter::new(f), w as u32, h as u32);
    e.set_color([png::ColorType::Grayscale, png::ColorType::GrayscaleAlpha, png::ColorType::Rgb, png::ColorType::Rgba][ch - 1]);
    e.set_depth(png::BitDepth::Eight);
    let mut wr = e.write_header().map_err(|e| e.to_string())?;
    wr.write_image_data(px).map_err(|e| e.to_string())
}

fn arg_val(args: &[String], flag: &str, default: u32) -> u32 {
    args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: scx enc IN.png OUT.scx [-l 0-9] [-t threads] [-d depth] [--nophoto] | scx dec IN.scx OUT.png | scx bench DIR [-r reps] [-l 0-9] [-t threads] | scx seq DIR [-k keyint | -g group] [-l 0-9] [-t threads] [-o OUT.scxq] | scx stream RUN.scxq|DIR [-k keyint] [--hold N] [--delay frames] [-r reps] [-l 0-9] | scx towebp IN.png OUT.webp [-l 0-4] [-t threads] | scx webp DIR [-l 0-4] [-r reps] [--threads N] [-o OUTDIR] | scx webpanim DIR [-l 0-4] [-t threads] [--ms frame-ms] [-o OUT.webp]");
        process::exit(2);
    }
    let base = Options::level(arg_val(&args, "-l", 5));
    let opt = Options { depth: arg_val(&args, "-d", base.depth), photo: !args.iter().any(|a| a == "--nophoto"), novel_pct: arg_val(&args, "--novel", base.novel_pct as u32) as usize, col_pct: arg_val(&args, "--col", base.col_pct as u32) as usize, good_len: arg_val(&args, "--good", base.good_len as u32) as usize, threads: arg_val(&args, "-t", 1) as usize, band_log2: arg_val(&args, "--band", base.band_log2 as u32) as u8, link_step: arg_val(&args, "--step", base.link_step as u32) as usize, ..base };
    let res = match args[1].as_str() {
        "enc" => (|| {
            let to = args.get(3).ok_or("usage: scx enc IN.png OUT.scx")?;
            let (px, w, h, ch) = load_png(Path::new(&args[2]))?;
            let (out, _) = scx_core::encode_checked(&px, None, None, w, h, ch, &opt);
            fs::write(to, out).map_err(|e| e.to_string())
        })(),
        "dec" => (|| {
            let to = args.get(3).ok_or("usage: scx dec IN.scx OUT.png")?;
            let data = fs::read(&args[2]).map_err(|e| e.to_string())?;
            let img = decode_threads(&data, opt.threads)?;
            save_png(Path::new(to), &img.data, img.width, img.height, img.channels)
        })(),
        "bench" => bench(Path::new(&args[2]), arg_val(&args, "-r", 3), &opt),
        "stream" => stream_bench(Path::new(&args[2]), &opt, &args),
        "seq" => seq_bench(Path::new(&args[2]), arg_val(&args, "-k", 60) as usize, arg_val(&args, "-g", 0) as usize, &opt, &args),
        "webp" => webp_bench(Path::new(&args[2]), arg_val(&args, "-r", 1), &args),
        "webpanim" => webp_anim(Path::new(&args[2]), &args),
        "towebp" => (|| {
            let (px, w, h, ch) = load_png(Path::new(&args[2]))?;
            let out_path = args.get(3).filter(|a| !a.starts_with('-')).ok_or("usage: scx towebp IN.png OUT.webp [-l 0-4] [-t threads]")?;
            let level = arg_val(&args, "-l", 1);
            if level > 4 {
                return Err("WebP levels are 0-4".into());
            }
            let o = scx_webp::Options { threads: arg_val(&args, "-t", 1).max(1) as usize, ..scx_webp::Options::level(level) };
            let t = std::time::Instant::now();
            let out = scx_webp::encode(&px, w, h, ch, &o)?;
            let dt = t.elapsed().as_secs_f64();
            fs::write(out_path, &out).map_err(|e| e.to_string())?;
            eprintln!("{w}x{h}: {} bytes, {:.3} bpp, {:.1} ms", out.len(), out.len() as f64 * 8.0 / (w * h) as f64, dt * 1e3);
            Ok(())
        })(),
        _ => Err("unknown command".into()),
    };
    if let Err(e) = res {
        eprintln!("error: {e}");
        process::exit(1);
    }
}

/// Code a directory of same-size PNG frames (in step order) as one sequence, in groups of `group`
/// frames when that is not 0; verify every frame.
/// `scx stream`: the SCXP packet protocol against the plain frames of `StreamEncoder`, on the frames
/// of a stored run (or a folder of PNGs): size and CPU of both, then both over a lossy network.
/// `--hold N` shows every source frame N times with a small block moving over it, as a screen
/// captured N times between changes. `--delay F`: a key frame request reaches the sender F frames
/// after the receiver made it.
fn stream_bench(path: &Path, opt: &Options, args: &[String]) -> Result<(), String> {
    use scx_core::packet::{parse, xxh64, PacketDecoder, PacketEncoder, Status, HEADER_LEN};
    let key = arg_val(args, "-k", 60) as usize;
    let (hold, delay, reps) = (arg_val(args, "--hold", 1).max(1) as usize, arg_val(args, "--delay", 1) as usize, arg_val(args, "-r", 3).max(1));
    let mut src: Vec<Vec<u8>> = Vec::new();
    let (w, h, ch);
    if path.is_dir() {
        let frames: Vec<_> = png_files(path)?.iter().map(|f| load_png(f)).collect::<Result<_, _>>()?;
        (w, h, ch) = (frames[0].1, frames[0].2, frames[0].3);
        if frames.iter().any(|f| (f.1, f.2, f.3) != (w, h, ch)) {
            return Err("frames differ in size or channels".into());
        }
        src = frames.into_iter().map(|f| f.0).collect();
    } else {
        let data = fs::read(path).map_err(|e| e.to_string())?;
        let mut dims = (0, 0, 0);
        scx_core::seq::decode_sequence(&data, opt.threads.max(1), |_, img| {
            dims = (img.width, img.height, img.channels);
            src.push(img.data.clone());
        })?;
        (w, h, ch) = dims;
    }
    let n = src.len() * hold;
    // capture k: source frame k / hold, with a 12x12 block that moves every capture when held
    let capture = |k: usize, buf: &mut Vec<u8>| {
        buf.clear();
        buf.extend_from_slice(&src[k / hold]);
        if hold > 1 && w > 12 && h > 12 {
            let (x, y) = (k * 7 % (w - 12), k * 5 % (h - 12));
            for row in y..y + 12 {
                buf[(row * w + x) * ch..(row * w + x + 12) * ch].iter_mut().for_each(|b| *b = !*b);
            }
        }
    };
    let mut buf = Vec::new();
    let sums: Vec<u64> = (0..n).map(|k| { capture(k, &mut buf); xxh64(&buf, 0) }).collect();
    let raw = (w * h * ch * n) as f64;
    println!("{}: {n} frames of {w}x{h}x{ch} ({} source frames, hold {hold}), key interval {key}, level depth {}, {} thread(s)", path.display(), src.len(), opt.depth, opt.threads.max(1));

    // ---- size and CPU: plain frames against packets, in turn, best of `reps`
    let (mut plain, mut packets): (Vec<Vec<u8>>, Vec<Vec<u8>>) = (Vec::new(), Vec::new());
    let mut best = [f64::INFINITY; 5]; // plain enc, plain dec, packet enc, packet dec, hash
    for _ in 0..reps {
        let mut t = [0.0; 5];
        let mut se = scx_core::seq::StreamEncoder::new(w, h, ch, key, opt)?;
        let mut pe = PacketEncoder::new(1, key, opt);
        (plain, packets) = (Vec::new(), Vec::new());
        for k in 0..n {
            capture(k, &mut buf);
            let c = Instant::now();
            plain.push(se.encode(&buf, false)?.to_vec());
            t[0] += c.elapsed().as_secs_f64();
            let c = Instant::now();
            packets.push(pe.encode(&buf, w, h, ch, false)?.to_vec());
            t[2] += c.elapsed().as_secs_f64();
            let c = Instant::now();
            std::hint::black_box(xxh64(&buf, 0));
            t[4] += c.elapsed().as_secs_f64();
        }
        let mut prev: Option<(scx_core::Image, scx_core::FrameCtx)> = None;
        let mut pd = PacketDecoder::new(w * h, opt.threads);
        for k in 0..n {
            let c = Instant::now();
            let r = prev.as_ref().filter(|_| scx_core::needs_reference(&plain[k]));
            prev = Some(scx_core::decode_frame_ctx(&plain[k], r.map(|p| &p.0.data[..]), r.map(|p| &p.1), opt.threads.max(1))?);
            t[1] += c.elapsed().as_secs_f64();
            let c = Instant::now();
            let st = pd.push(&packets[k]);
            t[3] += c.elapsed().as_secs_f64();
            if st != Status::Ok || xxh64(pd.frame().unwrap().pixels, 0) != sums[k] || xxh64(&prev.as_ref().unwrap().0.data, 0) != sums[k] {
                return Err(format!("frame {k} did not round-trip"));
            }
        }
        for (b, t) in best.iter_mut().zip(t) {
            *b = b.min(t);
        }
    }
    let size = |v: &[Vec<u8>]| v.iter().map(|p| p.len()).sum::<usize>() as f64;
    let keys = packets.iter().filter(|p| parse(p).unwrap().0.key).count();
    let key_bytes: usize = packets.iter().filter(|p| parse(p).unwrap().0.key).map(|p| p.len()).sum();
    println!("            bytes      per frame   encode ms/frame   decode ms/frame");
    println!("plain   {:10.0} {:12.0} {:15.3} {:17.3}", size(&plain), size(&plain) / n as f64, best[0] * 1e3 / n as f64, best[1] * 1e3 / n as f64);
    println!("packets {:10.0} {:12.0} {:15.3} {:17.3}", size(&packets), size(&packets) / n as f64, best[2] * 1e3 / n as f64, best[3] * 1e3 / n as f64);
    println!("overhead {:+9.0} {:+11.2}% {:+14.2}% {:+16.2}%   ({HEADER_LEN} bytes per packet; XXH64 of a frame {:.3} ms, {:.1} GB/s)",
        size(&packets) - size(&plain), (size(&packets) / size(&plain) - 1.0) * 100.0, (best[2] / best[0] - 1.0) * 100.0, (best[3] / best[1] - 1.0) * 100.0, best[4] * 1e3 / n as f64, raw / best[4] / 1e9);
    println!("key frames: {keys} of {n}, {:.1}% of the bytes; mean key {:.0} bytes, mean delta {:.0} bytes", key_bytes as f64 * 100.0 / size(&packets), key_bytes as f64 / keys as f64, (size(&packets) - key_bytes as f64) / (n - keys).max(1) as f64);

    // ---- lossy network: the same lost packets for every method
    println!("\nloss  method              shown   wrong  refused  key frames    bytes vs no loss  frames to recover (mean / max)");
    for loss in [1u64, 5, 10, 20] {
        let mut seed = 0x9E3779B97F4A7C15u64 ^ loss;
        let lost: Vec<bool> = (0..n).map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % 100 < loss
        }).collect();
        // plain frames, decoded as they arrive (what a receiver without the protocol does)
        let (mut shown, mut wrong, mut refused) = (0, 0, 0);
        let mut prev: Option<(scx_core::Image, scx_core::FrameCtx)> = None;
        for k in (0..n).filter(|&k| !lost[k]) {
            let needs = scx_core::needs_reference(&plain[k]);
            if needs && prev.is_none() {
                refused += 1;
                continue;
            }
            let r = prev.as_ref().filter(|_| needs);
            match scx_core::decode_frame_ctx(&plain[k], r.map(|p| &p.0.data[..]), r.map(|p| &p.1), opt.threads.max(1)) {
                Ok(x) => {
                    shown += 1;
                    wrong += (xxh64(&x.0.data, 0) != sums[k]) as usize;
                    prev = Some(x);
                }
                Err(_) => {
                    refused += 1;
                    prev = None;
                }
            }
        }
        println!("{loss:3}%  plain frames      {shown:7} {wrong:7} {refused:8} {keys:11} {:>19} {:>12}", "-", "-");
        for feedback in [false, true] {
            let mut pe = PacketEncoder::new(1, key, opt);
            let mut pd = PacketDecoder::new(w * h, opt.threads);
            let (mut shown, mut wrong, mut refused, mut nkeys, mut bytes) = (0, 0, 0, 0, 0usize);
            let (mut down_since, mut gaps, mut ask_at): (Option<usize>, Vec<usize>, Option<usize>) = (None, Vec::new(), None);
            for k in 0..n {
                capture(k, &mut buf);
                let force = feedback && ask_at.is_some_and(|a| k >= a);
                if force {
                    ask_at = None;
                }
                let p = pe.encode(&buf, w, h, ch, force)?;
                nkeys += parse(p).unwrap().0.key as usize;
                bytes += p.len();
                if lost[k] {
                    down_since.get_or_insert(k); // the first frame the viewer misses
                    continue;
                }
                if pd.push(p) == Status::Ok {
                    shown += 1;
                    wrong += (xxh64(pd.frame().unwrap().pixels, 0) != sums[k]) as usize;
                    if let Some(d) = down_since.take() {
                        gaps.push(k - d);
                    }
                } else {
                    refused += 1;
                    down_since.get_or_insert(k);
                    if ask_at.is_none() {
                        ask_at = Some(k + delay.max(1));
                    }
                }
            }
            let gaps: Vec<usize> = gaps.into_iter().filter(|&g| g > 0).collect();
            let mean = gaps.iter().sum::<usize>() as f64 / gaps.len().max(1) as f64;
            println!("{loss:3}%  {} {shown:7} {wrong:7} {refused:8} {nkeys:11} {:+18.1}% {mean:9.1} / {}",
                if feedback { "packets, key asked" } else { "packets, interval " }, (bytes as f64 / size(&packets) - 1.0) * 100.0, gaps.iter().max().unwrap_or(&0));
            if wrong > 0 {
                return Err("the packet decoder gave a wrong frame".into());
            }
        }
    }
    Ok(())
}

fn seq_bench(dir: &Path, key: usize, group: usize, opt: &Options, args: &[String]) -> Result<(), String> {
    let out = match args.iter().position(|a| a == "-o") {
        Some(i) => Some(args.get(i + 1).ok_or("-o needs a file name")?),
        None => None,
    };
    let files = png_files(dir)?;
    let frames: Vec<(Vec<u8>, usize, usize, usize)> = files.iter().map(|f| load_png(f)).collect::<Result<_, _>>()?;
    let (w, h, ch) = (frames[0].1, frames[0].2, frames[0].3);
    if frames.iter().any(|f| (f.1, f.2, f.3) != (w, h, ch)) {
        return Err("frames differ in size or channels".into());
    }
    let refs: Vec<&[u8]> = frames.iter().map(|f| &f.0[..]).collect();
    let t = Instant::now();
    let data = if group > 0 {
        let mut e = scx_core::seq::SeqEncoder::grouped(w, h, ch, group, opt)?;
        for f in &refs {
            e.add(f)?;
        }
        e.finish()
    } else {
        scx_core::seq::encode_sequence(&refs, w, h, ch, key, opt)
    };
    let te = t.elapsed().as_secs_f64();
    let t = Instant::now();
    let mut bad = 0;
    scx_core::seq::decode_sequence(&data, opt.threads, |k, img| bad += (img.data != refs[k]) as usize)?;
    let td = t.elapsed().as_secs_f64();
    let last = refs.len() - 1;
    let t = Instant::now();
    let img = scx_core::seq::decode_sequence_frame(&data, last, opt.threads)?;
    let tr = t.elapsed().as_secs_f64();
    if bad > 0 || img.data != refs[last] {
        return Err(format!("{bad} frames did not round-trip"));
    }
    let (n, mpx) = (refs.len() as f64, (w * h * refs.len()) as f64 / 1e6);
    println!("{:24} {} frames {w}x{h}  {:8.1} KB/frame  enc {:6.1} Mpx/s  dec {:6.1} Mpx/s  random frame {:5.1} ms  (all bit-exact)",
        dir.display().to_string(), refs.len(), data.len() as f64 / n / 1000.0, mpx / te, mpx / td, tr * 1e3);
    if let Some(o) = out {
        fs::write(o, &data).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Code a directory of same-size PNG frames (in step order) as one animated lossless WebP;
/// verify every frame with the image-webp decoder. Frames are read one at a time.
fn webp_anim(dir: &Path, args: &[String]) -> Result<(), String> {
    let files = png_files(dir)?;
    let (level, ms) = (arg_val(args, "-l", 1), arg_val(args, "--ms", 1000));
    if level > 4 || ms == 0 {
        return Err("usage: scx webpanim DIR [-l 0-4] [-t threads] [--ms frame-ms] [-o OUT.webp] (DIR holds the PNG frames)".into());
    }
    let o = scx_webp::Options { threads: arg_val(args, "-t", 1).max(1) as usize, ..scx_webp::Options::level(level) };
    let (_, w, h, ch) = load_png(&files[0])?;
    let mut enc = scx_webp::anim::AnimEncoder::new(w, h, ch, &o)?;
    let mut te = 0.0;
    for f in &files {
        let (px, fw, fh, fc) = load_png(f)?;
        if (fw, fh, fc) != (w, h, ch) {
            return Err("frames differ in size or channels".into());
        }
        let t = Instant::now();
        enc.add(&px, ms)?;
        te += t.elapsed().as_secs_f64();
    }
    let stored = enc.stored();
    let t = Instant::now();
    let data = enc.finish()?;
    te += t.elapsed().as_secs_f64();

    // a stored frame shown for n x ms stands for n input frames
    let mut dec = image_webp::WebPDecoder::new(std::io::Cursor::new(&data)).map_err(|e| e.to_string())?;
    let oc = if dec.has_alpha() { 4 } else { 3 };
    let mut buf = vec![0u8; dec.output_buffer_size().ok_or("size")?];
    let (mut k, mut td) = (0, 0.0);
    for _ in 0..dec.num_frames() {
        let t = Instant::now();
        let dur = dec.read_frame(&mut buf).map_err(|e| format!("decode: {e}"))?;
        td += t.elapsed().as_secs_f64();
        for _ in 0..dur / ms {
            let (px, ..) = load_png(files.get(k).ok_or("decoded more frames than given")?)?;
            let ok = (0..w * h).all(|i| {
                let (r, g, b, a) = match ch {
                    1 => (px[i], px[i], px[i], 255),
                    2 => (px[2 * i], px[2 * i], px[2 * i], px[2 * i + 1]),
                    3 => (px[3 * i], px[3 * i + 1], px[3 * i + 2], 255),
                    _ => (px[4 * i], px[4 * i + 1], px[4 * i + 2], px[4 * i + 3]),
                };
                let o = &buf[oc * i..oc * i + oc];
                o[0] == r && o[1] == g && o[2] == b && (oc == 3 && a == 255 || oc == 4 && o[3] == a)
            });
            if !ok {
                return Err(format!("ROUNDTRIP MISMATCH: frame {k} ({})", files[k].display()));
            }
            k += 1;
        }
    }
    if k != files.len() {
        return Err(format!("decoded {k} of {} frames", files.len()));
    }
    let (n, mpx) = (files.len() as f64, (w * h * files.len()) as f64 / 1e6);
    println!("{:24} {} frames ({stored} stored) {w}x{h}  {:8.2} KB/frame  enc {:6.1} Mpx/s {:6.1} ms/frame  dec {:6.1} Mpx/s  (all bit-exact)",
        dir.display().to_string(), files.len(), data.len() as f64 / n / 1000.0, mpx / te, te / n * 1e3, mpx / td);
    if let Some(i) = args.iter().position(|a| a == "-o") {
        fs::write(args.get(i + 1).ok_or("-o needs a file name")?, &data).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn bench(dir: &Path, reps: u32, opt: &Options) -> Result<(), String> {
    if reps == 0 {
        return Err("-r must be at least 1".into());
    }
    let files = png_files(dir)?;
    let mut per: std::collections::BTreeMap<String, (f64, f64, f64, f64)> = Default::default();
    let (mut tpx, mut tbytes, mut tenc, mut tdec) = (0f64, 0f64, 0f64, 0f64);
    let (mut mem_e, mut mem_d) = (0f64, 0f64);
    let mem_report = std::env::args().any(|a| a == "--mem");
    for f in &files {
        let (rgb, w, h, ch) = load_png(f)?;
        let mut best_e = f64::MAX;
        let mut best_d = f64::MAX;
        let mut enc_out = (vec![], Default::default());
        for _ in 0..reps {
            let t = Instant::now();
            enc_out = encode_pixels(&rgb, w, h, ch, opt);
            best_e = best_e.min(t.elapsed().as_secs_f64());
        }
        let (enc, st) = enc_out;
        for _ in 0..reps {
            let t = Instant::now();
            let img = decode_threads(&enc, opt.threads)?;
            best_d = best_d.min(t.elapsed().as_secs_f64());
            if img.data != rgb || img.channels != ch {
                return Err(format!("ROUNDTRIP MISMATCH: {}", f.display()));
            }
        }
        let raw = (w * h * ch) as f64;
        let (_, me) = peak_of(|| encode_pixels(&rgb, w, h, ch, opt));
        let (_, md) = peak_of(|| decode_threads(&enc, opt.threads));
        mem_e = mem_e.max(me as f64 / raw);
        mem_d = mem_d.max(md as f64 / raw);
        if mem_report {
            println!("  mem {}: encode {:.2}x raw, decode {:.2}x raw (incl. output)", f.display(), me as f64 / raw, md as f64 / raw);
        }
        let px = (w * h) as f64;
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        println!("{:14} {:5}x{:<5} G={:6} photo={:3}/{:<4} bpp={:.3} enc={:6.1} Mpx/s dec={:6.1} Mpx/s",
            name, w, h, st.colors, st.photo_tiles, st.tiles, enc.len() as f64 * 8.0 / px, px / best_e / 1e6, px / best_d / 1e6);
        let cat = name.split('_').next().unwrap_or("").to_string();
        let e = per.entry(cat).or_default();
        e.0 += px;
        e.1 += enc.len() as f64 * 8.0;
        e.2 += best_e;
        e.3 += best_d;
        tpx += px;
        tbytes += enc.len() as f64 * 8.0;
        tenc += best_e;
        tdec += best_d;
    }
    println!("\nall round trips bit-exact ({} files)", files.len());
    for (c, (px, b, te, td)) in &per {
        println!("  {c:6} {:.3} bpp   enc {:6.1} Mpx/s   dec {:6.1} Mpx/s", b / px, px / te / 1e6, px / td / 1e6);
    }
    println!("  ALL    {:.3} bpp   enc {:.1} Mpx/s   dec {:.1} Mpx/s   ({} thread(s))", tbytes / tpx, tpx / tenc / 1e6, tpx / tdec / 1e6, opt.threads);
    println!("  peak heap: encode {:.2}x raw, decode {:.2}x raw (decode includes its output)", mem_e, mem_d);
    Ok(())
}

/// Encode every PNG in a directory as WebP lossless with scx-webp; decode each file again
/// (image-webp) and check it is bit-exact. Flags: -r reps, -o OUTDIR, --pred N|-1|-2|-3, --flat PCT, --modes 1,2,11,
/// --pbits B, --cache B, --cachepal B, --min L, --hash B, --nopal.
fn iv_level(args: &[String]) -> u32 {
    args.iter().position(|a| a == "-l").and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok()).unwrap_or(1)
}

fn webp_bench(dir: &Path, reps: u32, args: &[String]) -> Result<(), String> {
    let d = scx_webp::Options::level(iv_level(args));
    let iv = |f: &str, def: i64| -> i64 { args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok()).unwrap_or(def) };
    let opt = scx_webp::Options {
        pred: iv("--pred", d.pred as i64) as i32,
        flat_pct: iv("--flat", d.flat_pct as i64) as u32,
        modes: args.iter().position(|a| a == "--modes").map(|i| args[i + 1].split(',').map(|m| m.parse().unwrap()).collect()).unwrap_or(d.modes.clone()),
        pred_bits: iv("--pbits", d.pred_bits as i64) as u32,
        cache_bits: iv("--cache", d.cache_bits as i64) as u32,
        cache_bits_pal: iv("--cachepal", d.cache_bits_pal as i64) as u32,
        min_len: iv("--min", d.min_len as i64) as usize,
        hash_bits: iv("--hash", d.hash_bits as i64) as u32,
        palette: !args.iter().any(|a| a == "--nopal"),
        groups: !args.iter().any(|a| a == "--nogroups"),
        photo_groups: iv("--pg", d.photo_groups as i64) as u32,
        chain: iv("--chain", d.chain as i64) as usize,
        nice: iv("--nice", d.nice as i64) as usize,
        lazy: d.lazy || args.iter().any(|a| a == "--lazy"),
        lazy_max: iv("--lazymax", d.lazy_max as i64) as usize,
        optimal: d.optimal || args.iter().any(|a| a == "--opt"),
        parse_iters: iv("--iters", d.parse_iters as i64) as u32,
        long_match: iv("--long", d.long_match as i64) as usize,
        sub_green: if args.iter().any(|a| a == "--nosg") { 0 } else { iv("--sg", d.sub_green as i64) as u32 },
        entropy_pick: !args.iter().any(|a| a == "--noepick"),
        clusters: iv("--k", d.clusters as i64) as u32,
        histo_bits: iv("--hbits", d.histo_bits as i64) as u32,
        cluster_rounds: iv("--rounds", d.cluster_rounds as i64) as usize,
        pick_step: iv("--pstep", d.pick_step as i64) as usize,
        accel: iv("--accel", d.accel as i64) as usize,
        accel_step: iv("--astep", d.accel_step as i64) as usize,
        dist_pen: iv("--dpen", d.dist_pen as i64) as usize,
        cache_auto: d.cache_auto && !args.iter().any(|a| a == "--nocauto"),
        ct_search: iv("--cts", d.ct_search as i64) as usize,
        rep_pct: iv("--rep", d.rep_pct as i64) as u32,
        merge_hdr: iv("--merge", d.merge_hdr as i64) as f32,
        trials: iv("--trials", d.trials as i64) as u32,
        hash_len: iv("--hlen", d.hash_len as i64) as usize,
        skip_long: iv("--skip", d.skip_long as i64) as usize,
        parse_chain: iv("--pchain", d.parse_chain as i64) as usize,
        parse_nice: iv("--pnice", d.parse_nice as i64) as usize,
        parse_hash_len: iv("--phlen", d.parse_hash_len as i64) as usize,
        keep_greedy: d.keep_greedy || args.iter().any(|a| a == "--keepg"),
        threads: iv("--threads", d.threads as i64) as usize,
        bands: d.bands && !args.iter().any(|a| a == "--nobands"),
        color_tx: !args.iter().any(|a| a == "--noct"),
    };
    let out = match args.iter().position(|a| a == "-o") {
        Some(i) => Some(PathBuf::from(args.get(i + 1).ok_or("-o needs a folder name")?)),
        None => None,
    };
    if let Some(o) = &out {
        fs::create_dir_all(o).map_err(|e| e.to_string())?;
    }
    if reps == 0 {
        return Err("-r must be at least 1".into());
    }
    let files = png_files(dir)?;
    let mut per: std::collections::BTreeMap<String, (f64, f64, f64)> = Default::default();
    let (mut tpx, mut tbits, mut tenc) = (0f64, 0f64, 0f64);
    for f in &files {
        let (px, w, h, ch) = load_png(f)?;
        let mut best = f64::MAX;
        let mut enc = vec![];
        for _ in 0..reps.max(1) {
            let t = Instant::now();
            enc = scx_webp::encode(&px, w, h, ch, &opt)?;
            best = best.min(t.elapsed().as_secs_f64());
        }
        let mut dec = image_webp::WebPDecoder::new(std::io::Cursor::new(&enc)).map_err(|e| format!("{}: {e}", f.display()))?;
        let mut buf = vec![0u8; dec.output_buffer_size().ok_or("size")?];
        dec.read_image(&mut buf).map_err(|e| format!("{}: decode: {e}", f.display()))?;
        let oc = if dec.has_alpha() { 4 } else { 3 };
        let ok = (0..w * h).all(|i| {
            let (r, g, b, a) = match ch {
                1 => (px[i], px[i], px[i], 255),
                2 => (px[2 * i], px[2 * i], px[2 * i], px[2 * i + 1]),
                3 => (px[3 * i], px[3 * i + 1], px[3 * i + 2], 255),
                _ => (px[4 * i], px[4 * i + 1], px[4 * i + 2], px[4 * i + 3]),
            };
            let o = &buf[oc * i..oc * i + oc];
            o[0] == r && o[1] == g && o[2] == b && (oc == 3 && a == 255 || oc == 4 && o[3] == a)
        });
        if !ok {
            return Err(format!("ROUNDTRIP MISMATCH: {}", f.display()));
        }
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        if let Some(o) = &out {
            fs::write(o.join(name.replace(".png", ".webp")), &enc).map_err(|e| e.to_string())?;
        }
        let npx = (w * h) as f64;
        println!("{:16} {:5}x{:<5} bpp={:.3} enc={:6.1} Mpx/s", name, w, h, enc.len() as f64 * 8.0 / npx, npx / best / 1e6);
        let e = per.entry(name.split('_').next().unwrap_or("").to_string()).or_default();
        e.0 += npx;
        e.1 += enc.len() as f64 * 8.0;
        e.2 += best;
        tpx += npx;
        tbits += enc.len() as f64 * 8.0;
        tenc += best;
    }
    println!("\nall round trips bit-exact ({} files, image-webp decoder)", files.len());
    for (c, (px, b, t)) in &per {
        println!("  {c:7} {:.3} bpp   enc {:6.1} Mpx/s", b / px, px / t / 1e6);
    }
    println!("  ALL     {:.3} bpp   enc {:.1} Mpx/s   {:?}", tbits / tpx, tpx / tenc / 1e6, opt);
    Ok(())
}
