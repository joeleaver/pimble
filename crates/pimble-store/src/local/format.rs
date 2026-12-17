//! The store's document format (docs/FORMAT_GATE_CONTRACT.md section 3):
//! raised, in `manifest.json`, before the first document of a newer format
//! is written, and never lowered by any path that writes the manifest.

use super::LocalStore;
use crate::error::Result;

impl LocalStore {
    /// The highest document format written to the store.
    pub fn format(&self) -> u32 {
        self.manifest.format
    }

    /// The format this build writes its documents in: what the next
    /// document file written raises the store to. Set by whoever runs
    /// another build than this one (a test's server writing 2).
    pub fn set_writes(&mut self, writes: u32) {
        self.writes = writes;
    }

    /// Before a document file is written: the store's format rises to the
    /// format it is written in (`write_node`).
    pub(super) async fn raise_to_written_format(&mut self) -> Result<()> {
        self.raise_format(self.writes).await.map(|_| ())
    }

    /// Record that this build, which writes format `writes`, encodes one of
    /// the store's documents: the manifest's `format` rises to it (and its
    /// version to 5 the first time it reaches 2) and is written at once, so
    /// it is on disk before the document is. Whether it rose; a store
    /// already at `writes` or above is not touched. When the manifest could
    /// not be written it did not rise, here either: the next document write
    /// tries again rather than go ahead of the manifest.
    pub async fn raise_format(&mut self, writes: u32) -> Result<bool> {
        let before = (self.manifest.format, self.manifest.version, self.manifest.modified_at);
        if !self.manifest.raise_format(writes) {
            return Ok(false);
        }
        self.manifest.modified_at = chrono::Utc::now();
        if let Err(e) = self.write_manifest().await {
            (self.manifest.format, self.manifest.version, self.manifest.modified_at) = before;
            // Another computer's manifest may have been merged on the way.
            self.manifest.keep_highest_format(&self.manifest_base);
            return Err(e);
        }
        tracing::info!("Store {}: now holds documents of format {} (manifest version {})", self.id, self.manifest.format, self.manifest.version);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    /// A build writing format 2 raises the manifest when it first writes a
    /// document file, not before; nothing the store merely holds raises it.
    #[tokio::test]
    async fn writing_a_document_raises_the_format_first() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("s.pimble");
        drop(store_of_format_one(&path).await);
        let writes_two = Formats { reads: 2, writes: 2 };
        let mut store = LocalStore::open_on(&Disk::default(), &Runtime::default(), &path, None, writes_two).await.unwrap();
        assert_eq!(manifest_on_disk(&path).format, 1, "opening writes nothing");
        let root = store.root_node_id();
        store.create_node(pimble_core::Node::new("note"), Some(root)).await.unwrap();
        store.flush().await.unwrap();
        let manifest = manifest_on_disk(&path);
        assert_eq!((manifest.format, manifest.version), (2, StoreManifest::GATED_VERSION));
    }

    use pimble_core::format::Formats;
    use pimble_core::{NodeId, StoreManifest};
    use pimble_host::disk::faulty::{Faulted, FaultyDisk};
    use pimble_host::{Disk, Runtime};
    use tempfile::tempdir;

    use crate::error::StoreError;
    use crate::local::LocalStore;

    /// A store created by a build that writes format 1 (the gate's build,
    /// before the move to yrs 0.28): format 1, manifest version 4.
    async fn store_of_format_one(path: &std::path::Path) -> LocalStore {
        LocalStore::create_on(&Disk::default(), &Runtime::default(), path, "Formats", None, None, 1).await.unwrap()
    }

