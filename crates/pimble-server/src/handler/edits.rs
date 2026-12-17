//! `applyEdit` and `syncNodes`: the one way a document is written, the
//! stateless reconcile, and the notifications a merged update sends (each
//! touched document once, carrying its bytes).

use std::collections::{HashMap, HashSet};

use base64::Engine;
use http::Extensions;
use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::{EntryVersion, NodeEntry, NodeId, StoreId, SyncState};
use pimble_crdt::{derive_changes, NodeDoc, NodeUpdateEffect, TreeEdit};
use pimble_rpc::{
    ApplyEditRequest, ApplyEditResponse, EditOperation, MAX_SYNC_NODE_CONTENTS,
    NodeContentChangedNotification, NodeContentDiff, StoreChangedNotification, StoreChangeKind,
    SyncNodesRequest, SyncNodesResponse, to_rpc_error,
};
use pimble_store::StoreError;
use tracing::{debug, warn};

use crate::principal::{Access, authorize, comment_only_error, no_grant_for_document_error, principal_of, read_only_error};

use super::entries::announced_entry;
use super::indexer::index_events_for;
use super::reach::{Reach, require_doc_write, require_in_scope};
use super::repair::{Placement, Repair};
use super::{is_link_client, RpcHandler, Writer, writes_here};

/// The parent a node document's update names, for admitting a scoped
/// member's `applyEdit` of a document the store does not have yet: the
/// update is read into a scratch document and its `node.parent_id` is the
/// parent the request names (the `createNode` path names it in the request
/// itself). `None` when the update does not initialise the node.
pub(super) fn parent_named_by(update: &[u8]) -> Option<NodeId> {
    let mut scratch = NodeDoc::new();
    scratch.apply_update(update).ok()?;
    scratch.fields().ok()?.parent_id
}

/// A [`TreeEdit`] as one update per document, in the order the documents
/// were first touched: a document the edit wrote in several transactions
/// gets them merged (see [`merge_updates`]); when that fails, which no
/// update this server made can cause, each is sent on its own.
pub(super) fn coalesce_edit(edit: &TreeEdit) -> Vec<(NodeId, Vec<u8>)> {
    let mut order: Vec<NodeId> = Vec::new();
    let mut per_doc: HashMap<NodeId, Vec<&[u8]>> = HashMap::new();
    for (id, update) in &edit.touched {
        per_doc.entry(*id).or_insert_with(|| {
            order.push(*id);
            Vec::new()
        }).push(update.as_slice());
    }
    let mut out = Vec::with_capacity(order.len());
    for id in order {
        let updates = per_doc.remove(&id).unwrap_or_default();
        if updates.len() == 1 {
            out.push((id, updates[0].to_vec()));
            continue;
        }
        match merge_updates(&updates) {
            Ok(merged) => out.push((id, merged)),
            Err(e) => {
                warn!("Could not merge {} updates to node {}: {}; sending them one by one", updates.len(), id, e);
                out.extend(updates.into_iter().map(|u| (id, u.to_vec())));
            }
        }
    }
    out
}

/// Several updates to one document as one: applied to a scratch document
/// and read back as its whole state. An update that depends on structs the
/// scratch does not hold (the previous value of a map key, a list item to
/// delete) is kept pending there, and a yrs snapshot includes what is
/// pending, so nothing is lost; a peer merging the result ends up where it
/// would have applying each update in turn.
pub(super) fn merge_updates(updates: &[&[u8]]) -> pimble_crdt::Result<Vec<u8>> {
    let mut scratch = NodeDoc::new();
    for update in updates {
        scratch.apply_update(update)?;
    }
    Ok(scratch.save())
}

impl RpcHandler {
    /// Notify a store's local subscribers that its sync link's state
    /// changed, and every mount sourced from that store that its own state
    /// changed with it (docs/history/REMOTE_MOUNTS_CONTRACT.md decisions 3 and 5:
    /// a mount's state is derived from its source's link, so this is the
    /// one place both are published from).
    pub(crate) async fn notify_sync_state_changed(&self, store_id: StoreId, state: SyncState) {
        self.notify_store_change(store_id, StoreChangeKind::SyncStateChanged { state }, None).await;
        self.notify_mount_states_for_source(store_id).await;
        self.cloud_changed();
    }

