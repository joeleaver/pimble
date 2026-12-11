//! `search`, `backlinks` and `rebuildIndex`: keyword and semantic search
//! over the open stores, judged per hit for a scoped principal.

use std::collections::{HashMap, HashSet};

use http::Extensions;
use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::{NodeId, StoreId};
use pimble_rpc::{BacklinksRequest, BacklinksResponse, index_building_error, RebuildIndexRequest, RebuildIndexResponse, SearchRequest, SearchResponse, SearchResultItem, to_rpc_error};
use pimble_search::{SearchError, SearchQuery};
use tracing::{debug, info};

use crate::principal::{Access, authorize, principal_of, readable};

use super::reach::{Reach, require_in_scope};
use super::RpcHandler;

/// How many times `limit` a store's index is asked for when the caller is
/// scoped in it (`search` drops the hits outside the scope afterwards).
pub(super) const SCOPED_SEARCH_OVERFETCH: usize = 10;

impl RpcHandler {
    pub(super) async fn handle_search(
        &self,
        ext: &Extensions,
        request: SearchRequest,
    ) -> Result<SearchResponse, ErrorObjectOwned> {
        debug!("Searching for '{}'", request.query);
        let principal = principal_of(ext);

        let limit = request.limit.max(1);
        let query = SearchQuery {
            text: request.query.clone(),
            semantic: request.semantic,
            limit,
        };

        // Empty request.stores means every open store the principal may
        // read (not literally every open store: a user principal must never
        // learn of a hit in a store it has no grant on). An explicit list is
        // still filtered the same way, so naming an unauthorized store id
        // silently searches nothing there instead of leaking whether it
        // exists.
        let store_ids: Vec<StoreId> = if request.stores.is_empty() {
            // Every open store with an index here, installed or on its way
            // (one still opening is named in `indexing`, below).
            let mut open: Vec<StoreId> = self.indexes.read().await.keys().copied().collect();
            open.extend(self.index_states.lock().unwrap().keys().filter(|id| !open.contains(id)).copied().collect::<Vec<_>>());
            readable(&principal, open.iter())
        } else {
            readable(&principal, request.stores.iter())
        };
        // A store whose format the caller's build does not read is not
        // searched (docs/FORMAT_GATE_CONTRACT.md section 4), as one it may
        // not read is not.
        let mut read_here = Vec::with_capacity(store_ids.len());
        for store_id in store_ids {
            if self.reads_store(ext, store_id).await {
                read_here.push(store_id);
            }
        }
        let store_ids = read_here;

        // What the principal reaches of each store it is scoped in: a hit
        // outside it is dropped, and since the index ranks the whole store,
        // such a store is asked for more than `limit` so that a small share
        // of a large store still fills its page.
        // A share's replica with a share that ended is judged the same way:
        // what is under an ended root is still on this device, is not shown
        // any more, and is no hit either.
        let (reaches, with_ended): (HashMap<StoreId, Reach>, HashSet<StoreId>) = {
            let manager = self.store_manager.read().await;
            (
                store_ids.iter().filter_map(|id| Some((*id, Reach::of(&manager, &principal, *id)?))).collect(),
                store_ids.iter().filter(|id| !manager.ended_roots(**id).is_empty()).copied().collect(),
            )
        };

        let mut hits: Vec<(StoreId, pimble_search::SearchHit)> = Vec::new();
        // The stores searched whose index is still on its way: results may
        // be incomplete, and the answer says which (docs/STARTUP_CONTRACT.md).
        let indexing: Vec<StoreId> = store_ids.iter().filter(|id| self.index_state_of(**id).is_indexing()).copied().collect();
        {
            let indexes = self.indexes.read().await;
            for store_id in &store_ids {
                let Some(handle) = indexes.get(store_id) else {
                    continue; // no index open for this store; nothing to search
                };
                let reach = reaches.get(store_id);
                let scoped_query;
                let query = if reach.is_some() || with_ended.contains(store_id) {
                    scoped_query = SearchQuery { limit: limit.saturating_mul(SCOPED_SEARCH_OVERFETCH), ..query.clone() };
                    &scoped_query
                } else {
                    &query
                };
                match handle.index.search(query) {
                    Ok(store_hits) => hits.extend(
                        store_hits
                            .into_iter()
                            .filter(|hit| reach.is_none_or(|reach| reach.readable.contains(&hit.node_id)))
                            .map(|h| (*store_id, h)),
                    ),
                    Err(SearchError::IndexBuilding { done, total }) => {
                        return Err(index_building_error(done as usize, total as usize));
                    }
                    Err(e) => return Err(to_rpc_error(e)),
                }
            }
        }

        let manager = self.store_manager.read().await;
        if !with_ended.is_empty() {
            hits.retain(|(store_id, hit)| !manager.under_ended_root(*store_id, hit.node_id));
        }

        // Merge by score across stores, then take the overall top `limit`.
        hits.sort_by(|a, b| b.1.score.partial_cmp(&a.1.score).unwrap_or(std::cmp::Ordering::Equal));
        hits.truncate(limit);

        // Look up each hit's node type (the index's own `kind` field means
        // the matched chunk's kind here, not the node type — see
        // `SearchResultItem::node_type`).
        let mut results = Vec::with_capacity(hits.len());
        for (store_id, hit) in &hits {
            let node_type = manager
                .get_node_without_content(*store_id, hit.node_id)
                .map(|n| n.node_type)
                .unwrap_or_default();
            results.push(SearchResultItem {
                node_id: hit.node_id,
                store_id: *store_id,
                score: hit.score,
                title: hit.title.clone(),
                snippet: hit.snippet.clone(),
                kind: hit.kind.clone(),
                node_type,
                path: hit.path.clone().unwrap_or_default(),
                section: hit.section.clone(),
            });
        }

        let total = results.len();
        Ok(SearchResponse { results, total, indexing })
    }

