//! Upkeep on the vault link: the scope sets a pass publishes and the
//! wraps it gives each document under a share.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use pimble_core::{NodeId, ShareMarker, StoreId};
use pimble_rpc::{Scope, StoreChangeKind};
use tokio::sync::{oneshot, Notify};
use pimble_host::{Instant, Runtime};
use tracing::{debug, info};
use uuid::Uuid;

use crate::handler::{plain_scope, LocalChange, RpcHandler};
use crate::vault_link::LinkSession;

use super::{UPKEEP_DEBOUNCE, UPKEEP_MAX_WAIT, PASS_BUDGET, UPKEEP_RETRY, UPKEEP_MAX_RETRY, markers_in, holds_whole_store};
use super::status::Reach;
use super::wraps::{retire, settle, settle_picture, Settle};

/// What a `cloudShare*` RPC asks of the upkeep in the link's task.
pub(crate) enum ShareCommand {
    /// Run a pass now (a node was just shared, a share key just arrived),
    /// and say when it has run.
    PassNow(Option<oneshot::Sender<()>>),
    /// The share rooted at `root` is being stopped: stop publishing it and
    /// take its scope off the hosted server. Answers whether every document
    /// of the scope is wrapped under the store key, which is what says the
    /// share key can be dropped without losing anything a member made.
    Retire { root: NodeId, done: oneshot::Sender<Result<bool, String>> },
    /// Send these documents out again whole (the link serves this itself:
    /// a tree repair that keeps undoing another device's, see
    /// `RepairLoops` in the handler).
    Resend(Vec<NodeId>),
    /// Read these documents' logs again from the start (the link serves
    /// this itself too): their files here were written over with older
    /// copies (docs/DOCS_AT_REST_CONTRACT.md section 5), and what the logs
    /// hold before this device's read position is what was lost.
    ReadAgain(Vec<NodeId>),
}

/// Resolves when `due` comes on `runtime`'s clock; never, without one.
pub(crate) async fn until(runtime: &Runtime, due: Option<Instant>) {
    match due {
        Some(due) => runtime.sleep_until(due).await,
        None => std::future::pending().await,
    }
}

/// One share as a pass sees it: its root's marker and the documents under it.
struct SharePlan {
    root: NodeId,
    marker: ShareMarker,
    /// The scope to publish, without the root (which is in its own scope
    /// whether or not the set lists it).
    docs: HashSet<NodeId>,
}

/// What this device's tree says is shared. `None` on a device that keeps
/// no shares up (a share's own recipient, a reader).
///
/// A scope is what a member scoped to the root would reach in a plain
/// store (`plain_scope`): the live subtree, and every held document whose
/// stored parent chain leads into it, tombstones above all. A deleted
/// document has to stay in the set: a recipient that was offline for the
/// delete would otherwise never be sent the tombstone, keep a live node its
/// parent's list no longer names, and its repair would list it again, for
/// the owner's repair to unlist, for ever.
async fn plan(handler: &RpcHandler, store_id: StoreId) -> Option<Vec<SharePlan>> {
    let manager = handler.store_manager_handle();
    let manager = manager.read().await;
    if !holds_whole_store(&manager, store_id) {
        return None;
    }
    let tree = manager.tree(store_id).ok()?;
    Some(
        markers_in(tree)
            .into_iter()
            .map(|(root, marker)| {
                let mut docs = plain_scope(tree, &[root]);
                docs.remove(&root);
                SharePlan { root, marker, docs }
            })
            .collect(),
    )
}

/// The set to publish for a root: never smaller than what the hosted
/// server already holds of it (docs/MOVE_CONTRACT.md, "Repair": "a
/// published scope set is the union of what it was and what the root
/// reaches now"). This device's own tree can compute a smaller reach than
/// a member already holds — a vandalized `parent_id` that also unlists a
/// node leaves nothing in this device's tree pointing at it, and another
/// owner device can be mid-sync — so a pass grows the remote's own account
/// of the scope instead of replacing it with what this pass alone can
/// see. Only stopping the share may shrink it (`retire`, which empties it
/// outright).
pub(super) fn grown_scope(remote: &HashSet<NodeId>, computed: &HashSet<NodeId>) -> HashSet<NodeId> {
    computed.union(remote).copied().collect()
}

