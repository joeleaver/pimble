//! The RPC API (`pimble_rpc::PimbleApiServer`) on [`RpcHandler`]. A trait
//! implementation cannot be split across files, so each method here hands
//! its request to `handle_<method>`, written in the module that does that
//! work: `stores` (store lifecycle), `nodes` (reads), `entries` and `match_nodes` (reads
//! of the structure index), `tree_edits` and
//! `moves` (structure), `edits` (`applyEdit`, `syncNodes`), `vault` and
//! `shares` (encrypted stores and sharing), `cloud` and `account` (the
//! Pimble Cloud account), `replicas` and `mounts`, `search`, `presence`,
//! `subscriptions`, `notifications`, `blobs`, `diagnostics`, `who_can_open`
//! and `app` (agents, hand-over, app links).

use http::Extensions;
use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::{NodeId, StoreId};
use pimble_rpc::dispatch::{async_trait, PendingSubscriptionSink, SubscriptionResult};
use pimble_rpc::{
    AddRemoteStoreRequest, AddScopeBlobsRequest, AllEntriesRequest, EntriesResponse, GetEntriesRequest, ListEntriesRequest, MatchNodesRequest, MatchNodesResponse, AgentInfo, AppLinkTakenRequest, ApplyEditRequest,
    ApplyEditResponse, BacklinksRequest, BacklinksResponse, CloseStoreRequest, CloudAddHostedStoreRequest,
    CloudHostStoreRequest, CloudHostStoreResponse, CloudListHostedStoresResponse, CloudListSharesResponse,
    CloudPeopleRequest, CloudPersonalSyncRequest, CloudPersonalSyncResponse, CloudRelayStoreRequest,
    CloudRelayStoreResponse, CloudSetDisplayNameRequest, CloudSetShareNameRequest, CloudShareInfoResponse,
    CloudShareInviteRequest, CloudShareNodeRequest, CloudShareRef, CloudShareRemoveMemberRequest,
    CloudSignInRequest, CloudStatusResponse, CloudStopRelayingRequest, CreateAgentRequest,
    CreateAgentResponse, CreateAttachmentRequest, CreateMountRequest, CreateMountResponse, CreateNodeRequest,
    CreateNodeResponse, CreateStoreRequest, CreateStoreResponse, DeleteNodeRequest, DeleteVaultStoreRequest,
    EmptyResponse, GetBlobRequest, GetBlobResponse, GetChildrenRequest, GetChildrenResponse,
    GetMountStateRequest, GetMountStateResponse, GetNodeRequest, GetNodeResponse, GetNodesRequest,
    GetNodesResponse, GetPresenceResponse, GetScopesRequest, GetScopesResponse, GetStoreSyncRequest,
    GetStoreSyncResponse, HaveBlobsRequest, HaveBlobsResponse, ListAgentsResponse, ListAttachmentsRequest,
    ListAttachmentsResponse, ListDeletedRequest, ListDeletedResponse, ListDiscussionsRequest,
    ListDiscussionsResponse, ListRemoteStoresRequest, ListStoresResponse, MoveNodeRequest, MoveNodeResponse,
    MoveNodesRequest, MoveNodesResponse, OpenInAppRequest, OpenInAppResponse, OpenStoreRequest,
    OpenStoreResponse, PimbleApiServer, PublishPresenceRequest, PutBlobRequest, PutBlobResponse,
    RebuildIndexRequest, RebuildIndexResponse, RemoveAgentRequest, RemoveReplicaRequest, ResolveLinkRequest, SaveStoreRequest, SaveStoreResponse,
    ResolveLinkResponse, SearchRequest, SearchResponse, SetScopeRequest, SetStoreSyncRequest, StorePeople,
    StoreSubscribeOptions, SyncNodesRequest, SyncNodesResponse, TransplantNodeRequest,
    TransplantNodeResponse, TreeEditResponse, UndeleteNodeRequest, UpdateAgentRequest, VaultAppendRequest, VaultAppendResponse,
    VaultFetchRequest, VaultFetchResponse, VaultListDocsRequest, VaultListDocsResponse, VaultReportRequest,
    VaultReportsRequest, VaultReportsResponse, VaultSetDocKeysRequest, VaultSnapshotRequest, WhoAmIResponse,
    WhoCanOpenRequest, WhoCanOpenResponse,
};

use super::RpcHandler;

