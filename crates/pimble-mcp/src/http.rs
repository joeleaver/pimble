//! The tools served over Streamable HTTP at `/mcp`, in the process that runs
//! the Pimble server (docs/MCP_CONTRACT.md, "One MCP for every agent, over HTTP
//! on this computer").
//!
//! The server's edge (`pimble_server::mcp_http`) has already checked `Host`,
//! refused any `Origin` and resolved the agent's key; a request reaching
//! [`endpoint`] carries the agent's `AgentConnection`. Each agent gets one
//! [`AgentHost`]: one `pimble_api::Pimble` holding its documents and one
//! connection to the server presenting its key, shared by every session of
//! that agent, and never by another agent (an agent's API holds what its
//! grants reached). Each MCP session is its own handler over that.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use jsonrpsee::server::{HttpBody, HttpRequest, HttpResponse};
use pimble_api::rpc::RpcBackend;
use pimble_api::{ApiError, Pimble as Api};
use pimble_client::PimbleClient;
use pimble_core::AuthMethod;
use pimble_server::agents::AgentConnection;
use pimble_server::mcp_http::McpEndpoint;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use tokio_util::sync::CancellationToken;
use tower::Service;
use uuid::Uuid;

use crate::connection::agent_refused;
use crate::tools::{AgentShared, Pimble};

/// Sessions one agent may hold at once (each chat holds one).
pub const SESSIONS_PER_AGENT: usize = 64;
/// A session that hears nothing for this long is closed; its client starts
/// a new one when it next calls.
const SESSION_IDLE: Duration = Duration::from_secs(60 * 60);
/// An agent's API (its documents) is dropped this long after its last session.
const AGENT_IDLE: Duration = Duration::from_secs(10 * 60);
/// How often idle and removed agents are looked for.
const REAP_EVERY: Duration = Duration::from_secs(60);
/// The largest request body a tool call may carry (a whole note's Markdown, an
/// SVG to import).
const MAX_REQUEST_BYTES: usize = 64 * 1024 * 1024;
/// How long a call waits to connect to the server as its agent.
const CONNECT_WAIT: Duration = Duration::from_secs(10);

/// Held by each session's handler: the count of an agent's live sessions.
pub struct Lease(Arc<AtomicUsize>);

impl Lease {
    fn take(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count.clone())
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// One agent's share of the host: its API, its sessions, and the HTTP service
/// that makes a handler per session over them.
struct AgentHost {
    key: String,
    connection: AgentConnection,
    shared: AgentShared,
    service: StreamableHttpService<Pimble, LocalSessionManager>,
    /// The sessions themselves, closed when the agent is dropped.
    session_manager: Arc<LocalSessionManager>,
    sessions: Arc<AtomicUsize>,
    idle_since: Mutex<Option<Instant>>,
    /// Ends every session of this agent when it is dropped from the host.
    stop: CancellationToken,
}

/// Every agent served by this process.
#[derive(Default)]
pub struct Hosts {
    agents: Mutex<HashMap<Uuid, Arc<AgentHost>>>,
    reaper: OnceLock<()>,
}

/// The endpoint a server this process runs serves at `/mcp`.
pub fn endpoint() -> McpEndpoint {
    endpoint_over(Arc::new(Hosts::default()))
}

/// The endpoint over `hosts` (tests keep a handle to look inside).
pub fn endpoint_over(hosts: Arc<Hosts>) -> McpEndpoint {
    let closing = hosts.clone();
    McpEndpoint::new(
        move |request| {
            let hosts = hosts.clone();
            async move { hosts.serve(request).await }
        },
        move || closing.close(),
    )
}

impl Hosts {
    async fn serve(self: Arc<Self>, request: HttpRequest<HttpBody>) -> HttpResponse {
        // Only a process that serves agents compiles their plugins' tools: a
        // bridge that never runs the server never does.
        self.reaper.get_or_init(|| {
            crate::tools::warm_plugins();
            tokio::spawn(reap(Arc::downgrade(&self)));
        });
        let connection = request.extensions().get::<AgentConnection>().cloned();
        let key = pimble_server::auth::extract_credential(&request);
        let authority = request.headers().get(http::header::HOST).and_then(|h| h.to_str().ok()).map(str::to_string);
        let (Some(connection), Some(key), Some(authority)) = (connection, key, authority) else {
            // The edge sends nothing else here; say so rather than guess.
            return text(http::StatusCode::UNAUTHORIZED, pimble_server::mcp_http::NEEDS_AGENT_KEY);
        };
        let host = self.host_for(connection, key, &authority);
        *host.idle_since.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let mut service = host.service.clone();
        match service.call(request).await {
            Ok(response) => response.map(HttpBody::new),
            Err(never) => match never {},
        }
    }

    /// The host of the agent `connection` names, made when it has none or its
    /// key changed (a replaced key starts afresh).
    fn host_for(&self, connection: AgentConnection, key: String, authority: &str) -> Arc<AgentHost> {
        let mut agents = self.agents.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(host) = agents.get(&connection.id()) {
            if host.key == key {
                return host.clone();
            }
            host.end();
        }
        let host = Arc::new(AgentHost::new(connection.clone(), key, format!("ws://{authority}")));
        agents.insert(connection.id(), host.clone());
        host
    }

    /// The server stopped: end every agent's sessions and drop its documents.
    fn close(&self) {
        let dropped: Vec<_> = self.agents.lock().unwrap_or_else(|e| e.into_inner()).drain().collect();
        for (_, host) in dropped {
            host.end();
        }
    }

