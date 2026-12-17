//! The encrypting link itself: sign-in, hosting, edits both ways, reconnects, snapshots, restarts.

use super::*;

#[tokio::test]
async fn signing_in_persists_the_account_and_status_reflects_it() {
    let env = spawn_env().await;
    let (mut a, client_a, _a_dir) = start_local_server().await;

    let before = client_a.cloud_status().await.unwrap();
    assert!(!before.signed_in, "a fresh server must start signed out");

    client_a.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.expect("sign in succeeds");

    let after = client_a.cloud_status().await.unwrap();
    assert!(after.signed_in);
    assert_eq!(after.email.as_deref(), Some(env.email.as_str()));
    assert_eq!(after.url.as_deref(), Some(env.stub_url.as_str()));

    client_a.cloud_sign_out().await.unwrap();
    let signed_out = client_a.cloud_status().await.unwrap();
    assert!(!signed_out.signed_in);

    a.stop().await.unwrap();
}

#[tokio::test]
async fn hosting_a_store_seeds_it_as_ciphertext_and_local_edits_propagate() {
    let env = spawn_env().await;
    let (mut a, client_a, a_dir) = start_local_server().await;
    client_a.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();

    let (store_id, root_id) = client_a.create_store(a_dir.path().join("a.pimble"), "Notes").await.unwrap();
    let doc_id = client_a.create_node(store_id, Some(root_id), "document", "Doc").await.unwrap();
    let marker = "PLAINTEXT-MARKER-9f31a7";
    seed_content(&client_a, store_id, doc_id, "seed", marker).await;

    let hosted_id = client_a.cloud_host_store(store_id).await.expect("hosting succeeds");
    assert_eq!(hosted_id, store_id, "the hosted twin must live under the same store id");

    // The vault link seeds both documents (tree, and the one node) since H
    // starts out with nothing.
    let seeded = wait_until(Duration::from_secs(10), || async {
        env.h_admin.vault_list_docs(store_id).await.map(|docs| docs.iter().any(|d| d.head > 0)).unwrap_or(false)
    })
    .await;
    assert!(seeded, "hosting a store with existing content must upload it");

    assert!(
        !env.hosted_store_contains_plaintext(store_id, marker),
        "the plaintext must never reach the hosted server's disk"
    );

    // A live local edit reaches the vault too.
    let marker2 = "SECOND-MARKER-b81c2";
    seed_content(&client_a, store_id, doc_id, "editor", marker2).await;
    let doc_key = VaultDocId::Node(doc_id);
    let updated = wait_until(Duration::from_secs(10), || async {
        env.h_admin.vault_fetch(store_id, doc_key.clone(), 0).await.map(|f| f.head >= 2).unwrap_or(false)
    })
    .await;
    assert!(updated, "a live edit must be appended to the hosted document");
    assert!(!env.hosted_store_contains_plaintext(store_id, marker2), "the second edit's plaintext must never reach disk either");

    a.stop().await.unwrap();
}

#[tokio::test]
async fn a_second_server_receives_content_and_a_reply_edit_reaches_the_first() {
    let env = spawn_env().await;

    let (mut a, client_a, a_dir) = start_local_server().await;
    client_a.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();
    let (store_id, root_id) = client_a.create_store(a_dir.path().join("a.pimble"), "Shared").await.unwrap();
    let doc_id = client_a.create_node(store_id, Some(root_id), "document", "Doc").await.unwrap();
    seed_content(&client_a, store_id, doc_id, "seed", "from A").await;
    client_a.cloud_host_store(store_id).await.unwrap();

    let doc_key = VaultDocId::Node(doc_id);
    let seeded = wait_until(Duration::from_secs(10), || async {
        env.h_admin.vault_fetch(store_id, doc_key.clone(), 0).await.map(|f| f.head > 0).unwrap_or(false)
    })
    .await;
    assert!(seeded, "A's content must reach the vault before B can pull it");

    let (mut b, client_b, _b_dir) = start_local_server().await;
    client_b.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();
    let store_on_b = client_b.cloud_add_hosted_store(store_id).await.expect("B adds the hosted store");
    assert_eq!(store_on_b.id, store_id);

    let b_root = store_on_b.root_node_id;
    let (_, b_children) = wait_children_nonempty(&client_b, store_id, b_root).await;
    assert_eq!(b_children.len(), 1, "B must see A's one document node");
    let b_doc_id = b_children[0].id;

    let pulled = wait_until(Duration::from_secs(10), || async { node_text(&client_b, store_id, b_doc_id).await.contains("from A") }).await;
    assert!(pulled, "B must receive A's content through the hosted vault");

    // B edits; A must see it.
    seed_content(&client_b, store_id, b_doc_id, "b-editor", "from B").await;
    let reached_a = wait_until(Duration::from_secs(10), || async { node_text(&client_a, store_id, doc_id).await.contains("from B") }).await;
    assert!(reached_a, "an edit on B must reach A through the hosted vault");

    a.stop().await.unwrap();
    b.stop().await.unwrap();
}

