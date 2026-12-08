//! [`BlobStore::read_chunk`]: a picture read a piece at a time, reading only
//! that piece (docs/IMAGES_CONTRACT.md "The binary blob path").

use std::io;
use std::sync::atomic::{AtomicU64, Ordering};

use pimble_host::{DiskBackend, DiskKind, Entry, Metadata};

use super::*;

const MIB: usize = 1024 * 1024;

fn png(len: usize, seed: u8) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend((0..len.saturating_sub(8)).map(|i| (i as u8).wrapping_mul(29).wrapping_add(seed)));
    bytes
}

/// A disk that counts the bytes read from it.
#[derive(Debug)]
struct Counting {
    inner: Disk,
    read: Arc<AtomicU64>,
}

#[async_trait::async_trait]
impl DiskBackend for Counting {
    fn kind(&self) -> DiskKind {
        DiskKind::Other
    }
    async fn read(&self, p: &Path) -> io::Result<Vec<u8>> {
        let bytes = self.inner.read(p).await?;
        self.read.fetch_add(bytes.len() as u64, Ordering::SeqCst);
        Ok(bytes)
    }
    async fn read_range(&self, p: &Path, o: u64, l: usize) -> io::Result<Vec<u8>> {
        let bytes = self.inner.read_range(p, o, l).await?;
        self.read.fetch_add(bytes.len() as u64, Ordering::SeqCst);
        Ok(bytes)
    }
    async fn metadata(&self, p: &Path) -> io::Result<Metadata> {
        self.inner.metadata(p).await
    }
    async fn list(&self, p: &Path) -> io::Result<Vec<Entry>> {
        self.inner.list(p).await
    }
    async fn create_dir(&self, p: &Path) -> io::Result<()> {
        self.inner.create_dir(p).await
    }
    async fn create_dir_all(&self, p: &Path) -> io::Result<()> {
        self.inner.create_dir_all(p).await
    }
    async fn write(&self, p: &Path, b: &[u8]) -> io::Result<()> {
        self.inner.write(p, b).await
    }
    async fn write_private(&self, p: &Path, b: &[u8]) -> io::Result<()> {
        self.inner.write(p, b).await
    }
    async fn append(&self, p: &Path, b: &[u8]) -> io::Result<()> {
        self.inner.append(p, b).await
    }
    async fn write_at(&self, p: &Path, o: u64, b: &[u8]) -> io::Result<()> {
        self.inner.write_at(p, o, b).await
    }
    async fn sync_file(&self, p: &Path) -> io::Result<bool> {
        self.inner.sync_file(p).await
    }
    async fn sync_dir(&self, p: &Path) {
        self.inner.sync_dir(p).await
    }
    async fn rename(&self, f: &Path, t: &Path) -> io::Result<()> {
        self.inner.rename(f, t).await
    }
    async fn copy(&self, f: &Path, t: &Path) -> io::Result<u64> {
        self.inner.copy(f, t).await
    }
    async fn remove_file(&self, p: &Path) -> io::Result<()> {
        self.inner.remove_file(p).await
    }
    async fn remove_dir_all(&self, p: &Path) -> io::Result<()> {
        self.inner.remove_dir_all(p).await
    }
}

/// Blobs on a memory disk, with the count of bytes read from it.
fn counted_store() -> (BlobStore, Arc<AtomicU64>) {
    let read = Arc::new(AtomicU64::new(0));
    let disk = Disk::new(Counting { inner: Disk::memory(), read: Arc::clone(&read) });
    let blobs = BlobStore::new_on(&disk, &Runtime::default(), StoreId::new(), Path::new("/store.pimble"));
    (blobs, read)
}

/// Every chunk of `id`, in order, `max` at a time.
async fn read_all(blobs: &BlobStore, id: BlobId, max: usize) -> (ImageMime, Vec<u8>) {
    let first = blobs.read_chunk(id, 0, max).await.unwrap().expect("held");
    let mut bytes = first.bytes;
    while (bytes.len() as u64) < first.total {
        let next = blobs.read_chunk(id, bytes.len() as u64, max).await.unwrap().expect("held");
        assert_eq!(next.offset, bytes.len() as u64);
        bytes.extend_from_slice(&next.bytes);
    }
    (first.mime, bytes)
}

