//! Local file-based store: a directory of node documents
//! (docs/NODE_DOCUMENT_CONTRACT.md section 3). The tree is not a document of
//! its own any more; it is read out of the node documents by
//! [`pimble_crdt::Tree`], and every edit to it is an edit of one or more of
//! them, which is what lets a shared subtree be the same documents for
//! everyone who holds it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use pimble_core::{LeftShare, Node, NodeId, NodeMetadata, Place, RemoteEndpoint, StoreAccess, StoreId, StoreManifest};
use pimble_crdt::{Cutting, DocMut, NodeDoc, Planted, NodeUpdateEffect, StoreDocument, Tree, TreeEdit};
use pimble_host::{Disk, Runtime, TmpName};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::blobs::BlobStore;
use crate::error::{Result, StoreError};

mod folder;
pub use folder::{classify_node_file, conflict_copy_name, ConflictStyle, FolderMerge, NodeFile};
use folder::content_hash;

/// Which kind of link `<store>/sync.json` describes (docs/CRYPTO_CONTRACT.md
/// "Pimble server, the desktop side"): `Sync` is the plain replica link
/// (`crate` re-exports nothing here — the running link is
/// `pimble_server::sync_link::SyncLink`); `Vault` links a `Plain` local
/// store to a hosted twin of kind `Vault` under the same id, kept in sync by
/// `pimble_server::vault_link::VaultLink` instead; `Relay`
/// (docs/RELAY_CONTRACT.md) is the same vault link whose twin is not hosted
/// anywhere: it lives on this machine, on this server's own relay face, and
/// members reach it through Pimble Cloud's relay. Missing in an older
/// `sync.json`: `Sync`, so an existing replica link still parses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SyncMode {
    #[default]
    Sync,
    Vault,
    Relay,
}

impl SyncMode {
    /// Whether the link is an encrypting vault link (`Vault` or `Relay`)
    /// rather than a plain sync link.
    pub fn is_vault_link(self) -> bool {
        matches!(self, SyncMode::Vault | SyncMode::Relay)
    }
}

/// A store's replica sync link (docs/SYNC_CONTRACT.md decision 7). Present
/// exactly when the store is linked to a remote twin.
///
/// Persisted in two places (docs/STORE_FOLDERS_CONTRACT.md rule 1, Joe
/// 2026-11-19): what every computer opening the store's folder shares (the
/// remote, the mode, the access) in the folder's `sync.json`, and what is one
/// computer's (`last_sync`, `last_seq`: `LocalStore::PER_COMPUTER_KEYS`) in
/// the `link` section of `sync-state.json` in that computer's state directory
/// (`crate::sync_state`; `link.json` before 2026-11-22). Callers read and write the
/// whole of it; `LocalStore::read_sync_config`/`write_sync_config` split it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncConfig {
    pub remote: RemoteEndpoint,
    /// When the link last reached `Synced` (docs/history/REMOTE_MOUNTS_CONTRACT.md
    /// decision 4), so a mount sourced from this store can report
    /// `Cached { last_sync }` after a restart with the remote down. Written
    /// by the sync link on category transitions; `None` until it first syncs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync: Option<DateTime<Utc>>,
    /// `Sync` (default, so an older `sync.json` still parses), `Vault`
    /// (docs/CRYPTO_CONTRACT.md) or `Relay` (docs/RELAY_CONTRACT.md). For
    /// `Relay`, `remote.url` is where members reach the store (Pimble
    /// Cloud's relay endpoint for it), kept for the record only: the link
    /// itself connects to this process's own relay face, whose port is new
    /// every run and is never written down.
    #[serde(default)]
    pub mode: SyncMode,
    /// A `Vault`-mode link whose remote is Pimble Cloud's relay endpoint for
    /// the store (docs/RELAY_CONTRACT.md): the store is served from its
    /// owner's computer, and the link is `Offline` whenever that computer
    /// is. Written when the replica is added and kept in step with what the
    /// accounts service's `/token` says at every connect. Missing in an
    /// older `sync.json`: hosted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub via_relay: bool,
    /// A `Sync`-mode link to a plain store hosted on Pimble Cloud
    /// (docs/ONE_CODEBASE_CONTRACT.md, "Built: wave 5, part 1"): its
    /// credential is the signed-in account's, a token minted from the
    /// account's session before every connect, and how the account holds
    /// the store (`access`, the roots only read) is read again from the
    /// accounts service at every connect. Never a credential itself: the
    /// session lives in the keystore. Missing in an older `sync.json`: the
    /// link's credential is the one saved for the remote's origin.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub via_account: bool,
    /// Per-document last-applied vault sequence number
    /// (`pimble_rpc::VaultDocId::as_str()` -> seq), meaningful only when
    /// `mode` is `Vault`: lets a restarted `VaultLink` resume `vaultFetch`
    /// from where it left off instead of re-fetching (and re-decrypting)
    /// the whole log. Always empty for `Sync` mode.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub last_seq: HashMap<String, u64>,
    /// The store key id a `Vault`-mode link encrypts outgoing blobs with
    /// (looked up in the keystore fresh on every connect, never cached here
    /// — only the id is persisted). `None` for `Sync` mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_key_id: Option<uuid::Uuid>,
    /// What this device may change in the store
    /// (docs/NODE_DOCUMENT_CONTRACT.md section 5): `Read` for a share's
    /// reader, whose local server refuses every write and whose vault link
    /// pushes nothing; `Full` otherwise. Missing in an older `sync.json`:
    /// full.
    #[serde(default)]
    pub access: StoreAccess,
    /// The owner's email when this store reached this device as someone
    /// else's share (`Store::shared_by`). `None` for one's own stores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_by: Option<String>,
    /// The scope roots of a partial replica this device holds as a reader,
    /// when it edits others (a role per shared root): the local server
    /// refuses a write under one of these exactly as the hosted server
    /// would. Empty when one answer covers the store (`access`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_only_roots: Vec<NodeId>,
    /// Among `read_only_roots`, the ones held as a commenter
    /// (docs/DISCUSSIONS_CONTRACT.md section 7): their discussions may be
    /// written here, nothing else.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comment_roots: Vec<NodeId>,
}

/// What a deletion tombstoned (docs/NODE_DOCUMENT_CONTRACT.md section 2).
#[derive(Debug, Clone)]
pub struct NodeRemoval {
    /// The parent the deleted node was removed from.
    pub parent_id: NodeId,
    /// The deleted node and every descendant of it, in preorder. Each is a
    /// tombstone now: its document stays on disk and in memory, is no longer
    /// a node, and can be brought back by `undelete_node`.
    pub removed: Vec<NodeId>,
}

/// What `load_node_docs` found in `nodes/`.
#[derive(Default)]
struct LoadedDocs {
    docs: HashMap<NodeId, NodeDoc>,
    /// The hash of each loaded document's bytes (`LocalStore::disk_hashes`).
    hashes: HashMap<NodeId, u64>,
    /// Conflict copies, each with the node it is a copy of.
    conflicts: Vec<(NodeId, PathBuf)>,
}

/// A JSON file's value, `None` when it is absent or does not parse.
async fn read_json(disk: &Disk, path: &Path) -> Option<serde_json::Value> {
    let json = disk.read_to_string(path).await.ok()?;
    serde_json::from_str(&json).ok()
}

/// Write a file atomically: write to a `.tmp` sibling, then rename into place.
/// This prevents empty/corrupt files if the process is killed mid-write.
/// The sibling's name is new every time (`<stem>.<random>.tmp`): two
/// processes may write one folder (docs/STORE_FOLDERS_CONTRACT.md), and a
/// shared `<id>.tmp` let one rename the other's half-written bytes into
/// place. It never ends in `.yrs`, so nothing takes it for a document or a
/// sync tool's conflict copy.
pub(crate) async fn atomic_write(disk: &Disk, path: &Path, data: impl AsRef<[u8]>) -> std::io::Result<()> {
    disk.write_atomic(path, data, TmpName::Unique).await
}

/// The timestamp every edit made here carries: the crdt crate never reads a
/// clock, so what this store writes is decided here alone.
fn now() -> String {
    Utc::now().to_rfc3339()
}

/// Append `more`'s touched documents to `edit`, so an operation made of
/// several tree edits reports them as one.
fn extend(edit: &mut TreeEdit, more: TreeEdit) {
    edit.touched.extend(more.touched);
}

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

/// A local store backed by the filesystem
///
/// Directory structure:
/// ```text
/// store.pimble/
/// ├── manifest.json       # Store metadata (version: 4): name, id, root node id, kind
/// ├── nodes/
/// │   ├── {node-id}.yrs   # The node document: content, tree place, metadata (yrs)
/// │   └── ...
/// ├── store.yrs.migrated  # The previous layout's tree document, retired by
/// │                       # the migration and never read again (absent in a
/// │                       # store created under this layout)
/// ├── assets/             # Binary files
/// │   └── {hash}.{ext}
/// ├── blobs/              # Pictures the text names (docs/IMAGES_CONTRACT.md),
/// │   └── {blob id}       # each written once and never changed; see `BlobStore`
/// ├── computers/          # Which computers open this folder, one file each
/// │   └── {id}.json       # (docs/STORE_FOLDERS_CONTRACT.md rule 5, the server's)
/// └── sync.json           # Replica sync link, when linked: the part every
///                         # computer opening the folder shares
/// ```
///
/// What belongs to one computer is not in the folder
/// (docs/STORE_FOLDERS_CONTRACT.md rule 1): a store opened with a state root
/// keeps it in `<state root>/<store id>/` (`<data dir>/pimble/stores/<id>/`
/// for the server): `sync-state.json` (the link's state, one record:
/// `crate::sync_state`), `people.json` and `index/`. A store opened without one
/// (a bare `LocalStore`: the importer, a test) keeps the single-file layout of
/// before 2026-11-19.
pub struct LocalStore {
    /// Store ID
    pub id: StoreId,

    /// The disk the folder and the state directory are on
    /// (docs/ONE_CODEBASE_CONTRACT.md seam B): every file of the store is
    /// read and written through it.
    disk: Disk,

    /// Path to the store directory
    pub path: PathBuf,

    /// Store manifest
    manifest: StoreManifest,

