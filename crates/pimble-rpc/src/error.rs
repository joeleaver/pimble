//! Error types for pimble-rpc

use thiserror::Error;

#[derive(Error, Debug)]
pub enum RpcError {
    #[error("Method not found: {0}")]
    MethodNotFound(String),

    #[error("Invalid params: {0}")]
    InvalidParams(String),

    #[error("Internal error: {0}")]
    Internal(String),

    #[error("Store error: {0}")]
    Store(String),

    #[error("Node error: {0}")]
    Node(String),

    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    /// The store's search index is still building (e.g. a backfilling
    /// fulltext or vector index); `done`/`total` report progress so the UI
    /// can say so instead of treating this as a generic failure.
    #[error("Search index is still building ({done}/{total})")]
    IndexBuilding { done: usize, total: usize },

    /// The connection's principal is authenticated but not authorized for
    /// the store (or the server-only operation) the request named
    /// (docs/CLOUD_CONTRACT.md "B: pimble-server" item 5).
    #[error("Forbidden: {0}")]
    Forbidden(String),

    /// The store is a vault (docs/CRYPTO_CONTRACT.md): only the vault RPCs apply.
    #[error("Encrypted store: {0}")]
    EncryptedStore(String),

    /// A vault document's log is at its limit; a snapshot must be uploaded
    /// before more updates are appended.
    #[error("Snapshot required: {0}")]
    SnapshotRequired(String),

    /// `cloudSignIn` refused because the account's address is not verified
    /// yet (the password matched). The message is the sentence a person
    /// reads; the code lets a sign-in page offer to send the link again.
    #[error("{0}")]
    EmailUnverified(String),

    /// The store holds documents of a newer format than the connection's
    /// build reads (docs/FORMAT_GATE_CONTRACT.md section 4). Answered with
    /// [`update_required_error`], which carries the numbers as data.
    #[error("{}", UPDATE_REQUIRED_MESSAGE)]
    UpdateRequired,

    /// A store, or a server, was not closed because changes in it could not
    /// be written to disk. Answered with [`unsaved_changes_error`], which
    /// carries the stores as data.
    #[error("{0}")]
    UnsavedChanges(String),
}

/// The JSON-RPC code of an [`RpcError::UpdateRequired`] refusal.
pub const UPDATE_REQUIRED_CODE: i32 = -32012;

/// Its message, a whole sentence for logs and for apps that show a
/// server's message as it is.
pub const UPDATE_REQUIRED_MESSAGE: &str = "This store has changes from a newer Pimble. Update Pimble to keep working on it.";

/// What an [`RpcError::UpdateRequired`] refusal carries as its data: the
/// store, its format, and what the connection said it reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UpdateRequiredData {
    pub store_id: pimble_core::StoreId,
    pub format: u32,
    pub reads: u32,
}

/// The refusal of a connection whose build reads only up to `reads` the
/// store `store_id` of format `format`: `-32012 update_required`.
pub fn update_required_error(store_id: pimble_core::StoreId, format: u32, reads: u32) -> jsonrpsee::types::ErrorObjectOwned {
    jsonrpsee::types::ErrorObjectOwned::owned(UPDATE_REQUIRED_CODE, UPDATE_REQUIRED_MESSAGE, Some(UpdateRequiredData { store_id, format, reads }))
}

/// The JSON-RPC code of an [`RpcError::UnsavedChanges`] refusal.
pub const UNSAVED_CHANGES_CODE: i32 = -32013;

/// What an [`RpcError::UnsavedChanges`] refusal carries as its data: the
/// stores with changes on no disk. They are open and keep them.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UnsavedChangesData {
    pub stores: Vec<pimble_core::UnsavedStore>,
}

/// The refusal to close something that still holds changes on no disk:
/// `-32013 unsaved_changes`. `then` ends the message: what to do about it.
pub fn unsaved_changes_error(stores: Vec<pimble_core::UnsavedStore>, then: &str) -> jsonrpsee::types::ErrorObjectOwned {
    let mut message: Vec<String> = stores.iter().map(|store| store.sentence()).collect();
    message.push(then.to_string());
    let error = RpcError::UnsavedChanges(message.join(" "));
    jsonrpsee::types::ErrorObjectOwned::owned(error.code(), error.to_string(), Some(UnsavedChangesData { stores }))
}

impl RpcError {
    pub fn code(&self) -> i32 {
        match self {
            RpcError::MethodNotFound(_) => -32601,
            RpcError::InvalidParams(_) => -32602,
            RpcError::Internal(_) => -32603,
            RpcError::Store(_) => -32001,
            RpcError::Node(_) => -32002,
            RpcError::Serialization(_) => -32700,
            RpcError::IndexBuilding { .. } => -32010,
            RpcError::Forbidden(_) => -32004,
            RpcError::EncryptedStore(_) => -32005,
            RpcError::SnapshotRequired(_) => -32006,
            RpcError::EmailUnverified(_) => -32011,
            RpcError::UpdateRequired => UPDATE_REQUIRED_CODE,
            RpcError::UnsavedChanges(_) => UNSAVED_CHANGES_CODE,
        }
    }
}

impl From<RpcError> for jsonrpsee::types::ErrorObjectOwned {
    /// The error as a JSON-RPC error object: its code and its sentence.
    fn from(e: RpcError) -> Self {
        jsonrpsee::types::ErrorObjectOwned::owned(e.code(), e.to_string(), None::<()>)
    }
}

pub type Result<T> = std::result::Result<T, RpcError>;
