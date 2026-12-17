//! Mounts (docs/history/MOUNTS_CONTRACT.md, docs/history/REMOTE_MOUNTS_CONTRACT.md):
//! creating one, resolving its source (locally or by making it a replica),
//! and the mount state derived from the source's link.

use std::collections::{HashMap, HashSet};

use http::Extensions;
use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::{MountRef, MountState, Node, NodeId, StoreId, SyncState};
use pimble_rpc::{CreateMountRequest, CreateMountResponse, GetMountStateRequest, GetMountStateResponse, StoreChangeKind, to_rpc_error};
use pimble_store::StoreEndpoint;
use tracing::{debug, info};

use crate::principal::{Access, authorize, Principal, principal_of};

use super::indexer::IndexEvent;
use super::reach::{Reach, require_in_scope, write_refusal};
use super::RpcHandler;

/// What this server knows about the mounts it has resolved
/// (docs/history/REMOTE_MOUNTS_CONTRACT.md decisions 5 and 8), all keyed by the
/// mount's *source* store: that is the store whose link state, or whose
/// replica creation, decides every one of those mounts' states.
///
/// Guarded by one `std::sync::Mutex` so the "is a creation already in
/// flight?" check and the "mark one in flight" write cannot interleave with
/// another resolution of the same source. Nothing in here is ever held
/// across an `.await`.
#[derive(Default)]
pub(super) struct MountTracking {
    /// Source store -> every `(mounting store, mount node)` this server has
    /// resolved from it, with the node of the source it shows. Added to by every resolution; a mounting store's
    /// entries go when that store closes. An entry for a mount node that
    /// has since been deleted is harmless: the notification it produces
    /// names a node no client has.
    pub(super) resolved: HashMap<StoreId, HashMap<(StoreId, NodeId), NodeId>>,
    /// Source stores whose replica a background task is creating right now
    /// (decision 8). Two resolutions of the same source start one task.
    pub(super) in_flight: HashSet<StoreId>,
    /// Why the last background replica creation for a source failed, in
    /// words a user can act on (decision 3). Cleared when a fresh attempt
    /// starts, so a retry never reports a stale reason.
    pub(super) failed: HashMap<StoreId, String>,
}

impl RpcHandler {
    /// Ready a listing of `node_id`'s children (`getChildren`,
    /// `listEntries`): `node_id` must be in the principal's reach, and when
    /// it is a mount, its children are its source's, which may need
    /// resolving first, opening it from disk or replicating it from a remote
    /// (docs/history/REMOTE_MOUNTS_CONTRACT.md decision 1). Resolution also
    /// records the mount, so a later change to the source's link state
    /// reaches the client as `MountStateChanged`. Answers the mount, `None`
    /// for an ordinary node; its source is open here when it answers one.
    pub(super) async fn resolve_listed_mount(&self, principal: &Principal, store_id: StoreId, node_id: NodeId) -> Result<Option<MountRef>, ErrorObjectOwned> {
        let mount_ref = {
            let manager = self.store_manager.read().await;
            require_in_scope(&Reach::of(&manager, principal, store_id), node_id, Access::Read)?;
            manager.mount_of(store_id, node_id).map_err(to_rpc_error)?
        };
        let Some(mount_ref) = mount_ref else { return Ok(None) };
        // A mount's children are its source's; a principal that can't read
        // the source has no business seeing them just because it can read
        // the mounting store (docs/CLOUD_CONTRACT.md "B: pimble-server" item
        // 5), and one scoped in the source store reaches the mounted node
        // only when it is in that scope.
        authorize(principal, mount_ref.source_store, Access::Read)?;
        require_in_scope(&self.reach_of(principal, mount_ref.source_store).await, mount_ref.source_node, Access::Read)?;
        let state = self.resolve_mount(store_id, node_id, &mount_ref).await;
        if !self.store_manager.read().await.is_open(mount_ref.source_store) {
            // Decision 7: the error carries the state, because that is what
            // a client can act on: it lists again when a `MountStateChanged`
            // says the source is back.
            return Err(to_rpc_error(match state {
                MountState::Unavailable { reason: Some(reason) } => format!("mount source unavailable: {}", reason),
                MountState::Unavailable { reason: None } => "mount source unavailable".to_string(),
                _ => "mount source is connecting".to_string(),
            }));
        }
        Ok(Some(mount_ref))
    }

