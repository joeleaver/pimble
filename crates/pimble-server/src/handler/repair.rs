//! Settling a store's tree after a merged structural update: `Tree::repair`
//! debounced so one peer's edit is applied whole before it is judged, and
//! slowed when repairs keep coming back ([`Repair`], [`Placement`]).

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use pimble_core::{NodeId, StoreId};
use tracing::{info, warn};

use super::indexer::IndexEvent;
use super::RpcHandler;

/// How long a merged structural update waits for the next one before the
/// tree is repaired (see [`Repair::Debounced`]).
pub(super) const REPAIR_DEBOUNCE: Duration = Duration::from_millis(250);

/// Per-store generations for [`RpcHandler::schedule_repair`], the same
/// pattern as `StoreIndexer::content_gen`: a repair task fires only if no
/// newer structural update has arrived while it slept.
#[derive(Default)]
pub(super) struct RepairDebouncer {
    pub(super) generation: Mutex<HashMap<StoreId, u64>>,
    /// Per store, how often each list was repaired lately (see
    /// [`RepairLoops`]).
    pub(super) loops: Mutex<HashMap<StoreId, RepairLoops>>,
}

/// Two devices that hold different states of one document undo each other's
/// repair of the list it is in, for as long as both are connected: one
/// knows the child is deleted and takes it out, the other does not and puts
/// it back (2026-11-19: a share's top list, 13,000 times in 72 minutes,
/// while a member's device lacked a note's tombstone). Repair cannot settle
/// that, since each device is right by what it holds; what settles it is the
/// missing state reaching the other device. So a list repaired
/// [`LOOP_REPAIRS`] times within [`LOOP_WINDOW`] is a loop: it is said in
/// the log, the documents it is about go out again whole, and the store is
/// repaired at most every [`LOOP_DEBOUNCE`] until the window passes quietly.
pub(super) struct RepairLoops {
    pub(super) since: pimble_host::Instant,
    pub(super) counts: HashMap<NodeId, u32>,
    pub(super) slowed_until: Option<pimble_host::Instant>,
    /// The lists already said and sent in this window.
    pub(super) told: HashSet<NodeId>,
}

pub(super) const LOOP_REPAIRS: u32 = 20;

pub(super) const LOOP_WINDOW: Duration = Duration::from_secs(10 * 60);

pub(super) const LOOP_DEBOUNCE: Duration = Duration::from_secs(30);

impl RepairDebouncer {
    /// The wait before a store's next repair, as of `now`.
    pub(super) fn debounce(&self, store_id: StoreId, now: pimble_host::Instant) -> Duration {
        let loops = self.loops.lock().unwrap();
        match loops.get(&store_id).and_then(|l| l.slowed_until) {
            Some(until) if until > now => LOOP_DEBOUNCE,
            _ => REPAIR_DEBOUNCE,
        }
    }

    /// Count a repair that rewrote `lists`; the lists that are looping and
    /// were not yet told about in this window, as of `now`.
    pub(super) fn note(&self, store_id: StoreId, lists: &[NodeId], now: pimble_host::Instant) -> Vec<NodeId> {
        let mut loops = self.loops.lock().unwrap();
        let l = loops.entry(store_id).or_insert_with(|| RepairLoops { since: now, counts: HashMap::new(), slowed_until: None, told: HashSet::new() });
        if now.duration_since(l.since) > LOOP_WINDOW {
            l.since = now;
            l.counts.clear();
            l.told.clear();
        }
        let mut fresh = Vec::new();
        for &list in lists {
            let count = l.counts.entry(list).or_insert(0);
            *count += 1;
            if *count >= LOOP_REPAIRS {
                l.slowed_until = Some(now + LOOP_WINDOW);
                if l.told.insert(list) {
                    fresh.push(list);
                }
            }
        }
        fresh
    }
}

/// Whether `apply_node_update_from` judges where an update puts things.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Placement {
    /// A client's own edit: refused, before it is merged and under the same
    /// write lock, when it would put something inside an internal node
    /// (docs/THEMES_CONTRACT.md section 3.1a), so no other update lands
    /// between the judgement and the merge.
    Judged,
    /// A relayed edit (a sync or vault link's), judged where it was made.
    Relayed,
}

