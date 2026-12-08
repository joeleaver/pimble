//! A share's tree edited from both sides: members' edits, moves into, out of and between shares, discussions and who has it open.

use super::*;

#[tokio::test]
async fn sharing_a_folder_gives_a_member_its_subtree_and_both_sides_edit_the_tree() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let (store_id, shared) = (fx.store_id, fx.shared);
    let (store_key_id, _) = scope_keys_in(a_dir.path(), store_id).pop().expect("hosting made a store key");
    let mut alice_changes = alice.subscribe_store_changes(store_id).await.unwrap();

    // Share the folder: the owner is the only member, the marker is on the
    // node, the scope is published, and every document under it (and none
    // outside it) is wrapped under the share's key beside the store's.
    let answer = alice.cloud_share_node(store_id, shared, "Holiday Plans").await.expect("sharing a folder of a hosted store");
    assert_eq!(answer.share.name, "Holiday Plans");
    assert_eq!((answer.share.store_id, answer.share.node_id), (store_id, shared));
    assert!(matches!(answer.share.state, SyncState::Synced { .. }), "the wraps and the scope are in place when the call answers: {:?}", answer.share.state);
    assert_eq!(answer.members.iter().map(|m| (m.email.as_str(), m.role, m.status)).collect::<Vec<_>>(), vec![(ALICE.0, MemberRole::Owner, ShareMemberStatus::Active)]);

    let marker = alice.get_node(store_id, shared).await.unwrap().metadata.share().expect("the shared node carries the marker");
    assert_eq!((marker.name.as_str(), marker.url.as_str()), ("Holiday Plans", env.stub_url.as_str()));
    assert!(scope_keys_in(a_dir.path(), store_id).iter().any(|(id, _)| *id == marker.key_id), "the share key is in the keystore");
    assert!(env.has_share_key(store_id, shared, ALICE.0), "and wrapped to the owner's own account, for their other devices");
    assert_eq!(sorted(env.scope_on_h(store_id, shared).await.expect("a published scope")), sorted(vec![fx.inside, fx.deeper, fx.leaf]));
    for doc in [shared, fx.inside, fx.deeper, fx.leaf] {
        assert_eq!(sorted_uuids(env.wrap_key_ids(store_id, doc).await), sorted_uuids(vec![store_key_id, marker.key_id]), "{doc}");
    }
    for doc in [fx.root_id, fx.private] {
        assert_eq!(env.wrap_key_ids(store_id, doc).await, vec![store_key_id], "a document outside the share is not wrapped under its key");
    }
    let told = tokio::time::timeout(Duration::from_secs(5), async {
        let mut states = Vec::new();
        while let Some(Ok(notif)) = alice_changes.next().await {
            let StoreChangeKind::ShareStateChanged { node_id, state } = notif.change_kind else { continue };
            assert_eq!(node_id, shared);
            let synced = matches!(state, SyncState::Synced { .. });
            states.push(state);
            if synced {
                break;
            }
        }
        states
    })
    .await
    .expect("the share's state reaches the store's subscribers");
    assert_eq!(told.len(), 1, "transitions only, and a share that was kept up at once was never anything else: {told:?}");
    assert_eq!(alice.cloud_share_node(store_id, shared, "Again").await.expect_err("shared already").to_string(), "This node is shared already.");

    // Invite Bob, who has an account: the grant, and the key at once.
    let answer = alice.cloud_share_invite(store_id, shared, BOB.0, MemberRole::Editor).await.expect("inviting an editor");
    assert_eq!(
        answer.members.iter().map(|m| (m.email.as_str(), m.role, m.status)).collect::<Vec<_>>(),
        vec![(ALICE.0, MemberRole::Owner, ShareMemberStatus::Active), (BOB.0, MemberRole::Editor, ShareMemberStatus::Active)]
    );
    assert!(env.has_share_key(store_id, shared, BOB.0));
    let refused = alice.cloud_share_invite(store_id, shared, CAROL.0, MemberRole::Owner).await.expect_err("owner is no role of a share");
    assert!(refused.to_string().contains("editors, commenters or readers"), "{refused}");
    assert_eq!(env.scoped_rows(store_id, shared), 1, "and it changed nothing");

    // Bob's replica: the folder's subtree and nothing else.
    let (mut b, bob, b_dir) = start_local_server().await;
    env.sign_in(&bob, BOB).await;
    let rows = bob.cloud_list_hosted_stores().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].root, rows[0].shared_by.as_deref(), rows[0].name.as_str(), rows[0].role.as_str()), (Some(shared), Some("alice"), "Holiday Plans", "editor"));
    let store = bob.cloud_add_hosted_store(store_id).await.expect("a share is added like any hosted store");
    assert_eq!((store.roots.clone(), store.access, store.name.as_str()), (vec![shared], StoreAccess::Full, "Holiday Plans"));
    let pulled = wait_until(Duration::from_secs(15), || async { node_text(&bob, store_id, fx.inside).await.contains("socks and a map") }).await;
    assert!(pulled, "the scope's documents are pulled and read with the share's key");
    assert_eq!(child_ids(&bob, store_id, shared).await, vec![fx.inside, fx.deeper]);
    assert_eq!(child_ids(&bob, store_id, fx.deeper).await, vec![fx.leaf]);
    for outside in [fx.private, fx.root_id] {
        assert!(bob.get_node(store_id, outside).await.is_err(), "a node outside the scope is not held");
    }
    assert!(!contains_bytes_recursive(b_dir.path(), b"PRIVATE-DIARY-TEXT"));
    assert!(!contains_bytes_recursive(b_dir.path(), b"Alice's Notes"), "the owner's store name never reaches a recipient");

    // The member edits the tree and the owner's store follows: create,
    // rename, move (inside the share), delete.
    let made = bob.create_node(store_id, Some(fx.deeper), "document", "Ferry").await.unwrap();
    seed_content(&bob, store_id, made, "bob", "ferry at nine").await;
    let created = wait_until(Duration::from_secs(20), || async {
        child_ids(&alice, store_id, fx.deeper).await == vec![fx.leaf, made] && node_text(&alice, store_id, made).await.contains("ferry at nine")
    })
    .await;
    assert!(created, "a member's create reaches the owner, readable");

    // A rename is one append, the member's: the owner's device receives it
    // and writes nothing to the document. Keys and scope are all its upkeep does.
    let head_before = env.head_on_h(store_id, fx.inside).await;
    rename(&bob, store_id, fx.inside, "Packing list").await;
    let renamed = wait_until(Duration::from_secs(10), || async { node_title(&alice, store_id, fx.inside).await == "Packing list" }).await;
    assert!(renamed, "a member's rename reaches the owner");
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(env.head_on_h(store_id, fx.inside).await, head_before + 1, "the owner's device is not in the path of the member's edit");

    bob.move_node(store_id, made, shared, Place::Last).await.expect("a move inside the share");
    let moved = wait_until(Duration::from_secs(10), || async {
        child_ids(&alice, store_id, shared).await == vec![fx.inside, fx.deeper, made] && child_ids(&alice, store_id, fx.deeper).await == vec![fx.leaf]
    })
    .await;
    assert!(moved, "a member's move reaches the owner: {:?}", child_ids(&alice, store_id, shared).await);
    bob.delete_node(store_id, fx.leaf).await.expect("a delete inside the share");
    let deleted = wait_until(Duration::from_secs(10), || async { child_ids(&alice, store_id, fx.deeper).await.is_empty() && alice.get_node(store_id, fx.leaf).await.is_err() }).await;
    assert!(deleted, "a member's delete reaches the owner");
    assert_eq!(child_ids(&alice, store_id, fx.root_id).await, vec![shared, fx.private], "and nothing a member did touched the rest of the owner's tree");

    // What the owner's upkeep did about the member's document: the store
    // key's wrap (the member could only wrap under the share's), and a
    // scope that names it, and keeps naming the deleted one (a tombstone
    // has to reach every member).
    let kept_up = wait_until(Duration::from_secs(15), || async {
        sorted_uuids(env.wrap_key_ids(store_id, made).await) == sorted_uuids(vec![store_key_id, marker.key_id])
            && env.scope_on_h(store_id, shared).await.map(sorted) == Some(sorted(vec![fx.inside, fx.deeper, fx.leaf, made]))
    })
    .await;
    assert!(kept_up, "wraps {:?}, scope {:?}", env.wrap_key_ids(store_id, made).await, env.scope_on_h(store_id, shared).await);

    // And the reverse: the owner creates, renames, moves and deletes, and
    // the member's replica follows.
    let hotel = alice.create_node(store_id, Some(shared), "document", "Hotel").await.unwrap();
    seed_content(&alice, store_id, hotel, "alice", "two nights").await;
    let created = wait_until(Duration::from_secs(30), || async { node_text(&bob, store_id, hotel).await.contains("two nights") }).await;
    assert!(created, "the owner's create reaches the member once the scope names it");
    rename(&alice, store_id, fx.deeper, "Travel").await;
    alice.move_node(store_id, hotel, fx.deeper, Place::Last).await.unwrap();
    alice.delete_node(store_id, made).await.unwrap();
    let followed = wait_until(Duration::from_secs(15), || async {
        node_title(&bob, store_id, fx.deeper).await == "Travel"
            && child_ids(&bob, store_id, fx.deeper).await == vec![hotel]
            && child_ids(&bob, store_id, shared).await == vec![fx.inside, fx.deeper]
    })
    .await;
    assert!(followed, "shared: {:?}, deeper: {:?}", child_ids(&bob, store_id, shared).await, child_ids(&bob, store_id, fx.deeper).await);
    assert_eq!(child_ids(&alice, store_id, shared).await, vec![fx.inside, fx.deeper]);
    assert!(!env.hosted_store_contains_plaintext(store_id, "ferry at nine"));
    assert!(!contains_bytes_recursive(b_dir.path(), b"PRIVATE-DIARY-TEXT"));

    // `cloudShareInfo` and removing a member, by address.
    let info = alice.cloud_share_info(store_id, shared).await.unwrap();
    assert_eq!(info.members.len(), 2);
    let after = alice.cloud_share_remove_member(store_id, shared, BOB.0).await.expect("removing a member");
    assert_eq!(after.members.iter().map(|m| m.email.as_str()).collect::<Vec<_>>(), vec![ALICE.0]);
    assert!(!env.has_share_key(store_id, shared, BOB.0), "the service stops handing them the key");
    let nobody = alice.cloud_share_remove_member(store_id, shared, BOB.0).await.expect_err("not a member any more").to_string();
    assert!(nobody.contains("is not a member of this share"), "{nobody}");

    a.stop().await.unwrap();
    b.stop().await.unwrap();
}

