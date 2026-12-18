//! Replicas (docs/history/SYNC_CONTRACT.md): adding a remote store as a
//! replica here, linking and unlinking a store, listing a remote's stores,
//! and removing a replica.

use std::path::PathBuf;

use http::Extensions;
use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::{RelaySide, RemoteEndpoint, StoreAccess, StoreId, SyncState};
use pimble_rpc::{
    AddRemoteStoreRequest, CloseStoreRequest, EmptyResponse, GetStoreSyncRequest, GetStoreSyncResponse,
    ListRemoteStoresRequest, ListStoresResponse, OpenStoreResponse, PimbleApiServer, RemoveReplicaRequest,
    SetStoreSyncRequest, to_rpc_error,
};
use pimble_store::SyncConfig;
use tracing::{debug, info};

use crate::principal::{Access, authorize, authorize_service_only, principal_of, service_extensions};

use super::RpcHandler;

impl RpcHandler {
    /// Where `addRemoteStore` places a replica when the caller passes
    /// `path: None` (docs/SYNC_CONTRACT.md decision 8):
    /// `<replicas dir>/<store id>.pimble`. The user never chooses this
    /// location; a caller like the CLI may still pass an explicit `path`.
    /// `LocalStore::create_replica` creates every ancestor directory, so
    /// nothing here needs to pre-create the replicas directory.
    pub(super) fn default_replica_path(&self, store_id: StoreId) -> PathBuf {
        self.replicas_dir.join(format!("{}.pimble", store_id))
    }

    /// Fill in the field of a `Store` only the server knows: whether it is
    /// a replica (its directory is inside this server's replicas
    /// directory).
    pub(crate) fn mark_replica(&self, store: &mut pimble_core::Store) {
        store.is_replica = store.local_path().map_or(false, |p| p.starts_with(self.replicas_dir.as_path()));
        // And, on every `Store` it returns, the other computers that open
        // the store's folder (docs/STORE_FOLDERS_CONTRACT.md rule 5).
        store.also_open_on = self.also_open_on(store.id);
    }

    /// Create a local replica of `store_id` as `remote` holds it, link it,
    /// and return the opened store (docs/SYNC_CONTRACT.md decision 8). The
    /// `addRemoteStore` RPC is this with `wait: true`; a mount resolving
    /// its source in the background is this with `wait: false`, because the
    /// link's own `Connecting` -> `Live` transitions are what tell that
    /// caller it finished.
    ///
    /// `path: None` puts the replica in this server's replicas directory,
    /// which is also what makes it removable with `removeReplica`.
    pub(super) async fn create_replica_from(
        &self,
        remote: RemoteEndpoint,
        store_id: StoreId,
        path: Option<PathBuf>,
        wait: bool,
    ) -> Result<pimble_core::Store, ErrorObjectOwned> {
        let path = path.unwrap_or_else(|| self.default_replica_path(store_id));

        info!("Adding remote store {} from {} at {:?}", store_id, remote.url, path);

        // A store this server already holds cannot also be added as a
        // replica (the manager refuses too); this also covers pointing the
        // request at this very server.
        {
            let manager = self.store_manager.read().await;
            if manager.is_open(store_id) {
                let where_ = manager
                    .get_store_info(store_id)
                    .ok()
                    .and_then(|s| s.local_path().cloned())
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                return Err(to_rpc_error(format!(
                    "store {} is already open locally at {}; use setStoreSync to link it",
                    store_id, where_
                )));
            }
        }

        // Ask the remote for the store (decision 8): its name and root node
        // id, matched by id via `listStores`.
        let remote_client = self.connect_to_remote(&remote).await?;
        let remote_stores = remote_client.list_stores().await.map_err(to_rpc_error)?;
        let remote_store = remote_stores
            .into_iter()
            .find(|s| s.id == store_id)
            .ok_or_else(|| to_rpc_error(format!("Remote {} has no open store {}", remote.url, store_id)))?;
        drop(remote_client);

        // An empty replica, without a root document of its own (decision 8:
        // two independently initialised roots for the same id would merge
        // field by field, and their lists into duplicated children).
        let mut manager = self.store_manager.write().await;
        let created_id = manager
            .create_replica(&path, remote_store.id, &remote_store.name, remote_store.root_node_id)
            .await
            .map_err(to_rpc_error)?;
        // A new replica is unlinked until now, which reads as the `Full` this
        // writes: no judgement input changes and no `seq` is taken
        // (docs/STRUCTURE_INDEX_CONTRACT.md section 2.1); nobody can have
        // subscribed to it yet to hear one.
        let at = manager
            .write_sync_config(created_id, &SyncConfig { remote: Self::without_auth(&remote), last_sync: None, mode: pimble_store::SyncMode::Sync, via_relay: false, via_account: false, last_seq: Default::default(), vault_key_id: None, access: StoreAccess::Full, shared_by: None, read_only_roots: Vec::new(), comment_roots: Vec::new() })
            .await
            .map_err(to_rpc_error)?;
        let newly_opened = manager.opened_since();
        drop(manager);
        self.notify_access_changed(created_id, at).await;

        self.adopt_newly_opened(newly_opened).await;

        self.ensure_link_started(created_id, remote).await;

        // Wait up to 10s for the first full reconcile to reach `Synced`
        // (decision 8), then answer anyway with the current state.
        // A root that has not arrived by then is named in the answer
        // (`Store::awaited_roots`), and its arrival is announced
        // (`settle_roots`).
        let sync_state = if wait { self.first_sync(created_id).await } else { self.sync_state_of(created_id).await };
        // Read now, not when the replica was made: what it holds is in it.
        let mut store = self.store_manager.read().await.get_store_info(created_id).map_err(to_rpc_error)?;
        store.sync_state = sync_state;
        store.sync_mode = self.sync_mode_of(created_id).await;

        self.mark_replica(&mut store);
        Ok(store)
    }

