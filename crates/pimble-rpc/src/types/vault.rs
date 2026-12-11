//! The vault (encrypted store) RPCs (docs/CRYPTO_CONTRACT.md): appending,
//! fetching and snapshotting documents, their keys, and state reports.

use pimble_core::{BlobId, NodeId, StoreId};
use serde::{Deserialize, Serialize};

// ── Vault (encrypted store) RPCs, docs/CRYPTO_CONTRACT.md ────────────────

/// A document inside a vault store: one node's document
/// (docs/NODE_DOCUMENT_CONTRACT.md section 4). `Tree` names the tree
/// document of the layout before it, which nothing writes any more; it stays
/// so a hosted twin migrated from that layout still lists, and a reader
/// skips it (its content is superseded by the node documents).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", tag = "kind", content = "id")]
pub enum VaultDocId {
    Node(NodeId),
    Tree,
    /// A picture's bytes (docs/IMAGES_CONTRACT.md "Replication"): one entry,
    /// or several chunks in order, under the picture's own data key. Never
    /// listed unless asked for (`VaultListDocsRequest::blobs`) and never
    /// announced (`VaultAppended`), so a client from before pictures
    /// replicated never meets one.
    Blob(BlobId),
}

impl VaultDocId {
    /// The on-disk and associated-data name: the node id, or `tree`.
    pub fn as_str(&self) -> String {
        match self {
            VaultDocId::Node(id) => id.to_string(),
            VaultDocId::Tree => "tree".to_string(),
            VaultDocId::Blob(id) => format!("{}{}", Self::BLOB_PREFIX, id),
        }
    }

    /// What a blob document's name starts with: `blob-<blob id>`. A dash,
    /// not a colon: the name is a directory on disk, and a relay's twin can
    /// live on Windows.
    pub const BLOB_PREFIX: &'static str = "blob-";

    /// The inverse of [`VaultDocId::as_str`]: `"tree"` parses to
    /// [`VaultDocId::Tree`], anything else as a node id. Used to reconstruct
    /// a `VaultDocId` from the on-disk directory name `pimble-store`'s vault
    /// storage names each document by (`vaultListDocs`).
    pub fn parse(s: &str) -> Option<VaultDocId> {
        if s == "tree" {
            Some(VaultDocId::Tree)
        } else if let Some(blob) = s.strip_prefix(Self::BLOB_PREFIX) {
            blob.parse().ok().map(VaultDocId::Blob)
        } else {
            NodeId::parse(s).ok().map(VaultDocId::Node)
        }
    }
}

/// One stored blob with its sequence number. `blob` is base64url (no padding) of the
/// `pimble_crypto::Blob` bytes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultEntry {
    pub seq: u64,
    pub blob: String,
    /// Which part of a blob sealed in parts this is (docs/SYNC_LIMITS_CONTRACT.md,
    /// "Snapshots and appends in parts"); `None` for a whole blob. Missing
    /// from an older server, which never stores parts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<VaultPart>,
}

impl VaultEntry {
    /// A whole blob, numbered.
    pub fn whole(seq: u64, blob: String) -> Self {
        Self { seq, blob, part: None }
    }
}

/// One part of a snapshot or an append too large to go as one blob
/// (docs/SYNC_LIMITS_CONTRACT.md): each part is a blob of its own, sealed
/// with associated data that names its index, the count and the group
/// (`pimble_crypto::blob_part_aad`), so it never opens as a whole blob or as
/// another part. The parts of one group arrive in order, `index` 0 first; a
/// part 0 starts the group over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VaultPart {
    pub index: u32,
    pub count: u32,
    pub group: uuid::Uuid,
}

impl VaultPart {
    /// The most parts one group may have: 4096 parts of 8 MiB is 32 GiB,
    /// far beyond anything a person makes (a runaway guard only).
    pub const MAX_COUNT: u32 = 4096;

    pub fn is_last(&self) -> bool {
        self.index + 1 == self.count
    }

