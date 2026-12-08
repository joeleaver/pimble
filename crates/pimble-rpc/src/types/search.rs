//! Search, backlinks and the index.

use pimble_core::{NodeId, StoreId};
use serde::{Deserialize, Serialize};

// ============================================================================
// Search Operations
// ============================================================================

/// Request to search
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchRequest {
    pub query: String,
    pub stores: Vec<StoreId>,
    pub semantic: bool,
    pub limit: usize,
}

/// A single search result
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResultItem {
    pub node_id: NodeId,
    pub store_id: StoreId,
    pub score: f32,
    pub title: String,
    pub snippet: String,
    /// The matched unit/chunk's kind, from the contract's vocabulary:
    /// "prose", "heading", "code", "table", "field", or "other". Drives how
    /// the UI renders the hit (e.g. as a table row vs. a paragraph).
    pub kind: String,
    /// The node's own type (e.g. "document", "folder"), for icon/rendering
    /// choices independent of the matched chunk's kind.
    pub node_type: String,
    /// Locator of the matched chunk/unit within the node (e.g. a block
    /// ordinal), for deep-linking and highlighting. Empty when the hit is a
    /// whole-node keyword match with no specific location.
    pub path: String,
    /// The headings the match sits under, outermost first (`SearchHit::section`
    /// in pimble-search). Empty above every heading, or from an older server.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub section: Vec<String>,
}

/// Response with search results
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    pub results: Vec<SearchResultItem>,
    pub total: usize,
    /// The stores searched whose index is not ready yet (opening, being
    /// built, held by another program): their results may be incomplete
    /// (docs/STARTUP_CONTRACT.md). Missing from an older server: none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub indexing: Vec<StoreId>,
}

/// Request for what links to `node_id` in `store_id` (`backlinks`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BacklinksRequest {
    pub store_id: StoreId,
    pub node_id: NodeId,
}

/// Answer to `backlinks`: the linking nodes of the same store, each once.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BacklinksResponse {
    pub nodes: Vec<NodeId>,
}

/// Request to rebuild a store's search index from scratch: delete
/// `index/rhypedb/` and re-index every node from the store's documents.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RebuildIndexRequest {
    pub store_id: StoreId,
}

/// Response after rebuilding a store's search index.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RebuildIndexResponse {
    pub indexed: usize,
}