    /// The agents held now.
    pub fn agent_ids(&self) -> Vec<Uuid> {
        self.agents.lock().unwrap_or_else(|e| e.into_inner()).keys().copied().collect()
    }

    /// The API agent `id` reads through, while it is held.
    pub fn api_of(&self, id: Uuid) -> Option<std::sync::Weak<Api>> {
        self.agents.lock().unwrap_or_else(|e| e.into_inner()).get(&id).map(|h| Arc::downgrade(&h.shared.api))
    }

    /// Drop agents whose key stopped working at once, and agents with no
    /// session after `idle` (`now` is when the sweep runs).
    fn sweep(&self, now: Instant, idle: Duration) {
        let mut agents = self.agents.lock().unwrap_or_else(|e| e.into_inner());
        agents.retain(|id, host| {
            let keep = if !host.connection.is_current(&host.key) {
                tracing::info!("agent {id} was removed or its key replaced; its MCP sessions end");
                false
            } else if host.sessions.load(Ordering::SeqCst) > 0 {
                *host.idle_since.lock().unwrap_or_else(|e| e.into_inner()) = None;
                true
            } else {
                let mut since = host.idle_since.lock().unwrap_or_else(|e| e.into_inner());
                let since = *since.get_or_insert(now);
                now.duration_since(since) < idle
            };
            if !keep {
                host.end();
            }
            keep
        });
    }
}

/// Sweep `hosts` every [`REAP_EVERY`] for as long as it lives.
async fn reap(hosts: std::sync::Weak<Hosts>) {
    loop {
        tokio::time::sleep(REAP_EVERY).await;
        let Some(hosts) = hosts.upgrade() else { return };
        hosts.sweep(Instant::now(), AGENT_IDLE);
    }
}

impl AgentHost {
    fn new(connection: AgentConnection, key: String, server_url: String) -> Self {
        let link = Arc::new(AgentLink { url: server_url, key: key.clone(), client: tokio::sync::Mutex::new(None) });
        let client_id = format!("agent:{}", connection.id());
        let shared = AgentShared {
            api: Arc::new(Api::new(RpcBackend::new(LinkConnector(link.clone())), client_id)),
            tool_backend: Some(Arc::new(RpcBackend::new(LinkConnector(link)))),
            last_store: Arc::default(),
        };
        let sessions = Arc::new(AtomicUsize::new(0));
        let stop = CancellationToken::new();
        let factory = {
            let (shared, sessions) = (shared.clone(), sessions.clone());
            move || {
                if sessions.load(Ordering::SeqCst) >= SESSIONS_PER_AGENT {
                    return Err(std::io::Error::other(format!(
                        "This agent has {SESSIONS_PER_AGENT} MCP sessions open already; close a chat and try again."
                    )));
                }
                Ok(Pimble::serving(shared.clone(), Some(Lease::take(&sessions))))
            }
        };
        let mut sessions_manager = LocalSessionManager::default();
        sessions_manager.session_config.keep_alive = Some(SESSION_IDLE);
        let config = StreamableHttpServerConfig::default()
            .with_cancellation_token(stop.clone())
            .with_max_request_body_bytes(MAX_REQUEST_BYTES)
            .enforce_origin_validation();
        let session_manager = Arc::new(sessions_manager);
        let service = StreamableHttpService::new(factory, session_manager.clone(), config);
        Self { key, connection, shared, service, session_manager, sessions, idle_since: Mutex::new(None), stop }
    }

    /// End every session of this agent: each handler, and the API it holds,
    /// is dropped (cancelling the service stops its streams, not its sessions).
    fn end(&self) {
        self.stop.cancel();
        let manager = self.session_manager.clone();
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        runtime.spawn(async move {
            use rmcp::transport::streamable_http_server::session::SessionManager;
            let ids: Vec<_> = manager.sessions.read().await.keys().cloned().collect();
            for id in ids {
                let _ = manager.close_session(&id).await;
            }
        });
    }
}

impl Drop for AgentHost {
    fn drop(&mut self) {
        self.end();
    }
}

/// One agent's connection to the server this process runs, presenting its
/// key, made again when it closed.
struct AgentLink {
    url: String,
    key: String,
    client: tokio::sync::Mutex<Option<Arc<PimbleClient>>>,
}

struct LinkConnector(Arc<AgentLink>);

#[async_trait::async_trait]
impl pimble_api::rpc::Connector for LinkConnector {
    async fn client(&self) -> Result<Arc<PimbleClient>, ApiError> {
        let link = &self.0;
        let mut held = link.client.lock().await;
        if let Some(client) = held.as_ref().filter(|c| c.is_connected()) {
            return Ok(client.clone());
        }
        let auth = AuthMethod::Bearer { token: link.key.clone() };
        let client = match tokio::time::timeout(CONNECT_WAIT, PimbleClient::connect_with_auth(&link.url, &auth)).await {
            Ok(Ok(client)) => Arc::new(client),
            Ok(Err(e)) => return Err(ApiError::Offline { sentence: agent_refused(&e.to_string()) }),
            Err(_) => return Err(ApiError::Offline { sentence: "Pimble's server did not answer within 10 seconds; try again.".into() }),
        };
        *held = Some(client.clone());
        Ok(client)
    }
}

fn text(status: http::StatusCode, body: &'static str) -> HttpResponse {
    let mut response = HttpResponse::new(HttpBody::from(body));
    *response.status_mut() = status;
    response
}

#[cfg(test)]
#[path = "http_tests.rs"]
mod tests;
