//! RPC client implementation

use std::path::{Path, PathBuf};

use jsonrpsee::core::client::SubscriptionClientT;
// The transport differs per target but the client type does not:
// `jsonrpsee::ws_client::WsClient` and what `WasmClientBuilder` builds are both
// `jsonrpsee_core::client::Client`, so every RPC method below is written once.
use jsonrpsee::core::client::Client as RpcClient;
#[cfg(target_arch = "wasm32")]
use jsonrpsee::wasm_client::WasmClientBuilder;
#[cfg(not(target_arch = "wasm32"))]
use jsonrpsee::ws_client::{HeaderMap, HeaderValue, WsClientBuilder};
use pimble_core::{AuthMethod, BlobId, BlobUrl, Node, NodeId, Place, RemoteEndpoint, Store, StoreAccess, StoreId, StoreKind, SyncState};
use pimble_core::MountRef;
use pimble_rpc::{
    DiagnosticsLog, SendDiagnosticsRequest, SetDiagnosticsRequest,
    AddScopeBlobsRequest, AgentGrant, AgentInfo, CreateAgentRequest, CreateAgentResponse, RemoveAgentRequest, UpdateAgentRequest,
    AddRemoteStoreRequest, ApplyEditRequest, CloseStoreRequest, CloudAddHostedStoreRequest,
    CloudHostStoreRequest, CloudHostedStoreInfo, CloudListHostedStoresResponse, CloudRelayStoreRequest, CloudShareInfoResponse, CloudShareInviteRequest, CloudShareNodeRequest, CloudShareRef,
    CloudShareRemoveMemberRequest, CloudSignInRequest, CloudStatusResponse, CloudStopRelayingRequest, DeleteVaultStoreRequest, GetScopesRequest, MemberRole, Scope,
    SetScopeRequest, VaultDocKeys, VaultSetDocKeysRequest,
    CreateMountRequest, CreateNodeRequest, CreateStoreRequest, DeleteNodeRequest,
    EditOperation, GetChildrenRequest, GetMountStateRequest, GetNodeRequest, GetNodesRequest, GetStoreSyncRequest, GetStoreSyncResponse, SetStoreSyncRequest,
    ListDeletedRequest, ResolveLinkRequest, ListRemoteStoresRequest, MoveNodeRequest, MoveNodeResponse, MoveNodesRequest, MoveNodesResponse, NodeContentChangedNotification, NodeStateVector,
    TransplantNodeRequest, TransplantNodeResponse,
    OpenStoreRequest, PimbleApiClient, RebuildIndexRequest, RemoveReplicaRequest,
    BacklinksRequest, SearchRequest, SearchResultItem, StoreChangedNotification, SyncNodesRequest, UndeleteNodeRequest,
    VaultAppendRequest, VaultAppendResponse, VaultDocId,
    VaultDocInfo, VaultFetchRequest, VaultFetchResponse, VaultListDocsRequest, VaultListDocsResponse,
    VaultSnapshotRequest, MAX_SYNC_NODE_CONTENTS, VaultReport, VaultReportRequest, VaultReportsRequest,
    GetBlobRequest, HaveBlobsRequest, PutBlobRequest, BLOB_CHUNK_BYTES,
};
use tracing::debug;
use url::Url;

use crate::error::{ClientError, Result};

mod account;

