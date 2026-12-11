//! A deep observer on a root-level map that stops when dropped.
//!
//! yrs 0.28 has no subscription handle that unsubscribes when dropped: an
//! observer is registered under a key and stays until `unobserve_deep`
//! names that key on the type it observes. [`RootWatch`] is that handle for
//! a watch that outlives one call (a board's or a sheet's view of what
//! changed).
//!
//! It observes only a root-level type, for a reason: removing an observer
//! goes through the observed type itself, and a nested type that is deleted
//! is freed once the document collects it, so a handle on one could reach
//! freed memory when dropped. A root-level type lives as long as its
//! document, and the watch holds the document. A reader of something nested
//! observes the root it lives under and reads the events' paths (the board's
//! watch does).

use std::sync::atomic::{AtomicU64, Ordering};

use yrs::types::Events;
use yrs::{BranchID, DeepObservable, Doc, MapRef, SharedRef, TransactionMut};

/// Each watch observes under a key of its own: a second observer under the
/// same key would replace the first.
static NEXT: AtomicU64 = AtomicU64::new(0);

pub struct RootWatch {
    /// Held so `root` lives as long as the watch.
    _doc: Doc,
    root: MapRef,
    key: String,
}

impl RootWatch {
    /// Observe `root`, a root-level map of `doc`, and everything inside it,
    /// until the watch drops. Panics when `root` is nested.
    pub fn observe<F>(doc: &Doc, root: &MapRef, f: F) -> Self
    where
        F: FnMut(&TransactionMut, &Events) + Send + Sync + 'static,
    {
        assert!(matches!(root.hook().id(), BranchID::Root(_)), "a RootWatch observes a root-level map");
        let key = format!("pimble/root-watch/{}", NEXT.fetch_add(1, Ordering::Relaxed));
        root.observe_deep(key.as_str(), f);
        Self { _doc: doc.clone(), root: root.clone(), key }
    }
}

impl Drop for RootWatch {
    fn drop(&mut self) {
        self.root.unobserve_deep(self.key.as_str());
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use yrs::{Map, MapPrelim, Transact};

    use super::*;

    #[test]
    fn a_watch_sees_changes_until_it_drops() {
        let doc = Doc::new();
        let root = doc.get_or_insert_map("data");
        let seen = Arc::new(Mutex::new(0));
        let sink = seen.clone();
        let watch = RootWatch::observe(&doc, &root, move |_, events| *sink.lock().unwrap() += events.iter().count());
        root.insert(&mut doc.transact_mut(), "a", 1);
        assert_eq!(*seen.lock().unwrap(), 1);
        // A second watch does not replace the first.
        let other = RootWatch::observe(&doc, &root, |_, _| {});
        root.insert(&mut doc.transact_mut(), "b", 2);
        assert_eq!(*seen.lock().unwrap(), 2);
        drop(other);
        drop(watch);
        root.insert(&mut doc.transact_mut(), "c", 3);
        assert_eq!(*seen.lock().unwrap(), 2);
    }

    #[test]
    #[should_panic(expected = "root-level")]
    fn a_nested_map_is_refused() {
        let doc = Doc::new();
        let root = doc.get_or_insert_map("data");
        let nested: MapRef = root.insert(&mut doc.transact_mut(), "inner", MapPrelim::default());
        RootWatch::observe(&doc, &nested, |_, _| {});
    }
}
