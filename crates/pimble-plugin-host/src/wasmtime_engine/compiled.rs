//! Compiled plugins: the copies kept between runs, and the process that
//! compiles them (docs/STARTUP_CONTRACT.md, "Compiled plugins are kept";
//! docs/EFFICIENCY_STUDY.md, "Startup, measured").
//!
//! wasmtime's compiler is the costliest thing a desktop start can run. One
//! of the bundled viewers (an 8 MB module) takes about 125 MB while it
//! compiles, and compiling the three of them in the app's own process left
//! about 80 MB of the compiler's threads' memory behind for as long as the app
//! ran, besides the compiled code itself (about 20 MB a module, in anonymous
//! memory). So a program that loads plugins compiles them in a child process
//! of itself ([`compile_out_of_process`]): the child writes the compiled copy
//! into the cache and exits, and the program maps that file, whose pages the
//! system can share and drop like any file's.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use wasmtime::Module;

use super::engine;

/// The argument that starts a program as a plugin compiler: `<program>
/// --compile-plugin <out>` reads a module on stdin and writes its compiled
/// copy to `<out>`.
pub const COMPILE_ARG: &str = "--compile-plugin";

/// The compiler's exit status for a module wasmtime cannot compile; its
/// stderr is the reason. `EX_DATAERR` from sysexits, not 2, which argument
/// parsers use for a usage error.
const REFUSED: i32 = 65;

/// Numbers each in-process write of a compiled copy, so two threads
/// compiling the same module never share a temporary file.
static WRITES: AtomicUsize = AtomicUsize::new(0);

/// The program to compile with, when this process compiles in a child.
static COMPILER: Mutex<Option<PathBuf>> = Mutex::new(None);

/// How many modules this process compiled itself.
static COMPILED_HERE: AtomicUsize = AtomicUsize::new(0);

/// Call first thing in `main` of a program that loads plugins (the desktop
/// app, `pimble-mcp`). Started as a compiler (with [`COMPILE_ARG`]), the
/// process compiles the module on its stdin and exits here. Otherwise, from
/// now on, the plugins this process loads are compiled by a child process of
/// this same program, which has the same engine.
pub fn compile_out_of_process() {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|a| a == COMPILE_ARG) {
        let status = match args.next() {
            Some(out) => serve(Path::new(&out)),
            None => {
                eprintln!("{COMPILE_ARG} needs the path to write the compiled module to");
                64
            }
        };
        std::process::exit(status);
    }
    set_compiler(running_program());
}

/// Compile with `program` (`None`: in this process). For tests; a program
/// calls [`compile_out_of_process`].
#[doc(hidden)]
pub fn set_compiler(program: Option<PathBuf>) {
    *COMPILER.lock().unwrap_or_else(|e| e.into_inner()) = program;
}

/// How many modules this process compiled itself rather than in a child
/// (the log says when one is; tests read it).
pub fn compiled_in_this_process() -> usize {
    COMPILED_HERE.load(Ordering::Relaxed)
}

/// The program this process runs, as a path a child can be started from. On
/// Linux, `/proc/self/exe`, which stays this exact program after an update
/// replaces the file it was started from (a newer program could have another
/// wasmtime, whose compiled copies this one cannot read).
fn running_program() -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let proc = PathBuf::from("/proc/self/exe");
        if proc.exists() {
            return Some(proc);
        }
    }
    std::env::current_exe().ok()
}

/// The compiler's side: the module on stdin, compiled, written to `out`
/// through a temporary file beside it. Returns the exit status.
fn serve(out: &Path) -> i32 {
    let mut bytes = Vec::new();
    if let Err(e) = std::io::stdin().read_to_end(&mut bytes) {
        eprintln!("the module could not be read: {e}");
        return 74;
    }
    let compiled = match engine().precompile_module(&bytes) {
        Ok(compiled) => compiled,
        Err(e) => {
            eprintln!("{}", super::first_line(&e));
            return REFUSED;
        }
    };
    let tmp = out.with_extension(format!("tmp{}", std::process::id()));
    let written = std::fs::write(&tmp, compiled).and_then(|_| std::fs::rename(&tmp, out));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        eprintln!("{} could not be written: {e}", out.display());
        return 73;
    }
    0
}

/// What compiling in a child came to, when it did not write the copy.
enum ChildFailed {
    /// wasmtime refused the module; the reason.
    Refused(String),
    /// The child did not run or did not finish; why, for the log.
    Broke(String),
}

