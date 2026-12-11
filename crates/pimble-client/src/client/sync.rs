//! Keeping documents in step (`syncNodes`), the subscriptions that carry
//! changes, notices, watches and presence, and search.

use jsonrpsee::core::client::SubscriptionClientT;
use pimble_core::{NodeId, StoreId};

use pimble_rpc::{
    BacklinksRequest, NodeContentChangedNotification, NodeStateVector, PimbleApiClient,
    RebuildIndexRequest, SearchRequest, SearchResultItem, StoreChangedNotification,
    SyncNodesRequest, MAX_SYNC_NODE_CONTENTS,
};

use super::{rpc_error, PimbleClient};
use crate::error::{ClientError, Result};

/// What `syncNodes` answered (see [`PimbleClient::sync_nodes_stated`]).
#[derive(Debug, Default)]
pub struct SyncedNodes {
    /// `(node, diff, server state vector)`, in request order, for every
    /// named node the server has.
    pub answers: Vec<(NodeId, Vec<u8>, Vec<u8>)>,
    /// With `list_unknown`: the ids the server holds that were not named.
    pub unknown: Vec<NodeId>,
    /// The highest format the server stated for its answers (the store's
    /// gate format once it read them, docs/FORMAT_GATE_CONTRACT.md section
    /// 3); `None` from a server that states none.
    pub format: Option<u32>,
}

impl PimbleClient {
    // ========================================================================
    // Sync Operations
    // ========================================================================

    /// Sync one node's document: send our yrs state vector, get back
    /// everything the server has beyond it plus the server's own state
    /// vector. Stateless on both ends. A one-node `syncNodes`; an error if
    /// the server does not have the node.
    pub async fn sync_node_content(
        &self,
        store_id: StoreId,
        node_id: NodeId,
        state_vector: &[u8],
    ) -> Result<(Vec<u8>, Vec<u8>)> {
        let mut nodes = self
            .sync_node_contents(store_id, &[(node_id, state_vector.to_vec())])
            .await?;
        match nodes.pop() {
            Some((id, diff, server_sv)) if id == node_id => Ok((diff, server_sv)),
            _ => Err(ClientError::Rpc(format!("Node not found: {}", node_id))),
        }
    }

    /// Sync the documents of many nodes: for each `(node, state vector)`,
    /// get back `(node, diff, server state vector)`, in request order, for
    /// every node the server has (others are left out). The name is from
    /// the days documents held content only; it is `sync_nodes` without the
    /// unknown-id listing, kept for its callers.
    pub async fn sync_node_contents(
        &self,
        store_id: StoreId,
        nodes: &[(NodeId, Vec<u8>)],
    ) -> Result<Vec<(NodeId, Vec<u8>, Vec<u8>)>> {
        let (answers, _) = self.sync_nodes(store_id, nodes, false).await?;
        Ok(answers)
    }

    /// Sync node documents (docs/NODE_DOCUMENT_CONTRACT.md section 4): for
    /// each `(node, state vector)` named, `(node, diff, server state
    /// vector)` back, in request order, for every node the server has; and,
    /// with `list_unknown`, the ids of every document the server holds that
    /// `nodes` did not name (tombstones included). Splits the list into
    /// requests of at most `MAX_SYNC_NODE_CONTENTS` nodes, each asking for
    /// at most `SYNC_ANSWER_BYTES` of diffs: what the server defers is asked
    /// for again, so a large document travels alone. A request that still
    /// fails as too big (a server from before `max_bytes`) is asked again a
    /// document at a time, and one document over the limit is an error that
    /// names it (`too_big_sentence`). The unknown ids are asked for once
    /// and every named id is taken out of the answer, so the split is
    /// invisible to the caller. `nodes` may be empty: with `list_unknown`
    /// that asks for every id the store holds.
    pub async fn sync_nodes(
        &self,
        store_id: StoreId,
        nodes: &[(NodeId, Vec<u8>)],
        list_unknown: bool,
    ) -> Result<(Vec<(NodeId, Vec<u8>, Vec<u8>)>, Vec<NodeId>)> {
        let synced = self.sync_nodes_stated(store_id, nodes, list_unknown).await?;
        Ok((synced.answers, synced.unknown))
    }

