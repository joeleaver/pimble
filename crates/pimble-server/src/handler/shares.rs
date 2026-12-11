//! Sharing on node documents (docs/NODE_DOCUMENT_CONTRACT.md section 5):
//! documents' keys and scope sets on the hosted side, the share RPCs, and
//! the owner's half (`crate::share`) driven from here.

use http::Extensions;
use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::{EntryVersion, NodeId, StoreId, StoreKind, SyncState};
use pimble_rpc::{AddScopeBlobsRequest, CloudListSharesResponse, CloudSetShareNameRequest, CloudShareInfoResponse, CloudShareInviteRequest, CloudShareNodeRequest, CloudShareRef, CloudShareRemoveMemberRequest, EmptyResponse, GetScopesRequest, GetScopesResponse, Scope, SetScopeRequest, StoreChangeKind, to_rpc_error, VaultDocKeys, VaultSetDocKeysRequest};
use pimble_store::StoreError;
use tracing::debug;

use crate::principal::{Access, authorize, authorize_owner, authorize_service_only, principal_of};

use super::reach::plain_scope;
use super::RpcHandler;

impl RpcHandler {
    /// Hand `store_id`'s vault link a command for its share upkeep. `false`
    /// when the store has no vault link to take it.
    pub(crate) async fn share_command(&self, store_id: StoreId, command: crate::share::ShareCommand) -> bool {
        self.vault_links.read().await.get(&store_id).is_some_and(|handle| handle.share_command(command))
    }

    /// Run `store_id`'s key sweep now (a member was just invited).
    pub(crate) async fn kick_share_sweep(&self, store_id: StoreId) {
        if let Some(handle) = self.vault_links.read().await.get(&store_id) {
            handle.kick_sweep();
        }
    }

    /// Tell a store's subscribers that one of its shares changed state on
    /// this device. Derived state, like a link's: it carries no bytes and
    /// no link forwards it.
    pub(crate) async fn notify_share_state_changed(&self, store_id: StoreId, node_id: NodeId, state: SyncState) {
        self.notify_store_change(store_id, StoreChangeKind::ShareStateChanged { node_id, state }, None).await;
    }

    /// Tell a share's replica's subscribers that the set of roots the
    /// account no longer holds has changed (`crate::vault_link`'s
    /// `refresh_grant`, which has recorded it in the manifest already):
    /// `node_ids` are the roots that ended just now, none when the change
    /// was a root granted again. Derived state, like a link's: no bytes,
    /// and no link forwards it. Ended roots are a judgement input, so the
    /// change took a `seq` of the store's structure index, carried as `at`
    /// (docs/STRUCTURE_INDEX_CONTRACT.md section 6.1).
    pub(crate) async fn notify_shares_ended(&self, store_id: StoreId, node_ids: Vec<NodeId>, at: EntryVersion) {
        self.notify_store_change_at(store_id, StoreChangeKind::SharesEnded { node_ids }, None, Some(at)).await;
    }

    /// Tell a store's subscribers that how it is held here changed (a
    /// role, the roots only read or commented on, the scope roots), when a
    /// write of those took a `seq` (`at`): `AccessChanged` carrying it, so
    /// an answer read at or after it is known to carry the new judgement
    /// (docs/STRUCTURE_INDEX_CONTRACT.md sections 6.1 and 7). A write that
    /// changed nothing (`None`) says nothing. Derived state: no link
    /// forwards it.
    pub(crate) async fn notify_access_changed(&self, store_id: StoreId, at: Option<EntryVersion>) {
        if let Some(at) = at {
            self.notify_store_change_at(store_id, StoreChangeKind::AccessChanged, None, Some(at)).await;
        }
    }

