//! Making a store: creating one (whole or a partial replica), opening one
//! from its folder, and loading its node documents.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::Utc;
use pimble_core::format::Formats;
use pimble_core::{NodeId, Readable, StoreId, StoreManifest};
use pimble_crdt::{Entry, NodeDoc, StoreDocument, Tree};
use pimble_host::{Disk, Runtime};
use tracing::{info, warn};

use super::folder::{self, classify_node_file, content_hash, NodeFile};
use super::{now, LinkAccess, LocalStore};
use crate::blobs::BlobStore;
use crate::error::{Result, StoreError};

/// Peek a store directory's `manifest.json` to learn its
/// [`pimble_core::StoreKind`] without committing to opening it as a
/// [`LocalStore`] (only ever `Plain`) or a `Vault` store
/// (docs/CRYPTO_CONTRACT.md) — `StoreManager::open_local_store` reads this
/// first to decide which one to construct.
pub async fn peek_manifest_kind(path: impl AsRef<Path>) -> Result<pimble_core::StoreKind> {
    Ok(peek_manifest(path).await?.kind)
}

/// A store directory's whole manifest, read without opening the store.
pub async fn peek_manifest(path: impl AsRef<Path>) -> Result<StoreManifest> {
    peek_manifest_on(&Disk::default(), path).await
}

/// [`peek_manifest`] on `disk`.
pub async fn peek_manifest_on(disk: &Disk, path: impl AsRef<Path>) -> Result<StoreManifest> {
    let manifest_path = path.as_ref().join(LocalStore::MANIFEST_FILE);
    let manifest_json = disk
        .read_to_string(&manifest_path)
        .await
        .map_err(|_| StoreError::InvalidPath(format!("No manifest found at {}", manifest_path.display())))?;
    Ok(serde_json::from_str(&manifest_json)?)
}

/// What `load_node_docs` found in `nodes/`.
#[derive(Default)]
struct LoadedDocs {
    /// The documents themselves, when the open keeps them (a migration
    /// writes into every one); otherwise empty.
    docs: HashMap<NodeId, NodeDoc>,
    /// What each document derives (`Entry::derive`), when the open does not
    /// keep them: the document itself is dropped once read
    /// (docs/DOCS_AT_REST_CONTRACT.md section 7).
    entries: HashMap<NodeId, Entry>,
    /// Each document's file length: what the budget counts.
    weights: HashMap<NodeId, usize>,
    /// The hash of each loaded document's bytes (`LocalStore::disk_hashes`).
    hashes: HashMap<NodeId, u64>,
    /// Conflict copies, each with the node it is a copy of.
    conflicts: Vec<(NodeId, PathBuf)>,
}

/// How many node documents a store's open reads at once.
const READS_AT_ONCE: usize = 16;

impl LocalStore {
    /// Create a new local store at the given path, with a freshly generated id.
    pub async fn create(path: impl AsRef<Path>, name: impl Into<String>) -> Result<Self> {
        Self::create_on(&Disk::default(), &Runtime::default(), path, name, None, None, Formats::THIS_BUILD.writes).await
    }

    /// Like [`LocalStore::create`], but under a chosen `id` rather than a
    /// freshly generated one (docs/CRYPTO_CONTRACT.md: `createStore`'s
    /// `store_id`, letting the accounts service create the hosted twin of a
    /// local store under the local store's own id). Refusing an id already
    /// open is the caller's job (`StoreManager`), same as for a fresh id.
    pub async fn create_with_id(path: impl AsRef<Path>, name: impl Into<String>, id: StoreId) -> Result<Self> {
        Self::create_on(&Disk::default(), &Runtime::default(), path, name, Some(id), None, Formats::THIS_BUILD.writes).await
    }

