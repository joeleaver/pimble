//! Writing dirty documents to disk: the 750 ms debounce after content
//! edits, and the flush of a store's structure.

use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Duration;

use http::Extensions;
use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::{NodeId, StoreId};
use pimble_crdt::TreeEdit;
use pimble_host::runtime::Task;
use pimble_rpc::{to_rpc_error, SaveStoreRequest, SaveStoreResponse, StoreChangeKind};
use pimble_store::{StoreError, StoreManager};
use tracing::warn;

use super::reach::Reach;
use super::RpcHandler;
use crate::principal::{authorize, principal_of, Access};

/// How long to wait after a content edit before flushing it to disk. A burst
/// of keystrokes coalesces into at most one flush per window, instead of one
/// per edit. The `modified_at` stamp a person's content edit earns rides the
/// same window (see [`FlushDebouncer`]).
pub(super) const CONTENT_FLUSH_DEBOUNCE: Duration = Duration::from_millis(750);

/// How long after a flush that failed its store is flushed again. What could
/// not be written stays dirty in memory, and nothing else would write it
/// until the store's next edit, which may never come.
const FLUSH_RETRY: Duration = Duration::from_secs(30);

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
    retries: Mutex<FlushRetries>,
}

/// The stores whose last flush failed, and the one task waiting to flush
/// them again.
struct FlushRetries {
    after: Duration,
    stores: HashSet<StoreId>,
    task: Option<Task>,
    /// The server stopped: a restarted one may have the same stores open,
    /// and their files are its to write.
    stopped: bool,
}

impl Default for FlushRetries {
    fn default() -> Self {
        FlushRetries { after: FLUSH_RETRY, stores: HashSet::new(), task: None, stopped: false }
    }
}

#[derive(Default)]
pub(super) struct FlushPending {
    /// Stores with content dirty since the last flush.
    pub(super) stores: HashSet<StoreId>,
    /// Nodes a person edited since the last flush, to stamp `modified_at`.
    pub(super) stamps: HashSet<(StoreId, NodeId)>,
}

impl RpcHandler {
    /// Flush `store_id` now. What could not be written stays in memory and
    /// is tried again while the store is open ([`FLUSH_RETRY`]).
    pub(super) async fn flush_now(&self, manager: &mut StoreManager, store_id: StoreId) -> Result<(), StoreError> {
        let flushed = manager.flush(store_id).await;
        if flushed.is_err() {
            self.retry_flush(store_id);
        }
        flushed
    }

    /// The flush every structural edit ends in. The edit stands in memory
    /// whatever the disk says, so this answers no error: the caller announces
    /// the edit and answers it as done, always, and puts what this answers
    /// in its answer's `unsaved`. That is a sentence when no file holds the
    /// latest of one of `nodes` yet; another document's failure is not this
    /// edit's, and is tried again like any.
    pub(super) async fn flush_edit(&self, manager: &mut StoreManager, store_id: StoreId, nodes: &[NodeId]) -> Option<String> {
        self.flush_said(manager, store_id, nodes, "The change was made").await
    }

    /// [`RpcHandler::flush_edit`] after `node_id` was made. Its parent's list
    /// is not judged: a node whose own file is there is found again without.
    pub(super) async fn flush_made(&self, manager: &mut StoreManager, store_id: StoreId, node_id: NodeId) -> Option<String> {
        self.flush_said(manager, store_id, &[node_id], "The note was made").await
    }

    async fn flush_said(&self, manager: &mut StoreManager, store_id: StoreId, nodes: &[NodeId], done: &str) -> Option<String> {
        let e = self.flush_now(manager, store_id).await.err()?;
        let unsaved = manager.unsaved_nodes(store_id).unwrap_or_default();
        let node_id = nodes.iter().find(|id| unsaved.contains(id))?;
        warn!("An edit of node {} of store {} stands but is on no file yet: {}", node_id, store_id, e);
        Some(format!("{done}, but it could not be saved to disk yet ({e}). Pimble keeps trying while it is open."))
    }

    pub(super) fn retry_flush(&self, store_id: StoreId) {
        let mut retries = self.flush_debouncer.retries.lock().unwrap();
        if retries.stopped {
            return;
        }
        retries.stores.insert(store_id);
        if retries.task.is_some() {
            return;
        }
        let (handler, after) = (self.clone(), retries.after);
        retries.task = Some(self.runtime.spawn(async move {
            handler.runtime.sleep(after).await;
            let stores = {
                let mut retries = handler.flush_debouncer.retries.lock().unwrap();
                retries.task = None;
                std::mem::take(&mut retries.stores)
            };
            for store_id in stores {
                if handler.store_manager.read().await.is_open(store_id) {
                    handler.schedule_content_flush(store_id);
                }
            }
        }));
    }

    /// Flush no store again on this server's own account: it is stopping.
    pub(crate) fn stop_flush_retries(&self) {
        let mut retries = self.flush_debouncer.retries.lock().unwrap();
        retries.stopped = true;
        retries.stores.clear();
        if let Some(task) = retries.task.take() {
            task.abort();
        }
    }

