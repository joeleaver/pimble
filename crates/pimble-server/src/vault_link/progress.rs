//! What the remote is known to hold
//!
//! The hosted twin stores ciphertext: it has no state vector to answer with,
//! so "what does the remote lack?" cannot be asked of it the way a plain sync
//! link asks. The link keeps the answer itself, per document, in the `vault`
//! section of `sync-state.json` in the store's state directory (`<data dir>/
//! pimble/stores/<store id>/`, this computer's alone; `vault-link.json` before
//! 2026-11-22, in the store's folder before 2026-11-19,
//! docs/STORE_FOLDERS_CONTRACT.md rule 1):
//!
//! - `pushed_sv`: a state vector everything up to which is known to be on the
//!   remote. It advances with every update this link appends or pulls, and only
//!   when the update continues from what is already known
//!   (`pimble_crdt::advance_state_vector`), so it can lag but never overstate.
//!   A lagging vector costs a slightly larger catch-up push; an overstated one
//!   would skip structs for good.
//! - `dirty`: documents that changed locally while no connection was up, or
//!   whose push failed. Needed beside the state vector because a deletion moves
//!   no clock: a document edited only by deleting looks identical by vector.
//!
//! Until 2026-09-17 a reconnect pulled what it had missed and pushed only
//! documents the remote had never seen, so an edit made while the link was down
//! (a hosted-server restart is enough) never left the machine. Every later edit
//! from that device depends on it, and every other device held those as pending
//! and showed none of them: the desktop's typing never reached the web app.

use super::*;

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct ProgressFile {
    /// Which logs the rest of this section (and `link.last_seq`) is
    /// about: `vaultListDocs`'s `epoch` as last read. `None` in a file from
    /// before epochs, and for a remote that names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) epoch: Option<String>,
    #[serde(default)]
    pub(super) pushed_sv: HashMap<String, String>,
    #[serde(default)]
    pub(super) dirty: BTreeSet<String>,
    #[serde(default)]
    pub(super) dirty_all: bool,
    #[serde(default)]
    pub(super) cursor_version: u32,
    /// Documents from before data keys that this device gave one (they came
    /// under a share) and whose snapshot under it is not confirmed yet. The
    /// earlier blobs are under the store key, which no recipient holds;
    /// only a snapshot under the data key, replacing them, makes the
    /// document readable to the share. Written before the keys are set, so
    /// a crash in between is finished by the next pass
    /// ([`LinkSession::finish_rekey`]).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) rekeying: BTreeSet<String>,
}

