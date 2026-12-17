//! Roles and the share's own life: readers, commenters, what a member may not do, invitations, hosting, stopping and deleting a share, the owner's other device, data keys.

use super::*;

#[tokio::test]
async fn a_reader_reads_the_share_and_cannot_write() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let (store_id, shared) = (fx.store_id, fx.shared);
    alice.cloud_share_node(store_id, shared, "Holiday Plans").await.unwrap();
    let answer = alice.cloud_share_invite(store_id, shared, CAROL.0, MemberRole::Reader).await.unwrap();
    assert_eq!(answer.members.last().map(|m| (m.email.as_str(), m.role, m.status)), Some((CAROL.0, MemberRole::Reader, ShareMemberStatus::Active)));

    let (mut c, carol, _c_dir) = member_device(&env, CAROL, &fx).await;
    assert_eq!(carol.list_stores().await.unwrap().iter().find(|s| s.id == store_id).unwrap().access, StoreAccess::Read);

    let heads_before: HashMap<VaultDocId, u64> = env.h_admin.vault_list_docs(store_id).await.unwrap().into_iter().map(|d| (d.doc_id, d.head)).collect();
    let refused = |result: Result<(), pimble_client::ClientError>| assert_eq!(result.expect_err("a reader's replica refuses writes").to_string(), StoreAccess::READ_ONLY_REFUSAL);
    refused(carol.create_node(store_id, Some(shared), "document", "no").await.map(|_| ()));
    refused(carol.move_node(store_id, fx.leaf, shared, Place::Last).await.map(|_| ()));
    refused(carol.delete_node(store_id, fx.inside).await.map(|_| ()));
    refused(carol.edit_node(store_id, fx.inside, "carol", |doc, now| doc.set_title("no", now)).await);
    let changes = base64::engine::general_purpose::STANDARD.encode(NodeDoc::from_plain_text("no").unwrap().save());
    refused(carol.apply_edit(store_id, fx.inside, "carol", EditOperation::IncrementalChanges { changes }).await);
    // Sharing on is an owner's to do, whoever asks.
    assert_eq!(carol.cloud_share_node(store_id, fx.deeper, "Mine now").await.expect_err("not the reader's to share").to_string(), StoreAccess::READ_ONLY_REFUSAL);

    // And still receives everything.
    seed_content(&alice, store_id, fx.inside, "alice", "and sunscreen").await;
    rename(&alice, store_id, fx.inside, "Packing list").await;
    let received = wait_until(Duration::from_secs(10), || async {
        node_text(&carol, store_id, fx.inside).await.contains("and sunscreen") && node_title(&carol, store_id, fx.inside).await == "Packing list"
    })
    .await;
    assert!(received);
    let heads_after: HashMap<VaultDocId, u64> = env.h_admin.vault_list_docs(store_id).await.unwrap().into_iter().map(|d| (d.doc_id, d.head)).collect();
    assert_eq!(heads_after.get(&VaultDocId::Node(shared)), heads_before.get(&VaultDocId::Node(shared)), "a reader's device pushes nothing");

    a.stop().await.unwrap();
    c.stop().await.unwrap();
}