    /// [`LocalStore::create`] (or, with `id`, [`LocalStore::create_with_id`])
    /// on `disk`, timed by `runtime`, keeping this computer's own state under
    /// `state_root` (as [`LocalStore::open_in`]) from the first write on: the
    /// root's first write leaves its private copy too. The store is written
    /// by a build that writes format `writes` (`Formats::writes`): the root's
    /// file is its first document, so a build writing 2 creates a store of
    /// format 2 (docs/FORMAT_GATE_CONTRACT.md section 3).
    pub async fn create_on(
        disk: &Disk,
        runtime: &Runtime,
        path: impl AsRef<Path>,
        name: impl Into<String>,
        id: Option<StoreId>,
        state_root: Option<&Path>,
        writes: u32,
    ) -> Result<Self> {
        let disk = disk.clone();
        let path = path.as_ref().to_path_buf();
        let name = name.into();

        // Check if store already exists
        if disk.exists(&path).await {
            return Err(StoreError::StoreExists(path.display().to_string()));
        }

        // Create directory structure
        disk.create_dir_all(&path).await?;
        disk.create_dir(path.join(Self::NODES_DIR)).await?;
        disk.create_dir(path.join(Self::ASSETS_DIR)).await?;

        // Create root node ID
        let root_node_id = NodeId::new();

        // Create manifest
        let mut manifest = StoreManifest::new(&name, root_node_id);
        if let Some(id) = id {
            manifest.id = id;
        }

        // Write manifest
        let manifest_json = serde_json::to_string_pretty(&manifest)?;
        disk.write(path.join(Self::MANIFEST_FILE), &manifest_json).await?;

        // The root folder is the store's first document.
        let tree = Tree::new(root_node_id, &name, &now()).map_err(StoreError::from)?;
        let state_dir = state_root.map(|root| root.join(manifest.id.to_string()));

        let mut store = Self {
            id: manifest.id,
            blobs: BlobStore::new_on(&disk, runtime, manifest.id, &path),
            disk,
            path,
            manifest_base: manifest.clone(),
            manifest_hash: Some(content_hash(manifest_json.as_bytes())),
            manifest,
            writes,
            tree,
            dirty: HashSet::from([root_node_id]),
            link_access: Default::default(),
            state_dir,
            disk_hashes: HashMap::new(),
            folder_merges: Vec::new(),
            cache: super::cache::Cache::new(runtime),
        };

        store.flush().await?;

        info!("Created local store '{}' at {:?}", name, store.path);
        Ok(store)
    }

    /// Create a local replica of a store held by a remote server
    /// (docs/SYNC_CONTRACT.md decision 8): same directory layout as
    /// [`LocalStore::create`], but with the given `id`/`root_node_id`
    /// (matching the remote's) and **no documents at all**. The first
    /// reconcile with the remote brings every document over, the root's
    /// among them.
    ///
    /// The root document must never be created here: the peer's root
    /// document has the same id, and two documents initialised for one id
    /// merge by last-writer-wins per field, which can leave the root with
    /// this side's empty `tags` and `custom` instead of the peer's. Until the
    /// peer's root arrives the tree is empty (`get_node` on the root is
    /// `NodeNotFound`), and a replica reopened before its first reconcile
    /// stays that way: `open` creates nothing either.
    ///
    /// A partial replica (docs/NODE_DOCUMENT_CONTRACT.md section 5, a share's
    /// recipient) names its scope roots in `scope_roots` and takes the first
    /// of them as `root_node_id`: the tree starts at the shared node, whose
    /// own `parent_id` names a document this replica never holds and is
    /// never rewritten (the tree's root is exempt from repair).
    pub async fn create_replica(
        path: impl AsRef<Path>,
        id: StoreId,
        name: impl Into<String>,
        root_node_id: NodeId,
    ) -> Result<Self> {
        Self::create_replica_with_scope(path, id, name, root_node_id, Vec::new()).await
    }

    /// [`LocalStore::create_replica`] with `scope_roots` (empty for a whole
    /// replica). With roots, `root_node_id` is ignored in favour of the first.
    pub async fn create_replica_with_scope(
        path: impl AsRef<Path>,
        id: StoreId,
        name: impl Into<String>,
        root_node_id: NodeId,
        scope_roots: Vec<NodeId>,
    ) -> Result<Self> {
        Self::create_replica_on(&Disk::default(), &Runtime::default(), path, id, name, root_node_id, scope_roots).await
    }