// The trait is `?Send` in a browser's worker (pimble-rpc's dispatch).
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl PimbleApiServer for RpcHandler {
    // ── Vault (encrypted store) API, docs/CRYPTO_CONTRACT.md ─────────────

    async fn vault_append(&self, ext: &Extensions, request: VaultAppendRequest) -> Result<VaultAppendResponse, ErrorObjectOwned> {
        self.handle_vault_append(ext, request).await
    }

    async fn vault_fetch(&self, ext: &Extensions, request: VaultFetchRequest) -> Result<VaultFetchResponse, ErrorObjectOwned> {
        self.handle_vault_fetch(ext, request).await
    }

    async fn vault_snapshot(&self, ext: &Extensions, request: VaultSnapshotRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_vault_snapshot(ext, request).await
    }

    async fn vault_list_docs(&self, ext: &Extensions, request: VaultListDocsRequest) -> Result<VaultListDocsResponse, ErrorObjectOwned> {
        self.handle_vault_list_docs(ext, request).await
    }

    async fn vault_report(&self, ext: &Extensions, request: VaultReportRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_vault_report(ext, request).await
    }

    async fn vault_reports(&self, ext: &Extensions, request: VaultReportsRequest) -> Result<VaultReportsResponse, ErrorObjectOwned> {
        self.handle_vault_reports(ext, request).await
    }

    // ── Cloud (Pimble Cloud account) API, docs/CRYPTO_CONTRACT.md ────────

    async fn cloud_sign_in(&self, ext: &Extensions, request: CloudSignInRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_cloud_sign_in(ext, request).await
    }

    async fn cloud_sign_out(&self, ext: &Extensions) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_cloud_sign_out(ext).await
    }

    async fn list_agents(&self, ext: &Extensions) -> Result<ListAgentsResponse, ErrorObjectOwned> {
        self.handle_list_agents(ext).await
    }

    async fn create_agent(&self, ext: &Extensions, request: CreateAgentRequest) -> Result<CreateAgentResponse, ErrorObjectOwned> {
        self.handle_create_agent(ext, request).await
    }

    async fn update_agent(&self, ext: &Extensions, request: UpdateAgentRequest) -> Result<AgentInfo, ErrorObjectOwned> {
        self.handle_update_agent(ext, request).await
    }

    async fn remove_agent(&self, ext: &Extensions, request: RemoveAgentRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_remove_agent(ext, request).await
    }

    async fn server_info(&self) -> Result<pimble_rpc::types::ServerInfoResponse, ErrorObjectOwned> {
        self.handle_server_info().await
    }

    async fn hand_over(&self, ext: &Extensions) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_hand_over(ext).await
    }

    async fn set_diagnostics(&self, ext: &Extensions, request: pimble_rpc::SetDiagnosticsRequest) -> Result<pimble_rpc::SetDiagnosticsResponse, ErrorObjectOwned> {
        self.handle_set_diagnostics(ext, request).await
    }

    async fn send_diagnostics(&self, ext: &Extensions, request: pimble_rpc::SendDiagnosticsRequest) -> Result<pimble_rpc::SendDiagnosticsResponse, ErrorObjectOwned> {
        self.handle_send_diagnostics(ext, request).await
    }

    async fn cloud_status(&self, ext: &Extensions) -> Result<CloudStatusResponse, ErrorObjectOwned> {
        self.handle_cloud_status(ext).await
    }

    async fn subscribe_cloud_connection(&self, pending: PendingSubscriptionSink, ext: &Extensions) -> SubscriptionResult {
        self.handle_subscribe_cloud_connection(pending, ext).await
    }

    async fn list_notices(&self, ext: &Extensions) -> Result<pimble_rpc::ListNoticesResponse, ErrorObjectOwned> {
        self.handle_list_notices(ext).await
    }

    async fn acknowledge_notices(&self, ext: &Extensions, request: pimble_rpc::AcknowledgeNoticesRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_acknowledge_notices(ext, request).await
    }

    async fn set_notifications(&self, ext: &Extensions, request: pimble_rpc::SetNotificationsRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_set_notifications(ext, request).await
    }

    async fn watch_node(&self, ext: &Extensions, request: pimble_rpc::WatchNodeRequest) -> Result<pimble_rpc::ListWatchesResponse, ErrorObjectOwned> {
        self.handle_watch_node(ext, request).await
    }

    async fn unwatch_node(&self, ext: &Extensions, request: pimble_rpc::UnwatchNodeRequest) -> Result<pimble_rpc::ListWatchesResponse, ErrorObjectOwned> {
        self.handle_unwatch_node(ext, request).await
    }

    async fn list_watches(&self, ext: &Extensions) -> Result<pimble_rpc::ListWatchesResponse, ErrorObjectOwned> {
        self.handle_list_watches(ext).await
    }

    async fn subscribe_writes(&self, pending: PendingSubscriptionSink, ext: &Extensions) -> SubscriptionResult {
        self.handle_subscribe_writes(pending, ext).await
    }

    async fn set_write_interest(&self, ext: &Extensions, request: pimble_rpc::SetWriteInterestRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_set_write_interest(ext, request).await
    }

    async fn register_push(&self, ext: &Extensions, request: pimble_rpc::RegisterPushRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_register_push(ext, request).await
    }

    async fn unregister_push(&self, ext: &Extensions, request: pimble_rpc::UnregisterPushRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_unregister_push(ext, request).await
    }

    async fn subscribe_notices(&self, pending: PendingSubscriptionSink, ext: &Extensions) -> SubscriptionResult {
        self.handle_subscribe_notices(pending, ext).await
    }

    async fn open_in_app(&self, ext: &Extensions, request: OpenInAppRequest) -> Result<OpenInAppResponse, ErrorObjectOwned> {
        self.handle_open_in_app(ext, request).await
    }

    async fn app_link_taken(&self, ext: &Extensions, request: AppLinkTakenRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_app_link_taken(ext, request).await
    }

    async fn subscribe_app_links(&self, pending: PendingSubscriptionSink, ext: &Extensions) -> SubscriptionResult {
        self.handle_subscribe_app_links(pending, ext).await
    }

    async fn cloud_host_store(&self, ext: &Extensions, request: CloudHostStoreRequest) -> Result<CloudHostStoreResponse, ErrorObjectOwned> {
        self.handle_cloud_host_store(ext, request).await
    }

    async fn cloud_relay_store(&self, ext: &Extensions, request: CloudRelayStoreRequest) -> Result<CloudRelayStoreResponse, ErrorObjectOwned> {
        self.handle_cloud_relay_store(ext, request).await
    }

    async fn cloud_stop_relaying(&self, ext: &Extensions, request: CloudStopRelayingRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_cloud_stop_relaying(ext, request).await
    }

    async fn cloud_list_hosted_stores(&self, ext: &Extensions) -> Result<CloudListHostedStoresResponse, ErrorObjectOwned> {
        self.handle_cloud_list_hosted_stores(ext).await
    }

    async fn cloud_list_shares(&self, ext: &Extensions) -> Result<CloudListSharesResponse, ErrorObjectOwned> {
        self.handle_cloud_list_shares(ext).await
    }

    async fn cloud_set_display_name(&self, ext: &Extensions, request: CloudSetDisplayNameRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_cloud_set_display_name(ext, request).await
    }

    async fn cloud_set_share_name(&self, ext: &Extensions, request: CloudSetShareNameRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_cloud_set_share_name(ext, request).await
    }

    async fn cloud_people(&self, ext: &Extensions, request: CloudPeopleRequest) -> Result<StorePeople, ErrorObjectOwned> {
        self.handle_cloud_people(ext, request).await
    }

    async fn who_can_open(&self, ext: &Extensions, request: WhoCanOpenRequest) -> Result<WhoCanOpenResponse, ErrorObjectOwned> {
        self.handle_who_can_open(ext, request).await
    }

    async fn cloud_add_hosted_store(&self, ext: &Extensions, request: CloudAddHostedStoreRequest) -> Result<OpenStoreResponse, ErrorObjectOwned> {
        self.handle_cloud_add_hosted_store(ext, request).await
    }

    async fn delete_vault_store(&self, ext: &Extensions, request: DeleteVaultStoreRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_delete_vault_store(ext, request).await
    }

    // ── Sharing on node documents, docs/NODE_DOCUMENT_CONTRACT.md section 5 ──

    async fn vault_set_doc_keys(&self, ext: &Extensions, request: VaultSetDocKeysRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_vault_set_doc_keys(ext, request).await
    }

    async fn set_scope(&self, ext: &Extensions, request: SetScopeRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_set_scope(ext, request).await
    }

    async fn add_scope_blobs(&self, ext: &Extensions, request: AddScopeBlobsRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_add_scope_blobs(ext, request).await
    }

    async fn get_scopes(&self, ext: &Extensions, request: GetScopesRequest) -> Result<GetScopesResponse, ErrorObjectOwned> {
        self.handle_get_scopes(ext, request).await
    }

    async fn cloud_share_node(&self, ext: &Extensions, request: CloudShareNodeRequest) -> Result<CloudShareInfoResponse, ErrorObjectOwned> {
        self.handle_cloud_share_node(ext, request).await
    }

    async fn cloud_share_info(&self, ext: &Extensions, request: CloudShareRef) -> Result<CloudShareInfoResponse, ErrorObjectOwned> {
        self.handle_cloud_share_info(ext, request).await
    }

    async fn cloud_share_invite(&self, ext: &Extensions, request: CloudShareInviteRequest) -> Result<CloudShareInfoResponse, ErrorObjectOwned> {
        self.handle_cloud_share_invite(ext, request).await
    }

    async fn cloud_share_remove_member(&self, ext: &Extensions, request: CloudShareRemoveMemberRequest) -> Result<CloudShareInfoResponse, ErrorObjectOwned> {
        self.handle_cloud_share_remove_member(ext, request).await
    }

    async fn cloud_stop_sharing(&self, ext: &Extensions, request: CloudShareRef) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_cloud_stop_sharing(ext, request).await
    }

    // The account page (`handler/account.rs`).

    async fn cloud_change_password(&self, ext: &Extensions, request: pimble_rpc::CloudChangePasswordRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_cloud_change_password(ext, request).await
    }

    async fn cloud_new_recovery_code(&self, ext: &Extensions, request: pimble_rpc::CloudNewRecoveryCodeRequest) -> Result<pimble_rpc::CloudNewRecoveryCodeResponse, ErrorObjectOwned> {
        self.handle_cloud_new_recovery_code(ext, request).await
    }

    async fn cloud_store_members(&self, ext: &Extensions, request: pimble_rpc::CloudStoreRef) -> Result<pimble_rpc::CloudStoreMembersResponse, ErrorObjectOwned> {
        self.handle_cloud_store_members(ext, request).await
    }

    async fn cloud_store_set_member(&self, ext: &Extensions, request: pimble_rpc::CloudStoreSetMemberRequest) -> Result<pimble_rpc::CloudStoreMembersResponse, ErrorObjectOwned> {
        self.handle_cloud_store_set_member(ext, request).await
    }

    async fn cloud_store_remove_member(&self, ext: &Extensions, request: pimble_rpc::CloudStoreRemoveMemberRequest) -> Result<pimble_rpc::CloudStoreMembersResponse, ErrorObjectOwned> {
        self.handle_cloud_store_remove_member(ext, request).await
    }

    async fn create_store(
        &self,
        ext: &Extensions,
        request: CreateStoreRequest,
    ) -> Result<CreateStoreResponse, ErrorObjectOwned> {
        self.handle_create_store(ext, request).await
    }

    async fn open_store(
        &self,
        ext: &Extensions,
        request: OpenStoreRequest,
    ) -> Result<OpenStoreResponse, ErrorObjectOwned> {
        self.handle_open_store(ext, request).await
    }

    async fn close_store(
        &self,
        ext: &Extensions,
        request: CloseStoreRequest,
    ) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_close_store(ext, request).await
    }

    async fn save_store(
        &self,
        ext: &Extensions,
        request: SaveStoreRequest,
    ) -> Result<SaveStoreResponse, ErrorObjectOwned> {
        self.handle_save_store(ext, request).await
    }

    async fn list_stores(&self, ext: &Extensions) -> Result<ListStoresResponse, ErrorObjectOwned> {
        self.handle_list_stores(ext).await
    }

    async fn get_node(
        &self,
        ext: &Extensions,
        request: GetNodeRequest,
    ) -> Result<GetNodeResponse, ErrorObjectOwned> {
        self.handle_get_node(ext, request).await
    }

    async fn get_nodes(
        &self,
        ext: &Extensions,
        request: GetNodesRequest,
    ) -> Result<GetNodesResponse, ErrorObjectOwned> {
        self.handle_get_nodes(ext, request).await
    }

    async fn create_node(
        &self,
        ext: &Extensions,
        request: CreateNodeRequest,
    ) -> Result<CreateNodeResponse, ErrorObjectOwned> {
        self.handle_create_node(ext, request).await
    }

    async fn create_attachment(
        &self,
        ext: &Extensions,
        request: CreateAttachmentRequest,
    ) -> Result<CreateNodeResponse, ErrorObjectOwned> {
        self.handle_create_attachment(ext, request).await
    }

    async fn list_discussions(
        &self,
        ext: &Extensions,
        request: ListDiscussionsRequest,
    ) -> Result<ListDiscussionsResponse, ErrorObjectOwned> {
        self.handle_list_discussions(ext, request).await
    }

    async fn cloud_personal_sync(&self, ext: &Extensions, request: CloudPersonalSyncRequest) -> Result<CloudPersonalSyncResponse, ErrorObjectOwned> {
        self.handle_cloud_personal_sync(ext, request).await
    }

    async fn who_am_i(&self, ext: &Extensions) -> Result<WhoAmIResponse, ErrorObjectOwned> {
        self.handle_who_am_i(ext).await
    }

    async fn list_attachments(
        &self,
        ext: &Extensions,
        request: ListAttachmentsRequest,
    ) -> Result<ListAttachmentsResponse, ErrorObjectOwned> {
        self.handle_list_attachments(ext, request).await
    }

    async fn delete_node(
        &self,
        ext: &Extensions,
        request: DeleteNodeRequest,
    ) -> Result<TreeEditResponse, ErrorObjectOwned> {
        self.handle_delete_node(ext, request).await
    }

    async fn undelete_node(
        &self,
        ext: &Extensions,
        request: UndeleteNodeRequest,
    ) -> Result<TreeEditResponse, ErrorObjectOwned> {
        self.handle_undelete_node(ext, request).await
    }

    async fn move_node(
        &self,
        ext: &Extensions,
        request: MoveNodeRequest,
    ) -> Result<MoveNodeResponse, ErrorObjectOwned> {
        self.handle_move_node(ext, request).await
    }

    async fn move_nodes(
        &self,
        ext: &Extensions,
        request: MoveNodesRequest,
    ) -> Result<MoveNodesResponse, ErrorObjectOwned> {
        self.handle_move_nodes(ext, request).await
    }

    async fn transplant_node(
        &self,
        ext: &Extensions,
        request: TransplantNodeRequest,
    ) -> Result<TransplantNodeResponse, ErrorObjectOwned> {
        self.handle_transplant_node(ext, request).await
    }

    async fn resolve_link(
        &self,
        ext: &Extensions,
        request: ResolveLinkRequest,
    ) -> Result<ResolveLinkResponse, ErrorObjectOwned> {
        self.handle_resolve_link(ext, request).await
    }

    async fn list_deleted(
        &self,
        ext: &Extensions,
        request: ListDeletedRequest,
    ) -> Result<ListDeletedResponse, ErrorObjectOwned> {
        self.handle_list_deleted(ext, request).await
    }

    async fn get_children(
        &self,
        ext: &Extensions,
        request: GetChildrenRequest,
    ) -> Result<GetChildrenResponse, ErrorObjectOwned> {
        self.handle_get_children(ext, request).await
    }

    async fn list_entries(&self, ext: &Extensions, request: ListEntriesRequest) -> Result<EntriesResponse, ErrorObjectOwned> {
        self.handle_list_entries(ext, request).await
    }

    async fn get_entries(&self, ext: &Extensions, request: GetEntriesRequest) -> Result<EntriesResponse, ErrorObjectOwned> {
        self.handle_get_entries(ext, request).await
    }

    async fn all_entries(&self, ext: &Extensions, request: AllEntriesRequest) -> Result<EntriesResponse, ErrorObjectOwned> {
        self.handle_all_entries(ext, request).await
    }

    async fn match_nodes(&self, ext: &Extensions, request: MatchNodesRequest) -> Result<MatchNodesResponse, ErrorObjectOwned> {
        self.handle_match_nodes(ext, request).await
    }

    async fn create_mount(
        &self,
        ext: &Extensions,
        request: CreateMountRequest,
    ) -> Result<CreateMountResponse, ErrorObjectOwned> {
        self.handle_create_mount(ext, request).await
    }

    // ── Replica sync (docs/SYNC_CONTRACT.md) ─────────────────────────

    async fn add_remote_store(
        &self,
        ext: &Extensions,
        request: AddRemoteStoreRequest,
    ) -> Result<OpenStoreResponse, ErrorObjectOwned> {
        self.handle_add_remote_store(ext, request).await
    }

    async fn set_store_sync(
        &self,
        ext: &Extensions,
        request: SetStoreSyncRequest,
    ) -> Result<GetStoreSyncResponse, ErrorObjectOwned> {
        self.handle_set_store_sync(ext, request).await
    }

    async fn get_store_sync(
        &self,
        ext: &Extensions,
        request: GetStoreSyncRequest,
    ) -> Result<GetStoreSyncResponse, ErrorObjectOwned> {
        self.handle_get_store_sync(ext, request).await
    }

    async fn list_remote_stores(
        &self,
        ext: &Extensions,
        request: ListRemoteStoresRequest,
    ) -> Result<ListStoresResponse, ErrorObjectOwned> {
        self.handle_list_remote_stores(ext, request).await
    }

    async fn remove_replica(
        &self,
        ext: &Extensions,
        request: RemoveReplicaRequest,
    ) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_remove_replica(ext, request).await
    }

    async fn get_mount_state(
        &self,
        ext: &Extensions,
        request: GetMountStateRequest,
    ) -> Result<GetMountStateResponse, ErrorObjectOwned> {
        self.handle_get_mount_state(ext, request).await
    }

    async fn sync_nodes(&self, ext: &Extensions, request: SyncNodesRequest) -> Result<SyncNodesResponse, ErrorObjectOwned> {
        self.handle_sync_nodes(ext, request).await
    }

    async fn apply_edit(
        &self,
        ext: &Extensions,
        request: ApplyEditRequest,
    ) -> Result<ApplyEditResponse, ErrorObjectOwned> {
        self.handle_apply_edit(ext, request).await
    }

    async fn put_blob(
        &self,
        ext: &Extensions,
        request: PutBlobRequest,
    ) -> Result<PutBlobResponse, ErrorObjectOwned> {
        self.handle_put_blob(ext, request).await
    }

    async fn get_blob(
        &self,
        ext: &Extensions,
        request: GetBlobRequest,
    ) -> Result<GetBlobResponse, ErrorObjectOwned> {
        self.handle_get_blob(ext, request).await
    }

    async fn have_blobs(
        &self,
        ext: &Extensions,
        request: HaveBlobsRequest,
    ) -> Result<HaveBlobsResponse, ErrorObjectOwned> {
        self.handle_have_blobs(ext, request).await
    }

    async fn publish_presence(&self, ext: &Extensions, request: PublishPresenceRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        self.handle_publish_presence(ext, request).await
    }

    async fn get_presence(&self, ext: &Extensions, store_id: StoreId) -> Result<GetPresenceResponse, ErrorObjectOwned> {
        self.handle_get_presence(ext, store_id).await
    }

    async fn subscribe_presence(&self, pending: PendingSubscriptionSink, ext: &Extensions, store_id: StoreId, client_id: String) -> SubscriptionResult {
        self.handle_subscribe_presence(pending, ext, store_id, client_id).await
    }

    async fn subscribe_store_changes(
        &self,
        pending: PendingSubscriptionSink,
        ext: &Extensions,
        store_id: StoreId,
        options: Option<StoreSubscribeOptions>,
    ) -> SubscriptionResult {
        self.handle_subscribe_store_changes(pending, ext, store_id, options).await
    }

    async fn subscribe_node_changes(
        &self,
        pending: PendingSubscriptionSink,
        ext: &Extensions,
        store_id: StoreId,
        node_id: NodeId,
    ) -> SubscriptionResult {
        self.handle_subscribe_node_changes(pending, ext, store_id, node_id).await
    }

    async fn search(
        &self,
        ext: &Extensions,
        request: SearchRequest,
    ) -> Result<SearchResponse, ErrorObjectOwned> {
        self.handle_search(ext, request).await
    }

    async fn backlinks(
        &self,
        ext: &Extensions,
        request: BacklinksRequest,
    ) -> Result<BacklinksResponse, ErrorObjectOwned> {
        self.handle_backlinks(ext, request).await
    }

    async fn rebuild_index(
        &self,
        ext: &Extensions,
        request: RebuildIndexRequest,
    ) -> Result<RebuildIndexResponse, ErrorObjectOwned> {
        self.handle_rebuild_index(ext, request).await
    }
}
