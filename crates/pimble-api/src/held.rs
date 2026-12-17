//! What this client holds (docs/API_CONTRACT.md decision 3,
//! docs/STRUCTURE_INDEX_CONTRACT.md section 6.2): per store, the entries of
//! the nodes it has read and what the server judged of each
//! ([`entries::EntryState`], kept current by the store's subscription under
//! the rules of docs/STRUCTURE_INDEX_FRESHNESS.md), and the few documents a
//! caller read whole ([`doc_cache::DocCache`]). A listing, a walk or a name
//! looked up anywhere holds entries only: no document is decoded or kept
//! because a node was listed. Nothing here does I/O, which
//! [`crate::Pimble`] does around it.

use std::collections::HashMap;

use pimble_core::{Judgement, NodeEntry, NodeId, Store, StoreAccess, StoreId};
use pimble_rpc::StoreChangeKind;

use crate::backend::{document_of, Entries, StoreChange};

pub mod doc_cache;
pub mod entries;
pub mod fetching;

use doc_cache::DocCache;
use entries::{Covered, EntryState, Heard, Taken};
use fetching::Fetching;
use pimble_crdt::{CrdtError, NodeDoc};

pub(crate) struct HeldStore {
    /// The entries held of the store, their judgements, and the session,
    /// epoch and floors that say which are current.
    pub state: EntryState,
    /// The documents a caller read whole (`Pimble::node`, `doc`, `edit`).
    pub docs: DocCache,
    /// The documents being fetched into `docs`, and what was heard of them
    /// meanwhile.
    pub fetching: Fetching,
    /// What the store's row says this principal may do in it: a node's
    /// access until the server judges that node.
    pub store_access: StoreAccess,
    /// Counts every change to what is held here (an entry or a document
    /// taken, the subscription lost or made again), so what was derived
    /// from it can be kept until it moves (`crate::references`).
    pub generation: u64,
}

/// A generation no held store has had: a store forgotten and held again
/// never repeats one, so nothing derived before is taken for current.
fn next_generation() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl HeldStore {
    fn new(store_access: StoreAccess) -> Self {
        Self { state: EntryState::new(), docs: DocCache::new(), fetching: Fetching::default(), store_access, generation: next_generation() }
    }

    pub fn bump(&mut self) {
        self.generation = next_generation();
    }

    /// The store's subscription is live: what is held is kept current.
    pub fn live(&self) -> bool {
        self.state.is_live()
    }

    /// The store's subscription was acknowledged, as session `session`.
    pub fn begin_session(&mut self, session: u64) {
        self.state.begin_session(session);
        self.bump();
    }

    /// Take an answer to a request sent at `asked_at` (rule 1 decides
    /// whether it is taken).
    pub fn take(&mut self, asked_at: u64, answer: &Entries, covered: Covered<'_>) -> Taken {
        let taken = self.state.take_answer(asked_at, answer, covered);
        match &taken {
            Taken::Taken { changed, removed } if changed.is_empty() && removed.is_empty() => {}
            Taken::NotTaken => {}
            _ => self.bump(),
        }
        taken
    }

    /// The held entry of `id`, live or a tombstone, with its judgement as
    /// held: the store's access and no attachments before the server judged
    /// it (what a node read as before it was judged).
    pub fn shown(&self, id: NodeId) -> Option<NodeEntry> {
        let mut entry = self.state.entry(id)?.clone();
        entry.judged = Some(match self.state.judgement(id) {
            Some(j) => Judgement { access: j.access, attachments: j.attachments, as_of: j.as_of },
            None => Judgement { access: self.store_access, attachments: 0, as_of: Default::default() },
        });
        Some(entry)
    }

    /// [`HeldStore::shown`] of a live node; `None` for a tombstone.
    pub fn live_entry(&self, id: NodeId) -> Option<NodeEntry> {
        self.shown(id).filter(NodeEntry::is_live)
    }

    /// An update heard of `id` on the store's current stream: merged into
    /// its cached document, or kept for a fetch of it in flight
    /// ([`Fetching`]).
    pub fn hear_update(&mut self, id: NodeId, update: &[u8]) {
        if self.docs.contains(id) {
            self.merge_doc(id, update);
        } else {
            self.fetching.heard(id, update);
        }
    }

    /// A fetch of `id`'s document begins: what is heard of it until
    /// [`HeldStore::fetched`] is kept for it.
    pub fn begin_fetch(&mut self, id: NodeId) {
        self.fetching.begin(id);
    }

    /// A fetch of `id` begun in `session` ended with `doc` (or failed, with
    /// none). What was heard meanwhile is merged into it, and it is cached
    /// when the store is still live in that session: a fetch that spanned a
    /// lost subscription may lack what nobody heard, so it is answered and
    /// not kept. A document already cached by a fetch beside this one takes
    /// this one's state too. Answers the document as cached (or as fetched,
    /// when not cached).
    pub fn fetched(&mut self, id: NodeId, session: Option<u64>, mut doc: Option<NodeDoc>) -> Result<Option<NodeDoc>, CrdtError> {
        let merged = self.fetching.end(id, doc.as_mut());
        let Some(doc) = doc else { return Ok(None) };
        if !merged || session.is_none() || self.state.session() != session || !self.live() {
            return Ok(Some(doc));
        }
        if let Some(cached) = self.docs.get_mut(id) {
            if cached.apply_update(&doc.save()).is_ok() {
                let copy = NodeDoc::load(&cached.save())?;
                self.bump();
                return Ok(Some(copy));
            }
            self.docs.remove(id);
        }
        let copy = NodeDoc::load(&doc.save())?;
        self.docs.insert(id, doc);
        self.bump();
        Ok(Some(copy))
    }

    /// Merge an update into the cached document of `id`, answering whether
    /// it changed anything there. A document the update cannot be merged
    /// into is let go of (read whole again when it is next wanted).
    pub fn merge_doc(&mut self, id: NodeId, update: &[u8]) -> bool {
        match self.docs.merge(id, update) {
            Ok(Some(true)) => {
                self.bump();
                true
            }
            Ok(_) => false,
            Err(_) => {
                self.docs.remove(id);
                self.bump();
                false
            }
        }
    }
}

