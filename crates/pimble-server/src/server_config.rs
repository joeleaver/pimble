//! What a Pimble server is started with: [`ServerConfig`], its defaults, and
//! the test layout (`ServerConfig::in_dir`).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use url::Url;

/// Configuration for the Pimble server
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Address to bind to
    pub addr: SocketAddr,
    /// Required credential for every JSON-RPC request (docs/
    /// HARDENING_CONTRACT.md decisions 1-2): `Authorization: Bearer
    /// <token>` or `X-Api-Key: <token>`, checked at the HTTP edge before any
    /// request reaches the store. `None` means no static-token check;
    /// `start()` only allows binding beyond loopback when this or `jwks_url`
    /// (with `jwt_issuer`) is set — the app's embedded server runs with
    /// neither.
    pub auth_token: Option<String>,
    /// The JWKS endpoint for JWT verification (docs/CLOUD_CONTRACT.md "B:
    /// pimble-server" item 1): `--jwks URL` / `PIMBLE_JWKS_URL`. Only takes
    /// effect together with `jwt_issuer`; audience is always fixed to
    /// `pimble`.
    pub jwks_url: Option<Url>,
    /// The `iss` claim every accepted JWT must carry: `--issuer ISS` /
    /// `PIMBLE_JWT_ISSUER`. Only takes effect together with `jwks_url`.
    pub jwt_issuer: Option<String>,
    /// Origins a WebSocket handshake's `Origin` header may carry and still
    /// be accepted (docs/CLOUD_CONTRACT.md "B: pimble-server" item 3):
    /// `--allow-origin` (repeatable) / `PIMBLE_ALLOW_ORIGINS` (comma
    /// separated). Empty (the default, and always for the embedded app
    /// server) refuses every request that carries an `Origin` header at
    /// all, as before this contract.
    pub allowed_origins: Vec<String>,
    /// Where saved per-remote credentials live (decision 4). `None` uses
    /// [`crate::credentials::default_credentials_path`]; tests set this to a
    /// temp path so they never touch the real config directory.
    pub credentials_path: Option<PathBuf>,
    /// The directory this server creates replicas in and recognises them
    /// by (`addRemoteStore` with `path: None`, every replica a remote
    /// mount's resolution creates, `Store::is_replica`, `removeReplica`).
    /// `None` uses [`crate::handler::setup::default_replicas_dir`]
    /// (`<data dir>/pimble/replicas`); tests set this to a temp directory
    /// so they never write into the real data directory.
    pub replicas_dir: Option<PathBuf>,
    /// Where this server's signed-in Pimble Cloud account and unwrapped
    /// store keys live (docs/CRYPTO_CONTRACT.md). `None` uses
    /// [`crate::keystore::default_keystore_path`] (`<config dir>/pimble/keys.json`);
    /// tests set this to a temp path so a sign-in never touches the real
    /// config directory.
    pub keystore_path: Option<PathBuf>,
    /// How often each hosted store's key sweep runs (`crate::share`: a
    /// share's member who has the grant and not yet the key is handed it).
    /// `None` is the default minute; tests shorten it.
    pub share_sweep_interval: Option<std::time::Duration>,
    /// How often a connected vault link asks the accounts service whether
    /// the account's grant on its store has changed (`crate::vault_link`'s
    /// `grant_shape`: a role the owner changed, another share, a removal).
    /// `None` is the default two minutes; tests shorten it.
    pub grant_check_interval: Option<std::time::Duration>,
    /// How a link that lost its connection spaces its attempts to make
    /// another (`crate::link_retry`). `None` is the default; tests shorten
    /// it.
    pub link_retry: Option<crate::link_retry::LinkRetry>,
    /// Where the encrypted twins of the stores shared from this computer
    /// live (docs/RELAY_CONTRACT.md; `crate::relay_face`). `None` puts it
    /// beside the replicas directory, as `relay`: `<data dir>/pimble/relay`
    /// by default, and inside a test's temp directory whenever
    /// `replicas_dir` is.
    pub relay_dir: Option<PathBuf>,
    /// Where this device's AI agents live (docs/AGENTS_CONTRACT.md). `None`
    /// uses [`crate::agents::default_agents_path`] on a loopback server with
    /// no JWT verifier (the app's own), and no agents anywhere else; tests
    /// set a temp path.
    pub agents_path: Option<PathBuf>,
    /// The version `serverInfo` reports. `None` is this build's; tests set an
    /// older one to see a newer client take the port over.
    pub reported_version: Option<String>,
    /// The document formats this server reads and writes
    /// (docs/FORMAT_GATE_CONTRACT.md section 1). This build's
    /// (`Formats::THIS_BUILD`); tests run another build's.
    pub formats: pimble_core::format::Formats,
    /// Whether this server's vault links say what they hold of each document
    /// and send the other devices what their reports lack
    /// (docs/CONVERGENCE_CONTRACT.md wave 1). `true`; a test turns it off to
    /// show the gap it closes.
    pub vault_reports: bool,
    /// How long a document's difference from what the other devices hold
    /// must last, with the link connected, before it is out of step
    /// (docs/CONVERGENCE_CONTRACT.md section 4). `None` is five minutes;
    /// tests shorten it.
    pub out_of_step_after: Option<std::time::Duration>,
    /// How long a parked update waits, with every reporting device lacking
    /// what it waits for, before it is set aside (docs/CONVERGENCE_CONTRACT.md
    /// section 5). `None` is 24 hours; tests shorten it.
    pub set_aside_after: Option<std::time::Duration>,
    /// Faults a test injects into this server's vault links
    /// (`crate::faults`). `None` outside the fault test.
    #[doc(hidden)]
    pub link_faults: Option<std::sync::Arc<crate::faults::LinkFaults>>,
    /// The disk everything this server keeps is on
    /// (docs/ONE_CODEBASE_CONTRACT.md seam B): its stores, their state
    /// directories, the keystore, the saved credentials, the agents file, the
    /// relay twins. The machine's own on the desktop; a memory disk in a
    /// browser told not to remember itself, and in the suite run on one
    /// (`PIMBLE_TEST_DISK=memory`, which `Disk::default` reads in tests).
    pub disk: pimble_host::Disk,
    /// Where this server keeps what is its own (seam E): every `*_path` and
    /// `*_dir` above that is `None` is laid out under these
    /// ([`pimble_host::Paths::native`] by default: the platform's data and
    /// config directories).
    pub paths: pimble_host::Paths,
    /// How this server reaches the Pimble Cloud accounts service (seam D):
    /// `reqwest` on the desktop, `fetch` in a browser's worker.
    pub http: Arc<dyn pimble_host::http::Http>,
    /// What this server's tasks, timers and clocks run on (seam C): tokio,
    /// on the caller's runtime, on the desktop; `spawn_local` and
    /// `setTimeout` in a browser's worker.
    pub runtime: pimble_host::Runtime,
    /// Where the keystore rests between runs (section 7, `KeyRest`): `None`
    /// is `keys.json` (`keystore_path`) on `disk`, the desktop's; a browser's
    /// worker hands its device-key store, or memory for "don't remember this
    /// browser".
    pub key_rest: Option<Arc<dyn pimble_host::KeyRest>>,
    /// A browser's device id and answered reports from before its server ran
    /// in a worker, taken by each store's first device entry (wave 4).
    pub inherited_device: Option<crate::devices::InheritedDevice>,
    /// The MCP tools this server serves over Streamable HTTP at `/mcp`
    /// (docs/MCP_CONTRACT.md, "One MCP for every agent"), handed in by the
    /// program running it. Served only by the app's own server (loopback, no
    /// token, no JWT verifier, not a relay face); `None` serves no MCP.
    #[cfg(not(target_arch = "wasm32"))]
    pub mcp: Option<crate::mcp_http::McpEndpoint>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            addr: "127.0.0.1:7462".parse().unwrap(),
            auth_token: None,
            jwks_url: None,
            jwt_issuer: None,
            allowed_origins: Vec::new(),
            credentials_path: None,
            replicas_dir: None,
            keystore_path: None,
            share_sweep_interval: None,
            grant_check_interval: None,
            link_retry: None,
            relay_dir: None,
            agents_path: None,
            reported_version: None,
            formats: pimble_core::format::Formats::THIS_BUILD,
            vault_reports: true,
            out_of_step_after: None,
            set_aside_after: None,
            link_faults: None,
            disk: pimble_host::Disk::default(),
            paths: default_paths(),
            http: default_http(),
            runtime: pimble_host::Runtime::default(),
            key_rest: None,
            inherited_device: None,
            #[cfg(not(target_arch = "wasm32"))]
            mcp: None,
        }
    }
}

