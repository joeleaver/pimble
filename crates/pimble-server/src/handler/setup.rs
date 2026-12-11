//! Building a handler (`RpcHandler::new` and the `with_*` options), and
//! what it hands the rest of the crate: its paths, its host, its registries.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pimble_core::StoreId;
use pimble_store::StoreManager;
use tokio::sync::RwLock;

use crate::keystore::Keystore;

use super::flush::FlushDebouncer;
use super::mounts::MountTracking;
use super::repair::RepairDebouncer;
use super::subscriptions::SubscriptionRegistry;
use super::RpcHandler;
#[cfg(not(target_arch = "wasm32"))]
use super::ListenerHandle;

/// Where the twins of relayed stores live unless the configuration says
/// otherwise (docs/RELAY_CONTRACT.md): `relay`, beside the replicas
/// directory, so `<data dir>/pimble/relay` by default and inside a test's
/// temp directory whenever its replicas are.
pub(super) fn relay_dir_beside(replicas_dir: &std::path::Path) -> PathBuf {
    replicas_dir.parent().map(|parent| parent.join("relay")).unwrap_or_else(|| replicas_dir.join("relay"))
}

/// Where each local store keeps this computer's own state
/// (docs/STORE_FOLDERS_CONTRACT.md rule 1): `stores`, beside the replicas
/// directory, so `<data dir>/pimble/stores/<store id>/` by default and inside
/// a test's temp directory whenever its replicas are.
pub(crate) fn state_root_beside(replicas_dir: &std::path::Path) -> PathBuf {
    replicas_dir.parent().map(|parent| parent.join("stores")).unwrap_or_else(|| replicas_dir.join("stores"))
}

/// The directory a server creates replicas in unless
/// [`crate::ServerConfig::replicas_dir`] says otherwise: `<data dir>/
/// pimble/replicas/`. A store inside it is a replica
/// (`Store::is_replica`), and only such a store can be removed with
/// `removeReplica`.
pub(crate) fn default_replicas_dir() -> PathBuf {
    crate::server::default_paths().replicas()
}

impl RpcHandler {
    pub fn new(store_manager: Arc<RwLock<StoreManager>>) -> Self {
        Self::with_semantic_available(store_manager, true)
    }

    /// Like [`RpcHandler::new`], but with every per-computer path under `dir`
    /// as [`crate::ServerConfig::in_dir`] lays them out: what a test builds a
    /// handler with, so it never reads or writes the real config or data
    /// directories. `dir` must outlive the handler.
    pub fn in_dir(store_manager: Arc<RwLock<StoreManager>>, dir: &std::path::Path) -> Self {
        Self::with_all_paths(store_manager, true, dir.join("credentials.json"), dir.join("replicas"), dir.join("keys.json"))
    }

    /// Like [`RpcHandler::new`], but with `semantic_available` set
    /// explicitly (see that field's doc comment) instead of defaulting to
    /// `true`. Used by `PimbleServer::start` after its own warm-up attempt;
    /// `new` (unconditionally `true`, same as every `SearchIndex::open` call
    /// used to pass before this field existed) covers every other caller,
    /// including the test suite.
    pub fn with_semantic_available(store_manager: Arc<RwLock<StoreManager>>, semantic_available: bool) -> Self {
        Self::with_credentials_path(store_manager, semantic_available, crate::credentials::default_credentials_path())
    }

    /// Like [`RpcHandler::with_semantic_available`], but with the saved
    /// credentials file loaded from `credentials_path` instead of
    /// [`crate::credentials::default_credentials_path`]. `PimbleServer::start`
    /// uses this so `ServerConfig::credentials_path` actually takes effect;
    /// tests use it to keep credentials in a temp directory.
    pub fn with_credentials_path(store_manager: Arc<RwLock<StoreManager>>, semantic_available: bool, credentials_path: PathBuf) -> Self {
        Self::with_paths(store_manager, semantic_available, credentials_path, default_replicas_dir())
    }

    /// Like [`RpcHandler::with_credentials_path`], but with the replicas
    /// directory given explicitly instead of [`default_replicas_dir`].
    /// `PimbleServer::start` uses this so `ServerConfig::replicas_dir`
    /// takes effect; tests point it at a temp directory so a replica this
    /// server creates never lands in the real data directory. The keystore
    /// path defaults to [`crate::keystore::default_keystore_path`]; see
    /// [`RpcHandler::with_all_paths`] for a caller (`PimbleServer::start`,
    /// and tests) that wants that overridden too.
    pub fn with_paths(
        store_manager: Arc<RwLock<StoreManager>>,
        semantic_available: bool,
        credentials_path: PathBuf,
        replicas_dir: PathBuf,
    ) -> Self {
        Self::with_all_paths(store_manager, semantic_available, credentials_path, replicas_dir, crate::keystore::default_keystore_path())
    }

