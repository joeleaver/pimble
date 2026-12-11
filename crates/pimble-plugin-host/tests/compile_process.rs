//! A program that loads plugins compiles them in a child process of itself
//! (`wasmtime_engine::compile_out_of_process`, docs/STARTUP_CONTRACT.md
//! "Compiled plugins are kept"). This test binary is that program: started
//! with `--compile-plugin` it is the compiler, and otherwise it runs the
//! cases below in order (they share the process's compiler setting and its
//! count of modules compiled in it), failing on the first that panics.

mod guest;

use std::path::Path;

use guest::{guest, manifest};
use pimble_plugin_abi::ABI_VERSION;
use pimble_plugin_host::wasmtime_engine::{compile_out_of_process, compiled_in_this_process, load_bytes, set_compiler, COMPILE_ARG, DEFAULT_BUDGET};

fn main() {
    // Started as the compiler, the process ends inside this call.
    compile_out_of_process();
    assert_ne!(std::env::args().nth(1).as_deref(), Some(COMPILE_ARG), "a compiler child never gets past compile_out_of_process");
    let cache = tempfile::tempdir().expect("a temporary directory");
    std::env::set_var("PIMBLE_PLUGIN_CACHE", cache.path());

    a_plugin_is_compiled_by_a_child_and_kept(cache.path());
    a_kept_copy_is_used_without_compiling(cache.path());
    a_module_the_child_refuses_is_refused_with_its_reason(cache.path());
    a_compiler_that_cannot_start_leaves_it_to_this_process(cache.path());
    println!("compile_process: 4 cases passed");
}

fn kept_copies(cache: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(cache)
        .map(|entries| entries.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    names.sort();
    names
}

fn a_plugin_is_compiled_by_a_child_and_kept(cache: &Path) {
    let module = guest(&manifest(ABI_VERSION, "kept"), "", &[]);
    let plugin = load_bytes(Path::new("kept.wasm"), &module, DEFAULT_BUDGET).unwrap_or_else(|r| panic!("the plugin loads: {}", r.sentence));
    assert_eq!(plugin.manifest.id, "kept-test", "the child's copy describes the plugin");
    assert_eq!(compiled_in_this_process(), 0, "nothing was compiled in this process");
    let kept = kept_copies(cache);
    assert_eq!(kept.len(), 1, "the child kept one compiled copy, and nothing temporary: {kept:?}");
    assert!(kept[0].ends_with(".cwasm"), "{kept:?}");
}

fn a_kept_copy_is_used_without_compiling(cache: &Path) {
    // No compiler at all: a module already kept needs none.
    set_compiler(None);
    let before = std::fs::metadata(cache.join(&kept_copies(cache)[0])).and_then(|m| m.modified()).expect("the kept copy");
    let module = guest(&manifest(ABI_VERSION, "kept"), "", &[]);
    let plugin = load_bytes(Path::new("kept.wasm"), &module, DEFAULT_BUDGET).unwrap_or_else(|r| panic!("the plugin loads: {}", r.sentence));
    assert_eq!(plugin.manifest.id, "kept-test");
    assert_eq!(compiled_in_this_process(), 0, "the kept copy was used");
    let after = std::fs::metadata(cache.join(&kept_copies(cache)[0])).and_then(|m| m.modified()).expect("the kept copy");
    assert_eq!(before, after, "the kept copy was not written again");
    compile_out_of_process();
}

fn a_module_the_child_refuses_is_refused_with_its_reason(cache: &Path) {
    let refused = match load_bytes(Path::new("junk.wasm"), b"\0asm but not really", DEFAULT_BUDGET) {
        Ok(_) => panic!("junk is not a plugin"),
        Err(refused) => refused.sentence,
    };
    assert!(refused.starts_with("The plugin junk.wasm is not a WebAssembly module Pimble can run: "), "{refused}");
    assert!(refused.len() > "The plugin junk.wasm is not a WebAssembly module Pimble can run: .".len(), "the child's reason is in it: {refused}");
    assert_eq!(compiled_in_this_process(), 0, "the child's refusal stands; this process did not try again");
    assert_eq!(kept_copies(cache).len(), 1, "nothing was kept for it");
}

fn a_compiler_that_cannot_start_leaves_it_to_this_process(cache: &Path) {
    set_compiler(Some(cache.join("no-such-program")));
    let module = guest(&manifest(ABI_VERSION, "fallback"), "", &[]);
    let plugin = load_bytes(Path::new("fallback.wasm"), &module, DEFAULT_BUDGET).unwrap_or_else(|r| panic!("the plugin loads: {}", r.sentence));
    assert_eq!(plugin.manifest.id, "fallback-test");
    assert_eq!(compiled_in_this_process(), 1, "this process compiled it");
    assert_eq!(kept_copies(cache).len(), 2, "and kept its copy");
}
