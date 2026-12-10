//! Edits of the tree: creating, deleting, moving and transplanting nodes,
//! changing their content and metadata, and repairing the tree.


use pimble_core::{LeftShare, Node, NodeId, NodeMetadata, Place, StoreId};
use pimble_crdt::{Cutting, NodeDoc, Planted, NodeUpdateEffect, TreeEdit};
use tracing::debug;

use super::{extend, now, LocalStore, NodeRemoval};
use crate::error::{Result, StoreError};

impl LocalStore {
    /// Create a node under `parent_id` (the root when `None`), returning its
    /// id and the edit: the node's own document (its `node` root, then its
    /// content, tags and custom if any) and the parent's children list.
    /// `node.content`, when given, is merged into the new document as an
    /// update, the one way content reaches a document.
    pub async fn create_node(&mut self, node: Node, parent_id: Option<NodeId>) -> Result<(NodeId, TreeEdit)> {
        self.create_node_at(node, parent_id, Place::Last).await
    }

    /// [`LocalStore::create_node`] at `place` among the parent's children
    /// (docs/TREE_CONTRACT.md "Places on the wire").
    ///
    /// Only the first edit can need a document at rest (the parent's list):
    /// everything after it edits the new document, resident from then on.
    /// Content that is no document update is refused before anything
    /// changes; should a later step fail all the same, what the edits so far
    /// changed is still marked dirty, so the tree never holds what its files
    /// will not.
    pub async fn create_node_at(&mut self, node: Node, parent_id: Option<NodeId>, place: Place) -> Result<(NodeId, TreeEdit)> {
        let node_id = node.id;
        let parent = parent_id.unwrap_or_else(|| self.root_node_id());
        if !self.tree.has_node(parent) {
            return Err(StoreError::NodeNotFound(parent));
        }
        if !node.content.is_empty() {
            NodeDoc::load(&node.content).map_err(StoreError::from)?;
        }

        let now = now();
        let mut edit = self.resident(|tree| tree.add_node(node_id, Some(parent), place, &node.node_type, &node.metadata.title, &now)).await?;
        let finished = self.finish_created(&node, &now, &mut edit);
        self.mark_edit_dirty(&edit);
        self.trim();
        finished?;

        debug!("Created node {} in store {}", node_id, self.id);
        Ok((node_id, edit))
    }

    /// What creating `node` writes after its place: its content, its entered
    /// tags and its custom fields, each edit added to `edit` as it is made.
    fn finish_created(&mut self, node: &Node, now: &str, edit: &mut TreeEdit) -> Result<()> {
        let node_id = node.id;
        if !node.content.is_empty() {
            let effect = self.tree.apply_update(node_id, &node.content).map_err(StoreError::from)?;
            if effect.changed {
                edit.touched.push((node_id, node.content.clone()));
            }
        }
        // A #hashtag of the content is a tag already, never an entered one
        // (docs/HASHTAGS_CONTRACT.md): a node read and created again keeps
        // its text tags in its text.
        let text_tags = self.tree.entry(node_id).and_then(|entry| entry.fields.as_ref()).map(|f| f.text_tags.clone()).unwrap_or_default();
        let entered: Vec<String> = node
            .metadata
            .tags
            .iter()
            .filter(|t| !text_tags.iter().any(|x| pimble_crdt::hashtags::same_tag(x, t)))
            .cloned()
            .collect();
        if !entered.is_empty() {
            extend(edit, self.tree.set_tags(node_id, &entered, now).map_err(StoreError::from)?);
        }
        self.set_custom_all(node_id, &node.metadata.custom, now, edit)
    }

    /// Write every custom field of `custom` on `node_id`, adding each edit to
    /// `edit` as it is made.
    fn set_custom_all(&mut self, node_id: NodeId, custom: &std::collections::HashMap<String, serde_json::Value>, now: &str, edit: &mut TreeEdit) -> Result<()> {
        for (key, value) in custom {
            extend(edit, self.tree.set_custom(node_id, key, value, now).map_err(StoreError::from)?);
        }
        Ok(())
    }

