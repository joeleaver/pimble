//! The format gate (docs/FORMAT_GATE_CONTRACT.md sections 2-4) between real
//! servers over real WebSockets: a server running a build that writes
//! format 2 stands in for this build (the move to yrs 0.28), one that reads
//! 2 and writes 1 for a build of the gate before the move, one that reads
//! and writes 1 for a release from before the gate, and a client that
//! announces nothing for an app from before it. Each server's own client is
//! of its build, so a test names the build of every writer.

mod isolated;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use isolated::TempServer;
use pimble_client::PimbleClient;
use pimble_core::format::{Formats, PeerFormat};
use pimble_core::{AuthMethod, NodeId, RemoteEndpoint, StoreId, StoreManifest, SyncState, UpdateBy};
use pimble_rpc::StoreChangedNotification;
use pimble_server::ServerConfig;

/// A build that reads and writes format 2: this build, the release that
/// moved to yrs 0.28.
const NEXT: Formats = Formats { reads: 2, writes: 2 };
/// A build that reads format 2 and writes 1: the gate before the move.
const GATE: Formats = Formats { reads: 2, writes: 1 };
/// A build that reads and writes format 1: a release from before the gate.
const OLD: Formats = Formats { reads: 1, writes: 1 };

const WRITTEN_IN_TWO: &str = "Written in 2";

