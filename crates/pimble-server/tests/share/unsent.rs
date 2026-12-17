//! What a member made that had not gone out when their app ended: the next
//! start sends it, and sends nothing that is no longer theirs to send.

use super::*;

use common::device_disk::*;
use pimble_server::faults::LinkFaults;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Bob's device, its link's faults in the test's hand.
struct Member {
    dir: tempfile::TempDir,
    browser: Option<Browser>,
    faults: Arc<LinkFaults>,
    server: PimbleServer,
    client: PimbleClient,
}

/// How a process ends.
#[derive(Clone, Copy)]
enum End {
    /// The app quits: the server stops, and writes what it holds.
    Stop,
    /// Killed: only what the disk had already is there afterwards.
    Crash,
}

async fn start(dir: &Path, browser: Option<&Browser>, faults: &Arc<LinkFaults>) -> (PimbleServer, PimbleClient) {
    let config = ServerConfig { vault_reports: true, link_faults: Some(Arc::clone(faults)), ..device_config(dir) };
    if let Some(browser) = browser {
        return start_browser(browser, config).await;
    }
    let mut server = PimbleServer::with_config(config);
    server.start().await.expect("a device starts");
    let client = PimbleClient::connect(format!("http://{}", server.addr())).await.expect("a client connects");
    (server, client)
}

impl Member {
    async fn new(env: &Env, fx: &Fixture, browser: Option<Browser>) -> Member {
        let dir = tempfile::tempdir().unwrap();
        let faults = Arc::new(LinkFaults::new());
        let (server, client) = start(dir.path(), browser.as_ref(), &faults).await;
        env.sign_in(&client, BOB).await;
        client.cloud_add_hosted_store(fx.store_id).await.unwrap();
        let member = Member { dir, browser, faults, server, client };
        assert!(wait_until(Duration::from_secs(20), || async { node_text(&member.client, fx.store_id, fx.inside).await.contains("socks and a map") }).await);
        member.synced(fx.store_id).await;
        member
    }

    async fn synced(&self, store_id: pimble_core::StoreId) {
        assert!(wait_until(Duration::from_secs(30), || async { matches!(self.client.get_store_sync(store_id).await, Ok((_, SyncState::Synced { .. }))) }).await, "the member's link is up");
    }

    fn store_path(&self, store_id: pimble_core::StoreId) -> PathBuf {
        match self.browser {
            Some(_) => Browser::store_path(store_id),
            None => self.dir.path().join("replicas").join(format!("{store_id}.pimble")),
        }
    }

    /// End the process as `end` says and start it again, with nothing
    /// holding its appends.
    async fn end_and_start(mut self, end: End, store_id: pimble_core::StoreId) -> Member {
        match (end, self.browser.as_mut()) {
            (End::Stop, _) => self.server.stop().await.unwrap(),
            (End::Crash, Some(browser)) => {
                let disk = browser.disk_as_of_now().await;
                self.server.stop().await.unwrap();
                browser.raw = disk;
            }
            (End::Crash, None) => {
                let disk = directory_as_of_now(self.dir.path());
                self.server.stop().await.unwrap();
                self.dir = disk;
            }
        }
        let faults = Arc::new(LinkFaults::new());
        let (server, client) = start(self.dir.path(), self.browser.as_ref(), &faults).await;
        let member = Member { dir: self.dir, browser: self.browser, faults, server, client };
        member.client.open_store(member.store_path(store_id)).await.expect("the replica opens again");
        member
    }
}

/// Alice's hosted store with "Holiday" shared to Bob as an editor.
async fn shared_with_bob(env: &Env, alice: &PimbleClient, dir: &Path) -> Fixture {
    let fx = hosted_fixture(env, alice, dir).await;
    alice.cloud_share_node(fx.store_id, fx.shared, "Holiday Plans").await.unwrap();
    alice.cloud_share_invite(fx.store_id, fx.shared, BOB.0, MemberRole::Editor).await.unwrap();
    fx
}

