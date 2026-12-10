//! `pimble_server::memory::tune_allocator` takes effect: set first thing in
//! `main`, it caps glibc's arenas however many threads allocate at once, and
//! a large block is its own mapping (returned when freed) rather than room
//! in an arena. A test binary of its own, with no libtest harness, because
//! libtest's threads would allocate before the test and glibc could then
//! ignore the arena limit.

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn main() {
    use pimble_server::memory::{tune_allocator, ARENA_MAX, MMAP_THRESHOLD};
    use std::sync::{Arc, Barrier};

    // Settings given to the process would win over ours; this test is about ours.
    if std::env::var_os("MALLOC_ARENA_MAX").is_some() || std::env::var("GLIBC_TUNABLES").is_ok_and(|t| t.contains("glibc.malloc.")) {
        println!("allocator_limits: skipped, the environment sets glibc's malloc tunables");
        return;
    }
    tune_allocator();

    // 64 threads allocating at the same moment: with glibc's default (8 per
    // core) they make dozens of arenas on any machine with two or more cores
    // (65 here without the call); on one core the default is 8 already and
    // this check could not tell.
    const THREADS: usize = 64;
    let barrier = Arc::new(Barrier::new(THREADS));
    let threads: Vec<_> = (0..THREADS)
        .map(|_| {
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                let mut kept = Vec::new();
                for i in 0..20_000usize {
                    kept.push(std::hint::black_box(vec![i as u8; 64 + i % 512]));
                    if kept.len() > 64 {
                        kept.swap_remove(i % 64);
                    }
                }
                barrier.wait();
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    let arenas = malloc_info().matches("<heap nr=").count();
    assert!(arenas >= 1, "malloc_info lists no arenas:\n{}", malloc_info());
    assert!(arenas <= ARENA_MAX as usize, "{arenas} arenas, more than ARENA_MAX ({ARENA_MAX})");

    // A block of twice the threshold is a mapping of its own while it lives.
    // SAFETY: mallinfo2 takes no pointers.
    let mapped = || unsafe { libc::mallinfo2() }.hblkhd;
    let before = mapped();
    let block = std::hint::black_box(vec![1u8; 2 * MMAP_THRESHOLD as usize]);
    let during = mapped();
    assert!(during >= before + block.len(), "a {} byte block was not mapped on its own ({before} -> {during} bytes mapped)", block.len());
    drop(block);
    // ...and glibc does not raise the threshold for having freed it: the next
    // one is mapped on its own too (with the default, freeing the first raised
    // the threshold past it and the second came from the heap).
    let again = std::hint::black_box(vec![2u8; 2 * MMAP_THRESHOLD as usize]);
    assert!(mapped() >= before + again.len(), "after freeing a large block, the next one came from the heap");
    drop(again);

    println!("allocator_limits: ok ({arenas} arenas for {THREADS} threads)");
}

/// glibc's `malloc_info` XML: one `<heap nr=...>` per arena.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn malloc_info() -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("malloc_info.xml");
    let c_path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    // SAFETY: a valid C string and mode; the FILE is closed before reading.
    unsafe {
        let file = libc::fopen(c_path.as_ptr(), c"w".as_ptr());
        assert!(!file.is_null(), "open {}", path.display());
        assert_eq!(libc::malloc_info(0, file), 0, "malloc_info failed");
        libc::fclose(file);
    }
    std::fs::read_to_string(&path).unwrap()
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn main() {
    // Only glibc has these limits; elsewhere `tune_allocator` does nothing.
}
