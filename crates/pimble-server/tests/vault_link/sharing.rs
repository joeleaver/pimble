//! The link on a shared store: data keys, a share's recipient, a reader.

use super::*;

// ── Sharing: data keys, a share's recipient (docs/NODE_DOCUMENT_CONTRACT.md
// section 5) ──────────────────────────────────────────────────────────────

/// The one store key a device's keystore holds for `store_id`, read off its
/// `keys.json`: what a test needs to stand in for the owner's side of
/// sharing (wrapping data keys under a share's key), which a later wave
/// builds into the server.
fn scope_keys_in(server_dir: &Path, store_id: StoreId) -> Vec<(Uuid, pimble_crypto::SymmetricKey)> {
    let json: serde_json::Value = serde_json::from_slice(&tfs::read(server_dir.join("keys.json")).expect("the keystore file")).unwrap();
    json["store_keys"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| entry["store_id"].as_str() == Some(store_id.to_string().as_str()))
        .map(|entry| {
            let bytes: [u8; 32] = URL_SAFE_NO_PAD.decode(entry["key"].as_str().unwrap()).unwrap().try_into().unwrap();
            (entry["key_id"].as_str().unwrap().parse().unwrap(), pimble_crypto::SymmetricKey(bytes))
        })
        .collect()
}

/// The key id in a blob's header.
fn blob_key_id(blob_b64url: &str) -> Uuid {
    pimble_crypto::Blob::key_id(&URL_SAFE_NO_PAD.decode(blob_b64url).unwrap()).unwrap()
}

async fn wait_all_seeded(env: &Env, store_id: StoreId, docs: &[NodeId]) {
    let seeded = wait_until(Duration::from_secs(15), || async {
        let listed = env.h_admin.vault_list_docs(store_id).await.unwrap_or_default();
        docs.iter().all(|id| listed.iter().any(|d| d.doc_id == VaultDocId::Node(*id) && d.head > 0))
    })
    .await;
    assert!(seeded, "every document must reach the hosted twin");
}