/// Longer than the server takes to write an edited document to its file.
const WRITTEN: Duration = Duration::from_secs(2);

/// Notes made while connected and not sent yet, folders within folders, and
/// a deleted one among them, reach the owner after the process ended.
async fn unsent_notes_reach_the_owner(end: End, browser: Option<Browser>) {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = shared_with_bob(&env, &alice, a_dir.path()).await;
    let (store_id, shared) = (fx.store_id, fx.shared);
    let bob = Member::new(&env, &fx, browser).await;

    bob.faults.hold_appends(true);
    let mut made = Vec::new();
    let mut parent = shared;
    for depth in 0..6 {
        let folder = bob.client.create_node(store_id, Some(parent), "folder", format!("Folder {depth}")).await.unwrap();
        let note = bob.client.create_node(store_id, Some(folder), "document", format!("Note {depth}")).await.unwrap();
        seed_content(&bob.client, store_id, note, "bob", &format!("words of note {depth}")).await;
        made.push((parent, folder, note, depth));
        parent = folder;
    }
    let dropped = bob.client.create_node(store_id, Some(shared), "document", "Made and deleted").await.unwrap();
    bob.client.delete_node(store_id, dropped).await.unwrap();
    // Deleted just before the end, long since sent.
    bob.client.delete_node(store_id, fx.leaf).await.unwrap();
    tokio::time::sleep(WRITTEN).await;
    assert!(matches!(bob.client.get_store_sync(store_id).await, Ok((_, SyncState::Synced { .. }))), "connected all along");
    for (_, folder, note, _) in &made {
        assert_eq!((env.head_on_h(store_id, *folder).await, env.head_on_h(store_id, *note).await), (0, 0), "none of it was sent");
    }

    let mut bob = bob.end_and_start(end, store_id).await;
    let arrived = wait_until(Duration::from_secs(30), || async {
        for (parent, folder, note, depth) in &made {
            if !child_ids(&alice, store_id, *parent).await.contains(folder)
                || !child_ids(&alice, store_id, *folder).await.contains(note)
                || !node_text(&alice, store_id, *note).await.contains(&format!("words of note {depth}"))
            {
                return false;
            }
        }
        !child_ids(&alice, store_id, fx.deeper).await.contains(&fx.leaf)
    })
    .await;
    let mut missing = Vec::new();
    for (_, folder, note, depth) in &made {
        for (what, id) in [("folder", folder), ("note", note)] {
            if alice.get_node(store_id, *id).await.is_err() {
                missing.push(format!("{what} {depth}"));
            }
        }
    }
    assert!(arrived, "the owner has every note the member made, and the deletion; missing: {missing:?}");
    assert!(!child_ids(&alice, store_id, shared).await.contains(&dropped), "what was deleted before it was sent does not appear");
    let answer = bob.client.get_store_sync_response(store_id).await.unwrap();
    assert!(answer.waiting.is_empty(), "nothing waits: {:?}", answer.waiting);

    bob.server.stop().await.unwrap();
    a.stop().await.unwrap();
}

#[tokio::test]
async fn notes_a_member_made_and_had_not_sent_reach_the_owner_after_a_quit() {
    unsent_notes_reach_the_owner(End::Stop, None).await;
}

#[tokio::test]
async fn notes_a_member_made_and_had_not_sent_reach_the_owner_after_a_crash() {
    unsent_notes_reach_the_owner(End::Crash, None).await;
}

/// A browser's tab can be closed at any time.
#[tokio::test]
async fn notes_a_member_made_in_a_browser_and_had_not_sent_reach_the_owner_after_the_tab_closed() {
    unsent_notes_reach_the_owner(End::Crash, Some(Browser::new("bobs-browser".to_string()))).await;
}

/// The `custom` key a delete-only edit takes away.
const MARK: &str = "unsent-mark";