    /// A store created by this build is of format 2 from its root's file.
    #[tokio::test]
    async fn a_store_this_build_creates_is_of_format_two() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("s.pimble");
        let store = LocalStore::create(&path, "Formats").await.unwrap();
        assert_eq!(store.format(), Formats::THIS_BUILD.writes);
        let manifest = manifest_on_disk(&path);
        assert_eq!((manifest.format, manifest.version), (2, StoreManifest::GATED_VERSION));
    }

    fn manifest_on_disk(path: &std::path::Path) -> StoreManifest {
        serde_json::from_str(&std::fs::read_to_string(path.join("manifest.json")).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn a_store_of_format_two_is_opened_by_this_build_and_refused_by_one_that_reads_one() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("s.pimble");
        let mut store = store_of_format_one(&path).await;
        assert!(!store.raise_format(1).await.unwrap(), "format 1 changes nothing");
        assert!(manifest_on_disk(&path).format == 1 && manifest_on_disk(&path).version == 4);
        assert!(store.raise_format(2).await.unwrap());
        let on_disk = manifest_on_disk(&path);
        assert_eq!((on_disk.format, on_disk.version), (2, StoreManifest::GATED_VERSION));
        drop(store);

        let old = Formats { reads: 1, writes: 1 };
        match LocalStore::open_on(&Disk::default(), &Runtime::default(), &path, None, old).await {
            Err(e @ StoreError::WrittenByNewer { .. }) => {
                assert_eq!(e.to_string(), StoreManifest::TOO_NEW);
            }
            Err(other) => panic!("expected WrittenByNewer, got {other:?}"),
            Ok(_) => panic!("a build that reads format 1 opened a version 5 store"),
        }
        assert_eq!(manifest_on_disk(&path), on_disk, "a refusal writes nothing");

        let reads_two = Formats { reads: 2, writes: 2 };
        let store = LocalStore::open_on(&Disk::default(), &Runtime::default(), &path, None, reads_two).await.unwrap();
        assert_eq!(store.format(), 2);
    }

    /// A manifest that could not be written did not rise: no document is
    /// written ahead of it, then or at the next flush, and the next flush
    /// that can write does both.
    #[tokio::test]
    async fn no_document_is_written_while_the_manifest_cannot_say_its_format() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("s.pimble");
        drop(store_of_format_one(&path).await);
        let (disk, faults) = FaultyDisk::over(Disk::default());
        let mut store = LocalStore::open_on(&disk, &Runtime::default(), &path, None, Formats { reads: 2, writes: 2 }).await.unwrap();
        let root = store.root_node_id();
        let (node, _) = store.create_node(pimble_core::Node::new("note"), Some(root)).await.unwrap();
        let file = path.join("nodes").join(format!("{node}.yrs"));

        faults.fail(Faulted::Rename, "manifest.json", usize::MAX);
        for _ in 0..2 {
            assert!(store.flush().await.is_err());
            assert!(!file.exists(), "a document of format 2 in a store that says 1");
            assert_eq!((store.format(), manifest_on_disk(&path).format), (1, 1));
        }
        faults.clear();
        store.flush().await.unwrap();
        assert!(file.exists());
        assert_eq!(manifest_on_disk(&path).format, 2);
    }

    /// Every path that writes the manifest keeps the higher format and
    /// version: a rename, a root change, and a merge with a manifest another
    /// computer wrote at format 1.
    #[tokio::test]
    async fn no_manifest_write_lowers_the_format() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("s.pimble");
        let id = pimble_core::StoreId::new();
        let mut store = LocalStore::create_replica_with_scope(&path, id, "Shared", NodeId::new(), vec![NodeId::new()]).await.unwrap();
        store.raise_format(2).await.unwrap();

        store.set_partial_replica_name("Shared by ana").await.unwrap();
        assert_eq!((manifest_on_disk(&path).format, manifest_on_disk(&path).version), (2, 5), "rename");
        store.set_root_node_id(NodeId::new()).await.unwrap();
        assert_eq!((manifest_on_disk(&path).format, manifest_on_disk(&path).version), (2, 5), "root change");

        // Another computer, on a build before the gate, writes the manifest
        // back at version 4 without a format.
        let mut theirs = manifest_on_disk(&path);
        theirs.format = 1;
        theirs.version = 4;
        theirs.name = "Renamed elsewhere".into();
        std::fs::write(path.join("manifest.json"), serde_json::to_string_pretty(&theirs).unwrap()).unwrap();
        store.absorb_folder_paths(&[path.join("manifest.json")]).await.unwrap();
        assert_eq!(store.manifest().name, "Renamed elsewhere", "their change is taken");
        assert_eq!((store.format(), store.manifest().version), (2, 5), "the merge keeps the higher format");
        store.set_partial_replica_name("Shared by ana again").await.unwrap();
        assert_eq!((manifest_on_disk(&path).format, manifest_on_disk(&path).version), (2, 5), "written back");
    }

    #[tokio::test]
    async fn a_store_from_before_the_gate_opens_at_format_one() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("s.pimble");
        drop(store_of_format_one(&path).await);
        let store = LocalStore::open(&path).await.unwrap();
        assert_eq!((store.format(), store.manifest().version), (1, 4));
    }
}
