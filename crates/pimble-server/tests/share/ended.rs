//! A share that ends, is granted again, or is judged while the list of who is in it hangs or answers late.

use super::*;

/// The roots a member's replica is told have ended, from now until `want`
/// have all been named (in one notification or several).
async fn shares_ended_naming(changes: &mut jsonrpsee::core::client::Subscription<pimble_rpc::StoreChangedNotification>, want: &[NodeId]) -> Vec<Vec<NodeId>> {
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut told: Vec<Vec<NodeId>> = Vec::new();
        while let Some(Ok(notif)) = changes.next().await {
            let StoreChangeKind::SharesEnded { node_ids } = notif.change_kind else { continue };
            assert_eq!(notif.source_client_id, None, "derived by this server, nobody's edit");
            // Ended roots are a judgement input: the change took a seq
            // (docs/STRUCTURE_INDEX_CONTRACT.md section 2.1).
            assert!(notif.at.is_some_and(|at| at.seq > 0), "SharesEnded carries the seq it took: {:?}", notif.at);
            told.push(node_ids);
            if want.iter().all(|root| told.iter().flatten().any(|named| named == root)) {
                break;
            }
        }
        told
    })
    .await
    .expect("the member's replica is told which shares ended")
}

/// The next `AccessChanged` heard, and an answer read after it: it is as of
/// the change at least, so a client holding judgements older than it asks
/// again (docs/STRUCTURE_INDEX_CONTRACT.md sections 2.1 and 7).
async fn access_changed_then_answered(
    client: &PimbleClient,
    changes: &mut jsonrpsee::core::client::Subscription<pimble_rpc::StoreChangedNotification>,
    store_id: pimble_core::StoreId,
    node: NodeId,
    since: pimble_core::EntryVersion,
) -> pimble_core::Judgement {
    let at = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let notif = changes.next().await.expect("the subscription is open").expect("a notification");
            if matches!(notif.change_kind, StoreChangeKind::AccessChanged) {
                assert_eq!(notif.source_client_id, None, "derived by this server, nobody's edit");
                let at = notif.at.expect("AccessChanged carries the seq it took");
                if at.epoch == since.epoch && at.seq > since.seq {
                    return at;
                }
            }
        }
    })
    .await
    .expect("AccessChanged is announced");
    let answer = client.get_entries(store_id, vec![node], true).await.expect("the entry");
    assert!(answer.as_of.epoch == at.epoch && answer.as_of.seq >= at.seq, "answered as of the change at least: {:?} {at:?}", answer.as_of);
    answer.entries[0].judged.expect("judged")
}

/// Every `AccessChanged` newer than `since` heard until an answer read
/// after one judges `node` as `want` (each answer checked by
/// [`access_changed_then_answered`]).
async fn access_changed_until(
    client: &PimbleClient,
    changes: &mut jsonrpsee::core::client::Subscription<pimble_rpc::StoreChangedNotification>,
    store_id: pimble_core::StoreId,
    node: NodeId,
    since: pimble_core::EntryVersion,
    want: StoreAccess,
) {
    while access_changed_then_answered(client, changes, store_id, node, since).await.access != want {}
}

/// The store's index counter now, as an answer reads it.
async fn as_of(client: &PimbleClient, store_id: pimble_core::StoreId, node: NodeId) -> pimble_core::EntryVersion {
    client.get_entries(store_id, vec![node], true).await.expect("the entry").as_of
}