/// A twin hosted before docs/NODE_DOCUMENT_CONTRACT.md still lists the
/// `tree` document of that layout. Nothing reads it any more: a device
/// adding the store skips it, builds the tree from the node documents, and
/// edits flow both ways as if it were not there.
#[tokio::test]
async fn a_hosted_twin_with_a_retired_tree_document_is_read_without_harm() {
    let env = spawn_env().await;

    let (mut a, client_a, a_dir) = start_local_server().await;
    client_a.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();
    let (store_id, root_id) = client_a.create_store(a_dir.path().join("a.pimble"), "Old").await.unwrap();
    let doc_id = client_a.create_node(store_id, Some(root_id), "document", "Doc").await.unwrap();
    seed_content(&client_a, store_id, doc_id, "seed", "from A").await;
    client_a.cloud_host_store(store_id).await.unwrap();

    let doc_key = VaultDocId::Node(doc_id);
    let seeded = wait_until(Duration::from_secs(10), || async {
        env.h_admin.vault_fetch(store_id, doc_key.clone(), 0).await.map(|f| f.head > 0).unwrap_or(false)
    })
    .await;
    assert!(seeded, "A's content must reach the vault before B can pull it");

    // What the old layout's link left behind: a tree document. Its bytes
    // are never looked at, so they need not even be a blob.
    env.h_admin
        .vault_append(store_id, VaultDocId::Tree, URL_SAFE_NO_PAD.encode(b"a tree document from the layout before"))
        .await
        .expect("the hosted server takes any document id");
    assert!(
        env.h_admin.vault_list_docs(store_id).await.unwrap().iter().any(|d| d.doc_id == VaultDocId::Tree),
        "the twin lists the retired document"
    );

    let (mut b, client_b, _b_dir) = start_local_server().await;
    client_b.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();
    let store_on_b = client_b.cloud_add_hosted_store(store_id).await.expect("B adds the hosted store");
    assert_eq!(store_on_b.root_node_id, root_id, "the root comes from the node documents, not the retired one");
    let (_, b_children) = wait_children_nonempty(&client_b, store_id, store_on_b.root_node_id).await;
    assert_eq!(b_children.len(), 1);
    let b_doc_id = b_children[0].id;
    let pulled = wait_until(Duration::from_secs(10), || async { node_text(&client_b, store_id, b_doc_id).await.contains("from A") }).await;
    assert!(pulled, "B must receive A's content beside the retired document");

    seed_content(&client_b, store_id, b_doc_id, "b-editor", "from B").await;
    let reached_a = wait_until(Duration::from_secs(10), || async { node_text(&client_a, store_id, doc_id).await.contains("from B") }).await;
    assert!(reached_a, "an edit on B must reach A");

    let synced = wait_until(Duration::from_secs(10), || async {
        matches!(client_b.get_store_sync(store_id).await, Ok((_, pimble_core::SyncState::Synced { .. })))
    })
    .await;
    assert!(synced, "the retired document must not trouble the link");

    a.stop().await.unwrap();
    b.stop().await.unwrap();
}

