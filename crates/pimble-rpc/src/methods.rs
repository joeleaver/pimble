//! RPC method definitions: the one list of Pimble's methods.
//!
//! `#[pimble_api]` (crates/pimble-rpc-macros) turns this trait into every
//! half of the API: jsonrpsee's `PimbleApiClient` (as `#[rpc(client)]`
//! always made it), the `PimbleApiServer` a server implements, `METHODS`
//! and the transport-free dispatch in [`crate::dispatch`]
//! (docs/ONE_CODEBASE_CONTRACT.md seam A). A method added here is a method
//! of the client, the server trait and the dispatch at once.

use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::{NodeId, StoreId};
use pimble_rpc_macros::pimble_api;

use crate::account::*;
use crate::app_links::*;
use crate::notices::*;
use crate::openers::*;
use crate::diagnostics::*;
use crate::types::*;

/// Pimble RPC API
///
/// This defines all available RPC methods for the Pimble server.
///
/// The method set, names and types are the same on every target; the
/// server half (`PimbleApiServer`) is `Send` natively and not in a
/// browser's worker. A subscription's `-> SubscriptionResult` is
/// `crate::dispatch::SubscriptionResult` in the server trait (the client's
/// subscription methods answer a `Subscription` whatever it says).
#[pimble_api(namespace = "pimble")]
pub trait PimbleApi {
    // ========================================================================
    // Store Operations
    // ========================================================================

    /// Create a new local store. `Service`-only (docs/CLOUD_CONTRACT.md "B:
    /// pimble-server" item 5): a user principal never calls this directly —
    /// the accounts service does, on its behalf.
    #[method(name = "createStore", with_extensions)]
    async fn create_store(&self, request: CreateStoreRequest) -> Result<CreateStoreResponse, ErrorObjectOwned>;

    /// Open an existing store. `Service`-only.
    #[method(name = "openStore", with_extensions)]
    async fn open_store(&self, request: OpenStoreRequest) -> Result<OpenStoreResponse, ErrorObjectOwned>;

