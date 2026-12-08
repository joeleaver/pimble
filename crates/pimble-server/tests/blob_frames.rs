//! The binary blob path (docs/IMAGES_CONTRACT.md): a current client sends
//! and reads pictures as blob frames over every transport that carries
//! them, never as base64 in JSON, and still reaches a server that does not
//! read them (an older one, the relay) through the JSON calls. Where the
//! transport cannot say (a worker's port, which may lead to an older
//! worker), the client asks first and an older session keeps it on JSON.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::start_local_server;
use pimble_client::PimbleClient;
use std::collections::HashMap;

use pimble_core::{BlobId, NodeId, StoreAccess, StoreId, StoreKind, IMAGE_TOO_LARGE, MAX_IMAGE_BYTES};
use pimble_rpc::blob_frame::{BlobAnswer, BlobReply, BlobRequest};
use pimble_rpc::dispatch::session::{self, ClientEnd, ServerEnd};
use pimble_rpc::{Frame, BINARY_BLOB_CHUNK_BYTES, BLOB_FRAMES_METHOD};
use pimble_server::{service_extensions, Grant, Principal, Role, RpcHandler};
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
    assert!(client.carries_blob_frames().await.unwrap(), "the server took pimble.frames.1");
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

impl Seen {
    /// The texts calling `method`.
    fn calls(&self, method: &str) -> usize {
        self.texts.iter().filter(|text| text.contains(&format!("\"{method}\""))).count()
    }

    fn pictures_as_json(&self) -> usize {
        self.calls("pimble_putBlob") + self.calls("pimble_getBlob")
    }
}

/// The session on the far end of a watched connection.
#[derive(Clone, Copy, PartialEq)]
enum Session {
    /// This build's.
    Current,
    /// One from before blob frames, as an older leader tab's worker serves a
    /// newer page's port: it skips every message that is not text (the old
    /// `PortText` did, with a warning) and answers a method it does not know
    /// with "method not found" (the old session's `request` did, for
    /// `pimble_blobFrames` too).
    Older,
}

/// The answer an older session gave a method it did not know.
fn method_not_found(text: &str) -> Option<String> {
    let request: serde_json::Value = serde_json::from_str(text).ok()?;
    (request["method"] == BLOB_FRAMES_METHOD).then(|| {
        serde_json::json!({ "jsonrpc": "2.0", "error": { "code": -32601, "message": "Method not found" }, "id": request["id"] }).to_string()
    })
}

/// A client whose every frame to the server is recorded on the way, made by
/// `connect` over the channels to a `session`.
fn watched_client(handler: RpcHandler, seen: Arc<Mutex<Seen>>, session: Session, connect: fn(ClientEnd) -> PimbleClient) -> PimbleClient {
    watched_client_as(Arc::new(handler), service_extensions(), seen, session, connect)
}