/// Joe, 2026-09-21, what a removed member's machine shows: the folder
/// leaves the explorer with a notice, and the files go when the replica is
/// removed. The server's half: a root the account's rows no longer name is
/// recorded as ended (never dropped from the scope roots), announced once,
/// read only and unfound by a search; the share still held goes on as
/// before; a root granted again is un-ended; with every share ended the
/// replica is read only, whole on disk, and `removeReplica` is what deletes it.
#[tokio::test]
async fn a_share_that_ended_is_announced_and_kept_on_disk_until_the_replica_is_removed() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let (store_id, holiday) = (fx.store_id, fx.shared);
    let recipes = alice.create_node(store_id, Some(fx.root_id), "folder", "Recipes").await.unwrap();
    let soup = alice.create_node(store_id, Some(recipes), "document", "Soup").await.unwrap();
    seed_content(&alice, store_id, soup, "seed", "leeks and potatoes").await;
    alice.cloud_share_node(store_id, holiday, "Holiday Plans").await.unwrap();
    alice.cloud_share_node(store_id, recipes, "Recipes").await.unwrap();
    alice.cloud_share_invite(store_id, holiday, BOB.0, MemberRole::Editor).await.unwrap();
    alice.cloud_share_invite(store_id, recipes, BOB.0, MemberRole::Editor).await.unwrap();

    // Bob's device asks about its grant every second, in place of two minutes.
    let b_dir = tempfile::tempdir().unwrap();
    let mut b = PimbleServer::with_config(ServerConfig { grant_check_interval: Some(Duration::from_secs(1)), ..device_config(b_dir.path()) });
    b.start().await.unwrap();
    let bob = PimbleClient::connect(format!("http://{}", b.addr())).await.unwrap();
    env.sign_in(&bob, BOB).await;
    let added = bob.cloud_add_hosted_store(store_id).await.unwrap();
    assert_eq!(sorted(added.roots.clone()), sorted(vec![holiday, recipes]));
    assert!(added.ended_roots.is_empty());
    let replica_path = added.local_path().cloned().expect("a replica is a local store");
    let pulled = wait_until(Duration::from_secs(20), || async {
        node_text(&bob, store_id, fx.inside).await.contains("socks and a map") && node_text(&bob, store_id, soup).await.contains("leeks and potatoes")
    })
    .await;
    assert!(pulled, "both shares are pulled");
    let found = |hits: Vec<pimble_rpc::SearchResultItem>| hits.into_iter().map(|hit| hit.node_id).collect::<Vec<_>>();
    let indexed = wait_until(Duration::from_secs(20), || async { bob.search("socks", vec![store_id], false, 10).await.map(found).unwrap_or_default().contains(&fx.inside) }).await;
    assert!(indexed, "a document of the share is found by a search while the share is held");
    let mut bob_changes = bob.subscribe_store_changes(store_id).await.unwrap();
    let mut bob_access = bob.subscribe_store_changes(store_id).await.unwrap();

    // Removed from one of the two.
    alice.cloud_share_remove_member(store_id, holiday, BOB.0).await.unwrap();
    assert_eq!(shares_ended_naming(&mut bob_changes, &[holiday]).await, vec![vec![holiday]]);
    let listed = bob.list_stores().await.unwrap().into_iter().find(|s| s.id == store_id).unwrap();
    assert_eq!(sorted(listed.roots.clone()), sorted(vec![holiday, recipes]), "the scope roots are never shrunk");
    assert_eq!((listed.ended_roots.clone(), listed.shown_roots()), (vec![holiday], vec![recipes]));
    // Who can open what ended cannot be known here any more.
    let ended = bob.who_can_open(store_id, holiday).await.expect("asking about an ended share");
    assert!(ended.people.is_empty() && ended.incomplete, "{ended:?}");
    let held = bob.get_store_sync_response(store_id).await.unwrap();
    assert_eq!((held.ended_roots.clone(), held.access), (vec![holiday], StoreAccess::Full));
    assert!(held.read_only_roots.contains(&holiday), "an ended root is held read only, as before: {:?}", held.read_only_roots);

    // Nothing was deleted, nothing under it takes an edit, and a search
    // does not find what the explorer no longer shows.
    assert!(node_text(&bob, store_id, fx.inside).await.contains("socks and a map"));
    assert_eq!(child_ids(&bob, store_id, holiday).await, vec![fx.inside, fx.deeper]);
    let refused = bob.create_node(store_id, Some(holiday), "document", "Too late").await.expect_err("an ended share takes no edits").to_string();
    assert!(refused.contains(StoreAccess::READ_ONLY_REFUSAL), "{refused}");
    assert!(!bob.search("socks", vec![store_id], false, 10).await.map(found).unwrap().contains(&fx.inside));

    // The share still held syncs and takes edits, both ways.
    let synced = wait_until(Duration::from_secs(20), || async { matches!(bob.get_store_sync(store_id).await, Ok((_, SyncState::Synced { .. }))) }).await;
    assert!(synced, "the link is up again with a token for the share that is left");
    rename(&bob, store_id, soup, "Leek soup").await;
    let reached = wait_until(Duration::from_secs(20), || async { node_title(&alice, store_id, soup).await == "Leek soup" }).await;
    assert!(reached, "the member's edit in the share still held reaches the owner");
    let bread = alice.create_node(store_id, Some(recipes), "document", "Bread").await.unwrap();
    let arrived = wait_until(Duration::from_secs(30), || async { child_ids(&bob, store_id, recipes).await == vec![soup, bread] }).await;
    assert!(arrived, "and the owner's reaches the member: {:?}", child_ids(&bob, store_id, recipes).await);
    // What the owner does in the ended share no longer arrives.
    rename(&alice, store_id, fx.inside, "Packing, revised").await;

    // Invited again: un-ended by the same comparison, and editable again.
    let since = as_of(&bob, store_id, holiday).await;
    alice.cloud_share_invite(store_id, holiday, BOB.0, MemberRole::Editor).await.unwrap();
    let unended = wait_until(Duration::from_secs(30), || async {
        bob.get_store_sync_response(store_id).await.is_ok_and(|held| held.ended_roots.is_empty() && held.read_only_roots.is_empty())
    })
    .await;
    assert!(unended, "a root granted again is no longer ended");
    // How the replica is held changed with the grant: announced with the
    // seq it took, and an answer after it says the root is edited again.
    access_changed_until(&bob, &mut bob_access, store_id, holiday, since, StoreAccess::Full).await;
    assert!(bob.list_stores().await.unwrap().into_iter().find(|s| s.id == store_id).unwrap().ended_roots.is_empty());
    let caught_up = wait_until(Duration::from_secs(30), || async { node_title(&bob, store_id, fx.inside).await == "Packing, revised" }).await;
    assert!(caught_up, "and what was missed meanwhile arrives");
    let ferry = bob.create_node(store_id, Some(holiday), "document", "Ferry").await.expect("the share takes edits again");
    assert!(wait_until(Duration::from_secs(20), || async { alice.get_node(store_id, ferry).await.is_ok() }).await);

    // Removed from every share: every root ended, read only, all of it
    // still on disk.
    let since = as_of(&bob, store_id, recipes).await;
    alice.cloud_share_remove_member(store_id, holiday, BOB.0).await.unwrap();
    alice.cloud_share_remove_member(store_id, recipes, BOB.0).await.unwrap();
    let told = shares_ended_naming(&mut bob_changes, &[holiday, recipes]).await;
    assert_eq!(sorted(told.into_iter().flatten().collect()), sorted(vec![holiday, recipes]), "each root is announced once");
    let all_ended = wait_until(Duration::from_secs(30), || async {
        bob.get_store_sync_response(store_id).await.is_ok_and(|held| held.ended_roots.len() == 2 && held.access == StoreAccess::Read)
    })
    .await;
    assert!(all_ended, "{:?}", bob.get_store_sync_response(store_id).await);
    // Held to read throughout now: announced with its seq, and judged so.
    access_changed_until(&bob, &mut bob_access, store_id, recipes, since, StoreAccess::Read).await;
    let listed = bob.list_stores().await.unwrap().into_iter().find(|s| s.id == store_id).unwrap();
    assert!(listed.every_share_ended() && listed.shown_roots().is_empty(), "nothing of it is shown: {listed:?}");
    assert_eq!(sorted(listed.roots.clone()), sorted(vec![holiday, recipes]), "and it is a partial replica still");
    for (doc, text) in [(fx.inside, "socks and a map"), (soup, "leeks and potatoes")] {
        assert!(node_text(&bob, store_id, doc).await.contains(text), "nothing was deleted");
        assert!(tfs::exists(&replica_path.join("nodes").join(format!("{doc}.yrs"))));
    }
    let refused = bob.create_node(store_id, Some(recipes), "document", "Too late").await.expect_err("read only throughout").to_string();
    assert!(refused.contains(StoreAccess::READ_ONLY_REFUSAL), "{refused}");
    assert!(bob.search("leeks", vec![store_id], false, 10).await.map(found).unwrap().is_empty());

    // Removing the replica is where the files go.
    bob.remove_replica(store_id, true).await.expect("an ended replica can be removed");
    assert!(!tfs::exists(&replica_path), "the directory is deleted with the replica");
    assert!(bob.list_stores().await.unwrap().iter().all(|s| s.id != store_id));

    a.stop().await.unwrap();
    b.stop().await.unwrap();
}

