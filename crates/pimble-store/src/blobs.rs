//! A plain store's pictures: immutable blobs beside its documents
//! (docs/IMAGES_CONTRACT.md "On disk").
//!
//! ```text
//! <store>/blobs/<blob id>         a blob: header, then the image's bytes
//! <store>/blobs/.<blob id>.part   one being written (an upload in progress)
//! ```
//!
//! The header is the magic `PIMG`, a version byte, the MIME type (a length
//! byte and that many bytes), the image's length (`u64`, little-endian) and
//! its SHA-256. A blob is written under its `.part` name and renamed, so a
//! file named by an id is whole or absent. Every read checks the header and
//! that the file is as long as the header says; the hash is checked by every
//! read of the whole blob ([`BlobStore::get`]) and, for a picture fetched in
//! chunks ([`BlobStore::read_chunk`]), once per fetch, by the read at offset
//! 0, which hashes the whole file before it answers. A file that fails is an
//! absent blob and a line in the log.
//!
//! A blob is never changed and never deleted while its store exists: undo,
//! history and "Put Back" can bring a reference back. What a store's text
//! names is read from the text (`NodeDoc::blob_refs`), never from here.
//!
//! Every operation works on the directory alone, so a [`BlobStore`] is a
//! cheap handle a caller clones out from under the store manager's lock and
//! does its reading and writing without holding up anyone else.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use pimble_core::{BlobId, ImageMime, StoreId, IMAGE_TOO_LARGE, MAX_IMAGE_BYTES, NOT_AN_IMAGE};
use pimble_host::{Disk, Runtime};
use sha2::{Digest, Sha256};
use tracing::{debug, warn};

use crate::error::{Result, StoreError};

const MAGIC: &[u8; 4] = b"PIMG";
const VERSION: u8 = 1;
const HASH_LEN: usize = 32;
const PART_SUFFIX: &str = ".part";

/// How long an upload may sit untouched before the next upload clears it
/// away. A 20 MiB picture is a handful of chunks sent one after another, so
/// an hour-old part belongs to a client that went away.
const STALE_UPLOAD: Duration = Duration::from_secs(60 * 60);

/// What a person is told when a picture with no bytes is put.
pub const EMPTY_IMAGE: &str = "A picture cannot be empty.";

/// A picture read from a store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blob {
    pub mime: ImageMime,
    pub bytes: Vec<u8>,
}

/// Part of a picture read from a store ([`BlobStore::read_chunk`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobChunk {
    pub mime: ImageMime,
    /// The whole image's length.
    pub total: u64,
    /// Where `bytes` starts in the image.
    pub offset: u64,
    pub bytes: Vec<u8>,
}

/// How much of a blob file is read and hashed at once while it is checked:
/// a 20 MiB picture is never held whole to check it.
const HASH_PIECE: usize = 1024 * 1024;

/// Where an upload stands after one of its chunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlobUpload {
    /// The blob's id: minted with the first chunk, named by every later one.
    pub id: BlobId,
    /// How many of the image's bytes the store holds so far.
    pub received: u64,
    /// Whether that was the last chunk: the blob is in place and readable.
    pub complete: bool,
}

/// One store's blobs. See the module documentation.
#[derive(Debug, Clone)]
pub struct BlobStore {
    store_id: StoreId,
    dir: PathBuf,
    /// The disk the store is on.
    disk: Disk,
    /// Where hashing runs (a heavy job) and what the wall clock says.
    runtime: Runtime,
    /// Held while a part file is appended to or finished, so two chunks of
    /// one upload arriving together cannot interleave.
    writing: Arc<tokio::sync::Mutex<()>>,
}

/// The fixed fields of a blob file's header.
struct Header {
    mime: ImageMime,
    len: u64,
    hash: [u8; HASH_LEN],
}

impl Header {
    fn size(mime: ImageMime) -> usize {
        MAGIC.len() + 1 + 1 + mime.as_str().len() + 8 + HASH_LEN
    }

    fn encode(&self) -> Vec<u8> {
        let mime = self.mime.as_str().as_bytes();
        let mut out = Vec::with_capacity(Self::size(self.mime));
        out.extend_from_slice(MAGIC);
        out.push(VERSION);
        out.push(mime.len() as u8);
        out.extend_from_slice(mime);
        out.extend_from_slice(&self.len.to_le_bytes());
        out.extend_from_slice(&self.hash);
        out
    }

