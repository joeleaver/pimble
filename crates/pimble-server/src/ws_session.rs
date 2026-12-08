//! The WebSocket that carries frames (docs/IMAGES_CONTRACT.md, "The binary
//! blob path"). jsonrpsee's server sends text only, so a picture went as
//! base64 in JSON; a client that offers the `pimble.frames.1` subprotocol is
//! served here instead, by the same session the in-process channel and a
//! browser worker's port use (`pimble_rpc::dispatch::session::serve_with`),
//! where blob frames carry pictures' bytes as they are.
//!
//! The layer sits inside the HTTP edge (`crate::auth::AuthLayer`): a request
//! reaches it only once the edge has let it through, with the connection's
//! principal (and an agent's connection) in its extensions, which every call
//! on the socket carries, as jsonrpsee gives them to every call on its own.
//! A request that does not offer the subprotocol goes on to jsonrpsee
//! unchanged, so an older client is served exactly as before. Sockets end
//! when the server stops or hands over (`ServerHandle::stopped`), as
//! jsonrpsee's own do.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};

use futures::{SinkExt, StreamExt};
use http::header::{CONNECTION, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_KEY, SEC_WEBSOCKET_PROTOCOL, SEC_WEBSOCKET_VERSION, UPGRADE};
use http::{HeaderMap, Method, StatusCode};
use jsonrpsee::core::BoxError;
use jsonrpsee::server::{HttpBody, HttpRequest, HttpResponse, ServerHandle};
use pimble_rpc::dispatch::session::Limits;
use pimble_rpc::{Frame, FRAMES_SUBPROTOCOL};
use tokio::sync::{watch, Semaphore};
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;
use tower::{Layer, Service};

use crate::handler::RpcHandler;

/// What a socket is served with: the handler, set before the server starts
/// listening, and the server's handle, whose stop ends the socket, set as it
/// starts (a socket that opens in between waits for it).
pub(crate) struct Serving {
    handler: OnceLock<Arc<RpcHandler>>,
    handle: watch::Sender<Option<ServerHandle>>,
}

impl Serving {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self { handler: OnceLock::new(), handle: watch::channel(None).0 })
    }

    pub(crate) fn set_handler(&self, handler: Arc<RpcHandler>) {
        let _ = self.handler.set(handler);
    }

    pub(crate) fn set_handle(&self, handle: ServerHandle) {
        self.handle.send_replace(Some(handle));
    }

    /// Resolves once the server has stopped (or handed over).
    async fn stopped(&self) {
        let mut handles = self.handle.subscribe();
        let handle = match handles.wait_for(Option::is_some).await {
            Ok(handle) => handle.clone(),
            // The server was dropped without starting.
            Err(_) => return,
        };
        if let Some(handle) = handle {
            handle.stopped().await;
        }
    }
}

/// How many frames sockets may be open at once: the same number as
/// jsonrpsee's own limit on connections, which this server keeps at its
/// default. jsonrpsee cannot count them with its own: it counts a TCP
/// connection until its HTTP service is done with it, which for a socket
/// served here is the moment the upgrade is handed over, and its count is
/// not shared with a middleware. So they are counted here, against a limit
/// of the same size, and each socket is held to `Limits::NETWORK` (a
/// message's size, calls and blob frames in flight) as each of jsonrpsee's
/// connections is to its own limits.
const MAX_SOCKETS: usize = 100;

/// Serves WebSocket upgrades that offer `pimble.frames.1`.
#[derive(Clone)]
pub(crate) struct FramesLayer {
    serving: Arc<Serving>,
    sockets: Arc<Semaphore>,
}

impl FramesLayer {
    pub(crate) fn new(serving: Arc<Serving>) -> Self {
        Self { serving, sockets: Arc::new(Semaphore::new(MAX_SOCKETS)) }
    }
}

impl<S> Layer<S> for FramesLayer {
    type Service = FramesService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        FramesService { inner, serving: Arc::clone(&self.serving), sockets: Arc::clone(&self.sockets) }
    }
}

#[derive(Clone)]
pub(crate) struct FramesService<S> {
    inner: S,
    serving: Arc<Serving>,
    sockets: Arc<Semaphore>,
}

/// Whether `headers` (of a `GET`) ask for a WebSocket of version 13 with the
/// frames subprotocol among those offered.
fn asks_for_frames(method: &Method, headers: &HeaderMap) -> bool {
    let has_token = |name, token: &str| {
        headers.get_all(name).iter().filter_map(|value| value.to_str().ok()).flat_map(|value| value.split(',')).any(|item| item.trim().eq_ignore_ascii_case(token))
    };
    method == Method::GET
        && has_token(UPGRADE, "websocket")
        && headers.get(SEC_WEBSOCKET_VERSION).is_some_and(|version| version == "13")
        && headers.contains_key(SEC_WEBSOCKET_KEY)
        && has_token(SEC_WEBSOCKET_PROTOCOL, FRAMES_SUBPROTOCOL)
}

fn plain(status: StatusCode, body: &'static str) -> HttpResponse {
    HttpResponse::builder().status(status).body(HttpBody::from(body)).expect("a status and a static body always build")
}

/// The socket reads more than a message may be
/// (`pimble_rpc::message_limit::TRANSPORT_MESSAGE_BYTES`), so a request just
/// over `MAX_MESSAGE_BYTES` reaches the session, which answers it with
/// "Request is too big" ([`Limits::NETWORK`]); only a message over the
/// transport's own limit ends the connection.
fn config() -> WebSocketConfig {
    let mut config = WebSocketConfig::default();
    config.max_message_size = Some(pimble_rpc::message_limit::TRANSPORT_MESSAGE_BYTES);
    config.max_frame_size = Some(pimble_rpc::message_limit::TRANSPORT_MESSAGE_BYTES);
    config
}

