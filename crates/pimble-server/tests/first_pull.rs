//! A replica whose first pull is slower than the request that made it waits
//! for (ten seconds, `RpcHandler::first_sync`). The answer then comes before
//! the tree does, and it names the roots that are still on their way
//! (`Store::awaited_roots`): nobody asks for a node that is not here, and the
//! root's arrival is announced. Until 2026-12-17 the answer named the root as
//! if it were here, and the app showed "Node not found" for a share that
//! arrived a minute later.
//!
//! The network is cut before the first pull, so nothing can arrive before a
//! test lets it, and the device runs on a fast clock, so the ten seconds pass
//! in a fraction of one.

mod common;
use common::*;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use base64::Engine;
use jsonrpsee::core::client::Subscription;
use pimble_client::PimbleClient;
use pimble_core::{node_types, AuthMethod, MountRef, MountState, Node, NodeId, Place, RemoteEndpoint, Store, StoreId, SyncState};
use pimble_host::runtime::{BoxFuture, HeavyJob, Instant, RuntimeBackend, SleepFuture, Task, TokioRuntime};
use pimble_host::Runtime;
use pimble_rpc::{EditOperation, MemberRole, StoreChangeKind, StoreChangedNotification};
use pimble_server::{PimbleServer, ServerConfig};
use pimble_store::LocalStore;

/// tokio's runtime on a clock that can run fast.
#[derive(Debug, Clone)]
struct FastClock(Arc<Mutex<Pace>>);

/// The clock read `at` when the real one read `since`, and runs `times` as
/// fast from there.
#[derive(Debug, Clone, Copy)]
struct Pace {
    at: Instant,
    since: Instant,
    times: u32,
}

impl Pace {
    fn now(&self) -> Instant {
        self.at + TokioRuntime.now().duration_since(self.since) * self.times
    }
}

impl FastClock {
    fn running(times: u32) -> Self {
        let now = TokioRuntime.now();
        Self(Arc::new(Mutex::new(Pace { at: now, since: now, times })))
    }

    /// Carry on from here as fast as the real clock.
    fn real_time(&self) {
        let mut pace = self.0.lock().unwrap();
        *pace = Pace { at: pace.now(), since: TokioRuntime.now(), times: 1 };
    }
}

impl RuntimeBackend for FastClock {
    fn spawn(&self, task: BoxFuture<()>) -> Task {
        TokioRuntime.spawn(task)
    }

    fn spawn_heavy(&self, job: HeavyJob) {
        TokioRuntime.spawn_heavy(job)
    }

    fn sleep_until(&self, deadline: Instant) -> SleepFuture {
        let pace = self.0.clone();
        Box::pin(async move {
            loop {
                let left = {
                    let pace = pace.lock().unwrap();
                    deadline.duration_since(pace.now()) / pace.times
                };
                if left.is_zero() {
                    return;
                }
                // In short steps, so a change of pace is noticed.
                tokio::time::sleep(left.min(Duration::from_millis(20))).await;
            }
        })
    }

    fn now(&self) -> Instant {
        self.0.lock().unwrap().now()
    }

    fn wall(&self) -> SystemTime {
        TokioRuntime.wall()
    }
}

/// A device over `dir` on a clock running 25 times as fast.
async fn fast_device(dir: &Path) -> (PimbleServer, PimbleClient, FastClock) {
    let clock = FastClock::running(25);
    let mut server = PimbleServer::with_config(ServerConfig { runtime: Runtime::new(clock.clone()), ..device_config(dir) });
    server.start().await.expect("device starts");
    let client = PimbleClient::connect(format!("http://{}", server.addr())).await.expect("client connects");
    (server, client, clock)
}

/// What a client may ask for on the strength of an answer: every root it
/// names as shown is here.
async fn assert_shown_roots_are_here(client: &PimbleClient, store: &Store) {
    for root in store.shown_roots() {
        client.get_node(store.id, root).await.unwrap_or_else(|e| panic!("the answer shows root {root}, which is not here: {e}"));
    }
}