    /// The header at the start of `bytes` and where the image begins; `None`
    /// for anything this version did not write.
    fn decode(bytes: &[u8]) -> Option<(Self, usize)> {
        let rest = bytes.strip_prefix(MAGIC)?;
        let (&version, rest) = rest.split_first()?;
        if version != VERSION {
            return None;
        }
        let (&mime_len, rest) = rest.split_first()?;
        let mime = rest.get(..mime_len as usize)?;
        let mime = ImageMime::parse(std::str::from_utf8(mime).ok()?)?;
        let rest = &rest[mime_len as usize..];
        let len = u64::from_le_bytes(rest.get(..8)?.try_into().ok()?);
        let hash: [u8; HASH_LEN] = rest.get(8..8 + HASH_LEN)?.try_into().ok()?;
        Some((Self { mime, len, hash }, Self::size(mime)))
    }

    /// The header of the file at `path`, without reading the image, with
    /// the file's length.
    async fn read_from(disk: &Disk, path: &Path) -> Option<(Self, u64)> {
        let len = disk.metadata(path).await.ok()?.len;
        // Longer than any header: the longest accepted MIME type is ten bytes.
        let head = disk.read_range(path, 0, len.min(128) as usize).await.ok()?;
        Self::decode(&head).map(|(header, _)| (header, len))
    }
}

fn refused(sentence: &str) -> StoreError {
    StoreError::BlobRefused(sentence.to_string())
}

/// The accepted type `mime` names, when an image of `len` bytes may be kept.
fn admit(mime: &str, len: u64) -> Result<ImageMime> {
    let mime = ImageMime::parse(mime).ok_or_else(|| refused(NOT_AN_IMAGE))?;
    if len > MAX_IMAGE_BYTES {
        return Err(refused(IMAGE_TOO_LARGE));
    }
    if len == 0 {
        return Err(refused(EMPTY_IMAGE));
    }
    Ok(mime)
}

/// The bytes must be what the type says: a cheap look at the first bytes,
/// which is what stops a script named `image/png` from being kept and served.
fn check_magic(mime: ImageMime, bytes: &[u8]) -> Result<()> {
    if ImageMime::sniff(bytes) == Some(mime) {
        Ok(())
    } else {
        Err(refused(NOT_AN_IMAGE))
    }
}

impl BlobStore {
    const DIR: &'static str = "blobs";

    /// The blobs of the store at `store_path`. Creates nothing: the directory
    /// appears with the first blob.
    pub fn new(store_id: StoreId, store_path: &Path) -> Self {
        Self::new_on(&Disk::default(), &Runtime::default(), store_id, store_path)
    }

    /// [`BlobStore::new`] on `disk`, hashing on `runtime`'s heavy jobs.
    pub fn new_on(disk: &Disk, runtime: &Runtime, store_id: StoreId, store_path: &Path) -> Self {
        Self { store_id, dir: store_path.join(Self::DIR), disk: disk.clone(), runtime: runtime.clone(), writing: Arc::new(tokio::sync::Mutex::new(())) }
    }

    fn path(&self, id: BlobId) -> PathBuf {
        self.dir.join(id.to_string())
    }

    fn part_path(&self, id: BlobId) -> PathBuf {
        self.dir.join(format!(".{id}{PART_SUFFIX}"))
    }

    /// The SHA-256 of `bytes`, off the async threads: hashing twenty
    /// megabytes is not something to do between two awaits.
    async fn digest(&self, bytes: Arc<Vec<u8>>) -> Result<[u8; HASH_LEN]> {
        self.runtime
            .run_heavy(move || -> [u8; HASH_LEN] { Sha256::digest(bytes.as_slice()).into() })
            .await
            .map_err(|e| StoreError::Io(std::io::Error::other(e)))
    }

    /// Keep `bytes` as a new blob and return its id. Refused, with a sentence
    /// a person can read, for a type outside [`ImageMime::ALL`], for bytes
    /// that are not that type, and for more than [`MAX_IMAGE_BYTES`].
    pub async fn put(&self, mime: &str, bytes: Vec<u8>) -> Result<BlobId> {
        let mime = admit(mime, bytes.len() as u64)?;
        check_magic(mime, &bytes)?;
        let id = BlobId::new();
        self.write_whole(id, mime, bytes).await?;
        Ok(id)
    }