/// docs/PRESENCE_CONTRACT.md section 3: each person goes by a name of their
/// own choosing in each share, the others see that name and never an
/// email, and each device keeps who is who beside the store.
#[tokio::test]
async fn members_go_by_the_names_they_choose_and_see_no_emails() {
    let env = spawn_env().await;
    let (a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let (store_id, shared) = (fx.store_id, fx.shared);
    let agent = agent_of(&a, &alice, store_id).await;
    // Hosted and shared with nobody: known, not "never told".
    alice.cloud_people(store_id).await.unwrap();
    assert_eq!(openers(&agent, store_id, fx.inside).await, (Vec::<String>::new(), false));
    alice.cloud_share_node(store_id, shared, "Holiday Plans").await.expect("sharing a folder");
    // A share nobody was invited to yet.
    assert_eq!(openers(&agent, store_id, fx.inside).await, (Vec::<String>::new(), false));
    alice.cloud_share_invite(store_id, shared, BOB.0, MemberRole::Editor).await.expect("inviting Bob");
    let (invited, incomplete) = openers(&agent, store_id, fx.inside).await;
    assert!(invited.len() == 2 && !incomplete, "{invited:?}");

    let (_b, bob, b_dir) = start_local_server().await;
    env.sign_in(&bob, BOB).await;
    bob.cloud_add_hosted_store(store_id).await.expect("Bob adds the share");

    // Bob's Shares list: the share, here, and whose it is by name.
    let listed = bob.cloud_list_shares().await.expect("listing shares");
    assert_eq!(listed.default_name, "bob");
    assert_eq!(listed.shares.len(), 1, "{listed:?}");
    let row = &listed.shares[0];
    assert_eq!((row.store_id, row.root, row.owned, row.here), (store_id, Some(shared), false, true));
    assert_eq!((row.owner_name.as_deref(), row.appears_as.as_str(), row.my_name.as_str()), (Some("alice"), "bob", ""));

    // Bob names himself in the share; Alice chooses a default name.
    bob.cloud_set_share_name(store_id, Some(shared), "Bobby").await.expect("Bob names himself");
    alice.cloud_set_display_name("Alice A.").await.expect("Alice names herself");

    // Each device's people say so, and Bob's is kept beside the store.
    let people = bob.cloud_people(store_id).await.unwrap();
    assert_eq!(people.name_of(&env.user_id(ALICE.0), Some(shared)), Some("Alice A."), "{people:?}");
    let scope = people.scopes.iter().find(|s| s.root == Some(shared)).expect("the share's people");
    assert_eq!((scope.my_name.as_str(), scope.my_name_chosen), ("Bobby", true));
    assert_eq!(people.name_of(&env.user_id(BOB.0), Some(shared)), Some("Bobby"));
    let alice_people = alice.cloud_people(store_id).await.unwrap();
    assert_eq!(alice_people.name_of(&env.user_id(BOB.0), Some(shared)), Some("Bobby"), "{alice_people:?}");
    assert!(!contains_bytes_recursive(b_dir.path(), b"alice@example.com"), "no owner email on the member's disk");

    // An AI agent on Alice's computer learns who can open a note in the
    // share, by those names (docs/MCP_CONTRACT.md "Who can open a note").
    assert_eq!(openers(&agent, store_id, fx.inside).await, (vec!["Alice A.".to_string(), "Bobby".to_string()], false));

    // The Share dialog on Bob's side names Alice and shows no email; Alice's
    // own shows Bob's name with his email, for her to manage the share.
    let info = bob.cloud_share_info(store_id, shared).await.expect("a member's view of the share");
    assert!(info.members.iter().all(|m| m.email.is_empty()), "{:?}", info.members);
    assert!(info.members.iter().any(|m| m.role == MemberRole::Owner && m.name == "Alice A."), "{:?}", info.members);
    let info = alice.cloud_share_info(store_id, shared).await.expect("the owner's view");
    assert!(info.members.iter().any(|m| m.email == BOB.0 && m.name == "Bobby"), "{:?}", info.members);

    // A removal and a stop are answered at once, not at the next refresh.
    alice.cloud_share_remove_member(store_id, shared, BOB.0).await.expect("removing Bob");
    assert_eq!(openers(&agent, store_id, fx.inside).await, (Vec::<String>::new(), false));
    alice.cloud_share_invite(store_id, shared, BOB.0, MemberRole::Editor).await.expect("inviting Bob again");
    assert_eq!(openers(&agent, store_id, fx.inside).await.0.len(), 2);
    alice.cloud_stop_sharing(store_id, shared).await.expect("stopping the share");
    assert_eq!(openers(&agent, store_id, fx.inside).await, (Vec::<String>::new(), false));
}

#[tokio::test]
async fn two_members_edit_the_same_folder_with_the_owners_server_stopped() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let (store_id, shared) = (fx.store_id, fx.shared);
    let (store_key_id, _) = scope_keys_in(a_dir.path(), store_id).pop().unwrap();
    alice.cloud_share_node(store_id, shared, "Holiday Plans").await.unwrap();
    alice.cloud_share_invite(store_id, shared, BOB.0, MemberRole::Editor).await.unwrap();
    alice.cloud_share_invite(store_id, shared, CAROL.0, MemberRole::Editor).await.unwrap();
    let share_key_id = alice.get_node(store_id, shared).await.unwrap().metadata.share().unwrap().key_id;

    let (mut b, bob, _b_dir) = member_device(&env, BOB, &fx).await;
    let (mut c, carol, _c_dir) = member_device(&env, CAROL, &fx).await;

    // Every device of the owner's is off from here on.
    drop(alice);
    a.stop().await.unwrap();
    let scope_while_off = env.scope_on_h(store_id, shared).await;

    // Create: Bob's new document reaches Carol, readable.
    let ferry = bob.create_node(store_id, Some(shared), "document", "Ferry").await.unwrap();
    seed_content(&bob, store_id, ferry, "bob", "ferry at nine").await;
    let seen = wait_until(Duration::from_secs(20), || async {
        child_ids(&carol, store_id, shared).await == vec![fx.inside, fx.deeper, ferry] && node_text(&carol, store_id, ferry).await.contains("ferry at nine")
    })
    .await;
    assert!(seen, "a member's create reaches another member with no owner device on: {:?}", child_ids(&carol, store_id, shared).await);

    // Rename, by the other one.
    rename(&carol, store_id, ferry, "Night ferry").await;
    assert!(wait_until(Duration::from_secs(10), || async { node_title(&bob, store_id, ferry).await == "Night ferry" }).await, "a rename");

    // Move inside the share, and an edit to what was moved.
    carol.move_node(store_id, ferry, fx.deeper, Place::First).await.unwrap();
    seed_content(&carol, store_id, ferry, "carol", "cabin booked").await;
    let moved = wait_until(Duration::from_secs(10), || async {
        child_ids(&bob, store_id, fx.deeper).await == vec![ferry, fx.leaf]
            && child_ids(&bob, store_id, shared).await == vec![fx.inside, fx.deeper]
            && node_text(&bob, store_id, ferry).await.contains("cabin booked")
    })
    .await;
    assert!(moved, "a move: {:?}", child_ids(&bob, store_id, fx.deeper).await);

    // Delete.
    bob.delete_node(store_id, fx.leaf).await.unwrap();
    let deleted = wait_until(Duration::from_secs(10), || async { child_ids(&carol, store_id, fx.deeper).await == vec![ferry] && carol.get_node(store_id, fx.leaf).await.is_err() }).await;
    assert!(deleted, "a delete");

    // Both at once, in the same folder.
    let from_bob = bob.create_node(store_id, Some(fx.deeper), "document", "Bus").await.unwrap();
    let from_carol = carol.create_node(store_id, Some(fx.deeper), "document", "Tram").await.unwrap();
    let converged = wait_until(Duration::from_secs(20), || async {
        let (at_bob, at_carol) = (child_ids(&bob, store_id, fx.deeper).await, child_ids(&carol, store_id, fx.deeper).await);
        at_bob == at_carol && sorted(at_bob) == sorted(vec![ferry, from_bob, from_carol])
    })
    .await;
    assert!(converged, "bob: {:?}, carol: {:?}", child_ids(&bob, store_id, fx.deeper).await, child_ids(&carol, store_id, fx.deeper).await);
    assert_eq!(env.scope_on_h(store_id, shared).await.map(|docs| docs.len()), scope_while_off.map(|docs| docs.len() + 3), "the hosted server put the members' documents in the scope itself");
    assert_eq!(env.wrap_key_ids(store_id, ferry).await, vec![share_key_id], "wrapped under the one scope key its maker holds");

    // The owner's device comes back and converges to the same tree; its
    // upkeep wraps what the members made under the store key and confirms
    // the scope.
    let (mut a, alice) = start_device_in(a_dir.path()).await;
    alice.open_store(a_dir.path().join("a.pimble")).await.expect("the owner's store reopens");
    let caught_up = wait_until(Duration::from_secs(30), || async {
        child_ids(&alice, store_id, fx.deeper).await == child_ids(&bob, store_id, fx.deeper).await
            && child_ids(&alice, store_id, shared).await == vec![fx.inside, fx.deeper]
            && node_text(&alice, store_id, ferry).await.contains("cabin booked")
            && node_title(&alice, store_id, ferry).await == "Night ferry"
    })
    .await;
    assert!(caught_up, "the owner's store follows what the members did while it was off: {:?}", child_ids(&alice, store_id, fx.deeper).await);
    let kept_up = wait_until(Duration::from_secs(20), || async {
        let mut all = true;
        for doc in [ferry, from_bob, from_carol] {
            all &= sorted_uuids(env.wrap_key_ids(store_id, doc).await) == sorted_uuids(vec![store_key_id, share_key_id]);
        }
        all && env.scope_on_h(store_id, shared).await.map(sorted) == Some(sorted(vec![fx.inside, fx.deeper, fx.leaf, ferry, from_bob, from_carol]))
    })
    .await;
    assert!(kept_up, "scope {:?}", env.scope_on_h(store_id, shared).await);
    assert_eq!(child_ids(&alice, store_id, fx.root_id).await, vec![shared, fx.private]);

    a.stop().await.unwrap();
    b.stop().await.unwrap();
    c.stop().await.unwrap();
}

