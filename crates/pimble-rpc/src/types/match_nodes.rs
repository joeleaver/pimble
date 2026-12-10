//! `matchNodes`: a query metanode's match, evaluated on the server over its
//! structure index (docs/STRUCTURE_INDEX_CONTRACT.md section 8, D5).

use chrono::NaiveDate;
use pimble_core::metanode::Source;
use pimble_core::{EntryVersion, NodeEntry, NodeId, StoreId};
use pimble_crdt::matching::Key;
use serde::{Deserialize, Serialize};

/// One place a match looks: a store from its tops (its root, or the roots
/// of the shares the caller holds of it), or a node of it and everything
/// under it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchPlace {
    pub store_id: StoreId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub under: Option<NodeId>,
}

/// The most places one `matchNodes` request may name. Each is a walk of a
/// store's structure under the server's read lock, so the server refuses
/// more with a sentence saying so; a match that looks everywhere names one
/// place per store it can reach.
pub const MAX_MATCH_STORES: usize = 256;

/// `matchNodes`: the nodes `source` (a metanode's source whose query is a
/// match) finds in `stores`, none of `skip`, sorted, each once, cut to its
/// limit. A source that is not a match, or names a condition the server
/// does not know, finds nothing and looks nowhere.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatchNodesRequest {
    /// Where the match looks, as the client resolved the query's `within`;
    /// at most [`MAX_MATCH_STORES`].
    pub stores: Vec<MatchPlace>,
    /// Its query's conditions, order, direction and limit are what is read;
    /// `within` is the client's, already resolved into `stores`.
    pub source: Source,
    /// Nodes never found (the metanode, what is above it, its own children).
    #[serde(default)]
    pub skip: Vec<(StoreId, NodeId)>,
    /// The date the person sees, which a date field is compared on, so a
    /// match finds the same whatever the server's clock or time zone.
    pub today: NaiveDate,
}

/// One node a match found.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchHit {
    pub store_id: StoreId,
    /// Judged as `getEntries` judges one, at its store's `as_of`.
    pub entry: NodeEntry,
    /// What it was sorted by, so hits from several servers merge in the
    /// order one would have given them.
    pub key: Key,
}

/// A store a match looked in, and the state of it the answer read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScannedStore {
    pub store_id: StoreId,
    pub epoch: u64,
    pub as_of: EntryVersion,
}

/// What `matchNodes` answers: the hits in the match's order, and the
/// stores it looked in. A store the caller may not read, that is not open
/// here, or that is encrypted (no structure on this server) is not looked
/// in, and not named.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchNodesResponse {
    pub hits: Vec<MatchHit>,
    pub scanned: Vec<ScannedStore>,
}