    /// Every node document of the store, tombstones included, loaded at open
    /// and held for the life of the store. That is one yrs document per node
    /// ever created, resident at once, with its whole edit history (a yrs
    /// document keeps its tombstoned structs), and it grows with the store:
    /// the memory cost of this layout, where the previous one held the tree
    /// in one document and loaded content on demand. Nothing is loaded on
    /// demand here because no document says which nodes exist without
    /// reading them all, and because sync names every held document
    /// (`doc_ids`) and a peer's update can land on any of them. A purge of
    /// old tombstones (docs/NODE_DOCUMENT_CONTRACT.md section 2) is the
    /// housekeeping that bounds it later.
    tree: Tree,

    /// Documents with changes not yet written to `nodes/{id}.yrs`.
    dirty: HashSet<NodeId>,

    /// What `sync.json` says this device may change, read once at open and
    /// kept in step with every write of that file, so the server's per-RPC
    /// "may this device write here?" check (docs/NODE_DOCUMENT_CONTRACT.md
    /// section 5) costs no file read. The default for an unlinked store.
    /// Behind a lock of its own because `sync.json` is written through
    /// `&self` (a link records its cursor on every append, under the
    /// manager's read guard, and must not hold every other RPC up to do it).
    link_access: std::sync::RwLock<LinkAccess>,

    /// The store's pictures (`blobs/`), which no document holds: a handle
    /// over the directory, cloned out by whoever reads or writes one.
    blobs: BlobStore,

    /// Where this computer's own state for the store lives
    /// (`<state root>/<store id>/`, docs/STORE_FOLDERS_CONTRACT.md rule 1);
    /// `None` for a bare store, which keeps the old single-file layout.
    state_dir: Option<PathBuf>,

    /// For each `nodes/<id>.yrs`, a hash of the bytes this process last read
    /// from it or wrote to it (docs/STORE_FOLDERS_CONTRACT.md rules 2 and 3):
    /// a file whose bytes hash to anything else was written by another
    /// computer (through a sync tool) or another process, and is merged
    /// before it is written over. Also how the folder watch tells this
    /// process's own writes from everyone else's.
    disk_hashes: HashMap<NodeId, u64>,

    /// The manifest as this process last read or wrote it: the base of the
    /// field-by-field merge with what another computer wrote since.
    manifest_base: StoreManifest,
    /// A hash of `manifest.json`'s bytes as last read or written here.
    manifest_hash: Option<u64>,

    /// What merging files from the folder changed in held documents, not
    /// yet announced (`take_folder_merges`): the server sends each on as it
    /// sends a peer's update.
    folder_merges: Vec<FolderMerge>,
}

/// The part of [`SyncConfig`] the store keeps in memory.
#[derive(Debug, Clone, Default)]
struct LinkAccess {
    access: StoreAccess,
    shared_by: Option<String>,
    read_only_roots: Vec<NodeId>,
    comment_roots: Vec<NodeId>,
}

impl LinkAccess {
    fn of(config: &SyncConfig) -> Self {
        Self {
            access: config.access,
            shared_by: config.shared_by.clone(),
            read_only_roots: config.read_only_roots.clone(),
            comment_roots: config.comment_roots.clone(),
        }
    }
}

/// How many node documents a store's open reads at once.
const READS_AT_ONCE: usize = 16;

