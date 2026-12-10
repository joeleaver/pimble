//! Documents being fetched whole into a store's [`super::doc_cache::DocCache`]
//! (docs/STRUCTURE_INDEX_CONTRACT.md section 6.2). A change heard while a
//! document's fetch is in flight cannot be merged into the cache yet (the
//! document is not there), and the fetched copy may have been read before
//! the change was made: so the change's update is kept here and merged into
//! the fetched document when it is cached. Without this, a cached document
//! could miss that change and be served stale until something else synced
//! it. Pure and I/O-free.

use std::collections::HashMap;

use pimble_core::NodeId;
use pimble_crdt::NodeDoc;

/// The fetches of one document in flight, and what was heard of it since the
/// first began.
#[derive(Default)]
struct InFlight {
    fetches: usize,
    updates: Vec<Vec<u8>>,
}

/// The documents of a store being fetched, by node id.
#[derive(Default)]
pub struct Fetching {
    docs: HashMap<NodeId, InFlight>,
}

impl Fetching {
    /// A fetch of `id` begins: updates heard of it are kept from now on.
    pub fn begin(&mut self, id: NodeId) {
        self.docs.entry(id).or_default().fetches += 1;
    }

    /// Keep an update heard of `id` while it is fetched: answers whether it
    /// was kept (a fetch of `id` is in flight).
    pub fn heard(&mut self, id: NodeId, update: &[u8]) -> bool {
        match self.docs.get_mut(&id) {
            Some(in_flight) => {
                in_flight.updates.push(update.to_vec());
                true
            }
            None => false,
        }
    }

    /// One fetch of `id` ended (answered or not): merge what was heard
    /// during it into `doc` when there is one. The updates are kept while
    /// another fetch of `id` is still in flight, since its answer may be
    /// older than them too. An update that cannot be merged makes the
    /// document unusable: `false` then, and the caller does not cache it.
    pub fn end(&mut self, id: NodeId, doc: Option<&mut NodeDoc>) -> bool {
        let Some(in_flight) = self.docs.get_mut(&id) else { return true };
        let mut merged = true;
        if let Some(doc) = doc {
            for update in &in_flight.updates {
                if doc.apply_update(update).is_err() {
                    merged = false;
                }
            }
        }
        in_flight.fetches -= 1;
        if in_flight.fetches == 0 {
            self.docs.remove(&id);
        }
        merged
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(doc: &mut NodeDoc, text: &str) -> Vec<u8> {
        let before = doc.state_vector();
        doc.replace_plain_text(text).unwrap();
        doc.diff_since(&before).unwrap()
    }

    /// An update heard during the fetch reaches the fetched copy; one heard
    /// with no fetch in flight is not kept.
    #[test]
    fn heard_during_a_fetch_is_merged_at_its_end() {
        let mut server = NodeDoc::new();
        server.replace_plain_text("before").unwrap();
        let fetched_bytes = server.save();
        let id = NodeId::new();
        let mut fetching = Fetching::default();
        assert!(!fetching.heard(id, &[0, 0]), "nothing in flight keeps nothing");
        fetching.begin(id);
        let update = edit(&mut server, "after");
        assert!(fetching.heard(id, &update));
        let mut fetched = NodeDoc::load(&fetched_bytes).unwrap();
        assert!(fetching.end(id, Some(&mut fetched)));
        assert_eq!(fetched.text(), "after");
        assert!(!fetching.heard(id, &update), "nothing is kept once the fetch ended");
    }

    /// Two fetches of one document: the updates stay until the second ends,
    /// whose answer may be as old as the first's.
    #[test]
    fn updates_stay_while_another_fetch_is_in_flight() {
        let mut server = NodeDoc::new();
        server.replace_plain_text("one").unwrap();
        let old = server.save();
        let id = NodeId::new();
        let mut fetching = Fetching::default();
        fetching.begin(id);
        fetching.begin(id);
        let update = edit(&mut server, "two");
        fetching.heard(id, &update);
        let mut first = NodeDoc::load(&old).unwrap();
        fetching.end(id, Some(&mut first));
        assert!(fetching.heard(id, &update), "the second fetch still keeps what it hears");
        let mut second = NodeDoc::load(&old).unwrap();
        fetching.end(id, Some(&mut second));
        assert_eq!((first.text().as_str(), second.text().as_str()), ("two", "two"));
        assert!(!fetching.heard(id, &update));
    }
}
