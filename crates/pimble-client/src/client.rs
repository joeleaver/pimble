//! RPC client implementation


// The transport differs (a WebSocket per target, the in-process channel, a
// worker's port) but the client type does not: every one is a
// `jsonrpsee_core::client::Client` built over `crate::frames`, so every RPC
// method below is written once.
use jsonrpsee::core::client::Client as RpcClient;
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
use pimble_core::format::PeerFormat;
use pimble_core::AuthMethod;
use tracing::debug;
use url::Url;

use crate::error::{ClientError, Result};

mod account;
mod blobs;
mod cloud;
mod entries;
mod nodes;
mod stores;
mod sync;
mod vault;

/// Client for connecting to a Pimble server via WebSocket.
///
/// Uses WebSocket transport to support both RPC calls and subscriptions.
///
/// The same API on both targets. Natively the WebSocket is tokio-tungstenite
/// (`crate::websocket`) and a credential travels in a request header; on
/// `wasm32` it is the browser's own `WebSocket` through web-sys
/// (`crate::websocket_web`), where no header can be set and the credential
/// travels as an `access_token` query parameter instead. Either way, and over
/// the in-process channel and a worker's port, jsonrpsee's client speaks the
/// JSON-RPC and pictures go as blob frames where the server reads them
/// (`crate::frames`).
pub struct PimbleClient {
    client: RpcClient,
    base_url: Url,
    /// How large a page of a vault log `vault_fetch` asks for
    /// (`pimble_rpc::VAULT_FETCH_PAGE_BYTES`; a fault test makes it small so
    /// a read spans many pages).
    vault_page_bytes: u64,
    /// The connection's blob calls, when the transport carries blob frames
    /// (docs/IMAGES_CONTRACT.md, "The binary blob path") and the server may
    /// read them (known, or asked before the first picture:
    /// `blobs::blob_link`); `None` when it does not, and pictures travel as
    /// the JSON `getBlob`/`putBlob`.
    blobs: Option<Arc<crate::frames::BlobLink>>,
}

/// `url` with `access_token=<token>` added to its query, which is how a
/// browser carries a credential the `WebSocket` API gives it no way to put in
/// a header (the server accepts it beside `Authorization: Bearer` and
/// `X-Api-Key`; see the cloud contract). Any existing `access_token` is
/// replaced, every other query parameter is kept, and the token is
/// percent-encoded by `Url`'s own serializer.
///
/// A URL carrying a credential belongs in a `WebSocket` constructor and
/// nowhere else: it should not be logged, put in a link, or persisted.
pub fn url_with_access_token(url: &Url, token: &str) -> Url {
    let mut out = url.clone();
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| k != "access_token")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    {
        let mut query = out.query_pairs_mut();
        query.clear();
        for (k, v) in &kept {
            query.append_pair(k, v);
        }
        query.append_pair("access_token", token);
    }
    out
}

/// `url` with `pimble_format=<value>` added to its query (replacing any
/// there), how a browser's `WebSocket` announces the document formats its
/// build reads and writes (docs/FORMAT_GATE_CONTRACT.md section 2), as it
/// carries its credential.
pub fn url_with_format(url: &Url, format: &PeerFormat) -> Url {
    let mut out = url.clone();
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| k != pimble_core::format::QUERY_PARAMETER)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    {
        let mut query = out.query_pairs_mut();
        query.clear();
        for (k, v) in &kept {
            query.append_pair(k, v);
        }
        query.append_pair(pimble_core::format::QUERY_PARAMETER, &format.to_string());
    }
    out
}

/// Turn a failed [`PimbleClient::connect_with_auth`] at `url` into the
/// decision-5 wording (docs/history/HARDENING_CONTRACT.md): a rejected WebSocket
/// handshake carries the HTTP status jsonrpsee's transport reported
/// (`WsHandshakeError::Rejected { status_code }`, whose `Display` is
/// "Connection rejected with status code: NNN" and survives unchanged
/// through `Error::Transport`'s `#[error(transparent)]`), so this matches on
/// that text rather than downcasting through several transport-crate error
/// types this crate doesn't depend on directly. `401` (wrong or missing
/// token) becomes "refused the credentials"; `403` (the edge's `Origin`
/// check) becomes "refused the connection". Anything else keeps the
/// original message.
///
/// On `wasm32` the browser's `WebSocket` never reports the rejecting
/// response's status to script, so neither branch can match and a refused
/// handshake keeps its generic message. That is a browser limitation, not a
/// gap here.
pub fn describe_connect_error(url: &Url, err: &ClientError) -> String {
    let msg = err.to_string();
    // `Url` always renders a bare host with a trailing `/`; people type and
    // read server addresses without one.
    let url = url.as_str().trim_end_matches('/');
    if msg.contains("status code: 401") {
        format!("{} refused the credentials", url)
    } else if msg.contains("status code: 403") {
        format!("{} refused the connection", url)
    } else {
        format!("Failed to connect to {}: {}", url, err)
    }
}

