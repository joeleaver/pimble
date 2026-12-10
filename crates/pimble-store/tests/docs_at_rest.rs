//! Documents at rest (docs/DOCS_AT_REST_CONTRACT.md sections 4, 5 and 10): an
//! open store holds its documents' entries and decodes a document only while
//! something needs it. Each test sets the budget it means, so none depends on
//! `PIMBLE_TEST_DOC_BUDGET`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use pimble_core::{Node, NodeId, Place};
use pimble_crdt::NodeDoc;
use pimble_host::disk::testfs as tfs;
use pimble_store::{LocalStore, StoreManager};
use tempfile::TempDir;

fn node_file(store: &Path, id: NodeId) -> PathBuf {
    store.join("nodes").join(format!("{id}.yrs"))
}

/// The ids `store` holds decoded now.
fn resident(store: &LocalStore) -> HashSet<NodeId> {
    store.doc_ids().into_iter().filter(|&id| store.tree().is_resident(id)).collect()
}

/// A store at `<dir>/s.pimble` with three notes under the root, the first
/// with some text, written and closed.
async fn made_store(dir: &Path) -> (PathBuf, NodeId, [NodeId; 3]) {
    let path = dir.join("s.pimble");
    let mut store = LocalStore::create(&path, "At rest").await.unwrap();
    let root = store.root_node_id();
    let mut notes = [root; 3];
    for (i, note) in notes.iter_mut().enumerate() {
        *note = store.create_node(Node::document(format!("Note {i}")), Some(root)).await.unwrap().0;
    }
    store.node_doc(notes[0]).await.unwrap().append_markdown("first words").unwrap();
    store.flush().await.unwrap();
    (path, root, notes)
}

/// A store opened from its folder, kept to `budget` bytes beside what is
/// pinned.
async fn opened(path: &Path, budget: u64) -> LocalStore {
    let mut store = LocalStore::open(path).await.unwrap();
    store.set_doc_budget(budget);
    store
}

/// Opening reads every document's entry and keeps no document decoded.
#[tokio::test]
async fn open_holds_no_document_resident() {
    let dir = TempDir::new().unwrap();
    let (path, root, notes) = made_store(dir.path()).await;
    let store = opened(&path, u64::MAX).await;
    assert_eq!(store.resident_footprint(), (0, 0));
    assert!(resident(&store).is_empty());
    for id in [root, notes[0], notes[1], notes[2]] {
        assert!(store.tree().is_held(id), "{id} is held at rest");
    }
    // The entries answer what the documents would.
    assert_eq!(store.get_node_without_content(root).unwrap().children, notes.to_vec());
    assert_eq!(store.get_node_without_content(notes[1]).unwrap().metadata.title, "Note 1");
    assert!(NodeDoc::text_of(&store.get_node(notes[0]).await.unwrap().content).contains("first words"));
    assert!(resident(&store).is_empty(), "a read does not wake");
}

/// A write wakes the documents it edits and nothing else, and the rest stay
/// at rest.
#[tokio::test]
async fn a_write_wakes_only_what_it_needs() {
    let dir = TempDir::new().unwrap();
    let (path, root, [a, b, c]) = made_store(dir.path()).await;
    let mut store = opened(&path, u64::MAX).await;

    // A rename edits the node's own document.
    let mut metadata = store.get_node_without_content(a).unwrap().metadata;
    metadata.title = "A renamed".into();
    store.update_node_metadata(a, &metadata).await.unwrap();
    assert_eq!(resident(&store), HashSet::from([a]));

    // A new child edits its parent's list and the new document.
    let (child, _) = store.create_node(Node::document("Child"), Some(b)).await.unwrap();
    assert_eq!(resident(&store), HashSet::from([a, b, child]));

    // A peer's text merges into its one document.
    let mut elsewhere = NodeDoc::load(&store.node_doc_bytes(c).await.unwrap()).unwrap();
    let before = elsewhere.state_vector();
    elsewhere.append_markdown("from a peer").unwrap();
    store.apply_node_update(c, &elsewhere.diff_since(&before).unwrap()).await.unwrap();
    assert_eq!(resident(&store), HashSet::from([a, b, child, c]));
    assert!(!store.tree().is_resident(root), "the root was never needed");

    // A move edits the node and both lists: the root's too now.
    store.move_node(c, b, Place::First).await.unwrap();
    assert_eq!(resident(&store), HashSet::from([a, b, child, c, root]));
    assert_eq!(store.get_node_without_content(b).unwrap().children, vec![c, child]);
}

