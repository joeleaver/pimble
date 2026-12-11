//! Who hears about a change: the store and node subscriptions, the
//! in-process broadcast links listen on ([`LocalChange`]), and the
//! [`Delivery`] that keeps a scoped subscriber to the documents of its
//! scopes.

use std::collections::HashMap;

use http::Extensions;
use pimble_core::{NodeId, StoreId};
use pimble_rpc::dispatch::{PendingSubscriptionSink, SubscriptionMessage, SubscriptionResult, SubscriptionSink};
use pimble_rpc::{NodeContentChangedNotification, StoreChangedNotification, StoreChangeKind, StoreSubscribeOptions, VaultDocId};
use tokio::sync::{broadcast, oneshot};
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
    /// The highest document format the subscriber's build reads (what its
    /// connection announced, docs/FORMAT_GATE_CONTRACT.md section 2). Once
    /// the store's gate format is above it the subscription is ended before
    /// anything more is sent ([`SubscriptionRegistry::send_to`]).
    pub(super) reads: u32,
    /// Whether the subscriber reads `VaultReported` (it asked,
    /// `StoreSubscribeOptions::reports`); one that did not is never sent one.
    pub(super) reports: bool,
    /// Fired when the subscription must end (`remove_store`, or a format
    /// the subscriber does not read): the subscription's method, waiting on
    /// it, ends the subscription with a sentence, so the subscriber sees its
    /// stream end (see [`Subscribed`]).
    pub(super) closing: Option<oneshot::Sender<Ended>>,
}

impl ScopedSink {
    /// End this subscription for `why`, once: its method says so to the
    /// subscriber ([`Subscribed::until_ended`]).
    fn end(&mut self, why: Ended) {
        if let Some(closing) = self.closing.take() {
            let _ = closing.send(why);
        }
    }
}

/// Why the server ended a subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ended {
    /// The store was closed.
    StoreClosed,
    /// The store's gate format rose above what the subscriber reads
    /// (docs/FORMAT_GATE_CONTRACT.md section 4): it is sent nothing more,
    /// and its next call on the store is refused with `-32012`.
    UpdateRequired { format: u32, reads: u32 },
}

/// An accepted subscription, registered: what its method waits on until the
/// subscriber goes or the store is closed.
pub(super) struct Subscribed {
    sink: SubscriptionSink,
    closed: oneshot::Receiver<Ended>,
}

impl Subscribed {
    /// Make a registered sink's waiting half: the sink (a clone, which keeps
    /// the subscription open while the method waits) and the receiver
    /// [`ScopedSink::closing`] fires.
    fn of(sink: &SubscriptionSink) -> (Self, oneshot::Sender<Ended>) {
        let (closing, closed) = oneshot::channel();
        (Self { sink: sink.clone(), closed }, closing)
    }

    /// Wait until the subscriber goes (unsubscribed, or its connection
    /// closed: nothing more to say) or the store `store_id` is closed. A
    /// closed store ends the subscription with an error, the transport's
    /// one way to tell a subscriber its stream has ended (a last
    /// notification carrying it, over jsonrpsee and the worker's session
    /// alike), so no subscription spans two opens of a store, and none sees
    /// two epochs of its structure index (docs/STRUCTURE_INDEX_CONTRACT.md
    /// sections 6.1 and 7). A store whose format the subscriber no longer
    /// reads ends it the same way, with the refusal's sentence
    /// (docs/FORMAT_GATE_CONTRACT.md section 4).
    async fn until_ended(self, store_id: StoreId) -> SubscriptionResult {
        let Self { sink, closed } = self;
        let gone = std::pin::pin!(sink.closed());
        match futures::future::select(gone, closed).await {
            futures::future::Either::Right((Ok(Ended::StoreClosed), _)) => Err(format!("store {store_id} was closed").into()),
            futures::future::Either::Right((Ok(Ended::UpdateRequired { format, reads }), _)) => {
                Err(format!("{} (store {store_id} holds format {format}; this connection reads {reads})", pimble_rpc::UPDATE_REQUIRED_MESSAGE).into())
            }
            // The subscriber went, or its sink was dropped for having gone.
            _ => Ok(()),
        }
    }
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
    /// The store's gate format as the notification is sent
    /// (`StoreManager::gate_format`; `None` for a store not open): a
    /// subscriber that reads less is ended instead of sent it.
    pub(super) format: Option<u32>,
    pub(super) admitted: Vec<(Vec<NodeId>, Form)>,
    pub(super) to_everyone: bool,
    /// A kind only a subscriber that asked for it reads (`VaultReported`,
    /// see `StoreSubscribeOptions`).
    pub(super) reports_only: bool,
}

impl Delivery {
    pub(super) fn everyone() -> Self {
        Self { format: None, admitted: Vec::new(), to_everyone: true, reports_only: false }
    }

