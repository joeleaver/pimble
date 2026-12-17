//! Moves (docs/MOVE_CONTRACT.md): within a store, several at once, and
//! between stores; a move that leaves a share is a delete there and a new
//! node where it lands.

use std::collections::{HashMap, HashSet};

use http::Extensions;
use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::{BlobUrl, NodeId, StoreId};
use pimble_crdt::{move_order, Tree, TreeEdit};
use pimble_rpc::{
    MoveNodeRequest, MoveNodeResponse, MoveNodesRequest, MoveNodesResponse, PimbleApiServer, StoreChangeKind,
    to_rpc_error, TransplantNodeRequest, TransplantNodeResponse,
};
use pimble_store::StoreManager;
use tracing::{info, warn};

use crate::principal::{Access, authorize, principal_of, read_only_error};

use super::indexer::IndexEvent;
use super::reach::{Reach, require_in_scope, write_refusal};
use super::RpcHandler;

/// Every held document in `store_id` whose stored list currently names
/// `node_id` (docs/MOVE_CONTRACT.md "The list a move leaves is the list
/// that names the node, not the node's `parent_id`"): a node's stored
/// `parent_id` and the list that actually claims it can disagree, either
/// because a tampered client wrote `parent_id` on its own or because a
/// move's list edits are still in flight, so the list is what a write
/// judgement must find and check on its own, not assume from `parent_id`.
/// Raw `NodeDoc::children`, not `Tree::get_children`'s filtered view: a
/// tombstoned owner's list counts too (it is what `undeleteNode` would
/// restore the node into), and a list is what a move's `TreeEdit` actually
/// edits, whatever `get_children` would filter out of it. Usually empty or
/// one entry; more than one only while concurrent edits are still merging.
pub(super) fn lists_naming(tree: &Tree, node_id: NodeId) -> Vec<NodeId> {
    tree.ids().into_iter().filter(|&owner| tree.entry(owner).is_some_and(|entry| entry.raw_children.contains(&Some(node_id)))).collect()
}

/// The second half of a transplant's pictures: see `transplant_node`.
pub(super) async fn move_pictures_planted(manager: &mut StoreManager, from: StoreId, to: StoreId, edit: &mut TreeEdit) {
    let (Ok(from_blobs), Ok(to_blobs)) = (manager.blobs(from), manager.blobs(to)) else { return };
    let planted: Vec<NodeId> = {
        let mut seen = HashSet::new();
        edit.node_ids().into_iter().filter(|id| seen.insert(*id)).collect()
    };
    for id in planted {
        let named: Vec<BlobUrl> = match manager.peek(to, id).await {
            Ok(Some(doc)) => doc.pictures().into_iter().filter(|url| url.store == from).collect(),
            _ => continue,
        };
        if named.is_empty() {
            continue;
        }
        let mut all_here = true;
        for url in &named {
            match from_blobs.get(url.blob).await {
                Ok(Some(blob)) => {
                    if let Err(e) = to_blobs.put_as(url.blob, blob.mime.as_str(), blob.bytes).await {
                        warn!("Transplant into store {}: picture {} was not copied: {}", to, url.blob, e);
                        all_here = false;
                    }
                }
                _ => all_here = false,
            }
        }
        if !all_here {
            continue;
        }
        let Ok(mut doc) = manager.node_doc(to, id).await else { continue };
        let moved = doc.move_pictures(from, to);
        drop(doc);
        match moved {
            Ok(Some(update)) => {
                edit.touched.push((id, update));
                let _ = manager.mark_dirty(to, id);
            }
            Ok(None) => {}
            Err(e) => warn!("Transplant into store {}: node {}'s pictures were not renamed: {}", to, id, e),
        }
    }
}