/// A dirty document and an open one are never put to rest, whatever the
/// budget; once written, or closed, they are.
#[tokio::test]
async fn dirty_and_open_documents_are_never_trimmed() {
    let dir = TempDir::new().unwrap();
    let (path, _, [a, b, c]) = made_store(dir.path()).await;
    let mut store = opened(&path, 0).await;

    store.node_doc(a).await.unwrap().append_markdown("unwritten").unwrap();
    store.set_open(HashSet::from([b]));
    store.wake(&[b, c]).await.unwrap();
    assert_eq!(resident(&store), HashSet::from([a, b, c]));

    store.trim();
    assert_eq!(resident(&store), HashSet::from([a, b]), "the dirty one and the open one stay; the other rests");

    store.flush().await.unwrap();
    assert_eq!(resident(&store), HashSet::from([b]), "written, the edited one rests");
    assert!(tfs::read(node_file(&path, a)).map(|bytes| NodeDoc::load(&bytes).unwrap().text()).unwrap().contains("unwritten"));

    store.set_open(HashSet::new());
    store.trim();
    assert!(resident(&store).is_empty(), "closed, it rests too");
    assert_eq!(store.resident_footprint(), (0, 0));
}

/// A peek reads a document without changing which are resident.
#[tokio::test]
async fn a_peek_does_not_change_residency() {
    let dir = TempDir::new().unwrap();
    let (path, _, [a, b, _]) = made_store(dir.path()).await;
    let mut store = opened(&path, u64::MAX).await;
    store.wake(&[b]).await.unwrap();
    let footprint = store.resident_footprint();

    let text = store.peek(a).await.unwrap().expect("held").text();
    assert!(text.contains("first words"));
    assert!(store.peek(b).await.unwrap().is_some());
    assert!(store.peek(NodeId::new()).await.unwrap().is_none(), "not held, nothing to read");
    assert_eq!(resident(&store), HashSet::from([b]), "the one at rest stays at rest, the resident one resident");
    assert_eq!(store.resident_footprint(), footprint);
}

/// The manager trims every store it holds together, least recently used
/// first across all of them, and a peek counts as a use.
#[tokio::test]
async fn the_manager_trims_least_recently_used_first_across_stores() {
    let dir = TempDir::new().unwrap();
    let (path_one, _, [a, c, _]) = made_store(&dir.path().join("one")).await;
    let (path_two, _, [b, _, _]) = made_store(&dir.path().join("two")).await;
    let mut manager = StoreManager::new().with_doc_budget(u64::MAX);
    let one = manager.open_local_store(&path_one).await.unwrap();
    let two = manager.open_local_store(&path_two).await.unwrap();
    let bytes_of = |manager: &StoreManager, store: pimble_core::StoreId| {
        manager.resident_footprint().into_iter().find(|(id, ..)| *id == store).map(|(_, _, bytes)| bytes).unwrap()
    };
    assert_eq!(bytes_of(&manager, one) + bytes_of(&manager, two), 0, "opened at rest");

    // Woken in the order a (one), b (two), c (one); then a is read.
    manager.wake(one, &[a]).await.unwrap();
    let weight_a = bytes_of(&manager, one);
    manager.wake(two, &[b]).await.unwrap();
    let weight_b = bytes_of(&manager, two);
    manager.wake(one, &[c]).await.unwrap();
    let weight_c = bytes_of(&manager, one) - weight_a;
    assert!(weight_a > 0 && weight_b > 0 && weight_c > 0);
    assert!(manager.peek(one, a).await.unwrap().is_some());
    // Least recently used first: b, then c, then a.

    manager.set_doc_budget(weight_c + weight_a);
    manager.trim();
    assert!(!manager.tree(two).unwrap().is_resident(b), "b, in the other store, was used longest ago");
    assert!(manager.tree(one).unwrap().is_resident(a) && manager.tree(one).unwrap().is_resident(c));

    manager.set_doc_budget(weight_a);
    manager.trim();
    assert!(!manager.tree(one).unwrap().is_resident(c));
    assert!(manager.tree(one).unwrap().is_resident(a), "the peek made a the most recent");

    manager.set_doc_budget(0);
    manager.trim();
    assert!(manager.resident_footprint().iter().all(|(_, count, bytes)| (*count, *bytes) == (0, 0)));
}