async fn wait_until<F, Fut>(timeout: Duration, mut cond: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if cond().await {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A server whose build reads and writes `formats`, and a client of the
/// same build connected to it (an app and the server it embeds).
async fn start_server(formats: Formats) -> (TempServer, PimbleClient) {
    let mut server = TempServer::with_config(|dir| ServerConfig { formats, ..ServerConfig::in_dir(dir) });
    server.start().await.expect("server starts");
    let same_build = PeerFormat::of(formats);
    let client = PimbleClient::connect_announcing(format!("http://{}", server.addr()), &AuthMethod::None, Some(&same_build)).await.expect("client connects");
    (server, client)
}

/// A client from before the gate: it announces nothing.
async fn old_client(server: &TempServer) -> PimbleClient {
    PimbleClient::connect_announcing(format!("http://{}", server.addr()), &AuthMethod::None, None).await.expect("an old client connects")
}

/// A client of this build, the release after the gate's: it writes format 2.
async fn newer_client(server: &TempServer) -> PimbleClient {
    let writes_two = PeerFormat { formats: NEXT, app: Some("0.39.0".into()) };
    PimbleClient::connect_announcing(format!("http://{}", server.addr()), &AuthMethod::None, Some(&writes_two)).await.expect("a newer client connects")
}

/// `client`'s own edit of `node`'s title, sent as an `applyEdit` in the
/// format its connection announced.
async fn retitle(client: &PimbleClient, store_id: StoreId, node: NodeId, title: &str) {
    client.edit_node(store_id, node, "test", |doc, now| doc.set_title(title, now)).await.expect("the edit applies");
}

fn manifest(path: &Path) -> StoreManifest {
    serde_json::from_str(&std::fs::read_to_string(path.join("manifest.json")).unwrap()).unwrap()
}

/// Every file of a store's `nodes/` with its bytes, and its manifest.
fn store_files(path: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut files: BTreeMap<String, Vec<u8>> = std::fs::read_dir(path.join("nodes"))
        .unwrap()
        .map(|entry| entry.unwrap())
        .map(|entry| (entry.file_name().to_string_lossy().into_owned(), std::fs::read(entry.path()).unwrap()))
        .collect();
    files.insert("manifest.json".into(), std::fs::read(path.join("manifest.json")).unwrap());
    files
}

async fn wait_for_format(path: &Path, format: u32) -> bool {
    wait_until(Duration::from_secs(5), || async { manifest(path).format == format }).await
}

fn remote(server: &TempServer) -> RemoteEndpoint {
    RemoteEndpoint { url: format!("http://{}", server.addr()).parse().unwrap(), auth: AuthMethod::None }
}

async fn state_of(client: &PimbleClient, store_id: StoreId) -> SyncState {
    client.get_store_sync(store_id).await.unwrap().1
}

async fn title_of(client: &PimbleClient, store_id: StoreId, node: NodeId) -> String {
    client.get_node(store_id, node).await.unwrap().metadata.title
}

/// Whether a notification carries bytes holding `words` (a yrs update
/// holds a string it sets as its UTF-8 bytes; a vault blob is opaque bytes).
fn carries(notification: &StoreChangedNotification, words: &[u8]) -> bool {
    use base64::Engine;
    let Some(update) = &notification.update else { return false };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(update)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(update))
        .unwrap_or_default();
    bytes.windows(words.len()).any(|window| window == words)
}

/// Everything a subscription says for `within`, and whether it ended in
/// that time (an error closing it, or its end).
async fn drain(subscription: &mut jsonrpsee::core::client::Subscription<StoreChangedNotification>, within: Duration) -> (Vec<StoreChangedNotification>, bool) {
    let mut received = Vec::new();
    let deadline = tokio::time::Instant::now() + within;
    loop {
        match tokio::time::timeout_at(deadline, subscription.next()).await {
            Ok(Some(Ok(notification))) => received.push(notification),
            Ok(Some(Err(_))) | Ok(None) => return (received, true),
            Err(_) => return (received, false),
        }
    }
}

/// Section 4: a store is refused to a connection that reads less than its
/// format, and only once it holds that format: a newer writer's edit raises
/// it at once. Nothing is written by the refusal; a connection that reads it
/// is let through.
#[tokio::test]
async fn an_old_client_is_refused_once_the_store_holds_a_newer_format() {
    let (server, client) = start_server(GATE).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.pimble");
    let (store_id, root) = client.create_store(&path, "S").await.unwrap();
    let node = client.create_node(store_id, Some(root), "document", "Written in 1").await.unwrap();
    let old = old_client(&server).await;

    assert_eq!(manifest(&path).format, 1, "a build that writes 1 keeps the store at 1");
    old.list_entries(store_id, root).await.expect("an old client works on a store of format 1");

    retitle(&newer_client(&server).await, store_id, node, WRITTEN_IN_TWO).await;
    assert_eq!(manifest(&path).format, 2, "the merge of a newer writer's edit raises the store before it is answered");
    assert_eq!(manifest(&path).version, StoreManifest::GATED_VERSION);
    // Every write settled (the flush debounce), so anything on disk that
    // changes after this is the refusal's doing.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let before = store_files(&path);

    let refused = old.list_entries(store_id, root).await.expect_err("an old client is refused a store of format 2");
    assert!(refused.is_update_required(), "refused with -32012, not {refused:?}");
    assert!(refused.to_string().contains(pimble_rpc::UPDATE_REQUIRED_MESSAGE), "{refused}");
    let write = old.create_node(store_id, Some(root), "document", "From the old app").await.expect_err("and refused a write");
    assert!(write.is_update_required(), "{write:?}");
    assert!(old.subscribe_store_changes(store_id).await.is_err(), "and its subscription");

    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(store_files(&path), before, "a refusal writes nothing");

    assert_eq!(title_of(&client, store_id, node).await, WRITTEN_IN_TWO, "this build reads format 2");
    assert_eq!(client.list_entries(store_id, root).await.unwrap().entries.len(), 1, "only the node written before is there");
}

/// Sections 3 and 4: a build that writes 2 encodes every byte it sends in
/// 2, so an old client is refused even a store of format 1; the store,
/// only read by it, stays at 1. A store it creates is of format 2 from its
/// first document.
#[tokio::test]
async fn a_server_writing_a_newer_format_refuses_an_old_client_on_any_store() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.pimble");
    let (_gate_server, gate) = start_server(GATE).await;
    let (store_id, root) = gate.create_store(&path, "S").await.unwrap();
    gate.close_store(store_id).await.unwrap();

    let (server, client) = start_server(NEXT).await;
    client.open_store(&path).await.expect("a newer build opens a store of format 1");
    client.list_entries(store_id, root).await.unwrap();
    let old = old_client(&server).await;
    let refused = old.list_entries(store_id, root).await.expect_err("an old client would be sent bytes of format 2");
    assert!(refused.is_update_required(), "{refused:?}");
    assert!(old.subscribe_store_changes(store_id).await.is_err(), "and is not subscribed");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(manifest(&path).format, 1, "a store only read by a newer build stays at format 1");

    let new_path = dir.path().join("new.pimble");
    client.create_store(&new_path, "New").await.unwrap();
    assert_eq!((manifest(&new_path).format, manifest(&new_path).version), (2, StoreManifest::GATED_VERSION), "its root is a document written in 2");
}