/// The write judgement `moveNode` and `transplantNode` both make on the
/// store a node moves out of, before either touches anything
/// (docs/MOVE_CONTRACT.md item 1 of the server's move findings): one
/// helper, so the two can never drift the way they had (each read the old
/// parent slightly differently). The caller must hold Write on `node_id`
/// and on every list in `store_id` that names it (`lists_naming`) — not
/// only on the document `parent_id` happens to name, since that is exactly
/// what a tamper or an in-flight move can make disagree with the lists.
/// When no list names the node, there is nothing to leave (the contract's
/// "Put Back" of a node no list names, "Seeing and undoing what was
/// removed"): only the node itself is judged, as before. Returns the old
/// parent id a notification should name: the first list that names the
/// node, or, when none does, the document's own stored `parent_id`.
pub(super) fn judge_move_source(manager: &StoreManager, reach: &Option<Reach>, store_id: StoreId, node_id: NodeId) -> Result<NodeId, ErrorObjectOwned> {
    require_in_scope(reach, node_id, Access::Write)?;
    let stored_parent_id = manager
        .get_node_without_content(store_id, node_id)
        .map_err(to_rpc_error)?
        .parent_id
        .ok_or_else(|| to_rpc_error("Cannot move the root node"))?;
    let listing = lists_naming(manager.tree(store_id).map_err(to_rpc_error)?, node_id);
    for &owner in &listing {
        require_in_scope(reach, owner, Access::Write)?;
    }
    let mut judged_ids = vec![node_id];
    judged_ids.extend(listing.iter().copied());
    if manager.write_refused(store_id, &judged_ids) {
        return Err(write_refusal(&manager, store_id, &judged_ids));
    }
    Ok(listing.first().copied().unwrap_or(stored_parent_id))
}