/// The desktop's: the platform's data and config directories.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn default_paths() -> pimble_host::Paths {
    pimble_host::Paths::native()
}

/// A browser's worker: folders at the root of its disk (the origin private
/// file system's root in wave 4; a memory disk's until then).
#[cfg(target_arch = "wasm32")]
pub(crate) fn default_paths() -> pimble_host::Paths {
    pimble_host::Paths::new("/pimble", "/pimble-config")
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn default_http() -> Arc<dyn pimble_host::http::Http> {
    Arc::new(pimble_host::http::ReqwestHttp::default())
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn default_http() -> Arc<dyn pimble_host::http::Http> {
    Arc::new(pimble_host::http::FetchHttp)
}

impl ServerConfig {
    /// A loopback server on a free port that keeps every per-computer path
    /// under `dir`: replicas (`dir/replicas`, so each store's state root is
    /// `dir/stores`), the relay twins (`dir/relay`), the keystore, the saved
    /// credentials and the agents file. What every test starts from
    /// (`..ServerConfig::in_dir(dir)`), so no test reads or writes the real
    /// config or data directories; `dir` must outlive the server.
    pub fn in_dir(dir: &std::path::Path) -> Self {
        Self {
            addr: "127.0.0.1:0".parse().unwrap(),
            credentials_path: Some(dir.join("credentials.json")),
            replicas_dir: Some(dir.join("replicas")),
            keystore_path: Some(dir.join("keys.json")),
            relay_dir: Some(dir.join("relay")),
            agents_path: Some(dir.join("agents.json")),
            paths: pimble_host::Paths::in_dir(dir),
            ..Default::default()
        }
    }

    pub(crate) fn replicas_dir(&self) -> PathBuf {
        self.replicas_dir.clone().unwrap_or_else(|| self.paths.replicas())
    }
}