    /// Resolve `mount_node`'s source and report the mount's state
    /// (decisions 1 and 3). The single resolution path: `get_mount_state`,
    /// `get_children` on a mount and `create_mount` all come through here,
    /// so every one of them records the mount for later fan-out and every
    /// one of them can trigger a replica creation.
    ///
    /// Order: the three local steps (`StoreManager::ensure_store_open`:
    /// already open, a registry entry, the `source_path` hint), then the
    /// two remote ones — the mount ref's own `source_remote`, then the
    /// mounting store's remote, because a store and the stores it mounts
    /// usually live on the same server. A remote candidate means creating a
    /// replica, which happens in a detached task: this returns `Connecting`
    /// at once rather than making the caller's RPC wait on a round trip.
    ///
    /// Never holds the store-manager lock across a remote call: the only
    /// thing it does under that lock is the local resolution.
    pub(super) async fn resolve_mount(&self, mounting_store: StoreId, mount_node: NodeId, mount_ref: &MountRef) -> MountState {
        let source = mount_ref.source_store;
        self.record_mount(source, mount_ref.source_node, mounting_store, mount_node);

        let (resolved_locally, newly_opened) = {
            let mut manager = self.store_manager.write().await;
            let resolved = manager.ensure_store_open(mount_ref).await.is_ok();
            (resolved, manager.opened_since())
        };
        // A source store just opened implicitly is an ordinary open store
        // (docs/history/MOUNTS_CONTRACT.md decision 4), search index included.
        self.adopt_newly_opened(newly_opened).await;

        if resolved_locally {
            return self.mount_state_of_open_source(source, mount_ref.source_node).await;
        }

        let candidates = self.remote_candidates_for(mounting_store, mount_ref).await;
        if candidates.is_empty() {
            return MountState::Unavailable {
                reason: Some(format!(
                    "source store {} is not on this server and no remote is known for it",
                    source
                )),
            };
        }

        // Decision 8: one creation per source however many mounts ask for
        // it at once, decided under the same lock that records it.
        {
            let mut mounts = self.mounts.lock().unwrap();
            if mounts.in_flight.contains(&source) {
                return MountState::Connecting;
            }
            mounts.in_flight.insert(source);
            mounts.failed.remove(&source);
        }

        let handler = self.clone();
        self.runtime.spawn(async move {
            handler.create_mount_source_replica(source, candidates).await;
        });

        MountState::Connecting
    }

    /// The state of a mount whose source store is open here (decision 3):
    /// no link at all, or a link that is `Synced`, is `Live`; a link that
    /// is down or still reconciling is `Cached { last_sync }` once it has
    /// ever synced, and `Connecting` until then.
    ///
    /// A store is opened a moment before its link starts (a replica being
    /// created, `openStore`); `sync.json` naming a plain link it does not
    /// have yet is that moment, and reads as a link that has not synced this
    /// session, never as `Live` over what may be an empty replica.
    ///
    /// A source node that is not here is `Connecting` while the store still
    /// awaits a root (`Store::awaited_roots`), whatever the link says, and
    /// while the link has not caught up: there are no children to ask for,
    /// and the state changes when there are, which is when a client asks.
    pub(super) async fn mount_state_of_open_source(&self, source: StoreId, source_node: NodeId) -> MountState {
        let source_here = {
            let manager = self.store_manager.read().await;
            let here = manager.tree(source).map_or(true, |tree| tree.is_held(source_node));
            if !here {
                // A share that ended before its root came brings nothing more.
                let ended = manager.ended_roots(source);
                if manager.awaited_roots(source).iter().any(|root| !ended.contains(root)) {
                    return MountState::Connecting;
                }
            }
            here
        };
        // An encrypted link says nothing about what is here, except that
        // what is not may still be on its way.
        if !source_here && self.vault_link_state(source).await.is_some_and(|state| !matches!(state, SyncState::Synced { .. })) {
            return MountState::Connecting;
        }
        let link = self.links.read().await.get(&source).map(|h| (h.state(), h.last_sync()));
        let link = match link {
            Some(link) => Some(link),
            None => {
                let config = self.store_manager.read().await.read_sync_config(source).await.ok().flatten();
                config.filter(|c| !c.mode.is_vault_link()).map(|c| (SyncState::Syncing, c.last_sync))
            }
        };
        match link {
            None => MountState::Live,
            Some((SyncState::Synced { .. }, _)) => MountState::Live,
            Some((_, Some(last_sync))) if source_here => MountState::Cached { last_sync },
            Some(_) => MountState::Connecting,
        }
    }

    /// The state a mount of `source_node` in `source` currently has, including the case
    /// the source is not open here: a creation in flight is `Connecting`,
    /// and anything else is `Unavailable` with the last failure's reason
    /// (decision 3). Used by the fan-out; a resolution uses
    /// [`Self::resolve_mount`], which also retries.
    pub(super) async fn mount_state_for_source(&self, source: StoreId, source_node: NodeId) -> MountState {
        if self.store_manager.read().await.is_open(source) {
            return self.mount_state_of_open_source(source, source_node).await;
        }
        let mounts = self.mounts.lock().unwrap();
        if mounts.in_flight.contains(&source) {
            return MountState::Connecting;
        }
        MountState::Unavailable { reason: mounts.failed.get(&source).cloned() }
    }

