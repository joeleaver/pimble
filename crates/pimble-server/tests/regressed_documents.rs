//! A document at rest whose file is written over with an older copy (a
//! backup restore, a sync tool resolving a conflict without a conflict copy)
//! has nothing in memory to write back. This computer's private copy of it
//! (`<state dir>/docs/<id>.yrs`) brings back what it wrote itself; when that
//! copy is gone too (a cleared data directory), the store takes the file as
//! it is and reports the document as regressed, and the store's link brings
//! back what the older copy lacks (docs/DOCS_AT_REST_CONTRACT.md section 5).
//! A plain link reconciles the document with its remote again; a vault link
//! reads its log again from the start. Without that, the remote, which
//! learned this side's newer state at its last connect, would send nothing
//! until the next one.
//!
//! These tests remove the private copy with the file's overwrite, so what
//! comes back can only have come over the link: the regressed path.
//!
//! At the test budget of zero every document nobody has open rests after its
//! flush, so the overwritten file is the regressed path; with no limit the
//! document stays resident and is written back as before.

mod common;
use common::*;

use std::path::{Path, PathBuf};
use std::time::Duration;

use pimble_client::PimbleClient;
use pimble_core::{AuthMethod, NodeId, RemoteEndpoint, StoreId};
use pimble_crdt::NodeDoc;
use pimble_host::disk::testfs as tfs;

/// How long a lost edit may take to come back: the folder's settle, the
/// link's round trip and the flush after it, with room for a loaded machine.
const BOUND: Duration = Duration::from_secs(60);

fn node_file(store: &Path, node: NodeId) -> PathBuf {
    store.join("nodes").join(format!("{node}.yrs"))
}

/// This computer's private copy of `node` (`<state dir>/docs/<node>.yrs`),
/// wherever under `data` the test server keeps its stores' state.
fn private_copy(data: &Path, node: NodeId) -> Option<PathBuf> {
    let name = format!("{node}.yrs");
    let mut dirs = vec![data.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for path in tfs::read_dir(&dir).unwrap_or_default() {
            if tfs::is_dir(&path) {
                dirs.push(path);
            } else if path.file_name().is_some_and(|n| n.to_string_lossy() == name) && path.parent().and_then(Path::file_name).is_some_and(|d| d == "docs") {
                return Some(path);
            }
        }
    }
    None
}

/// The text of `node`'s file as it is on the disk now.
fn text_on_disk(store: &Path, node: NodeId) -> String {
    tfs::read(node_file(store, node)).ok().and_then(|bytes| NodeDoc::load(&bytes).ok()).map(|doc| doc.text()).unwrap_or_default()
}

async fn append(client: &PimbleClient, store_id: StoreId, node: NodeId, words: &str) {
    client.edit_node(store_id, node, "test", |doc, _now| doc.append_markdown(words).map(|_| ())).await.expect("the edit applies");
}

/// Edit `node` on `client` with `words`, wait until `reached` says the other
/// side holds it and the edit is in `node`'s file here, then write `older`
/// (the file as it was before) over it, and wait for the words to come back:
/// in what the server answers and in the file.
async fn written_over_and_brought_back<R, Fut>(client: &PimbleClient, store_id: StoreId, store: &Path, data: &Path, node: NodeId, words: &str, reached: R)
where
    R: Fn() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let older = tfs::read(node_file(store, node)).expect("the note's file is there");
    let mut changes = client.subscribe_store_changes(store_id).await.expect("subscribing to the store's changes");
    append(client, store_id, node, words).await;
    assert!(wait_until(BOUND, &reached).await, "the edit reaches the other side");
    // The edit's `modified_at` stamp, then the file holding the document as
    // the server does: nothing left to write, so the document is at rest
    // when the older copy lands, at the test budget.
    wait_stamped(&mut changes, &[node]).await;
    let flushed = wait_until(BOUND, || async {
        let held = client.get_node(store_id, node).await.ok().and_then(|n| NodeDoc::load(&n.content).ok()).map(|doc| doc.state_vector());
        let on_disk = tfs::read(node_file(store, node)).ok().and_then(|bytes| NodeDoc::load(&bytes).ok()).map(|doc| doc.state_vector());
        held.is_some() && held == on_disk
    })
    .await;
    assert!(flushed && text_on_disk(store, node).contains(words), "the edit and its stamp are flushed here");

    // This computer's own copy goes too, or it would bring the words back
    // by itself and the link would never be asked.
    let copy = private_copy(data, node).expect("this computer keeps a private copy of what it wrote");
    tfs::remove_file(&copy).expect("the private copy is removed");
    tfs::write(node_file(store, node), &older).expect("the older copy is written over the file");
    let back = wait_until(BOUND, || async { node_text(client, store_id, node).await.contains(words) && text_on_disk(store, node).contains(words) }).await;
    assert!(back, "what the older copy lacked comes back from the link, and is on the disk again");
}

#[tokio::test]
async fn a_plain_link_brings_back_what_an_older_copy_lost() {
    if tfs::is_memory() {
        eprintln!("skipped on the memory disk: a file written over by another program is the machine's disk's");
        return;
    }
    let (server_b, client_b, b_dir) = start_local_server().await;
    let (store_id, root_id) = client_b.create_store(b_dir.path().join("b.pimble"), "B Store").await.unwrap();
    let note = client_b.create_node(store_id, Some(root_id), "document", "Note").await.unwrap();
    seed_content(&client_b, store_id, note, "seed", "hello").await;

    let (_server_a, client_a, a_dir) = start_local_server().await;
    let a_path = a_dir.path().join("a.pimble");
    let remote = RemoteEndpoint { url: format!("http://{}", server_b.addr()).parse().unwrap(), auth: AuthMethod::None };
    client_a.add_remote_store(remote, store_id, Some(a_path.clone())).await.expect("the replica is added");
    assert!(wait_until(BOUND, || async { text_on_disk(&a_path, note).contains("hello") }).await, "the replica holds the note on its disk");

    let words = "kept on the remote";
    written_over_and_brought_back(&client_a, store_id, &a_path, a_dir.path(), note, words, || async { node_text(&client_b, store_id, note).await.contains(words) }).await;
}

#[tokio::test]
async fn a_vault_link_reads_the_log_again_for_what_an_older_copy_lost() {
    if tfs::is_memory() {
        eprintln!("skipped on the memory disk: a file written over by another program is the machine's disk's");
        return;
    }
    let env = spawn_env().await;
    let (_server, client, dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &client, dir.path()).await;
    let store = dir.path().join("a.pimble");
    assert!(text_on_disk(&store, fx.inside).contains("socks and a map"), "the note is on the disk");

    let head = env.head_on_h(fx.store_id, fx.inside).await;
    written_over_and_brought_back(&client, fx.store_id, &store, dir.path(), fx.inside, "kept on the twin", || async { env.head_on_h(fx.store_id, fx.inside).await > head }).await;
}
