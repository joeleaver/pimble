//! `pimble-mcp` over stdio as a pipe to the server's `/mcp`
//! (docs/MCP_CONTRACT.md, "One MCP for every agent", item 7).
//!
//! The process joins or starts the Pimble server by the usual rule
//! (`pimble_server::local`), then forwards each JSON-RPC message from stdin to
//! `http://<server>/mcp` with the agent's key and writes what comes back to
//! stdout. It holds no documents: the server's process does, once per agent.
//! When this process started the server, it is also the host every other
//! agent's HTTP session reaches, until it exits.
//!
//! When the server moves (handed over to the app) the next one answers 404 for
//! the old session and rmcp's client transport starts a new one with the
//! client's own `initialize`, so the client never sees it. When no server
//! answers at all, the pipe joins or starts one again (within 10 seconds) and
//! replays that `initialize` itself. A request that never reached a server is
//! sent to the next one; a request the lost server took and never answered is
//! answered with a sentence to try again, never sent twice, since that server
//! may have done it.

use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use pimble_server::{local, PimbleServer};
use rmcp::model::{ClientJsonRpcMessage, ClientNotification, ClientRequest, ErrorData, JsonRpcError, RequestId, ServerJsonRpcMessage};
use rmcp::transport::async_rw::AsyncRwTransport;
use rmcp::transport::streamable_http_client::{AuthRequiredError, StreamableHttpClientTransportConfig};
use rmcp::transport::{StreamableHttpClientTransport, Transport};
use rmcp::{RoleClient, RoleServer};
use tokio::sync::{mpsc, Mutex};

use crate::connection::REMOVED_AGENT;

/// How long the pipe waits for a server to come back, and between tries.
const RECONNECT_WAIT: Duration = Duration::from_secs(10);
/// The pause before joining or starting a server again after losing one.
const RETRY_PAUSE: Duration = Duration::from_millis(500);
/// How long a lost connection's sends in flight have to say why they
/// failed (they end at once when rmcp's worker has quit; this is a bound).
const SETTLE_WAIT: Duration = Duration::from_secs(1);

/// What an unanswered request hears when the server went away under it.
pub const SERVER_MOVED: &str = "Pimble's server stopped while this call was running; try it again.";

/// Pipe stdio to the server's `/mcp` as the agent whose `key` this is, until
/// stdin closes.
pub async fn run(key: String) {
    let (stdin, stdout) = rmcp::transport::stdio();
    let down = AsyncRwTransport::<RoleServer, _, _>::new_server(stdin, stdout);
    let owned: Arc<Mutex<Option<PimbleServer>>> = Arc::default();
    let reach = {
        let owned = owned.clone();
        move || {
            let owned = owned.clone();
            async move {
                ensure_server(&mut *owned.lock().await).await?;
                Ok(format!("http://{}{}", local::server_addr(), pimble_server::mcp_http::PATH))
            }
        }
    };
    pipe(down, key, reach).await;
    local::shut_down(&mut *owned.lock().await).await;
}

/// The pipe between `down` (the client) and the `/mcp` endpoint `reach`
/// answers (joining or starting its server first), until the client leaves.
pub async fn pipe<D, R, F>(mut down: D, key: String, mut reach: R)
where
    D: Transport<RoleServer>,
    R: FnMut() -> F,
    F: Future<Output = Result<String, String>>,
{
    let mut state = PipeState::default();
    loop {
        let reached = tokio::time::timeout(RECONNECT_WAIT, reach()).await;
        let lost = match reached {
            Ok(Ok(url)) => {
                let config = StreamableHttpClientTransportConfig::with_uri(url).auth_header(key.clone());
                match state.run(&mut down, StreamableHttpClientTransport::from_config(config)).await {
                    Ended::ClientLeft => return,
                    Ended::Lost { sentence, forwarded } => {
                        tracing::warn!("lost Pimble's server: {sentence}");
                        if forwarded {
                            // It was working: try again at once, briefly paused.
                            if !state.answer_unanswered(&mut down, &sentence).await {
                                return;
                            }
                            tokio::time::sleep(RETRY_PAUSE).await;
                            continue;
                        }
                        sentence
                    }
                }
            }
            Ok(Err(e)) => e,
            Err(_) => "Pimble's server did not come back within 10 seconds.".to_string(),
        };
        // Nothing got through: answer the client with why, for a while, then try again.
        if !state.wait_for_client(&mut down, &lost).await {
            return;
        }
    }
}

