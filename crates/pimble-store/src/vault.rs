//! On-disk storage for a store of kind `vault` (docs/CRYPTO_CONTRACT.md
//! "Pimble server, a store of kind `vault`"): a `VaultStore` never holds a
//! [`pimble_crdt::StoreDocument`] or [`pimble_crdt::ContentDoc`] — a vault
//! store's tree and node content are opaque, client-encrypted blobs the
//! server only appends, snapshots and hands back. Layout per document
//! (`doc_id` is [`pimble_rpc`]'s `VaultDocId::as_str()`, a node id or the
//! literal `tree`, though this crate never depends on `pimble-rpc` — it just
//! takes `doc_id` as a `&str`):
//!
//! ```text
//! <store>/vault/{doc_id}/log       # append-only: seq u64 | len u32 | [part] | blob
//! <store>/vault/{doc_id}/snapshot  # seq u64 | blob, or seq u64 | "PP" | count u32 | group (16) | (len u32 | blob)*
//! <store>/vault/{doc_id}/keys.json # the document's wrapped data keys, opaque here
//! <store>/vault/{doc_id}/reports   # each device's sealed state report, opaque here
//! <store>/scopes.json              # the store's published scope sets
//! ```
//!
//! An in-memory index of each log entry's byte offset and length is built at
//! open (and kept current on every append/snapshot), so fetching a range of
//! updates reads exactly those bytes rather than rescanning the file.
//!
//! **Parts** (docs/SYNC_LIMITS_CONTRACT.md): a snapshot or an append too
//! large for one blob arrives as parts, each a blob of its own. They are held
//! aside in memory as they come ([`VaultStore::append_part`],
//! [`VaultStore::snapshot_part`]) and land only when the last one does: an
//! append's parts as consecutive log entries, each record carrying its part
//! (the high bit of `len` says a 24-byte `index u32 | count u32 | group` header
//! follows), written in one write; a snapshot's as one `snapshot` file that
//! replaces the old one atomically, so a half-uploaded snapshot never replaces
//! a whole one. Every limit applies per part. A log whose tail is a group cut
//! short (a crash mid-write) loses that tail at open, as a truncated record
//! does: its sender was never answered and sends it again.
//!
//! Sharing (docs/NODE_DOCUMENT_CONTRACT.md section 5) adds two things the
//! server reads but never interprets as data: a document's data keys
//! (`keys.json`, the `VaultDocKeys` JSON the RPC layer defines, kept as the
//! text it arrived as so this crate needs no crypto types; only its `dek_id`
//! is read out, for `vaultListDocs`) and the scope sets (`scopes.json`: each
//! share's root mapped to the ids of the documents under it, as the owner's
//! devices publish them and as the server extends them when a scoped member
//! creates a document). Both are authorization metadata for the server's own
//! use; neither is ciphertext, and neither says anything about a document's
//! contents.
//!
//! **State reports** (docs/CONVERGENCE_CONTRACT.md section 1): beside a
//! document's log, one slot per device (`reports`, a JSON map of device id to
//! the sealed blob, base64, and when it was stored), overwritten by each new
//! report from that device. What a report says (the state vector the device
//! holds of the document) is sealed under the document's data key like any
//! blob; the server keeps the latest per device and hands them back. Reports
//! live in the document's directory, so they go when the document does.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use pimble_host::{Instant, Runtime};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::{DateTime, Utc};
use pimble_core::{BlobId, NodeId, StoreId, StoreKind, StoreManifest};
use serde::{Deserialize, Serialize};
use pimble_host::{Disk, TmpName};
use tracing::{info, warn};
use uuid::Uuid;

use crate::error::{Result, StoreError};

/// One blob's maximum size, and the maximum a document's log may reach
/// before a snapshot is required (docs/CRYPTO_CONTRACT.md "RPCs"). Guards
/// against runaway growth only: a document that outgrows them must still
/// sync (Joe, 2026-11-18, after a 4.9 MB canvas filled its 64 MiB log and
/// its snapshot was refused at the old 4 MiB, stopping the store's sync).
const MAX_BLOB_BYTES: usize = 256 * 1024 * 1024;
const MAX_LOG_BYTES: u64 = 1024 * 1024 * 1024;

static BLOB_LIMIT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(MAX_BLOB_BYTES);
static LOG_LIMIT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(MAX_LOG_BYTES);