    /// [`PimbleClient::sync_nodes`], with the format the server stated its
    /// answers are in: what a replica merging them rises to first
    /// (docs/FORMAT_GATE_CONTRACT.md section 3).
    pub async fn sync_nodes_stated(
        &self,
        store_id: StoreId,
        nodes: &[(NodeId, Vec<u8>)],
        list_unknown: bool,
    ) -> Result<SyncedNodes> {
        let mut answers = Vec::with_capacity(nodes.len());
        let mut unknown = Vec::new();
        let mut format: Option<u32> = None;
        // One request even for an empty list, so `list_unknown` on nothing
        // still answers with everything.
        let chunks: Vec<&[(NodeId, Vec<u8>)]> = if nodes.is_empty() {
            vec![&[]]
        } else {
            nodes.chunks(MAX_SYNC_NODE_CONTENTS).collect()
        };
        for (i, chunk) in chunks.into_iter().enumerate() {
            let mut pending: Vec<(NodeId, Vec<u8>)> = chunk.to_vec();
            let mut list = list_unknown && i == 0;
            loop {
                let (got, deferred, listed) = match self
                    .sync_nodes_once(store_id, &pending, list)
                    .await
                {
                    Ok(answer) => {
                        format = format.max(answer.format);
                        (answer.answers, answer.deferred, answer.unknown)
                    }
                    Err(e) if e.is_too_big() => {
                        // Asked again one document at a time: the one too
                        // large is named.
                        let mut got = Vec::new();
                        let mut listed = Vec::new();
                        if list {
                            let once = self.sync_nodes_once(store_id, &[], true).await?;
                            format = format.max(once.format);
                            listed = once.unknown;
                        }
                        for one in &pending {
                            match self
                                .sync_nodes_once(store_id, std::slice::from_ref(one), false)
                                .await
                            {
                                Ok(mut once) => {
                                    format = format.max(once.format);
                                    got.append(&mut once.answers);
                                }
                                Err(e) if e.is_too_big() => {
                                    return Err(ClientError::Server {
                                        code: crate::error::TOO_BIG_RESPONSE,
                                        message: crate::error::too_big_sentence(store_id, one.0),
                                    })
                                }
                                Err(e) => return Err(e),
                            }
                        }
                        (got, Vec::new(), listed)
                    }
                    Err(e) => return Err(e),
                };
                answers.extend(got);
                unknown.extend(listed);
                list = false;
                if deferred.is_empty() {
                    break;
                }
                let deferred: std::collections::HashSet<NodeId> = deferred.into_iter().collect();
                let before = pending.len();
                pending.retain(|(id, _)| deferred.contains(id));
                if pending.is_empty() || pending.len() == before {
                    // A server deferring everything would never finish.
                    return Err(ClientError::Rpc(
                        "the server deferred every document of a syncNodes request".into(),
                    ));
                }
            }
        }

        if list_unknown {
            // The server answered relative to the first chunk alone; every
            // id a later chunk named is known to the caller.
            let named: std::collections::HashSet<NodeId> =
                nodes.iter().map(|(id, _)| *id).collect();
            unknown.retain(|id| !named.contains(id));
        }

        Ok(SyncedNodes { answers, unknown, format })
    }

    /// One `syncNodes` call: the answers, the ids deferred, the unknown ids
    /// and the format stated.
    async fn sync_nodes_once(
        &self,
        store_id: StoreId,
        nodes: &[(NodeId, Vec<u8>)],
        list_unknown: bool,
    ) -> Result<SyncedOnce> {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD;
        let request = SyncNodesRequest {
            store_id,
            nodes: nodes
                .iter()
                .map(|(node_id, sv)| NodeStateVector {
                    node_id: *node_id,
                    state_vector: b64.encode(sv),
                })
                .collect(),
            list_unknown,
            max_bytes: Some(pimble_rpc::SYNC_ANSWER_BYTES),
        };
        let response = self.client.sync_nodes(request).await.map_err(rpc_error)?;
        let mut answers = Vec::with_capacity(response.nodes.len());
        for entry in response.nodes {
            let diff = b64
                .decode(&entry.diff)
                .map_err(|e| ClientError::Rpc(format!("Invalid base64 diff: {}", e)))?;
            let server_sv = b64
                .decode(&entry.state_vector)
                .map_err(|e| ClientError::Rpc(format!("Invalid base64 state vector: {}", e)))?;
            answers.push((entry.node_id, diff, server_sv));
        }
        Ok(SyncedOnce { answers, deferred: response.deferred, unknown: response.unknown_ids, format: response.format })
    }