/// When the tree is repaired after a merged update touched `node` or
/// `children` (docs/NODE_DOCUMENT_CONTRACT.md section 2). One peer's tree
/// edit is several documents' updates, and they arrive one at a time: a
/// repair run between two of them judges a half-applied edit. The bad case
/// is a deletion, where a descendant whose ancestor's tombstone has arrived
/// but whose own has not is an orphan, and decision 9's answer to an orphan
/// is a new parent written into its document, an edit that then propagates.
/// So no repair runs per update; it runs once the updates have stopped.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Repair {
    /// Repair once no structural update has landed for [`REPAIR_DEBOUNCE`]:
    /// the live path, where the few updates of one edit arrive within
    /// microseconds of each other.
    Debounced,
    /// Repair nothing now; the caller runs `repair_store_tree` itself once
    /// its whole batch is applied (a reconcile: possibly thousands of
    /// documents, with round trips between batches that no debounce window
    /// should be trusted to cover).
    Later,
}

impl RpcHandler {
    /// Repair `store_id`'s tree once no structural update has landed for
    /// [`REPAIR_DEBOUNCE`] (see [`Repair`]).
    pub(crate) fn schedule_repair(&self, store_id: StoreId) {
        let generation = {
            let mut gens = self.repairs.generation.lock().unwrap();
            let g = gens.entry(store_id).or_insert(0);
            *g += 1;
            *g
        };
        let handler = self.clone();
        self.runtime.spawn(async move {
            handler.runtime.sleep(handler.repairs.debounce(store_id, handler.runtime.now())).await;
            let still_current = handler.repairs.generation.lock().unwrap().get(&store_id).copied() == Some(generation);
            if still_current {
                handler.repair_store_tree(store_id).await;
            }
        });
    }

    /// Repair `store_id`'s tree (see `Tree::repair`) if it needs it, then
    /// flush, broadcast, and re-index exactly like any other structural
    /// change (docs/history/HARDENING_CONTRACT.md decision 9). Called at
    /// `openStore`, after a reconcile, and (debounced) after merged
    /// structural updates. `None` (nothing to repair) is by far the common
    /// case, and costs one cheap read-only pass over the tree. Logs and
    /// returns on error rather than failing its caller's RPC — like search
    /// indexing, this is best-effort upkeep, not a precondition for the
    /// operation that triggered it.
    pub(crate) async fn repair_store_tree(&self, store_id: StoreId) {
        let repair = {
            let mut manager = self.store_manager.write().await;
            match manager.repair_tree(store_id).await {
                Ok(repair) => repair,
                Err(e) => {
                    warn!("Tree repair failed for store {}: {}", store_id, e);
                    return;
                }
            }
        };
        let Some(repair) = repair else {
            return;
        };

        let flushed = self.flush_now(&mut *self.store_manager.write().await, store_id).await;
        if let Err(e) = flushed {
            warn!("Failed to flush store {} after tree repair: {}", store_id, e);
        }
        info!("Repaired tree for store {}: {} document(s) touched", store_id, repair.touched.len());

        let looping = self.repairs.note(store_id, &repair.node_ids(), self.runtime.now());
        if !looping.is_empty() {
            let resend = {
                let manager = self.store_manager.read().await;
                let lists: HashSet<NodeId> = looping.iter().copied().collect();
                let mut ids = looping.clone();
                if let Ok(tree) = manager.tree(store_id) {
                    ids.extend(tree.documents_under(&lists));
                }
                ids
            };
            warn!(
                "Tree repair for store {} keeps rewriting the list of {}: another device holds a different state of what is in it and undoes each repair. Sending {} document(s) out again whole, and repairing this store at most every {} s for the next {} minutes",
                store_id,
                looping.iter().map(|id| id.to_string()).collect::<Vec<_>>().join(", "),
                resend.len(),
                LOOP_DEBOUNCE.as_secs(),
                LOOP_WINDOW.as_secs() / 60
            );
            self.share_command(store_id, crate::share::ShareCommand::Resend(resend)).await;
        }

        // `source_client_id: None`, like any change with no single originating
        // client, so a sync link forwards it rather than treating it as its
        // own echo.
        self.broadcast_tree_edit(store_id, &repair, &[], None).await;

        // A repair only ever reassigns a node's parent or reorders/fixes a
        // children list, never removes a node entry — every touched id is
        // still there to upsert.
        for node_id in repair.node_ids() {
            self.enqueue_index_event(store_id, IndexEvent::Upsert(node_id)).await;
        }
    }
}