/// Lower the limits for this process, for tests that reach them.
#[doc(hidden)]
pub fn set_limits_for_tests(blob: usize, log: u64) {
    BLOB_LIMIT.store(blob, std::sync::atomic::Ordering::SeqCst);
    LOG_LIMIT.store(log, std::sync::atomic::Ordering::SeqCst);
}

/// The most a state report's blob may be (docs/CONVERGENCE_CONTRACT.md
/// section 1): a report is a state vector, about 20 bytes per client that
/// ever wrote the document, so this is a runaway guard only.
pub const MAX_REPORT_BYTES: usize = 64 * 1024;
/// The most devices a document keeps a report from; past it, the oldest
/// report goes. A device that stopped reporting long ago (a replica removed,
/// a browser cleared) is the one dropped.
pub const MAX_REPORTS_PER_DOC: usize = 32;
/// The longest device id a report may name (a UUID is 36).
pub const MAX_DEVICE_ID_BYTES: usize = 64;

fn blob_limit() -> usize {
    BLOB_LIMIT.load(std::sync::atomic::Ordering::SeqCst)
}

fn log_limit() -> u64 {
    LOG_LIMIT.load(std::sync::atomic::Ordering::SeqCst)
}

/// Write a file atomically: write to a `.tmp` sibling, then rename into
/// place. Mirrors `local::atomic_write` (not reused directly: that function
/// is private to this crate's `local` module).
async fn atomic_write(disk: &Disk, path: &Path, data: impl AsRef<[u8]>) -> std::io::Result<()> {
    disk.write_atomic(path, data, TmpName::Extension).await
}

/// Which part of a blob sealed in parts an entry or a snapshot blob is
/// (`pimble_rpc::VaultPart`, which this crate does not depend on).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PartMeta {
    pub index: u32,
    pub count: u32,
    pub group: Uuid,
}

impl PartMeta {
    const LEN: usize = 4 + 4 + 16;

    fn encode(&self) -> [u8; Self::LEN] {
        let mut out = [0u8; Self::LEN];
        out[0..4].copy_from_slice(&self.index.to_le_bytes());
        out[4..8].copy_from_slice(&self.count.to_le_bytes());
        out[8..24].copy_from_slice(self.group.as_bytes());
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let index = u32::from_le_bytes(bytes.get(0..4)?.try_into().ok()?);
        let count = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?);
        let group = Uuid::from_slice(bytes.get(8..24)?).ok()?;
        Some(Self { index, count, group })
    }
}

/// A log record's `len` with this bit set is followed by a [`PartMeta`].
const PART_FLAG: u32 = 1 << 31;

/// How long the parts of a group may sit unfinished before they are let go.
const PENDING_FOR: Duration = Duration::from_secs(15 * 60);

/// One log entry's location within `log`, without its bytes.
#[derive(Debug, Clone, Copy)]
struct LogEntryMeta {
    seq: u64,
    /// Byte offset of this entry's header (`seq | len`) within the log file.
    offset: u64,
    len: u32,
    part: Option<PartMeta>,
}

impl LogEntryMeta {
    /// The record's header length: `seq | len`, and the part when it has one.
    fn header_len(&self) -> u64 {
        12 + if self.part.is_some() { PartMeta::LEN as u64 } else { 0 }
    }

    fn record(seq: u64, part: Option<PartMeta>, blob: &[u8]) -> Vec<u8> {
        let mut record = Vec::with_capacity(12 + PartMeta::LEN + blob.len());
        record.extend_from_slice(&seq.to_le_bytes());
        let len = blob.len() as u32 | if part.is_some() { PART_FLAG } else { 0 };
        record.extend_from_slice(&len.to_le_bytes());
        if let Some(part) = part {
            record.extend_from_slice(&part.encode());
        }
        record.extend_from_slice(blob);
        record
    }
}

/// A document's snapshot: one blob, or every part of one group in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSnapshot {
    pub seq: u64,
    pub blobs: Vec<Vec<u8>>,
    /// The group of a snapshot stored in parts; `None` for one blob.
    pub group: Option<Uuid>,
}

impl StoredSnapshot {
    const PARTS_MAGIC: &'static [u8; 2] = b"PP";