/// A failed call. An error the server returned is `ClientError::Server`
/// with its code and its own message: jsonrpsee renders the whole
/// `ErrorObject { code, message, data }` otherwise, and the message is what
/// a person reads in the app. Transport and protocol failures are
/// `ClientError::Rpc` and keep their text (the app recognises a dead
/// connection by it).
fn rpc_error(e: jsonrpsee::core::client::Error) -> ClientError {
    match e {
        jsonrpsee::core::client::Error::Call(obj) => {
            let message = obj.message().to_string();
            // A format refusal keeps the store it names (its data), so an
            // app can say so where that store is shown.
            if obj.code() == pimble_rpc::UPDATE_REQUIRED_CODE {
                if let Some(data) = error_data(&obj) {
                    return ClientError::UpdateRequired { data, message };
                }
            }
            // A node made but not saved keeps the node, which stands.
            if obj.code() == pimble_rpc::NOT_SAVED_CODE {
                if let Some(data) = error_data(&obj) {
                    return ClientError::NotSaved { data, message };
                }
            }
            ClientError::Server { code: obj.code(), message }
        }
        other => ClientError::Rpc(other.to_string()),
    }
}

/// The data an error answer carries, when it is a `T`.
fn error_data<T: for<'de> serde::Deserialize<'de>>(error: &jsonrpsee::types::ErrorObjectOwned) -> Option<T> {
    serde_json::from_str(error.data()?.get()).ok()
}

impl PimbleClient {
    /// Connect to a Pimble server via WebSocket, sending no authentication.
    /// Equivalent to `connect_with_auth(url, &AuthMethod::None)`.
    ///
    /// Accepts HTTP URLs (http://, https://) and automatically converts them
    /// to WebSocket URLs (ws://, wss://).
    pub async fn connect(url: impl AsRef<str>) -> Result<Self> {
        Self::connect_with_auth(url, &AuthMethod::None).await
    }

    /// Connect to a Pimble server via WebSocket, authenticating the
    /// handshake per `auth` (docs/SYNC_CONTRACT.md decision 10):
    /// `Bearer { token }` sends `Authorization: Bearer <token>`, `ApiKey
    /// { key }` sends `X-Api-Key: <key>`, `None` sends nothing. `OAuth2` is
    /// not supported here and is an error. The server checks nothing yet;
    /// this only plumbs the header through.
    ///
    /// Accepts HTTP URLs (http://, https://) and automatically converts them
    /// to WebSocket URLs (ws://, wss://).
    ///
    /// The handshake announces this build's document formats
    /// (docs/FORMAT_GATE_CONTRACT.md section 2); see
    /// [`PimbleClient::connect_announcing`] for a server's own link, which
    /// announces the server's.
    pub async fn connect_with_auth(url: impl AsRef<str>, auth: &AuthMethod) -> Result<Self> {
        Self::connect_announcing(url, auth, Some(&PeerFormat::this_build())).await
    }

    /// [`PimbleClient::connect_with_auth`], announcing `format` as the
    /// connection's (`X-Pimble-Format` natively, the `pimble_format` query
    /// parameter in a browser), or nothing at all with `None`, as a build
    /// before the gate does (a test's old peer).
    pub async fn connect_announcing(url: impl AsRef<str>, auth: &AuthMethod, format: Option<&PeerFormat>) -> Result<Self> {
        let base_url: Url = url
            .as_ref()
            .parse()
            .map_err(|e| ClientError::Connection(format!("Invalid URL: {}", e)))?;

        // Convert http:// to ws:// for WebSocket connection
        let ws_url = match base_url.scheme() {
            "http" => {
                let mut ws = base_url.clone();
                ws.set_scheme("ws").map_err(|_| ClientError::Connection("Failed to set ws scheme".into()))?;
                ws
            }
            "https" => {
                let mut ws = base_url.clone();
                ws.set_scheme("wss").map_err(|_| ClientError::Connection("Failed to set wss scheme".into()))?;
                ws
            }
            "ws" | "wss" => base_url.clone(),
            other => return Err(ClientError::Connection(format!("Unsupported scheme: {}", other))),
        };

        let client = Self::open_socket(&ws_url, auth, format, base_url.clone()).await?;

        // `ws_url` may carry the credential on wasm32, so only the base URL is
        // ever logged.
        debug!("Connected to Pimble server at {} (blob frames: {})", base_url, client.blobs.as_ref().is_some_and(|link| link.known_to_read()));

        Ok(client)
    }

