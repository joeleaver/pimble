//! Reading nodes: one, several, a node's children (through mounts), its
//! discussions and attachments, the deleted ones, and where a link leads.

use http::Extensions;
use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::{LinkResolution, MountState, NodeId, StoreId, StoreKind};
use pimble_crdt::{LinkHop, LinkWalk};
use pimble_rpc::{GetChildrenRequest, GetChildrenResponse, GetNodeRequest, GetNodeResponse, GetNodesRequest, GetNodesResponse, ListAttachmentsRequest, ListAttachmentsResponse, ListDeletedRequest, ListDeletedResponse, ListDiscussionsRequest, ListDiscussionsResponse, ResolveLinkRequest, ResolveLinkResponse, to_rpc_error};
use tracing::debug;

use crate::principal::{Access, authorize, Principal, principal_of};

use super::reach::{judge_access, Reach, require_in_scope};
use super::RpcHandler;

impl RpcHandler {
    /// The guard every store-scoped RPC but the four vault ones needs
    /// (docs/CRYPTO_CONTRACT.md "Pimble server, a store of kind `vault`"): a
    /// vault store has no node documents or search index here, so none of
    /// those RPCs may touch it. `Ok(())` when the store is `Plain` or not
    /// open at all — a missing store still fails downstream with its own,
    /// more specific `NotOpen`/`StoreNotFound` error.
    /// One hop of `resolveLink` (docs/LINKS_CONTRACT.md "Following a link"):
    /// what `node_id` in `store_id` is to `principal`, judged as `getNode`
    /// judges it. Only `Service` opens a store the registry knows and this
    /// server has not opened; a token holder gets `StoreNotHere` instead of
    /// making the server open stores. A document a partial replica does not
    /// hold is outside every share this device holds: no access, not missing.
    pub(super) async fn link_hop(&self, principal: &Principal, store_id: StoreId, node_id: NodeId) -> LinkHop {
        let not_here = LinkHop::Done(LinkResolution::StoreNotHere { store_id, node_id });
        if authorize(principal, store_id, Access::Read).is_err() {
            return LinkHop::Done(LinkResolution::NoAccess);
        }
        let open = self.store_manager.read().await.is_open(store_id);
        if !open {
            if !matches!(principal, Principal::Service) {
                return not_here;
            }
            let newly_opened = {
                let mut manager = self.store_manager.write().await;
                if manager.open_registered_store(store_id).await.is_err() {
                    return not_here;
                }
                manager.opened_since()
            };
            self.adopt_newly_opened(newly_opened).await;
        }

        let manager = self.store_manager.read().await;
        if manager.store_kind(store_id) != Some(StoreKind::Plain) {
            // Encrypted here: whoever holds the keys resolves it.
            return not_here;
        }
        let reach = Reach::of(&manager, principal, store_id);
        if require_in_scope(&reach, node_id, Access::Read).is_err() {
            return LinkHop::Done(LinkResolution::NoAccess);
        }
        // A share that ended stays on disk until its replica is removed, but
        // it is no longer the account's: its documents are not followed into.
        if manager.under_ended_root(store_id, node_id) {
            return LinkHop::Done(LinkResolution::NoAccess);
        }
        // The hop itself, over the documents, by the rule the browser's
        // vault client follows too.
        match manager.tree(store_id) {
            Ok(tree) => tree.link_hop(store_id, node_id, !manager.scope_roots(store_id).is_empty()),
            Err(_) if manager.scope_roots(store_id).is_empty() => LinkHop::Done(LinkResolution::Missing),
            Err(_) => LinkHop::Done(LinkResolution::NoAccess),
        }
    }