impl LocalStore {
    /// Subdirectory names
    const NODES_DIR: &'static str = "nodes";
    const ASSETS_DIR: &'static str = "assets";
    const INDEX_DIR: &'static str = "index";
    const MANIFEST_FILE: &'static str = "manifest.json";
    const SYNC_CONFIG_FILE: &'static str = "sync.json";
    /// The folder's record of the computers that open it
    /// (docs/STORE_FOLDERS_CONTRACT.md rule 5). Its presence also says that a
    /// Pimble that keeps per-computer state outside the folder has opened it.
    pub const COMPUTERS_DIR: &'static str = "computers";
    /// This computer's part of the link in the state directory before the
    /// one record (`crate::sync_state`): what the folder migration still
    /// moves out of an old folder, and the record's migration folds in.
    const LINK_STATE_FILE: &'static str = "link.json";
    /// The keys of `sync.json` that are one computer's, not the store's
    /// (docs/STORE_FOLDERS_CONTRACT.md rule 1): kept in the `link` section of
    /// `sync-state.json` in the state directory, never in the folder.
    const PER_COMPUTER_KEYS: [&'static str; 2] = ["last_sync", "last_seq"];
    /// The previous layout's tree document. Present exactly in a store the
    /// migration has not run on yet; retired under the name below once it
    /// has (docs/NODE_DOCUMENT_CONTRACT.md section 3).
    const STORE_DOC_FILE: &'static str = "store.yrs";
    const MIGRATED_STORE_DOC_FILE: &'static str = "store.yrs.migrated";
    /// The manifest version of the previous layout, the one `open` migrates.
    const PREVIOUS_MANIFEST_VERSION: u32 = 3;

    /// Create a new local store at the given path, with a freshly generated id.
    pub async fn create(path: impl AsRef<Path>, name: impl Into<String>) -> Result<Self> {
        Self::create_on(&Disk::default(), &Runtime::default(), path, name, None).await
    }

    /// Like [`LocalStore::create`], but under a chosen `id` rather than a
    /// freshly generated one (docs/CRYPTO_CONTRACT.md: `createStore`'s
    /// `store_id`, letting the accounts service create the hosted twin of a
    /// local store under the local store's own id). Refusing an id already
    /// open is the caller's job (`StoreManager`), same as for a fresh id.
    pub async fn create_with_id(path: impl AsRef<Path>, name: impl Into<String>, id: StoreId) -> Result<Self> {
        Self::create_on(&Disk::default(), &Runtime::default(), path, name, Some(id)).await
    }

    /// [`LocalStore::create`] (or, with `id`, [`LocalStore::create_with_id`])
    /// on `disk`, timed by `runtime`.
    pub async fn create_on(disk: &Disk, runtime: &Runtime, path: impl AsRef<Path>, name: impl Into<String>, id: Option<StoreId>) -> Result<Self> {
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

        let mut store = Self {
            id: manifest.id,
            blobs: BlobStore::new_on(&disk, runtime, manifest.id, &path),
            disk,
            path,
            manifest_base: manifest.clone(),
            manifest_hash: Some(content_hash(manifest_json.as_bytes())),
            manifest,
            tree,
            dirty: HashSet::from([root_node_id]),
            link_access: Default::default(),
            state_dir: None,
            disk_hashes: HashMap::new(),
            folder_merges: Vec::new(),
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

    /// [`LocalStore::create_replica_with_scope`] on `disk`, timed by `runtime`.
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
            tree: Tree::from_docs(root_node_id, HashMap::new()),
            dirty: HashSet::new(),
            link_access: Default::default(),
            state_dir: None,
            disk_hashes: HashMap::new(),
            folder_merges: Vec::new(),
        };

        info!("Created replica store '{}' ({}) at {:?}", name, id, store.path);
        Ok(store)
    }

    /// Keep this computer's own state for the store under `state_root`
    /// (`<state root>/<store id>/`, docs/STORE_FOLDERS_CONTRACT.md rule 1).
    /// What [`StoreManager`](crate::StoreManager) does for every store it
    /// creates; [`LocalStore::open_in`] takes the root for an existing one,
    /// whose per-computer state may need moving out of the folder first.
    pub fn set_state_root(&mut self, state_root: &Path) {
        self.state_dir = Some(state_root.join(self.id.to_string()));
    }

    /// This computer's state directory for the store, when it has one.
    pub fn state_dir(&self) -> Option<&Path> {
        self.state_dir.as_deref()
    }

    /// The disk the store is on.
    pub fn disk(&self) -> &Disk {
        &self.disk
    }

    /// Read the store's link: the folder's `sync.json` (what every computer
    /// opening the folder shares: the remote, the mode, the access) with this
    /// computer's own part (the `link` section of `sync-state.json` in the
    /// state directory: read positions, last sync) laid over it. Per-computer keys found in the
    /// folder's file are never this computer's once it has a state directory:
    /// an older Pimble on another computer wrote them
    /// (docs/STORE_FOLDERS_CONTRACT.md rule 1).
    pub async fn read_sync_config(&self) -> Result<Option<SyncConfig>> {
        let path = self.path.join(Self::SYNC_CONFIG_FILE);
        if !self.disk.exists(&path).await {
            return Ok(None);
        }
        let json = self.disk.read_to_string(&path).await?;
        let mut value: serde_json::Value = serde_json::from_str(&json)?;
        if let (Some(state_dir), serde_json::Value::Object(map)) = (&self.state_dir, &mut value) {
            for key in Self::PER_COMPUTER_KEYS {
                map.remove(key);
            }
            if let Some(serde_json::Value::Object(state)) = crate::sync_state::read_section(&self.disk, state_dir, crate::sync_state::LINK).await {
                for (key, v) in state {
                    if Self::PER_COMPUTER_KEYS.contains(&key.as_str()) {
                        map.insert(key, v);
                    }
                }
            }
        }
        Ok(Some(serde_json::from_value(value)?))
    }

    /// `sync.json` in `store_path` alone, for what the store keeps in memory
    /// at open (the access, which every computer shares).
    async fn read_sync_config_at(disk: &Disk, store_path: &Path) -> Result<Option<SyncConfig>> {
        let path = store_path.join(Self::SYNC_CONFIG_FILE);
        if !disk.exists(&path).await {
            return Ok(None);
        }
        let json = disk.read_to_string(&path).await?;
        let config: SyncConfig = serde_json::from_str(&json)?;
        Ok(Some(config))
    }

    /// Write the store's link, replacing what was there: the shared part to
    /// the folder's `sync.json` only when it differs from what the file holds
    /// (a link records its read position on every append, and each of those
    /// rewriting a file in a synced folder would be a write for every other
    /// computer to merge), this computer's part to the `link` section of
    /// `sync-state.json` in the state directory. Without a state directory,
    /// the whole of it to `sync.json`.
    pub async fn write_sync_config(&self, config: &SyncConfig) -> Result<()> {
        let folder_path = self.path.join(Self::SYNC_CONFIG_FILE);
        let Some(state_dir) = &self.state_dir else {
            let json = serde_json::to_string_pretty(config)?;
            atomic_write(&self.disk, &folder_path, json).await?;
            *self.link_access.write().unwrap() = LinkAccess::of(config);
            return Ok(());
        };
        let mut shared = serde_json::to_value(config)?;
        let mut state = serde_json::Map::new();
        if let serde_json::Value::Object(map) = &mut shared {
            for key in Self::PER_COMPUTER_KEYS {
                if let Some(v) = map.remove(key) {
                    state.insert(key.to_string(), v);
                }
            }
        }
        let on_disk = read_json(&self.disk, &folder_path).await.map(|mut v| {
            if let serde_json::Value::Object(map) = &mut v {
                for key in Self::PER_COMPUTER_KEYS {
                    map.remove(key);
                }
            }
            v
        });
        if on_disk.as_ref() != Some(&shared) {
            atomic_write(&self.disk, &folder_path, serde_json::to_string_pretty(&shared)?).await?;
        }
        let state = (!state.is_empty()).then_some(serde_json::Value::Object(state));
        if state.is_some() || crate::sync_state::exists(&self.disk, state_dir).await {
            crate::sync_state::set_section(&self.disk, state_dir, crate::sync_state::LINK, state).await?;
        }
        *self.link_access.write().unwrap() = LinkAccess::of(config);
        Ok(())
    }

    /// Delete the store's link (unlinking it): the folder's `sync.json`, for
    /// every computer that opens the folder (Joe, 2026-11-19: they are one
    /// store with one remote), and this computer's part.
    pub async fn clear_sync_config(&self) -> Result<()> {
        let path = self.path.join(Self::SYNC_CONFIG_FILE);
        if self.disk.exists(&path).await {
            self.disk.remove_file(&path).await?;
        }
        if let Some(state_dir) = &self.state_dir {
            if crate::sync_state::exists(&self.disk, state_dir).await {
                crate::sync_state::set_section(&self.disk, state_dir, crate::sync_state::LINK, None).await?;
            }
        }
        *self.link_access.write().unwrap() = Default::default();
        Ok(())
    }

    /// What this device may change here (`sync.json`'s `access`; `Full`
    /// when unlinked).
    pub fn access(&self) -> StoreAccess {
        self.link_access.read().unwrap().access
    }

    /// The owner's email when this store is someone else's share.
    pub fn shared_by(&self) -> Option<String> {
        self.link_access.read().unwrap().shared_by.clone()
    }

    /// The scope roots this device may only read while it edits others
    /// (`sync.json`'s `read_only_roots`; empty when [`LocalStore::access`]
    /// answers for the whole store).
    pub fn read_only_roots(&self) -> Vec<NodeId> {
        self.link_access.read().unwrap().read_only_roots.clone()
    }

    /// The commenter's roots among the read-only ones (`sync.json`'s
    /// `comment_roots`).
    pub fn comment_roots(&self) -> Vec<NodeId> {
        self.link_access.read().unwrap().comment_roots.clone()
    }

    /// Whether a write of discussions `ids` (or a new discussion on them) is
    /// refused here (docs/DISCUSSIONS_CONTRACT.md section 7): on a replica
    /// held as a reader; on one with a role per root, a document whose every
    /// scope is a reader's (a commenter's root is not) or has ended.
    pub fn comment_refused(&self, ids: &[NodeId]) -> bool {
        let link = self.link_access.read().unwrap();
        if !link.access.allows_comment() {
            return true;
        }
        let ended = &self.manifest.ended_roots;
        ids.iter().any(|id| {
            let reached = self.scope_roots_above(*id);
            !reached.is_empty()
                && reached.iter().all(|root| (link.read_only_roots.contains(root) && !link.comment_roots.contains(root)) || ended.contains(root))
        })
    }

    /// Whether `id` is a live discussion here.
    pub fn is_discussion(&self, id: NodeId) -> bool {
        self.tree.live_fields(id).is_ok_and(|f| f.node_type == pimble_core::node_types::DISCUSSION)
    }

    /// Whether a write touching `ids` is refused here: everything on a
    /// replica held as a reader, and on one held with a role per shared
    /// root, a document whose every scope is a reader's or has ended
    /// (`manifest.ended_roots`: the hosted server takes nothing under it
    /// from this account any more, so an edit accepted here would sit on
    /// this device for good, looking saved). A document under a read-only
    /// root nested in an editable one takes the wider role, as on the
    /// hosted server; one that reaches no scope root at all is not this
    /// check's to judge.
    pub fn write_refused(&self, ids: &[NodeId]) -> bool {
        let link = self.link_access.read().unwrap();
        if !link.access.allows_write() {
            return true;
        }
        let ended = &self.manifest.ended_roots;
        if link.read_only_roots.is_empty() && ended.is_empty() {
            return false;
        }
        ids.iter().any(|id| {
            let reached = self.scope_roots_above(*id);
            !reached.is_empty() && reached.iter().all(|root| link.read_only_roots.contains(root) || ended.contains(root))
        })
    }

    /// The scope roots on `id`'s stored parent chain, itself included
    /// (`Tree::roots_above`: through held documents, tombstones too, and an
    /// attachment is where its host is).
    fn scope_roots_above(&self, id: NodeId) -> Vec<NodeId> {
        self.tree.roots_above(&self.manifest.scope_roots, id)
    }

    /// A partial replica's scope roots (empty for a whole store).
    pub fn scope_roots(&self) -> &[NodeId] {
        &self.manifest.scope_roots
    }

    /// Whether this is a partial replica: a share's recipient, holding only
    /// the documents in its scopes. Still one when every share has ended
    /// (`scope_roots` is never shrunk): it never starts behaving like a
    /// whole store.
    pub fn is_partial(&self) -> bool {
        !self.manifest.scope_roots.is_empty()
    }

    /// The scope roots this account no longer holds (removed from that
    /// share, or the share was stopped). A subset of
    /// [`LocalStore::scope_roots`], or for a whole replica the store's own
    /// root once the account holds the store no more; their documents stay
    /// on disk, read only and unshown, until the replica is removed.
    pub fn ended_roots(&self) -> &[NodeId] {
        &self.manifest.ended_roots
    }

    /// Whether `id` is under a scope root that has ended and under none that
    /// has not (a document in two overlapping shares is shown while either
    /// is held): what the app no longer shows, and a search no longer finds.
    pub fn under_ended_root(&self, id: NodeId) -> bool {
        let ended = &self.manifest.ended_roots;
        if ended.is_empty() {
            return false;
        }
        // A whole replica that has ended has ended everywhere.
        if !self.is_partial() {
            return true;
        }
        let reached = self.scope_roots_above(id);
        !reached.is_empty() && reached.iter().all(|root| ended.contains(root))
    }

    /// Record which scope roots have ended, replacing what was recorded: a
    /// root granted again is un-ended by leaving it out. Only the roots the
    /// store holds count (its scope roots; a whole store's own root), and
    /// anything else in `ended` is dropped; `scope_roots` itself is
    /// untouched, and nothing on disk but the manifest is. Answers whether
    /// anything changed; an unchanged set writes nothing.
    pub async fn set_ended_roots(&mut self, ended: Vec<NodeId>) -> Result<bool> {
        // In scope-root order, so the same set is always the same list.
        let held = if self.is_partial() { self.manifest.scope_roots.clone() } else { vec![self.manifest.root_node_id] };
        let ended: Vec<NodeId> = held.into_iter().filter(|root| ended.contains(root)).collect();
        if ended == self.manifest.ended_roots {
            return Ok(false);
        }
        self.manifest.ended_roots = ended;
        self.manifest.modified_at = Utc::now();
        self.write_manifest().await?;
        Ok(true)
    }

    /// The documents a partial replica's lists name and it does not hold
    /// (yet): on their way, or not in the published scope yet. What its
    /// link asks the remote for again, and what keeps a scope from being
    /// repaired meanwhile (see `Tree::repair_held`). Empty for a
    /// whole store, where a list entry with no document is simply missing.
    pub fn awaited_docs(&self) -> Vec<NodeId> {
        if !self.is_partial() {
            return Vec::new();
        }
        let mut awaited: HashSet<NodeId> = HashSet::new();
        for id in self.tree.list_node_ids() {
            let Some(doc) = self.tree.doc(id) else { continue };
            awaited.extend(doc.children().into_iter().filter(|child| !self.tree.doc(*child).is_some_and(|held| held.fields().is_ok())));
        }
        awaited.into_iter().collect()
    }

    /// Add a scope root to a partial replica (a second share of the same
    /// store reaching this device). The first root stays the tree's root;
    /// adding one already present changes nothing.
    pub async fn add_scope_root(&mut self, root: NodeId) -> Result<()> {
        if self.manifest.scope_roots.contains(&root) {
            return Ok(());
        }
        self.manifest.scope_roots.push(root);
        self.manifest.modified_at = Utc::now();
        self.write_manifest().await
    }

    /// Rename a partial replica. Its name is this device's own label for the
    /// shares it holds (the share's name, or "Shared by ..." once there are
    /// several), never the owner's name for the store, which a member is
    /// not told. A whole store's name is not this function's to change.
    pub async fn set_partial_replica_name(&mut self, name: &str) -> Result<()> {
        if self.manifest.scope_roots.is_empty() || self.manifest.name == name {
            return Ok(());
        }
        self.manifest.name = name.to_string();
        self.manifest.modified_at = Utc::now();
        self.write_manifest().await
    }

    /// Open an existing local store: every node document is loaded, a store
    /// of the previous layout is migrated (see [`LocalStore::migrate`]), the
    /// manifest root is adopted from the documents when it names none of
    /// them, and the tree is repaired (docs/NODE_DOCUMENT_CONTRACT.md
    /// section 2: repair runs at open). Manifest versions other than the
    /// previous and the current one are refused: nothing older is migrated.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_on(&Disk::default(), &Runtime::default(), path, None).await
    }

    /// [`LocalStore::open`], keeping this computer's own state for the store
    /// under `state_root` (`<state root>/<store id>/`,
    /// docs/STORE_FOLDERS_CONTRACT.md rule 1): what the folder still holds of
    /// it is moved out first, once (see `folder::migrate_per_computer_state`).
    /// Conflict copies a sync tool left in `nodes/` are merged into their
    /// documents and removed (rule 4).
    pub async fn open_in(path: impl AsRef<Path>, state_root: Option<&Path>) -> Result<Self> {
        Self::open_on(&Disk::default(), &Runtime::default(), path, state_root).await
    }