pub(super) struct Progress {
    /// The clock its saves and reports are due by, and what waits on it.
    pub(super) runtime: Runtime,
    /// The store's state directory, where the link's state is one record
    /// (`pimble_store::sync_state`, `sync-state.json`). `None` keeps it in
    /// memory (a store with no state directory; never on a server).
    pub(super) state_dir: Option<PathBuf>,
    /// The disk the record is on.
    pub(super) disk: pimble_host::Disk,
    /// Whose documents the cursors are about, to put them on the disk before
    /// a cursor that covers changes to them is written.
    pub(super) manager: Arc<tokio::sync::RwLock<pimble_store::StoreManager>>,
    pub(super) file: ProgressFile,
    pub(super) unsaved: bool,
    /// How far into each document's log this device has read without a gap.
    /// Rebuilt at every reconcile from [`Progress::last_seq`], which holds
    /// exactly `VaultCursor::applied_through` (a restart loses only the
    /// entries noted beyond a gap, which are fetched again and merge to
    /// nothing).
    pub(super) cursors: HashMap<String, VaultCursor>,
    /// Each document's `applied_through` as this process has applied it: what
    /// the next reconcile reads from. Written to the record's `link.last_seq`
    /// only after the documents whose cursor moved are on the disk
    /// ([`Progress::save_if_unsaved`]), so a crash between applying an entry
    /// and writing its document can never leave a cursor past what the disk
    /// holds (docs/ONE_CODEBASE_CONTRACT.md wave 0: before it, the cursor was
    /// written at once and the document 750 ms later, and a crash in between
    /// left entries "read" that this device never held again).
    pub(super) last_seq: HashMap<String, u64>,
    /// What the record holds of `last_seq`.
    pub(super) last_seq_saved: HashMap<String, u64>,
    /// When the cursors that moved are written (a moment after the first
    /// one moved, by which time the content flush has usually written their
    /// documents already).
    pub(super) cursor_save_due: Option<Instant>,
    /// Each document's snapshot number as last known, for deciding when the
    /// next one is due.
    pub(super) snapshot_seqs: HashMap<String, u64>,
    /// The documents' data keys, in memory only.
    pub(super) keyring: Keyring,
    /// Whether the remote takes snapshots and appends in parts, as its
    /// `vaultListDocs` said at this connection's reconcile.
    pub(super) parts_ok: bool,
    /// Each document's log and snapshot sizes on the remote, as its last
    /// append's answer gave them.
    pub(super) sizes: HashMap<String, LogSizes>,
    /// The parts of groups announced live and not all here yet.
    pub(super) parts: PartBuffer,
    /// The documents held back, and why (shared with the handle).
    pub(super) waiting: Waiting,
    /// Whether this server's links report and compare at all
    /// (`ServerConfig::vault_reports`).
    pub(super) reports_enabled: bool,
    /// Whether the remote takes state reports, as this connection found.
    pub(super) reports_ok: bool,
    /// When each document's report is due: 5 s after the last change to it.
    pub(super) report_due: HashMap<String, Instant>,
    /// What the remote holds of this device's reports, as this connection has
    /// seen it (read back at connect, then what it stored): a report that
    /// says the same again is not sent.
    pub(super) reported: HashMap<String, Vec<u8>>,
    /// This computer's device id in the store, for its state reports
    /// (docs/CONVERGENCE_CONTRACT.md section 1): random, kept in the record's
    /// `device` section outside the store's folder (`crate::devices`), so two
    /// computers syncing one folder through Dropbox are two devices. Never
    /// the account id.
    pub(super) device: String,
    /// Which other devices' reports this computer has answered with an
    /// append, at which vector and delete digest (`pimble_rpc::vault::Comparing`):
    /// kept beside the device id, so a report that never moves (a replica
    /// removed) is answered once and not at every connect. Forgotten with
    /// the logs.
    pub(super) answered: protocol::Comparing,
    pub(super) answered_unsaved: bool,
    pub(super) store_id: StoreId,
    /// What the other devices last said they hold of each document, as this
    /// connection heard it (document -> device -> report).
    pub(super) heard: HashMap<String, HashMap<String, Heard>>,
    /// The documents that differ now, each with since when, for how long
    /// while connected, and why (section 4); the ones that have lasted
    /// long enough are out of step (`Waiting::set_out_of_step_all`).
    pub(super) steps: HashMap<NodeId, Candidate>,
    /// What waits parked here and since when, and what was set aside
    /// (section 5): this computer's, in the store's state directory.
    pub(super) convergence: Convergence,
    /// How long after a change a document's report goes.
    pub(super) report_debounce: Duration,
    /// What each document was last sent again whole as (its report), so a
    /// repair loop that cannot settle sends the same thing once
    /// (docs/CONVERGENCE_CONTRACT.md wave 3: 2026-11-20, a device re-sent one
    /// document four times on a gap nobody could fill).
    pub(super) resent: HashMap<String, Vec<u8>>,
    /// The (what the remote was known to hold, what this device held) of each
    /// document's last catch-up: the same pair again is the same diff again.
    pub(super) caught_up: HashMap<String, (Vec<u8>, Vec<u8>)>,
    /// Each document's head as the remote last listed it (the reconcile, or
    /// the last [`recheck`]).
    pub(super) listed_heads: HashMap<String, u64>,
    /// What the remote reads and writes, as its `serverInfo` said at this
    /// connection: nothing is sent it above what it reads, and what it sends
    /// is never taken to be below what it writes (`crate::format_link`).
    pub(super) remote: pimble_core::format::Formats,
}