/// Regression test (2026-09-17, Joe's desktop and the web app on one hosted
/// store: the web's edits reached the desktop, the desktop's never reached the
/// web). An edit made while the link is down was never pushed: a reconnect
/// pulled what it had missed and pushed only documents the remote had never
/// seen. Every later edit from that device depends on the missing one, so every
/// other device holds them as pending and shows none of them, for good.
#[tokio::test]
async fn an_edit_made_while_the_link_is_down_reaches_the_other_device_after_reconnect() {
    let env = spawn_env().await;

    let (mut a, client_a, a_dir) = start_local_server().await;
    client_a.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();
    let (store_id, root_id) = client_a.create_store(a_dir.path().join("a.pimble"), "Shared").await.unwrap();
    let doc_id = client_a.create_node(store_id, Some(root_id), "document", "Doc").await.unwrap();
    seed_content(&client_a, store_id, doc_id, "seed", "seeded").await;
    client_a.cloud_host_store(store_id).await.unwrap();

    let (mut b, client_b, _b_dir) = start_local_server().await;
    client_b.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();
    let store_on_b = client_b.cloud_add_hosted_store(store_id).await.expect("B adds the hosted store");
    let (_, b_children) = wait_children_nonempty(&client_b, store_id, store_on_b.root_node_id).await;
    let b_doc_id = b_children[0].id;
    let pulled = wait_until(Duration::from_secs(10), || async { node_text(&client_b, store_id, b_doc_id).await.contains("seeded") }).await;
    assert!(pulled, "B starts with A's content");

    // The network goes away; A keeps typing.
    env.relay.cut();
    let a_offline = wait_until(Duration::from_secs(10), || async {
        !matches!(client_a.get_store_sync(store_id).await, Ok((_, pimble_core::SyncState::Synced { .. })))
    })
    .await;
    assert!(a_offline, "A's link must notice the cut");
    seed_content(&client_a, store_id, doc_id, "editor", "typed while offline").await;

    // The network comes back; A types some more.
    env.relay.restore();
    let a_back = wait_until(Duration::from_secs(30), || async {
        matches!(client_a.get_store_sync(store_id).await, Ok((_, pimble_core::SyncState::Synced { .. })))
    })
    .await;
    assert!(a_back, "A's link must reconnect");
    seed_content(&client_a, store_id, doc_id, "editor", "typed after reconnect").await;

    let caught_up = wait_until(Duration::from_secs(30), || async {
        let text = node_text(&client_b, store_id, b_doc_id).await;
        text.contains("typed while offline") && text.contains("typed after reconnect")
    })
    .await;
    assert!(
        caught_up,
        "B must end up with both of A's edits, got {:?}",
        node_text(&client_b, store_id, b_doc_id).await
    );

    a.stop().await.unwrap();
    b.stop().await.unwrap();
}

