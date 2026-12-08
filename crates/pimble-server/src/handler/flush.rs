//! Writing dirty documents to disk: the 750 ms debounce after content
//! edits, and the flush of a store's structure.

use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Duration;

use pimble_core::{NodeId, StoreId};
use pimble_crdt::TreeEdit;
use pimble_rpc::StoreChangeKind;
use tracing::warn;

use super::{now, RpcHandler};

/// How long to wait after a content edit before flushing it to disk. A burst
/// of keystrokes coalesces into at most one flush per window, instead of one
/// per edit. The `modified_at` stamp a person's content edit earns rides the
/// same window (see [`FlushDebouncer`]).
pub(super) const CONTENT_FLUSH_DEBOUNCE: Duration = Duration::from_millis(750);

/// Coalesces content flushes: `apply_edit` marks its store dirty and ensures
/// exactly one flush task is in flight. Edits that land after that task has
/// already drained the pending set are covered by a fresh task on the next
/// `apply_edit` call, since `scheduled` is reset to `false` only once the
/// flush has actually happened.
///
/// The same task stamps `modified_at` on every node a person edited in the
/// window, once each, just before it flushes: a content merge never stamps
/// anything in the store (a link relaying a peer's edit must not), so the
/// stamp is a tree edit of the server's own, and doing it here rather than
/// in `apply_edit` makes it one stamp and one broadcast per node per window
/// instead of one per keystroke.
#[derive(Default)]
pub(super) struct FlushDebouncer {
    pub(super) pending: Mutex<FlushPending>,
    /// Whether a flush task is currently sleeping/running.
    pub(super) scheduled: Mutex<bool>,
}

#[derive(Default)]
pub(super) struct FlushPending {
    /// Stores with content dirty since the last flush.
    pub(super) stores: HashSet<StoreId>,
    /// Nodes a person edited since the last flush, to stamp `modified_at`.
    pub(super) stamps: HashSet<(StoreId, NodeId)>,
}

impl RpcHandler {
    /// Mark `store_id` as having dirty documents and, if no flush task is
    /// already scheduled, spawn one. The task sleeps for
    /// [`CONTENT_FLUSH_DEBOUNCE`], drains whichever stores (and
    /// `modified_at` stamps) are pending at that point, stamps, and flushes
    /// each store in turn. At most one flush task runs at a time; edits that
    /// arrive after the drain (a narrow race) simply schedule a fresh task
    /// on their own next call.
    /// [`RpcHandler::schedule_content_flush`], for the folder watch.
    pub(crate) fn schedule_flush(&self, store_id: StoreId) {
        self.schedule_content_flush(store_id);
    }

    pub(crate) fn schedule_content_flush(&self, store_id: StoreId) {
        self.flush_debouncer.pending.lock().unwrap().stores.insert(store_id);
        self.ensure_flush_scheduled();
    }

    /// A person edited `node_id`'s content: stamp its `modified_at` with the
    /// next debounced flush (see [`FlushDebouncer`]).
    pub(super) fn note_content_edit(&self, store_id: StoreId, node_id: NodeId) {
        {
            let mut pending = self.flush_debouncer.pending.lock().unwrap();
            pending.stores.insert(store_id);
            pending.stamps.insert((store_id, node_id));
        }
        self.ensure_flush_scheduled();
    }

    pub(super) fn ensure_flush_scheduled(&self) {
        {
            let mut scheduled = self.flush_debouncer.scheduled.lock().unwrap();
            if *scheduled {
                return;
            }
            *scheduled = true;
        }
        let handler = self.clone();
        self.runtime.spawn(async move { handler.run_debounced_flush().await });
    }

    /// The flush task: stamp every pending node once, flush every pending
    /// store, then broadcast the stamps as the server's own metadata edits
    /// (`source_client_id: None`, so a link forwards them: the peer's copy
    /// of the document gets the stamp from here, never one of its own).
    pub(super) async fn run_debounced_flush(self) {
        self.runtime.sleep(CONTENT_FLUSH_DEBOUNCE).await;

        let FlushPending { stores, stamps } = {
            let mut pending = self.flush_debouncer.pending.lock().unwrap();
            std::mem::take(&mut *pending)
        };

        let mut stamped: Vec<(StoreId, NodeId, TreeEdit)> = Vec::new();
        {
            let mut manager = self.store_manager.write().await;
            let now = now();
            for (store_id, node_id) in stamps {
                // A node deleted, or a store closed, since the edit: nothing
                // to stamp, and nothing to say about it.
                let Some(edit) = manager.tree_mut(store_id).ok().and_then(|tree| tree.touch_modified(node_id, &now).ok()) else {
                    continue;
                };
                for id in edit.node_ids() {
                    let _ = manager.mark_dirty(store_id, id);
                }
                stamped.push((store_id, node_id, edit));
            }
            for store_id in stores {
                if let Err(e) = manager.flush(store_id).await {
                    warn!("Debounced content flush failed for store {}: {}", store_id, e);
                }
            }
        }

        *self.flush_debouncer.scheduled.lock().unwrap() = false;

        for (store_id, node_id, edit) in stamped {
            self.broadcast_tree_edit(store_id, &edit, &[(node_id, StoreChangeKind::MetadataUpdated { node_id })], None).await;
        }
    }
}