/// A commenter (docs/DISCUSSIONS_CONTRACT.md section 7) reads the share,
/// starts a discussion on a note in it and posts in it, and changes nothing
/// else; the owner sees the discussion and answers in it.
#[tokio::test]
async fn a_commenter_starts_a_discussion_and_changes_nothing_else() {
    use pimble_discussion::new_content;
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let (store_id, shared) = (fx.store_id, fx.shared);
    alice.cloud_share_node(store_id, shared, "Holiday Plans").await.unwrap();
    let answer = alice.cloud_share_invite(store_id, shared, CAROL.0, MemberRole::Commenter).await.unwrap();
    assert_eq!(answer.members.last().map(|m| (m.email.as_str(), m.role, m.status)), Some((CAROL.0, MemberRole::Commenter, ShareMemberStatus::Active)));

    let (mut c, carol, _c_dir) = member_device(&env, CAROL, &fx).await;
    assert_eq!(carol.list_stores().await.unwrap().iter().find(|s| s.id == store_id).unwrap().access, StoreAccess::Comment);
    assert_eq!(carol.get_node(store_id, fx.inside).await.unwrap().access, StoreAccess::Comment);

    let refused = |result: Result<(), pimble_client::ClientError>| assert_eq!(result.expect_err("a commenter's replica refuses the note").to_string(), StoreAccess::COMMENT_ONLY_REFUSAL);
    refused(carol.create_node(store_id, Some(shared), "document", "no").await.map(|_| ()));
    refused(carol.delete_node(store_id, fx.inside).await.map(|_| ()));
    let changes = base64::engine::general_purpose::STANDARD.encode(NodeDoc::from_plain_text("no").unwrap().save());
    refused(carol.apply_edit(store_id, fx.inside, "carol", EditOperation::IncrementalChanges { changes }).await);

    // A discussion on the note, and a message in it.
    let talk = carol
        .create_attachment(store_id, fx.inside, pimble_core::node_types::DISCUSSION, "Enough socks?", Some(new_content(None)), HashMap::new())
        .await
        .expect("a commenter starts a discussion")
        .node_id;
    post(&carol, store_id, talk, "Three pairs?", "carol").await.expect("a commenter posts in a discussion");

    // The owner sees it on the note, and answers.
    let arrived = wait_until(Duration::from_secs(10), || async {
        alice.list_attachments(store_id, fx.inside).await.unwrap_or_default().iter().any(|n| n.id == talk) && messages(&alice, store_id, talk).await == ["Three pairs?"]
    })
    .await;
    assert!(arrived, "the owner sees the discussion and carol's message");
    post(&alice, store_id, talk, "Four.", "alice").await.unwrap();
    let answered = wait_until(Duration::from_secs(10), || async { messages(&carol, store_id, talk).await.len() == 2 }).await;
    assert!(answered, "and the commenter receives the answer");
    assert_eq!(node_text(&alice, store_id, fx.inside).await, node_text(&carol, store_id, fx.inside).await, "the note itself is as alice left it");

    a.stop().await.unwrap();
    c.stop().await.unwrap();
}

#[tokio::test]
async fn a_member_can_neither_share_from_a_share_nor_change_it() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    alice.cloud_share_node(fx.store_id, fx.shared, "Holiday Plans").await.unwrap();
    alice.cloud_share_invite(fx.store_id, fx.shared, BOB.0, MemberRole::Editor).await.unwrap();
    let (mut b, bob, _b_dir) = member_device(&env, BOB, &fx).await;

    let refused = bob.cloud_share_node(fx.store_id, fx.deeper, "Mine now").await.expect_err("a member shares nothing on");
    assert_eq!(refused.to_string(), "Only an owner of this store can share from it. Nothing was changed.");
    assert!(bob.get_node(fx.store_id, fx.deeper).await.unwrap().metadata.share().is_none());
    assert!(env.scope_on_h(fx.store_id, fx.deeper).await.is_none());

    // Nor changes the share they are in. They may look at it: the owner is
    // whoever shared it, not the account looking.
    let not_theirs = "Only an owner of this store can change its shares. Nothing was changed.";
    assert_eq!(bob.cloud_share_invite(fx.store_id, fx.shared, CAROL.0, MemberRole::Editor).await.expect_err("not theirs to invite to").to_string(), not_theirs);
    assert_eq!(bob.cloud_share_remove_member(fx.store_id, fx.shared, BOB.0).await.expect_err("not theirs to remove from").to_string(), not_theirs);
    assert_eq!(bob.cloud_stop_sharing(fx.store_id, fx.shared).await.expect_err("not theirs to stop").to_string(), not_theirs);
    assert_eq!(env.scoped_rows(fx.store_id, fx.shared), 1);
    assert!(env.scope_on_h(fx.store_id, fx.shared).await.is_some() && bob.get_node(fx.store_id, fx.shared).await.unwrap().metadata.share().is_some());
    let seen = bob.cloud_share_info(fx.store_id, fx.shared).await.expect("a member may look at the share they are in");
    // By name: a member sees nobody's email (docs/PRESENCE_CONTRACT.md
    // section 3).
    assert_eq!(
        seen.members.iter().map(|m| (m.email.as_str(), m.name.as_str(), m.role)).collect::<Vec<_>>(),
        vec![("", "alice", MemberRole::Owner), ("", "bob", MemberRole::Editor)]
    );
    assert_eq!(alice.cloud_share_invite(fx.store_id, fx.shared, ALICE.0, MemberRole::Editor).await.expect_err("one's own store").to_string(), "This is your own store; there is nothing to invite yourself to.");

    a.stop().await.unwrap();
    b.stop().await.unwrap();
}