    /// Keep `bytes` under an id minted somewhere else (a replica copying a
    /// blob from its remote). `Ok(false)` when the store already holds that
    /// blob with the same bytes, which changes nothing; an error when it
    /// holds different bytes under the id, since a blob is immutable. A file
    /// that fails its own check is absent, and is replaced.
    pub async fn put_as(&self, id: BlobId, mime: &str, bytes: Vec<u8>) -> Result<bool> {
        let mime = admit(mime, bytes.len() as u64)?;
        check_magic(mime, &bytes)?;
        if let Some(held) = self.read(id).await {
            if held.bytes == bytes {
                return Ok(false);
            }
            return Err(StoreError::InvalidOperation(format!(
                "Blob {id} is already in store {} with different contents.",
                self.store_id
            )));
        }
        self.write_whole(id, mime, bytes).await?;
        Ok(true)
    }

    /// The blob `id`, or `None` when the store does not hold it whole: no
    /// file, or one whose length or hash is not what its header says (logged).
    pub async fn get(&self, id: BlobId) -> Result<Option<Blob>> {
        Ok(self.read(id).await)
    }

    /// At most `max` bytes of the blob `id` from `offset`, reading only those
    /// bytes and the header (docs/IMAGES_CONTRACT.md "The binary blob path").
    /// `None` when the store does not hold it whole, as [`BlobStore::get`].
    /// An offset at or past the end is refused with a sentence.
    ///
    /// What is checked: every read, the header and that the file is as long
    /// as it says; the read at offset 0, also the hash of the whole image,
    /// hashed in pieces before it answers (a file that fails is absent, and
    /// a line in the log). A read at a later offset does not hash again,
    /// which would hash a 20 MiB picture once per chunk. Its bytes are still
    /// the bytes that hashed: a fetch starts at offset 0 and continues where
    /// the last chunk stopped (`PimbleClient::get_blob`, and the JSON
    /// `getBlob` read the same way), and a blob's file never changes once it
    /// is named (written under `.part` and renamed). Only a caller that
    /// starts past 0 gets bytes checked for their length alone.
    pub async fn read_chunk(&self, id: BlobId, offset: u64, max: usize) -> Result<Option<BlobChunk>> {
        let Some(header) = self.holds(id).await else { return Ok(None) };
        if offset >= header.len {
            return Err(StoreError::InvalidOperation(format!(
                "This picture is {} bytes long; there is nothing at byte {}.",
                header.len, offset
            )));
        }
        let path = self.path(id);
        let start = Header::size(header.mime) as u64;
        let len = (header.len - offset).min(max.max(1) as u64) as usize;
        let mut bytes = match self.disk.read_range(&path, start + offset, len).await {
            Ok(bytes) if bytes.len() == len => bytes,
            Ok(_) => {
                warn!("Store {}: blob {} is shorter than its header says; treating it as absent", self.store_id, id);
                return Ok(None);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                warn!("Store {}: blob {} cannot be read: {}", self.store_id, id, e);
                return Ok(None);
            }
        };
        if offset == 0 {
            // The whole image in this chunk is hashed from what was read;
            // a larger one is read again, a piece at a time, to hash it.
            let matches = if len as u64 == header.len {
                let shared = Arc::new(bytes);
                let matches = self.digest(Arc::clone(&shared)).await? == header.hash;
                bytes = Arc::try_unwrap(shared).unwrap_or_else(|shared| shared.as_ref().clone());
                matches
            } else {
                self.matches_hash(&path, start, &header).await
            };
            if !matches {
                warn!("Store {}: blob {} does not match its own hash; treating it as absent", self.store_id, id);
                return Ok(None);
            }
        }
        Ok(Some(BlobChunk { mime: header.mime, total: header.len, offset, bytes }))
    }

    /// Whether the image in the file at `path` (from `start`) hashes to what
    /// `header` says, read [`HASH_PIECE`] at a time and hashed off the async
    /// threads.
    async fn matches_hash(&self, path: &Path, start: u64, header: &Header) -> bool {
        let mut hasher = Sha256::new();
        let mut at = 0u64;
        while at < header.len {
            let n = (header.len - at).min(HASH_PIECE as u64) as usize;
            let piece = match self.disk.read_range(path, start + at, n).await {
                Ok(piece) if piece.len() == n => piece,
                _ => return false,
            };
            hasher = match self
                .runtime
                .run_heavy(move || {
                    hasher.update(&piece);
                    hasher
                })
                .await
            {
                Ok(hasher) => hasher,
                Err(_) => return false,
            };
            at += n as u64;
        }
        let hash: [u8; HASH_LEN] = hasher.finalize().into();
        hash == header.hash
    }

    /// Whether the store holds `id`: a file whose header reads and whose
    /// length is what the header says. The hash is left to the read.
    pub async fn has(&self, id: BlobId) -> bool {
        self.holds(id).await.is_some()
    }

