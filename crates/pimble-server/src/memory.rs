//! Keeping the allocator's slack small (docs/DRAWING_CONTRACT.md "Large
//! canvases", "Memory").
//!
//! Two things, both for glibc on Linux; elsewhere (Windows, macOS, musl)
//! they do nothing, since only glibc's malloc keeps freed room the ways
//! described here:
//!
//! - [`tune_allocator`], once, first thing in `main`: at most
//!   [`ARENA_MAX`] arenas (glibc's default is 8 per core, and the desktop app,
//!   with ~60 threads, made about 100, each keeping its own free room), and a
//!   fixed mmap threshold. glibc's own threshold grows to the size of every
//!   large block freed, up to 32 MB, so a large canvas's copies, an encoded
//!   picture or a whole-area render ended up in the heap and stayed there as
//!   free room; with it fixed, such blocks are their own mappings and go back
//!   to the system when freed.
//! - [`spawn_memory_trimmer`]: `malloc_trim` on a timer, which hands back
//!   free pages inside the arenas (a 15 MB document is encoded, decoded and
//!   copied several times per write; a `pimble-mcp` holding 77 MB of live
//!   data sat at 530 MB before it).
//!
//! Measured on the desktop app with copies of three real stores and their
//! search indexes, RssAnon + VmSwap: 466-541 MB at idle and
//! 610-655 MB after a search load, an index rebuild and a note with two
//! photos, with glibc's defaults; about 430 and 458 MB with these settings,
//! with search throughput and typing latency unchanged (the pull request
//! that added this has the numbers).

use std::time::Duration;

/// The most malloc arenas a process makes. Fewer arenas mean less free room
/// kept per arena; 2 and 4 cost a quarter of the search throughput under
/// eight clients searching at once, 8 cost none.
pub const ARENA_MAX: i32 = 8;

/// Blocks at least this large are mapped on their own and unmapped when
/// freed, rather than carved from (and freed back into) an arena. Setting it
/// also stops glibc raising it as large blocks are freed. 256 KiB measured
/// the same footprint; 1 MiB maps and unmaps less often.
pub const MMAP_THRESHOLD: i32 = 1024 * 1024;

/// Free room at the top of a heap beyond this goes back to the system when
/// a block is freed. Setting the mmap threshold fixes glibc's trim threshold
/// too (at its default, 128 KiB); this is the value measured.
pub const TRIM_THRESHOLD: i32 = 1024 * 1024;

/// Set the allocator's limits ([`ARENA_MAX`], [`MMAP_THRESHOLD`],
/// [`TRIM_THRESHOLD`]). Call it first thing in `main`, before any other
/// thread exists: once a process has more than a few arenas, glibc settles
/// how many it may make and ignores a later limit. (So a binary with
/// `#[tokio::main]` must build its runtime after calling this.)
///
/// `MALLOC_ARENA_MAX`, or any `glibc.malloc` tunable in `GLIBC_TUNABLES`,
/// turns all three settings off, so that someone measuring other settings
/// gets exactly theirs. glibc's older `MALLOC_*_THRESHOLD_` variables are
/// not looked at: ours replace them.
pub fn tune_allocator() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let given = std::env::var_os("MALLOC_ARENA_MAX").is_some()
            || std::env::var("GLIBC_TUNABLES").is_ok_and(|t| t.contains("glibc.malloc."));
        if given {
            return;
        }
        // SAFETY: `mallopt` takes no pointers; called before other threads
        // allocate, as glibc requires for the arena limit to take.
        unsafe {
            libc::mallopt(libc::M_ARENA_MAX, ARENA_MAX);
            libc::mallopt(libc::M_MMAP_THRESHOLD, MMAP_THRESHOLD);
            libc::mallopt(libc::M_TRIM_THRESHOLD, TRIM_THRESHOLD);
        }
    }
}

/// Hand the allocator's free pages back to the system, where that is
/// possible (glibc on Linux).
pub fn release_free_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: `malloc_trim` takes no pointers and is safe to call from any
    // thread at any time.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// [`release_free_memory`] every `every`, on a thread of its own, for the
/// life of the process.
pub fn spawn_memory_trimmer(every: Duration) {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let _ = std::thread::Builder::new().name("memory-trim".into()).spawn(move || loop {
            std::thread::sleep(every);
            release_free_memory();
        });
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    let _ = every;
}