    /// Notify store subscribers about a change that is not about a document
    /// (a link's or a mount's state); it carries no bytes.
    pub(super) async fn notify_store_change(&self, store_id: StoreId, kind: StoreChangeKind, source: Option<&str>) {
        self.notify_store_change_at(store_id, kind, source, None).await;
    }

    /// [`RpcHandler::notify_store_change`] for a change that took a `seq` of
    /// the store's structure index (a judgement input changed,
    /// docs/STRUCTURE_INDEX_CONTRACT.md section 6.1): it carries the `seq`
    /// as `at`.
    pub(super) async fn notify_store_change_at(&self, store_id: StoreId, kind: StoreChangeKind, source: Option<&str>, at: Option<EntryVersion>) {
        let delivery = self.delivery_for(store_id, &kind).await;
        let notification = StoreChangedNotification {
            store_id,
            change_kind: kind,
            source_client_id: source.map(String::from),
            update: None,
            entry: None,
            at,
            format: None,
        };
        self.subscriptions.write().await.notify_store_change(&notification, &delivery);
    }

    /// Broadcast one document's change: `kind` names the document, and
    /// `update_b64` is the update that changed it, so a subscriber applies
    /// the bytes instead of refetching. `entry` is the document's entry
    /// after the change when the change moved it (`announced_entry`), sent
    /// with its `version` as the notification's `at`. `ContentUpdated` also
    /// reaches the node's own subscribers (the editor), carrying the same
    /// bytes as its operation.
    pub(crate) async fn broadcast_document_change(&self, store_id: StoreId, kind: StoreChangeKind, source: Option<&str>, update_b64: Option<String>, entry: Option<NodeEntry>) {
        let delivery = self.delivery_for(store_id, &kind).await;
        let store_notif = StoreChangedNotification {
            store_id,
            change_kind: kind.clone(),
            source_client_id: source.map(String::from),
            update: update_b64.clone(),
            at: entry.as_ref().map(|entry| entry.version),
            entry,
            // The gate format as it is sent, read after the store rose to
            // the update's (docs/FORMAT_GATE_CONTRACT.md section 3): a
            // replica merging the bytes rises to it first.
            format: delivery.format,
        };
        // Acquire lock once for both notification types
        let mut registry = self.subscriptions.write().await;
        if let StoreChangeKind::ContentUpdated { node_id } = kind {
            let node_notif = NodeContentChangedNotification {
                store_id,
                node_id,
                source_client_id: source.map(String::from),
                operation: update_b64.map(|changes| EditOperation::IncrementalChanges { changes }),
            };
            registry.notify_node_change(&node_notif, &delivery);
        }
        registry.notify_store_change(&store_notif, &delivery);
    }

    /// Broadcast a [`TreeEdit`]: one notification per document it touched,
    /// carrying that document's update, so a link forwards bytes and never
    /// reconciles for a live edit. A document named in `primaries` gets that
    /// kind (the RPC's own: `NodeCreated` for the node it created), every
    /// other one `TreeStructure { [id] }` (a parent's list, a descendant's
    /// tombstone). Most edits name one primary document (a create, a
    /// rename); a transplant names two — the tombstoned node's `NodeDeleted`
    /// and the new root's `NodeCreated` — since `TreeEdit` has no shape of
    /// its own to derive both from (docs/MOVE_CONTRACT.md "The operation:
    /// transplant"). An edit that wrote one document in several transactions
    /// (a create with tags, a metadata update of several fields) names it
    /// once, with the transactions merged into one update.
    ///
    /// Each notification carries its document's entry as it is when sent,
    /// read for all of them under one read lock: the edit was made under a
    /// write lock already released, so the entry is the edit's or, when the
    /// document changed again since, a later one, whose own notification
    /// carries the same. Never an older one: a client keeps the entry with
    /// the highest `seq` (docs/STRUCTURE_INDEX_FRESHNESS.md rule 3), and an
    /// `at` at or past the edit's raises a floor at least as far as the
    /// edit's own would (rule 6).
    pub(super) async fn broadcast_tree_edit(&self, store_id: StoreId, edit: &TreeEdit, primaries: &[(NodeId, StoreChangeKind)], source: Option<&str>) {
        let coalesced = coalesce_edit(edit);
        let mut entries: HashMap<NodeId, NodeEntry> = {
            let manager = self.store_manager.read().await;
            match manager.tree(store_id) {
                Ok(tree) => coalesced.iter().filter_map(|(id, _)| Some((*id, tree.entry(*id)?.node_entry(*id)?))).collect(),
                Err(_) => HashMap::new(),
            }
        };
        for (node_id, update) in coalesced {
            let kind = match primaries.iter().find(|(primary_id, _)| *primary_id == node_id) {
                Some((_, kind)) => kind.clone(),
                None => StoreChangeKind::TreeStructure { node_ids: vec![node_id] },
            };
            let update_b64 = base64::engine::general_purpose::STANDARD.encode(&update);
            // A document written in several updates that could not be
            // merged sends its entry with the first.
            let entry = entries.remove(&node_id);
            self.broadcast_document_change(store_id, kind, source, Some(update_b64), entry).await;
        }
    }