/// Join the server, or start it here (opening the saved stores, as the app
/// does) when none runs.
async fn ensure_server(owned: &mut Option<PimbleServer>) -> Result<(), String> {
    // The server this process runs serves until it hands over: losing one
    // agent's connection (its key removed) is no reason to stop every agent's.
    if owned.is_some() && !local::is_handed_over() {
        return Ok(());
    }
    let had = owned.is_some();
    let service = local::reconnect(owned).await.map_err(|e| format!("Pimble's server could not be reached or started: {e}"))?;
    if owned.is_some() && !had {
        crate::connection::open_saved_stores(&service).await;
    }
    Ok(())
}

enum Ended {
    ClientLeft,
    /// The server was lost, saying `sentence`; `forwarded` is whether any
    /// message got through on this connection first.
    Lost { sentence: String, forwarded: bool },
}

/// What a message that could not be sent says to its client.
fn failure_sentence(e: &(dyn std::error::Error + 'static)) -> String {
    let mut source = Some(e);
    while let Some(err) = source {
        if err.downcast_ref::<AuthRequiredError>().is_some() {
            return REMOVED_AGENT.to_string();
        }
        if err.to_string().contains(pimble_server::mcp_http::NOT_SERVED) {
            return pimble_server::mcp_http::NOT_SERVED.to_string();
        }
        source = err.source();
    }
    SERVER_MOVED.to_string()
}

#[derive(Default)]
struct PipeState {
    /// The client's `initialize`, replayed on a new connection.
    init: Option<ClientJsonRpcMessage>,
    /// Whether the client has had its answer to `init`.
    init_answered: bool,
    /// Whether the client said `initialized` after it.
    initialized: bool,
    /// Requests sent up and not answered yet.
    unanswered: HashSet<RequestId>,
    /// Requests that never reached a server (it was gone): sent again on the
    /// next connection, answered with why if there is none.
    held: Vec<ClientJsonRpcMessage>,
}

impl PipeState {
    fn init_id(&self) -> Option<RequestId> {
        match &self.init {
            Some(ClientJsonRpcMessage::Request(r)) => Some(r.id.clone()),
            _ => None,
        }
    }

    /// Forward both ways over `up` until the client leaves or `up` fails.
    async fn run<D, U>(&mut self, down: &mut D, mut up: U) -> Ended
    where
        D: Transport<RoleServer>,
        U: Transport<RoleClient>,
    {
        let (sent_tx, mut sent_rx) = mpsc::unbounded_channel::<Sent>();
        // Sends not yet reported on `sent_rx`.
        let mut in_flight = 0usize;
        let mut forwarded = false;
        match (self.init.clone(), self.init_answered) {
            (Some(init), true) => {
                if let Err(sentence) = self.replay(&mut up, init).await {
                    let _ = up.close().await;
                    return Ended::Lost { sentence, forwarded };
                }
                forwarded = true;
            }
            // The client still waits for its answer: send it as its own.
            (Some(init), false) => {
                in_flight += 1;
                send_up(&mut up, init, &sent_tx);
            }
            (None, _) => {}
        }
        for message in std::mem::take(&mut self.held) {
            self.note(&message);
            in_flight += 1;
            send_up(&mut up, message, &sent_tx);
        }
        let ended = loop {
            tokio::select! {
                from_client = down.receive() => {
                    let Some(message) = from_client else { break Ended::ClientLeft };
                    self.note(&message);
                    in_flight += 1;
                    send_up(&mut up, message, &sent_tx);
                }
                from_server = up.receive() => {
                    let Some(message) = from_server else {
                        // rmcp's worker quit. Why is in the sends it failed,
                        // which may report after this: let them settle.
                        let mut sentence = SERVER_MOVED.to_string();
                        let settle = tokio::time::sleep(SETTLE_WAIT);
                        tokio::pin!(settle);
                        while in_flight > 0 {
                            tokio::select! {
                                _ = &mut settle => break,
                                Some(sent) = sent_rx.recv() => {
                                    in_flight -= 1;
                                    if let Some((message, why)) = sent.failed {
                                        self.failed(message, &why);
                                        if sentence == SERVER_MOVED {
                                            sentence = why;
                                        }
                                    }
                                }
                            }
                        }
                        break Ended::Lost { sentence, forwarded };
                    };
                    forwarded = true;
                    let id = match &message {
                        ServerJsonRpcMessage::Response(r) => Some(r.id.clone()),
                        ServerJsonRpcMessage::Error(JsonRpcError { id, .. }) => id.clone(),
                        _ => None,
                    };
                    if let Some(id) = id {
                        if Some(&id) == self.init_id().as_ref() {
                            self.init_answered = true;
                        }
                        self.unanswered.remove(&id);
                    }
                    if down.send(message).await.is_err() {
                        break Ended::ClientLeft;
                    }
                }
                Some(sent) = sent_rx.recv() => {
                    in_flight -= 1;
                    if let Some((message, sentence)) = sent.failed {
                        self.failed(message, &sentence);
                        break Ended::Lost { sentence, forwarded };
                    }
                }
            }
        };
        // Sends that failed alongside the one that ended it.
        while let Ok(sent) = sent_rx.try_recv() {
            if let Some((message, sentence)) = sent.failed {
                self.failed(message, &sentence);
            }
        }
        let _ = up.close().await;
        ended
    }

    /// `message` never reached the server, which said `sentence` (or was not
    /// there). A request is held for the next server, which it is safe to
    /// send to since no server ran it; one refused for a removed agent stays
    /// to be answered so. An `initialize` waits for the next connection as it
    /// is, and a notification is dropped (`initialized` is replayed).
    fn failed(&mut self, message: ClientJsonRpcMessage, sentence: &str) {
        let ClientJsonRpcMessage::Request(r) = &message else { return };
        if Some(&r.id) == self.init_id().as_ref() || sentence == REMOVED_AGENT {
            return;
        }
        self.unanswered.remove(&r.id);
        self.held.push(message);
    }

    /// Remember what a new connection must replay, and which requests await
    /// an answer.
    fn note(&mut self, message: &ClientJsonRpcMessage) {
        match message {
            ClientJsonRpcMessage::Request(r) => {
                if matches!(r.request, ClientRequest::InitializeRequest(_)) {
                    self.init = Some(message.clone());
                    self.init_answered = false;
                    self.initialized = false;
                } else {
                    self.unanswered.insert(r.id.clone());
                }
            }
            ClientJsonRpcMessage::Notification(n) if matches!(n.notification, ClientNotification::InitializedNotification(_)) => {
                self.initialized = true;
            }
            _ => {}
        }
    }

    /// Start a session on a new connection with the client's own
    /// `initialize`, swallowing its answer (the client has one already).
    async fn replay<U: Transport<RoleClient>>(&mut self, up: &mut U, init: ClientJsonRpcMessage) -> Result<(), String> {
        let Some(id) = self.init_id() else { return Ok(()) };
        up.send(init).await.map_err(|e| failure_sentence(&e))?;
        loop {
            match tokio::time::timeout(RECONNECT_WAIT, up.receive()).await {
                Ok(Some(ServerJsonRpcMessage::Response(r))) if r.id == id => break,
                Ok(Some(ServerJsonRpcMessage::Error(e))) if e.id.as_ref() == Some(&id) => return Err(e.error.message.to_string()),
                Ok(Some(_)) => continue,
                _ => return Err(SERVER_MOVED.to_string()),
            }
        }
        if self.initialized {
            let note = ClientJsonRpcMessage::notification(ClientNotification::InitializedNotification(Default::default()));
            up.send(note).await.map_err(|e| failure_sentence(&e))?;
        }
        Ok(())
    }

    /// Answer every request the lost server never answered with `sentence`.
    /// False when the client has gone.
    async fn answer_unanswered<D: Transport<RoleServer>>(&mut self, down: &mut D, sentence: &str) -> bool {
        for id in std::mem::take(&mut self.unanswered) {
            let error = ServerJsonRpcMessage::error(ErrorData::internal_error(sentence.to_string(), None), Some(id));
            if down.send(error).await.is_err() {
                return false;
            }
        }
        true
    }

    /// With no server to reach: answer each request the client sends, and
    /// its `initialize` if it has had no answer, with `sentence` for
    /// [`RECONNECT_WAIT`] (or until it sends a new
    /// `initialize`, which only a server can answer), then let the pipe try
    /// again. False when the client has gone.
    async fn wait_for_client<D: Transport<RoleServer>>(&mut self, down: &mut D, sentence: &str) -> bool {
        for message in std::mem::take(&mut self.held) {
            self.note(&message);
        }
        // A client still waiting to start hears why it cannot; it starts
        // again with a new `initialize` if it wants to.
        if let (Some(id), false) = (self.init_id(), self.init_answered) {
            self.init = None;
            self.unanswered.insert(id);
        }
        if !self.answer_unanswered(down, sentence).await {
            return false;
        }
        let deadline = tokio::time::sleep(RECONNECT_WAIT);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = &mut deadline => return true,
                from_client = down.receive() => {
                    let Some(message) = from_client else { return false };
                    self.note(&message);
                    if self.init.is_some() && !self.init_answered {
                        return true;
                    }
                    if !self.answer_unanswered(down, sentence).await {
                        return false;
                    }
                }
            }
        }
    }
}