/// Wait on `changes` until the store says no root is on its way, asking only
/// when the link's state is announced, as the app does: an arrival nobody
/// announces is one nobody shows.
async fn hear_the_roots_arrive(client: &PimbleClient, changes: &mut Subscription<StoreChangedNotification>, store_id: StoreId) -> pimble_rpc::GetStoreSyncResponse {
    let deadline = tokio::time::Instant::now() + SETTLE_DEADLINE;
    loop {
        let heard = tokio::time::timeout_at(deadline, changes.next())
            .await
            .expect("the root's arrival is announced")
            .expect("the store's change subscription stays open")
            .expect("a store change notification");
        if matches!(heard.change_kind, StoreChangeKind::SyncStateChanged { .. }) {
            let sync = client.get_store_sync_response(store_id).await.expect("the store's sync state");
            if sync.awaited_roots.is_empty() {
                return sync;
            }
        }
    }
}

async fn share_with_bob(alice: &PimbleClient, env: &Env, store_id: StoreId, root: NodeId, name: &str) {
    alice.cloud_share_node(store_id, root, name).await.expect("sharing a folder");
    alice.cloud_share_invite(store_id, root, BOB.0, MemberRole::Editor).await.expect("inviting Bob");
    let handed = wait_until(SETTLE_DEADLINE, || async { env.has_share_key(store_id, root, BOB.0) && env.scope_on_h(store_id, root).await.is_some() }).await;
    assert!(handed, "Bob is handed the key of {name}");
}

/// A share added while nothing can be pulled is answered without its root,
/// stays that way when the replica is opened again, and is announced when it
/// comes.
#[tokio::test]
async fn a_share_slower_than_the_wait_is_answered_without_its_root() {
    let env = spawn_env().await;
    let (mut alice_server, alice, alice_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, alice_dir.path()).await;
    share_with_bob(&alice, &env, fx.store_id, fx.shared, "Holiday Plans").await;

    let bob_dir = tempfile::tempdir().unwrap();
    let (mut bob_server, bob, _) = fast_device(bob_dir.path()).await;
    env.sign_in(&bob, BOB).await;
    env.relay.cut();
    let added = bob.cloud_add_hosted_store(fx.store_id).await.expect("the share is added, its pull still to come");
    assert_eq!((added.roots.clone(), added.awaited_roots.clone()), (vec![fx.shared], vec![fx.shared]));
    assert!(added.awaits_roots());
    assert_shown_roots_are_here(&bob, &added).await;

    // The app closes and starts again before anything came.
    let path = added.local_path().expect("a replica has a path").clone();
    bob_server.stop().await.unwrap();
    let (mut bob_server, bob, clock) = fast_device(bob_dir.path()).await;
    let opened = bob.open_store(&path).await.expect("the replica opens");
    assert_eq!(opened.awaited_roots, vec![fx.shared]);
    assert_shown_roots_are_here(&bob, &opened).await;

    let mut changes = bob.subscribe_store_changes(fx.store_id).await.unwrap();
    clock.real_time();
    env.relay.restore();
    hear_the_roots_arrive(&bob, &mut changes, fx.store_id).await;
    assert_eq!(node_title(&bob, fx.store_id, fx.shared).await, "Holiday");
    let listed = bob.list_stores().await.unwrap().into_iter().find(|s| s.id == fx.store_id).unwrap();
    assert_eq!((listed.shown_roots(), listed.awaits_roots()), (vec![fx.shared], false));

    bob_server.stop().await.unwrap();
    alice_server.stop().await.unwrap();
}