#[tokio::test]
async fn a_member_invited_before_they_have_an_account_gets_the_key_within_a_sweep() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let (store_id, shared) = (fx.store_id, fx.shared);
    alice.cloud_share_node(store_id, shared, "Holiday Plans").await.unwrap();

    let answer = alice.cloud_share_invite(store_id, shared, DAVE.0, MemberRole::Editor).await.expect("inviting an address with no account");
    assert_eq!(answer.members.last().map(|m| (m.email.as_str(), m.role, m.status)), Some((DAVE.0, MemberRole::Editor, ShareMemberStatus::Invited)));
    assert!(!env.has_share_key(store_id, shared, DAVE.0));

    // The account appears (signs up, verifies) and claims its invitation.
    // Nobody tells the owner's device; its sweep finds the member without a key.
    env.account_appears(DAVE);
    let handed = wait_until(SWEEP_EVERY * 5 + Duration::from_secs(5), || async { env.has_share_key(store_id, shared, DAVE.0) }).await;
    assert!(handed, "the sweep hands the share key to a member who turned up");
    let info = alice.cloud_share_info(store_id, shared).await.unwrap();
    assert_eq!(info.members.last().map(|m| (m.email.as_str(), m.status)), Some((DAVE.0, ShareMemberStatus::Active)));

    let (mut d, dave, _d_dir) = member_device(&env, DAVE, &fx).await;
    assert_eq!(child_ids(&dave, store_id, shared).await, vec![fx.inside, fx.deeper]);

    // An invitation is withdrawn by address, like a member.
    alice.cloud_share_invite(store_id, shared, "erin@example.com", MemberRole::Reader).await.unwrap();
    assert_eq!(env.scoped_rows(store_id, shared), 2);
    let after = alice.cloud_share_remove_member(store_id, shared, "erin@example.com").await.unwrap();
    assert_eq!(after.members.iter().map(|m| m.email.as_str()).collect::<Vec<_>>(), vec![ALICE.0, DAVE.0]);

    a.stop().await.unwrap();
    d.stop().await.unwrap();
}

#[tokio::test]
async fn sharing_from_a_store_that_is_not_hosted_is_refused_and_nothing_is_uploaded() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    env.sign_in(&alice, ALICE).await;
    let (store_id, root_id) = alice.create_store(a_dir.path().join("a.pimble"), "Alice's Notes").await.unwrap();
    let folder = alice.create_node(store_id, Some(root_id), "folder", "Holiday").await.unwrap();
    let doc = alice.create_node(store_id, Some(folder), "document", "Packing").await.unwrap();
    seed_content(&alice, store_id, doc, "seed", "NEVER-HOSTED-TEXT").await;

    tokio::time::sleep(Duration::from_secs(1)).await;
    let asked = env.stub.store_list_calls.load(Ordering::SeqCst);
    let refused = alice.cloud_share_node(store_id, folder, "Holiday Plans").await.expect_err("sharing never hosts");
    // Who is in a share is asked again from the account's stores on, and a
    // share refused here changes nothing to ask about.
    assert_eq!(env.stub.store_list_calls.load(Ordering::SeqCst), asked, "a refused share asks nothing");
    assert_eq!(refused.to_string(), "Sharing needs this store hosted on Pimble Cloud or shared from this computer.");
    // Whoever is or is not signed in: the sentence is about the store.
    alice.cloud_sign_out().await.unwrap();
    assert_eq!(alice.cloud_share_node(store_id, folder, "Holiday Plans").await.expect_err("still").to_string(), pimble_server::share::NOT_HOSTED_REFUSAL);

    // Nothing anywhere: the hosted server holds no store and no file, the
    // accounts service was asked nothing about stores, members or keys, and
    // the node carries no marker.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(env.h_admin.list_stores().await.unwrap().is_empty(), "the hosted server's store list is unchanged");
    assert!(env.h_admin.vault_list_docs(store_id).await.is_err(), "and it has no vault of the store");
    assert_eq!(tfs::read_dir(&env.h_stores_dir).unwrap().len(), 0);
    assert!(!contains_bytes_recursive(env._h_dir.path(), b"NEVER-HOSTED-TEXT"));
    {
        let s = env.stub.inner.lock().unwrap();
        assert!(s.stores.is_empty() && s.key_grants.is_empty() && s.invitations.is_empty());
        assert_eq!(s.sharing_calls, 0);
    }
    assert!(alice.get_node(store_id, folder).await.unwrap().metadata.share().is_none());
    assert!(scope_keys_in(a_dir.path(), store_id).is_empty(), "no share key was made");
    let (remote, _, mode) = alice.get_store_sync_with_mode(store_id).await.unwrap();
    assert!(remote.is_none() && mode == StoreKind::Plain, "and the store is as unhosted as it was");

    a.stop().await.unwrap();
}