    pub(super) async fn handle_cloud_list_shares(&self, ext: &Extensions) -> Result<CloudListSharesResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "cloudListShares")?;
        let account = self.keystore.account().await.ok_or_else(|| to_rpc_error("no Pimble Cloud account is signed in"))?;
        let me = crate::cloud::me(self.http(), &account.url, &account.session).await.map_err(to_rpc_error)?;
        let shares = crate::cloud::list_shares(self.http(), &account.url, &account.session).await.map_err(to_rpc_error)?;
        let manager = self.store_manager.read().await;
        let rows = shares
            .into_iter()
            .filter_map(|share| {
                let store_id = StoreId::parse(&share.store_id).ok()?;
                let root = share.scope_root();
                // Here: the store is open, and a replica of somebody else's
                // shares holds this one's root (a whole one all, unended).
                let here = manager.is_open(store_id) && {
                    let (roots, ended) = (manager.scope_roots(store_id), manager.ended_roots(store_id));
                    share.owned || (roots.is_empty() && ended.is_empty()) || root.is_some_and(|root| roots.contains(&root) && !ended.contains(&root))
                };
                Some(pimble_rpc::CloudShareRow {
                    store_id,
                    root,
                    relayed: share.tier == crate::cloud::TIER_RELAY,
                    name: share.name,
                    role: share.role,
                    owned: share.owned,
                    owner_name: share.owner_name,
                    my_name: share.my_name,
                    appears_as: share.appears_as,
                    here,
                })
            })
            .collect();
        let default_name = if me.name.is_empty() { me.email.split('@').next().unwrap_or_default().to_string() } else { me.name };
        Ok(CloudListSharesResponse { display_name: me.display_name, default_name, shares: rows })
    }

    pub(super) async fn handle_cloud_set_share_name(&self, ext: &Extensions, request: CloudSetShareNameRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "cloudSetShareName")?;
        let account = self.keystore.account().await.ok_or_else(|| to_rpc_error("no Pimble Cloud account is signed in"))?;
        crate::cloud::put_share_name(self.http(), &account.url, &account.session, &request.store_id.to_string(), request.root.as_ref(), request.name.trim())
            .await
            .map_err(to_rpc_error)?;
        if self.store_manager.read().await.is_open(request.store_id) {
            crate::people::refresh(self, request.store_id).await;
        }
        Ok(EmptyResponse {})
    }

    pub(super) async fn handle_vault_set_doc_keys(&self, ext: &Extensions, request: VaultSetDocKeysRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Write)?;
        self.require_readable(ext, request.store_id).await?;
        debug!("Vault set keys for store {} doc {:?} (dek {})", request.store_id, request.doc_id, request.keys.dek_id);

        let mut manager = self.store_manager.write().await;
        self.require_vault_doc_in_scope(&manager, &principal, request.store_id, &request.doc_id, Access::Write)?;

        // Wraps of the same data key are merged by the scope key that wraps
        // (the owner's devices add the store key's wrap to a document a
        // recipient created, and a share's wrap to every document entering
        // it); a different data key is a rotation and replaces the record.
        let doc_id = request.doc_id.as_str();
        let held = manager
            .vault_doc_keys(request.store_id, &doc_id)
            .map_err(to_rpc_error)?
            .and_then(|record| serde_json::from_str::<VaultDocKeys>(&record.json).ok());
        let mut keys = request.keys;
        if let Some(held) = held.filter(|held| held.dek_id == keys.dek_id) {
            for wrap in held.wraps {
                if !keys.wraps.iter().any(|w| w.scope_key_id == wrap.scope_key_id) {
                    keys.wraps.push(wrap);
                }
            }
        }
        let json = serde_json::to_string(&keys).map_err(to_rpc_error)?;
        manager.vault_set_doc_keys(request.store_id, &doc_id, json).await.map_err(to_rpc_error)?;

        Ok(EmptyResponse {})
    }

    pub(super) async fn handle_set_scope(&self, ext: &Extensions, request: SetScopeRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        authorize_owner(&principal_of(ext), request.store_id, "setScope")?;
        debug!("Set scope {} of store {}: {} document(s), remove: {}", request.scope.root, request.store_id, request.scope.doc_ids.len(), request.remove);

        let mut manager = self.store_manager.write().await;
        match manager.store_kind(request.store_id) {
            Some(StoreKind::Vault) => {}
            // A plain store's scopes are read off its own tree; there is
            // nothing to publish, and accepting a set would be keeping a
            // copy of the tree beside the tree.
            Some(StoreKind::Plain) => return Ok(EmptyResponse {}),
            None => return Err(to_rpc_error(StoreError::NotOpen(request.store_id))),
        }
        let docs = (!request.remove).then_some(request.scope.doc_ids);
        manager.vault_set_scope(request.store_id, request.scope.root, docs).await.map_err(to_rpc_error)?;
        // Which of them are discussions (docs/DISCUSSIONS_CONTRACT.md
        // section 7): what a commenter may write.
        if !request.discussions.is_empty() {
            manager.vault_add_discussions(request.store_id, request.discussions).await.map_err(to_rpc_error)?;
        }

        Ok(EmptyResponse {})
    }

    pub(super) async fn handle_add_scope_blobs(&self, ext: &Extensions, request: AddScopeBlobsRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        authorize_owner(&principal_of(ext), request.store_id, "addScopeBlobs")?;
        let mut manager = self.store_manager.write().await;
        match manager.store_kind(request.store_id) {
            Some(StoreKind::Vault) => {}
            // A plain store judges a picture by the documents that name it.
            Some(StoreKind::Plain) => return Ok(EmptyResponse {}),
            None => return Err(to_rpc_error(StoreError::NotOpen(request.store_id))),
        }
        if manager.vault_add_scope_blobs(request.store_id, request.root, request.blob_ids).await.map_err(to_rpc_error)? {
            debug!("Scope {} of store {}: pictures added", request.root, request.store_id);
        }
        Ok(EmptyResponse {})
    }

    pub(super) async fn handle_get_scopes(&self, ext: &Extensions, request: GetScopesRequest) -> Result<GetScopesResponse, ErrorObjectOwned> {
        authorize_owner(&principal_of(ext), request.store_id, "getScopes")?;

        let manager = self.store_manager.read().await;
        let mut scopes: Vec<Scope> = match manager.store_kind(request.store_id) {
            Some(StoreKind::Vault) => manager
                .vault_scopes(request.store_id)
                .map_err(to_rpc_error)?
                .into_iter()
                .map(|(root, doc_ids)| Scope { root, doc_ids })
                .collect(),
            // A plain store's shares are the nodes that carry a share
            // marker, and each one's scope is what a member scoped to it
            // reaches: computed here, stored nowhere.
            Some(StoreKind::Plain) => {
                let tree = manager.tree(request.store_id).map_err(to_rpc_error)?;
                tree.list_node_ids()
                    .into_iter()
                    .filter(|id| tree.get_node_info(*id).is_ok_and(|info| info.custom.contains_key(pimble_core::custom_keys::SHARE)))
                    .map(|root| Scope { root, doc_ids: plain_scope(tree, &[root]).into_iter().collect() })
                    .collect()
            }
            None => return Err(to_rpc_error(StoreError::NotOpen(request.store_id))),
        };
        // Deterministic, so two reads of an unchanged store compare equal.
        scopes.sort_by_key(|scope| scope.root.to_string());
        for scope in &mut scopes {
            scope.doc_ids.sort_by_key(|id| id.to_string());
        }

        Ok(GetScopesResponse { scopes })
    }

    pub(super) async fn handle_cloud_share_node(&self, ext: &Extensions, request: CloudShareNodeRequest) -> Result<CloudShareInfoResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "cloudShareNode")?;
        self.share_node(request).await
    }

    pub(super) async fn handle_cloud_share_info(&self, ext: &Extensions, request: CloudShareRef) -> Result<CloudShareInfoResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "cloudShareInfo")?;
        self.share_info(request).await
    }

    pub(super) async fn handle_cloud_share_invite(&self, ext: &Extensions, request: CloudShareInviteRequest) -> Result<CloudShareInfoResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "cloudShareInvite")?;
        self.share_invite(request).await
    }

    pub(super) async fn handle_cloud_share_remove_member(&self, ext: &Extensions, request: CloudShareRemoveMemberRequest) -> Result<CloudShareInfoResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "cloudShareRemoveMember")?;
        self.share_remove_member(request).await
    }

    pub(super) async fn handle_cloud_stop_sharing(&self, ext: &Extensions, request: CloudShareRef) -> Result<EmptyResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "cloudStopSharing")?;
        self.stop_sharing(request).await
    }
}
