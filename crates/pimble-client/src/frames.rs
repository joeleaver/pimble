//! A connection that carries frames (docs/IMAGES_CONTRACT.md, "The binary
//! blob path"): JSON-RPC text for jsonrpsee's client, and blob frames, the
//! bytes of pictures, for [`BlobLink`]. Every transport (the in-process
//! channel, a browser's `MessagePort`, a WebSocket on either target) hands
//! over the same two things, a [`FrameTx`] to send on and a [`FrameStream`]
//! of what arrives, and [`client_over`] makes the `PimbleClient` from them,
//! so the split between text and pictures is written once.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::{Stream, StreamExt};
use jsonrpsee::core::async_trait;
use jsonrpsee::core::client::{ClientBuilder, ReceivedMessage, TransportReceiverT, TransportSenderT};
use pimble_rpc::blob_frame::{BlobAnswer, BlobCall, BlobReply, BlobRequest};
use pimble_rpc::Frame;
use tokio::sync::{mpsc::UnboundedSender, oneshot, OnceCell};
use url::Url;

use crate::error::{ClientError, Result};
use crate::PimbleClient;

/// Where a connection's outgoing frames go. Unbounded: jsonrpsee's own
/// clients queue what they send the same way, and a picture goes up one
/// chunk at a time, each waiting for its answer.
pub(crate) type FrameTx = UnboundedSender<Frame>;

/// What arrives on a connection, in order; it ends when the connection does.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type FrameStream = Pin<Box<dyn Stream<Item = Frame> + Send>>;
#[cfg(target_arch = "wasm32")]
pub(crate) type FrameStream = Pin<Box<dyn Stream<Item = Frame>>>;

/// How long one blob call waits for its answer: jsonrpsee's own default for
/// a call, which is what a picture's chunk waited as JSON.
const BLOB_CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// Whether the other side of a connection reads blob frames, as far as the
/// transport knows when the connection is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PeerFrames {
    /// It does: a server that took `pimble.frames.1`, or the session behind
    /// the in-process channel (the same build as this client).
    Read,
    /// It does not: a WebSocket answered without the subprotocol (an older
    /// server, the relay). Pictures go as the JSON calls.
    Unread,
    /// The transport cannot say: a browser worker's `MessagePort` may lead
    /// to a worker of another version (an older leader tab's). The client
    /// asks with `pimble_rpc::BLOB_FRAMES_METHOD` before its first picture.
    Ask,
}

impl PeerFrames {
    /// What a handshake that settled it said (a WebSocket's subprotocol).
    pub(crate) fn known(reads: bool) -> Self {
        if reads {
            Self::Read
        } else {
            Self::Unread
        }
    }
}

/// The connection has gone (its other side, or the transport under it).
#[derive(Debug, thiserror::Error)]
#[error("the connection to the Pimble server has gone")]
pub struct ConnectionGone;

/// The blob calls of one connection: each waits for the answer carrying its
/// id. Shared by the client (which calls) and the receiver (which delivers).
pub(crate) struct BlobLink {
    out: FrameTx,
    state: Mutex<Waiting>,
    /// Whether the other side reads blob frames: set when the connection is
    /// made if the transport knows ([`PeerFrames::Read`]), otherwise by the
    /// answer to the first ask (`PimbleClient::blob_link`).
    peer_reads: OnceCell<bool>,
}

#[derive(Default)]
struct Waiting {
    next_id: u64,
    calls: HashMap<u64, oneshot::Sender<BlobAnswer>>,
    closed: bool,
}

/// Takes a call's id out of the waiting table however the call ends,
/// answered, timed out or dropped by its caller.
struct Forget<'a> {
    link: &'a BlobLink,
    id: u64,
}

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.link.lock().calls.remove(&self.id);
    }
}

impl BlobLink {
    fn new(out: FrameTx, peer_reads: OnceCell<bool>) -> Self {
        Self { out, state: Mutex::new(Waiting::default()), peer_reads }
    }

    /// Whether the other side reads blob frames, settled once:
    /// `ask` runs at most once at a time and only until it answers.
    pub(crate) async fn peer_reads<F, Fut>(&self, ask: F) -> Result<bool>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<bool>>,
    {
        self.peer_reads.get_or_try_init(ask).await.copied()
    }

