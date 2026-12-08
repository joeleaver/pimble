//! The encrypted-store protocol, once: what the vault link
//! (`pimble-server/src/vault_link/`, the desktop's server and the browser's
//! alike) does to a vault store's logs, as pure functions over what it
//! holds (docs/CRYPTO_CONTRACT.md,
//! docs/NODE_DOCUMENT_CONTRACT.md section 5 "Keys", docs/API_CONTRACT.md
//! wave 1). Transport, files, tasks and the documents themselves stay with
//! the callers.
//!
//! - **Keys** ([`DocKeys`]): every document has a data key, stored on the
//!   remote wrapped under each scope key that may read it (the store key,
//!   and each share's). A blob's header names the key it is under, and it is
//!   resolved in this order: the document's data key already unwrapped here;
//!   the document's wraps, opened with a scope key this client holds; a scope
//!   key of that id held directly, which is how a blob from before data keys,
//!   under the store key itself, still reads. A document the remote has never
//!   seen gets a data key from the client that creates it, wrapped under every
//!   scope key it holds that covers the node ([`scope_key_ids`]); those wraps
//!   ride the document's first append and the remote stores the two
//!   together, so no blob is ever there under a key it has no wrap of.
//! - **Snapshots** ([`snapshot_due`]): one rule, one number.
//! - **Echoes** ([`should_apply`]): authorship decides, never a number.
//! - **Reading a fetch** ([`fetched_units`], [`Mark`]): snapshot first, then
//!   updates, and what each one vouches for in the [`VaultCursor`].
//! - **Sizes and parts** (docs/SYNC_LIMITS_CONTRACT.md): a document is
//!   compacted when its log outgrows its snapshot ([`snapshot_due_by`]), and a
//!   snapshot or an append larger than [`PART_BYTES`] goes as parts
//!   ([`seal_parts`]), each its own blob, applied only once every part of its
//!   group is here ([`fetched_units`], [`PartBuffer`]).
//!
//! The scope keys themselves come from wherever the caller keeps them (the
//! desktop's keystore, the page's keyring) through [`ScopeKeys`].

mod blobs;
mod fetch;
mod keys;
mod out_of_step;
mod pictures;
mod reports;
mod snapshots;
#[cfg(test)]
mod test_support;

pub use blobs::*;
pub use fetch::*;
pub use keys::*;
pub use out_of_step::*;
pub use pictures::*;
pub use reports::*;
pub use snapshots::*;