#[tokio::test]
async fn stopping_a_share_leaves_the_documents_hosted_and_removes_scope_marker_and_members() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let (store_id, shared) = (fx.store_id, fx.shared);
    let (store_key_id, _) = scope_keys_in(a_dir.path(), store_id).pop().unwrap();
    alice.cloud_share_node(store_id, shared, "Holiday Plans").await.unwrap();
    alice.cloud_share_invite(store_id, shared, BOB.0, MemberRole::Editor).await.unwrap();
    alice.cloud_share_invite(store_id, shared, DAVE.0, MemberRole::Reader).await.unwrap();
    let share_key_id = alice.get_node(store_id, shared).await.unwrap().metadata.share().unwrap().key_id;
    let (mut b, bob, b_dir) = member_device(&env, BOB, &fx).await;
    let from_bob = bob.create_node(store_id, Some(shared), "document", "Ferry").await.unwrap();
    assert!(wait_until(Duration::from_secs(20), || async { alice.get_node(store_id, from_bob).await.is_ok() }).await);
    let hosted_before: HashMap<VaultDocId, u64> = env.h_admin.vault_list_docs(store_id).await.unwrap().into_iter().map(|d| (d.doc_id, d.head)).collect();

    // Unreachable: nothing is changed, and the answer says so.
    env.stub.members_down.store(true, Ordering::SeqCst);
    let unreachable = alice.cloud_stop_sharing(store_id, shared).await.expect_err("the accounts service is down").to_string();
    assert!(unreachable.starts_with("Pimble Cloud cannot be reached, so nothing was changed."), "{unreachable}");
    env.stub.members_down.store(false, Ordering::SeqCst);
    env.relay.cut();
    let offline = wait_until(Duration::from_secs(10), || async { !matches!(alice.get_store_sync(store_id).await, Ok((_, SyncState::Synced { .. }))) }).await;
    assert!(offline);
    let unreachable = alice.cloud_stop_sharing(store_id, shared).await.expect_err("the hosted server is unreachable").to_string();
    assert_eq!(unreachable, "Pimble Cloud cannot be reached, so nothing was changed. Stop sharing again once this store is back online.");
    assert!(matches!(alice.cloud_share_info(store_id, shared).await.unwrap().share.state, SyncState::Offline), "a share is offline with its store's link");
    env.relay.restore();
    assert_eq!(env.scoped_rows(store_id, shared), 2);
    assert!(env.scope_on_h(store_id, shared).await.is_some());
    assert!(alice.get_node(store_id, shared).await.unwrap().metadata.share().is_some());
    let back = wait_until(Duration::from_secs(20), || async { matches!(alice.get_store_sync(store_id).await, Ok((_, SyncState::Synced { .. }))) }).await;
    assert!(back, "the link reconnects");
    let kept_up_again = wait_until(Duration::from_secs(10), || async { matches!(alice.cloud_share_info(store_id, shared).await.map(|info| info.share.state), Ok(SyncState::Synced { .. })) }).await;
    assert!(kept_up_again, "and the share is kept up again");

    alice.cloud_stop_sharing(store_id, shared).await.expect("stopping the share");

    // Members, invitation, scope, marker and key are gone.
    assert_eq!(env.scoped_rows(store_id, shared), 0);
    assert!(!env.has_share_key(store_id, shared, BOB.0));
    assert!(env.scope_on_h(store_id, shared).await.is_none(), "{:?}", env.h_admin.get_scopes(store_id).await);
    assert!(alice.get_node(store_id, shared).await.unwrap().metadata.share().is_none());
    assert!(!scope_keys_in(a_dir.path(), store_id).iter().any(|(id, _)| *id == share_key_id), "the share key is dropped");
    assert!(alice.cloud_share_info(store_id, shared).await.expect_err("no share to ask about").to_string().contains("is not shared"));
    // The owner's own whole-store grant is nobody's to remove by stopping a share.
    assert!(alice.cloud_list_hosted_stores().await.unwrap().iter().any(|row| row.store_id == store_id.to_string() && row.root.is_none() && row.role == "owner"));

    // The documents stay exactly where they are, the member's among them,
    // which the owner reads without the share key: it has the store key's wrap.
    let hosted_after: HashMap<VaultDocId, u64> = env.h_admin.vault_list_docs(store_id).await.unwrap().into_iter().map(|d| (d.doc_id, d.head)).collect();
    for (doc, head) in &hosted_before {
        assert!(hosted_after.get(doc).is_some_and(|after| after >= head), "{doc:?} is still hosted");
    }
    assert!(env.wrap_key_ids(store_id, from_bob).await.contains(&store_key_id));
    let (_, state, mode) = alice.get_store_sync_with_mode(store_id).await.unwrap();
    assert!(matches!(state, SyncState::Synced { .. }) && mode == StoreKind::Vault, "the store is still hosted, because the person hosted it");
    let marker_gone_on_h = wait_until(Duration::from_secs(10), || async { env.head_on_h(store_id, shared).await > hosted_before[&VaultDocId::Node(shared)] }).await;
    assert!(marker_gone_on_h, "the marker's removal replicates like any metadata");

    // The member's replica keeps what it had and receives nothing more.
    seed_content(&alice, store_id, fx.inside, "alice", "AFTER-THE-SHARE-STOPPED").await;
    assert!(!contains_bytes_recursive(b_dir.path(), b"AFTER-THE-SHARE-STOPPED"));
    assert!(node_text(&bob, store_id, fx.inside).await.contains("socks and a map"));

    // Shared again, it is a new share with a new key.
    let again = alice.cloud_share_node(store_id, shared, "Holiday, again").await.expect("sharing the node again");
    assert_eq!(again.members.len(), 1);
    assert_ne!(alice.get_node(store_id, shared).await.unwrap().metadata.share().unwrap().key_id, share_key_id);

    a.stop().await.unwrap();
    b.stop().await.unwrap();
}

