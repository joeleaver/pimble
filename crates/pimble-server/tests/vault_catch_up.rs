//! The vault link's catch-up at connect diffs only what is owed
//! (docs/STRUCTURE_INDEX_CONTRACT.md wave 0). A reconnect between replicas
//! in step judges each document by its state vector against the one the
//! remote is known to hold, and encodes no diff of any of them; an edit made
//! while the link was down still goes out, a delete-only one included (a
//! delete moves no clock, so it is owed through the document's mark, never
//! through its vector).

mod common;
use common::*;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use pimble_client::PimbleClient;
use pimble_core::{NodeId, StoreId, SyncState};
use pimble_crdt::NodeDoc;
use pimble_rpc::EditOperation;
use pimble_server::faults::LinkFaults;
use pimble_server::{PimbleServer, ServerConfig};
use yrs::{Map, Out, Transact};

/// The documents the store holds once the fixture's are joined by these.
const DOCUMENTS: usize = 50;
/// The `custom` key the delete-only edit takes away.
const MARK: &str = "wave-0-mark";

async fn synced(client: &PimbleClient, store_id: StoreId) -> bool {
    matches!(client.get_store_sync(store_id).await, Ok((_, SyncState::Synced { .. })))
}

/// Every document's log head on the hosted twin.
async fn heads(env: &Env, store_id: StoreId, docs: &[NodeId]) -> HashMap<NodeId, u64> {
    let mut heads = HashMap::new();
    for doc in docs {
        heads.insert(*doc, env.head_on_h(store_id, *doc).await);
    }
    heads
}

/// Wait until the link says it is synced and nothing has reached the twin for
/// a while: the hosting pushes, the server's `modified_at` stamps and the
/// state reports all behind it.
async fn settle(env: &Env, client: &PimbleClient, store_id: StoreId, docs: &[NodeId]) -> HashMap<NodeId, u64> {
    let mut last = heads(env, store_id, docs).await;
    let mut quiet_since = tokio::time::Instant::now();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let now = heads(env, store_id, docs).await;
        if now != last {
            last = now;
            quiet_since = tokio::time::Instant::now();
        } else if quiet_since.elapsed() >= Duration::from_secs(3) && synced(client, store_id).await {
            return last;
        }
        assert!(tokio::time::Instant::now() < deadline, "the store never settled on the twin");
    }
}

/// Take the network away and wait until the link has noticed.
async fn offline(faults: &LinkFaults, client: &PimbleClient, store_id: StoreId) {
    faults.set_offline(true);
    let noticed = wait_until(Duration::from_secs(15), || async { !synced(client, store_id).await }).await;
    assert!(noticed, "the link notices its network is gone");
}

async fn online(faults: &LinkFaults, client: &PimbleClient, store_id: StoreId) {
    faults.set_offline(false);
    let back = wait_until(Duration::from_secs(30), || async { synced(client, store_id).await }).await;
    assert!(back, "the link connects again");
}

/// What a device holds of a document: its delete digest, its text and
/// whether its `custom` map still has [`MARK`].
async fn held(client: &PimbleClient, store_id: StoreId, node: NodeId) -> Option<([u8; 32], String, bool)> {
    let node = client.get_node(store_id, node).await.ok()?;
    let doc = NodeDoc::load(&node.content).ok()?;
    let marked = node.metadata.custom.contains_key(MARK);
    Some((doc.delete_set_digest(), doc.text(), marked))
}

