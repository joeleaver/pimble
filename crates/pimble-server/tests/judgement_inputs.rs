//! Judgement inputs and closing a store (docs/STRUCTURE_INDEX_CONTRACT.md
//! sections 2.1, 6.1 and 7, wave 3b).
//!
//! How a store is held (`sync.json`'s `access`, `read_only_roots` and
//! `comment_roots`, the manifest's scope and ended roots) decides every
//! node's judgement without touching a document. Each writer of those inputs
//! writes under the store manager's write lock and takes a new `seq` when
//! what it writes differs from what is held; the change goes out as
//! `AccessChanged` with that `seq` in `at`, and an answer read after it is
//! `as_of` at or above it. A write that copies the inputs as they are (a
//! link's `last_sync`, `via_relay`) takes none.
//!
//! The writers on this side of the server are here; the ones riding a
//! share's link (a grant refreshed, shares ended, roots granted again) are
//! in `tests/share/ended.rs` and `tests/hosted_plain.rs`.
//!
//! Closing a store ends every subscription to it, over the WebSocket and
//! over the in-process session alike: nobody's subscription spans two opens
//! of a store, so none sees two epochs of its index.

use std::time::Duration;

use pimble_client::PimbleClient;
use pimble_core::{AuthMethod, EntryVersion, Node, NodeId, RemoteEndpoint, StoreAccess, StoreId};
use pimble_rpc::{StoreChangeKind, StoreChangedNotification};
use pimble_server::{service_extensions, PimbleServer, ServerConfig};
use pimble_store::{LocalStore, SyncConfig, SyncMode};

/// An owner's store with a folder and a document in it, and beside it a
/// partial replica of the same store (same id) scoped to the folder.
struct Stores {
    store_id: StoreId,
    owner: std::path::PathBuf,
    partial: std::path::PathBuf,
    folder: NodeId,
    doc: NodeId,
}

async fn stores_in(dir: &std::path::Path) -> Stores {
    let owner_path = dir.join("owner.pimble");
    let mut owner = LocalStore::create(&owner_path, "Owner").await.unwrap();
    let root = owner.root_node_id();
    let (folder, _) = owner.create_node(Node::folder("Shared"), Some(root)).await.unwrap();
    let (doc, _) = owner.create_node(Node::document("Doc"), Some(folder)).await.unwrap();
    owner.flush().await.unwrap();
    let partial = dir.join("partial.pimble");
    let mut replica = LocalStore::create_replica_with_scope(&partial, owner.id, "Shared", root, vec![folder]).await.unwrap();
    for id in [folder, doc] {
        replica.apply_node_update(id, &owner.node_doc_bytes(id).await.unwrap()).await.unwrap();
    }
    replica.flush().await.unwrap();
    Stores { store_id: owner.id, owner: owner_path, partial, folder, doc }
}

/// `sync.json` as a share's vault link writes it, held as `access`. No
/// `vault_key_id`, so opening the store starts no link.
fn held_as(access: StoreAccess) -> SyncConfig {
    SyncConfig {
        remote: RemoteEndpoint { url: "ws://127.0.0.1:1/rpc".parse().unwrap(), auth: AuthMethod::None },
        last_sync: None,
        mode: SyncMode::Vault,
        via_relay: false,
        via_account: false,
        last_seq: Default::default(),
        vault_key_id: None,
        access,
        shared_by: Some("ann@example.com".into()),
        read_only_roots: Vec::new(),
        comment_roots: Vec::new(),
    }
}

async fn device(dir: &std::path::Path) -> (PimbleServer, PimbleClient) {
    let mut server = PimbleServer::with_config(ServerConfig::in_dir(dir));
    server.start().await.expect("the server starts");
    let client = PimbleClient::connect(format!("http://{}", server.addr())).await.expect("the client connects");
    (server, client)
}

type Changes = jsonrpsee::core::client::Subscription<StoreChangedNotification>;

/// The next `AccessChanged` heard, with its `at`.
async fn access_changed(changes: &mut Changes) -> EntryVersion {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let notif = changes.next().await.expect("the subscription is open").expect("a notification");
            if matches!(notif.change_kind, StoreChangeKind::AccessChanged) {
                assert_eq!(notif.source_client_id, None, "derived by this server, nobody's edit");
                return notif.at.expect("an AccessChanged carries the seq it took");
            }
        }
    })
    .await
    .expect("AccessChanged is announced")
}

/// Whether `a` is newer than `b` in the same epoch.
fn after(a: EntryVersion, b: EntryVersion) -> bool {
    a.epoch == b.epoch && a.seq > b.seq
}

