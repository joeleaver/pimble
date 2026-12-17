//! A device's disk outliving its server, for tests that end a process without
//! warning: a desktop's directory copied as it is while the server runs, and a
//! device configured as a browser (docs/ONE_CODEBASE_CONTRACT.md section 8),
//! whose files are on a memory disk sealed with a disk key.

use super::*;

use pimble_host::{Disk, DiskBackend, MemoryDisk, MemoryKeyRest, Paths, SealedDisk};
use pimble_server::{service_extensions, InheritedDevice};

/// A device configured as a browser: its disk outlives each server it runs.
pub struct Browser {
    /// The disk below the seal (OPFS), what a crash copies.
    pub raw: Arc<dyn DiskBackend>,
    key: pimble_crypto::SymmetricKey,
    /// Where its keystore rests (the device key's IndexedDB), apart from the
    /// disk.
    keys: Arc<MemoryKeyRest>,
    pub device: String,
}

impl Browser {
    pub fn new(device: String) -> Self {
        Self { raw: Arc::new(MemoryDisk::new()), key: pimble_crypto::SymmetricKey::generate(), keys: Arc::new(MemoryKeyRest::default()), device }
    }

    pub fn disk(&self) -> Disk {
        Disk::new(SealedDisk::new(Arc::clone(&self.raw), self.key.clone()))
    }

    /// `base`, a desktop's configuration, as the browser's worker has it.
    fn config(&self, base: ServerConfig) -> ServerConfig {
        let paths = Paths::new("/pimble", "/pimble-config");
        ServerConfig {
            disk: self.disk(),
            replicas_dir: Some(paths.replicas()),
            credentials_path: Some(paths.credentials()),
            keystore_path: Some(paths.keystore()),
            relay_dir: Some(paths.relay()),
            agents_path: None,
            paths,
            key_rest: Some(self.keys.clone()),
            inherited_device: Some(InheritedDevice { device: self.device.clone(), answered: Default::default() }),
            ..base
        }
    }

    /// What a crash now would leave of its disk.
    pub async fn disk_as_of_now(&self) -> Arc<dyn DiskBackend> {
        let copy: Arc<dyn DiskBackend> = Arc::new(MemoryDisk::new());
        copy_disk(&Disk::from_arc(Arc::clone(&self.raw)), &Disk::from_arc(Arc::clone(&copy))).await;
        copy
    }

    pub fn store_path(store_id: StoreId) -> PathBuf {
        Paths::new("/pimble", "/pimble-config").replicas().join(format!("{store_id}.pimble"))
    }
}

/// Copy a disk's files as they are now, the state directories first and the
/// rest after (see [`directory_as_of_now`]), leaving out temporaries.
async fn copy_disk(from: &Disk, to: &Disk) {
    async fn walk(from: &Disk, to: &Disk, dir: PathBuf) {
        let Ok(entries) = from.list(&dir).await else { return };
        let _ = to.create_dir_all(&dir).await;
        for entry in entries {
            if entry.is_dir {
                Box::pin(walk(from, to, entry.path)).await;
            } else if !entry.path.extension().is_some_and(|e| e == "tmp") {
                if let Ok(bytes) = from.read(&entry.path).await {
                    let _ = to.write(&entry.path, bytes).await;
                }
            }
        }
    }
    walk(from, to, PathBuf::from("/pimble/stores")).await;
    let Ok(roots) = from.list("/").await else { return };
    for root in roots {
        if root.path == Path::new("/pimble") {
            for entry in from.list("/pimble").await.unwrap_or_default() {
                if entry.path != Path::new("/pimble/stores") {
                    if entry.is_dir {
                        walk(from, to, entry.path).await;
                    } else if let Ok(bytes) = from.read(&entry.path).await {
                        let _ = to.write(&entry.path, bytes).await;
                    }
                }
            }
        } else if root.is_dir {
            walk(from, to, root.path).await;
        }
    }
}

/// A browser-configured device's server: in process, as the worker starts
/// it, reached over an in-process connection with the `Service` principal, as
/// the page reaches the worker.
pub async fn start_browser(browser: &Browser, base: ServerConfig) -> (PimbleServer, PimbleClient) {
    let mut server = PimbleServer::with_config(browser.config(base));
    server.start_in_process().await.expect("a browser's server starts");
    let client = server.connect_in_process(service_extensions()).expect("a started server connects");
    (server, client)
}

/// Copy `from` to `to` as it is now, a file at a time, leaving out search
/// indexes and whatever vanishes while it is copied (a temporary renamed
/// into place).
fn copy_tree(from: &Path, to: &Path) {
    if !tfs::exists(from) {
        return;
    }
    if tfs::is_dir(from) {
        if from.file_name().is_some_and(|n| n == "index") {
            return;
        }
        let _ = tfs::create_dir_all(to);
        let Ok(entries) = tfs::read_dir(from) else { return };
        for path in entries {
            copy_tree(&path, &to.join(path.file_name().unwrap()));
        }
    } else if !from.extension().is_some_and(|e| e == "tmp") {
        let _ = tfs::copy(from, to);
    }
}

/// What a crash now would leave of a desktop device's directory, copied while
/// its server runs: its state directory first and the rest (the store's
/// folder) after. Every file is written whole (a rename), and a read position
/// written after its document is then never copied newer than the document.
/// The derived search index is left out and built again.
pub fn directory_as_of_now(dir: &Path) -> tempfile::TempDir {
    let copy = tempfile::tempdir().unwrap();
    copy_tree(&dir.join("stores"), &copy.path().join("stores"));
    for path in tfs::read_dir(dir).unwrap() {
        let name = path.file_name().unwrap().to_owned();
        if name != "stores" {
            copy_tree(&path, &copy.path().join(name));
        }
    }
    copy
}
