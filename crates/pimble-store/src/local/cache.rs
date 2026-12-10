//! Documents at rest (docs/DOCS_AT_REST_CONTRACT.md section 4): which of a
//! store's held documents are decoded, and moving them between memory and
//! their files. A document at rest is its entry in the tree's index and its
//! file in `nodes/`; it is woken (read, merged with this computer's private
//! copy, checked against what the store last read or wrote) when a write
//! needs it, read without waking
//! (`peek`) when a reader only looks, and put back to rest when it is clean,
//! nobody has it open, and the store is over its budget.

use std::collections::{HashMap, HashSet};
use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pimble_core::NodeId;
use pimble_crdt::{state_vector_exceeds, CrdtError, Entry, HeldDoc, NodeDoc, NodeUpdateEffect, Tree, Woke};
use pimble_host::Runtime;
use tracing::{error, warn};

use super::folder::{content_hash, FolderMerge};
use super::LocalStore;
use crate::error::{Result, StoreError};

/// How many documents one call of [`LocalStore::resident`] may wake in turn
/// before it gives up: each round wakes at least one more, and no operation
/// names more than a handful of rounds' worth, so reaching it is a bug.
const ROUNDS: usize = 8;

/// How many files a wake reads at once (as the open does).
const READ_AHEAD: usize = 16;

/// How often a file that does not load is read again, and how long apart: a
/// tool that writes in place may be half way through it (Pimble writes by
/// rename, so its own files never are).
const LOAD_TRIES: usize = 3;
const LOAD_PAUSE: Duration = Duration::from_millis(50);

/// What one store keeps about its documents' residency.
pub(crate) struct Cache {
    runtime: Runtime,
    /// The documents someone has open (presence): never put to rest.
    open: HashSet<NodeId>,
    /// Per resident document, the tick it was last used at. Raised through
    /// `&self` too (a peek), hence atomic.
    used: HashMap<NodeId, AtomicU64>,
    /// Per held document, the length of its file as last read or written:
    /// what the budget counts.
    weight: HashMap<NodeId, u64>,
    /// The clock the ticks come from: the manager's, shared by every store it
    /// holds, so least recently used means the same across them.
    clock: Arc<AtomicU64>,
    /// The budget: what this store trims itself to after a write, and what
    /// its manager trims every store it holds to together at a flush. Shared
    /// with the manager, which sets it.
    budget: Arc<AtomicU64>,
    /// Documents whose file turned out to hold less than their entry said
    /// (section 5), for the server to have its links reconcile again.
    regressed: Vec<NodeId>,
}

impl Cache {
    pub(crate) fn new(runtime: &Runtime) -> Self {
        Self {
            runtime: runtime.clone(),
            open: HashSet::new(),
            used: HashMap::new(),
            weight: HashMap::new(),
            clock: Arc::new(AtomicU64::new(0)),
            budget: Arc::new(AtomicU64::new(crate::initial_doc_budget())),
            regressed: Vec::new(),
        }
    }

    fn tick(&self) -> u64 {
        self.clock.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Raise `id`'s tick (a resident document used now).
    fn touch(&self, id: NodeId) {
        if let Some(used) = self.used.get(&id) {
            used.store(self.tick(), Ordering::Relaxed);
        }
    }

    fn resident_now(&mut self, id: NodeId) {
        let tick = self.tick();
        self.used.insert(id, AtomicU64::new(tick));
    }

    /// Record what is known of a held document's file: its length.
    fn weigh(&mut self, id: NodeId, length: usize) {
        self.weight.insert(id, length as u64);
    }
}

/// A document read for a moment ([`LocalStore::peek`]): the resident one, or
/// one decoded from its file that the reader drops when done.
pub enum Peeked<'a> {
    Resident(&'a HeldDoc),
    Read(NodeDoc),
}

impl Deref for Peeked<'_> {
    type Target = HeldDoc;

    fn deref(&self) -> &HeldDoc {
        match self {
            Peeked::Resident(doc) => doc,
            Peeked::Read(doc) => doc.as_ref(),
        }
    }
}