/// The state of a store's share upkeep in its vault link's task. Lives as
/// long as the link's task; what it learned of the remote is forgotten at
/// every connect.
pub(crate) struct Upkeep {
    /// The clock a pass is due by.
    runtime: Runtime,
    due: Option<Instant>,
    /// When the run of changes the pending pass waits out began.
    first_noted: Option<Instant>,
    /// The fullest set known published for each root this connection, so
    /// an unchanged scope is not sent again by every pass: `None` (no
    /// entry) until a root has something new to publish, at which point it
    /// is seeded from the hosted server's own account of the scope and
    /// grown (`grown_scope`), never replaced by a smaller one. Cleared at
    /// every connect, since a pass that finds nothing new to add simply
    /// does not publish, and the remote's own account, read again the next
    /// time there is something new, is always at least as current as this.
    published: HashMap<NodeId, HashSet<NodeId>>,
    /// Roots being stopped: not published again, even though the marker is
    /// still there for a moment (the scope goes first, the marker second).
    retired: HashSet<NodeId>,
    /// Whether the account owns the store, read at connect.
    owner: Option<bool>,
    /// The roots the last pass found, to tell a marker that went.
    roots: HashSet<NodeId>,
    /// A pass that ran out of its budget goes on where it stopped: what
    /// this round has looked at already, and what it found still owed. A
    /// document is looked at once a round, so one that stays owed cannot
    /// use up every slice's budget and keep the rest from their turn.
    round: Round,
    /// How long until the next look at what a pass left owed.
    retry_wait: Duration,
    /// Pictures whose keys are wrapped for every share naming them this
    /// connection, and those known added to each root's scope
    /// (docs/IMAGES_CONTRACT.md "Replication"). A picture never changes, so
    /// once is enough per connection.
    pictures_wrapped: HashMap<pimble_core::BlobId, HashSet<Uuid>>,
    pictures_published: HashMap<NodeId, HashSet<pimble_core::BlobId>>,
}

#[derive(Default)]
struct Round {
    settled: HashSet<NodeId>,
    rekeys_tried: HashSet<NodeId>,
    unsettled: HashSet<NodeId>,
}

impl Upkeep {
    pub(crate) fn new(runtime: Runtime) -> Self {
        Self { runtime, due: None, first_noted: None, published: HashMap::new(), retired: HashSet::new(), owner: None, roots: HashSet::new(), round: Round::default(), retry_wait: UPKEEP_RETRY, pictures_wrapped: HashMap::new(), pictures_published: HashMap::new() }
    }

    pub(crate) fn due(&self) -> Option<Instant> {
        self.due
    }

    /// A connection is up and reconciled: a pass is due at once.
    pub(crate) fn connected(&mut self, handler: &RpcHandler, store_id: StoreId, owner: Option<bool>) {
        self.published.clear();
        self.retired.clear();
        self.pictures_wrapped.clear();
        self.pictures_published.clear();
        self.round = Round::default();
        self.retry_wait = UPKEEP_RETRY;
        self.owner = owner;
        if let Some(owner) = owner {
            handler.shares().set_owner(store_id, owner);
        }
        self.first_noted = None;
        self.due = Some(self.runtime.now());
    }

    /// A pass failed: another one before long.
    pub(crate) fn retry_later(&mut self) {
        self.due = Some(self.runtime.now() + self.retry_wait);
        self.retry_wait = (self.retry_wait * 2).min(UPKEEP_MAX_RETRY);
    }

    /// The link dropped: every share of the store is offline with it.
    pub(crate) async fn link_down(&mut self, handler: &RpcHandler, store_id: StoreId) {
        self.due = None;
        self.first_noted = None;
        for root in handler.shares().roots_of(store_id) {
            handler.shares().set_reach(handler, store_id, root, Reach::Offline).await;
        }
    }

