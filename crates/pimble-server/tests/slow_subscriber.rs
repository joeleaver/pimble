//! A subscriber that stops reading holds up nobody but itself.
//!
//! Until 2026-12-17 a notification was sent to each subscriber in turn under
//! the lock of every subscription on the server, waiting for each to take it:
//! one connection whose socket was full (a computer asleep, a network that
//! stalls) stopped every notification, every edit and every new subscription,
//! of every store and account.

use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use futures::{SinkExt, StreamExt};
use pimble_client::PimbleClient;
use pimble_core::{NodeId, StoreId, StoreKind};
use pimble_rpc::dispatch::session::{self, Limits};
use pimble_rpc::{Frame, StoreChangeKind, StoreChangedNotification, VaultDocId, FRAMES_SUBPROTOCOL, MAX_MESSAGE_BYTES};
use pimble_server::{service_extensions, PimbleServer, RpcHandler, ServerConfig};
use pimble_store::StoreManager;
use tokio::sync::{mpsc, RwLock};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;

/// How long anything that does not wait for the stalled subscriber may take.
const PROMPT: Duration = Duration::from_secs(20);
/// Each append's bytes, and how many: several times what the socket's
/// buffers, the transport's and the subscription's own hold together.
const BLOB: usize = 2 * 1024 * 1024;
const APPENDS: usize = 50;

async fn vault(client: &PimbleClient, dir: &std::path::Path, name: &str) -> StoreId {
    client.create_store_with(dir.join(format!("{name}.pimble")), name, StoreKind::Vault, None).await.unwrap().0
}

async fn append(client: &PimbleClient, store_id: StoreId, bytes: usize) -> VaultDocId {
    let doc_id = VaultDocId::Node(NodeId::new());
    let blob = URL_SAFE_NO_PAD.encode(vec![7u8; bytes]);
    tokio::time::timeout(PROMPT, client.vault_append(store_id, doc_id.clone(), blob))
        .await
        .expect("an edit does not wait for a subscriber that has stopped reading")
        .unwrap();
    doc_id
}