/// Another process writes a document's file while it rests here: the write
/// that wakes it takes the file in as a folder merge, announced once, and
/// the edit lands on top of it.
#[tokio::test]
async fn a_file_changed_at_rest_is_a_folder_merge_when_woken() {
    let dir = TempDir::new().unwrap();
    let (path, _, [a, b, _]) = made_store(dir.path()).await;
    let mut store = opened(&path, 0).await;

    // The other computer, on a copy of the folder, writes both notes.
    let other_path = dir.path().join("other").join("s.pimble");
    tfs::copy_dir(&path, &other_path).unwrap();
    let mut other = opened(&other_path, 0).await;
    other.node_doc(a).await.unwrap().append_markdown("written elsewhere").unwrap();
    other.node_doc(b).await.unwrap().append_markdown("also elsewhere").unwrap();
    other.flush().await.unwrap();
    let sv_before = store.node_state_vector(a).unwrap();
    let file_before = tfs::read(node_file(&path, a)).unwrap();
    for id in [a, b] {
        tfs::write(node_file(&path, id), tfs::read(node_file(&other_path, id)).unwrap()).unwrap();
    }

    // A write wakes a: the file's change is a folder merge, the edit is on
    // top, and nothing is reported lost.
    store.node_doc(a).await.unwrap().append_markdown("written here").unwrap();
    let merges = store.take_folder_merges();
    assert_eq!(merges.len(), 1, "one merge, for the woken document");
    let merge = &merges[0];
    assert_eq!(merge.node_id, a);
    assert!(merge.effect.changed && merge.effect.content);
    assert_eq!(merge.before.as_ref().unwrap().state_vector, sv_before);
    // What it announces is exactly what the other computer added.
    let mut replay = NodeDoc::load(&file_before).unwrap();
    replay.apply_update(&merge.update).unwrap();
    assert!(replay.text().contains("written elsewhere") && !replay.text().contains("written here"));
    let text = store.peek(a).await.unwrap().unwrap().text();
    assert!(text.contains("written elsewhere") && text.contains("written here"), "{text:?}");
    assert!(store.take_regressed().is_empty());

    // The folder watch wakes b the same way: one merge, nothing to write.
    store.absorb_folder().await.unwrap();
    let merges = store.take_folder_merges();
    assert_eq!(merges.iter().map(|m| m.node_id).collect::<Vec<_>>(), vec![b]);
    assert!(store.peek(b).await.unwrap().unwrap().text().contains("also elsewhere"));
    assert!(!store.tree().is_resident(b), "absorbed, it rests again within the budget");
    assert!(store.take_regressed().is_empty());
}

