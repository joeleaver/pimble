//! Local file-based store: a directory of node documents
//! (docs/NODE_DOCUMENT_CONTRACT.md section 3). The tree is not a document of
//! its own any more; it is read out of the node documents by
//! [`pimble_crdt::Tree`], and every edit to it is an edit of one or more of
//! them, which is what lets a shared subtree be the same documents for
//! everyone who holds it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::Utc;
use pimble_core::{NodeId, StoreId, StoreManifest};
use pimble_crdt::{Tree, TreeEdit};
use pimble_host::{Disk, TmpName};

use crate::blobs::BlobStore;
use crate::error::Result;

mod cache;
mod folder;
mod format;
pub use cache::Peeked;
pub use folder::{classify_node_file, conflict_copy_name, ConflictStyle, FolderMerge, NodeFile};
mod documents;
mod edits;
mod migration;
mod open;
mod private_copy;
mod scopes;
mod sync_config;
#[cfg(test)]
mod test_support;

pub use open::{peek_manifest, peek_manifest_kind, peek_manifest_on};
pub use sync_config::{SyncConfig, SyncMode};
use sync_config::LinkAccess;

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
/// `crate::sync_state`), `people.json`, `index/`, and `docs/`, a private
/// copy of every document this computer writes (`private_copy.rs`). A store
/// opened without one (a bare `LocalStore`: the importer, a test) keeps the
/// single-file layout of before 2026-11-19, and no private copies.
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

    /// The document format this build writes (`Formats::writes`): every
    /// document file written raises the manifest's `format` to it first
    /// (docs/FORMAT_GATE_CONTRACT.md section 3, `local/format.rs`).
    writes: u32,

    /// Every node document of the store, tombstones included: an entry each
    /// in the tree's index, read from its file at open, and decoded only
    /// while something needs it (docs/DOCS_AT_REST_CONTRACT.md). A document
    /// at rest is its entry and its file; `cache` says which are resident and
    /// moves them.
    tree: Tree,

    /// Which documents are resident and why (`cache.rs`): the open ones, the
    /// ticks of their last use, their files' weights, the budget.
    cache: cache::Cache,

    /// Documents with changes not yet written to `nodes/{id}.yrs`.
    dirty: HashSet<NodeId>,

    /// What `sync.json` says this device may change, read once at open and
    /// kept in step with every write of that file, so the server's per-RPC
    /// "may this device write here?" check (docs/NODE_DOCUMENT_CONTRACT.md
    /// section 5) costs no file read. The default for an unlinked store.
    /// Written only through `&mut self`, under the manager's write lock,
    /// because it is a judgement input: a change of it takes a `seq` of the
    /// structure index in the same critical section
    /// (docs/STRUCTURE_INDEX_CONTRACT.md section 2.1).
    link_access: LinkAccess,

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

impl LocalStore {
    /// Subdirectory names
    const NODES_DIR: &'static str = "nodes";
    const ASSETS_DIR: &'static str = "assets";
    const INDEX_DIR: &'static str = "index";
    /// This computer's private copies of the documents it writes, in the
    /// state directory (docs/DOCS_AT_REST_CONTRACT.md section 5).
    const PRIVATE_COPIES_DIR: &'static str = "docs";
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::test_support::*;
    use pimble_core::Place;
    use pimble_host::disk::testfs as tfs;
    use tempfile::tempdir;

    #[tokio::test]
    async fn a_replica_has_no_root_document_until_one_arrives() {
        let dir = tempdir().unwrap();
        let store_path = dir.path().join("replica.pimble");
        let (store_id, root_id) = (StoreId::new(), NodeId::new());
        let store = LocalStore::create_replica(&store_path, store_id, "Replica", root_id).await.unwrap();
        assert_eq!(store.id, store_id);
        assert_eq!(store.root_node_id(), root_id);
        assert!(store.doc_ids().is_empty(), "no document at all");
        assert!(store.get_node(root_id).await.is_err());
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
            store.apply_node_update(id, &origin.resident(id).unwrap().save()).await.unwrap();
        }
        assert!(store.repair_tree().await.unwrap().is_none());
        assert_eq!(store.document_root(), Some(root_id));
        let root = store.get_node(root_id).await.unwrap();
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
            store.apply_node_update(id, &origin.resident(id).unwrap().save()).await.unwrap();
        }
        assert_eq!(store.document_root(), Some(real_root));
        assert_ne!(store.root_node_id(), real_root, "the manifest still says the placeholder");
        store.flush().await.unwrap();

        // Explicitly, as the vault link does.
        store.set_root_node_id(real_root).await.unwrap();
        assert_eq!(store.root_node_id(), real_root);
        assert_eq!(store.get_node(real_root).await.unwrap().children, vec![child_id]);
        assert!(store.repair_tree().await.unwrap().is_none());

        // And at open, from a manifest that still says the placeholder.
        let mut manifest = store.manifest().clone();
        manifest.root_node_id = placeholder;
        tfs::write(store_path.join("manifest.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
        let store = LocalStore::open(&store_path).await.unwrap();
        assert_eq!(store.root_node_id(), real_root);
        assert_eq!(store.manifest().root_node_id, real_root);
        assert_eq!(store.get_node(real_root).await.unwrap().children, vec![child_id]);
    }
}
