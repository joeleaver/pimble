//! Pimble Store - Storage abstraction for local and remote stores
//!
//! This crate provides:
//! - Local file-based store implementation
//! - Store management (create, open, close)
//! - Node persistence using yrs CRDT documents

pub mod blobs;
pub mod error;
pub mod local;
pub mod manager;
pub mod registry;
pub mod sync_state;
pub mod vault;
// The folder watch (`notify`) is the desktop's only (docs/ONE_CODEBASE_CONTRACT.md seam B).
#[cfg(not(target_arch = "wasm32"))]
pub mod watch;

/// How many bytes of node document files a server keeps decoded beside what
/// is pinned (open or dirty), across all its stores
/// (docs/DOCS_AT_REST_CONTRACT.md section 9). A constant, not a setting.
pub const DOC_BUDGET: u64 = 2 * 1024 * 1024;

/// The budget a store or a manager starts with: [`DOC_BUDGET`], or in tests
/// built with the `test-budget` feature `PIMBLE_TEST_DOC_BUDGET` (bytes, or
/// `unlimited`; zero when unset, so every clean document nobody has open goes
/// to rest after every write: section 10).
pub fn initial_doc_budget() -> u64 {
    #[cfg(any(test, feature = "test-budget"))]
    {
        match std::env::var("PIMBLE_TEST_DOC_BUDGET").ok().as_deref().map(str::trim) {
            None | Some("") => 0,
            Some("unlimited") => u64::MAX,
            Some(bytes) => bytes.parse().unwrap_or_else(|_| panic!("PIMBLE_TEST_DOC_BUDGET is bytes or `unlimited`, not {bytes:?}")),
        }
    }
    #[cfg(not(any(test, feature = "test-budget")))]
    {
        DOC_BUDGET
    }
}

pub use blobs::*;
pub use error::*;
pub use local::*;
pub use manager::*;
pub use registry::*;
pub use vault::*;
#[cfg(not(target_arch = "wasm32"))]
pub use watch::{watch_folder, FolderWatch};