    /// A local change went by. One that may have changed what is under a
    /// share (structure, or metadata, where markers live) makes a pass due
    /// a second after the last of them.
    pub(crate) fn note(&mut self, store_id: StoreId, change: &LocalChange) {
        self.note_at(self.runtime.now(), store_id, change);
    }

    pub(super) fn note_at(&mut self, now: Instant, store_id: StoreId, change: &LocalChange) {
        let LocalChange::Store(notif) = change else { return };
        if notif.store_id != store_id {
            return;
        }
        match notif.change_kind {
            StoreChangeKind::NodeCreated { .. }
            | StoreChangeKind::NodeDeleted { .. }
            | StoreChangeKind::NodeMoved { .. }
            | StoreChangeKind::MetadataUpdated { .. }
            | StoreChangeKind::AttachmentChanged { .. }
            | StoreChangeKind::TreeStructure { .. }
            // A picture put in a shared node's text or on its canvas is
            // the share's to read (docs/IMAGES_CONTRACT.md "Replication").
            // A pass that finds nothing new is in memory only.
            | StoreChangeKind::ContentUpdated { .. } => {}
            StoreChangeKind::SyncStateChanged { .. }
            | StoreChangeKind::MountStateChanged { .. }
            | StoreChangeKind::ShareStateChanged { .. }
            | StoreChangeKind::SharesEnded { .. }
            | StoreChangeKind::AccessChanged
        | StoreChangeKind::PeopleChanged
        | StoreChangeKind::IndexStateChanged { .. }
            | StoreChangeKind::VaultAppended { .. }
            | StoreChangeKind::VaultReported { .. } => return,
        }
        self.retry_wait = UPKEEP_RETRY;
        let first = *self.first_noted.get_or_insert(now);
        let debounced = (now + UPKEEP_DEBOUNCE).min(first + UPKEEP_MAX_WAIT);
        // Never later than a pass that is due already for another reason.
        self.due = Some(self.due.map_or(debounced, |due| if due < now { due } else { debounced }));
    }