    fn bytes(&self) -> u64 {
        self.blobs.iter().map(|b| b.len() as u64).sum()
    }

    /// Each blob with the part it is (none for a whole snapshot).
    pub fn parts(&self) -> Vec<(Option<PartMeta>, &[u8])> {
        let count = self.blobs.len() as u32;
        self.blobs
            .iter()
            .enumerate()
            .map(|(index, blob)| (self.group.map(|group| PartMeta { index: index as u32, count, group }), blob.as_slice()))
            .collect()
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + self.bytes() as usize + 24 + 4 * self.blobs.len());
        out.extend_from_slice(&self.seq.to_le_bytes());
        match self.group {
            None => out.extend_from_slice(&self.blobs[0]),
            Some(group) => {
                out.extend_from_slice(Self::PARTS_MAGIC);
                out.extend_from_slice(&(self.blobs.len() as u32).to_le_bytes());
                out.extend_from_slice(group.as_bytes());
                for blob in &self.blobs {
                    out.extend_from_slice(&(blob.len() as u32).to_le_bytes());
                    out.extend_from_slice(blob);
                }
            }
        }
        out
    }

    /// A whole snapshot's blob starts `PB` (every `pimble_crypto::Blob`
    /// does); one in parts starts `PP`.
    fn decode(bytes: &[u8]) -> Option<Self> {
        let seq = u64::from_le_bytes(bytes.get(0..8)?.try_into().ok()?);
        let body = &bytes[8..];
        if body.get(0..2) != Some(Self::PARTS_MAGIC.as_slice()) {
            return Some(Self { seq, blobs: vec![body.to_vec()], group: None });
        }
        let count = u32::from_le_bytes(body.get(2..6)?.try_into().ok()?) as usize;
        let group = Uuid::from_slice(body.get(6..22)?).ok()?;
        let mut at = 22;
        let mut blobs = Vec::with_capacity(count);
        for _ in 0..count {
            let len = u32::from_le_bytes(body.get(at..at + 4)?.try_into().ok()?) as usize;
            blobs.push(body.get(at + 4..at + 4 + len)?.to_vec());
            at += 4 + len;
        }
        Some(Self { seq, blobs, group: Some(group) })
    }
}

/// One log entry as a fetch hands it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEntry {
    pub seq: u64,
    pub blob: Vec<u8>,
    pub part: Option<PartMeta>,
}

/// What [`VaultStore::fetch`] answers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Fetched {
    pub snapshot: Option<StoredSnapshot>,
    pub updates: Vec<StoredEntry>,
    pub head: u64,
}

/// What a part being held aside belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingKind {
    Append,
    /// A snapshot through `upto_seq`; `ignored` when it was not newer than
    /// the snapshot held when its first part came (its parts are taken and
    /// dropped, as a whole snapshot that is not newer is).
    Snapshot { upto_seq: u64, ignored: bool },
}

/// The parts of one group received so far.
struct Pending {
    kind: PendingKind,
    count: u32,
    blobs: Vec<Vec<u8>>,
    bytes: u64,
    touched: Instant,
}

/// What a part of an append came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PartAppended {
    /// Held aside until the rest of its group comes.
    Held,
    /// The group's last part: every part is in the log now, numbered
    /// consecutively, each with its blob and part.
    Landed(Vec<StoredEntry>),
}

/// One document's in-memory state: every log entry currently on disk (in
/// ascending seq order) and the current snapshot, if any.
struct VaultDoc {
    dir: PathBuf,
    entries: Vec<LogEntryMeta>,
    snapshot: Option<StoredSnapshot>,
    /// The latest sequence number ever handed out (0 = nothing appended
    /// yet). Distinct from "the highest seq still in `entries`": a snapshot
    /// can drop every entry without lowering this.
    head: u64,
    /// The document's wrapped data keys as `keys.json` holds them (see the
    /// module doc), with the `dek_id` read out of them once at load.
    keys: Option<DocKeys>,
    /// Each device's latest state report (see the module doc), as the
    /// `reports` file holds them.
    reports: HashMap<String, StoredReport>,
}

/// One device's state report of a document, as stored: the sealed blob and
/// when it arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredReport {
    pub device: String,
    pub blob: Vec<u8>,
    pub at: DateTime<Utc>,
    /// The account whose device sent it, when the server knew one.
    pub account: Option<String>,
}

