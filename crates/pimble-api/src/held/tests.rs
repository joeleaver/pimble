//! What a change heard on a store's subscription does to what is held: its
//! entry taken by the freshness rules (held/entries/tests.rs pins those),
//! its update merged into a cached document, the store's row followed, and
//! nothing taken from a stream a newer session replaced.

use super::*;
use crate::held::entries::next_ask;
use pimble_core::{EntryVersion, Node, NodeEntry, Store};
use pimble_crdt::NodeDoc;

const EPOCH: u64 = 3;

fn at(seq: u64) -> EntryVersion {
    EntryVersion { epoch: EPOCH, seq }
}

fn entry(id: NodeId, parent: Option<NodeId>, title: &str, version: EntryVersion, children: &[NodeId]) -> NodeEntry {
    let mut entry = Node::document(title).entry();
    entry.id = id;
    entry.parent_id = parent;
    entry.stored_children = children.to_vec();
    entry.version = version;
    entry
}

fn change(store: StoreId, kind: StoreChangeKind, entry: Option<NodeEntry>, update: Option<Vec<u8>>, seq: u64) -> StoreChange {
    StoreChange { store, kind, source: Some("elsewhere".into()), update, entry, at: Some(at(seq)) }
}

/// A store held live as session `session`, whole: `root` lists `note`.
struct Fixture {
    held: Held,
    store: StoreId,
    session: u64,
    root: NodeId,
    note: NodeId,
}

fn fixture() -> Fixture {
    let (store, root, note) = (StoreId::new(), NodeId::new(), NodeId::new());
    let mut held = Held::default();
    let mut row = Store::new_local("Work", std::path::PathBuf::new());
    row.id = store;
    held.stores.push(row);
    held.listed = true;
    let session = next_ask();
    let h = held.store_mut(store);
    h.begin_session(session);
    let mut entries = vec![entry(root, None, "Work", at(1), &[note]), entry(note, Some(root), "Note", at(2), &[])];
    for e in &mut entries {
        e.judged = Some(Judgement { access: StoreAccess::Full, attachments: 0, as_of: at(2) });
    }
    let answer = Entries { store, epoch: EPOCH, as_of: at(2), entries };
    assert!(matches!(h.take(next_ask(), &answer, Covered::All), Taken::Taken { .. }));
    h.state.complete = true;
    Fixture { held, store, session, root, note }
}

/// A heard update of a cached document is merged into it; one of a
/// document not cached keeps nothing but the entry.
#[test]
fn a_heard_update_reaches_the_cached_document_only() {
    let mut f = fixture();
    let mut doc = NodeDoc::new();
    doc.replace_plain_text("before").unwrap();
    let mut theirs = NodeDoc::load(&doc.save()).unwrap();
    f.held.store_mut(f.store).docs.insert(f.note, doc);
    let before = theirs.state_vector();
    theirs.replace_plain_text("after").unwrap();
    let update = theirs.diff_since(&before).unwrap();
    let kind = StoreChangeKind::ContentUpdated { node_id: f.note };
    let applied = f.held.apply(f.session, &change(f.store, kind, Some(entry(f.note, Some(f.root), "Note", at(3), &[])), Some(update), 3));
    assert!(applied.taken);
    let h = f.held.store_mut(f.store);
    assert_eq!(h.docs.get(f.note).unwrap().text(), "after");
    assert_eq!(h.docs.len(), 1, "the root's document is not read for a change to its child");
}

/// Rule 1: a change of a stream a newer session replaced is not taken,
/// and the end of that stream does not end the newer one.
#[test]
fn a_replaced_stream_is_not_heard() {
    let mut f = fixture();
    let newer = next_ask();
    f.held.store_mut(f.store).begin_session(newer);
    let kind = StoreChangeKind::MetadataUpdated { node_id: f.note };
    let applied = f.held.apply(f.session, &change(f.store, kind, Some(entry(f.note, Some(f.root), "Renamed", at(4), &[])), None, 4));
    assert!(!applied.taken);
    assert_eq!(f.held.store(f.store).unwrap().state.entry(f.note).unwrap().metadata.title, "Note");
    f.held.lost(f.store, f.session);
    assert!(f.held.store(f.store).unwrap().live(), "the old stream's end leaves the new session live");
    f.held.lost(f.store, newer);
    assert!(!f.held.store(f.store).unwrap().live());
}

/// How the store is held changed: the rows are listed again and no
/// judgement held of it is current until it is asked again.
#[test]
fn access_changed_asks_every_judgement_again() {
    let mut f = fixture();
    assert!(f.held.store(f.store).unwrap().state.fresh(f.note));
    let applied = f.held.apply(f.session, &change(f.store, StoreChangeKind::AccessChanged, None, None, 5));
    assert!(applied.taken);
    assert!(!f.held.listed);
    let h = f.held.store(f.store).unwrap();
    assert!(!h.state.fresh(f.note) && !h.state.fresh(f.root));
}

/// Rule 2: a change of another epoch (the server's index restarted) is not
/// taken, and the store is to be subscribed to again.
#[test]
fn another_epoch_resubscribes() {
    let mut f = fixture();
    let mut renamed = entry(f.note, Some(f.root), "Renamed", EntryVersion { epoch: EPOCH + 1, seq: 1 }, &[]);
    renamed.judged = None;
    let mut heard = change(f.store, StoreChangeKind::MetadataUpdated { node_id: f.note }, Some(renamed), None, 1);
    heard.at = Some(EntryVersion { epoch: EPOCH + 1, seq: 1 });
    let applied = f.held.apply(f.session, &heard);
    assert!(applied.resubscribe && !applied.taken);
    assert!(!f.held.store(f.store).unwrap().live());
}
