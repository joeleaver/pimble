//! Who hears about a change: the store and node subscriptions, the
//! in-process broadcast links listen on ([`LocalChange`]), and the
//! [`Delivery`] that keeps a scoped subscriber to the documents of its
//! scopes.

use std::collections::HashMap;

use http::Extensions;
use pimble_core::{NodeId, StoreId};
use pimble_rpc::dispatch::{PendingSubscriptionSink, SubscriptionMessage, SubscriptionResult, SubscriptionSink};
use pimble_rpc::{NodeContentChangedNotification, StoreChangedNotification, StoreChangeKind, StoreSubscribeOptions, VaultDocId};
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

use crate::principal::{Access, authorize, principal_of, scope_roots_of};

use super::reach::{require_in_scope, scope_set};
use super::RpcHandler;

/// One local notification, broadcast in-process (docs/SYNC_CONTRACT.md
/// decision 3) wherever [`SubscriptionRegistry`] notifies its WebSocket
/// sinks. A store's [`crate::sync_link::SyncLink`] subscribes to this to
/// learn about local changes to forward to its remote, without a loopback
/// socket.
#[derive(Debug, Clone)]
pub enum LocalChange {
    Store(StoreChangedNotification),
    Node(NodeContentChangedNotification),
}

/// One subscriber's sink and the scope roots of the grant it subscribed
/// with (`None`: it reaches the whole store). A scoped subscriber is sent a
/// notification about a document only when that document is in its scope
/// as of delivery, so it never learns another document's id, and a document
/// moved out of its share stops reaching it at once
/// (docs/NODE_DOCUMENT_CONTRACT.md section 5).
pub(super) struct ScopedSink {
    pub(super) sink: SubscriptionSink,
    pub(super) roots: Option<Vec<NodeId>>,
    /// Whether the subscriber reads `VaultReported` (it asked,
    /// `StoreSubscribeOptions::reports`); one that did not is never sent one.
    pub(super) reports: bool,
}

/// How a notification reaches one scoped subscriber.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Form {
    /// As it is: every document it names is in the subscriber's scope.
    Whole,
    /// Its document is in scope and another id it names is not (a share's
    /// root moved by its owner names parents the member has no grant on):
    /// sent as `TreeStructure { [document] }` with the same bytes, which
    /// says "this document changed, here is how" and names nothing else.
    DocumentOnly,
}

/// Which scoped subscribers a notification may reach and in which form,
/// resolved by the handler before the registry is locked (the scope sets
/// live in the store manager). A notification naming no document (a link's
/// or a mount's state) reaches everyone; an unscoped subscriber always gets
/// the notification as it is.
pub(super) struct Delivery {
    pub(super) admitted: Vec<(Vec<NodeId>, Form)>,
    pub(super) to_everyone: bool,
    /// A kind only a subscriber that asked for it reads (`VaultReported`,
    /// see `StoreSubscribeOptions`).
    pub(super) reports_only: bool,
}

impl Delivery {
    pub(super) fn everyone() -> Self {
        Self { admitted: Vec::new(), to_everyone: true, reports_only: false }
    }

    pub(super) fn unscoped_only() -> Self {
        Self { admitted: Vec::new(), to_everyone: false, reports_only: false }
    }

    pub(super) fn form_for(&self, roots: &Option<Vec<NodeId>>) -> Option<Form> {
        match roots {
            None => Some(Form::Whole),
            Some(_) if self.to_everyone => Some(Form::Whole),
            Some(roots) => self.admitted.iter().find(|(r, _)| r == roots).map(|(_, form)| *form),
        }
    }
}

/// Manages active subscription sinks for pushing notifications.
pub(super) struct SubscriptionRegistry {
    /// Store change subscribers: store_id -> list of sinks
    pub(super) store_subs: HashMap<StoreId, Vec<ScopedSink>>,
    /// Node content change subscribers: (store_id, node_id) -> list of sinks
    pub(super) node_subs: HashMap<(StoreId, NodeId), Vec<ScopedSink>>,
    /// In-process broadcast of every local notification (decision 3).
    pub(super) local_changes: broadcast::Sender<LocalChange>,
}

