//! CRDT-backed store document for tree structure and node metadata
//!
//! A single yrs document per store containing:
//! - Tree structure (parent-child relationships, children ordering)
//! - Node metadata (title, type, tags, custom fields, timestamps)
//! - Node existence (create/delete)

use std::collections::HashMap;

use pimble_core::NodeId;
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{
    Array, ArrayPrelim, ArrayRef, Doc, Map, MapPrelim, MapRef, OffsetKind, Options, Out, ReadTxn,
    StateVector, Transact, TransactionMut, Update,
};

use crate::error::{CrdtError, Result};

mod repair;
mod touched;

use touched::Touched;

/// Information about a node read from the store document
#[derive(Debug, Clone)]
pub struct NodeInfo {
    pub id: NodeId,
    pub parent_id: Option<NodeId>,
    pub node_type: String,
    pub title: String,
    pub tags: Vec<String>,
    pub custom: HashMap<String, serde_json::Value>,
    pub created_at: String,
    pub modified_at: String,
}

/// Issues found during tree validation. Every variant here is exactly one of the
/// conditions [`StoreDocument::repair`] fixes (docs/history/HARDENING_CONTRACT.md decision 9):
/// after a successful `repair`, `validate_tree` on the same document is always empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeIssue {
    /// A node's `parent_id` names a node that doesn't exist in the document (including
    /// naming itself): its effective parent defaults to the root.
    OrphanNode { node_id: NodeId, missing_parent: NodeId },
    /// A node (not the root) has no `parent_id` at all.
    DetachedNode { node_id: NodeId },
    /// A children list names a node id that doesn't exist in the document.
    MissingChild { parent_id: NodeId, child_id: NodeId },
    /// The same child id appears more than once within one parent's own children list.
    DuplicateInList { parent_id: NodeId, child_id: NodeId },
    /// A children list names a child whose effective parent (by `parent_id`, after cycle
    /// resolution) is a different node — this entry is in the wrong list.
    WrongList { parent_id: NodeId, child_id: NodeId, effective_parent: NodeId },
    /// A node has an effective parent, but that parent's children list is missing it.
    MissingFromList { parent_id: NodeId, child_id: NodeId },
    /// The root node id appears in some parent's children list.
    RootInList { parent_id: NodeId },
    /// A cycle in the effective-parent chain (none of these nodes' chains reach the root).
    Cycle { node_ids: Vec<NodeId> },
    /// Node documents only (`Tree`, docs/MOVE_CONTRACT.md "Repair"): `parent_id`'s list
    /// names `child_id`, whose stored `parent_id` (`stored_parent`; `None` when it has
    /// none) was written on its own (no `placed_under` agreeing with it, and the
    /// destination's list does not name the node) and would take it out of a share that
    /// list is in. The list wins: the node's effective parent is `parent_id` and its
    /// `parent_id` is rewritten to it, placed. Reported instead of the `OrphanNode` or
    /// `DetachedNode` the stored value would otherwise be.
    LeavesShare { parent_id: NodeId, child_id: NodeId, stored_parent: Option<NodeId> },
}

/// What [`StoreDocument::repair`] changed: the yrs update its transaction
/// produced (to broadcast and forward like any other store update) and the
/// node entries it touched (docs/history/HARDENING_CONTRACT.md decision 9).
#[derive(Debug, Clone)]
pub struct TreeRepair {
    pub update: Vec<u8>,
    pub touched: Vec<NodeId>,
}

/// What merging a peer's update into the store document changed
/// (docs/history/HARDENING_CONTRACT.md decision 8): `changed` is `false` exactly when every part
/// of the update was already reflected in this document — a yrs v1 update is never
/// actually empty (see [`crate::sync_util`]), so this is computed from the merging
/// transaction's own before/after state and delete set, never from the update's byte
/// length. `touched` is the node ids the update created, deleted, or modified; it is
/// non-empty only when `changed` is `true`.
#[derive(Debug, Clone)]
pub struct StoreUpdateEffect {
    pub changed: bool,
    pub touched: Vec<NodeId>,
}

