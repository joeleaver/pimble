//! `cloudHostStore` and `cloudAddHostedStore` on an encrypted store are
//! writers of judgement inputs (docs/STRUCTURE_INDEX_CONTRACT.md sections
//! 2.1 and 9, `judgement_inputs_take_a_seq`): `link_hosted_store` writes how
//! the account holds the store into `sync.json`, and a share given since
//! adds its root to the replica already here. A write that changes what a
//! judgement reads takes a seq and is announced with it as `AccessChanged`;
//! one that changes nothing takes none.

use super::*;

/// The store's counter now, and how `node` is judged, as an answer reads
/// them.
async fn judged(client: &PimbleClient, store_id: pimble_core::StoreId, node: NodeId) -> (pimble_core::EntryVersion, StoreAccess) {
    let answer = client.get_entries(store_id, vec![node], false).await.expect("the entry");
    (answer.as_of, answer.entries.first().unwrap_or_else(|| panic!("{node} is answered")).judged.as_ref().expect("judged").access)
}

/// The `at` of every `AccessChanged` heard, in order, up to and including
/// the one at `last`.
async fn access_changes_until(changes: &mut jsonrpsee::core::client::Subscription<pimble_rpc::StoreChangedNotification>, last: pimble_core::EntryVersion) -> Vec<pimble_core::EntryVersion> {
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut ats = Vec::new();
        loop {
            let notif = changes.next().await.expect("the subscription is open").expect("a notification");
            if !matches!(notif.change_kind, StoreChangeKind::AccessChanged) {
                continue;
            }
            assert_eq!(notif.source_client_id, None, "derived by this server, nobody's edit");
            let at = notif.at.expect("AccessChanged carries the seq it took");
            ats.push(at);
            if at == last {
                return ats;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("an AccessChanged at {last:?} is announced"))
}

/// The owner hosting their own store links it held `full` with no roots, as
/// it was held unlinked: no seq. A reader's new replica of a share is
/// linked held `read`, and its entries are judged so.
#[tokio::test]
async fn judgement_inputs_take_a_seq_vault_hosted_store_linked() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    env.sign_in(&alice, ALICE).await;
    let (store_id, root) = alice.create_store(a_dir.path().join("a.pimble"), "Alice's Notes").await.unwrap();
    let holiday = alice.create_node(store_id, Some(root), "folder", "Holiday").await.unwrap();
    let inside = alice.create_node(store_id, Some(holiday), "document", "Packing").await.unwrap();
    seed_and_wait_stamped(&alice, store_id, &[(inside, "socks and a map")]).await;
    let before = judged(&alice, store_id, inside).await;
    assert_eq!(before.1, StoreAccess::Full);

    alice.cloud_host_store(store_id).await.expect("hosted");
    assert_eq!(judged(&alice, store_id, inside).await, before, "hosting changes no judgement input: no seq");
    wait_all_seeded(&env, store_id, &[root, holiday, inside]).await;
    assert_eq!(judged(&alice, store_id, inside).await, before, "nor does the link's upload");

    alice.cloud_share_node(store_id, holiday, "Holiday Plans").await.unwrap();
    alice.cloud_share_invite(store_id, holiday, BOB.0, MemberRole::Reader).await.unwrap();
    let fx = Fixture { store_id, root_id: root, shared: holiday, inside, deeper: inside, leaf: inside, private: inside };
    let (mut b, bob, _b_dir) = member_device(&env, BOB, &fx).await;
    let (as_of, access) = judged(&bob, store_id, inside).await;
    assert_eq!(access, StoreAccess::Read, "a reader's replica is linked held to read");
    assert!(as_of.seq > 0);

    a.stop().await.unwrap();
    b.stop().await.unwrap();
}

/// A share given since, read only, joins the editor's replica here: its
/// root is added (a seq), and `link_hosted_store` writes the root as read
/// only (another). With the link cut off nothing else moves the counter, so
/// an answer read now is as of the second exactly, and each was announced.
/// Once the link reaches the hosted store, the new share's node is judged
/// `read` and the first share's still `full`.
#[tokio::test]
async fn judgement_inputs_take_a_seq_vault_roots_added_again() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let store_id = fx.store_id;
    let errands = alice.create_node(store_id, Some(fx.root_id), "folder", "Errands").await.unwrap();
    let milk = alice.create_node(store_id, Some(errands), "document", "Milk").await.unwrap();
    wait_all_seeded(&env, store_id, &[errands, milk]).await;
    alice.cloud_share_node(store_id, fx.shared, "Holiday Plans").await.unwrap();
    alice.cloud_share_node(store_id, errands, "Errands").await.unwrap();
    alice.cloud_share_invite(store_id, fx.shared, BOB.0, MemberRole::Editor).await.unwrap();
    let (mut b, bob, _b_dir) = member_device(&env, BOB, &fx).await;
    assert!(
        wait_until(Duration::from_secs(20), || async { matches!(bob.get_store_sync_response(store_id).await.map(|s| s.state), Ok(SyncState::Synced { .. })) }).await,
        "the first share is synced"
    );
    let mut changes = bob.subscribe_store_changes(store_id).await.unwrap();
    let since = judged(&bob, store_id, fx.inside).await.0;

    // The second share, read only; its key reaches Bob's account from the
    // owner's device. The hosted store is cut off from here on, so Bob's
    // link pulls nothing and takes no seq of its own.
    alice.cloud_share_invite(store_id, errands, BOB.0, MemberRole::Reader).await.unwrap();
    env.relay.cut();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let added = loop {
        match bob.cloud_add_hosted_store(store_id).await {
            Ok(store) => break store,
            // Refused until the share's key has reached the account.
            Err(_) if tokio::time::Instant::now() < deadline => tokio::time::sleep(Duration::from_millis(200)).await,
            Err(e) => panic!("the share given since joins the replica here: {e}"),
        }
    };
    assert_eq!(added.roots, vec![fx.shared, errands]);

    let now = judged(&bob, store_id, fx.inside).await.0;
    let ats = access_changes_until(&mut changes, now).await;
    let ats: Vec<_> = ats.into_iter().filter(|at| at.epoch == since.epoch && at.seq > since.seq).collect();
    assert_eq!(ats.len(), 2, "the root added and the root held read only, each its own seq: {ats:?} since {since:?}");
    assert!(ats[0].seq < ats[1].seq && ats[1] == now, "{ats:?}, answered at {now:?}");

    env.relay.restore();
    assert!(wait_until(Duration::from_secs(30), || async { bob.get_entries(store_id, vec![milk], false).await.is_ok_and(|a| !a.entries.is_empty()) }).await, "the new share arrives");
    let (milk_as_of, milk_access) = judged(&bob, store_id, milk).await;
    assert!(milk_as_of.epoch == now.epoch && milk_as_of.seq >= now.seq);
    assert_eq!(milk_access, StoreAccess::Read, "the share given since is read only");
    assert_eq!(judged(&bob, store_id, fx.inside).await.1, StoreAccess::Full, "the first share is still edited");

    a.stop().await.unwrap();
    b.stop().await.unwrap();
}
