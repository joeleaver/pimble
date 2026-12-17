//! The first sync of a large store, both ways, over one connection.
//!
//! A vault link subscribes to the remote before it reconciles, and every
//! append and state report it sends comes back on that subscription as a
//! notification. Until 2026-12-17 nothing read the subscription until the
//! reconcile and the comparing of reports were done, so a store of more than
//! about 500 documents filled the client's buffer (1024 messages) in its own
//! first upload, and the client closed the subscription. The local side had
//! the same shape: pulling more than 1024 documents overran the in-process
//! broadcast with the link's own applies.

mod common;
use common::*;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pimble_client::PimbleClient;
use pimble_core::{NodeId, StoreId, SyncState};
use pimble_rpc::{StoreChangeKind, VaultDocId};
use pimble_server::faults::LinkFaults;
use pimble_server::{PimbleServer, ServerConfig};

/// Enough that the appends alone pass the 1024 messages a subscription
/// buffers, and so do one device's applies of them.
const DOCUMENTS: usize = 1500;
const FOLDERS: usize = 12;
/// Far past what the sync takes on a loaded machine.
const SYNC_DEADLINE: Duration = Duration::from_secs(300);

/// Every state the link of `store_id` goes through from now on.
async fn watch_states(client: &PimbleClient, store_id: StoreId) -> Arc<Mutex<Vec<SyncState>>> {
    let states = Arc::new(Mutex::new(Vec::new()));
    let mut changes = client.subscribe_store_changes(store_id).await.expect("subscribes to the device's own changes");
    let seen = Arc::clone(&states);
    tokio::spawn(async move {
        while let Some(Ok(change)) = changes.next().await {
            if let StoreChangeKind::SyncStateChanged { state } = change.change_kind {
                seen.lock().unwrap().push(state);
            }
        }
    });
    states
}

/// How often the link has left `Synced` in `states`.
fn drops(states: &Mutex<Vec<SyncState>>) -> usize {
    states.lock().unwrap().windows(2).filter(|pair| matches!(pair[0], SyncState::Synced { .. }) && !matches!(pair[1], SyncState::Synced { .. })).count()
}

async fn synced(client: &PimbleClient, store_id: StoreId) -> bool {
    matches!(client.get_store_sync(store_id).await, Ok((_, SyncState::Synced { .. })))
}

/// Every document's log head on the hosted twin.
async fn heads(env: &Env, store_id: StoreId) -> HashMap<VaultDocId, u64> {
    env.h_admin.vault_list_docs(store_id).await.unwrap().into_iter().map(|doc| (doc.doc_id, doc.head)).collect()
}

/// How many devices' reports the twin holds, over all of `docs`.
async fn reports(env: &Env, store_id: StoreId, docs: &[NodeId]) -> usize {
    let mut held = 0;
    for batch in docs.chunks(128) {
        held += env.h_admin.vault_reports(store_id, batch.iter().copied().map(VaultDocId::Node).collect()).await.unwrap().len();
    }
    held
}