    /// Like [`RpcHandler::with_paths`], but with the keystore path given
    /// explicitly instead of [`crate::keystore::default_keystore_path`].
    /// `PimbleServer::start` uses this so `ServerConfig::keystore_path`
    /// takes effect; tests point it at a temp path so a sign-in never
    /// touches the real config directory.
    pub fn with_all_paths(
        store_manager: Arc<RwLock<StoreManager>>,
        semantic_available: bool,
        credentials_path: PathBuf,
        replicas_dir: PathBuf,
        keystore_path: PathBuf,
    ) -> Self {
        // The manager's disk and runtime: a handler is made before anything
        // holds the manager, and one made from a manager in use keeps the
        // defaults.
        let (disk, runtime, formats) = store_manager
            .try_read()
            .map(|manager| (manager.disk().clone(), manager.runtime().clone(), manager.formats()))
            .unwrap_or_default();
        Self {
            store_manager,
            subscriptions: Arc::new(RwLock::new(SubscriptionRegistry::new())),
            flush_debouncer: Arc::new(FlushDebouncer::default()),
            repairs: Arc::new(RepairDebouncer::default()),
            indexes: Arc::new(RwLock::new(HashMap::new())),
            pending_indexes: Arc::new(Mutex::new(HashMap::new())),
            index_states: Arc::new(Mutex::new(HashMap::new())),
            loading: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            people_refreshes: Arc::default(),
            semantic_available,
            semantic_warmup: None,
            links: Arc::new(RwLock::new(HashMap::new())),
            credentials: Arc::new(crate::credentials::CredentialStore::on_disk(&disk, credentials_path)),
            mounts: Arc::new(Mutex::new(MountTracking::default())),
            vault_links: Arc::new(RwLock::new(HashMap::new())),
            keystore: Arc::new(Keystore::on_disk(&disk, keystore_path)),
            shares: Arc::new(crate::share::Shares::new(crate::share::DEFAULT_SWEEP_EVERY)),
            grant_check_every: crate::grant::GRANT_CHECK_EVERY,
            link_retry: crate::link_retry::LinkRetry::default(),
            vault_reports: true,
            out_of_step_after: crate::vault_link::OUT_OF_STEP_AFTER,
            set_aside_after: Duration::from_secs(pimble_rpc::vault::SET_ASIDE_AFTER_SECS as u64),
            link_faults: None,
            relay: Arc::new(crate::relay_face::RelayHost::new(disk.clone(), runtime.clone(), relay_dir_beside(&replicas_dir))),
            devices: Arc::new(crate::devices::Devices::new(disk.clone())),
            notices: Arc::new(crate::notices::Notices::new(crate::notices::Notices::beside(&replicas_dir))),
            writes: Arc::new(crate::writes::Writes::new()),
            replicas_dir: Arc::new(replicas_dir),
            agents: None,
            hand_over: Arc::new(std::sync::Mutex::new(None)),
            hands_over: false,
            #[cfg(not(target_arch = "wasm32"))]
            mcp: Arc::new(std::sync::Mutex::new(None)),
            version: Arc::from(env!("CARGO_PKG_VERSION")),
            presence: Arc::new(crate::presence::PresenceHub::new(runtime.clone())),
            cloud_changes: Arc::new(tokio::sync::watch::channel(0).0),
            app_links: Arc::new(crate::app_links::AppLinks::default()),
            pictures: Arc::new(crate::pictures::PictureRefs::default()),
            folders: Arc::new(std::sync::Mutex::new(HashMap::new())),
            computers: Arc::new(std::sync::Mutex::new(HashMap::new())),
            disk,
            http: crate::server::default_http(),
            runtime,
            formats,
        }
    }

    /// How this server reaches the accounts service, in place of `reqwest`
    /// (`ServerConfig::http`). Call before the handler is cloned or serves
    /// anything.
    pub fn with_http(mut self, http: Arc<dyn pimble_host::http::Http>) -> Self {
        self.http = http;
        self
    }