#[tokio::test]
async fn a_node_moved_into_a_share_reaches_its_member_and_one_moved_out_stops_arriving() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let (store_id, shared) = (fx.store_id, fx.shared);
    let (store_key_id, _) = scope_keys_in(a_dir.path(), store_id).pop().unwrap();
    alice.cloud_share_node(store_id, shared, "Holiday Plans").await.unwrap();
    alice.cloud_share_invite(store_id, shared, BOB.0, MemberRole::Editor).await.unwrap();
    let share_key_id = alice.get_node(store_id, shared).await.unwrap().metadata.share().unwrap().key_id;
    let (mut b, bob, b_dir) = member_device(&env, BOB, &fx).await;

    // In: a folder with a document in it, from outside the share. Wrap and
    // scope, and the member's replica asks for what its list now names.
    let budget = alice.create_node(store_id, Some(fx.root_id), "folder", "Budget").await.unwrap();
    let sums = alice.create_node(store_id, Some(budget), "document", "Sums").await.unwrap();
    seed_content(&alice, store_id, sums, "alice", "BUDGET-FIGURES").await;
    wait_all_seeded(&env, store_id, &[budget, sums]).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(env.wrap_key_ids(store_id, sums).await, vec![store_key_id]);
    assert!(bob.get_node(store_id, sums).await.is_err() && !contains_bytes_recursive(b_dir.path(), b"BUDGET-FIGURES"), "outside the share it is none of the member's");

    alice.move_node(store_id, budget, shared, Place::Last).await.unwrap();
    let wrapped = wait_until(Duration::from_secs(15), || async {
        sorted_uuids(env.wrap_key_ids(store_id, sums).await) == sorted_uuids(vec![store_key_id, share_key_id])
            && env.scope_on_h(store_id, shared).await.is_some_and(|docs| docs.contains(&budget) && docs.contains(&sums))
    })
    .await;
    assert!(wrapped, "a document entering the share is wrapped under its key and named by its scope");
    let arrived = wait_until(Duration::from_secs(40), || async {
        node_text(&bob, store_id, sums).await.contains("BUDGET-FIGURES") && child_ids(&bob, store_id, shared).await == vec![fx.inside, fx.deeper, budget]
    })
    .await;
    assert!(arrived, "and becomes readable to the member");
    seed_content(&bob, store_id, sums, "bob", "and a contingency").await;
    assert!(wait_until(Duration::from_secs(10), || async { node_text(&alice, store_id, sums).await.contains("and a contingency") }).await, "which they edit like the rest");

    // Out: leaving the share is a transplant (docs/MOVE_CONTRACT.md): the
    // original stays in the share's scope, a tombstone any member can undo,
    // while a new node with a new id and no share-key wrap lands in the
    // owner's private tree. Nothing ever leaves a scope while its share
    // stands, so the member's list stops naming it without the scope itself
    // shrinking.
    let moved = alice.move_node(store_id, fx.inside, fx.root_id, Place::Last).await.unwrap();
    let new_inside = moved.node_id;
    assert_ne!(new_inside, fx.inside, "the node that leaves the share gets a new id");
    assert_eq!(
        moved.left_shares.iter().map(|s| (s.root, s.name.as_str())).collect::<Vec<_>>(),
        vec![(shared, "Holiday Plans")],
        "it answers which share it left"
    );
    let still_scoped = wait_until(Duration::from_secs(15), || async { env.scope_on_h(store_id, shared).await.is_some_and(|docs| docs.contains(&fx.inside)) }).await;
    assert!(still_scoped, "the tombstone stays in the share's scope: nothing ever leaves a scope while its share stands");
    assert!(
        wait_until(Duration::from_secs(10), || async { child_ids(&bob, store_id, shared).await == vec![fx.deeper, budget] }).await,
        "but the member's list no longer names it"
    );
    let never_wrapped = wait_until(Duration::from_secs(15), || async { env.wrap_key_ids(store_id, new_inside).await == vec![store_key_id] }).await;
    assert!(never_wrapped, "the new private node has no wrap under the share's key");

    seed_content(&alice, store_id, new_inside, "alice", "AFTER-MOVING-OUT").await;
    rename(&alice, store_id, new_inside, "Private packing").await;
    let pushed = wait_until(Duration::from_secs(10), || async { env.head_on_h(store_id, new_inside).await >= 1 }).await;
    assert!(pushed, "the owner's later edits to the new, private node are hosted as ever");
    assert!(!contains_bytes_recursive(b_dir.path(), b"AFTER-MOVING-OUT"), "and never reach the member");
    assert!(bob.get_node(store_id, new_inside).await.is_err(), "the new private node was never in any share bob holds");
    assert_eq!(child_ids(&bob, store_id, shared).await, vec![fx.deeper, budget]);

    // The member sees the original deleted and can put it back
    // (docs/MOVE_CONTRACT.md "Seeing and undoing what was removed"): both
    // notes then exist, side by side, the owner sees the same.
    let seen_deleted = wait_until(Duration::from_secs(15), || async {
        bob.list_deleted(store_id).await.unwrap_or_default().iter().any(|d| d.node.id == fx.inside && d.deleted_at.is_some())
    })
    .await;
    assert!(seen_deleted, "the member finds the tombstone in Recently Deleted");
    bob.undelete_node(store_id, fx.inside).await.expect("any editor of the share can put it back");
    let restored = wait_until(Duration::from_secs(15), || async { child_ids(&bob, store_id, shared).await.contains(&fx.inside) }).await;
    assert!(restored, "the note is back, alongside the new one that took its place outside");
    let owner_sees_both = wait_until(Duration::from_secs(15), || async {
        alice.get_node(store_id, fx.inside).await.is_ok() && alice.get_node(store_id, new_inside).await.is_ok()
    })
    .await;
    assert!(owner_sees_both, "the owner sees the same two notes");

    a.stop().await.unwrap();
    b.stop().await.unwrap();
}