    /// One pass: for every share this device's tree holds, the wraps its
    /// documents lack, then its scope. Wraps first, so a document is
    /// readable by the time the scope says it may be fetched. An error is
    /// the connection's; one document the remote refuses is left for later.
    pub(crate) async fn run(&mut self, link: &mut LinkSession<'_>, sweep_kick: &Notify) -> anyhow::Result<()> {
        self.due = None;
        self.first_noted = None;
        if self.owner == Some(false) {
            return Ok(());
        }
        let store_id = link.store_id();
        let Some(shares) = plan(link.handler(), store_id).await else { return Ok(()) };

        // A marker that went (stopped on another device, or deleted) takes
        // its share's upkeep with it.
        let roots: HashSet<NodeId> = shares.iter().map(|share| share.root).collect();
        for gone in self.roots.difference(&roots) {
            link.handler().shares().forget(store_id, *gone);
        }
        self.published.retain(|root, _| roots.contains(root));
        self.retired.retain(|root| roots.contains(root));
        self.roots = roots;
        if shares.is_empty() {
            return Ok(());
        }

        // The share keys each document wants a wrap under: one per share it
        // is in (nested and overlapping shares are just more wraps).
        let mut wanted: HashMap<NodeId, Vec<Uuid>> = HashMap::new();
        for share in shares.iter().filter(|share| !self.retired.contains(&share.root)) {
            for doc in share.docs.iter().chain(std::iter::once(&share.root)) {
                wanted.entry(*doc).or_default().push(share.marker.key_id);
            }
        }
        let mut wanted: Vec<(NodeId, Vec<Uuid>)> = wanted.into_iter().collect();
        wanted.sort_by_key(|(id, _)| id.to_string());

        // A marker that came through replication names a key this device
        // may not hold yet: the sweep fetches the owner's own envelope of it.
        let mut wants_key = false;
        for share in &shares {
            wants_key |= link.handler().keystore().store_key(store_id, share.marker.key_id).await.is_none();
        }
        let mut out_of_budget = false;
        for (doc, share_keys) in wanted {
            if self.round.settled.contains(&doc) {
                continue;
            }
            if link.calls() >= PASS_BUDGET {
                out_of_budget = true;
                break;
            }
            if let Settle::NotYet { wants_key: key } = settle(link, doc, &share_keys, true).await? {
                self.round.unsettled.insert(doc);
                wants_key |= key;
            }
            self.round.settled.insert(doc);
        }
        // A document given a data key by an earlier pass whose snapshot is
        // still owed (see `LinkSession::give_data_key`).
        for doc in link.rekeying() {
            if out_of_budget || self.round.rekeys_tried.contains(&doc) {
                continue;
            }
            if link.calls() >= PASS_BUDGET {
                out_of_budget = true;
                break;
            }
            if !link.finish_rekey(doc).await? {
                self.round.unsettled.insert(doc);
            }
            self.round.rekeys_tried.insert(doc);
        }
        if wants_key {
            sweep_kick.notify_one();
        }
        if out_of_budget {
            // More to wrap: the loop turns once, and the pass goes on. No
            // scope is published before its documents are readable.
            for share in shares.iter().filter(|share| !self.retired.contains(&share.root)) {
                link.handler().shares().set_reach(link.handler(), store_id, share.root, Reach::Pending).await;
            }
            self.due = Some(self.runtime.now() + Duration::from_millis(50));
            return Ok(());
        }
        let unsettled = std::mem::take(&mut self.round).unsettled;
        let pictures_owed = self.pictures(link, &shares).await?;

        for share in &shares {
            if self.retired.contains(&share.root) {
                continue;
            }
            // Nothing new to publish when what this pass can see is
            // already inside what is known published: skip the remote
            // read too, so a quiet share costs nothing per pass.
            let known = self.published.get(&share.root);
            if !known.is_some_and(|known| share.docs.is_subset(known)) {
                // Something in this device's reach is not yet known
                // published. Read the hosted server's own account back and
                // grow it (`grown_scope`) rather than replacing it: another
                // owner device may have published documents this device's
                // own tree does not reach right now.
                let remote: HashSet<NodeId> = link
                    .client()
                    .get_scopes(store_id)
                    .await
                    .map_err(|e| anyhow::anyhow!("remote getScopes for {} failed: {}", share.root, e))?
                    .into_iter()
                    .find(|scope| scope.root == share.root)
                    .map(|scope| scope.doc_ids.into_iter().collect())
                    .unwrap_or_default();
                let grown = grown_scope(&remote, &share.docs);
                let mut doc_ids: Vec<NodeId> = grown.iter().copied().collect();
                doc_ids.sort_by_key(|id| id.to_string());
                // Which of them are discussions, and on what: what a
                // commenter may write (docs/DISCUSSIONS_CONTRACT.md section 7).
                let discussions: Vec<(NodeId, NodeId)> = {
                    let manager = link.handler().store_manager_handle();
                    let manager = manager.read().await;
                    match manager.tree(store_id) {
                        Ok(tree) => doc_ids
                            .iter()
                            .filter_map(|id| {
                                let fields = tree.live_fields(*id).ok()?;
                                (fields.node_type == pimble_core::node_types::DISCUSSION).then_some((*id, fields.attached_to?))
                            })
                            .collect(),
                        Err(_) => Vec::new(),
                    }
                };
                let scope = Scope { root: share.root, doc_ids };
                match link.client().set_scope_with_discussions(store_id, scope, false, discussions).await {
                    Ok(()) => {
                        debug!("Share {} of store {}: published a scope of {} document(s)", share.root, store_id, grown.len());
                        self.published.insert(share.root, grown);
                    }
                    // Not an owner after all (the rows could not be read at
                    // connect, or the role changed since): not this
                    // device's to keep up.
                    Err(e) if is_forbidden(&e) => {
                        info!("Store {}: the hosted server takes no scope from this account ({}); leaving its shares to their owner", store_id, e);
                        self.owner = Some(false);
                        link.handler().shares().set_owner(store_id, false);
                        return Ok(());
                    }
                    Err(e) => return Err(anyhow::anyhow!("remote setScope for {} failed: {}", share.root, e)),
                }
            }
            let settled = !share.docs.iter().chain(std::iter::once(&share.root)).any(|doc| unsettled.contains(doc));
            link.handler().shares().set_reach(link.handler(), store_id, share.root, if settled { Reach::Settled } else { Reach::Pending }).await;
        }

        if unsettled.is_empty() && !pictures_owed {
            self.retry_wait = UPKEEP_RETRY;
        } else {
            self.retry_later();
        }
        Ok(())
    }