    pub(super) async fn handle_get_node(
        &self,
        ext: &Extensions,
        request: GetNodeRequest,
    ) -> Result<GetNodeResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Read)?;
        self.reject_if_vault(request.store_id).await?;
        debug!("Getting node {} from store {}", request.node_id, request.store_id);

        let manager = self.store_manager.read().await;
        let reach = Reach::of(&manager, &principal, request.store_id);
        require_in_scope(&reach, request.node_id, Access::Read)?;
        let mut node = manager
            .get_node(request.store_id, request.node_id)
            .map_err(to_rpc_error)?;
        node.access = judge_access(&manager, &principal, &reach, request.store_id, node.id);
        node.attachments = manager
            .tree(request.store_id)
            .map(|tree| tree.attachments_of(node.id).len() as u32)
            .unwrap_or(0);

        Ok(GetNodeResponse { node })
    }

    pub(super) async fn handle_get_nodes(
        &self,
        ext: &Extensions,
        request: GetNodesRequest,
    ) -> Result<GetNodesResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Read)?;
        self.reject_if_vault(request.store_id).await?;
        debug!(
            "Getting {} nodes from store {}",
            request.node_ids.len(),
            request.store_id
        );

        let manager = self.store_manager.read().await;
        let reach = Reach::of(&manager, &principal, request.store_id);
        let mut nodes = Vec::new();

        for node_id in request.node_ids {
            // Left out like a node that is not there, which is all this
            // call ever says about one it cannot return.
            if require_in_scope(&reach, node_id, Access::Read).is_err() {
                continue;
            }
            match manager.get_node(request.store_id, node_id) {
                Ok(mut node) => {
                    node.access = judge_access(&manager, &principal, &reach, request.store_id, node.id);
                    nodes.push(node);
                }
                Err(e) => {
                    debug!("Failed to get node {}: {}", node_id, e);
                }
            }
        }

        Ok(GetNodesResponse { nodes })
    }

    pub(super) async fn handle_list_discussions(
        &self,
        ext: &Extensions,
        request: ListDiscussionsRequest,
    ) -> Result<ListDiscussionsResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Read)?;
        self.reject_if_vault(request.store_id).await?;
        let manager = self.store_manager.read().await;
        let reach = Reach::of(&manager, &principal, request.store_id);
        let tree = manager.tree(request.store_id).map_err(to_rpc_error)?;
        let mut nodes = Vec::new();
        for id in tree.list_node_ids() {
            let Ok(fields) = tree.live_fields(id) else { continue };
            if fields.node_type != pimble_core::node_types::DISCUSSION {
                continue;
            }
            // One on a deleted node is hidden with it.
            if fields.attached_to.is_some_and(|host| !tree.has_node(host)) {
                continue;
            }
            if require_in_scope(&reach, id, Access::Read).is_err() {
                continue;
            }
            if let Ok(mut node) = manager.get_node(request.store_id, id) {
                node.access = judge_access(&manager, &principal, &reach, request.store_id, id);
                nodes.push(node);
            }
        }
        Ok(ListDiscussionsResponse { nodes })
    }

    pub(super) async fn handle_list_attachments(
        &self,
        ext: &Extensions,
        request: ListAttachmentsRequest,
    ) -> Result<ListAttachmentsResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Read)?;
        self.reject_if_vault(request.store_id).await?;
        let manager = self.store_manager.read().await;
        let reach = Reach::of(&manager, &principal, request.store_id);
        require_in_scope(&reach, request.node_id, Access::Read)?;
        let ids = manager.tree(request.store_id).map_err(to_rpc_error)?.attachments_of(request.node_id);
        let mut nodes = Vec::with_capacity(ids.len());
        for id in ids {
            if let Ok(mut node) = manager.get_node(request.store_id, id) {
                node.access = judge_access(&manager, &principal, &reach, request.store_id, id);
                nodes.push(node);
            }
        }
        Ok(ListAttachmentsResponse { nodes })
    }

    pub(super) async fn handle_resolve_link(
        &self,
        ext: &Extensions,
        request: ResolveLinkRequest,
    ) -> Result<ResolveLinkResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        let mut walk = LinkWalk::new(request.store_id, request.node_id);
        while let Some((store_id, node_id)) = walk.next() {
            if let Some(resolution) = walk.took(self.link_hop(&principal, store_id, node_id).await) {
                return Ok(ResolveLinkResponse { resolution });
            }
        }
        // A chain that loops or runs past the limit leads nowhere.
        Ok(ResolveLinkResponse { resolution: walk.nowhere() })
    }

    pub(super) async fn handle_list_deleted(
        &self,
        ext: &Extensions,
        request: ListDeletedRequest,
    ) -> Result<ListDeletedResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Read)?;
        self.reject_if_vault(request.store_id).await?;

        let manager = self.store_manager.read().await;
        let reach = Reach::of(&manager, &principal, request.store_id);
        let tree = manager.tree(request.store_id).map_err(to_rpc_error)?;
        let root = manager.root_node_id(request.store_id).map_err(to_rpc_error)?;
        let scope_roots = manager.scope_roots(request.store_id);

        // The entries by the rule the browser's vault client lists its own
        // with (`Tree::deleted`). Read access only: a scoped member reads
        // what `Reach` reaches, same as `getChildren`; a live node under an
        // ended root is not the account's any more.
        let shown = |id: NodeId| reach.as_ref().is_none_or(|reach| reach.require(id, Access::Read).is_ok());
        let ended = |id: NodeId| manager.under_ended_root(request.store_id, id);
        let mut entries: Vec<pimble_core::DeletedNode> = Vec::new();
        for entry in tree.deleted(root, &scope_roots, shown, ended) {
            // A tombstone's fields; a live node whole, as `getNode` reads it.
            let node = if entry.deleted_at.is_some() { manager.get_node_any(request.store_id, entry.id) } else { manager.get_node(request.store_id, entry.id) };
            let Ok(node) = node else { continue };
            entries.push(pimble_core::DeletedNode { node, parent_title: entry.parent_title, deleted_at: entry.deleted_at, put_back_under: entry.put_back_under });
        }

        Ok(ListDeletedResponse { nodes: entries })
    }

    pub(super) async fn handle_get_children(
        &self,
        ext: &Extensions,
        request: GetChildrenRequest,
    ) -> Result<GetChildrenResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Read)?;
        self.reject_if_vault(request.store_id).await?;
        debug!(
            "Getting children of node {} in store {}",
            request.node_id, request.store_id
        );

        // A mount node's children live in its source store, which may need
        // resolving first — opening it from disk, or replicating it from a
        // remote (docs/history/REMOTE_MOUNTS_CONTRACT.md decision 1). Resolution
        // also records the mount, so a later change to the source's link
        // state reaches this client as `MountStateChanged`.
        let mount_ref = {
            let manager = self.store_manager.read().await;
            require_in_scope(&Reach::of(&manager, &principal, request.store_id), request.node_id, Access::Read)?;
            manager.mount_of(request.store_id, request.node_id).map_err(to_rpc_error)?
        };

        if let Some(mount_ref) = mount_ref {
            // A mount's children are its source's; a principal that can't
            // read the source has no business seeing them just because it
            // can read the mounting store (docs/CLOUD_CONTRACT.md "B:
            // pimble-server" item 5), and one scoped in the source store
            // reaches the mounted node only when it is in that scope.
            authorize(&principal, mount_ref.source_store, Access::Read)?;
            require_in_scope(&self.reach_of(&principal, mount_ref.source_store).await, mount_ref.source_node, Access::Read)?;
            let state = self.resolve_mount(request.store_id, request.node_id, &mount_ref).await;
            if !self.store_manager.read().await.is_open(mount_ref.source_store) {
                // Decision 7: the error carries the state, because that is
                // what a client can act on — it refetches when a
                // `MountStateChanged` says the source is back.
                return Err(to_rpc_error(match state {
                    MountState::Unavailable { reason: Some(reason) } => {
                        format!("mount source unavailable: {}", reason)
                    }
                    MountState::Unavailable { reason: None } => "mount source unavailable".to_string(),
                    _ => "mount source is connecting".to_string(),
                }));
            }
        }

        let mut manager = self.store_manager.write().await;
        let (store_id, mut children) = manager
            .get_children(request.store_id, request.node_id)
            .await
            .map_err(to_rpc_error)?;
        // Children outside the caller's scope (in the store they live in,
        // a mount's source for a mount) are left out: a member never learns
        // another document's id.
        let reach = Reach::of(&manager, &principal, store_id);
        if let Some(reach) = &reach {
            children.retain(|child| reach.readable.contains(&child.id));
        }
        // Each child is judged in the store it lives in: through a mount
        // that is the source store, which is where a write of it would go.
        let counts = manager.tree(store_id).map(|tree| tree.attachment_counts()).unwrap_or_default();
        for child in &mut children {
            child.access = judge_access(&manager, &principal, &reach, store_id, child.id);
            child.attachments = counts.get(&child.id).copied().unwrap_or(0) as u32;
        }
        let newly_opened = manager.opened_since();
        drop(manager);

        // A mount's source store may have just been opened implicitly to
        // resolve it; give it a search index like any other open store.
        self.adopt_newly_opened(newly_opened).await;

        Ok(GetChildrenResponse { store_id, children })
    }
}