    /// Whether the other side is known to read blob frames, without asking.
    pub(crate) fn known_to_read(&self) -> bool {
        self.peer_reads.get() == Some(&true)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Waiting> {
        // Nothing panics while holding it; a poisoned lock still holds a
        // consistent table.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Send `call` with `payload` and wait for its answer: the reply and the
    /// bytes it carries. An error the server answered is
    /// `ClientError::Server`, as a JSON-RPC call's is.
    pub(crate) async fn call(&self, call: BlobCall, payload: Vec<u8>) -> Result<(BlobReply, Vec<u8>)> {
        let (tx, rx) = oneshot::channel();
        let id = {
            let mut state = self.lock();
            if state.closed {
                return Err(ClientError::NotConnected);
            }
            let id = state.next_id;
            state.next_id += 1;
            state.calls.insert(id, tx);
            id
        };
        let _forget = Forget { link: self, id };
        if self.out.send(Frame::Binary(BlobRequest { id, call, payload }.encode())).is_err() {
            return Err(ClientError::NotConnected);
        }
        let answer = match timeout(rx).await {
            Some(Ok(answer)) => answer,
            // The connection ended with the call unanswered.
            Some(Err(_)) => return Err(ClientError::NotConnected),
            None => return Err(ClientError::Timeout),
        };
        match answer.reply {
            BlobReply::Error { code, message } => Err(ClientError::Server { code, message }),
            reply => Ok((reply, answer.payload)),
        }
    }

    /// Hand an arriving blob frame to the call waiting for it.
    fn deliver(&self, frame: Vec<u8>) {
        match BlobAnswer::decode(frame) {
            Ok(answer) => match self.lock().calls.remove(&answer.id) {
                Some(waiting) => {
                    let _ = waiting.send(answer);
                }
                // Its caller stopped waiting (timed out or dropped).
                None => tracing::debug!(id = answer.id, "a picture's answer arrived for a call nobody waits for"),
            },
            Err(e) => tracing::warn!("the Pimble server sent a blob frame this client cannot read: {}", e.0),
        }
    }

    /// The connection has ended: every waiting call fails, and so does every
    /// later one.
    fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        state.calls.clear();
    }
}

#[cfg(not(target_arch = "wasm32"))]
async fn timeout<T>(fut: impl std::future::Future<Output = T>) -> Option<T> {
    tokio::time::timeout(BLOB_CALL_TIMEOUT, fut).await.ok()
}

#[cfg(target_arch = "wasm32")]
async fn timeout<T>(fut: impl std::future::Future<Output = T>) -> Option<T> {
    use futures::future::{select, Either};
    let fut = std::pin::pin!(fut);
    match select(fut, futures_timer::Delay::new(BLOB_CALL_TIMEOUT)).await {
        Either::Left((out, _)) => Some(out),
        Either::Right(_) => None,
    }
}

struct Sender(FrameTx);

/// Text for jsonrpsee's client; blob frames go to the link on the way past.
struct Receiver {
    incoming: FrameStream,
    link: Arc<BlobLink>,
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.link.close();
    }
}

#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
impl TransportSenderT for Sender {
    type Error = ConnectionGone;

    async fn send(&mut self, msg: String) -> std::result::Result<(), ConnectionGone> {
        self.0.send(Frame::Text(msg)).map_err(|_| ConnectionGone)
    }
}

#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
impl TransportReceiverT for Receiver {
    type Error = ConnectionGone;

    async fn receive(&mut self) -> std::result::Result<ReceivedMessage, ConnectionGone> {
        loop {
            match self.incoming.next().await {
                Some(Frame::Text(text)) => return Ok(ReceivedMessage::Text(text)),
                Some(Frame::Binary(bytes)) => self.link.deliver(bytes),
                None => {
                    self.link.close();
                    return Err(ConnectionGone);
                }
            }
        }
    }
}