    /// Create an attachment of `host` (docs/DISCUSSIONS_CONTRACT.md section
    /// 1): `node`'s type, title, content and custom, in a document that names
    /// the host and is in no list. Only the new document is edited.
    pub async fn create_attachment(&mut self, node: Node, host: NodeId) -> Result<(NodeId, TreeEdit)> {
        let node_id = node.id;
        if !self.tree.has_node(host) {
            return Err(StoreError::NodeNotFound(host));
        }
        let now = now();
        let content = (!node.content.is_empty()).then_some(node.content.as_slice());
        let mut edit = self.resident(|tree| tree.add_attachment(node_id, host, &node.node_type, &node.metadata.title, content, &now)).await?;
        let finished = self.set_custom_all(node_id, &node.metadata.custom, &now, &mut edit);
        self.mark_edit_dirty(&edit);
        self.trim();
        finished?;
        debug!("Created attachment {} of {} in store {}", node_id, host, self.id);
        Ok((node_id, edit))
    }

    /// Delete a node and its subtree: every member becomes a tombstone (its
    /// document stays, in memory and on disk) and the node leaves its
    /// parent's list. The root cannot be deleted. The subtree is what the
    /// tree reaches from `node_id` through children whose list entry and
    /// `parent_id` agree (an unrepaired half-move below it stays where its
    /// `parent_id` says, and the next repair places it).
    pub async fn delete_node(&mut self, node_id: NodeId) -> Result<(NodeRemoval, TreeEdit)> {
        self.tombstone(node_id, None).await
    }

    /// The last half of a transplant to another store: [`LocalStore::delete_node`],
    /// with each original's tombstone naming the node it became in `to_store`
    /// (`Tree::remove_transplanted`, docs/LINKS_CONTRACT.md "`became`").
    pub async fn remove_transplanted(&mut self, node_id: NodeId, to_store: StoreId, planted: &Planted) -> Result<(NodeRemoval, TreeEdit)> {
        self.tombstone(node_id, Some((to_store, planted))).await
    }

    async fn tombstone(&mut self, node_id: NodeId, became: Option<(StoreId, &Planted)>) -> Result<(NodeRemoval, TreeEdit)> {
        let info = self.tree.get_node_info(node_id).map_err(|_| StoreError::NodeNotFound(node_id))?;
        let parent_id = info
            .parent_id
            .ok_or_else(|| StoreError::InvalidOperation("Cannot delete the root node".into()))?;
        let removed = self.tree.subtree_ids(node_id).map_err(StoreError::from)?;
        let now = now();
        let edit = self
            .resident(|tree| match became {
                Some((to_store, planted)) => tree.remove_transplanted(node_id, to_store, planted, &now),
                None => tree.remove_node(node_id, &now),
            })
            .await?;
        self.mark_edit_dirty(&edit);
        self.trim();

        debug!("Deleted node {} ({} document(s) tombstoned) from store {}", node_id, removed.len(), self.id);
        Ok((NodeRemoval { parent_id, removed }, edit))
    }

    /// Bring a deleted node and what the same deletion took with it back,
    /// at the end of its parent's list (the root's when the parent is gone).
    pub async fn undelete_node(&mut self, node_id: NodeId) -> Result<TreeEdit> {
        if !self.tree.is_held(node_id) {
            return Err(StoreError::NodeNotFound(node_id));
        }
        if self.tree.has_node(node_id) {
            return Err(StoreError::InvalidOperation(format!("node {} is not deleted", node_id)));
        }
        let now = now();
        let edit = self.resident(|tree| tree.undelete_node(node_id, &now)).await?;
        self.mark_edit_dirty(&edit);
        self.trim();
        Ok(edit)
    }

