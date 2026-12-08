//! The store's node documents: the tree over them, merging updates into
//! them, reading nodes out of them, and writing them to disk.

use std::path::PathBuf;

use chrono::Utc;
use pimble_core::{Node, NodeId};
use pimble_crdt::{DocMut, NodeUpdateEffect, Tree, TreeEdit};
use tracing::debug;

use super::LocalStore;
use crate::error::{Result, StoreError};

impl LocalStore {
    /// The tree over this store's documents.
    pub fn tree(&self) -> &Tree {
        &self.tree
    }

    /// The tree, to edit. Nothing edited through it is marked dirty: call
    /// [`LocalStore::mark_dirty`] for every id the resulting `TreeEdit`
    /// names, or nothing of it reaches disk.
    pub fn tree_mut(&mut self) -> &mut Tree {
        &mut self.tree
    }

    /// A held document (a node, a tombstone or one whose content arrived
    /// before its place), to edit: marked dirty at once, since a caller
    /// asking for `&mut` is about to change it. `NodeNotFound` when no
    /// document is held under `node_id`.
    pub fn node_doc(&mut self, node_id: NodeId) -> Result<DocMut<'_>> {
        let doc = self.tree.doc_mut(node_id).ok_or(StoreError::NodeNotFound(node_id))?;
        self.dirty.insert(node_id);
        Ok(doc)
    }

    /// Merge a peer's update (a delta, a reconciliation diff, or a whole
    /// snapshot) into `node_id`'s document, creating the document when
    /// nothing is held under that id (so authorise first: an update for any
    /// id makes a document). A no-op merge (decision 8 of
    /// docs/history/HARDENING_CONTRACT.md — every part of `update` already
    /// reflected here) marks nothing dirty. Nothing is repaired or stamped
    /// here: the caller applies a batch, then runs `repair_tree` once when
    /// any effect reports `structure`.
    pub fn apply_node_update(&mut self, node_id: NodeId, update: &[u8]) -> Result<NodeUpdateEffect> {
        let effect = self.tree.apply_update(node_id, update).map_err(StoreError::from)?;
        // An update that only parks (it waits behind a gap) changes nothing
        // integrated, but the saved document carries it: it has to reach the
        // disk like any change. Before 2026-11-22 it did only when something
        // else changed the document, so a restart could lose it after a
        // link had recorded reading the entry that brought it
        // (docs/ONE_CODEBASE_CONTRACT.md, "Built: wave 0").
        let parked = !effect.changed && self.tree.doc(node_id).is_some_and(|doc| doc.missing().is_some());
        if effect.changed || parked {
            self.dirty.insert(node_id);
        }
        Ok(effect)
    }

    /// v1-encoded state vector of `node_id`'s document, from its entry (the
    /// vault link's catch-up asks it of every document; nothing is encoded).
    /// `NodeNotFound` when no document is held under the id (a tombstone is
    /// held).
    pub fn node_state_vector(&self, node_id: NodeId) -> Result<Vec<u8>> {
        let entry = self.tree.entry(node_id).ok_or(StoreError::NodeNotFound(node_id))?;
        Ok(entry.state_vector.clone())
    }

    /// Everything `node_id`'s document has that a peer at `state_vector`
    /// (v1-encoded) lacks. `NodeNotFound` as for `node_state_vector`.
    pub fn node_diff_since(&self, node_id: NodeId, state_vector: &[u8]) -> Result<Vec<u8>> {
        let doc = self.tree.doc(node_id).ok_or(StoreError::NodeNotFound(node_id))?;
        doc.diff_since(state_vector).map_err(StoreError::from)
    }

    /// Every held document's id, tombstones and content-only documents
    /// included: what sync names.
    pub fn doc_ids(&self) -> Vec<NodeId> {
        self.tree.ids()
    }

    /// Every undeleted node's id.
    pub fn list_node_ids(&self) -> Vec<NodeId> {
        self.tree.list_node_ids()
    }

    /// Mark `node_id`'s document as needing a flush (an edit made through
    /// `tree_mut`).
    pub fn mark_dirty(&mut self, node_id: NodeId) {
        self.dirty.insert(node_id);
    }

    pub(super) fn mark_edit_dirty(&mut self, edit: &TreeEdit) {
        self.dirty.extend(edit.node_ids());
    }

    /// Get a node by ID (`Tree::node`: its fields, its children and its
    /// whole document as the content, `access` left `Full` for the server
    /// that answers to judge per caller). `NodeNotFound` for an id with no
    /// document, a tombstone, or a document whose `node` root has not
    /// arrived yet.
    pub fn get_node(&self, node_id: NodeId) -> Result<Node> {
        self.tree.node(node_id).map_err(|_| StoreError::NodeNotFound(node_id))
    }

    /// [`LocalStore::get_node`] without requiring the node to be live, for
    /// "Recently Deleted..." (`Tree::node_any`: fields only, content and
    /// children empty). `NodeNotFound` only for an id with no document at
    /// all, or whose `node` root has not arrived.
    pub fn get_node_any(&self, node_id: NodeId) -> Result<Node> {
        self.tree.node_any(node_id).ok_or(StoreError::NodeNotFound(node_id))
    }

    /// Flush all changes to disk: each dirty document's snapshot, written
    /// atomically after merging in whatever another computer put in its file
    /// since this process last read or wrote it (docs/STORE_FOLDERS_CONTRACT.md
    /// rule 2: a write never loses another computer's edit), then the
    /// manifest when it changed.
    ///
    /// The manifest is not rewritten for its `modified_at` alone on every
    /// flush any more (2026-11-19): in a synced folder each rewrite is a
    /// change every other computer merges, and two computers rewriting it at
    /// once is how a sync tool makes conflict copies. Its `modified_at`
    /// follows the documents to within ten minutes.
    pub async fn flush(&mut self) -> Result<()> {
        let dirty: Vec<NodeId> = self.dirty.iter().copied().collect();
        let wrote = !dirty.is_empty();
        for node_id in dirty {
            self.write_node(node_id).await?;
            self.dirty.remove(&node_id);
        }

        let stale = Utc::now() - chrono::Duration::minutes(10);
        if self.manifest_changed() || (wrote && self.manifest_base.modified_at < stale) {
            self.manifest.modified_at = Utc::now();
            self.write_manifest().await?;
        }

        debug!("Flushed store {} to disk", self.id);
        Ok(())
    }

    /// Put `ids` on the disk now: each one not written yet is written (as
    /// [`LocalStore::flush`] writes it), and every one's file is synced, with
    /// the directory holding them. What a link calls before it records that
    /// it has read through changes to these documents
    /// (docs/ONE_CODEBASE_CONTRACT.md wave 0): a read position is never
    /// ahead of what the disk holds, so a crash can only make it read again.
    /// A document this store does not hold is skipped.
    pub async fn flush_nodes_durably(&mut self, ids: &[NodeId]) -> Result<()> {
        for &node_id in ids {
            if self.dirty.contains(&node_id) {
                self.write_node(node_id).await?;
                self.dirty.remove(&node_id);
            }
        }
        for &node_id in ids {
            self.disk.sync_file(self.node_doc_path(node_id)).await?;
        }
        self.disk.sync_dir(self.path.join(Self::NODES_DIR)).await;
        Ok(())
    }

    /// Get children of a node
    pub fn get_children(&self, node_id: NodeId) -> Result<Vec<Node>> {
        let children_ids = self.tree.get_children(node_id).map_err(|_| StoreError::NodeNotFound(node_id))?;
        children_ids.into_iter().map(|child_id| self.get_node(child_id)).collect()
    }

    pub(super) fn node_doc_path(&self, node_id: NodeId) -> PathBuf {
        self.path.join(Self::NODES_DIR).join(format!("{}.yrs", node_id))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use super::*;
    use crate::local::now;
    use crate::local::test_support::*;
    use pimble_core::Place;
    use pimble_crdt::NodeDoc;
    use pimble_host::disk::testfs as tfs;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_list_node_ids() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");

        let mut store = LocalStore::create(&store_path, "Test Store").await.unwrap();
        let root_id = store.root_node_id();

        let (doc1_id, _) = store.create_node(Node::document("Doc 1"), Some(root_id)).unwrap();
        let (doc2_id, _) = store.create_node(Node::document("Doc 2"), Some(root_id)).unwrap();

        let ids = store.list_node_ids();
        assert_eq!(ids.len(), 3); // root + 2 docs
        assert!(ids.contains(&root_id));
        assert!(ids.contains(&doc1_id));
        assert!(ids.contains(&doc2_id));
    }

    #[tokio::test]
    async fn test_content_update_apply_and_reopen() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");

        let doc_id;
        {
            let mut store = LocalStore::create(&store_path, "Test Store").await.unwrap();
            let root_id = store.root_node_id();

            let node = Node::document("Content Doc");
            doc_id = store.create_node(node, Some(root_id)).unwrap().0;

            // Seed the node with a content snapshot, the importer's way.
            let base = NodeDoc::from_plain_text("hi").unwrap();
            let effect = store.update_node_content(doc_id, base.save()).unwrap();
            assert!(effect.changed && effect.content && !effect.structure);

            // Merge in a diff produced by an independent second document that
            // has more text than the server has state for.
            let richer = NodeDoc::from_plain_text("hi\nthere").unwrap();
            let base_sv = base.state_vector();
            let diff = richer.diff_since(&base_sv).unwrap();
            let effect = store.apply_node_update(doc_id, &diff).unwrap();
            assert!(effect.changed && effect.content);

            // The same bytes again change nothing and dirty nothing.
            store.flush().await.unwrap();
            let effect = store.apply_node_update(doc_id, &diff).unwrap();
            assert!(!effect.changed);
            assert!(store.dirty.is_empty());

            assert!(matches!(store.update_node_content(NodeId::new(), base.save()), Err(StoreError::NodeNotFound(_))));
        }

        // Reopen and verify the merged content survived a round trip through
        // disk, and that the node's place survived beside it.
        let store = LocalStore::open(&store_path).await.unwrap();
        let node = store.get_node(doc_id).unwrap();
        let text = text_of(&node);
        assert!(text.contains("hi"), "expected merged text to contain \"hi\", got {:?}", text);
        assert!(text.contains("there"), "expected merged text to contain \"there\", got {:?}", text);
        assert_eq!(node.metadata.title, "Content Doc");
    }

    #[tokio::test]
    async fn apply_node_update_creates_an_unknown_document() {
        let dir = tempdir().unwrap();
        let mut store = LocalStore::create(dir.path().join("test.pimble"), "Store").await.unwrap();
        let root_id = store.root_node_id();

        // A peer creates a node in its copy of the store; its edit arrives
        // here document by document, the child's before the root's list.
        let mut peer = Tree::from_docs(root_id, HashMap::new());
        peer.apply_update(root_id, &store.tree().doc(root_id).unwrap().save()).unwrap();
        let child_id = NodeId::new();
        let edit = peer.add_node(child_id, Some(root_id), Place::Last, "document", "From peer", &now()).unwrap();

        assert!(matches!(store.node_state_vector(child_id), Err(StoreError::NodeNotFound(_))));
        for (id, update) in &edit.touched {
            let effect = store.apply_node_update(*id, update).unwrap();
            assert!(effect.changed && effect.structure);
        }
        assert!(store.doc_ids().contains(&child_id));
        assert!(store.node_state_vector(child_id).is_ok());
        assert!(store.dirty.contains(&child_id) && store.dirty.contains(&root_id));
        let child = store.get_node(child_id).unwrap();
        assert_eq!(child.metadata.title, "From peer");
        assert_eq!(store.get_node(root_id).unwrap().children, vec![child_id]);

        // Content that arrives before its place makes a document that is
        // not a node yet: held, but neither listed nor fetched.
        let early_id = NodeId::new();
        let effect = store.apply_node_update(early_id, &NodeDoc::from_plain_text("early").unwrap().save()).unwrap();
        assert!(effect.changed && effect.content && !effect.structure);
        assert!(store.doc_ids().contains(&early_id));
        assert!(!store.list_node_ids().contains(&early_id));
        assert!(store.get_node(early_id).is_err());
        assert!(store.tree().validate_tree().is_empty(), "a content-only document is not a tree issue");
    }

    /// An update that only parks (it waits behind a gap) reaches the disk:
    /// the saved document carries it (docs/ONE_CODEBASE_CONTRACT.md wave 0).
    #[tokio::test]
    async fn a_parked_update_is_written() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");
        let mut store = LocalStore::create(&store_path, "Store").await.unwrap();
        let root_id = store.root_node_id();
        let (a_id, _) = store.create_node(Node::document("A"), Some(root_id)).unwrap();
        store.flush().await.unwrap();

        // Elsewhere, two changes one after the other; only the second comes.
        let mut elsewhere = NodeDoc::load(&store.tree.doc(a_id).unwrap().save()).unwrap();
        let _first = elsewhere.append_markdown("first").unwrap();
        let second = elsewhere.append_markdown("second").unwrap();
        let effect = store.apply_node_update(a_id, &second).unwrap();
        assert!(!effect.changed, "nothing integrated changed");
        assert!(store.tree.doc(a_id).unwrap().missing().is_some(), "it waits");
        assert!(store.dirty.contains(&a_id), "but the document is to be written");
        store.flush_nodes_durably(&[a_id]).await.unwrap();
        drop(store);

        let store = LocalStore::open(&store_path).await.unwrap();
        assert!(store.tree.doc(a_id).unwrap().missing().is_some(), "still waiting after a restart, from the disk");
    }

    #[tokio::test]
    async fn flush_writes_only_dirty_documents() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");
        let mut store = LocalStore::create(&store_path, "Store").await.unwrap();
        let root_id = store.root_node_id();
        let (a_id, _) = store.create_node(Node::document("A"), Some(root_id)).unwrap();
        let (b_id, _) = store.create_node(Node::document("B"), Some(root_id)).unwrap();
        store.flush().await.unwrap();
        assert!(store.dirty.is_empty());

        let before = |id: NodeId| tfs::read(node_file(&store_path, id)).unwrap();
        let (root_before, a_before, b_before) = (before(root_id), before(a_id), before(b_id));

        // A rename touches one document; the flush rewrites that one.
        let mut metadata = store.get_node(a_id).unwrap().metadata;
        metadata.title = "A renamed".into();
        let edit = store.update_node_metadata(a_id, &metadata).unwrap();
        assert_eq!(edit.node_ids(), vec![a_id]);
        assert_eq!(store.dirty, HashSet::from([a_id]));
        store.flush().await.unwrap();

        assert_ne!(before(a_id), a_before, "the renamed node's file was rewritten");
        assert_eq!(before(root_id), root_before, "the root's file was left alone");
        assert_eq!(before(b_id), b_before, "the other node's file was left alone");
        assert!(!tfs::exists(&node_file(&store_path, a_id).with_extension("tmp")), "no temp file left behind");

        // An edit through `tree_mut` reaches disk only once marked dirty.
        store.tree_mut().set_title(b_id, "B renamed", &now()).unwrap();
        store.flush().await.unwrap();
        assert_eq!(before(b_id), b_before);
        store.mark_dirty(b_id);
        store.flush().await.unwrap();
        assert_ne!(before(b_id), b_before);
        assert_eq!(LocalStore::open(&store_path).await.unwrap().get_node(b_id).unwrap().metadata.title, "B renamed");
    }
}
