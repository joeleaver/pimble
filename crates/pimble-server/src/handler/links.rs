//! This server's links to remotes: plain sync links (docs/history/SYNC_CONTRACT.md)
//! and vault links (docs/CRYPTO_CONTRACT.md), their states, starting and
//! stopping them, and connecting to a remote server.

use jsonrpsee::types::ErrorObjectOwned;
use pimble_client::{describe_connect_error, PimbleClient};
use pimble_core::{AuthMethod, NodeId, RelaySide, RemoteEndpoint, StoreId, StoreKind, SyncState};
use pimble_rpc::to_rpc_error;
use pimble_store::{StoreManager, SyncConfig, SyncMode};
use tracing::{error, warn};
use uuid::Uuid;

use crate::sync_link::SyncLink;
use crate::vault_link::{LinkEndpoint, VaultLink};

use super::RpcHandler;

impl RpcHandler {
    /// A store's sync link state, `Offline` if it has neither a sync link
    /// nor a vault link (a store is linked as at most one of the two).
    pub(super) async fn sync_state_of(&self, store_id: StoreId) -> SyncState {
        if let Some(handle) = self.links.read().await.get(&store_id) {
            return handle.state();
        }
        if let Some(handle) = self.vault_links.read().await.get(&store_id) {
            return handle.state();
        }
        SyncState::Offline
    }

    /// Ask the store's link to send back what `regressed` lost: documents at
    /// rest whose files were written over with older copies
    /// (docs/DOCS_AT_REST_CONTRACT.md section 5). A plain link reconciles each
    /// with its remote again; a vault link reads each one's log again from
    /// the start. With no link, nothing here can give it back.
    pub(crate) async fn restore_regressed(&self, store_id: StoreId, regressed: &[NodeId]) {
        let ids = regressed.iter().map(NodeId::to_string).collect::<Vec<_>>().join(", ");
        if let Some(link) = self.links.read().await.get(&store_id) {
            warn!("Store {}: asking its sync link to bring back what was lost of {}", store_id, ids);
            link.reconcile_again(regressed);
        } else if self.share_command(store_id, crate::share::ShareCommand::ReadAgain(regressed.to_vec())).await {
            warn!("Store {}: asking its encrypted link to read the logs of {} again", store_id, ids);
        } else {
            error!("Store {}: {} lost what only this computer held of it: the store has no link to bring it back from", store_id, ids);
        }
    }

    /// What `store_id` is currently linked to: `Plain` (unlinked, or an
    /// ordinary sync link to a `Plain` twin) or `Vault` (a vault link,
    /// docs/CRYPTO_CONTRACT.md), read from `sync.json`'s `mode`. `Plain` for
    /// a store with no `sync.json` at all (unlinked, or itself a `Vault`
    /// store, which never has one) or one that fails to read.
    pub(crate) async fn sync_mode_of(&self, store_id: StoreId) -> StoreKind {
        self.link_kind_of(store_id).await.0
    }

    /// [`Self::sync_mode_of`], and whether the store is relayed and from
    /// which end (`Store::relay`, docs/RELAY_CONTRACT.md): `Owner` for a
    /// store shared from this computer (`mode: "relay"`), `Member` for a
    /// replica whose vault link goes through Pimble Cloud's relay to its
    /// owner's computer (`via_relay`). A relayed store's link is a vault
    /// link either way, so its `sync_mode` is `Vault`.
    pub(crate) async fn link_kind_of(&self, store_id: StoreId) -> (StoreKind, RelaySide) {
        let manager = self.store_manager.read().await;
        self.link_kind_of_locked(&manager, store_id).await
    }