impl AsRef<HeldDoc> for Peeked<'_> {
    fn as_ref(&self) -> &HeldDoc {
        self
    }
}

/// One evictable document: its tick, its id, its weight.
pub(crate) type Evictable = (u64, NodeId, u64);

impl LocalStore {
    /// Run `op` on the tree, waking whatever it says it needs at rest
    /// (`CrdtError::AtRest`) and running it again: the one way a write
    /// reaches the tree (docs/DOCS_AT_REST_CONTRACT.md section 4). A refusal
    /// changes nothing, so running again is safe. Nothing is marked dirty
    /// here: the caller marks what the answer names. A store with no manager
    /// trims itself after.
    pub(crate) async fn resident<T>(&mut self, mut op: impl FnMut(&mut Tree) -> pimble_crdt::Result<T>) -> Result<T> {
        for _ in 0..ROUNDS {
            match op(&mut self.tree) {
                Err(CrdtError::AtRest(ids)) => self.wake(&ids).await?,
                answer => return answer.map_err(StoreError::from),
            }
        }
        // Still refused after every round: a bug, answered as the refusal.
        op(&mut self.tree).map_err(StoreError::from)
    }

    /// Decode each of `ids` held at rest from its file, merged with this
    /// computer's private copy, and hold it resident. One resident or not
    /// held is skipped. A file that is gone, or still does not load after a
    /// few tries, is an error naming the document: a held node is never
    /// stood in for by an empty document (nor by its private copy, which is
    /// never the store's truth).
    pub async fn wake(&mut self, ids: &[NodeId]) -> Result<()> {
        let mut seen = HashSet::new();
        let at_rest: Vec<NodeId> =
            ids.iter().copied().filter(|&id| self.tree.is_held(id) && !self.tree.is_resident(id) && seen.insert(id)).collect();
        for chunk in at_rest.chunks(READ_AHEAD) {
            let this = &*self;
            let reads = futures::future::join_all(chunk.iter().map(|&id| async move {
                let (file, copy) = futures::join!(this.read_document(id), this.read_private_copy(id));
                file.map(|(bytes, doc)| (bytes, doc, copy))
            }))
            .await;
            for (&id, read) in chunk.iter().zip(reads) {
                let (bytes, doc, copy) = read?;
                self.wake_with(id, &bytes, doc, copy.as_deref())?;
            }
        }
        Ok(())
    }

    /// `id`'s file and the document it holds, read again a few times while
    /// it does not load.
    async fn read_document(&self, id: NodeId) -> Result<(Vec<u8>, NodeDoc)> {
        let path = self.node_doc_path(id);
        let mut tries = 0;
        loop {
            let bytes = self.disk.read(&path).await.map_err(|e| StoreError::DocumentUnreadable {
                store_id: self.id,
                node_id: id,
                reason: format!("could not be read: {e}"),
            })?;
            match NodeDoc::load(&bytes) {
                Ok(doc) => return Ok((bytes, doc)),
                Err(e) if tries + 1 >= LOAD_TRIES => {
                    return Err(StoreError::DocumentUnreadable { store_id: self.id, node_id: id, reason: format!("does not load: {e}") });
                }
                Err(_) => {
                    tries += 1;
                    self.cache.runtime.sleep(LOAD_PAUSE).await;
                }
            }
        }
    }

