//! What compiling one plugin costs (docs/EFFICIENCY_STUDY.md, "Smaller
//! plugins"): the module given is compiled as the app's compiler process
//! compiles it (`Engine::precompile_module` with the app's own engine
//! configuration, its allocator tuned as theirs is), and the time, this process's peak resident memory and
//! the compiled copy's size are printed with the module's shape. Run one
//! module per process, since the peak is the process's own.
//!
//! ```text
//! cargo run --release -p pimble-plugin-host --features wasm-host --example compile_cost -- [--serial] a.wasm
//! ```
//!
//! `--serial` compiles on one thread (`parallel_compilation(false)`), the
//! figure the study compares modules by: the parallel compile's peak depends
//! on how many threads the machine has.

use std::time::Instant;

use pimble_plugin_host::wasmtime_engine::config;

/// `VmHWM` and `VmRSS` in MB.
fn memory() -> (f64, f64) {
    let st = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mb = |key: &str| {
        st.lines()
            .find(|l| l.starts_with(key))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|kb| kb.parse::<f64>().ok())
            .map(|kb| kb / 1024.0)
            .unwrap_or(0.0)
    };
    (mb("VmHWM:"), mb("VmRSS:"))
}

fn main() {
    // As the app and its compiler process do, before any other thread.
    pimble_server::memory::tune_allocator();
    let mut serial = false;
    let mut file = None;
    for arg in std::env::args_os().skip(1) {
        if arg == "--serial" {
            serial = true;
        } else {
            file = Some(arg);
        }
    }
    let Some(file) = file else {
        eprintln!("usage: compile_cost [--serial] <module.wasm>");
        std::process::exit(64);
    };
    let bytes = std::fs::read(&file).expect("the module reads");
    let functions = defined_functions(&bytes);
    let mut config = config();
    if serial {
        config.parallel_compilation(false);
    }
    let engine = wasmtime::Engine::new(&config).expect("the engine starts");
    let (_, before) = memory();
    let started = Instant::now();
    let compiled = engine.precompile_module(&bytes).expect("the module compiles");
    let took = started.elapsed();
    let (peak, _) = memory();
    println!(
        "{}: {:.2} MB, {functions} functions; compiled in {:.2} s{}, peak {:.1} MB ({:.1} MB over the {:.1} MB before), compiled copy {:.2} MB",
        std::path::Path::new(&file).file_name().unwrap_or_default().to_string_lossy(),
        bytes.len() as f64 / 1048576.0,
        took.as_secs_f64(),
        if serial { " on one thread" } else { "" },
        peak,
        peak - before,
        before,
        compiled.len() as f64 / 1048576.0,
    );
}

/// How many functions the module defines: the count of its code section,
/// read from the section headers (a LEB128 size, then the count).
fn defined_functions(bytes: &[u8]) -> u32 {
    fn leb(bytes: &[u8], at: &mut usize) -> u32 {
        let (mut value, mut shift) = (0u32, 0);
        loop {
            let byte = bytes[*at];
            *at += 1;
            value |= u32::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return value;
            }
            shift += 7;
        }
    }
    let mut at = 8;
    while at < bytes.len() {
        let id = bytes[at];
        at += 1;
        let size = leb(bytes, &mut at) as usize;
        if id == 10 {
            let mut inner = at;
            return leb(bytes, &mut inner);
        }
        at += size;
    }
    0
}
