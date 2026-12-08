//! End-to-end tests for the encrypting vault link (docs/CRYPTO_CONTRACT.md
//! "Desktop (E, after B): sign-in and the encrypting link").
//!
//! Three real processes' worth of state, all in-process:
//! - `H`, a real `PimbleServer` in JWT mode, holding the hosted `Vault`
//!   twin(s) of whatever a test hosts.
//! - A small axum stub standing in for the Pimble Cloud accounts service
//!   (`crates/pimble-cloud`), serving exactly the endpoints
//!   `crate::cloud`/`crate::handler`'s `cloud*` RPCs call: `GET /kdf`,
//!   `POST /login`, `GET /me/keys`, `POST /token`, `GET`/`POST /stores`,
//!   `GET`/`PUT /stores/{id}/keys` (with `root` for a share's), plus its own
//!   JWKS endpoint (the same Ed25519 key `POST /token` signs with) so `H`'s
//!   `JwtVerifier` can check the minted tokens. Two fixed test accounts, the
//!   owner every test signs in as and a second one to share with: real
//!   `pimble-crypto` output (KDF params shrunk for test speed, a real
//!   account keypair, a real `AccountKeyBlob` wrapped under the password's
//!   real KEK), so every `cloudSignIn` on every local server in a test
//!   genuinely derives the same keys the real client-side flow would.
//! - One or more real `PimbleServer`s in plain, tokenless, loopback mode —
//!   the "desktop" side under test — each with its own temp keystore,
//!   credentials file and replicas directory.


use pimble_host::disk::testfs as tfs;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path as AxPath, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use pimble_client::PimbleClient;
use pimble_core::{AuthMethod, NodeId, StoreId, StoreKind};
use pimble_crdt::NodeDoc;
use pimble_crypto::{derive_password_keys, wrap_account_keys, AccountKeyBlob, AccountKeys, KdfParams, KeyEnvelope};
use pimble_rpc::{EditOperation, VaultDocId};
use pimble_server::{PimbleServer, ServerConfig};
use serde_json::json;
use uuid::Uuid;

// ── Small generic helpers (mirrors tests/sync.rs) ─────────────────────────

