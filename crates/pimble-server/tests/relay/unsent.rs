//! What a member of a relayed store made that had not gone out when their
//! app ended (`tests/share/unsent.rs` for a hosted one).

use super::*;

use pimble_server::faults::LinkFaults;

async fn start(dir: &Path, faults: &Arc<LinkFaults>) -> (PimbleServer, PimbleClient) {
    let mut server = PimbleServer::with_config(ServerConfig { link_faults: Some(Arc::clone(faults)), ..device_config(dir) });
    server.start().await.expect("a device starts");
    let client = PimbleClient::connect(format!("http://{}", server.addr())).await.expect("a client connects");
    (server, client)
}

#[tokio::test]
async fn notes_a_relayed_member_made_and_had_not_sent_reach_the_owner_after_a_crash() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = relayed_fixture(&env, &alice, a_dir.path()).await;
    let (store_id, shared) = (fx.store_id, fx.shared);
    share_with(&alice, &fx, &[(BOB, MemberRole::Editor)]).await;

    let b_dir = tempfile::tempdir().unwrap();
    let faults = Arc::new(LinkFaults::new());
    let (mut b, bob) = start(b_dir.path(), &faults).await;
    env.sign_in(&bob, BOB).await;
    bob.cloud_add_hosted_store(store_id).await.unwrap();
    assert!(wait_until(SETTLE_DEADLINE, || async { node_text(&bob, store_id, fx.inside).await.contains("socks and a map") }).await);
    assert!(wait_until(SETTLE_DEADLINE, || async { matches!(link_state(&bob, store_id).await, SyncState::Synced { .. }) }).await);

    faults.hold_appends(true);
    let mut made = Vec::new();
    let mut parent = shared;
    for depth in 0..6 {
        let folder = bob.create_node(store_id, Some(parent), "folder", format!("Folder {depth}")).await.unwrap();
        let note = bob.create_node(store_id, Some(folder), "document", format!("Note {depth}")).await.unwrap();
        write_text(&bob, store_id, note, "bob", &format!("words of note {depth}")).await;
        made.push((parent, folder, note, depth));
        parent = folder;
    }
    // Longer than the server takes to write an edited document to its file.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(alice.get_node(store_id, made[0].1).await.is_err(), "none of it was sent");

    let disk = device_disk::directory_as_of_now(b_dir.path());
    b.stop().await.unwrap();
    let (mut b, bob) = start(disk.path(), &Arc::new(LinkFaults::new())).await;
    bob.open_store(disk.path().join("replicas").join(format!("{store_id}.pimble"))).await.unwrap();
    let arrived = wait_until(SETTLE_DEADLINE, || async {
        for (parent, folder, note, depth) in &made {
            if !child_ids(&alice, store_id, *parent).await.contains(folder)
                || !child_ids(&alice, store_id, *folder).await.contains(note)
                || !node_text(&alice, store_id, *note).await.contains(&format!("words of note {depth}"))
            {
                return false;
            }
        }
        true
    })
    .await;
    assert!(arrived, "the owner has every note the member made");

    a.stop().await.unwrap();
    b.stop().await.unwrap();
}
