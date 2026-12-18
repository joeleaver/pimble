//! Error types for pimble-store

use std::path::PathBuf;

use pimble_core::{NodeId, StoreId};
use thiserror::Error;

#[derive(Error, Debug)]
pub enum StoreError {
    #[error("Store not found: {0}")]
    StoreNotFound(StoreId),

    /// A manifest version older than this crate migrates
    /// (docs/NODE_DOCUMENT_CONTRACT.md section 3: version 3 is migrated at
    /// open, versions 4 and 5 are current).
    #[error(
        "Store at {path:?} predates the formats this version reads (found manifest version {version}, expected 3, 4 or 5) and must be re-imported"
    )]
    UnsupportedFormat { path: PathBuf, version: u32 },

    /// A manifest written by a newer Pimble than this build reads
    /// (docs/FORMAT_GATE_CONTRACT.md section 3): its version, or its
    /// documents' format, is above what this build reads. Nothing was
    /// touched.
    #[error("This store was written by a newer Pimble. Update Pimble to open it.")]
    WrittenByNewer { path: PathBuf, version: u32, format: u32 },

    #[error("Node not found: {0}")]
    NodeNotFound(NodeId),

    #[error("Store already exists at path: {0}")]
    StoreExists(String),

    #[error("Invalid store path: {0}")]
    InvalidPath(String),

    #[error("Store not open: {0}")]
    NotOpen(StoreId),

    #[error("Invalid operation: {0}")]
    InvalidOperation(String),

    #[error("Mount cycle detected: {chain:?}")]
    MountCycle { chain: Vec<(StoreId, NodeId)> },

    #[error("Mount depth exceeded: {depth} (max 16)")]
    MountDepthExceeded { depth: usize },

    #[error("Mount source store unavailable: {store_id}")]
    MountSourceUnavailable { store_id: StoreId },

    #[error("Node {node_id} is a mount point and has no children of its own; create under the mount's source instead")]
    MountHasNoChildren { node_id: NodeId },

    /// Nothing goes inside an internal node (docs/THEMES_CONTRACT.md
    /// section 3.1a): the sentence the clients refuse it with.
    #[error("{}", kind.holds_nothing())]
    InsideInternal { kind: pimble_core::internal::InternalKind },

    /// A vault blob (docs/CRYPTO_CONTRACT.md) exceeds the per-blob limit.
    #[error("Vault blob of {size} bytes exceeds the vault's per-blob limit")]
    VaultBlobTooLarge { size: usize },

    /// A vault document's log would exceed its limit; the caller must upload a
    /// snapshot (`vaultSnapshot`) before appending more.
    #[error("Vault document log is at its size limit; a snapshot is required before more updates can be appended")]
    VaultSnapshotRequired,

    /// A picture the store will not keep (docs/IMAGES_CONTRACT.md): too
    /// large, not an accepted image type, or not the type it says. The whole
    /// message is the sentence a person reads.
    #[error("{0}")]
    BlobRefused(String),

    /// A document the store holds at rest whose file is gone or does not
    /// load (docs/DOCS_AT_REST_CONTRACT.md section 4): the store never stands
    /// in an empty document for it.
    #[error("Store {store_id}: document {node_id} is held but its file {reason}")]
    DocumentUnreadable { store_id: StoreId, node_id: NodeId, reason: String },

    /// A store whose changes could not all be written: they are in memory,
    /// the store is open, and the message is why, in plain words.
    #[error("{}", .0.reason)]
    Unsaved(Box<pimble_core::UnsavedStore>),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("CRDT error: {0}")]
    Crdt(#[from] pimble_crdt::CrdtError),

    #[error("Core error: {0}")]
    Core(#[from] pimble_core::CoreError),
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// What every [`StoreError::DocumentUnreadable`] message says, for a caller
/// that has the error only as text (an RPC error, another server's): one
/// document's trouble, never the whole store's.
pub const DOCUMENT_UNREADABLE: &str = "is held but its file";

impl StoreError {
    /// Whether `message` (an error as text) is a [`StoreError::DocumentUnreadable`].
    pub fn is_unreadable_message(message: &str) -> bool {
        message.contains(DOCUMENT_UNREADABLE)
    }
}

impl From<pimble_crdt::MoveRefused> for StoreError {
    /// A move refused before anything was touched (`Tree::check_move`): a
    /// node that is not there is the `NodeNotFound` it always was, the rest
    /// the invalid operations they are.
    fn from(refused: pimble_crdt::MoveRefused) -> Self {
        match refused {
            pimble_crdt::MoveRefused::NotFound(id) => StoreError::NodeNotFound(id),
            other => StoreError::InvalidOperation(other.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreadable_document_says_so_in_its_message() {
        let e = StoreError::DocumentUnreadable { store_id: StoreId::new(), node_id: NodeId::new(), reason: "could not be read: gone".into() };
        assert!(StoreError::is_unreadable_message(&e.to_string()));
        assert!(!StoreError::is_unreadable_message(&StoreError::NodeNotFound(NodeId::new()).to_string()));
    }
}