#[tokio::test]
async fn deleting_a_shared_folder_stops_its_share_first_and_goes_ahead_without_the_cloud() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let (store_id, shared) = (fx.store_id, fx.shared);

    // A share rooted inside what is deleted goes with it.
    alice.cloud_share_node(store_id, fx.deeper, "Tickets").await.unwrap();
    alice.cloud_share_invite(store_id, fx.deeper, BOB.0, MemberRole::Editor).await.unwrap();
    assert_eq!(env.scoped_rows(store_id, fx.deeper), 1);
    alice.delete_node(store_id, shared).await.expect("deleting a folder that holds a share");
    assert!(alice.get_node(store_id, fx.deeper).await.is_err());
    assert_eq!(env.scoped_rows(store_id, fx.deeper), 0, "its members are removed");
    assert!(env.scope_on_h(store_id, fx.deeper).await.is_none(), "and its scope");

    // Signed out, the deletion goes ahead all the same; what is left on the
    // account is the log's to say.
    let other = alice.create_node(store_id, Some(fx.root_id), "folder", "Recipes").await.unwrap();
    wait_all_seeded(&env, store_id, &[other]).await;
    alice.cloud_share_node(store_id, other, "Recipes").await.unwrap();
    alice.cloud_share_invite(store_id, other, CAROL.0, MemberRole::Reader).await.unwrap();
    alice.cloud_sign_out().await.unwrap();
    alice.delete_node(store_id, other).await.expect("a deletion never waits for Pimble Cloud");
    assert!(alice.get_node(store_id, other).await.is_err());
    assert_eq!(env.scoped_rows(store_id, other), 1, "the grant is left on the account");

    a.stop().await.unwrap();
}