    /// [`LocalStore::create_replica_with_scope`] on `disk`, timed by
    /// `runtime`. A replica is created holding no document, so nothing is
    /// written in any format yet; it writes this build's format until whoever
    /// holds it says otherwise (`StoreManager` sets its own, `set_writes`,
    /// before the first document arrives).
    pub async fn create_replica_on(
        disk: &Disk,
        runtime: &Runtime,
        path: impl AsRef<Path>,
        id: StoreId,
        name: impl Into<String>,
        root_node_id: NodeId,
        scope_roots: Vec<NodeId>,
    ) -> Result<Self> {
        let disk = disk.clone();
        let path = path.as_ref().to_path_buf();
        let name = name.into();
        let root_node_id = scope_roots.first().copied().unwrap_or(root_node_id);

        if disk.exists(&path).await {
            return Err(StoreError::StoreExists(path.display().to_string()));
        }

        disk.create_dir_all(&path).await?;
        disk.create_dir(path.join(Self::NODES_DIR)).await?;
        disk.create_dir(path.join(Self::ASSETS_DIR)).await?;

        let now = Utc::now();
        let manifest = StoreManifest {
            version: StoreManifest::CURRENT_VERSION,
            id,
            name: name.clone(),
            root_node_id,
            created_at: now,
            modified_at: now,
            kind: pimble_core::StoreKind::Plain,
            scope_roots,
            ended_roots: Vec::new(),
            format: pimble_core::format::UNANNOUNCED,
        };

        let manifest_json = serde_json::to_string_pretty(&manifest)?;
        disk.write(path.join(Self::MANIFEST_FILE), &manifest_json).await?;

        let store = Self {
            id: manifest.id,
            blobs: BlobStore::new_on(&disk, runtime, manifest.id, &path),
            disk,
            path,
            manifest_base: manifest.clone(),
            manifest_hash: Some(content_hash(manifest_json.as_bytes())),
            manifest,
            writes: Formats::THIS_BUILD.writes,
            tree: Tree::from_docs(root_node_id, HashMap::new()),
            dirty: HashSet::new(),
            link_access: Default::default(),
            state_dir: None,
            disk_hashes: HashMap::new(),
            folder_merges: Vec::new(),
            cache: super::cache::Cache::new(runtime),
        };

        info!("Created replica store '{}' ({}) at {:?}", name, id, store.path);
        Ok(store)
    }