    pub(super) async fn handle_add_remote_store(
        &self,
        ext: &Extensions,
        request: AddRemoteStoreRequest,
    ) -> Result<OpenStoreResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "addRemoteStore")?;
        // `path: None` lets the server choose the replica's location; the
        // user never picks one (docs/SYNC_CONTRACT.md decision 8). `wait:
        // true`: this call answers only once the first full reconcile has
        // landed (or 10s have passed), so the store comes back populated.
        let store = self.create_replica_from(request.remote, request.remote_store_id, request.path, true).await?;
        Ok(OpenStoreResponse { store })
    }

    pub(super) async fn handle_set_store_sync(
        &self,
        ext: &Extensions,
        request: SetStoreSyncRequest,
    ) -> Result<GetStoreSyncResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "setStoreSync")?;
        info!("Setting sync for store {}: {:?}", request.store_id, request.remote.as_ref().map(|r| &r.url));

        // A store shared from this computer has a twin on this machine, a
        // record on the accounts service and a place in the tunnel, none of
        // which unlinking or linking elsewhere would take down.
        if self.link_kind_of(request.store_id).await.1 == RelaySide::Owner {
            return Err(to_rpc_error(crate::relay_face::RELAYED_LINK_REFUSAL));
        }

        match request.remote {
            Some(remote) => {
                // Refuse if the remote has no store with this id.
                let remote_client = self.connect_to_remote(&remote).await?;
                let remote_stores = remote_client.list_stores().await.map_err(to_rpc_error)?;
                let Some(twin) = remote_stores.iter().find(|s| s.id == request.store_id) else {
                    return Err(to_rpc_error(format!(
                        "Remote {} has no open store {}",
                        remote.url, request.store_id
                    )));
                };
                // The remote's copy must be a different directory. The same
                // path means the remote is this server (or another server on
                // this machine serving the very same directory): a link would
                // reconcile a store with itself.
                let local_path = self
                    .store_manager
                    .read()
                    .await
                    .get_store_info(request.store_id)
                    .map_err(to_rpc_error)?
                    .local_path()
                    .cloned();
                if twin.local_path().is_some() && twin.local_path() == local_path.as_ref() {
                    return Err(to_rpc_error(format!(
                        "remote {} is this server: store {} lives at {} on both ends",
                        remote.url,
                        request.store_id,
                        local_path.map(|p| p.display().to_string()).unwrap_or_default()
                    )));
                }
                drop(remote_client);

                // Linked as `Full` with no roots: a store held otherwise until
                // now (a share's replica re-linked) is judged otherwise from
                // here on, which takes a `seq` (docs/STRUCTURE_INDEX_CONTRACT.md
                // section 2.1).
                let at = self
                    .store_manager
                    .write()
                    .await
                    .write_sync_config(request.store_id, &SyncConfig { remote: Self::without_auth(&remote), last_sync: None, mode: pimble_store::SyncMode::Sync, via_relay: false, via_account: false, last_seq: Default::default(), vault_key_id: None, access: StoreAccess::Full, shared_by: None, read_only_roots: Vec::new(), comment_roots: Vec::new() })
                    .await
                    .map_err(to_rpc_error)?;
                self.notify_access_changed(request.store_id, at).await;

                // Replace any existing link so it points at the new remote.
                self.stop_link(request.store_id).await;
                self.stop_vault_link(request.store_id).await;
                crate::vault_link::forget_progress(self, request.store_id).await;
                self.ensure_link_started(request.store_id, remote).await;
            }
            None => {
                // Whichever kind of link the store has: until 2026-09-17 only
                // the plain one was stopped, so "Unlink from Remote" on a
                // hosted store left its vault link running against a
                // `sync.json` that no longer existed.
                self.stop_link(request.store_id).await;
                self.stop_vault_link(request.store_id).await;
                crate::vault_link::forget_progress(self, request.store_id).await;
                // Unlinked reads as `Full` with no roots: a change for a store
                // that was held otherwise.
                let at = self.store_manager.write().await.clear_sync_config(request.store_id).await.map_err(to_rpc_error)?;
                self.notify_access_changed(request.store_id, at).await;
                self.notify_sync_state_changed(request.store_id, SyncState::Offline).await;
            }
        }

        let manager = self.store_manager.read().await;
        // Never `remote.auth` as saved (decision 4): sync.json is already
        // written with `auth: none`, but strip it here too so an older
        // sync.json written before that fix can't leak a credential.
        let remote_now = manager
            .read_sync_config(request.store_id)
            .await
            .map_err(to_rpc_error)?
            .map(|c| Self::without_auth(&c.remote));
        drop(manager);
        let state = self.sync_state_of(request.store_id).await;
        let (sync_mode, relay) = self.link_kind_of(request.store_id).await;

        // `Service` only, and a store just linked or unlinked this way is
        // held whole: `sync.json` says `full` or is gone.
        let waiting = self.waiting_of(request.store_id).await;
        let out_of_step = self.out_of_step_of(request.store_id).await;
        let store = self.store_manager.read().await.get_store_info(request.store_id).map_err(to_rpc_error)?;
        Ok(GetStoreSyncResponse { remote: remote_now, state, sync_mode, access: pimble_core::StoreAccess::Full, read_only_roots: Vec::new(), ended_roots: Vec::new(), awaited_roots: store.awaited_roots, root_node_id: Some(store.root_node_id), roots: Some(store.roots), relay, owner_offline: false, waiting, out_of_step, index: self.index_state_of(request.store_id) })
    }

    pub(super) async fn handle_get_store_sync(
        &self,
        ext: &Extensions,
        request: GetStoreSyncRequest,
    ) -> Result<GetStoreSyncResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Read)?;
        self.require_readable(ext, request.store_id).await?;
        let manager = self.store_manager.read().await;
        let remote = manager
            .read_sync_config(request.store_id)
            .await
            .map_err(to_rpc_error)?
            .map(|c| Self::without_auth(&c.remote));
        // What this device may change (`sync.json`), narrowed to what the
        // caller's role may, as `Store::access` is everywhere.
        let mut store = manager.get_store_info(request.store_id).map_err(to_rpc_error)?;
        drop(manager);
        Self::present_store_to(&principal, &mut store);
        let state = self.sync_state_of(request.store_id).await;
        let (sync_mode, relay) = self.link_kind_of(request.store_id).await;

        let owner_offline = self.vault_links.read().await.get(&request.store_id).is_some_and(|link| link.owner_offline());
        let waiting = self.waiting_of(request.store_id).await;
        let out_of_step = self.out_of_step_of(request.store_id).await;
        let index = self.index_state_of(request.store_id);
        Ok(GetStoreSyncResponse { remote, state, sync_mode, access: store.access, read_only_roots: store.read_only_roots, ended_roots: store.ended_roots, awaited_roots: store.awaited_roots, root_node_id: Some(store.root_node_id), roots: Some(store.roots), relay, owner_offline, waiting, out_of_step, index })
    }

    pub(super) async fn handle_list_remote_stores(
        &self,
        ext: &Extensions,
        request: ListRemoteStoresRequest,
    ) -> Result<ListStoresResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "listRemoteStores")?;
        debug!("Listing remote stores on {}", request.remote.url);

        let client = self.connect_to_remote(&request.remote).await?;
        let stores = client.list_stores().await.map_err(to_rpc_error)?;

        Ok(ListStoresResponse { stores })
    }

    pub(super) async fn handle_remove_replica(
        &self,
        ext: &Extensions,
        request: RemoveReplicaRequest,
    ) -> Result<EmptyResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "removeReplica")?;
        info!("Removing replica {} (force: {})", request.store_id, request.force);

        let mut store = {
            let manager = self.store_manager.read().await;
            manager.get_store_info(request.store_id).map_err(to_rpc_error)?
        };
        self.mark_replica(&mut store);
        if !store.is_replica {
            return Err(to_rpc_error(format!(
                "store {} is not a replica (its directory is not under this server's replicas directory); \
                 removeReplica only removes a replica this server created with addRemoteStore",
                request.store_id
            )));
        }

        let state = self.sync_state_of(request.store_id).await;
        if !matches!(state, SyncState::Synced { .. }) && !request.force {
            return Err(to_rpc_error(format!(
                "replica {} is not fully synced (currently {:?}); it may have changes the remote does not have yet. \
                 Pass force to remove it anyway.",
                request.store_id, state
            )));
        }

        let path = store.local_path().cloned();
        let state_dir = self.store_manager.read().await.state_dir(request.store_id);

        // Closes exactly as `closeStore` does (it already stops the link
        // too), so `removeReplica` inherits whatever `closeStore` does to
        // shut its search index down cleanly before the directory under it
        // is deleted (decision 6). `removeReplica` is already `Service`-only
        // (checked above), so this internal call carries a `Service`
        // extension rather than forwarding the caller's — there is no HTTP
        // request behind it to have attached one in the first place.
        // Whatever its folder will not take is not refused over: the folder
        // is deleted next, and the server it is a replica of has the changes
        // (or `force` said to go on without).
        self.close_store(&service_extensions(), CloseStoreRequest { store_id: request.store_id, force: true }).await?;

        // This computer's state for the replica goes with it
        // (docs/STORE_FOLDERS_CONTRACT.md rule 1): its index, its link's
        // positions. Derived or meaningless without the replica; best effort.
        if let Some(state_dir) = state_dir {
            let _ = self.disk.remove_dir_all(&state_dir).await;
            // The search index is on the machine's own disk whatever the
            // server's disk is (docs/ONE_CODEBASE_CONTRACT.md seam F, not yet
            // behind the disk).
            // (A browser's worker keeps its index in memory: nothing on disk.)
            #[cfg(not(target_arch = "wasm32"))]
            if !self.disk.is_native() {
                let _ = tokio::fs::remove_dir_all(state_dir.join("index")).await;
            }
        }
        if let Some(path) = path {
            // A folder somebody already deleted is as removed as it gets.
            let removed = self.disk.remove_dir_all(&path).await;
            if let Err(e) = removed.or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }) {
                // The store is already closed and unlinked at this point,
                // so this can't be silently swallowed into a success: the
                // caller (app or CLI) needs to know the directory is still
                // there (permissions, a file still open on it, ...).
                return Err(to_rpc_error(format!(
                    "replica {} was closed but its directory {} could not be deleted: {}",
                    request.store_id,
                    path.display(),
                    e
                )));
            }
        }

        Ok(EmptyResponse {})
    }
}
