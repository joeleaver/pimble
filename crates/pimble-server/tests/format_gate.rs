//! The format gate (docs/FORMAT_GATE_CONTRACT.md sections 2-4) between real
//! servers over real WebSockets: a server running a build that writes
//! format 2 stands in for the next release, one that reads and writes 1 for
//! a release before the gate, and a client that announces nothing for an
//! app from before it.

mod isolated;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use isolated::TempServer;
use pimble_client::PimbleClient;
use pimble_core::format::Formats;
use pimble_core::{AuthMethod, RemoteEndpoint, StoreId, StoreManifest, SyncState, UpdateBy};
use pimble_server::ServerConfig;

/// A build that reads and writes format 2: the release after the gate's.
const NEXT: Formats = Formats { reads: 2, writes: 2 };
/// A build that reads and writes format 1: a release from before the gate.
const OLD: Formats = Formats { reads: 1, writes: 1 };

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

/// A server whose build reads and writes `formats`, and a client of this
/// build connected to it.
async fn start_server(formats: Formats) -> (TempServer, PimbleClient) {
    let mut server = TempServer::with_config(|dir| ServerConfig { formats, ..ServerConfig::in_dir(dir) });
    server.start().await.expect("server starts");
    let client = PimbleClient::connect(format!("http://{}", server.addr())).await.expect("client connects");
    (server, client)
}

/// A client from before the gate: it announces nothing.
async fn old_client(server: &TempServer) -> PimbleClient {
    PimbleClient::connect_announcing(format!("http://{}", server.addr()), &AuthMethod::None, None).await.expect("an old client connects")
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

/// Section 4: a store is refused to a connection that reads less than its
/// format, and only once it holds that format. Nothing is written by the
/// refusal; a connection that reads it is let through.
#[tokio::test]
async fn an_old_client_is_refused_once_the_store_holds_a_newer_format() {
    let (server, client) = start_server(NEXT).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.pimble");
    let (store_id, root) = client.create_store(&path, "S").await.unwrap();
    let old = old_client(&server).await;

    assert_eq!(manifest(&path).format, 1, "a new store holds format 1 until a document is written in 2");
    old.list_entries(store_id, root).await.expect("an old client works on a store of format 1");

    client.create_node(store_id, Some(root), "document", "Written in 2").await.unwrap();
    assert!(wait_for_format(&path, 2).await, "the first document written raises the store to 2");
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

    let entries = client.list_entries(store_id, root).await.expect("this build reads format 2");
    assert_eq!(entries.entries.len(), 1, "only the node this build wrote is there");
}

/// Section 4, the link's side: a store risen above what its remote reads
/// is not reconciled or sent to it, and the link says the remote must be
/// updated.
#[tokio::test]
async fn a_link_sends_nothing_to_a_remote_that_cannot_read_the_store() {
    let (old_server, old_side) = start_server(OLD).await;
    let old_dir = tempfile::tempdir().unwrap();
    let (store_id, root) = old_side.create_store(old_dir.path().join("b.pimble"), "B").await.unwrap();
    old_side.create_node(store_id, Some(root), "document", "From the old side").await.unwrap();

    let (_server, client) = start_server(NEXT).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.pimble");
    client.add_remote_store(remote(&old_server), store_id, Some(path.clone())).await.expect("a newer server replicates an older one's store");
    assert!(
        wait_until(Duration::from_secs(5), || async { matches!(state_of(&client, store_id).await, SyncState::Synced { .. }) }).await,
        "synced while the store is at format 1"
    );

    // Written here in format 2, with the link stopped so nothing races it.
    client.set_store_sync(store_id, None).await.unwrap();
    let newer = client.create_node(store_id, Some(root), "document", "Written in 2").await.unwrap();
    assert!(wait_for_format(&path, 2).await);

    client.set_store_sync(store_id, Some(remote(&old_server))).await.unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || async {
            matches!(state_of(&client, store_id).await, SyncState::UpdateRequired { by: UpdateBy::Remote })
        })
        .await,
        "the link says the remote must be updated, not {:?}",
        state_of(&client, store_id).await
    );
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let held = old_side.list_entries(store_id, root).await.unwrap();
    assert!(held.entries.iter().all(|entry| entry.id != newer), "nothing of format 2 reached the older server");
    assert!(matches!(state_of(&client, store_id).await, SyncState::UpdateRequired { by: UpdateBy::Remote }), "and it stays stopped");
}

/// Section 4: a link the remote refuses with -32012 stops, saying this
/// side must be updated, and does not try again on its own.
#[tokio::test]
async fn a_link_the_remote_refuses_stops_until_started_again() {
    let (newer_server, newer_side) = start_server(NEXT).await;
    let newer_dir = tempfile::tempdir().unwrap();
    let newer_path = newer_dir.path().join("b.pimble");
    let (store_id, root) = newer_side.create_store(&newer_path, "B").await.unwrap();

    let (_server, old_side) = start_server(OLD).await;
    let dir = tempfile::tempdir().unwrap();
    old_side.add_remote_store(remote(&newer_server), store_id, Some(dir.path().join("a.pimble"))).await.expect("replicated at format 1");
    assert!(wait_until(Duration::from_secs(5), || async { matches!(state_of(&old_side, store_id).await, SyncState::Synced { .. }) }).await);

    newer_side.create_node(store_id, Some(root), "document", "Written in 2").await.unwrap();
    assert!(wait_for_format(&newer_path, 2).await);

    // Connecting again is where the refusal is met.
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

    // This build writes 1 today; a writer of 2 is a client announcing it.
    let writes_two = pimble_core::format::PeerFormat { formats: NEXT, app: Some("0.39.0".into()) };
    let newer = PimbleClient::connect_announcing(format!("http://{}", server.addr()), &AuthMethod::None, Some(&writes_two)).await.unwrap();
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
}