    pub(super) async fn handle_backlinks(
        &self,
        ext: &Extensions,
        request: BacklinksRequest,
    ) -> Result<BacklinksResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Read)?;
        self.require_readable(ext, request.store_id).await?;
        self.reject_if_vault(request.store_id).await?;
        {
            // A node outside the principal's reach is refused as `getNode`
            // refuses it, without saying whether it exists.
            let manager = self.store_manager.read().await;
            require_in_scope(&Reach::of(&manager, &principal, request.store_id), request.node_id, Access::Read)?;
        }

        // What the index says links here (it lags typing by its debounce)...
        let indexed = {
            let indexes = self.indexes.read().await;
            match indexes.get(&request.store_id) {
                Some(handle) => handle.index.backlinks(request.node_id).map_err(to_rpc_error)?,
                None => Vec::new(),
            }
        };
        // ...each judged against its document as it is now: live, readable
        // by this principal, not under an ended share, and its text naming
        // the node (the index also links a table's link cells, which are
        // "rows pointing here").
        let manager = self.store_manager.read().await;
        let reach = Reach::of(&manager, &principal, request.store_id);
        let tree = manager.tree(request.store_id).map_err(to_rpc_error)?;
        let mut nodes: Vec<NodeId> = Vec::new();
        for id in indexed {
            if id == request.node_id || nodes.contains(&id) {
                continue;
            }
            if reach.as_ref().is_some_and(|reach| reach.require(id, Access::Read).is_err()) {
                continue;
            }
            if manager.under_ended_root(request.store_id, id) {
                continue;
            }
            let Some(entry) = tree.entry(id) else { continue };
            let live = entry.fields.as_ref().is_some_and(|f| f.deleted_at.is_none() && f.attached_to.is_none());
            if !live {
                continue;
            }
            // The links are in the text: peeked, at rest or not.
            let Ok(Some(doc)) = manager.peek(request.store_id, id).await else { continue };
            if doc.links().iter().any(|link| link.target.store == request.store_id && link.target.node == request.node_id) {
                nodes.push(id);
            }
        }
        Ok(BacklinksResponse { nodes })
    }

    pub(super) async fn handle_rebuild_index(
        &self,
        ext: &Extensions,
        request: RebuildIndexRequest,
    ) -> Result<RebuildIndexResponse, ErrorObjectOwned> {
        authorize(&principal_of(ext), request.store_id, Access::Write)?;
        self.require_readable(ext, request.store_id).await?;
        self.reject_if_vault(request.store_id).await?;
        info!("Rebuilding search index for store {}", request.store_id);

        let indexed = self
            .rebuild_store_index(request.store_id)
            .await
            .map_err(to_rpc_error)?;

        Ok(RebuildIndexResponse { indexed })
    }
}