/// One slot of the `reports` file.
#[derive(Serialize, Deserialize)]
struct ReportRecord {
    blob: String,
    at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account: Option<String>,
}

/// `keys.json` as held in memory: the text verbatim, and the one field this
/// crate reads from it.
#[derive(Debug, Clone)]
pub struct DocKeys {
    pub json: String,
    pub dek_id: Uuid,
}

impl DocKeys {
    /// `json` as a keys record, if it carries a `dek_id`; anything else is
    /// not a keys record this crate stores.
    fn parse(json: String) -> Option<Self> {
        #[derive(Deserialize)]
        struct DekIdOnly {
            dek_id: Uuid,
        }
        let DekIdOnly { dek_id } = serde_json::from_str(&json).ok()?;
        Some(Self { json, dek_id })
    }
}

/// `scopes.json`: each share's root mapped to the documents under it. The
/// root itself is always in scope whether or not the set lists it.
///
/// `unconfirmed` holds what the server added by itself (a scoped member's
/// create) and no publish has named yet. A publish replaces a root's set
/// with the owner's view of the subtree, and an owner's device that has not
/// pulled the new document yet publishes a view without it: were that to
/// drop the id, the member would be refused their own new document until
/// the next publish. So a server-added id stays in scope until a publish
/// has included it once; from then on the owner's publishes alone say
/// whether it is in (leaving it out is the owner moving it out of the share).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ScopesFile {
    #[serde(default)]
    v: u8,
    #[serde(default)]
    scopes: HashMap<NodeId, HashSet<NodeId>>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    unconfirmed: HashMap<NodeId, HashSet<NodeId>>,
    /// The discussions among the store's documents, each with the node it
    /// is on (docs/DISCUSSIONS_CONTRACT.md section 7): which documents a
    /// commenter may write. Published by the owner's devices and added to by
    /// the server when a member starts one; it only grows.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    discussions: HashMap<NodeId, NodeId>,
    /// The pictures each scope's documents name (docs/IMAGES_CONTRACT.md
    /// "Replication"), published by the owner's devices and added to by the
    /// server when a member uploads one for a node they may write. Only
    /// grows, until the scope is removed.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    blobs: HashMap<NodeId, HashSet<BlobId>>,
}

impl ScopesFile {
    const VERSION: u8 = 1;
}

impl VaultDoc {
    fn empty(dir: PathBuf) -> Self {
        Self { dir, entries: Vec::new(), snapshot: None, head: 0, keys: None, reports: HashMap::new() }
    }

    /// Load a document's directory from disk, tolerating a truncated final
    /// log record (a crash mid-append): it is dropped, with a warning, and
    /// the log file is rewritten without it so the next append's offset
    /// arithmetic (based on the file's length) stays correct.
    async fn load(disk: &Disk, dir: PathBuf) -> Result<Self> {
        let snapshot = {
            let snapshot_path = dir.join("snapshot");
            if disk.exists(&snapshot_path).await {
                let bytes = disk.read(&snapshot_path).await?;
                let decoded = if bytes.len() >= 8 { StoredSnapshot::decode(&bytes) } else { None };
                if decoded.is_none() {
                    warn!("Vault snapshot {:?} is too short or malformed; ignoring it", snapshot_path);
                }
                decoded
            } else {
                None
            }
        };

        let mut head = snapshot.as_ref().map(|snapshot| snapshot.seq).unwrap_or(0);
        let mut entries = Vec::new();
        let log_path = dir.join("log");
        if disk.exists(&log_path).await {
            let bytes = disk.read(&log_path).await?;
            let mut offset = 0usize;
            let mut truncated = false;
            loop {
                if offset == bytes.len() {
                    break;
                }
                if offset + 12 > bytes.len() {
                    truncated = true;
                    break;
                }
                let seq = u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap());
                let raw_len = u32::from_le_bytes(bytes[offset + 8..offset + 12].try_into().unwrap());
                let (len, part) = if raw_len & PART_FLAG != 0 {
                    match bytes.get(offset + 12..offset + 12 + PartMeta::LEN).and_then(PartMeta::decode) {
                        Some(part) => (raw_len & !PART_FLAG, Some(part)),
                        None => {
                            truncated = true;
                            break;
                        }
                    }
                } else {
                    (raw_len, None)
                };
                let meta = LogEntryMeta { seq, offset: offset as u64, len, part };
                let body_start = offset + meta.header_len() as usize;
                let body_end = body_start + len as usize;
                if body_end > bytes.len() {
                    truncated = true;
                    break;
                }
                entries.push(meta);
                offset = body_end;
            }
            // A group whose last parts never reached the disk (a crash in the
            // middle of its one write) is cut off with the record that was:
            // nobody could ever apply it, and every reader's cursor would
            // stop in front of it for good. Its sender had no answer and
            // sends it again.
            if let Some(last) = entries.last().and_then(|e| e.part) {
                let run = entries.iter().rev().take_while(|e| e.part.is_some_and(|p| p.group == last.group)).count();
                if run != last.count as usize {
                    let cut = entries.len() - run;
                    offset = entries[cut].offset as usize;
                    entries.truncate(cut);
                    truncated = true;
                }
            }
            head = entries.iter().map(|e| e.seq).fold(head, u64::max);
            if truncated {
                warn!(
                    "Vault log {:?} has a truncated trailing record ({} of {} bytes read); dropping it",
                    log_path, offset, bytes.len()
                );
                atomic_write(disk, &log_path, &bytes[..offset]).await?;
            }
        }

