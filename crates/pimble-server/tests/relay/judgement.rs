//! Sharing from this computer and stopping it are writers of judgement
//! inputs (docs/STRUCTURE_INDEX_CONTRACT.md sections 2.1 and 9,
//! `judgement_inputs_take_a_seq`): `cloudRelayStore` writes `sync.json` and
//! `cloudStopRelaying` deletes it. The owner's own store is held `full` with
//! no roots before, while relayed and after, so neither takes a seq.

use super::*;

/// The store's counter now, and how its root is judged, as an answer reads
/// them.
async fn judged_root(alice: &PimbleClient, fx: &Fixture) -> (pimble_core::EntryVersion, StoreAccess) {
    let answer = alice.get_entries(fx.store_id, vec![fx.root_id], false).await.expect("the root's entry");
    (answer.as_of, answer.entries[0].judged.as_ref().expect("judged").access)
}

#[tokio::test]
async fn judgement_inputs_take_a_seq_relay_and_stop() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = plain_fixture(&env, &alice, a_dir.path()).await;
    let mut changes = alice.subscribe_store_changes(fx.store_id).await.unwrap();
    let before = judged_root(&alice, &fx).await;
    assert_eq!(before.1, StoreAccess::Full);

    alice.cloud_relay_store(fx.store_id).await.expect("shared from this computer");
    assert_eq!(judged_root(&alice, &fx).await, before, "relaying changes no judgement input: no seq");
    let up = wait_until(Duration::from_secs(20), || async {
        matches!(alice.get_store_sync_response(fx.store_id).await.map(|a| a.state), Ok(SyncState::Synced { .. })) && env.stub.relay.serves(fx.store_id)
    })
    .await;
    assert!(up, "the link to the twin syncs");
    assert_eq!(judged_root(&alice, &fx).await, before, "nor does the link's own bookkeeping");

    alice.cloud_stop_relaying(fx.store_id).await.expect("no longer shared from here");
    assert_eq!(judged_root(&alice, &fx).await, before, "stopping changes no judgement input: no seq");

    // Nothing was announced: up to a change made now, no `AccessChanged`.
    let sentinel = alice.create_node(fx.store_id, Some(fx.root_id), "document", "Sentinel").await.unwrap();
    let heard = tokio::time::timeout(Duration::from_secs(20), async {
        let mut heard = Vec::new();
        loop {
            let notif = changes.next().await.expect("the subscription is open").expect("a notification");
            let done = matches!(notif.change_kind, pimble_rpc::StoreChangeKind::NodeCreated { node_id, .. } if node_id == sentinel);
            heard.push(notif.change_kind);
            if done {
                return heard;
            }
        }
    })
    .await
    .expect("the sentinel is heard");
    assert!(!heard.iter().any(|kind| matches!(kind, pimble_rpc::StoreChangeKind::AccessChanged)), "{heard:?}");

    a.stop().await.unwrap();
}