/// A share that ended and is granted again is one the app offers under "Add
/// Hosted Store..." (its root is not shown any more): adding it un-ends it
/// at once, with no wait for the link's next look at the grant, and the
/// same replica, with everything it held, carries on.
#[tokio::test]
async fn a_share_granted_again_is_added_again_to_the_replica_that_kept_it() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let (store_id, holiday) = (fx.store_id, fx.shared);
    alice.cloud_share_node(store_id, holiday, "Holiday Plans").await.unwrap();
    alice.cloud_share_invite(store_id, holiday, BOB.0, MemberRole::Editor).await.unwrap();
    let (mut b, bob, _b_dir) = member_device(&env, BOB, &fx).await;
    let mut bob_changes = bob.subscribe_store_changes(store_id).await.unwrap();

    // Removed; the link reads the grant again at its next connect.
    alice.cloud_share_remove_member(store_id, holiday, BOB.0).await.unwrap();
    env.relay.cut();
    env.relay.restore();
    assert_eq!(shares_ended_naming(&mut bob_changes, &[holiday]).await, vec![vec![holiday]]);
    let ended = bob.list_stores().await.unwrap().into_iter().find(|s| s.id == store_id).unwrap();
    assert!(ended.every_share_ended() && ended.access == StoreAccess::Read, "{ended:?}");
    let refused = bob.cloud_add_hosted_store(store_id).await.expect_err("nothing of it is granted").to_string();
    assert!(!refused.is_empty());

    let since = as_of(&bob, store_id, holiday).await;
    alice.cloud_share_invite(store_id, holiday, BOB.0, MemberRole::Editor).await.unwrap();
    let again = bob.cloud_add_hosted_store(store_id).await.expect("a share granted again is added again");
    assert_eq!((again.roots.clone(), again.ended_roots.clone(), again.access), (vec![holiday], Vec::new(), StoreAccess::Full));
    // No longer ended: a judgement input, announced with the seq it took,
    // naming no root (none ended now).
    let unended_at = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let notif = bob_changes.next().await.expect("open").expect("a notification");
            if let (StoreChangeKind::SharesEnded { node_ids }, Some(at)) = (&notif.change_kind, notif.at) {
                if node_ids.is_empty() && at.epoch == since.epoch && at.seq > since.seq {
                    return at;
                }
            }
        }
    })
    .await
    .expect("the roots granted again are announced");
    let answer = bob.get_entries(store_id, vec![holiday], true).await.unwrap();
    assert!(answer.as_of.seq >= unended_at.seq && answer.entries[0].judged.as_ref().unwrap().access == StoreAccess::Full, "{answer:?}");
    assert!(node_text(&bob, store_id, fx.inside).await.contains("socks and a map"), "the replica that kept it");
    let ferry = bob.create_node(store_id, Some(holiday), "document", "Ferry").await.expect("and it takes edits again");
    assert!(wait_until(Duration::from_secs(20), || async { alice.get_node(store_id, ferry).await.is_ok() }).await, "which reach the owner");

    a.stop().await.unwrap();
    b.stop().await.unwrap();
}

