//! Asking a store for entries and taking the answer into what is held
//! (docs/STRUCTURE_INDEX_FRESHNESS.md): every `getEntries`,
//! `listEntries` and `allEntries` [`Pimble`] sends goes through
//! [`Pimble::ask_entries`], which stamps the request before it is sent so
//! rule 1 can judge its answer, takes it, and asks again in the current
//! session when the answer was overtaken.

use super::*;
use crate::backend::Entries;
use crate::held::entries::{next_ask, Covered, Taken};
use pimble_core::NodeEntry;

/// How many times an answer overtaken by a new session is asked again
/// before the read fails: each retry is in a session that was current when
/// it was sent, so only a store whose subscription keeps ending gets here.
const OVERTAKEN_RETRIES: usize = 4;

/// What is asked of a store's entries.
#[derive(Debug, Clone)]
pub(crate) enum Ask {
    /// `getEntries` of these ids.
    Nodes { ids: Vec<NodeId>, include_deleted: bool },
    /// `listEntries` of a node's live children (a mount's, in its source).
    Children(NodeId),
    /// `allEntries`: every node the principal may read, tombstones too.
    All,
}

/// An answer as taken: the store its entries live in (a mount's source for
/// a mount's children), and each entry it answered, in its order, as held
/// after taking it (newer than the answer where a change was heard since),
/// with its judgement.
#[derive(Debug, Clone)]
pub(crate) struct Answered {
    pub store: StoreId,
    pub entries: Vec<NodeEntry>,
    /// Whether it was taken into what is held. A store that cannot be
    /// subscribed to is not held, and its answers are handed through.
    pub held: bool,
}

impl Pimble {
    async fn send(&self, store: StoreId, ask: &Ask) -> Result<Entries, ApiError> {
        match ask {
            Ask::Nodes { ids, include_deleted } => self.backend.entries(store, ids.clone(), *include_deleted).await,
            Ask::Children(node) => self.backend.child_entries(store, *node).await,
            Ask::All => self.backend.all_entries(store).await,
        }
    }

    /// Ask `ask` of `store` and take the answer into what is held of the
    /// store it names, by the freshness rules: an answer from before the
    /// store's session began is asked again in the current one, one of
    /// another epoch subscribes again first. `getEntries` of more ids than
    /// a request takes is asked in parts.
    pub(crate) async fn ask_entries(&self, store: StoreId, ask: Ask) -> Result<Answered, ApiError> {
        if let Ask::Nodes { ids, include_deleted } = &ask {
            if ids.len() > pimble_rpc::MAX_GET_ENTRIES {
                let mut all = Answered { store, entries: Vec::new(), held: true };
                for chunk in ids.chunks(pimble_rpc::MAX_GET_ENTRIES) {
                    let part = Ask::Nodes { ids: chunk.to_vec(), include_deleted: *include_deleted };
                    let got = Box::pin(self.ask_entries(store, part)).await?;
                    all.held &= got.held;
                    all.entries.extend(got.entries);
                }
                return Ok(all);
            }
        }
        // The store the answer lives in: `store`, or a mount's source once
        // an answer named it.
        let mut at = store;
        for _ in 0..OVERTAKEN_RETRIES {
            self.ensure_live(at).await?;
            let asked_at = next_ask();
            let answer = self.send(store, &ask).await?;
            if answer.store != at {
                // A mount's children: the source is subscribed to before
                // its answer can be taken.
                at = answer.store;
                self.ensure_live(at).await?;
                continue;
            }
            let covered = match &ask {
                Ask::Nodes { ids, include_deleted } => Covered::Named { ids, include_deleted: *include_deleted },
                Ask::Children(_) => Covered::Nothing,
                Ask::All => Covered::All,
            };
            let mut held = self.held.lock().unwrap();
            let h = held.store_mut(at);
            match h.take(asked_at, &answer, covered) {
                Taken::Taken { removed, .. } => {
                    for id in removed {
                        h.docs.remove(id);
                    }
                    let entries = answer.entries.iter().filter_map(|e| h.shown(e.id)).collect();
                    return Ok(Answered { store: at, entries, held: true });
                }
                // The store cannot be subscribed to: read afresh, not held.
                Taken::NotTaken if !h.live() => {
                    let access = h.store_access;
                    let entries = answer.entries.into_iter().map(|e| with_judgement(e, access)).collect();
                    return Ok(Answered { store: at, entries, held: false });
                }
                // Overtaken by a new session, or another epoch (the store
                // is subscribed to again first): asked again.
                Taken::NotTaken | Taken::Resubscribe => {}
            }
        }
        Err(ApiError::failed("The store kept reconnecting while it was read; try again."))
    }

    /// Take a listing's answer (a match's hits in one store) sent at
    /// `asked_at`: it says nothing of a node it does not name. Answers its
    /// entries in its order, as held when it was taken, else as it answered
    /// them (an answer a new session overtook is still the server's word on
    /// those nodes, and the next read asks again).
    pub(crate) fn take_listed(&self, asked_at: u64, answer: &Entries) -> Vec<NodeEntry> {
        if self.passes_through(answer.store) {
            return answer.entries.clone();
        }
        let mut held = self.held.lock().unwrap();
        let h = held.store_mut(answer.store);
        match h.take(asked_at, answer, Covered::Nothing) {
            Taken::Taken { .. } => answer.entries.iter().filter_map(|e| h.shown(e.id)).collect(),
            Taken::NotTaken | Taken::Resubscribe => {
                let access = h.store_access;
                answer.entries.iter().cloned().map(|e| with_judgement(e, access)).collect()
            }
        }
    }

    /// The held entry of a node, live or a tombstone, with its judgement as
    /// held.
    pub(crate) fn held_any(&self, addr: Addr) -> Option<NodeEntry> {
        self.held.lock().unwrap().store(addr.store)?.shown(addr.node)
    }

    /// How much is held of `store`: entries, and documents decoded whole.
    /// The second never grows past [`crate::doc_cache::DOC_CACHE_CAPACITY`],
    /// however much of the store was walked or read.
    pub fn footprint(&self, store: StoreId) -> Footprint {
        self.drain();
        let held = self.held.lock().unwrap();
        held.store(store).map_or(Footprint::default(), |h| Footprint { entries: h.state.entries().count(), documents: h.docs.len() })
    }

    /// The live children of a node as held (`EntryState::live_children`):
    /// what a row shows as its children before they are read.
    pub fn live_children(&self, addr: Addr) -> Vec<NodeId> {
        self.drain();
        self.held.lock().unwrap().store(addr.store).map(|h| h.state.live_children(addr.node)).unwrap_or_default()
    }
}

/// What [`Pimble::footprint`] counts of a store.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Footprint {
    /// Entries held, tombstones included.
    pub entries: usize,
    /// Documents held decoded, in the store's cache.
    pub documents: usize,
}

/// An entry handed through without being held: the store's access when the
/// server sent no judgement.
pub(crate) fn with_judgement(mut entry: NodeEntry, access: pimble_core::StoreAccess) -> NodeEntry {
    if entry.judged.is_none() {
        entry.judged = Some(pimble_core::Judgement { access, attachments: 0, as_of: Default::default() });
    }
    entry
}