/// Read-only analysis of the tree's current shape, shared by
/// [`StoreDocument::validate_tree`] and [`StoreDocument::repair`] so the two can never
/// drift apart: `validate_tree` reports exactly the issues, `repair` applies exactly the
/// fixes computed alongside them.
struct TreeAnalysis {
    issues: Vec<TreeIssue>,
    /// `(node, new_parent)` pairs whose stored `parent_id` needs to change (decision 9
    /// step 3). Empty when nothing needs a parent rewrite.
    parent_rewrites: Vec<(NodeId, NodeId)>,
    /// Per-owner children-list surgery (decision 9 steps 4-5): `remove_indices` are raw
    /// indices into the *current* stored array, in descending order (so removing one
    /// doesn't shift the position of another still to be removed); `appends` are
    /// children to add at the end. Entries not named here are left completely alone —
    /// deliberately a targeted edit rather than a wholesale clear-and-rebuild, so that
    /// two replicas repairing the same already-correct entries never manufacture a fresh
    /// (and then duplicate, once exchanged) copy of them.
    list_rewrites: Vec<(NodeId, Vec<usize>, Vec<NodeId>)>,
}

/// A CRDT-backed store document managing tree structure and node metadata.
///
/// Schema (a yrs `Doc` built with `OffsetKind::Utf16`, matching `ContentDoc`):
/// ```text
/// root map "meta":  { name: String, root_node_id: String }
/// root map "nodes": { <node-id>: Map {
///     parent_id: String | absent,
///     node_type: String, title: String,
///     created_at: String (rfc3339), modified_at: String (rfc3339),
///     tags: Array<String>,
///     custom: Map<String, String (json)>,
///     children: Array<String (node-id)>
/// } }
/// ```
pub struct StoreDocument {
    doc: Doc,
    /// Root map "meta", resolved once at construction. `Doc::get_or_insert_map`
    /// opens its own write transaction, so it must never run while a caller holds
    /// one; caching the handles here makes every method single-transaction.
    meta: MapRef,
    /// Root map "nodes", resolved once at construction (see `meta`).
    nodes: MapRef,
}

impl StoreDocument {
    /// Create a new store document with a root folder node.
    pub fn new(name: &str, root_node_id: NodeId) -> Result<Self> {
        let this = Self::empty();

        let mut txn = this.doc.transact_mut();
        this.meta().insert(&mut txn, "name", name.to_string());
        this.meta().insert(&mut txn, "root_node_id", root_node_id.to_string());

        let now = chrono::Utc::now().to_rfc3339();
        let root_key = root_node_id.to_string();
        let node_map = this.nodes().insert(&mut txn, root_key, MapPrelim::default());
        // parent_id is absent for root
        node_map.insert(&mut txn, "node_type", "folder".to_string());
        node_map.insert(&mut txn, "title", name.to_string());
        node_map.insert(&mut txn, "created_at", now.clone());
        node_map.insert(&mut txn, "modified_at", now);
        node_map.insert(&mut txn, "tags", ArrayPrelim::default());
        node_map.insert(&mut txn, "custom", MapPrelim::default());
        node_map.insert(&mut txn, "children", ArrayPrelim::default());
        drop(txn);

        Ok(this)
    }

    /// Load a store document from bytes (a yrs v1 update: a full snapshot or any
    /// update). Empty bytes produce an empty document.
    pub fn load(bytes: &[u8]) -> Result<Self> {
        let this = Self::empty();
        if bytes.is_empty() {
            return Ok(this);
        }
        let update = Update::decode_v1(bytes).map_err(|e| CrdtError::Yrs(e.to_string()))?;
        this.doc
            .transact_mut()
            .apply_update(update)
            .map_err(|e| CrdtError::Yrs(e.to_string()))?;
        Ok(this)
    }

    /// An empty yrs `Doc`, UTF-16 offsets, no root content populated yet.
    fn empty() -> Self {
        let options = Options {
            offset_kind: OffsetKind::Utf16,
            ..Default::default()
        };
        let doc = Doc::with_options(options);
        let meta = doc.get_or_insert_map("meta");
        let nodes = doc.get_or_insert_map("nodes");
        Self { doc, meta, nodes }
    }

    fn meta(&self) -> MapRef {
        self.meta.clone()
    }

