//! Store lifecycle: creating, opening, closing and listing stores, adopting
//! a store opened implicitly, and how a store is presented to a scoped
//! principal.

use std::sync::Arc;
use std::time::Duration;

use http::Extensions;
use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::{NodeId, StoreAccess, StoreId, StoreKind, SyncState};
use pimble_rpc::{CloseStoreRequest, CreateStoreRequest, CreateStoreResponse, EmptyResponse, ListStoresResponse, OpenStoreRequest, OpenStoreResponse, to_rpc_error};
use tracing::{debug, info, warn};

use crate::principal::{Access, authorize_service_only, Principal, principal_of, readable};

use super::RpcHandler;

/// What a share's member is told a store is called by this server, which
/// knows the owner's name for it and must not pass it on.
pub(super) const SHARE_PLACEHOLDER_NAME: &str = "Shared with you";

/// An open's failure as `openStore` answers it. A store written by a newer
/// Pimble than this build reads is `-32012` naming the store, in the open's
/// own sentence, so the app's row says `update required` and offers the
/// update (docs/FORMAT_GATE_CONTRACT.md section 5); anything else is its
/// sentence, as before.
fn open_refused(e: pimble_store::StoreError, manifest: &pimble_core::StoreManifest, reads: u32) -> ErrorObjectOwned {
    match e {
        pimble_store::StoreError::WrittenByNewer { format, .. } => ErrorObjectOwned::owned(
            pimble_rpc::UPDATE_REQUIRED_CODE,
            pimble_core::StoreManifest::TOO_NEW,
            Some(pimble_rpc::UpdateRequiredData { store_id: manifest.id, format, reads }),
        ),
        other => to_rpc_error(other),
    }
}

/// A close refused because the store's changes are on no disk (`-32013`).
fn close_refused(e: pimble_store::StoreError) -> ErrorObjectOwned {
    match e {
        pimble_store::StoreError::Unsaved(unsaved) => pimble_rpc::unsaved_changes_error(vec![*unsaved], "The store is still open."),
        other => to_rpc_error(other),
    }
}

impl RpcHandler {
    /// A `Store` as `principal` is to see it (docs/NODE_DOCUMENT_CONTRACT.md
    /// section 5): a share's member is shown the roots of their grant, never
    /// the store's own root (a document they have no grant on), and what
    /// they may change is the narrower of what this device may and what
    /// their role may.
    pub(super) fn present_store_to(principal: &Principal, store: &mut pimble_core::Store) {
        let Principal::User { grants, .. } = principal else { return };
        let Some(grant) = grants.get(&store.id) else { return };
        if !grant.allows(Access::Write) {
            store.access = StoreAccess::Read;
        }
        if let Some(roots) = grant.roots_allowing(Access::Read) {
            if let Some(first) = roots.first() {
                store.root_node_id = *first;
            }
            // A reader of one root who edits another: the roots only read,
            // named as a replica's `sync.json` names its own. Nothing to
            // name when one answer (`access`) covers every root.
            let edited = grant.roots_allowing(Access::Write).unwrap_or_default();
            if !edited.is_empty() {
                for root in roots.iter().filter(|root| !edited.contains(root)) {
                    if !store.read_only_roots.contains(root) {
                        store.read_only_roots.push(*root);
                    }
                }
            }
            store.awaited_roots.retain(|root| roots.contains(root));
            store.roots = roots;
            // The owner's store name is not a share's member's to learn
            // (docs/NODE_DOCUMENT_CONTRACT.md "A share has a name of its own"):
            // this server does not know the share's name, the accounts
            // service does, and a client puts it here from its own row.
            // An agent is this person's own; it sees the store's name.
            if !crate::agents::is_agent(principal) {
                store.name = SHARE_PLACEHOLDER_NAME.to_string();
            }
        }
    }

    /// Close every store this server holds, writing what it holds and
    /// letting go of every search index's lock, before a hand-over frees the
    /// port (docs/STARTUP_CONTRACT.md "Hand-over releases everything"): the
    /// process that handed over keeps running (`pimble-mcp` joins the new
    /// server as a client), and until 2026-11-20 its indexes stayed open, so
    /// the app found every one locked and rebuilt it.
    pub(crate) async fn release_all_stores(&self) {
        let open: Vec<StoreId> = {
            let indexed: Vec<StoreId> = self.indexes.read().await.keys().copied().collect();
            let pending: Vec<StoreId> = self.pending_indexes.lock().unwrap().keys().copied().collect();
            indexed.into_iter().chain(pending).collect()
        };
        for store_id in open {
            self.release_index(store_id).await;
        }
        let mut manager = self.store_manager.write().await;
        // Every store was written a moment ago, or the hand-over was refused;
        // the newer server is waiting, and what a folder stops taking in
        // between is said in the log.
        for store_id in manager.list_stores() {
            manager.close_store_anyway(store_id).await;
        }
    }

