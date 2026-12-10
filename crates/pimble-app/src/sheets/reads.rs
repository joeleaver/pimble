//! The other notes a sheet's formulas read (docs/SHEETS_CONTRACT.md sections
//! 6 and 7): resolved once each, so a deleted note reads `#REF!` "… was
//! deleted", one this account cannot read "You can't read …", one not here
//! yet "Loading…", and one that became another (a move out of a share) the
//! note it became; and held while read, subscribed as a pane holds a note, so
//! a peer's edit of it recomputes the sheets that read it.
//!
//! A read note's tables are computed from its document as the reads hold it
//! here (a pane of this window holding the note has a fresher copy, and that
//! wins): the backend's answer with the note, asked for when it is first
//! read and again whenever it may be behind, and a peer's updates merged in
//! as they arrive. A row of the explorer holds no content.

use std::collections::HashSet;

use pimble_core::{LinkResolution, PimbleUrl};

use super::*;

/// Where a read note's tables come from, or why they cannot be read.
pub(super) enum Where {
    /// Read this node (the note itself, or the note it became).
    Read(NodeRef),
    Deleted,
    NoAccess,
    Missing,
    Loading,
}

struct Read {
    /// `None` while `resolveLink` is asked.
    resolution: Option<LinkResolution>,
    /// The node subscribed for it, while some sheet reads it.
    subscribed: Option<NodeRef>,
}

thread_local! {
    static READS: RefCell<HashMap<NodeRef, Read>> = RefCell::new(HashMap::new());
    /// The `resolveLink`s asked here, by URL: their answers are this module's.
    static ASKED: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    /// The documents of the notes read, as the backend answered with them
    /// and peers' updates since.
    static DOCS: RefCell<HashMap<NodeRef, Vec<u8>>> = RefCell::new(HashMap::new());
    /// The notes asked for (`GetNode`) whose answer has not come.
    static FETCHING: RefCell<HashSet<NodeRef>> = RefCell::new(HashSet::new());
}

/// Whether note `n` is read: named by a formula, or what such a note became.
fn is_read(n: &NodeRef) -> bool {
    READS.with(|r| {
        r.borrow().iter().any(|(key, read)| {
            key == n || matches!(&read.resolution, Some(LinkResolution::Live { store_id, node_id }) if node_ref(*store_id, *node_id) == *n)
        })
    })
}

/// Note `n`'s tables, from the document the reads hold of it.
pub(super) fn sheets_of(n: &NodeRef) -> Option<SheetsSnap> {
    let bytes = DOCS.with(|d| d.borrow().get(n).cloned())?;
    let doc = NodeDoc::load(&bytes).ok()?;
    Some(Sheets::of_node(&doc).read())
}

/// Note `n` is read and its document is not here: it is asked for, once
/// until it comes.
pub(super) fn fetch(store: AppStore, n: NodeRef) {
    if FETCHING.with(|f| f.borrow_mut().insert(n)) {
        store.send(BackendCommand::GetNode { store_id: n.store, node_id: n.node });
    }
}

/// The backend answered with note `n` and its document: a note read (or
/// asked for) takes it, merged into what is held (the answer may cross a
/// peer's update). The answer is the whole document, so when what is held
/// cannot take it, the answer replaces it.
pub(super) fn node_loaded(n: NodeRef, content: &[u8]) {
    let asked = FETCHING.with(|f| f.borrow_mut().remove(&n));
    if !asked && !is_read(&n) {
        return;
    }
    DOCS.with(|d| {
        let mut d = d.borrow_mut();
        let held = d.get(&n).and_then(|held| merged(held, content)).unwrap_or_else(|| content.to_vec());
        d.insert(n, held);
    });
}

/// `update` merged into the document `held`, or `None` when `held` cannot be
/// read or the update does not apply to it.
fn merged(held: &[u8], update: &[u8]) -> Option<Vec<u8>> {
    let mut doc = NodeDoc::load(held).ok()?;
    doc.apply_update(update).ok()?;
    Some(doc.save())
}

/// How note `n` is read, asking for its resolution the first time.
pub(super) fn reach(store: AppStore, n: &NodeRef) -> Where {
    let resolution = READS.with(|r| r.borrow().get(n).map(|read| read.resolution.clone()));
    match resolution {
        None => {
            READS.with(|r| r.borrow_mut().insert(*n, Read { resolution: None, subscribed: None }));
            let url = PimbleUrl::node(n.store, n.node);
            ASKED.with(|a| a.borrow_mut().insert(url.to_string()));
            store.send(BackendCommand::ResolveLink { url, hops: 0 });
            // What is cached is shown meanwhile.
            Where::Read(*n)
        }
        Some(None) => Where::Read(*n),
        Some(Some(LinkResolution::Live { store_id, node_id })) => Where::Read(node_ref(store_id, node_id)),
        Some(Some(LinkResolution::Deleted { .. })) => Where::Deleted,
        Some(Some(LinkResolution::NoAccess)) => Where::NoAccess,
        Some(Some(LinkResolution::Missing)) => Where::Missing,
        Some(Some(LinkResolution::StoreNotHere { .. })) => Where::Loading,
    }
}