/// What a change heard on a store's subscription did to what is held.
#[derive(Debug, Default)]
pub(crate) struct Applied {
    /// It was from the store's current stream and of its epoch, and taken:
    /// it is a change to hand on.
    pub taken: bool,
    /// The store is no longer live and is to be subscribed to again (rule
    /// 2).
    pub resubscribe: bool,
    /// Held nodes whose access was derived again from where the change put
    /// them, with another access than they had, which nothing in their own
    /// documents says.
    pub rejudged: Vec<NodeId>,
}

#[derive(Default)]
pub(crate) struct Held {
    /// The stores as last listed.
    pub stores: Vec<Store>,
    pub listed: bool,
    pub held: HashMap<StoreId, HeldStore>,
}

impl Held {
    pub fn store_row(&self, id: StoreId) -> Option<&Store> {
        self.stores.iter().find(|s| s.id == id)
    }

    /// The held part of `store`, made empty the first time.
    pub fn store_mut(&mut self, store: StoreId) -> &mut HeldStore {
        let access = self.store_row(store).map_or(StoreAccess::Full, |s| s.access);
        self.held.entry(store).or_insert_with(|| HeldStore::new(access))
    }

    pub fn store(&self, store: StoreId) -> Option<&HeldStore> {
        self.held.get(&store)
    }

    /// What a change heard on the stream of `session` does to what is held:
    /// its entry and judgement floors taken by the freshness rules, its
    /// update merged into the document when that is cached, the store row's
    /// link state followed. A change of an ended stream, or of a store not
    /// held, is not taken.
    pub fn apply(&mut self, session: u64, change: &StoreChange) -> Applied {
        let Some(held) = self.held.get_mut(&change.store) else { return Applied::default() };
        let rejudged = match held.state.hear(session, change) {
            Heard::Dropped => return Applied::default(),
            Heard::Resubscribe => {
                held.bump();
                return Applied { resubscribe: true, ..Applied::default() };
            }
            Heard::Taken { rejudged, .. } => rejudged,
        };
        if let (Some(id), Some(update)) = (document_of(&change.kind), change.update.as_deref()) {
            held.hear_update(id, update);
        }
        held.bump();
        match &change.kind {
            StoreChangeKind::SyncStateChanged { state } => {
                if let Some(row) = self.stores.iter_mut().find(|s| s.id == change.store) {
                    row.sync_state = state.clone();
                    // Said again when a root still on its way arrives
                    // (`Store::awaited_roots`), and when an encrypted
                    // replica learns its own: the row is listed again.
                    if !row.awaited_roots.is_empty() {
                        self.listed = false;
                    }
                }
            }
            // The roots a store shows changed, or how it is held (a role, a
            // read-only root, a scope root): the rows are listed again. The
            // judgements held of it are no longer current (their floor rose),
            // so each is asked again before it is answered.
            StoreChangeKind::SharesEnded { .. } | StoreChangeKind::AccessChanged => self.listed = false,
            _ => {}
        }
        Applied { taken: true, resubscribe: false, rejudged }
    }

    /// The subscription of `store` made as `session` ended (the connection
    /// went, or it fell behind): nothing held there is known to be current.
    /// The end of a stream a newer session replaced changes nothing.
    pub fn lost(&mut self, store: StoreId, session: u64) {
        if let Some(held) = self.held.get_mut(&store) {
            if held.state.session() == Some(session) {
                held.state.lost();
                held.bump();
            }
        }
    }
}

#[cfg(test)]
mod tests;