impl<S, B> Service<HttpRequest<B>> for FramesService<S>
where
    S: Service<HttpRequest<B>, Response = HttpResponse> + Send + 'static,
    S::Error: Into<BoxError> + 'static,
    S::Future: Send + 'static,
    B: Send + 'static,
{
    type Response = HttpResponse;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<HttpResponse, BoxError>> + Send + 'static>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, mut request: HttpRequest<B>) -> Self::Future {
        if !asks_for_frames(request.method(), request.headers()) {
            let answer = self.inner.call(request);
            return Box::pin(async move { answer.await.map_err(Into::into) });
        }
        let serving = Arc::clone(&self.serving);
        let Some(handler) = serving.handler.get().cloned() else {
            return Box::pin(async { Ok(plain(StatusCode::SERVICE_UNAVAILABLE, "the Pimble server has not started\n")) });
        };
        let Ok(permit) = Arc::clone(&self.sockets).try_acquire_owned() else {
            return Box::pin(async { Ok(plain(StatusCode::SERVICE_UNAVAILABLE, "too many connections\n")) });
        };
        let Some(on_upgrade) = request.extensions_mut().remove::<hyper::upgrade::OnUpgrade>() else {
            return Box::pin(async { Ok(plain(StatusCode::BAD_REQUEST, "this connection cannot be upgraded\n")) });
        };
        let accept = derive_accept_key(request.headers()[SEC_WEBSOCKET_KEY].as_bytes());
        // The principal (and an agent's connection) the edge attached.
        let ext = request.extensions().clone();
        tokio::spawn(async move {
            let _permit = permit;
            match on_upgrade.await {
                Ok(upgraded) => {
                    let socket = WebSocketStream::from_raw_socket(hyper_util::rt::TokioIo::new(upgraded), Role::Server, Some(config())).await;
                    serve(handler, ext, socket, &serving).await;
                }
                Err(e) => tracing::debug!("a WebSocket upgrade did not complete: {e}"),
            }
        });
        let response = HttpResponse::builder()
            .status(StatusCode::SWITCHING_PROTOCOLS)
            .header(CONNECTION, "Upgrade")
            .header(UPGRADE, "websocket")
            .header(SEC_WEBSOCKET_ACCEPT, accept)
            .header(SEC_WEBSOCKET_PROTOCOL, FRAMES_SUBPROTOCOL)
            .body(HttpBody::empty())
            .expect("static headers always build");
        Box::pin(async move { Ok(response) })
    }
}

/// Serve one socket until the client goes or the server stops.
async fn serve<T>(handler: Arc<RpcHandler>, ext: http::Extensions, socket: WebSocketStream<T>, serving: &Serving)
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (sink, stream) = socket.split();
    let sink = Arc::new(tokio::sync::Mutex::new(sink));
    let incoming = futures::stream::unfold(stream, |mut stream| async move {
        loop {
            match stream.next().await? {
                Ok(Message::Text(text)) => return Some((Frame::Text(text), stream)),
                Ok(Message::Binary(bytes)) => return Some((Frame::Binary(bytes), stream)),
                // tungstenite answers pings itself.
                Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => continue,
                Ok(Message::Close(_)) => return None,
                Err(e) => {
                    tracing::debug!("a client's WebSocket ended: {e}");
                    return None;
                }
            }
        }
    });
    let send = {
        let sink = Arc::clone(&sink);
        move |frame: Frame| {
            let sink = Arc::clone(&sink);
            async move {
                let message = match frame {
                    Frame::Text(text) => Message::Text(text),
                    Frame::Binary(bytes) => Message::Binary(bytes),
                };
                // The session sends one frame at a time, so the lock is never
                // contended: it only lets each send own the sink while it
                // waits.
                sink.lock().await.send(message).await.is_ok()
            }
        }
    };
    tokio::select! {
        () = pimble_rpc::dispatch::session::serve_with(handler, ext, Box::pin(incoming), send, Limits::NETWORK) => {}
        () = serving.stopped() => {}
    }
    let _ = sink.lock().await.close().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upgrade(protocols: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(UPGRADE, "websocket".parse().unwrap());
        headers.insert(CONNECTION, "Upgrade".parse().unwrap());
        headers.insert(SEC_WEBSOCKET_VERSION, "13".parse().unwrap());
        headers.insert(SEC_WEBSOCKET_KEY, "dGhlIHNhbXBsZSBub25jZQ==".parse().unwrap());
        if !protocols.is_empty() {
            headers.insert(SEC_WEBSOCKET_PROTOCOL, protocols.parse().unwrap());
        }
        headers
    }

    #[test]
    fn only_an_upgrade_offering_frames_is_taken() {
        assert!(asks_for_frames(&Method::GET, &upgrade("pimble.frames.1")));
        assert!(asks_for_frames(&Method::GET, &upgrade("chat, pimble.frames.1")));
        // Everything else goes on to jsonrpsee: an older client, another
        // subprotocol, a POST.
        assert!(!asks_for_frames(&Method::GET, &upgrade("")));
        assert!(!asks_for_frames(&Method::GET, &upgrade("pimble.frames.2")));
        assert!(!asks_for_frames(&Method::POST, &upgrade("pimble.frames.1")));
        let mut old_version = upgrade("pimble.frames.1");
        old_version.insert(SEC_WEBSOCKET_VERSION, "8".parse().unwrap());
        assert!(!asks_for_frames(&Method::GET, &old_version));
    }
}