/// A second share of a store already here: the first is shown as ever, the
/// second once it arrives.
#[tokio::test]
async fn a_root_added_to_a_replica_is_awaited_on_its_own() {
    let env = spawn_env().await;
    let (mut alice_server, alice, alice_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, alice_dir.path()).await;
    share_with_bob(&alice, &env, fx.store_id, fx.shared, "Holiday Plans").await;
    let (mut bob_server, bob, bob_dir) = member_device(&env, BOB, &fx).await;
    let path = bob.list_stores().await.unwrap().into_iter().find(|s| s.id == fx.store_id).unwrap().local_path().unwrap().clone();
    bob_server.stop().await.unwrap();
    drop(bob);

    share_with_bob(&alice, &env, fx.store_id, fx.private, "Diary").await;
    env.relay.cut();
    let (mut bob_server, bob, clock) = fast_device(bob_dir.path()).await;
    bob.open_store(&path).await.expect("the replica opens");
    // Opening it made its link look at what the account holds, so the link
    // may have added the share first; then there is nothing left to add.
    let added = match bob.cloud_add_hosted_store(fx.store_id).await {
        Ok(added) => added,
        Err(e) if e.to_string().contains("already open here") => bob.list_stores().await.unwrap().into_iter().find(|s| s.id == fx.store_id).unwrap(),
        Err(e) => panic!("the second share is added: {e}"),
    };
    assert_eq!(added.awaited_roots, vec![fx.private]);
    assert_eq!(added.shown_roots(), vec![fx.shared]);
    assert_shown_roots_are_here(&bob, &added).await;
    let sync = bob.get_store_sync_response(fx.store_id).await.unwrap();
    assert_eq!((sync.roots, sync.awaited_roots), (Some(vec![fx.shared, fx.private]), vec![fx.private]), "a client already showing the store learns of it");
    // A mount of it waits as well, though the store itself has synced before.
    let (other, other_root) = bob.create_store(bob_dir.path().join("other.pimble"), "Other").await.unwrap();
    let (mount, _) = bob.create_mount(other, other_root, fx.store_id, fx.private, None).await.expect("the second share is mounted before it lands");
    assert!(matches!(bob.get_mount_state(other, mount).await.unwrap().0, MountState::Connecting));
    let mut mount_changes = bob.subscribe_store_changes(other).await.unwrap();

    let mut changes = bob.subscribe_store_changes(fx.store_id).await.unwrap();
    clock.real_time();
    env.relay.restore();
    hear_the_roots_arrive(&bob, &mut changes, fx.store_id).await;
    assert_eq!(node_title(&bob, fx.store_id, fx.private).await, "Diary");
    tokio::time::timeout(SETTLE_DEADLINE, async {
        loop {
            let heard = mount_changes.next().await.expect("the subscription stays open").expect("a store change notification");
            if matches!(heard.change_kind, StoreChangeKind::MountStateChanged { node_id, state: MountState::Live | MountState::Cached { .. } } if node_id == mount) {
                break;
            }
        }
    })
    .await
    .expect("the mount is told its source is here");
    bob.get_children(other, mount).await.expect("and lists it");

    bob_server.stop().await.unwrap();
    alice_server.stop().await.unwrap();
}

/// A mount of a folder that has not come waits for it although the root of
/// its store is here: an encrypted link that is not in step says only that
/// more may be on its way.
#[tokio::test]
async fn a_mount_of_a_folder_still_to_come_waits_for_it() {
    let env = spawn_env().await;
    let (mut alice_server, alice, alice_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &alice, alice_dir.path()).await;
    share_with_bob(&alice, &env, fx.store_id, fx.shared, "Holiday Plans").await;
    let (mut bob_server, bob, bob_dir) = member_device(&env, BOB, &fx).await;

    env.relay.cut();
    let behind = wait_until(SETTLE_DEADLINE, || async { !matches!(bob.get_store_sync(fx.store_id).await.unwrap().1, SyncState::Synced { .. }) }).await;
    assert!(behind, "the link notices the cut");
    let late = alice.create_node(fx.store_id, Some(fx.shared), "document", "Late").await.unwrap();
    let (other, other_root) = bob.create_store(bob_dir.path().join("other.pimble"), "Other").await.unwrap();
    // As another device of Bob's would have made it, which holds the folder.
    let made = Node::mount_with_ref(MountRef { source_store: fx.store_id, source_node: late, source_path: None, source_remote: None });
    let mount = bob.create_node_with(other, Some(other_root), node_types::MOUNT, "Late", None, made.metadata.custom, Place::Last).await.expect("the mount is here first").node_id;
    assert!(matches!(bob.get_mount_state(other, mount).await.unwrap().0, MountState::Connecting));

    env.relay.restore();
    let listed = wait_until(SETTLE_DEADLINE, || async { bob.get_children(other, mount).await.is_ok() && !matches!(bob.get_mount_state(other, mount).await.unwrap().0, MountState::Connecting) }).await;
    assert!(listed, "it lists the folder once it is here");

    bob_server.stop().await.unwrap();
    alice_server.stop().await.unwrap();
}

