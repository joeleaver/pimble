//! Watching a board: what changed since the last look, so a snapshot is
//! brought up to date by re-reading only that.

use super::*;

impl Board {
    /// Watch the board for changes, local and remote, so a snapshot can be
    /// brought up to date by re-reading only what changed
    /// ([`crate::BoardSnapshot::update`]). `None` until the board exists.
    pub fn watch(&self) -> Option<BoardWatch> {
        {
            let txn = self.doc.transact();
            self.board_map(&txn)?;
        }
        let changes = Arc::new(Mutex::new(Changes::default()));
        let sink = changes.clone();
        // The board is nested under `root`, so the watch observes `root`
        // (pimble_crdt::RootWatch says why) and reads only the events under
        // the board's path, as paths relative to the board.
        let prefix = self.path.clone();
        let watch = pimble_crdt::RootWatch::observe(&self.doc, &self.root, move |txn, events| {
            let mut c = sink.lock().unwrap();
            for event in events.iter() {
                let Some(path) = within(event.path(), &prefix) else {
                    // Above the board: the board itself created, replaced or
                    // removed under one of the maps that hold it.
                    if names_board(txn, event, &prefix) {
                        c.all = true;
                    }
                    continue;
                };
                match path.front() {
                    // The board map itself: its values, or a whole subtree replaced.
                    None => {
                        if let Event::Map(e) = event {
                            for key in e.keys(txn).keys() {
                                match &**key {
                                    ELEMENTS | LAYERS => c.all = true,
                                    k => match k.strip_prefix(crate::paint_ops::PAINT_PREFIX) {
                                        Some(op) => {
                                            c.paint.insert(op.to_string());
                                        }
                                        None => c.board = true,
                                    },
                                }
                            }
                        } else {
                            c.all = true;
                        }
                    }
                    Some(PathSegment::Key(k)) if &**k == LAYERS => c.board = true,
                    Some(PathSegment::Key(k)) if k.starts_with(crate::paint_ops::PAINT_PREFIX) => {
                        c.paint.insert(k[crate::paint_ops::PAINT_PREFIX.len()..].to_string());
                    }
                    Some(PathSegment::Key(k)) if &**k == ELEMENTS => match path.get(1) {
                        Some(PathSegment::Key(id)) => {
                            c.elements.insert(id.to_string());
                        }
                        Some(_) => c.all = true,
                        None => {
                            if let Event::Map(e) = event {
                                c.elements.extend(e.keys(txn).keys().map(|k| k.to_string()));
                            }
                        }
                    },
                    Some(_) => c.board = true,
                }
            }
        });
        Some(BoardWatch { changes, _watch: watch })
    }
}

/// Elements re-read by id: each `None` when it is gone.
pub type ChangedElements = Vec<(String, Option<RawElement>)>;

/// What changed on a board since [`BoardWatch::take`] was last called.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Changes {
    /// Something only a whole re-read can account for (a subtree replaced).
    pub all: bool,
    /// The board's own values or its layers.
    pub board: bool,
    /// Elements added, changed or removed.
    pub elements: HashSet<String>,
    /// Paint operations added, changed (a stroke's points appended) or
    /// removed, by op id.
    pub paint: HashSet<String>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        !self.all && !self.board && self.elements.is_empty() && self.paint.is_empty()
    }
}

/// `path` (an event's, relative to the board's root) with the board's own
/// `prefix` taken off: the event's path relative to the board. `None` when
/// the event is not on the board or inside it.
fn within(mut path: yrs::types::Path, prefix: &[Arc<str>]) -> Option<yrs::types::Path> {
    for key in prefix {
        match path.pop_front() {
            Some(PathSegment::Key(k)) if k == *key => {}
            _ => return None,
        }
    }
    Some(path)
}

/// Whether `event`, on a map above the board, changed the key that holds
/// the board (or a map on the way to it).
fn names_board(txn: &TransactionMut, event: &Event, prefix: &[Arc<str>]) -> bool {
    let path = event.path();
    if path.len() >= prefix.len() || !path.iter().zip(prefix).all(|(seg, key)| matches!(seg, PathSegment::Key(k) if k == key)) {
        return false;
    }
    match event {
        Event::Map(e) => e.keys(txn).contains_key(&prefix[path.len()]),
        _ => false,
    }
}

/// A subscription to a board's changes (see [`Board::watch`]); dropping it
/// ends the subscription.
pub struct BoardWatch {
    changes: Arc<Mutex<Changes>>,
    _watch: pimble_crdt::RootWatch,
}

impl BoardWatch {
    /// What changed since the last call.
    pub fn take(&self) -> Changes {
        std::mem::take(&mut *self.changes.lock().unwrap())
    }
}