    /// The length of each of `ids` the store holds whole (from its header).
    pub async fn sizes(&self, ids: &[BlobId]) -> std::collections::HashMap<BlobId, u64> {
        let mut sizes = std::collections::HashMap::new();
        for &id in ids {
            if let Some(header) = self.holds(id).await {
                sizes.insert(id, header.len);
            }
        }
        sizes
    }

    /// Which of `ids` the store lacks, in the order given.
    pub async fn missing(&self, ids: &[BlobId]) -> Vec<BlobId> {
        let mut missing = Vec::new();
        for &id in ids {
            if self.holds(id).await.is_none() {
                missing.push(id);
            }
        }
        missing
    }

    /// One chunk of a picture too large for one message. The first chunk
    /// (`upload: None`, `offset` 0) starts an upload and answers with the id
    /// the blob will have; each later chunk names that id and the offset it
    /// continues from, which must be exactly what the store holds so far. The
    /// chunk that brings the bytes to `total` finishes it: the whole image is
    /// checked against its type, hashed and renamed into place. Until then
    /// nothing is readable under the id, and an upload that is never finished
    /// leaves only a part file, removed when the store next opens.
    pub async fn upload_chunk(&self, upload: Option<BlobId>, mime: &str, total: u64, offset: u64, bytes: Vec<u8>) -> Result<BlobUpload> {
        self.upload_chunk_as(upload, None, mime, total, offset, bytes).await
    }

    /// [`BlobStore::upload_chunk`], with the first chunk naming the id the
    /// blob will have (`copy_of`: a replica copying a blob minted
    /// elsewhere, docs/IMAGES_CONTRACT.md "Replication"). A blob the store
    /// already holds under that id is answered as complete at once and
    /// nothing is written: a blob is immutable, so a second copy can only be
    /// the same picture.
    pub async fn upload_chunk_as(
        &self,
        upload: Option<BlobId>,
        copy_of: Option<BlobId>,
        mime: &str,
        total: u64,
        offset: u64,
        bytes: Vec<u8>,
    ) -> Result<BlobUpload> {
        let mime = admit(mime, total)?;
        if bytes.is_empty() {
            return Err(StoreError::InvalidOperation("A chunk of a picture cannot be empty.".into()));
        }
        if offset.checked_add(bytes.len() as u64).is_none_or(|end| end > total) {
            return Err(StoreError::InvalidOperation("A chunk of a picture runs past the length it was given.".into()));
        }
        if upload.is_none() {
            if let Some(id) = copy_of {
                if self.has(id).await {
                    return Ok(BlobUpload { id, received: total, complete: true });
                }
            }
        }
        self.write_chunk(upload, copy_of, mime, total, offset, bytes).await
    }

    /// Remove what unfinished uploads left behind. Run when a store opens:
    /// nothing can be mid-upload then.
    pub async fn sweep_partial(&self) -> Result<usize> {
        self.remove_parts(None).await
    }

    // ── The halves ───────────────────────────────────────────────────────

    /// The header of `id`'s file when the store holds it whole: a header
    /// that reads and a length that is what the header says.
    async fn holds(&self, id: BlobId) -> Option<Header> {
        let (header, len) = Header::read_from(&self.disk, &self.path(id)).await?;
        (len == Header::size(header.mime) as u64 + header.len).then_some(header)
    }

    async fn read(&self, id: BlobId) -> Option<Blob> {
        let path = self.path(id);
        let file = match self.disk.read(&path).await {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(e) => {
                warn!("Store {}: blob {} cannot be read: {}", self.store_id, id, e);
                return None;
            }
        };
        let Some((header, start)) = Header::decode(&file) else {
            warn!("Store {}: blob {} has no header this version reads; treating it as absent", self.store_id, id);
            return None;
        };
        let file = Arc::new(file);
        let bytes_len = (file.len() - start) as u64;
        let hash = {
            let file = Arc::clone(&file);
            self.runtime.run_heavy(move || -> [u8; HASH_LEN] { Sha256::digest(&file[start..]).into() }).await.ok()?
        };
        if bytes_len != header.len || hash != header.hash {
            warn!("Store {}: blob {} does not match its own hash; treating it as absent", self.store_id, id);
            return None;
        }
        Some(Blob { mime: header.mime, bytes: file[start..].to_vec() })
    }