    /// Open an existing local store: every node document is loaded, a store
    /// of the previous layout is migrated (see [`LocalStore::migrate`]), the
    /// manifest root is adopted from the documents when it names none of
    /// them, and the tree is repaired (docs/NODE_DOCUMENT_CONTRACT.md
    /// section 2: repair runs at open). Manifest versions other than the
    /// previous and the current one are refused: nothing older is migrated.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_on(&Disk::default(), &Runtime::default(), path, None, Formats::THIS_BUILD).await
    }

    /// [`LocalStore::open`], keeping this computer's own state for the store
    /// under `state_root` (`<state root>/<store id>/`,
    /// docs/STORE_FOLDERS_CONTRACT.md rule 1): what the folder still holds of
    /// it is moved out first, once (see `folder::migrate_per_computer_state`).
    /// Conflict copies a sync tool left in `nodes/` are merged into their
    /// documents and removed (rule 4).
    pub async fn open_in(path: impl AsRef<Path>, state_root: Option<&Path>) -> Result<Self> {
        Self::open_on(&Disk::default(), &Runtime::default(), path, state_root, Formats::THIS_BUILD).await
    }

    /// [`LocalStore::open_in`] on `disk`, timed by `runtime`, by a build
    /// that reads and writes `formats` (docs/FORMAT_GATE_CONTRACT.md section
    /// 3): a manifest it does not read is refused before anything is
    /// touched.
    pub async fn open_on(disk: &Disk, runtime: &Runtime, path: impl AsRef<Path>, state_root: Option<&Path>, formats: Formats) -> Result<Self> {
        let disk = disk.clone();
        let path = path.as_ref().to_path_buf();

        // Read manifest
        let manifest_path = path.join(Self::MANIFEST_FILE);
        if !disk.exists(&manifest_path).await {
            return Err(StoreError::InvalidPath(format!(
                "No manifest found at {}",
                manifest_path.display()
            )));
        }

        let manifest_json = disk.read_to_string(&manifest_path).await?;
        let mut manifest: StoreManifest = serde_json::from_str(&manifest_json)?;
        let manifest_base = manifest.clone();
        let manifest_hash = Some(content_hash(manifest_json.as_bytes()));

        let previous_layout = match manifest.readable_by(formats) {
            Readable::Yes => false,
            Readable::Migrate => true,
            Readable::TooOld => return Err(StoreError::UnsupportedFormat { path, version: manifest.version }),
            Readable::TooNew => return Err(StoreError::WrittenByNewer { path, version: manifest.version, format: manifest.format }),
        };

        let state_dir = state_root.map(|root| root.join(manifest.id.to_string()));
        if let Some(state_dir) = &state_dir {
            folder::migrate_per_computer_state(&disk, &path, state_dir, manifest.id).await;
            // The link's state files of this computer, into one record
            // (docs/ONE_CODEBASE_CONTRACT.md decision 7).
            let devices = state_root.and_then(crate::sync_state::legacy_devices_path);
            crate::sync_state::migrate(&disk, state_dir, manifest.id, devices.as_deref()).await;
        }

        let nodes_dir = path.join(Self::NODES_DIR);
        disk.create_dir_all(&nodes_dir).await?;
        folder::sweep_stale_temporaries(&disk, runtime, &nodes_dir).await;
        // The previous layout's tree document, when it is still there, is
        // written into the node documents before anything else happens: that
        // open keeps every document it reads. Every other open keeps none
        // (docs/DOCS_AT_REST_CONTRACT.md section 7).
        let store_doc_path = path.join(Self::STORE_DOC_FILE);
        let previous_tree_doc = disk.exists(&store_doc_path).await;
        let loaded = Self::load_node_docs(&disk, &nodes_dir, previous_tree_doc).await?;
        let mut docs = loaded.docs;
        let mut dirty = HashSet::new();
        if previous_tree_doc {
            let bytes = disk.read(&store_doc_path).await?;
            let store_doc = StoreDocument::load(&bytes).map_err(StoreError::from)?;
            dirty = Self::migrate(&store_doc, manifest.root_node_id, &mut docs)?;
            info!(
                "Store {}: migrated {} node(s) from {} into their node documents",
                manifest.id,
                dirty.len(),
                Self::STORE_DOC_FILE
            );
        }
        if previous_layout {
            manifest.version = manifest.version.max(StoreManifest::CURRENT_VERSION);
        }

        // A `sync.json` that does not parse is the link's problem to report
        // (`read_sync_config` fails the same way later); the store still
        // opens, with the access an unlinked store has.
        let link_access = match Self::read_sync_config_at(&disk, &path).await {
            Ok(Some(config)) => LinkAccess::of(&config),
            _ => LinkAccess::default(),
        };

        let mut store = Self {
            id: manifest.id,
            blobs: BlobStore::new_on(&disk, runtime, manifest.id, &path),
            disk,
            path,
            tree: if previous_tree_doc {
                Tree::from_docs(manifest.root_node_id, docs)
            } else {
                Tree::from_entries(manifest.root_node_id, loaded.entries)
            },
            manifest,
            writes: formats.writes,
            dirty,
            link_access,
            state_dir,
            disk_hashes: loaded.hashes,
            manifest_base,
            manifest_hash,
            folder_merges: Vec::new(),
            cache: super::cache::Cache::new(runtime),
        };
        for (id, length) in loaded.weights {
            store.weigh(id, length);
        }
        store.note_all_resident();

        // What a sync tool could not reconcile and kept beside the document
        // (rule 4): merged in, the merged document written, the copy removed.
        for (node_id, file) in loaded.conflicts {
            store.absorb_conflict_file(node_id, &file).await?;
        }

        // Nothing is mid-upload in a store that is only now opening: what an
        // abandoned picture upload left in `blobs/` goes.
        if let Err(e) = store.blobs.sweep_partial().await {
            warn!("Store {}: could not clear unfinished picture uploads: {}", store.id, e);
        }

        if previous_tree_doc {
            // Every migrated document reaches disk before the tree document
            // is retired: a crash in between re-runs the migration on the
            // next open, which then finds every document initialised, writes
            // nothing, and only renames.
            store.flush().await?;
            store.disk.rename(&store_doc_path, store.path.join(Self::MIGRATED_STORE_DOC_FILE)).await?;
        }

        // A manifest whose root names no node (a replica created around a
        // placeholder root, filled by a sync that never got to adopt it)
        // takes the root the documents agree on, so the tree starts
        // somewhere; the server's `adopt_document_root` does the same as
        // documents arrive.
        if !store.tree.has_node(store.manifest.root_node_id) {
            if let Some(root) = store.document_root() {
                info!("Store {}: manifest root {} replaced by the documents' root {}", store.id, store.manifest.root_node_id, root);
                store.set_root_node_id(root).await?;
            }
        }

        if let Some(edit) = store.repair_tree().await? {
            warn!("Store {}: tree repaired at open, {} document(s) touched", store.id, edit.touched.len());
        }
        if !store.dirty.is_empty() || previous_layout {
            store.flush().await?;
        }
        // Nothing has seen this store yet, so nothing it merged at open is
        // news to anyone.
        store.folder_merges.clear();
        store.trim();

        info!("Opened local store '{}' from {:?}", store.manifest.name, store.path);
        Ok(store)
    }

    /// Load every `nodes/{id}.yrs`. A file that is not a node document (a
    /// name that is not a node id, an unfinished `.tmp`, bytes yrs cannot
    /// read) is skipped with a warning rather than failing the open: the
    /// store still opens, and a peer that holds the document sends it whole
    /// on the next reconcile. A sync tool's conflict copy of a document
    /// (`classify_node_file`) is not loaded but named in `conflicts`, for
    /// `open` to merge once the documents are in place.
    ///
    /// With `keep`, the documents are kept; without, each is read, its entry
    /// derived, and dropped, so an open never holds more than the reads in
    /// flight decoded.
    async fn load_node_docs(disk: &Disk, nodes_dir: &Path, keep: bool) -> Result<LoadedDocs> {
        use futures::StreamExt;
        let mut loaded = LoadedDocs::default();
        let mut documents = Vec::new();
        for entry in disk.list(nodes_dir).await? {
            let file = entry.path;
            let Some(name) = file.file_name().and_then(|n| n.to_str()) else { continue };
            match classify_node_file(name) {
                NodeFile::Document(id) => documents.push((id, file)),
                NodeFile::Conflict(id) => loaded.conflicts.push((id, file)),
                NodeFile::Other => {
                    if name.ends_with(".yrs") {
                        warn!("Skipping {:?}: not named by a node id", file);
                    }
                }
            }
        }
        // Several reads in flight at once: each is a round trip on the
        // browser's OPFS (Firefox's especially), and a store is hundreds of
        // files. What is loaded does not depend on the order they come in.
        let mut reads = futures::stream::iter(documents)
            .map(|(id, file)| async move {
                let read = disk.read(&file).await;
                (id, file, read)
            })
            .buffer_unordered(READS_AT_ONCE);
        while let Some((id, file, read)) = reads.next().await {
            let bytes = match read {
                Ok(bytes) => bytes,
                // A file that does not open (a sealed disk's file written
                // only in part: the browser's fallback write, killed midway)
                // is skipped as a document that does not load is.
                Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                    warn!("Skipping node document {:?}: {}", file, e);
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            match NodeDoc::load(&bytes) {
                Ok(doc) => {
                    loaded.hashes.insert(id, content_hash(&bytes));
                    loaded.weights.insert(id, bytes.len());
                    if keep {
                        loaded.docs.insert(id, doc);
                    } else {
                        loaded.entries.insert(id, Entry::derive(&doc));
                    }
                }
                Err(e) => warn!("Skipping node document {:?}: {}", file, e),
            }
        }
        // In name order, so a run is the same run every time.
        loaded.conflicts.sort_by(|a, b| a.1.cmp(&b.1));
        Ok(loaded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::test_support::*;
    use pimble_core::Node;
    use pimble_host::disk::testfs as tfs;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_create_store() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");

        let store = LocalStore::create(&store_path, "Test Store").await.unwrap();
        assert!(tfs::exists(&store_path));
        assert!(tfs::exists(&store_path.join("manifest.json")));
        assert!(tfs::exists(&store_path.join("nodes")));
        assert!(tfs::exists(&node_file(&store_path, store.root_node_id())), "the root is a document");
        assert!(!tfs::exists(&store_path.join("store.yrs")), "no tree document");
        // Its root is a document this build wrote (docs/FORMAT_GATE_CONTRACT.md section 3).
        assert_eq!((store.format(), store.manifest().version), (pimble_core::format::WRITES, StoreManifest::GATED_VERSION));
    }

    #[tokio::test]
    async fn test_open_store() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");

        let store = LocalStore::create(&store_path, "Test Store").await.unwrap();
        let store_id = store.id;
        let root_id = store.root_node_id();
        drop(store);

        let store = LocalStore::open(&store_path).await.unwrap();
        assert_eq!(store.id, store_id);
        assert_eq!(store.get_node(root_id).await.unwrap().metadata.title, "Test Store");
    }

    #[tokio::test]
    async fn test_open_rejects_unsupported_format() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");
        tfs::create_dir_all(&store_path).unwrap();

        // A manifest declaring a version older than the one migrated.
        let manifest = StoreManifest {
            version: 2,
            id: StoreId::new(),
            name: "Old Store".into(),
            root_node_id: NodeId::new(),
            created_at: Utc::now(),
            modified_at: Utc::now(),
            kind: pimble_core::StoreKind::Plain,
            scope_roots: Vec::new(),
            ended_roots: Vec::new(),
            format: 1,
        };
        tfs::write(
            store_path.join("manifest.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        ).unwrap();

        match LocalStore::open(&store_path).await {
            Err(StoreError::UnsupportedFormat { version, .. }) => assert_eq!(version, 2),
            Err(other) => panic!("expected UnsupportedFormat, got {:?}", other),
            Ok(_) => panic!("expected an error opening an unsupported-format store"),
        }
    }

    #[tokio::test]
    async fn test_persist_and_reopen() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");

        let doc_id;
        let store_id;
        {
            let mut store = LocalStore::create(&store_path, "Test Store").await.unwrap();
            store_id = store.id;
            let root_id = store.root_node_id();

            let doc = Node::document("Persistent Doc");
            doc_id = store.create_node(doc, Some(root_id)).await.unwrap().0;
            store.flush().await.unwrap();
        }

        let store = LocalStore::open(&store_path).await.unwrap();
        assert_eq!(store.id, store_id);
        let node = store.get_node(doc_id).await.unwrap();
        assert_eq!(node.metadata.title, "Persistent Doc");
    }

    #[tokio::test]
    async fn test_reopen_preserves_full_tree() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");

        let root_id;
        let folder_id;
        let doc_id;
        {
            let mut store = LocalStore::create(&store_path, "Test Store").await.unwrap();
            root_id = store.root_node_id();

            folder_id = store.create_node(Node::folder("Folder"), Some(root_id)).await.unwrap().0;

            let mut doc = Node::document("Doc");
            doc.metadata.tags = vec!["x".into(), "y".into()];
            doc.metadata.custom.insert("explicit_title".into(), serde_json::json!(true));
            doc.content = NodeDoc::from_plain_text("body").unwrap().save();
            doc_id = store.create_node(doc, Some(folder_id)).await.unwrap().0;

            store.flush().await.unwrap();
        }

        let store = LocalStore::open(&store_path).await.unwrap();

        let ids = store.list_node_ids();
        assert_eq!(ids.len(), 3);
        assert!(ids.contains(&root_id) && ids.contains(&folder_id) && ids.contains(&doc_id));

        let root = store.get_node(root_id).await.unwrap();
        assert_eq!(root.children, vec![folder_id]);

        let folder = store.get_node(folder_id).await.unwrap();
        assert_eq!(folder.children, vec![doc_id]);
        assert_eq!(folder.parent_id, Some(root_id));

        let doc = store.get_node(doc_id).await.unwrap();
        assert_eq!(doc.parent_id, Some(folder_id));
        assert_eq!(doc.metadata.title, "Doc");
        assert_eq!(doc.metadata.tags, vec!["x".to_string(), "y".to_string()]);
        assert_eq!(doc.metadata.custom.get("explicit_title"), Some(&serde_json::json!(true)));
        assert_eq!(text_of(&doc), "body");
    }

    /// On a sealed disk (the browser's OPFS), a document file that does not
    /// open (written only in part) is skipped at open, as a document that
    /// does not load is: the store opens without it.
    #[tokio::test]
    async fn a_sealed_file_that_does_not_open_is_skipped() {
        let below: std::sync::Arc<dyn pimble_host::DiskBackend> = std::sync::Arc::new(pimble_host::MemoryDisk::new());
        let disk = Disk::new(pimble_host::SealedDisk::new(below.clone(), pimble_crypto::SymmetricKey::generate()));
        let runtime = Runtime::default();
        let path = Path::new("/pimble/replicas/s.pimble");
        disk.create_dir_all(path.parent().unwrap()).await.unwrap();
        let mut store = LocalStore::create_on(&disk, &runtime, path, "Store", None, None, Formats::THIS_BUILD.writes).await.unwrap();
        let root_id = store.root_node_id();
        let (a_id, _) = store.create_node(Node::document("A"), Some(root_id)).await.unwrap();
        let (b_id, _) = store.create_node(Node::document("B"), Some(root_id)).await.unwrap();
        store.flush().await.unwrap();
        drop(store);
        // Half of the file, as a write killed midway leaves it.
        let file = path.join("nodes").join(format!("{a_id}.yrs"));
        let raw = Disk::from_arc(below);
        let sealed = raw.read(&file).await.unwrap();
        raw.write(&file, &sealed[..sealed.len() / 2]).await.unwrap();
        let store = LocalStore::open_on(&disk, &runtime, path, None, Formats::THIS_BUILD).await.unwrap();
        assert!(!store.tree.is_held(a_id), "the half-written document is left out");
        assert!(store.tree.is_held(b_id), "the rest opens");
    }
}