    /// Tell every mount sourced from `source` what its state is now
    /// (decision 5), on each mounting store's own `storeChanged`
    /// subscription with `source_client_id: None`. Called when the source's
    /// link changes category and when a background replica creation ends,
    /// successfully or not — a failure is a state a client can show, never
    /// something only the log knows.
    pub(super) async fn notify_mount_states_for_source(&self, source: StoreId) {
        let mounts: Vec<((StoreId, NodeId), NodeId)> = {
            let tracking = self.mounts.lock().unwrap();
            tracking.resolved.get(&source).map(|mounts| mounts.iter().map(|(mount, source_node)| (*mount, *source_node)).collect()).unwrap_or_default()
        };
        if mounts.is_empty() {
            return;
        }

        for ((mounting_store, node_id), source_node) in mounts {
            let state = self.mount_state_for_source(source, source_node).await;
            self.notify_store_change(
                mounting_store,
                StoreChangeKind::MountStateChanged { node_id, state },
                None,
            )
            .await;
        }
    }

    /// Remember that `(mounting_store, mount_node)` is a mount of `source_node` in `source`,
    /// so a later change to that source's state reaches it (decision 5).
    pub(super) fn record_mount(&self, source: StoreId, source_node: NodeId, mounting_store: StoreId, mount_node: NodeId) {
        self.mounts.lock().unwrap().resolved.entry(source).or_default().insert((mounting_store, mount_node), source_node);
    }

    /// Drop the record of specific mount nodes in `store_id`, because they
    /// have been deleted. A stale entry is harmless to the server — it
    /// names a node no client has — but it keeps producing
    /// `MountStateChanged` notifications for a node the client has to
    /// recognise and discard, so the cheap thing is not to send them.
    pub(super) fn forget_mounts(&self, store_id: StoreId, node_ids: &[NodeId]) {
        if node_ids.is_empty() {
            return;
        }
        let mut tracking = self.mounts.lock().unwrap();
        tracking.resolved.retain(|_, mounts| {
            mounts.retain(|(mounting_store, node_id), _| *mounting_store != store_id || !node_ids.contains(node_id));
            !mounts.is_empty()
        });
    }

    /// Drop every mount `store_id` holds, because it is closing. Its
    /// entries as a *source* stay: the next resolution reopens or recreates
    /// it, which is what a local mount has always done.
    pub(super) fn forget_mounting_store(&self, store_id: StoreId) {
        let mut tracking = self.mounts.lock().unwrap();
        tracking.resolved.retain(|_, mounts| {
            mounts.retain(|(mounting_store, _), _| *mounting_store != store_id);
            !mounts.is_empty()
        });
    }

    /// Whether `node` is the made-up root of a whole replica held through
    /// the account, before its first pull brought the real one
    /// (`create_replica` in `hosted.rs`): no document will ever have that id,
    /// so nothing may be made to name it. A replica of another server's
    /// store knows its real root from the start.
    async fn is_placeholder_root(&self, manager: &pimble_store::StoreManager, store_id: StoreId, node: NodeId) -> bool {
        if !manager.awaited_roots(store_id).contains(&node) || !manager.scope_roots(store_id).is_empty() {
            return false;
        }
        let config = manager.read_sync_config(store_id).await.ok().flatten();
        config.is_some_and(|config| config.via_account || config.mode.is_vault_link())
    }