/// Section 5: a store written by a newer Pimble than the server reads is
/// refused at `openStore` with `-32012` naming it, in the open's own
/// sentence, so the app's row says `update required` rather than `could not
/// open`; a server that reads it opens it.
#[tokio::test]
async fn opening_a_store_a_newer_pimble_wrote_is_an_update_required_naming_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.pimble");
    let (_next_server, next) = start_server(NEXT).await;
    let (store_id, _) = next.create_store(&path, "S").await.unwrap();
    next.close_store(store_id).await.unwrap();

    let (_old_server, old) = start_server(OLD).await;
    let refused = old.open_store(&path).await.expect_err("a build that reads 1 does not open a store of format 2");
    assert!(refused.is_update_required(), "{refused:?}");
    assert_eq!(refused.update_required_store(), Some(store_id), "the refusal names the store");
    assert_eq!(refused.to_string(), StoreManifest::TOO_NEW, "in the open's own sentence");

    let (_gate_server, gate) = start_server(GATE).await;
    gate.open_store(&path).await.expect("a build that reads 2 opens it");
}

/// Section 1: a subscription opened while the store was of format 1 is
/// ended, before it is sent anything, once a newer writer's edit raises the
/// store; a subscriber that reads it keeps receiving.
#[tokio::test]
async fn an_old_subscriber_is_sent_nothing_a_newer_writer_wrote() {
    let (server, client) = start_server(GATE).await;
    let dir = tempfile::tempdir().unwrap();
    let (store_id, root) = client.create_store(dir.path().join("s.pimble"), "S").await.unwrap();
    let node = client.create_node(store_id, Some(root), "document", "Written in 1").await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;

    let old = old_client(&server).await;
    let mut old_sub = old.subscribe_store_changes(store_id).await.expect("an old client subscribes to a store of format 1");
    let mut new_sub = client.subscribe_store_changes(store_id).await.unwrap();

    retitle(&newer_client(&server).await, store_id, node, WRITTEN_IN_TWO).await;

    let (received, ended) = drain(&mut old_sub, Duration::from_secs(3)).await;
    assert!(received.iter().all(|n| !carries(n, WRITTEN_IN_TWO.as_bytes())), "the old subscriber was sent the newer edit");
    assert!(ended, "the old subscription is ended");
    let (received, _) = drain(&mut new_sub, Duration::from_secs(2)).await;
    assert!(received.iter().any(|n| carries(n, WRITTEN_IN_TWO.as_bytes())), "a subscriber that reads it receives the edit");
}

/// Sections 3 and 4 on a hosted vault store: an old subscriber is ended
/// before a newer writer's append reaches it; a snapshot raises the store
/// as an append does.
#[tokio::test]
async fn an_old_subscriber_of_a_vault_store_is_sent_no_newer_append() {
    use base64::Engine;
    let (server, client) = start_server(NEXT).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.pimble");
    let (store_id, _) = client.create_store_with(&path, "V", pimble_core::StoreKind::Vault, None).await.unwrap();
    let blob = |bytes: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);

    let old = old_client(&server).await;
    old.vault_append(store_id, pimble_rpc::VaultDocId::Tree, blob(b"from the old app")).await.expect("an old writer appends");
    let mut old_sub = old.subscribe_store_changes(store_id).await.expect("an old client subscribes to a vault store of format 1");
    let newer = newer_client(&server).await;
    let mut new_sub = newer.subscribe_store_changes(store_id).await.unwrap();

    newer.vault_append(store_id, pimble_rpc::VaultDocId::Tree, blob(WRITTEN_IN_TWO.as_bytes())).await.unwrap();
    let (received, ended) = drain(&mut old_sub, Duration::from_secs(3)).await;
    assert!(received.iter().all(|n| !carries(n, WRITTEN_IN_TWO.as_bytes())), "the old subscriber was sent the newer append");
    assert!(ended, "the old subscription is ended");
    let (received, _) = drain(&mut new_sub, Duration::from_secs(2)).await;
    assert!(received.iter().any(|n| carries(n, WRITTEN_IN_TWO.as_bytes())), "a subscriber that reads it receives the append");

    let snapshot_path = dir.path().join("w.pimble");
    let (snapshot_store, _) = client.create_store_with(&snapshot_path, "W", pimble_core::StoreKind::Vault, None).await.unwrap();
    let seq = old.vault_append(snapshot_store, pimble_rpc::VaultDocId::Tree, blob(b"one")).await.unwrap();
    assert_eq!(manifest(&snapshot_path).format, 1);
    newer.vault_snapshot(snapshot_store, pimble_rpc::VaultDocId::Tree, seq, blob(b"whole")).await.unwrap();
    assert_eq!(manifest(&snapshot_path).format, 2, "a snapshot is in its writer's format too");
}