impl Progress {
    pub(super) async fn load(handler: &RpcHandler, store_id: StoreId) -> Self {
        let manager = handler.store_manager_handle();
        let (state_dir, last_seq) = {
            let manager = manager.read().await;
            // This computer's, in the store's state directory, never in the
            // store's folder (docs/STORE_FOLDERS_CONTRACT.md rule 1).
            let last_seq = match manager.read_sync_config(store_id).await {
                Ok(Some(config)) => config.last_seq,
                _ => HashMap::new(),
            };
            (manager.state_dir(store_id), last_seq)
        };
        let disk = handler.disk().clone();
        let record = match &state_dir {
            Some(dir) => sync_state::read(&disk, dir).await,
            None => serde_json::Map::new(),
        };
        let convergence = Convergence::of(record.get(sync_state::CONVERGENCE));
        let report_debounce = handler.link_faults().and_then(|f| f.report_debounce()).unwrap_or(Duration::from_millis(protocol::REPORT_DEBOUNCE_MS));
        let entry = handler.devices().entry(store_id, state_dir.as_deref()).await;
        let file = match record.get(sync_state::VAULT) {
            Some(value) => serde_json::from_value(value.clone()).unwrap_or_else(|e| {
                warn!("Vault link for store {}: unreadable {} section ({}); starting over", store_id, sync_state::VAULT, e);
                ProgressFile::default()
            }),
            None => ProgressFile::default(),
        };
        Self {
            runtime: handler.runtime().clone(),
            state_dir,
            disk,
            manager,
            file,
            unsaved: false,
            cursors: HashMap::new(),
            last_seq_saved: last_seq.clone(),
            last_seq,
            cursor_save_due: None,
            snapshot_seqs: HashMap::new(),
            keyring: Keyring::default(),
            parts_ok: false,
            sizes: HashMap::new(),
            parts: PartBuffer::default(),
            waiting: Waiting::default(),
            reports_enabled: handler.vault_reports(),
            reports_ok: false,
            report_due: HashMap::new(),
            reported: HashMap::new(),
            device: entry.device,
            answered: entry.answered,
            answered_unsaved: false,
            store_id,
            heard: HashMap::new(),
            steps: HashMap::new(),
            convergence,
            report_debounce,
            resent: HashMap::new(),
            caught_up: HashMap::new(),
            listed_heads: HashMap::new(),
            remote: pimble_core::format::Formats::UNANNOUNCED,
        }
    }

    /// `device`'s report of `doc` was answered at `reported`.
    pub(super) fn note_answered(&mut self, doc: &str, device: &str, reported: &protocol::Report) {
        self.answered.answered(doc, device, reported);
        self.answered_unsaved = true;
    }

    /// A change to a document, whoever made it (this device, or another's
    /// applied here): its report is due a debounce from now.
    pub(super) fn note_report_due(&mut self, store_id: StoreId, change: &LocalChange) {
        let LocalChange::Store(notif) = change else { return };
        if notif.store_id != store_id {
            return;
        }
        if let Some(node_id) = document_of(&notif.change_kind) {
            self.report_is_due(node_id);
        }
    }

    /// `node_id` changed: its report is due a debounce from now.
    pub(super) fn report_is_due(&mut self, node_id: NodeId) {
        if !self.reports_ok {
            return;
        }
        let due = self.runtime.now() + self.report_debounce;
        self.report_due.insert(VaultDocId::Node(node_id).as_str(), due);
    }

    /// The soonest report due, if any.
    pub(super) fn next_report_due(&self) -> Option<Instant> {
        self.report_due.values().min().copied()
    }

    /// The documents whose reports are due now, taken off the list.
    pub(super) fn take_due_reports(&mut self) -> Vec<VaultDocId> {
        let now = self.runtime.now();
        let due: Vec<String> = self.report_due.iter().filter(|(_, at)| **at <= now).map(|(doc, _)| doc.clone()).collect();
        due.into_iter().filter_map(|doc| {
            self.report_due.remove(&doc);
            VaultDocId::parse(&doc)
        }).collect()
    }

    pub(super) fn cursor(&mut self, doc_id: &VaultDocId) -> &mut VaultCursor {
        self.cursors.entry(doc_id.as_str()).or_default()
    }