    /// Hold `doc`, decoded from `bytes` (its file), merged with `copy` (this
    /// computer's private copy of it, when there is one), for `id`, which is
    /// held at rest. A file this process wrote or read last is the document
    /// its entry came from; any other is another process's write, merged as
    /// the folder watch would merge it (section 5). A copy holding what the
    /// file lacks (a tool put an older file over it) makes the document
    /// dirty, so the next flush gives the file back what it lost.
    pub(super) fn wake_with(&mut self, id: NodeId, bytes: &[u8], mut doc: NodeDoc, copy: Option<&[u8]>) -> Result<()> {
        let hash = content_hash(bytes);
        let known = self.disk_hashes.get(&id) == Some(&hash);
        let copy_held_more = self.merge_private_copy(id, &mut doc, bytes, copy);
        let woke = self.tree.wake(id, doc).map_err(StoreError::from)?;
        self.disk_hashes.insert(id, hash);
        self.cache.weigh(id, bytes.len());
        self.cache.resident_now(id);
        if copy_held_more {
            warn!("Store {}: the file of document {id} lacked what this computer last wrote of it; merged back from this computer's copy", self.id);
            self.dirty.insert(id);
        }
        match woke {
            Woke::AsIndexed => Ok(()),
            Woke::Changed { before } => {
                // A file this process last read at open can hold less than the
                // copy (written over while the store was closed): the entry
                // came from that file, and the copy's part is the change.
                debug_assert!(
                    !known || copy_held_more,
                    "store {}: {id}'s file is the one last read or written, yet differs from its entry",
                    self.id
                );
                self.changed_while_at_rest(id, *before)
            }
        }
    }

    /// `id` woke from a file another process wrote while it rested (merged
    /// with this computer's private copy): what it added is a folder merge
    /// to announce, and a document that may hold less than the entry said,
    /// file and copy together, is one this store may have lost something of.
    fn changed_while_at_rest(&mut self, id: NodeId, before: Entry) -> Result<()> {
        let doc = self.tree.resident(id).ok_or(StoreError::NodeNotFound(id))?;
        let update = doc.diff_since(&before.state_vector).map_err(StoreError::from)?;
        let after = self.tree.entry(id).cloned().ok_or(StoreError::NodeNotFound(id))?;
        let lost = state_vector_exceeds(&before.state_vector, &after.state_vector).unwrap_or(true)
            || (before.state_vector == after.state_vector && before.deletes != after.deletes);
        if lost {
            error!(
                "Store {}: the file of document {id} was written over with an older copy while it rested, \
                 and this computer's own copy lacks it too; what the entry held beyond both is gone unless a peer has it",
                self.id
            );
            self.cache.regressed.push(id);
        }
        // What changed, as far as two entries can tell: the document's own
        // roots where they show in the entries, and content and data whenever
        // anything at all moved, since an entry does not say all of them.
        let moved = before.state_vector != after.state_vector || before.deletes != after.deletes;
        let effect = NodeUpdateEffect {
            changed: true,
            stored: true,
            structure: !Entry::stored_eq(&before, &after) || before.raw_children != after.raw_children || before.left != after.left,
            content: moved,
            data: moved,
        };
        self.folder_merges.push(FolderMerge { node_id: id, update, effect, before: Some(before), after: Some(after) });
        Ok(())
    }