#[tokio::test]
async fn vault_catch_up_diffs_only_what_is_owed() {
    let env = spawn_env().await;
    let faults = Arc::new(LinkFaults::new());
    let dir = tempfile::tempdir().unwrap();
    let mut server = PimbleServer::with_config(ServerConfig { link_faults: Some(Arc::clone(&faults)), ..device_config(dir.path()) });
    server.start().await.expect("the device starts");
    let client = PimbleClient::connect(format!("http://{}", server.addr())).await.unwrap();
    let fx = hosted_fixture(&env, &client, dir.path()).await;
    let store_id = fx.store_id;

    let mut docs = vec![fx.root_id, fx.shared, fx.inside, fx.deeper, fx.leaf, fx.private];
    while docs.len() < DOCUMENTS {
        let id = client.create_node(store_id, Some(fx.root_id), "document", format!("Note {}", docs.len())).await.unwrap();
        docs.push(id);
    }
    // The document the delete-only edit is made on carries the key it takes away.
    let deleted_from = fx.leaf;
    client
        .edit_node(store_id, deleted_from, "test", |doc, now| doc.set_custom(MARK, &serde_json::json!(true), now))
        .await
        .expect("the mark is set");
    let before = settle(&env, &client, store_id, &docs).await;
    assert!(docs.iter().all(|doc| before[doc] > 0), "every document is on the twin: {before:?}");

    // In step: a reconnect encodes no diff and appends nothing.
    let diffed = faults.diffs_encoded();
    offline(&faults, &client, store_id).await;
    online(&faults, &client, store_id).await;
    let after = settle(&env, &client, store_id, &docs).await;
    assert_eq!(faults.diffs_encoded(), diffed, "a reconnect between replicas in step encodes no diff");
    assert_eq!(after, before, "a reconnect between replicas in step appends nothing");

    // Down: one document edited as text, another only by a deletion.
    offline(&faults, &client, store_id).await;
    let typed_in = fx.inside;
    let node = client.get_node(store_id, typed_in).await.unwrap();
    let mut doc = NodeDoc::load(&node.content).unwrap();
    let update = doc.append_markdown("typed while away").unwrap();
    client
        .apply_edit(store_id, typed_in, "test", EditOperation::IncrementalChanges { changes: STANDARD.encode(update) })
        .await
        .expect("the edit applies while the link is down");
    let vector_before_delete = NodeDoc::load(&client.get_node(store_id, deleted_from).await.unwrap().content).unwrap().state_vector();
    // A key taken out of the `node` root's `custom` map, written as yrs
    // writes it and nothing else: no timestamp, so no clock moves.
    client
        .edit_node(store_id, deleted_from, "test", |doc, _now| {
            let node = doc.ydoc().get_or_insert_map(pimble_crdt::ROOT_NODE);
            let mut txn = doc.ydoc().transact_mut();
            let Some(Out::YMap(custom)) = node.get(&txn, "custom") else { panic!("the node has a custom map") };
            assert!(custom.remove(&mut txn, MARK).is_some(), "the mark was there to take away");
            Ok(())
        })
        .await
        .expect("the delete applies while the link is down");
    let deleted_doc = NodeDoc::load(&client.get_node(store_id, deleted_from).await.unwrap().content).unwrap();
    assert_eq!(deleted_doc.state_vector(), vector_before_delete, "the edit is delete-only: the document's vector did not move");

    // Still delete-only as the link comes back: nothing moved its vector while
    // down, so only its mark can make it owed.
    let at_reconnect = NodeDoc::load(&client.get_node(store_id, deleted_from).await.unwrap().content).unwrap().state_vector();
    assert_eq!(at_reconnect, vector_before_delete, "the document's vector has not moved at reconnect");
    let diffed = faults.diffs_encoded();
    online(&faults, &client, store_id).await;
    let after = settle(&env, &client, store_id, &docs).await;
    let now_diffed = faults.diffs_encoded();
    let newly: HashSet<NodeId> = docs.iter().copied().filter(|doc| now_diffed.get(doc) != diffed.get(doc)).collect();
    let owed: HashSet<NodeId> = [typed_in, deleted_from].into_iter().collect();
    assert_eq!(newly, owed, "only the two documents changed while down are diffed");
    for doc in &docs {
        if owed.contains(doc) {
            assert!(after[doc] > before[doc], "{doc} changed while down and is appended");
        } else {
            assert_eq!(after[doc], before[doc], "{doc} did not change and is not appended");
        }
    }

    // Another device reads both edits from the twin alone: this device
    // answers no report of it, so nothing reaches it but the log.
    faults.set_deaf_to_reports(true);
    let (_second, second, _second_dir) = start_local_server().await;
    env.sign_in(&second, ALICE).await;
    second.cloud_add_hosted_store(store_id).await.expect("the second device adds the store");
    let local_typed = held(&client, store_id, typed_in).await.expect("held here");
    let local_deleted = held(&client, store_id, deleted_from).await.expect("held here");
    assert!(!local_deleted.2, "the mark is gone here");
    let read = wait_until(Duration::from_secs(30), || async {
        held(&second, store_id, typed_in).await.is_some_and(|h| h.1.contains("typed while away"))
            && held(&second, store_id, deleted_from).await.is_some_and(|h| !h.2)
    })
    .await;
    assert!(read, "the second device reads the typed edit and the delete from the twin");
    assert_eq!(held(&second, store_id, typed_in).await.unwrap(), local_typed, "the typed document is the same there");
    assert_eq!(held(&second, store_id, deleted_from).await.unwrap().0, local_deleted.0, "the delete set is the same there");
}