    // ========================================================================
    // Subscription Operations
    // ========================================================================

    /// Subscribe to store changes (tree structure, metadata).
    /// Returns a subscription stream that yields `StoreChangedNotification`.
    pub async fn subscribe_store_changes(
        &self,
        store_id: StoreId,
    ) -> Result<jsonrpsee::core::client::Subscription<StoreChangedNotification>> {
        use jsonrpsee::core::params::ArrayParams;

        let mut params = ArrayParams::new();
        params.insert(store_id)?;

        let sub = self
            .client
            .subscribe::<StoreChangedNotification, _>(
                "pimble_subscribeStoreChanges",
                params,
                "pimble_unsubscribeStoreChanges",
            )
            .await
            .map_err(rpc_error)?;

        Ok(sub)
    }

    /// [`PimbleClient::subscribe_store_changes`], also hearing every device's
    /// state reports (`VaultReported`, docs/CONVERGENCE_CONTRACT.md). An older
    /// server ignores the asking and sends none.
    pub async fn subscribe_store_changes_with_reports(
        &self,
        store_id: StoreId,
    ) -> Result<jsonrpsee::core::client::Subscription<StoreChangedNotification>> {
        use jsonrpsee::core::params::ArrayParams;

        let mut params = ArrayParams::new();
        params.insert(store_id)?;
        params.insert(pimble_rpc::StoreSubscribeOptions { reports: true })?;
        self.client
            .subscribe::<StoreChangedNotification, _>(
                "pimble_subscribeStoreChanges",
                params,
                "pimble_unsubscribeStoreChanges",
            )
            .await
            .map_err(rpc_error)
    }

    /// Hand a `pimble:` link to a Pimble window on this server, with the
    /// activation token this program was started with, if any; `false` when
    /// no window listens.
    pub async fn open_in_app(&self, url: &str, activation_token: Option<String>) -> Result<bool> {
        let response = self
            .client
            .open_in_app(pimble_rpc::OpenInAppRequest {
                url: url.to_string(),
                activation_token,
                confirm: false,
            })
            .await
            .map_err(rpc_error)?;
        Ok(response.delivered)
    }

    /// [`open_in_app`](Self::open_in_app), answering `true` only once the
    /// window says it acted on the link (`appLinkTaken`), and `false` when it
    /// has not within `pimble_rpc::APP_LINK_CONFIRM_WAIT_MS`: a hung window,
    /// or one partway through quitting, does not swallow the link.
    pub async fn open_in_app_confirmed(
        &self,
        url: &str,
        activation_token: Option<String>,
    ) -> Result<bool> {
        let response = self
            .client
            .open_in_app(pimble_rpc::OpenInAppRequest {
                url: url.to_string(),
                activation_token,
                confirm: true,
            })
            .await
            .map_err(rpc_error)?;
        Ok(response.delivered)
    }

