//! Server startup and management

use std::net::SocketAddr;
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use jsonrpsee::server::{Server, ServerHandle};
#[cfg(not(target_arch = "wasm32"))]
use pimble_rpc::PimbleApiServer;
use pimble_store::StoreManager;
use tokio::sync::RwLock;
#[cfg(not(target_arch = "wasm32"))]
use tracing::info;

use crate::handler::RpcHandler;
use crate::Result;

pub use crate::server_config::ServerConfig;
pub(crate) use crate::server_config::{default_http, default_paths};

/// The Pimble server
pub struct PimbleServer {
    config: ServerConfig,
    store_manager: Arc<RwLock<StoreManager>>,
    #[cfg(not(target_arch = "wasm32"))]
    handle: Option<ServerHandle>,
    /// The handler the running server dispatches to, kept so `stop()` can
    /// stop the links it started.
    handler: Option<RpcHandler>,
    /// The socket the server actually bound to, resolved once at `start()`
    /// (`Server::local_addr()`), so a config with port 0 (as used in tests)
    /// still has a meaningful `addr()`.
    local_addr: Option<SocketAddr>,
    /// A relay face (`crate::relay_face`): a server inside another server's
    /// process that holds vault twins and nothing else. It has no search
    /// index to warm a model for.
    face: bool,
}

impl PimbleServer {
    /// Create a new server with default configuration
    pub fn new() -> Self {
        Self::with_config(ServerConfig::default())
    }

    /// Create a new server with custom configuration
    pub fn with_config(config: ServerConfig) -> Self {
        let state_root = crate::handler::state_root_beside(&config.replicas_dir());
        let disk = config.disk.clone();
        let runtime = config.runtime.clone();
        let formats = config.formats;
        Self {
            config,
            // Each store's per-computer state (its index, its link's read
            // positions) lives beside the replicas directory, outside the
            // store's folder (docs/STORE_FOLDERS_CONTRACT.md rule 1), and so
            // inside a test's temp directory whenever its replicas are.
            store_manager: Arc::new(RwLock::new(StoreManager::with_state_root(state_root).on_disk(disk).on_runtime(runtime).with_formats(formats))),
            #[cfg(not(target_arch = "wasm32"))]
            handle: None,
            handler: None,
            local_addr: None,
            face: false,
        }
    }

    /// A relay face: see [`crate::relay_face`].
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn relay_face(config: ServerConfig) -> Self {
        Self { face: true, ..Self::with_config(config) }
    }