/// Compile `bytes` into `out` in a child process of `program`.
fn compile_in_child(program: &Path, bytes: &[u8], out: &Path) -> Result<(), ChildFailed> {
    let mut command = Command::new(program);
    command.arg(COMPILE_ARG).arg(out).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: a compiler started by a windowed program shows no console.
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn().map_err(|e| ChildFailed::Broke(format!("it could not be started: {e}")))?;
    // The child reads all of stdin before it writes anything, so writing the
    // whole module first cannot block on its stderr.
    let sent = child.stdin.take().map(|mut stdin| stdin.write_all(bytes));
    let output = child.wait_with_output().map_err(|e| ChildFailed::Broke(format!("it could not be waited for: {e}")))?;
    let said = String::from_utf8_lossy(&output.stderr).lines().next().unwrap_or_default().to_string();
    match output.status.code() {
        Some(0) => Ok(()),
        Some(REFUSED) => Err(ChildFailed::Refused(said)),
        _ => match sent {
            Some(Err(e)) => Err(ChildFailed::Broke(format!("the module could not be handed to it: {e}"))),
            _ => Err(ChildFailed::Broke(format!("it ended with {} ({said})", output.status))),
        },
    }
}

/// Where compiled plugins are kept between runs: `<cache dir>/pimble/plugins/`.
fn compiled_cache_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("PIMBLE_PLUGIN_CACHE") {
        return Some(PathBuf::from(dir));
    }
    dirs::cache_dir().map(|d| d.join("pimble").join("plugins"))
}

/// The compiled copy at `path`, if there is a usable one.
fn kept(path: &Path) -> Option<Module> {
    if !path.exists() {
        return None;
    }
    // SAFETY: the file is one this program (or its compiler child, the same
    // program) wrote for an engine of the same compatibility hash, in the
    // user's own cache directory; wasmtime checks its header and version.
    match unsafe { Module::deserialize_file(engine(), path) } {
        Ok(module) => Some(module),
        Err(e) => {
            tracing::info!("plugins: the compiled copy {} was not usable ({e}); compiling again", path.display());
            None
        }
    }
}

/// `bytes` compiled for the one engine, from the cache when this exact module
/// was compiled by this exact wasmtime before (docs/STARTUP_CONTRACT.md:
/// compiling the three bundled viewers took about 8 s of a start on a busy
/// machine, 2026-11-20). The cache is keyed by the module's SHA-256 and the
/// engine's compatibility hash, written atomically, and lives in this user's
/// own cache directory; anything unreadable there is compiled again. A module
/// not in the cache is compiled by a child process when this process asked
/// for that ([`compile_out_of_process`]), and in this process otherwise, or
/// when the child could not do it.
pub(super) fn compiled(bytes: &[u8]) -> wasmtime::Result<Module> {
    use sha2::{Digest, Sha256};
    use std::hash::{Hash, Hasher};
    let Some(dir) = compiled_cache_dir() else { return compile_here(bytes, None) };
    let digest = Sha256::digest(bytes);
    let mut compat = std::collections::hash_map::DefaultHasher::new();
    engine().precompile_compatibility_hash().hash(&mut compat);
    let name: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
    let path = dir.join(format!("{name}-{:016x}.cwasm", compat.finish()));
    if let Some(module) = kept(&path) {
        return Ok(module);
    }
    let program = COMPILER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(program) = program {
        let started = std::time::Instant::now();
        let made = std::fs::create_dir_all(&dir).map_err(|e| ChildFailed::Broke(format!("{} could not be made: {e}", dir.display())));
        match made.and_then(|_| compile_in_child(&program, bytes, &path)) {
            Ok(()) => {
                if let Some(module) = kept(&path) {
                    tracing::info!("plugins: compiled a module in {:.1}s, in a process of its own", started.elapsed().as_secs_f64());
                    return Ok(module);
                }
            }
            Err(ChildFailed::Refused(reason)) => return Err(wasmtime::Error::msg(reason)),
            Err(ChildFailed::Broke(why)) => tracing::warn!("plugins: the compiler process failed ({why}); compiling in this one"),
        }
    }
    compile_here(bytes, Some(&path))
}

/// Compile in this process, keeping the copy at `path` when given and
/// running from that copy (its code in file pages rather than this
/// process's own memory) when it was written.
fn compile_here(bytes: &[u8], path: Option<&Path>) -> wasmtime::Result<Module> {
    let started = std::time::Instant::now();
    COMPILED_HERE.fetch_add(1, Ordering::Relaxed);
    let module = Module::new(engine(), bytes)?;
    tracing::info!("plugins: compiled a module in {:.1}s", started.elapsed().as_secs_f64());
    let Some(path) = path else { return Ok(module) };
    let Ok(serialized) = module.serialize() else { return Ok(module) };
    let write = WRITES.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp{}-{write}", std::process::id()));
    let written = path.parent().is_some_and(|dir| std::fs::create_dir_all(dir).is_ok())
        && std::fs::write(&tmp, serialized).is_ok()
        && std::fs::rename(&tmp, path).is_ok();
    let _ = std::fs::remove_file(&tmp);
    Ok(written.then(|| kept(path)).flatten().unwrap_or(module))
}