    /// A client over an already-built jsonrpsee client and, when the other
    /// side reads blob frames, the connection's blob calls
    /// (`crate::frames::client_over`, which every transport goes through).
    pub(crate) fn from_parts(client: RpcClient, base_url: Url, blobs: Option<Arc<crate::frames::BlobLink>>) -> Self {
        Self { client, base_url, vault_page_bytes: pimble_rpc::VAULT_FETCH_PAGE_BYTES, blobs }
    }

    /// Whether pictures cross this connection as blob frames, bytes rather
    /// than base64 in JSON (docs/IMAGES_CONTRACT.md, "The binary blob path").
    /// On a connection whose transport cannot say (a worker's port), this
    /// asks the server once, as the first picture would.
    pub async fn carries_blob_frames(&self) -> Result<bool> {
        Ok(self.blob_link().await?.is_some())
    }

    /// Read vault logs in pages of at most `bytes` from now on (at least one
    /// entry a page, whatever its size). For tests that need a read to span
    /// pages (docs/CONVERGENCE_CONTRACT.md, "Proving it").
    pub fn set_vault_page_bytes(&mut self, bytes: u64) {
        self.vault_page_bytes = bytes.max(1);
    }

    /// Open the WebSocket to `ws_url`, carrying `auth` in a request header
    /// (`crate::websocket`).
    #[cfg(not(target_arch = "wasm32"))]
    async fn open_socket(ws_url: &Url, auth: &AuthMethod, format: Option<&PeerFormat>, base_url: Url) -> Result<Self> {
        let mut headers: Vec<(HeaderName, HeaderValue)> = Vec::new();
        if let Some(format) = format {
            let value = HeaderValue::from_str(&format.to_string()).map_err(|e| ClientError::Connection(format!("Invalid format header: {}", e)))?;
            headers.push((HeaderName::from_static(pimble_core::format::HEADER), value));
        }
        match auth {
            AuthMethod::None => {}
            AuthMethod::Bearer { token } => {
                let value = HeaderValue::from_str(&format!("Bearer {}", token))
                    .map_err(|e| ClientError::Connection(format!("Invalid bearer token: {}", e)))?;
                headers.push((HeaderName::from_static("authorization"), value));
            }
            AuthMethod::ApiKey { key } => {
                let value = HeaderValue::from_str(key)
                    .map_err(|e| ClientError::Connection(format!("Invalid API key: {}", e)))?;
                headers.push((HeaderName::from_static("x-api-key"), value));
            }
            AuthMethod::OAuth2 { .. } => {
                return Err(ClientError::Connection(
                    "OAuth2 auth is not supported by connect_with_auth".into(),
                ));
            }
            AuthMethod::CloudSession { .. } => {
                // docs/CRYPTO_CONTRACT.md: a `CloudSession` is a long-lived
                // accounts-service session, not something a WebSocket
                // handshake carries directly. A caller (a sync/vault link)
                // must mint a short-lived JWT via `POST {url}/api/v1/token`
                // first and connect with `AuthMethod::Bearer { token: jwt }`
                // instead.
                return Err(ClientError::Connection(
                    "CloudSession auth must be resolved to a Bearer token (via POST /api/v1/token) before connecting".into(),
                ));
            }
        }

        let opened = crate::websocket::open(ws_url, &headers).await?;
        // A server on the network holds every connection to its limit on a
        // message, and so does the client, refusing a request over it as
        // the server would (`pimble_rpc::message_limit`).
        let limit = pimble_rpc::dispatch::session::Limits::NETWORK.max_message_bytes;
        Ok(crate::frames::client_over(opened.out, opened.incoming, base_url, crate::frames::PeerFrames::known(opened.frames), limit))
    }

