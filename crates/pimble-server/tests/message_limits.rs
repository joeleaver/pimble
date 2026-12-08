//! What one connection may ask of the session (docs/IMAGES_CONTRACT.md "The
//! limit on a message", `pimble_rpc::message_limit`): a message over the
//! limit fails its own call with jsonrpsee's error and the connection stays,
//! in both directions and on the real WebSocket; a connection has a bounded
//! number of calls and blob frames in flight; and a blob frame that names no
//! request is still answered.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use pimble_client::{PimbleClient, TOO_BIG_REQUEST, TOO_BIG_RESPONSE};
use pimble_core::{NodeId, StoreId};
use pimble_rpc::blob_frame::{BlobAnswer, BlobCall, BlobReply, BlobRequest};
use pimble_rpc::dispatch::session::{self, ClientEnd, Limits, ServerEnd};
use pimble_rpc::{Frame, GetBlobRequest, FRAMES_SUBPROTOCOL, MAX_MESSAGE_BYTES};
use pimble_server::{service_extensions, RpcHandler};
use pimble_store::StoreManager;
use tokio::sync::RwLock;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

/// The limit the small-scale tests hold a connection to.
const LIMIT: usize = 64 * 1024;

fn handler(dir: &std::path::Path) -> Arc<RpcHandler> {
    Arc::new(RpcHandler::in_dir(Arc::new(RwLock::new(StoreManager::new())), dir))
}

/// A client of `handler` over a session with `limits`.
fn client_with(handler: &Arc<RpcHandler>, limits: Limits) -> PimbleClient {
    let (client_end, server_end) = session::channel();
    tokio::spawn(session::serve_limited(Arc::clone(handler), service_extensions(), server_end, limits));
    PimbleClient::in_process(client_end)
}

/// A store with a node whose document is larger than [`LIMIT`], written
/// through a connection with no limit, in pieces each under it.
async fn large_document(client: &PimbleClient, dir: &std::path::Path) -> (StoreId, NodeId) {
    let (store_id, root) = client.create_store(dir.join("big.pimble"), "Big").await.unwrap();
    let node = client.create_node(store_id, Some(root), "document", "Big").await.unwrap();
    for i in 0..8 {
        let words: String = (0..1500).map(|n| format!("w{i}x{n} ")).collect();
        common::seed_content(client, store_id, node, &format!("writer-{i}"), &words).await;
    }
    (store_id, node)
}

/// An answer over the limit fails its call with "Response is too big", and
/// `sync_nodes` names the document and says what to do; the connection
/// stays, and the next call is answered.
#[tokio::test]
async fn an_answer_over_the_limit_fails_its_call_and_the_connection_stays() {
    let dir = tempfile::tempdir().unwrap();
    let handler = handler(dir.path());
    let writer = client_with(&handler, Limits::LOCAL);
    let (store_id, node) = large_document(&writer, dir.path()).await;

    let limited = client_with(&handler, Limits { max_message_bytes: Some(LIMIT), ..Limits::LOCAL });
    let err = limited.sync_nodes(store_id, &[(node, pimble_crdt::empty_state_vector())], false).await.expect_err("the document is over the limit");
    assert_eq!(err.code(), Some(TOO_BIG_RESPONSE), "{err}");
    assert!(err.to_string().contains(&node.to_string()) && err.to_string().contains("flatten"), "{err}");

    assert!(limited.is_connected(), "the connection stays");
    let stores = limited.list_stores().await.expect("the next call is answered");
    assert!(stores.iter().any(|store| store.id == store_id));
}

/// A request over the session's limit (from a client that does not hold
/// itself to it) fails with "Request is too big", naming its own id, and the
/// connection stays.
#[tokio::test]
async fn a_request_over_the_sessions_limit_fails_its_call_and_the_connection_stays() {
    let dir = tempfile::tempdir().unwrap();
    let handler = handler(dir.path());
    let writer = client_with(&handler, Limits::LOCAL);
    let (store_id, root) = writer.create_store(dir.path().join("s.pimble"), "S").await.unwrap();
    let node = writer.create_node(store_id, Some(root), "document", "Note").await.unwrap();

    let limited = client_with(&handler, Limits { max_message_bytes: Some(LIMIT), ..Limits::LOCAL });
    let words: String = (0..20_000).map(|n| format!("w{n} ")).collect();
    let err = edit(&limited, store_id, node, &words).await.expect_err("the request is over the limit");
    assert_eq!(err.code(), Some(TOO_BIG_REQUEST), "{err}");
    assert!(err.is_too_big());

    assert!(limited.is_connected(), "the connection stays");
    edit(&limited, store_id, node, "small").await.expect("the next call is answered");
}