    fn nodes(&self) -> MapRef {
        self.nodes.clone()
    }

    /// Full snapshot: the v1 update encoding of the whole document from an empty state
    /// vector. Round-trips through [`StoreDocument::load`].
    pub fn save(&self) -> Vec<u8> {
        self.doc
            .transact()
            .encode_state_as_update_v1(&StateVector::default())
    }

    /// This document's state vector, v1-encoded.
    pub fn state_vector(&self) -> Vec<u8> {
        self.doc.transact().state_vector().encode_v1()
    }

    /// Everything this document has that a peer at `state_vector` (v1-encoded) lacks.
    pub fn diff_since(&self, state_vector: &[u8]) -> Result<Vec<u8>> {
        let sv =
            StateVector::decode_v1(state_vector).map_err(|e| CrdtError::Yrs(e.to_string()))?;
        Ok(self.doc.transact().encode_diff_v1(&sv))
    }

    /// Merge a peer's v1 update — a broadcast delta, a reconciliation diff, or a whole
    /// snapshot — into this document. Returns whether it changed anything and the ids of
    /// every node entry it touched (created, deleted, or modified — metadata, tags,
    /// custom fields, tree position, or children order), so a caller can feed them to a
    /// search index without having to diff the tree itself
    /// (docs/SYNC_CONTRACT.md decision 9; the `changed` flag is decision 8 of
    /// docs/history/HARDENING_CONTRACT.md).
    ///
    /// The touched ids come from a [`Touched`] observing the `nodes` map for this one
    /// update only. `changed` comes from the same transaction's before/after state
    /// and delete set, not from `touched`: a no-op update by construction touches
    /// nothing, but relying on that alone would wrongly call a real edit confined to
    /// `meta` (outside `nodes`) a no-op too.
    pub fn apply_update(&mut self, update: &[u8]) -> Result<StoreUpdateEffect> {
        let update = Update::decode_v1(update).map_err(|e| CrdtError::Yrs(e.to_string()))?;

        let touched = Touched::observe(&self.nodes);

        let changed = {
            let mut txn = self.doc.transact_mut();
            txn.apply_update(update).map_err(|e| CrdtError::Yrs(e.to_string()))?;
            *txn.before_state() != *txn.after_state() || !txn.delete_set().is_empty()
        };

        let touched_ids = touched.ids();
        Ok(StoreUpdateEffect { changed, touched: touched_ids })
    }

    /// Computes [`StoreDocument::diff_since`] against `remote_sv` and returns it only if
    /// it tells the peer something it doesn't already know
    /// (docs/history/HARDENING_CONTRACT.md decision 7): a struct beyond `remote_sv`, or one of
    /// our deletions missing from `remote_diff`'s delete set. `remote_diff` is the diff
    /// the peer just sent us (from its own `diff_since` against our last-known state) —
    /// decoded here only for its delete set, never applied. `None` when the peer already
    /// has everything, which a bare `diff_since(remote_sv).is_empty()` check can never
    /// detect (see [`crate::sync_util`]).
    pub fn diff_if_peer_lacks_it(&self, remote_sv: &[u8], remote_diff: &[u8]) -> Result<Option<Vec<u8>>> {
        let local_diff = self.diff_since(remote_sv)?;
        if crate::sync_util::peer_lacks_something(&local_diff, remote_diff)? {
            Ok(Some(local_diff))
        } else {
            Ok(None)
        }
    }

    /// Get the root node ID.
    pub fn root_node_id(&self) -> Result<NodeId> {
        let txn = self.doc.transact();
        let s = Self::string_value(self.meta().get(&txn, "root_node_id"))
            .ok_or_else(|| CrdtError::KeyNotFound("root_node_id".into()))?;
        NodeId::parse(&s).map_err(|e| CrdtError::Serialization(e.to_string()))
    }

    /// Get the MapRef for a specific node entry.
    fn node_map<T: ReadTxn>(&self, txn: &T, node_id: NodeId) -> Result<MapRef> {
        match self.nodes().get(txn, &node_id.to_string()) {
            Some(Out::YMap(m)) => Ok(m),
            _ => Err(CrdtError::KeyNotFound(format!("node {}", node_id))),
        }
    }

