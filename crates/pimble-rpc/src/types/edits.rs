//! Edits of node documents and the stateless reconcile (`applyEdit`,
//! `syncNodes`).

use pimble_core::{NodeId, StoreId};
use serde::{Deserialize, Serialize};

// ============================================================================
// Edit Operations (collaborative editing)
// ============================================================================

/// A document editing operation, carrying a yrs v1 update (base64-encoded)
/// to a node's document: an editor's delta, a reconciliation diff, a tree
/// operation's transaction, or a whole snapshot (docs/NODE_DOCUMENT_CONTRACT.md
/// section 4: one shape for content and structure alike). Applied on any
/// client or on the server by merging.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum EditOperation {
    IncrementalChanges { changes: String },
}

/// Request to apply an edit operation to a node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyEditRequest {
    pub store_id: StoreId,
    pub node_id: NodeId,
    pub client_id: String,
    pub operation: EditOperation,
    /// The format of the store the update came from, when the sender relays
    /// it (a link: its store's gate format as it sends,
    /// docs/FORMAT_GATE_CONTRACT.md section 3). The store rises to it, and
    /// never below the connection's `writes`, before the update is
    /// announced. Absent: the update is the sender's own, in its `writes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<u32>,
}

/// Response after applying an edit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyEditResponse {}


// ============================================================================
// Sync Operations
// ============================================================================

/// The most documents one `syncNodes` request may name. The server refuses
/// more; `PimbleClient::sync_nodes` splits a longer list.
pub const MAX_SYNC_NODE_CONTENTS: usize = 100;

/// The most bytes of diffs `PimbleClient::sync_nodes` asks one `syncNodes`
/// answer to carry ([`SyncNodesRequest::max_bytes`]); a document larger
/// than this still comes, alone.
pub const SYNC_ANSWER_BYTES: u64 = 8 * 1024 * 1024;

/// One node's state vector in a [`SyncNodesRequest`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeStateVector {
    pub node_id: NodeId,
    /// Base64-encoded yrs v1 state vector
    pub state_vector: String,
}

/// One node's answer in a [`SyncNodesResponse`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeContentDiff {
    pub node_id: NodeId,
    /// Base64-encoded yrs v1 update: everything the server has that the
    /// client's state vector lacked. Never literally empty: a yrs diff
    /// carries the whole delete set even when the client is up to date, so
    /// only a merge can tell (docs/history/HARDENING_CONTRACT.md decision 7).
    pub diff: String,
    /// The server's own state vector (base64-encoded yrs v1), for the client
    /// to compute what it should send next.
    pub state_vector: String,
}

/// Sync whole node documents (structure and content together,
/// docs/NODE_DOCUMENT_CONTRACT.md section 4). Stateless: for each named node
/// the caller sends its yrs state vector and the server answers with
/// everything it has beyond it; with `list_unknown` the server also names
/// every document of the store the caller did not name, so a fresh replica
/// learns what to ask for next (it then names those with empty state
/// vectors, at most [`MAX_SYNC_NODE_CONTENTS`] per call). No per-client
/// state on the server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncNodesRequest {
    pub store_id: StoreId,
    pub nodes: Vec<NodeStateVector>,
    #[serde(default)]
    pub list_unknown: bool,
    /// The most bytes of (base64) diffs the caller wants in this answer.
    /// The server answers the named documents in order until the next one
    /// would pass it (always at least one) and lists the rest in
    /// [`SyncNodesResponse::deferred`], for the caller to name again. Left
    /// out (an older client), every named document is answered. Stateless:
    /// the server keeps nothing between the two calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

/// One entry per requested node the server has, in request order (a node the
/// server does not have is left out), plus the ids it has that were not asked
/// about when `list_unknown` was set. Tombstoned documents are included: a
/// deletion is part of the document.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncNodesResponse {
    pub nodes: Vec<NodeContentDiff>,
    #[serde(default)]
    pub unknown_ids: Vec<NodeId>,
    /// Named documents left out of this answer because of
    /// [`SyncNodesRequest::max_bytes`], in request order: ask again for
    /// them (with the same state vectors). Never set when `max_bytes` was
    /// not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deferred: Vec<NodeId>,
    /// The store's gate format once the diffs were read
    /// (docs/FORMAT_GATE_CONTRACT.md section 3): every diff is of at most
    /// that format, and a replica merging them rises to it first. Absent
    /// from a server from before the format travelled with the bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<u32>,
}
