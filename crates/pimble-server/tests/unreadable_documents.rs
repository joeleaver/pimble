//! A document at rest whose file is gone (deleted, or truncated past
//! loading) is that document's trouble alone (docs/DOCS_AT_REST_CONTRACT.md
//! section 5, "A file that is gone or does not load"): a plain link's
//! reconcile skips it with a warning and syncs every other document, where
//! before it failed at every connect for ever.

mod common;
use common::*;

use std::path::{Path, PathBuf};
use std::time::Duration;

use pimble_client::PimbleClient;
use pimble_core::{AuthMethod, NodeId, RemoteEndpoint, StoreId, SyncState};
use pimble_crdt::NodeDoc;
use pimble_host::disk::testfs as tfs;

const BOUND: Duration = Duration::from_secs(60);

fn node_file(store: &Path, node: NodeId) -> PathBuf {
    store.join("nodes").join(format!("{node}.yrs"))
}

fn on_disk(store: &Path, node: NodeId) -> String {
    tfs::read(node_file(store, node)).ok().and_then(|bytes| NodeDoc::load(&bytes).ok()).map(|doc| doc.text()).unwrap_or_default()
}

async fn append(client: &PimbleClient, store_id: StoreId, node: NodeId, words: &str) {
    client.edit_node(store_id, node, "test", |doc, _now| doc.append_markdown(words).map(|_| ())).await.expect("the edit applies");
}

async fn synced(client: &PimbleClient, store_id: StoreId) -> bool {
    matches!(client.get_store_sync(store_id).await, Ok((_, SyncState::Synced { .. })))
}

#[tokio::test]
async fn a_plain_link_syncs_the_rest_when_one_file_is_gone() {
    if tfs::is_memory() {
        eprintln!("skipped on the memory disk: a file deleted by another program is the machine's disk's");
        return;
    }
    let (server_b, client_b, b_dir) = start_local_server().await;
    let (store_id, root_id) = client_b.create_store(b_dir.path().join("b.pimble"), "B Store").await.unwrap();
    let gone = client_b.create_node(store_id, Some(root_id), "document", "Gone").await.unwrap();
    let kept = client_b.create_node(store_id, Some(root_id), "document", "Kept").await.unwrap();
    seed_content(&client_b, store_id, gone, "seed", "gone text").await;
    seed_content(&client_b, store_id, kept, "seed", "kept text").await;

    let (_server_a, client_a, a_dir) = start_local_server().await;
    let a_path = a_dir.path().join("a.pimble");
    let remote = RemoteEndpoint { url: format!("http://{}", server_b.addr()).parse().unwrap(), auth: AuthMethod::None };
    client_a.add_remote_store(remote.clone(), store_id, Some(a_path.clone())).await.expect("the replica is added");
    let both_here = wait_until(BOUND, || async { on_disk(&a_path, gone).contains("gone text") && on_disk(&a_path, kept).contains("kept text") }).await;
    assert!(both_here && wait_until(BOUND, || synced(&client_a, store_id)).await, "the replica holds both notes and is in step");

    // The link goes down; meanwhile `gone`'s file goes from this side, and
    // both notes change on both sides.
    client_a.set_store_sync(store_id, None).await.unwrap();
    tfs::remove_file(node_file(&a_path, gone)).expect("the file is deleted");
    append(&client_b, store_id, gone, "remote words for the lost note").await;
    append(&client_b, store_id, kept, "remote words").await;
    append(&client_a, store_id, kept, "local words").await;

    client_a.set_store_sync(store_id, Some(remote)).await.unwrap();
    assert!(wait_until(BOUND, || synced(&client_a, store_id)).await, "the reconcile ends, the one unreadable document skipped");
    let pulled = wait_until(BOUND, || async { node_text(&client_a, store_id, kept).await.contains("remote words") }).await;
    let pushed = wait_until(BOUND, || async { node_text(&client_b, store_id, kept).await.contains("local words") }).await;
    assert!(pulled && pushed, "the other document syncs both ways");
    assert!(client_a.get_node(store_id, gone).await.is_err(), "the unreadable one says so when read alone");
    assert!(node_text(&client_b, store_id, gone).await.contains("remote words for the lost note"), "and the remote keeps its copy");
}