    /// Get the children ArrayRef for a node.
    fn children_array<T: ReadTxn>(&self, txn: &T, node_id: NodeId) -> Result<ArrayRef> {
        let node_map = self.node_map(txn, node_id)?;
        match node_map.get(txn, "children") {
            Some(Out::YArray(a)) => Ok(a),
            _ => Err(CrdtError::KeyNotFound("children".into())),
        }
    }

    /// Add a new node to the store document.
    pub fn add_node(
        &mut self,
        id: NodeId,
        parent_id: Option<NodeId>,
        node_type: &str,
        title: &str,
    ) -> Result<()> {
        let mut txn = self.doc.transact_mut();
        let key = id.to_string();

        if self.nodes().get(&txn, &key).is_some() {
            return Err(CrdtError::Serialization(format!("Node {} already exists", id)));
        }

        // Resolve the parent's children array before creating anything, so a missing
        // parent fails loud without leaving a half-created node behind.
        let parent_children = match parent_id {
            Some(pid) => Some(self.children_array(&txn, pid)?),
            None => None,
        };

        let now = chrono::Utc::now().to_rfc3339();
        let node_map = self.nodes().insert(&mut txn, key, MapPrelim::default());
        if let Some(pid) = parent_id {
            node_map.insert(&mut txn, "parent_id", pid.to_string());
        }
        node_map.insert(&mut txn, "node_type", node_type.to_string());
        node_map.insert(&mut txn, "title", title.to_string());
        node_map.insert(&mut txn, "created_at", now.clone());
        node_map.insert(&mut txn, "modified_at", now);
        node_map.insert(&mut txn, "tags", ArrayPrelim::default());
        node_map.insert(&mut txn, "custom", MapPrelim::default());
        node_map.insert(&mut txn, "children", ArrayPrelim::default());

        if let Some(children) = parent_children {
            children.push_back(&mut txn, id.to_string());
        }

        Ok(())
    }

    /// Remove a node from the store document.
    pub fn remove_node(&mut self, id: NodeId) -> Result<()> {
        let mut txn = self.doc.transact_mut();

        let parent_id = self.parent_id_of(&txn, id)?;
        if let Some(pid) = parent_id {
            // The parent may already be gone: a batch subtree delete removes several
            // nodes in one pass, and on a merge that hasn't been repaired yet
            // (docs/history/HARDENING_CONTRACT.md decision 9) a node's stored `parent_id` can
            // point somewhere its children-list membership doesn't match, so no
            // ordering of the batch is guaranteed safe otherwise. If the parent's
            // entry is gone there is nothing to clean up — not an error.
            if let Ok(children) = self.children_array(&txn, pid) {
                Self::remove_from_children_list(&children, &mut txn, id);
            }
        }

        self.nodes().remove(&mut txn, &id.to_string());

        Ok(())
    }

    /// Move a node to a new parent at a specific position.
    pub fn move_node(
        &mut self,
        id: NodeId,
        new_parent_id: NodeId,
        position: Option<usize>,
    ) -> Result<()> {
        let mut txn = self.doc.transact_mut();

        let old_parent_id = self
            .parent_id_of(&txn, id)?
            .ok_or_else(|| CrdtError::Serialization("Cannot move root node".into()))?;

        Self::remove_from_children_list(&self.children_array(&txn, old_parent_id)?, &mut txn, id);

        let children = self.children_array(&txn, new_parent_id)?;
        let len = children.len(&txn);
        let pos = position.map(|p| (p as u32).min(len)).unwrap_or(len);
        children.insert(&mut txn, pos, id.to_string());

        let node_map = self.node_map(&txn, id)?;
        node_map.insert(&mut txn, "parent_id", new_parent_id.to_string());
        let now = chrono::Utc::now().to_rfc3339();
        node_map.insert(&mut txn, "modified_at", now);

        Ok(())
    }

    /// Set the title of a node.
    pub fn set_title(&mut self, id: NodeId, title: &str) -> Result<()> {
        let mut txn = self.doc.transact_mut();
        let node_map = self.node_map(&txn, id)?;
        node_map.insert(&mut txn, "title", title.to_string());
        let now = chrono::Utc::now().to_rfc3339();
        node_map.insert(&mut txn, "modified_at", now);
        Ok(())
    }