    /// Where the keystore rests, in place of `keys.json` on the disk
    /// (`ServerConfig::key_rest`). Call before the handler is cloned or
    /// serves anything.
    pub fn with_key_rest(mut self, rest: Arc<dyn pimble_host::KeyRest>) -> Self {
        self.keystore = Arc::new(Keystore::resting(rest));
        self
    }

    /// A browser's device id and answers from before its worker
    /// (`ServerConfig::inherited_device`). Call before the handler is cloned
    /// or serves anything.
    pub fn with_inherited_device(mut self, inherited: crate::devices::InheritedDevice) -> Self {
        self.devices = Arc::new(crate::devices::Devices::new(self.disk.clone()).inheriting(Some(inherited)));
        self
    }

    /// How this server reaches the accounts service.
    pub fn http(&self) -> &dyn pimble_host::http::Http {
        &*self.http
    }

    /// The disk this server keeps everything on.
    pub fn disk(&self) -> &pimble_host::Disk {
        &self.disk
    }

    /// What this server's tasks, timers and clocks run on.
    pub fn runtime(&self) -> &pimble_host::Runtime {
        &self.runtime
    }

    /// The embedding model warms up beside the server: index opens wait for
    /// `warmup` to say whether semantic search is available.
    /// `wanted` starts it: the first index open asks.
    pub fn with_semantic_warmup(mut self, warmup: tokio::sync::watch::Receiver<Option<bool>>, wanted: Arc<tokio::sync::Notify>) -> Self {
        self.semantic_warmup = Some((warmup, wanted));
        self
    }

    /// This server stops when a newer local client asks (`handOver`).
    pub fn with_hand_over(mut self, hands_over: bool) -> Self {
        self.hands_over = hands_over;
        self
    }

    /// Report `version` from `serverInfo` instead of this build's (tests).
    pub fn with_reported_version(mut self, version: String) -> Self {
        self.version = Arc::from(version);
        self
    }