/// A client over a transport's two halves. `frames` says whether the other
/// side reads blob frames, or that the client must ask ([`PeerFrames`]);
/// when it does not, pictures travel as the JSON `getBlob`/`putBlob` calls.
/// Natively it needs a tokio runtime, as every `PimbleClient` does; in a
/// browser it runs on `spawn_local`.
pub(crate) fn client_over(out: FrameTx, incoming: FrameStream, url: Url, frames: PeerFrames) -> PimbleClient {
    let peer_reads = match frames {
        PeerFrames::Read => OnceCell::new_with(Some(true)),
        PeerFrames::Unread => OnceCell::new_with(Some(false)),
        PeerFrames::Ask => OnceCell::new(),
    };
    let link = Arc::new(BlobLink::new(out.clone(), peer_reads));
    let receiver = Receiver { incoming, link: Arc::clone(&link) };
    let builder = ClientBuilder::default();
    #[cfg(not(target_arch = "wasm32"))]
    let client = builder.build_with_tokio(Sender(out), receiver);
    #[cfg(target_arch = "wasm32")]
    let client = builder.build_with_wasm(Sender(out), receiver);
    PimbleClient::from_parts(client, url, (frames != PeerFrames::Unread).then_some(link))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use pimble_core::{BlobId, StoreId};
    use pimble_rpc::GetBlobRequest;
    use tokio::sync::mpsc::unbounded_channel;

    fn get() -> BlobCall {
        BlobCall::Get(GetBlobRequest { store_id: StoreId::new(), blob_id: BlobId::new(), offset: 0 })
    }

    #[tokio::test]
    async fn a_call_gets_the_answer_carrying_its_id() {
        let (out, mut sent) = unbounded_channel();
        let link = Arc::new(BlobLink::new(out, OnceCell::new_with(Some(true))));
        let calling = tokio::spawn({
            let link = Arc::clone(&link);
            async move { link.call(get(), Vec::new()).await }
        });
        let Some(Frame::Binary(frame)) = sent.recv().await else { panic!("a blob frame goes out") };
        let request = BlobRequest::decode(frame).unwrap();
        let reply = BlobReply::Read { mime: "image/png".to_string(), offset: 0, total: 3 };
        link.deliver(BlobAnswer { id: request.id + 1, reply: reply.clone(), payload: b"no".to_vec() }.encode());
        link.deliver(BlobAnswer { id: request.id, reply: reply.clone(), payload: b"abc".to_vec() }.encode());
        let (got, payload) = calling.await.unwrap().unwrap();
        assert_eq!(got, reply);
        assert_eq!(payload, b"abc");
        assert!(link.lock().calls.is_empty());
    }

    #[tokio::test]
    async fn a_closed_connection_fails_waiting_and_later_calls() {
        let (out, _sent) = unbounded_channel();
        let link = Arc::new(BlobLink::new(out, OnceCell::new_with(Some(true))));
        let calling = tokio::spawn({
            let link = Arc::clone(&link);
            async move { link.call(get(), Vec::new()).await }
        });
        while link.lock().calls.is_empty() {
            tokio::task::yield_now().await;
        }
        link.close();
        assert!(matches!(calling.await.unwrap(), Err(ClientError::NotConnected)));
        assert!(matches!(link.call(get(), Vec::new()).await, Err(ClientError::NotConnected)));
    }

    #[tokio::test]
    async fn an_error_answer_is_the_servers_error() {
        let (out, mut sent) = unbounded_channel();
        let link = Arc::new(BlobLink::new(out, OnceCell::new_with(Some(true))));
        let calling = tokio::spawn({
            let link = Arc::clone(&link);
            async move { link.call(get(), Vec::new()).await }
        });
        let Some(Frame::Binary(frame)) = sent.recv().await else { panic!("a blob frame goes out") };
        let id = BlobRequest::decode(frame).unwrap().id;
        link.deliver(BlobAnswer::error(id, -32004, "no grant for this document").encode());
        match calling.await.unwrap() {
            Err(ClientError::Server { code, message }) => {
                assert_eq!(code, -32004);
                assert_eq!(message, "no grant for this document");
            }
            other => panic!("expected the server's error, got {other:?}"),
        }
    }
}