    /// How long a failed flush waits before it is tried again, for a test
    /// that cannot wait [`FLUSH_RETRY`].
    #[doc(hidden)]
    pub fn retry_flushes_after(&self, after: Duration) {
        self.flush_debouncer.retries.lock().unwrap().after = after;
    }

    /// `saveStore`: flush now, and say what is still not on disk.
    pub(super) async fn handle_save_store(&self, ext: &Extensions, request: SaveStoreRequest) -> Result<SaveStoreResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Write)?;
        self.require_readable(ext, request.store_id).await?;
        self.reject_if_vault(request.store_id).await?;

        let mut manager = self.store_manager.write().await;
        let Err(e) = self.flush_now(&mut manager, request.store_id).await else {
            return Ok(SaveStoreResponse::default());
        };
        let reach = Reach::of(&manager, &principal, request.store_id);
        let mut unsaved = manager.unsaved_nodes(request.store_id).map_err(to_rpc_error)?;
        unsaved.retain(|id| reach.as_ref().is_none_or(|reach| reach.require(*id, Access::Read).is_ok()));
        Ok(SaveStoreResponse { unsaved, reason: Some(e.to_string()) })
    }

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
            for (store_id, node_id) in stamps {
                // A node deleted, or a store closed, since the edit: nothing
                // to stamp, and nothing to say about it.
                let Ok(edit) = manager.touch_modified(store_id, node_id).await else {
                    continue;
                };
                stamped.push((store_id, node_id, edit));
            }
            for store_id in stores {
                if let Err(e) = self.flush_now(&mut manager, store_id).await {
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use pimble_host::disk::faulty::{Faulted, FaultyDisk};
    use pimble_host::Disk;
    use pimble_rpc::{CreateNodeRequest, CreateStoreRequest, PimbleApiServer};
    use tokio::sync::RwLock;

    use super::*;

    /// A server that stopped writes no more: another may have the store by
    /// then. One that runs on does write, with nobody editing anything.
    #[tokio::test]
    async fn a_failed_flush_is_tried_again_until_the_server_stops() {
        for stops in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (disk, faults) = FaultyDisk::over(Disk::default());
            let handler = RpcHandler::in_dir(Arc::new(RwLock::new(StoreManager::new().on_disk(disk))), dir.path());
            let ext = crate::service_extensions();
            let path = dir.path().join("t.pimble");
            let store = handler.create_store(&ext, CreateStoreRequest { kind: Default::default(), store_id: None, path: path.clone(), name: "T".into() }).await.unwrap();
            // The folder watch flushes too when it sees the folder change;
            // a stopping server ends it first, as here.
            handler.stop_folder_watches();
            handler.retry_flushes_after(Duration::from_millis(300));

            faults.fail(Faulted::Rename, "/nodes/", usize::MAX);
            let request = CreateNodeRequest {
                store_id: store.store_id,
                parent_id: Some(store.root_node_id),
                node_type: "document".into(),
                title: "Note".into(),
                content: None,
                custom: Default::default(),
                place: Default::default(),
            };
            let made = handler.create_node(&ext, request).await.unwrap();
            assert!(made.unsaved.is_some());
            let node_id = made.node_id;
            if stops {
                handler.stop_flush_retries();
            }
            faults.clear();
            tokio::time::sleep(Duration::from_millis(2500)).await;
            assert_eq!(path.join("nodes").join(format!("{node_id}.yrs")).exists(), !stops, "stops: {stops}");
        }
    }

    /// An edit of a node's metadata stands though its file takes no write
    /// (the share marker, say), so every window is told of it.
    #[tokio::test]
    async fn a_metadata_edit_is_announced_though_it_is_on_no_file_yet() {
        let dir = tempfile::tempdir().unwrap();
        let (disk, faults) = FaultyDisk::over(Disk::default());
        let handler = RpcHandler::in_dir(Arc::new(RwLock::new(StoreManager::new().on_disk(disk))), dir.path());
        let request = CreateStoreRequest { kind: Default::default(), store_id: None, path: dir.path().join("t.pimble"), name: "T".into() };
        let store = handler.create_store(&crate::service_extensions(), request).await.unwrap();
        let mut module = handler.clone().into_rpc();
        module.extensions_mut().insert(crate::Principal::Service);
        let mut heard = module.subscribe_unbounded("pimble_subscribeStoreChanges", (store.store_id,)).await.unwrap();

        faults.fail(Faulted::Rename, "/nodes/", usize::MAX);
        handler.edit_node_metadata(store.store_id, store.root_node_id, |m| m.tags.push("kept".into())).await.unwrap();
        let told = tokio::time::timeout(Duration::from_secs(5), heard.next::<pimble_rpc::StoreChangedNotification>()).await;
        let (told, _) = told.expect("not announced").unwrap().unwrap();
        assert!(matches!(told.change_kind, StoreChangeKind::MetadataUpdated { node_id } if node_id == store.root_node_id), "{told:?}");
    }
}