    /// The remote's logs are other logs than the ones this device read (see
    /// `ProgressFile::epoch`): where each was read to, what the remote was
    /// known to hold and the data keys of the documents as they were are
    /// all forgotten. Every document is read from the start (a merge
    /// repeated is nothing) and offered whole (what the remote already has
    /// of it merges to nothing there).
    pub(super) async fn forget_remote_logs(&mut self, store_id: StoreId) {
        self.file.pushed_sv.clear();
        self.file.dirty.clear();
        self.file.dirty_all = true;
        self.file.rekeying.clear();
        self.answered.forget();
        self.answered_unsaved = true;
        self.cursors.clear();
        self.snapshot_seqs.clear();
        self.keyring = Keyring::default();
        self.unsaved = true;
        self.last_seq.clear();
        // Forgetting goes on the disk at once: nothing has to be flushed
        // before a cursor goes back.
        self.save_if_unsaved().await;
        if !self.last_seq_saved.is_empty() {
            warn!("Vault link for store {}: could not forget where the old logs were read to; they are read from there until it can", store_id);
        }
    }

    /// `doc_id`'s log is to be read again from the start: its file here was
    /// written over with an older copy, and its entries before the read
    /// position hold what was lost. Forgotten on the disk at once, so a
    /// restart before the read reads from the start too.
    pub(super) async fn read_again(&mut self, doc_id: &VaultDocId) {
        let key = doc_id.as_str();
        self.cursors.remove(&key);
        self.last_seq.remove(&key);
        self.save_if_unsaved().await;
    }

    /// `doc_id`'s cursor moved: what it has been read through is kept, and
    /// written a moment from now (after its document is on the disk).
    pub(super) fn note_cursor(&mut self, doc_id: &VaultDocId) {
        let applied_through = self.cursor(doc_id).applied_through();
        let key = doc_id.as_str();
        if self.last_seq.get(&key).copied().unwrap_or(0) == applied_through {
            return;
        }
        self.last_seq.insert(key, applied_through);
        self.cursor_save_due.get_or_insert_with(|| self.runtime.now() + CURSOR_SAVE_AFTER);
    }

    /// Where `doc_id`'s log has been read to without a gap, as this process
    /// knows it (0 when never).
    pub(super) fn last_seq(&self, doc_id: &VaultDocId) -> u64 {
        self.last_seq.get(&doc_id.as_str()).copied().unwrap_or(0)
    }

    pub(super) fn snapshot_seq(&self, doc_id: &VaultDocId) -> u64 {
        self.snapshot_seqs.get(&doc_id.as_str()).copied().unwrap_or(0)
    }

    pub(super) fn note_snapshot(&mut self, doc_id: &VaultDocId, seq: u64) {
        let held = self.snapshot_seqs.entry(doc_id.as_str()).or_insert(0);
        *held = (*held).max(seq);
    }

    /// The state vector the remote is known to hold for `doc_id` (empty when
    /// nothing is recorded: a replica from before this file existed pushes
    /// each document's whole state once, which is also what heals one whose
    /// earlier edits never left).
    pub(super) fn known(&self, doc_id: &VaultDocId) -> Vec<u8> {
        self.file
            .pushed_sv
            .get(&doc_id.as_str())
            .and_then(|b64| STANDARD.decode(b64).ok())
            .unwrap_or_else(pimble_crdt::empty_state_vector)
    }

    pub(super) fn set_known(&mut self, doc_id: &VaultDocId, state_vector: &[u8]) {
        let encoded = STANDARD.encode(state_vector);
        if self.file.pushed_sv.get(&doc_id.as_str()) != Some(&encoded) {
            self.file.pushed_sv.insert(doc_id.as_str(), encoded);
            self.unsaved = true;
        }
    }

    /// `update` is on the remote (this link appended it, or pulled it).
    pub(super) fn advance(&mut self, doc_id: &VaultDocId, update: &[u8]) {
        match pimble_crdt::advance_state_vector(&self.known(doc_id), update) {
            Ok(state_vector) => self.set_known(doc_id, &state_vector),
            Err(e) => debug!("Vault link: could not advance the known state of {:?}: {}", doc_id, e),
        }
    }