#[tokio::test]
async fn a_second_device_of_the_owners_keeps_the_share_up_from_the_replicated_marker() {
    let env = spawn_env().await;
    let (mut a1, alice1, a1_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice1, a1_dir.path()).await;
    let (store_id, shared) = (fx.store_id, fx.shared);
    let (store_key_id, _) = scope_keys_in(a1_dir.path(), store_id).pop().unwrap();

    // The second device is up before the share exists: the marker reaches
    // it live, through replication, and with it the share's upkeep.
    let (mut a2, alice2, a2_dir) = start_local_server().await;
    env.sign_in(&alice2, ALICE).await;
    alice2.cloud_add_hosted_store(store_id).await.unwrap();
    assert!(wait_until(Duration::from_secs(15), || async { node_text(&alice2, store_id, fx.inside).await.contains("socks and a map") }).await);

    alice1.cloud_share_node(store_id, shared, "Holiday Plans").await.unwrap();
    let share_key_id = alice1.get_node(store_id, shared).await.unwrap().metadata.share().unwrap().key_id;
    let has_key = wait_until(Duration::from_secs(20), || async { scope_keys_in(a2_dir.path(), store_id).iter().any(|(id, _)| *id == share_key_id) }).await;
    assert!(has_key, "the owner's other device fetches its own envelope of the share key");
    drop(alice1);
    a1.stop().await.unwrap();

    // Everything an owner's device does for a share, from the second one.
    let info = alice2.cloud_share_info(store_id, shared).await.expect("the share is this device's to keep up too");
    assert_eq!(info.share.name, "Holiday Plans");
    alice2.cloud_share_invite(store_id, shared, BOB.0, MemberRole::Editor).await.unwrap();
    assert!(env.has_share_key(store_id, shared, BOB.0));
    let (mut b, bob, _b_dir) = member_device(&env, BOB, &fx).await;

    let made = bob.create_node(store_id, Some(shared), "document", "Ferry").await.unwrap();
    let kept_up = wait_until(Duration::from_secs(30), || async {
        sorted_uuids(env.wrap_key_ids(store_id, made).await) == sorted_uuids(vec![store_key_id, share_key_id]) && env.scope_on_h(store_id, shared).await.is_some_and(|docs| docs.contains(&made))
    })
    .await;
    assert!(kept_up, "wraps {:?}", env.wrap_key_ids(store_id, made).await);
    let hotel = alice2.create_node(store_id, Some(shared), "document", "Hotel").await.unwrap();
    assert!(wait_until(Duration::from_secs(30), || async { bob.get_node(store_id, hotel).await.is_ok() }).await, "and the member follows what it does");

    a2.stop().await.unwrap();
    b.stop().await.unwrap();
}