/// [`watched_client`] whose every call carries `ext` (its principal).
fn watched_client_as(handler: Arc<RpcHandler>, ext: jsonrpsee::Extensions, seen: Arc<Mutex<Seen>>, session: Session, connect: fn(ClientEnd) -> PimbleClient) -> PimbleClient {
    let (client_end, ServerEnd { mut from_client, to_client }) = session::channel();
    let (ClientEnd { to_server, mut from_server }, server_end) = session::channel();
    tokio::spawn(session::serve(handler, ext, server_end));
    let answer = to_client.clone();
    tokio::spawn(async move {
        while let Some(frame) = from_client.recv().await {
            match &frame {
                Frame::Text(text) => seen.lock().unwrap().texts.push(text.clone()),
                Frame::Binary(_) => seen.lock().unwrap().blob_frames += 1,
            }
            if session == Session::Older {
                match &frame {
                    Frame::Binary(_) => continue,
                    Frame::Text(text) => {
                        if let Some(refusal) = method_not_found(text) {
                            let _ = answer.send(Frame::Text(refusal));
                            continue;
                        }
                    }
                }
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
    connect(client_end)
}

/// The guard against the old path coming back: a client on a connection
/// that carries frames sends no picture as `putBlob`/`getBlob` JSON.
#[tokio::test]
async fn a_client_on_a_frames_connection_sends_no_picture_as_json() {
    let dir = tempfile::tempdir().unwrap();
    let handler = RpcHandler::in_dir(Arc::new(RwLock::new(StoreManager::new())), dir.path());
    let seen = Arc::new(Mutex::new(Seen::default()));
    let client = watched_client(handler, Arc::clone(&seen), Session::Current, PimbleClient::in_process);
    assert!(client.carries_blob_frames().await.unwrap());
    let (store_id, node) = album(&client, dir.path()).await;
    round_trip(&client, store_id, node).await;

    let seen = seen.lock().unwrap();
    assert_eq!(seen.pictures_as_json(), 0, "pictures went as JSON");
    assert_eq!(seen.calls(BLOB_FRAMES_METHOD), 0, "the in-process session is this build's: nothing to ask");
    // Three chunks up and three down for the large picture, one each for the
    // small one.
    assert_eq!(seen.blob_frames, 8, "every chunk went as a blob frame");
}

/// Over a bridge to a session of unknown version (a worker's port), the
/// client asks once, and a current session's yes sends pictures as frames.
#[tokio::test]
async fn a_bridged_client_asks_once_and_a_current_session_takes_frames() {
    let dir = tempfile::tempdir().unwrap();
    let handler = RpcHandler::in_dir(Arc::new(RwLock::new(StoreManager::new())), dir.path());
    let seen = Arc::new(Mutex::new(Seen::default()));
    let client = watched_client(handler, Arc::clone(&seen), Session::Current, PimbleClient::over_bridge);
    let (store_id, node) = album(&client, dir.path()).await;
    round_trip(&client, store_id, node).await;
    assert!(client.carries_blob_frames().await.unwrap());

    let seen = seen.lock().unwrap();
    assert_eq!(seen.calls(BLOB_FRAMES_METHOD), 1, "asked before the first picture, and only then");
    assert_eq!(seen.pictures_as_json(), 0, "pictures went as JSON");
    assert_eq!(seen.blob_frames, 8, "every chunk went as a blob frame");
}

/// A newer page on an older leader's worker: the worker cannot read frames
/// and never answers one, so the client must not send any. Its "method not
/// found" keeps the connection on JSON, and the pictures cross at once
/// rather than after a call's timeout.
#[tokio::test]
async fn a_bridged_client_keeps_to_json_with_an_older_session() {
    let dir = tempfile::tempdir().unwrap();
    let handler = RpcHandler::in_dir(Arc::new(RwLock::new(StoreManager::new())), dir.path());
    let seen = Arc::new(Mutex::new(Seen::default()));
    let client = watched_client(handler, Arc::clone(&seen), Session::Older, PimbleClient::over_bridge);
    let (store_id, node) = album(&client, dir.path()).await;
    tokio::time::timeout(Duration::from_secs(20), round_trip(&client, store_id, node))
        .await
        .expect("pictures cross without waiting on unanswered frames");
    assert!(!client.carries_blob_frames().await.unwrap());

    let seen = seen.lock().unwrap();
    assert_eq!(seen.blob_frames, 0, "no blob frame was sent to a session that cannot read one");
    assert_eq!(seen.calls(BLOB_FRAMES_METHOD), 1, "the no is remembered");
    assert!(seen.pictures_as_json() > 0, "the pictures went as getBlob/putBlob");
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
    assert!(!client.carries_blob_frames().await.unwrap());
    let (store_id, node) = album(&client, dir.path()).await;
    round_trip(&client, store_id, node).await;
    handle.stop().unwrap();
}

/// A vault store keeps no pictures in the clear: a blob frame for one is
/// refused with the code every plain call on it answers (`-32005`), as the
/// JSON methods are.
#[tokio::test]
async fn a_vault_store_refuses_blob_frames_as_it_refuses_the_json_calls() {
    let dir = tempfile::tempdir().unwrap();
    let handler = Arc::new(RpcHandler::in_dir(Arc::new(RwLock::new(StoreManager::new())), dir.path()));
    let seen = Arc::new(Mutex::new(Seen::default()));
    let client = watched_client_as(handler, service_extensions(), Arc::clone(&seen), Session::Current, PimbleClient::in_process);
    let (vault, root) = client.create_store_with(dir.path().join("v.pimble"), "V", StoreKind::Vault, None).await.unwrap();

    let put = client.put_blob(vault, root, "image/png", &png(5_000, 1)).await.expect_err("a vault store keeps no pictures");
    let get = client.get_blob(vault, BlobId::new()).await.expect_err("nor reads one");
    for err in [put, get] {
        assert_eq!(err.code(), Some(-32005), "{err}");
    }
    let seen = seen.lock().unwrap();
    assert_eq!(seen.blob_frames, 2, "both went as blob frames");
    assert_eq!(seen.pictures_as_json(), 0);
}

/// A reader reads a picture as blob frames and is refused a write with the
/// reader's sentence, as `putBlob` refuses it.
#[tokio::test]
async fn a_reader_reads_pictures_as_frames_and_is_refused_a_write() {
    let dir = tempfile::tempdir().unwrap();
    let handler = Arc::new(RpcHandler::in_dir(Arc::new(RwLock::new(StoreManager::new())), dir.path()));
    let (owner_end, server_end) = session::channel();
    tokio::spawn(session::serve(Arc::clone(&handler), service_extensions(), server_end));
    let owner = PimbleClient::in_process(owner_end);
    let (store_id, node) = album(&owner, dir.path()).await;
    let picture = png(BINARY_BLOB_CHUNK_BYTES + 99, 5);
    let url = owner.put_blob(store_id, node, "image/png", &picture).await.unwrap();

    let mut ext = jsonrpsee::Extensions::new();
    let grants = HashMap::from([(store_id, Grant::whole(Role::Reader))]);
    ext.insert(Principal::User { sub: "reader".into(), email: "reader@example.com".into(), grants });
    let seen = Arc::new(Mutex::new(Seen::default()));
    let reader = watched_client_as(handler, ext, Arc::clone(&seen), Session::Current, PimbleClient::in_process);

    let (_, bytes) = reader.get_blob(store_id, url.blob).await.expect("a reader reads the picture");
    assert!(bytes == picture);
    let refused = reader.put_blob(store_id, node, "image/png", &png(5_000, 6)).await.expect_err("a reader writes nothing");
    assert!(refused.is_forbidden(), "{refused}");
    assert_eq!(refused.to_string(), StoreAccess::READ_ONLY_REFUSAL);

    let seen = seen.lock().unwrap();
    assert_eq!(seen.blob_frames, 3, "two chunks read and one put, all as blob frames");
    assert_eq!(seen.pictures_as_json(), 0);
}

/// A server that says a picture is larger than any picture may be is
/// refused at once: the client makes no room for it.
#[tokio::test]
async fn a_picture_larger_than_any_picture_is_refused_before_room_is_made() {
    let (client_end, ServerEnd { mut from_client, to_client }) = session::channel();
    tokio::spawn(async move {
        while let Some(frame) = from_client.recv().await {
            let Frame::Binary(bytes) = frame else { continue };
            let request = BlobRequest::decode(bytes).unwrap();
            let reply = BlobReply::Read { mime: "image/png".into(), offset: 0, total: MAX_IMAGE_BYTES * 1000 };
            let _ = to_client.send(Frame::Binary(BlobAnswer { id: request.id, reply, payload: vec![1; 16] }.encode()));
        }
    });
    let client = PimbleClient::in_process(client_end);
    let err = tokio::time::timeout(Duration::from_secs(5), client.get_blob(StoreId::new(), BlobId::new())).await.expect("refused at once").expect_err("too large");
    assert!(err.to_string().contains(IMAGE_TOO_LARGE), "{err}");
}