/// Section 4, the link's side: a link sends nothing to a remote that reads
/// less than this build writes, whatever the store's format, and says the
/// remote must be updated.
#[tokio::test]
async fn a_link_sends_nothing_to_a_remote_that_reads_less_than_this_build_writes() {
    let (old_server, old_side) = start_server(OLD).await;
    let old_dir = tempfile::tempdir().unwrap();
    let (store_id, root) = old_side.create_store(old_dir.path().join("b.pimble"), "B").await.unwrap();
    old_side.create_node(store_id, Some(root), "document", "From the old side").await.unwrap();
    let held_before: Vec<NodeId> = old_side.list_entries(store_id, root).await.unwrap().entries.iter().map(|entry| entry.id).collect();

    let (_server, client) = start_server(NEXT).await;
    let dir = tempfile::tempdir().unwrap();
    client.add_remote_store(remote(&old_server), store_id, Some(dir.path().join("a.pimble"))).await.unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || async {
            matches!(state_of(&client, store_id).await, SyncState::UpdateRequired { by: UpdateBy::Remote })
        })
        .await,
        "the link says the remote must be updated, not {:?}",
        state_of(&client, store_id).await
    );
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let held: Vec<NodeId> = old_side.list_entries(store_id, root).await.unwrap().entries.iter().map(|entry| entry.id).collect();
    assert_eq!(held, held_before, "nothing reached the older server");
    assert!(matches!(state_of(&client, store_id).await, SyncState::UpdateRequired { by: UpdateBy::Remote }), "and it stays stopped");
}

/// Section 4, live: a link that is running when a newer writer's edit
/// raises the store stops before forwarding it.
#[tokio::test]
async fn a_running_link_stops_before_sending_a_newer_writers_edit() {
    let (old_server, old_side) = start_server(OLD).await;
    let old_dir = tempfile::tempdir().unwrap();
    let (store_id, root) = old_side.create_store(old_dir.path().join("b.pimble"), "B").await.unwrap();

    let (server, client) = start_server(GATE).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.pimble");
    client.add_remote_store(remote(&old_server), store_id, Some(path.clone())).await.expect("a gate build replicates an older one's store");
    assert!(
        wait_until(Duration::from_secs(5), || async { matches!(state_of(&client, store_id).await, SyncState::Synced { .. }) }).await,
        "synced while the store is at format 1"
    );
    let node = client.create_node(store_id, Some(root), "document", "Written in 1").await.unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || async { old_side.get_node(store_id, node).await.is_ok() }).await,
        "what the gate build writes in 1 reaches the older server"
    );

    // The link stays on while a newer writer's edit lands here.
    retitle(&newer_client(&server).await, store_id, node, WRITTEN_IN_TWO).await;
    assert!(wait_for_format(&path, 2).await);
    assert!(
        wait_until(Duration::from_secs(5), || async {
            matches!(state_of(&client, store_id).await, SyncState::UpdateRequired { by: UpdateBy::Remote })
        })
        .await,
        "the link says the remote must be updated, not {:?}",
        state_of(&client, store_id).await
    );
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(title_of(&old_side, store_id, node).await, "Written in 1", "nothing of format 2 reached the older server");
}