async fn marked(client: &PimbleClient, store_id: pimble_core::StoreId, node: NodeId) -> bool {
    client.get_node(store_id, node).await.is_ok_and(|n| n.metadata.custom.contains_key(MARK))
}

/// A deletion within a document moves no clock, so a state vector does not
/// show it is owed: made just before the end, it still reaches the owner.
#[tokio::test]
async fn text_a_member_took_out_just_before_the_end_goes_out_at_the_next_start() {
    for end in [End::Stop, End::Crash] {
        let env = spawn_env().await;
        let (mut a, alice, a_dir) = start_local_server().await;
        let fx = shared_with_bob(&env, &alice, a_dir.path()).await;
        let store_id = fx.store_id;
        alice.edit_node(store_id, fx.leaf, "alice", |doc, now| doc.set_custom(MARK, &serde_json::json!(true), now)).await.unwrap();
        let bob = Member::new(&env, &fx, None).await;
        assert!(wait_until(Duration::from_secs(20), || marked(&bob.client, store_id, fx.leaf)).await);

        bob.faults.hold_appends(true);
        let before = NodeDoc::load(&bob.client.get_node(store_id, fx.leaf).await.unwrap().content).unwrap().state_vector();
        bob.client
            .edit_node(store_id, fx.leaf, "bob", |doc, _now| {
                use yrs::{Map, Out, Transact};
                let node = doc.ydoc().get_or_insert_map(pimble_crdt::ROOT_NODE);
                let mut txn = doc.ydoc().transact_mut();
                let Some(Out::YMap(custom)) = node.get(&txn, "custom") else { panic!("the node has a custom map") };
                custom.remove(&mut txn, MARK).expect("the mark was there");
                Ok(())
            })
            .await
            .unwrap();
        tokio::time::sleep(WRITTEN).await;
        let after = NodeDoc::load(&bob.client.get_node(store_id, fx.leaf).await.unwrap().content).unwrap().state_vector();
        assert_eq!(before, after, "only a deletion");
        assert!(marked(&alice, store_id, fx.leaf).await, "not sent yet");

        let mut bob = bob.end_and_start(end, store_id).await;
        assert!(wait_until(Duration::from_secs(30), || async { !marked(&alice, store_id, fx.leaf).await }).await, "the owner has the deletion");
        bob.server.stop().await.unwrap();
        a.stop().await.unwrap();
    }
}

/// A document the remote once held and no longer lists for this account (its
/// owner took it out of the share) is not offered, and nothing waits for it.
#[tokio::test]
async fn a_document_taken_out_of_the_share_is_not_offered_by_a_member() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = shared_with_bob(&env, &alice, a_dir.path()).await;
    let (store_id, shared) = (fx.store_id, fx.shared);
    let bob = Member::new(&env, &fx, None).await;
    // One the member pulled, and one the member made and sent.
    let sent = bob.client.create_node(store_id, Some(shared), "document", "Made and sent").await.unwrap();
    assert!(wait_until(Duration::from_secs(20), || async { alice.get_node(store_id, sent).await.is_ok() }).await);
    // The link's record of what it sent is on the disk (its five-second tick).
    let record = bob.dir.path().join("stores").join(store_id.to_string()).join("sync-state.json");
    let recorded = wait_until(Duration::from_secs(20), || async {
        tfs::read(&record).ok().and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok()).is_some_and(|r| !r["vault"]["pushed_sv"][sent.to_string()].is_null())
    })
    .await;
    assert!(recorded, "what was sent is on record");

    // The owner's device away, so that nothing publishes the scope again.
    a.stop().await.unwrap();
    let scope = env.scope_on_h(store_id, shared).await.expect("the share's scope");
    assert!(scope.contains(&sent) && scope.contains(&fx.leaf), "{scope:?}");
    let kept: Vec<NodeId> = scope.into_iter().filter(|id| *id != sent && *id != fx.leaf).collect();
    env.h_admin.set_scope(store_id, pimble_rpc::Scope { root: shared, doc_ids: kept }, false).await.unwrap();

    let mut bob = bob.end_and_start(End::Stop, store_id).await;
    bob.synced(store_id).await;
    let after = bob.client.create_node(store_id, Some(shared), "document", "Made afterwards").await.unwrap();
    assert!(wait_until(Duration::from_secs(30), || async { env.head_on_h(store_id, after).await > 0 }).await, "the link is past its catch-up and sending");
    let diffed = bob.faults.diffs_encoded();
    assert!(!diffed.contains_key(&sent) && !diffed.contains_key(&fx.leaf), "neither is offered: {diffed:?}");
    let answer = bob.client.get_store_sync_response(store_id).await.unwrap();
    assert!(answer.waiting.is_empty(), "and neither waits: {:?}", answer.waiting);

    bob.server.stop().await.unwrap();
}