#[tokio::test]
async fn a_document_from_before_data_keys_gets_one_when_it_comes_under_a_share() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, a_dir.path()).await;
    let (store_id, shared) = (fx.store_id, fx.shared);
    let (store_key_id, store_key) = scope_keys_in(a_dir.path(), store_id).pop().unwrap();

    // A whole document from before data keys, under the folder: its blobs
    // are under the store key itself, made by hand as a phase 2a client
    // would have. The folder's list names it, so it is in the tree.
    let old = NodeId::new();
    let old_key = VaultDocId::Node(old);
    let mut old_doc = NodeDoc::from_plain_text("WRITTEN-BEFORE-DATA-KEYS").unwrap();
    old_doc.init("document", "Old", Some(shared), &chrono::Utc::now().to_rfc3339()).unwrap();
    let aad = pimble_crypto::blob_aad(&store_id.to_string(), &old_key.as_str());
    let blob = pimble_crypto::Blob::encrypt(&store_key, store_key_id, &aad, &old_doc.save());
    env.h_admin.vault_append(store_id, old_key.clone(), URL_SAFE_NO_PAD.encode(blob)).await.unwrap();
    let here = wait_until(Duration::from_secs(15), || async { child_ids(&alice, store_id, shared).await.contains(&old) }).await;
    assert!(here, "the owner's device reads it with the store key and repair lists it");
    seed_content(&alice, store_id, old, "alice", "and edited since").await;
    assert!(wait_until(Duration::from_secs(10), || async { env.head_on_h(store_id, old).await >= 2 }).await);
    assert!(env.wrap_key_ids(store_id, old).await.is_empty(), "no device makes keys for a document that exists, until it comes under a share");

    alice.cloud_share_node(store_id, shared, "Holiday Plans").await.unwrap();
    let share_key_id = alice.get_node(store_id, shared).await.unwrap().metadata.share().unwrap().key_id;
    let rekeyed = wait_until(Duration::from_secs(20), || async {
        let Ok(fetch) = env.h_admin.vault_fetch(store_id, old_key.clone(), 0).await else { return false };
        let Some(keys) = &fetch.keys else { return false };
        let under_the_dek = |blob: &str| pimble_crypto::Blob::key_id(&URL_SAFE_NO_PAD.decode(blob).unwrap()).unwrap() == keys.dek_id;
        fetch.snapshot.as_ref().is_some_and(|s| under_the_dek(&s.blob)) && fetch.updates.iter().all(|u| under_the_dek(&u.blob))
    })
    .await;
    assert!(rekeyed, "a data key, and a snapshot under it in place of the blobs no member could read");
    assert_eq!(sorted_uuids(env.wrap_key_ids(store_id, old).await), sorted_uuids(vec![store_key_id, share_key_id]));

    alice.cloud_share_invite(store_id, shared, BOB.0, MemberRole::Editor).await.unwrap();
    let (mut b, bob, _b_dir) = member_device(&env, BOB, &fx).await;
    let read = wait_until(Duration::from_secs(15), || async {
        let text = node_text(&bob, store_id, old).await;
        text.contains("WRITTEN-BEFORE-DATA-KEYS") && text.contains("and edited since")
    })
    .await;
    assert!(read, "the member reads what was written before data keys: {:?}", node_text(&bob, store_id, old).await);
    // What the owner's device writes next goes out under the data key.
    seed_content(&alice, store_id, old, "alice", "after the share").await;
    assert!(wait_until(Duration::from_secs(10), || async { node_text(&bob, store_id, old).await.contains("after the share") }).await);

    a.stop().await.unwrap();
    b.stop().await.unwrap();
}

#[tokio::test]
async fn a_big_folder_is_wrapped_in_slices_and_its_scope_published_once_all_of_it_is_readable() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    env.sign_in(&alice, ALICE).await;
    let (store_id, root_id) = alice.create_store(a_dir.path().join("a.pimble"), "Alice's Notes").await.unwrap();
    let shared = alice.create_node(store_id, Some(root_id), "folder", "Archive").await.unwrap();
    // More documents than one pass wraps before it lets the link's loop turn.
    let mut docs = Vec::new();
    for i in 0..150 {
        docs.push(alice.create_node(store_id, Some(shared), "document", format!("Note {i}")).await.unwrap());
    }
    alice.cloud_host_store(store_id).await.unwrap();
    let mut all = docs.clone();
    all.extend([root_id, shared]);
    wait_all_seeded(&env, store_id, &all).await;
    let (store_key_id, _) = scope_keys_in(a_dir.path(), store_id).pop().unwrap();

    alice.cloud_share_node(store_id, shared, "Archive").await.expect("sharing a big folder");
    let share_key_id = alice.get_node(store_id, shared).await.unwrap().metadata.share().unwrap().key_id;
    let published = wait_until(Duration::from_secs(30), || async { env.scope_on_h(store_id, shared).await.is_some() }).await;
    assert!(published);
    // Wraps first, scope second: the moment the scope is there, everything
    // it names can be read with the share's key.
    assert_eq!(sorted(env.scope_on_h(store_id, shared).await.unwrap()), sorted(docs.clone()));
    for doc in &docs {
        assert_eq!(sorted_uuids(env.wrap_key_ids(store_id, *doc).await), sorted_uuids(vec![store_key_id, share_key_id]), "{doc}");
    }
    let settled = wait_until(Duration::from_secs(10), || async { matches!(alice.cloud_share_info(store_id, shared).await.map(|info| info.share.state), Ok(SyncState::Synced { .. })) }).await;
    assert!(settled);

    a.stop().await.unwrap();
}