impl SubscriptionRegistry {
    pub(super) fn new() -> Self {
        let (local_changes, _) = broadcast::channel(1024);
        Self {
            store_subs: HashMap::new(),
            node_subs: HashMap::new(),
            local_changes,
        }
    }

    /// Subscribe to the in-process local-change broadcast.
    pub(super) fn subscribe_local(&self) -> broadcast::Receiver<LocalChange> {
        self.local_changes.subscribe()
    }

    pub(super) fn add_store_sub(&mut self, store_id: StoreId, sink: SubscriptionSink, roots: Option<Vec<NodeId>>, reports: bool) {
        self.store_subs.entry(store_id).or_default().push(ScopedSink { sink, roots, reports });
    }

    pub(super) fn add_node_sub(&mut self, store_id: StoreId, node_id: NodeId, sink: SubscriptionSink, roots: Option<Vec<NodeId>>) {
        self.node_subs.entry((store_id, node_id)).or_default().push(ScopedSink { sink, roots, reports: false });
    }

    /// The distinct root sets of `store_id`'s scoped subscribers (store and
    /// node subscriptions alike), for the handler to resolve a delivery
    /// against. Empty in the common case of no scoped subscriber at all.
    pub(super) fn scoped_roots(&self, store_id: StoreId) -> Vec<Vec<NodeId>> {
        let mut out: Vec<Vec<NodeId>> = Vec::new();
        let store_sinks = self.store_subs.get(&store_id).into_iter().flatten();
        let node_sinks = self.node_subs.iter().filter(|((sid, _), _)| *sid == store_id).flat_map(|(_, sinks)| sinks.iter());
        for sink in store_sinks.chain(node_sinks) {
            if let Some(roots) = &sink.roots {
                if !out.contains(roots) {
                    out.push(roots.clone());
                }
            }
        }
        out
    }

    /// Send `msg` to every sink `delivery` admits, dropping closed ones. A
    /// sink admitted as [`Form::DocumentOnly`] gets `document_only` instead
    /// (and nothing when there is none to send).
    pub(super) async fn send_to(sinks: &mut Vec<ScopedSink>, msg: &SubscriptionMessage, document_only: Option<&SubscriptionMessage>, delivery: &Delivery) {
        let mut closed = Vec::new();
        for (i, scoped) in sinks.iter().enumerate() {
            if scoped.sink.is_closed() {
                closed.push(i);
                continue;
            }
            if delivery.reports_only && !scoped.reports {
                continue;
            }
            let msg = match delivery.form_for(&scoped.roots) {
                Some(Form::Whole) => msg,
                Some(Form::DocumentOnly) => match document_only {
                    Some(msg) => msg,
                    None => continue,
                },
                None => continue,
            };
            if scoped.sink.send(msg.clone()).await.is_err() {
                closed.push(i);
            }
        }
        for i in closed.into_iter().rev() {
            sinks.swap_remove(i);
        }
    }

    /// Notify all store subscribers about a change, removing closed sinks.
    pub(super) async fn notify_store_change(&mut self, notification: &StoreChangedNotification, delivery: &Delivery) {
        // Local, in-process broadcast (decision 3); harmless if no one (no
        // sync link) is currently subscribed. A link is this server's own
        // and sees everything: scope is a subscriber's concern.
        let _ = self.local_changes.send(LocalChange::Store(notification.clone()));

        if let Some(sinks) = self.store_subs.get_mut(&notification.store_id) {
            if let Ok(msg) = SubscriptionMessage::from_json(&notification) {
                // Built only when a subscriber needs it, which is rare.
                let document_only = delivery
                    .admitted
                    .iter()
                    .any(|(_, form)| *form == Form::DocumentOnly)
                    .then(|| named_by(&notification.change_kind))
                    .and_then(|named| match named {
                        Named::Document { id, .. } => SubscriptionMessage::from_json(&StoreChangedNotification {
                            change_kind: StoreChangeKind::TreeStructure { node_ids: vec![id] },
                            ..notification.clone()
                        })
                        .ok(),
                        _ => None,
                    });
                Self::send_to(sinks, &msg, document_only.as_ref(), delivery).await;
            }
        }
    }