    /// Whether this device has on record that the remote held `doc_id`: it
    /// read some of its log, or sent some of it. Both are kept for as long as
    /// the logs are the same ones ([`Progress::forget_remote_logs`]).
    pub(super) fn was_on_remote(&self, doc_id: &VaultDocId) -> bool {
        self.file.pushed_sv.contains_key(&doc_id.as_str()) || self.last_seq(doc_id) > 0
    }

    pub(super) fn is_dirty(&self, doc_id: &VaultDocId) -> bool {
        self.file.dirty_all || self.file.dirty.contains(&doc_id.as_str())
    }

    pub(super) fn mark_dirty(&mut self, doc_id: &VaultDocId) {
        if self.file.dirty.insert(doc_id.as_str()) {
            self.unsaved = true;
        }
    }

    pub(super) fn mark_all_dirty(&mut self) {
        if !self.file.dirty_all {
            self.file.dirty_all = true;
            self.unsaved = true;
        }
    }

    pub(super) fn clear_dirty(&mut self, doc_id: &VaultDocId) {
        if self.file.dirty.remove(&doc_id.as_str()) {
            self.unsaved = true;
        }
    }

    pub(super) fn clear_all_dirty(&mut self) {
        if self.file.dirty_all || !self.file.dirty.is_empty() {
            self.file.dirty_all = false;
            self.file.dirty.clear();
            self.unsaved = true;
        }
    }

    /// Record a local change seen while no connection could carry it.
    pub(super) fn note(&mut self, store_id: StoreId, link_id: &str, change: &LocalChange) {
        if let Some(doc_id) = changed_doc(store_id, link_id, change) {
            self.mark_dirty(&doc_id);
        }
    }

    /// Write what changed of the link's state, as one atomic, durable write of
    /// the record (`pimble_store::sync_state`): the `vault`, `convergence`
    /// and `device` sections, and the cursors (`link.last_seq`). A cursor that
    /// moved forward is written only after its document is on the disk
    /// (`StoreManager::flush_nodes_durably`); when that fails the cursors stay
    /// as the record had them, which only means reading again. Best effort:
    /// bookkeeping, never fatal.
    pub(super) async fn save_if_unsaved(&mut self) {
        let cursors_moved = self.last_seq != self.last_seq_saved;
        if !(self.unsaved || self.convergence.unsaved || self.answered_unsaved || cursors_moved) {
            return;
        }
        let Some(state_dir) = self.state_dir.clone() else {
            // Kept in memory only.
            self.unsaved = false;
            self.convergence.unsaved = false;
            self.answered_unsaved = false;
            self.last_seq_saved = self.last_seq.clone();
            self.cursor_save_due = None;
            return;
        };
        let mut cursors = cursors_moved.then(|| self.last_seq.clone());
        if let Some(moved) = &cursors {
            let forward: Vec<NodeId> = moved
                .iter()
                .filter(|(doc, seq)| self.last_seq_saved.get(*doc).is_none_or(|saved| saved < *seq))
                .filter_map(|(doc, _)| match VaultDocId::parse(doc) {
                    Some(VaultDocId::Node(id)) => Some(id),
                    _ => None,
                })
                .collect();
            if !forward.is_empty() {
                if let Err(e) = self.manager.write().await.flush_nodes_durably(self.store_id, &forward).await {
                    debug!("Vault link for store {}: its documents could not be put on the disk ({}); the read positions wait", self.store_id, e);
                    cursors = None;
                }
            }
        }
        let vault = self.unsaved.then(|| serde_json::to_value(&self.file));
        let convergence = self.convergence.unsaved.then(|| serde_json::to_value(&self.convergence.file));
        let answered = self.answered_unsaved.then(|| crate::devices::DeviceEntry { device: self.device.clone(), answered: self.answered.clone() });
        let written = sync_state::update(&self.disk, &state_dir, |record| {
            if let Some(Ok(vault)) = vault {
                record.insert(sync_state::VAULT.to_string(), vault);
            }
            if let Some(Ok(convergence)) = convergence {
                record.insert(sync_state::CONVERGENCE.to_string(), convergence);
            }
            if let Some(entry) = &answered {
                entry.put(record);
            }
            if let Some(cursors) = &cursors {
                let mut link = match record.remove(sync_state::LINK) {
                    Some(serde_json::Value::Object(link)) => link,
                    _ => serde_json::Map::new(),
                };
                if cursors.is_empty() {
                    link.remove("last_seq");
                } else if let Ok(value) = serde_json::to_value(cursors) {
                    link.insert("last_seq".to_string(), value);
                }
                if !link.is_empty() {
                    record.insert(sync_state::LINK.to_string(), serde_json::Value::Object(link));
                }
            }
        })
        .await;
        match written {
            Ok(()) => {
                self.unsaved = false;
                self.convergence.unsaved = false;
                self.answered_unsaved = false;
                if let Some(cursors) = cursors {
                    self.last_seq_saved = cursors;
                }
                self.cursor_save_due = (self.last_seq != self.last_seq_saved).then(|| self.runtime.now() + CURSOR_SAVE_AFTER);
            }
            Err(e) => {
                debug!("Vault link for store {}: could not write {}: {}", self.store_id, sync_state::path(&state_dir).display(), e);
                self.cursor_save_due = Some(self.runtime.now() + CURSOR_SAVE_AFTER);
            }
        }
    }
}