        let keys_path = dir.join(Self::KEYS_FILE);
        let keys = match disk.read_to_string(&keys_path).await {
            Ok(json) => {
                let parsed = DocKeys::parse(json);
                if parsed.is_none() {
                    warn!("Vault keys file {:?} is not a keys record; ignoring it", keys_path);
                }
                parsed
            }
            Err(_) => None,
        };

        let reports = Self::load_reports(disk, &dir.join(Self::REPORTS_FILE)).await;

        Ok(Self { dir, entries, snapshot, head, keys, reports })
    }

    const KEYS_FILE: &'static str = "keys.json";
    const REPORTS_FILE: &'static str = "reports";

    /// The `reports` file, or nothing when it is absent or does not parse
    /// (with a warning): every device reports again at its next connect, so
    /// a lost file costs one round of reports and never the document.
    async fn load_reports(disk: &Disk, path: &Path) -> HashMap<String, StoredReport> {
        let Ok(json) = disk.read_to_string(path).await else { return HashMap::new() };
        let records: HashMap<String, ReportRecord> = match serde_json::from_str(&json) {
            Ok(records) => records,
            Err(e) => {
                warn!("Vault reports file {:?} could not be parsed ({}); starting with none", path, e);
                return HashMap::new();
            }
        };
        records
            .into_iter()
            .filter_map(|(device, record)| {
                let blob = STANDARD.decode(&record.blob).ok()?;
                Some((device.clone(), StoredReport { device, blob, at: record.at, account: record.account }))
            })
            .collect()
    }

    async fn save_reports(&self, disk: &Disk) -> Result<()> {
        let records: HashMap<&str, ReportRecord> = self
            .reports
            .iter()
            .map(|(device, report)| (device.as_str(), ReportRecord { blob: STANDARD.encode(&report.blob), at: report.at, account: report.account.clone() }))
            .collect();
        atomic_write(disk, &self.dir.join(Self::REPORTS_FILE), serde_json::to_vec(&records)?).await?;
        Ok(())
    }

    /// The bytes of one already-recorded log entry, read fresh from disk.
    async fn read_entry(&self, disk: &Disk, entry: &LogEntryMeta) -> Result<Vec<u8>> {
        Ok(disk.read_range(self.dir.join("log"), entry.offset + entry.header_len(), entry.len as usize).await?)
    }

    /// Every log entry's total on-disk size (header plus blob).
    fn log_size(&self) -> u64 {
        self.entries.iter().map(|e| e.header_len() + e.len as u64).sum()
    }

    fn snapshot_size(&self) -> u64 {
        self.snapshot.as_ref().map(StoredSnapshot::bytes).unwrap_or(0)
    }
}

mod store;
#[cfg(test)]
mod tests;

pub use store::VaultStore;


/// One row of [`VaultStore::list_docs`].
#[derive(Debug, Clone)]
pub struct VaultDocSummary {
    pub doc_id: String,
    pub head: u64,
    pub snapshot_seq: u64,
    pub dek_id: Option<Uuid>,
}