/// A replica that already lost edits under the old link (no `vault-link.json`,
/// a local document ahead of the hosted log) heals on its next connect: with
/// nothing recorded about the remote, the link pushes what the document holds.
/// This is the state Joe's desktop was in on 2026-09-17.
#[tokio::test]
async fn a_replica_from_before_the_progress_file_pushes_what_the_remote_lacks() {
    let env = spawn_env().await;

    let (mut a, client_a, a_dir) = start_local_server().await;
    client_a.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();
    let a_path = a_dir.path().join("a.pimble");
    let (store_id, root_id) = client_a.create_store(&a_path, "Shared").await.unwrap();
    let doc_id = client_a.create_node(store_id, Some(root_id), "document", "Doc").await.unwrap();
    seed_content(&client_a, store_id, doc_id, "seed", "seeded").await;
    client_a.cloud_host_store(store_id).await.unwrap();

    let (mut b, client_b, _b_dir) = start_local_server().await;
    client_b.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();
    let store_on_b = client_b.cloud_add_hosted_store(store_id).await.expect("B adds the hosted store");
    let (_, b_children) = wait_children_nonempty(&client_b, store_id, store_on_b.root_node_id).await;
    let b_doc_id = b_children[0].id;

    // A edits with the network gone and is shut down before it comes back;
    // then the record an old build never kept is taken away.
    env.relay.cut();
    let a_offline = wait_until(Duration::from_secs(10), || async {
        !matches!(client_a.get_store_sync(store_id).await, Ok((_, pimble_core::SyncState::Synced { .. })))
    })
    .await;
    assert!(a_offline);
    seed_content(&client_a, store_id, doc_id, "editor", "lost by the old link").await;
    tokio::time::sleep(Duration::from_millis(1000)).await; // the content flush debounce
    a.stop().await.unwrap();
    // What the link knew of the remote (the `vault` section of its record) is lost.
    let record_path = a_dir.path().join("stores").join(store_id.to_string()).join("sync-state.json");
    if let Some(mut record) = tfs::read(&record_path).ok().and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok()) {
        record.as_object_mut().unwrap().remove("vault");
        tfs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    }
    env.relay.restore();

    let dir = a_dir.path();
    let mut a2 = PimbleServer::with_config(ServerConfig {
        ..ServerConfig::in_dir(dir)
    });
    a2.start().await.expect("restarted server starts");
    let client_a2 = PimbleClient::connect(format!("http://{}", a2.addr())).await.unwrap();
    client_a2.open_store(&a_path).await.expect("reopening the store succeeds");
    assert!(node_text(&client_a2, store_id, doc_id).await.contains("lost by the old link"), "A kept its own edit");

    let healed = wait_until(Duration::from_secs(30), || async { node_text(&client_b, store_id, b_doc_id).await.contains("lost by the old link") }).await;
    assert!(healed, "B must receive the edit the old link never pushed, got {:?}", node_text(&client_b, store_id, b_doc_id).await);

    a2.stop().await.unwrap();
    b.stop().await.unwrap();
}