/// Section 4: a link the remote refuses with -32012 stops, saying this
/// side must be updated, and does not try again on its own. Its
/// subscription was ended before the newer edit reached it.
#[tokio::test]
async fn a_link_the_remote_refuses_stops_until_started_again() {
    let (newer_server, newer_side) = start_server(GATE).await;
    let newer_dir = tempfile::tempdir().unwrap();
    let newer_path = newer_dir.path().join("b.pimble");
    let (store_id, root) = newer_side.create_store(&newer_path, "B").await.unwrap();
    let node = newer_side.create_node(store_id, Some(root), "document", "Written in 1").await.unwrap();

    let (_server, old_side) = start_server(OLD).await;
    let dir = tempfile::tempdir().unwrap();
    old_side.add_remote_store(remote(&newer_server), store_id, Some(dir.path().join("a.pimble"))).await.expect("replicated at format 1");
    assert!(wait_until(Duration::from_secs(5), || async { matches!(state_of(&old_side, store_id).await, SyncState::Synced { .. }) }).await);
    assert!(wait_until(Duration::from_secs(5), || async { old_side.get_node(store_id, node).await.is_ok() }).await);

    retitle(&newer_client(&newer_server).await, store_id, node, WRITTEN_IN_TWO).await;
    assert!(wait_for_format(&newer_path, 2).await);
    assert!(
        wait_until(Duration::from_secs(5), || async {
            matches!(state_of(&old_side, store_id).await, SyncState::UpdateRequired { by: UpdateBy::This })
        })
        .await,
        "the link says this side must be updated, not {:?}",
        state_of(&old_side, store_id).await
    );
    assert_eq!(title_of(&old_side, store_id, node).await, "Written in 1", "the older side never received the newer edit");

    // Started again, it is refused again; nothing goes either way.
    old_side.set_store_sync(store_id, None).await.unwrap();
    let from_old = old_side.create_node(store_id, Some(root), "document", "Made on the old side").await.unwrap();
    old_side.set_store_sync(store_id, Some(remote(&newer_server))).await.unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || async {
            matches!(state_of(&old_side, store_id).await, SyncState::UpdateRequired { by: UpdateBy::This })
        })
        .await,
        "the link says this side must be updated, not {:?}",
        state_of(&old_side, store_id).await
    );
    // A link that retried would show `Syncing` or `Offline` in between.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(matches!(state_of(&old_side, store_id).await, SyncState::UpdateRequired { by: UpdateBy::This }), "no retry");
    let held = newer_side.list_entries(store_id, root).await.unwrap();
    assert!(held.entries.iter().all(|entry| entry.id != from_old), "nothing was sent from the refused side");
    assert_eq!(title_of(&old_side, store_id, node).await, "Written in 1", "and nothing reached it");
}

/// Section 3: what a connection appends to a hosted vault store is in its
/// format, and the store's manifest rises to it.
#[tokio::test]
async fn a_vault_append_raises_the_hosted_store_to_the_writers_format() {
    let (server, client) = start_server(NEXT).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.pimble");
    let (store_id, _) = client.create_store_with(&path, "V", pimble_core::StoreKind::Vault, None).await.unwrap();
    let blob = || base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, b"opaque");

    let old = old_client(&server).await;
    old.vault_append(store_id, pimble_rpc::VaultDocId::Tree, blob()).await.expect("an old writer appends");
    assert_eq!(manifest(&path).format, 1, "in format 1");

    let newer = newer_client(&server).await;
    newer.vault_append(store_id, pimble_rpc::VaultDocId::Tree, blob()).await.expect("a newer writer appends");
    assert_eq!((manifest(&path).format, manifest(&path).version), (2, StoreManifest::GATED_VERSION), "the hosted manifest rose");

    let refused = old.vault_fetch(store_id, pimble_rpc::VaultDocId::Tree, 0).await.expect_err("and the old writer is refused from then on");
    assert!(refused.is_update_required(), "{refused:?}");
    newer.vault_fetch(store_id, pimble_rpc::VaultDocId::Tree, 0).await.expect("the newer one reads it");
}

