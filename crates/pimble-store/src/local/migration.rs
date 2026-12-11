//! The one-way migration of a store of the previous layout (a tree document
//! beside the node documents) to node documents alone
//! (docs/NODE_DOCUMENT_CONTRACT.md section 3).

use std::collections::{HashMap, HashSet};

use pimble_core::NodeId;
use pimble_crdt::{NodeDoc, StoreDocument};

use super::LocalStore;
use crate::error::{Result, StoreError};

impl LocalStore {
    /// The migration of docs/NODE_DOCUMENT_CONTRACT.md section 3: for every
    /// entry of the previous layout's tree document, write the `node` and
    /// `children` roots into that node's document in `docs` (its content
    /// document as loaded from disk, or a new empty one for a node that
    /// never had content): type, title, parent (none for the root),
    /// timestamps, tags, custom, and the children in the entry's order.
    /// Returns the ids written.
    ///
    /// Idempotent: a document that is already initialised is left alone,
    /// whether by an earlier run here or by a peer's migration that arrived
    /// through sync. Two replicas migrating the same store independently
    /// write the same values under different yrs client ids and converge
    /// (fields last-writer-wins to the same value, children lists doubled
    /// and then deduplicated by the first repair); the contract says why a
    /// fixed client id is the wrong fix for that.
    pub(super) fn migrate(store_doc: &StoreDocument, manifest_root: NodeId, docs: &mut HashMap<NodeId, NodeDoc>) -> Result<HashSet<NodeId>> {
        let root = store_doc.root_node_id().unwrap_or(manifest_root);
        let mut written = HashSet::new();
        for id in store_doc.list_node_ids().map_err(StoreError::from)? {
            let doc = docs.entry(id).or_default();
            if doc.is_initialised() {
                continue;
            }
            let info = store_doc.get_node_info(id).map_err(StoreError::from)?;
            let parent = if id == root { None } else { info.parent_id };
            doc.init(&info.node_type, &info.title, parent, &info.created_at).map_err(StoreError::from)?;
            if !info.tags.is_empty() {
                doc.set_tags(&info.tags, &info.modified_at).map_err(StoreError::from)?;
            }
            // In key order: the order of writes never matters to the merge,
            // but a deterministic document is easier to compare in a test.
            let mut custom: Vec<_> = info.custom.iter().collect();
            custom.sort_by(|a, b| a.0.cmp(b.0));
            for (key, value) in custom {
                doc.set_custom(key, value, &info.modified_at).map_err(StoreError::from)?;
            }
            for (at, child) in store_doc.get_children(id).map_err(StoreError::from)?.into_iter().enumerate() {
                doc.insert_child(at, child).map_err(StoreError::from)?;
            }
            // Last: the setters above stamp `modified_at`, and the entry's
            // own timestamps are what the node keeps.
            doc.set_timestamps(&info.created_at, &info.modified_at).map_err(StoreError::from)?;
            written.insert(id);
        }
        Ok(written)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::local::test_support::*;
    use chrono::{DateTime, Utc};
    use pimble_core::{StoreId, StoreManifest};
    use pimble_crdt::ContentDoc;
    use pimble_host::disk::testfs as tfs;
    use tempfile::tempdir;

    // ── Migration from the previous layout ───────────────────────────────

    /// Everything a node had in the previous layout, to check it survived.
    struct OldNode {
        id: NodeId,
        parent: NodeId,
        node_type: &'static str,
        title: &'static str,
        tags: Vec<String>,
        custom: Vec<(&'static str, serde_json::Value)>,
        created_at: &'static str,
        modified_at: &'static str,
        text: Option<&'static str>,
    }

    /// A store directory as the previous layout wrote it: a version 3
    /// manifest, `store.yrs` built with `StoreDocument`, and a
    /// `nodes/{id}.yrs` content document for every node that had text.
    /// Returns the root id and the nodes in creation order.
    async fn write_old_layout_store(store_path: &Path, name: &str) -> (StoreId, NodeId, Vec<OldNode>) {
        tfs::create_dir_all(store_path.join("nodes")).unwrap();
        let root_id = NodeId::new();
        let store_id = StoreId::new();
        let manifest = StoreManifest {
            version: 3,
            id: store_id,
            name: name.into(),
            root_node_id: root_id,
            created_at: Utc::now(),
            modified_at: Utc::now(),
            kind: pimble_core::StoreKind::Plain,
            scope_roots: Vec::new(),
            ended_roots: Vec::new(),
            format: 1,
        };
        tfs::write(store_path.join("manifest.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();

        let folder = NodeId::new();
        let nodes = vec![
            OldNode {
                id: folder,
                parent: root_id,
                node_type: "folder",
                title: "Folder",
                tags: vec!["draft".into()],
                custom: vec![("color", serde_json::json!("#abcdef"))],
                created_at: "2025-01-01T00:00:00+00:00",
                modified_at: "2025-01-02T00:00:00+00:00",
                text: None,
            },
            OldNode {
                id: NodeId::new(),
                parent: folder,
                node_type: "document",
                title: "Second",
                tags: vec![],
                custom: vec![],
                created_at: "2025-02-01T00:00:00+00:00",
                modified_at: "2025-02-02T00:00:00+00:00",
                text: Some("second body\nsecond line"),
            },
            OldNode {
                id: NodeId::new(),
                parent: folder,
                node_type: "document",
                title: "First",
                tags: vec!["a".into(), "b".into()],
                custom: vec![("explicit_title", serde_json::json!(true)), ("icon", serde_json::json!("star"))],
                created_at: "2025-03-01T00:00:00+00:00",
                modified_at: "2025-03-02T00:00:00+00:00",
                text: Some("first body"),
            },
            OldNode {
                id: NodeId::new(),
                parent: root_id,
                node_type: "document",
                title: "Empty",
                tags: vec![],
                custom: vec![],
                created_at: "2025-04-01T00:00:00+00:00",
                modified_at: "2025-04-02T00:00:00+00:00",
                text: None,
            },
        ];

        let mut store_doc = StoreDocument::new(name, root_id).unwrap();
        for node in &nodes {
            store_doc.add_node(node.id, Some(node.parent), node.node_type, node.title).unwrap();
            if !node.tags.is_empty() {
                store_doc.set_tags(node.id, &node.tags).unwrap();
            }
            for (key, value) in &node.custom {
                store_doc.set_custom(node.id, key, value).unwrap();
            }
            if let Some(text) = node.text {
                let content = ContentDoc::from_plain_text(text).unwrap();
                tfs::write(store_path.join("nodes").join(format!("{}.yrs", node.id)), content.save()).unwrap();
            }
        }
        // "Second" was created before "First" but sits after it: the order
        // of the list, not of creation, is what must survive.
        store_doc.move_node(nodes[2].id, folder, Some(0)).unwrap();
        // Last, since every old-layout edit above stamps `modified_at`.
        for node in &nodes {
            store_doc.set_timestamps(node.id, node.created_at, node.modified_at).unwrap();
        }
        tfs::write(store_path.join("store.yrs"), store_doc.save()).unwrap();
        (store_id, root_id, nodes)
    }

    async fn assert_migrated(store: &LocalStore, root_id: NodeId, nodes: &[OldNode], name: &str) {
        let root = store.get_node(root_id).await.unwrap();
        assert_eq!(root.metadata.title, name);
        assert_eq!(root.parent_id, None);
        assert_eq!(root.node_type, "folder");
        for old in nodes {
            let node = store.get_node(old.id).await.unwrap();
            assert_eq!(node.parent_id, Some(old.parent), "{}", old.title);
            assert_eq!(node.node_type, old.node_type);
            assert_eq!(node.metadata.title, old.title);
            assert_eq!(node.metadata.tags, old.tags);
            assert_eq!(node.metadata.custom.len(), old.custom.len());
            for (key, value) in &old.custom {
                assert_eq!(node.metadata.custom.get(*key), Some(value), "{}.{}", old.title, key);
            }
            assert_eq!(node.metadata.created_at, DateTime::parse_from_rfc3339(old.created_at).unwrap());
            assert_eq!(node.metadata.modified_at, DateTime::parse_from_rfc3339(old.modified_at).unwrap());
            assert_eq!(text_of(&node), old.text.unwrap_or(""));
        }
        // The lists, in the old order.
        assert_eq!(root.children, vec![nodes[0].id, nodes[3].id]);
        assert_eq!(store.get_node(nodes[0].id).await.unwrap().children, vec![nodes[2].id, nodes[1].id]);
        assert!(store.tree().validate_tree().is_empty());
        assert_eq!(store.list_node_ids().len(), nodes.len() + 1);
    }

    #[tokio::test]
    async fn an_old_layout_store_is_migrated_at_open_once() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("old.pimble");
        let (store_id, root_id, nodes) = write_old_layout_store(&store_path, "Old Store").await;

        let store = LocalStore::open(&store_path).await.unwrap();
        assert_eq!(store.id, store_id);
        // Every document is written by this build, so the migrated store is
        // of the format it writes (docs/FORMAT_GATE_CONTRACT.md section 3).
        assert_eq!((store.format(), store.manifest().version), (pimble_core::format::WRITES, StoreManifest::GATED_VERSION));
        assert_migrated(&store, root_id, &nodes, "Old Store").await;
        assert!(!tfs::exists(&store_path.join("store.yrs")), "the tree document is retired");
        assert!(tfs::exists(&store_path.join("store.yrs.migrated")));
        for id in std::iter::once(root_id).chain(nodes.iter().map(|n| n.id)) {
            assert!(tfs::exists(&node_file(&store_path, id)), "every node has a document on disk, content or not");
        }
        drop(store);

        // A second open finds nothing to migrate and writes nothing.
        let snapshot = |path: &Path| -> HashMap<String, Vec<u8>> {
            tfs::read_dir(path.join("nodes"))
                .unwrap()
                .into_iter()
                .map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), tfs::read(&p).unwrap()))
                .collect()
        };
        let manifest_before = tfs::read(store_path.join("manifest.json")).unwrap();
        let files_before = snapshot(&store_path);
        let store = LocalStore::open(&store_path).await.unwrap();
        assert_migrated(&store, root_id, &nodes, "Old Store").await;
        assert_eq!(snapshot(&store_path), files_before, "no document was rewritten");
        assert_eq!(tfs::read(store_path.join("manifest.json")).unwrap(), manifest_before);
        let manifest_json = tfs::read_to_string(store_path.join("manifest.json")).unwrap();
        assert!(manifest_json.contains(&format!("\"version\": {}", StoreManifest::GATED_VERSION)), "{manifest_json}");
        assert!(manifest_json.contains(&format!("\"format\": {}", pimble_core::format::WRITES)), "{manifest_json}");
    }