    /// The handler a started server dispatches to, for calls made to it
    /// in-process.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn handler(&self) -> Option<RpcHandler> {
        self.handler.clone()
    }

    /// Get a reference to the store manager
    pub fn store_manager(&self) -> Arc<RwLock<StoreManager>> {
        Arc::clone(&self.store_manager)
    }

    /// Start the server.
    ///
    /// Refuses to bind a non-loopback address without `config.auth_token`
    /// (docs/history/HARDENING_CONTRACT.md decision 2): an open port reachable from
    /// outside this machine with no credential check is never allowed, even
    /// by a caller who forgot to configure one.
    ///
    /// Before accepting any RPC (in particular, before any `openStore` can
    /// reach [`RpcHandler`]), warms up the semantic search embedding model
    /// once — see [`warm_up_embedding_model`]. This is what turns "two
    /// stores opening at once each lazily construct their own embedder and
    /// race to download the same model" into "one download, serially, before
    /// any store exists to race over."
    ///
    /// The desktop's only: a browser's worker has no port, and starts with
    /// [`PimbleServer::start_in_process`].
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn start(&mut self) -> Result<()> {
        // An empty or whitespace-only token is never valid: treating it as
        // "no token configured" would silently disable the non-loopback
        // refusal below, and treating it literally would make
        // `AuthMiddleware` admit `Authorization: Bearer ` (nothing after
        // it) and an empty `X-Api-Key`.
        if let Some(token) = &self.config.auth_token {
            if token.trim().is_empty() {
                return Err(crate::ServerError::Server(
                    "refusing to start with an empty auth_token; pass None for no token, or a real one".to_string(),
                ));
            }
        }

        // A JWT verifier configured (jwks_url + jwt_issuer, both required
        // together) counts as a verifier just as much as the static token
        // does (docs/CLOUD_CONTRACT.md "B: pimble-server" item 1: "A server
        // with neither verifier still refuses to bind beyond loopback").
        let jwt_configured = self.config.jwks_url.is_some() && self.config.jwt_issuer.is_some();
        if self.config.jwks_url.is_some() != self.config.jwt_issuer.is_some() {
            return Err(crate::ServerError::Server(
                "jwks_url and jwt_issuer must both be set, or both left unset".to_string(),
            ));
        }

        if !self.config.addr.ip().is_loopback() && self.config.auth_token.is_none() && !jwt_configured {
            return Err(crate::ServerError::Server(format!(
                "refusing to bind {} (not a loopback address) without an auth token or a JWT verifier; \
                 pass ServerConfig::auth_token (or start with a token file, pimble-cli server --token-file) \
                 and/or ServerConfig::jwks_url/jwt_issuer (pimble-cli server --jwks/--issuer)",
                self.config.addr
            )));
        }

        let jwt = if let (Some(jwks_url), Some(issuer)) = (&self.config.jwks_url, &self.config.jwt_issuer) {
            Some(crate::jwt::JwtVerifier::new(jwks_url.clone(), issuer.clone()).await.map_err(|e| {
                crate::ServerError::Server(format!("failed to start the JWT verifier for {}: {}", jwks_url, e))
            })?)
        } else {
            None
        };

        // The HTTP-edge auth layer (docs/CLOUD_CONTRACT.md "B: pimble-server"
        // items 1-3), run on every request before it reaches the JSON-RPC
        // dispatch — including the WebSocket upgrade handshake.
        // This device's agents: the app's own loopback server only, never a
        // relay face or a server verifying Pimble Cloud's tokens.
        let agents = match &self.config.agents_path {
            _ if self.face => None,
            Some(path) => Some(Arc::new(crate::agents::AgentRegistry::load(&self.config.disk, path.clone()).await)),
            None if self.config.addr.ip().is_loopback() && !jwt_configured => {
                Some(Arc::new(crate::agents::AgentRegistry::load(&self.config.disk, self.config.paths.agents()).await))
            }
            None => None,
        };
        // The app's own server: loopback, tokenless, no verifier, not a face,
        // admitting no browser origin. Only it checks `Host` against DNS
        // rebinding and serves `/mcp`.
        let app_own = !self.face && self.config.addr.ip().is_loopback() && self.config.auth_token.is_none() && !jwt_configured && self.config.allowed_origins.is_empty();
        // Inside the edge, the WebSocket that carries pictures' bytes
        // (docs/IMAGES_CONTRACT.md, "The binary blob path"): a request
        // reaches it only once the edge has let it through.
        let serving = crate::ws_session::Serving::new();
        let bound = Arc::new(std::sync::OnceLock::new());
        let http_middleware = tower::ServiceBuilder::new()
            .layer(crate::mcp_http::LoopbackHostLayer::new(app_own))
            .layer(
                crate::auth::AuthLayer::new(self.config.auth_token.clone(), jwt, self.config.allowed_origins.clone())
                    .with_agents(agents.clone()),
            )
            .layer(crate::mcp_http::McpRouteLayer::new(self.config.mcp.clone().filter(|_| app_own), bound.clone()))
            .layer(crate::ws_session::FramesLayer::new(Arc::clone(&serving)));

        let server = Server::builder()
            .set_http_middleware(http_middleware)
            // jsonrpsee's 10 MB defaults made a store whose one document
            // outgrew them unloadable for every new client (2026-11-18).
            .max_request_body_size(pimble_rpc::MAX_MESSAGE_BYTES)
            .max_response_body_size(pimble_rpc::MAX_MESSAGE_BYTES)
            .build(&self.config.addr)
            .await
            .map_err(|e| crate::ServerError::Server(e.to_string()))?;

        // `local_addr()` must be read before `start()`, which consumes the
        // `Server` by value; this is what makes port 0 (bind to any free
        // port, used by tests) resolve to something `addr()` can report.
        let local_addr = server.local_addr().map_err(|e| crate::ServerError::Server(e.to_string()))?;
        self.local_addr = Some(local_addr);
        // What `/mcp` dials to reach this server (`mcp_http::ServerAddr`).
        let _ = bound.set(local_addr);

        let handler = self.make_handler(agents, jwt_configured, true);
        // The keystore is read before the first call, as it always was.
        handler.keystore().load().await;
        // Notices for whoever is signed in; never on a relay face or a
        // server that verifies Pimble Cloud's tokens (nobody signs in there).
        if !self.face && !jwt_configured {
            handler.restart_notices();
        }
        let methods = handler.clone().into_rpc();
        serving.set_handler(Arc::new(handler.clone()));

        info!("Starting Pimble server on {}", local_addr);
        let handle = server.start(methods);
        serving.set_handle(handle.clone());
        handler.set_server_handle(handle.clone(), self.config.mcp.clone());
        self.handle = Some(handle);

        Ok(())
    }

    /// The handler this server dispatches to, configured from `config`, and
    /// kept so `stop()` can stop what it started. Every transport reaches
    /// this one handler (`start`'s jsonrpsee server, `connect_in_process`).
    fn make_handler(&mut self, agents: Option<Arc<crate::agents::AgentRegistry>>, jwt_configured: bool, listening: bool) -> RpcHandler {
        // A relay face holds vault twins only, and a vault has no index.
        // The model warms up when the first index wants it, not before the
        // server listens (docs/STARTUP_CONTRACT.md "Built": it took up to a
        // second before the app could connect, and loading it busies every
        // core): only an index open waits for it, and indexes open in the
        // background after their stores have answered.
        let (warmed, warmup) = tokio::sync::watch::channel(None);
        let wanted = Arc::new(tokio::sync::Notify::new());
        // A browser's worker searches by keyword only (semantic search there
        // is wave 6), so nothing waits for a model.
        if self.face || cfg!(target_arch = "wasm32") {
            let _ = warmed.send(Some(false));
        } else {
            let wanted = Arc::clone(&wanted);
            let runtime = self.config.runtime.clone();
            self.config.runtime.spawn(async move {
                wanted.notified().await;
                #[cfg(not(target_arch = "wasm32"))]
                let _ = warmed.send(Some(warm_up_embedding_model(&runtime).await));
                #[cfg(target_arch = "wasm32")]
                let _ = (warmed, runtime);
            });
        }
        let semantic_available = false;

        let credentials_path = self.config.credentials_path.clone().unwrap_or_else(|| self.config.paths.credentials());
        let replicas_dir = self.config.replicas_dir();
        let keystore_path = self.config.keystore_path.clone().unwrap_or_else(|| self.config.paths.keystore());
        let mut handler = RpcHandler::with_all_paths(Arc::clone(&self.store_manager), semantic_available, credentials_path, replicas_dir, keystore_path).with_semantic_warmup(warmup, wanted);
        handler = handler.with_http(Arc::clone(&self.config.http));
        if let Some(rest) = self.config.key_rest.clone() {
            handler = handler.with_key_rest(rest);
        }
        if let Some(inherited) = self.config.inherited_device.clone() {
            handler = handler.with_inherited_device(inherited);
        }
        if let Some(relay_dir) = self.config.relay_dir.clone() {
            handler = handler.with_relay_dir(relay_dir);
        }
        if let Some(every) = self.config.share_sweep_interval {
            handler = handler.with_share_sweep_interval(every);
        }
        if let Some(every) = self.config.grant_check_interval {
            handler = handler.with_grant_check_interval(every);
        }
        if let Some(retry) = self.config.link_retry {
            handler = handler.with_link_retry(retry);
        }
        handler = handler.with_vault_reports(self.config.vault_reports);
        if let Some(after) = self.config.out_of_step_after {
            handler = handler.with_out_of_step_after(after);
        }
        if let Some(after) = self.config.set_aside_after {
            handler = handler.with_set_aside_after(after);
        }
        if let Some(faults) = self.config.link_faults.clone() {
            handler = handler.with_link_faults(faults);
        }
        handler = handler.with_agents(agents);
        // The app's own server (loopback, tokenless, no JWT) hands over to a
        // newer one (docs/MCP_CONTRACT.md "Which server it talks to").
        // A server with no port has none to hand over.
        let local_own = listening && !self.face && self.config.addr.ip().is_loopback() && self.config.auth_token.is_none() && !jwt_configured;
        handler = handler.with_hand_over(local_own);
        if let Some(version) = self.config.reported_version.clone() {
            handler = handler.with_reported_version(version);
        }
        self.handler = Some(handler.clone());
        handler
    }

    /// Start the server without listening on any socket: its handler is
    /// reached only through [`PimbleServer::connect_in_process`]
    /// (docs/ONE_CODEBASE_CONTRACT.md seam A; what a browser's worker or a
    /// phone's in-process server will be). The config's paths, intervals and
    /// switches apply as for [`PimbleServer::start`]; nothing about the HTTP
    /// edge does (there is none, so no token or JWT verifier and no agents).
    pub async fn start_in_process(&mut self) -> Result<()> {
        if self.handler.is_some() {
            return Err(crate::ServerError::Server("this server has started already".to_string()));
        }
        let agents = match self.config.agents_path.clone() {
            Some(path) => Some(Arc::new(crate::agents::AgentRegistry::load(&self.config.disk, path).await)),
            None => None,
        };
        let handler = self.make_handler(agents, false, false);
        handler.keystore().load().await;
        if !self.face {
            handler.restart_notices();
        }
        // A browser's worker records on its own disk and sends as the
        // signed-in account (crate::diagnostics::worker); dropping the task's
        // handle leaves it running for the server's life.
        #[cfg(target_arch = "wasm32")]
        if !self.face {
            let dir = self.config.paths.diagnostics();
            drop(handler.runtime().spawn(crate::diagnostics::run(handler.clone(), dir)));
        }
        Ok(())
    }

    /// A client of this server over an in-process channel, every call
    /// carrying `ext` (the connection's principal: what the HTTP edge
    /// attaches to a WebSocket's calls, here attached by the caller, e.g.
    /// [`crate::service_extensions`]). `None` before the server has started.
    /// The connection is served on a task of the server's runtime until the
    /// client is dropped.
    pub fn connect_in_process(&self, ext: http::Extensions) -> Option<pimble_client::PimbleClient> {
        let handler = Arc::new(self.handler.clone()?);
        let (client_end, server_end) = pimble_rpc::dispatch::session::channel();
        self.config.runtime.spawn(pimble_rpc::dispatch::session::serve(handler, ext, server_end));
        Some(pimble_client::PimbleClient::in_process(client_end))
    }

    /// Serve one connection whose frames (JSON-RPC text, and pictures' blob
    /// frames) arrive on `incoming` and
    /// whose answers and notifications go to `send` (which says `false` once
    /// the other side has gone), every call carrying `ext`: what a transport
    /// other than the in-process channel feeds, such as a browser worker's
    /// `MessagePort` (crates/pimble-worker), with the session's
    /// `Limits::LOCAL`. Served on a task of the server's runtime until
    /// either side ends; `false` before the server has started.
    pub fn serve_connection<I, F>(&self, ext: http::Extensions, incoming: I, send: F) -> bool
    where
        I: futures::Stream<Item = pimble_rpc::Frame> + Unpin + pimble_host::runtime::MaybeSend + 'static,
        F: FnMut(pimble_rpc::Frame) -> bool + pimble_host::runtime::MaybeSend + 'static,
    {
        let Some(handler) = self.handler.clone() else { return false };
        let mut send = send;
        let send = move |frame| std::future::ready(send(frame));
        self.config.runtime.spawn(pimble_rpc::dispatch::session::serve_with(Arc::new(handler), ext, incoming, send, pimble_rpc::dispatch::session::Limits::LOCAL));
        true
    }

    /// Stop the server: its links end, every store is written, and its port
    /// is free. [`ServerError::Unsaved`](crate::ServerError::Unsaved) when a
    /// store could not be written; the server has stopped all the same.
    pub async fn stop(&mut self) -> Result<()> {
        // No agent's MCP session outlives the server it reached.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(mcp) = &self.config.mcp {
            mcp.close();
        }
        // The links first: a link is a task of its own, and one left running
        // after its server stopped keeps applying to (and writing the files
        // of) stores a restarted server in the same process has open again.
        // Then what is shared from this computer: the tunnel, so no member
        // is piped to a face that is going, and the face.
        if let Some(handler) = self.handler.take() {
            // The folder watches too, for the same reason: each is a task
            // that merges into the stores this server holds.
            handler.stop_folder_watches();
            handler.stop_flush_retries();
            handler.stop_notices();
            handler.stop_links().await;
            handler.relay().stop().await;
            handler.stop_writes();
        }

        // Flush any pending tree/content changes before the handle stops, so
        // an app shutdown never depends on the caller remembering to flush
        // (debounced content flushes in particular may still be pending).
        self.store_manager.write().await.flush_all().await;

        // Stopped means the port is free: jsonrpsee's `stop` only asks, and
        // its listener stays bound until every connection has drained, so a
        // server started on the same address in this process (a test, or
        // `local::reconnect` after stopping its own) found it in use. The
        // wait is bounded: a peer that never lets go is not a reason to hang.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(handle) = self.handle.take() {
            // `stop` fails only when the server has gone already: its port is free.
            if let Err(e) = handle.stop() {
                tracing::debug!("The server had stopped already: {e}");
            }
            if tokio::time::timeout(STOP_DRAIN, handle.stopped()).await.is_err() {
                tracing::warn!("Pimble server: connections still open {STOP_DRAIN:?} after stopping; its port may stay in use until they close");
            }
            info!("Pimble server stopped");
        }
        // Once more, now that no call is under way: one that was answered
        // while the stores were written above is in no file yet.
        let unsaved = self.store_manager.write().await.flush_all().await;
        if unsaved.is_empty() {
            Ok(())
        } else {
            Err(crate::ServerError::Unsaved(unsaved))
        }
    }

    /// Wait for the server to finish
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn wait(&self) {
        if let Some(ref handle) = self.handle {
            handle.clone().stopped().await;
        }
    }

    /// The address the server is bound to: the actual bound socket
    /// (`Server::local_addr()`) once `start()` has run, so a `ServerConfig`
    /// with port 0 resolves to the OS-assigned port; falls back to the
    /// configured address before `start()`.
    pub fn addr(&self) -> SocketAddr {
        self.local_addr.unwrap_or(self.config.addr)
    }
}

