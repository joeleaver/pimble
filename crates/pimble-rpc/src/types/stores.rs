//! Creating, opening, closing and listing stores.

use std::path::PathBuf;

use pimble_core::{NodeId, Store, StoreId, StoreKind};
use serde::{Deserialize, Serialize};

// ============================================================================
// Store Operations
// ============================================================================

/// Request to create a new local store
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateStoreRequest {
    pub path: PathBuf,
    pub name: String,
    /// `plain` (default) or `vault` (docs/CRYPTO_CONTRACT.md).
    #[serde(default)]
    pub kind: StoreKind,
    /// A chosen id, so the accounts service can create the hosted twin of a
    /// local store under the local store's id. Refused if already open here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_id: Option<StoreId>,
}


/// Response after creating a store
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateStoreResponse {
    pub store_id: StoreId,
    pub root_node_id: NodeId,
}

/// Request to open an existing store
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenStoreRequest {
    pub path: PathBuf,
}

/// Response after opening a store
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenStoreResponse {
    pub store: Store,
}

/// Request to close a store. A store whose last changes cannot be written to
/// its folder is not closed: the answer is `-32013 unsaved_changes`
/// ([`crate::unsaved_changes_error`]), and the store stays open as it was.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloseStoreRequest {
    pub store_id: StoreId,
    /// Close it even so, and drop what could not be written. For a person
    /// who was told.
    #[serde(default)]
    pub force: bool,
}

/// Request to write what is not on disk yet (`saveStore`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveStoreRequest {
    pub store_id: StoreId,
}

/// What is still not on disk after a `saveStore`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SaveStoreResponse {
    /// The nodes whose latest edits no file holds yet.
    pub unsaved: Vec<pimble_core::NodeId>,
    /// Why, in the first failure's words; `None` when everything was saved.
    pub reason: Option<String>,
}

/// Request to list all open stores
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListStoresRequest {}

/// Response with list of open stores
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListStoresResponse {
    pub stores: Vec<Store>,
}