#[tokio::test]
async fn a_link_reads_blobs_under_a_data_key_and_blobs_from_before_under_the_store_key() {
    let env = spawn_env().await;
    let (mut a, client_a, a_dir) = start_local_server().await;
    client_a.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();
    let (store_id, root_id) = client_a.create_store(a_dir.path().join("a.pimble"), "Keys").await.unwrap();
    let doc_id = client_a.create_node(store_id, Some(root_id), "document", "Doc").await.unwrap();
    seed_content(&client_a, store_id, doc_id, "seed", "written under a data key").await;
    client_a.cloud_host_store(store_id).await.unwrap();
    wait_all_seeded(&env, store_id, &[root_id, doc_id]).await;

    // Seeding gave every document a data key of its own, wrapped under the
    // store key (this device holds it: it is the owner's), and the blobs
    // name the data key, not the store key.
    let (store_key_id, store_key) = scope_keys_in(a_dir.path(), store_id).pop().expect("hosting made a store key");
    let doc_key = VaultDocId::Node(doc_id);
    let fetched = env.h_admin.vault_fetch(store_id, doc_key.clone(), 0).await.unwrap();
    let keys = fetched.keys.clone().expect("a seeded document has keys");
    assert_eq!(keys.wraps.iter().map(|w| w.scope_key_id).collect::<Vec<_>>(), vec![store_key_id]);
    assert!(fetched.updates.iter().all(|entry| blob_key_id(&entry.blob) == keys.dek_id), "blobs go out under the document's data key");
    let listed = env.h_admin.vault_list_docs(store_id).await.unwrap();
    assert!(listed.iter().all(|d| d.dek_id.is_some()), "{listed:?}");
    let root_dek = listed.iter().find(|d| d.doc_id == VaultDocId::Node(root_id)).unwrap().dek_id;
    assert_ne!(root_dek, Some(keys.dek_id), "a key per document");

    // A blob from before data keys: under the store key itself, on a
    // document that has a data key now, and a whole document from then,
    // which has none. Made by hand, as a phase 2a client would have.
    let aad = pimble_crypto::blob_aad(&store_id.to_string(), &doc_key.as_str());
    let old_style = NodeDoc::from_plain_text("from before data keys").unwrap().save();
    let blob = pimble_crypto::Blob::encrypt(&store_key, store_key_id, &aad, &old_style);
    env.h_admin.vault_append(store_id, doc_key.clone(), URL_SAFE_NO_PAD.encode(blob)).await.unwrap();

    let old_doc_id = NodeId::new();
    let old_doc_key = VaultDocId::Node(old_doc_id);
    let mut old_doc = NodeDoc::from_plain_text("a whole document from before data keys").unwrap();
    old_doc.init("document", "Old", Some(root_id), &chrono::Utc::now().to_rfc3339()).unwrap();
    let aad_old = pimble_crypto::blob_aad(&store_id.to_string(), &old_doc_key.as_str());
    let blob = pimble_crypto::Blob::encrypt(&store_key, store_key_id, &aad_old, &old_doc.save());
    env.h_admin.vault_append(store_id, old_doc_key.clone(), URL_SAFE_NO_PAD.encode(blob)).await.unwrap();

    let read_both = wait_until(Duration::from_secs(10), || async {
        node_text(&client_a, store_id, doc_id).await.contains("from before data keys")
            && node_text(&client_a, store_id, old_doc_id).await.contains("a whole document from before data keys")
    })
    .await;
    assert!(read_both, "the key id is looked up among the wraps, then among the scope keys held: got {:?}", node_text(&client_a, store_id, doc_id).await);
    assert!(node_text(&client_a, store_id, doc_id).await.contains("written under a data key"));

    // An edit to the document without a data key goes out as it always did,
    // under the store key; this device makes no keys for a document that exists.
    seed_content(&client_a, store_id, old_doc_id, "editor", "edited here").await;
    let pushed = wait_until(Duration::from_secs(10), || async {
        env.h_admin.vault_fetch(store_id, old_doc_key.clone(), 0).await.map(|f| f.head >= 2).unwrap_or(false)
    })
    .await;
    assert!(pushed);
    let old_fetch = env.h_admin.vault_fetch(store_id, old_doc_key.clone(), 0).await.unwrap();
    assert_eq!(old_fetch.keys, None);
    assert!(old_fetch.updates.iter().all(|entry| blob_key_id(&entry.blob) == store_key_id));

    // A second device of the same account reads all of it from scratch.
    let (mut b, client_b, _b_dir) = start_local_server().await;
    client_b.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();
    client_b.cloud_add_hosted_store(store_id).await.unwrap();
    let b_read = wait_until(Duration::from_secs(10), || async {
        let text = node_text(&client_b, store_id, doc_id).await;
        text.contains("written under a data key")
            && text.contains("from before data keys")
            && node_text(&client_b, store_id, old_doc_id).await.contains("edited here")
    })
    .await;
    assert!(b_read, "a fresh replica unwraps each document's data key with the store key");
    // A data key is never written down: not in the keystore, not in the link's files.
    let dek_bytes = pimble_crypto::unwrap_dek(&keys.wraps[0], &store_key, &pimble_crypto::dek_aad(&store_id.to_string(), &doc_key.as_str())).unwrap();
    assert!(!contains_bytes_recursive(a_dir.path(), URL_SAFE_NO_PAD.encode(dek_bytes.0).as_bytes()));
    assert!(!contains_bytes_recursive(a_dir.path(), &dek_bytes.0));

    a.stop().await.unwrap();
    b.stop().await.unwrap();
}