fn appended(notification: StoreChangedNotification) -> VaultDocId {
    match notification.change_kind {
        StoreChangeKind::VaultAppended { doc_id, .. } => doc_id,
        other => panic!("not an append: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subscriber_that_stops_reading_is_ended_and_holds_up_nobody() {
    let data = tempfile::tempdir().unwrap();
    let mut server = PimbleServer::with_config(ServerConfig::in_dir(data.path()));
    server.start().await.unwrap();
    let client = PimbleClient::connect(format!("http://{}", server.addr())).await.unwrap();
    let (busy, other) = (vault(&client, data.path(), "busy").await, vault(&client, data.path(), "other").await);

    // Subscribed, answered, and from then on reading nothing.
    let mut request = format!("ws://{}", server.addr()).into_client_request().unwrap();
    request.headers_mut().insert("Sec-WebSocket-Protocol", FRAMES_SUBPROTOCOL.parse().unwrap());
    let formats = format!("reads={}; writes={}", pimble_core::format::READS, pimble_core::format::WRITES);
    request.headers_mut().insert("X-Pimble-Format", formats.parse().unwrap());
    let config = WebSocketConfig { max_message_size: Some(MAX_MESSAGE_BYTES as usize), max_frame_size: Some(MAX_MESSAGE_BYTES as usize), ..Default::default() };
    let (mut stalled, _) = tokio_tungstenite::connect_async_with_config(request, Some(config), false).await.unwrap();
    let subscribe = serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "pimble_subscribeStoreChanges", "params": [busy] });
    stalled.send(Message::Text(subscribe.to_string())).await.unwrap();
    let answer = stalled.next().await.unwrap().unwrap().into_text().unwrap();
    assert!(answer.contains("\"result\""), "subscribed: {answer}");

    let reader = PimbleClient::connect(format!("http://{}", server.addr())).await.unwrap();
    let mut healthy = reader.subscribe_store_changes(busy).await.unwrap();
    let healthy = tokio::spawn(async move {
        let mut heard = Vec::new();
        while heard.len() < APPENDS {
            heard.push(appended(healthy.next().await.expect("a subscriber that reads is kept").unwrap()));
        }
        heard
    });

    let mut sent = Vec::new();
    for _ in 0..APPENDS {
        sent.push(append(&client, busy, BLOB).await);
    }
    let heard = tokio::time::timeout(PROMPT, healthy).await.expect("a subscriber that reads hears everything").unwrap();
    assert_eq!(heard, sent, "each once, in order");

    // Another store's subscribers, and a new one, are served meanwhile.
    let mut others = tokio::time::timeout(PROMPT, reader.subscribe_store_changes(other)).await.expect("a new subscription is taken").unwrap();
    let doc_id = append(&client, other, 10).await;
    let told = tokio::time::timeout(PROMPT, others.next()).await.expect("another store's subscriber is told").unwrap().unwrap();
    assert_eq!(appended(told), doc_id);

    // The stalled one reads again: what it was sent is the start of what
    // happened, without a gap, and then it is told it ended, so it knows to
    // ask for the rest.
    let mut read = Vec::new();
    let error = loop {
        let frame = tokio::time::timeout(PROMPT, stalled.next()).await.expect("it is told its subscription ended").unwrap().unwrap();
        let mut message: serde_json::Value = serde_json::from_str(&frame.into_text().unwrap()).unwrap();
        match message["params"]["error"].as_str() {
            Some(error) => break error.to_string(),
            None => read.push(appended(serde_json::from_value(message["params"]["result"].take()).unwrap())),
        }
    };
    assert!(error.contains("fell behind"), "{error}");
    assert!(read.len() < APPENDS, "it was not sent everything");
    assert_eq!(read, sent[..read.len()], "what it was sent has no gap");

    // Its connection stays, and it may subscribe again.
    let again = serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "pimble_subscribeStoreChanges", "params": [busy] });
    stalled.send(Message::Text(again.to_string())).await.unwrap();
    let answer = tokio::time::timeout(PROMPT, stalled.next()).await.unwrap().unwrap().unwrap().into_text().unwrap();
    assert!(answer.contains("\"result\""), "subscribed again: {answer}");
}

/// A call of a connection that cannot be written to still runs to its end.
/// One waiting for the stores' lock is handed it whether or not anybody polls
/// it, so a call left unpolled behind a stuck write kept that lock, and every
/// store with it, for as long as the socket hung.
#[tokio::test]
async fn a_call_behind_a_stuck_write_does_not_keep_the_stores_locked() {
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(RwLock::new(StoreManager::new()));
    let handler = Arc::new(RpcHandler::in_dir(Arc::clone(&manager), dir.path()));

    // A connection whose every write hangs, and says when one began.
    let (calls, incoming) = futures::channel::mpsc::unbounded();
    let (writing, mut written) = mpsc::unbounded_channel();
    let send = move |_: Frame| {
        let _ = writing.send(());
        std::future::pending::<bool>()
    };
    tokio::spawn(session::serve_with(handler, service_extensions(), incoming, send, Limits::NETWORK));
    let call = |id: u32, method: &str| Frame::Text(serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": [] }).to_string());

    let busy = manager.write().await;
    calls.unbounded_send(call(1, "pimble_listStores")).unwrap();
    // Until that call waits for the lock behind this test.
    tokio::time::sleep(Duration::from_millis(200)).await;
    // Answered without the lock, and its answer is what hangs.
    calls.unbounded_send(call(2, "pimble_noSuchMethod")).unwrap();
    tokio::time::timeout(PROMPT, written.recv()).await.expect("an answer is being written").unwrap();

    drop(busy);
    tokio::time::timeout(Duration::from_secs(5), manager.write()).await.expect("the stores are free again");
}
