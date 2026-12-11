//! `matchNodes` (docs/STRUCTURE_INDEX_CONTRACT.md section 8, D5): a query
//! metanode's match evaluated here, over the structure index, with the one
//! matcher the client judges with (`pimble_crdt::matching`). Conditions on
//! tags, types and fields read entries; text and links-to read the document
//! of a node every cheaper condition let through (the resident one, or one
//! peeked from its file and dropped). What matches is
//! exactly what a client walking the documents would find: no search index,
//! no stemming, no lag.

use std::collections::{HashMap, HashSet};

use http::Extensions;
use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::metanode::Query;
use pimble_core::{NodeId, StoreId, StoreKind};
use pimble_crdt::matching::{find_in_tree, judge_document, rank, Hit, Matcher};
use pimble_rpc::{to_rpc_error, MatchHit, MatchNodesRequest, MatchNodesResponse, ScannedStore, MAX_MATCH_STORES};
use tracing::{debug, warn};

use crate::principal::{authorize, principal_of, scope_roots_of, Access};

use super::entries::Judge;
use super::RpcHandler;

impl RpcHandler {
    pub(super) async fn handle_match_nodes(&self, ext: &Extensions, request: MatchNodesRequest) -> Result<MatchNodesResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        if request.stores.len() > MAX_MATCH_STORES {
            return Err(to_rpc_error(format!("matchNodes takes at most {MAX_MATCH_STORES} places per request, got {}", request.stores.len())));
        }
        let nothing = MatchNodesResponse { hits: Vec::new(), scanned: Vec::new() };
        let Query::Match { order, descending, .. } = &request.source.query else { return Ok(nothing) };
        let Some(matcher) = Matcher::of(&request.source.query, request.today) else { return Ok(nothing) };
        let skip: HashSet<(StoreId, NodeId)> = request.skip.iter().copied().collect();
        debug!("Matching nodes in {} places", request.stores.len());

        // Every store under one read lock: the hits, their judgements and
        // each store's `as_of` are of one state.
        let reads = self.peer_reads(ext);
        let manager = self.store_manager.read().await;
        let mut judges: HashMap<StoreId, Judge> = HashMap::new();
        let mut scanned: Vec<ScannedStore> = Vec::new();
        let mut hits: Vec<Hit> = Vec::new();
        for place in &request.stores {
            let store = place.store_id;
            // A store the caller may not read, one not open here, an
            // encrypted one (no structure on this server) and one whose
            // format the caller's build does not read
            // (docs/FORMAT_GATE_CONTRACT.md section 4) are not looked in,
            // as a client that cannot hold a store does not look in it.
            let unreadable = manager.gate_format(store).is_some_and(|format| format > reads);
            if authorize(&principal, store, Access::Read).is_err() || manager.store_kind(store) == Some(StoreKind::Vault) || unreadable {
                continue;
            }
            if !judges.contains_key(&store) {
                let Ok(judge) = Judge::of(&manager, &principal, store) else { continue };
                judges.insert(store, judge);
            }
            let judge = &judges[&store];
            // The tops as the caller's own copy of the store shows them: the
            // node named, the roots of the shares it holds, or the store's.
            let tops = match place.under {
                Some(node) => vec![node],
                None => match scope_roots_of(&principal, store, Access::Read) {
                    Some(roots) => roots,
                    None => match manager.get_store_info(store) {
                        Ok(info) => info.shown_roots(),
                        Err(_) => continue,
                    },
                },
            };
            if !scanned.iter().any(|s| s.store_id == store) {
                scanned.push(ScannedStore { store_id: store, epoch: judge.as_of.epoch, as_of: judge.as_of });
            }
            let mut at_rest = Vec::new();
            hits.extend(find_in_tree(judge.tree, store, &tops, &matcher, order, &|id| judge.readable(id), &|id| skip.contains(&(store, id)), &mut at_rest));
            // What the entries could not settle is judged on each document
            // read for a moment, never made resident
            // (docs/DOCS_AT_REST_CONTRACT.md section 6).
            for id in at_rest {
                let Some(entry) = judge.tree.entry(id) else { continue };
                match manager.peek(store, id).await {
                    Ok(Some(doc)) => hits.extend(judge_document(store, id, entry, &doc, &matcher, order)),
                    Ok(None) => {}
                    Err(e) => warn!("matchNodes could not read document {id} of store {store}: {e}"),
                }
            }
        }
        rank(&mut hits, *descending, request.source.limit());
        let hits = hits
            .into_iter()
            .filter_map(|hit| {
                let entry = judges.get(&hit.store)?.entry(hit.node)?;
                Some(MatchHit { store_id: hit.store, entry, key: hit.key })
            })
            .collect();
        Ok(MatchNodesResponse { hits, scanned })
    }
}