/// What the owner's side of sharing does, by hand (a later wave builds it
/// into the server): a share key; each document under the node given a wrap
/// of its data key under it; the marker on the shared node; the scope
/// published; a scoped grant and the key's envelope for the friend, and the
/// owner's own envelope so their other devices hold the share key too.
async fn share_by_hand(env: &Env, owner: &PimbleClient, owner_dir: &Path, store_id: StoreId, shared: NodeId, under_it: &[NodeId], role: &str, share_name: &str) -> (Uuid, pimble_crypto::SymmetricKey) {
    let (_, store_key) = scope_keys_in(owner_dir, store_id).pop().expect("the owner holds the store key");
    let (share_key, share_key_id) = (pimble_crypto::SymmetricKey::generate(), Uuid::new_v4());

    for id in std::iter::once(&shared).chain(under_it) {
        let doc = VaultDocId::Node(*id);
        let keys = env.h_admin.vault_fetch(store_id, doc.clone(), u64::MAX).await.unwrap().keys.expect("a hosted document has a data key");
        let aad = pimble_crypto::dek_aad(&store_id.to_string(), &doc.as_str());
        let dek = pimble_crypto::unwrap_dek(&keys.wraps[0], &store_key, &aad).unwrap();
        let wrap = pimble_crypto::wrap_dek(&dek, &share_key, share_key_id, &aad);
        env.h_admin.vault_set_doc_keys(store_id, doc, pimble_rpc::VaultDocKeys { dek_id: keys.dek_id, wraps: vec![wrap] }).await.unwrap();
    }

    let marker = serde_json::to_value(pimble_core::ShareMarker { v: pimble_core::ShareMarker::VERSION, key_id: share_key_id, url: env.stub_url.clone(), name: share_name.into() }).unwrap();
    owner.edit_node(store_id, shared, "owner", |doc, now| doc.set_custom(pimble_core::custom_keys::SHARE, &marker, now)).await.unwrap();

    env.h_admin.set_scope(store_id, pimble_rpc::Scope { root: shared, doc_ids: under_it.to_vec() }, false).await.unwrap();

    let mut stub = env.stub.lock().unwrap();
    let (owner_account, friend) = (&stub.accounts[0], &stub.accounts[1]);
    let context = format!("store:{store_id}/{shared}");
    let for_friend = pimble_crypto::wrap_key(&share_key, share_key_id, &friend.account_public_keys, &env.owner_keys, &context).unwrap();
    let for_owner = pimble_crypto::wrap_key(&share_key, share_key_id, &owner_account.account_public_keys, &env.owner_keys, &context).unwrap();
    let (owner_id, owner_email, friend_id) = (owner_account.user_id.clone(), owner_account.email.clone(), friend.user_id.clone());
    let kind = stub.stores.iter().find(|row| row.store_id == store_id.to_string()).unwrap().kind.clone();
    stub.stores.push(StubStoreRow {
        user_id: friend_id.clone(),
        store_id: store_id.to_string(),
        name: share_name.into(),
        kind,
        created_at: chrono::Utc::now().to_rfc3339(),
        role: role.into(),
        root: Some(shared.to_string()),
        shared_by: Some(owner_email),
    });
    let grants = stub.key_grants.entry(store_id.to_string()).or_default();
    grants.push(KeyGrantRow { user_id: friend_id, key_id: share_key_id.to_string(), envelope: for_friend, root: Some(shared.to_string()) });
    grants.push(KeyGrantRow { user_id: owner_id, key_id: share_key_id.to_string(), envelope: for_owner, root: Some(shared.to_string()) });
    (share_key_id, share_key)
}

