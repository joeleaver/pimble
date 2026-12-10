//! What loading plugins costs in resident memory (docs/EFFICIENCY_STUDY.md,
//! "Startup, measured"): each file given is loaded as the app loads one, with
//! an empty compiled cache (`PIMBLE_PLUGIN_CACHE` set to a fresh directory)
//! and then again from that cache, printing the process's resident memory
//! after each step.
//!
//! ```text
//! cargo run --release -p pimble-plugin-host --features wasm-host --example compile_memory -- a.wasm b.wasm
//! ```

use std::path::PathBuf;
use std::time::Instant;

use pimble_plugin_host::wasmtime_engine::{load_file, DEFAULT_BUDGET};

fn status() -> String {
    let st = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mb = |key: &str| {
        st.lines()
            .find(|l| l.starts_with(key))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|kb| kb.parse::<f64>().ok())
            .map(|kb| kb / 1024.0)
            .unwrap_or(0.0)
    };
    format!("anon {:6.1} MB  file {:6.1} MB  peak {:6.1} MB", mb("RssAnon:"), mb("RssFile:"), mb("VmHWM:"))
}

fn main() {
    pimble_server::memory::tune_allocator();
    let files: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let cache = tempfile::tempdir().expect("a temporary directory");
    std::env::set_var("PIMBLE_PLUGIN_CACHE", cache.path());
    println!("{:<34} {}", "start", status());
    for round in ["compiled", "from the cache"] {
        let mut held = Vec::new();
        for file in &files {
            let started = Instant::now();
            let loaded = load_file(file, DEFAULT_BUDGET);
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            let what = format!("{round}: {name} ({:.1}s)", started.elapsed().as_secs_f64());
            println!("{what:<34} {}{}", status(), if loaded.is_ok() { "" } else { "  (refused)" });
            held.push(loaded);
        }
        pimble_server::memory::release_free_memory();
        println!("{:<34} {}", format!("{round}: held, trimmed"), status());
        drop(held);
        pimble_server::memory::release_free_memory();
        println!("{:<34} {}", format!("{round}: dropped, trimmed"), status());
    }
}