    /// Close a store. `Service`-only.
    #[method(name = "closeStore", with_extensions)]
    async fn close_store(&self, request: CloseStoreRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// Write every edit of a store that is not on disk yet, now rather than
    /// at the next debounced flush, and say which nodes could not be
    /// (an import asks it last). What failed is tried again while the store
    /// is open. Write.
    #[method(name = "saveStore", with_extensions)]
    async fn save_store(&self, request: SaveStoreRequest) -> Result<SaveStoreResponse, ErrorObjectOwned>;

    /// List all open stores. A user principal sees only the stores it has a
    /// grant on.
    #[method(name = "listStores", with_extensions)]
    async fn list_stores(&self) -> Result<ListStoresResponse, ErrorObjectOwned>;

    // ========================================================================
    // Node Operations
    // ========================================================================

    /// Get a single node. Read.
    #[method(name = "getNode", with_extensions)]
    async fn get_node(&self, request: GetNodeRequest) -> Result<GetNodeResponse, ErrorObjectOwned>;

    /// Get multiple nodes. Read.
    #[method(name = "getNodes", with_extensions)]
    async fn get_nodes(&self, request: GetNodesRequest) -> Result<GetNodesResponse, ErrorObjectOwned>;

    /// Create a new node. Write.
    #[method(name = "createNode", with_extensions)]
    async fn create_node(&self, request: CreateNodeRequest) -> Result<CreateNodeResponse, ErrorObjectOwned>;

    /// Create an attachment of a node (a discussion on it,
    /// docs/DISCUSSIONS_CONTRACT.md section 1). Write, judged on the host.
    #[method(name = "createAttachment", with_extensions)]
    async fn create_attachment(&self, request: CreateAttachmentRequest) -> Result<CreateNodeResponse, ErrorObjectOwned>;

    /// Every discussion in a store the caller may read (View >
    /// "Discussions..."). Read.
    #[method(name = "listDiscussions", with_extensions)]
    async fn list_discussions(&self, request: ListDiscussionsRequest) -> Result<ListDiscussionsResponse, ErrorObjectOwned>;

    /// Merge this device's personal document with the account's hosted one,
    /// sealed (docs/DISCUSSIONS_CONTRACT.md section 8). `Service`-only.
    #[method(name = "cloudPersonalSync", with_extensions)]
    async fn cloud_personal_sync(&self, request: CloudPersonalSyncRequest) -> Result<CloudPersonalSyncResponse, ErrorObjectOwned>;

    /// Who the caller is (an agent's id and name). Any principal.
    #[method(name = "whoAmI", with_extensions)]
    async fn who_am_i(&self) -> Result<WhoAmIResponse, ErrorObjectOwned>;

    /// A node's live attachments. Read, judged on the host.
    #[method(name = "listAttachments", with_extensions)]
    async fn list_attachments(&self, request: ListAttachmentsRequest) -> Result<ListAttachmentsResponse, ErrorObjectOwned>;

    /// Delete a node and its subtree (tombstones,
    /// docs/NODE_DOCUMENT_CONTRACT.md section 2). Write.
    #[method(name = "deleteNode", with_extensions)]
    async fn delete_node(&self, request: DeleteNodeRequest) -> Result<TreeEditResponse, ErrorObjectOwned>;

    /// Bring a deleted node and what the same deletion took with it back,
    /// at the end of its parent's list. Write.
    #[method(name = "undeleteNode", with_extensions)]
    async fn undelete_node(&self, request: UndeleteNodeRequest) -> Result<TreeEditResponse, ErrorObjectOwned>;

    /// Move a node to a new parent. Write. A move that would take the node
    /// out of a share is a transplant (docs/MOVE_CONTRACT.md): a tombstone
    /// where it was, a new node where it lands; the answer names the id the
    /// node has now.
    #[method(name = "moveNode", with_extensions)]
    async fn move_node(&self, request: MoveNodeRequest) -> Result<MoveNodeResponse, ErrorObjectOwned>;

    /// Move a node into another store (docs/MOVE_CONTRACT.md "Between
    /// stores"): always a transplant. Write in both stores.
    #[method(name = "moveNodes", with_extensions)]
    async fn move_nodes(&self, request: MoveNodesRequest) -> Result<MoveNodesResponse, ErrorObjectOwned>;

    /// Move a node into another store (docs/MOVE_CONTRACT.md "Between
    /// stores"): always a transplant. Write in both stores.
    #[method(name = "transplantNode", with_extensions)]
    async fn transplant_node(&self, request: TransplantNodeRequest) -> Result<TransplantNodeResponse, ErrorObjectOwned>;

    /// What "Recently Deleted..." shows for a store: the top-most tombstones
    /// and the live nodes no list names. Read, judged like `getChildren`.
    #[method(name = "listDeleted", with_extensions)]
    async fn list_deleted(&self, request: ListDeletedRequest) -> Result<ListDeletedResponse, ErrorObjectOwned>;

    /// Where a link to a node leads now: the node, or through the `became`
    /// of the tombstones a transplant left, the node it became
    /// (docs/LINKS_CONTRACT.md "Following a link"). Read, judged at every hop.
    #[method(name = "resolveLink", with_extensions)]
    async fn resolve_link(&self, request: ResolveLinkRequest) -> Result<ResolveLinkResponse, ErrorObjectOwned>;

    /// Get children of a node. Read, and — when the node is a mount —
    /// also checked against the mount's source store.
    #[method(name = "getChildren", with_extensions)]
    async fn get_children(&self, request: GetChildrenRequest) -> Result<GetChildrenResponse, ErrorObjectOwned>;

    // Entries: nodes without their documents, from the structure index
    // (docs/STRUCTURE_INDEX_CONTRACT.md section 7). Each answer carries the
    // store's epoch and `as_of`, and each entry its judgement.

    /// A node's live children as entries, in stored order, through a mount
    /// to its source like `getChildren`. Read, judged like `getChildren`.
    #[method(name = "listEntries", with_extensions)]
    async fn list_entries(&self, request: ListEntriesRequest) -> Result<EntriesResponse, ErrorObjectOwned>;

    /// The named entries the caller may read; tombstones only with
    /// `include_deleted`. Read.
    #[method(name = "getEntries", with_extensions)]
    async fn get_entries(&self, request: GetEntriesRequest) -> Result<EntriesResponse, ErrorObjectOwned>;

    /// Every entry the caller may read, tombstones included. Read.
    #[method(name = "allEntries", with_extensions)]
    async fn all_entries(&self, request: AllEntriesRequest) -> Result<EntriesResponse, ErrorObjectOwned>;

    /// A query metanode's match, evaluated over the structure index
    /// (docs/STRUCTURE_INDEX_CONTRACT.md section 8): each named store over
    /// what the caller may read, one it may not read skipped. Read.
    #[method(name = "matchNodes", with_extensions)]
    async fn match_nodes(&self, request: MatchNodesRequest) -> Result<MatchNodesResponse, ErrorObjectOwned>;

    // ========================================================================
    // Mount Operations
    // ========================================================================

    /// Create a mount point node in a store. Write on the mounting store.
    #[method(name = "createMount", with_extensions)]
    async fn create_mount(&self, request: CreateMountRequest) -> Result<CreateMountResponse, ErrorObjectOwned>;

    /// Get the state of a mount point. Read.
    #[method(name = "getMountState", with_extensions)]
    async fn get_mount_state(&self, request: GetMountStateRequest) -> Result<GetMountStateResponse, ErrorObjectOwned>;

    // ========================================================================
    // Replica Sync Operations (docs/SYNC_CONTRACT.md)
    // ========================================================================

    /// Create a local replica of a store held by a remote Pimble server and
    /// link it. Answers once the first reconcile has finished (or timed out).
    /// `Service`-only: it reaches an arbitrary remote with this server's own
    /// saved credentials.
    #[method(name = "addRemoteStore", with_extensions)]
    async fn add_remote_store(&self, request: AddRemoteStoreRequest) -> Result<OpenStoreResponse, ErrorObjectOwned>;

    /// Link a local store to its twin on a remote server, or unlink it.
    /// `Service`-only (same reason as `addRemoteStore`).
    #[method(name = "setStoreSync", with_extensions)]
    async fn set_store_sync(&self, request: SetStoreSyncRequest) -> Result<GetStoreSyncResponse, ErrorObjectOwned>;

    /// A store's sync link and the link's current state. Read.
    #[method(name = "getStoreSync", with_extensions)]
    async fn get_store_sync(&self, request: GetStoreSyncRequest) -> Result<GetStoreSyncResponse, ErrorObjectOwned>;

    /// The stores a remote Pimble server has open, fetched by this server
    /// (which holds the saved credentials), so a client never connects to a
    /// remote itself. `Service`-only, for the same reason as
    /// `addRemoteStore`: it spends this server's own saved credentials
    /// against a remote the caller names, not a store this server holds.
    #[method(name = "listRemoteStores", with_extensions)]
    async fn list_remote_stores(&self, request: ListRemoteStoresRequest) -> Result<ListStoresResponse, ErrorObjectOwned>;

    /// Stop a replica's sync link, close it and delete its directory.
    /// `Service`-only.
    #[method(name = "removeReplica", with_extensions)]
    async fn remove_replica(&self, request: RemoveReplicaRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    // ── Vault (encrypted store) API, docs/CRYPTO_CONTRACT.md ────────────

    /// Append an encrypted update to a vault document (editor).
    #[method(name = "vaultAppend", with_extensions)]
    async fn vault_append(&self, request: VaultAppendRequest) -> Result<VaultAppendResponse, ErrorObjectOwned>;

    /// Fetch a vault document's snapshot and updates after a sequence number (reader).
    #[method(name = "vaultFetch", with_extensions)]
    async fn vault_fetch(&self, request: VaultFetchRequest) -> Result<VaultFetchResponse, ErrorObjectOwned>;

    /// Store a snapshot covering updates up to a sequence number (editor).
    #[method(name = "vaultSnapshot", with_extensions)]
    async fn vault_snapshot(&self, request: VaultSnapshotRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// List a vault store's documents with their heads (reader).
    #[method(name = "vaultListDocs", with_extensions)]
    async fn vault_list_docs(&self, request: VaultListDocsRequest) -> Result<VaultListDocsResponse, ErrorObjectOwned>;

    /// Store a device's sealed state report of a vault document, replacing
    /// the one it sent before (docs/CONVERGENCE_CONTRACT.md section 1), and
    /// announce it to the store's subscribers that asked for reports
    /// (`VaultReported`). Reader: a reader's device needs what it lacks too.
    #[method(name = "vaultReport", with_extensions)]
    async fn vault_report(&self, request: VaultReportRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// Every device's latest state report of the named vault documents
    /// (docs/CONVERGENCE_CONTRACT.md section 2). Reader; a share's member is
    /// answered for the documents of their scope only.
    #[method(name = "vaultReports", with_extensions)]
    async fn vault_reports(&self, request: VaultReportsRequest) -> Result<VaultReportsResponse, ErrorObjectOwned>;

    // ========================================================================
    // Edit Operations (collaborative editing)
    // ========================================================================

    /// Merge a yrs update into a node's document, content or structure
    /// alike (docs/NODE_DOCUMENT_CONTRACT.md section 4), persist it, relay
    /// it to the store's other subscribers and derive the notifications
    /// from what it changed. An id the store does not hold yet gets a
    /// document. Write.
    #[method(name = "applyEdit", with_extensions)]
    async fn apply_edit(&self, request: ApplyEditRequest) -> Result<ApplyEditResponse, ErrorObjectOwned>;

    // ========================================================================
    // Pictures (docs/IMAGES_CONTRACT.md)
    // ========================================================================

    /// Store a picture for an image about to be inserted in a node's text,
    /// whole or in chunks (see [`PutBlobRequest`]). Write, judged as a write
    /// of that node; when the node is a mount, of the mount's source.
    #[method(name = "putBlob", with_extensions)]
    async fn put_blob(&self, request: PutBlobRequest) -> Result<PutBlobResponse, ErrorObjectOwned>;

    /// Read a picture, whole or in chunks (see [`GetBlobResponse`]). Read.
    #[method(name = "getBlob", with_extensions)]
    async fn get_blob(&self, request: GetBlobRequest) -> Result<GetBlobResponse, ErrorObjectOwned>;

    /// Which of these blobs the server lacks. Read.
    #[method(name = "haveBlobs", with_extensions)]
    async fn have_blobs(&self, request: HaveBlobsRequest) -> Result<HaveBlobsResponse, ErrorObjectOwned>;

    // ========================================================================
    // Sync Operations
    // ========================================================================

    /// Sync whole node documents, structure and content together
    /// (docs/NODE_DOCUMENT_CONTRACT.md section 4): a state vector per named
    /// document in, everything the server has beyond each out, plus (with
    /// `list_unknown`) the ids of every document the caller did not name.
    /// Stateless: the server keeps no per-client sync state. Read; the push
    /// direction is `applyEdit`, which is write.
    #[method(name = "syncNodes", with_extensions)]
    async fn sync_nodes(&self, request: SyncNodesRequest) -> Result<SyncNodesResponse, ErrorObjectOwned>;

    // ========================================================================
    // Subscription Operations
    // ========================================================================

    /// Subscribe to changes in a store's tree structure and metadata.
    /// Notifications are sent whenever nodes are created, deleted, moved, or
    /// have metadata updated. Read. `options` may be left out (every caller
    /// from before 2026-11-19 sends the store id alone, and an older server
    /// ignores it): see [`StoreSubscribeOptions`].
    #[subscription(name = "subscribeStoreChanges" => "storeChanged", unsubscribe = "unsubscribeStoreChanges", item = StoreChangedNotification, with_extensions)]
    async fn subscribe_store_changes(&self, store_id: StoreId, options: Option<StoreSubscribeOptions>) -> SubscriptionResult;

    /// Subscribe to changes in a specific node's content.
    /// Notifications are sent whenever the node's content document is
    /// modified. Read.
    #[subscription(name = "subscribeNodeChanges" => "nodeChanged", unsubscribe = "unsubscribeNodeChanges", item = NodeContentChangedNotification, with_extensions)]
    async fn subscribe_node_changes(&self, store_id: StoreId, node_id: NodeId) -> SubscriptionResult;

    // ========================================================================
    // Presence, docs/PRESENCE_CONTRACT.md
    // ========================================================================

    /// Say where a session is in a document: held in memory, never stored,
    /// and sent to everyone else subscribed who may read the document. Read.
    #[method(name = "publishPresence", with_extensions)]
    async fn publish_presence(&self, request: PublishPresenceRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// Every live session in the documents of `store_id` the caller may
    /// read: what someone arriving late sees at once. Read.
    #[method(name = "getPresence", with_extensions)]
    async fn get_presence(&self, store_id: StoreId) -> Result<GetPresenceResponse, ErrorObjectOwned>;

    /// Hear other sessions' frames in `store_id`. `client_id` names the
    /// subscriber's own: its frames are not sent back to it, and its
    /// sessions end when this subscription closes. Read.
    #[subscription(name = "subscribePresence" => "presenceChanged", unsubscribe = "unsubscribePresence", item = PresenceFrame, with_extensions)]
    async fn subscribe_presence(&self, store_id: StoreId, client_id: String) -> SubscriptionResult;

    // ========================================================================
    // Search Operations
    // ========================================================================

    /// Search across stores. Read: the stores actually searched are
    /// filtered to what the principal may read (an empty `request.stores`
    /// means "every store the principal may read", not literally every
    /// open store, for a user principal).
    #[method(name = "search", with_extensions)]
    async fn search(&self, request: SearchRequest) -> Result<SearchResponse, ErrorObjectOwned>;

    /// The live nodes of a store whose text links to one of its nodes (its
    /// content's `pimble:` links and its canvases' node cards; a table's
    /// link cells are "rows pointing here", not this), from the store's
    /// search index, filtered to what the principal may read
    /// (docs/PROPERTIES_CONTRACT.md section 5, "Links here"). Read.
    #[method(name = "backlinks", with_extensions)]
    async fn backlinks(&self, request: BacklinksRequest) -> Result<BacklinksResponse, ErrorObjectOwned>;

    /// Rebuild a store's search index from scratch: delete the on-disk
    /// index and re-index every node from the store's documents. Returns
    /// the number of nodes indexed. Write.
    #[method(name = "rebuildIndex", with_extensions)]
    async fn rebuild_index(&self, request: RebuildIndexRequest) -> Result<RebuildIndexResponse, ErrorObjectOwned>;

    // ========================================================================
    // Cloud (Pimble Cloud account) Operations, docs/CRYPTO_CONTRACT.md
    // ========================================================================
    //
    // `Service`-only: called by the desktop app on its own behalf, never by
    // a user principal.

    /// Sign in to a Pimble Cloud account and persist its unwrapped keys in
    /// this server's keystore. `Service`-only.
    #[method(name = "cloudSignIn", with_extensions)]
    async fn cloud_sign_in(&self, request: CloudSignInRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// Forget the signed-in account (the session and every unwrapped key).
    /// `Service`-only.
    #[method(name = "cloudSignOut", with_extensions)]
    async fn cloud_sign_out(&self) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// This device's AI agents (docs/AGENTS_CONTRACT.md), never their keys.
    /// `Service`-only, as are the three below.
    #[method(name = "listAgents", with_extensions)]
    async fn list_agents(&self) -> Result<ListAgentsResponse, ErrorObjectOwned>;

    /// A new agent with these grants; answers its key, shown this once.
    #[method(name = "createAgent", with_extensions)]
    async fn create_agent(&self, request: CreateAgentRequest) -> Result<CreateAgentResponse, ErrorObjectOwned>;

    /// Rename an agent or replace its grants.
    #[method(name = "updateAgent", with_extensions)]
    async fn update_agent(&self, request: UpdateAgentRequest) -> Result<AgentInfo, ErrorObjectOwned>;

    /// Remove an agent: its key stops working on its next call.
    #[method(name = "removeAgent", with_extensions)]
    async fn remove_agent(&self, request: RemoveAgentRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// The server's version, and whether it hands over to a newer one.
    #[method(name = "serverInfo")]
    async fn server_info(&self) -> Result<ServerInfoResponse, ErrorObjectOwned>;

    /// Write every document and stop, so a newer Pimble on this computer can
    /// start its own server on the port (docs/MCP_CONTRACT.md "Which server
    /// it talks to"). `Service`-only, and only on a server that says
    /// `hands_over`. Answers before it stops.
    #[method(name = "handOver", with_extensions)]
    async fn hand_over(&self) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// Whether diagnostics are on, and the install they are recorded under:
    /// what the browser's page tells its server at every connect and when
    /// the person changes it, with a clear it noted as owed; whether that
    /// clear has run. `Service`-only.
    #[method(name = "setDiagnostics", with_extensions)]
    async fn set_diagnostics(&self, request: SetDiagnosticsRequest) -> Result<SetDiagnosticsResponse, ErrorObjectOwned>;

    /// Help > "Send Diagnostics...": the client's logs, this server's own,
    /// the note and the stores, sent as one report; its code. `Service`-only.
    #[method(name = "sendDiagnostics", with_extensions)]
    async fn send_diagnostics(&self, request: SendDiagnosticsRequest) -> Result<SendDiagnosticsResponse, ErrorObjectOwned>;

    /// Whether an account is currently signed in, and as whom. `Service`-only.
    #[method(name = "cloudStatus", with_extensions)]
    async fn cloud_status(&self) -> Result<CloudStatusResponse, ErrorObjectOwned>;

    /// Hear [`CloudConnection`] whenever it changes, the first one at once:
    /// nothing while signed out (`cloudStatus` says that). `Service`-only.
    #[subscription(name = "subscribeCloudConnection" => "cloudConnectionChanged", unsubscribe = "unsubscribeCloudConnection", item = Option<CloudConnection>, with_extensions)]
    async fn subscribe_cloud_connection(&self) -> SubscriptionResult;

    /// A `pimble:` link this computer was asked to open (a click in a browser
    /// or a mail app starts `pimble <link>`): handed to one Pimble window
    /// listening through `subscribeAppLinks`, the one open longest.
    /// `delivered` is false when none is, and the caller opens a window of its
    /// own. With `confirm`, `delivered` waits for the window's
    /// `appLinkTaken`, and is false if none comes within
    /// `APP_LINK_CONFIRM_WAIT_MS`. `Service`-only.
    #[method(name = "openInApp", with_extensions)]
    async fn open_in_app(&self, request: OpenInAppRequest) -> Result<OpenInAppResponse, ErrorObjectOwned>;

    /// A window acted on a link `subscribeAppLinks` handed it with an `ack`
    /// (it came to the front and opened it): the `openInApp` waiting on it
    /// answers `delivered`. `Service`-only.
    #[method(name = "appLinkTaken", with_extensions)]
    async fn app_link_taken(&self, request: AppLinkTakenRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// The notices this device has received (docs/NOTIFICATIONS_CONTRACT.md
    /// section 5), and whether notifications are on. `Service`-only, as are
    /// the three below.
    #[method(name = "listNotices", with_extensions)]
    async fn list_notices(&self) -> Result<ListNoticesResponse, ErrorObjectOwned>;

    /// The person opened these notices: the accounts service may forget them.
    #[method(name = "acknowledgeNotices", with_extensions)]
    async fn acknowledge_notices(&self, request: AcknowledgeNoticesRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// Turn notifications on or off for the signed-in account.
    #[method(name = "setNotifications", with_extensions)]
    async fn set_notifications(&self, request: SetNotificationsRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// A browser subscribed to web push (wave 2): the subscription goes to
    /// the accounts service, and is taken back when the account signs out.
    #[method(name = "registerPush", with_extensions)]
    async fn register_push(&self, request: RegisterPushRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// A browser's push subscription ended.
    #[method(name = "unregisterPush", with_extensions)]
    async fn unregister_push(&self, request: UnregisterPushRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// Hear each notice as it arrives, opened.
    #[subscription(name = "subscribeNotices" => "noticeReceived", unsubscribe = "unsubscribeNotices", item = Notice, with_extensions)]
    async fn subscribe_notices(&self) -> SubscriptionResult;

    /// Watch a node, alone or with its subtree (docs/NOTIFICATIONS_CONTRACT.md
    /// section 3, wave 3): kept with the signed-in account, so every device of
    /// theirs watches it, and registered as opaque document ids. Answers the
    /// watches as they are now. `Service`-only, as are the two below.
    #[method(name = "watchNode", with_extensions)]
    async fn watch_node(&self, request: WatchNodeRequest) -> Result<ListWatchesResponse, ErrorObjectOwned>;

    /// Stop watching a node (or the subtree watch that reaches it).
    #[method(name = "unwatchNode", with_extensions)]
    async fn unwatch_node(&self, request: UnwatchNodeRequest) -> Result<ListWatchesResponse, ErrorObjectOwned>;

    /// The watches the signed-in account chose, and whether they are on.
    #[method(name = "listWatches", with_extensions)]
    async fn list_watches(&self) -> Result<ListWatchesResponse, ErrorObjectOwned>;

    /// Hear the writes signed-in people make to node documents on this
    /// server (section 3): what the accounts service gathers watches from on
    /// the hosted server. (An owner's server hears its relay face's in its
    /// own process.) `Service`-only.
    #[subscription(name = "subscribeWrites" => "writeSeen", unsubscribe = "unsubscribeWrites", item = WriteSeen, with_extensions)]
    async fn subscribe_writes(&self) -> SubscriptionResult;

    /// Name the documents whose writes `subscribeWrites` tells (section 3):
    /// the hosted server tells nothing else. `Service`-only.
    #[method(name = "setWriteInterest", with_extensions)]
    async fn set_write_interest(&self, request: SetWriteInterestRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// A Pimble window hears the links `openInApp` hands it, each with the
    /// activation token it came with, if any. `Service`-only.
    #[subscription(name = "subscribeAppLinks" => "appLink", unsubscribe = "unsubscribeAppLinks", item = HandedLink, with_extensions)]
    async fn subscribe_app_links(&self) -> SubscriptionResult;

    /// Host a local store's encrypted twin on Pimble Cloud. `Service`-only.
    #[method(name = "cloudHostStore", with_extensions)]
    async fn cloud_host_store(&self, request: CloudHostStoreRequest) -> Result<CloudHostStoreResponse, ErrorObjectOwned>;

    /// Share a local store from this computer, with nothing uploaded
    /// (docs/RELAY_CONTRACT.md). `Service`-only.
    #[method(name = "cloudRelayStore", with_extensions)]
    async fn cloud_relay_store(&self, request: CloudRelayStoreRequest) -> Result<CloudRelayStoreResponse, ErrorObjectOwned>;

    /// Stop sharing a store from this computer: the way back from
    /// `cloudRelayStore`. Refused while the store has shares. `Service`-only.
    #[method(name = "cloudStopRelaying", with_extensions)]
    async fn cloud_stop_relaying(&self, request: CloudStopRelayingRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// Every store the signed-in account has a grant on. `Service`-only.
    #[method(name = "cloudListHostedStores", with_extensions)]
    async fn cloud_list_hosted_stores(&self) -> Result<CloudListHostedStoresResponse, ErrorObjectOwned>;

    /// The shares the signed-in account takes part in, owned or joined, and
    /// the name it goes by in each (docs/PRESENCE_CONTRACT.md section 3).
    /// `Service`-only.
    #[method(name = "cloudListShares", with_extensions)]
    async fn cloud_list_shares(&self) -> Result<CloudListSharesResponse, ErrorObjectOwned>;

    /// The account's default name. `Service`-only.
    #[method(name = "cloudSetDisplayName", with_extensions)]
    async fn cloud_set_display_name(&self, request: CloudSetDisplayNameRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// The name the account goes by in one share. `Service`-only.
    #[method(name = "cloudSetShareName", with_extensions)]
    async fn cloud_set_share_name(&self, request: CloudSetShareNameRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// Who is who in a store's shares: asked of the accounts service again,
    /// or as this device last learned it when it cannot be. `Service`-only.
    #[method(name = "cloudPeople", with_extensions)]
    async fn cloud_people(&self, request: CloudPeopleRequest) -> Result<StorePeople, ErrorObjectOwned>;

    /// Who can open a node: the members of the shares it is in, by account
    /// id and name, from what this device last learned (Pimble Cloud is not
    /// asked). For the server's operator and for an AI agent that may read
    /// the node.
    #[method(name = "whoCanOpen", with_extensions)]
    async fn who_can_open(&self, request: WhoCanOpenRequest) -> Result<WhoCanOpenResponse, ErrorObjectOwned>;

    /// Add an already-hosted store as a local replica. `Service`-only.
    #[method(name = "cloudAddHostedStore", with_extensions)]
    async fn cloud_add_hosted_store(&self, request: CloudAddHostedStoreRequest) -> Result<OpenStoreResponse, ErrorObjectOwned>;

    // ========================================================================
    // Sharing, docs/NODE_DOCUMENT_CONTRACT.md section 5
    // ========================================================================

    /// Hosted side: close a vault store and delete its directory. `Service`-only.
    #[method(name = "deleteVaultStore", with_extensions)]
    async fn delete_vault_store(&self, request: DeleteVaultStoreRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// Set a document's wrapped data keys (an editor whose scope holds the
    /// document, or an owner).
    #[method(name = "vaultSetDocKeys", with_extensions)]
    async fn vault_set_doc_keys(&self, request: VaultSetDocKeysRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// Publish a share's scope: the documents under its root (owner).
    #[method(name = "setScope", with_extensions)]
    async fn set_scope(&self, request: SetScopeRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// Add pictures to a share's scope (owner).
    #[method(name = "addScopeBlobs", with_extensions)]
    async fn add_scope_blobs(&self, request: AddScopeBlobsRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// The store's published scopes (owner).
    #[method(name = "getScopes", with_extensions)]
    async fn get_scopes(&self, request: GetScopesRequest) -> Result<GetScopesResponse, ErrorObjectOwned>;

    /// Share a node of a local store with the signed-in account as owner. `Service`-only.
    #[method(name = "cloudShareNode", with_extensions)]
    async fn cloud_share_node(&self, request: CloudShareNodeRequest) -> Result<CloudShareInfoResponse, ErrorObjectOwned>;

    /// A shared node's share and its members. `Service`-only.
    #[method(name = "cloudShareInfo", with_extensions)]
    async fn cloud_share_info(&self, request: CloudShareRef) -> Result<CloudShareInfoResponse, ErrorObjectOwned>;

    /// Invite an address to a share, or change the role it already has. `Service`-only.
    #[method(name = "cloudShareInvite", with_extensions)]
    async fn cloud_share_invite(&self, request: CloudShareInviteRequest) -> Result<CloudShareInfoResponse, ErrorObjectOwned>;

    /// Remove a member or a pending invitation from a share. `Service`-only.
    #[method(name = "cloudShareRemoveMember", with_extensions)]
    async fn cloud_share_remove_member(&self, request: CloudShareRemoveMemberRequest) -> Result<CloudShareInfoResponse, ErrorObjectOwned>;

    /// Stop sharing a node: the grants go, the scope goes, the documents stay
    /// where they were. `Service`-only.
    #[method(name = "cloudStopSharing", with_extensions)]
    async fn cloud_stop_sharing(&self, request: CloudShareRef) -> Result<EmptyResponse, ErrorObjectOwned>;

    // ── The account page (crate::account) ──

    /// Wrap the account keys under a new password, proved by the current
    /// one, and tell the accounts service. Every other session of the account
    /// is signed out; the one that asked stays signed in (Joe, 2026-11-25).
    /// Refused in a sentence, with nothing changed, when a password change or
    /// a recovery elsewhere got there first. `Service`-only.
    #[method(name = "cloudChangePassword", with_extensions)]
    async fn cloud_change_password(&self, request: CloudChangePasswordRequest) -> Result<EmptyResponse, ErrorObjectOwned>;

    /// Make a new recovery code, proved by the current password (checked
    /// here and again by the accounts service), wrap the account keys under
    /// it, replace the old one; the account is mailed that its code changed
    /// (Joe, 2026-11-25). The code is answered once. `Service`-only.
    #[method(name = "cloudNewRecoveryCode", with_extensions)]
    async fn cloud_new_recovery_code(&self, request: CloudNewRecoveryCodeRequest) -> Result<CloudNewRecoveryCodeResponse, ErrorObjectOwned>;

    /// A whole store's members and invitations. `Service`-only.
    #[method(name = "cloudStoreMembers", with_extensions)]
    async fn cloud_store_members(&self, request: CloudStoreRef) -> Result<CloudStoreMembersResponse, ErrorObjectOwned>;

    /// Give an address a role on a whole store, owner included, or change
    /// it; an encrypted store's key is sealed to a new member. `Service`-only.
    #[method(name = "cloudStoreSetMember", with_extensions)]
    async fn cloud_store_set_member(&self, request: CloudStoreSetMemberRequest) -> Result<CloudStoreMembersResponse, ErrorObjectOwned>;

    /// Remove a whole store's member or an invitation to it. `Service`-only.
    #[method(name = "cloudStoreRemoveMember", with_extensions)]
    async fn cloud_store_remove_member(&self, request: CloudStoreRemoveMemberRequest) -> Result<CloudStoreMembersResponse, ErrorObjectOwned>;
}

/// Helper function to convert any error to ErrorObjectOwned
pub fn to_rpc_error(e: impl std::fmt::Display) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(-32000, e.to_string(), None::<()>)
}

/// A store's search index is still building (backfilling a fulltext or
/// vector index). Carries `done`/`total` progress so the client can show a
/// "still indexing" state instead of a generic error.
pub fn index_building_error(done: usize, total: usize) -> ErrorObjectOwned {
    let err = crate::RpcError::IndexBuilding { done, total };
    ErrorObjectOwned::owned(
        err.code(),
        err.to_string(),
        Some(serde_json::json!({ "done": done, "total": total })),
    )
}

/// The connection's principal is authenticated but may not perform the
/// requested operation (docs/CLOUD_CONTRACT.md "B: pimble-server" item 5):
/// a user principal reaching a `Service`-only method, or one without the
/// role a store operation needs. JSON-RPC code `-32004`.
pub fn encrypted_store_error(message: impl Into<String>) -> ErrorObjectOwned {
    let err = crate::RpcError::EncryptedStore(message.into());
    ErrorObjectOwned::owned(err.code(), err.to_string(), None::<()>)
}

pub fn snapshot_required_error(message: impl Into<String>) -> ErrorObjectOwned {
    let err = crate::RpcError::SnapshotRequired(message.into());
    ErrorObjectOwned::owned(err.code(), err.to_string(), None::<()>)
}

pub fn forbidden_error(message: impl Into<String>) -> ErrorObjectOwned {
    let err = crate::RpcError::Forbidden(message.into());
    ErrorObjectOwned::owned(err.code(), err.to_string(), None::<()>)
}