    /// Set the tags of a node.
    pub fn set_tags(&mut self, id: NodeId, tags: &[String]) -> Result<()> {
        let mut txn = self.doc.transact_mut();
        let node_map = self.node_map(&txn, id)?;
        // Replace the tags array wholesale, same as before.
        let tags_array = node_map.insert(&mut txn, "tags", ArrayPrelim::default());
        for tag in tags {
            tags_array.push_back(&mut txn, tag.clone());
        }
        let now = chrono::Utc::now().to_rfc3339();
        node_map.insert(&mut txn, "modified_at", now);
        Ok(())
    }

    /// Set a custom metadata field on a node.
    pub fn set_custom(&mut self, id: NodeId, key: &str, value: &serde_json::Value) -> Result<()> {
        let mut txn = self.doc.transact_mut();
        let node_map = self.node_map(&txn, id)?;
        let custom = match node_map.get(&txn, "custom") {
            Some(Out::YMap(m)) => m,
            _ => return Err(CrdtError::KeyNotFound("custom".into())),
        };
        // Store as JSON string for simplicity with complex values
        let json_str = serde_json::to_string(value).map_err(|e| CrdtError::Serialization(e.to_string()))?;
        custom.insert(&mut txn, key.to_string(), json_str);
        let now = chrono::Utc::now().to_rfc3339();
        node_map.insert(&mut txn, "modified_at", now);
        Ok(())
    }

    /// Get node info from the store document.
    pub fn get_node_info(&self, id: NodeId) -> Result<NodeInfo> {
        let txn = self.doc.transact();
        let node_map = self.node_map(&txn, id)?;

        let parent_id = self.parent_id_of(&txn, id)?;
        let node_type = Self::string_value(node_map.get(&txn, "node_type")).unwrap_or_default();
        let title = Self::string_value(node_map.get(&txn, "title")).unwrap_or_default();
        let created_at = Self::string_value(node_map.get(&txn, "created_at")).unwrap_or_default();
        let modified_at = Self::string_value(node_map.get(&txn, "modified_at")).unwrap_or_default();

        let tags = match node_map.get(&txn, "tags") {
            Some(Out::YArray(a)) => a
                .iter(&txn)
                .filter_map(|out| Self::string_value(Some(out)))
                .collect(),
            _ => Vec::new(),
        };

        let custom = match node_map.get(&txn, "custom") {
            Some(Out::YMap(m)) => {
                let mut custom = HashMap::new();
                for (key, value) in m.iter(&txn) {
                    if let Out::Any(any) = value {
                        if let Ok(s) = String::try_from(any) {
                            if let Ok(parsed) = serde_json::from_str(&s) {
                                custom.insert(key.to_string(), parsed);
                            }
                        }
                    }
                }
                custom
            }
            _ => HashMap::new(),
        };

        Ok(NodeInfo {
            id,
            parent_id,
            node_type,
            title,
            tags,
            custom,
            created_at,
            modified_at,
        })
    }

    /// Get the ordered children of a node.
    pub fn get_children(&self, id: NodeId) -> Result<Vec<NodeId>> {
        let txn = self.doc.transact();
        let children = self.children_array(&txn, id)?;
        Ok(children
            .iter(&txn)
            .filter_map(|out| Self::string_value(Some(out)))
            .filter_map(|s| NodeId::parse(&s).ok())
            .collect())
    }

    /// List all node IDs in the store document.
    pub fn list_node_ids(&self) -> Result<Vec<NodeId>> {
        let txn = self.doc.transact();
        Ok(self
            .nodes()
            .keys(&txn)
            .filter_map(|k| NodeId::parse(k).ok())
            .collect())
    }

    /// Check if a node exists in the store document.
    pub fn has_node(&self, id: NodeId) -> bool {
        let txn = self.doc.transact();
        matches!(self.nodes().get(&txn, &id.to_string()), Some(Out::YMap(_)))
    }