    /// Merge `update` into `node_id`'s document (creating it when unknown),
    /// persist on the flush debounce, derive the notifications from what it
    /// changed (see `pimble_crdt::derive_changes`) and broadcast them with `update` as
    /// their bytes, feed the index, and settle the tree per `repair`. The
    /// one path a peer's update takes into a store: `applyEdit` from a
    /// client, and a sync or vault link applying what its remote sent.
    /// Nothing at all happens for an update the document already reflected
    /// (docs/history/HARDENING_CONTRACT.md decision 8: no flush, no
    /// broadcast, no re-index, no repair). Authorisation is the caller's.
    ///
    /// `writer` says who sent it and in which format it is written: the
    /// store's format rises to that before anything is announced, so a
    /// subscriber or a link that does not read it is never sent these bytes
    /// (docs/FORMAT_GATE_CONTRACT.md sections 3 and 4).
    pub(crate) async fn apply_node_update_from(
        &self,
        store_id: StoreId,
        node_id: NodeId,
        update: &[u8],
        writer: Writer<'_>,
        repair: Repair,
        placement: Placement,
    ) -> Result<NodeUpdateEffect, ErrorObjectOwned> {
        let source = writer.client_id;
        let (effect, kinds, released, entry, awaited_roots) = {
            let mut manager = self.store_manager.write().await;
            let awaited_roots = manager.awaited_roots(store_id);
            if placement == Placement::Judged {
                manager.judge_placement(store_id, node_id, update).await.map_err(to_rpc_error)?;
            }
            // A document at rest is woken before "before" is taken: a file
            // another process changed meanwhile is its own folder merge, not
            // part of this one (docs/DOCS_AT_REST_CONTRACT.md section 5).
            manager.wake(store_id, &[node_id]).await.map_err(to_rpc_error)?;
            let tree = manager.tree(store_id).map_err(to_rpc_error)?;
            let before = tree.entry(node_id).cloned();
            // A document holding a parked update: what was held back before
            // this merge, and where the document stood.
            let waited = before.as_ref().and_then(|e| e.parked.clone().map(|missing| (missing, e.state_vector.clone())));
            let effect = manager.apply_node_update(store_id, node_id, update).await.map_err(to_rpc_error)?;
            // The store now holds bytes of the writer's format: it says so
            // before they are announced to anyone (and a no-op merge, which
            // holds nothing new, raises nothing).
            // The manifest's file may be held by another program: the merge
            // stands and the store is of that format from here on, so the
            // edit is announced like any, and no document is written before
            // a flush has written the manifest.
            if effect.changed || effect.stored {
                if let Err(e) = manager.raise_format(store_id, writer.format).await {
                    warn!("Store {}: its manifest could not be written yet: {}", store_id, e);
                }
            }
            let tree = manager.tree(store_id).map_err(to_rpc_error)?;
            let missing = tree.entry(node_id).and_then(|e| e.parked.clone());
            if missing.is_some() && missing != waited.as_ref().map(|(m, _)| m.clone()) {
                // Visible in the log, never silent: the document shows the
                // edits after the gap only once what is missing arrives.
                warn!(
                    "Node {} of store {}: an update is parked until earlier changes arrive (missing {}); its edits stay hidden until then",
                    node_id,
                    store_id,
                    pimble_crdt::describe_state_vector(missing.as_deref().unwrap_or_default())
                );
            }
            if !effect.changed {
                // Parked (an update behind a gap, or deletes of what has not
                // arrived): nothing to announce, but the document (which
                // carries it) is written like any change.
                if effect.stored {
                    self.schedule_content_flush(store_id);
                }
                return Ok(effect);
            }
            // The merge let a parked update in: what is sent on (to every
            // link, every window) is everything the merge added, the parked
            // part included, not only the bytes that arrived. Before
            // 2026-11-19 only the arriving bytes went on, and the parked part
            // reached nobody: a share's member saw a note's later edits wait
            // for ever on twelve that never left the device that had them.
            let released = match &waited {
                // Changed, so dirty, so resident.
                Some((missing_before, sv_before)) if missing.as_ref() != Some(missing_before) => tree.resident(node_id).and_then(|d| d.diff_since(sv_before).ok()),
                _ => None,
            };
            let after = tree.entry(node_id).cloned();
            // What the merge changed, by the one derivation the browser's
            // vault client makes too (`pimble_crdt::derive_changes`).
            let kinds: Vec<StoreChangeKind> =
                derive_changes(node_id, tree.root(), before.as_ref(), after.as_ref(), effect).into_iter().map(StoreChangeKind::from).collect();
            (effect, kinds, released, announced_entry(node_id, before.as_ref(), after.as_ref()), awaited_roots)
        };

        self.schedule_content_flush(store_id);

        let update_b64 = base64::engine::general_purpose::STANDARD.encode(released.as_deref().unwrap_or(update));
        for kind in kinds {
            for event in index_events_for(&kind) {
                self.enqueue_index_event(store_id, event).await;
            }
            self.broadcast_document_change(store_id, kind, source, Some(update_b64.clone()), entry.clone()).await;
        }

        if effect.structure {
            // A replica created around a placeholder root (a vault twin's)
            // learns its real root from the documents as they arrive, and
            // whoever shows the store learns that a root has.
            self.settle_roots(store_id, &awaited_roots).await;
            match repair {
                Repair::Debounced => self.schedule_repair(store_id),
                Repair::Later => {}
            }
        }

        Ok(effect)
    }

