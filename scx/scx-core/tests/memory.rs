//! Decoding must stay within 1.2x of the raw image size at 1080p, output included. The only test in this file:
//! the counter sees every thread of the process.

use scx_core::{decode, encode_pixels, Options};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

struct Counting;
static CUR: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
// `realloc` and `alloc_zeroed` are the default ones, which come through here
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        PEAK.fetch_max(CUR.fetch_add(l.size(), Relaxed) + l.size(), Relaxed);
        System.alloc(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        CUR.fetch_sub(l.size(), Relaxed);
        System.dealloc(p, l)
    }
}
#[global_allocator]
static GLOBAL: Counting = Counting;

#[test]
fn decoding_takes_little_more_than_the_image() {
    let (w, h) = (1920, 1080);
    for ch in 1..=4 {
        // text-like blocks, and a grainy photo that covers some tiles and parts of others
        let mut st = 1u32;
        let mut px = Vec::with_capacity(w * h * ch);
        for y in 0..h {
            for x in 0..w {
                st = st.wrapping_mul(1664525).wrapping_add(1013904223);
                let photo = (700..1500).contains(&x) && (200..900).contains(&y);
                for c in 0..ch {
                    px.push(match c {
                        1 | 3 if c == ch - 1 => 255,
                        _ if photo => ((x + y * (c + 1)) / 9 + (st >> 28) as usize) as u8,
                        _ if (x / 7 * 31 + y / 11 * 17) % 5 == 0 && (st >> 30) == 0 => (st >> 20) as u8,
                        _ => 240,
                    });
                }
            }
        }
        let (file, stats) = encode_pixels(&px, w, h, ch, &Options::level(5));
        assert!(stats.photo_tiles > 0);
        let before = CUR.load(Relaxed);
        PEAK.store(before, Relaxed);
        let img = decode(&file).unwrap();
        let peak = PEAK.load(Relaxed) - before;
        assert!(img.data == px);
        assert!(peak * 10 <= px.len() * 12, "{ch} channels: peak {:.3}x raw", peak as f64 / px.len() as f64);
    }
}
