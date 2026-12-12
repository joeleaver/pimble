//! Watching a node's tables: which changed since the last look, so a reader
//! re-reads only those.

use super::*;

impl Sheets {
    /// Watch the tables for changes, local and remote, so a reader can
    /// re-read only the tables named. Changes to other keys of the `data`
    /// root (boards, plugins) are not reported.
    pub fn watch(&self) -> SheetsWatch {
        let changes = Arc::new(Mutex::new(Changes::default()));
        let sink = changes.clone();
        let watch = pimble_crdt::RootWatch::observe(&self.doc, &self.root, move |txn, events| {
            let mut c = sink.lock().unwrap();
            for event in events.iter() {
                let path = event.path();
                match path.front() {
                    // The data root itself: tables added or removed.
                    None => {
                        if let Event::Map(e) = event {
                            c.tables.extend(e.keys(txn).keys().filter_map(|k| k.strip_prefix(TABLE_KEY_PREFIX)).map(str::to_string));
                        } else {
                            c.all = true;
                        }
                    }
                    Some(PathSegment::Key(k)) => {
                        if let Some(id) = k.strip_prefix(TABLE_KEY_PREFIX) {
                            c.tables.insert(id.to_string());
                        }
                    }
                    Some(_) => c.all = true,
                }
            }
        });
        SheetsWatch { changes, _watch: watch }
    }
}

/// What changed since [`SheetsWatch::take`] was last called.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Changes {
    /// Something only a whole re-read can account for.
    pub all: bool,
    /// Tables added, changed or removed, by id.
    pub tables: HashSet<String>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        !self.all && self.tables.is_empty()
    }
}

/// A subscription to the tables' changes (see [`Sheets::watch`]); dropping it
/// ends the subscription.
pub struct SheetsWatch {
    changes: Arc<Mutex<Changes>>,
    _watch: pimble_crdt::RootWatch,
}

impl SheetsWatch {
    /// What changed since the last call.
    pub fn take(&self) -> Changes {
        std::mem::take(&mut *self.changes.lock().unwrap())
    }
}