#[tokio::test]
async fn a_picture_read_in_chunks_is_the_picture() {
    let (blobs, _) = counted_store();
    let image = png(3 * MIB + 12_345, 4);
    let id = blobs.put("image/png", image.clone()).await.unwrap();
    let (mime, bytes) = read_all(&blobs, id, MIB).await;
    assert_eq!(mime, ImageMime::Png);
    assert!(bytes == image, "the chunks put together are the image");

    // One chunk for a picture that fits it, and the type and length with it.
    let small = png(5000, 5);
    let id = blobs.put("image/png", small.clone()).await.unwrap();
    let chunk = blobs.read_chunk(id, 0, MIB).await.unwrap().unwrap();
    assert_eq!((chunk.total, chunk.offset, chunk.bytes), (5000, 0, small));
}

#[tokio::test]
async fn a_chunk_reads_its_range_and_the_first_one_checks_the_whole_file_once() {
    let (blobs, read) = counted_store();
    let total = 8 * MIB;
    let id = blobs.put("image/png", png(total, 6)).await.unwrap();
    let header = 128u64; // what `Header::read_from` reads at most

    // A later chunk: the header and that chunk, never the file.
    read.store(0, Ordering::SeqCst);
    let chunk = blobs.read_chunk(id, 5 * MIB as u64, MIB).await.unwrap().unwrap();
    assert_eq!(chunk.bytes.len(), MIB);
    let later = read.load(Ordering::SeqCst);
    assert!(later <= MIB as u64 + header, "a later chunk read {later} bytes");

    // The first: the header, the chunk, and the file once to hash it.
    read.store(0, Ordering::SeqCst);
    blobs.read_chunk(id, 0, MIB).await.unwrap().unwrap();
    let first = read.load(Ordering::SeqCst);
    assert!(first <= (total + MIB) as u64 + header, "the first chunk read {first} bytes");

    // A whole fetch reads the file about twice, not once per chunk.
    read.store(0, Ordering::SeqCst);
    read_all(&blobs, id, MIB).await;
    let whole = read.load(Ordering::SeqCst);
    assert!(whole <= (2 * total + MIB) as u64 + 8 * header, "a whole fetch read {whole} bytes");
}

#[tokio::test]
async fn a_file_that_fails_its_hash_is_absent_at_its_first_chunk() {
    let (blobs, _) = counted_store();
    let id = blobs.put("image/png", png(3 * MIB, 7)).await.unwrap();
    let path = blobs.path(id);
    let mut file = blobs.disk.read(&path).await.unwrap();
    let last = file.len() - 1;
    file[last] ^= 1;
    blobs.disk.write(&path, &file).await.unwrap();
    assert_eq!(blobs.read_chunk(id, 0, MIB).await.unwrap(), None, "a large one, hashed in pieces");

    let small = blobs.put("image/png", png(4000, 8)).await.unwrap();
    let path = blobs.path(small);
    let mut file = blobs.disk.read(&path).await.unwrap();
    let last = file.len() - 1;
    file[last] ^= 1;
    blobs.disk.write(&path, &file).await.unwrap();
    assert_eq!(blobs.read_chunk(small, 0, MIB).await.unwrap(), None, "one that fits a chunk");

    // Cut short, or never put: not held.
    blobs.disk.write(&path, &file[..file.len() / 2]).await.unwrap();
    assert_eq!(blobs.read_chunk(small, 0, MIB).await.unwrap(), None);
    assert_eq!(blobs.read_chunk(BlobId::new(), 0, MIB).await.unwrap(), None);
}

#[tokio::test]
async fn an_offset_past_the_end_is_refused_with_a_sentence() {
    let (blobs, _) = counted_store();
    let id = blobs.put("image/png", png(4000, 9)).await.unwrap();
    let err = blobs.read_chunk(id, 4000, MIB).await.unwrap_err().to_string();
    assert!(err.contains("This picture is 4000 bytes long; there is nothing at byte 4000."), "{err}");
}