    /// Write a whole blob: the part file, synced, then renamed into place.
    async fn write_whole(&self, id: BlobId, mime: ImageMime, bytes: Vec<u8>) -> Result<()> {
        self.disk.create_dir_all(&self.dir).await?;
        let bytes = Arc::new(bytes);
        let header = Header { mime, len: bytes.len() as u64, hash: self.digest(Arc::clone(&bytes)).await? };
        let part = self.part_path(id);
        let written = async {
            let mut file = header.encode();
            file.extend_from_slice(&bytes);
            self.disk.write(&part, &file).await?;
            self.disk.sync_file(&part).await?;
            self.disk.rename(&part, self.path(id)).await
        }
        .await;
        if written.is_err() {
            let _ = self.disk.remove_file(&part).await;
        }
        Ok(written?)
    }

    async fn write_chunk(&self, upload: Option<BlobId>, copy_of: Option<BlobId>, mime: ImageMime, total: u64, offset: u64, bytes: Vec<u8>) -> Result<BlobUpload> {
        let _writing = self.writing.lock().await;
        let out_of_step = || StoreError::InvalidOperation("This picture's upload is out of step; start it again.".into());
        let head = Header::size(mime) as u64;

        let id = match upload {
            None => {
                if offset != 0 {
                    return Err(out_of_step());
                }
                // Enough of the file to tell: refuse the wrong thing now
                // rather than after twenty megabytes of it.
                if bytes.len() as u64 == total || bytes.len() >= 4096 {
                    check_magic(mime, &bytes)?;
                }
                self.disk.create_dir_all(&self.dir).await?;
                self.remove_parts(Some(STALE_UPLOAD)).await?;
                let id = copy_of.unwrap_or_else(BlobId::new);
                // The hash is not known until the last byte: zeros until then.
                let header = Header { mime, len: total, hash: [0; HASH_LEN] };
                self.disk.write(self.part_path(id), header.encode()).await?;
                id
            }
            Some(id) => id,
        };

        let part = self.part_path(id);
        let appended = async {
            // An upload that is not there (never started, swept, finished)
            // and one continued under another type or length are the same
            // mistake to the caller.
            let (header, len) = Header::read_from(&self.disk, &part).await.ok_or_else(out_of_step)?;
            if header.mime != mime || header.len != total {
                return Err(out_of_step());
            }
            if len != head + offset {
                return Err(out_of_step());
            }
            self.disk.append(&part, &bytes).await?;
            let received = offset + bytes.len() as u64;
            if received < total {
                return Ok(received);
            }

            // The last chunk: check the whole image, write its hash into the
            // header, and only then give the file its name.
            let image = Arc::new(self.disk.read_range(&part, head, total as usize).await?);
            check_magic(mime, &image)?;
            let hash = self.digest(image).await?;
            self.disk.write_at(&part, head - HASH_LEN as u64, hash).await?;
            self.disk.sync_file(&part).await?;
            self.disk.rename(&part, self.path(id)).await?;
            Ok(received)
        }
        .await;

        match appended {
            Ok(received) => Ok(BlobUpload { id, received, complete: received == total }),
            Err(e) => {
                // A refused or broken upload leaves nothing; an out-of-step
                // chunk leaves the upload it was not part of alone.
                if upload.is_none() || matches!(e, StoreError::BlobRefused(_) | StoreError::Io(_)) {
                    let _ = self.disk.remove_file(&part).await;
                }
                Err(e)
            }
        }
    }

    /// Remove part files: all of them, or those untouched for `older_than`.
    async fn remove_parts(&self, older_than: Option<Duration>) -> Result<usize> {
        let entries = match self.disk.list(&self.dir).await {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e.into()),
        };
        // Read only when an age is asked about: the wall clock is the
        // runtime's (std's panics in the browser's worker).
        let now = older_than.map(|_| self.runtime.wall()).unwrap_or(SystemTime::UNIX_EPOCH);
        let mut removed = 0;
        for entry in entries {
            if !entry.path.file_name().is_some_and(|name| name.to_string_lossy().ends_with(PART_SUFFIX)) {
                continue;
            }
            if let Some(age) = older_than {
                let modified = self.disk.metadata(&entry.path).await.ok().and_then(|meta| meta.modified).unwrap_or(now);
                if now.duration_since(modified).unwrap_or_default() < age {
                    continue;
                }
            }
            if self.disk.remove_file(&entry.path).await.is_ok() {
                removed += 1;
            }
        }
        if removed > 0 {
            debug!("Store {}: removed {} unfinished picture upload(s)", self.store_id, removed);
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod chunk_tests;
#[cfg(test)]
mod tests;
