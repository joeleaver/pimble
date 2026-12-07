//! The threads loading the embedding model leaves behind. A test file of its
//! own, so this process runs nothing else that starts threads while it counts.
//! Needs the model (downloaded on first use) and an ONNX link feature, hence
//! `#[ignore]`:
//!   cargo test -p pimble-search --features onnx-download --test model_threads -- --ignored

#![cfg(feature = "semantic")]

/// Threads of this process, from the kernel's own list.
fn threads() -> usize {
    std::fs::read_dir("/proc/self/task").map(|d| d.count()).unwrap_or(0)
}

/// Loading the model starts a small ONNX pool and no tokenizer pool. Before
/// 2026-12-07 it started half the cores as ONNX threads and the tokenizer's
/// rayon pool started one more per core, all living as long as the process.
/// The thread count catches a larger ONNX pool only on a machine with more
/// than eight cores; the tokenizer's switch is checked everywhere. Run it once
/// the model is downloaded: a first run counts the download's threads too.
#[test]
#[ignore = "downloads all-MiniLM-L6-v2 on first use"]
#[cfg(target_os = "linux")]
fn loading_the_model_starts_few_threads() {
    // The environment would turn the tokenizer's parallelism off on its own;
    // ask for it on, so only `embed::load` can turn it off. Set before any
    // other thread of this test starts.
    std::env::set_var("TOKENIZERS_PARALLELISM", "true");
    let before = threads();
    pimble_search::warmup::warm_embedding_model(pimble_search::embed::MODEL).expect("model loads");
    let started = threads().saturating_sub(before);
    assert!(
        !tokenizers::utils::parallelism::get_parallelism(),
        "the tokenizer may start rayon's global pool"
    );
    assert!(started <= 4, "loading the model started {started} threads");
}