    /// The running server's handle, for `handOver` to stop it with, and the
    /// MCP endpoint it serves, for `handOver` to end.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_server_handle(&self, handle: ListenerHandle, mcp: Option<crate::mcp_http::McpEndpoint>) {
        *self.hand_over.lock().unwrap() = Some(handle);
        *self.mcp.lock().unwrap() = mcp;
    }

    /// The agents this server admits and manages (`ServerConfig::agents_path`).
    /// Call before the handler is cloned or serves anything.
    pub fn with_agents(mut self, agents: Option<Arc<crate::agents::AgentRegistry>>) -> Self {
        self.agents = agents;
        self
    }

    /// Where the twins of the stores shared from this computer live
    /// (`ServerConfig::relay_dir`), in place of `relay` beside the replicas
    /// directory. Call before the handler is cloned or serves anything.
    pub fn with_relay_dir(mut self, dir: PathBuf) -> Self {
        self.relay = Arc::new(crate::relay_face::RelayHost::new(self.disk.clone(), self.runtime.clone(), dir));
        self
    }

    /// How often each hosted store's key sweep runs (`crate::share`), in
    /// place of the default minute. `PimbleServer::start` passes
    /// `ServerConfig::share_sweep_interval` through here; tests shorten it.
    /// Call before the handler is cloned or serves anything.
    pub fn with_share_sweep_interval(mut self, every: Duration) -> Self {
        self.shares = Arc::new(crate::share::Shares::new(every));
        self
    }

    /// How often a connected vault link asks the accounts service whether
    /// the account's grant has changed, in place of the default two
    /// minutes. `PimbleServer::start` passes
    /// `ServerConfig::grant_check_interval` through here; tests shorten it.
    pub fn with_grant_check_interval(mut self, every: Duration) -> Self {
        self.grant_check_every = every;
        self
    }

    pub(crate) fn grant_check_every(&self) -> Duration {
        self.grant_check_every
    }

    /// How a link spaces its attempts to connect, in place of the default
    /// (`crate::link_retry`). `PimbleServer::start` passes
    /// `ServerConfig::link_retry` through here; tests shorten it.
    pub fn with_link_retry(mut self, retry: crate::link_retry::LinkRetry) -> Self {
        self.link_retry = retry;
        self
    }

    pub(crate) fn link_retry(&self) -> crate::link_retry::LinkRetry {
        self.link_retry
    }

    /// Whether this server's vault links report and compare (see
    /// `ServerConfig::vault_reports`).
    pub fn with_vault_reports(mut self, on: bool) -> Self {
        self.vault_reports = on;
        self
    }

    pub(crate) fn vault_reports(&self) -> bool {
        self.vault_reports
    }

    /// How long a difference lasts before it is out of step, in place of
    /// five minutes (`ServerConfig::out_of_step_after`; tests shorten it).
    pub fn with_out_of_step_after(mut self, after: Duration) -> Self {
        self.out_of_step_after = after;
        self
    }

    pub(crate) fn out_of_step_after(&self) -> Duration {
        self.out_of_step_after
    }

    /// How long a parked update waits before it is set aside, in place of 24
    /// hours (`ServerConfig::set_aside_after`; tests shorten it).
    pub fn with_set_aside_after(mut self, after: Duration) -> Self {
        self.set_aside_after = after;
        self
    }

    pub(crate) fn set_aside_after(&self) -> Duration {
        self.set_aside_after
    }

    /// Faults for the vault links to take (`crate::faults`; the fault test).
    pub fn with_link_faults(mut self, faults: Arc<crate::faults::LinkFaults>) -> Self {
        self.link_faults = Some(faults);
        self
    }

    pub(crate) fn link_faults(&self) -> Option<&crate::faults::LinkFaults> {
        self.link_faults.as_deref()
    }

    /// The folder task of each plain store open here (`crate::folder_watch`).
    pub(crate) fn folders(&self) -> &std::sync::Mutex<HashMap<StoreId, crate::folder_watch::FolderTask>> {
        &self.folders
    }

    /// The other computers each store's folder names (`crate::folder_watch`).
    pub(crate) fn computers(&self) -> &std::sync::Mutex<HashMap<StoreId, Vec<pimble_core::OtherComputer>>> {
        &self.computers
    }

    /// The Pimble version this server reports.
    pub(crate) fn version(&self) -> &str {
        &self.version
    }

    /// The document formats this server's build reads and writes (its
    /// store manager's, `ServerConfig::formats`).
    pub(crate) fn formats(&self) -> pimble_core::format::Formats {
        self.formats
    }

    /// What this server announces when it connects to another: its formats
    /// and its version (docs/FORMAT_GATE_CONTRACT.md section 2).
    pub(crate) fn announced_format(&self) -> pimble_core::format::PeerFormat {
        pimble_core::format::PeerFormat { formats: self.formats, app: Some(self.version.to_string()) }
    }

    pub(crate) fn devices(&self) -> Arc<crate::devices::Devices> {
        Arc::clone(&self.devices)
    }

    /// This computer's device entry in `store_id` (`crate::devices`), kept in
    /// the store's record in its state directory.
    pub(crate) async fn device_entry(&self, store_id: StoreId) -> crate::devices::DeviceEntry {
        let state_dir = self.store_manager.read().await.state_dir(store_id);
        self.devices.entry(store_id, state_dir.as_deref()).await
    }

    /// Shared handle to the store manager, for [`crate::sync_link`] and
    /// [`crate::vault_link`] to read the node documents directly (ids,
    /// state vectors, diffs) alongside the handler's own
    /// [`RpcHandler::apply_node_update_from`] (used to actually merge,
    /// persist, broadcast, and index a remote change).
    /// Which pictures each document names (see [`crate::pictures`]).
    pub(crate) fn picture_refs(&self) -> &crate::pictures::PictureRefs {
        &self.pictures
    }

    pub(crate) fn store_manager_handle(&self) -> Arc<RwLock<StoreManager>> {
        Arc::clone(&self.store_manager)
    }

    /// Shared handle to the saved-credentials store, for [`crate::sync_link`]
    /// to resolve auth the same way `add_remote_store`/`set_store_sync`/
    /// `list_remote_stores` do (docs/history/HARDENING_CONTRACT.md decision 4).
    pub(crate) fn credentials(&self) -> Arc<crate::credentials::CredentialStore> {
        Arc::clone(&self.credentials)
    }

    pub(crate) fn people_refreshes(&self) -> &crate::people::Refreshes {
        &self.people_refreshes
    }

    /// Shared handle to this server's keystore, for [`crate::vault_link`] to
    /// look up the signed-in account's session (to mint a JWT) and store
    /// keys (to encrypt/decrypt blobs).
    pub(crate) fn keystore(&self) -> Arc<Keystore> {
        Arc::clone(&self.keystore)
    }

    pub(crate) fn shares(&self) -> &crate::share::Shares {
        &self.shares
    }

    pub(crate) fn relay(&self) -> &crate::relay_face::RelayHost {
        &self.relay
    }
}