    /// `id`'s document to read now, without making it resident: the resident
    /// one, or its file decoded for the caller alone, merged with this
    /// computer's private copy so that a file written over with an older one
    /// does not hide what this computer wrote. `None` when `id` is not held.
    /// A file another process changed is answered as it is, with the copy
    /// merged (docs/DOCS_AT_REST_CONTRACT.md section 4, "Reading without
    /// waking"); writing it back is the wake's, when one comes.
    pub async fn peek(&self, id: NodeId) -> Result<Option<Peeked<'_>>> {
        if let Some(doc) = self.tree.resident(id) {
            self.cache.touch(id);
            return Ok(Some(Peeked::Resident(doc)));
        }
        if !self.tree.is_held(id) {
            return Ok(None);
        }
        let (file, copy) = futures::join!(self.read_document(id), self.read_private_copy(id));
        let (bytes, mut doc) = file?;
        self.merge_private_copy(id, &mut doc, &bytes, copy.as_deref());
        Ok(Some(Peeked::Read(doc)))
    }

    /// The documents someone has open, which are never put to rest: set by
    /// the server from presence, whole, whenever it changes.
    pub fn set_open(&mut self, open: HashSet<NodeId>) {
        self.cache.open = open;
    }

    /// The documents this store holds resident that may be put to rest now:
    /// written since their last change and open to nobody.
    pub(crate) fn evictable(&self) -> Vec<Evictable> {
        self.cache
            .used
            .iter()
            .filter(|(id, _)| !self.dirty.contains(id) && !self.cache.open.contains(id))
            .map(|(&id, used)| (used.load(Ordering::Relaxed), id, self.cache.weight.get(&id).copied().unwrap_or(0)))
            .collect()
    }

    /// Put `id` to rest: only a clean document that nobody has open.
    pub(crate) fn rest(&mut self, id: NodeId) {
        debug_assert!(!self.dirty.contains(&id), "a dirty document is never put to rest");
        if self.dirty.contains(&id) || self.cache.open.contains(&id) {
            return;
        }
        self.tree.rest(id);
        self.cache.used.remove(&id);
    }

    /// Put to rest, least recently used first, the evictable documents over
    /// `budget` (bytes of file).
    pub(crate) fn trim_to(&mut self, budget: u64) {
        for id in over_budget(self.evictable(), budget) {
            self.rest(id);
        }
    }

    /// Trim this store to the budget: what every write ends with. Each store
    /// alone stays within it between flushes; the manager's trim at a flush
    /// brings all of them together within it (`StoreManager::trim`).
    pub fn trim(&mut self) {
        self.trim_to(self.cache.budget.load(Ordering::Relaxed));
    }

    /// Hand the store to a manager: its ticks come from the manager's clock
    /// and its budget is the manager's.
    /// The ticks it holds move onto the manager's clock in the order they
    /// had on its own.
    pub(crate) fn managed_by(&mut self, clock: Arc<AtomicU64>, budget: Arc<AtomicU64>) {
        let own = self.cache.clock.load(Ordering::Relaxed);
        let base = clock.fetch_add(own, Ordering::Relaxed);
        for used in self.cache.used.values() {
            used.store(base + used.load(Ordering::Relaxed), Ordering::Relaxed);
        }
        self.cache.clock = clock;
        self.cache.budget = budget;
    }

    /// Set the budget (bytes of file) this store trims to, for a store with
    /// no manager: a test's, or the importer's.
    pub fn set_doc_budget(&mut self, budget: u64) {
        self.cache.budget.store(budget, Ordering::Relaxed);
    }

    /// The documents whose file was found holding less than their entry said,
    /// since the last call: the server has every link of the store reconcile
    /// again.
    pub fn take_regressed(&mut self) -> Vec<NodeId> {
        std::mem::take(&mut self.cache.regressed)
    }

    /// How many documents are resident, and their files' bytes: what the
    /// cache holds now.
    pub fn resident_footprint(&self) -> (usize, u64) {
        let ids: Vec<NodeId> = self.tree.resident_ids().collect();
        let bytes = ids.iter().map(|id| self.cache.weight.get(id).copied().unwrap_or(0)).sum();
        (ids.len(), bytes)
    }

    /// Note `id` resident now: a document made or merged here.
    pub(crate) fn note_resident(&mut self, id: NodeId) {
        if self.tree.is_resident(id) && !self.cache.used.contains_key(&id) {
            self.cache.resident_now(id);
        } else {
            self.cache.touch(id);
        }
    }

    /// Note every resident document resident now: after an open that kept
    /// documents (a migration), so that each can be put to rest.
    pub(crate) fn note_all_resident(&mut self) {
        let ids: Vec<NodeId> = self.tree.resident_ids().collect();
        for id in ids {
            self.note_resident(id);
        }
    }

    /// Record the length of `id`'s file as last read or written.
    pub(crate) fn weigh(&mut self, id: NodeId, length: usize) {
        self.cache.weigh(id, length);
    }
}

/// Of `evictable`, the ids to put to rest so that what stays weighs at most
/// `budget`: the least recently used first.
pub(crate) fn over_budget(mut evictable: Vec<Evictable>, budget: u64) -> Vec<NodeId> {
    let mut total: u64 = evictable.iter().map(|(_, _, weight)| weight).sum();
    evictable.sort_by_key(|(tick, id, _)| (*tick, id.to_string()));
    let mut out = Vec::new();
    for (_, id, weight) in evictable {
        if total <= budget {
            break;
        }
        total -= weight;
        out.push(id);
    }
    out
}