    /// [`LocalStore::open_in`] on `disk`, timed by `runtime`.
    pub async fn open_on(disk: &Disk, runtime: &Runtime, path: impl AsRef<Path>, state_root: Option<&Path>) -> Result<Self> {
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

        let previous_layout = manifest.version == Self::PREVIOUS_MANIFEST_VERSION;
        if !previous_layout && manifest.version != StoreManifest::CURRENT_VERSION {
            return Err(StoreError::UnsupportedFormat {
                path,
                version: manifest.version,
            });
        }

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
        let loaded = Self::load_node_docs(&disk, &nodes_dir).await?;
        let mut docs = loaded.docs;

        // The previous layout's tree document, when it is still there, is
        // written into the node documents before anything else happens.
        let store_doc_path = path.join(Self::STORE_DOC_FILE);
        let mut dirty = HashSet::new();
        let previous_tree_doc = disk.exists(&store_doc_path).await;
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
            manifest.version = StoreManifest::CURRENT_VERSION;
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
            tree: Tree::from_docs(manifest.root_node_id, docs),
            manifest,
            dirty,
            link_access: std::sync::RwLock::new(link_access),
            state_dir,
            disk_hashes: loaded.hashes,
            manifest_base,
            manifest_hash,
            folder_merges: Vec::new(),
        };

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

