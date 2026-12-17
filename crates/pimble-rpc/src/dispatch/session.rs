//! A whole JSON-RPC connection with no transport and no runtime.
//!
//! [`serve`] reads frames from a stream, answers through the dispatch and
//! writes frames back. Text frames are JSON-RPC: method calls (one at a
//! time or in a batch), subscriptions with their notifications and
//! unsubscribes, what jsonrpsee's client sends and expects. Binary frames
//! are blob frames, answered through [`super::blobs::answer`]
//! (docs/IMAGES_CONTRACT.md "The binary blob path"), and the session answers
//! [`crate::BLOB_FRAMES_METHOD`] itself, so a client on a transport with no
//! handshake (a worker's port) can ask whether it may send them. It runs every call of the
//! connection inside its own future (no `spawn`), so it needs nothing of
//! the host but something to poll it: a tokio task natively, a
//! `spawn_local` in a browser's worker.
//!
//! [`channel`] makes an in-process connection (`PimbleClient::in_process`
//! is its client half); a browser's worker serves a `MessagePort` and the
//! desktop's server a WebSocket the same way, with [`serve_with`].
//!
//! [`Limits`] bound what one connection may ask of the server: a WebSocket
//! (any client on the network) is held to [`crate::MAX_MESSAGE_BYTES`] a
//! message, answered as jsonrpsee answered it
//! ([`crate::message_limit`]), and every connection to a number of calls
//! and blob frames in flight, past which the session stops reading until
//! one is answered.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::Arc;

use futures::stream::{FuturesUnordered, SelectAll};
use futures::future::Either;
use futures::{FutureExt, Stream, StreamExt};
use jsonrpsee::types::error::ErrorCode;
use jsonrpsee::types::response::{SubscriptionPayload, SubscriptionPayloadError, SubscriptionResponse};
use jsonrpsee::types::{ErrorObject, ErrorObjectOwned, Id, Notification, Params, Request, Response, ResponsePayload, SubscriptionId};
use serde_json::value::RawValue;
use tokio::sync::{mpsc, oneshot};

use super::blobs::BlobApi;
use super::{BoxFuture, Decision, Extensions, MethodKind, SubscriptionMessage, SubscriptionResult};
use crate::blob_frame::Frame;
use crate::message_limit::{answer_to_too_big, too_big_response_error};
use crate::PimbleApiServer;

/// How many calls (a batch counts as one) and blob frames one connection may
/// have in flight before the session stops reading it: jsonrpsee's client
/// keeps at most this many requests open (its `max_concurrent_requests`),
/// so a Pimble client is never held back by it.
pub const MAX_IN_FLIGHT: usize = 256;

/// What one connection may ask of the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The largest text message taken or sent; `None` for no limit.
    pub max_message_bytes: Option<usize>,
    /// How many calls and blob frames may be in flight at once; past it the
    /// session reads nothing more from the connection until one is
    /// answered, so a transport that applies backpressure (a socket) slows
    /// the client down.
    pub max_in_flight: usize,
}

impl Limits {
    /// A connection within the process or the browser (the in-process
    /// channel, a worker's port): no limit on a message, as before there
    /// was a session.
    pub const LOCAL: Limits = Limits { max_message_bytes: None, max_in_flight: MAX_IN_FLIGHT };

    /// A connection over the network (a WebSocket), from any client the
    /// HTTP edge admitted: [`crate::MAX_MESSAGE_BYTES`] a message, as
    /// jsonrpsee's server held it to.
    pub const NETWORK: Limits = Limits { max_message_bytes: Some(crate::MAX_MESSAGE_BYTES as usize), max_in_flight: MAX_IN_FLIGHT };
}

/// The client's half of an in-process connection: what it writes to the
/// server and what it reads back, frames both ways.
#[derive(Debug)]
pub struct ClientEnd {
    pub to_server: mpsc::UnboundedSender<Frame>,
    pub from_server: mpsc::UnboundedReceiver<Frame>,
}

/// The server's half: hand it to [`serve`].
#[derive(Debug)]
pub struct ServerEnd {
    pub from_client: mpsc::UnboundedReceiver<Frame>,
    pub to_client: mpsc::UnboundedSender<Frame>,
}

/// An in-process connection's two ends.
pub fn channel() -> (ClientEnd, ServerEnd) {
    let (to_server, from_client) = mpsc::unbounded_channel();
    let (to_client, from_server) = mpsc::unbounded_channel();
    (ClientEnd { to_server, from_server }, ServerEnd { from_client, to_client })
}

