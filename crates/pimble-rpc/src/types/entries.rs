//! Listing a store's structure as entries (docs/STRUCTURE_INDEX_CONTRACT.md
//! section 7): what a node is without its document, read from the server's
//! structure index, so a listing never encodes a document.

use pimble_core::{EntryVersion, NodeEntry, NodeId, StoreId};
use serde::{Deserialize, Serialize};

/// `listEntries`: a node's live children, in stored order, through a mount
/// to its source exactly as `getChildren` answers them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListEntriesRequest {
    pub store_id: StoreId,
    pub node_id: NodeId,
}

/// The most nodes one `getEntries` request may name. The server refuses
/// more with a sentence saying so; one answer is one state of the store
/// (its `as_of`), so a longer list is not split into several answers
/// behind the caller's back: a caller with more asks `allEntries`, or asks
/// in parts and treats each answer as its own state.
pub const MAX_GET_ENTRIES: usize = 10_000;

/// `getEntries`: the named nodes the caller may read; a tombstone only with
/// `include_deleted`. At most [`MAX_GET_ENTRIES`] of them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetEntriesRequest {
    pub store_id: StoreId,
    pub node_ids: Vec<NodeId>,
    #[serde(default)]
    pub include_deleted: bool,
}

/// `allEntries`: every node the caller may read, tombstones included.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AllEntriesRequest {
    pub store_id: StoreId,
}

/// What `listEntries`, `getEntries` and `allEntries` answer. The entries,
/// their judgements and `as_of` were read together, in one state of the
/// store (docs/STRUCTURE_INDEX_FRESHNESS.md): two answers with the same
/// `as_of` saw the same state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntriesResponse {
    /// The store the entries live in: the request's, or a mount's source
    /// for `listEntries` on a mount. Clients address every entry by
    /// `(store_id, entry.id)`.
    pub store_id: StoreId,
    /// The epoch of that store's index: this open of it.
    pub epoch: u64,
    /// The store's counter when the answer was read; every entry's
    /// judgement carries it too.
    pub as_of: EntryVersion,
    /// Each with `judged` set.
    pub entries: Vec<NodeEntry>,
}