    pub(super) async fn handle_sync_nodes(&self, ext: &Extensions, request: SyncNodesRequest) -> Result<SyncNodesResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Read)?;
        self.require_readable(ext, request.store_id).await?;
        self.reject_if_vault(request.store_id).await?;
        debug!(
            "Sync {} node document(s) in store {} (list unknown: {})",
            request.nodes.len(), request.store_id, request.list_unknown
        );

        let b64 = base64::engine::general_purpose::STANDARD;

        if request.nodes.len() > MAX_SYNC_NODE_CONTENTS {
            return Err(to_rpc_error(format!(
                "syncNodes takes at most {} nodes per request, got {}",
                MAX_SYNC_NODE_CONTENTS,
                request.nodes.len()
            )));
        }

        let manager = self.store_manager.read().await;
        if !manager.is_open(request.store_id) {
            return Err(to_rpc_error(StoreError::NotOpen(request.store_id)));
        }

        // Stateless reconciliation: no per-client sync state is kept. For
        // each document the client names it sends its state vector, and
        // gets back everything this store has beyond it plus this store's
        // own state vector; a document this store does not hold is left
        // out. Tombstones are documents like any other: a deletion is in
        // the document, and a peer that never hears of it brings the node
        // back.
        //
        // A scoped member reconciles its scope: a document outside it is
        // left out exactly as one this store does not hold, and is never
        // listed as unknown.
        //
        // With `max_bytes` the answer stops before the document that would
        // take it past that many bytes of diffs (always answering one), and
        // the documents not answered are listed as `deferred` for the
        // caller to name again: one large canvas then travels alone instead
        // of pushing a batch past what one message carries.
        let reach = Reach::of(&manager, &principal, request.store_id);
        let mut named: HashSet<NodeId> = HashSet::with_capacity(request.nodes.len());
        let mut nodes = Vec::with_capacity(request.nodes.len());
        let mut deferred = Vec::new();
        let mut answered_bytes: u64 = 0;
        for entry in request.nodes {
            named.insert(entry.node_id);
            if !deferred.is_empty() {
                deferred.push(entry.node_id);
                continue;
            }
            if require_in_scope(&reach, entry.node_id, Access::Read).is_err() {
                continue;
            }
            let client_sv = b64
                .decode(&entry.state_vector)
                .map_err(|e| to_rpc_error(format!("Invalid base64: {}", e)))?;
            // Peeked, at rest or not: an equal vector is no proof the caller
            // lacks nothing (a delete moves no vector), so every named
            // document is diffed (docs/DOCS_AT_REST_CONTRACT.md section 6).
            let diff = match manager.node_diff_since(request.store_id, entry.node_id, &client_sv).await {
                Ok(diff) => diff,
                Err(StoreError::NodeNotFound(_)) => continue,
                // A document whose file is gone or broken is left out of the
                // answer, not the whole answer (docs/DOCS_AT_REST_CONTRACT.md
                // section 5): the caller pushes its own copy, which is
                // refused for that document alone.
                Err(e @ StoreError::DocumentUnreadable { .. }) => {
                    tracing::warn!("syncNodes: {e}; left out of the answer");
                    continue;
                }
                Err(e) => return Err(to_rpc_error(e)),
            };
            let state_vector = manager.node_state_vector(request.store_id, entry.node_id).map_err(to_rpc_error)?;
            let diff = b64.encode(&diff);
            let size = diff.len() as u64;
            if request.max_bytes.is_some_and(|max| !nodes.is_empty() && answered_bytes + size > max) {
                deferred.push(entry.node_id);
                continue;
            }
            answered_bytes += size;
            nodes.push(NodeContentDiff {
                node_id: entry.node_id,
                diff,
                state_vector: b64.encode(&state_vector),
            });
        }

        // What the caller did not name is what it does not hold at all (a
        // fresh replica: everything), for it to ask for next.
        let unknown_ids = if request.list_unknown {
            manager
                .doc_ids(request.store_id)
                .map_err(to_rpc_error)?
                .into_iter()
                .filter(|id| !named.contains(id))
                .filter(|id| reach.as_ref().is_none_or(|reach| reach.readable.contains(id)))
                .collect()
        } else {
            Vec::new()
        };

        drop(manager);
        // Judged and stated after the diffs were read: they are of at most
        // the store's format now (docs/FORMAT_GATE_CONTRACT.md section 4), so
        // a store risen since the top of the call refuses the answer instead
        // of sending it.
        let format = self.stamp(ext, request.store_id).await?;
        Ok(SyncNodesResponse { nodes, unknown_ids, deferred, format })
    }

    pub(super) async fn handle_apply_edit(
        &self,
        ext: &Extensions,
        request: ApplyEditRequest,
    ) -> Result<ApplyEditResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        // A commenter's edit of a discussion is judged per document below.
        authorize(&principal, request.store_id, Access::Comment)?;
        self.require_readable(ext, request.store_id).await?;
        self.reject_if_vault(request.store_id).await?;

        let EditOperation::IncrementalChanges { ref changes } = request.operation;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(changes)
            .map_err(|e| to_rpc_error(format!("Invalid base64: {}", e)))?;

        // A write of this device's (a person's, or their agent's) may tell
        // someone they were written to: the document as it was, kept when
        // the write could (`crate::notices`).
        let mut notice_before: Option<Option<Vec<u8>>> = None;
        {
            let manager = self.store_manager.read().await;
            // Held means it has an entry, at rest or not.
            let held = manager.tree(request.store_id).is_ok_and(|tree| tree.is_held(request.node_id));
            if writes_here(ext, &principal) && !is_link_client(&request.client_id) && (crate::notices::may_mention(&bytes) || (held && manager.is_discussion(request.store_id, request.node_id))) {
                notice_before = Some(manager.node_doc_bytes(request.store_id, request.node_id).await.ok());
            }
            // A document the store holds is judged by where it is; one it
            // does not hold yet, by the parent its first update names (a
            // create is the node's document and the parent's list, and a
            // member may make one under a parent they may write).
            let judged_by = if held { Some(request.node_id) } else { parent_named_by(&bytes) };
            let reach = Reach::of(&manager, &principal, request.store_id);
            if held {
                // An editor's write, or a commenter's of a discussion
                // (docs/DISCUSSIONS_CONTRACT.md section 7).
                require_doc_write(&manager, &principal, &reach, request.store_id, request.node_id)?;
            } else {
                // A new document: an editor's, under a parent they may write
                // (a commenter starts a discussion with `createAttachment`).
                authorize(&principal, request.store_id, Access::Write)?;
                if let Some(reach) = &reach {
                    match judged_by {
                        Some(id) => reach.require(id, Access::Write)?,
                        None => return Err(no_grant_for_document_error()),
                    }
                }
            }
            // A relayed edit is not this device's write: a reader's replica
            // receives everything (`is_link_client`). A discussion is judged
            // as one: a commenter's replica writes it.
            if !is_link_client(&request.client_id) {
                if let Some(id) = judged_by {
                    let discussion = held && manager.is_discussion(request.store_id, id);
                    let refused = if discussion { manager.comment_refused(request.store_id, &[id]) } else { manager.write_refused(request.store_id, &[id]) };
                    if refused {
                        return Err(if discussion || manager.comment_refused(request.store_id, &[id]) { read_only_error() } else { comment_only_error() });
                    }
                }
            }
        }
        // Nothing goes inside an internal node (docs/THEMES_CONTRACT.md
        // section 3.1a), judged with the merge. A relayed edit was judged
        // where it was made, and refusing one here would leave two replicas
        // apart for good.
        let placement = if is_link_client(&request.client_id) { Placement::Relayed } else { Placement::Judged };

        // Merged, persisted on the flush debounce, broadcast with the same
        // bytes (never re-encoded or reinterpreted), indexed, repaired: all
        // in one place, shared with the links.
        let effect = self
            .apply_node_update_from(
                request.store_id,
                request.node_id,
                &bytes,
                Writer { client_id: Some(&request.client_id), format: self.sent_format(ext, request.format) },
                Repair::Debounced,
                placement,
            )
            .await?;

        // A person's content edit stamps the node's `modified_at`: as a tree
        // edit of the server's own, coalesced with the flush so a burst of
        // keystrokes is one stamp, not one each. A link relaying a peer's
        // edit is not a person: the stamp was made where the edit was, and
        // travels as its own update.
        if (effect.content || effect.data) && !is_link_client(&request.client_id) {
            self.note_content_edit(request.store_id, request.node_id);
        }
        if let Some(before) = notice_before {
            if effect.changed {
                self.notice_write(request.store_id, request.node_id, before);
            }
        }
        if effect.changed {
            self.note_write(&principal, request.store_id, request.node_id).await;
        }

        Ok(ApplyEditResponse {})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pimble_core::Place;
    use pimble_crdt::Tree;

    const T0: &str = "2026-09-18T10:00:00Z";
    const T1: &str = "2026-09-18T10:00:01Z";

    fn replica_of(tree: &Tree) -> Tree {
        let docs = tree.ids().into_iter().map(|id| (id, NodeDoc::load(&tree.resident(id).unwrap().save()).unwrap())).collect();
        Tree::from_docs(tree.root(), docs)
    }

    /// A tree edit that wrote one document in several transactions (a
    /// create, then its tags and a custom key) is broadcast as one update
    /// per document, and a peer merging the merged update ends up exactly
    /// where it would applying each transaction in turn.
    #[test]
    fn coalesce_edit_merges_a_documents_transactions_into_one_update() {
        let root = NodeId::new();
        let mut tree = Tree::new(root, "Store", T0).unwrap();
        let mut by_turns = replica_of(&tree);
        let mut merged = replica_of(&tree);

        let x = NodeId::new();
        let mut edit = tree.add_node(x, Some(root), Place::Last, "document", "X", T0).unwrap();
        edit.touched.extend(tree.set_tags(x, &["a".into(), "b".into()], T1).unwrap().touched);
        edit.touched.extend(tree.set_custom(x, "icon", &serde_json::json!("star"), T1).unwrap().touched);
        edit.touched.extend(tree.set_title(x, "Renamed", T1).unwrap().touched);
        assert_eq!(edit.touched.iter().filter(|(id, _)| *id == x).count(), 4);

        for (id, update) in &edit.touched {
            by_turns.apply_update(*id, update).unwrap();
        }
        let coalesced = coalesce_edit(&edit);
        assert_eq!(coalesced.iter().map(|(id, _)| *id).collect::<Vec<_>>(), vec![x, root], "each once, first touched first");
        for (id, update) in &coalesced {
            assert!(merged.apply_update(*id, update).unwrap().changed);
        }

        for id in [x, root] {
            let a = by_turns.resident(id).unwrap();
            let b = merged.resident(id).unwrap();
            assert_eq!(a.fields().ok(), b.fields().ok(), "document {id}");
            assert_eq!(a.children(), b.children(), "document {id}");
            assert_eq!(a.state_vector(), b.state_vector(), "document {id}");
        }
        let fields = merged.resident(x).unwrap().fields().unwrap();
        assert_eq!(fields.title, "Renamed");
        assert_eq!(fields.tags, vec!["a", "b"]);
        assert_eq!(fields.custom.get("icon"), Some(&serde_json::json!("star")));
        assert_eq!(merged.get_children(root).unwrap(), vec![x]);
    }
}