/// A note left in a share that ended, on a device that lost that share's key
/// since, cannot go out at all. It waits, and the replica's other share syncs.
#[tokio::test]
async fn a_note_with_no_key_to_go_out_under_holds_up_nothing_else() {
    let env = spawn_env().await;
    let (mut a, alice, a_dir) = start_local_server().await;
    let fx = shared_with_bob(&env, &alice, a_dir.path()).await;
    let (store_id, shared, ending) = (fx.store_id, fx.shared, fx.private);
    let bob = Member::new(&env, &fx, None).await;
    let first_keys: Vec<Uuid> = scope_keys_in(bob.dir.path(), store_id).into_iter().map(|(id, _)| id).collect();
    alice.cloud_share_node(store_id, ending, "Diary").await.unwrap();
    alice.cloud_share_invite(store_id, ending, BOB.0, MemberRole::Editor).await.unwrap();
    // Connecting again reads the new share.
    let bob = bob.end_and_start(End::Stop, store_id).await;
    assert!(wait_until(Duration::from_secs(30), || async { node_text(&bob.client, store_id, ending).await.contains("PRIVATE-DIARY-TEXT") }).await, "the second share arrives");
    bob.synced(store_id).await;

    bob.faults.hold_appends(true);
    let stuck = bob.client.create_node(store_id, Some(ending), "document", "Too late").await.unwrap();
    tokio::time::sleep(WRITTEN).await;
    alice.cloud_share_remove_member(store_id, ending, BOB.0).await.unwrap();
    // The device's keys lost but for the first share's, between two starts.
    let Member { dir, browser, faults, mut server, client } = bob;
    server.stop().await.unwrap();
    let path = dir.path().join("keys.json");
    let mut keys: serde_json::Value = serde_json::from_slice(&tfs::read(&path).unwrap()).unwrap();
    let held = keys["store_keys"].as_array_mut().unwrap();
    let before = held.len();
    held.retain(|entry| first_keys.iter().any(|id| entry["key_id"] == serde_json::json!(id.to_string())));
    assert!(!held.is_empty() && held.len() < before, "one share's key stays and the other's goes");
    tfs::write(&path, serde_json::to_vec(&keys).unwrap()).unwrap();

    let mut bob = Member { dir, browser, faults, server, client }.end_and_start(End::Stop, store_id).await;
    bob.synced(store_id).await;
    let after = bob.client.create_node(store_id, Some(shared), "document", "Made afterwards").await.unwrap();
    assert!(wait_until(Duration::from_secs(30), || async { alice.get_node(store_id, after).await.is_ok() }).await, "the other share goes on");
    let waiting = bob.client.get_store_sync_response(store_id).await.unwrap().waiting;
    assert!(waiting.iter().any(|w| w.node_id == stuck), "and the note is said to wait: {waiting:?}");
    assert_eq!(env.head_on_h(store_id, stuck).await, 0);

    bob.server.stop().await.unwrap();
    a.stop().await.unwrap();
}