    /// [`Self::link_kind_of`] for a caller that holds the manager's lock.
    pub(super) async fn link_kind_of_locked(&self, manager: &StoreManager, store_id: StoreId) -> (StoreKind, RelaySide) {
        match manager.read_sync_config(store_id).await {
            Ok(Some(config)) => match config.mode {
                SyncMode::Sync => (StoreKind::Plain, RelaySide::None),
                SyncMode::Vault if config.via_relay => (StoreKind::Vault, RelaySide::Member),
                SyncMode::Vault => (StoreKind::Vault, RelaySide::None),
                SyncMode::Relay => (StoreKind::Vault, RelaySide::Owner),
            },
            _ => (StoreKind::Plain, RelaySide::None),
        }
    }

    /// Fill in what only the server knows of a `Store`'s link: its state,
    /// its mode and whether it is relayed.
    pub(super) async fn describe_link(&self, store: &mut pimble_core::Store) {
        store.sync_state = self.sync_state_of(store.id).await;
        (store.sync_mode, store.relay) = self.link_kind_of(store.id).await;
        store.waiting = self.waiting_of(store.id).await;
        store.out_of_step = self.out_of_step_of(store.id).await;
    }

    /// The documents of `store_id` its vault link is holding back, and why
    /// (docs/SYNC_LIMITS_CONTRACT.md, "Saying what waits"). None for a store
    /// with no vault link.
    pub(crate) async fn waiting_of(&self, store_id: StoreId) -> Vec<pimble_core::WaitingDoc> {
        self.vault_links.read().await.get(&store_id).map(|link| link.waiting()).unwrap_or_default()
    }

    /// The documents of `store_id` out of step on this device
    /// (docs/CONVERGENCE_CONTRACT.md section 4). None for a store with no
    /// vault link.
    pub(crate) async fn out_of_step_of(&self, store_id: StoreId) -> Vec<pimble_core::OutOfStep> {
        self.vault_links.read().await.get(&store_id).map(|link| link.out_of_step(self.keystore.session_expired())).unwrap_or_default()
    }

    /// Start a sync link for `store_id` if one isn't already running.
    /// `openStore`, `addRemoteStore`, `set_store_sync(Some(remote))` and no-op if
    /// a link is already present.
    pub(super) async fn ensure_link_started(&self, store_id: StoreId, remote: RemoteEndpoint) {
        // Decision 4 of docs/history/REMOTE_MOUNTS_CONTRACT.md: the link answers
        // `last_sync` from `sync.json` until it next reaches `Synced`, so a
        // mount sourced from this store reports `Cached { last_sync }`
        // rather than `Connecting` after a restart with the remote down.
        let config = {
            let manager = self.store_manager.read().await;
            manager.read_sync_config(store_id).await.ok().flatten()
        };
        let last_sync = config.as_ref().and_then(|c| c.last_sync);
        // A store has one link. A vault link (docs/CRYPTO_CONTRACT.md) talks
        // to the hosted twin with a minted JWT; a plain link started beside
        // it would connect with no credential, be refused, and flap. The
        // same for a store shared from this computer
        // (docs/RELAY_CONTRACT.md), whose vault link's remote is this
        // process's own relay face: whether that link runs yet or not,
        // `sync.json` says what the store's one link is.
        if self.vault_links.read().await.contains_key(&store_id) {
            warn!("store {} has a vault link; not starting a plain sync link beside it", store_id);
            return;
        }
        if let Some(mode) = config.map(|c| c.mode).filter(|mode| mode.is_vault_link()) {
            warn!("store {} is linked in {:?} mode; not starting a plain sync link for it", store_id, mode);
            return;
        }
        let mut links = self.links.write().await;
        if links.contains_key(&store_id) {
            return;
        }
        let handle = SyncLink::start(self.clone(), store_id, remote, last_sync);
        links.insert(store_id, handle);
    }

    /// Stop and remove `store_id`'s sync link, if any.
    /// Stop every link, plain and vault (`PimbleServer::stop`).
    pub(crate) async fn stop_links(&self) {
        for (_, handle) in self.links.write().await.drain() {
            handle.stop();
        }
        for (_, handle) in self.vault_links.write().await.drain() {
            handle.stop();
        }
    }

