//! Pictures (docs/IMAGES_CONTRACT.md "Replication"): sealed in chunks,
//! opened only whole.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use pimble_core::{BlobId, StoreId};
use pimble_crypto::{Blob, KeyId, SymmetricKey, WrappedDek, blob_aad, dek_aad, unwrap_dek, wrap_dek};

use super::{decode_blob, fetched_entries, ScopeKeys, Unopened};
use crate::{VaultDocId, VaultDocKeys, VaultFetchResponse};

// ── Pictures (docs/IMAGES_CONTRACT.md "Replication") ─────────────────────────

/// How much of a picture one entry of its document carries, before
/// encryption: under the vault's 4 MiB per blob and the links' 3 MiB catch-up
/// size, with room for the header and the cipher's overhead.
pub const PICTURE_CHUNK: usize = 2 * 1024 * 1024;

const PICTURE_MAGIC: &[u8; 4] = b"PBLC";
const PICTURE_VERSION: u8 = 1;

/// One entry of a picture's document, decrypted: which picture it is part
/// of (its type and whole length) and where its bytes go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PictureChunk {
    pub mime: String,
    pub total: u64,
    pub offset: u64,
    pub bytes: Vec<u8>,
}

impl PictureChunk {
    pub fn encode(&self) -> Vec<u8> {
        let mime = self.mime.as_bytes();
        let mut out = Vec::with_capacity(4 + 1 + 1 + mime.len() + 16 + self.bytes.len());
        out.extend_from_slice(PICTURE_MAGIC);
        out.push(PICTURE_VERSION);
        out.push(mime.len().min(255) as u8);
        out.extend_from_slice(&mime[..mime.len().min(255)]);
        out.extend_from_slice(&self.total.to_le_bytes());
        out.extend_from_slice(&self.offset.to_le_bytes());
        out.extend_from_slice(&self.bytes);
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 6 || &bytes[..4] != PICTURE_MAGIC || bytes[4] != PICTURE_VERSION {
            return None;
        }
        let mime_len = bytes[5] as usize;
        let rest = bytes.get(6..)?;
        let mime = std::str::from_utf8(rest.get(..mime_len)?).ok()?.to_string();
        let rest = rest.get(mime_len..)?;
        let total = u64::from_le_bytes(rest.get(..8)?.try_into().ok()?);
        let offset = u64::from_le_bytes(rest.get(8..16)?.try_into().ok()?);
        Some(Self { mime, total, offset, bytes: rest.get(16..)?.to_vec() })
    }
}

/// A picture as the entries of its document, in order.
pub fn picture_chunks(mime: &str, bytes: &[u8]) -> Vec<PictureChunk> {
    let total = bytes.len() as u64;
    if bytes.is_empty() {
        return vec![PictureChunk { mime: mime.to_string(), total, offset: 0, bytes: Vec::new() }];
    }
    bytes
        .chunks(PICTURE_CHUNK)
        .scan(0u64, |offset, chunk| {
            let at = *offset;
            *offset += chunk.len() as u64;
            Some(PictureChunk { mime: mime.to_string(), total, offset: at, bytes: chunk.to_vec() })
        })
        .collect()
}

fn picture_doc(blob: BlobId) -> String {
    VaultDocId::Blob(blob).as_str()
}

/// Encrypt one entry of a picture's document under its data key.
pub fn seal_picture(store_id: StoreId, blob: BlobId, dek_id: KeyId, dek: &SymmetricKey, chunk: &PictureChunk) -> String {
    let aad = blob_aad(&store_id.to_string(), &picture_doc(blob));
    URL_SAFE_NO_PAD.encode(Blob::encrypt(dek, dek_id, &aad, &chunk.encode()))
}

/// A fresh data key for a picture, wrapped under every scope key in
/// `scope_key_ids` that is held. `None` when none is.
pub fn new_picture_key(store_id: StoreId, blob: BlobId, scope_key_ids: &[KeyId], scope: &impl ScopeKeys) -> Option<(KeyId, SymmetricKey, VaultDocKeys)> {
    let dek = SymmetricKey::generate();
    let dek_id = KeyId::new_v4();
    let aad = dek_aad(&store_id.to_string(), &picture_doc(blob));
    let mut wraps: Vec<WrappedDek> = Vec::new();
    for scope_key_id in scope_key_ids {
        if wraps.iter().any(|w| w.scope_key_id == *scope_key_id) {
            continue;
        }
        if let Some(scope_key) = scope.scope_key(scope_key_id) {
            wraps.push(wrap_dek(&dek, &scope_key, *scope_key_id, &aad));
        }
    }
    (!wraps.is_empty()).then(|| (dek_id, dek.clone(), VaultDocKeys { dek_id, wraps }))
}