#[tokio::test]
async fn a_share_recipients_replica_holds_its_scope_and_edits_it_with_the_owner() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    alice.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();
    let (store_id, root_id) = alice.create_store(a_dir.path().join("a.pimble"), "Alice's Notes").await.unwrap();
    let shared = alice.create_node(store_id, Some(root_id), "folder", "Holiday").await.unwrap();
    let inside = alice.create_node(store_id, Some(shared), "document", "Packing").await.unwrap();
    let deeper = alice.create_node(store_id, Some(shared), "folder", "Tickets").await.unwrap();
    let leaf = alice.create_node(store_id, Some(deeper), "document", "Train").await.unwrap();
    let private = alice.create_node(store_id, Some(root_id), "document", "Diary").await.unwrap();
    seed_content(&alice, store_id, inside, "seed", "socks and a map").await;
    seed_content(&alice, store_id, private, "seed", "PRIVATE-DIARY-TEXT").await;
    alice.cloud_host_store(store_id).await.unwrap();
    wait_all_seeded(&env, store_id, &[root_id, shared, inside, deeper, leaf, private]).await;
    // Hosting made one key, the store's; every later key is a share's.
    let hosted_keys = scope_keys_in(a_dir.path(), store_id);
    assert_eq!(hosted_keys.len(), 1, "hosting made exactly the store key");
    let store_key_id = hosted_keys[0].0;

    let (share_key_id, _) = share_by_hand(&env, &alice, a_dir.path(), store_id, shared, &[inside, deeper, leaf], "editor", "Holiday Plans").await;
    // The owner's device picks the share key up at its next connect.
    env.relay.cut();
    env.relay.restore();
    let alice_has_key = wait_until(Duration::from_secs(15), || async { scope_keys_in(a_dir.path(), store_id).iter().any(|(id, _)| *id == share_key_id) }).await;
    assert!(alice_has_key, "an owner's device fetches its own envelope for a share's key");

    // Bob: the account's rows say what the grant is, and adding the store
    // makes a partial replica of it.
    let (mut b, bob, b_dir) = start_local_server().await;
    bob.cloud_sign_in(&env.stub_url, &env.friend_email, &env.friend_password).await.unwrap();
    let rows = bob.cloud_list_hosted_stores().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].root, rows[0].shared_by.as_deref(), rows[0].name.as_str(), rows[0].role.as_str()), (Some(shared), Some(env.email.as_str()), "Holiday Plans", "editor"));

    let store = bob.cloud_add_hosted_store(store_id).await.expect("a share is added like any hosted store");
    assert_eq!(store.roots, vec![shared]);
    assert_eq!(store.root_node_id, shared, "the first root, for callers that know of one");
    assert_eq!(store.access, pimble_core::StoreAccess::Full);
    assert_eq!(store.shared_by.as_deref(), Some(env.email.as_str()));
    assert_eq!(store.name, "Holiday Plans", "the share's name; the owner's store name never reaches a recipient");
    let (_, _, _, access) = bob.get_store_sync_with_access(store_id).await.unwrap();
    assert_eq!(access, pimble_core::StoreAccess::Full);

    // The scope and nothing else: the subtree shows, the rest is not held.
    let pulled = wait_until(Duration::from_secs(10), || async { node_text(&bob, store_id, inside).await.contains("socks and a map") }).await;
    assert!(pulled, "the scope's documents are pulled and read with the share's key");
    let (_, children) = bob.get_children(store_id, shared).await.unwrap();
    assert_eq!(children.iter().map(|n| n.id).collect::<Vec<_>>(), vec![inside, deeper]);
    assert_eq!(bob.get_children(store_id, deeper).await.unwrap().1.iter().map(|n| n.id).collect::<Vec<_>>(), vec![leaf]);
    for outside in [private, root_id] {
        let err = bob.get_node(store_id, outside).await.expect_err("a node outside the scope is not held").to_string();
        assert!(err.to_lowercase().contains("not found"), "{err}");
    }
    let replica_dir = b_dir.path().join("replicas").join(format!("{store_id}.pimble"));
    assert!(!tfs::exists(&replica_dir.join("nodes").join(format!("{private}.yrs"))));
    assert!(!contains_bytes_recursive(b_dir.path(), b"PRIVATE-DIARY-TEXT"));
    let listed = bob.list_stores().await.unwrap();
    assert_eq!(listed.iter().find(|s| s.id == store_id).unwrap().roots, vec![shared]);

    // Repair leaves the scope root where it is: its parent is a document
    // this replica never holds, and that is no orphan here.
    assert_eq!(bob.get_node(store_id, shared).await.unwrap().parent_id, Some(root_id));
    assert_eq!(alice.get_children(store_id, root_id).await.unwrap().1.iter().map(|n| n.id).collect::<Vec<_>>(), vec![shared, private]);

    // Co-editing, both ways, text and tree.
    seed_content(&bob, store_id, inside, "bob", "and sunscreen").await;
    let reached_alice = wait_until(Duration::from_secs(10), || async { node_text(&alice, store_id, inside).await.contains("and sunscreen") }).await;
    assert!(reached_alice, "a recipient's edit reaches the owner");

    let from_bob = bob.create_node(store_id, Some(deeper), "document", "Ferry").await.unwrap();
    seed_content(&bob, store_id, from_bob, "bob", "ferry at nine").await;
    let created_at_alice = wait_until(Duration::from_secs(15), || async {
        alice.get_children(store_id, deeper).await.map(|(_, c)| c.iter().any(|n| n.id == from_bob)).unwrap_or(false)
            && node_text(&alice, store_id, from_bob).await.contains("ferry at nine")
    })
    .await;
    assert!(created_at_alice, "a recipient's create reaches the owner, readable: its data key is wrapped under the share's key, which the owner holds");
    // Its maker wraps its data key under the share's key, the one scope key
    // a member holds; the owner's share upkeep then adds the store key's wrap
    // (share.rs, a debounce after the owner's tree takes the document), so the
    // owner's other devices read it. The wraps are read until they reach that
    // end state: whether the upkeep has run yet when the text arrives is timing.
    let wraps_of_from_bob = || async {
        let keys = env.h_admin.vault_fetch(store_id, VaultDocId::Node(from_bob), u64::MAX).await.unwrap().keys.expect("its maker set its keys");
        keys.wraps.iter().map(|w| w.scope_key_id).collect::<std::collections::BTreeSet<Uuid>>()
    };
    assert!(wraps_of_from_bob().await.contains(&share_key_id), "wrapped under the scope key its maker holds");
    let both: std::collections::BTreeSet<Uuid> = [store_key_id, share_key_id].into_iter().collect();
    let owner_wrapped = wait_until(Duration::from_secs(10), || async { wraps_of_from_bob().await == both }).await;
    assert!(owner_wrapped, "the owner's device adds the store key's wrap to a member's document: {:?}, wanted {both:?}", wraps_of_from_bob().await);
    let scope: Vec<NodeId> = env.h_admin.get_scopes(store_id).await.unwrap().into_iter().find(|s| s.root == shared).unwrap().doc_ids;
    assert!(scope.contains(&from_bob), "and the server put it in the scope itself");
    assert!(!env.hosted_store_contains_plaintext(store_id, "ferry at nine"));

    // A create with nothing said after it: the owner's device may fetch the
    // new document between its first append and its keys (a recipient can
    // only set them second), and asks again.
    let bare = bob.create_node(store_id, Some(deeper), "folder", "Bare").await.unwrap();
    let bare_at_alice = wait_until(Duration::from_secs(20), || async { alice.get_node(store_id, bare).await.is_ok() }).await;
    assert!(bare_at_alice, "a recipient's create reaches the owner with no later edit to carry it");

    // The owner's side: an edit outside the share never reaches Bob; a
    // create inside it does once the scope is published, wrapped under
    // both keys by the device that made it.
    seed_content(&alice, store_id, private, "alice", "MORE-PRIVATE-TEXT").await;
    let from_alice = alice.create_node(store_id, Some(shared), "document", "Hotel").await.unwrap();
    seed_content(&alice, store_id, from_alice, "alice", "two nights").await;
    wait_all_seeded(&env, store_id, &[from_alice]).await;
    let alice_keys = env.h_admin.vault_fetch(store_id, VaultDocId::Node(from_alice), u64::MAX).await.unwrap().keys.unwrap();
    assert!(alice_keys.wraps.iter().any(|w| w.scope_key_id == share_key_id), "the owner's device wraps a document made under a share for the share too: {alice_keys:?}");
    assert_eq!(alice_keys.wraps.len(), 2);
    env.h_admin.set_scope(store_id, pimble_rpc::Scope { root: shared, doc_ids: vec![inside, deeper, leaf, from_bob, bare, from_alice] }, false).await.unwrap();
    let created_at_bob = wait_until(Duration::from_secs(30), || async { node_text(&bob, store_id, from_alice).await.contains("two nights") }).await;
    assert!(created_at_bob, "a document the share's list names and the scope held a moment later is asked for again");
    assert_eq!(bob.get_children(store_id, shared).await.unwrap().1.iter().map(|n| n.id).collect::<Vec<_>>(), vec![inside, deeper, from_alice]);
    assert!(!contains_bytes_recursive(b_dir.path(), b"MORE-PRIVATE-TEXT"));
    assert!(bob.get_node(store_id, private).await.is_err());

    // The same with nothing said about the document after the publish (the
    // one above was stamped `modified_at` a moment later, and hearing of a
    // document is reason enough to fetch it): Bob's replica holds a list
    // that names a child it does not have, and asks.
    let quiet = alice.create_node(store_id, Some(deeper), "folder", "Quiet").await.unwrap();
    wait_all_seeded(&env, store_id, &[quiet]).await;
    let named = wait_until(Duration::from_secs(10), || async {
        env.h_admin.vault_fetch(store_id, VaultDocId::Node(deeper), 0).await.map(|f| f.head >= 3).unwrap_or(false)
    })
    .await;
    assert!(named, "the parent's list reached the hosted twin");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(bob.get_node(store_id, quiet).await.is_err(), "not in the scope yet, so not sent");
    env.h_admin.set_scope(store_id, pimble_rpc::Scope { root: shared, doc_ids: vec![inside, deeper, leaf, from_bob, bare, from_alice, quiet] }, false).await.unwrap();
    let asked_for = wait_until(Duration::from_secs(30), || async { bob.get_node(store_id, quiet).await.is_ok() }).await;
    assert!(asked_for, "an awaited document is asked for again until the scope holds it");
    assert_eq!(alice.get_children(store_id, deeper).await.unwrap().1.iter().map(|n| n.id).collect::<Vec<_>>(), vec![leaf, from_bob, bare, quiet], "and meanwhile Bob's repair removed nothing from the owner's list");

    // Through a restart: the roots, the access and the link come back, and
    // nothing moved the share's root.
    b.stop().await.unwrap();
    let mut b = PimbleServer::with_config(ServerConfig {
        ..ServerConfig::in_dir(b_dir.path())
    });
    b.start().await.unwrap();
    let bob = PimbleClient::connect(format!("http://{}", b.addr())).await.unwrap();
    let reopened = bob.open_store(&replica_dir).await.unwrap();
    assert_eq!((reopened.roots.clone(), reopened.access, reopened.shared_by.as_deref()), (vec![shared], pimble_core::StoreAccess::Full, Some(env.email.as_str())));
    seed_content(&alice, store_id, inside, "alice", "after the restart").await;
    let resumed = wait_until(Duration::from_secs(15), || async { node_text(&bob, store_id, inside).await.contains("after the restart") }).await;
    assert!(resumed, "the partial replica's link resumes");
    assert_eq!(bob.get_node(store_id, shared).await.unwrap().parent_id, Some(root_id));
    assert_eq!(alice.get_node(store_id, shared).await.unwrap().parent_id, Some(root_id));
    assert_eq!(alice.get_children(store_id, shared).await.unwrap().1.iter().map(|n| n.id).collect::<Vec<_>>(), vec![inside, deeper, from_alice], "and no repair of the recipient's touched the owner's folder");

    a.stop().await.unwrap();
    b.stop().await.unwrap();
}