/// Send `message` up without waiting for it (a long tool call must not hold
/// the next message back); a failure comes back on `failed`.
///
/// Messages reach the server in the order the client sent them: rmcp's
/// transport queues a message only when its send future first runs, and
/// spawned tasks may run in any order (tokio's LIFO slot runs the newest
/// first), which once posted `tools/list` where rmcp expected
/// `initialized`. So the future is polled once here, before the next
/// message's, which queues it (rmcp's queue is a tokio channel, whose
/// waiters are served first come, first served, should it be full;
/// `unconstrained` keeps tokio's budget from returning early), and only
/// the wait for its answer is spawned. Every send reports once on `sent`.
fn send_up<U: Transport<RoleClient>>(up: &mut U, message: ClientJsonRpcMessage, sent: &mpsc::UnboundedSender<Sent>) {
    let mut sending = Box::pin(tokio::task::unconstrained(up.send(message.clone())));
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    let sent = sent.clone();
    let report = move |message: ClientJsonRpcMessage, result: Result<(), &(dyn std::error::Error + 'static)>| {
        let failed = result.err().map(|e| {
            tracing::debug!("a message did not reach Pimble's server: {e}");
            (message, failure_sentence(e))
        });
        let _ = sent.send(Sent { failed });
    };
    match sending.as_mut().poll(&mut context) {
        std::task::Poll::Ready(result) => report(message, result.as_ref().map(|_| ()).map_err(|e| e as _)),
        std::task::Poll::Pending => {
            tokio::spawn(async move {
                let result = sending.await;
                report(message, result.as_ref().map(|_| ()).map_err(|e| e as _));
            });
        }
    }
}

/// A send's end: the message and what its server said when it failed.
struct Sent {
    failed: Option<(ClientJsonRpcMessage, String)>,
}

#[cfg(test)]
#[path = "bridge_tests.rs"]
mod tests;