    /// Give every store in `store_ids` what `openStore` gives one: a search
    /// index, its sync link if `sync.json` names a remote, and a tree repair.
    /// Call after any `StoreManager` operation that may have opened stores
    /// implicitly (resolving or validating a mount, creating a replica), with
    /// the list drained via `StoreManager::opened_since`, so an implicitly
    /// opened source store is an ordinary open store
    /// (docs/history/MOUNTS_CONTRACT.md decision 4). A replica resolved as a
    /// mount's source through its `source_path` after a restart depends on
    /// the link part: without it the replica sits `Offline` for good and the
    /// mount reads `Live` while nothing flows.
    pub(super) async fn adopt_newly_opened(&self, store_ids: Vec<StoreId>) {
        for store_id in store_ids {
            self.start_index_open(store_id).await;
            self.watch_folder(store_id).await;
            let sync_config = {
                let manager = self.store_manager.read().await;
                manager.read_sync_config(store_id).await.ok().flatten()
            };
            if let Some(config) = sync_config {
                self.start_link_from_config(store_id, config).await;
            }
            self.repair_store_tree(store_id).await;
        }
    }

    /// Bring a store's manifest root in line with the root its documents
    /// say it has (`StoreManager::document_root`: the manifest's root when
    /// that is a node with no parent, else the one parentless node). A
    /// replica created empty for a vault twin carries a placeholder root
    /// until the pull brings the real root's document; until 2026-09-16 the
    /// manifest kept the placeholder, so every later `openStore`/`listStores`
    /// handed the app a root id that no node had ("Node not found" in the
    /// status bar, an empty store row). Called after every merged
    /// structural update and when a vault link starts. Nothing to adopt
    /// (no root yet, or several candidates) changes nothing. A root adopted
    /// is announced ([`Self::announce_roots`]). Answers whether one was.
    pub(crate) async fn adopt_document_root(&self, store_id: StoreId) -> bool {
        {
            let mut manager = self.store_manager.write().await;
            let Ok(Some(doc_root)) = manager.document_root(store_id) else { return false };
            let Ok(manifest_root) = manager.root_node_id(store_id) else { return false };
            if doc_root == manifest_root {
                return false;
            }
            info!("Store {}: manifest root {} replaced by the documents' root {}", store_id, manifest_root, doc_root);
            if let Err(e) = manager.set_root_node_id(store_id, doc_root).await {
                warn!("Store {}: rewriting the manifest root failed: {}", store_id, e);
                return false;
            }
        }
        self.announce_roots(store_id).await;
        true
    }

    /// After a structural merge into a store that awaited `awaited` before
    /// it (`StoreManager::awaited_roots`): its root is adopted from the
    /// documents, and a root that has arrived is announced.
    pub(crate) async fn settle_roots(&self, store_id: StoreId, awaited: &[NodeId]) {
        let adopted = self.adopt_document_root(store_id).await;
        if !adopted && !awaited.is_empty() && self.store_manager.read().await.awaited_roots(store_id) != awaited {
            self.announce_roots(store_id).await;
        }
    }

    /// Say that a store's roots are not what a client was told: which one
    /// is its own, or which are still on their way (`Store::awaited_roots`).
    /// Said as the link's state again, as a change to what waits is
    /// (`vault_link::waiting`): whoever hears it asks `getStoreSync`, which
    /// carries both.
    async fn announce_roots(&self, store_id: StoreId) {
        let state = self.sync_state_of(store_id).await;
        self.notify_sync_state_changed(store_id, state).await;
    }

    /// Wait for a replica's first pull to finish, for ten seconds at most
    /// (docs/SYNC_CONTRACT.md decision 8), and answer the link's state then:
    /// a small store answers the request that added it with its tree in
    /// place. A larger one arrives after the answer, which names the roots
    /// still on their way.
    pub(super) async fn first_sync(&self, store_id: StoreId) -> SyncState {
        let deadline = self.runtime.now() + Duration::from_secs(10);
        loop {
            let state = self.sync_state_of(store_id).await;
            if matches!(state, SyncState::Synced { .. }) || self.runtime.now() >= deadline {
                return state;
            }
            self.runtime.sleep(Duration::from_millis(50)).await;
        }
    }