    /// Update the modified_at timestamp of a node to now.
    pub fn touch_modified(&mut self, id: NodeId) -> Result<()> {
        let mut txn = self.doc.transact_mut();
        let node_map = self.node_map(&txn, id)?;
        let now = chrono::Utc::now().to_rfc3339();
        node_map.insert(&mut txn, "modified_at", now);
        Ok(())
    }

    /// Set the node type of a node.
    pub fn set_node_type(&mut self, id: NodeId, node_type: &str) -> Result<()> {
        let mut txn = self.doc.transact_mut();
        let node_map = self.node_map(&txn, id)?;
        node_map.insert(&mut txn, "node_type", node_type.to_string());
        Ok(())
    }

    /// Set the parent_id of a node (used during migration).
    pub fn set_parent_id(&mut self, id: NodeId, parent_id: Option<NodeId>) -> Result<()> {
        let mut txn = self.doc.transact_mut();
        let node_map = self.node_map(&txn, id)?;
        if let Some(pid) = parent_id {
            node_map.insert(&mut txn, "parent_id", pid.to_string());
        }
        Ok(())
    }

    /// Append a child to a node's children list (used during migration).
    pub fn append_child(&mut self, parent_id: NodeId, child_id: NodeId) -> Result<()> {
        let mut txn = self.doc.transact_mut();
        let children = self.children_array(&txn, parent_id)?;
        children.push_back(&mut txn, child_id.to_string());
        Ok(())
    }

    /// Set timestamps on a node (used during migration).
    pub fn set_timestamps(&mut self, id: NodeId, created_at: &str, modified_at: &str) -> Result<()> {
        let mut txn = self.doc.transact_mut();
        let node_map = self.node_map(&txn, id)?;
        node_map.insert(&mut txn, "created_at", created_at.to_string());
        node_map.insert(&mut txn, "modified_at", modified_at.to_string());
        Ok(())
    }

    /// Add a bare node entry (no parent link, no children append) for migration.
    pub fn add_node_bare(
        &mut self,
        id: NodeId,
        node_type: &str,
        title: &str,
        created_at: &str,
        modified_at: &str,
    ) -> Result<()> {
        let mut txn = self.doc.transact_mut();
        let key = id.to_string();
        let node_map = self.nodes().insert(&mut txn, key, MapPrelim::default());
        node_map.insert(&mut txn, "node_type", node_type.to_string());
        node_map.insert(&mut txn, "title", title.to_string());
        node_map.insert(&mut txn, "created_at", created_at.to_string());
        node_map.insert(&mut txn, "modified_at", modified_at.to_string());
        node_map.insert(&mut txn, "tags", ArrayPrelim::default());
        node_map.insert(&mut txn, "custom", MapPrelim::default());
        node_map.insert(&mut txn, "children", ArrayPrelim::default());
        Ok(())
    }

    /// The raw string contents of a node's children array, in order, exactly as
    /// stored -- including any duplicate, dangling, or otherwise invalid entries
    /// `analyze` needs to see to report and fix them.
    fn raw_children_strings<T: ReadTxn>(&self, txn: &T, id: NodeId) -> Result<Vec<String>> {
        let children = self.children_array(txn, id)?;
        Ok(children.iter(txn).filter_map(|out| Self::string_value(Some(out))).collect())
    }

    // ── Private helpers ─────────────────────────────────────────────

    fn parent_id_of<T: ReadTxn>(&self, txn: &T, id: NodeId) -> Result<Option<NodeId>> {
        let node_map = self.node_map(txn, id)?;
        match Self::string_value(node_map.get(txn, "parent_id")) {
            Some(s) => NodeId::parse(&s)
                .map(Some)
                .map_err(|e| CrdtError::Serialization(e.to_string())),
            None => Ok(None),
        }
    }

    fn string_value(out: Option<Out>) -> Option<String> {
        match out {
            Some(Out::Any(any)) => String::try_from(any).ok(),
            _ => None,
        }
    }

    fn remove_from_children_list(children: &ArrayRef, txn: &mut TransactionMut, child_id: NodeId) {
        let child_str = child_id.to_string();
        let len = children.len(txn);
        for i in (0..len).rev() {
            if let Some(Out::Any(any)) = children.get(txn, i) {
                if let Ok(s) = String::try_from(any) {
                    if s == child_str {
                        children.remove(txn, i);
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