impl RpcHandler {
    pub(super) async fn handle_move_node(
        &self,
        ext: &Extensions,
        request: MoveNodeRequest,
    ) -> Result<MoveNodeResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Write)?;
        self.require_readable(ext, request.store_id).await?;
        self.reject_if_vault(request.store_id).await?;
        info!(
            "Moving node {} to parent {} in store {}",
            request.node_id, request.new_parent_id, request.store_id
        );

        let mut manager = self.store_manager.write().await;
        let reach = Reach::of(&manager, &principal, request.store_id);
        // The node and every list that names it (docs/MOVE_CONTRACT.md
        // item 1 of the server's move findings, `judge_move_source`): a
        // move edits the node and the new parent always, and every list
        // it actually leaves — never only what its `parent_id` claims,
        // which a tamper or an in-flight move can point anywhere.
        let old_parent_id = judge_move_source(&manager, &reach, request.store_id, request.node_id)?;
        require_in_scope(&reach, request.new_parent_id, Access::Write)?;
        if manager.write_refused(request.store_id, &[request.new_parent_id]) {
            return Err(write_refusal(&manager, request.store_id, &[request.new_parent_id]));
        }

        // What a transplant would tombstone, read before the edit: the id
        // the node has now is `Tree::move_or_transplant`'s to decide, but
        // the ids it would remove are only known from what was there before.
        let old_subtree_ids = manager
            .tree(request.store_id)
            .map_err(to_rpc_error)?
            .subtree_ids(request.node_id)
            .unwrap_or_else(|_| vec![request.node_id]);

        let (new_node_id, left_shares, edit) = manager
            .move_node(request.store_id, request.node_id, request.new_parent_id, request.place)
            .await
            .map_err(to_rpc_error)?;

        let unsaved = self.flush_edit(&mut manager, request.store_id, &edit.node_ids()).await;

        // The planted subtree, now live under its new id, if this was a
        // transplant (docs/MOVE_CONTRACT.md "The rule"): every document a
        // transplant created needs indexing, the same as `deleteNode` needs
        // every tombstoned one removed.
        let new_subtree_ids = if new_node_id != request.node_id {
            manager.tree(request.store_id).map_err(to_rpc_error)?.subtree_ids(new_node_id).unwrap_or_else(|_| vec![new_node_id])
        } else {
            Vec::new()
        };

        drop(manager);
        let node_id = request.node_id;
        if new_node_id == node_id {
            // A plain move: one document, one changed relationship.
            self.broadcast_tree_edit(
                request.store_id,
                &edit,
                &[(node_id, StoreChangeKind::NodeMoved { node_id, old_parent_id, new_parent_id: request.new_parent_id })],
                None,
            )
            .await;
            // Re-upsert the moved node: its `parent` relationship is what changed.
            self.enqueue_index_event(request.store_id, IndexEvent::Upsert(node_id)).await;
        } else {
            // A transplant: the old subtree is a tombstone that stays in
            // its share, undoable; the new one is a fresh document each,
            // sharing nothing with the old (docs/MOVE_CONTRACT.md "The
            // operation: transplant"). Both halves get their own
            // notification, since nothing about a `TreeEdit` says which
            // touched document is which on its own.
            self.broadcast_tree_edit(
                request.store_id,
                &edit,
                &[
                    (node_id, StoreChangeKind::NodeDeleted { node_id, parent_id: old_parent_id }),
                    (new_node_id, StoreChangeKind::NodeCreated { node_id: new_node_id, parent_id: request.new_parent_id }),
                ],
                None,
            )
            .await;
            for id in new_subtree_ids {
                self.enqueue_index_event(request.store_id, IndexEvent::Upsert(id)).await;
            }
            for id in old_subtree_ids {
                self.enqueue_index_event(request.store_id, IndexEvent::Remove(id)).await;
            }
        }

        Ok(MoveNodeResponse { node_id: new_node_id, left_shares, unsaved })
    }

    pub(super) async fn handle_move_nodes(
        &self,
        ext: &Extensions,
        request: MoveNodesRequest,
    ) -> Result<MoveNodesResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Write)?;
        self.require_readable(ext, request.store_id).await?;
        self.reject_if_vault(request.store_id).await?;
        // Each node once, and the order to move them in (`move_order`, the
        // browser's vault client's too): every node goes to the same place,
        // the last first, so they keep their order without waiting on the
        // ids transplants give them; at the end they simply go in order.
        let (node_ids, order) = move_order(&request.node_ids, request.place);

        // Every node is judged before any is moved: one refusal refuses
        // them all (docs/TREE_CONTRACT.md, Joe 2026-10-19).
        {
            let manager = self.store_manager.write().await;
            let reach = Reach::of(&manager, &principal, request.store_id);
            require_in_scope(&reach, request.new_parent_id, Access::Write)?;
            if manager.write_refused(request.store_id, &[request.new_parent_id]) {
                return Err(read_only_error());
            }
            // Nothing goes inside an internal node (docs/THEMES_CONTRACT.md
            // section 3.1a): the place is the same for every node.
            manager.check_parent(request.store_id, request.new_parent_id).map_err(to_rpc_error)?;
            let tree = manager.tree(request.store_id).map_err(to_rpc_error)?;
            for &id in &node_ids {
                judge_move_source(&manager, &reach, request.store_id, id)?;
                tree.check_move(id, request.new_parent_id).map_err(|refused| to_rpc_error(pimble_store::StoreError::from(refused)))?;
            }
        }

        // Then each through `moveNode`.
        let mut answers: HashMap<NodeId, MoveNodeResponse> = HashMap::new();
        for id in order {
            let answer = self
                .move_node(
                    ext,
                    MoveNodeRequest { store_id: request.store_id, node_id: id, new_parent_id: request.new_parent_id, place: request.place },
                )
                .await?;
            answers.insert(id, answer);
        }
        Ok(MoveNodesResponse { moved: node_ids.iter().filter_map(|id| answers.remove(id)).collect() })
    }

    pub(super) async fn handle_transplant_node(
        &self,
        ext: &Extensions,
        request: TransplantNodeRequest,
    ) -> Result<TransplantNodeResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.from_store_id, Access::Write)?;
        self.require_readable(ext, request.from_store_id).await?;
        authorize(&principal, request.to_store_id, Access::Write)?;
        self.require_readable(ext, request.to_store_id).await?;
        self.reject_if_vault(request.from_store_id).await?;
        self.reject_if_vault(request.to_store_id).await?;
        info!(
            "Transplanting node {} from store {} to parent {} in store {}",
            request.node_id, request.from_store_id, request.new_parent_id, request.to_store_id
        );

        // Two stores holding different documents is the whole reason a
        // cross-store move is always a transplant; the same store on both
        // sides has nothing to transplant between, so it is the plain
        // decision `moveNode` already makes (docs/MOVE_CONTRACT.md "Between
        // stores": "Same store on both sides is a moveNode, answer it as
        // one").
        if request.to_store_id == request.from_store_id {
            let answer = self
                .move_node(
                    ext,
                    MoveNodeRequest {
                        store_id: request.from_store_id,
                        node_id: request.node_id,
                        new_parent_id: request.new_parent_id,
                        place: request.place,
                    },
                )
                .await?;
            return Ok(TransplantNodeResponse { node_id: answer.node_id, left_shares: answer.left_shares, unsaved: answer.unsaved });
        }

        let mut manager = self.store_manager.write().await;
        // Authorization is judged per store, in its own store (a mount is
        // addressed by its canonical store everywhere else in this file;
        // `node_id`/`new_parent_id` here name no mount, since planting under
        // one is refused below the same way `createNode` refuses it). The
        // source side is the same judgement `moveNode` makes on the store a
        // node leaves (`judge_move_source`): the node and every list that
        // names it, not only what its `parent_id` claims.
        let source_reach = Reach::of(&manager, &principal, request.from_store_id);
        let old_parent_id = judge_move_source(&manager, &source_reach, request.from_store_id, request.node_id)?;

        let target_reach = Reach::of(&manager, &principal, request.to_store_id);
        require_in_scope(&target_reach, request.new_parent_id, Access::Write)?;
        if manager.write_refused(request.to_store_id, &[request.new_parent_id]) {
            return Err(write_refusal(&manager, request.to_store_id, &[request.new_parent_id]));
        }

        let mut outcome = manager
            .transplant_node(request.from_store_id, request.node_id, request.to_store_id, request.new_parent_id, request.place)
            .await
            .map_err(to_rpc_error)?;
        // The copy's pictures go with it (docs/IMAGES_CONTRACT.md "The
        // shape"): every blob of the source store a planted document names
        // is copied into the destination under its id, and the copy names it
        // there, in the edit that plants it. A picture the source does not
        // hold (not arrived yet) keeps its old name, which still shows
        // wherever the source store is.
        move_pictures_planted(&mut manager, request.from_store_id, request.to_store_id, &mut outcome.target_edit).await;

        // The copy first: nothing on disk says the node left before its copy
        // was given the chance to be there.
        let copy_unsaved = self.flush_edit(&mut manager, request.to_store_id, &outcome.target_edit.node_ids()).await;
        let source_unsaved = self.flush_edit(&mut manager, request.from_store_id, &outcome.source_edit.node_ids()).await;

        drop(manager);
        // A deleted subtree may contain mount nodes; stop reporting their
        // source's state to a client that no longer has them (as `deleteNode` does).
        self.forget_mounts(request.from_store_id, &outcome.source_removal.removed);
        let node_id = request.node_id;
        self.broadcast_tree_edit(
            request.from_store_id,
            &outcome.source_edit,
            &[(node_id, StoreChangeKind::NodeDeleted { node_id, parent_id: old_parent_id })],
            None,
        )
        .await;
        self.broadcast_tree_edit(
            request.to_store_id,
            &outcome.target_edit,
            &[(outcome.new_node_id, StoreChangeKind::NodeCreated { node_id: outcome.new_node_id, parent_id: request.new_parent_id })],
            None,
        )
        .await;
        for id in outcome.source_removal.removed {
            self.enqueue_index_event(request.from_store_id, IndexEvent::Remove(id)).await;
        }
        // Every planted node, upserted in its new store's index; read back
        // from the tree since a transplant makes one document per node of
        // the subtree, not only the root.
        let planted_ids = self
            .store_manager
            .read()
            .await
            .tree(request.to_store_id)
            .ok()
            .and_then(|tree| tree.subtree_ids(outcome.new_node_id).ok())
            .unwrap_or_else(|| vec![outcome.new_node_id]);
        for id in planted_ids {
            self.enqueue_index_event(request.to_store_id, IndexEvent::Upsert(id)).await;
        }

        Ok(TransplantNodeResponse { node_id: outcome.new_node_id, left_shares: outcome.left_shares, unsaved: copy_unsaved.or(source_unsaved) })
    }
}