/// A `resolveLink` answer: `true` when it was asked here (the caller then
/// follows nothing).
pub(crate) fn link_resolved(store: AppStore, url: &PimbleUrl, resolution: &LinkResolution) -> bool {
    if !ASKED.with(|a| a.borrow_mut().remove(&url.to_string())) {
        return false;
    }
    let n = node_ref(url.store, url.node);
    READS.with(|r| {
        if let Some(read) = r.borrow_mut().get_mut(&n) {
            read.resolution = Some(resolution.clone());
        }
    });
    if let LinkResolution::Live { store_id, node_id } = resolution {
        let at = node_ref(*store_id, *node_id);
        if DOCS.with(|d| !d.borrow().contains_key(&at)) {
            fetch(store, at);
        }
    }
    recompute_all(store);
    // Live now (or no longer): what is subscribed follows.
    sync(store);
    true
}

fn recompute_all(store: AppStore) {
    for pane in PaneId::ALL {
        if with_session(pane, |_| ()).is_some() {
            recompute(store, pane);
        }
    }
}

/// What the sheets of this window read now (each session's `reads`):
/// subscribe what is newly read, let go of what is no longer read.
pub(super) fn sync(store: AppStore) {
    let mut wanted: HashSet<NodeRef> = HashSet::new();
    for pane in PaneId::ALL {
        if let Some(reads) = with_session(pane, |s| s.reads.clone()) {
            wanted.extend(reads);
        }
    }
    // Decide first: whether a node is held already is asked of the panes and
    // of the reads as they stand (`AppStore::is_editing` counts both).
    let changes: Vec<(NodeRef, Option<NodeRef>, Option<NodeRef>)> = READS.with(|r| {
        r.borrow()
            .iter()
            .filter_map(|(n, read)| {
                let target = match &read.resolution {
                    Some(LinkResolution::Live { store_id, node_id }) => Some(node_ref(*store_id, *node_id)),
                    _ => None,
                };
                let want = if wanted.contains(n) { target } else { None };
                (read.subscribed != want).then_some((*n, read.subscribed, want))
            })
            .collect()
    });
    let mut subscribe = Vec::new();
    for (_, _, want) in &changes {
        if let Some(t) = want {
            if !store.is_editing(t.store, t.node) {
                subscribe.push(*t);
            }
        }
    }
    READS.with(|r| {
        let mut r = r.borrow_mut();
        for (n, _, want) in &changes {
            if let Some(read) = r.get_mut(n) {
                read.subscribed = *want;
            }
        }
        // A note no longer read is forgotten: read again, it is resolved
        // again (it may have been deleted or put back meanwhile).
        r.retain(|n, read| wanted.contains(n) || read.resolution.is_none());
    });
    // And so is its document.
    let held: Vec<NodeRef> = DOCS.with(|d| d.borrow().keys().copied().collect());
    for n in held.into_iter().filter(|n| !is_read(n)) {
        DOCS.with(|d| d.borrow_mut().remove(&n));
    }
    // Its store's subscription brings its changes from now on; what is held
    // of it may be as old as its last answer.
    for t in subscribe {
        FETCHING.with(|f| f.borrow_mut().insert(t));
        store.send(BackendCommand::GetNode { store_id: t.store, node_id: t.node });
    }
}

/// Whether a sheet of this window reads node `node_id` (counted with the
/// panes holding nodes, `AppStore::is_editing`).
pub(crate) fn holds(store_id: StoreId, node_id: NodeId) -> bool {
    let t = node_ref(store_id, node_id);
    READS.with(|r| r.borrow().values().any(|read| read.subscribed == Some(t)))
}

/// A peer's update of a node: a read note's document takes it (the sheets
/// reading it recompute after, `apply_remote`). An update the held copy
/// cannot take leaves the copy as it was, and the note is asked for again:
/// the answer is the whole document.
pub(crate) fn remote(store: AppStore, store_id: StoreId, node_id: NodeId, bytes: &[u8]) {
    let n = node_ref(store_id, node_id);
    let took = DOCS.with(|d| {
        let mut d = d.borrow_mut();
        let held = d.get_mut(&n)?;
        let next = merged(held, bytes);
        let took = next.is_some();
        if let Some(next) = next {
            *held = next;
        }
        Some(took)
    });
    if took == Some(false) {
        tracing::warn!("a peer's update of a note a sheet reads did not apply; it is asked for again");
        fetch(store, n);
    }
}

/// The connection came back (or `only` was heard again after a gap): every
/// read note (of that store) is fetched again.
pub(crate) fn reconnected(store: AppStore, only: Option<StoreId>) {
    let held: Vec<NodeRef> = READS.with(|r| r.borrow().values().filter_map(|read| read.subscribed).collect::<HashSet<_>>().into_iter().collect());
    for t in held.into_iter().filter(|t| only.is_none_or(|o| o == t.store)) {
        FETCHING.with(|f| f.borrow_mut().insert(t));
        store.send(BackendCommand::GetNode { store_id: t.store, node_id: t.node });
    }
}