    pub(super) async fn stop_link(&self, store_id: StoreId) {
        if let Some(handle) = self.links.write().await.remove(&store_id) {
            handle.stop();
        }
    }

    /// `store_id`'s vault link state; `None` when it has no vault link.
    pub(crate) async fn vault_link_state(&self, store_id: StoreId) -> Option<SyncState> {
        self.vault_links.read().await.get(&store_id).map(|handle| handle.state())
    }

    /// Start a vault link for `store_id` if one isn't already running
    /// (`openStore` restarting one from `sync.json`, `cloudHostStore`,
    /// `cloudAddHostedStore`, `cloudRelayStore`). `endpoint` is where the
    /// twin is: the hosted server (`mint_token`'s `rpc_url`, or the store's
    /// own endpoint when the accounts service names one), or this process's
    /// relay face for a store shared from this computer, which the link
    /// starts before every connect (docs/RELAY_CONTRACT.md: the face first,
    /// then the link). The link mints its own bearer fresh from the keystore
    /// on every connect, so no credential is passed in here.
    pub(crate) async fn ensure_vault_link_started(&self, store_id: StoreId, endpoint: LinkEndpoint, key_id: Uuid) {
        // A replica whose tree was pulled before the manifest root was kept
        // in step (see `adopt_document_root`) heals on its next open: the
        // documents on disk already hold the real root.
        self.adopt_document_root(store_id).await;
        let last_sync = {
            let manager = self.store_manager.read().await;
            manager.read_sync_config(store_id).await.ok().flatten().and_then(|c| c.last_sync)
        };
        let mut vault_links = self.vault_links.write().await;
        if vault_links.contains_key(&store_id) {
            return;
        }
        let handle = VaultLink::start(self.clone(), store_id, endpoint, key_id, last_sync);
        vault_links.insert(store_id, handle);
    }

    /// Stop and remove `store_id`'s vault link, if any.
    pub(crate) async fn stop_vault_link(&self, store_id: StoreId) {
        if let Some(handle) = self.vault_links.write().await.remove(&store_id) {
            handle.stop();
        }
    }

    /// Mint a fresh JWT (for where the store is reached) and write
    /// `store_id`'s `sync.json` as a vault-mode link to it under `key_id`,
    /// stripped of any credential (`auth: none`, matching
    /// `crate::sync_link`'s own decision 4) — a vault link never trusts
    /// what's on disk for a credential, only the keystore. Used by
    /// `cloudHostStore` and `cloudAddHostedStore`, both of which then call
    /// `ensure_vault_link_started` with the returned url.
    ///
    /// Where the store is reached: its own endpoint when the accounts
    /// service's `/token` lists one (a relay-tier store, served from its
    /// owner's computer; `via_relay`), else `rpc_url`, the hosted server
    /// (docs/RELAY_CONTRACT.md, "Members' side").
    pub(super) async fn link_hosted_store(
        &self,
        store_id: StoreId,
        account: &crate::keystore::SignedInAccount,
        key_id: Uuid,
        held_as: &crate::cloud::HeldAs,
    ) -> Result<url::Url, ErrorObjectOwned> {
        let minted = crate::cloud::mint_token(self.http(), &account.url, &account.session).await.map_err(to_rpc_error)?;
        let reach = minted.reach(store_id, None).map_err(to_rpc_error)?;
        let rpc_url = reach.url;

        let at = self
            .store_manager
            .write()
            .await
            .write_sync_config(
                store_id,
                &SyncConfig {
                    remote: RemoteEndpoint { url: rpc_url.clone(), auth: AuthMethod::None },
                    last_sync: None,
                    mode: SyncMode::Vault,
                    via_relay: reach.via_relay,
                    via_account: false,
                    last_seq: Default::default(),
                    vault_key_id: Some(key_id),
                    access: held_as.access,
                    shared_by: held_as.shared_by.clone(),
                    read_only_roots: held_as.read_only_roots.clone(),
                    comment_roots: held_as.comment_roots.clone(),
                },
            )
            .await
            .map_err(to_rpc_error)?;
        // How the account holds the store is a judgement input
        // (docs/STRUCTURE_INDEX_CONTRACT.md section 2.1).
        self.notify_access_changed(store_id, at).await;

        Ok(rpc_url)
    }