    pub(super) async fn handle_create_store(
        &self,
        ext: &Extensions,
        request: CreateStoreRequest,
    ) -> Result<CreateStoreResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "createStore")?;
        info!("Creating {:?} store '{}' at {:?}", request.kind, request.name, request.path);

        let mut manager = self.store_manager.write().await;
        let store_id = manager
            .create_local_store_with(&request.path, &request.name, request.kind, request.store_id)
            .await
            .map_err(to_rpc_error)?;

        // `root_node_id` is meaningless for a vault store (it has no tree of
        // its own here), but `Store`/`CreateStoreResponse` always carry one;
        // `get_store_info` works uniformly for either kind, unlike
        // `root_node_id`, which only knows about `Plain` stores.
        let root_node_id = manager
            .get_store_info(store_id)
            .map_err(to_rpc_error)?
            .root_node_id;

        drop(manager);

        // A vault store has no search index at all (docs/CRYPTO_CONTRACT.md).
        if request.kind == StoreKind::Plain {
            self.start_index_open(store_id).await;
        }
        if request.kind == StoreKind::Plain {
            self.watch_folder(store_id).await;
        }

        Ok(CreateStoreResponse {
            store_id,
            root_node_id,
        })
    }

    pub(super) async fn handle_open_store(
        &self,
        ext: &Extensions,
        request: OpenStoreRequest,
    ) -> Result<OpenStoreResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "openStore")?;
        info!("Opening store at {:?}", request.path);

        // A plain store's documents are read outside the manager's lock, so
        // the saved stores open side by side and nothing else waits on them
        // (docs/STARTUP_CONTRACT.md "The saved stores open side by side");
        // one lock per store keeps two opens of it from loading it twice.
        // On the server's disk, as everything it keeps (a browser's worker
        // has nothing on the machine's: before wave 3 this read and the load
        // below used the default disk, which only a test's memory disk
        // shared with the server's).
        let manifest = pimble_store::peek_manifest_on(&self.disk, &request.path).await.map_err(to_rpc_error)?;
        if manifest.kind == StoreKind::Plain {
            let guard = {
                let mut loading = self.loading.lock().await;
                Arc::clone(loading.entry(manifest.id).or_default())
            };
            let _loading = guard.lock().await;
            let (open, state_root) = {
                let manager = self.store_manager.read().await;
                (manager.is_open(manifest.id), manager.state_root().map(std::path::Path::to_path_buf))
            };
            if !open {
                let loaded = pimble_store::LocalStore::open_on(&self.disk, &self.runtime, &request.path, state_root.as_deref(), self.formats)
                    .await
                    .map_err(|e| open_refused(e, &manifest, self.formats.reads))?;
                self.store_manager.write().await.adopt_local_store(&request.path, loaded);
            }
        }

        let mut manager = self.store_manager.write().await;
        let store_id = manager
            .open_local_store(&request.path)
            .await
            .map_err(|e| open_refused(e, &manifest, self.formats.reads))?;

        let mut store = manager
            .get_store_info(store_id)
            .map_err(to_rpc_error)?;

        // A vault store (docs/CRYPTO_CONTRACT.md) has no `sync.json`, search
        // index, or tree to repair — `read_sync_config` in particular only
        // knows about `Plain` stores and would fail outright for one.
        if store.kind != StoreKind::Plain {
            drop(manager);
            store.sync_state = self.sync_state_of(store_id).await;
            self.mark_replica(&mut store);
            return Ok(OpenStoreResponse { store });
        }

        let sync_config = manager.read_sync_config(store_id).await.map_err(to_rpc_error)?;

        drop(manager);
        // Its search index opens in the background (docs/STARTUP_CONTRACT.md
        // "Search never holds a store's opening"); an already-open store's
        // index, installed or on its way, is left as it is.
        self.start_index_open(store_id).await;
        // Its folder is watched for what other computers write into it
        // (docs/STORE_FOLDERS_CONTRACT.md rule 3).
        self.watch_folder(store_id).await;

        // Start the store's sync or vault link from `sync.json`, if present
        // (docs/SYNC_CONTRACT.md decision 7; docs/CRYPTO_CONTRACT.md for
        // `mode: "vault"`). Both `ensure_*_started` no-op if a link of that
        // kind is already running (e.g. `open_local_store` above was a
        // no-op for an already-open store).
        if let Some(config) = sync_config {
            self.start_link_from_config(store_id, config).await;
        }

        // Decision 9: repair a store's tree when it opens (a store closed
        // mid-repair, or reopened straight from disk after a crash, may
        // still be carrying an issue nothing has fixed yet).
        self.repair_store_tree(store_id).await;

        // `store` was read before the link started; starting a vault link
        // may have just corrected the manifest root (`adopt_document_root`),
        // and the answer must carry the root the app will ask for, and say
        // which roots are still on their way (a replica reopened before its
        // first pull finished).
        if let Ok(now) = self.store_manager.read().await.get_store_info(store_id) {
            store.root_node_id = now.root_node_id;
            store.awaited_roots = now.awaited_roots;
        }

        self.describe_link(&mut store).await;
        self.mark_replica(&mut store);
        store.index = self.index_state_of(store_id);
        self.record_stores_soon();

        Ok(OpenStoreResponse { store })
    }

    pub(super) async fn handle_close_store(
        &self,
        ext: &Extensions,
        request: CloseStoreRequest,
    ) -> Result<EmptyResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "closeStore")?;
        info!("Closing store {} (force: {})", request.store_id, request.force);

        // Before anything is stopped: a store refused here goes on exactly as
        // it was, its links running, and is written as soon as it can be.
        if !request.force {
            let mut manager = self.store_manager.write().await;
            if manager.is_plain(request.store_id) {
                let saved = self.flush_now(&mut manager, request.store_id).await;
                saved.map_err(close_refused)?;
            }
        }

        self.stop_link(request.store_id).await;
        self.stop_vault_link(request.store_id).await;
        self.shares.forget_store(request.store_id);
        // Shared from this computer (docs/RELAY_CONTRACT.md): a store that is
        // closed here is withdrawn from the relay and its twin closed with
        // it. Members are told `owner offline` until it is open again.
        if self.relay.is_relaying(request.store_id).await {
            self.relay.withdraw(request.store_id, false).await;
        }
        self.unwatch_folder(request.store_id);

        let closed = {
            let mut manager = self.store_manager.write().await;
            if request.force {
                manager.close_store_anyway(request.store_id).await;
                Ok(())
            } else {
                manager.close_store(request.store_id).await
            }
        };
        if let Err(e) = closed {
            // An edit came in after the save above, and the folder has since
            // stopped taking writes: the store is still open, so it gets back
            // what was just stopped.
            self.retry_flush(request.store_id);
            self.adopt_newly_opened(vec![request.store_id]).await;
            return Err(close_refused(e));
        }
        // Decision 5: a closed store's mounts are no longer this server's
        // to report on. Its entries as a mount *source* stay — the next
        // resolution reopens it.
        self.forget_mounting_store(request.store_id);
        self.pictures.forget_store(request.store_id);
        self.presence.forget_store(request.store_id);
        self.record_stores_soon();

        // Clean up subscriptions for this store
        self.subscriptions.write().await.remove_store(request.store_id);
        // `shutdown_index` (decision 12) doesn't return until no task anywhere
        // still holds this store's `Arc<SearchIndex>`, so a reopen right
        // after this response never meets a second live handle on the same
        // rhypedb directory.
        self.release_index(request.store_id).await;

        Ok(EmptyResponse {})
    }

    pub(super) async fn handle_list_stores(&self, ext: &Extensions) -> Result<ListStoresResponse, ErrorObjectOwned> {
        debug!("Listing stores");

        let principal = principal_of(ext);
        let manager = self.store_manager.read().await;
        let store_ids = readable(&principal, manager.list_stores().iter());

        let mut stores = Vec::new();
        for id in store_ids {
            if let Ok(mut store) = manager.get_store_info(id) {
                store.sync_state = self.sync_state_of(id).await;
                (store.sync_mode, store.relay) = self.link_kind_of_locked(&manager, id).await;
                store.waiting = self.waiting_of(id).await;
                store.out_of_step = self.out_of_step_of(id).await;
                store.index = self.index_state_of(id);
                self.mark_replica(&mut store);
                Self::present_store_to(&principal, &mut store);
                stores.push(store);
            }
        }

        Ok(ListStoresResponse { stores })
    }
}