/// A share that ended before its root came brings nothing more: a mount does
/// not wait for it, as it does while the share stands.
#[tokio::test]
async fn a_mount_does_not_wait_for_a_share_that_ended() {
    let (mut server, client, dir) = start_local_server().await;
    let (other, other_root) = client.create_store(dir.path().join("other.pimble"), "Other").await.unwrap();
    for over in [false, true] {
        let mut owner = LocalStore::create(dir.path().join(format!("owner-{over}.pimble")), "Owner").await.unwrap();
        let root = owner.root_node_id();
        let (kept, _) = owner.create_node(Node::folder("Kept"), Some(root)).await.unwrap();
        let never_came = NodeId::new();
        let path = dir.path().join(format!("member-{over}.pimble"));
        let mut replica = LocalStore::create_replica_with_scope(&path, owner.id, "Shares", root, vec![kept, never_came]).await.unwrap();
        replica.apply_node_update(kept, &owner.node_doc_bytes(kept).await.unwrap()).await.unwrap();
        if over {
            replica.set_ended_roots(vec![never_came]).await.unwrap();
        }
        replica.flush().await.unwrap();
        drop(replica);
        client.open_store(&path).await.unwrap();

        let made = Node::mount_with_ref(MountRef { source_store: owner.id, source_node: NodeId::new(), source_path: None, source_remote: None });
        let mount = client.create_node_with(other, Some(other_root), node_types::MOUNT, "Trips", None, made.metadata.custom, Place::Last).await.unwrap().node_id;
        let state = client.get_mount_state(other, mount).await.unwrap().0;
        assert_eq!(matches!(state, MountState::Connecting), !over, "ended: {over}, {state:?}");
    }
    server.stop().await.unwrap();
}

/// A whole encrypted store on a second device has a made-up root until its
/// first pull: nothing may be made to name it, and the real one is told when
/// it comes.
#[tokio::test]
async fn a_whole_store_learns_its_root_from_its_pull() {
    let env = spawn_env().await;
    let (mut first_server, first, first_dir) = start_local_server().await;
    let fx = hosted_fixture(&env, &first, first_dir.path()).await;

    let second_dir = tempfile::tempdir().unwrap();
    let (mut second_server, second, clock) = fast_device(second_dir.path()).await;
    env.sign_in(&second, ALICE).await;
    env.relay.cut();
    let added = second.cloud_add_hosted_store(fx.store_id).await.expect("the store is added, its pull still to come");
    assert_eq!(added.awaited_roots, vec![added.root_node_id]);
    assert_ne!(added.root_node_id, fx.root_id, "nothing here knows the real root yet");
    assert_shown_roots_are_here(&second, &added).await;

    let (other, other_root) = second.create_store(second_dir.path().join("other.pimble"), "Other").await.unwrap();
    let refused = second.create_mount(other, other_root, fx.store_id, added.root_node_id, None).await.expect_err("a made-up root is not mounted");
    assert!(refused.to_string().contains("still being fetched"), "{refused}");

    let mut changes = second.subscribe_store_changes(fx.store_id).await.unwrap();
    clock.real_time();
    env.relay.restore();
    let sync = hear_the_roots_arrive(&second, &mut changes, fx.store_id).await;
    assert_eq!(sync.root_node_id, Some(fx.root_id));
    second.get_node(fx.store_id, fx.root_id).await.expect("the root is here");
    second.create_mount(other, other_root, fx.store_id, fx.root_id, None).await.expect("and is mounted like any node");

    second_server.stop().await.unwrap();
    first_server.stop().await.unwrap();
}

