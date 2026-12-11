//! [`VaultStore`]: a store of kind `vault` on disk (see the parent module).

use super::*;

/// A store of kind `vault`: no [`pimble_crdt::StoreDocument`], no
/// [`pimble_crdt::ContentDoc`], no search index — just append-only encrypted
/// blobs per document, addressed by sequence number.
pub struct VaultStore {
    pub id: StoreId,
    pub path: PathBuf,
    /// The disk the store is on (docs/ONE_CODEBASE_CONTRACT.md seam B).
    disk: Disk,
    /// The clock a part's group is aged by.
    runtime: Runtime,
    manifest: StoreManifest,
    docs: HashMap<String, VaultDoc>,
    /// The published scope sets (docs/NODE_DOCUMENT_CONTRACT.md section 5),
    /// `scopes.json`, loaded at open and rewritten on every change.
    scopes: ScopesFile,
    /// The parts of groups still arriving, by document and group (see the
    /// module doc, "Parts"). In memory only: a server that restarts in the
    /// middle of one answers its next part with an error, and the sender
    /// starts the group again.
    pending: HashMap<(String, Uuid), Pending>,
}

impl VaultStore {
    const MANIFEST_FILE: &'static str = "manifest.json";
    const VAULT_DIR: &'static str = "vault";
    const SCOPES_FILE: &'static str = "scopes.json";

    /// Create a new vault store at `path`, with a freshly generated id
    /// unless `store_id` names one (docs/CRYPTO_CONTRACT.md: `createStore`'s
    /// `store_id`, for the accounts service creating a hosted twin under the
    /// same id as an existing local store). Refusing an id already open is
    /// the caller's job (`StoreManager`).
    pub async fn create(path: impl AsRef<Path>, name: impl Into<String>, store_id: Option<StoreId>) -> Result<Self> {
        Self::create_on(&Disk::default(), &Runtime::default(), path, name, store_id).await
    }

    /// [`VaultStore::create`] on `disk`, timed by `runtime`.
    pub async fn create_on(disk: &Disk, runtime: &Runtime, path: impl AsRef<Path>, name: impl Into<String>, store_id: Option<StoreId>) -> Result<Self> {
        let disk = disk.clone();
        let path = path.as_ref().to_path_buf();
        let name = name.into();

        if disk.exists(&path).await {
            return Err(StoreError::StoreExists(path.display().to_string()));
        }

        disk.create_dir_all(&path).await?;
        disk.create_dir(path.join(Self::VAULT_DIR)).await?;

        // `root_node_id` is meaningless for a vault (there is no tree here),
        // but `StoreManifest` always carries one; a fresh id is as good as
        // any other placeholder.
        let mut manifest = StoreManifest::new_with_kind(&name, pimble_core::NodeId::new(), StoreKind::Vault);
        if let Some(id) = store_id {
            manifest.id = id;
        }

        let manifest_json = serde_json::to_string_pretty(&manifest)?;
        disk.write(path.join(Self::MANIFEST_FILE), manifest_json).await?;

        info!("Created vault store '{}' ({}) at {:?}", name, manifest.id, path);
        Ok(Self { id: manifest.id, path, disk, runtime: runtime.clone(), manifest, docs: HashMap::new(), scopes: ScopesFile::default(), pending: HashMap::new() })
    }

