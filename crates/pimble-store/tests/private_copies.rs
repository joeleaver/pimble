//! This computer's private copy of each document it writes
//! (docs/DOCS_AT_REST_CONTRACT.md section 5, "The private copy"): written
//! with every write of a node file, merged in when a document is read from
//! its file, never the store's truth. Each test sets the budget it means, so
//! none depends on `PIMBLE_TEST_DOC_BUDGET`.

use std::path::{Path, PathBuf};

use pimble_core::{Node, NodeId};
use pimble_crdt::NodeDoc;
use pimble_host::disk::testfs as tfs;
use pimble_store::LocalStore;
use tempfile::TempDir;

fn node_file(store: &Path, id: NodeId) -> PathBuf {
    store.join("nodes").join(format!("{id}.yrs"))
}

fn copy_file(store: &LocalStore, id: NodeId) -> PathBuf {
    store.private_copies_dir().unwrap().join(format!("{id}.yrs"))
}

/// A store at `<dir>/s.pimble` with one note holding "start", written and
/// closed, made with this computer's state under `<dir>/state`.
async fn made_store(dir: &Path) -> (PathBuf, PathBuf, NodeId) {
    let (path, state) = (dir.join("s.pimble"), dir.join("state"));
    let mut store = LocalStore::create(&path, "Copies").await.unwrap();
    store.set_state_root(&state);
    let root = store.root_node_id();
    let (note, _) = store.create_node(Node::document("Note"), Some(root)).await.unwrap();
    store.node_doc(note).await.unwrap().append_markdown("start").unwrap();
    store.flush().await.unwrap();
    (path, state, note)
}

/// The store opened with its state root, every document at rest.
async fn opened(path: &Path, state: &Path) -> LocalStore {
    let mut store = LocalStore::open_in(path, Some(state)).await.unwrap();
    store.set_doc_budget(0);
    store
}

/// Every write of a node file writes the same bytes as the private copy,
/// inside the store's state directory; a store with no state root keeps none.
#[tokio::test]
async fn every_write_writes_the_copy() {
    let dir = TempDir::new().unwrap();
    let (path, state, note) = made_store(dir.path()).await;
    let mut store = opened(&path, &state).await;
    assert!(store.private_copies_dir().unwrap().starts_with(store.state_dir().unwrap()));
    assert_eq!(tfs::read(copy_file(&store, note)).unwrap(), tfs::read(node_file(&path, note)).unwrap());

    store.node_doc(note).await.unwrap().append_markdown("more").unwrap();
    store.flush().await.unwrap();
    assert_eq!(tfs::read(copy_file(&store, note)).unwrap(), tfs::read(node_file(&path, note)).unwrap(), "the same bytes again");
    drop(store);

    let bare = LocalStore::open(&path).await.unwrap();
    assert_eq!(bare.private_copies_dir(), None, "a bare store keeps no copies");
}

/// No copy (a fresh computer, a cleared data directory): the folder's file
/// alone is the document, nothing is an error or reported lost, and the copy
/// is written at the next write.
#[tokio::test]
async fn a_missing_copy_is_the_file_alone_until_the_next_write() {
    let dir = TempDir::new().unwrap();
    let (path, state, note) = made_store(dir.path()).await;
    tfs::remove_dir_all(&state).unwrap();
    let mut store = opened(&path, &state).await;
    assert!(!tfs::exists(copy_file(&store, note)));

    assert!(store.peek(note).await.unwrap().unwrap().text().contains("start"));
    store.wake(&[note]).await.unwrap();
    assert!(store.take_regressed().is_empty());
    assert!(store.take_folder_merges().is_empty());
    assert!(!store.has_unwritten(), "the file holds the whole document");
    assert!(!tfs::exists(copy_file(&store, note)), "a wake writes nothing");

    store.node_doc(note).await.unwrap().append_markdown("written").unwrap();
    store.flush().await.unwrap();
    let copy = NodeDoc::load(&tfs::read(copy_file(&store, note)).unwrap()).unwrap();
    assert!(copy.text().contains("start") && copy.text().contains("written"));
}