async fn edit(client: &PimbleClient, store_id: StoreId, node: NodeId, text: &str) -> pimble_client::Result<()> {
    use base64::Engine;
    let doc = pimble_crdt::NodeDoc::from_plain_text(text).unwrap();
    let changes = base64::engine::general_purpose::STANDARD.encode(doc.save());
    client.apply_edit(store_id, node, "tester", pimble_rpc::EditOperation::IncrementalChanges { changes }).await.map(|_| ())
}

/// A client held to a limit never sends a request over it: its call fails
/// with the server's answer ("Request is too big"), nothing crosses, and
/// the connection stays.
#[tokio::test]
async fn a_client_refuses_a_request_over_its_limit_and_the_connection_stays() {
    let dir = tempfile::tempdir().unwrap();
    let handler = handler(dir.path());
    let largest = Arc::new(AtomicUsize::new(0));
    let (client_end, ServerEnd { mut from_client, to_client }) = session::channel();
    let (ClientEnd { to_server, mut from_server }, server_end) = session::channel();
    tokio::spawn(session::serve(Arc::clone(&handler), service_extensions(), server_end));
    tokio::spawn({
        let largest = Arc::clone(&largest);
        async move {
            while let Some(frame) = from_client.recv().await {
                if let Frame::Text(text) = &frame {
                    largest.fetch_max(text.len(), Ordering::SeqCst);
                }
                if to_server.send(frame).is_err() {
                    return;
                }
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
    let client = PimbleClient::in_process_limited(client_end, LIMIT);
    let (store_id, root) = client.create_store(dir.path().join("s.pimble"), "S").await.unwrap();
    let node = client.create_node(store_id, Some(root), "document", "Note").await.unwrap();

    let words: String = (0..20_000).map(|n| format!("w{n} ")).collect();
    let err = edit(&client, store_id, node, &words).await.expect_err("the request is over the limit");
    assert_eq!(err.code(), Some(TOO_BIG_REQUEST), "{err}");
    assert!(largest.load(Ordering::SeqCst) <= LIMIT, "a request over the limit crossed");

    assert!(client.is_connected(), "the connection stays");
    edit(&client, store_id, node, "small").await.expect("the next call is answered");
}

/// On the real WebSocket, at the real limit: a request just over
/// `MAX_MESSAGE_BYTES` reaches the session (the socket reads more) and is
/// answered "Request is too big" with its id, and the socket stays open for
/// the next call.
#[tokio::test]
async fn the_websocket_answers_a_request_just_over_the_limit_and_stays_open() {
    let (server, _client, _dir) = common::start_local_server().await;
    let mut request = format!("ws://{}", server.addr()).into_client_request().unwrap();
    request.headers_mut().insert(http::header::SEC_WEBSOCKET_PROTOCOL, FRAMES_SUBPROTOCOL.parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.expect("the socket opens");

    let head = r#"{"jsonrpc":"2.0","id":7,"method":"pimble_getNode","params":[""#;
    let tail = r#""]}"#;
    let mut text = String::with_capacity(MAX_MESSAGE_BYTES as usize + 1);
    text.push_str(head);
    text.extend(std::iter::repeat_n('x', MAX_MESSAGE_BYTES as usize + 1 - head.len() - tail.len()));
    text.push_str(tail);
    assert_eq!(text.len(), MAX_MESSAGE_BYTES as usize + 1);
    socket.send(Message::Text(text)).await.unwrap();
    let answer = next_text(&mut socket).await;
    assert_eq!(answer["id"], 7, "{answer}");
    assert_eq!(answer["error"]["code"], TOO_BIG_REQUEST, "{answer}");

    socket.send(Message::Text(r#"{"jsonrpc":"2.0","id":8,"method":"pimble_listStores","params":[]}"#.to_string())).await.unwrap();
    let answer = next_text(&mut socket).await;
    assert_eq!(answer["id"], 8, "{answer}");
    assert!(answer.get("result").is_some(), "the next call is answered: {answer}");
}

async fn next_text<S>(socket: &mut S) -> serde_json::Value
where
    S: futures::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    loop {
        match tokio::time::timeout(Duration::from_secs(60), socket.next()).await.expect("an answer in time") {
            Some(Ok(Message::Text(text))) => return serde_json::from_str(&text).unwrap(),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            other => panic!("the socket ended or sent something else: {other:?}"),
        }
    }
}

/// A connection with `max_in_flight` calls in flight is not read again
/// until one is answered: each blob frame is taken only after the one
/// before it was answered.
#[tokio::test]
async fn a_connection_is_not_read_past_its_calls_in_flight() {
    let dir = tempfile::tempdir().unwrap();
    let handler = handler(dir.path());
    let writer = client_with(&handler, Limits::LOCAL);
    let (store_id, root) = writer.create_store(dir.path().join("p.pimble"), "P").await.unwrap();
    let node = writer.create_node(store_id, Some(root), "document", "Album").await.unwrap();
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend((0..200_000u32).map(|i| (i % 251) as u8));
    let url = writer.put_blob(store_id, node, "image/png", &png).await.unwrap();

    const FRAMES: u64 = 4;
    let answered = Arc::new(AtomicUsize::new(0));
    // How many answers had gone when each frame was taken.
    let answered_when_taken = Arc::new(Mutex::new(Vec::new()));
    let incoming = futures::stream::unfold(0u64, {
        let (answered, taken) = (Arc::clone(&answered), Arc::clone(&answered_when_taken));
        move |id| {
            let (answered, taken) = (Arc::clone(&answered), Arc::clone(&taken));
            async move {
                if id == FRAMES {
                    // Stay open until the test is done.
                    return futures::future::pending().await;
                }
                taken.lock().unwrap().push(answered.load(Ordering::SeqCst));
                let call = BlobCall::Get(GetBlobRequest { store_id, blob_id: url.blob, offset: 0 });
                Some((Frame::Binary(BlobRequest { id, call, payload: Vec::new() }.encode()), id + 1))
            }
        }
    });
    let (done_tx, mut done) = tokio::sync::mpsc::unbounded_channel();
    let send = {
        let answered = Arc::clone(&answered);
        move |frame: Frame| {
            if let Frame::Binary(bytes) = frame {
                let answer = BlobAnswer::decode(bytes).unwrap();
                assert!(matches!(answer.reply, BlobReply::Read { .. }), "{:?}", answer.reply);
                answered.fetch_add(1, Ordering::SeqCst);
                let _ = done_tx.send(());
            }
            std::future::ready(true)
        }
    };
    let limits = Limits { max_in_flight: 1, ..Limits::LOCAL };
    tokio::spawn(session::serve_with(Arc::clone(&handler), service_extensions(), Box::pin(incoming), send, limits));
    for _ in 0..FRAMES {
        tokio::time::timeout(Duration::from_secs(20), done.recv()).await.expect("every frame is answered").unwrap();
    }
    assert_eq!(*answered_when_taken.lock().unwrap(), vec![0, 1, 2, 3], "a frame was taken while another was in flight");
}

/// A blob frame whose header names no request is answered at once, with
/// "Invalid request" and a null id, rather than left for its caller's
/// timeout.
#[tokio::test]
async fn a_blob_frame_that_names_no_request_is_answered() {
    let dir = tempfile::tempdir().unwrap();
    let (ClientEnd { to_server, mut from_server }, server_end) = session::channel();
    tokio::spawn(session::serve(handler(dir.path()), service_extensions(), server_end));
    to_server.send(Frame::Binary(b"not a blob frame".to_vec())).unwrap();
    let answer = tokio::time::timeout(Duration::from_secs(5), from_server.recv()).await.expect("answered at once").unwrap();
    let Frame::Text(text) = answer else { panic!("a JSON-RPC answer, got {answer:?}") };
    let answer: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(answer["error"]["code"], -32600, "{answer}");
    assert_eq!(answer["id"], serde_json::Value::Null, "{answer}");
}