/// A member who holds two shares of one store moves a note from one into
/// the other (docs/MOVE_CONTRACT.md, "Verification"): it leaves the first
/// share, whose other member sees the note deleted, undoes it from
/// "Recently Deleted...", and then both notes exist — the owner sees the
/// same. The new document shares nothing with the old but its text.
#[tokio::test]
async fn a_member_who_holds_two_shares_moves_a_note_from_one_into_the_other() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let (store_id, holiday) = (fx.store_id, fx.shared);

    // A second share of the same store, disjoint from Holiday.
    let errands = alice.create_node(store_id, Some(fx.root_id), "folder", "Errands").await.unwrap();
    wait_all_seeded(&env, store_id, &[errands]).await;
    alice.cloud_share_node(store_id, holiday, "Holiday Plans").await.unwrap();
    alice.cloud_share_node(store_id, errands, "Errands").await.unwrap();
    // Bob holds both shares; Carol holds only Holiday, the one the note leaves.
    alice.cloud_share_invite(store_id, holiday, BOB.0, MemberRole::Editor).await.unwrap();
    alice.cloud_share_invite(store_id, errands, BOB.0, MemberRole::Editor).await.unwrap();
    alice.cloud_share_invite(store_id, holiday, CAROL.0, MemberRole::Editor).await.unwrap();

    let (mut b, bob, _b_dir) = member_device(&env, BOB, &fx).await;
    let pulled_errands = wait_until(Duration::from_secs(15), || async { bob.get_node(store_id, errands).await.is_ok() }).await;
    assert!(pulled_errands, "bob's one replica pulled both shares at once");
    let (mut c, carol, _c_dir) = member_device(&env, CAROL, &fx).await;

    // Bob moves a note out of Holiday and into Errands: two shares of one
    // store, so the note leaves Holiday (docs/MOVE_CONTRACT.md "The rule").
    let moved = bob.move_node(store_id, fx.inside, errands, Place::Last).await.expect("a move between two shares of one store");
    let new_inside = moved.node_id;
    assert_ne!(new_inside, fx.inside, "the note that leaves Holiday gets a new id");
    assert_eq!(moved.left_shares.iter().map(|s| s.root).collect::<Vec<_>>(), vec![holiday], "it names the share it left");

    // Carol, Holiday's other member, sees the note deleted and puts it back.
    let carol_sees_deleted = wait_until(Duration::from_secs(20), || async { carol.get_node(store_id, fx.inside).await.is_err() }).await;
    assert!(carol_sees_deleted, "carol sees the note leave as a delete");
    let carol_lists_it = wait_until(Duration::from_secs(15), || async {
        carol.list_deleted(store_id).await.unwrap_or_default().iter().any(|d| d.node.id == fx.inside && d.deleted_at.is_some())
    })
    .await;
    assert!(carol_lists_it, "and finds it in Recently Deleted");
    carol.undelete_node(store_id, fx.inside).await.expect("carol, an editor of Holiday, puts it back");

    // Both notes now exist, side by side, with the same text but no shared
    // history: everyone who can reach them sees both.
    let both_exist = wait_until(Duration::from_secs(20), || async {
        bob.get_node(store_id, fx.inside).await.is_ok()
            && bob.get_node(store_id, new_inside).await.is_ok()
            && node_text(&bob, store_id, fx.inside).await.contains("socks and a map")
            && node_text(&bob, store_id, new_inside).await.contains("socks and a map")
    })
    .await;
    assert!(both_exist, "bob sees both notes, each with the packing list's text");
    let owner_sees_both = wait_until(Duration::from_secs(15), || async {
        alice.get_node(store_id, fx.inside).await.is_ok() && alice.get_node(store_id, new_inside).await.is_ok()
    })
    .await;
    assert!(owner_sees_both, "the owner sees the same two notes");
    assert!(child_ids(&carol, store_id, holiday).await.contains(&fx.inside), "restored under Holiday, where carol put it back");
    assert!(child_ids(&bob, store_id, errands).await.contains(&new_inside), "the new one stayed under Errands");

    a.stop().await.unwrap();
    b.stop().await.unwrap();
    c.stop().await.unwrap();
}