/// A replica held to read, unlinked with `setStoreSync`: it is the store's
/// own again, held whole, and every node is judged `full`. The change takes
/// a seq; an answer read before it is older than it, one read after it is
/// as of it at least and says `full`.
#[tokio::test]
async fn judgement_inputs_take_a_seq_set_store_sync_unlink() {
    let dir = tempfile::tempdir().unwrap();
    let s = stores_in(dir.path()).await;
    LocalStore::open(&s.partial).await.unwrap().write_sync_config(&held_as(StoreAccess::Read)).await.unwrap();
    let (mut server, client) = device(dir.path()).await;
    client.open_store(&s.partial).await.unwrap();
    let mut changes = client.subscribe_store_changes(s.store_id).await.unwrap();

    let before = client.get_entries(s.store_id, vec![s.doc], false).await.unwrap();
    assert_eq!(before.entries[0].judged.as_ref().unwrap().access, StoreAccess::Read);

    client.set_store_sync(s.store_id, None).await.expect("unlinked");
    let at = access_changed(&mut changes).await;
    assert!(after(at, before.as_of), "a new seq: {at:?} after {:?}", before.as_of);

    let now = client.get_entries(s.store_id, vec![s.doc], false).await.unwrap();
    assert!(now.as_of == at || after(now.as_of, at), "answered as of the change at least: {:?} {at:?}", now.as_of);
    let judged = now.entries[0].judged.as_ref().unwrap();
    assert_eq!((judged.access, judged.as_of), (StoreAccess::Full, now.as_of));

    // Unlinked again: nothing held differs, no seq is taken.
    let manager = server.store_manager();
    assert!(manager.write().await.clear_sync_config(s.store_id).await.unwrap().is_none());
    assert_eq!(client.get_entries(s.store_id, vec![s.doc], false).await.unwrap().as_of, now.as_of);

    server.stop().await.unwrap();
}

/// A share's replica held to read, linked to its twin with `setStoreSync`:
/// linked plain, it is held `full` from here on. A client that asked for an
/// entry before the link and hears the answer only after `AccessChanged`
/// (and after asking again, the rejudge) tells the stale answer by its
/// `as_of`: older than the change, and still `read`.
#[tokio::test]
async fn judgement_inputs_take_a_seq_set_store_sync_relink() {
    let dir = tempfile::tempdir().unwrap();
    let s = stores_in(dir.path()).await;
    LocalStore::open(&s.partial).await.unwrap().write_sync_config(&held_as(StoreAccess::Read)).await.unwrap();
    let remote_dir = tempfile::tempdir().unwrap();
    let (mut remote, remote_client) = device(remote_dir.path()).await;
    remote_client.open_store(&s.owner).await.unwrap();
    let (mut server, client) = device(dir.path()).await;
    client.open_store(&s.partial).await.unwrap();
    let mut changes = client.subscribe_store_changes(s.store_id).await.unwrap();

    // Asked before the link; its answer is delivered after the rejudge.
    let stale = client.get_entries(s.store_id, vec![s.folder, s.doc], false).await.unwrap();
    assert!(stale.entries.iter().all(|e| e.judged.as_ref().unwrap().access == StoreAccess::Read));

    let endpoint = RemoteEndpoint { url: format!("ws://{}", remote.addr()).parse().unwrap(), auth: AuthMethod::None };
    client.set_store_sync(s.store_id, Some(endpoint)).await.expect("linked");
    let at = access_changed(&mut changes).await;

    // The rejudge: asked again after hearing it.
    let fresh = client.get_entries(s.store_id, vec![s.folder, s.doc], false).await.unwrap();
    assert!(fresh.as_of == at || after(fresh.as_of, at), "{:?} {at:?}", fresh.as_of);
    assert!(fresh.entries.iter().all(|e| e.judged.as_ref().unwrap().access == StoreAccess::Full), "{:?}", fresh.entries);
    // The stale answer, delivered now, is older than what the client holds.
    assert!(after(at, stale.as_of), "the stale answer is told apart: {:?} before {at:?}", stale.as_of);
    assert!(stale.entries.iter().all(|e| after(at, e.judged.as_ref().unwrap().as_of)));

    // The link's own bookkeeping copies the inputs as they are: no seq.
    let manager = server.store_manager();
    let mut config = manager.read().await.read_sync_config(s.store_id).await.unwrap().expect("linked");
    config.last_sync = Some(chrono::Utc::now());
    config.via_relay = true;
    assert!(manager.write().await.write_sync_config(s.store_id, &config).await.unwrap().is_none());

    server.stop().await.unwrap();
    remote.stop().await.unwrap();
}