    /// Open an existing vault store, loading every document under
    /// `<path>/vault/`.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_on(&Disk::default(), &Runtime::default(), path).await
    }

    /// [`VaultStore::open`] on `disk`, timed by `runtime`.
    pub async fn open_on(disk: &Disk, runtime: &Runtime, path: impl AsRef<Path>) -> Result<Self> {
        let disk = disk.clone();
        let path = path.as_ref().to_path_buf();

        let manifest_path = path.join(Self::MANIFEST_FILE);
        if !disk.exists(&manifest_path).await {
            return Err(StoreError::InvalidPath(format!("No manifest found at {}", manifest_path.display())));
        }
        let manifest_json = disk.read_to_string(&manifest_path).await?;
        let manifest: StoreManifest = serde_json::from_str(&manifest_json)?;
        if manifest.kind != StoreKind::Vault {
            return Err(StoreError::InvalidOperation(format!(
                "store {} at {:?} is not a vault store", manifest.id, path
            )));
        }

        let mut docs = HashMap::new();
        let vault_dir = path.join(Self::VAULT_DIR);
        if disk.exists(&vault_dir).await {
            for entry in disk.list(&vault_dir).await? {
                if entry.is_dir {
                    let doc_id = entry.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let doc = VaultDoc::load(&disk, entry.path).await?;
                    docs.insert(doc_id, doc);
                }
            }
        }

        // A scopes file that does not parse is treated as absent, with a
        // warning: the owner's devices republish the sets at every connect,
        // and failing the open over authorization metadata would take the
        // whole store away from its owner too.
        let scopes_path = path.join(Self::SCOPES_FILE);
        let scopes = match disk.read_to_string(&scopes_path).await {
            Ok(json) => serde_json::from_str(&json).unwrap_or_else(|e| {
                warn!("Vault scopes file {:?} could not be parsed ({}); starting with no scopes", scopes_path, e);
                ScopesFile::default()
            }),
            Err(_) => ScopesFile::default(),
        };

        info!("Opened vault store '{}' ({}) from {:?}", manifest.name, manifest.id, path);
        Ok(Self { id: manifest.id, path, disk, runtime: runtime.clone(), manifest, docs, scopes, pending: HashMap::new() })
    }

    pub fn manifest(&self) -> &StoreManifest {
        &self.manifest
    }

    /// Record that a connection whose build writes format `writes` appended
    /// to the store (docs/FORMAT_GATE_CONTRACT.md section 3: the server
    /// cannot see what the ciphertext holds, so it trusts the format the
    /// writer announced). The manifest's `format` rises to it, never falls,
    /// and is written before the append is; whether it rose.
    pub async fn raise_format(&mut self, writes: u32) -> Result<bool> {
        let mut raised = self.manifest.clone();
        if !raised.raise_format(writes) {
            return Ok(false);
        }
        raised.modified_at = Utc::now();
        let json = serde_json::to_string_pretty(&raised)?;
        atomic_write(&self.disk, &self.path.join(Self::MANIFEST_FILE), json).await?;
        self.manifest = raised;
        info!("Vault store {}: now holds documents of format {} (manifest version {})", self.id, self.manifest.format, self.manifest.version);
        Ok(true)
    }

    fn doc_dir(&self, doc_id: &str) -> PathBuf {
        self.path.join(Self::VAULT_DIR).join(doc_id)
    }

    // ── Scope sets (docs/NODE_DOCUMENT_CONTRACT.md section 5) ────────────

    /// Every scope: its root and the document ids under it, the published
    /// set and what the server added since (see [`ScopesFile`]) together,
    /// which is what a member scoped to the root reaches.
    pub fn scopes(&self) -> Vec<(NodeId, Vec<NodeId>)> {
        let roots: HashSet<NodeId> = self.scopes.scopes.keys().chain(self.scopes.unconfirmed.keys()).copied().collect();
        roots
            .into_iter()
            .map(|root| {
                let mut docs = self.scope_union(&[root]);
                // Listed as published: the root is implied, not an entry,
                // unless the owner's publish names it.
                if !self.scopes.scopes.get(&root).is_some_and(|set| set.contains(&root)) {
                    docs.remove(&root);
                }
                (root, docs.into_iter().collect())
            })
            .collect()
    }

    /// The documents a principal scoped to `roots` reaches: the union of
    /// those roots' sets, each root counted as in its own scope whether or
    /// not its set lists it. A root with no published set reaches only
    /// itself (and what its members created under it since).
    pub fn scope_union(&self, roots: &[NodeId]) -> HashSet<NodeId> {
        let mut out = HashSet::new();
        for root in roots {
            out.insert(*root);
            for sets in [&self.scopes.scopes, &self.scopes.unconfirmed] {
                if let Some(docs) = sets.get(root) {
                    out.extend(docs.iter().copied());
                }
            }
        }
        out
    }

    /// Replace `root`'s set (the owner's publish), and persist. What the
    /// server added and this publish names is confirmed; what it does not
    /// name yet stays in scope (see [`ScopesFile`]).
    pub async fn set_scope(&mut self, root: NodeId, docs: impl IntoIterator<Item = NodeId>) -> Result<()> {
        let docs: HashSet<NodeId> = docs.into_iter().collect();
        if let Some(unconfirmed) = self.scopes.unconfirmed.get_mut(&root) {
            unconfirmed.retain(|id| !docs.contains(id));
            if unconfirmed.is_empty() {
                self.scopes.unconfirmed.remove(&root);
            }
        }
        self.scopes.scopes.insert(root, docs);
        self.write_scopes().await
    }

    /// Remove `root`'s scope (the share is gone), and persist. Removing a
    /// scope that is not there changes nothing.
    pub async fn remove_scope(&mut self, root: NodeId) -> Result<()> {
        let published = self.scopes.scopes.remove(&root).is_some();
        let unconfirmed = self.scopes.unconfirmed.remove(&root).is_some();
        let pictures = self.scopes.blobs.remove(&root).is_some();
        if !published && !unconfirmed && !pictures {
            return Ok(());
        }
        self.write_scopes().await
    }

    /// A scoped member created `doc_id` under `parent_id`: the new id joins
    /// every one of the member's scopes (`roots`) that holds the parent, so
    /// their later reads and writes of it, and every other member's, are
    /// in scope before the owner's devices ever see it. Returns whether any
    /// scope changed.
    pub async fn extend_scopes(&mut self, roots: &[NodeId], parent_id: NodeId, doc_id: NodeId) -> Result<bool> {
        let mut changed = false;
        for root in roots {
            let scope = self.scope_union(&[*root]);
            if scope.contains(&parent_id) && !scope.contains(&doc_id) {
                self.scopes.unconfirmed.entry(*root).or_default().insert(doc_id);
                changed = true;
            }
        }
        if changed {
            self.write_scopes().await?;
        }
        Ok(changed)
    }

    /// The pictures a principal scoped to `roots` may read.
    pub fn scope_blobs(&self, roots: &[NodeId]) -> HashSet<BlobId> {
        roots.iter().filter_map(|root| self.scopes.blobs.get(root)).flatten().copied().collect()
    }

    /// Add pictures to `root`'s scope (the owner's publish), and persist
    /// when that adds anything. Returns whether it did.
    pub async fn add_scope_blobs(&mut self, root: NodeId, blobs: impl IntoIterator<Item = BlobId>) -> Result<bool> {
        let set = self.scopes.blobs.entry(root).or_default();
        let before = set.len();
        set.extend(blobs);
        let changed = set.len() != before;
        if set.is_empty() {
            self.scopes.blobs.remove(&root);
        }
        if changed {
            self.write_scopes().await?;
        }
        Ok(changed)
    }

    /// A scoped member uploaded `blob` for `node_id`, a node they may write:
    /// it joins every one of the member's scopes (`roots`) that holds the
    /// node. Returns whether any scope changed.
    pub async fn extend_scope_blobs(&mut self, roots: &[NodeId], node_id: NodeId, blob: BlobId) -> Result<bool> {
        let mut changed = false;
        for root in roots {
            if self.scope_union(&[*root]).contains(&node_id) {
                changed |= self.scopes.blobs.entry(*root).or_default().insert(blob);
            }
        }
        if changed {
            self.write_scopes().await?;
        }
        Ok(changed)
    }

    /// Whether `doc_id` is a discussion (see [`ScopesFile::discussions`]).
    pub fn is_discussion(&self, doc_id: NodeId) -> bool {
        self.scopes.discussions.contains_key(&doc_id)
    }

    /// Record discussions and the nodes they are on (the owner's publish, or
    /// a member's new one), and persist when that adds anything. A
    /// discussion's host never changes here: it only grows.
    pub async fn add_discussions(&mut self, discussions: impl IntoIterator<Item = (NodeId, NodeId)>) -> Result<bool> {
        let mut changed = false;
        for (doc, host) in discussions {
            if !self.scopes.discussions.contains_key(&doc) {
                self.scopes.discussions.insert(doc, host);
                changed = true;
            }
        }
        if changed {
            self.write_scopes().await?;
        }
        Ok(changed)
    }

    async fn write_scopes(&mut self) -> Result<()> {
        self.scopes.v = ScopesFile::VERSION;
        let json = serde_json::to_string_pretty(&self.scopes)?;
        atomic_write(&self.disk, &self.path.join(Self::SCOPES_FILE), json).await?;
        Ok(())
    }

    // ── Data keys (docs/NODE_DOCUMENT_CONTRACT.md section 5, "Keys") ─────

    /// `doc_id`'s wrapped data keys as stored, if it has any.
    pub fn doc_keys(&self, doc_id: &str) -> Option<&DocKeys> {
        self.docs.get(doc_id).and_then(|doc| doc.keys.as_ref())
    }

    /// Store `json` as `doc_id`'s keys record (the caller has merged it;
    /// this crate only checks it carries a `dek_id`). A document that has
    /// no log yet gets its directory: keys can precede the first blob.
    pub async fn set_doc_keys(&mut self, doc_id: &str, json: String) -> Result<()> {
        let keys = DocKeys::parse(json).ok_or_else(|| StoreError::InvalidOperation(format!("document {}: a keys record needs a dek_id", doc_id)))?;
        let dir = self.doc_dir(doc_id);
        let doc = self.docs.entry(doc_id.to_string()).or_insert_with(|| VaultDoc::empty(dir));
        self.disk.create_dir_all(&doc.dir).await?;
        atomic_write(&self.disk, &doc.dir.join(VaultDoc::KEYS_FILE), &keys.json).await?;
        doc.keys = Some(keys);
        Ok(())
    }

    /// Append `blob` to `doc_id`'s log, returning its sequence number.
    /// Refused when `blob` exceeds [`MAX_BLOB_BYTES`], or when appending it
    /// would push the log past [`MAX_LOG_BYTES`] (`VaultSnapshotRequired`:
    /// the caller must upload a snapshot first).
    pub async fn append(&mut self, doc_id: &str, blob: Vec<u8>) -> Result<u64> {
        let landed = self.append_records(doc_id, vec![(None, blob)]).await?;
        Ok(landed[0].seq)
    }

    /// Append records in one write, numbered consecutively from the head.
    /// Every limit applies per record; the log limit to them all together.
    async fn append_records(&mut self, doc_id: &str, blobs: Vec<(Option<PartMeta>, Vec<u8>)>) -> Result<Vec<StoredEntry>> {
        if let Some((_, blob)) = blobs.iter().find(|(_, blob)| blob.len() > blob_limit()) {
            return Err(StoreError::VaultBlobTooLarge { size: blob.len() });
        }

        let dir = self.doc_dir(doc_id);
        let doc = self.docs.entry(doc_id.to_string()).or_insert_with(|| VaultDoc::empty(dir));

        let size: u64 = blobs.iter().map(|(part, blob)| 12 + if part.is_some() { PartMeta::LEN as u64 } else { 0 } + blob.len() as u64).sum();
        if doc.log_size() + size > log_limit() {
            return Err(StoreError::VaultSnapshotRequired);
        }

        self.disk.create_dir_all(&doc.dir).await?;
        let log_path = doc.dir.join("log");
        let mut offset = self.disk.metadata(&log_path).await.map(|m| m.len).unwrap_or(0);

        let mut records = Vec::with_capacity(size as usize);
        let mut metas = Vec::with_capacity(blobs.len());
        let mut landed = Vec::with_capacity(blobs.len());
        let mut seq = doc.head;
        for (part, blob) in blobs {
            seq += 1;
            let record = LogEntryMeta::record(seq, part, &blob);
            metas.push(LogEntryMeta { seq, offset, len: blob.len() as u32, part });
            offset += record.len() as u64;
            records.extend_from_slice(&record);
            landed.push(StoredEntry { seq, blob, part });
        }

        self.disk.append(&log_path, &records).await?;

        doc.entries.extend(metas);
        doc.head = seq;
        Ok(landed)
    }

    /// Let go of groups nobody has sent a part of for [`PENDING_FOR`].
    fn prune_pending(&mut self) {
        self.pending.retain(|_, pending| self.runtime.elapsed(pending.touched) < PENDING_FOR);
    }

    /// Take one part of a group, in order: part 0 starts (or starts over) the
    /// group, and every later part must be the next one, of the same count
    /// and kind. Answers the group's blobs once its last part is in, taking
    /// the group out of `pending`.
    fn take_part(&mut self, doc_id: &str, part: PartMeta, kind: PendingKind, blob: Vec<u8>) -> Result<Option<(PendingKind, Vec<Vec<u8>>)>> {
        self.prune_pending();
        if part.count == 0 || part.index >= part.count {
            return Err(StoreError::InvalidOperation(format!("part {} of {} makes no sense", part.index, part.count)));
        }
        if blob.len() > blob_limit() {
            return Err(StoreError::VaultBlobTooLarge { size: blob.len() });
        }
        let key = (doc_id.to_string(), part.group);
        if part.index == 0 {
            self.pending.insert(key.clone(), Pending { kind, count: part.count, blobs: Vec::new(), bytes: 0, touched: self.runtime.now() });
        }
        let Some(pending) = self.pending.get_mut(&key) else {
            return Err(StoreError::InvalidOperation(format!(
                "part {} of {} of a group this server does not hold (the first part never came, or the server restarted): send the group again from its first part",
                part.index, part.count
            )));
        };
        let same_kind = match (pending.kind, kind) {
            (PendingKind::Append, PendingKind::Append) => true,
            (PendingKind::Snapshot { upto_seq: a, .. }, PendingKind::Snapshot { upto_seq: b, .. }) => a == b,
            _ => false,
        };
        if !same_kind || pending.count != part.count || pending.blobs.len() != part.index as usize {
            self.pending.remove(&key);
            return Err(StoreError::InvalidOperation(format!(
                "part {} of {} arrived out of order: send the group again from its first part",
                part.index, part.count
            )));
        }
        pending.touched = self.runtime.now();
        let ignored = matches!(pending.kind, PendingKind::Snapshot { ignored: true, .. });
        pending.bytes += blob.len() as u64;
        // A snapshot that will not be stored keeps nothing of what it sends.
        pending.blobs.push(if ignored { Vec::new() } else { blob });
        if (pending.blobs.len() as u32) < pending.count {
            return Ok(None);
        }
        let pending = self.pending.remove(&key).expect("held above");
        Ok(Some((pending.kind, pending.blobs)))
    }

    /// Take one part of an append sent in parts (see the module doc,
    /// "Parts"). The log limit is judged with the parts held so far, so a
    /// group that would not fit is refused at the part that would overflow
    /// it (`VaultSnapshotRequired`), and the group is let go.
    pub async fn append_part(&mut self, doc_id: &str, part: PartMeta, blob: Vec<u8>) -> Result<PartAppended> {
        let held: u64 = self.pending.get(&(doc_id.to_string(), part.group)).filter(|_| part.index > 0).map(|p| p.bytes + p.blobs.len() as u64 * (12 + PartMeta::LEN as u64)).unwrap_or(0);
        let log = self.docs.get(doc_id).map(VaultDoc::log_size).unwrap_or(0);
        if log + held + 12 + PartMeta::LEN as u64 + blob.len() as u64 > log_limit() {
            self.pending.remove(&(doc_id.to_string(), part.group));
            return Err(StoreError::VaultSnapshotRequired);
        }
        let Some((_, blobs)) = self.take_part(doc_id, part, PendingKind::Append, blob)? else {
            return Ok(PartAppended::Held);
        };
        let count = blobs.len() as u32;
        let records = blobs.into_iter().enumerate().map(|(index, blob)| (Some(PartMeta { index: index as u32, count, group: part.group }), blob)).collect();
        Ok(PartAppended::Landed(self.append_records(doc_id, records).await?))
    }

    /// Whether `part` would be the last of its group, every earlier part
    /// held: what the server checks before it stores the keys a new
    /// document's first append carries, which must land with its blobs.
    pub fn completes_group(&self, doc_id: &str, part: PartMeta) -> bool {
        part.index + 1 == part.count
            && (part.index == 0 || self.pending.get(&(doc_id.to_string(), part.group)).is_some_and(|p| p.count == part.count && p.blobs.len() as u32 == part.index))
    }

    /// The document's log and snapshot sizes, in bytes (what a client
    /// compacts by, docs/SYNC_LIMITS_CONTRACT.md "Compaction by size").
    pub fn sizes(&self, doc_id: &str) -> (u64, u64) {
        self.docs.get(doc_id).map(|doc| (doc.log_size(), doc.snapshot_size())).unwrap_or((0, 0))
    }

    /// The snapshot (if its seq is greater than `after_seq`), every update
    /// after `max(after_seq, snapshot.seq)` in ascending order, and the
    /// document's head (0 if it doesn't exist or is empty). A range that
    /// would start inside a group starts at its first part: a group is
    /// applied whole or not at all.
    pub async fn fetch(&self, doc_id: &str, after_seq: u64) -> Result<Fetched> {
        let Some(doc) = self.docs.get(doc_id) else {
            return Ok(Fetched::default());
        };

        let snapshot = doc.snapshot.clone().filter(|snapshot| snapshot.seq > after_seq);
        let baseline = snapshot.as_ref().map(|snapshot| snapshot.seq).unwrap_or(after_seq).max(after_seq);

        let mut start = doc.entries.iter().position(|e| e.seq > baseline).unwrap_or(doc.entries.len());
        if let Some(part) = doc.entries.get(start).and_then(|e| e.part) {
            while start > 0 && doc.entries[start - 1].part.is_some_and(|p| p.group == part.group) {
                start -= 1;
            }
        }
        let mut updates = Vec::new();
        for entry in &doc.entries[start..] {
            updates.push(StoredEntry { seq: entry.seq, blob: doc.read_entry(&self.disk, entry).await?, part: entry.part });
        }

        Ok(Fetched { snapshot, updates, head: doc.head })
    }

    /// Store a snapshot covering every update up to and including
    /// `upto_seq`, dropping log entries at or below it (rewriting the log
    /// atomically). Refused if `upto_seq` is beyond the document's head, or
    /// `blob` exceeds [`MAX_BLOB_BYTES`].
    pub async fn snapshot(&mut self, doc_id: &str, upto_seq: u64, blob: Vec<u8>) -> Result<()> {
        if blob.len() > blob_limit() {
            return Err(StoreError::VaultBlobTooLarge { size: blob.len() });
        }
        self.store_snapshot(doc_id, StoredSnapshot { seq: upto_seq, blobs: vec![blob], group: None }).await
    }

    /// Take one part of a snapshot sent in parts. The snapshot held is
    /// replaced only when the last part arrives (answering `true`), so a
    /// half-uploaded one never replaces a whole one. Its first part is
    /// judged as a whole snapshot is: beyond the head is refused, not newer
    /// than the one held is taken and dropped.
    pub async fn snapshot_part(&mut self, doc_id: &str, upto_seq: u64, part: PartMeta, blob: Vec<u8>) -> Result<bool> {
        let mut ignored = false;
        if part.index == 0 {
            let head = self.docs.get(doc_id).map(|doc| doc.head).unwrap_or(0);
            if upto_seq > head {
                return Err(StoreError::InvalidOperation(format!("upto_seq {} is beyond document {}'s head {}", upto_seq, doc_id, head)));
            }
            ignored = self.docs.get(doc_id).and_then(|doc| doc.snapshot.as_ref()).is_some_and(|held| held.seq >= upto_seq);
        }
        let Some((kind, blobs)) = self.take_part(doc_id, part, PendingKind::Snapshot { upto_seq, ignored }, blob)? else {
            return Ok(false);
        };
        if matches!(kind, PendingKind::Snapshot { ignored: true, .. }) {
            return Ok(false);
        }
        self.store_snapshot(doc_id, StoredSnapshot { seq: upto_seq, blobs, group: Some(part.group) }).await?;
        Ok(true)
    }

    async fn store_snapshot(&mut self, doc_id: &str, snapshot: StoredSnapshot) -> Result<()> {
        let upto_seq = snapshot.seq;
        let dir = self.doc_dir(doc_id);
        let doc = self.docs.entry(doc_id.to_string()).or_insert_with(|| VaultDoc::empty(dir));

        if upto_seq > doc.head {
            return Err(StoreError::InvalidOperation(format!(
                "upto_seq {} is beyond document {}'s head {}", upto_seq, doc_id, doc.head
            )));
        }
        // Not newer than the snapshot already held: keep that one. The log at
        // or below it is gone, so replacing it with an older device's state
        // would put a snapshot covering less in front of a log that no longer
        // has the difference. Not an error: two devices racing to snapshot is
        // ordinary, and the slower one has nothing to do.
        if let Some(held) = &doc.snapshot {
            if held.seq >= upto_seq {
                return Ok(());
            }
        }

        self.disk.create_dir_all(&doc.dir).await?;
        atomic_write(&self.disk, &doc.dir.join("snapshot"), snapshot.encode()).await?;
        doc.snapshot = Some(snapshot);

        // Drop every entry at or below the new snapshot, rewriting the log
        // atomically with only what's left (reading each kept entry's bytes
        // from the *old* log before it's replaced).
        if doc.entries.iter().any(|e| e.seq <= upto_seq) {
            let keep: Vec<LogEntryMeta> = doc.entries.iter().copied().filter(|e| e.seq > upto_seq).collect();
            let mut new_log = Vec::new();
            let mut new_entries = Vec::with_capacity(keep.len());
            for entry in &keep {
                let bytes = doc.read_entry(&self.disk, entry).await?;
                let offset = new_log.len() as u64;
                new_log.extend_from_slice(&LogEntryMeta::record(entry.seq, entry.part, &bytes));
                new_entries.push(LogEntryMeta { seq: entry.seq, offset, len: bytes.len() as u32, part: entry.part });
            }
            atomic_write(&self.disk, &doc.dir.join("log"), &new_log).await?;
            doc.entries = new_entries;
        }

        Ok(())
    }

    /// Every document this store has, with its head, snapshot seq (0 = no
    /// snapshot) and data key id (when it has keys). Order is unspecified.
    pub fn list_docs(&self) -> Vec<VaultDocSummary> {
        self.docs
            .iter()
            .map(|(doc_id, doc)| VaultDocSummary {
                doc_id: doc_id.clone(),
                head: doc.head,
                snapshot_seq: doc.snapshot.as_ref().map(|snapshot| snapshot.seq).unwrap_or(0),
                dek_id: doc.keys.as_ref().map(|k| k.dek_id),
            })
            .collect()
    }

    /// Whether this store holds `doc_id` at all (a log, a snapshot or keys).
    pub fn has_doc(&self, doc_id: &str) -> bool {
        self.docs.contains_key(doc_id)
    }

    /// Whether `doc_id` has ever been given a blob. Keys alone (set ahead of
    /// a first blob that then never came) protect nothing yet.
    pub fn has_blobs(&self, doc_id: &str) -> bool {
        self.docs.get(doc_id).is_some_and(|doc| doc.head > 0 || doc.snapshot.is_some())
    }

    // ── State reports (docs/CONVERGENCE_CONTRACT.md section 1) ───────────

    /// Store `device`'s state report of `doc_id`, replacing the one it sent
    /// before. Only for a document that has a log: a report is about what a
    /// device holds of what the log carries, and a report must never be what
    /// brings a document into being. Past [`MAX_REPORTS_PER_DOC`] devices,
    /// the oldest report goes.
    pub async fn set_report(&mut self, doc_id: &str, device: &str, blob: Vec<u8>, at: DateTime<Utc>, account: Option<String>) -> Result<()> {
        if blob.len() > MAX_REPORT_BYTES {
            return Err(StoreError::InvalidOperation(format!(
                "a state report of {} bytes exceeds the limit of {} bytes",
                blob.len(),
                MAX_REPORT_BYTES
            )));
        }
        if device.is_empty() || device.len() > MAX_DEVICE_ID_BYTES {
            return Err(StoreError::InvalidOperation(format!("a device id must be 1 to {} bytes", MAX_DEVICE_ID_BYTES)));
        }
        if !self.has_blobs(doc_id) {
            return Err(StoreError::InvalidOperation(format!("document {} has no log to report on", doc_id)));
        }
        let doc = self.docs.get_mut(doc_id).expect("a document with blobs is held");
        doc.reports.insert(device.to_string(), StoredReport { device: device.to_string(), blob, at, account });
        while doc.reports.len() > MAX_REPORTS_PER_DOC {
            let Some(oldest) = doc.reports.values().min_by_key(|r| r.at).map(|r| r.device.clone()) else { break };
            doc.reports.remove(&oldest);
        }
        doc.save_reports(&self.disk).await
    }

    /// Every device's latest report of `doc_id` (none for a document this
    /// store does not hold). Order is unspecified.
    pub fn reports(&self, doc_id: &str) -> Vec<StoredReport> {
        self.docs.get(doc_id).map(|doc| doc.reports.values().cloned().collect()).unwrap_or_default()
    }
}