/// A subtree of more than its root node, transplanted between two shares of
/// one store (docs/MOVE_CONTRACT.md "The operation: transplant" step 1:
/// "For `node` and its live subtree, in preorder, a new document each"):
/// every document the transplant plants, not only the one `moveNode` names,
/// must reach the hosted twin wrapped under the destination share's key —
/// otherwise a member who holds only that share could open the folder the
/// move planted and find the document inside it unreadable. Carol never
/// held Holiday, the share the subtree leaves, so anything she can read of
/// it came from Errands' own wrap alone.
#[tokio::test]
async fn a_subtree_transplanted_between_shares_is_readable_at_every_planted_node() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let (store_id, holiday) = (fx.store_id, fx.shared);
    // `Tickets` (`fx.deeper`, a folder) already carries `Train` (`fx.leaf`)
    // inside it (see `Fixture`'s diagram) — a real two-node subtree, not a
    // single document, and text on the leaf a member can look for after
    // the move to know its content, not only its id, made the trip.
    seed_content(&alice, store_id, fx.leaf, "alice", "TRAIN-DEPARTS-NINE").await;
    tokio::time::sleep(Duration::from_millis(1500)).await;

    // A second share of the same store, disjoint from Holiday.
    let errands = alice.create_node(store_id, Some(fx.root_id), "folder", "Errands").await.unwrap();
    wait_all_seeded(&env, store_id, &[errands]).await;
    alice.cloud_share_node(store_id, holiday, "Holiday Plans").await.unwrap();
    alice.cloud_share_node(store_id, errands, "Errands").await.unwrap();
    // Bob holds both shares and makes the move; Carol holds only Errands,
    // the share the subtree lands in, and is never invited to Holiday.
    alice.cloud_share_invite(store_id, holiday, BOB.0, MemberRole::Editor).await.unwrap();
    alice.cloud_share_invite(store_id, errands, BOB.0, MemberRole::Editor).await.unwrap();
    alice.cloud_share_invite(store_id, errands, CAROL.0, MemberRole::Editor).await.unwrap();

    let (mut b, bob, _b_dir) = member_device(&env, BOB, &fx).await;
    let pulled_errands = wait_until(Duration::from_secs(15), || async { bob.get_node(store_id, errands).await.is_ok() }).await;
    assert!(pulled_errands, "bob's one replica pulled both shares at once");

    let (mut c, carol, _c_dir) = start_local_server().await;
    env.sign_in(&carol, CAROL).await;
    carol.cloud_add_hosted_store(store_id).await.expect("a share is added like any hosted store");
    let carol_pulled = wait_until(Duration::from_secs(15), || async { carol.get_node(store_id, errands).await.is_ok() }).await;
    assert!(carol_pulled, "carol's replica pulls the one share she holds");

    // Bob moves `Tickets`, with `Train` inside it, out of Holiday and into
    // Errands: two shares of one store, so the whole subtree leaves
    // Holiday and is replanted under Errands, fresh documents and all.
    let moved = bob.move_node(store_id, fx.deeper, errands, Place::Last).await.expect("a move between two shares of one store");
    let new_deeper = moved.node_id;
    assert_ne!(new_deeper, fx.deeper, "the subtree's root gets a new id");

    let got_child = wait_until(Duration::from_secs(20), || async { !child_ids(&alice, store_id, new_deeper).await.is_empty() }).await;
    assert!(got_child, "the child came along with its folder");
    let new_leaf = child_ids(&alice, store_id, new_deeper).await[0];
    assert_ne!(new_leaf, fx.leaf, "the child gets a new id too: nothing of the old document is shared with the new one");

    // Carol, who never held Holiday, reads both planted nodes once the
    // owner's vault link wraps their data keys under Errands' key and
    // publishes them into its scope — the whole subtree the transplant
    // made, not only the node `moveNode` named.
    let carol_reads_the_folder = wait_until(Duration::from_secs(20), || async { carol.get_node(store_id, new_deeper).await.is_ok() }).await;
    assert!(carol_reads_the_folder, "the planted folder reaches carol, who only holds Errands");
    let carol_reads_the_leaf = wait_until(Duration::from_secs(20), || async { node_text(&carol, store_id, new_leaf).await.contains("TRAIN-DEPARTS-NINE") }).await;
    assert!(carol_reads_the_leaf, "and so does the document planted inside it, with the text it carried before the move");
    assert!(child_ids(&carol, store_id, errands).await.contains(&new_deeper), "listed under Errands, where carol can see it");

    a.stop().await.unwrap();
    b.stop().await.unwrap();
    c.stop().await.unwrap();
}