/// `addRemoteStore` (`create_replica_from`): a new replica, unlinked until
/// its link is written, is held `full` before and after, so the write takes
/// no seq (and nobody could have subscribed to hear one). Every seq its
/// counter took was a document arriving: the entries' versions are 1 to n
/// with none missing, where a seq taken by the write would leave 1 unused.
#[tokio::test]
async fn judgement_inputs_take_a_seq_create_replica_from() {
    let dir = tempfile::tempdir().unwrap();
    let s = stores_in(dir.path()).await;
    let remote_dir = tempfile::tempdir().unwrap();
    let (mut remote, remote_client) = device(remote_dir.path()).await;
    remote_client.open_store(&s.owner).await.unwrap();
    let held = tempfile::tempdir().unwrap();
    let (mut server, client) = device(held.path()).await;

    let endpoint = RemoteEndpoint { url: format!("ws://{}", remote.addr()).parse().unwrap(), auth: AuthMethod::None };
    let added = client.add_remote_store(endpoint, s.store_id, None).await.expect("the replica is made and linked");
    assert!(matches!(added.sync_state, pimble_core::SyncState::Synced { .. }), "{:?}", added.sync_state);
    // Settled: the repair after a structural merge has had its turn.
    tokio::time::sleep(Duration::from_millis(600)).await;

    let all = client.all_entries(s.store_id).await.unwrap();
    assert_eq!(all.entries.len(), 3, "the root, the folder and the document");
    assert!(all.entries.iter().all(|e| e.judged.as_ref().unwrap().access == StoreAccess::Full), "{:?}", all.entries);
    let mut seqs: Vec<u64> = all.entries.iter().map(|e| e.version.seq).collect();
    seqs.sort();
    assert_eq!(seqs, (1..=3).collect::<Vec<_>>(), "each seq a document's arrival, none a judgement's");
    assert_eq!(all.as_of.seq, 3);

    server.stop().await.unwrap();
    remote.stop().await.unwrap();
}

/// Each subscription's stream ends within a while of the store's close:
/// `next` answers an error (the close, with its sentence) or nothing.
async fn ended<T: serde::de::DeserializeOwned + std::fmt::Debug>(sub: &mut jsonrpsee::core::client::Subscription<T>, what: &str) {
    let ended = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match sub.next().await {
                None => return None,
                Some(Err(e)) => return Some(e.to_string()),
                Some(Ok(_)) => continue,
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}: the subscription ends when the store is closed"));
    if let Some(error) = ended {
        assert!(error.contains("was closed"), "{what}: {error}");
    }
}

/// Close a store and see its subscriptions end, and another store's go on.
async fn close_ends_subscriptions(client: &PimbleClient, dir: &std::path::Path) {
    let (store_id, root) = client.create_store(dir.join("closed.pimble"), "Closed").await.unwrap();
    let (other_id, other_root) = client.create_store(dir.join("open.pimble"), "Open").await.unwrap();
    let mut store_sub = client.subscribe_store_changes(store_id).await.unwrap();
    let mut node_sub = client.subscribe_node_changes(store_id, root).await.unwrap();
    let mut other_sub = client.subscribe_store_changes(other_id).await.unwrap();

    client.close_store(store_id).await.expect("closed");
    ended(&mut store_sub, "the store's subscription").await;
    ended(&mut node_sub, "a node's subscription").await;

    // Another store's subscription is untouched.
    client.create_node(other_id, Some(other_root), "document", "Still heard").await.unwrap();
    let heard = tokio::time::timeout(Duration::from_secs(10), other_sub.next()).await.expect("a notification").expect("still open");
    assert!(heard.is_ok(), "{heard:?}");
}

#[tokio::test]
async fn closing_a_store_ends_its_subscriptions_over_the_websocket() {
    let dir = tempfile::tempdir().unwrap();
    let (mut server, client) = device(dir.path()).await;
    close_ends_subscriptions(&client, dir.path()).await;
    server.stop().await.unwrap();
}

#[tokio::test]
async fn closing_a_store_ends_its_subscriptions_in_process() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = PimbleServer::with_config(ServerConfig::in_dir(dir.path()));
    server.start_in_process().await.unwrap();
    let client = server.connect_in_process(service_extensions()).unwrap();
    close_ends_subscriptions(&client, dir.path()).await;
}