    /// Open the browser's `WebSocket` to `ws_url`, carrying `auth` as an
    /// `access_token` query parameter: the `WebSocket` constructor takes a URL
    /// and a subprotocol list and nothing else, so a header is not available.
    /// `Bearer` and `ApiKey` both put their secret there and the server tries
    /// each of its verifiers against it.
    #[cfg(target_arch = "wasm32")]
    async fn open_socket(ws_url: &Url, auth: &AuthMethod, format: Option<&PeerFormat>, base_url: Url) -> Result<Self> {
        let ws_url = match format {
            Some(format) => url_with_format(ws_url, format),
            None => ws_url.clone(),
        };
        let ws_url = &ws_url;
        let ws_url = match auth {
            AuthMethod::None => ws_url.clone(),
            AuthMethod::Bearer { token } => url_with_access_token(ws_url, token),
            AuthMethod::ApiKey { key } => url_with_access_token(ws_url, key),
            AuthMethod::OAuth2 { .. } => {
                return Err(ClientError::Connection(
                    "OAuth2 auth is not supported by connect_with_auth".into(),
                ));
            }
            AuthMethod::CloudSession { .. } => {
                return Err(ClientError::Connection(
                    "CloudSession auth must be resolved to a Bearer token (via POST /api/v1/token) before connecting".into(),
                ));
            }
        };

        let opened = crate::websocket_web::open(&ws_url).await?;
        // A server on the network holds every connection to its limit on a
        // message, and so does the client, refusing a request over it as
        // the server would (`pimble_rpc::message_limit`).
        let limit = pimble_rpc::dispatch::session::Limits::NETWORK.max_message_bytes;
        Ok(crate::frames::client_over(opened.out, opened.incoming, base_url, crate::frames::PeerFrames::known(opened.frames), limit))
    }

    /// Whether the WebSocket connection is still up. False once the server
    /// has gone away (the background task has closed), even before any call
    /// has failed.
    pub fn is_connected(&self) -> bool {
        self.client.is_connected()
    }

    /// Resolves once the connection is lost (or immediately if it already
    /// is). Lets a caller notice a dead server without waiting for a call to
    /// fail.
    pub async fn on_disconnect(&self) {
        self.client.on_disconnect().await
    }

    /// Get the server URL
    pub fn url(&self) -> &Url {
        &self.base_url
    }

    /// Connect with `auth`, and on a `401`/`403` handshake rejection return
    /// the decision-5 wording (docs/history/HARDENING_CONTRACT.md) naming `url`
    /// instead of the raw transport error: "refused the credentials" for a
    /// wrong or missing token, "refused the connection" for the edge's
    /// `Origin` check. Any other failure keeps its own message. Used
    /// wherever a server connects to a remote on a caller's behalf
    /// (`addRemoteStore`, `setStoreSync`, `listRemoteStores`, a sync link) so
    /// the error a client eventually sees always explains which of the two
    /// happened.
    pub async fn connect_with_auth_describing_errors(url: &Url, auth: &AuthMethod) -> Result<Self> {
        Self::connect_announcing_describing_errors(url, auth, &PeerFormat::this_build()).await
    }

    /// [`PimbleClient::connect_with_auth_describing_errors`], announcing
    /// `format` (a server connecting to a remote announces its own).
    pub async fn connect_announcing_describing_errors(url: &Url, auth: &AuthMethod, format: &PeerFormat) -> Result<Self> {
        Self::connect_announcing(url.as_str(), auth, Some(format))
            .await
            .map_err(|e| ClientError::Connection(describe_connect_error(url, &e)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_token_goes_in_the_query() {
        let url: Url = "wss://pimble.example/rpc".parse().unwrap();
        let out = url_with_access_token(&url, "abc123");
        assert_eq!(out.as_str(), "wss://pimble.example/rpc?access_token=abc123");
    }

    #[test]
    fn access_token_keeps_other_parameters_and_replaces_its_own() {
        let url: Url = "wss://pimble.example/rpc?store=one&access_token=stale".parse().unwrap();
        let out = url_with_access_token(&url, "fresh");
        let pairs: Vec<(String, String)> = out
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("store".to_string(), "one".to_string()),
                ("access_token".to_string(), "fresh".to_string()),
            ]
        );
    }

    #[test]
    fn the_format_goes_in_the_query_beside_the_token() {
        let url: Url = "wss://pimble.example/rpc?pimble_format=stale".parse().unwrap();
        let format = PeerFormat { formats: pimble_core::format::Formats { reads: 2, writes: 1 }, app: Some("0.38.0".into()) };
        let out = url_with_access_token(&url_with_format(&url, &format), "abc");
        let pairs: Vec<(String, String)> = out.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
        assert_eq!(pairs, vec![("pimble_format".into(), "reads=2; writes=1; app=0.38.0".into()), ("access_token".into(), "abc".into())]);
        assert_eq!(PeerFormat::parse(Some(&pairs[0].1)), format);
    }

    #[test]
    fn access_token_is_percent_encoded() {
        let url: Url = "wss://pimble.example/rpc".parse().unwrap();
        // A JWT never contains these, but a static token set by hand might.
        let out = url_with_access_token(&url, "a b&c=d");
        assert_eq!(out.query().unwrap(), "access_token=a+b%26c%3Dd");
        assert_eq!(
            out.query_pairs().next().unwrap().1.into_owned(),
            "a b&c=d",
            "the server reads back exactly what was put in"
        );
    }
}