    /// Move a node to a new parent at `place` (docs/TREE_CONTRACT.md),
    /// deciding a plain move or a transplant as every caller must
    /// (docs/MOVE_CONTRACT.md "The rule"; `Tree::move_or_transplant`, a
    /// fresh id per document a transplant creates). Answers the id the node
    /// has now (`node_id` after a plain move, the new root's after a
    /// transplant) and the shares the move left, read off `Tree::shares_left`
    /// before the edit — a transplant strips every marker as it recreates
    /// the subtree, so the shares must be named from the tree as it was.
    pub async fn move_node(&mut self, node_id: NodeId, new_parent_id: NodeId, place: Place) -> Result<(NodeId, Vec<LeftShare>, TreeEdit)> {
        // Not the root, not into itself, both live, not under one of its own
        // descendants (`Tree::move_or_transplant` refuses that last one too,
        // but as a crdt error; here it is the invalid operation it is). The
        // same checks the browser's vault client makes.
        self.tree.check_move(node_id, new_parent_id)?;

        let left_shares = self.left_shares(node_id, new_parent_id);
        let (store_id, now) = (self.id, now());
        let (new_id, edit) = self.resident(|tree| tree.move_or_transplant(store_id, node_id, new_parent_id, place, &now, &mut NodeId::new)).await?;
        self.mark_edit_dirty(&edit);
        self.trim();
        Ok((new_id, left_shares, edit))
    }

    /// The shares moving `node_id` under `new_parent_id` would leave
    /// (`Tree::shares_left`), named for `MoveNodeResponse`/
    /// `TransplantNodeResponse` (docs/MOVE_CONTRACT.md): each root's
    /// display name off its `ShareMarker`, or its title when the marker
    /// does not parse.
    fn left_shares(&self, node_id: NodeId, new_parent_id: NodeId) -> Vec<LeftShare> {
        self.tree.shares_left(node_id, new_parent_id).into_iter().map(|root| LeftShare { root, name: self.share_name(root) }).collect()
    }

    /// Every share `node_id` is in, named the same way as [`LocalStore::left_shares`]:
    /// what a cross-store transplant leaves (docs/MOVE_CONTRACT.md "Between
    /// stores"), since two stores hold different documents and no marker
    /// ever crosses, so a node landing in another store leaves every share
    /// it was in here, not just the ones a same-store move would.
    pub fn shares_of(&self, node_id: NodeId) -> Vec<LeftShare> {
        self.tree.shares(node_id).into_iter().map(|root| LeftShare { root, name: self.share_name(root) }).collect()
    }

    /// `root`'s `ShareMarker.name`, or its title when the document is not
    /// held, carries no marker, or the marker does not parse — a share is
    /// still worth naming in a notice even from a stale or partial read.
    /// Read off the entry: the stored fields, at rest or not.
    fn share_name(&self, root: NodeId) -> String {
        let fields = self.tree.entry(root).and_then(|entry| entry.fields.as_ref());
        let marker = fields
            .as_ref()
            .and_then(|f| f.custom.get(pimble_core::custom_keys::SHARE))
            .and_then(|v| serde_json::from_value::<pimble_core::ShareMarker>(v.clone()).ok());
        match marker {
            Some(marker) => marker.name,
            None => fields.map(|f| f.title.clone()).unwrap_or_default(),
        }
    }

    /// The first half of a transplant to another store
    /// (docs/MOVE_CONTRACT.md "Between stores"): `node_id`'s live subtree
    /// read out as data, ready to [`LocalStore::plant_cutting`] elsewhere
    /// and then be removed here with [`LocalStore::remove_transplanted`]. See
    /// `Tree::take_cutting`.
    ///
    /// It reads the subtree's documents whole, so it wakes them, and it wakes
    /// the parent's too: everything the removal after it edits is then
    /// resident, so that removal cannot fail on a file once the cutting is
    /// planted elsewhere (docs/DOCS_AT_REST_CONTRACT.md section 4). Nothing
    /// is trimmed until the removal.
    pub async fn take_cutting(&mut self, node_id: NodeId) -> Result<Cutting> {
        let info = self.tree.get_node_info(node_id).map_err(|_| StoreError::NodeNotFound(node_id))?;
        if let Some(parent_id) = info.parent_id {
            self.wake(&[parent_id]).await?;
        }
        self.resident(|tree| tree.take_cutting(node_id)).await
    }