/// Wait until `devices` devices have reported every document, then long
/// enough for a link whose subscription was closed to say so.
async fn all_reported(env: &Env, store_id: StoreId, docs: &[NodeId], devices: usize) {
    let done = wait_until(SYNC_DEADLINE, || async { reports(env, store_id, docs).await >= docs.len() * devices }).await;
    assert!(done, "{} of {} reports reached the twin", reports(env, store_id, docs).await, docs.len() * devices);
    tokio::time::sleep(Duration::from_secs(3)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_store_syncs_first_time_over_one_connection() {
    let env = spawn_env().await;
    let (_a, alice, a_dir) = start_local_server().await;
    env.sign_in(&alice, ALICE).await;
    let (store_id, root_id) = alice.create_store(a_dir.path().join("a.pimble"), "Notes").await.unwrap();
    // Everything under one node, for the burst at the end.
    let all = alice.create_node(store_id, Some(root_id), "folder", "All").await.unwrap();
    let mut docs = vec![root_id, all];
    for f in 0..FOLDERS {
        let folder = alice.create_node(store_id, Some(all), "folder", format!("Folder {f}")).await.unwrap();
        docs.push(folder);
        for n in 0..DOCUMENTS / FOLDERS {
            docs.push(alice.create_node(store_id, Some(folder), "document", format!("Note {f}.{n}")).await.unwrap());
        }
    }

    // The first upload: every document and every report, and the link stays.
    let uploading = watch_states(&alice, store_id).await;
    alice.cloud_host_store(store_id).await.unwrap();
    // A change made while the upload runs, to a document already uploaded, so
    // that the upload itself does not carry it.
    let uploading_now = wait_until(Duration::from_secs(30), || async { heads(&env, store_id).await.len() > 5 }).await;
    assert!(uploading_now, "the upload starts");
    let there = heads(&env, store_id).await;
    let edited = *docs.iter().skip(2).find(|doc| there.get(&VaultDocId::Node(**doc)).is_some_and(|head| *head > 0)).expect("a document is uploaded");
    seed_content(&alice, store_id, edited, "test", "typed during the first upload").await;
    all_reported(&env, store_id, &docs, 1).await;
    assert!(synced(&alice, store_id).await, "the link is up after the first upload: {:?}", uploading.lock().unwrap());
    assert_eq!(drops(&uploading), 0, "the first upload never dropped the link: {:?}", uploading.lock().unwrap());
    let uploaded = heads(&env, store_id).await;
    assert!(docs.iter().all(|doc| uploaded.get(&VaultDocId::Node(*doc)).is_some_and(|head| *head > 0)), "every document is on the twin");

    // A second device reads the whole store, over one connection too, and
    // sends nothing back: it has nothing the twin lacks.
    let (_b, bob, _b_dir) = start_local_server().await;
    env.sign_in(&bob, ALICE).await;
    bob.cloud_add_hosted_store(store_id).await.unwrap();
    let pulling = watch_states(&bob, store_id).await;
    all_reported(&env, store_id, &docs, 2).await;
    assert!(synced(&bob, store_id).await, "the second device's link is up: {:?}", pulling.lock().unwrap());
    assert_eq!(drops(&pulling), 0, "the second device's first pull never dropped the link: {:?}", pulling.lock().unwrap());
    assert_eq!(drops(&uploading), 0, "nor did it drop the first device's: {:?}", uploading.lock().unwrap());
    assert!(node_text(&bob, store_id, edited).await.contains("typed during the first upload"), "what was typed during the upload reached the other device");
    let after = heads(&env, store_id).await;
    let again: Vec<_> = after.iter().filter(|(doc, head)| uploaded.get(*doc) != Some(*head)).collect();
    assert!(again.is_empty(), "a first pull appends nothing: {} documents moved, {:?}", again.len(), again.iter().take(5).collect::<Vec<_>>());

    // Then every document changes at once, faster than they are sent.
    alice.delete_node(store_id, all).await.unwrap();
    let sent = wait_until(SYNC_DEADLINE, || async {
        let now = heads(&env, store_id).await;
        docs[1..].iter().all(|doc| now.get(&VaultDocId::Node(*doc)) > after.get(&VaultDocId::Node(*doc)))
    })
    .await;
    assert!(sent, "every deletion is on the twin");
    assert!(wait_until(SYNC_DEADLINE, || async { child_ids(&bob, store_id, root_id).await.is_empty() }).await, "and reached the other device");
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(drops(&uploading), 0, "the burst never dropped the link that sent it: {:?}", uploading.lock().unwrap());
    assert_eq!(drops(&pulling), 0, "nor the one that read it: {:?}", pulling.lock().unwrap());
}

/// More comes from the remote than the link holds at once: it lets go, asks
/// the remote for what it missed, and stays connected.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_lets_go_of_notifications_asks_for_what_they_said() {
    let env = spawn_env().await;
    let (_a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let store_id = fx.store_id;

    let faults = Arc::new(LinkFaults::new());
    // Room for one notification and no more.
    faults.set_inbox_bytes(1);
    // Nothing else brings what it let go of: not the periodic recheck, not
    // another device's report.
    faults.set_recheck_every(Duration::from_secs(3600));
    faults.set_deaf_to_reports(true);
    let b_dir = tempfile::tempdir().unwrap();
    let mut b = PimbleServer::with_config(ServerConfig { link_faults: Some(Arc::clone(&faults)), ..device_config(b_dir.path()) });
    b.start().await.unwrap();
    let bob = PimbleClient::connect(format!("http://{}", b.addr())).await.unwrap();
    env.sign_in(&bob, ALICE).await;
    bob.cloud_add_hosted_store(store_id).await.unwrap();
    let up = wait_until(SYNC_DEADLINE, || async { synced(&bob, store_id).await && node_text(&bob, store_id, fx.inside).await.contains("socks") }).await;
    assert!(up, "the second device has the store");
    let states = watch_states(&bob, store_id).await;

    let mut made = Vec::new();
    for n in 0..100 {
        made.push(alice.create_node(store_id, Some(fx.shared), "document", format!("Quick {n}")).await.unwrap());
    }
    let here = wait_until(SYNC_DEADLINE, || async {
        let children = child_ids(&bob, store_id, fx.shared).await;
        made.iter().all(|id| children.contains(id)) && faults.asked_again() > 0
    })
    .await;
    assert!(here, "every document came, the link having asked again {} times", faults.asked_again());
    assert_eq!(drops(&states), 0, "the link stayed up: {:?}", states.lock().unwrap());
}