    pub(super) fn unscoped_only() -> Self {
        Self { format: None, admitted: Vec::new(), to_everyone: false, reports_only: false }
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

    /// Register a store subscriber, answering what its method waits on
    /// ([`Subscribed::until_ended`]).
    pub(super) fn add_store_sub(&mut self, store_id: StoreId, sink: SubscriptionSink, roots: Option<Vec<NodeId>>, reads: u32, reports: bool) -> Subscribed {
        let (subscribed, closing) = Subscribed::of(&sink);
        self.store_subs.entry(store_id).or_default().push(ScopedSink { sink, roots, reads, reports, closing: Some(closing) });
        subscribed
    }

    /// Register a node subscriber, as [`SubscriptionRegistry::add_store_sub`].
    pub(super) fn add_node_sub(&mut self, store_id: StoreId, node_id: NodeId, sink: SubscriptionSink, roots: Option<Vec<NodeId>>, reads: u32) -> Subscribed {
        let (subscribed, closing) = Subscribed::of(&sink);
        self.node_subs.entry((store_id, node_id)).or_default().push(ScopedSink { sink, roots, reads, reports: false, closing: Some(closing) });
        subscribed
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
    /// (and nothing when there is none to send). A sink whose subscriber
    /// reads less than the store's gate format is sent nothing and ended
    /// (docs/FORMAT_GATE_CONTRACT.md section 4), whatever the notification:
    /// the store has risen past it, so nothing more it would be sent is sure
    /// to be readable, and every call it makes on the store is refused.
    pub(super) async fn send_to(sinks: &mut Vec<ScopedSink>, msg: &SubscriptionMessage, document_only: Option<&SubscriptionMessage>, delivery: &Delivery) {
        let mut closed = Vec::new();
        for (i, scoped) in sinks.iter_mut().enumerate() {
            if scoped.sink.is_closed() {
                closed.push(i);
                continue;
            }
            if let Some(format) = delivery.format.filter(|format| *format > scoped.reads) {
                info!("Ending a subscription that reads format {}: the store is now at {}", scoped.reads, format);
                scoped.end(Ended::UpdateRequired { format, reads: scoped.reads });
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

    /// End every subscription to `store_id` (and to its nodes) whose
    /// subscriber reads less than `format`, as a delivery would
    /// ([`SubscriptionRegistry::send_to`]). For a subscription registered
    /// while the store rose past it: the notification that raised it went
    /// before it was registered, and it is told now rather than at the next.
    pub(super) fn end_below(&mut self, store_id: StoreId, format: u32) {
        let node_lists = self.node_subs.iter_mut().filter(|((sid, _), _)| *sid == store_id).map(|(_, sinks)| sinks);
        let lists = self.store_subs.get_mut(&store_id).into_iter().chain(node_lists);
        for sinks in lists {
            sinks.retain_mut(|scoped| {
                if scoped.reads >= format {
                    return true;
                }
                scoped.end(Ended::UpdateRequired { format, reads: scoped.reads });
                false
            });
        }
    }

    /// The store was closed: every subscription to it, and to its nodes,
    /// ends, and each subscriber is told ([`Subscribed::until_ended`]).
    pub(super) fn remove_store(&mut self, store_id: StoreId) {
        let store_sinks = self.store_subs.remove(&store_id).unwrap_or_default();
        let node_keys: Vec<(StoreId, NodeId)> = self.node_subs.keys().filter(|(sid, _)| *sid == store_id).copied().collect();
        let node_sinks = node_keys.into_iter().flat_map(|key| self.node_subs.remove(&key).unwrap_or_default());
        for mut scoped in store_sinks.into_iter().chain(node_sinks) {
            scoped.end(Ended::StoreClosed);
        }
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
        | StoreChangeKind::AccessChanged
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
        delivery.format = self.gate_format(store_id).await;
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
        Delivery { format: None, admitted, to_everyone: false, reports_only: false }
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
        if let Err(e) = self.require_readable(ext, store_id).await {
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
        let reads = self.peer_reads(ext);
        let sink = pending.accept().await?;
        let subscribed = self.subscriptions.write().await.add_store_sub(store_id, sink, roots, reads, reports);
        self.end_subscriptions_risen_past(store_id).await;
        subscribed.until_ended(store_id).await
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
        if let Err(e) = self.require_readable(ext, store_id).await {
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
        let reads = self.peer_reads(ext);
        let sink = pending.accept().await?;
        let subscribed = self.subscriptions.write().await.add_node_sub(store_id, node_id, sink, roots, reads);
        self.end_subscriptions_risen_past(store_id).await;
        subscribed.until_ended(store_id).await
    }

    /// After a subscription is registered: the store may have risen past
    /// what it reads since the subscription was judged, with nothing sent to
    /// it since (docs/FORMAT_GATE_CONTRACT.md section 4).
    async fn end_subscriptions_risen_past(&self, store_id: StoreId) {
        if let Some(format) = self.gate_format(store_id).await {
            self.subscriptions.write().await.end_below(store_id, format);
        }
    }
}
