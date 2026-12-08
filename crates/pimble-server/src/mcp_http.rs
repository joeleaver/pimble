//! The edge of MCP over Streamable HTTP on the app's own server
//! (docs/MCP_CONTRACT.md, "One MCP for every agent, over HTTP on this
//! computer").
//!
//! The tools are not here: `pimble-mcp` builds them and hands this server an
//! [`McpEndpoint`] (`ServerConfig::mcp`, or `local::set_mcp_endpoint` for the
//! server `local` starts). What this module owns is who reaches it:
//!
//! - [`LoopbackHostLayer`], outermost on the app's own loopback server: every
//!   request's `Host` must name loopback, so a web page whose domain resolves
//!   to `127.0.0.1` (DNS rebinding) is refused before anything else (421).
//! - Then `crate::auth`'s layer, unchanged: any `Origin` is refused (403), an
//!   agent's key resolves to its connection, an unknown key is 401.
//! - [`McpRouteLayer`], innermost: a request for [`PATH`] goes to the endpoint
//!   only when it came with an agent's key, carrying the address the server is
//!   bound to ([`ServerAddr`]). The static server token and no
//!   credential at all (`Principal::Service` on the tokenless server) are
//!   refused with 401; every other path reaches jsonrpsee as before.
//!
//! Only the app's own server (loopback, no token, no JWT verifier, not a relay
//! face) serves the endpoint; on any other server [`PATH`] is 404.

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};

use bytes::Bytes;
use jsonrpsee::core::BoxError;
use jsonrpsee::server::{HttpBody, HttpRequest, HttpResponse};
use tower::{Layer, Service};

use crate::agents::AgentConnection;

/// Where the endpoint is served.
pub const PATH: &str = "/mcp";

/// What `/mcp` answers (404) on a server that serves no MCP: one bound beyond
/// loopback or with a token, or run by a program that holds no tools
/// (`pimble-cli server`).
pub const NOT_SERVED: &str =
    "This Pimble server serves no MCP: only the one Pimble or pimble-mcp runs on this computer does. Quit the program that started it (pimble-cli server?) and try again.";

/// What a request for [`PATH`] without an agent's key is told.
pub const NEEDS_AGENT_KEY: &str =
    "Pimble's MCP needs an agent key: in Pimble, Account > AI Agents..., then send it as Authorization: Bearer <key>.\n";

/// The address the server serving a request for [`PATH`] is bound to, in the
/// request's extensions: what the endpoint dials to reach that server, never
/// the request's `Host` (which names loopback, but any port).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerAddr(pub SocketAddr);

type EndpointFuture = Pin<Box<dyn Future<Output = HttpResponse> + Send>>;

/// The MCP service a server hands requests for [`PATH`] to. A request
/// reaching it carries the agent's [`AgentConnection`] in its extensions and
/// its key in `Authorization`, both already checked.
#[derive(Clone)]
pub struct McpEndpoint {
    serve: Arc<dyn Fn(HttpRequest<HttpBody>) -> EndpointFuture + Send + Sync>,
    close: Arc<dyn Fn() + Send + Sync>,
}

impl McpEndpoint {
    /// An endpoint answering each request with `serve`, and doing `close`
    /// when the server serving it stops (ending its sessions, dropping what
    /// they held: a process that handed its server over serves no one).
    pub fn new<F, Fut, C>(serve: F, close: C) -> Self
    where
        F: Fn(HttpRequest<HttpBody>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = HttpResponse> + Send + 'static,
        C: Fn() + Send + Sync + 'static,
    {
        Self { serve: Arc::new(move |request| Box::pin(serve(request))), close: Arc::new(close) }
    }

    fn call(&self, request: HttpRequest<HttpBody>) -> EndpointFuture {
        (self.serve)(request)
    }

    /// The server serving this endpoint stopped.
    pub(crate) fn close(&self) {
        (self.close)()
    }
}

impl std::fmt::Debug for McpEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("McpEndpoint")
    }
}

/// Whether `authority` (a `Host` header or a request's URI authority) names
/// this computer's loopback: `127.0.0.1`, `localhost` or `[::1]`, any port.
pub fn is_loopback_authority(authority: &str) -> bool {
    let host = if let Some(rest) = authority.strip_prefix('[') {
        // An IPv6 literal: `[::1]` or `[::1]:7462`.
        match rest.split_once(']') {
            Some((host, after)) if after.is_empty() || after.starts_with(':') => host,
            _ => return false,
        }
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) if !host.contains(':') && port.bytes().all(|b| b.is_ascii_digit()) => host,
            Some(_) => return false,
            None => authority,
        }
    };
    host == "127.0.0.1" || host == "::1" || host.eq_ignore_ascii_case("localhost")
}

/// The authority a request names: its `Host` header, else its URI's (HTTP/2).
fn authority_of<B>(request: &HttpRequest<B>) -> Option<String> {
    if let Some(host) = request.headers().get(http::header::HOST) {
        return host.to_str().ok().map(str::to_string);
    }
    request.uri().authority().map(|a| a.as_str().to_string())
}

/// Refuses every request whose `Host` does not name loopback, when `enabled`
/// (the app's own server).
#[derive(Clone)]
pub struct LoopbackHostLayer {
    enabled: bool,
}

impl LoopbackHostLayer {
    pub fn new(enabled: bool) -> Self {
        Self { enabled }
    }
}