/// `addRemoteStore`: the remote names the real root before the pull, and it
/// is awaited all the same; it can be mounted meanwhile, and the mount shows
/// it when it lands.
#[tokio::test]
async fn a_remote_store_slower_than_the_wait_is_answered_without_its_root() {
    let (mut remote_server, remote, remote_dir) = start_local_server().await;
    let (store_id, root) = remote.create_store(remote_dir.path().join("a.pimble"), "Notes").await.unwrap();
    let note = remote.create_node(store_id, Some(root), "document", "Packing").await.unwrap();
    let relay = Relay::start(remote_server.addr()).await;

    let dir = tempfile::tempdir().unwrap();
    let (mut server, client, clock) = fast_device(dir.path()).await;
    // The connection that asks the remote for the store, and no link's.
    relay.admit_only(1);
    let endpoint = RemoteEndpoint { url: format!("ws://{}", relay.addr).parse().unwrap(), auth: AuthMethod::None };
    let added = client.add_remote_store(endpoint, store_id, None).await.expect("the store is added, its pull still to come");
    assert_eq!((added.root_node_id, added.awaited_roots.clone()), (root, vec![root]));
    assert_shown_roots_are_here(&client, &added).await;
    let (other, other_root) = client.create_store(dir.path().join("other.pimble"), "Other").await.unwrap();
    let (mount, _) = client.create_mount(other, other_root, store_id, root, None).await.expect("a real root is mounted before it lands");

    let mut changes = client.subscribe_store_changes(store_id).await.unwrap();
    clock.real_time();
    relay.restore();
    hear_the_roots_arrive(&client, &mut changes, store_id).await;
    client.get_node(store_id, root).await.expect("the root is here");
    let listed = wait_until(SETTLE_DEADLINE, || async { client.get_children(other, mount).await.is_ok_and(|(_, children)| children.iter().any(|child| child.id == note)) }).await;
    assert!(listed, "the mount shows the store's notes");

    server.stop().await.unwrap();
    remote_server.stop().await.unwrap();
}

/// A root's arrival is announced when it arrives, not when the pull ends: the
/// rest of a large store may take a minute more. Here no pull ends at all:
/// the link is taken away, and another device writes the root.
#[tokio::test]
async fn a_root_is_announced_as_it_lands_whatever_the_link_does() {
    let (mut remote_server, remote, remote_dir) = start_local_server().await;
    let (store_id, root) = remote.create_store(remote_dir.path().join("a.pimble"), "Notes").await.unwrap();
    let relay = Relay::start(remote_server.addr()).await;
    let dir = tempfile::tempdir().unwrap();
    let (mut server, client, _) = fast_device(dir.path()).await;
    relay.admit_only(1);
    let endpoint = RemoteEndpoint { url: format!("ws://{}", relay.addr).parse().unwrap(), auth: AuthMethod::None };
    client.add_remote_store(endpoint, store_id, None).await.expect("the store is added");
    client.set_store_sync(store_id, None).await.expect("the link is taken away");
    assert_eq!(client.get_store_sync_response(store_id).await.unwrap().awaited_roots, vec![root]);

    let (answers, _) = remote.sync_nodes(store_id, &[(root, pimble_crdt::empty_state_vector())], false).await.unwrap();
    let (_, document, _) = answers.into_iter().find(|(id, _, _)| *id == root).expect("the remote has its root");
    let mut changes = client.subscribe_store_changes(store_id).await.unwrap();
    let changes_b64 = base64::engine::general_purpose::STANDARD.encode(document);
    client.apply_edit(store_id, root, "another-device", EditOperation::IncrementalChanges { changes: changes_b64 }).await.expect("the root is written");
    hear_the_roots_arrive(&client, &mut changes, store_id).await;

    server.stop().await.unwrap();
    remote_server.stop().await.unwrap();
}
