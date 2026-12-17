//! The desktop's disk: the machine's filesystem through `tokio::fs`. Every
//! operation is the call the server made directly before the seam existed,
//! so the files, their names and what is synced when are unchanged.
//!
//! On Windows, reading, writing and replacing a file wait out another
//! program that has it open for a moment ([`super::held`]).

use std::io;
use std::path::{Path, PathBuf};

use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use super::held::{patiently, Held};
use super::{DiskBackend, DiskKind, Entry, Metadata};

/// See the module documentation.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeDisk;

/// Do `op` on `path` off the runtime's threads, waiting out a held file.
async fn on_file<T: Send + 'static>(held: Held, path: &Path, op: impl Fn(&Path) -> io::Result<T> + Send + 'static) -> io::Result<T> {
    let path: PathBuf = path.to_path_buf();
    tokio::task::spawn_blocking(move || patiently(held, &path, || op(&path))).await.map_err(io::Error::other)?
}

/// Open a file as `options` say, to do what `held` says with it.
async fn open(held: Held, path: &Path, options: std::fs::OpenOptions) -> io::Result<fs::File> {
    on_file(held, path, move |path| options.open(path)).await.map(fs::File::from_std)
}

/// How a file is opened to be synced. Windows syncs (`FlushFileBuffers`) only
/// through a handle that may write, and answers "Access is denied" to any
/// other; elsewhere any handle does, and one that only reads also syncs a
/// file this user may not write.
fn open_to_sync(path: &Path) -> io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    if cfg!(windows) {
        options.write(true);
    } else {
        options.read(true);
    }
    options.open(path)
}

#[async_trait::async_trait]
impl DiskBackend for NativeDisk {
    fn kind(&self) -> DiskKind {
        DiskKind::Native
    }

    async fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        on_file(Held::Reading, path, |path| std::fs::read(path)).await
    }

    async fn read_range(&self, path: &Path, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        let mut file = open(Held::Reading, path, options).await?;
        file.seek(io::SeekFrom::Start(offset)).await?;
        let mut buf = vec![0u8; len];
        file.read_exact(&mut buf).await?;
        Ok(buf)
    }

    async fn metadata(&self, path: &Path) -> io::Result<Metadata> {
        let meta = fs::metadata(path).await?;
        Ok(Metadata { len: meta.len(), is_dir: meta.is_dir(), modified: meta.modified().ok() })
    }

    async fn list(&self, dir: &Path) -> io::Result<Vec<Entry>> {
        let mut entries = fs::read_dir(dir).await?;
        let mut out = Vec::new();
        while let Some(entry) = entries.next_entry().await? {
            let is_dir = entry.file_type().await.map(|t| t.is_dir()).unwrap_or(false);
            out.push(Entry { path: entry.path(), is_dir });
        }
        Ok(out)
    }

    async fn create_dir(&self, path: &Path) -> io::Result<()> {
        fs::create_dir(path).await
    }

    async fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        fs::create_dir_all(path).await
    }

    async fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let bytes = bytes.to_vec();
        on_file(Held::Writing, path, move |path| std::fs::write(path, &bytes)).await
    }

    async fn write_private(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        // On unix, the mode the file is *created* with (honored only when
        // `O_CREAT` creates it), so it is never briefly readable by others.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = open(Held::Writing, path, options).await?;
        file.write_all(bytes).await?;
        file.flush().await?;
        drop(file);
        // And again after writing: `open()`'s mode does not apply to a file
        // it reuses (a stale one with wider permissions).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).await?;
        }
        Ok(())
    }

    async fn append(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        let mut file = open(Held::Writing, path, options).await?;
        file.write_all(bytes).await?;
        file.flush().await
    }

    async fn write_at(&self, path: &Path, offset: u64, bytes: &[u8]) -> io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true);
        let mut file = open(Held::Writing, path, options).await?;
        file.seek(io::SeekFrom::Start(offset)).await?;
        file.write_all(bytes).await?;
        file.flush().await
    }

    async fn sync_file(&self, path: &Path) -> io::Result<bool> {
        let synced = on_file(Held::Writing, path, |path| open_to_sync(path)?.sync_all()).await;
        match synced {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    async fn sync_dir(&self, path: &Path) {
        if let Ok(dir) = fs::File::open(path).await {
            let _ = dir.sync_all().await;
        }
    }

    async fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        // The file replaced is the one that may be held.
        let from = from.to_path_buf();
        on_file(Held::Replacing, to, move |to| std::fs::rename(&from, to)).await
    }

    async fn copy(&self, from: &Path, to: &Path) -> io::Result<u64> {
        fs::copy(from, to).await
    }

    async fn remove_file(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path).await
    }

    async fn remove_dir_all(&self, path: &Path) -> io::Result<()> {
        fs::remove_dir_all(path).await
    }
}

#[cfg(test)]
#[path = "native_tests.rs"]
mod tests;