/// A tool puts an older copy of a file over a document at rest, in a store
/// with no private copies (a bare store: no state directory, so nothing
/// else holds what the file lost): the store takes the file as it is and
/// reports the document regressed, for its links to reconcile. With a
/// private copy the copy gives it back (`tests/private_copies.rs`). Once for a copy that lacks an insert, once for a copy that
/// lacks only a delete (the state vectors are then equal).
#[tokio::test]
async fn an_older_copy_put_over_a_document_at_rest_is_reported() {
    let dir = TempDir::new().unwrap();
    let (path, root, [a, b, _]) = made_store(dir.path()).await;
    let mut store = opened(&path, 0).await;
    let child = store.create_node(Node::document("Child"), Some(b)).await.unwrap().0;
    store.flush().await.unwrap();
    let older_a = tfs::read(node_file(&path, a)).unwrap();
    let older_b = tfs::read(node_file(&path, b)).unwrap();

    // Newer: text added to a, the child taken out of b's list (a delete only).
    store.node_doc(a).await.unwrap().append_markdown("only here").unwrap();
    assert!(store.node_doc(b).await.unwrap().remove_child(child).unwrap());
    let sv_b = store.node_state_vector(b).unwrap();
    store.flush().await.unwrap();
    assert_eq!(sv_b, NodeDoc::load(&older_b).unwrap().state_vector(), "a delete does not advance the vector");
    assert!(resident(&store).is_empty());

    tfs::write(node_file(&path, a), &older_a).unwrap();
    tfs::write(node_file(&path, b), &older_b).unwrap();
    store.wake(&[a, b]).await.unwrap();
    let mut regressed = store.take_regressed();
    regressed.sort_by_key(|id| id.to_string());
    let mut expected = vec![a, b];
    expected.sort_by_key(|id| id.to_string());
    assert_eq!(regressed, expected);
    assert!(store.take_regressed().is_empty(), "reported once");

    // The entry follows the file.
    assert!(!store.peek(a).await.unwrap().unwrap().text().contains("only here"));
    assert_eq!(store.node_state_vector(a).unwrap(), NodeDoc::load(&older_a).unwrap().state_vector());
    assert_eq!(store.get_node_without_content(b).unwrap().children, vec![child]);
    assert_eq!(store.get_node_without_content(root).unwrap().children.len(), 3);
}

/// Edits made to documents at rest, each woken, edited, written and put back
/// to rest, are all there after a reopen.
#[tokio::test]
async fn reopen_after_edits_at_rest_keeps_them() {
    let dir = TempDir::new().unwrap();
    let (path, root, [a, b, c]) = made_store(dir.path()).await;
    let child;
    {
        let mut store = opened(&path, 0).await;
        let mut metadata = store.get_node_without_content(a).unwrap().metadata;
        metadata.title = "A renamed".into();
        store.update_node_metadata(a, &metadata).await.unwrap();
        store.flush().await.unwrap();
        assert!(resident(&store).is_empty());

        store.node_doc(b).await.unwrap().append_markdown("b's words").unwrap();
        store.flush().await.unwrap();
        child = store.create_node(Node::document("Child"), Some(a)).await.unwrap().0;
        store.flush().await.unwrap();
        store.move_node(child, b, Place::Last).await.unwrap();
        store.flush().await.unwrap();
        store.delete_node(c).await.unwrap();
        store.flush().await.unwrap();
        assert!(resident(&store).is_empty());
        assert!(store.repair_tree().await.unwrap().is_none());
    }

    let store = opened(&path, 0).await;
    assert!(resident(&store).is_empty());
    assert!(store.tree().validate_tree().is_empty());
    assert_eq!(store.get_node(a).await.unwrap().metadata.title, "A renamed");
    assert!(NodeDoc::text_of(&store.get_node(b).await.unwrap().content).contains("b's words"));
    assert_eq!(store.get_node_without_content(b).unwrap().children, vec![child]);
    assert!(store.get_node_without_content(a).unwrap().children.is_empty());
    assert_eq!(store.get_node_without_content(root).unwrap().children, vec![a, b]);
    assert!(store.get_node(c).await.is_err(), "deleted");
    assert!(store.tree().is_held(c), "a tombstone, held");
}

