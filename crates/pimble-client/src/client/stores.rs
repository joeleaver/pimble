//! Stores: creating, opening and listing them, and their links to other
//! servers (replicas, docs/history/SYNC_CONTRACT.md).

use std::path::{Path, PathBuf};

use pimble_core::{NodeId, RemoteEndpoint, Store, StoreAccess, StoreId, StoreKind, SyncState};

use pimble_rpc::{
    AddRemoteStoreRequest, CloseStoreRequest, CreateStoreRequest, GetStoreSyncRequest,
    GetStoreSyncResponse, ListRemoteStoresRequest, OpenStoreRequest, PimbleApiClient,
    RemoveReplicaRequest, SaveStoreRequest, SaveStoreResponse, SetStoreSyncRequest,
};

use super::{rpc_error, PimbleClient};
use crate::error::Result;

impl PimbleClient {
    // ========================================================================
    // Store Operations
    // ========================================================================

    /// Create a new local `Plain` store with a freshly generated id. See
    /// [`PimbleClient::create_store_with`] for a chosen `kind`/`store_id`
    /// (docs/CRYPTO_CONTRACT.md).
    pub async fn create_store(
        &self,
        path: impl AsRef<Path>,
        name: impl Into<String>,
    ) -> Result<(StoreId, NodeId)> {
        self.create_store_with(path, name, StoreKind::Plain, None)
            .await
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

        let response = self.client.create_store(request).await.map_err(rpc_error)?;

        Ok((response.store_id, response.root_node_id))
    }

    /// Open an existing store
    pub async fn open_store(&self, path: impl AsRef<Path>) -> Result<Store> {
        let request = OpenStoreRequest {
            path: path.as_ref().to_path_buf(),
        };

        let response = self.client.open_store(request).await.map_err(rpc_error)?;

        Ok(response.store)
    }

    /// Close a store. One whose changes cannot be written to disk stays
    /// open, and the error is [`ClientError::UnsavedChanges`](crate::ClientError).
    pub async fn close_store(&self, store_id: StoreId) -> Result<()> {
        self.client.close_store(CloseStoreRequest { store_id, force: false }).await.map_err(rpc_error)?;
        Ok(())
    }

    /// Close a store even when its changes cannot be written, dropping them:
    /// for a person who was told.
    pub async fn close_store_anyway(&self, store_id: StoreId) -> Result<()> {
        self.client.close_store(CloseStoreRequest { store_id, force: true }).await.map_err(rpc_error)?;
        Ok(())
    }

    /// Write what is not on disk yet, and hear what could not be.
    pub async fn save_store(&self, store_id: StoreId) -> Result<SaveStoreResponse> {
        self.client.save_store(SaveStoreRequest { store_id }).await.map_err(rpc_error)
    }

    /// List all open stores
    pub async fn list_stores(&self) -> Result<Vec<Store>> {
        let response = self.client.list_stores().await.map_err(rpc_error)?;

        Ok(response.stores)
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
    pub async fn get_store_sync(
        &self,
        store_id: StoreId,
    ) -> Result<(Option<RemoteEndpoint>, SyncState)> {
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
    pub async fn get_store_sync_with_mode(
        &self,
        store_id: StoreId,
    ) -> Result<(Option<RemoteEndpoint>, SyncState, StoreKind)> {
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
    pub async fn get_store_sync_with_access(
        &self,
        store_id: StoreId,
    ) -> Result<(Option<RemoteEndpoint>, SyncState, StoreKind, StoreAccess)> {
        let response = self
            .client
            .get_store_sync(GetStoreSyncRequest { store_id })
            .await
            .map_err(rpc_error)?;
        Ok((
            response.remote,
            response.state,
            response.sync_mode,
            response.access,
        ))
    }

    /// A store's sync answer whole: the link, its state and mode, and what
    /// this device may change in the store (`access`, `read_only_roots`).
    /// What the app asks with, since it keeps all of it.
    pub async fn get_store_sync_response(&self, store_id: StoreId) -> Result<GetStoreSyncResponse> {
        self.client
            .get_store_sync(GetStoreSyncRequest { store_id })
            .await
            .map_err(rpc_error)
    }

    /// [`PimbleClient::set_store_sync`], answering whole like
    /// [`PimbleClient::get_store_sync_response`].
    pub async fn set_store_sync_response(
        &self,
        store_id: StoreId,
        remote: Option<RemoteEndpoint>,
    ) -> Result<GetStoreSyncResponse> {
        self.client
            .set_store_sync(SetStoreSyncRequest { store_id, remote })
            .await
            .map_err(rpc_error)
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
}