async fn wait_until<F, Fut>(timeout: Duration, mut cond: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if cond().await {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn node_text(client: &PimbleClient, store_id: StoreId, node_id: NodeId) -> String {
    match client.get_node(store_id, node_id).await {
        Ok(node) => NodeDoc::text_of(&node.content),
        Err(_) => String::new(),
    }
}

async fn seed_content(client: &PimbleClient, store_id: StoreId, node_id: NodeId, client_id: &str, text: &str) {
    let doc = NodeDoc::from_plain_text(text).unwrap();
    let changes = base64::engine::general_purpose::STANDARD.encode(doc.save());
    client
        .apply_edit(store_id, node_id, client_id, EditOperation::IncrementalChanges { changes })
        .await
        .expect("seed content applies");
}

/// A fresh local desktop-side `PimbleServer` (plain, tokenless, loopback),
/// each with its own temp keystore/credentials/replicas paths so no test
/// ever touches the real config or data directory.
async fn start_local_server() -> (PimbleServer, PimbleClient, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut server = PimbleServer::with_config(ServerConfig {
        ..ServerConfig::in_dir(dir.path())
    });
    server.start().await.expect("local server starts");
    let client = PimbleClient::connect(format!("http://{}", server.addr())).await.expect("client connects");
    (server, client, dir)
}

// ── JWT signing (mirrors tests/auth.rs's local hand-signed EdDSA JWTs) ────

fn fresh_signing_key() -> SigningKey {
    use rand::RngCore;
    let mut seed = [0u8; 32];
    rand::rng().fill_bytes(&mut seed);
    SigningKey::from_bytes(&seed)
}

/// `stores` is `claims.stores` as the accounts service mints it: a role for
/// a whole store, `{ "roots": { "<node id>": "<role>" } }` for shares.
fn make_jwt(signing_key: &SigningKey, kid: &str, issuer: &str, sub: &str, email: &str, stores_claim: &serde_json::Map<String, serde_json::Value>) -> String {
    let header = json!({ "alg": "EdDSA", "kid": kid });
    let payload = json!({
        "iss": issuer,
        "sub": sub,
        "aud": "pimble",
        "exp": chrono::Utc::now().timestamp() + 300,
        "claims": { "email": email, "stores": stores_claim },
    });
    let header_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).unwrap());
    let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
    let signing_input = format!("{header_b64}.{payload_b64}");
    let signature = signing_key.sign(signing_input.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(signature.to_bytes());
    format!("{signing_input}.{sig_b64}")
}

// ── The accounts-service stub ──────────────────────────────────────────────
//
// Covers exactly the surface `crate::cloud` calls. No auth enforcement on
// the stub's own endpoints beyond telling its accounts apart by session
// (the code under test is the pimble-server side, not this stand-in).

/// One grant: `GET /stores` answers one row per grant of the caller's.
struct StubStoreRow {
    user_id: String,
    store_id: String,
    name: String,
    kind: String,
    created_at: String,
    role: String,
    /// The shared node, for a share.
    root: Option<String>,
    shared_by: Option<String>,
}

struct KeyGrantRow {
    user_id: String,
    key_id: String,
    envelope: KeyEnvelope,
    /// The share the key is for; `None` for the store key.
    root: Option<String>,
}

struct StubAccount {
    kdf: KdfParams,
    user_id: String,
    email: String,
    session: String,
    account_key_blob: AccountKeyBlob,
    account_public_keys: pimble_crypto::AccountPublicKeys,
}

struct StubInner {
    /// The owner first; a request with no session the stub knows is theirs.
    accounts: Vec<StubAccount>,
    stores: Vec<StubStoreRow>,
    key_grants: HashMap<String, Vec<KeyGrantRow>>,
    signing_key: SigningKey,
    kid: String,
    issuer: String,
    /// Wired in once `H` has started (its address is only known after this
    /// stub is already listening, since `H`'s `jwks_url` points back at it).
    h_client: Option<Arc<PimbleClient>>,
    h_rpc_url: String,
    h_stores_dir: PathBuf,
}

type StubState = Arc<Mutex<StubInner>>;

fn stub_router(state: StubState) -> Router {
    Router::new()
        .route("/api/v1/kdf", get(stub_kdf))
        .route("/api/v1/login", post(stub_login))
        .route("/api/v1/me/keys", get(stub_me_keys))
        .route("/api/v1/token", post(stub_mint_token))
        .route("/api/v1/stores", get(stub_list_stores).post(stub_create_store))
        .route("/api/v1/stores/{store_id}/keys", get(stub_get_keys).put(stub_put_keys))
        .route("/jwks.json", get(stub_jwks))
        .with_state(state)
}

impl StubInner {
    /// The account a request's `Authorization: Bearer <session>` names.
    fn account_of(&self, headers: &HeaderMap) -> &StubAccount {
        let session = headers.get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
        self.accounts.iter().find(|a| Some(a.session.as_str()) == session).unwrap_or(&self.accounts[0])
    }

    fn account_by_email(&self, email: Option<&str>) -> &StubAccount {
        self.accounts.iter().find(|a| Some(a.email.as_str()) == email).unwrap_or(&self.accounts[0])
    }
}

async fn stub_kdf(State(state): State<StubState>, Query(query): Query<HashMap<String, String>>) -> Json<KdfParams> {
    let s = state.lock().unwrap();
    Json(s.account_by_email(query.get("email").map(String::as_str)).kdf.clone())
}

async fn stub_login(State(state): State<StubState>, Json(req): Json<serde_json::Value>) -> Json<serde_json::Value> {
    let s = state.lock().unwrap();
    let account = s.account_by_email(req["email"].as_str());
    Json(json!({ "user": { "id": account.user_id, "email": account.email }, "session": account.session, "token": "", "exp": 0 }))
}

async fn stub_me_keys(State(state): State<StubState>, headers: HeaderMap) -> Json<serde_json::Value> {
    let s = state.lock().unwrap();
    let account = s.account_of(&headers);
    Json(json!({ "public_keys": account.account_public_keys, "kdf": account.kdf, "account_key_blob": account.account_key_blob }))
}

/// The token as the accounts service mints it: a role for a store held
/// whole, a role per shared root for one held by shares, and the whole
/// store winning where an account holds both.
async fn stub_mint_token(State(state): State<StubState>, headers: HeaderMap) -> Json<serde_json::Value> {
    let (token, rpc_url) = {
        let s = state.lock().unwrap();
        let account = s.account_of(&headers);
        let mut stores_claim = serde_json::Map::new();
        for row in s.stores.iter().filter(|row| row.user_id == account.user_id) {
            match &row.root {
                None => {
                    stores_claim.insert(row.store_id.clone(), json!(row.role));
                }
                Some(root) => {
                    let claim = stores_claim.entry(row.store_id.clone()).or_insert_with(|| json!({ "roots": {} }));
                    if let Some(roots) = claim.get_mut("roots") {
                        roots[root] = json!(row.role);
                    }
                }
            }
        }
        let token = make_jwt(&s.signing_key, &s.kid, &s.issuer, &account.user_id, &account.email, &stores_claim);
        (token, s.h_rpc_url.clone())
    };
    Json(json!({ "token": token, "exp": chrono::Utc::now().timestamp() + 300, "rpc_url": rpc_url }))
}

async fn stub_list_stores(State(state): State<StubState>, headers: HeaderMap) -> Json<serde_json::Value> {
    let s = state.lock().unwrap();
    let account = s.account_of(&headers);
    let arr: Vec<_> = s
        .stores
        .iter()
        .filter(|st| st.user_id == account.user_id)
        .map(|st| {
            json!({ "store_id": st.store_id, "name": st.name, "role": st.role, "kind": st.kind, "created_at": st.created_at, "root": st.root, "shared_by": st.shared_by })
        })
        .collect();
    Json(json!(arr))
}

async fn stub_create_store(State(state): State<StubState>, headers: HeaderMap, Json(req): Json<serde_json::Value>) -> Json<serde_json::Value> {
    let name = req["name"].as_str().unwrap_or("store").to_string();
    let kind_str = req["kind"].as_str().unwrap_or("plain").to_string();
    let kind = if kind_str == "vault" { StoreKind::Vault } else { StoreKind::Plain };
    let requested_id = req["store_id"].as_str().map(|s| StoreId::parse(s).expect("valid store id"));

    let (h_client, stores_dir) = {
        let s = state.lock().unwrap();
        (Arc::clone(s.h_client.as_ref().expect("H client wired before any /stores call")), s.h_stores_dir.clone())
    };
    let dir_name = requested_id.map(|id| id.to_string()).unwrap_or_else(|| Uuid::new_v4().to_string());
    let path = stores_dir.join(format!("{dir_name}.pimble"));
    let (created_id, _root) = h_client.create_store_with(&path, &name, kind, requested_id).await.expect("H creates the hosted store");

    let created_at = chrono::Utc::now().to_rfc3339();
    {
        let mut s = state.lock().unwrap();
        let user_id = s.account_of(&headers).user_id.clone();
        s.stores.push(StubStoreRow {
            user_id,
            store_id: created_id.to_string(),
            name: name.clone(),
            kind: kind_str.clone(),
            created_at: created_at.clone(),
            role: "owner".into(),
            root: None,
            shared_by: None,
        });
    }

    Json(json!({ "store_id": created_id.to_string(), "name": name, "role": "owner", "kind": kind_str, "created_at": created_at }))
}

/// The caller's own envelopes for one scope (`?root=` for a share's key,
/// nothing for the store key), and the store's owners as the signers to
/// believe.
async fn stub_get_keys(
    State(state): State<StubState>,
    AxPath(store_id): AxPath<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Json<serde_json::Value> {
    let s = state.lock().unwrap();
    let account = s.account_of(&headers);
    let root = query.get("root");
    let envelopes: Vec<_> = s
        .key_grants
        .get(&store_id)
        .map(|rows| {
            rows.iter()
                .filter(|g| g.user_id == account.user_id && g.root.as_ref() == root)
                .map(|g| json!({ "key_id": g.key_id, "envelope": g.envelope }))
                .collect()
        })
        .unwrap_or_default();
    let signers: Vec<_> = s
        .stores
        .iter()
        .filter(|row| row.store_id == store_id && row.root.is_none() && row.role == "owner")
        .filter_map(|row| s.accounts.iter().find(|a| a.user_id == row.user_id))
        .map(|owner| json!({ "user_id": owner.user_id, "email": owner.email, "public_signing_key": owner.account_public_keys.signing }))
        .collect();
    Json(json!({ "envelopes": envelopes, "signers": signers }))
}

async fn stub_put_keys(State(state): State<StubState>, AxPath(store_id): AxPath<String>, Json(body): Json<serde_json::Value>) -> Json<serde_json::Value> {
    let mut s = state.lock().unwrap();
    let entries = s.key_grants.entry(store_id).or_default();
    for env in body["envelopes"].as_array().cloned().unwrap_or_default() {
        let user_id = env["user_id"].as_str().unwrap().to_string();
        let key_id = env["key_id"].as_str().unwrap().to_string();
        let root = env["root"].as_str().map(String::from);
        let envelope: KeyEnvelope = serde_json::from_value(env["envelope"].clone()).unwrap();
        entries.retain(|g| !(g.user_id == user_id && g.key_id == key_id && g.root == root));
        entries.push(KeyGrantRow { user_id, key_id, envelope, root });
    }
    Json(json!({}))
}

async fn stub_jwks(State(state): State<StubState>) -> Json<serde_json::Value> {
    let s = state.lock().unwrap();
    let x = URL_SAFE_NO_PAD.encode(s.signing_key.verifying_key().to_bytes());
    Json(json!({ "keys": [ { "kty": "OKP", "crv": "Ed25519", "kid": s.kid, "x": x } ] }))
}

/// A cheap-to-derive `KdfParams`: same shape the contract's real 32 MiB/t=3
/// costs use, shrunk so `derive_password_keys` (both in this test, and every
/// time `cloudSignIn` runs it against this stub) takes milliseconds instead
/// of hundreds of them.
fn cheap_kdf_params() -> KdfParams {
    let mut params = KdfParams::generate();
    params.m_cost = 8 * 1024;
    params.t_cost = 1;
    params
}

/// Everything a test needs: the running `H` server, its stub, one fixed
/// account's credentials, and the vault directory `H` creates hosted stores
/// under (for grepping for plaintext leaks).
struct Env {
    stub_url: String,
    email: String,
    password: String,
    /// A second account, to share with.
    friend_email: String,
    friend_password: String,
    /// The owner's account keys (what their devices sign a share's key
    /// envelopes with) and the stub's state, for a test to do by hand what
    /// the owner's side of sharing will do.
    owner_keys: AccountKeys,
    stub: StubState,
    // Kept alive for the test's duration (dropping it would stop H);
    // never otherwise read.
    _h: PimbleServer,
    /// A client to `H` with the service token, for out-of-band verification
    /// (`vaultListDocs`/`vaultFetch`) a real device would never call this way.
    h_admin: PimbleClient,
    h_stores_dir: PathBuf,
    _h_dir: tempfile::TempDir,
    /// Every device's vault link reaches `H` through this, so a test can take
    /// the network away and give it back.
    relay: Relay,
}

/// A TCP relay in front of `H` that a test can cut: `cut()` drops every open
/// connection and refuses new ones until `restore()`. Transparent otherwise.
#[derive(Clone)]
struct Relay {
    addr: std::net::SocketAddr,
    blocked: Arc<std::sync::atomic::AtomicBool>,
    conns: Arc<Mutex<Vec<tokio::task::AbortHandle>>>,
}

impl Relay {
    async fn start(target: std::net::SocketAddr) -> Relay {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let relay = Relay {
            addr: listener.local_addr().unwrap(),
            blocked: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            conns: Arc::new(Mutex::new(Vec::new())),
        };
        let this = relay.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut inbound, _)) = listener.accept().await else { break };
                if this.blocked.load(std::sync::atomic::Ordering::SeqCst) {
                    drop(inbound);
                    continue;
                }
                let task = tokio::spawn(async move {
                    if let Ok(mut outbound) = tokio::net::TcpStream::connect(target).await {
                        let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                    }
                });
                this.conns.lock().unwrap().push(task.abort_handle());
            }
        });
        relay
    }

    fn cut(&self) {
        self.blocked.store(true, std::sync::atomic::Ordering::SeqCst);
        for conn in self.conns.lock().unwrap().drain(..) {
            conn.abort();
        }
    }

    fn restore(&self) {
        self.blocked.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Env {
    fn h_store_path(&self, store_id: StoreId) -> PathBuf {
        self.h_stores_dir.join(format!("{store_id}.pimble"))
    }

    /// Whether any file under a hosted store's `vault/` directory contains
    /// `needle` — the check that the plaintext never reaches `H`'s disk.
    fn hosted_store_contains_plaintext(&self, store_id: StoreId, needle: &str) -> bool {
        let vault_dir = self.h_store_path(store_id).join("vault");
        contains_bytes_recursive(&vault_dir, needle.as_bytes())
    }
}

fn contains_bytes_recursive(dir: &Path, needle: &[u8]) -> bool {
    let Ok(entries) = tfs::read_dir(dir) else { return false };
    for path in entries {
        if tfs::is_dir(&path) {
            if contains_bytes_recursive(&path, needle) {
                return true;
            }
        } else if let Ok(bytes) = tfs::read(&path) {
            if bytes.windows(needle.len()).any(|w| w == needle) {
                return true;
            }
        }
    }
    false
}

/// A stub account with real key material, and its unwrapped keys.
fn stub_account(email: &str, password: &str) -> (StubAccount, AccountKeys) {
    let kdf = cheap_kdf_params();
    let account_keys = AccountKeys::generate();
    let password_keys = derive_password_keys(password, &kdf).expect("derive password keys");
    let account_key_blob = wrap_account_keys(&account_keys, &password_keys.kek).expect("wrap account keys");
    let account = StubAccount {
        kdf,
        user_id: Uuid::new_v4().to_string(),
        email: email.to_string(),
        session: format!("sess-{}", Uuid::new_v4()),
        account_key_blob,
        account_public_keys: account_keys.public_keys(),
    };
    (account, account_keys)
}

async fn spawn_env() -> Env {
    let email = "alice@example.com".to_string();
    let password = "correct horse battery staple".to_string();
    let friend_email = "bob@example.com".to_string();
    let friend_password = "a different horse entirely".to_string();
    let (owner, owner_keys) = stub_account(&email, &password);
    let (friend, _) = stub_account(&friend_email, &friend_password);

    let signing_key = fresh_signing_key();
    let kid = "test-kid".to_string();
    let issuer = "https://cloud.test".to_string();

    let h_dir = tempfile::tempdir().unwrap();
    let h_stores_dir = h_dir.path().join("stores");
    tfs::create_dir_all(&h_stores_dir).unwrap();

    let state: StubState = Arc::new(Mutex::new(StubInner {
        accounts: vec![owner, friend],
        stores: Vec::new(),
        key_grants: HashMap::new(),
        signing_key,
        kid,
        issuer: issuer.clone(),
        h_client: None,
        h_rpc_url: String::new(),
        h_stores_dir: h_stores_dir.clone(),
    }));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stub_addr = listener.local_addr().unwrap();
    let router = stub_router(Arc::clone(&state));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let stub_url = format!("http://{stub_addr}");
    let jwks_url = format!("{stub_url}/jwks.json");

    let h_service_token = "h-service-token".to_string();
    let mut h = PimbleServer::with_config(ServerConfig {
        auth_token: Some(h_service_token.clone()),
        jwks_url: Some(jwks_url.parse().unwrap()),
        jwt_issuer: Some(issuer),
        ..ServerConfig::in_dir(h_dir.path())
    });
    h.start().await.expect("H starts");

    let h_url = format!("http://{}", h.addr());
    let h_client = PimbleClient::connect_with_auth(&h_url, &AuthMethod::Bearer { token: h_service_token.clone() })
        .await
        .expect("service client connects to H");
    let h_admin = PimbleClient::connect_with_auth(&h_url, &AuthMethod::Bearer { token: h_service_token })
        .await
        .expect("admin client connects to H");

    let relay = Relay::start(h.addr()).await;
    {
        let mut s = state.lock().unwrap();
        s.h_client = Some(Arc::new(h_client));
        s.h_rpc_url = format!("ws://{}", relay.addr);
    }

    Env { stub_url, email, password, friend_email, friend_password, owner_keys, stub: state, _h: h, h_admin, h_stores_dir, _h_dir: h_dir, relay }
}

mod link;
mod sharing;