/// A peer's note: its id, the update that makes it (its fields, no children),
/// the update that then adds a child to its list, and the later update that
/// only deletes that child. Merged before the child arrives, the deletes-only
/// update deletes what is not there yet, so it waits (yrs's pending delete
/// set) and integrates nothing.
struct PeerNote {
    id: NodeId,
    made: Vec<u8>,
    child_added: Vec<u8>,
    child_deleted: Vec<u8>,
}

fn peer_note(parent: NodeId) -> PeerNote {
    let mut peer = NodeDoc::new();
    peer.init("document", "Peer's note", Some(parent), "2026-12-10T10:00:00Z").unwrap();
    let made = peer.save();
    let sv = peer.state_vector();
    peer.insert_child(0, NodeId::new()).unwrap();
    let child_added = peer.diff_since(&sv).unwrap();
    let sv = peer.state_vector();
    peer.remove_child_at(0).unwrap();
    PeerNote { id: NodeId::new(), made, child_added, child_deleted: peer.diff_since(&sv).unwrap() }
}

/// A deletes-only update for a document not held before makes a document
/// whose only content waits: it is written before it rests, so the updates
/// that bring what the deletes delete wake it from its file and the deletes
/// take effect. Before 2026-12-10 nothing marked it dirty, it rested with no
/// file, and the next update failed to wake it.
#[tokio::test]
async fn a_new_document_holding_only_waiting_deletes_is_written_before_it_rests() {
    let dir = TempDir::new().unwrap();
    let (path, root, _) = made_store(dir.path()).await;
    let mut store = opened(&path, 0).await;
    let note = peer_note(root);

    let effect = store.apply_node_update(note.id, &note.child_deleted).await.unwrap();
    assert!(!effect.changed && effect.stored, "nothing to announce, but something to save");
    assert!(store.tree().is_held(note.id));
    store.flush().await.unwrap();
    assert!(!store.tree().is_resident(note.id), "at budget 0 it rests once written");
    assert!(node_file(&path, note.id).exists(), "and its file holds the waiting deletes");

    store.apply_node_update(note.id, &note.made).await.unwrap();
    let effect = store.apply_node_update(note.id, &note.child_added).await.unwrap();
    assert!(effect.changed && effect.structure);
    assert!(store.tree().entry(note.id).unwrap().raw_children.is_empty(), "the waiting delete took effect");
    store.flush().await.unwrap();

    let reopened = opened(&path, 0).await;
    let entry = reopened.tree().entry(note.id).unwrap();
    assert!(entry.raw_children.is_empty());
    assert_eq!(entry.fields.as_ref().unwrap().title, "Peer's note");
}

/// A deletes-only update into a document already held (woken, clean) marks it
/// dirty, so its waiting deletes reach its file before it rests again, and
/// take effect when what they delete arrives. Before 2026-12-10 it rested
/// clean and the deletes were lost: the child they removed came back.
#[tokio::test]
async fn waiting_deletes_merged_into_a_held_document_reach_its_file() {
    let dir = TempDir::new().unwrap();
    let (path, root, _) = made_store(dir.path()).await;
    let mut store = opened(&path, 0).await;
    let note = peer_note(root);
    store.apply_node_update(note.id, &note.made).await.unwrap();
    store.flush().await.unwrap();
    assert!(!store.tree().is_resident(note.id), "held, written and at rest");

    let effect = store.apply_node_update(note.id, &note.child_deleted).await.unwrap();
    assert!(!effect.changed && effect.stored);
    store.flush().await.unwrap();
    assert!(!store.tree().is_resident(note.id), "written, then at rest");

    store.apply_node_update(note.id, &note.child_added).await.unwrap();
    assert!(store.tree().entry(note.id).unwrap().raw_children.is_empty(), "the waiting delete took effect");
}