    /// The second half: plant `cutting` under `new_parent_id` here, at
    /// `place`, with a fresh id per node. See `Tree::plant`.
    /// `Tree::plant` takes the cutting, so what it needs at rest (only the
    /// new parent, whose list it edits) is woken before.
    pub async fn plant_cutting(&mut self, cutting: Cutting, new_parent_id: NodeId, place: Place) -> Result<(Planted, TreeEdit)> {
        if !self.tree.has_node(new_parent_id) {
            return Err(StoreError::NodeNotFound(new_parent_id));
        }
        self.wake(&[new_parent_id]).await?;
        let (new_root, edit) = self.tree.plant(cutting, new_parent_id, place, &now(), &mut NodeId::new).map_err(StoreError::from)?;
        self.mark_edit_dirty(&edit);
        self.trim();
        Ok((new_root, edit))
    }

    /// Merge `content`, a node document snapshot (or any update to one),
    /// into `node_id`'s document. Never a replacement: a snapshot that
    /// shares no history with the copies replicas hold would merge in
    /// beside their paragraphs, so this is only right for a node whose
    /// content was never written (the importer), and then it is the same
    /// merge `apply_node_update` makes. `NodeNotFound` unless `node_id` is
    /// a node.
    pub async fn update_node_content(&mut self, node_id: NodeId, content: Vec<u8>) -> Result<NodeUpdateEffect> {
        if !self.tree.has_node(node_id) {
            return Err(StoreError::NodeNotFound(node_id));
        }
        self.apply_node_update(node_id, &content).await
    }

    /// Bring a node's title, tags and custom fields to `metadata`, which is
    /// the whole metadata (the app reads the node, changes what it wants
    /// and sends everything back): a custom key absent from it is removed.
    /// Only what differs is written, so re-sending an unchanged title is
    /// not a write that could win over a concurrent rename elsewhere. The
    /// timestamps in `metadata` are ignored; every write here stamps
    /// `modified_at` with now.
    ///
    /// Every edit here is of `node_id`'s own document, woken first.
    pub async fn update_node_metadata(&mut self, node_id: NodeId, metadata: &NodeMetadata) -> Result<TreeEdit> {
        let info = self.tree.get_node_info(node_id).map_err(|_| StoreError::NodeNotFound(node_id))?;
        self.wake(&[node_id]).await?;
        let now = now();
        let mut edit = TreeEdit::default();
        // What was written before a step failed is still marked dirty.
        let finished = self.write_metadata(node_id, &info, metadata, &now, &mut edit);
        self.mark_edit_dirty(&edit);
        self.trim();
        finished?;
        Ok(edit)
    }

    /// The edits of [`LocalStore::update_node_metadata`], each added to `edit`
    /// as it is made.
    fn write_metadata(&mut self, node_id: NodeId, info: &pimble_crdt::NodeInfo, metadata: &NodeMetadata, now: &str, edit: &mut TreeEdit) -> Result<()> {
        if info.title != metadata.title {
            extend(edit, self.tree.set_title(node_id, &metadata.title, now).map_err(StoreError::from)?);
        }
        // `metadata.tags` is every tag, the #hashtags in the text among them
        // (docs/HASHTAGS_CONTRACT.md): the entered ones are written, and a
        // text tag left out is removed from the text.
        let all_tags = self.tree.live_fields(node_id).map(|f| f.all_tags()).unwrap_or_else(|_| info.tags.clone());
        if all_tags != metadata.tags {
            extend(edit, self.tree.set_all_tags(node_id, &metadata.tags, now).map_err(StoreError::from)?);
        }
        for (key, value) in &metadata.custom {
            if info.custom.get(key) != Some(value) {
                extend(edit, self.tree.set_custom(node_id, key, value, now).map_err(StoreError::from)?);
            }
        }
        for key in info.custom.keys().filter(|key| !metadata.custom.contains_key(*key)) {
            extend(edit, self.tree.remove_custom(node_id, key, now).map_err(StoreError::from)?);
        }
        Ok(())
    }