/// Forget what the remote was known to hold: the store is no longer linked to
/// that twin, and a record kept for one remote would overstate what another
/// holds. Called when a store is unlinked or linked elsewhere: the record's
/// `vault` and `convergence` sections go, the cursors (`link.last_seq`) with
/// them, and what was answered (it was answered in that twin's logs); the
/// device id stays.
pub(crate) async fn forget_progress(handler: &RpcHandler, store_id: StoreId) {
    let state_dir = handler.store_manager_handle().read().await.state_dir(store_id);
    let Some(state_dir) = state_dir else { return };
    let forgotten = sync_state::update(handler.disk(), &state_dir, |record| {
        record.remove(sync_state::VAULT);
        record.remove(sync_state::CONVERGENCE);
        if let Some(serde_json::Value::Object(link)) = record.get_mut(sync_state::LINK) {
            link.remove("last_seq");
        }
        if let Some(mut entry) = crate::devices::DeviceEntry::of(record) {
            entry.answered = protocol::Comparing::default();
            entry.put(record);
        }
    })
    .await;
    if let Err(e) = forgotten {
        warn!("Store {}: could not forget what its last remote held: {}", store_id, e);
    }
}

/// Which vault document a local change touches, if it is one this link would
/// push: this store's, about a document, and not this link's own apply coming
/// back around.
pub(super) fn changed_doc(store_id: StoreId, link_id: &str, change: &LocalChange) -> Option<VaultDocId> {
    let LocalChange::Store(notif) = change else { return None };
    if notif.store_id != store_id || notif.source_client_id.as_deref() == Some(link_id) {
        return None;
    }
    document_of(&notif.change_kind).map(VaultDocId::Node)
}

/// The node document a notification is about, when it is about one (the
/// link's and the mounts' states are derived and never pushed; a
/// `VaultAppended` is the remote's, never a local change).
pub(super) fn document_of(kind: &StoreChangeKind) -> Option<NodeId> {
    match kind {
        StoreChangeKind::NodeCreated { node_id, .. }
        | StoreChangeKind::NodeDeleted { node_id, .. }
        | StoreChangeKind::NodeMoved { node_id, .. }
        | StoreChangeKind::MetadataUpdated { node_id }
        | StoreChangeKind::AttachmentChanged { node_id, .. }
        | StoreChangeKind::ContentUpdated { node_id } => Some(*node_id),
        StoreChangeKind::TreeStructure { node_ids } => node_ids.first().copied(),
        StoreChangeKind::VaultAppended { .. }
        | StoreChangeKind::VaultReported { .. }
        | StoreChangeKind::SyncStateChanged { .. }
        | StoreChangeKind::MountStateChanged { .. }
        | StoreChangeKind::ShareStateChanged { .. }
        | StoreChangeKind::SharesEnded { .. }
        | StoreChangeKind::AccessChanged
        | StoreChangeKind::PeopleChanged
        | StoreChangeKind::IndexStateChanged { .. } => None,
    }
}