    /// Notify all node content subscribers about a change, removing closed
    /// sinks. It names its node and nothing else, so it has one form.
    pub(super) async fn notify_node_change(&mut self, notification: &NodeContentChangedNotification, delivery: &Delivery) {
        let _ = self.local_changes.send(LocalChange::Node(notification.clone()));

        let key = (notification.store_id, notification.node_id);
        if let Some(sinks) = self.node_subs.get_mut(&key) {
            debug!("notify_node_change: {} sinks for {:?}/{:?}", sinks.len(), notification.store_id, notification.node_id);
            match SubscriptionMessage::from_json(&notification) {
                Ok(msg) => Self::send_to(sinks, &msg, Some(&msg), delivery).await,
                Err(e) => warn!("notify_node_change: failed to serialize notification: {}", e),
            }
        }
    }

    /// Remove all subscriptions for a store.
    pub(super) fn remove_store(&mut self, store_id: StoreId) {
        self.store_subs.remove(&store_id);
        self.node_subs.retain(|(sid, _), _| *sid != store_id);
    }
}

/// What a notification names, for scoped delivery.
pub(super) enum Named {
    /// No document (a link's or a mount's state, which name nothing a
    /// scope could hide): it reaches every subscriber.
    Nothing,
    /// A document no scope can hold (the retired `tree` vault document,
    /// which is no node): it reaches unscoped subscribers only.
    Nobodys,
    /// The document it is about, and the other ids it names (the parents
    /// of a create, a delete or a move).
    Document { id: NodeId, others: Vec<NodeId> },
}

pub(super) fn named_by(kind: &StoreChangeKind) -> Named {
    match kind {
        StoreChangeKind::NodeCreated { node_id, parent_id } | StoreChangeKind::NodeDeleted { node_id, parent_id } => {
            Named::Document { id: *node_id, others: vec![*parent_id] }
        }
        StoreChangeKind::NodeMoved { node_id, old_parent_id, new_parent_id } => {
            Named::Document { id: *node_id, others: vec![*old_parent_id, *new_parent_id] }
        }
        StoreChangeKind::MetadataUpdated { node_id } | StoreChangeKind::ContentUpdated { node_id } => {
            Named::Document { id: *node_id, others: Vec::new() }
        }
        StoreChangeKind::AttachmentChanged { node_id, host_id, .. } => Named::Document { id: *node_id, others: vec![*host_id] },
        // One document per notification wherever this server builds one; a
        // longer list is about its first, like the bytes it carries.
        StoreChangeKind::TreeStructure { node_ids } => match node_ids.split_first() {
            Some((id, others)) => Named::Document { id: *id, others: others.to_vec() },
            None => Named::Nobodys,
        },
        StoreChangeKind::VaultAppended { doc_id: VaultDocId::Node(node_id), .. } => Named::Document { id: *node_id, others: Vec::new() },
        StoreChangeKind::VaultAppended { doc_id: VaultDocId::Tree | VaultDocId::Blob(_), .. } => Named::Nobodys,
        StoreChangeKind::VaultReported { doc_id: VaultDocId::Node(node_id), .. } => Named::Document { id: *node_id, others: Vec::new() },
        StoreChangeKind::VaultReported { doc_id: VaultDocId::Tree | VaultDocId::Blob(_), .. } => Named::Nobodys,
        // `SharesEnded` names roots, and says of them only that they are
        // not this device's to show any more; it is sent on a share's
        // replica, to the app whose replica it is.
        StoreChangeKind::SyncStateChanged { .. }
        | StoreChangeKind::MountStateChanged { .. }
        | StoreChangeKind::ShareStateChanged { .. }
        | StoreChangeKind::SharesEnded { .. }
        | StoreChangeKind::PeopleChanged
        | StoreChangeKind::IndexStateChanged { .. } => Named::Nothing,
    }
}