    /// Whether the numbers make sense: at least one part, the index below
    /// the count, and the count under [`VaultPart::MAX_COUNT`].
    pub fn is_valid(&self) -> bool {
        self.count >= 1 && self.index < self.count && self.count <= Self::MAX_COUNT
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultAppendRequest {
    pub store_id: StoreId,
    pub doc_id: VaultDocId,
    pub blob: String,
    /// The caller's id, echoed as `source_client_id` on the `VaultAppended`
    /// notification (the same way `applyEdit`'s `client_id` propagates), so
    /// a client can drop its own echo by identity rather than only by
    /// tracking sequence numbers it has already seen.
    #[serde(default)]
    pub client_id: Option<String>,
    /// For a document the store does not have yet, appended by a member whose
    /// grant is scoped to a subtree: the node's parent, which must be in the
    /// member's scope; the new document then joins that scope
    /// (docs/NODE_DOCUMENT_CONTRACT.md section 5, "Scope sets"). Ignored for a
    /// document the store already has and for an unscoped principal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<NodeId>,
    /// For a document the store does not have yet: its wrapped data key, stored
    /// together with this first append, so that no blob ever lands under a key
    /// the server does not hold (an append whose answer was lost would
    /// otherwise leave one, and every reader's cursor would stall on it for
    /// good). Ignored for a document the store already has: its keys change
    /// only through `vaultSetDocKeys`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<VaultDocKeys>,
    /// For a document the store does not have yet: it is a discussion on
    /// `parent_id` (an attachment, docs/DISCUSSIONS_CONTRACT.md section 7).
    /// What lets a commenter create it; it joins the store's discussion set.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub discussion: bool,
    /// This blob is one part of an append sealed in parts. The server keeps
    /// the parts aside and, when the last arrives, appends them all as
    /// consecutive log entries of one group. Only sent to a server whose
    /// `vaultListDocs` says it takes parts (`VaultListDocsResponse::parts`):
    /// an older one would store a part as a whole blob.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<VaultPart>,
    /// The format of the store the blob's plaintext came from, as the
    /// sender's gate format when it sealed it (docs/FORMAT_GATE_CONTRACT.md
    /// section 3): the store rises to it (and never below the connection's
    /// `writes`) before the blob is stored. Absent from a sender from before
    /// the format travelled with the bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultAppendResponse {
    /// The blob's sequence number; for the last part of a group, the last
    /// part's (the group is `first_seq..=seq`); 0 for a part before the
    /// last, which is held aside and not numbered yet.
    pub seq: u64,
    /// For the last part of a group: the first part's sequence number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_seq: Option<u64>,
    /// How large the document's log is now, in bytes, and its snapshot
    /// (every part of it). What a client snapshots by when the log has grown
    /// past twice the snapshot (`pimble_rpc::vault::snapshot_due_by`).
    /// Missing from an older server: the count rule applies alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_bytes: Option<u64>,
}

/// How many bytes of blobs (base64) a paged `vaultFetch` asks for at a time:
/// one part of 8 MiB (about 11 MiB as base64) and a little more, under the
/// 16 MiB a message through Pimble Cloud's relay may be.
pub const VAULT_FETCH_PAGE_BYTES: u64 = 12 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultFetchRequest {
    pub store_id: StoreId,
    pub doc_id: VaultDocId,
    /// Everything after this sequence number (0 = from the beginning).
    #[serde(default)]
    pub after_seq: u64,
    /// Answer at most about this many bytes of blobs (base64), at least one
    /// entry, and say `more` when there is more (docs/SYNC_LIMITS_CONTRACT.md):
    /// a document of several parts is fetched a part or so at a time, so no
    /// answer outgrows a message a relay between the two ends takes. `None`:
    /// everything at once, as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    /// Leave out this many entries of the answer (the snapshot's parts first,
    /// then the updates): where the next page of a paged fetch starts.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skip: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultFetchResponse {
    /// The snapshot, when its seq is greater than `after_seq`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<VaultEntry>,
    /// A snapshot stored in parts: `snapshot` is its first part and these
    /// are the rest, in order (each entry's `part` says which). An older
    /// reader, which knows nothing of parts, finds a first part it cannot
    /// decrypt and applies nothing of it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub snapshot_parts: Vec<VaultEntry>,
    /// Every update after `max(after_seq, snapshot.seq)`, ascending. The
    /// parts of an append sealed in parts are consecutive entries of one
    /// group; a fetch that would start inside a group starts at its first
    /// part.
    pub updates: Vec<VaultEntry>,
    /// The document's latest sequence number (0 when empty).
    pub head: u64,
    /// The document's data key, wrapped under every scope key that may read it
    /// (docs/NODE_DOCUMENT_CONTRACT.md section 5, "Keys"). `None` for a
    /// document from before data keys, whose blobs name a scope key directly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<VaultDocKeys>,
    /// The answer stopped at `max_bytes`: ask again with `skip` advanced by
    /// the entries this one carried. Missing from an older server, which
    /// answers everything at once.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub more: bool,
    /// The seq of the document's snapshot when this answer was made, on every
    /// page (0: none, or an older server). Pages are found by counting
    /// entries, so a snapshot stored between two pages (a log compacted
    /// after a large append) shifts them: a reader that sees this change
    /// between pages starts again (2026-11-19: a member joining just after a
    /// 20 MiB edit held part of it and waited for the rest for ever).
    #[serde(default, skip_serializing_if = "is_zero_seq")]
    pub snapshot_seq: u64,
    /// The store's format as this answer was made, after its entries were
    /// read (docs/FORMAT_GATE_CONTRACT.md section 3): every blob in it is of
    /// at most that format, and a reader merging them rises to it first.
    /// Absent from a server from before the format travelled with the bytes
    /// (its store holds format 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<u32>,
}

fn is_zero_seq(n: &u64) -> bool {
    *n == 0
}

impl VaultFetchResponse {
    /// How many entries this answer carries (the snapshot's parts and the
    /// updates): how far a paged fetch's `skip` advances.
    pub fn entry_count(&self) -> u32 {
        (self.snapshot.is_some() as usize + self.snapshot_parts.len() + self.updates.len()) as u32
    }

    /// Take the next page of the same fetch into this one.
    pub fn extend(&mut self, page: VaultFetchResponse) {
        // The snapshot's entries come first in the answer's order: a page
        // that carries some continues this one's.
        match (&self.snapshot, page.snapshot) {
            (Some(_), Some(first)) => {
                self.snapshot_parts.push(first);
                self.snapshot_parts.extend(page.snapshot_parts);
            }
            (None, Some(first)) => {
                self.snapshot = Some(first);
                self.snapshot_parts.extend(page.snapshot_parts);
            }
            (_, None) => {}
        }
        self.updates.extend(page.updates);
        self.head = page.head;
        if page.keys.is_some() {
            self.keys = page.keys;
        }
        self.more = page.more;
        self.format = self.format.max(page.format);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultSnapshotRequest {
    pub store_id: StoreId,
    pub doc_id: VaultDocId,
    /// The snapshot covers every update up to and including this seq.
    pub upto_seq: u64,
    pub blob: String,
    /// The sender vouches that its document reflected **every** entry
    /// `1..=upto_seq` when it made this blob (`VaultCursor::applied_through`),
    /// not merely that `upto_seq` is the number of its own latest append. The
    /// server deletes every log entry at or below `upto_seq`, so a snapshot
    /// without this guarantee destroys whatever it lacks; one that does not
    /// carry the flag (a client from before 2026-09-17) is acknowledged and
    /// ignored.
    #[serde(default)]
    pub covers_prefix: bool,
    /// This blob is one part of a snapshot sealed in parts. The server keeps
    /// the parts aside and replaces the document's snapshot only when the
    /// last one arrives, so a half-uploaded snapshot never replaces a whole
    /// one. Every part names the same `upto_seq`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<VaultPart>,
    /// The format of the store the blob's plaintext came from, as the
    /// sender's gate format when it sealed it (docs/FORMAT_GATE_CONTRACT.md
    /// section 3): the store rises to it (and never below the connection's
    /// `writes`) before the blob is stored. Absent from a sender from before
    /// the format travelled with the bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultListDocsRequest {
    pub store_id: StoreId,
    /// List pictures' documents too (`VaultDocId::Blob`). Off for a client
    /// from before pictures replicated, which could not read one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub blobs: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultDocInfo {
    pub doc_id: VaultDocId,
    pub head: u64,
    /// 0 when the document has no snapshot.
    pub snapshot_seq: u64,
    /// The id of the document's data key, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dek_id: Option<uuid::Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultListDocsResponse {
    pub docs: Vec<VaultDocInfo>,
    /// Which log this is: a value that stays the same for the life of the
    /// vault store and differs for one created again under the same id
    /// (docs/RELAY_CONTRACT.md: a relayed store's twin is derived and
    /// disposable, "deleted, it is pushed again by the link's reconcile").
    /// A reader that kept sequence numbers or "what the remote holds" from
    /// another epoch forgets them: they describe logs that are gone.
    /// Missing from a server from before it: nothing is concluded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<String>,
    /// The server takes snapshots and appends in parts
    /// (docs/SYNC_LIMITS_CONTRACT.md). Missing from an older server, which
    /// would store a part as a whole blob: a client sends it none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub parts: bool,
}


// ============================================================================
// Sharing, docs/NODE_DOCUMENT_CONTRACT.md section 5
// ============================================================================

/// Hosted side, `Service`-only: close a `vault` store and delete its directory
/// (what "Stop sharing" and deleting a hosted store reach through the accounts
/// service). Refused for a plain store.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteVaultStoreRequest {
    pub store_id: StoreId,
}

/// A document's data key wrapped under every scope key that may read it
/// (docs/NODE_DOCUMENT_CONTRACT.md section 5, "Keys"): the store key, and the
/// share key of each share the node is under. Clients look a blob's key id up
/// here first, then among the scope keys they hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultDocKeys {
    pub dek_id: uuid::Uuid,
    pub wraps: Vec<pimble_crypto::WrappedDek>,
}

/// Set (or add to) a document's wrapped data keys. An editor whose scope
/// holds the document, or an owner. Wraps are merged by `scope_key_id`; a
/// different `dek_id` replaces the set (a rotation).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultSetDocKeysRequest {
    pub store_id: StoreId,
    pub doc_id: VaultDocId,
    pub keys: VaultDocKeys,
}

// ── State reports (docs/CONVERGENCE_CONTRACT.md sections 1-2) ────────────

/// `vaultReport`: what `device` holds of `doc_id`, sealed under the
/// document's key (`pimble_rpc::vault::seal_report`), so the server stores
/// ciphertext and overwrites the device's slot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultReportRequest {
    pub store_id: StoreId,
    pub doc_id: VaultDocId,
    /// The reporting device's id: a random id per linked replica or browser
    /// page, never an account id.
    pub device: String,
    /// The sealed report, base64url like every vault blob.
    pub blob: String,
}

/// `vaultReports`: the latest report of every device, for these documents.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultReportsRequest {
    pub store_id: StoreId,
    pub doc_ids: Vec<VaultDocId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultReportsResponse {
    pub reports: Vec<VaultReport>,
}

/// One device's latest report of one document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultReport {
    pub doc_id: VaultDocId,
    pub device: String,
    /// base64url, as it was sent.
    pub blob: String,
    /// When the server stored it.
    pub at: chrono::DateTime<chrono::Utc>,
    /// The account whose device sent it, as the server knew the caller
    /// (`None` for the server's own operator): what lets a device name the
    /// person whose device holds what it lacks (docs/CONVERGENCE_CONTRACT.md
    /// section 4). Missing from a server before wave 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}