    /// Connect to `remote`: the credential used is `remote.auth` if it is
    /// not `AuthMethod::None`, else whatever was last saved for its origin
    /// (docs/history/HARDENING_CONTRACT.md decision 4). On a successful connection,
    /// if `remote.auth` itself was not `None` (an explicit credential, not
    /// one already reused from the saved store), it is saved for the
    /// origin — a connection that actually worked is the only signal a
    /// credential is any good. A failed connection is translated to
    /// decision 5's wording ("refused the credentials" for `401`, "refused
    /// the connection" for `403`) naming `remote.url`.
    pub(super) async fn connect_to_remote(&self, remote: &RemoteEndpoint) -> Result<PimbleClient, ErrorObjectOwned> {
        let auth = self.credentials.resolve(&remote.url, &remote.auth).await;
        let client = PimbleClient::connect_announcing(remote.url.as_str(), &auth, Some(&self.announced_format()))
            .await
            .map_err(|e| to_rpc_error(describe_connect_error(&remote.url, &e)))?;

        if !matches!(remote.auth, AuthMethod::None) {
            if let Err(e) = self.credentials.save(&remote.url, remote.auth.clone()).await {
                warn!("Failed to save credential for {}: {}", remote.url, e);
            }
        }

        Ok(client)
    }

    /// `remote` as it belongs on disk (`sync.json`) or in an RPC response:
    /// its credential stripped to `AuthMethod::None` (decision 4). The real
    /// credential, if any, lives only in the credentials store, keyed by
    /// origin, resolved fresh by [`Self::connect_to_remote`] every time it's
    /// needed.
    pub(super) fn without_auth(remote: &RemoteEndpoint) -> RemoteEndpoint {
        RemoteEndpoint { url: remote.url.clone(), auth: AuthMethod::None }
    }

    /// Start whichever link `sync.json` describes: a plain sync link for
    /// `mode: "sync"`, a vault link for `mode: "vault"`
    /// (docs/CRYPTO_CONTRACT.md). Both `ensure_*_started` no-op when a link
    /// of that kind is already running. `openStore` and `adopt_newly_opened`
    /// share this so an implicitly adopted vault replica never gets a plain
    /// link beside its vault link (2026-09-16: `cloudAddHostedStore`'s
    /// replica, adopted by the next `listStores`, flapped Syncing/Offline
    /// with "refused the credentials" while its vault link sat Synced).
    pub(super) async fn start_link_from_config(&self, store_id: StoreId, config: SyncConfig) {
        match config.mode {
            SyncMode::Sync => self.ensure_link_started(store_id, config.remote).await,
            SyncMode::Vault => match config.vault_key_id {
                Some(key_id) => self.ensure_vault_link_started(store_id, LinkEndpoint::Remote(config.remote.url), key_id).await,
                None => warn!(
                    "store {} sync.json has mode: vault but no vault_key_id; not starting a vault link",
                    store_id
                ),
            },
            // Shared from this computer (docs/RELAY_CONTRACT.md): the same
            // vault link, to this process's own relay face. `remote.url` is
            // not where it connects: the face's port is new every run.
            SyncMode::Relay => match config.vault_key_id {
                Some(key_id) => self.ensure_vault_link_started(store_id, LinkEndpoint::RelayFace, key_id).await,
                None => warn!(
                    "store {} sync.json has mode: relay but no vault_key_id; not starting its link",
                    store_id
                ),
            },
        }
    }
}