#[tokio::test]
async fn a_readers_replica_reads_everything_and_writes_nothing() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    alice.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();
    let (store_id, root_id) = alice.create_store(a_dir.path().join("a.pimble"), "Alice's Notes").await.unwrap();
    let shared = alice.create_node(store_id, Some(root_id), "folder", "Recipes").await.unwrap();
    let inside = alice.create_node(store_id, Some(shared), "document", "Soup").await.unwrap();
    seed_content(&alice, store_id, inside, "seed", "leeks").await;
    alice.cloud_host_store(store_id).await.unwrap();
    wait_all_seeded(&env, store_id, &[root_id, shared, inside]).await;
    let shared_head = || async { env.h_admin.vault_list_docs(store_id).await.unwrap().into_iter().find(|d| d.doc_id == VaultDocId::Node(shared)).map_or(0, |d| d.head) };
    let seeded_head = shared_head().await;
    share_by_hand(&env, &alice, a_dir.path(), store_id, shared, &[inside], "reader", "Recipes").await;
    // The share's marker (an edit of `shared` on Alice's device) is on the
    // hosted twin before Bob's replica is made. Otherwise Bob's link can pull
    // `shared` without it and report that state at connect, and Alice's link
    // answers the report with the marker again (docs/CONVERGENCE_CONTRACT.md
    // section 2: a report lacking what a device holds is answered with an
    // append), an entry of Alice's landing after the count below is taken.
    let marked = wait_until(Duration::from_secs(10), || async { shared_head().await > seeded_head }).await;
    assert!(marked, "the owner's share marker reaches the hosted twin");

    let (mut b, bob, _b_dir) = start_local_server().await;
    bob.cloud_sign_in(&env.stub_url, &env.friend_email, &env.friend_password).await.unwrap();
    let store = bob.cloud_add_hosted_store(store_id).await.unwrap();
    assert_eq!(store.access, pimble_core::StoreAccess::Read);
    assert_eq!(bob.get_store_sync_with_access(store_id).await.unwrap().3, pimble_core::StoreAccess::Read);
    let pulled = wait_until(Duration::from_secs(10), || async { node_text(&bob, store_id, inside).await.contains("leeks") }).await;
    assert!(pulled);

    // The local server refuses a reader's writes with the reader's sentence.
    let heads_before: HashMap<VaultDocId, u64> = env.h_admin.vault_list_docs(store_id).await.unwrap().into_iter().map(|d| (d.doc_id, d.head)).collect();
    let refused = |result: Result<(), pimble_client::ClientError>| assert_eq!(result.expect_err("a reader's replica refuses writes").to_string(), pimble_core::StoreAccess::READ_ONLY_REFUSAL);
    refused(bob.create_node(store_id, Some(shared), "document", "no").await.map(|_| ()));
    refused(bob.delete_node(store_id, inside).await.map(|_| ()));
    let changes = base64::engine::general_purpose::STANDARD.encode(NodeDoc::from_plain_text("no").unwrap().save());
    refused(bob.apply_edit(store_id, inside, "bob", EditOperation::IncrementalChanges { changes }).await);
    refused(bob.edit_node(store_id, inside, "bob", |doc, now| doc.set_title("no", now)).await);

    // And still receives everything, a link's applies being no write of its own.
    seed_content(&alice, store_id, inside, "alice", "and potatoes").await;
    let received = wait_until(Duration::from_secs(10), || async { node_text(&bob, store_id, inside).await.contains("and potatoes") }).await;
    assert!(received);
    let heads_after: HashMap<VaultDocId, u64> = env.h_admin.vault_list_docs(store_id).await.unwrap().into_iter().map(|d| (d.doc_id, d.head)).collect();
    assert_eq!(heads_after.get(&VaultDocId::Node(shared)), heads_before.get(&VaultDocId::Node(shared)), "a reader's link pushes nothing");

    a.stop().await.unwrap();
    b.stop().await.unwrap();
}
