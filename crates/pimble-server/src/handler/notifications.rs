//! Notifications (docs/NOTIFICATIONS_CONTRACT.md): notices, watched
//! documents, the writes feed and push registrations, and the writes this
//! server notes for them.

use std::sync::Arc;

use http::Extensions;
use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::{NodeId, StoreId};
use pimble_rpc::dispatch::{PendingSubscriptionSink, SubscriptionMessage, SubscriptionResult};
use pimble_rpc::{EmptyResponse, to_rpc_error};
use tracing::warn;

use crate::principal::{authorize_service_only, Principal, principal_of};

use super::RpcHandler;

impl RpcHandler {
    /// This server's notices (`crate::notices`).
    pub(crate) fn notices(&self) -> Arc<crate::notices::Notices> {
        Arc::clone(&self.notices)
    }

    /// The writes signed-in people made here (`crate::writes`).
    pub(crate) fn writes(&self) -> Arc<crate::writes::Writes> {
        Arc::clone(&self.writes)
    }

    /// A signed-in person wrote `node_id`'s document: gathered for whoever
    /// evaluates watches, when they want it told (`crate::writes`), with
    /// the shared roots that reach it judged once per gathering. The
    /// operator's own writes (`Principal::Service`) are nobody's to tell
    /// apart. Call with the store manager unlocked.
    pub(super) async fn note_write(&self, principal: &Principal, store_id: StoreId, node_id: NodeId) {
        use crate::writes::Recorded;
        let Principal::User { sub, .. } = principal else { return };
        let now = crate::writes::now_ms();
        match self.writes.record(store_id, node_id, sub, now) {
            Recorded::Unwanted => return,
            Recorded::Added => {}
            Recorded::Starts(candidates) => {
                let roots = {
                    let manager = self.store_manager.read().await;
                    crate::writes::roots_reaching(&manager, store_id, node_id, &candidates)
                };
                self.writes.start(store_id, node_id, sub, now, roots);
            }
        }
        self.writes.keep_telling(&self.runtime);
    }

    /// The server stops: the gathered writes are told now.
    pub(crate) fn stop_writes(&self) {
        self.writes.stop();
    }

    /// Start, or start again, receiving and sending notices for whoever is
    /// signed in (`PimbleServer::start`, sign-in and out).
    pub fn restart_notices(&self) {
        self.notices.restart(self);
    }

    /// Stop the notices' work (the server stops).
    pub fn stop_notices(&self) {
        self.notices.stop();
    }

    /// A person (or their agent) wrote `node_id` here: the notices the write
    /// calls for go out (docs/NOTIFICATIONS_CONTRACT.md section 1). `before`
    /// is the whole document before the write, `None` for one it made; what
    /// it is after is read now. Off the request's path.
    pub(crate) fn notice_write(&self, store_id: StoreId, node_id: NodeId, before: Option<Vec<u8>>) {
        let handler = self.clone();
        self.runtime.spawn(async move {
            let after = {
                let manager = handler.store_manager.read().await;
                let Ok(tree) = manager.tree(store_id) else { return };
                let Some(doc) = tree.doc(node_id) else { return };
                doc.save()
            };
            let found = handler.runtime.run_heavy(move || crate::notices::candidates(node_id, before.as_deref(), &after)).await.unwrap_or_default();
            if !found.is_empty() {
                handler.notices.queue(&handler, store_id, found).await;
            }
        });
    }