        if let Some(edit) = store.repair_tree()? {
            warn!("Store {}: tree repaired at open, {} document(s) touched", store.id, edit.touched.len());
        }
        if !store.dirty.is_empty() || previous_layout {
            store.flush().await?;
        }
        // Nothing has seen this store yet, so nothing it merged at open is
        // news to anyone.
        store.folder_merges.clear();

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
    async fn load_node_docs(disk: &Disk, nodes_dir: &Path) -> Result<LoadedDocs> {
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
                    loaded.docs.insert(id, doc);
                }
                Err(e) => warn!("Skipping node document {:?}: {}", file, e),
            }
        }
        // In name order, so a run is the same run every time.
        loaded.conflicts.sort_by(|a, b| a.1.cmp(&b.1));
        Ok(loaded)
    }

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
    fn migrate(store_doc: &StoreDocument, manifest_root: NodeId, docs: &mut HashMap<NodeId, NodeDoc>) -> Result<HashSet<NodeId>> {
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

    /// The store's pictures: put, get and "which of these are missing"
    /// (docs/IMAGES_CONTRACT.md). A handle, so the reading and writing
    /// happen without a borrow of the store.
    pub fn blobs(&self) -> BlobStore {
        self.blobs.clone()
    }

    /// Get the store manifest
    pub fn manifest(&self) -> &StoreManifest {
        &self.manifest
    }

    /// Get the root node ID
    pub fn root_node_id(&self) -> NodeId {
        self.manifest.root_node_id
    }

    /// Rewrite the manifest's root node id and re-root the tree on it. A
    /// replica created empty for a vault twin (`cloudAddHostedStore`) starts
    /// with a placeholder root because the real one is only known once the
    /// encrypted documents have been pulled; the vault link calls this when
    /// [`LocalStore::document_root`] disagrees with the manifest. The tree
    /// is not repaired here; the caller's next `repair_tree` settles what
    /// the new root changes.
    pub async fn set_root_node_id(&mut self, root_node_id: NodeId) -> Result<()> {
        if self.manifest.root_node_id == root_node_id {
            return Ok(());
        }
        // A whole replica that has ended names its root as ended: the root
        // it has now.
        if !self.is_partial() && !self.manifest.ended_roots.is_empty() {
            self.manifest.ended_roots = vec![root_node_id];
        }
        self.manifest.root_node_id = root_node_id;
        self.manifest.modified_at = Utc::now();
        self.write_manifest().await?;
        // The merge with what another computer wrote may have settled on
        // another root; the tree follows the manifest.
        self.tree.reroot(self.manifest.root_node_id);
        Ok(())
    }

    /// The root the documents say the store has (`Tree::document_root`,
    /// from the manifest's root): what `set_root_node_id`'s callers compare
    /// the manifest against. `None` when no root has arrived yet or several
    /// nodes claim to be it. A partial replica's root is its first scope
    /// root, a node with a parent this replica never holds: nothing to
    /// adopt, ever.
    pub fn document_root(&self) -> Option<NodeId> {
        if self.is_partial() {
            return None;
        }
        self.tree.document_root(self.manifest.root_node_id)
    }

    // ── Documents ────────────────────────────────────────────────────────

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

    fn mark_edit_dirty(&mut self, edit: &TreeEdit) {
        self.dirty.extend(edit.node_ids());
    }

    // ── Nodes ────────────────────────────────────────────────────────────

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

    /// Create a node under `parent_id` (the root when `None`), returning its
    /// id and the edit: the node's own document (its `node` root, then its
    /// content, tags and custom if any) and the parent's children list.
    /// `node.content`, when given, is merged into the new document as an
    /// update, the one way content reaches a document.
    pub fn create_node(&mut self, node: Node, parent_id: Option<NodeId>) -> Result<(NodeId, TreeEdit)> {
        self.create_node_at(node, parent_id, Place::Last)
    }

    /// [`LocalStore::create_node`] at `place` among the parent's children
    /// (docs/TREE_CONTRACT.md "Places on the wire").
    pub fn create_node_at(&mut self, node: Node, parent_id: Option<NodeId>, place: Place) -> Result<(NodeId, TreeEdit)> {
        let node_id = node.id;
        let parent = parent_id.unwrap_or_else(|| self.root_node_id());
        if !self.tree.has_node(parent) {
            return Err(StoreError::NodeNotFound(parent));
        }

        let now = now();
        let mut edit = self
            .tree
            .add_node(node_id, Some(parent), place, &node.node_type, &node.metadata.title, &now)
            .map_err(StoreError::from)?;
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
            extend(&mut edit, self.tree.set_tags(node_id, &entered, &now).map_err(StoreError::from)?);
        }
        for (key, value) in &node.metadata.custom {
            extend(&mut edit, self.tree.set_custom(node_id, key, value, &now).map_err(StoreError::from)?);
        }
        self.mark_edit_dirty(&edit);

        debug!("Created node {} in store {}", node_id, self.id);
        Ok((node_id, edit))
    }

    /// Create an attachment of `host` (docs/DISCUSSIONS_CONTRACT.md section
    /// 1): `node`'s type, title, content and custom, in a document that names
    /// the host and is in no list. Only the new document is edited.
    pub fn create_attachment(&mut self, node: Node, host: NodeId) -> Result<(NodeId, TreeEdit)> {
        let node_id = node.id;
        if !self.tree.has_node(host) {
            return Err(StoreError::NodeNotFound(host));
        }
        let now = now();
        let content = (!node.content.is_empty()).then_some(node.content.as_slice());
        let mut edit = self
            .tree
            .add_attachment(node_id, host, &node.node_type, &node.metadata.title, content, &now)
            .map_err(StoreError::from)?;
        for (key, value) in &node.metadata.custom {
            extend(&mut edit, self.tree.set_custom(node_id, key, value, &now).map_err(StoreError::from)?);
        }
        self.mark_edit_dirty(&edit);
        debug!("Created attachment {} of {} in store {}", node_id, host, self.id);
        Ok((node_id, edit))
    }

    /// Delete a node and its subtree: every member becomes a tombstone (its
    /// document stays, in memory and on disk) and the node leaves its
    /// parent's list. The root cannot be deleted. The subtree is what the
    /// tree reaches from `node_id` through children whose list entry and
    /// `parent_id` agree (an unrepaired half-move below it stays where its
    /// `parent_id` says, and the next repair places it).
    pub fn delete_node(&mut self, node_id: NodeId) -> Result<(NodeRemoval, TreeEdit)> {
        self.tombstone(node_id, None)
    }

    /// The last half of a transplant to another store: [`LocalStore::delete_node`],
    /// with each original's tombstone naming the node it became in `to_store`
    /// (`Tree::remove_transplanted`, docs/LINKS_CONTRACT.md "`became`").
    pub fn remove_transplanted(&mut self, node_id: NodeId, to_store: StoreId, planted: &Planted) -> Result<(NodeRemoval, TreeEdit)> {
        self.tombstone(node_id, Some((to_store, planted)))
    }

    fn tombstone(&mut self, node_id: NodeId, became: Option<(StoreId, &Planted)>) -> Result<(NodeRemoval, TreeEdit)> {
        let info = self.tree.get_node_info(node_id).map_err(|_| StoreError::NodeNotFound(node_id))?;
        let parent_id = info
            .parent_id
            .ok_or_else(|| StoreError::InvalidOperation("Cannot delete the root node".into()))?;
        let removed = self.tree.subtree_ids(node_id).map_err(StoreError::from)?;
        let edit = match became {
            Some((to_store, planted)) => self.tree.remove_transplanted(node_id, to_store, planted, &now()),
            None => self.tree.remove_node(node_id, &now()),
        }
        .map_err(StoreError::from)?;
        self.mark_edit_dirty(&edit);

        debug!("Deleted node {} ({} document(s) tombstoned) from store {}", node_id, removed.len(), self.id);
        Ok((NodeRemoval { parent_id, removed }, edit))
    }

    /// Bring a deleted node and what the same deletion took with it back,
    /// at the end of its parent's list (the root's when the parent is gone).
    pub fn undelete_node(&mut self, node_id: NodeId) -> Result<TreeEdit> {
        if self.tree.doc(node_id).is_none() {
            return Err(StoreError::NodeNotFound(node_id));
        }
        if self.tree.has_node(node_id) {
            return Err(StoreError::InvalidOperation(format!("node {} is not deleted", node_id)));
        }
        let edit = self.tree.undelete_node(node_id, &now()).map_err(StoreError::from)?;
        self.mark_edit_dirty(&edit);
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
    pub fn move_node(&mut self, node_id: NodeId, new_parent_id: NodeId, place: Place) -> Result<(NodeId, Vec<LeftShare>, TreeEdit)> {
        // Not the root, not into itself, both live, not under one of its own
        // descendants (`Tree::move_or_transplant` refuses that last one too,
        // but as a crdt error; here it is the invalid operation it is). The
        // same checks the browser's vault client makes.
        self.tree.check_move(node_id, new_parent_id)?;

        let left_shares = self.left_shares(node_id, new_parent_id);
        let (new_id, edit) = self
            .tree
            .move_or_transplant(self.id, node_id, new_parent_id, place, &now(), &mut NodeId::new)
            .map_err(StoreError::from)?;
        self.mark_edit_dirty(&edit);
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
    fn share_name(&self, root: NodeId) -> String {
        let fields = self.tree.doc(root).and_then(|doc| doc.fields().ok());
        let marker = fields
            .as_ref()
            .and_then(|f| f.custom.get(pimble_core::custom_keys::SHARE))
            .and_then(|v| serde_json::from_value::<pimble_core::ShareMarker>(v.clone()).ok());
        match marker {
            Some(marker) => marker.name,
            None => fields.map(|f| f.title).unwrap_or_default(),
        }
    }

    /// The first half of a transplant to another store
    /// (docs/MOVE_CONTRACT.md "Between stores"): `node_id`'s live subtree
    /// read out as data, ready to [`LocalStore::plant_cutting`] elsewhere
    /// and then be removed here with [`LocalStore::remove_transplanted`]. See
    /// `Tree::take_cutting`.
    pub fn take_cutting(&self, node_id: NodeId) -> Result<Cutting> {
        self.tree.take_cutting(node_id).map_err(StoreError::from)
    }

    /// The second half: plant `cutting` under `new_parent_id` here, at
    /// `place`, with a fresh id per node. See `Tree::plant`.
    pub fn plant_cutting(&mut self, cutting: Cutting, new_parent_id: NodeId, place: Place) -> Result<(Planted, TreeEdit)> {
        if !self.tree.has_node(new_parent_id) {
            return Err(StoreError::NodeNotFound(new_parent_id));
        }
        let (new_root, edit) = self.tree.plant(cutting, new_parent_id, place, &now(), &mut NodeId::new).map_err(StoreError::from)?;
        self.mark_edit_dirty(&edit);
        Ok((new_root, edit))
    }

    /// Merge `content`, a node document snapshot (or any update to one),
    /// into `node_id`'s document. Never a replacement: a snapshot that
    /// shares no history with the copies replicas hold would merge in
    /// beside their paragraphs, so this is only right for a node whose
    /// content was never written (the importer), and then it is the same
    /// merge `apply_node_update` makes. `NodeNotFound` unless `node_id` is
    /// a node.
    pub fn update_node_content(&mut self, node_id: NodeId, content: Vec<u8>) -> Result<NodeUpdateEffect> {
        if !self.tree.has_node(node_id) {
            return Err(StoreError::NodeNotFound(node_id));
        }
        self.apply_node_update(node_id, &content)
    }

    /// Bring a node's title, tags and custom fields to `metadata`, which is
    /// the whole metadata (the app reads the node, changes what it wants
    /// and sends everything back): a custom key absent from it is removed.
    /// Only what differs is written, so re-sending an unchanged title is
    /// not a write that could win over a concurrent rename elsewhere. The
    /// timestamps in `metadata` are ignored; every write here stamps
    /// `modified_at` with now.
    pub fn update_node_metadata(&mut self, node_id: NodeId, metadata: &NodeMetadata) -> Result<TreeEdit> {
        let info = self.tree.get_node_info(node_id).map_err(|_| StoreError::NodeNotFound(node_id))?;
        let now = now();
        let mut edit = TreeEdit::default();
        if info.title != metadata.title {
            extend(&mut edit, self.tree.set_title(node_id, &metadata.title, &now).map_err(StoreError::from)?);
        }
        // `metadata.tags` is every tag, the #hashtags in the text among them
        // (docs/HASHTAGS_CONTRACT.md): the entered ones are written, and a
        // text tag left out is removed from the text.
        let all_tags = self.tree.live_fields(node_id).map(|f| f.all_tags()).unwrap_or_else(|_| info.tags.clone());
        if all_tags != metadata.tags {
            extend(&mut edit, self.tree.set_all_tags(node_id, &metadata.tags, &now).map_err(StoreError::from)?);
        }
        for (key, value) in &metadata.custom {
            if info.custom.get(key) != Some(value) {
                extend(&mut edit, self.tree.set_custom(node_id, key, value, &now).map_err(StoreError::from)?);
            }
        }
        for key in info.custom.keys().filter(|key| !metadata.custom.contains_key(*key)) {
            extend(&mut edit, self.tree.remove_custom(node_id, key, &now).map_err(StoreError::from)?);
        }
        self.mark_edit_dirty(&edit);
        Ok(edit)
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
    pub fn repair_tree(&mut self) -> Result<Option<TreeEdit>> {
        let edit = self.tree.repair_held(&self.manifest.scope_roots, &now()).map_err(StoreError::from)?;
        if let Some(edit) = &edit {
            self.mark_edit_dirty(edit);
        }
        Ok(edit)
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

    // Private helpers

    fn node_doc_path(&self, node_id: NodeId) -> PathBuf {
        self.path.join(Self::NODES_DIR).join(format!("{}.yrs", node_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pimble_host::disk::testfs as tfs;
    use pimble_crdt::ContentDoc;
    use tempfile::tempdir;

    fn node_file(store_path: &Path, id: NodeId) -> PathBuf {
        store_path.join("nodes").join(format!("{}.yrs", id))
    }

    fn text_of(node: &Node) -> String {
        NodeDoc::text_of(&node.content)
    }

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
        assert_eq!(store.manifest().version, StoreManifest::CURRENT_VERSION);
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
        assert_eq!(store.get_node(root_id).unwrap().metadata.title, "Test Store");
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
    async fn test_create_node() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");

        let mut store = LocalStore::create(&store_path, "Test Store").await.unwrap();
        let root_id = store.root_node_id();

        let doc = Node::document("Test Document");
        let (doc_id, edit) = store.create_node(doc, Some(root_id)).unwrap();
        let touched: HashSet<NodeId> = edit.node_ids().into_iter().collect();
        assert_eq!(touched, HashSet::from([doc_id, root_id]), "the node and its parent's list");

        let node = store.get_node(doc_id).unwrap();
        assert_eq!(node.metadata.title, "Test Document");
        assert_eq!(node.parent_id, Some(root_id));

        let root = store.get_node(root_id).unwrap();
        assert!(root.children.contains(&doc_id));

        assert!(store.create_node(Node::document("Orphan"), Some(NodeId::new())).is_err(), "no such parent");
    }

    #[tokio::test]
    async fn test_delete_node() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");

        let mut store = LocalStore::create(&store_path, "Test Store").await.unwrap();
        let root_id = store.root_node_id();

        let doc = Node::document("To Delete");
        let (doc_id, _) = store.create_node(doc, Some(root_id)).unwrap();
        let (removal, edit) = store.delete_node(doc_id).unwrap();
        assert_eq!(removal.parent_id, root_id);
        assert_eq!(removal.removed, vec![doc_id]);
        let touched: HashSet<NodeId> = edit.node_ids().into_iter().collect();
        assert_eq!(touched, HashSet::from([doc_id, root_id]));

        assert!(matches!(store.get_node(doc_id), Err(StoreError::NodeNotFound(_))));
        let root = store.get_node(root_id).unwrap();
        assert!(!root.children.contains(&doc_id));
    }

    #[tokio::test]
    async fn test_move_node() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");

        let mut store = LocalStore::create(&store_path, "Test Store").await.unwrap();
        let root_id = store.root_node_id();

        let (folder_a_id, _) = store.create_node(Node::folder("A"), Some(root_id)).unwrap();
        let (folder_b_id, _) = store.create_node(Node::folder("B"), Some(root_id)).unwrap();
        let (doc_id, _) = store.create_node(Node::document("Doc"), Some(folder_a_id)).unwrap();

        let (new_id, left_shares, edit) = store.move_node(doc_id, folder_b_id, Place::Last).unwrap();
        assert_eq!(new_id, doc_id, "a plain move keeps the node's id");
        assert!(left_shares.is_empty(), "no share is in play here");
        let touched: HashSet<NodeId> = edit.node_ids().into_iter().collect();
        assert_eq!(touched, HashSet::from([folder_a_id, folder_b_id, doc_id]));

        let a = store.get_node(folder_a_id).unwrap();
        assert!(!a.children.contains(&doc_id));
        let b = store.get_node(folder_b_id).unwrap();
        assert!(b.children.contains(&doc_id));
        let moved_doc = store.get_node(doc_id).unwrap();
        assert_eq!(moved_doc.parent_id, Some(folder_b_id));

        assert!(matches!(store.move_node(root_id, folder_a_id, Place::Last), Err(StoreError::InvalidOperation(_))));
        assert!(matches!(store.move_node(folder_b_id, doc_id, Place::Last), Err(StoreError::InvalidOperation(_))), "under its own descendant");
        assert!(matches!(store.move_node(doc_id, doc_id, Place::Last), Err(StoreError::InvalidOperation(_))));
        assert!(matches!(store.move_node(doc_id, NodeId::new(), Place::Last), Err(StoreError::NodeNotFound(_))));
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
            doc_id = store.create_node(doc, Some(root_id)).unwrap().0;
            store.flush().await.unwrap();
        }

        let store = LocalStore::open(&store_path).await.unwrap();
        assert_eq!(store.id, store_id);
        let node = store.get_node(doc_id).unwrap();
        assert_eq!(node.metadata.title, "Persistent Doc");
    }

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
    async fn test_reopen_preserves_full_tree() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");

        let root_id;
        let folder_id;
        let doc_id;
        {
            let mut store = LocalStore::create(&store_path, "Test Store").await.unwrap();
            root_id = store.root_node_id();

            folder_id = store.create_node(Node::folder("Folder"), Some(root_id)).unwrap().0;

            let mut doc = Node::document("Doc");
            doc.metadata.tags = vec!["x".into(), "y".into()];
            doc.metadata.custom.insert("explicit_title".into(), serde_json::json!(true));
            doc.content = NodeDoc::from_plain_text("body").unwrap().save();
            doc_id = store.create_node(doc, Some(folder_id)).unwrap().0;

            store.flush().await.unwrap();
        }

        let store = LocalStore::open(&store_path).await.unwrap();

        let ids = store.list_node_ids();
        assert_eq!(ids.len(), 3);
        assert!(ids.contains(&root_id) && ids.contains(&folder_id) && ids.contains(&doc_id));

        let root = store.get_node(root_id).unwrap();
        assert_eq!(root.children, vec![folder_id]);

        let folder = store.get_node(folder_id).unwrap();
        assert_eq!(folder.children, vec![doc_id]);
        assert_eq!(folder.parent_id, Some(root_id));

        let doc = store.get_node(doc_id).unwrap();
        assert_eq!(doc.parent_id, Some(folder_id));
        assert_eq!(doc.metadata.title, "Doc");
        assert_eq!(doc.metadata.tags, vec!["x".to_string(), "y".to_string()]);
        assert_eq!(doc.metadata.custom.get("explicit_title"), Some(&serde_json::json!(true)));
        assert_eq!(text_of(&doc), "body");
    }

    #[tokio::test]
    async fn delete_tombstones_the_subtree_and_keeps_its_documents() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("test.pimble");
        let mut store = LocalStore::create(&store_path, "Store").await.unwrap();
        let root_id = store.root_node_id();
        let (folder_id, _) = store.create_node(Node::folder("Folder"), Some(root_id)).unwrap();
        let (sub_id, _) = store.create_node(Node::folder("Sub"), Some(folder_id)).unwrap();
        let (doc_id, _) = store.create_node(Node::document("Doc"), Some(sub_id)).unwrap();
        let (keep_id, _) = store.create_node(Node::document("Keep"), Some(root_id)).unwrap();
        store.update_node_content(doc_id, NodeDoc::from_plain_text("kept text").unwrap().save()).unwrap();
        store.flush().await.unwrap();

        let (removal, _) = store.delete_node(folder_id).unwrap();
        assert_eq!(removal.parent_id, root_id);
        assert_eq!(removal.removed, vec![folder_id, sub_id, doc_id], "preorder");

        // Not nodes any more: not listed, not fetched, not the root's child.
        let listed: HashSet<NodeId> = store.list_node_ids().into_iter().collect();
        assert_eq!(listed, HashSet::from([root_id, keep_id]));
        for id in [folder_id, sub_id, doc_id] {
            assert!(matches!(store.get_node(id), Err(StoreError::NodeNotFound(_))));
            assert!(store.tree().doc(id).unwrap().fields().unwrap().deleted_at.is_some());
        }
        assert_eq!(store.get_node(root_id).unwrap().children, vec![keep_id]);

        // Still documents: held, named for sync, and on disk after a flush.
        let held: HashSet<NodeId> = store.doc_ids().into_iter().collect();
        assert_eq!(held, HashSet::from([root_id, keep_id, folder_id, sub_id, doc_id]));
        assert!(store.node_state_vector(doc_id).is_ok());
        store.flush().await.unwrap();
        for id in [folder_id, sub_id, doc_id] {
            assert!(tfs::exists(&node_file(&store_path, id)), "a tombstone's file stays");
        }
        assert!(matches!(store.delete_node(folder_id), Err(StoreError::NodeNotFound(_))), "already deleted");
        assert!(matches!(store.delete_node(root_id), Err(StoreError::InvalidOperation(_))));

        // And a reopen sees the same.
        let store = LocalStore::open(&store_path).await.unwrap();
        assert_eq!(store.list_node_ids().len(), 2);
        assert_eq!(store.doc_ids().len(), 5);
        assert!(store.get_node(doc_id).is_err());
    }

    #[tokio::test]
    async fn undelete_brings_the_subtree_back() {
        let dir = tempdir().unwrap();
        let mut store = LocalStore::create(dir.path().join("test.pimble"), "Store").await.unwrap();
        let root_id = store.root_node_id();
        let (folder_id, _) = store.create_node(Node::folder("Folder"), Some(root_id)).unwrap();
        let (doc_id, _) = store.create_node(Node::document("Doc"), Some(folder_id)).unwrap();
        let (other_id, _) = store.create_node(Node::document("Other"), Some(root_id)).unwrap();
        store.update_node_content(doc_id, NodeDoc::from_plain_text("text").unwrap().save()).unwrap();
        store.delete_node(folder_id).unwrap();

        assert!(matches!(store.undelete_node(other_id), Err(StoreError::InvalidOperation(_))), "not deleted");
        assert!(matches!(store.undelete_node(NodeId::new()), Err(StoreError::NodeNotFound(_))));

        let edit = store.undelete_node(folder_id).unwrap();
        let touched: HashSet<NodeId> = edit.node_ids().into_iter().collect();
        assert_eq!(touched, HashSet::from([folder_id, doc_id, root_id]));
        assert_eq!(store.get_node(root_id).unwrap().children, vec![other_id, folder_id]);
        assert_eq!(store.get_node(folder_id).unwrap().children, vec![doc_id]);
        let doc = store.get_node(doc_id).unwrap();
        assert_eq!(doc.parent_id, Some(folder_id));
        assert_eq!(text_of(&doc), "text");
        assert!(store.tree().validate_tree().is_empty());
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
        let mut store = LocalStore::create_on(&disk, &runtime, path, "Store", None).await.unwrap();
        let root_id = store.root_node_id();
        let (a_id, _) = store.create_node(Node::document("A"), Some(root_id)).unwrap();
        let (b_id, _) = store.create_node(Node::document("B"), Some(root_id)).unwrap();
        store.flush().await.unwrap();
        drop(store);
        // Half of the file, as a write killed midway leaves it.
        let file = path.join("nodes").join(format!("{a_id}.yrs"));
        let raw = Disk::from_arc(below);
        let sealed = raw.read(&file).await.unwrap();
        raw.write(&file, &sealed[..sealed.len() / 2]).await.unwrap();
        let store = LocalStore::open_on(&disk, &runtime, path, None).await.unwrap();
        assert!(store.tree.doc(a_id).is_none(), "the half-written document is left out");
        assert!(store.tree.doc(b_id).is_some(), "the rest opens");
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

    #[tokio::test]
    async fn update_node_metadata_writes_differences_and_removes_absent_custom_keys() {
        let dir = tempdir().unwrap();
        let mut store = LocalStore::create(dir.path().join("test.pimble"), "Store").await.unwrap();
        let root_id = store.root_node_id();
        let mut node = Node::document("Doc");
        node.metadata.tags = vec!["t".into()];
        node.metadata.custom.insert("icon".into(), serde_json::json!("star"));
        node.metadata.custom.insert("color".into(), serde_json::json!("#112233"));
        let (doc_id, _) = store.create_node(node, Some(root_id)).unwrap();
        let sv = store.node_state_vector(doc_id).unwrap();

        // Sending the metadata back unchanged writes nothing at all.
        let metadata = store.get_node(doc_id).unwrap().metadata;
        let edit = store.update_node_metadata(doc_id, &metadata).unwrap();
        assert!(edit.is_empty());
        assert_eq!(store.node_state_vector(doc_id).unwrap(), sv);

        // The app's "clear the icon": the key is gone from what it sends.
        let mut metadata = metadata;
        metadata.custom.remove("icon");
        metadata.custom.insert("explicit_title".into(), serde_json::json!(true));
        metadata.tags = vec!["t".into(), "u".into()];
        metadata.title = "Renamed".into();
        let edit = store.update_node_metadata(doc_id, &metadata).unwrap();
        assert!(edit.node_ids().iter().all(|&id| id == doc_id));
        let node = store.get_node(doc_id).unwrap();
        assert_eq!(node.metadata.title, "Renamed");
        assert_eq!(node.metadata.tags, vec!["t".to_string(), "u".to_string()]);
        assert!(!node.metadata.custom.contains_key("icon"), "an absent key is removed");
        assert_eq!(node.metadata.custom.get("color"), Some(&serde_json::json!("#112233")));
        assert_eq!(node.metadata.custom.get("explicit_title"), Some(&serde_json::json!(true)));

        assert!(matches!(store.update_node_metadata(NodeId::new(), &metadata), Err(StoreError::NodeNotFound(_))));
    }

    #[tokio::test]
    async fn a_replica_has_no_root_document_until_one_arrives() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("replica.pimble");
        let (store_id, root_id) = (StoreId::new(), NodeId::new());
        let store = LocalStore::create_replica(&store_path, store_id, "Replica", root_id).await.unwrap();
        assert_eq!(store.id, store_id);
        assert_eq!(store.root_node_id(), root_id);
        assert!(store.doc_ids().is_empty(), "no document at all");
        assert!(store.get_node(root_id).is_err());
        assert_eq!(store.document_root(), None);
        assert!(!tfs::exists(&node_file(&store_path, root_id)));
        drop(store);

        // A reopen creates nothing either.
        let mut store = LocalStore::open(&store_path).await.unwrap();
        assert!(store.doc_ids().is_empty());
        assert!(store.list_node_ids().is_empty());
        assert!(store.tree().validate_tree().is_empty());

        // The peer's root arrives with its tags and custom intact: nothing
        // here fought it.
        let mut origin = Tree::new(root_id, "Origin", &now()).unwrap();
        origin.set_tags(root_id, &["shared".into()], &now()).unwrap();
        origin.set_custom(root_id, "icon", &serde_json::json!("home"), &now()).unwrap();
        let child_id = NodeId::new();
        origin.add_node(child_id, Some(root_id), Place::Last, "document", "Doc", &now()).unwrap();
        for id in origin.ids() {
            store.apply_node_update(id, &origin.doc(id).unwrap().save()).unwrap();
        }
        assert!(store.repair_tree().unwrap().is_none());
        assert_eq!(store.document_root(), Some(root_id));
        let root = store.get_node(root_id).unwrap();
        assert_eq!(root.metadata.title, "Origin");
        assert_eq!(root.metadata.tags, vec!["shared".to_string()]);
        assert_eq!(root.metadata.custom.get("icon"), Some(&serde_json::json!("home")));
        assert_eq!(root.children, vec![child_id]);
    }

    /// A replica made around a placeholder root (a vault twin's) adopts the
    /// root its documents name, on `set_root_node_id` and on its own at open.
    #[tokio::test]
    async fn a_placeholder_root_is_replaced_by_the_documents_root() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("replica.pimble");
        let placeholder = NodeId::new();
        let mut store = LocalStore::create_replica(&store_path, StoreId::new(), "Replica", placeholder).await.unwrap();

        let real_root = NodeId::new();
        let mut origin = Tree::new(real_root, "Origin", &now()).unwrap();
        let child_id = NodeId::new();
        origin.add_node(child_id, Some(real_root), Place::Last, "document", "Doc", &now()).unwrap();
        for id in origin.ids() {
            store.apply_node_update(id, &origin.doc(id).unwrap().save()).unwrap();
        }
        assert_eq!(store.document_root(), Some(real_root));
        assert_ne!(store.root_node_id(), real_root, "the manifest still says the placeholder");
        store.flush().await.unwrap();

        // Explicitly, as the vault link does.
        store.set_root_node_id(real_root).await.unwrap();
        assert_eq!(store.root_node_id(), real_root);
        assert_eq!(store.get_node(real_root).unwrap().children, vec![child_id]);
        assert!(store.repair_tree().unwrap().is_none());

        // And at open, from a manifest that still says the placeholder.
        let mut manifest = store.manifest().clone();
        manifest.root_node_id = placeholder;
        tfs::write(store_path.join("manifest.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
        let store = LocalStore::open(&store_path).await.unwrap();
        assert_eq!(store.root_node_id(), real_root);
        assert_eq!(store.manifest().root_node_id, real_root);
        assert_eq!(store.get_node(real_root).unwrap().children, vec![child_id]);
    }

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

    fn assert_migrated(store: &LocalStore, root_id: NodeId, nodes: &[OldNode], name: &str) {
        let root = store.get_node(root_id).unwrap();
        assert_eq!(root.metadata.title, name);
        assert_eq!(root.parent_id, None);
        assert_eq!(root.node_type, "folder");
        for old in nodes {
            let node = store.get_node(old.id).unwrap();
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
        assert_eq!(store.get_node(nodes[0].id).unwrap().children, vec![nodes[2].id, nodes[1].id]);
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
        assert_eq!(store.manifest().version, StoreManifest::CURRENT_VERSION);
        assert_migrated(&store, root_id, &nodes, "Old Store");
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
        assert_migrated(&store, root_id, &nodes, "Old Store");
        assert_eq!(snapshot(&store_path), files_before, "no document was rewritten");
        assert_eq!(tfs::read(store_path.join("manifest.json")).unwrap(), manifest_before);
        let manifest_json = tfs::read_to_string(store_path.join("manifest.json")).unwrap();
        assert!(manifest_json.contains("\"version\": 4"), "{manifest_json}");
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
        let states: Vec<Vec<u8>> = store.doc_ids().into_iter().map(|id| store.tree().doc(id).unwrap().save()).collect();
        drop(store);

        // Put the tree document back, as if the rename never happened.
        tfs::write(store_path.join("store.yrs"), &store_doc_bytes).unwrap();
        tfs::remove_file(store_path.join("store.yrs.migrated")).unwrap();
        let store = LocalStore::open(&store_path).await.unwrap();
        assert_migrated(&store, root_id, &nodes, "Old Store");
        assert!(!tfs::exists(&store_path.join("store.yrs")));
        let mut after: Vec<Vec<u8>> = store.doc_ids().into_iter().map(|id| store.tree().doc(id).unwrap().save()).collect();
        let mut before = states;
        before.sort();
        after.sort();
        assert_eq!(before, after, "the second migration wrote nothing into any document");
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
        assert_migrated(&a, root_id, &nodes, "Shared");
        assert_migrated(&b, root_id, &nodes, "Shared");

        // One reconcile round: every document's snapshot both ways, a repair
        // on each side, and each side's repair applied to the other.
        let ids: HashSet<NodeId> = a.doc_ids().into_iter().chain(b.doc_ids()).collect();
        for &id in &ids {
            let from_a = a.tree().doc(id).map(|doc| doc.save());
            let from_b = b.tree().doc(id).map(|doc| doc.save());
            if let Some(bytes) = from_a {
                b.apply_node_update(id, &bytes).unwrap();
            }
            if let Some(bytes) = from_b {
                a.apply_node_update(id, &bytes).unwrap();
            }
        }
        // Before the repair the lists hold both migrations' entries.
        assert_eq!(a.tree().doc(root_id).unwrap().children().len(), 4);
        let repair_a = a.repair_tree().unwrap().expect("doubled lists need a repair");
        let repair_b = b.repair_tree().unwrap().expect("doubled lists need a repair");
        for (id, update) in &repair_a.touched {
            b.apply_node_update(*id, update).unwrap();
        }
        for (id, update) in &repair_b.touched {
            a.apply_node_update(*id, update).unwrap();
        }
        assert!(a.repair_tree().unwrap().is_none(), "converged in one round");
        assert!(b.repair_tree().unwrap().is_none());

        for store in [&a, &b] {
            assert_migrated(store, root_id, &nodes, "Shared");
            for id in store.doc_ids() {
                let list = store.tree().doc(id).unwrap().children();
                let unique: HashSet<NodeId> = list.iter().copied().collect();
                assert_eq!(list.len(), unique.len(), "duplicate children in {}", id);
            }
        }
        for &id in &ids {
            assert_eq!(a.tree().doc(id).unwrap().children(), b.tree().doc(id).unwrap().children());
            assert_eq!(a.get_node(id).unwrap().metadata.title, b.get_node(id).unwrap().metadata.title);
        }
        a.flush().await.unwrap();
        b.flush().await.unwrap();
    }

    /// A partial replica (docs/NODE_DOCUMENT_CONTRACT.md section 5) repairs
    /// each scope as its own tree: a scope root's `parent_id` (a node the
    /// replica never holds) is left alone and it is listed under nobody; a
    /// document whose chain reaches the second root stays in that scope; one
    /// whose chain reaches no root (moved out of the share by its owner) is
    /// left exactly as it is, where a single tree would adopt it under the
    /// root and so move it back into the share for everyone.
    #[tokio::test]
    async fn a_partial_replica_repairs_each_scope_as_its_own_tree() {
        let dir = tempdir().unwrap();
        let owner_path = dir.path().join("owner.pimble");
        let mut owner = LocalStore::create(&owner_path, "Owner").await.unwrap();
        let root = owner.root_node_id();
        let (r1, _) = owner.create_node(Node::folder("Share 1"), Some(root)).unwrap();
        let (r2, _) = owner.create_node(Node::folder("Share 2"), Some(root)).unwrap();
        let (a, _) = owner.create_node(Node::document("A"), Some(r1)).unwrap();
        let (b, _) = owner.create_node(Node::document("B"), Some(r2)).unwrap();
        let (b2, _) = owner.create_node(Node::document("B2"), Some(b)).unwrap();
        let (elsewhere, _) = owner.create_node(Node::folder("Elsewhere"), Some(root)).unwrap();
        let (stray, _) = owner.create_node(Node::document("Stray"), Some(elsewhere)).unwrap();

        let mut partial = LocalStore::create_replica_with_scope(dir.path().join("partial.pimble"), owner.id, "Owner", root, vec![r1, r2]).await.unwrap();
        assert!(partial.is_partial());
        assert_eq!(partial.root_node_id(), r1);
        assert_eq!(partial.document_root(), None);
        // Both scopes whole, `b2` before its parent's list names it (the
        // shape a half-arrived edit has), and a stray whose parent is held
        // by nobody here.
        for id in [r1, r2, a, b, b2, stray] {
            partial.apply_node_update(id, &owner.tree().doc(id).unwrap().save()).unwrap();
        }
        partial.node_doc(b).unwrap().remove_child(b2).unwrap();

        let edit = partial.repair_tree().unwrap().expect("the half-arrived child needs listing");
        partial.tree().check_index();
        let touched: HashSet<_> = edit.node_ids().into_iter().collect();
        assert_eq!(touched, [b].into_iter().collect::<HashSet<_>>(), "{touched:?}");

        assert_eq!(partial.get_node(r1).unwrap().parent_id, Some(root), "a scope root's parent is never rewritten");
        assert_eq!(partial.get_node(r2).unwrap().parent_id, Some(root));
        assert_eq!(partial.get_node(b2).unwrap().parent_id, Some(b), "in its own scope's tree, listed by its parent again");
        assert_eq!(partial.get_children(b).unwrap().iter().map(|n| n.id).collect::<Vec<_>>(), vec![b2]);
        assert_eq!(partial.get_node(stray).unwrap().parent_id, Some(elsewhere), "a document that leads to no scope root is not adopted");
        assert_eq!(partial.get_children(r1).unwrap().iter().map(|n| n.id).collect::<Vec<_>>(), vec![a]);
        assert_eq!(partial.get_children(r2).unwrap().iter().map(|n| n.id).collect::<Vec<_>>(), vec![b]);
        assert!(partial.repair_tree().unwrap().is_none(), "settled");
        partial.tree().check_index();

        // A reopen keeps the roots and repairs nothing more.
        partial.flush().await.unwrap();
        let path = partial.path.clone();
        drop(partial);
        let reopened = LocalStore::open(&path).await.unwrap();
        assert_eq!(reopened.scope_roots(), &[r1, r2]);
        assert_eq!(reopened.get_node(r2).unwrap().parent_id, Some(root));
        assert_eq!(reopened.get_children(r2).unwrap().iter().map(|n| n.id).collect::<Vec<_>>(), vec![b]);
        assert_eq!(reopened.get_node(stray).unwrap().parent_id, Some(elsewhere));
    }

    /// A single scope root is a root too (one root was repaired as a whole
    /// store's tree until it was noticed that this adopts strays), and a
    /// list entry naming a document that has not arrived is not a missing
    /// child to a recipient: the scope waits, nothing is removed, and the
    /// repair it was owed happens once the document is here.
    #[tokio::test]
    async fn a_partial_replica_does_not_judge_a_scope_that_awaits_a_document() {
        let dir = tempdir().unwrap();
        let mut owner = LocalStore::create(dir.path().join("owner.pimble"), "Owner").await.unwrap();
        let root = owner.root_node_id();
        let (share, _) = owner.create_node(Node::folder("Share"), Some(root)).unwrap();
        let (a, _) = owner.create_node(Node::document("A"), Some(share)).unwrap();
        let (late, _) = owner.create_node(Node::document("Late"), Some(share)).unwrap();
        let (moved_out, _) = owner.create_node(Node::document("Moved out"), Some(root)).unwrap();

        let mut partial = LocalStore::create_replica_with_scope(dir.path().join("partial.pimble"), owner.id, "Share", root, vec![share]).await.unwrap();
        for id in [share, a, moved_out] {
            partial.apply_node_update(id, &owner.tree().doc(id).unwrap().save()).unwrap();
        }
        // Something for repair to want: `a` dropped from the share's list.
        partial.node_doc(share).unwrap().remove_child(a).unwrap();

        assert!(partial.repair_tree().unwrap().is_none(), "the share lists `late`, which is not here yet: not judged");
        partial.tree().check_index();
        assert!(partial.node_doc(share).unwrap().children().contains(&late), "and the entry is still there for the owner's folder");
        assert_eq!(partial.get_node(moved_out).unwrap().parent_id, Some(root), "a stray is not adopted under a single root either");

        partial.apply_node_update(late, &owner.tree().doc(late).unwrap().save()).unwrap();
        let edit = partial.repair_tree().unwrap().expect("judged now");
        partial.tree().check_index();
        assert_eq!(edit.node_ids(), vec![share]);
        assert_eq!(partial.get_children(share).unwrap().iter().map(|n| n.id).collect::<Vec<_>>(), vec![late, a]);
        assert_eq!(partial.get_node(share).unwrap().parent_id, Some(root));
    }

    /// Overlapping shares: a scope root held under another scope root is an
    /// ordinary node of that one's tree. Treated as a tree of its own, its
    /// parent's list would name a document "missing" from the parent's tree
    /// and repair would delete the inner share from the owner's folder.
    #[tokio::test]
    async fn a_scope_root_under_another_stays_in_its_parents_list() {
        let dir = tempdir().unwrap();
        let mut owner = LocalStore::create(dir.path().join("owner.pimble"), "Owner").await.unwrap();
        let root = owner.root_node_id();
        let (outer, _) = owner.create_node(Node::folder("Outer"), Some(root)).unwrap();
        let (inner, _) = owner.create_node(Node::folder("Inner"), Some(outer)).unwrap();
        let (leaf, _) = owner.create_node(Node::document("Leaf"), Some(inner)).unwrap();

        let mut partial = LocalStore::create_replica_with_scope(dir.path().join("partial.pimble"), owner.id, "Outer", root, vec![inner, outer]).await.unwrap();
        for id in [outer, inner, leaf] {
            partial.apply_node_update(id, &owner.tree().doc(id).unwrap().save()).unwrap();
        }
        assert!(partial.repair_tree().unwrap().is_none(), "nothing to fix, and nothing removed");
        partial.tree().check_index();
        assert_eq!(partial.get_children(outer).unwrap().iter().map(|n| n.id).collect::<Vec<_>>(), vec![inner]);
        assert_eq!(partial.get_children(inner).unwrap().iter().map(|n| n.id).collect::<Vec<_>>(), vec![leaf]);
    }

    /// `sync.json` says what this device may change: everything, nothing,
    /// or (a role per shared root) everything but what is only under a
    /// root it reads. A document under a read root nested in an edited one
    /// takes the wider role.
    #[tokio::test]
    async fn a_replicas_write_guard_follows_sync_json() {
        let dir = tempdir().unwrap();
        let mut owner = LocalStore::create(dir.path().join("owner.pimble"), "Owner").await.unwrap();
        let root = owner.root_node_id();
        let (edited, _) = owner.create_node(Node::folder("Edited"), Some(root)).unwrap();
        let (read, _) = owner.create_node(Node::folder("Read"), Some(root)).unwrap();
        let (under_edited, _) = owner.create_node(Node::document("E"), Some(edited)).unwrap();
        let (under_read, _) = owner.create_node(Node::document("R"), Some(read)).unwrap();
        let (read_inside_edited, _) = owner.create_node(Node::folder("Read inside"), Some(edited)).unwrap();
        let (deep, _) = owner.create_node(Node::document("Deep"), Some(read_inside_edited)).unwrap();

        let path = dir.path().join("partial.pimble");
        let mut partial = LocalStore::create_replica_with_scope(&path, owner.id, "Shares", root, vec![edited, read, read_inside_edited]).await.unwrap();
        for id in [edited, read, under_edited, under_read, read_inside_edited, deep] {
            partial.apply_node_update(id, &owner.tree().doc(id).unwrap().save()).unwrap();
        }
        assert!(!partial.write_refused(&[under_read]), "unlinked: full");

        let config = |access, read_only_roots| SyncConfig {
            remote: RemoteEndpoint { url: "ws://127.0.0.1:1/rpc".parse().unwrap(), auth: pimble_core::AuthMethod::None },
            last_sync: None,
            mode: SyncMode::Vault,
            via_relay: false,
            via_account: false,
            last_seq: Default::default(),
            vault_key_id: None,
            access,
            shared_by: Some("ann@example.com".into()),
            read_only_roots,
            comment_roots: Vec::new(),
        };
        partial.write_sync_config(&config(StoreAccess::Full, vec![read, read_inside_edited])).await.unwrap();
        assert!(partial.write_refused(&[under_read]));
        assert!(partial.write_refused(&[under_edited, read]), "one refused document refuses the write");
        assert!(!partial.write_refused(&[under_edited, edited]));
        assert!(!partial.write_refused(&[deep, read_inside_edited]), "also under a root this device edits: the wider role");
        assert_eq!(partial.shared_by().as_deref(), Some("ann@example.com"));

        partial.write_sync_config(&config(StoreAccess::Read, Vec::new())).await.unwrap();
        assert!(partial.write_refused(&[under_edited]));
        partial.flush().await.unwrap();
        drop(partial);
        let reopened = LocalStore::open(&path).await.unwrap();
        assert_eq!(reopened.access(), StoreAccess::Read, "read at open");
        assert!(reopened.write_refused(&[under_edited]));
        reopened.clear_sync_config().await.unwrap();
        assert!(!reopened.write_refused(&[under_edited]));
    }

    /// A share that ended (the member was removed, or the owner stopped
    /// sharing) is recorded beside the scope roots, never by dropping one:
    /// the replica stays partial, the ended root takes no edits, nothing is
    /// deleted, and a root granted again is simply left out of the next set.
    #[tokio::test]
    async fn an_ended_root_is_recorded_and_the_replica_stays_partial_and_read_only() {
        let dir = tempdir().unwrap();
        let mut owner = LocalStore::create(dir.path().join("owner.pimble"), "Owner").await.unwrap();
        let root = owner.root_node_id();
        let (trips, _) = owner.create_node(Node::folder("Trips"), Some(root)).unwrap();
        let (recipes, _) = owner.create_node(Node::folder("Recipes"), Some(root)).unwrap();
        let (under_trips, _) = owner.create_node(Node::document("Lisbon"), Some(trips)).unwrap();
        let (under_recipes, _) = owner.create_node(Node::document("Soup"), Some(recipes)).unwrap();

        let path = dir.path().join("partial.pimble");
        let mut partial = LocalStore::create_replica_with_scope(&path, owner.id, "Shares", root, vec![trips, recipes]).await.unwrap();
        for id in [trips, recipes, under_trips, under_recipes] {
            partial.apply_node_update(id, &owner.tree().doc(id).unwrap().save()).unwrap();
        }
        partial.flush().await.unwrap();
        assert!(partial.ended_roots().is_empty());
        assert!(!partial.set_ended_roots(Vec::new()).await.unwrap(), "unchanged: nothing written");

        // One of two ends. Something that is no scope root is not recorded.
        assert!(partial.set_ended_roots(vec![trips, under_recipes]).await.unwrap());
        assert_eq!(partial.ended_roots(), &[trips]);
        assert_eq!(partial.scope_roots(), &[trips, recipes], "the scope roots are never shrunk");
        assert!(partial.write_refused(&[under_trips]), "an ended root takes no edits");
        assert!(!partial.write_refused(&[under_recipes]), "the share still held does");
        assert!(partial.under_ended_root(under_trips) && partial.under_ended_root(trips));
        assert!(!partial.under_ended_root(under_recipes));
        assert!(!partial.set_ended_roots(vec![trips]).await.unwrap(), "the same set again changes nothing");

        // Every share ended: still partial, read only throughout, and every
        // document still here.
        assert!(partial.set_ended_roots(vec![recipes, trips]).await.unwrap());
        assert_eq!(partial.ended_roots(), &[trips, recipes], "in scope-root order");
        assert!(partial.is_partial(), "never a whole store");
        assert!(partial.write_refused(&[under_trips]) && partial.write_refused(&[under_recipes]));
        assert_eq!(partial.get_node(under_trips).unwrap().metadata.title, "Lisbon", "nothing was deleted");
        assert!(tfs::exists(&path.join("nodes").join(format!("{}.yrs", under_trips))));

        // The manifest round trip: a reopen reads what was recorded.
        drop(partial);
        let mut reopened = LocalStore::open(&path).await.unwrap();
        assert_eq!(reopened.ended_roots(), &[trips, recipes]);
        assert_eq!(reopened.scope_roots(), &[trips, recipes]);
        assert!(reopened.is_partial());
        assert!(reopened.write_refused(&[under_recipes]));
        assert_eq!(reopened.get_node(under_recipes).unwrap().metadata.title, "Soup");

        // Invited again to one of them: left out of the next set.
        assert!(reopened.set_ended_roots(vec![trips]).await.unwrap());
        assert_eq!(reopened.ended_roots(), &[trips]);
        assert!(!reopened.write_refused(&[under_recipes]));

        // A manifest written before ended roots existed has none.
        assert!(reopened.set_ended_roots(Vec::new()).await.unwrap());
        let written = tfs::read_to_string(path.join("manifest.json")).unwrap();
        assert!(!written.contains("ended_roots"), "skipped when empty, so an old manifest is what an unended one looks like: {written}");
        drop(reopened);
        assert!(LocalStore::open(&path).await.unwrap().ended_roots().is_empty());
    }

    /// `sync.json` across the relay tier (docs/RELAY_CONTRACT.md): a file
    /// from before it reads as it always did, a hosted link writes nothing
    /// new, and the two relayed shapes come back as written.
    #[test]
    fn sync_json_reads_old_files_and_the_relay_modes() {
        let old_plain: SyncConfig = serde_json::from_str(r#"{ "remote": { "url": "ws://10.0.0.2:7462/", "auth": { "method": "none" } } }"#).unwrap();
        assert_eq!(old_plain.mode, SyncMode::Sync);
        assert!(!old_plain.via_relay);
        assert!(!old_plain.mode.is_vault_link());

        let old_vault: SyncConfig = serde_json::from_str(
            r#"{ "remote": { "url": "wss://pimble.app/rpc", "auth": { "method": "none" } }, "mode": "vault", "vault_key_id": "7f0c1d8e-3a52-4b57-9a59-1f6a3b1f6c11" }"#,
        )
        .unwrap();
        assert_eq!(old_vault.mode, SyncMode::Vault);
        assert!(!old_vault.via_relay);
        assert!(!serde_json::to_string(&old_vault).unwrap().contains("via_relay"), "a hosted link's file gains nothing");

        let mut owner = old_vault.clone();
        owner.mode = SyncMode::Relay;
        let json = serde_json::to_string(&owner).unwrap();
        assert!(json.contains(r#""mode":"relay""#), "{json}");
        let back: SyncConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.mode, SyncMode::Relay);
        assert!(back.mode.is_vault_link());

        let mut member = old_vault;
        member.via_relay = true;
        let back: SyncConfig = serde_json::from_str(&serde_json::to_string(&member).unwrap()).unwrap();
        assert_eq!((back.mode, back.via_relay), (SyncMode::Vault, true));
    }
}