/// A picture's data key, from its wraps and whichever scope key held here
/// opens one of them.
pub fn picture_key(store_id: StoreId, blob: BlobId, keys: &VaultDocKeys, scope: &impl ScopeKeys) -> Option<SymmetricKey> {
    let aad = dek_aad(&store_id.to_string(), &picture_doc(blob));
    keys.wraps.iter().find_map(|wrap| unwrap_dek(wrap, &scope.scope_key(&wrap.scope_key_id)?, &aad).ok())
}

/// Wrap a picture's data key under one more scope key (a share it entered).
pub fn wrap_picture_key(store_id: StoreId, blob: BlobId, dek: &SymmetricKey, scope_key: &SymmetricKey, scope_key_id: KeyId) -> WrappedDek {
    wrap_dek(dek, scope_key, scope_key_id, &dek_aad(&store_id.to_string(), &picture_doc(blob)))
}

/// How many entries a picture of `len` bytes is sent as.
pub fn picture_chunk_count(len: usize) -> u64 {
    len.div_ceil(PICTURE_CHUNK).max(1) as u64
}

/// How far a picture's document has got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PictureProgress {
    /// Every chunk from the first is here: its type and bytes.
    Whole(String, Vec<u8>),
    /// A run from the first chunk that stops short: the type and length it
    /// says the picture has, and how many bytes of it are here. Its sender
    /// finishes it by appending from `have` (`continue_picture`).
    Partial { mime: String, total: u64, have: u64 },
    /// No first chunk opens (nothing sent yet, or nothing readable).
    Nothing,
}

/// Read a picture's document as far as it goes. Entries are taken in order:
/// a chunk that continues a run where it stopped extends it, a first chunk
/// starts the run again (a sender that could not finish started over), and
/// anything else, or anything that does not open, is passed over.
/// `Err(NoKey)` when no wrap opens with a key held here.
pub fn picture_progress(store_id: StoreId, blob: BlobId, fetched: &VaultFetchResponse, scope: &impl ScopeKeys) -> Result<PictureProgress, Unopened> {
    let keys = fetched.keys.as_ref().ok_or(Unopened::NoKey(KeyId::nil()))?;
    let dek = picture_key(store_id, blob, keys, scope).ok_or(Unopened::NoKey(keys.dek_id))?;
    let aad = blob_aad(&store_id.to_string(), &picture_doc(blob));
    let mut run: Option<(String, u64, Vec<u8>)> = None;
    for (_, encoded) in fetched_entries(fetched) {
        let Ok(sealed) = decode_blob(encoded) else { continue };
        let Ok(plain) = Blob::decrypt(&dek, &aad, &sealed) else { continue };
        let Some(chunk) = PictureChunk::decode(&plain) else { continue };
        if chunk.offset == 0 {
            run = Some((chunk.mime, chunk.total, chunk.bytes));
        } else if let Some((mime, total, bytes)) = &mut run {
            if *mime == chunk.mime && *total == chunk.total && bytes.len() as u64 == chunk.offset {
                bytes.extend_from_slice(&chunk.bytes);
            } else {
                continue;
            }
        } else {
            continue;
        }
        if let Some((mime, total, bytes)) = &run {
            if bytes.len() as u64 == *total {
                return Ok(PictureProgress::Whole(mime.clone(), bytes.clone()));
            }
        }
    }
    Ok(match run {
        Some((mime, total, bytes)) if (bytes.len() as u64) < total => PictureProgress::Partial { mime, total, have: bytes.len() as u64 },
        _ => PictureProgress::Nothing,
    })
}

/// A picture read out of its document's fetch: its type and bytes, once
/// every chunk from the first is here and opens. `Err(NoKey)` when no wrap
/// opens with a key held here; `Ok(None)` while the picture is not whole
/// (its uploader is still sending it, or stopped half way and has not come
/// back to finish it).
pub fn open_picture(store_id: StoreId, blob: BlobId, fetched: &VaultFetchResponse, scope: &impl ScopeKeys) -> Result<Option<(String, Vec<u8>)>, Unopened> {
    Ok(match picture_progress(store_id, blob, fetched, scope)? {
        PictureProgress::Whole(mime, bytes) => Some((mime, bytes)),
        _ => None,
    })
}