    /// As a Pimble window: the link handed with `ack` was acted on.
    pub async fn app_link_taken(&self, ack: u64) -> Result<()> {
        self.client
            .app_link_taken(pimble_rpc::AppLinkTakenRequest { ack })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// As a Pimble window: hear the links `openInApp` hands this one.
    pub async fn subscribe_app_links(
        &self,
    ) -> Result<jsonrpsee::core::client::Subscription<pimble_rpc::HandedLink>> {
        self.client
            .subscribe::<pimble_rpc::HandedLink, _>(
                "pimble_subscribeAppLinks",
                jsonrpsee::core::params::ArrayParams::new(),
                "pimble_unsubscribeAppLinks",
            )
            .await
            .map_err(rpc_error)
    }

    /// The notices this device has received, newest first, and whether
    /// notifications are on (docs/NOTIFICATIONS_CONTRACT.md).
    pub async fn list_notices(&self) -> Result<pimble_rpc::ListNoticesResponse> {
        self.client.list_notices().await.map_err(rpc_error)
    }

    /// The person opened these notices.
    pub async fn acknowledge_notices(&self, ids: Vec<String>) -> Result<()> {
        self.client
            .acknowledge_notices(pimble_rpc::AcknowledgeNoticesRequest { ids })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// Turn notifications on or off for the signed-in account.
    pub async fn set_notifications(&self, on: bool) -> Result<()> {
        self.client
            .set_notifications(pimble_rpc::SetNotificationsRequest {
                on: Some(on),
                ..Default::default()
            })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// Turn one channel (wave 2: email, web push) on or off, the rest as
    /// they are.
    pub async fn set_notification_channels(
        &self,
        email: Option<bool>,
        push: Option<bool>,
    ) -> Result<()> {
        self.client
            .set_notifications(pimble_rpc::SetNotificationsRequest {
                email,
                push,
                ..Default::default()
            })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// This browser subscribed to web push.
    pub async fn register_push(
        &self,
        endpoint: String,
        p256dh: String,
        auth: String,
    ) -> Result<()> {
        self.client
            .register_push(pimble_rpc::RegisterPushRequest {
                endpoint,
                p256dh,
                auth,
            })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// This browser's push subscription ended.
    pub async fn unregister_push(&self, endpoint: String) -> Result<()> {
        self.client
            .unregister_push(pimble_rpc::UnregisterPushRequest { endpoint })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// Hear each notice as it arrives, opened.
    pub async fn subscribe_notices(
        &self,
    ) -> Result<jsonrpsee::core::client::Subscription<pimble_rpc::Notice>> {
        self.client
            .subscribe::<pimble_rpc::Notice, _>(
                "pimble_subscribeNotices",
                jsonrpsee::core::params::ArrayParams::new(),
                "pimble_unsubscribeNotices",
            )
            .await
            .map_err(rpc_error)
    }

    /// Turn watched notes (wave 3) on or off; off deletes every watch.
    pub async fn set_watches_on(&self, on: bool) -> Result<()> {
        self.client
            .set_notifications(pimble_rpc::SetNotificationsRequest {
                watches: Some(on),
                ..Default::default()
            })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// Watch a node, alone or with its subtree (docs/NOTIFICATIONS_CONTRACT.md
    /// section 3); answers the account's watches as they are now.
    pub async fn watch_node(
        &self,
        store_id: StoreId,
        node_id: NodeId,
        subtree: bool,
    ) -> Result<pimble_rpc::ListWatchesResponse> {
        self.client
            .watch_node(pimble_rpc::WatchNodeRequest {
                store_id,
                node_id,
                subtree,
            })
            .await
            .map_err(rpc_error)
    }

    /// Stop watching a node, or the subtree watch that reaches it.
    pub async fn unwatch_node(
        &self,
        store_id: StoreId,
        node_id: NodeId,
    ) -> Result<pimble_rpc::ListWatchesResponse> {
        self.client
            .unwatch_node(pimble_rpc::UnwatchNodeRequest { store_id, node_id })
            .await
            .map_err(rpc_error)
    }

    /// The watches the signed-in account chose, and whether they are on.
    pub async fn list_watches(&self) -> Result<pimble_rpc::ListWatchesResponse> {
        self.client.list_watches().await.map_err(rpc_error)
    }

    /// Hear the writes signed-in people make on this server (`Service`-only):
    /// what the accounts service gathers watches from.
    pub async fn subscribe_writes(
        &self,
    ) -> Result<jsonrpsee::core::client::Subscription<pimble_rpc::WriteSeen>> {
        self.client
            .subscribe::<pimble_rpc::WriteSeen, _>(
                "pimble_subscribeWrites",
                jsonrpsee::core::params::ArrayParams::new(),
                "pimble_unsubscribeWrites",
            )
            .await
            .map_err(rpc_error)
    }

    /// Name the documents whose writes [`Self::subscribe_writes`] tells
    /// (`Service`-only).
    pub async fn set_write_interest(
        &self,
        request: pimble_rpc::SetWriteInterestRequest,
    ) -> Result<()> {
        self.client
            .set_write_interest(request)
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// Hear how this computer's connections to Pimble Cloud are doing, the
    /// first at once and then each change; `None` while signed out.
    pub async fn subscribe_cloud_connection(
        &self,
    ) -> Result<jsonrpsee::core::client::Subscription<Option<pimble_rpc::CloudConnection>>> {
        let sub = self
            .client
            .subscribe::<Option<pimble_rpc::CloudConnection>, _>(
                "pimble_subscribeCloudConnection",
                jsonrpsee::core::params::ArrayParams::new(),
                "pimble_unsubscribeCloudConnection",
            )
            .await
            .map_err(rpc_error)?;
        Ok(sub)
    }

    /// Hear other sessions' presence frames in `store_id`
    /// (docs/PRESENCE_CONTRACT.md); `client_id` is this client's own, whose
    /// frames are not sent back and whose sessions end when this closes.
    pub async fn subscribe_presence(
        &self,
        store_id: StoreId,
        client_id: &str,
    ) -> Result<jsonrpsee::core::client::Subscription<pimble_rpc::PresenceFrame>> {
        use jsonrpsee::core::params::ArrayParams;

        let mut params = ArrayParams::new();
        params.insert(store_id)?;
        params.insert(client_id)?;
        let sub = self
            .client
            .subscribe::<pimble_rpc::PresenceFrame, _>(
                "pimble_subscribePresence",
                params,
                "pimble_unsubscribePresence",
            )
            .await
            .map_err(rpc_error)?;
        Ok(sub)
    }

    /// Say where one of this client's sessions is.
    pub async fn publish_presence(
        &self,
        frame: pimble_rpc::PresenceFrame,
        client_id: &str,
    ) -> Result<()> {
        self.client
            .publish_presence(pimble_rpc::PublishPresenceRequest {
                frame,
                client_id: client_id.to_string(),
            })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// Every live session in the documents of `store_id` this client may read.
    pub async fn get_presence(&self, store_id: StoreId) -> Result<Vec<pimble_rpc::PresenceFrame>> {
        Ok(self
            .client
            .get_presence(store_id)
            .await
            .map_err(rpc_error)?
            .frames)
    }

    /// Subscribe to node content changes.
    /// Returns a subscription stream that yields `NodeContentChangedNotification`.
    pub async fn subscribe_node_changes(
        &self,
        store_id: StoreId,
        node_id: NodeId,
    ) -> Result<jsonrpsee::core::client::Subscription<NodeContentChangedNotification>> {
        use jsonrpsee::core::params::ArrayParams;

        let mut params = ArrayParams::new();
        params.insert(store_id)?;
        params.insert(node_id)?;

        let sub = self
            .client
            .subscribe::<NodeContentChangedNotification, _>(
                "pimble_subscribeNodeChanges",
                params,
                "pimble_unsubscribeNodeChanges",
            )
            .await
            .map_err(rpc_error)?;

        Ok(sub)
    }

    // ========================================================================
    // Search Operations
    // ========================================================================

    /// Search across stores
    pub async fn search(
        &self,
        query: impl Into<String>,
        stores: Vec<StoreId>,
        semantic: bool,
        limit: usize,
    ) -> Result<Vec<SearchResultItem>> {
        let request = SearchRequest {
            query: query.into(),
            stores,
            semantic,
            limit,
        };

        let response = self.client.search(request).await.map_err(rpc_error)?;

        Ok(response.results)
    }

    /// [`PimbleClient::search`]'s whole answer: the results and the stores
    /// searched that are still being indexed (`SearchResponse::indexing`,
    /// docs/STARTUP_CONTRACT.md).
    pub async fn search_response(
        &self,
        query: impl Into<String>,
        stores: Vec<StoreId>,
        semantic: bool,
        limit: usize,
    ) -> Result<pimble_rpc::SearchResponse> {
        let request = SearchRequest {
            query: query.into(),
            stores,
            semantic,
            limit,
        };
        self.client.search(request).await.map_err(rpc_error)
    }

    /// The nodes of `store_id` whose text links to `node_id` (`backlinks`).
    pub async fn backlinks(&self, store_id: StoreId, node_id: NodeId) -> Result<Vec<NodeId>> {
        self.client
            .backlinks(BacklinksRequest { store_id, node_id })
            .await
            .map(|answer| answer.nodes)
            .map_err(rpc_error)
    }

    /// Rebuild a store's search index from scratch: delete the on-disk
    /// index and re-index every node from the store's documents. Returns
    /// the number of nodes indexed.
    pub async fn rebuild_index(&self, store_id: StoreId) -> Result<usize> {
        let request = RebuildIndexRequest { store_id };

        let response = self
            .client
            .rebuild_index(request)
            .await
            .map_err(rpc_error)?;

        Ok(response.indexed)
    }
}

/// One `syncNodes` answer, decoded.
struct SyncedOnce {
    answers: Vec<(NodeId, Vec<u8>, Vec<u8>)>,
    deferred: Vec<NodeId>,
    unknown: Vec<NodeId>,
    format: Option<u32>,
}