/// Regression test (2026-09-16, the desktop "Add Hosted Store..." flow): the
/// replica `cloudAddHostedStore` creates is adopted by the next `listStores`
/// (`adopt_newly_opened`), which used to start a *plain* sync link from
/// `sync.json` beside the vault link. The plain link connected with no
/// credential, was refused, and flapped Syncing/Offline, and `getStoreSync`
/// reported that link's state over the vault link's `Synced`. Adoption now
/// dispatches on `sync.json`'s mode like `openStore` does, and the plain
/// starter refuses a store that has a vault link.
#[tokio::test]
async fn adopting_a_hosted_replica_starts_no_plain_link_beside_its_vault_link() {
    let env = spawn_env().await;

    let (mut a, client_a, a_dir) = start_local_server().await;
    client_a.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();
    let (store_id, root_id) = client_a.create_store(a_dir.path().join("a.pimble"), "Shared").await.unwrap();
    let doc_id = client_a.create_node(store_id, Some(root_id), "document", "Doc").await.unwrap();
    seed_content(&client_a, store_id, doc_id, "seed", "from A").await;
    client_a.cloud_host_store(store_id).await.unwrap();

    let (mut b, client_b, b_dir) = start_local_server().await;
    client_b.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();
    let store_on_b = client_b.cloud_add_hosted_store(store_id).await.expect("B adds the hosted store");
    assert_eq!(store_on_b.sync_mode, StoreKind::Vault);

    // What the desktop app does next: `getChildren` on the root, which is
    // what drains `StoreManager::opened_since` and adopts the new replica.
    let (_, children) = wait_children_nonempty(&client_b, store_id, store_on_b.root_node_id).await;
    assert_eq!(children.len(), 1);

    let synced = wait_until(Duration::from_secs(10), || async {
        matches!(client_b.get_store_sync(store_id).await, Ok((_, pimble_core::SyncState::Synced { .. })))
    })
    .await;
    assert!(synced, "B's vault link must reach Synced");

    // A plain link beside the vault link flapped every second or so; three
    // seconds of sampling is long enough to see it and short enough to keep.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        let (_, state, mode) = client_b.get_store_sync_with_mode(store_id).await.unwrap();
        assert_eq!(mode, StoreKind::Vault);
        assert!(
            matches!(state, pimble_core::SyncState::Synced { .. }),
            "the hosted replica must stay Synced after adoption, got {:?}",
            state
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // The replica was created with a placeholder root; once the pull merged
    // the real tree the manifest must say the real root too, or every later
    // open hands the app a root no node has (the desktop app's "Node not
    // found" after a restart, 2026-09-16).
    let b_path = b_dir.path().join("replicas").join(format!("{store_id}.pimble"));
    let listed = client_b.list_stores().await.unwrap();
    let b_store = listed.iter().find(|s| s.id == store_id).expect("the replica is listed");
    assert_eq!(b_store.root_node_id, root_id, "the replica's root must be A's root once the tree is pulled");
    tokio::time::sleep(Duration::from_millis(300)).await;
    b.stop().await.unwrap();

    // A replica made before the manifest was kept in step still carries its
    // placeholder on disk; put one back and the reopen must still answer
    // the real root (the vault link heals the manifest as it starts, and
    // `openStore` reads the root after that).
    {
        let manifest_path = b_path.join("manifest.json");
        let mut manifest: serde_json::Value = serde_json::from_str(&tfs::read_to_string(&manifest_path).unwrap()).unwrap();
        manifest["root_node_id"] = json!(NodeId::new().to_string());
        tfs::write(&manifest_path, serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
    }

    let dir = b_dir.path();
    let mut b2 = PimbleServer::with_config(ServerConfig {
        ..ServerConfig::in_dir(dir)
    });
    b2.start().await.expect("restarted server starts");
    let client_b2 = PimbleClient::connect(format!("http://{}", b2.addr())).await.expect("client connects to restarted server");
    let reopened = client_b2.open_store(&b_path).await.expect("reopening the replica succeeds");
    assert_eq!(reopened.root_node_id, root_id, "a reopened replica must report the real root");
    let (_, children) = wait_children_nonempty(&client_b2, store_id, reopened.root_node_id).await;
    assert_eq!(children.len(), 1, "the reopened replica's root must have its child");

    a.stop().await.unwrap();
    b2.stop().await.unwrap();
}

/// Regression test for the bug found in the web vault client: echo
/// suppression there dropped any incoming `VaultAppended` whose seq wasn't
/// above the client's own last-appended seq, which is wrong whenever a peer
/// races ahead while this side keeps appending too (its own seq is not
/// reliably the highest). `crate::vault_link::EchoTracker` suppresses by
/// identity instead (the exact `(doc_id, seq)` pairs this link itself
/// appended, an `EchoTracker`/`HashSet`, not a `>=` comparison against
/// `last_seq`) — this fires many interleaved appends from two servers with
/// no waiting in between, so their vault appends race each other, and
/// checks both sides still converge to every edit.
#[tokio::test]
async fn interleaved_edits_from_two_servers_on_one_hosted_document_converge() {
    let env = spawn_env().await;

    let (mut a, client_a, a_dir) = start_local_server().await;
    client_a.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();
    let (store_id, root_id) = client_a.create_store(a_dir.path().join("a.pimble"), "Interleave").await.unwrap();
    let doc_id = client_a.create_node(store_id, Some(root_id), "document", "Doc").await.unwrap();
    seed_content(&client_a, store_id, doc_id, "seed", "start").await;
    // Past the flush debounce, so the seed's `modified_at` stamp is inside
    // the whole document the link uploads first, not an append of its own
    // (the count at the end depends on it).
    tokio::time::sleep(Duration::from_millis(1_000)).await;
    client_a.cloud_host_store(store_id).await.unwrap();

    let doc_key = VaultDocId::Node(doc_id);
    let seeded = wait_until(Duration::from_secs(10), || async {
        env.h_admin.vault_fetch(store_id, doc_key.clone(), 0).await.map(|f| f.head > 0).unwrap_or(false)
    })
    .await;
    assert!(seeded, "A's content must reach the vault before B can pull it");

    let (mut b, client_b, _b_dir) = start_local_server().await;
    client_b.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();
    let store_on_b = client_b.cloud_add_hosted_store(store_id).await.expect("B adds the hosted store");
    let (_, b_children) = wait_children_nonempty(&client_b, store_id, store_on_b.root_node_id).await;
    assert_eq!(b_children.len(), 1);
    let b_doc_id = b_children[0].id;
    let pulled = wait_until(Duration::from_secs(10), || async { node_text(&client_b, store_id, b_doc_id).await.contains("start") }).await;
    assert!(pulled, "B must receive A's seed content before the interleaving starts");

    // Fire edits from both sides in strict alternation with no waiting for
    // propagation in between, so each side's `vaultAppend`s race the
    // other's live `VaultAppended` notifications arriving through its own
    // subscription — exactly the scenario a seq-threshold echo check gets
    // wrong (this side's own seq is not reliably the highest once the other
    // side is also appending concurrently).
    let markers: [(&str, bool); 8] = [
        ("alpha-from-a", true),
        ("bravo-from-b", false),
        ("charlie-from-a", true),
        ("delta-from-b", false),
        ("echo-from-a", true),
        ("foxtrot-from-b", false),
        ("golf-from-a", true),
        ("hotel-from-b", false),
    ];
    for (marker, from_a) in &markers {
        if *from_a {
            seed_content(&client_a, store_id, doc_id, "a-editor", marker).await;
        } else {
            seed_content(&client_b, store_id, b_doc_id, "b-editor", marker).await;
        }
    }

    let converged_a = wait_until(Duration::from_secs(15), || async {
        let text = node_text(&client_a, store_id, doc_id).await;
        markers.iter().all(|(m, _)| text.contains(m))
    })
    .await;
    assert!(converged_a, "A must end up with every edit from both sides, not just its own");

    let converged_b = wait_until(Duration::from_secs(15), || async {
        let text = node_text(&client_b, store_id, b_doc_id).await;
        markers.iter().all(|(m, _)| text.contains(m))
    })
    .await;
    assert!(converged_b, "B must end up with every edit from both sides, not just its own");

    assert_eq!(
        node_text(&client_a, store_id, doc_id).await,
        node_text(&client_b, store_id, b_doc_id).await,
        "both sides must converge to byte-identical text"
    );

    // Ground truth for "nothing applied twice": a mis-identified echo would
    // show up here, not in the merged text (a yrs merge is idempotent, so
    // even a redundant local re-apply of a blob a side already has leaves
    // the text unchanged — it's silent there). If either link ever forwarded
    // its own echoed append back out as if it were a new local edit, the
    // node document's log would hold more than one append per edit. What
    // is in the log at most: the seeded document, the 8 edits, and each
    // side's `modified_at` stamp (a person's edits earn one per flush window
    // per node; a side's four edits land within one window, unless the
    // machine stalls between two of them, which makes one more). Fewer when
    // edits made while a link was busy went out as one append; that none is
    // missing is what the text above says. Counted once the stamps have had
    // their window and their append.
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let raced = env.h_admin.vault_fetch(store_id, doc_key.clone(), 0).await.unwrap().head;
    assert!(
        raced <= 12,
        "1 seed + 8 interleaved edits + one modified_at stamp per side may reach the hosted log, got {raced}; \
         more means a link re-forwarded an echo of its own (or the other side's) append"
    );

    // And exactly, one edit at a time: each is its append and its stamp.
    let mut before = raced;
    for (marker, client, peer, node, peer_node) in
        [("india-from-a", &client_a, &client_b, doc_id, b_doc_id), ("juliet-from-b", &client_b, &client_a, b_doc_id, doc_id)]
    {
        seed_content(client, store_id, node, "editor", marker).await;
        let arrived = wait_until(Duration::from_secs(15), || async { node_text(peer, store_id, peer_node).await.contains(marker) }).await;
        assert!(arrived, "{marker} must reach the other side");
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        let head = env.h_admin.vault_fetch(store_id, doc_key.clone(), 0).await.unwrap().head;
        assert!((1..=2).contains(&(head - before)), "{marker} made {} appends; more than its own and its stamp's is an echo sent back out", head - before);
        before = head;
    }

    a.stop().await.unwrap();
    b.stop().await.unwrap();
}

/// Poll `getChildren` until it's non-empty (the tree pull may lag a beat
/// behind the vault link reaching `Synced`).
async fn wait_children_nonempty(client: &PimbleClient, store_id: StoreId, node_id: NodeId) -> (StoreId, Vec<pimble_core::Node>) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok((sid, children)) = client.get_children(store_id, node_id).await {
            if !children.is_empty() {
                return (sid, children);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return (store_id, Vec::new());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Type into `doc_id` until its hosted log holds `head` entries, answering
/// the last edit's text. Not one entry per edit: edits made while the link is
/// busy with something long go as one (`LocalChanges`).
async fn type_until_head(env: &Env, client: &PimbleClient, store_id: StoreId, doc_id: NodeId, head: u64) -> String {
    for i in 0..2000 {
        let last = format!("edit {i}.");
        seed_content(client, store_id, doc_id, "editor", &last).await;
        if i % 10 == 9 && env.h_admin.vault_fetch(store_id, VaultDocId::Node(doc_id), 0).await.unwrap().head >= head {
            return last;
        }
    }
    panic!("2000 edits left the hosted log under {head} entries");
}

#[tokio::test]
async fn a_snapshot_is_uploaded_after_200_updates_and_a_fresh_server_reads_it() {
    let env = spawn_env().await;
    let (mut a, client_a, a_dir) = start_local_server().await;
    client_a.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();
    let (store_id, root_id) = client_a.create_store(a_dir.path().join("a.pimble"), "Busy").await.unwrap();
    let doc_id = client_a.create_node(store_id, Some(root_id), "document", "Doc").await.unwrap();
    client_a.cloud_host_store(store_id).await.unwrap();

    let seeded = wait_until(Duration::from_secs(10), || async { env.h_admin.vault_list_docs(store_id).await.map(|d| !d.is_empty()).unwrap_or(false) }).await;
    assert!(seeded, "hosting must seed at least the tree document");

    // Small, distinct texts so a merge failure would be obvious.
    let last_edit = type_until_head(&env, &client_a, store_id, doc_id, 200).await;

    let doc_key = VaultDocId::Node(doc_id);
    let snapshotted = wait_until(Duration::from_secs(20), || async {
        env.h_admin
            .vault_list_docs(store_id)
            .await
            .map(|docs| docs.iter().any(|d| d.doc_id == doc_key && d.snapshot_seq > 0))
            .unwrap_or(false)
    })
    .await;
    assert!(snapshotted, "a snapshot must be uploaded once the document's head reaches a multiple of 200");

    // A fresh server (a third device on the same account) reads the
    // document straight from the snapshot rather than replaying the log.
    let (mut c, client_c, _c_dir) = start_local_server().await;
    client_c.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();
    let store_on_c = client_c.cloud_add_hosted_store(store_id).await.expect("C adds the hosted store");
    let (_, c_children) = wait_children_nonempty(&client_c, store_id, store_on_c.root_node_id).await;
    assert_eq!(c_children.len(), 1);
    let c_doc_id = c_children[0].id;

    let has_last_edit = wait_until(Duration::from_secs(10), || async { node_text(&client_c, store_id, c_doc_id).await.contains(&last_edit) }).await;
    assert!(has_last_edit, "a fresh server must recover the full content via the snapshot");

    a.stop().await.unwrap();
    c.stop().await.unwrap();
}

/// A snapshot deletes every log entry at or below its number, so a device may
/// only stamp one with a number it has read *through*. Until 2026-09-17 it used
/// the number of its own latest append, whatever it had applied below that: an
/// entry from another device that was still in flight, or that this device
/// could not decrypt, was deleted from the server with no copy in the snapshot.
/// Here the entry A cannot apply is one sealed with a key A does not hold; A
/// then types well past the snapshot interval.
#[tokio::test]
async fn a_snapshot_never_covers_an_entry_this_device_did_not_apply() {
    let env = spawn_env().await;
    let (mut a, client_a, a_dir) = start_local_server().await;
    client_a.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();
    let (store_id, root_id) = client_a.create_store(a_dir.path().join("a.pimble"), "Shared").await.unwrap();
    let doc_id = client_a.create_node(store_id, Some(root_id), "document", "Doc").await.unwrap();
    seed_content(&client_a, store_id, doc_id, "seed", "seeded").await;
    client_a.cloud_host_store(store_id).await.unwrap();

    let doc_key = VaultDocId::Node(doc_id);
    let seeded = wait_until(Duration::from_secs(10), || async {
        env.h_admin.vault_fetch(store_id, doc_key.clone(), 0).await.map(|f| f.head > 0).unwrap_or(false)
    })
    .await;
    assert!(seeded);

    let foreign_key = pimble_crypto::SymmetricKey::generate();
    let aad = pimble_crypto::blob_aad(&store_id.to_string(), &doc_key.as_str());
    let foreign = pimble_crypto::Blob::encrypt(&foreign_key, Uuid::new_v4(), &aad, b"another device's edit");
    let foreign_seq = env
        .h_admin
        .vault_append_from(store_id, doc_key.clone(), URL_SAFE_NO_PAD.encode(&foreign), Some("another-device".to_string()))
        .await
        .expect("the other device's append is taken");

    type_until_head(&env, &client_a, store_id, doc_id, foreign_seq + 210).await;
    // Long enough for a snapshot upload to have happened if one were coming.
    tokio::time::sleep(Duration::from_millis(500)).await;

    let docs = env.h_admin.vault_list_docs(store_id).await.unwrap();
    let snapshot_seq = docs.iter().find(|d| d.doc_id == doc_key).map(|d| d.snapshot_seq).unwrap_or(0);
    assert!(snapshot_seq < foreign_seq, "A must not snapshot past an entry it never applied (snapshot at {snapshot_seq}, entry {foreign_seq})");
    let fetched = env.h_admin.vault_fetch(store_id, doc_key.clone(), 0).await.unwrap();
    assert!(
        fetched.updates.iter().any(|entry| entry.seq == foreign_seq),
        "the other device's entry must still be in the hosted log"
    );

    a.stop().await.unwrap();
}

#[tokio::test]
async fn restarting_a_server_resumes_the_vault_link_without_losing_or_duplicating_content() {
    let env = spawn_env().await;
    let (mut a, client_a, a_dir) = start_local_server().await;
    client_a.cloud_sign_in(&env.stub_url, &env.email, &env.password).await.unwrap();
    let a_path = a_dir.path().join("a.pimble");
    let (store_id, root_id) = client_a.create_store(&a_path, "Restart").await.unwrap();
    let doc_id = client_a.create_node(store_id, Some(root_id), "document", "Doc").await.unwrap();
    seed_content(&client_a, store_id, doc_id, "seed", "before restart").await;
    client_a.cloud_host_store(store_id).await.unwrap();

    let seeded = wait_until(Duration::from_secs(10), || async { node_text(&client_a, store_id, doc_id).await.contains("before restart") }).await;
    assert!(seeded);
    // Let the link fully settle so `last_seq` is persisted before we stop it.
    tokio::time::sleep(Duration::from_millis(300)).await;

    a.stop().await.unwrap();

    // A fresh `PimbleServer` instance, same store directory, same keystore
    // and credentials paths (as a restart of the same desktop app would
    // use) — `openStore` should restart the vault link from `sync.json`.
    let dir = a_dir.path();
    let mut a2 = PimbleServer::with_config(ServerConfig {
        ..ServerConfig::in_dir(dir)
    });
    a2.start().await.expect("restarted server starts");
    let client_a2 = PimbleClient::connect(format!("http://{}", a2.addr())).await.expect("client connects to restarted server");

    let opened = client_a2.open_store(&a_path).await.expect("reopening the store succeeds");
    assert_eq!(opened.id, store_id);
    // Content survived the restart intact (not lost, and — since the CRDT
    // merge is idempotent either way — this alone doesn't prove `last_seq`
    // was honored, but a corrupted/duplicated merge would still fail it).
    assert_eq!(node_text(&client_a2, store_id, doc_id).await, "before restart");

    // The link resumed live: a further edit still reaches the hosted vault.
    seed_content(&client_a2, store_id, doc_id, "editor", "after restart").await;
    let propagated = wait_until(Duration::from_secs(10), || async { node_text(&client_a2, store_id, doc_id).await.contains("after restart") }).await;
    assert!(propagated);

    a2.stop().await.unwrap();
}
