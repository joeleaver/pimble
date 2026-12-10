//! Entries: nodes without their documents, read from the server's structure
//! index (docs/STRUCTURE_INDEX_CONTRACT.md section 7).

use pimble_core::{NodeId, StoreId};

use pimble_rpc::{AllEntriesRequest, EntriesResponse, GetEntriesRequest, ListEntriesRequest, MatchNodesRequest, MatchNodesResponse, PimbleApiClient};

use super::{rpc_error, PimbleClient};
use crate::error::Result;

impl PimbleClient {
    /// A node's live children as entries, in stored order, through a mount
    /// to its source (the answer's `store_id`).
    pub async fn list_entries(&self, store_id: StoreId, node_id: NodeId) -> Result<EntriesResponse> {
        self.client.list_entries(ListEntriesRequest { store_id, node_id }).await.map_err(rpc_error)
    }

    /// The named nodes as entries; tombstones only with `include_deleted`.
    pub async fn get_entries(&self, store_id: StoreId, node_ids: Vec<NodeId>, include_deleted: bool) -> Result<EntriesResponse> {
        self.client.get_entries(GetEntriesRequest { store_id, node_ids, include_deleted }).await.map_err(rpc_error)
    }

    /// Every entry of a store this principal may read, tombstones included.
    pub async fn all_entries(&self, store_id: StoreId) -> Result<EntriesResponse> {
        self.client.all_entries(AllEntriesRequest { store_id }).await.map_err(rpc_error)
    }

    /// A query metanode's match, evaluated by the server over the stores
    /// `request` names (docs/STRUCTURE_INDEX_CONTRACT.md section 8).
    pub async fn match_nodes(&self, request: MatchNodesRequest) -> Result<MatchNodesResponse> {
        self.client.match_nodes(request).await.map_err(rpc_error)
    }
}