/// Found by the browser's own server (docs/ONE_CODEBASE_CONTRACT.md wave 4,
/// a note made with no network, the page reloaded before the network came
/// back): a member's create made while the link was down reached nobody,
/// ever. The link wrote down what changed only at the end of each backoff
/// wait, so a device stopped inside one (a tab reloaded, a crash, a quit: a
/// stop aborts the link) forgot it. A create goes out without that mark since
/// (`unsent.rs`); a deletion within a document may have nothing else, so the
/// mark itself is checked too.
#[tokio::test]
async fn a_members_create_made_while_down_reaches_the_owner_after_a_stop_inside_the_wait() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let (store_id, shared) = (fx.store_id, fx.shared);
    alice.cloud_share_node(store_id, shared, "Holiday Plans").await.unwrap();
    alice.cloud_share_invite(store_id, shared, BOB.0, MemberRole::Editor).await.unwrap();

    let b_dir = tempfile::tempdir().unwrap();
    let (mut b, bob) = start_device_in(b_dir.path()).await;
    env.sign_in(&bob, BOB).await;
    bob.cloud_add_hosted_store(store_id).await.unwrap();
    assert!(wait_until(Duration::from_secs(15), || async { node_text(&bob, store_id, fx.inside).await.contains("socks and a map") }).await);

    // The network gone long enough for the link to be well into its waits.
    env.relay.cut();
    assert!(wait_until(Duration::from_secs(10), || async { !matches!(bob.get_store_sync(store_id).await, Ok((_, SyncState::Synced { .. }))) }).await);
    tokio::time::sleep(Duration::from_secs(4)).await;
    let made = bob.create_node(store_id, Some(shared), "document", "Made while down").await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Stopped inside the wait: the documents are written, the link aborted.
    b.stop().await.unwrap();
    drop(bob);
    let record = tfs::read(&b_dir.path().join("stores").join(store_id.to_string()).join("sync-state.json")).unwrap();
    let record: serde_json::Value = serde_json::from_slice(&record).unwrap();
    let marks = record["vault"]["dirty"].as_array().cloned().unwrap_or_default();
    assert!(marks.contains(&serde_json::json!(made.to_string())), "marked on the disk during the wait: {marks:?}");
    env.relay.restore();

    let (mut b, bob) = start_device_in(b_dir.path()).await;
    bob.open_store(b_dir.path().join("replicas").join(format!("{store_id}.pimble"))).await.unwrap();
    let reached = wait_until(Duration::from_secs(30), || async { child_ids(&alice, store_id, shared).await.contains(&made) }).await;
    assert!(reached, "the owner has the member's create");
    assert_eq!(alice.get_node(store_id, made).await.unwrap().metadata.title, "Made while down");

    a.stop().await.unwrap();
    b.stop().await.unwrap();
}