/// Section 2: every server says what it reads and writes.
#[tokio::test]
async fn server_info_says_the_servers_formats() {
    let (_server, client) = start_server(NEXT).await;
    assert_eq!(client.server_info().await.unwrap().formats(), NEXT);
    let (_server, client) = start_server(Formats::THIS_BUILD).await;
    assert_eq!(client.server_info().await.unwrap().formats(), Formats::THIS_BUILD);
    assert_eq!(Formats::THIS_BUILD, NEXT, "this build reads and writes format 2");
    let mut server = TempServer::with_config(ServerConfig::in_dir);
    server.start().await.expect("server starts");
    let this_build = PimbleClient::connect(format!("http://{}", server.addr())).await.unwrap();
    assert_eq!(this_build.server_info().await.unwrap().formats(), NEXT, "a server is of this build unless a test says otherwise");
}

/// A server from before the gate, as far as a link sees one: it says
/// nothing of formats (no `serverInfo`, which a link reads as 1/1: the test
/// depends on that), holds the store (at another path),
/// answers every `syncNodes` with nothing, takes every subscription and
/// records every `applyEdit`. The first edit is held until `go` says so,
/// after telling `reached`: the moment a test raises the store mid-reconcile.
struct PreGateRemote {
    url: RemoteEndpoint,
    edits: Arc<Mutex<Vec<pimble_rpc::ApplyEditRequest>>>,
    reached: tokio::sync::mpsc::UnboundedReceiver<()>,
    go: tokio::sync::watch::Sender<bool>,
    _handle: jsonrpsee::server::ServerHandle,
}

struct PreGateState {
    edits: Arc<Mutex<Vec<pimble_rpc::ApplyEditRequest>>>,
    reached: tokio::sync::mpsc::UnboundedSender<()>,
    go: tokio::sync::watch::Receiver<bool>,
    store: serde_json::Value,
}

async fn pre_gate_remote(mut store: pimble_core::Store) -> PreGateRemote {
    store.location = pimble_core::StoreLocation::Local { path: "/elsewhere/s.pimble".into() };
    let edits = Arc::new(Mutex::new(Vec::new()));
    let (reached_tx, reached) = tokio::sync::mpsc::unbounded_channel();
    let (go, go_rx) = tokio::sync::watch::channel(false);
    let state = PreGateState { edits: edits.clone(), reached: reached_tx, go: go_rx, store: serde_json::to_value(&store).unwrap() };
    let mut module = jsonrpsee::RpcModule::new(state);
    module.register_method("pimble_listStores", |_, state, _| serde_json::json!({ "stores": [state.store] })).unwrap();
    module.register_method("pimble_syncNodes", |_, _, _| serde_json::json!({ "nodes": [], "unknown_ids": [] })).unwrap();
    module
        .register_async_method("pimble_applyEdit", |params, state, _| async move {
            let request: pimble_rpc::ApplyEditRequest = params.one().expect("an applyEdit request");
            let first = {
                let mut edits = state.edits.lock().unwrap();
                edits.push(request);
                edits.len() == 1
            };
            if first {
                let _ = state.reached.send(());
                let mut go = state.go.clone();
                let _ = go.wait_for(|go| *go).await;
            }
            serde_json::json!({})
        })
        .unwrap();
    module
        .register_subscription("pimble_subscribeStoreChanges", "pimble_storeChanged", "pimble_unsubscribeStoreChanges", |_, pending, _, _| async move {
            let sink = pending.accept().await?;
            sink.closed().await;
            Ok(())
        })
        .unwrap();
    let server = jsonrpsee::server::Server::builder().build("127.0.0.1:0").await.unwrap();
    let addr = server.local_addr().unwrap();
    let handle = server.start(module);
    PreGateRemote { url: RemoteEndpoint { url: format!("http://{addr}").parse().unwrap(), auth: AuthMethod::None }, edits, reached, go, _handle: handle }
}

/// Whether an edit a remote was sent carries bytes holding `words`.
fn carries_edit(request: &pimble_rpc::ApplyEditRequest, words: &[u8]) -> bool {
    use base64::Engine;
    let pimble_rpc::EditOperation::IncrementalChanges { changes } = &request.operation;
    let bytes = base64::engine::general_purpose::STANDARD.decode(changes).unwrap_or_default();
    bytes.windows(words.len()).any(|window| window == words)
}