    /// A crash between writing the migrated documents and retiring
    /// `store.yrs`: the next open runs the migration again over documents
    /// that are already initialised, and leaves them exactly as they are.
    #[tokio::test]
    async fn migration_is_idempotent_over_initialised_documents() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("old.pimble");
        let (_, root_id, nodes) = write_old_layout_store(&store_path, "Old Store").await;
        let store_doc_bytes = tfs::read(store_path.join("store.yrs")).unwrap();

        let store = LocalStore::open(&store_path).await.unwrap();
        let states = saved_documents(&store).await;
        drop(store);

        // Put the tree document back, as if the rename never happened.
        tfs::write(store_path.join("store.yrs"), &store_doc_bytes).unwrap();
        tfs::remove_file(store_path.join("store.yrs.migrated")).unwrap();
        let store = LocalStore::open(&store_path).await.unwrap();
        assert_migrated(&store, root_id, &nodes, "Old Store").await;
        assert!(!tfs::exists(&store_path.join("store.yrs")));
        let mut after = saved_documents(&store).await;
        let mut before = states;
        before.sort();
        after.sort();
        assert_eq!(before, after, "the second migration wrote nothing into any document");
    }

    /// Every held document of `store`, saved.
    async fn saved_documents(store: &LocalStore) -> Vec<Vec<u8>> {
        let mut saved = Vec::new();
        for id in store.doc_ids() {
            saved.push(store.node_doc_bytes(id).await.unwrap());
        }
        saved
    }

    /// `id`'s document in `store` saved, or `None` when it is not held.
    async fn saved_if_held(store: &LocalStore, id: NodeId) -> Option<Vec<u8>> {
        match store.tree().is_held(id) {
            true => Some(store.node_doc_bytes(id).await.unwrap()),
            false => None,
        }
    }

    fn copy_dir(from: &Path, to: &Path) {
        tfs::copy_dir(from, to).unwrap();
    }

    /// Two replicas migrating the same old store independently, then
    /// reconciling document by document, converge on one tree with no
    /// duplicate children (docs/NODE_DOCUMENT_CONTRACT.md section 3).
    #[tokio::test]
    async fn two_independent_migrations_converge_without_duplicates() {
        let dir = tempdir().unwrap();
        let path_a = dir.path().join("a.pimble");
        let path_b = dir.path().join("b.pimble");
        let (_, root_id, nodes) = write_old_layout_store(&path_a, "Shared").await;
        copy_dir(&path_a, &path_b);

        let mut a = LocalStore::open(&path_a).await.unwrap();
        let mut b = LocalStore::open(&path_b).await.unwrap();
        assert_migrated(&a, root_id, &nodes, "Shared").await;
        assert_migrated(&b, root_id, &nodes, "Shared").await;

        // One reconcile round: every document's snapshot both ways, a repair
        // on each side, and each side's repair applied to the other.
        let ids: HashSet<NodeId> = a.doc_ids().into_iter().chain(b.doc_ids()).collect();
        for &id in &ids {
            let from_a = saved_if_held(&a, id).await;
            let from_b = saved_if_held(&b, id).await;
            if let Some(bytes) = from_a {
                b.apply_node_update(id, &bytes).await.unwrap();
            }
            if let Some(bytes) = from_b {
                a.apply_node_update(id, &bytes).await.unwrap();
            }
        }
        // Before the repair the lists hold both migrations' entries.
        assert_eq!(a.peek(root_id).await.unwrap().unwrap().children().len(), 4);
        let repair_a = a.repair_tree().await.unwrap().expect("doubled lists need a repair");
        let repair_b = b.repair_tree().await.unwrap().expect("doubled lists need a repair");
        for (id, update) in &repair_a.touched {
            b.apply_node_update(*id, update).await.unwrap();
        }
        for (id, update) in &repair_b.touched {
            a.apply_node_update(*id, update).await.unwrap();
        }
        assert!(a.repair_tree().await.unwrap().is_none(), "converged in one round");
        assert!(b.repair_tree().await.unwrap().is_none());

        for store in [&a, &b] {
            assert_migrated(store, root_id, &nodes, "Shared").await;
            for id in store.doc_ids() {
                let list = store.peek(id).await.unwrap().unwrap().children();
                let unique: HashSet<NodeId> = list.iter().copied().collect();
                assert_eq!(list.len(), unique.len(), "duplicate children in {}", id);
            }
        }
        for &id in &ids {
            assert_eq!(a.peek(id).await.unwrap().unwrap().children(), b.peek(id).await.unwrap().unwrap().children());
            assert_eq!(a.get_node(id).await.unwrap().metadata.title, b.get_node(id).await.unwrap().metadata.title);
        }
        a.flush().await.unwrap();
        b.flush().await.unwrap();
    }
}