/// A tool puts an older file over a document at rest, while the store is
/// open: the wake merges the copy back in, marks the document dirty, writes
/// it back at the flush, and reports nothing lost.
#[tokio::test]
async fn an_older_file_put_over_a_document_at_rest_takes_the_copy_back() {
    let dir = TempDir::new().unwrap();
    let (path, state, note) = made_store(dir.path()).await;
    let mut store = opened(&path, &state).await;
    let older = tfs::read(node_file(&path, note)).unwrap();
    store.node_doc(note).await.unwrap().append_markdown("only here").unwrap();
    store.flush().await.unwrap();
    let sv_newer = store.node_state_vector(note).unwrap();
    assert!(!store.tree().is_resident(note));

    tfs::write(node_file(&path, note), &older).unwrap();
    // A read before any wake sees it too.
    assert!(store.peek(note).await.unwrap().unwrap().text().contains("only here"));
    store.absorb_folder().await.unwrap();
    assert!(store.take_regressed().is_empty(), "the copy held it: nothing lost");
    assert!(store.take_folder_merges().is_empty(), "the entry already said all of it: nothing new to announce");
    assert!(store.has_unwritten(), "the file lacks what the copy gave back");
    assert_eq!(store.node_state_vector(note).unwrap(), sv_newer);

    store.flush().await.unwrap();
    assert!(NodeDoc::load(&tfs::read(node_file(&path, note)).unwrap()).unwrap().text().contains("only here"));
    assert!(!store.has_unwritten());
}

/// The same while the store is closed: the open reads the older file (the
/// copy is never the store's truth), a read merges the copy in, and the wake
/// announces what the copy added over the entry, writes it back, and
/// reports nothing lost.
#[tokio::test]
async fn an_older_file_put_over_a_closed_store_takes_the_copy_back() {
    let dir = TempDir::new().unwrap();
    let (path, state, note) = made_store(dir.path()).await;
    let older = tfs::read(node_file(&path, note)).unwrap();
    {
        let mut store = opened(&path, &state).await;
        store.node_doc(note).await.unwrap().append_markdown("only here").unwrap();
        store.flush().await.unwrap();
    }
    tfs::write(node_file(&path, note), &older).unwrap();

    let mut store = opened(&path, &state).await;
    assert_eq!(store.node_state_vector(note).unwrap(), NodeDoc::load(&older).unwrap().state_vector(), "the entry is the folder's file");
    assert!(store.peek(note).await.unwrap().unwrap().text().contains("only here"));
    assert!(!store.tree().is_resident(note), "a peek wakes nothing");

    store.wake(&[note]).await.unwrap();
    assert!(store.take_regressed().is_empty());
    let merges = store.take_folder_merges();
    assert_eq!(merges.iter().map(|m| m.node_id).collect::<Vec<_>>(), vec![note], "what the copy added over the entry is announced");
    assert!(store.has_unwritten());
    store.flush().await.unwrap();
    assert!(NodeDoc::load(&tfs::read(node_file(&path, note)).unwrap()).unwrap().text().contains("only here"));
}

/// The copies live in the store's state directory and nowhere else, so
/// removing that directory (as removing a store or replica does) removes
/// them; the store then opens from its folder alone.
#[tokio::test]
async fn removing_the_state_directory_removes_the_copies() {
    let dir = TempDir::new().unwrap();
    let (path, state, note) = made_store(dir.path()).await;
    let store = opened(&path, &state).await;
    let state_dir = store.state_dir().unwrap().to_path_buf();
    assert!(tfs::exists(copy_file(&store, note)));
    drop(store);
    tfs::remove_dir_all(&state_dir).unwrap();
    assert!(!tfs::exists(&state_dir));

    let store = opened(&path, &state).await;
    assert!(store.peek(note).await.unwrap().unwrap().text().contains("start"));
}

/// Open builds the store from the folder: a copy holding more than its file
/// does not reach the entry or the index, and a copy of a document the store
/// does not hold is never read as one.
#[tokio::test]
async fn open_reads_the_folder_and_never_a_stray_copy() {
    let dir = TempDir::new().unwrap();
    let (path, state, note) = made_store(dir.path()).await;
    let store = opened(&path, &state).await;
    let copies = store.private_copies_dir().unwrap();
    drop(store);

    // A copy with more than the file, and one for a document nobody holds.
    let mut more = NodeDoc::load(&tfs::read(node_file(&path, note)).unwrap()).unwrap();
    more.append_markdown("copy only").unwrap();
    tfs::write(copies.join(format!("{note}.yrs")), more.save()).unwrap();
    let stray = NodeId::new();
    let mut stray_doc = NodeDoc::load(&more.save()).unwrap();
    stray_doc.append_markdown("stray").unwrap();
    tfs::write(copies.join(format!("{stray}.yrs")), stray_doc.save()).unwrap();

    let store = opened(&path, &state).await;
    let file = NodeDoc::load(&tfs::read(node_file(&path, note)).unwrap()).unwrap();
    assert_eq!(store.node_state_vector(note).unwrap(), file.state_vector(), "the entry is the file's");
    assert!(!store.tree().is_resident(note), "nothing was woken to build it");
    assert!(!store.tree().is_held(stray));
    assert!(!store.doc_ids().contains(&stray));
    assert!(store.peek(stray).await.unwrap().is_none());
    assert!(store.get_node(stray).await.is_err());
}