/// Serve one connection on `end` until the client drops its end, with
/// [`Limits::LOCAL`]. Every call carries `ext` (the connection's principal,
/// attached by the caller).
pub async fn serve<S: PimbleApiServer + BlobApi>(server: Arc<S>, ext: Extensions, end: ServerEnd) {
    serve_limited(server, ext, end, Limits::LOCAL).await
}

/// [`serve`] with `limits`.
pub async fn serve_limited<S: PimbleApiServer + BlobApi>(server: Arc<S>, ext: Extensions, end: ServerEnd, limits: Limits) {
    let ServerEnd { from_client, to_client } = end;
    let incoming = futures::stream::unfold(from_client, |mut rx| async move { rx.recv().await.map(|frame| (frame, rx)) });
    serve_with(server, ext, Box::pin(incoming), move |frame| std::future::ready(to_client.send(frame).is_ok()), limits).await
}

/// Serve one connection: frames from `incoming`, answers to `send` (which
/// resolves to `false` once the client has gone). Ends when either does.
/// Nothing more is read while a send waits (the calls already in flight go
/// on), or while `limits.max_in_flight`
/// calls are, so a transport that applies backpressure (a socket) slows the
/// connection down rather than queueing.
pub async fn serve_with<S, Fut>(
    server: Arc<S>,
    ext: Extensions,
    incoming: impl Stream<Item = Frame> + Unpin,
    mut send: impl FnMut(Frame) -> Fut,
    limits: Limits,
) where
    S: PimbleApiServer + BlobApi,
    Fut: Future<Output = bool>,
{
    let mut incoming = incoming.fuse();
    let mut connection = Connection {
        server,
        ext,
        limits,
        in_flight: 0,
        tasks: FuturesUnordered::new(),
        streams: SelectAll::new(),
        subscriptions: HashMap::new(),
        next_key: 0,
    };
    loop {
        let mut next = if connection.in_flight < limits.max_in_flight.max(1) {
            Either::Left(incoming.next())
        } else {
            // Read again once a call in flight has been answered.
            Either::Right(futures::future::pending().fuse())
        };
        let out = futures::select! {
            frame = next => match frame {
                Some(Frame::Text(text)) => connection.received(&text),
                Some(Frame::Binary(bytes)) => connection.blob(bytes),
                None => break,
            },
            done = connection.tasks.select_next_some() => connection.finished(done),
            item = connection.streams.select_next_some() => connection.notify(item),
        };
        let mut out = VecDeque::from(out);
        while let Some(frame) = out.pop_front() {
            let mut sent = std::pin::pin!(send(frame).fuse());
            // The calls in flight go on while a write waits. One of them may
            // hold a lock, or be handed one it is queued for, that every
            // other connection needs: left unpolled, it would keep it until
            // this client reads again. Their answers wait their turn, no
            // more of them than there are calls in flight and subscriptions.
            loop {
                futures::select! {
                    ok = sent => {
                        if !ok {
                            return;
                        }
                        break;
                    }
                    done = connection.tasks.select_next_some() => out.extend(connection.finished(done)),
                }
            }
        }
    }
}