    pub(super) async fn handle_list_notices(&self, ext: &Extensions) -> Result<pimble_rpc::ListNoticesResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "listNotices")?;
        Ok(self.notices.list(self).await)
    }

    pub(super) async fn handle_acknowledge_notices(&self, ext: &Extensions, request: pimble_rpc::AcknowledgeNoticesRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "acknowledgeNotices")?;
        self.notices.acknowledge(self, &request.ids).await;
        Ok(EmptyResponse {})
    }

    pub(super) async fn handle_set_notifications(&self, ext: &Extensions, request: pimble_rpc::SetNotificationsRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "setNotifications")?;
        if let Some(on) = request.on {
            self.notices.set_on(self, on).await.map_err(to_rpc_error)?;
        }
        self.notices.set_channels(self, request.email, request.push).await.map_err(to_rpc_error)?;
        if let Some(on) = request.watches {
            self.notices.set_watches_on(self, on).await.map_err(to_rpc_error)?;
        }
        Ok(EmptyResponse {})
    }

    pub(super) async fn handle_watch_node(&self, ext: &Extensions, request: pimble_rpc::WatchNodeRequest) -> Result<pimble_rpc::ListWatchesResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "watchNode")?;
        let entry = pimble_rpc::WatchEntry { store_id: request.store_id, node_id: request.node_id, subtree: request.subtree };
        self.notices.watch(self, entry).await.map_err(to_rpc_error)
    }

    pub(super) async fn handle_unwatch_node(&self, ext: &Extensions, request: pimble_rpc::UnwatchNodeRequest) -> Result<pimble_rpc::ListWatchesResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "unwatchNode")?;
        self.notices.unwatch(self, request.store_id, request.node_id).await.map_err(to_rpc_error)
    }

    pub(super) async fn handle_list_watches(&self, ext: &Extensions) -> Result<pimble_rpc::ListWatchesResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "listWatches")?;
        Ok(self.notices.list_watches(self).await)
    }

    pub(super) async fn handle_subscribe_writes(&self, pending: PendingSubscriptionSink, ext: &Extensions) -> SubscriptionResult {
        if let Err(e) = authorize_service_only(&principal_of(ext), "subscribeWrites") {
            pending.reject(e).await;
            return Ok(());
        }
        let sink = pending.accept().await?;
        let mut writes = self.writes.subscribe();
        self.runtime.spawn(async move {
            loop {
                tokio::select! {
                    seen = writes.recv() => match seen {
                        Ok(seen) => {
                            let Ok(msg) = SubscriptionMessage::from_json(&seen) else { break };
                            if sink.send(msg).await.is_err() {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                            warn!("subscribeWrites: {} writes were not told (the listener fell behind)", n);
                            continue;
                        }
                        Err(_) => break,
                    },
                    _ = sink.closed() => break,
                }
            }
        });
        Ok(())
    }

    pub(super) async fn handle_set_write_interest(&self, ext: &Extensions, request: pimble_rpc::SetWriteInterestRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "setWriteInterest")?;
        self.writes.set_interest(request);
        Ok(EmptyResponse {})
    }

    pub(super) async fn handle_register_push(&self, ext: &Extensions, request: pimble_rpc::RegisterPushRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "registerPush")?;
        self.notices.register_push(self, &request.endpoint, &request.p256dh, &request.auth).await.map_err(to_rpc_error)?;
        Ok(EmptyResponse {})
    }

    pub(super) async fn handle_unregister_push(&self, ext: &Extensions, request: pimble_rpc::UnregisterPushRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "unregisterPush")?;
        self.notices.unregister_push(self, &request.endpoint).await.map_err(to_rpc_error)?;
        Ok(EmptyResponse {})
    }

    pub(super) async fn handle_subscribe_notices(&self, pending: PendingSubscriptionSink, ext: &Extensions) -> SubscriptionResult {
        if let Err(e) = authorize_service_only(&principal_of(ext), "subscribeNotices") {
            pending.reject(e).await;
            return Ok(());
        }
        let sink = pending.accept().await?;
        let mut notices = self.notices.subscribe();
        self.runtime.spawn(async move {
            loop {
                tokio::select! {
                    notice = notices.recv() => match notice {
                        Ok(notice) => {
                            let Ok(msg) = SubscriptionMessage::from_json(&notice) else { break };
                            if sink.send(msg).await.is_err() {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(_) => break,
                    },
                    _ = sink.closed() => break,
                }
            }
        });
        Ok(())
    }
}
