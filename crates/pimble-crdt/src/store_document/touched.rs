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
use std::sync::{Arc, Mutex};

use pimble_core::NodeId;
use yrs::types::{Event, PathSegment};
use yrs::{DeepObservable, MapRef};

/// The key [`Touched`] observes under. One `Touched` lives at a time on a
/// document (it is made and dropped inside one `&mut self` method).
const KEY: &str = "pimble-store-document-touched";

pub(super) struct Touched {
    nodes: MapRef,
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
        nodes.observe_deep(KEY, move |txn, events| {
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
        Self { nodes: nodes.clone(), ids }
    }

    /// The ids touched so far; stops observing.
    pub(super) fn ids(self) -> Vec<NodeId> {
        self.ids.lock().unwrap().iter().copied().collect()
    }
}

impl Drop for Touched {
    fn drop(&mut self) {
        self.nodes.unobserve_deep(KEY);
    }
}