    pub(super) async fn handle_create_mount(
        &self,
        ext: &Extensions,
        request: CreateMountRequest,
    ) -> Result<CreateMountResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Write)?;
        self.require_readable(ext, request.store_id).await?;
        // A mount hands its contents to whoever can see the mounting store;
        // a principal that can't even read the source has no business
        // mounting it in (docs/CLOUD_CONTRACT.md "B: pimble-server" item 5,
        // extended to `createMount`/`getMountState` uniformly with
        // `getChildren`).
        authorize(&principal, request.source_store_id, Access::Read)?;
        self.require_readable(ext, request.source_store_id).await?;
        self.reject_if_vault(request.store_id).await?;
        self.reject_if_vault(request.source_store_id).await?;
        info!(
            "Creating mount in store {} under parent {}, source: {}:{}",
            request.store_id, request.parent_id, request.source_store_id, request.source_node_id
        );

        let mut manager = self.store_manager.write().await;
        // A create under `parent_id` like any other, of a node that shows
        // `source_node`: each in the caller's scope in its own store.
        require_in_scope(&Reach::of(&manager, &principal, request.store_id), request.parent_id, Access::Write)?;
        require_in_scope(&Reach::of(&manager, &principal, request.source_store_id), request.source_node_id, Access::Read)?;
        if manager.write_refused(request.store_id, &[request.parent_id]) {
            return Err(write_refusal(&manager, request.store_id, &[request.parent_id]));
        }
        if self.is_placeholder_root(&manager, request.source_store_id, request.source_node_id).await {
            return Err(pimble_rpc::RpcError::Forbidden("That store is still being fetched. Mount it once it has synced.".into()).into());
        }

        // Validate that this mount won't create a cycle. This also rejects
        // a mount-node parent transitively: `create_node` below is the
        // authoritative check, but validating first avoids opening/walking
        // stores for a request that's going to fail anyway. It opens the
        // source store, which is what makes reading the source's path and
        // remote below possible.
        let probe = MountRef {
            source_store: request.source_store_id,
            source_node: request.source_node_id,
            source_path: None,
            source_remote: None,
        };
        manager
            .validate_mount_creation(request.store_id, request.parent_id, &probe)
            .await
            .map_err(to_rpc_error)?;

        // Fill `source_path` from the registry's Local endpoint for the
        // source store, if it has one: this is what lets the mount resolve
        // after a restart even if the source isn't otherwise reopened (see
        // `StoreManager::ensure_store_open`).
        let source_path = match manager.registry().lookup(&request.source_store_id) {
            Some(StoreEndpoint::Local { path }) => Some(path.clone()),
            _ => None,
        };

        // Fill `source_remote` when the source store is itself a linked
        // replica here (docs/history/REMOTE_MOUNTS_CONTRACT.md decision 2): the URL
        // only, never the credential, because this mount ref replicates
        // with its store to machines that must not hold the token.
        let source_remote = manager
            .read_sync_config(request.source_store_id)
            .await
            .ok()
            .flatten()
            .map(|config| config.remote.url);

        let mount_ref = MountRef {
            source_store: request.source_store_id,
            source_node: request.source_node_id,
            source_path,
            source_remote,
        };

        // Create the mount node. `create_node` rejects a mount-node parent
        // (`StoreError::MountHasNoChildren`), surfaced here as an RPC error.
        let mut node = Node::mount_with_ref(mount_ref.clone());
        if let Some(title) = request.title {
            node.metadata.title = title;
        }

        let (node_id, edit) = manager
            .create_node(request.store_id, node, Some(request.parent_id))
            .await
            .map_err(to_rpc_error)?;

        manager
            .flush(request.store_id)
            .await
            .map_err(to_rpc_error)?;

        let newly_opened = manager.opened_since();
        drop(manager);

        self.adopt_newly_opened(newly_opened).await;
        self.broadcast_tree_edit(request.store_id, &edit, &[(node_id, StoreChangeKind::NodeCreated { node_id, parent_id: request.parent_id })], None).await;
        self.enqueue_index_event(request.store_id, IndexEvent::Upsert(node_id)).await;

        // Record the new mount so a later change to its source's link
        // state reaches this store's subscribers (decision 5). The source
        // is open by now (`validate_mount_creation` opened it), so this
        // resolves locally and starts nothing.
        let _ = self.resolve_mount(request.store_id, node_id, &mount_ref).await;

        Ok(CreateMountResponse { node_id, mount_ref })
    }

    pub(super) async fn handle_get_mount_state(
        &self,
        ext: &Extensions,
        request: GetMountStateRequest,
    ) -> Result<GetMountStateResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Read)?;
        self.require_readable(ext, request.store_id).await?;
        self.reject_if_vault(request.store_id).await?;
        debug!(
            "Getting mount state for node {} in store {}",
            request.node_id, request.store_id
        );

        let mount_ref = {
            let manager = self.store_manager.read().await;
            require_in_scope(&Reach::of(&manager, &principal, request.store_id), request.node_id, Access::Read)?;
            manager.mount_of(request.store_id, request.node_id).map_err(to_rpc_error)?
        };

        let mount_ref = mount_ref.ok_or_else(|| {
            to_rpc_error(format!("Node {} is not a mount point", request.node_id))
        })?;
        // Read on the source too, uniformly with `getChildren`/`createMount`
        // (docs/CLOUD_CONTRACT.md "B: pimble-server" item 5, extended).
        authorize(&principal, mount_ref.source_store, Access::Read)?;
        self.require_readable(ext, mount_ref.source_store).await?;

        // Attempts resolution rather than reading a cached answer
        // (docs/history/MOUNTS_CONTRACT.md decision 5), which for a source that is
        // not on this machine means starting its replica and answering
        // `Connecting` (docs/history/REMOTE_MOUNTS_CONTRACT.md decision 1).
        let state = self.resolve_mount(request.store_id, request.node_id, &mount_ref).await;

        Ok(GetMountStateResponse { state, mount_ref })
    }
}