/// Section 4, the reconcile: a store that rises while a link's full
/// reconcile is pushing to a remote from before the gate sends it nothing
/// more. Every push is judged as it is sent, not once at connect.
#[tokio::test]
async fn a_reconcile_sends_nothing_more_once_the_store_rises_mid_way() {
    let (server, client) = start_server(GATE).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.pimble");
    let (store_id, root) = client.create_store(&path, "S").await.unwrap();
    let mut nodes = vec![root];
    for title in ["One", "Two", "Three"] {
        nodes.push(client.create_node(store_id, Some(root), "document", title).await.unwrap());
    }
    let store = client.list_stores().await.unwrap().into_iter().find(|store| store.id == store_id).unwrap();
    let mut fake = pre_gate_remote(store).await;

    client.set_store_sync(store_id, Some(fake.url.clone())).await.expect("linked to a remote from before the gate");
    tokio::time::timeout(Duration::from_secs(10), fake.reached.recv()).await.expect("the reconcile pushes").unwrap();
    // The first push is in flight, judged while the store was at 1; every
    // document is now rewritten by a newer writer.
    let newer = newer_client(&server).await;
    for node in &nodes {
        retitle(&newer, store_id, *node, WRITTEN_IN_TWO).await;
    }
    assert_eq!(manifest(&path).format, 2);
    fake.go.send(true).unwrap();

    assert!(
        wait_until(Duration::from_secs(5), || async {
            matches!(state_of(&client, store_id).await, SyncState::UpdateRequired { by: UpdateBy::Remote })
        })
        .await,
        "the link says the remote must be updated, not {:?}",
        state_of(&client, store_id).await
    );
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let edits = fake.edits.lock().unwrap();
    assert!(edits.iter().all(|edit| !carries_edit(edit, WRITTEN_IN_TWO.as_bytes())), "the remote was sent bytes of format 2");
    assert_eq!(edits.len(), 1, "nothing was sent after the store rose");
}

/// Section 3, through a chain: bytes a link receives are of the format its
/// remote's store holds, not of what the remote's build writes. A server
/// relaying a newer writer's edit from its own remote rises before
/// announcing it, so its old subscriber is ended and never sent it.
#[tokio::test]
async fn a_newer_edit_relayed_down_a_chain_raises_every_store_it_reaches() {
    let (far_server, far) = start_server(GATE).await;
    let far_dir = tempfile::tempdir().unwrap();
    let (store_id, root) = far.create_store(far_dir.path().join("h.pimble"), "H").await.unwrap();
    let node = far.create_node(store_id, Some(root), "document", "Written in 1").await.unwrap();

    let (near_server, near) = start_server(GATE).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.pimble");
    near.add_remote_store(remote(&far_server), store_id, Some(path.clone())).await.unwrap();
    assert!(wait_until(Duration::from_secs(5), || async { matches!(state_of(&near, store_id).await, SyncState::Synced { .. }) }).await);
    assert!(wait_until(Duration::from_secs(5), || async { near.get_node(store_id, node).await.is_ok() }).await);
    let old = old_client(&near_server).await;
    let mut old_sub = old.subscribe_store_changes(store_id).await.expect("an old client subscribes to the replica at format 1");

    retitle(&newer_client(&far_server).await, store_id, node, WRITTEN_IN_TWO).await;
    let (received, ended) = drain(&mut old_sub, Duration::from_secs(3)).await;
    assert!(received.iter().all(|n| !carries(n, WRITTEN_IN_TWO.as_bytes())), "the old subscriber was sent the newer edit");
    assert!(ended, "the old subscription is ended");
    assert!(wait_for_format(&path, 2).await, "the replica rose to the format of what it received");
    assert_eq!(title_of(&near, store_id, node).await, WRITTEN_IN_TWO, "and holds the edit");
    let refused = old.list_entries(store_id, root).await.expect_err("the old client is refused the replica");
    assert!(refused.is_update_required(), "{refused:?}");
    assert!(matches!(state_of(&near, store_id).await, SyncState::Synced { .. }), "the link between the two readers goes on");
}