    /// Repair the tree (see `Tree::repair`), marking only the documents it
    /// changed dirty (docs/history/HARDENING_CONTRACT.md decision 9): a
    /// repair usually finds nothing to fix, and that must never force a
    /// flush. `None` when nothing needed fixing.
    ///
    /// A partial replica is repaired one scope at a time
    /// (`Tree::repair_held`, the browser's vault client's repair too): each
    /// scope is a tree of its own, whose root's parent is by design never
    /// held, and a scope that lists a document not held yet is not judged
    /// yet.
    ///
    /// Repair judges from entries and wakes only what it rewrites
    /// (docs/DOCS_AT_REST_CONTRACT.md section 3).
    pub async fn repair_tree(&mut self) -> Result<Option<TreeEdit>> {
        let (scope_roots, now) = (self.manifest.scope_roots.clone(), now());
        let edit = self.resident(|tree| tree.repair_held(&scope_roots, &now)).await?;
        if let Some(edit) = &edit {
            self.mark_edit_dirty(edit);
        }
        self.trim();
        Ok(edit)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::local::test_support::*;
    use pimble_crdt::NodeDoc;
    use pimble_host::disk::testfs as tfs;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_create_node() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");

        let mut store = LocalStore::create(&store_path, "Test Store").await.unwrap();
        let root_id = store.root_node_id();

        let doc = Node::document("Test Document");
        let (doc_id, edit) = store.create_node(doc, Some(root_id)).await.unwrap();
        let touched: HashSet<NodeId> = edit.node_ids().into_iter().collect();
        assert_eq!(touched, HashSet::from([doc_id, root_id]), "the node and its parent's list");

        let node = store.get_node(doc_id).await.unwrap();
        assert_eq!(node.metadata.title, "Test Document");
        assert_eq!(node.parent_id, Some(root_id));

        let root = store.get_node(root_id).await.unwrap();
        assert!(root.children.contains(&doc_id));

        assert!(store.create_node(Node::document("Orphan"), Some(NodeId::new())).await.is_err(), "no such parent");
    }

    #[tokio::test]
    async fn test_delete_node() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");

        let mut store = LocalStore::create(&store_path, "Test Store").await.unwrap();
        let root_id = store.root_node_id();

        let doc = Node::document("To Delete");
        let (doc_id, _) = store.create_node(doc, Some(root_id)).await.unwrap();
        let (removal, edit) = store.delete_node(doc_id).await.unwrap();
        assert_eq!(removal.parent_id, root_id);
        assert_eq!(removal.removed, vec![doc_id]);
        let touched: HashSet<NodeId> = edit.node_ids().into_iter().collect();
        assert_eq!(touched, HashSet::from([doc_id, root_id]));