impl<S> Layer<S> for LoopbackHostLayer {
    type Service = LoopbackHost<S>;

    fn layer(&self, inner: S) -> Self::Service {
        LoopbackHost { inner, enabled: self.enabled }
    }
}

#[derive(Clone)]
pub struct LoopbackHost<S> {
    inner: S,
    enabled: bool,
}

impl<S, B> Service<HttpRequest<B>> for LoopbackHost<S>
where
    S: Service<HttpRequest<B>, Response = HttpResponse> + Send + 'static,
    S::Error: Into<BoxError> + 'static,
    S::Future: Send + 'static,
{
    type Response = HttpResponse;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<HttpResponse, BoxError>> + Send + 'static>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, request: HttpRequest<B>) -> Self::Future {
        if self.enabled && !authority_of(&request).is_some_and(|a| is_loopback_authority(&a)) {
            return Box::pin(async {
                Ok(text_response(
                    http::StatusCode::MISDIRECTED_REQUEST,
                    "This Pimble server answers only requests addressed to 127.0.0.1, localhost or [::1].\n",
                ))
            });
        }
        let future = self.inner.call(request);
        Box::pin(async move { future.await.map_err(Into::into) })
    }
}

/// Sends requests for [`PATH`] to the endpoint (when there is one and the
/// request carries an agent's key), everything else to jsonrpsee.
#[derive(Clone)]
pub struct McpRouteLayer {
    endpoint: Option<McpEndpoint>,
    bound: Arc<OnceLock<SocketAddr>>,
}

impl McpRouteLayer {
    /// `bound` is set to the server's address once it is bound (the layer is
    /// made before, and port 0 is known only then).
    pub fn new(endpoint: Option<McpEndpoint>, bound: Arc<OnceLock<SocketAddr>>) -> Self {
        Self { endpoint, bound }
    }
}

impl<S> Layer<S> for McpRouteLayer {
    type Service = McpRoute<S>;

    fn layer(&self, inner: S) -> Self::Service {
        McpRoute { inner, endpoint: self.endpoint.clone(), bound: self.bound.clone() }
    }
}

#[derive(Clone)]
pub struct McpRoute<S> {
    inner: S,
    endpoint: Option<McpEndpoint>,
    bound: Arc<OnceLock<SocketAddr>>,
}

impl<S, B> Service<HttpRequest<B>> for McpRoute<S>
where
    S: Service<HttpRequest<B>, Response = HttpResponse> + Send + 'static,
    S::Error: Into<BoxError> + 'static,
    S::Future: Send + 'static,
    B: http_body::Body<Data = Bytes> + Send + 'static,
    B::Error: Into<BoxError>,
{
    type Response = HttpResponse;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<HttpResponse, BoxError>> + Send + 'static>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, request: HttpRequest<B>) -> Self::Future {
        if request.uri().path() != PATH {
            let future = self.inner.call(request);
            return Box::pin(async move { future.await.map_err(Into::into) });
        }
        let Some(endpoint) = self.endpoint.clone() else {
            return Box::pin(async { Ok(text_response(http::StatusCode::NOT_FOUND, NOT_SERVED)) });
        };
        // The key rides a header: one in the URL (`access_token`, for a
        // browser's WebSocket) ends up in logs, and no MCP client sends one.
        let headers = request.headers();
        let bearer = headers.get(http::header::AUTHORIZATION).and_then(|v| v.to_str().ok()).is_some_and(|v| v.starts_with("Bearer "));
        let in_header = bearer || headers.contains_key("x-api-key");
        if request.extensions().get::<AgentConnection>().is_none() || !in_header {
            return Box::pin(async {
                let mut response = text_response(http::StatusCode::UNAUTHORIZED, NEEDS_AGENT_KEY);
                response.headers_mut().insert(http::header::WWW_AUTHENTICATE, http::HeaderValue::from_static("Bearer"));
                Ok(response)
            });
        }
        // Set before the server takes its first request.
        let Some(&bound) = self.bound.get() else {
            return Box::pin(async { Ok(text_response(http::StatusCode::SERVICE_UNAVAILABLE, "Pimble's server is still starting; try again.\n")) });
        };
        let mut request = request.map(HttpBody::new);
        request.extensions_mut().insert(ServerAddr(bound));
        let future = endpoint.call(request);
        Box::pin(async move { Ok(future.await) })
    }
}

fn text_response(status: http::StatusCode, body: &'static str) -> HttpResponse {
    HttpResponse::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(HttpBody::from(body))
        .expect("static status/header/body always build")
}

#[cfg(test)]
mod tests {
    use super::is_loopback_authority;

    #[test]
    fn loopback_names_pass_with_or_without_a_port() {
        for ok in ["127.0.0.1", "127.0.0.1:7462", "localhost", "LOCALHOST:80", "[::1]", "[::1]:7462"] {
            assert!(is_loopback_authority(ok), "{ok} should pass");
        }
    }

    #[test]
    fn every_other_name_is_refused() {
        for bad in [
            "evil.example",
            "evil.example:7462",
            "127.0.0.1.evil.example",
            "localhost.evil.example:7462",
            "10.0.0.5:7462",
            "[::2]:7462",
            "[::1]x",
            "127.0.0.1:port",
            "",
        ] {
            assert!(!is_loopback_authority(bad), "{bad} should be refused");
        }
    }
}