impl RpcHandler {
    /// Which scoped subscribers of `store_id` a notification of `kind` may
    /// reach, and in which form (see [`Delivery`]). Resolved before the
    /// registry is locked, with a read of the store manager, which no
    /// caller holds at that point. Cheap when nobody scoped is subscribed,
    /// the common case.
    pub(super) async fn delivery_for(&self, store_id: StoreId, kind: &StoreChangeKind) -> Delivery {
        let mut delivery = self.delivery_by_scope(store_id, kind).await;
        delivery.reports_only = matches!(kind, StoreChangeKind::VaultReported { .. });
        delivery
    }

    pub(super) async fn delivery_by_scope(&self, store_id: StoreId, kind: &StoreChangeKind) -> Delivery {
        let (id, others) = match named_by(kind) {
            Named::Nothing => return Delivery::everyone(),
            Named::Nobodys => return Delivery::unscoped_only(),
            Named::Document { id, others } => (id, others),
        };
        let scoped = self.subscriptions.read().await.scoped_roots(store_id);
        if scoped.is_empty() {
            return Delivery::unscoped_only();
        }
        let manager = self.store_manager.read().await;
        let admitted = scoped
            .into_iter()
            .filter_map(|roots| {
                let scope = scope_set(&manager, store_id, &roots);
                if !scope.contains(&id) {
                    return None;
                }
                let form = if others.iter().all(|other| scope.contains(other)) { Form::Whole } else { Form::DocumentOnly };
                Some((roots, form))
            })
            .collect();
        Delivery { admitted, to_everyone: false, reports_only: false }
    }

    /// Subscribe to this server's in-process broadcast of local
    /// notifications (decision 3), used by a sync link to learn about local
    /// changes to forward to its remote.
    pub(crate) async fn subscribe_local_changes(&self) -> broadcast::Receiver<LocalChange> {
        self.subscriptions.read().await.subscribe_local()
    }

    pub(super) async fn handle_subscribe_store_changes(
        &self,
        pending: PendingSubscriptionSink,
        ext: &Extensions,
        store_id: StoreId,
        options: Option<StoreSubscribeOptions>,
    ) -> SubscriptionResult {
        let principal = principal_of(ext);
        if let Err(e) = authorize(&principal, store_id, Access::Read) {
            pending.reject(e).await;
            return Ok(());
        }
        let reports = options.unwrap_or_default().reports;
        // Unlike every other store-scoped RPC, `subscribeStoreChanges` works
        // on a vault store: it's how a live client hears `VaultAppended`
        // without re-fetching (docs/CRYPTO_CONTRACT.md).
        info!("Client subscribing to store changes for {}", store_id);

        // A share's member subscribes with the roots of their grant, and
        // each notification is judged against those roots' scopes as they
        // are when it is sent (`delivery_for`).
        let roots = scope_roots_of(&principal, store_id, Access::Read);
        let sink = pending.accept().await?;
        self.subscriptions.write().await.add_store_sub(store_id, sink, roots, reports);

        Ok(())
    }

    pub(super) async fn handle_subscribe_node_changes(
        &self,
        pending: PendingSubscriptionSink,
        ext: &Extensions,
        store_id: StoreId,
        node_id: NodeId,
    ) -> SubscriptionResult {
        let principal = principal_of(ext);
        if let Err(e) = authorize(&principal, store_id, Access::Read) {
            pending.reject(e).await;
            return Ok(());
        }
        if let Err(e) = self.reject_if_vault(store_id).await {
            pending.reject(e).await;
            return Ok(());
        }
        if let Err(e) = require_in_scope(&self.reach_of(&principal, store_id).await, node_id, Access::Read) {
            pending.reject(e).await;
            return Ok(());
        }
        info!("Client subscribing to node changes for {}:{}", store_id, node_id);

        // In scope now; every delivery checks again, so a node moved out of
        // the share stops reaching this subscriber.
        let roots = scope_roots_of(&principal, store_id, Access::Read);
        let sink = pending.accept().await?;
        self.subscriptions.write().await.add_node_sub(store_id, node_id, sink, roots);

        Ok(())
    }
}
