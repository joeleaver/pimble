//! The binary blob path (docs/IMAGES_CONTRACT.md): a current client sends
//! and reads pictures as blob frames over every transport that carries
//! them, never as base64 in JSON, and still reaches a server that does not
//! read them (an older one, the relay) through the JSON calls.

mod common;

use std::sync::{Arc, Mutex};

use common::start_local_server;
use pimble_client::PimbleClient;
use pimble_core::{NodeId, StoreId};
use pimble_rpc::dispatch::session::{self, ClientEnd, ServerEnd};
use pimble_rpc::{Frame, BINARY_BLOB_CHUNK_BYTES};
use pimble_server::{service_extensions, RpcHandler};
use pimble_store::StoreManager;
use tokio::sync::RwLock;

/// Bytes that pass for a PNG as far as a store looks (the signature), `len`
/// of them, different for every `seed`.
fn png(len: usize, seed: u8) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend((0..len.saturating_sub(8)).map(|i| ((i * 7 + i / 251) as u8).wrapping_add(seed)));
    bytes
}

async fn album(client: &PimbleClient, dir: &std::path::Path) -> (StoreId, NodeId) {
    let (store_id, root) = client.create_store(dir.join("pictures.pimble"), "Pictures").await.unwrap();
    let node = client.create_node(store_id, Some(root), "document", "Album").await.unwrap();
    (store_id, node)
}

/// A picture of several chunks put and read back whole, and a small one.
async fn round_trip(client: &PimbleClient, store_id: StoreId, node: NodeId) {
    let large = png(2 * BINARY_BLOB_CHUNK_BYTES + 12_345, 3);
    let url = client.put_blob(store_id, node, "image/png", &large).await.unwrap();
    let (mime, bytes) = client.get_blob(store_id, url.blob).await.unwrap();
    assert_eq!(mime, "image/png");
    assert!(bytes == large, "the picture read back is the picture put");

    let small = png(5_000, 4);
    let url = client.put_blob(store_id, node, "image/png", &small).await.unwrap();
    assert_eq!(client.get_blob(store_id, url.blob).await.unwrap().1, small);
}

#[tokio::test]
async fn a_websocket_client_takes_frames_and_pictures_cross_as_bytes() {
    let (_server, client, dir) = start_local_server().await;
    assert!(client.carries_blob_frames(), "the server took pimble.frames.1");
    let (store_id, node) = album(&client, dir.path()).await;
    round_trip(&client, store_id, node).await;

    // A refusal comes back as the server's error, as the JSON call's did.
    let refused = client.put_blob(store_id, node, "image/png", b"not a picture").await.expect_err("not an image");
    assert!(refused.code().is_some(), "a server error, not a transport failure: {refused}");
}

/// What crossed a connection from the client to the server.
#[derive(Default)]
struct Seen {
    texts: Vec<String>,
    blob_frames: usize,
}

/// A client whose every frame to the server is recorded on the way.
fn watched_client(handler: RpcHandler, seen: Arc<Mutex<Seen>>) -> PimbleClient {
    let (client_end, ServerEnd { mut from_client, to_client }) = session::channel();
    let (ClientEnd { to_server, mut from_server }, server_end) = session::channel();
    tokio::spawn(session::serve(Arc::new(handler), service_extensions(), server_end));
    tokio::spawn(async move {
        while let Some(frame) = from_client.recv().await {
            match &frame {
                Frame::Text(text) => seen.lock().unwrap().texts.push(text.clone()),
                Frame::Binary(_) => seen.lock().unwrap().blob_frames += 1,
            }
            if to_server.send(frame).is_err() {
                return;
            }
        }
    });
    tokio::spawn(async move {
        while let Some(frame) = from_server.recv().await {
            if to_client.send(frame).is_err() {
                return;
            }
        }
    });
    PimbleClient::in_process(client_end)
}

/// The guard against the old path coming back: a client on a connection
/// that carries frames sends no picture as `putBlob`/`getBlob` JSON.
#[tokio::test]
async fn a_client_on_a_frames_connection_sends_no_picture_as_json() {
    let dir = tempfile::tempdir().unwrap();
    let handler = RpcHandler::in_dir(Arc::new(RwLock::new(StoreManager::new())), dir.path());
    let seen = Arc::new(Mutex::new(Seen::default()));
    let client = watched_client(handler, Arc::clone(&seen));
    assert!(client.carries_blob_frames());
    let (store_id, node) = album(&client, dir.path()).await;
    round_trip(&client, store_id, node).await;

    let seen = seen.lock().unwrap();
    let as_json: Vec<&String> = seen.texts.iter().filter(|text| text.contains("pimble_putBlob") || text.contains("pimble_getBlob")).collect();
    assert!(as_json.is_empty(), "pictures went as JSON: {} calls", as_json.len());
    // Three chunks up and three down for the large picture, one each for the
    // small one.
    assert_eq!(seen.blob_frames, 8, "every chunk went as a blob frame");
}

/// A server that does not read frames, as an older Pimble server was: the
/// HTTP edge (a tokenless loopback server, so every call is the operator's)
/// in front of jsonrpsee alone, which answers the WebSocket without the
/// subprotocol.
#[tokio::test]
async fn a_server_without_frames_still_gets_pictures_as_json() {
    let dir = tempfile::tempdir().unwrap();
    let handler = RpcHandler::in_dir(Arc::new(RwLock::new(StoreManager::new())), dir.path());
    let module = pimble_rpc::PimbleApiServer::into_rpc(handler);
    let edge = tower::ServiceBuilder::new().layer(pimble_server::auth::AuthLayer::new(None, None, Vec::new()));
    let server = jsonrpsee::server::Server::builder()
        .set_http_middleware(edge)
        .max_request_body_size(pimble_rpc::MAX_MESSAGE_BYTES)
        .max_response_body_size(pimble_rpc::MAX_MESSAGE_BYTES)
        .build("127.0.0.1:0")
        .await
        .unwrap();
    let addr = server.local_addr().unwrap();
    let handle = server.start(module);

    let client = PimbleClient::connect(format!("http://{addr}")).await.expect("connects without the subprotocol");
    assert!(!client.carries_blob_frames());
    let (store_id, node) = album(&client, dir.path()).await;
    round_trip(&client, store_id, node).await;
    handle.stop().unwrap();
}