#[tokio::test]
async fn who_can_open_names_a_co_owner_and_an_account_without_the_store_changes_nothing() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let store_id = fx.store_id;
    let agent = agent_of(&a, &alice, store_id).await;
    let (alice_id, bob_id) = (env.user_id(ALICE.0), env.user_id(BOB.0));

    // Bob owns the whole store too, and nothing else is shared with anyone.
    {
        let mut s = env.stub.inner.lock().unwrap();
        let id = store_id.to_string();
        let row = s.stores.iter().find(|row| row.store_id == id && row.root.is_none()).expect("Alice's grant");
        let row = common::StubStoreRow { user_id: bob_id.clone(), store_id: id, name: row.name.clone(), kind: row.kind.clone(), created_at: row.created_at.clone(), role: "owner".into(), root: None, shared_by: None };
        s.stores.push(row);
    }
    alice.cloud_people(store_id).await.unwrap();
    let both = openers(&agent, store_id, fx.inside).await;
    assert!(both.0.len() == 2 && !both.1, "{both:?}");
    // A share only the owners can open is not an unknown one.
    alice.cloud_share_node(store_id, fx.shared, "Holiday Plans").await.unwrap();
    assert_eq!(openers(&agent, store_id, fx.inside).await, both);

    // An account that holds nothing of the store learns nothing about it,
    // and what was kept stays.
    let held: Vec<common::StubStoreRow> = {
        let mut s = env.stub.inner.lock().unwrap();
        let (alices, others) = std::mem::take(&mut s.stores).into_iter().partition(|row| row.user_id == alice_id);
        s.stores = others;
        alices
    };
    let kept = alice.cloud_people(store_id).await.unwrap();
    assert!(!kept.scopes.is_empty(), "{kept:?}");
    assert_eq!(openers(&agent, store_id, fx.inside).await, both);

    // A list that cannot be read is written again, an empty one included.
    {
        let mut s = env.stub.inner.lock().unwrap();
        s.stores.retain(|row| row.user_id != bob_id);
        s.stores.extend(held);
    }
    let file = a_dir.path().join("stores").join(store_id.to_string()).join("people.json");
    tfs::write(&file, "not json").unwrap();
    alice.cloud_people(store_id).await.unwrap();
    assert_eq!(openers(&agent, store_id, fx.inside).await, (Vec::<String>::new(), false));

    a.stop().await.unwrap();
}

