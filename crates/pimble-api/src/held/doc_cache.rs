//! The node documents a caller read whole (docs/STRUCTURE_INDEX_CONTRACT.md
//! section 6.2): `Pimble::doc`, `edit`, `refresh`, a theme node, a sheet for
//! references. At most [`DOC_CACHE_CAPACITY`] per held store, the least
//! recently used first out; kept current by the subscription's bytes while
//! held and reconciled by state vector on resubscribe. A document is never
//! kept because a listing named it, and one being edited is an entry like
//! any other: the contract pins none. Pure and I/O-free.

use std::collections::HashMap;

use pimble_core::NodeId;
use pimble_crdt::{CrdtError, NodeDoc};

/// The most documents a [`DocCache`] holds. A starting value, measured in
/// wave 5 (contract section 9): it bounds MCP agents that edit many notes
/// in a row, and is far below a store.
pub const DOC_CACHE_CAPACITY: usize = 64;

struct Cached {
    doc: NodeDoc,
    /// When a caller last used it, by [`DocCache`]'s own clock.
    used: u64,
}

/// Node documents keyed by node id, at most [`DOC_CACHE_CAPACITY`], the
/// least recently used evicted first.
#[derive(Default)]
pub struct DocCache {
    docs: HashMap<NodeId, Cached>,
    clock: u64,
}

impl DocCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.docs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    /// Whether `id` is held, without counting as a use.
    pub fn contains(&self, id: NodeId) -> bool {
        self.docs.contains_key(&id)
    }

    pub fn ids(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.docs.keys().copied()
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    /// The held document of `id`, counted as a use.
    pub fn get(&mut self, id: NodeId) -> Option<&NodeDoc> {
        self.get_mut(id).map(|doc| &*doc)
    }

    /// The held document of `id` to change, counted as a use.
    pub fn get_mut(&mut self, id: NodeId) -> Option<&mut NodeDoc> {
        let now = self.tick();
        let cached = self.docs.get_mut(&id)?;
        cached.used = now;
        Some(&mut cached.doc)
    }

    /// Hold `doc` as `id`'s (replacing one held), counted as a use. When
    /// that makes one too many, the least recently used other document is
    /// let go: its id is answered.
    pub fn insert(&mut self, id: NodeId, doc: NodeDoc) -> Option<NodeId> {
        let used = self.tick();
        self.docs.insert(id, Cached { doc, used });
        if self.docs.len() <= DOC_CACHE_CAPACITY {
            return None;
        }
        let oldest = self.docs.iter().filter(|(other, _)| **other != id).min_by_key(|(_, cached)| cached.used).map(|(other, _)| *other)?;
        self.docs.remove(&oldest);
        Some(oldest)
    }

    /// Merge a yrs update into the held document of `id`: `None` when it is
    /// not held, else whether the merge changed anything (a catch-up's diff
    /// is never empty, even when it brings nothing new). Not a use: the
    /// subscription keeps a document current, a caller uses it.
    pub fn merge(&mut self, id: NodeId, update: &[u8]) -> Result<Option<bool>, CrdtError> {
        let Some(cached) = self.docs.get_mut(&id) else { return Ok(None) };
        Ok(Some(cached.doc.apply_update(update)?.changed))
    }

    /// Every held document's id and state vector, for a reconcile.
    pub fn state_vectors(&self) -> Vec<(NodeId, Vec<u8>)> {
        self.docs.iter().map(|(id, cached)| (*id, cached.doc.state_vector())).collect()
    }

    pub fn remove(&mut self, id: NodeId) -> Option<NodeDoc> {
        self.docs.remove(&id).map(|cached| cached.doc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: &str = "2026-12-09T00:00:00.000Z";

    fn doc(title: &str) -> NodeDoc {
        let mut doc = NodeDoc::new();
        doc.init("document", title, None, T).unwrap();
        doc
    }

    /// Filling past the bound lets go of exactly the least recently used:
    /// one inserted early but read since stays, the oldest unread goes.
    #[test]
    fn doc_cache_keeps_at_most_64() {
        let mut cache = DocCache::new();
        let ids: Vec<NodeId> = (0..DOC_CACHE_CAPACITY).map(|_| NodeId::new()).collect();
        for id in &ids {
            assert_eq!(cache.insert(*id, doc("n")), None);
        }
        assert_eq!(cache.len(), DOC_CACHE_CAPACITY);
        // Read the first: the second is now the least recently used.
        assert!(cache.get(ids[0]).is_some());
        let extra = NodeId::new();
        assert_eq!(cache.insert(extra, doc("extra")), Some(ids[1]));
        assert_eq!(cache.len(), DOC_CACHE_CAPACITY);
        assert!(cache.contains(ids[0]) && cache.contains(extra) && !cache.contains(ids[1]));
        for _ in 0..10 {
            cache.insert(NodeId::new(), doc("more"));
        }
        assert_eq!(cache.len(), DOC_CACHE_CAPACITY, "never more than the bound");
        // Replacing a held document adds none.
        cache.insert(extra, doc("again"));
        assert_eq!(cache.len(), DOC_CACHE_CAPACITY);
    }

    /// A merge reaches only a held document, says whether it changed
    /// anything, and does not count as a use.
    #[test]
    fn merge_reports_change_and_is_not_a_use() {
        let mut cache = DocCache::new();
        let [a, b] = [NodeId::new(), NodeId::new()];
        let server = doc("Old");
        cache.insert(a, NodeDoc::load(&server.save()).unwrap());
        cache.insert(b, doc("b"));
        let before = server.state_vector();
        let mut server = server;
        server.set_title("New", T).unwrap();
        let delta = server.diff_since(&before).unwrap();
        assert_eq!(cache.merge(NodeId::new(), &delta).unwrap(), None, "not held");
        assert_eq!(cache.merge(a, &delta).unwrap(), Some(true));
        assert_eq!(cache.merge(a, &delta).unwrap(), Some(false), "the same update again changes nothing");
        assert_eq!(cache.get(a).unwrap().fields().unwrap().title, "New");
        assert_eq!(cache.state_vectors().into_iter().find(|(id, _)| *id == a).unwrap().1, server.state_vector());
        // `a` was used last (by `get`); a merge into `b` does not save it.
        cache.merge(b, &delta).ok();
        for _ in 0..DOC_CACHE_CAPACITY - 1 {
            cache.insert(NodeId::new(), doc("n"));
        }
        assert!(cache.contains(a) && !cache.contains(b));
        assert!(cache.remove(a).is_some() && !cache.contains(a));
    }
}