    /// The shares' pictures (docs/IMAGES_CONTRACT.md "Replication"): every
    /// blob a document under a share names gets its data key wrapped under
    /// that share's key, and then joins the share's scope, the same two
    /// steps a document entering a share takes, in that order. Answers
    /// whether something is still owed: a picture not on the twin yet (this
    /// store's own link uploads it), or a share key not held here.
    async fn pictures(&mut self, link: &mut LinkSession<'_>, shares: &[SharePlan]) -> anyhow::Result<bool> {
        let store_id = link.store_id();
        let mut owed = false;
        let mut wanted: HashMap<pimble_core::BlobId, Vec<Uuid>> = HashMap::new();
        let mut per_root: Vec<(NodeId, HashSet<pimble_core::BlobId>)> = Vec::new();
        for share in shares.iter().filter(|share| !self.retired.contains(&share.root)) {
            let docs: Vec<NodeId> = share.docs.iter().copied().chain(std::iter::once(share.root)).collect();
            let named = link.handler().pictures_named(store_id, Some(&docs)).await;
            for blob in named.keys() {
                wanted.entry(*blob).or_default().push(share.marker.key_id);
            }
            per_root.push((share.root, named.into_keys().collect()));
        }
        let mut ready: HashSet<pimble_core::BlobId> = HashSet::new();
        for (blob, share_keys) in wanted {
            let mut want: Vec<Uuid> = vec![link.link_key_id()];
            want.extend(share_keys.iter().filter(|key| **key != link.link_key_id()));
            if self.pictures_wrapped.get(&blob).is_some_and(|done| want.iter().all(|key| done.contains(key))) {
                ready.insert(blob);
                continue;
            }
            match settle_picture(link, blob, &want).await? {
                true => {
                    self.pictures_wrapped.insert(blob, want.into_iter().collect());
                    ready.insert(blob);
                }
                false => owed = true,
            }
        }
        for (root, blobs) in per_root {
            let known = self.pictures_published.entry(root).or_default();
            let new: Vec<pimble_core::BlobId> = blobs.iter().filter(|blob| ready.contains(blob) && !known.contains(blob)).copied().collect();
            if new.is_empty() {
                continue;
            }
            link.client()
                .add_scope_blobs(store_id, root, new.clone())
                .await
                .map_err(|e| anyhow::anyhow!("remote addScopeBlobs for {} failed: {}", root, e))?;
            debug!("Share {} of store {}: {} picture(s) added to its scope", root, store_id, new.len());
            known.extend(new);
        }
        Ok(owed)
    }

    pub(crate) async fn command(&mut self, link: &mut LinkSession<'_>, command: ShareCommand, sweep_kick: &Notify) -> anyhow::Result<()> {
        match command {
            ShareCommand::PassNow(done) => {
                let result = self.run(link, sweep_kick).await;
                if let Some(done) = done {
                    let _ = done.send(());
                }
                result
            }
            // The link answers this before it reaches the upkeep.
            ShareCommand::Resend(_) | ShareCommand::ReadAgain(_) => Ok(()),
            ShareCommand::Retire { root, done } => {
                // Asked while no connection was up and given up on since:
                // the RPC told its caller nothing was changed, so nothing is.
                if done.is_closed() {
                    return Ok(());
                }
                self.retired.insert(root);
                self.published.remove(&root);
                match retire(link, root).await {
                    Ok(all_wrapped) => {
                        let _ = done.send(Ok(all_wrapped));
                        Ok(())
                    }
                    Err(e) => {
                        self.retired.remove(&root);
                        let _ = done.send(Err(e.to_string()));
                        Err(e)
                    }
                }
            }
        }
    }
}

fn is_forbidden(error: &pimble_client::ClientError) -> bool {
    error.is_forbidden()
}