/// A batch's answers as one message. Answers over `limit` together are each
/// replaced with jsonrpsee's "The batch response was too large", naming
/// its own id, so every call of the batch fails rather than the connection.
fn batch_answer(answers: Vec<(Id<'static>, String)>, limit: Option<usize>) -> Option<String> {
    if answers.is_empty() {
        return None;
    }
    let joined = |texts: Vec<String>| format!("[{}]", texts.join(","));
    let len: usize = answers.iter().map(|(_, text)| text.len() + 1).sum::<usize>() + 1;
    match limit {
        Some(limit) if len > limit => {
            let error = jsonrpsee::types::error::reject_too_big_batch_response(limit);
            Some(joined(answers.into_iter().filter_map(|(id, _)| response(id, Err(error.clone()))).collect()))
        }
        _ => Some(joined(answers.into_iter().map(|(_, text)| text).collect())),
    }
}

#[cfg(not(target_arch = "wasm32"))]
type BoxStream<T> = futures::stream::BoxStream<'static, T>;
#[cfg(target_arch = "wasm32")]
type BoxStream<T> = futures::stream::LocalBoxStream<'static, T>;

/// What one of a connection's futures finished with.
enum Done {
    /// Text to send (a call's or a batch's answer); counted in flight.
    Text(Option<String>),
    /// A blob frame's answer; counted in flight.
    Answer(Frame),
    /// A subscribe method's decision.
    Decided { key: u64, id: Id<'static>, decision: Option<Decision>, messages: mpsc::Receiver<SubscriptionMessage> },
    /// A subscribe method finished.
    Ran { key: u64, result: SubscriptionResult },
}

struct Live {
    id: SubscriptionId<'static>,
    notification: &'static str,
    unsubscribe: &'static str,
    /// Dropped to end the subscription's stream; `None` until the server
    /// has accepted it.
    cancel: Option<oneshot::Sender<()>>,
    /// The subscribe method has finished (`Done::Ran`).
    ran: bool,
    /// The stream of its messages has ended (every sink dropped).
    drained: bool,
}

impl Live {
    /// Whether nothing more can be said of it: its method has finished and
    /// its stream has ended. Either can come first: a method that ends the
    /// subscription with an error drops its sink as it returns, and the
    /// error is sent when `Done::Ran` comes, so the entry must outlive
    /// whichever of the two is heard first.
    fn over(&self) -> bool {
        self.ran && self.drained
    }
}

struct Connection<S> {
    server: Arc<S>,
    ext: Extensions,
    limits: Limits,
    /// Calls and blob frames pushed to `tasks` and not answered yet.
    in_flight: usize,
    tasks: FuturesUnordered<BoxFuture<'static, Done>>,
    streams: SelectAll<BoxStream<(u64, Option<SubscriptionMessage>)>>,
    /// Subscriptions by key (from the subscribe call; accepted once `cancel`
    /// is set); the subscription id on the wire is the key.
    subscriptions: HashMap<u64, Live>,
    next_key: u64,
}

fn text_of<T: serde::Serialize>(value: &T) -> Option<String> {
    serde_json::to_string(value).ok()
}

fn response(id: Id<'_>, answer: Result<Box<RawValue>, ErrorObjectOwned>) -> Option<String> {
    let payload = match answer {
        Ok(result) => ResponsePayload::success(result),
        Err(e) => ResponsePayload::error(e),
    };
    text_of(&Response::new(payload, id))
}

/// [`response`], replaced with "Response is too big" naming the same id
/// when it is over `limit`, as jsonrpsee's server replaced it.
fn limited_response(id: Id<'_>, answer: Result<Box<RawValue>, ErrorObjectOwned>, limit: Option<usize>) -> Option<String> {
    let text = response(id.clone(), answer)?;
    match limit {
        Some(limit) if text.len() > limit => response(id, Err(too_big_response_error(limit))),
        _ => Some(text),
    }
}

fn error_response(id: Id<'_>, code: ErrorCode) -> Option<String> {
    response(id, Err(ErrorObject::from(code)))
}

impl<S: PimbleApiServer + BlobApi> Connection<S> {
    /// Push a future that answers a call or a blob frame, counted in
    /// flight until it finishes.
    fn answering(&mut self, answer: BoxFuture<'static, Done>) {
        self.in_flight += 1;
        self.tasks.push(answer);
    }

    /// A blob frame, answered by one of `tasks`.
    fn blob(&mut self, bytes: Vec<u8>) -> Vec<Frame> {
        let (server, ext) = (Arc::clone(&self.server), self.ext.clone());
        self.answering(Box::pin(async move { Done::Answer(super::blobs::answer(&*server, &ext, bytes).await) }));
        Vec::new()
    }

    fn received(&mut self, text: &str) -> Vec<Frame> {
        if let Some(limit) = self.limits.max_message_bytes.filter(|limit| text.len() > *limit) {
            return answer_to_too_big(text, limit).into_iter().map(Frame::Text).collect();
        }
        if text.trim_start().starts_with('[') {
            self.batch(text);
            return Vec::new();
        }
        match serde_json::from_str::<Request>(text) {
            Ok(request) => self.request(request).into_iter().map(Frame::Text).collect(),
            // A notification asks for no answer, and the API has none.
            Err(_) if serde_json::from_str::<Notification<Option<&RawValue>>>(text).is_ok() => Vec::new(),
            Err(e) => {
                let code = if e.is_syntax() || e.is_eof() { ErrorCode::ParseError } else { ErrorCode::InvalidRequest };
                error_response(Id::Null, code).into_iter().map(Frame::Text).collect()
            }
        }
    }

    /// One request. Answered now (an unsubscribe, an unknown method), or
    /// later by one of `tasks`.
    fn request(&mut self, request: Request) -> Option<String> {
        let id = request.id.into_owned();
        let method = request.method.into_owned();
        let params = request.params.map(|p| p.get().to_owned());
        if method == crate::BLOB_FRAMES_METHOD {
            // This session reads blob frames (`Connection::blob`): say which.
            return response(id, super::answer(Ok(crate::BLOB_FRAMES_VERSION)));
        }
        if let Some(api) = super::method(&method) {
            match api.kind {
                MethodKind::Call => {
                    let (server, ext, limit) = (Arc::clone(&self.server), self.ext.clone(), self.limits.max_message_bytes);
                    self.answering(Box::pin(async move {
                        let answer = super::call(&*server, &ext, &method, params.as_deref()).await;
                        Done::Text(limited_response(id, answer, limit))
                    }));
                }
                MethodKind::Subscription { .. } => self.subscribe(id, &method, params),
            }
            return None;
        }
        if let Some(api) = super::unsubscribe_of(&method) {
            return self.unsubscribe(id, api.name, params.as_deref());
        }
        error_response(id, ErrorCode::MethodNotFound)
    }

    fn subscribe(&mut self, id: Id<'static>, method: &str, params: Option<String>) {
        let Some(subscribing) = super::subscribe(Arc::clone(&self.server), self.ext.clone(), method, params) else { return };
        let key = self.next_key;
        self.next_key += 1;
        let super::Subscribing { notification, unsubscribe, run, opening } = subscribing;
        self.tasks.push(Box::pin(run.map(move |result| Done::Ran { key, result })));
        let super::Opening { decision, messages } = opening;
        self.tasks.push(Box::pin(async move { Done::Decided { key, id, decision: decision.await.ok(), messages } }));
        // Remembered with the key until the decision comes.
        self.subscriptions.insert(
            key,
            Live { id: SubscriptionId::Num(key), notification, unsubscribe, cancel: None, ran: false, drained: false },
        );
    }

    fn unsubscribe(&mut self, id: Id<'static>, subscribe: &str, params: Option<&str>) -> Option<String> {
        let params = Params::new(params);
        let sub_id = match params.one::<SubscriptionId>() {
            Ok(sub_id) => sub_id.into_owned(),
            Err(e) => return response(id, Err(e)),
        };
        let unsubscribe_name = super::method(subscribe).and_then(|m| match m.kind {
            MethodKind::Subscription { unsubscribe, .. } => Some(unsubscribe),
            MethodKind::Call => None,
        });
        let key = self
            .subscriptions
            .iter()
            .find(|(_, live)| live.id == sub_id && Some(live.unsubscribe) == unsubscribe_name)
            .map(|(key, _)| *key);
        // Dropping it ends the stream, which drops the receiver: the
        // server's sink reads closed.
        let found = key.and_then(|key| self.subscriptions.remove(&key)).is_some();
        response(id, super::answer(Ok(found)))
    }

    fn finished(&mut self, done: Done) -> Vec<Frame> {
        match done {
            Done::Text(text) => {
                self.in_flight -= 1;
                text.into_iter().map(Frame::Text).collect()
            }
            Done::Answer(frame) => {
                self.in_flight -= 1;
                vec![frame]
            }
            Done::Decided { key, id, decision, messages } => match decision {
                Some(Decision::Accept(reply)) => {
                    let Some(live) = self.subscriptions.get_mut(&key) else {
                        let _ = reply.send(false);
                        return Vec::new();
                    };
                    let (cancel, cancelled) = oneshot::channel();
                    live.cancel = Some(cancel);
                    let answer = response(id, super::answer(Ok(&live.id)));
                    let stream = futures::stream::unfold(messages, |mut rx| async move { rx.recv().await.map(|m| (m, rx)) })
                        .take_until(cancelled)
                        .map(move |m| (key, Some(m)))
                        .chain(futures::stream::once(async move { (key, None) }));
                    self.streams.push(Box::pin(stream));
                    // The answer is written before the server hears it went,
                    // so no notification can come ahead of it.
                    let _ = reply.send(true);
                    answer.into_iter().map(Frame::Text).collect()
                }
                Some(Decision::Reject(err)) => {
                    self.subscriptions.remove(&key);
                    response(id, Err(err)).into_iter().map(Frame::Text).collect()
                }
                // Dropped undecided: jsonrpsee answers so.
                None => {
                    self.subscriptions.remove(&key);
                    error_response(id, ErrorCode::InternalError).into_iter().map(Frame::Text).collect()
                }
            },
            // A subscription that ends with an error says so in a last
            // notification, as jsonrpsee's does; one never accepted has
            // been answered already.
            Done::Ran { key, result } => {
                let Some(live) = self.subscriptions.get_mut(&key) else { return Vec::new() };
                live.ran = true;
                let accepted = live.cancel.is_some();
                let frames = match result {
                    Err(e) if accepted => {
                        let payload = SubscriptionPayloadError { subscription: live.id.clone(), error: e.0 };
                        text_of(&Notification::new(live.notification.into(), payload)).into_iter().map(Frame::Text).collect()
                    }
                    _ => Vec::new(),
                };
                // Ended with an error, nothing more is sent of it, whether
                // or not its stream has drained yet.
                if live.over() || !frames.is_empty() {
                    self.subscriptions.remove(&key);
                }
                frames
            }
        }
    }

    fn notify(&mut self, (key, msg): (u64, Option<SubscriptionMessage>)) -> Vec<Frame> {
        let Some(msg) = msg else {
            // The server dropped every sink, or the client unsubscribed.
            // Kept until its method has finished too: an error it ends with
            // is still to be sent (see [`Live::over`]).
            if let Some(live) = self.subscriptions.get_mut(&key) {
                live.drained = true;
                if live.over() {
                    self.subscriptions.remove(&key);
                }
            }
            return Vec::new();
        };
        let Some(live) = self.subscriptions.get(&key) else { return Vec::new() };
        let payload = SubscriptionPayload { subscription: live.id.clone(), result: msg.as_raw() };
        let Some(text) = text_of(&SubscriptionResponse::new(live.notification.into(), payload)) else { return Vec::new() };
        match self.limits.max_message_bytes {
            // A notification over the limit cannot be sent, and one left out
            // would leave the client believing it has everything: the
            // subscription ends with "Response is too big", as one that
            // fails ends, and the client subscribes again or says so.
            Some(limit) if text.len() > limit => {
                let Some(live) = self.subscriptions.remove(&key) else { return Vec::new() };
                tracing::warn!(notification = live.notification, bytes = text.len(), "a notification over the message limit ends its subscription");
                let payload = SubscriptionPayloadError { subscription: live.id, error: too_big_response_error(limit) };
                text_of(&Notification::new(live.notification.into(), payload)).into_iter().map(Frame::Text).collect()
            }
            _ => vec![Frame::Text(text)],
        }
    }

    /// A batch of calls, answered together. Subscriptions are not taken in a
    /// batch.
    fn batch(&mut self, text: &str) {
        let items: Vec<&RawValue> = match serde_json::from_str(text) {
            Ok(items) => items,
            Err(_) => {
                let answer = error_response(Id::Null, ErrorCode::ParseError);
                self.answering(Box::pin(async move { Done::Text(answer) }));
                return;
            }
        };
        if items.is_empty() {
            let answer = error_response(Id::Null, ErrorCode::InvalidRequest);
            self.answering(Box::pin(async move { Done::Text(answer) }));
            return;
        }
        let limit = self.limits.max_message_bytes;
        // Each answer with the id it answers, so a batch whose answers
        // together are over the limit can still answer each of them.
        let mut answers: Vec<BoxFuture<'static, (Id<'static>, Option<String>)>> = Vec::new();
        for item in items {
            let Ok(request) = serde_json::from_str::<Request>(item.get()) else {
                if serde_json::from_str::<Notification<Option<&RawValue>>>(item.get()).is_err() {
                    let answer = error_response(Id::Null, ErrorCode::InvalidRequest);
                    answers.push(Box::pin(async move { (Id::Null, answer) }));
                }
                continue;
            };
            let id = request.id.into_owned();
            let method = request.method.into_owned();
            let params = request.params.map(|p| p.get().to_owned());
            match super::method(&method).map(|m| m.kind) {
                Some(MethodKind::Call) => {
                    let (server, ext) = (Arc::clone(&self.server), self.ext.clone());
                    answers.push(Box::pin(async move {
                        let answer = super::call(&*server, &ext, &method, params.as_deref()).await;
                        (id.clone(), limited_response(id, answer, limit))
                    }));
                }
                Some(MethodKind::Subscription { .. }) => {
                    let answer = error_response(id.clone(), ErrorCode::InvalidRequest);
                    answers.push(Box::pin(async move { (id, answer) }));
                }
                None => {
                    let answer = match super::unsubscribe_of(&method) {
                        Some(api) => self.unsubscribe(id.clone(), api.name, params.as_deref()),
                        None => error_response(id.clone(), ErrorCode::MethodNotFound),
                    };
                    answers.push(Box::pin(async move { (id, answer) }));
                }
            }
        }
        self.answering(Box::pin(async move {
            let answers: Vec<(Id<'static>, String)> = futures::future::join_all(answers).await.into_iter().filter_map(|(id, answer)| Some((id, answer?))).collect();
            Done::Text(batch_answer(answers, limit))
        }));
    }
}