        assert!(matches!(store.get_node(doc_id).await, Err(StoreError::NodeNotFound(_))));
        let root = store.get_node(root_id).await.unwrap();
        assert!(!root.children.contains(&doc_id));
    }

    #[tokio::test]
    async fn test_move_node() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");

        let mut store = LocalStore::create(&store_path, "Test Store").await.unwrap();
        let root_id = store.root_node_id();

        let (folder_a_id, _) = store.create_node(Node::folder("A"), Some(root_id)).await.unwrap();
        let (folder_b_id, _) = store.create_node(Node::folder("B"), Some(root_id)).await.unwrap();
        let (doc_id, _) = store.create_node(Node::document("Doc"), Some(folder_a_id)).await.unwrap();

        let (new_id, left_shares, edit) = store.move_node(doc_id, folder_b_id, Place::Last).await.unwrap();
        assert_eq!(new_id, doc_id, "a plain move keeps the node's id");
        assert!(left_shares.is_empty(), "no share is in play here");
        let touched: HashSet<NodeId> = edit.node_ids().into_iter().collect();
        assert_eq!(touched, HashSet::from([folder_a_id, folder_b_id, doc_id]));

        let a = store.get_node(folder_a_id).await.unwrap();
        assert!(!a.children.contains(&doc_id));
        let b = store.get_node(folder_b_id).await.unwrap();
        assert!(b.children.contains(&doc_id));
        let moved_doc = store.get_node(doc_id).await.unwrap();
        assert_eq!(moved_doc.parent_id, Some(folder_b_id));

        assert!(matches!(store.move_node(root_id, folder_a_id, Place::Last).await, Err(StoreError::InvalidOperation(_))));
        assert!(matches!(store.move_node(folder_b_id, doc_id, Place::Last).await, Err(StoreError::InvalidOperation(_))), "under its own descendant");
        assert!(matches!(store.move_node(doc_id, doc_id, Place::Last).await, Err(StoreError::InvalidOperation(_))));
        assert!(matches!(store.move_node(doc_id, NodeId::new(), Place::Last).await, Err(StoreError::NodeNotFound(_))));
    }

    #[tokio::test]
    async fn delete_tombstones_the_subtree_and_keeps_its_documents() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");
        let mut store = LocalStore::create(&store_path, "Store").await.unwrap();
        let root_id = store.root_node_id();
        let (folder_id, _) = store.create_node(Node::folder("Folder"), Some(root_id)).await.unwrap();
        let (sub_id, _) = store.create_node(Node::folder("Sub"), Some(folder_id)).await.unwrap();
        let (doc_id, _) = store.create_node(Node::document("Doc"), Some(sub_id)).await.unwrap();
        let (keep_id, _) = store.create_node(Node::document("Keep"), Some(root_id)).await.unwrap();
        store.update_node_content(doc_id, NodeDoc::from_plain_text("kept text").unwrap().save()).await.unwrap();
        store.flush().await.unwrap();

        let (removal, _) = store.delete_node(folder_id).await.unwrap();
        assert_eq!(removal.parent_id, root_id);
        assert_eq!(removal.removed, vec![folder_id, sub_id, doc_id], "preorder");

        // Not nodes any more: not listed, not fetched, not the root's child.
        let listed: HashSet<NodeId> = store.list_node_ids().into_iter().collect();
        assert_eq!(listed, HashSet::from([root_id, keep_id]));
        for id in [folder_id, sub_id, doc_id] {
            assert!(matches!(store.get_node(id).await, Err(StoreError::NodeNotFound(_))));
            assert!(store.tree().entry(id).unwrap().fields.as_ref().unwrap().deleted_at.is_some());
        }
        assert_eq!(store.get_node(root_id).await.unwrap().children, vec![keep_id]);

        // Still documents: held, named for sync, and on disk after a flush.
        let held: HashSet<NodeId> = store.doc_ids().into_iter().collect();
        assert_eq!(held, HashSet::from([root_id, keep_id, folder_id, sub_id, doc_id]));
        assert!(store.node_state_vector(doc_id).is_ok());
        store.flush().await.unwrap();
        for id in [folder_id, sub_id, doc_id] {
            assert!(tfs::exists(&node_file(&store_path, id)), "a tombstone's file stays");
        }
        assert!(matches!(store.delete_node(folder_id).await, Err(StoreError::NodeNotFound(_))), "already deleted");
        assert!(matches!(store.delete_node(root_id).await, Err(StoreError::InvalidOperation(_))));

        // And a reopen sees the same.
        let store = LocalStore::open(&store_path).await.unwrap();
        assert_eq!(store.list_node_ids().len(), 2);
        assert_eq!(store.doc_ids().len(), 5);
        assert!(store.get_node(doc_id).await.is_err());
    }

    #[tokio::test]
    async fn undelete_brings_the_subtree_back() {
        let dir = tempdir().unwrap();
        let mut store = LocalStore::create(dir.path().join("test.pimble"), "Store").await.unwrap();
        let root_id = store.root_node_id();
        let (folder_id, _) = store.create_node(Node::folder("Folder"), Some(root_id)).await.unwrap();
        let (doc_id, _) = store.create_node(Node::document("Doc"), Some(folder_id)).await.unwrap();
        let (other_id, _) = store.create_node(Node::document("Other"), Some(root_id)).await.unwrap();
        store.update_node_content(doc_id, NodeDoc::from_plain_text("text").unwrap().save()).await.unwrap();
        store.delete_node(folder_id).await.unwrap();

        assert!(matches!(store.undelete_node(other_id).await, Err(StoreError::InvalidOperation(_))), "not deleted");
        assert!(matches!(store.undelete_node(NodeId::new()).await, Err(StoreError::NodeNotFound(_))));

        let edit = store.undelete_node(folder_id).await.unwrap();
        let touched: HashSet<NodeId> = edit.node_ids().into_iter().collect();
        assert_eq!(touched, HashSet::from([folder_id, doc_id, root_id]));
        assert_eq!(store.get_node(root_id).await.unwrap().children, vec![other_id, folder_id]);
        assert_eq!(store.get_node(folder_id).await.unwrap().children, vec![doc_id]);
        let doc = store.get_node(doc_id).await.unwrap();
        assert_eq!(doc.parent_id, Some(folder_id));
        assert_eq!(text_of(&doc), "text");
        assert!(store.tree().validate_tree().is_empty());
    }

    #[tokio::test]
    async fn update_node_metadata_writes_differences_and_removes_absent_custom_keys() {
        let dir = tempdir().unwrap();
        let mut store = LocalStore::create(dir.path().join("test.pimble"), "Store").await.unwrap();
        let root_id = store.root_node_id();
        let mut node = Node::document("Doc");
        node.metadata.tags = vec!["t".into()];
        node.metadata.custom.insert("icon".into(), serde_json::json!("star"));
        node.metadata.custom.insert("color".into(), serde_json::json!("#112233"));
        let (doc_id, _) = store.create_node(node, Some(root_id)).await.unwrap();
        let sv = store.node_state_vector(doc_id).unwrap();

        // Sending the metadata back unchanged writes nothing at all.
        let metadata = store.get_node(doc_id).await.unwrap().metadata;
        let edit = store.update_node_metadata(doc_id, &metadata).await.unwrap();
        assert!(edit.is_empty());
        assert_eq!(store.node_state_vector(doc_id).unwrap(), sv);

        // The app's "clear the icon": the key is gone from what it sends.
        let mut metadata = metadata;
        metadata.custom.remove("icon");
        metadata.custom.insert("explicit_title".into(), serde_json::json!(true));
        metadata.tags = vec!["t".into(), "u".into()];
        metadata.title = "Renamed".into();
        let edit = store.update_node_metadata(doc_id, &metadata).await.unwrap();
        assert!(edit.node_ids().iter().all(|&id| id == doc_id));
        let node = store.get_node(doc_id).await.unwrap();
        assert_eq!(node.metadata.title, "Renamed");
        assert_eq!(node.metadata.tags, vec!["t".to_string(), "u".to_string()]);
        assert!(!node.metadata.custom.contains_key("icon"), "an absent key is removed");
        assert_eq!(node.metadata.custom.get("color"), Some(&serde_json::json!("#112233")));
        assert_eq!(node.metadata.custom.get("explicit_title"), Some(&serde_json::json!(true)));

        assert!(matches!(store.update_node_metadata(NodeId::new(), &metadata).await, Err(StoreError::NodeNotFound(_))));
    }
}