/// The chunks a sender holding the whole picture appends to a document that
/// got only part of it: from where its run stopped when the run is this
/// picture's, every chunk again from the first otherwise (which
/// `picture_progress` reads as a fresh start).
pub fn continue_picture(progress: &PictureProgress, mime: &str, bytes: &[u8]) -> Vec<PictureChunk> {
    let from = match progress {
        PictureProgress::Partial { mime: m, total, have } if m == mime && *total == bytes.len() as u64 => *have,
        _ => 0,
    };
    picture_chunks(mime, bytes).into_iter().filter(|chunk| chunk.offset + chunk.bytes.len() as u64 > from).map(|mut chunk| {
        // A chunk that straddles `from` is trimmed to start there.
        if chunk.offset < from {
            let skip = (from - chunk.offset) as usize;
            chunk.bytes.drain(..skip);
            chunk.offset = from;
        }
        chunk
    }).collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    #[test]
    fn a_picture_goes_out_in_chunks_and_comes_back_whole_only_to_a_key_holder() {
        use super::*;
        use crate::VaultEntry;
        let store_id = StoreId::new();
        let blob = BlobId::new();
        let scope_key_id = KeyId::new_v4();
        let mut scope: HashMap<KeyId, SymmetricKey> = HashMap::new();
        scope.insert(scope_key_id, SymmetricKey::generate());
        let bytes: Vec<u8> = (0..(PICTURE_CHUNK * 2 + 17)).map(|i| (i % 251) as u8).collect();
        let chunks = picture_chunks("image/png", &bytes);
        assert_eq!(chunks.len(), 3);
        let (dek_id, dek, keys) = new_picture_key(store_id, blob, &[scope_key_id], &scope).unwrap();
        let sealed: Vec<String> = chunks.iter().map(|c| seal_picture(store_id, blob, dek_id, &dek, c)).collect();
        let fetch = |upto: usize, keys: Option<VaultDocKeys>| VaultFetchResponse {
            snapshot: None,
            snapshot_parts: Vec::new(),
            updates: sealed[..upto].iter().enumerate().map(|(i, blob)| VaultEntry { seq: i as u64 + 1, blob: blob.clone(), part: None }).collect(),
            head: upto as u64,
            snapshot_seq: 0,
            keys,
            more: false,
            format: None,
        };
        assert_eq!(open_picture(store_id, blob, &fetch(2, Some(keys.clone())), &scope), Ok(None), "not whole yet");
        assert_eq!(open_picture(store_id, blob, &fetch(3, Some(keys.clone())), &scope), Ok(Some(("image/png".to_string(), bytes.clone()))));
        let stranger: HashMap<KeyId, SymmetricKey> = HashMap::new();
        assert!(matches!(open_picture(store_id, blob, &fetch(3, Some(keys.clone())), &stranger), Err(Unopened::NoKey(_))));
        // Cut short after the first chunk: partial, and the sender finishes it
        // from where it stopped.
        let partial = picture_progress(store_id, blob, &fetch(1, Some(keys.clone())), &scope).unwrap();
        assert_eq!(partial, PictureProgress::Partial { mime: "image/png".into(), total: bytes.len() as u64, have: PICTURE_CHUNK as u64 });
        let rest = continue_picture(&partial, "image/png", &bytes);
        assert_eq!(rest.iter().map(|c| c.offset).collect::<Vec<_>>(), vec![PICTURE_CHUNK as u64, 2 * PICTURE_CHUNK as u64]);
        let mut resumed = fetch(1, Some(keys.clone()));
        for (i, chunk) in rest.iter().enumerate() {
            resumed.updates.push(VaultEntry { seq: i as u64 + 2, blob: seal_picture(store_id, blob, dek_id, &dek, chunk), part: None });
        }
        assert_eq!(open_picture(store_id, blob, &resumed, &scope).unwrap().map(|(_, b)| b.len()), Some(bytes.len()));
        // A run that cannot be continued (a stray chunk after it) is started
        // over from the first chunk, and that reads whole too.
        let mut restarted = fetch(1, Some(keys.clone()));
        let stray = PictureChunk { mime: "image/png".into(), total: bytes.len() as u64, offset: 5, bytes: vec![1, 2, 3] };
        restarted.updates.push(VaultEntry { seq: 2, blob: seal_picture(store_id, blob, dek_id, &dek, &stray), part: None });
        for (i, chunk) in continue_picture(&PictureProgress::Nothing, "image/png", &bytes).iter().enumerate() {
            restarted.updates.push(VaultEntry { seq: i as u64 + 3, blob: seal_picture(store_id, blob, dek_id, &dek, chunk), part: None });
        }
        assert_eq!(open_picture(store_id, blob, &restarted, &scope).unwrap().map(|(_, b)| b), Some(bytes.clone()));
        assert_eq!(picture_chunk_count(bytes.len()), 3);
        // Another picture's entries do not open as this one's.
        assert_eq!(open_picture(store_id, BlobId::new(), &fetch(3, Some(keys)), &scope).ok().flatten(), None);
    }
}
