//! The store's node documents: the tree over them, merging updates into
//! them, reading nodes out of them, and writing them to disk.

use std::path::PathBuf;

use chrono::Utc;
use pimble_core::{Node, NodeId};
use pimble_crdt::{DocMut, NodeUpdateEffect, Tree, TreeEdit};
use pimble_crdt::HeldDoc;
use tracing::{debug, warn};

use super::LocalStore;
use crate::error::{Result, StoreError};

impl LocalStore {
    /// The tree over this store's documents.
    pub fn tree(&self) -> &Tree {
        &self.tree
    }

    /// The tree, to edit, in this crate's tests: nothing edited through it is
    /// marked dirty or woken. Every other caller edits through the store's
    /// methods, which wake what an edit needs (docs/DOCS_AT_REST_CONTRACT.md
    /// section 4).
    #[cfg(test)]
    pub(crate) fn tree_mut(&mut self) -> &mut Tree {
        &mut self.tree
    }

    /// A held document (a node, a tombstone or one whose content arrived
    /// before its place), to edit: woken when at rest, and marked dirty at
    /// once, since a caller asking for `&mut` is about to change it.
    /// `NodeNotFound` when no document is held under `node_id`.
    pub async fn node_doc(&mut self, node_id: NodeId) -> Result<DocMut<'_>> {
        self.wake(&[node_id]).await?;
        if !self.tree.is_resident(node_id) {
            return Err(StoreError::NodeNotFound(node_id));
        }
        self.note_resident(node_id);
        self.dirty.insert(node_id);
        self.trim();
        self.tree.resident_mut(node_id).ok_or(StoreError::NodeNotFound(node_id))
    }

    /// Stamp `node_id`'s `modified_at` with now (`Tree::touch_modified`),
    /// marking it dirty.
    pub async fn touch_modified(&mut self, node_id: NodeId) -> Result<TreeEdit> {
        let now = super::now();
        let edit = self.resident(|tree| tree.touch_modified(node_id, &now)).await?;
        self.mark_edit_dirty(&edit);
        self.trim();
        Ok(edit)
    }

    /// Set aside the updates `node_id`'s document holds parked
    /// (`NodeDoc::set_aside_parked`), marking it dirty when there were any:
    /// what they were, or `None` when none waited.
    pub async fn set_aside_parked(&mut self, node_id: NodeId) -> Result<Option<Vec<u8>>> {
        if self.tree.entry(node_id).is_none_or(|entry| entry.parked.is_none()) {
            return Ok(None);
        }
        let was_dirty = self.dirty.contains(&node_id);
        let dropped = self.node_doc(node_id).await?.set_aside_parked();
        if dropped.is_none() && !was_dirty {
            self.dirty.remove(&node_id);
        }
        self.trim();
        Ok(dropped)
    }

    /// Merge a peer's update (a delta, a reconciliation diff, or a whole
    /// snapshot) into `node_id`'s document, creating the document when
    /// nothing is held under that id (so authorise first: an update for any
    /// id makes a document). A merge that changes nothing the document saves
    /// (decision 8 of docs/history/HARDENING_CONTRACT.md: every part of
    /// `update` already reflected here, and nothing new waiting) marks nothing
    /// dirty. Nothing is repaired or stamped here: the caller applies a
    /// batch, then runs `repair_tree` once when any effect reports
    /// `structure`.
    ///
    /// A document at rest is woken first: a merge reads and writes it whole.
    ///
    /// A merge that fails part way may have integrated, or parked, what came
    /// before the failure: the document is then marked dirty all the same,
    /// so its file gets what the document already holds.
    pub async fn apply_node_update(&mut self, node_id: NodeId, update: &[u8]) -> Result<NodeUpdateEffect> {
        self.wake(&[node_id]).await?;
        let held_before = self.held_state(node_id);
        let effect = match self.resident(|tree| tree.apply_update(node_id, update)).await {
            Ok(effect) => effect,
            Err(e) => {
                let held_after = self.held_state(node_id);
                if held_after.is_some() && held_after != held_before {
                    self.note_resident(node_id);
                    self.dirty.insert(node_id);
                }
                self.trim();
                return Err(e);
            }
        };
        self.note_resident(node_id);
        // Dirty on what the saved document holds, not on what a client sees:
        // an update that only parks (it waits behind a gap, or deletes what
        // has not arrived) integrates nothing, yet `save` carries it, so it
        // has to reach the disk before the document may rest. Before
        // 2026-12-10 a deletes-only update was not marked, and the document
        // could rest with no file holding its waiting deletes. A document
        // held only since this merge has no file at all yet.
        let newly_held = held_before.is_none() && self.tree.is_held(node_id);
        if effect.stored || newly_held {
            self.dirty.insert(node_id);
        }
        self.trim();
        Ok(effect)
    }

    /// What `node_id`'s document saves, as far as a merge can change it: its
    /// entry's state vector, delete digest and parked update, and the digest
    /// of what waits unintegrated (`NodeDoc::waiting_digest`, which no entry
    /// keeps). `None` when nothing is held under the id. The document is
    /// resident here (the merge woke it), so nothing is read from disk.
    fn held_state(&self, node_id: NodeId) -> Option<(Vec<u8>, [u8; 32], Option<Vec<u8>>, Option<[u8; 32]>)> {
        let entry = self.tree.entry(node_id)?;
        let waiting = self.tree.resident(node_id).and_then(|doc| doc.waiting_digest());
        Some((entry.state_vector.clone(), entry.deletes, entry.parked.clone(), waiting))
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
    /// A document at rest is read from its file and not kept.
    pub async fn node_diff_since(&self, node_id: NodeId, state_vector: &[u8]) -> Result<Vec<u8>> {
        let doc = self.peek(node_id).await?.ok_or(StoreError::NodeNotFound(node_id))?;
        doc.diff_since(state_vector).map_err(StoreError::from)
    }

    /// `node_id`'s whole document, saved (`HeldDoc::save`): read from its
    /// file when it is at rest. `NodeNotFound` when no document is held.
    pub async fn node_doc_bytes(&self, node_id: NodeId) -> Result<Vec<u8>> {
        let doc = self.peek(node_id).await?.ok_or(StoreError::NodeNotFound(node_id))?;
        Ok(HeldDoc::save(&doc))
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
    /// [`LocalStore::node_doc`]). Only a resident document can be dirty: one
    /// at rest has nothing unwritten.
    pub fn mark_dirty(&mut self, node_id: NodeId) {
        if self.tree.is_resident(node_id) {
            self.dirty.insert(node_id);
        }
    }

    pub(super) fn mark_edit_dirty(&mut self, edit: &TreeEdit) {
        for id in edit.node_ids() {
            self.note_resident(id);
            self.dirty.insert(id);
        }
    }

    /// Get a node by ID (`Tree::node`: its fields, its children and its
    /// whole document as the content, `access` left `Full` for the server
    /// that answers to judge per caller). `NodeNotFound` for an id with no
    /// document, a tombstone, or a document whose `node` root has not
    /// arrived yet.
    ///
    /// A document at rest is read from its file for the content and not
    /// kept (docs/DOCS_AT_REST_CONTRACT.md section 4, "Reading without
    /// waking").
    pub async fn get_node(&self, node_id: NodeId) -> Result<Node> {
        let mut node = self.tree.node_without_content(node_id).map_err(|_| StoreError::NodeNotFound(node_id))?;
        node.content = self.node_doc_bytes(node_id).await?;
        Ok(node)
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
    ///
    /// A document whose file cannot be written (another program holds it)
    /// keeps no other from being written: it stays dirty, for the next
    /// flush, and the first such error is the answer once the rest are
    /// done. After [`LocalStore::FLUSH_GIVES_UP_AFTER`] failures in a row
    /// the folder itself is refusing, and the flush stops there.
    pub async fn flush(&mut self) -> Result<()> {
        let dirty: Vec<NodeId> = self.dirty.iter().copied().collect();
        let mut wrote = false;
        let mut failed = None;
        let mut in_a_row = 0;
        for node_id in dirty {
            match self.write_node(node_id).await {
                Ok(()) => {
                    self.dirty.remove(&node_id);
                    wrote = true;
                    in_a_row = 0;
                }
                Err(e) => {
                    failed.get_or_insert(e);
                    in_a_row += 1;
                    if in_a_row == Self::FLUSH_GIVES_UP_AFTER {
                        break;
                    }
                }
            }
        }

        let stale = Utc::now() - chrono::Duration::minutes(10);
        if in_a_row < Self::FLUSH_GIVES_UP_AFTER && (self.manifest_changed() || (wrote && self.manifest_base.modified_at < stale)) {
            self.manifest.modified_at = Utc::now();
            if let Err(e) = self.write_manifest().await {
                failed.get_or_insert(e);
            }
        }

        self.trim();
        match failed {
            Some(e) => Err(e),
            None => {
                debug!("Flushed store {} to disk", self.id);
                Ok(())
            }
        }
    }

    /// How many documents in a row a flush fails to write before it stops:
    /// each may have waited out a held file (`pimble_host::Disk::rename`).
    const FLUSH_GIVES_UP_AFTER: usize = 3;

    /// The documents whose latest edits no file holds yet, in id order.
    pub fn unsaved_nodes(&self) -> Vec<NodeId> {
        let mut ids: Vec<NodeId> = self.dirty.iter().copied().collect();
        ids.sort_by_key(|id| id.0);
        ids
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
        self.trim();
        Ok(())
    }

    /// [`LocalStore::get_node`] with its content left empty, from the index
    /// alone: for a reader that wants the node's fields, place or children,
    /// never a document read.
    pub fn get_node_without_content(&self, node_id: NodeId) -> Result<Node> {
        self.tree.node_without_content(node_id).map_err(|_| StoreError::NodeNotFound(node_id))
    }

    /// The live children of a node, each with its content (documents at
    /// rest are read from their files and not kept).
    pub async fn get_children(&self, node_id: NodeId) -> Result<Vec<Node>> {
        let children_ids = self.tree.get_children(node_id).map_err(|_| StoreError::NodeNotFound(node_id))?;
        let mut children = Vec::with_capacity(children_ids.len());
        for child_id in children_ids {
            match self.get_node(child_id).await {
                Ok(child) => children.push(child),
                // One child whose file is gone or broken is that child's
                // problem: its siblings are still listed
                // (docs/DOCS_AT_REST_CONTRACT.md section 5).
                Err(e @ StoreError::DocumentUnreadable { .. }) => warn!("{e}; left out of the list of {node_id}'s children"),
                Err(e) => return Err(e),
            }
        }
        Ok(children)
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
    use pimble_host::disk::faulty::{Faulted, Faults, FaultyDisk};
    use pimble_host::{Disk, Runtime};
    use pimble_host::disk::testfs as tfs;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_list_node_ids() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");

        let mut store = LocalStore::create(&store_path, "Test Store").await.unwrap();
        let root_id = store.root_node_id();

        let (doc1_id, _) = store.create_node(Node::document("Doc 1"), Some(root_id)).await.unwrap();
        let (doc2_id, _) = store.create_node(Node::document("Doc 2"), Some(root_id)).await.unwrap();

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
            doc_id = store.create_node(node, Some(root_id)).await.unwrap().0;

            // Seed the node with a content snapshot, the importer's way.
            let base = NodeDoc::from_plain_text("hi").unwrap();
            let effect = store.update_node_content(doc_id, base.save()).await.unwrap();
            assert!(effect.changed && effect.content && !effect.structure);

            // Merge in a diff produced by an independent second document that
            // has more text than the server has state for.
            let richer = NodeDoc::from_plain_text("hi\nthere").unwrap();
            let base_sv = base.state_vector();
            let diff = richer.diff_since(&base_sv).unwrap();
            let effect = store.apply_node_update(doc_id, &diff).await.unwrap();
            assert!(effect.changed && effect.content);

            // The same bytes again change nothing and dirty nothing.
            store.flush().await.unwrap();
            let effect = store.apply_node_update(doc_id, &diff).await.unwrap();
            assert!(!effect.changed);
            assert!(store.dirty.is_empty());

            assert!(matches!(store.update_node_content(NodeId::new(), base.save()).await, Err(StoreError::NodeNotFound(_))));
        }

        // Reopen and verify the merged content survived a round trip through
        // disk, and that the node's place survived beside it.
        let store = LocalStore::open(&store_path).await.unwrap();
        let node = store.get_node(doc_id).await.unwrap();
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
        peer.apply_update(root_id, &store.node_doc_bytes(root_id).await.unwrap()).unwrap();
        let child_id = NodeId::new();
        let edit = peer.add_node(child_id, Some(root_id), Place::Last, "document", "From peer", &now()).unwrap();

        assert!(matches!(store.node_state_vector(child_id), Err(StoreError::NodeNotFound(_))));
        for (id, update) in &edit.touched {
            let effect = store.apply_node_update(*id, update).await.unwrap();
            assert!(effect.changed && effect.structure);
        }
        assert!(store.doc_ids().contains(&child_id));
        assert!(store.node_state_vector(child_id).is_ok());
        assert!(store.dirty.contains(&child_id) && store.dirty.contains(&root_id));
        let child = store.get_node(child_id).await.unwrap();
        assert_eq!(child.metadata.title, "From peer");
        assert_eq!(store.get_node(root_id).await.unwrap().children, vec![child_id]);

        // Content that arrives before its place makes a document that is
        // not a node yet: held, but neither listed nor fetched.
        let early_id = NodeId::new();
        let effect = store.apply_node_update(early_id, &NodeDoc::from_plain_text("early").unwrap().save()).await.unwrap();
        assert!(effect.changed && effect.content && !effect.structure);
        assert!(store.doc_ids().contains(&early_id));
        assert!(!store.list_node_ids().contains(&early_id));
        assert!(store.get_node(early_id).await.is_err());
        assert!(store.tree().validate_tree().is_empty(), "a content-only document is not a tree issue");
    }

    /// A write that fails, or that changes nothing, leaves no document the
    /// files do not have: with every clean document at rest after a flush, an
    /// entry with no file would break every read of its parent and every sync.
    #[tokio::test]
    async fn a_write_that_fails_or_changes_nothing_leaves_the_files_in_step() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");
        let mut store = LocalStore::create(&store_path, "Store").await.unwrap();
        store.set_doc_budget(0);
        let root_id = store.root_node_id();
        let (folder, _) = store.create_node(Node::folder("Folder"), Some(root_id)).await.unwrap();
        store.flush().await.unwrap();
        let held = store.doc_ids();
        let garbage = vec![0xff, 0x13, 0x07];

        let mut bad = Node::document("Bad content");
        bad.content = garbage.clone();
        let bad_id = bad.id;
        assert!(store.create_node(bad, Some(folder)).await.is_err(), "content that is no update is refused");
        assert!(!store.tree().is_held(bad_id));

        let mut bad_talk = Node::new("discussion");
        bad_talk.content = garbage.clone();
        let talk_id = bad_talk.id;
        assert!(store.create_attachment(bad_talk, folder).await.is_err());
        assert!(!store.tree().is_held(talk_id));

        let (unknown, empty) = (NodeId::new(), NodeId::new());
        assert!(store.apply_node_update(unknown, &garbage).await.is_err());
        assert!(!store.apply_node_update(empty, &NodeDoc::new().save()).await.unwrap().changed);
        assert!(!store.tree().is_held(unknown) && !store.tree().is_held(empty), "nothing to keep, nothing held");

        store.flush().await.unwrap();
        store.trim();
        assert_eq!(store.resident_footprint().0, 0, "everything is at rest");
        assert_eq!(store.doc_ids().len(), held.len());
        for id in store.doc_ids() {
            assert!(tfs::exists(&node_file(&store_path, id)), "{id} is held, so it has a file");
        }
        assert!(store.get_children(folder).await.unwrap().is_empty());
        assert_eq!(store.get_children(root_id).await.unwrap().len(), 1);
        store.wake(&[folder, folder]).await.expect("an id named twice is woken once");
        assert!(store.tree().is_resident(folder));
    }

    /// A child whose file is gone while it rests is left out of its parent's
    /// list, with a warning; its siblings are still listed.
    #[tokio::test]
    async fn a_child_whose_file_is_gone_is_left_out_of_the_listing() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");
        let mut store = LocalStore::create(&store_path, "Store").await.unwrap();
        store.set_doc_budget(0);
        let root_id = store.root_node_id();
        let (gone, _) = store.create_node(Node::document("Gone"), Some(root_id)).await.unwrap();
        let (kept, _) = store.create_node(Node::document("Kept"), Some(root_id)).await.unwrap();
        store.flush().await.unwrap();
        store.trim();
        assert!(!store.tree().is_resident(gone));
        tfs::remove_file(node_file(&store_path, gone)).unwrap();

        let listed: Vec<NodeId> = store.get_children(root_id).await.unwrap().into_iter().map(|n| n.id).collect();
        assert_eq!(listed, vec![kept]);
        assert!(matches!(store.get_node(gone).await, Err(StoreError::DocumentUnreadable { .. })), "read alone, it says why");
    }

    /// An update that only parks (it waits behind a gap) reaches the disk:
    /// the saved document carries it (docs/ONE_CODEBASE_CONTRACT.md wave 0).
    #[tokio::test]
    async fn a_parked_update_is_written() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");
        let mut store = LocalStore::create(&store_path, "Store").await.unwrap();
        let root_id = store.root_node_id();
        let (a_id, _) = store.create_node(Node::document("A"), Some(root_id)).await.unwrap();
        store.flush().await.unwrap();

        // Elsewhere, two changes one after the other; only the second comes.
        let mut elsewhere = NodeDoc::load(&store.node_doc_bytes(a_id).await.unwrap()).unwrap();
        let _first = elsewhere.append_markdown("first").unwrap();
        let second = elsewhere.append_markdown("second").unwrap();
        let effect = store.apply_node_update(a_id, &second).await.unwrap();
        assert!(!effect.changed, "nothing integrated changed");
        assert!(store.tree.entry(a_id).unwrap().parked.is_some(), "it waits");
        assert!(store.peek(a_id).await.unwrap().unwrap().missing().is_some(), "in the document too");
        assert!(store.dirty.contains(&a_id), "but the document is to be written");
        store.flush_nodes_durably(&[a_id]).await.unwrap();
        drop(store);

        let store = LocalStore::open(&store_path).await.unwrap();
        assert!(store.peek(a_id).await.unwrap().unwrap().missing().is_some(), "still waiting after a restart, from the disk");
        assert!(store.tree.entry(a_id).unwrap().parked.is_some(), "and its entry says so");
    }

    #[tokio::test]
    async fn flush_writes_only_dirty_documents() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");
        let mut store = LocalStore::create(&store_path, "Store").await.unwrap();
        let root_id = store.root_node_id();
        let (a_id, _) = store.create_node(Node::document("A"), Some(root_id)).await.unwrap();
        let (b_id, _) = store.create_node(Node::document("B"), Some(root_id)).await.unwrap();
        store.flush().await.unwrap();
        assert!(store.dirty.is_empty());

        let before = |id: NodeId| tfs::read(node_file(&store_path, id)).unwrap();
        let (root_before, a_before, b_before) = (before(root_id), before(a_id), before(b_id));

        // A rename touches one document; the flush rewrites that one.
        let mut metadata = store.get_node(a_id).await.unwrap().metadata;
        metadata.title = "A renamed".into();
        let edit = store.update_node_metadata(a_id, &metadata).await.unwrap();
        assert_eq!(edit.node_ids(), vec![a_id]);
        assert_eq!(store.dirty, HashSet::from([a_id]));
        store.flush().await.unwrap();

        assert_ne!(before(a_id), a_before, "the renamed node's file was rewritten");
        assert_eq!(before(root_id), root_before, "the root's file was left alone");
        assert_eq!(before(b_id), b_before, "the other node's file was left alone");
        assert!(!tfs::exists(&node_file(&store_path, a_id).with_extension("tmp")), "no temp file left behind");

        // An edit through `tree_mut` reaches disk only once marked dirty.
        // Held open, so that the flush between does not put it to rest
        // (which would drop the unmarked edit, as it should).
        store.set_open(HashSet::from([b_id]));
        store.wake(&[b_id]).await.unwrap();
        store.tree_mut().set_title(b_id, "B renamed", &now()).unwrap();
        store.flush().await.unwrap();
        assert_eq!(before(b_id), b_before);
        store.mark_dirty(b_id);
        store.flush().await.unwrap();
        assert_ne!(before(b_id), b_before);
        assert_eq!(LocalStore::open(&store_path).await.unwrap().get_node(b_id).await.unwrap().metadata.title, "B renamed");
    }

    /// A store on a disk that can be made to fail, with `n` saved children.
    async fn on_a_faulty_disk(dir: &std::path::Path, n: usize) -> (LocalStore, Faults, Vec<NodeId>) {
        let (disk, faults) = FaultyDisk::over(Disk::default());
        let mut store = LocalStore::create_on(&disk, &Runtime::default(), &dir.join("s.pimble"), "Store", None, None, 2).await.unwrap();
        let root = store.root_node_id();
        let mut ids = Vec::new();
        for _ in 0..n {
            ids.push(store.create_node(Node::document("Note"), Some(root)).await.unwrap().0);
        }
        store.flush().await.unwrap();
        (store, faults, ids)
    }

    /// Each of `ids` awake and to be written again.
    async fn edit_all(store: &mut LocalStore, ids: &[NodeId]) {
        store.set_open(ids.iter().copied().collect());
        store.wake(ids).await.unwrap();
        for id in ids {
            store.mark_dirty(*id);
        }
    }

    /// One file another program holds keeps no other note from being saved,
    /// and is saved itself once it is let go.
    #[tokio::test]
    async fn a_file_that_cannot_be_written_holds_up_no_other() {
        let dir = tempdir().unwrap();
        let (mut store, faults, ids) = on_a_faulty_disk(dir.path(), 6).await;
        edit_all(&mut store, &ids).await;
        faults.fail(Faulted::Rename, &ids[2].to_string(), 1);
        let error = store.flush().await.unwrap_err();
        assert!(error.to_string().contains("Access is denied"), "{error}");
        assert_eq!(store.unsaved_nodes(), vec![ids[2]]);
        store.flush().await.unwrap();
        assert!(store.unsaved_nodes().is_empty());
    }

    /// A folder that takes nothing is not tried for every document.
    #[tokio::test]
    async fn a_flush_stops_when_the_folder_takes_nothing() {
        let dir = tempdir().unwrap();
        let (mut store, faults, ids) = on_a_faulty_disk(dir.path(), 6).await;
        edit_all(&mut store, &ids).await;
        faults.fail(Faulted::Rename, "nodes", LocalStore::FLUSH_GIVES_UP_AFTER);
        assert!(store.flush().await.is_err());
        assert_eq!(store.unsaved_nodes().len(), 6, "it stopped at the third failure: no fourth was tried");
        store.flush().await.unwrap();
        assert!(store.unsaved_nodes().is_empty());
    }
}