/// Client for connecting to a Pimble server via WebSocket.
///
/// Uses WebSocket transport to support both RPC calls and subscriptions.
///
/// The same API on both targets. Natively the transport is jsonrpsee's
/// `ws-client` (tokio and tungstenite) and a credential travels in a request
/// header; on `wasm32` it is jsonrpsee's `wasm-client` (the browser's own
/// `WebSocket` through web-sys), where no header can be set and the credential
/// travels as an `access_token` query parameter instead.
pub struct PimbleClient {
    client: RpcClient,
    base_url: Url,
    /// How large a page of a vault log `vault_fetch` asks for
    /// (`pimble_rpc::VAULT_FETCH_PAGE_BYTES`; a fault test makes it small so
    /// a read spans many pages).
    vault_page_bytes: u64,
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
        jsonrpsee::core::client::Error::Call(obj) => ClientError::Server { code: obj.code(), message: obj.message().to_string() },
        other => ClientError::Rpc(other.to_string()),
    }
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
    pub async fn connect_with_auth(url: impl AsRef<str>, auth: &AuthMethod) -> Result<Self> {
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

        let client = Self::build_transport(&ws_url, auth).await?;

        // `ws_url` may carry the credential on wasm32, so only the base URL is
        // ever logged.
        debug!("Connected to Pimble server at {}", base_url);

        Ok(Self { client, base_url, vault_page_bytes: pimble_rpc::VAULT_FETCH_PAGE_BYTES })
    }

    /// A client over an already-built jsonrpsee client (another transport:
    /// [`PimbleClient::in_process`]).
    pub(crate) fn from_rpc_client(client: RpcClient, base_url: Url) -> Self {
        Self { client, base_url, vault_page_bytes: pimble_rpc::VAULT_FETCH_PAGE_BYTES }
    }

    /// Read vault logs in pages of at most `bytes` from now on (at least one
    /// entry a page, whatever its size). For tests that need a read to span
    /// pages (docs/CONVERGENCE_CONTRACT.md, "Proving it").
    pub fn set_vault_page_bytes(&mut self, bytes: u64) {
        self.vault_page_bytes = bytes.max(1);
    }

    /// Open the WebSocket to `ws_url`, carrying `auth` in a request header.
    #[cfg(not(target_arch = "wasm32"))]
    async fn build_transport(ws_url: &Url, auth: &AuthMethod) -> Result<RpcClient> {
        let mut builder = WsClientBuilder::default()
            .max_request_size(pimble_rpc::MAX_MESSAGE_BYTES)
            .max_response_size(pimble_rpc::MAX_MESSAGE_BYTES);
        match auth {
            AuthMethod::None => {}
            AuthMethod::Bearer { token } => {
                let mut headers = HeaderMap::new();
                let value = HeaderValue::from_str(&format!("Bearer {}", token))
                    .map_err(|e| ClientError::Connection(format!("Invalid bearer token: {}", e)))?;
                headers.insert("authorization", value);
                builder = builder.set_headers(headers);
            }
            AuthMethod::ApiKey { key } => {
                let mut headers = HeaderMap::new();
                let value = HeaderValue::from_str(key)
                    .map_err(|e| ClientError::Connection(format!("Invalid API key: {}", e)))?;
                headers.insert("x-api-key", value);
                builder = builder.set_headers(headers);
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

        builder
            .build(ws_url)
            .await
            .map_err(|e| ClientError::Connection(e.to_string()))
    }

    /// Open the browser's `WebSocket` to `ws_url`, carrying `auth` as an
    /// `access_token` query parameter: the `WebSocket` constructor takes a URL
    /// and a subprotocol list and nothing else, so a header is not available.
    /// `Bearer` and `ApiKey` both put their secret there and the server tries
    /// each of its verifiers against it.
    #[cfg(target_arch = "wasm32")]
    async fn build_transport(ws_url: &Url, auth: &AuthMethod) -> Result<RpcClient> {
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

        WasmClientBuilder::default()
            .build(ws_url.as_str())
            .await
            .map_err(|e| ClientError::Connection(e.to_string()))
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
        Self::connect_with_auth(url.as_str(), auth)
            .await
            .map_err(|e| ClientError::Connection(describe_connect_error(url, &e)))
    }

    // ========================================================================
    // Store Operations
    // ========================================================================

    /// Create a new local `Plain` store with a freshly generated id. See
    /// [`PimbleClient::create_store_with`] for a chosen `kind`/`store_id`
    /// (docs/CRYPTO_CONTRACT.md).
    pub async fn create_store(&self, path: impl AsRef<Path>, name: impl Into<String>) -> Result<(StoreId, NodeId)> {
        self.create_store_with(path, name, StoreKind::Plain, None).await
    }

    /// Create a new store of `kind` (`Plain` or `Vault`), under `store_id`
    /// when given (refused if that id is already open) or a freshly
    /// generated one otherwise (docs/CRYPTO_CONTRACT.md: the accounts
    /// service uses `store_id` to create a hosted twin of a local store
    /// under the local store's own id). The returned `NodeId` is a `Vault`
    /// store's manifest root id, which has no meaning there — a vault store
    /// has no tree on this server.
    pub async fn create_store_with(
        &self,
        path: impl AsRef<Path>,
        name: impl Into<String>,
        kind: StoreKind,
        store_id: Option<StoreId>,
    ) -> Result<(StoreId, NodeId)> {
        let request = CreateStoreRequest {
            path: path.as_ref().to_path_buf(),
            name: name.into(),
            kind,
            store_id,
        };

        let response = self
            .client
            .create_store(request)
            .await
            .map_err(rpc_error)?;

        Ok((response.store_id, response.root_node_id))
    }

    /// Open an existing store
    pub async fn open_store(&self, path: impl AsRef<Path>) -> Result<Store> {
        let request = OpenStoreRequest {
            path: path.as_ref().to_path_buf(),
        };

        let response = self
            .client
            .open_store(request)
            .await
            .map_err(rpc_error)?;

        Ok(response.store)
    }

    /// Close a store
    pub async fn close_store(&self, store_id: StoreId) -> Result<()> {
        let request = CloseStoreRequest { store_id };

        self.client
            .close_store(request)
            .await
            .map_err(rpc_error)?;

        Ok(())
    }

    /// List all open stores
    pub async fn list_stores(&self) -> Result<Vec<Store>> {
        let response = self
            .client
            .list_stores()
            .await
            .map_err(rpc_error)?;

        Ok(response.stores)
    }

    // ========================================================================
    // Node Operations
    // ========================================================================

    /// Get a single node
    pub async fn get_node(&self, store_id: StoreId, node_id: NodeId) -> Result<Node> {
        let request = GetNodeRequest { store_id, node_id };

        let response = self
            .client
            .get_node(request)
            .await
            .map_err(rpc_error)?;

        Ok(response.node)
    }

    /// Get multiple nodes
    pub async fn get_nodes(&self, store_id: StoreId, node_ids: Vec<NodeId>) -> Result<Vec<Node>> {
        let request = GetNodesRequest { store_id, node_ids };

        let response = self
            .client
            .get_nodes(request)
            .await
            .map_err(rpc_error)?;

        Ok(response.nodes)
    }

    /// Create a new node
    pub async fn create_node(
        &self,
        store_id: StoreId,
        parent_id: Option<NodeId>,
        node_type: impl Into<String>,
        title: impl Into<String>,
    ) -> Result<NodeId> {
        self.create_node_with(store_id, parent_id, node_type, title, None, Default::default(), Place::Last).await
    }

    /// Create a new node that starts with `content` (a yrs update merged into
    /// its document) and `custom` metadata, in the one edit that creates it, at `place` among the parent's children.
    pub async fn create_node_with(
        &self,
        store_id: StoreId,
        parent_id: Option<NodeId>,
        node_type: impl Into<String>,
        title: impl Into<String>,
        content: Option<Vec<u8>>,
        custom: std::collections::HashMap<String, serde_json::Value>,
        place: Place,
    ) -> Result<NodeId> {
        use base64::Engine;
        let request = CreateNodeRequest {
            store_id,
            parent_id,
            node_type: node_type.into(),
            title: title.into(),
            content: content.map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes)),
            custom,
            place,
        };

        let response = self
            .client
            .create_node(request)
            .await
            .map_err(rpc_error)?;

        Ok(response.node_id)
    }

    /// Create an attachment of `host_id` (a discussion on it) that starts
    /// with `content` and `custom`, in the one edit that creates it.
    pub async fn create_attachment(
        &self,
        store_id: StoreId,
        host_id: NodeId,
        node_type: impl Into<String>,
        title: impl Into<String>,
        content: Option<Vec<u8>>,
        custom: std::collections::HashMap<String, serde_json::Value>,
    ) -> Result<NodeId> {
        use base64::Engine;
        let request = pimble_rpc::types::CreateAttachmentRequest {
            store_id,
            host_id,
            node_type: node_type.into(),
            title: title.into(),
            content: content.map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes)),
            custom,
        };
        self.client.create_attachment(request).await.map(|r| r.node_id).map_err(rpc_error)
    }

    /// Who this connection is, as the server judges it: `(sub, name)`, the
    /// sub absent for the server's own operator.
    pub async fn who_am_i(&self) -> Result<(Option<String>, String)> {
        self.client.who_am_i().await.map(|r| (r.sub, r.name)).map_err(rpc_error)
    }

    /// Merge `state` (this device's personal document) with the signed-in
    /// account's hosted one; answers the merged state.
    /// `(merged, off)`: `off` when another device turned it off.
    pub async fn cloud_personal_sync(&self, state: &[u8], enabled: bool, turn_on: bool) -> Result<(Vec<u8>, bool)> {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD;
        let request = pimble_rpc::types::CloudPersonalSyncRequest { state: b64.encode(state), enabled, turn_on };
        let answer = self.client.cloud_personal_sync(request).await.map_err(rpc_error)?;
        let merged = b64.decode(answer.state).map_err(|e| crate::ClientError::Rpc(e.to_string()))?;
        Ok((merged, answer.off))
    }

    /// Every discussion in a store this connection may read, with content.
    pub async fn list_discussions(&self, store_id: StoreId) -> Result<Vec<Node>> {
        let request = pimble_rpc::types::ListDiscussionsRequest { store_id };
        self.client.list_discussions(request).await.map(|r| r.nodes).map_err(rpc_error)
    }

    /// A node's live attachments, oldest first, with their content.
    pub async fn list_attachments(&self, store_id: StoreId, node_id: NodeId) -> Result<Vec<Node>> {
        let request = pimble_rpc::types::ListAttachmentsRequest { store_id, node_id };
        self.client.list_attachments(request).await.map(|r| r.nodes).map_err(rpc_error)
    }

    /// Delete a node and its subtree (a tombstone; see `undelete_node`).
    pub async fn delete_node(&self, store_id: StoreId, node_id: NodeId) -> Result<()> {
        let request = DeleteNodeRequest { store_id, node_id };

        self.client
            .delete_node(request)
            .await
            .map_err(rpc_error)?;

        Ok(())
    }

    /// Bring a deleted node and what the same deletion took with it back.
    pub async fn undelete_node(&self, store_id: StoreId, node_id: NodeId) -> Result<()> {
        let request = UndeleteNodeRequest { store_id, node_id };

        self.client
            .undelete_node(request)
            .await
            .map_err(rpc_error)?;

        Ok(())
    }

    /// Move a node to a new parent. The answer names the id the node has
    /// now: `node_id` after a plain move, a new one after a transplant (the
    /// move left a share, docs/MOVE_CONTRACT.md), with the shares it left.
    pub async fn move_node(
        &self,
        store_id: StoreId,
        node_id: NodeId,
        new_parent_id: NodeId,
        place: Place,
    ) -> Result<MoveNodeResponse> {
        let request = MoveNodeRequest {
            store_id,
            node_id,
            new_parent_id,
            place,
        };

        self.client
            .move_node(request)
            .await
            .map_err(rpc_error)
    }

    /// Move several nodes of one store under one parent, in order, all or
    /// none (`moveNodes`).
    pub async fn move_nodes(
        &self,
        store_id: StoreId,
        node_ids: Vec<NodeId>,
        new_parent_id: NodeId,
        place: Place,
    ) -> Result<MoveNodesResponse> {
        self.client
            .move_nodes(MoveNodesRequest { store_id, node_ids, new_parent_id, place })
            .await
            .map_err(rpc_error)
    }

    /// Move a node into another store: always a transplant
    /// (docs/MOVE_CONTRACT.md "Between stores"). The answer names the new
    /// root's id in `to_store_id`.
    pub async fn transplant_node(
        &self,
        from_store_id: StoreId,
        node_id: NodeId,
        to_store_id: StoreId,
        new_parent_id: NodeId,
        place: Place,
    ) -> Result<TransplantNodeResponse> {
        let request = TransplantNodeRequest { from_store_id, node_id, to_store_id, new_parent_id, place };

        self.client
            .transplant_node(request)
            .await
            .map_err(rpc_error)
    }

    /// What "Recently Deleted..." shows for a store.
    pub async fn list_deleted(&self, store_id: StoreId) -> Result<Vec<pimble_core::DeletedNode>> {
        let request = ListDeletedRequest { store_id };

        self.client
            .list_deleted(request)
            .await
            .map(|answer| answer.nodes)
            .map_err(rpc_error)
    }

    /// Where a link to `node_id` in `store_id` leads now (`resolveLink`).
    pub async fn resolve_link(&self, store_id: StoreId, node_id: NodeId) -> Result<pimble_core::LinkResolution> {
        self.client
            .resolve_link(ResolveLinkRequest { store_id, node_id })
            .await
            .map(|answer| answer.resolution)
            .map_err(rpc_error)
    }

    /// Get children of a node. Returns the canonical store the children live
    /// in (the mount's source store when `node_id` is a mount point) and the
    /// children themselves; address each child by `(store, child.id)`.
    pub async fn get_children(&self, store_id: StoreId, node_id: NodeId) -> Result<(StoreId, Vec<Node>)> {
        let request = GetChildrenRequest { store_id, node_id };

        let response = self
            .client
            .get_children(request)
            .await
            .map_err(rpc_error)?;

        Ok((response.store_id, response.children))
    }

    // ========================================================================
    // Mount Operations
    // ========================================================================

    /// Create a mount point node in a store
    pub async fn create_mount(
        &self,
        store_id: StoreId,
        parent_id: NodeId,
        source_store_id: StoreId,
        source_node_id: NodeId,
        title: Option<String>,
    ) -> Result<(NodeId, MountRef)> {
        let request = CreateMountRequest {
            store_id,
            parent_id,
            source_store_id,
            source_node_id,
            title,
        };

        let response = self
            .client
            .create_mount(request)
            .await
            .map_err(rpc_error)?;

        Ok((response.node_id, response.mount_ref))
    }

    /// Get the state of a mount point
    pub async fn get_mount_state(
        &self,
        store_id: StoreId,
        node_id: NodeId,
    ) -> Result<(pimble_core::MountState, MountRef)> {
        let request = GetMountStateRequest { store_id, node_id };

        let response = self
            .client
            .get_mount_state(request)
            .await
            .map_err(rpc_error)?;

        Ok((response.state, response.mount_ref))
    }

    // ========================================================================
    // Replica Sync Operations (docs/SYNC_CONTRACT.md)
    // ========================================================================

    /// Create a local replica of `remote_store_id` as held by `remote`,
    /// linked to it. Returns the opened store. `path: None` lets the server
    /// choose the replica's location (`<data dir>/pimble/replicas/<store
    /// id>.pimble`); `Some` places it there instead (refused if it exists).
    pub async fn add_remote_store(
        &self,
        remote: RemoteEndpoint,
        remote_store_id: StoreId,
        path: Option<PathBuf>,
    ) -> Result<Store> {
        let request = AddRemoteStoreRequest {
            remote,
            remote_store_id,
            path,
        };
        let response = self
            .client
            .add_remote_store(request)
            .await
            .map_err(rpc_error)?;
        Ok(response.store)
    }

    /// Link a local store to its twin on `remote` (`Some`) or unlink it
    /// (`None`). Returns the link and its state.
    pub async fn set_store_sync(
        &self,
        store_id: StoreId,
        remote: Option<RemoteEndpoint>,
    ) -> Result<(Option<RemoteEndpoint>, SyncState)> {
        let request = SetStoreSyncRequest { store_id, remote };
        let response = self
            .client
            .set_store_sync(request)
            .await
            .map_err(rpc_error)?;
        Ok((response.remote, response.state))
    }

    /// Like [`PimbleClient::set_store_sync`], but also reports the link's
    /// mode (`Plain` or `Vault`), the way [`PimbleClient::get_store_sync_with_mode`]
    /// does for a read. The two-element wrapper stays for its callers.
    pub async fn set_store_sync_with_mode(
        &self,
        store_id: StoreId,
        remote: Option<RemoteEndpoint>,
    ) -> Result<(Option<RemoteEndpoint>, SyncState, StoreKind)> {
        let request = SetStoreSyncRequest { store_id, remote };
        let response = self
            .client
            .set_store_sync(request)
            .await
            .map_err(rpc_error)?;
        Ok((response.remote, response.state, response.sync_mode))
    }

    /// A store's sync link (`None` when unlinked) and its current state.
    pub async fn get_store_sync(&self, store_id: StoreId) -> Result<(Option<RemoteEndpoint>, SyncState)> {
        let request = GetStoreSyncRequest { store_id };
        let response = self
            .client
            .get_store_sync(request)
            .await
            .map_err(rpc_error)?;
        Ok((response.remote, response.state))
    }

    /// Like [`PimbleClient::get_store_sync`], but also reports whether the
    /// link is an ordinary `Plain` sync link or a `Vault` link
    /// (docs/CRYPTO_CONTRACT.md) — a separate method so the existing
    /// two-element tuple callers (and `BackendCommand::GetStoreSync`'s event
    /// shape) don't have to change.
    pub async fn get_store_sync_with_mode(&self, store_id: StoreId) -> Result<(Option<RemoteEndpoint>, SyncState, StoreKind)> {
        let request = GetStoreSyncRequest { store_id };
        let response = self
            .client
            .get_store_sync(request)
            .await
            .map_err(rpc_error)?;
        Ok((response.remote, response.state, response.sync_mode))
    }

    /// Like [`PimbleClient::get_store_sync_with_mode`], with what this
    /// device may change in the store (`Store::access`: a share's reader
    /// reads, docs/NODE_DOCUMENT_CONTRACT.md section 5). A separate method
    /// for the same reason.
    pub async fn get_store_sync_with_access(&self, store_id: StoreId) -> Result<(Option<RemoteEndpoint>, SyncState, StoreKind, StoreAccess)> {
        let response = self.client.get_store_sync(GetStoreSyncRequest { store_id }).await.map_err(rpc_error)?;
        Ok((response.remote, response.state, response.sync_mode, response.access))
    }

    /// A store's sync answer whole: the link, its state and mode, and what
    /// this device may change in the store (`access`, `read_only_roots`).
    /// What the app asks with, since it keeps all of it.
    pub async fn get_store_sync_response(&self, store_id: StoreId) -> Result<GetStoreSyncResponse> {
        self.client.get_store_sync(GetStoreSyncRequest { store_id }).await.map_err(rpc_error)
    }

    /// [`PimbleClient::set_store_sync`], answering whole like
    /// [`PimbleClient::get_store_sync_response`].
    pub async fn set_store_sync_response(&self, store_id: StoreId, remote: Option<RemoteEndpoint>) -> Result<GetStoreSyncResponse> {
        self.client.set_store_sync(SetStoreSyncRequest { store_id, remote }).await.map_err(rpc_error)
    }

    /// The stores `remote` has open, fetched by the server this client is
    /// connected to (with `remote.auth`, or its saved credential for that
    /// remote when `remote.auth` is `None`).
    pub async fn list_remote_stores(&self, remote: RemoteEndpoint) -> Result<Vec<Store>> {
        let request = ListRemoteStoresRequest { remote };
        let response = self
            .client
            .list_remote_stores(request)
            .await
            .map_err(rpc_error)?;
        Ok(response.stores)
    }

    /// Stop a replica's sync link, close it, and delete its directory.
    /// `force` removes a replica whose link is not `Synced` (its unsynced
    /// changes are lost).
    pub async fn remove_replica(&self, store_id: StoreId, force: bool) -> Result<()> {
        let request = RemoveReplicaRequest { store_id, force };
        self.client
            .remove_replica(request)
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    // ========================================================================
    // Edit Operations (collaborative editing)
    // ========================================================================

    /// Change a node's document and send what changed as one `applyEdit`,
    /// the one way anything in a node is written (docs/API_CONTRACT.md):
    /// fetch the document, let `edit` change it (it gets the time to stamp,
    /// RFC 3339 UTC with milliseconds), send the delta under `client_id`.
    /// A rename, a tag or an icon touches only the keys it names, so a
    /// concurrent edit of another key on another device is kept. An edit
    /// that changes nothing still sends a no-op update, which the server
    /// merges as one.
    pub async fn edit_node(
        &self,
        store_id: StoreId,
        node_id: NodeId,
        client_id: &str,
        edit: impl FnOnce(&mut pimble_crdt::NodeDoc, &str) -> pimble_crdt::Result<()>,
    ) -> Result<()> {
        use base64::Engine as _;
        let node = self.get_node(store_id, node_id).await?;
        let mut doc = pimble_crdt::NodeDoc::load(&node.content)
            .map_err(|e| ClientError::Rpc(format!("The node's document could not be read: {e}")))?;
        let before = doc.state_vector();
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        edit(&mut doc, &now).map_err(|e| ClientError::Rpc(e.to_string()))?;
        let delta = doc.diff_since(&before).map_err(|e| ClientError::Rpc(e.to_string()))?;
        let changes = base64::engine::general_purpose::STANDARD.encode(delta);
        self.apply_edit(store_id, node_id, client_id, EditOperation::IncrementalChanges { changes }).await
    }

    /// Apply an edit operation to a node and broadcast to other clients.
    pub async fn apply_edit(
        &self,
        store_id: StoreId,
        node_id: NodeId,
        client_id: &str,
        operation: EditOperation,
    ) -> Result<()> {
        let request = ApplyEditRequest {
            store_id,
            node_id,
            client_id: client_id.to_string(),
            operation,
        };

        self.client
            .apply_edit(request)
            .await
            .map_err(rpc_error)?;

        Ok(())
    }

    // ========================================================================
    // Pictures (docs/IMAGES_CONTRACT.md)
    // ========================================================================

    /// Store `bytes` as a picture about to be inserted in `node_id`'s text
    /// and return the `src` to give the image. `mime` is one of
    /// `pimble_core::ImageMime::ALL` and must be what the bytes are. A
    /// picture too large for one message goes in chunks of
    /// [`BLOB_CHUNK_BYTES`]; the caller sees one call either way. The server
    /// refuses a picture over `pimble_core::MAX_IMAGE_BYTES` with a sentence.
    pub async fn put_blob(&self, store_id: StoreId, node_id: NodeId, mime: &str, bytes: &[u8]) -> Result<BlobUrl> {
        self.put_blob_as(store_id, node_id, None, mime, bytes).await
    }

    /// Copy a picture minted elsewhere into `store_id` under its own id
    /// (`blob_id`), judged as a write of `node_id`, a node whose document
    /// names it (docs/IMAGES_CONTRACT.md "Replication"). Nothing is sent
    /// twice: a server that holds the picture answers the first chunk as
    /// complete.
    pub async fn put_blob_copy(&self, store_id: StoreId, node_id: NodeId, blob_id: BlobId, mime: &str, bytes: &[u8]) -> Result<BlobUrl> {
        self.put_blob_as(store_id, node_id, Some(blob_id), mime, bytes).await
    }

    async fn put_blob_as(&self, store_id: StoreId, node_id: NodeId, copy_of: Option<BlobId>, mime: &str, bytes: &[u8]) -> Result<BlobUrl> {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD;
        let whole = bytes.len() <= BLOB_CHUNK_BYTES;
        let total = bytes.len() as u64;

        let mut url: Option<BlobUrl> = None;
        let mut offset = 0usize;
        loop {
            let end = bytes.len().min(offset + BLOB_CHUNK_BYTES);
            let request = PutBlobRequest {
                store_id,
                node_id,
                mime: mime.to_string(),
                bytes: b64.encode(&bytes[offset..end]),
                offset: offset as u64,
                total: (!whole).then_some(total),
                blob_id: url.map(|url| url.blob),
                copy_of: if url.is_none() { copy_of } else { None },
            };
            let response = self.client.put_blob(request).await.map_err(rpc_error)?;
            if response.complete {
                return Ok(response.url);
            }
            if response.received != end as u64 || end == bytes.len() {
                return Err(ClientError::Rpc("The server lost track of this picture's upload.".to_string()));
            }
            url = Some(response.url);
            offset = end;
        }
    }

    /// Read a picture: its MIME type and its bytes, fetched in as many
    /// messages as its size needs.
    pub async fn get_blob(&self, store_id: StoreId, blob_id: BlobId) -> Result<(String, Vec<u8>)> {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD;

        let mut bytes: Vec<u8> = Vec::new();
        loop {
            let request = GetBlobRequest { store_id, blob_id, offset: bytes.len() as u64 };
            let response = self.client.get_blob(request).await.map_err(rpc_error)?;
            let chunk = b64.decode(&response.bytes).map_err(|e| ClientError::Rpc(format!("Invalid base64: {}", e)))?;
            // A blob never changes, so the chunks of one are always chunks
            // of the same bytes; an answer that does not continue where the
            // last one stopped is a broken server, not a new version.
            if response.offset != bytes.len() as u64 || chunk.is_empty() || bytes.len() + chunk.len() > response.total as usize {
                return Err(ClientError::Rpc("The server sent this picture out of order.".to_string()));
            }
            // Room for the whole picture at once, rather than the doubling
            // that would leave up to twice its size allocated.
            if bytes.is_empty() {
                bytes.reserve_exact(response.total as usize);
            }
            bytes.extend_from_slice(&chunk);
            if bytes.len() as u64 == response.total {
                return Ok((response.mime, bytes));
            }
        }
    }

    /// Which of `ids` the server does not hold in `store_id`, in the order
    /// given.
    pub async fn have_blobs(&self, store_id: StoreId, ids: &[BlobId]) -> Result<Vec<BlobId>> {
        self.client
            .have_blobs(HaveBlobsRequest { store_id, ids: ids.to_vec() })
            .await
            .map(|answer| answer.missing)
            .map_err(rpc_error)
    }

    // ========================================================================
    // Sync Operations
    // ========================================================================

    /// Sync one node's document: send our yrs state vector, get back
    /// everything the server has beyond it plus the server's own state
    /// vector. Stateless on both ends. A one-node `syncNodes`; an error if
    /// the server does not have the node.
    pub async fn sync_node_content(
        &self,
        store_id: StoreId,
        node_id: NodeId,
        state_vector: &[u8],
    ) -> Result<(Vec<u8>, Vec<u8>)> {
        let mut nodes = self.sync_node_contents(store_id, &[(node_id, state_vector.to_vec())]).await?;
        match nodes.pop() {
            Some((id, diff, server_sv)) if id == node_id => Ok((diff, server_sv)),
            _ => Err(ClientError::Rpc(format!("Node not found: {}", node_id))),
        }
    }

    /// Sync the documents of many nodes: for each `(node, state vector)`,
    /// get back `(node, diff, server state vector)`, in request order, for
    /// every node the server has (others are left out). The name is from
    /// the days documents held content only; it is `sync_nodes` without the
    /// unknown-id listing, kept for its callers.
    pub async fn sync_node_contents(
        &self,
        store_id: StoreId,
        nodes: &[(NodeId, Vec<u8>)],
    ) -> Result<Vec<(NodeId, Vec<u8>, Vec<u8>)>> {
        let (answers, _) = self.sync_nodes(store_id, nodes, false).await?;
        Ok(answers)
    }

    /// Sync node documents (docs/NODE_DOCUMENT_CONTRACT.md section 4): for
    /// each `(node, state vector)` named, `(node, diff, server state
    /// vector)` back, in request order, for every node the server has; and,
    /// with `list_unknown`, the ids of every document the server holds that
    /// `nodes` did not name (tombstones included). Splits the list into
    /// requests of at most `MAX_SYNC_NODE_CONTENTS` nodes, each asking for
    /// at most `SYNC_ANSWER_BYTES` of diffs: what the server defers is asked
    /// for again, so a large document travels alone. A request that still
    /// fails as too big (a server from before `max_bytes`) is asked again a
    /// document at a time, and one document over the limit is an error that
    /// names it (`too_big_sentence`). The unknown ids are asked for once
    /// and every named id is taken out of the answer, so the split is
    /// invisible to the caller. `nodes` may be empty: with `list_unknown`
    /// that asks for every id the store holds.
    pub async fn sync_nodes(
        &self,
        store_id: StoreId,
        nodes: &[(NodeId, Vec<u8>)],
        list_unknown: bool,
    ) -> Result<(Vec<(NodeId, Vec<u8>, Vec<u8>)>, Vec<NodeId>)> {
        let mut answers = Vec::with_capacity(nodes.len());
        let mut unknown = Vec::new();
        // One request even for an empty list, so `list_unknown` on nothing
        // still answers with everything.
        let chunks: Vec<&[(NodeId, Vec<u8>)]> = if nodes.is_empty() {
            vec![&[]]
        } else {
            nodes.chunks(MAX_SYNC_NODE_CONTENTS).collect()
        };
        for (i, chunk) in chunks.into_iter().enumerate() {
            let mut pending: Vec<(NodeId, Vec<u8>)> = chunk.to_vec();
            let mut list = list_unknown && i == 0;
            loop {
                let (got, deferred, listed) = match self.sync_nodes_once(store_id, &pending, list).await {
                    Ok(answer) => answer,
                    Err(e) if e.is_too_big() => {
                        // Asked again one document at a time: the one too
                        // large is named.
                        let mut got = Vec::new();
                        let mut listed = Vec::new();
                        if list {
                            listed = self.sync_nodes_once(store_id, &[], true).await?.2;
                        }
                        for one in &pending {
                            match self.sync_nodes_once(store_id, std::slice::from_ref(one), false).await {
                                Ok((mut g, _, _)) => got.append(&mut g),
                                Err(e) if e.is_too_big() => {
                                    return Err(ClientError::Server { code: crate::error::TOO_BIG_RESPONSE, message: crate::error::too_big_sentence(store_id, one.0) })
                                }
                                Err(e) => return Err(e),
                            }
                        }
                        (got, Vec::new(), listed)
                    }
                    Err(e) => return Err(e),
                };
                answers.extend(got);
                unknown.extend(listed);
                list = false;
                if deferred.is_empty() {
                    break;
                }
                let deferred: std::collections::HashSet<NodeId> = deferred.into_iter().collect();
                let before = pending.len();
                pending.retain(|(id, _)| deferred.contains(id));
                if pending.is_empty() || pending.len() == before {
                    // A server deferring everything would never finish.
                    return Err(ClientError::Rpc("the server deferred every document of a syncNodes request".into()));
                }
            }
        }

        if list_unknown {
            // The server answered relative to the first chunk alone; every
            // id a later chunk named is known to the caller.
            let named: std::collections::HashSet<NodeId> = nodes.iter().map(|(id, _)| *id).collect();
            unknown.retain(|id| !named.contains(id));
        }

        Ok((answers, unknown))
    }

    /// One `syncNodes` call: the answers, the ids deferred, the unknown ids.
    #[allow(clippy::type_complexity)]
    async fn sync_nodes_once(
        &self,
        store_id: StoreId,
        nodes: &[(NodeId, Vec<u8>)],
        list_unknown: bool,
    ) -> Result<(Vec<(NodeId, Vec<u8>, Vec<u8>)>, Vec<NodeId>, Vec<NodeId>)> {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD;
        let request = SyncNodesRequest {
            store_id,
            nodes: nodes.iter().map(|(node_id, sv)| NodeStateVector { node_id: *node_id, state_vector: b64.encode(sv) }).collect(),
            list_unknown,
            max_bytes: Some(pimble_rpc::SYNC_ANSWER_BYTES),
        };
        let response = self.client.sync_nodes(request).await.map_err(rpc_error)?;
        let mut answers = Vec::with_capacity(response.nodes.len());
        for entry in response.nodes {
            let diff = b64.decode(&entry.diff).map_err(|e| ClientError::Rpc(format!("Invalid base64 diff: {}", e)))?;
            let server_sv = b64.decode(&entry.state_vector).map_err(|e| ClientError::Rpc(format!("Invalid base64 state vector: {}", e)))?;
            answers.push((entry.node_id, diff, server_sv));
        }
        Ok((answers, response.deferred, response.unknown_ids))
    }

    // ========================================================================
    // Subscription Operations
    // ========================================================================

    /// Subscribe to store changes (tree structure, metadata).
    /// Returns a subscription stream that yields `StoreChangedNotification`.
    pub async fn subscribe_store_changes(
        &self,
        store_id: StoreId,
    ) -> Result<jsonrpsee::core::client::Subscription<StoreChangedNotification>> {
        use jsonrpsee::core::params::ArrayParams;

        let mut params = ArrayParams::new();
        params.insert(store_id)?;

        let sub = self.client
            .subscribe::<StoreChangedNotification, _>(
                "pimble_subscribeStoreChanges",
                params,
                "pimble_unsubscribeStoreChanges",
            )
            .await
            .map_err(rpc_error)?;

        Ok(sub)
    }

    /// [`PimbleClient::subscribe_store_changes`], also hearing every device's
    /// state reports (`VaultReported`, docs/CONVERGENCE_CONTRACT.md). An older
    /// server ignores the asking and sends none.
    pub async fn subscribe_store_changes_with_reports(
        &self,
        store_id: StoreId,
    ) -> Result<jsonrpsee::core::client::Subscription<StoreChangedNotification>> {
        use jsonrpsee::core::params::ArrayParams;

        let mut params = ArrayParams::new();
        params.insert(store_id)?;
        params.insert(pimble_rpc::StoreSubscribeOptions { reports: true })?;
        self.client
            .subscribe::<StoreChangedNotification, _>("pimble_subscribeStoreChanges", params, "pimble_unsubscribeStoreChanges")
            .await
            .map_err(rpc_error)
    }

    /// Hand a `pimble:` link to a Pimble window on this server, with the
    /// activation token this program was started with, if any; `false` when
    /// no window listens.
    pub async fn open_in_app(&self, url: &str, activation_token: Option<String>) -> Result<bool> {
        let response = self.client.open_in_app(pimble_rpc::OpenInAppRequest { url: url.to_string(), activation_token, confirm: false }).await.map_err(rpc_error)?;
        Ok(response.delivered)
    }

    /// [`open_in_app`](Self::open_in_app), answering `true` only once the
    /// window says it acted on the link (`appLinkTaken`), and `false` when it
    /// has not within `pimble_rpc::APP_LINK_CONFIRM_WAIT_MS`: a hung window,
    /// or one partway through quitting, does not swallow the link.
    pub async fn open_in_app_confirmed(&self, url: &str, activation_token: Option<String>) -> Result<bool> {
        let response = self.client.open_in_app(pimble_rpc::OpenInAppRequest { url: url.to_string(), activation_token, confirm: true }).await.map_err(rpc_error)?;
        Ok(response.delivered)
    }

    /// As a Pimble window: the link handed with `ack` was acted on.
    pub async fn app_link_taken(&self, ack: u64) -> Result<()> {
        self.client.app_link_taken(pimble_rpc::AppLinkTakenRequest { ack }).await.map_err(rpc_error)?;
        Ok(())
    }

    /// As a Pimble window: hear the links `openInApp` hands this one.
    pub async fn subscribe_app_links(&self) -> Result<jsonrpsee::core::client::Subscription<pimble_rpc::HandedLink>> {
        self.client
            .subscribe::<pimble_rpc::HandedLink, _>("pimble_subscribeAppLinks", jsonrpsee::core::params::ArrayParams::new(), "pimble_unsubscribeAppLinks")
            .await
            .map_err(rpc_error)
    }

    /// The notices this device has received, newest first, and whether
    /// notifications are on (docs/NOTIFICATIONS_CONTRACT.md).
    pub async fn list_notices(&self) -> Result<pimble_rpc::ListNoticesResponse> {
        self.client.list_notices().await.map_err(rpc_error)
    }

    /// The person opened these notices.
    pub async fn acknowledge_notices(&self, ids: Vec<String>) -> Result<()> {
        self.client.acknowledge_notices(pimble_rpc::AcknowledgeNoticesRequest { ids }).await.map_err(rpc_error)?;
        Ok(())
    }

    /// Turn notifications on or off for the signed-in account.
    pub async fn set_notifications(&self, on: bool) -> Result<()> {
        self.client.set_notifications(pimble_rpc::SetNotificationsRequest { on: Some(on), ..Default::default() }).await.map_err(rpc_error)?;
        Ok(())
    }

    /// Turn one channel (wave 2: email, web push) on or off, the rest as
    /// they are.
    pub async fn set_notification_channels(&self, email: Option<bool>, push: Option<bool>) -> Result<()> {
        self.client.set_notifications(pimble_rpc::SetNotificationsRequest { email, push, ..Default::default() }).await.map_err(rpc_error)?;
        Ok(())
    }

    /// This browser subscribed to web push.
    pub async fn register_push(&self, endpoint: String, p256dh: String, auth: String) -> Result<()> {
        self.client.register_push(pimble_rpc::RegisterPushRequest { endpoint, p256dh, auth }).await.map_err(rpc_error)?;
        Ok(())
    }

    /// This browser's push subscription ended.
    pub async fn unregister_push(&self, endpoint: String) -> Result<()> {
        self.client.unregister_push(pimble_rpc::UnregisterPushRequest { endpoint }).await.map_err(rpc_error)?;
        Ok(())
    }

    /// Hear each notice as it arrives, opened.
    pub async fn subscribe_notices(&self) -> Result<jsonrpsee::core::client::Subscription<pimble_rpc::Notice>> {
        self.client
            .subscribe::<pimble_rpc::Notice, _>("pimble_subscribeNotices", jsonrpsee::core::params::ArrayParams::new(), "pimble_unsubscribeNotices")
            .await
            .map_err(rpc_error)
    }

    /// Turn watched notes (wave 3) on or off; off deletes every watch.
    pub async fn set_watches_on(&self, on: bool) -> Result<()> {
        self.client.set_notifications(pimble_rpc::SetNotificationsRequest { watches: Some(on), ..Default::default() }).await.map_err(rpc_error)?;
        Ok(())
    }

    /// Watch a node, alone or with its subtree (docs/NOTIFICATIONS_CONTRACT.md
    /// section 3); answers the account's watches as they are now.
    pub async fn watch_node(&self, store_id: StoreId, node_id: NodeId, subtree: bool) -> Result<pimble_rpc::ListWatchesResponse> {
        self.client.watch_node(pimble_rpc::WatchNodeRequest { store_id, node_id, subtree }).await.map_err(rpc_error)
    }

    /// Stop watching a node, or the subtree watch that reaches it.
    pub async fn unwatch_node(&self, store_id: StoreId, node_id: NodeId) -> Result<pimble_rpc::ListWatchesResponse> {
        self.client.unwatch_node(pimble_rpc::UnwatchNodeRequest { store_id, node_id }).await.map_err(rpc_error)
    }

    /// The watches the signed-in account chose, and whether they are on.
    pub async fn list_watches(&self) -> Result<pimble_rpc::ListWatchesResponse> {
        self.client.list_watches().await.map_err(rpc_error)
    }

    /// Hear the writes signed-in people make on this server (`Service`-only):
    /// what the accounts service gathers watches from.
    pub async fn subscribe_writes(&self) -> Result<jsonrpsee::core::client::Subscription<pimble_rpc::WriteSeen>> {
        self.client
            .subscribe::<pimble_rpc::WriteSeen, _>("pimble_subscribeWrites", jsonrpsee::core::params::ArrayParams::new(), "pimble_unsubscribeWrites")
            .await
            .map_err(rpc_error)
    }

    /// Name the documents whose writes [`Self::subscribe_writes`] tells
    /// (`Service`-only).
    pub async fn set_write_interest(&self, request: pimble_rpc::SetWriteInterestRequest) -> Result<()> {
        self.client.set_write_interest(request).await.map_err(rpc_error)?;
        Ok(())
    }

    /// Hear how this computer's connections to Pimble Cloud are doing, the
    /// first at once and then each change; `None` while signed out.
    pub async fn subscribe_cloud_connection(&self) -> Result<jsonrpsee::core::client::Subscription<Option<pimble_rpc::CloudConnection>>> {
        let sub = self
            .client
            .subscribe::<Option<pimble_rpc::CloudConnection>, _>("pimble_subscribeCloudConnection", jsonrpsee::core::params::ArrayParams::new(), "pimble_unsubscribeCloudConnection")
            .await
            .map_err(rpc_error)?;
        Ok(sub)
    }

    /// Hear other sessions' presence frames in `store_id`
    /// (docs/PRESENCE_CONTRACT.md); `client_id` is this client's own, whose
    /// frames are not sent back and whose sessions end when this closes.
    pub async fn subscribe_presence(&self, store_id: StoreId, client_id: &str) -> Result<jsonrpsee::core::client::Subscription<pimble_rpc::PresenceFrame>> {
        use jsonrpsee::core::params::ArrayParams;

        let mut params = ArrayParams::new();
        params.insert(store_id)?;
        params.insert(client_id)?;
        let sub = self
            .client
            .subscribe::<pimble_rpc::PresenceFrame, _>("pimble_subscribePresence", params, "pimble_unsubscribePresence")
            .await
            .map_err(rpc_error)?;
        Ok(sub)
    }

    /// Say where one of this client's sessions is.
    pub async fn publish_presence(&self, frame: pimble_rpc::PresenceFrame, client_id: &str) -> Result<()> {
        self.client
            .publish_presence(pimble_rpc::PublishPresenceRequest { frame, client_id: client_id.to_string() })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// Every live session in the documents of `store_id` this client may read.
    pub async fn get_presence(&self, store_id: StoreId) -> Result<Vec<pimble_rpc::PresenceFrame>> {
        Ok(self.client.get_presence(store_id).await.map_err(rpc_error)?.frames)
    }

    /// Subscribe to node content changes.
    /// Returns a subscription stream that yields `NodeContentChangedNotification`.
    pub async fn subscribe_node_changes(
        &self,
        store_id: StoreId,
        node_id: NodeId,
    ) -> Result<jsonrpsee::core::client::Subscription<NodeContentChangedNotification>> {
        use jsonrpsee::core::params::ArrayParams;

        let mut params = ArrayParams::new();
        params.insert(store_id)?;
        params.insert(node_id)?;

        let sub = self.client
            .subscribe::<NodeContentChangedNotification, _>(
                "pimble_subscribeNodeChanges",
                params,
                "pimble_unsubscribeNodeChanges",
            )
            .await
            .map_err(rpc_error)?;

        Ok(sub)
    }

    // ========================================================================
    // Search Operations
    // ========================================================================

    /// Search across stores
    pub async fn search(
        &self,
        query: impl Into<String>,
        stores: Vec<StoreId>,
        semantic: bool,
        limit: usize,
    ) -> Result<Vec<SearchResultItem>> {
        let request = SearchRequest {
            query: query.into(),
            stores,
            semantic,
            limit,
        };

        let response = self
            .client
            .search(request)
            .await
            .map_err(rpc_error)?;

        Ok(response.results)
    }

    /// [`PimbleClient::search`]'s whole answer: the results and the stores
    /// searched that are still being indexed (`SearchResponse::indexing`,
    /// docs/STARTUP_CONTRACT.md).
    pub async fn search_response(
        &self,
        query: impl Into<String>,
        stores: Vec<StoreId>,
        semantic: bool,
        limit: usize,
    ) -> Result<pimble_rpc::SearchResponse> {
        let request = SearchRequest { query: query.into(), stores, semantic, limit };
        self.client.search(request).await.map_err(rpc_error)
    }

    /// The nodes of `store_id` whose text links to `node_id` (`backlinks`).
    pub async fn backlinks(&self, store_id: StoreId, node_id: NodeId) -> Result<Vec<NodeId>> {
        self.client
            .backlinks(BacklinksRequest { store_id, node_id })
            .await
            .map(|answer| answer.nodes)
            .map_err(rpc_error)
    }

    /// Rebuild a store's search index from scratch: delete the on-disk
    /// index and re-index every node from the store's documents. Returns
    /// the number of nodes indexed.
    pub async fn rebuild_index(&self, store_id: StoreId) -> Result<usize> {
        let request = RebuildIndexRequest { store_id };

        let response = self
            .client
            .rebuild_index(request)
            .await
            .map_err(rpc_error)?;

        Ok(response.indexed)
    }

    // ========================================================================
    // Vault (encrypted store) Operations — docs/CRYPTO_CONTRACT.md
    // ========================================================================
    //
    // Thin pass-throughs by design: the server stores and relays opaque blobs,
    // and every byte of meaning is put there by `pimble-crypto` on the caller's
    // side. Nothing here encrypts, decrypts, or inspects a blob.

    /// Append an encrypted update to a vault document. Answers its sequence number.
    pub async fn vault_append(
        &self,
        store_id: StoreId,
        doc_id: VaultDocId,
        blob: String,
    ) -> Result<u64> {
        self.vault_append_from(store_id, doc_id, blob, None).await
    }

    /// Like [`PimbleClient::vault_append`], but attributes the append to
    /// `client_id`: it rides the `VaultAppended` notification's
    /// `source_client_id`, the same way `applyEdit`'s `client_id` does, so a
    /// caller (e.g. the desktop `VaultLink`, with `vault-link:<uuid>`) can
    /// drop its own echo by identity, keeping a seen-seq set as a second
    /// guard. A separate method rather than a new required parameter on
    /// `vault_append`, so every existing caller (the web vault client, the
    /// CLI, `VaultLink`) keeps compiling unchanged.
    pub async fn vault_append_from(
        &self,
        store_id: StoreId,
        doc_id: VaultDocId,
        blob: String,
        client_id: Option<String>,
    ) -> Result<u64> {
        self.vault_append_new(store_id, doc_id, blob, client_id, None).await
    }

    /// [`PimbleClient::vault_append_from`] naming the new document's parent,
    /// which a member whose grant is scoped to a subtree must do for a
    /// document the store does not have yet (docs/NODE_DOCUMENT_CONTRACT.md
    /// section 5, "Scope sets").
    pub async fn vault_append_new(
        &self,
        store_id: StoreId,
        doc_id: VaultDocId,
        blob: String,
        client_id: Option<String>,
        parent_id: Option<NodeId>,
    ) -> Result<u64> {
        self.vault_append_with_keys(store_id, doc_id, blob, client_id, parent_id, None).await
    }

    /// [`PimbleClient::vault_append_new`] carrying the new document's wrapped
    /// data key, which the server stores together with the first append
    /// (docs/NODE_DOCUMENT_CONTRACT.md section 5, "Keys"): the way a document
    /// is created, so that no blob is ever under a key the server lacks.
    pub async fn vault_append_with_keys(
        &self,
        store_id: StoreId,
        doc_id: VaultDocId,
        blob: String,
        client_id: Option<String>,
        parent_id: Option<NodeId>,
        keys: Option<VaultDocKeys>,
    ) -> Result<u64> {
        let response = self
            .client
            .vault_append(VaultAppendRequest { store_id, doc_id, blob, client_id, parent_id, keys, discussion: false, part: None })
            .await
            .map_err(rpc_error)?;
        Ok(response.seq)
    }

    /// A new discussion's first append (docs/DISCUSSIONS_CONTRACT.md section
    /// 7): [`PimbleClient::vault_append_with_keys`] naming the node it is on,
    /// which is what lets a commenter create it.
    pub async fn vault_append_new_discussion(
        &self,
        store_id: StoreId,
        doc_id: VaultDocId,
        blob: String,
        client_id: Option<String>,
        host: NodeId,
        keys: Option<VaultDocKeys>,
    ) -> Result<u64> {
        let response = self
            .client
            .vault_append(VaultAppendRequest { store_id, doc_id, blob, client_id, parent_id: Some(host), keys, discussion: true, part: None })
            .await
            .map_err(rpc_error)?;
        Ok(response.seq)
    }

    /// `vaultAppend` as a whole request, answered in full: the sequence
    /// numbers, and the log's and the snapshot's sizes a client compacts by
    /// (docs/SYNC_LIMITS_CONTRACT.md). What a caller that sends parts uses.
    pub async fn vault_append_request(&self, request: VaultAppendRequest) -> Result<VaultAppendResponse> {
        self.client.vault_append(request).await.map_err(rpc_error)
    }

    /// `vaultSnapshot` as a whole request (one part of a snapshot sent in
    /// parts, or a whole one). `covers_prefix` is the caller's to set: see
    /// [`PimbleClient::vault_snapshot`].
    pub async fn vault_snapshot_request(&self, request: VaultSnapshotRequest) -> Result<()> {
        self.client.vault_snapshot(request).await.map_err(rpc_error)?;
        Ok(())
    }

    // ── Sharing on node documents, docs/NODE_DOCUMENT_CONTRACT.md section 5 ──

    /// Set a document's wrapped data keys.
    pub async fn vault_set_doc_keys(&self, store_id: StoreId, doc_id: VaultDocId, keys: VaultDocKeys) -> Result<()> {
        self.client.vault_set_doc_keys(VaultSetDocKeysRequest { store_id, doc_id, keys }).await.map_err(rpc_error)?;
        Ok(())
    }

    /// Publish (or remove) a share's scope on the hosted server.
    pub async fn set_scope(&self, store_id: StoreId, scope: Scope, remove: bool) -> Result<()> {
        self.set_scope_with_discussions(store_id, scope, remove, Vec::new()).await
    }

    /// [`PimbleClient::set_scope`] with the scope's discussions and the nodes
    /// they are on (docs/DISCUSSIONS_CONTRACT.md section 7).
    pub async fn set_scope_with_discussions(&self, store_id: StoreId, scope: Scope, remove: bool, discussions: Vec<(NodeId, NodeId)>) -> Result<()> {
        self.client.set_scope(SetScopeRequest { store_id, scope, remove, discussions }).await.map_err(rpc_error)?;
        Ok(())
    }

    /// Add pictures to a share's scope (owner); a scope's pictures only grow.
    pub async fn add_scope_blobs(&self, store_id: StoreId, root: NodeId, blob_ids: Vec<BlobId>) -> Result<()> {
        self.client.add_scope_blobs(AddScopeBlobsRequest { store_id, root, blob_ids }).await.map_err(rpc_error)?;
        Ok(())
    }

    /// The store's published scopes.
    pub async fn get_scopes(&self, store_id: StoreId) -> Result<Vec<Scope>> {
        let response = self.client.get_scopes(GetScopesRequest { store_id }).await.map_err(rpc_error)?;
        Ok(response.scopes)
    }

    /// Share a node of a local store, named `name`. `Service`-only.
    pub async fn cloud_share_node(&self, store_id: StoreId, node_id: NodeId, name: &str) -> Result<CloudShareInfoResponse> {
        self.client
            .cloud_share_node(CloudShareNodeRequest { store_id, node_id, name: name.to_string() })
            .await
            .map_err(rpc_error)
    }

    /// A shared node's share and its members.
    pub async fn cloud_share_info(&self, store_id: StoreId, node_id: NodeId) -> Result<CloudShareInfoResponse> {
        self.client.cloud_share_info(CloudShareRef { store_id, node_id }).await.map_err(rpc_error)
    }

    /// Invite an address to a share, or change the role it has.
    pub async fn cloud_share_invite(&self, store_id: StoreId, node_id: NodeId, email: &str, role: MemberRole) -> Result<CloudShareInfoResponse> {
        self.client
            .cloud_share_invite(CloudShareInviteRequest { store_id, node_id, email: email.to_string(), role })
            .await
            .map_err(rpc_error)
    }

    /// Remove a member or a pending invitation from a share.
    pub async fn cloud_share_remove_member(&self, store_id: StoreId, node_id: NodeId, email: &str) -> Result<CloudShareInfoResponse> {
        self.client
            .cloud_share_remove_member(CloudShareRemoveMemberRequest { store_id, node_id, email: email.to_string() })
            .await
            .map_err(rpc_error)
    }

    /// Stop sharing a node.
    pub async fn cloud_stop_sharing(&self, store_id: StoreId, node_id: NodeId) -> Result<()> {
        self.client.cloud_stop_sharing(CloudShareRef { store_id, node_id }).await.map_err(rpc_error)?;
        Ok(())
    }

    /// Everything a vault document holds beyond `after_seq`: the snapshot (when
    /// its seq is greater) and the updates after it.
    pub async fn vault_fetch(
        &self,
        store_id: StoreId,
        doc_id: VaultDocId,
        after_seq: u64,
    ) -> Result<VaultFetchResponse> {
        // A page at a time (docs/SYNC_LIMITS_CONTRACT.md): a document of
        // several parts never comes as one answer larger than a relay
        // between here and its server takes. An older server answers all
        // of it at once and says nothing of `more`. Pages are found by
        // counting entries, so a snapshot stored between two of them shifts
        // the rest: then the whole is asked again (`snapshot_seq`).
        'again: for _ in 0..3 {
            let mut fetched = self
                .client
                .vault_fetch(VaultFetchRequest { store_id, doc_id: doc_id.clone(), after_seq, max_bytes: Some(self.vault_page_bytes), skip: 0 })
                .await
                .map_err(rpc_error)?;
            let snapshot_seq = fetched.snapshot_seq;
            let mut skip = fetched.entry_count();
            while fetched.more {
                let page = self
                    .client
                    .vault_fetch(VaultFetchRequest { store_id, doc_id: doc_id.clone(), after_seq, max_bytes: Some(self.vault_page_bytes), skip })
                    .await
                    .map_err(rpc_error)?;
                if page.snapshot_seq != snapshot_seq {
                    continue 'again;
                }
                let carried = page.entry_count();
                fetched.extend(page);
                if carried == 0 {
                    break;
                }
                skip += carried;
            }
            return Ok(fetched);
        }
        Err(ClientError::Server { code: -32603, message: format!("the log of {doc_id:?} kept changing while it was read; reading it again later") })
    }

    /// Store a snapshot covering every update up to and including `upto_seq`.
    /// `upto_seq` must be a [`pimble_rpc::VaultCursor::applied_through`] value:
    /// the server deletes every log entry at or below it, so the blob has to
    /// reflect all of them. The request says so (`covers_prefix`).
    pub async fn vault_snapshot(
        &self,
        store_id: StoreId,
        doc_id: VaultDocId,
        upto_seq: u64,
        blob: String,
    ) -> Result<()> {
        self.client
            .vault_snapshot(VaultSnapshotRequest { store_id, doc_id, upto_seq, blob, covers_prefix: true, part: None })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// Every document in a vault store, with its head and snapshot sequence.
    pub async fn vault_list_docs(&self, store_id: StoreId) -> Result<Vec<VaultDocInfo>> {
        let response = self
            .client
            .vault_list_docs(VaultListDocsRequest { store_id, blobs: false })
            .await
            .map_err(rpc_error)?;
        Ok(response.docs)
    }

    /// [`PimbleClient::vault_list_docs`] with the rest of the answer: the
    /// `epoch` that says which log the sequence numbers belong to.
    pub async fn vault_list_docs_response(&self, store_id: StoreId) -> Result<VaultListDocsResponse> {
        self.client.vault_list_docs(VaultListDocsRequest { store_id, blobs: false }).await.map_err(rpc_error)
    }

    /// Store this device's sealed state report of a vault document
    /// (docs/CONVERGENCE_CONTRACT.md section 1). A server from before reports
    /// answers method-not-found ([`ClientError::is_method_not_found`]).
    pub async fn vault_report(&self, store_id: StoreId, doc_id: VaultDocId, device: &str, blob: String) -> Result<()> {
        self.client.vault_report(VaultReportRequest { store_id, doc_id, device: device.to_string(), blob }).await.map_err(rpc_error)?;
        Ok(())
    }

    /// Every device's latest state report of these vault documents.
    pub async fn vault_reports(&self, store_id: StoreId, doc_ids: Vec<VaultDocId>) -> Result<Vec<VaultReport>> {
        Ok(self.client.vault_reports(VaultReportsRequest { store_id, doc_ids }).await.map_err(rpc_error)?.reports)
    }

    /// [`PimbleClient::vault_list_docs_response`] with pictures' documents
    /// listed too (`VaultDocId::Blob`), for a client that reads them.
    pub async fn vault_list_docs_with_blobs(&self, store_id: StoreId) -> Result<VaultListDocsResponse> {
        self.client.vault_list_docs(VaultListDocsRequest { store_id, blobs: true }).await.map_err(rpc_error)
    }

    // ========================================================================
    // Cloud (Pimble Cloud account) Operations, docs/CRYPTO_CONTRACT.md
    // ========================================================================

    /// Sign in to a Pimble Cloud account.
    pub async fn cloud_sign_in(&self, url: impl Into<String>, email: impl Into<String>, password: impl Into<String>) -> Result<()> {
        self.client
            .cloud_sign_in(CloudSignInRequest { url: url.into(), email: email.into(), password: password.into() })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// Forget the signed-in account.
    pub async fn cloud_sign_out(&self) -> Result<()> {
        self.client.cloud_sign_out().await.map_err(rpc_error)?;
        Ok(())
    }

    /// This device's AI agents (docs/AGENTS_CONTRACT.md), never their keys.
    pub async fn list_agents(&self) -> Result<Vec<AgentInfo>> {
        Ok(self.client.list_agents().await.map_err(rpc_error)?.agents)
    }

    /// A new agent; the answer carries its key, shown this once.
    pub async fn create_agent(&self, name: &str, grants: Vec<AgentGrant>) -> Result<CreateAgentResponse> {
        self.client.create_agent(CreateAgentRequest { name: name.to_string(), grants }).await.map_err(rpc_error)
    }

    /// Rename an agent or replace its grants.
    pub async fn update_agent(&self, id: &str, name: Option<String>, grants: Option<Vec<AgentGrant>>) -> Result<AgentInfo> {
        self.client.update_agent(UpdateAgentRequest { id: id.to_string(), name, grants }).await.map_err(rpc_error)
    }

    /// Remove an agent: its key stops working.
    pub async fn remove_agent(&self, id: &str) -> Result<()> {
        self.client.remove_agent(RemoveAgentRequest { id: id.to_string() }).await.map_err(rpc_error)?;
        Ok(())
    }

    /// The server's version, and whether it hands over to a newer one.
    pub async fn server_info(&self) -> Result<pimble_rpc::types::ServerInfoResponse> {
        self.client.server_info().await.map_err(rpc_error)
    }

    /// Ask the server to write everything and stop, for a newer one.
    pub async fn hand_over(&self) -> Result<()> {
        self.client.hand_over().await.map(|_| ()).map_err(rpc_error)
    }

    /// Tell the server whether diagnostics are on, the install number this
    /// client keeps, and whether it noted a clear no server has confirmed;
    /// whether that clear has run.
    pub async fn set_diagnostics(&self, enabled: bool, install: Option<String>, clear_owed: bool) -> Result<bool> {
        self.client.set_diagnostics(SetDiagnosticsRequest { enabled, install, clear_owed }).await.map(|answer| answer.cleared).map_err(rpc_error)
    }

    /// Send a report with this client's `logs` beside the server's own: its
    /// code.
    pub async fn send_diagnostics(&self, note: String, stores: serde_json::Value, logs: Vec<DiagnosticsLog>) -> Result<String> {
        let response = self.client.send_diagnostics(SendDiagnosticsRequest { note, stores, logs }).await.map_err(rpc_error)?;
        Ok(response.report)
    }

    /// Whether an account is signed in, and as whom.
    pub async fn cloud_status(&self) -> Result<CloudStatusResponse> {
        self.client.cloud_status().await.map_err(rpc_error)
    }

    /// Host a local store's encrypted twin on Pimble Cloud.
    pub async fn cloud_host_store(&self, store_id: StoreId) -> Result<StoreId> {
        let response = self.client.cloud_host_store(CloudHostStoreRequest { store_id }).await.map_err(rpc_error)?;
        Ok(response.store_id)
    }

    /// Share a local store from this computer, with nothing uploaded
    /// (docs/RELAY_CONTRACT.md): its encrypted twin stays on this machine and
    /// Pimble Cloud's relay pipes members' connections to it.
    pub async fn cloud_relay_store(&self, store_id: StoreId) -> Result<StoreId> {
        let response = self.client.cloud_relay_store(CloudRelayStoreRequest { store_id }).await.map_err(rpc_error)?;
        Ok(response.store_id)
    }

    /// Stop sharing a store from this computer. Refused while it has shares.
    pub async fn cloud_stop_relaying(&self, store_id: StoreId) -> Result<()> {
        self.client.cloud_stop_relaying(CloudStopRelayingRequest { store_id }).await.map_err(rpc_error)?;
        Ok(())
    }

    /// Every store the signed-in account has a grant on.
    pub async fn cloud_list_hosted_stores(&self) -> Result<Vec<CloudHostedStoreInfo>> {
        let response = self.client.cloud_list_hosted_stores().await.map_err(rpc_error)?;
        Ok(response.stores)
    }

    /// [`PimbleClient::cloud_list_hosted_stores`] with the rest of the
    /// answer: which of the rows are relay-tier
    /// (`CloudListHostedStoresResponse::tier_of`).
    pub async fn cloud_list_hosted_stores_response(&self) -> Result<CloudListHostedStoresResponse> {
        self.client.cloud_list_hosted_stores().await.map_err(rpc_error)
    }

    /// The shares the signed-in account takes part in and the names it
    /// goes by in each (docs/PRESENCE_CONTRACT.md section 3).
    pub async fn cloud_list_shares(&self) -> Result<pimble_rpc::CloudListSharesResponse> {
        self.client.cloud_list_shares().await.map_err(rpc_error)
    }

    /// The account's default name; empty clears it.
    pub async fn cloud_set_display_name(&self, name: &str) -> Result<()> {
        self.client.cloud_set_display_name(pimble_rpc::CloudSetDisplayNameRequest { name: name.to_string() }).await.map_err(rpc_error)?;
        Ok(())
    }

    /// The name the account goes by in one share; empty means the default.
    pub async fn cloud_set_share_name(&self, store_id: StoreId, root: Option<NodeId>, name: &str) -> Result<()> {
        self.client
            .cloud_set_share_name(pimble_rpc::CloudSetShareNameRequest { store_id, root, name: name.to_string() })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// Who is who in a store's shares, as the server last learned it.
    pub async fn cloud_people(&self, store_id: StoreId) -> Result<pimble_rpc::StorePeople> {
        self.client.cloud_people(pimble_rpc::CloudPeopleRequest { store_id }).await.map_err(rpc_error)
    }

    /// Who can open a node: the members of the shares it is in.
    pub async fn who_can_open(&self, store_id: StoreId, node_id: NodeId) -> Result<pimble_rpc::WhoCanOpenResponse> {
        self.client.who_can_open(pimble_rpc::WhoCanOpenRequest { store_id, node_id }).await.map_err(rpc_error)
    }

    /// Add an already-hosted store as a local replica.
    pub async fn cloud_add_hosted_store(&self, store_id: StoreId) -> Result<Store> {
        let response = self.client.cloud_add_hosted_store(CloudAddHostedStoreRequest { store_id }).await.map_err(rpc_error)?;
        Ok(response.store)
    }

    /// Hosted side: close a vault store and delete its directory
    /// (docs/NODE_DOCUMENT_CONTRACT.md section 5). `Service`-only.
    pub async fn delete_vault_store(&self, store_id: StoreId) -> Result<()> {
        self.client.delete_vault_store(DeleteVaultStoreRequest { store_id }).await.map_err(rpc_error)?;
        Ok(())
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