#[tokio::test]
async fn a_change_to_a_share_and_a_deletion_do_not_wait_for_a_hung_list_of_shares() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let (store_id, shared) = (fx.store_id, fx.shared);
    alice.cloud_share_node(store_id, fx.deeper, "Tickets").await.unwrap();
    alice.cloud_share_invite(store_id, fx.deeper, BOB.0, MemberRole::Editor).await.unwrap();

    env.stub.shares_stalled.store(true, Ordering::SeqCst);
    // Longer than a change waits, shorter than one request's own limit.
    let limit = Duration::from_secs(10);
    tokio::time::timeout(limit, alice.cloud_share_remove_member(store_id, fx.deeper, BOB.0)).await.expect("a removal answers").unwrap();
    tokio::time::timeout(limit, alice.cloud_share_invite(store_id, fx.deeper, BOB.0, MemberRole::Editor)).await.expect("an invitation answers").unwrap();
    tokio::time::timeout(Duration::from_millis(2500), alice.delete_node(store_id, shared)).await.expect("a deletion does not wait for who is who").unwrap();
    assert_eq!(env.scoped_rows(store_id, fx.deeper), 0, "its share was stopped all the same");
    env.stub.shares_stalled.store(false, Ordering::SeqCst);

    a.stop().await.unwrap();
}

#[tokio::test]
async fn a_share_held_inside_an_ended_one_still_names_its_members() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let (store_id, outer, inner) = (fx.store_id, fx.shared, fx.deeper);
    alice.cloud_share_node(store_id, outer, "Holiday Plans").await.unwrap();
    alice.cloud_share_node(store_id, inner, "Tickets").await.unwrap();
    alice.cloud_share_invite(store_id, outer, BOB.0, MemberRole::Editor).await.unwrap();
    alice.cloud_share_invite(store_id, inner, BOB.0, MemberRole::Editor).await.unwrap();

    let b_dir = tempfile::tempdir().unwrap();
    let mut b = PimbleServer::with_config(ServerConfig { grant_check_interval: Some(Duration::from_secs(1)), ..device_config(b_dir.path()) });
    b.start().await.unwrap();
    let bob = PimbleClient::connect(format!("http://{}", b.addr())).await.unwrap();
    env.sign_in(&bob, BOB).await;
    bob.cloud_add_hosted_store(store_id).await.unwrap();
    let learned = wait_until(Duration::from_secs(30), || async {
        bob.who_can_open(store_id, fx.leaf).await.is_ok_and(|answer| answer.people.len() == 2 && !answer.incomplete)
    })
    .await;
    assert!(learned, "Bob's device learns who is in both shares: {:?}", bob.who_can_open(store_id, fx.leaf).await);

    alice.cloud_share_remove_member(store_id, outer, BOB.0).await.unwrap();
    let ended = wait_until(Duration::from_secs(30), || async { bob.get_store_sync_response(store_id).await.is_ok_and(|held| held.ended_roots == vec![outer]) }).await;
    assert!(ended, "the outer share ends");
    // The inner share's members, and that there may be others.
    let still = wait_until(Duration::from_secs(30), || async {
        bob.who_can_open(store_id, fx.leaf).await.is_ok_and(|answer| answer.people.len() == 2 && answer.incomplete)
    })
    .await;
    assert!(still, "{:?}", bob.who_can_open(store_id, fx.leaf).await);
    assert_eq!(openers(&bob, store_id, fx.inside).await, (Vec::<String>::new(), true));

    b.stop().await.unwrap();
    a.stop().await.unwrap();
}

