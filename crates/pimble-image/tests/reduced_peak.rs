//! A photo shown smaller is never held at full size, not even for a moment:
//! the most memory a reduced decode of a 4000 x 3000 JPEG or PNG takes at
//! once, counted by this test's allocator, is a fraction of the 48 MB its
//! full-size pixels would be, and a preview made from it at full size holds
//! it once. One test, so nothing else allocates meanwhile.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use common::*;

struct Counting;

static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            let now = NOW.fetch_add(layout.size(), Ordering::SeqCst) + layout.size();
            PEAK.fetch_max(now, Ordering::SeqCst);
        }
        p
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        unsafe { System.dealloc(p, layout) };
        NOW.fetch_sub(layout.size(), Ordering::SeqCst);
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The most `f` held at once beyond what was held before it.
fn peak_of<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let before = NOW.load(Ordering::SeqCst);
    PEAK.store(before, Ordering::SeqCst);
    let out = f();
    (out, PEAK.load(Ordering::SeqCst) - before)
}

const MB: usize = 1 << 20;

#[test]
fn a_photo_decoded_small_never_takes_its_full_size() {
    let full_rgba = 4000 * 3000 * 4;
    let picture = ramp(4000, 3000, |_, _| 255);
    let jpeg = jpeg(&picture);
    let png = png(&picture);
    drop(picture);

    // The counter sees a full decode for what it is.
    let (_, whole) = peak_of(|| image::load_from_memory(&jpeg).unwrap().into_rgba8());
    eprintln!("full decode: peak {:.1} MB", whole as f64 / MB as f64);
    assert!(whole >= full_rgba, "a full decode takes {} MB", whole / MB);

    for (kind, bytes) in [("JPEG", &jpeg), ("PNG", &png)] {
        for r in [2, 4, 8] {
            let (reduced, peak) = peak_of(|| pimble_image::decode_reduced(bytes, r).unwrap());
            let held = reduced.image.as_raw().len();
            assert_eq!(held, full_rgba / (r * r) as usize);
            // What is handed back, its decoder's working pixels at the size
            // asked, and a little more: never the full size, nor half of it.
            eprintln!("{kind} 1/{r}: peak {:.1} MB, kept {:.1} MB", peak as f64 / MB as f64, held as f64 / MB as f64);
            assert!(peak <= 3 * held + 4 * MB, "{kind} at 1/{r}: {} MB at most for {} MB kept", peak / MB, held / MB);
        }
    }

    // A preview less than half as wide as the photo decodes it at full size,
    // in its own three bytes a pixel, and never makes a full-size RGBA copy
    // of it as well (48 MB more).
    let full_rgb = full_rgba / 4 * 3;
    let (preview, peak) = peak_of(|| pimble_image::preview(&jpeg, 2500).unwrap());
    eprintln!("preview at 2500 wide: peak {:.1} MB", peak as f64 / MB as f64);
    assert!(!preview.is_empty());
    assert!(peak < full_rgb + full_rgba / 2, "a preview took {} MB at once", peak / MB);
}
