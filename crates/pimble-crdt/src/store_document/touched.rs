//! Which node entries the transactions committed while a [`Touched`] lives
//! changed: created, deleted, or modified (metadata, tags, custom fields, tree
//! position, children order).
//!
//! yrs 0.28 has no subscription handle that unsubscribes when dropped: an
//! observer is registered under a key and stays until `unobserve_deep` names
//! that key. `Touched` is that handle: it observes `nodes` when made and stops
//! when dropped, so it observes exactly the transactions committed in between,
//! whichever way the caller returns.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use pimble_core::NodeId;
use yrs::types::{Event, PathSegment};
use yrs::{DeepObservable, MapRef};

/// Each [`Touched`] observes under a key of its own: a second observer
/// under the same key would replace the first, and dropping either would
/// stop both.
static NEXT: AtomicU64 = AtomicU64::new(0);

pub(super) struct Touched {
    nodes: MapRef,
    key: String,
    ids: Arc<Mutex<HashSet<NodeId>>>,
}

impl Touched {
    /// Starts observing `nodes`. Since paths from `observe_deep` are relative to
    /// the observed type, an event whose path is empty fired directly on `nodes`
    /// (a node entry created or removed: that node's own map key is read from the
    /// event's own key changes), and an event with a non-empty path fired on
    /// something nested inside one node's own map (its first segment is that
    /// node's id, e.g. a title/tag/custom edit or a children-array change from a
    /// move).
    pub(super) fn observe(nodes: &MapRef) -> Self {
        let ids: Arc<Mutex<HashSet<NodeId>>> = Arc::new(Mutex::new(HashSet::new()));
        let in_closure = Arc::clone(&ids);
        let key = format!("pimble/store-document-touched/{}", NEXT.fetch_add(1, Ordering::Relaxed));
        nodes.observe_deep(key.as_str(), move |txn, events| {
            let mut touched = in_closure.lock().unwrap();
            for event in events.iter() {
                match event.path().front() {
                    Some(PathSegment::Key(key)) => {
                        if let Ok(node_id) = NodeId::parse(key) {
                            touched.insert(node_id);
                        }
                    }
                    Some(PathSegment::Index(_)) | None => {
                        if let Event::Map(map_event) = event {
                            for key in map_event.keys(txn).keys() {
                                if let Ok(node_id) = NodeId::parse(key) {
                                    touched.insert(node_id);
                                }
                            }
                        }
                    }
                }
            }
        });
        Self { nodes: nodes.clone(), key, ids }
    }

    /// The ids touched so far; stops observing.
    pub(super) fn ids(self) -> Vec<NodeId> {
        self.ids.lock().unwrap().iter().copied().collect()
    }
}

impl Drop for Touched {
    fn drop(&mut self) {
        self.nodes.unobserve_deep(self.key.as_str());
    }
}

#[cfg(test)]
mod tests {
    use yrs::{Doc, Map, Transact};

    use super::*;

    /// Two `Touched` on one map each see what was committed while they live,
    /// and dropping one (`ids` takes it) leaves the other observing.
    #[test]
    fn each_touched_observes_under_its_own_key() {
        let doc = Doc::new();
        let nodes = doc.get_or_insert_map("nodes");
        let (a, b) = (NodeId::new(), NodeId::new());
        let outer = Touched::observe(&nodes);
        let inner = Touched::observe(&nodes);
        nodes.insert(&mut doc.transact_mut(), a.to_string(), 1);
        assert_eq!(inner.ids(), vec![a]);
        nodes.insert(&mut doc.transact_mut(), b.to_string(), 2);
        let mut seen = outer.ids();
        seen.sort();
        let mut expected = vec![a, b];
        expected.sort();
        assert_eq!(seen, expected, "the first still observes after the second dropped");
    }
}