#[tokio::test]
async fn a_change_to_a_share_refused_here_does_not_ask_who_is_in_it_again() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let (store_id, shared) = (fx.store_id, fx.shared);
    alice.cloud_share_node(store_id, shared, "Holiday Plans").await.unwrap();
    // The link's own asking, at its connect, is over.
    tokio::time::sleep(Duration::from_secs(2)).await;

    let asked = env.stub.store_list_calls.load(Ordering::SeqCst);
    alice.cloud_share_node(store_id, shared, "Again").await.expect_err("shared already");
    alice.cloud_share_invite(store_id, shared, ALICE.0, MemberRole::Editor).await.expect_err("herself");
    alice.cloud_share_invite(store_id, fx.private, BOB.0, MemberRole::Editor).await.expect_err("not shared");
    alice.cloud_share_remove_member(store_id, shared, BOB.0).await.expect_err("not a member");
    alice.cloud_stop_sharing(store_id, fx.private).await.expect_err("nothing to stop");
    assert_eq!(env.stub.store_list_calls.load(Ordering::SeqCst), asked);

    // The count does move when a change is made.
    alice.cloud_share_invite(store_id, shared, BOB.0, MemberRole::Editor).await.unwrap();
    assert!(env.stub.store_list_calls.load(Ordering::SeqCst) > asked);

    a.stop().await.unwrap();
}

#[tokio::test]
async fn a_slow_answer_about_who_is_in_a_share_never_replaces_a_later_one() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let (store_id, shared) = (fx.store_id, fx.shared);
    let agent = agent_of(&a, &alice, store_id).await;
    alice.cloud_share_node(store_id, shared, "Holiday Plans").await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;

    // One refresh is answered as things are before Bob is invited, and the
    // answer is slow to arrive.
    env.stub.hold_next_share_list.store(true, Ordering::SeqCst);
    let url = format!("http://{}", a.addr());
    let slow = tokio::spawn(async move { PimbleClient::connect(url).await.unwrap().cloud_people(store_id).await });
    tokio::time::timeout(Duration::from_secs(10), env.stub.share_list_held.notified()).await.expect("the refresh asks");

    alice.cloud_share_invite(store_id, shared, BOB.0, MemberRole::Editor).await.unwrap();
    let invited = openers(&agent, store_id, fx.inside).await;
    assert!(invited.0.len() == 2 && !invited.1, "{invited:?}");
    assert!(!slow.is_finished(), "the earlier refresh is still waiting");

    env.stub.share_list_release.notify_one();
    let answered = slow.await.unwrap().unwrap();
    assert!(answered.scopes.iter().any(|scope| scope.root == Some(shared) && scope.people.len() == 2), "it answers what is kept: {answered:?}");
    assert_eq!(openers(&agent, store_id, fx.inside).await, invited);

    a.stop().await.unwrap();
}