impl Default for PimbleServer {
    fn default() -> Self {
        Self::new()
    }
}

/// The model semantic search embeds chunks with — kept in one place so
/// [`warm_up_embedding_model`] and every `SearchIndex`'s own lazy
/// `Vectorizer` (via the schema's `@vectorize(model: "...")` directive)
/// agree on it.
#[cfg(not(target_arch = "wasm32"))]
const EMBEDDING_MODEL: &str = "all-MiniLM-L6-v2";

/// How long `stop` waits for connections to drain and the port to be freed.
/// A server running a relay face waits for the face's own `stop` first, so
/// its worst case is twice this.
#[cfg(not(target_arch = "wasm32"))]
const STOP_DRAIN: std::time::Duration = std::time::Duration::from_secs(5);

/// Point the embedding model cache at a stable, per-user directory and force
/// the model to load once, before any store's `SearchIndex` can start its
/// own background worker and lazily (and, with more than one store opening
/// at once, racily) load it instead. Returns whether semantic search is
/// available for this run: `true` on success, `false` on any failure (no
/// network on first run, disk full, model registry mismatch, ...) — a
/// missing model is not fatal to the server, it just means every store opens
/// keyword-only (see [`RpcHandler::with_semantic_available`]) until a build
/// with the model cached, or with network access, runs again.
///
/// A no-op (always `true`) when pimble-search's `semantic` feature isn't
/// compiled in — both `pimble_search` calls below already are.
///
/// Runs `warm_embedding_model` (a blocking, synchronous ONNX Runtime call)
/// as the runtime's heavy job (a blocking thread on the desktop) so it can't stall the async runtime other RPCs will
/// shortly run on; `start` still awaits it, so no store can open before it
/// resolves.
#[cfg(not(target_arch = "wasm32"))]
async fn warm_up_embedding_model(runtime: &pimble_host::Runtime) -> bool {
    // The machine's, whatever the server's paths: a cache of a download,
    // shared by every server in the process (tests included).
    let cache_dir = pimble_host::Paths::native().data.join("models");

    if let Err(e) = pimble_search::set_model_cache_dir(&cache_dir) {
        tracing::warn!(
            "Could not create embedding model cache dir {:?} ({}); running search keyword-only",
            cache_dir, e
        );
        return false;
    }

    match runtime.run_heavy(|| pimble_search::warm_embedding_model(EMBEDDING_MODEL)).await {
        Ok(Ok(elapsed)) => {
            info!("Embedding model '{}' ready in {:.1}s", EMBEDDING_MODEL, elapsed.as_secs_f64());
            true
        }
        Ok(Err(e)) => {
            tracing::warn!(
                "Embedding model '{}' warm-up failed ({}); running search keyword-only",
                EMBEDDING_MODEL, e
            );
            false
        }
        Err(failed) => {
            tracing::warn!(
                "Embedding model warm-up task panicked ({}); running search keyword-only",
                failed
            );
            false
        }
    }
}

/// Resolve on the first `SIGINT` (Ctrl+C) or, on Unix, `SIGTERM` —
/// whichever arrives first (docs/history/HARDENING_CONTRACT.md decision 13). A
/// container or `systemd stop` sends `SIGTERM`, not `SIGINT`; without this a
/// headless server killed that way skips its flush instead of stopping
/// cleanly.
#[cfg(not(target_arch = "wasm32"))]
pub async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        let mut sigterm = match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(sigterm) => sigterm,
            Err(e) => {
                tracing::warn!("Could not install a SIGTERM handler ({}); only SIGINT will stop this server", e);
                let _ = tokio::signal::ctrl_c().await;
                return;
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Start a server and run it until shutdown
#[cfg(not(target_arch = "wasm32"))]
pub async fn run_server(config: ServerConfig) -> Result<()> {
    let mut server = PimbleServer::with_config(config);
    server.start().await?;

    wait_for_shutdown_signal().await;

    info!("Shutting down...");
    server.stop().await
}
