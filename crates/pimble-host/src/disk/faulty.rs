//! A disk whose reads, syncs and renames can be made to fail (feature `test-disk`),
//! for tests of what a caller does about a write that did not happen: the
//! disk under it is untouched by a call that fails.

use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

use super::{Disk, DiskBackend, DiskKind, Entry, Metadata};

/// What can fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Faulted {
    /// `read` of a file whose path holds the text.
    Read,
    /// `sync_file` of a file whose path holds the text. A composition syncs
    /// its temporary, `<stem>.<hex>.tmp`: name the stem.
    Sync,
    /// `rename` to a path that holds the text.
    Rename,
}

#[derive(Debug)]
struct Fault {
    of: Faulted,
    path_holds: String,
    left: usize,
}

/// The faults of one [`FaultyDisk`], set while it is in use.
#[derive(Debug, Clone, Default)]
pub struct Faults(Arc<Mutex<Vec<Fault>>>);

impl Faults {
    /// Fail the next `times` calls of `of` on paths holding `path_holds`
    /// (`usize::MAX` for all of them) with "permission denied".
    pub fn fail(&self, of: Faulted, path_holds: &str, times: usize) {
        self.0.lock().unwrap().push(Fault { of, path_holds: path_holds.to_string(), left: times });
    }

    /// Everything works again.
    pub fn clear(&self) {
        self.0.lock().unwrap().clear();
    }

    fn check(&self, of: Faulted, path: &Path) -> io::Result<()> {
        let path = path.to_string_lossy();
        let mut faults = self.0.lock().unwrap();
        match faults.iter_mut().find(|f| f.of == of && f.left > 0 && path.contains(&f.path_holds)) {
            Some(fault) => {
                fault.left -= 1;
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "Access is denied. (test)"))
            }
            None => Ok(()),
        }
    }
}

/// See the module documentation.
#[derive(Debug)]
pub struct FaultyDisk {
    inner: Disk,
    faults: Faults,
}

impl FaultyDisk {
    /// A disk over `inner`, and the faults to give it.
    pub fn over(inner: Disk) -> (Disk, Faults) {
        let faults = Faults::default();
        (Disk::new(FaultyDisk { inner, faults: faults.clone() }), faults)
    }
}

#[async_trait::async_trait]
impl DiskBackend for FaultyDisk {
    fn kind(&self) -> DiskKind {
        self.inner.0.kind()
    }
    async fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.faults.check(Faulted::Read, path)?;
        self.inner.0.read(path).await
    }
    async fn read_range(&self, path: &Path, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        self.inner.0.read_range(path, offset, len).await
    }
    async fn metadata(&self, path: &Path) -> io::Result<Metadata> {
        self.inner.0.metadata(path).await
    }
    async fn list(&self, dir: &Path) -> io::Result<Vec<Entry>> {
        self.inner.0.list(dir).await
    }
    async fn create_dir(&self, path: &Path) -> io::Result<()> {
        self.inner.0.create_dir(path).await
    }
    async fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        self.inner.0.create_dir_all(path).await
    }
    async fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.inner.0.write(path, bytes).await
    }
    async fn write_private(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.inner.0.write_private(path, bytes).await
    }
    async fn append(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.inner.0.append(path, bytes).await
    }
    async fn write_at(&self, path: &Path, offset: u64, bytes: &[u8]) -> io::Result<()> {
        self.inner.0.write_at(path, offset, bytes).await
    }
    async fn sync_file(&self, path: &Path) -> io::Result<bool> {
        self.faults.check(Faulted::Sync, path)?;
        self.inner.0.sync_file(path).await
    }
    async fn sync_dir(&self, path: &Path) {
        self.inner.0.sync_dir(path).await
    }
    async fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.faults.check(Faulted::Rename, to)?;
        self.inner.0.rename(from, to).await
    }
    async fn copy(&self, from: &Path, to: &Path) -> io::Result<u64> {
        self.inner.0.copy(from, to).await
    }
    async fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.inner.0.remove_file(path).await
    }
    async fn remove_dir_all(&self, path: &Path) -> io::Result<()> {
        self.inner.0.remove_dir_all(path).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TmpName;

    #[tokio::test]
    async fn only_what_is_named_fails_and_only_as_often() {
        let (disk, faults) = FaultyDisk::over(Disk::memory());
        disk.create_dir_all("/d").await.unwrap();
        faults.fail(Faulted::Rename, "a.json", 1);
        faults.fail(Faulted::Sync, "/b.", usize::MAX);
        assert!(disk.write_atomic("/d/a.json", b"1", TmpName::Unique).await.is_err());
        assert!(!disk.exists("/d/a.json").await);
        disk.write_atomic("/d/a.json", b"1", TmpName::Unique).await.unwrap();
        disk.write_atomic("/d/b.json", b"1", TmpName::Unique).await.unwrap();
        assert!(disk.write_durable("/d/b.json", b"2").await.is_err());
        assert_eq!(disk.read("/d/b.json").await.unwrap(), b"1");
        faults.clear();
        disk.write_durable("/d/b.json", b"2").await.unwrap();
        assert_eq!(disk.list("/d").await.unwrap().len(), 2, "no temporary is left");
    }
}
