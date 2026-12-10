//! A store's search index over its life: opening it in the background
//! (waiting out another process's lock), reindexing in batches, announcing
//! its state, releasing it, and rebuilding it from nothing.

use std::collections::{HashMap, HashSet};
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use pimble_core::{IndexState, NodeId, StoreId};
use pimble_rpc::StoreChangeKind;
use pimble_search::{IndexNode, SearchIndex};
#[cfg(not(target_arch = "wasm32"))]
use pimble_search::SearchError;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use super::indexer::{
    build_index_node, IndexEvent, IndexHandle, PendingIndex, StoreIndexer, INDEX_PROGRESS_EVERY, NEXT_INDEX_OPEN,
};
#[cfg(not(target_arch = "wasm32"))]
use super::indexer::{INDEX_LOCK_RETRY, INDEX_LOCK_RETRY_HELD, INDEX_LOCK_WAIT};
use super::RpcHandler;

impl RpcHandler {
    /// Whether indexes open with semantic search: the warm-up's answer once
    /// it has one, else what the handler was made with.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(super) async fn semantic(&self) -> bool {
        match &self.semantic_warmup {
            Some((rx, wanted)) => {
                wanted.notify_one();
                let mut rx = rx.clone();
                let answer = match rx.wait_for(|answer| answer.is_some()).await {
                    Ok(answer) => answer.unwrap_or(false),
                    Err(_) => false,
                };
                answer
            }
            None => self.semantic_available,
        }
    }

    /// Send an [`IndexEvent`] to `store_id`'s indexing task, if one is open.
    /// A store with indexing not (yet) available (index open/rebuild failed)
    /// silently has no handle and this is a no-op — search over that store
    /// just returns nothing until the next successful open.
    pub(crate) async fn enqueue_index_event(&self, store_id: StoreId, event: IndexEvent) {
        let indexes = self.indexes.read().await;
        if let Some(handle) = indexes.get(&store_id) {
            // An unbounded channel only fails to send if the receiving task
            // has ended (e.g. a race with `closeStore`); harmless to drop.
            let _ = handle.events.send(event);
            return;
        }
        // An index on its way (docs/STARTUP_CONTRACT.md): queued, and taken
        // in order once it is installed, after its rebuild if it has one.
        if let Some(pending) = self.pending_indexes.lock().unwrap().get(&store_id) {
            let _ = pending.tx.send(event);
        }
    }

    /// The directory a store's search index lives in:
    /// `<state dir>/index/rhypedb/`, this computer's own and never in the
    /// store's folder (docs/STORE_FOLDERS_CONTRACT.md rule 1: two computers
    /// opening one folder through a sync tool wrote one index, lock contention
    /// at best, seen 2026-11-18). Only local stores have one.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) async fn index_dir_for(&self, store_id: StoreId) -> anyhow::Result<PathBuf> {
        use pimble_core::StoreLocation;
        let manager = self.store_manager.read().await;
        let store = manager.get_store_info(store_id)?;
        match store.location {
            StoreLocation::Local { path } => match manager.state_dir(store_id) {
                Some(state_dir) => Ok(state_dir.join("index").join("rhypedb")),
                // A manager without a state root (never a server's).
                None => Ok(path.join("index").join("rhypedb")),
            },
            StoreLocation::Remote { .. } | StoreLocation::Mounted { .. } => {
                anyhow::bail!("store {} has no local directory; it has no local search index", store_id)
            }
        }
    }

    /// Wrap an opened [`SearchIndex`] in a fresh [`StoreIndexer`] task and
    /// install it as `store_id`'s current [`IndexHandle`], replacing (and
    /// thereby stopping) any previous one for that store. The previous
    /// handle, if any, is dropped without being shut down first — every
    /// caller of `install_index_handle` has already removed and shut down
    /// whatever was there (`open_index_for_store`'s own callers never race
    /// it, and `rebuild_store_index` calls `shutdown_index` explicitly).
    pub(super) async fn install_index_handle(&self, store_id: StoreId, index: Arc<SearchIndex>) {
        let (tx, rx) = mpsc::unbounded_channel();
        self.install_index_handle_with(store_id, index, tx, rx).await;
    }

    /// [`Self::install_index_handle`] with the channel the index's events
    /// were already queued on while it was on its way (`PendingIndex`).
    pub(super) async fn install_index_handle_with(
        &self,
        store_id: StoreId,
        index: Arc<SearchIndex>,
        tx: mpsc::UnboundedSender<IndexEvent>,
        rx: mpsc::UnboundedReceiver<IndexEvent>,
    ) {
        let debounce_tasks = Arc::new(tokio::sync::Mutex::new(pimble_host::TaskSet::new()));
        let indexer = Arc::new(StoreIndexer {
            store_id,
            index: Arc::clone(&index),
            store_manager: Arc::clone(&self.store_manager),
            runtime: self.runtime.clone(),
            content_gen: Mutex::new(HashMap::new()),
            debounce_tasks: Arc::clone(&debounce_tasks),
        });
        let main_task = self.runtime.spawn(indexer.run(rx));
        self.indexes.write().await.insert(store_id, IndexHandle { index, events: tx, main_task, debounce_tasks });
    }

    /// Shut an [`IndexHandle`] down completely: by the time this returns, no
    /// task anywhere holds its `Arc<SearchIndex>` (docs/history/HARDENING_CONTRACT.md
    /// decision 12) — the fix for the flaky
    /// `reopening_a_store_preserves_its_search_index`, whose real cause was
    /// this never having been guaranteed before: `closeStore` dropped the
    /// `IndexHandle`, which only *starts* `StoreIndexer::run` winding down
    /// (its channel closing) without waiting for that to finish, and never
    /// touched debounced upsert tasks at all — both `run` and any number of
    /// them could still be mid-flight, each holding its own clone of the
    /// `Arc<SearchIndex>`, when an immediate reopen tried to open the same
    /// rhypedb directory again.
    ///
    /// Order matters: dropping `events` first lets `run` drain whatever was
    /// already buffered (which can itself spawn fresh debounce tasks) and
    /// exit; only once `run` has actually finished can spawning of further
    /// debounce tasks be ruled out, which is what makes clearing
    /// `debounce_tasks` afterward exhaustive rather than racing new arrivals.
    /// Debounce tasks are aborted rather than awaited to their natural
    /// completion — there is no reason to sit out a content re-index's
    /// debounce window just because the store is closing.
    pub(super) async fn shutdown_index(handle: IndexHandle) {
        drop(handle.events);
        handle.main_task.await;

        let mut tasks = handle.debounce_tasks.lock().await;
        tasks.abort_all();
        tasks.join_all().await;
    }

    /// Every node of `store_id` to index, in walk order from its root (mount
    /// nodes are indexed themselves but not descended into: their children
    /// belong to another store), read from the documents alone, under the
    /// manager's lock once and briefly.
    pub(super) async fn nodes_to_index(&self, store_id: StoreId) -> anyhow::Result<Vec<NodeId>> {
        let manager = self.store_manager.read().await;
        let root_id = manager.root_node_id(store_id)?;
        let tree = manager.tree(store_id)?;
        // A freshly added remote store has a root id in its manifest but no
        // documents until its first reconcile: nothing to index yet, and not
        // an error. The reconcile's updates feed the index.
        let mut ids = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![root_id];
        while let Some(node_id) = stack.pop() {
            if !seen.insert(node_id) {
                continue;
            }
            let Some(entry) = tree.entry(node_id) else { continue };
            ids.push(node_id);
            let is_mount = entry.fields.as_ref().is_some_and(|f| f.node_type == pimble_core::node_types::MOUNT);
            if !is_mount {
                let mut children: Vec<NodeId> = entry.raw_children.iter().flatten().copied().collect();
                children.reverse();
                stack.extend(children);
            }
        }
        Ok(ids)
    }

    /// Upsert every node of `store_id` into `index`, a batch at a time: the
    /// manager's lock is held only to read a batch, and the index is written
    /// on a blocking thread, so edits and every other store go on meanwhile
    /// (the rebuild that held a store's open for ten seconds, 2026-11-20).
    /// How far it is is announced now and then (`IndexState::Rebuilding`);
    /// `wanted` is asked
    /// between batches and `None` answers that it stopped being wanted (the
    /// store closed). Returns the count indexed.
    pub(super) async fn reindex_in_batches(
        &self,
        store_id: StoreId,
        index: &Arc<SearchIndex>,
        wanted: &(dyn Fn() -> bool + Send + Sync),
    ) -> anyhow::Result<Option<usize>> {
        const BATCH: usize = 32;
        let ids = self.nodes_to_index(store_id).await?;
        let total = ids.len();
        self.announce_index_state(store_id, IndexState::Rebuilding { done: 0, total }).await;
        let mut done = 0usize;
        let mut said = self.runtime.now();
        for batch in ids.chunks(BATCH) {
            if !wanted() {
                return Ok(None);
            }
            let nodes: Vec<IndexNode> = {
                // Each document at rest is read, indexed and dropped: the
                // backfill passes over the store one document at a time.
                let manager = self.store_manager.read().await;
                let mut nodes = Vec::with_capacity(batch.len());
                for id in batch {
                    if let Ok(node) = manager.get_node(store_id, *id).await {
                        nodes.push(build_index_node(store_id, &node));
                    }
                }
                nodes
            };
            let index = Arc::clone(index);
            self.runtime
                .run_heavy(move || -> pimble_search::Result<()> {
                    for node in &nodes {
                        index.upsert(node)?;
                    }
                    Ok(())
                })
                .await??;
            done += batch.len();
            if self.runtime.elapsed(said) >= INDEX_PROGRESS_EVERY {
                said = self.runtime.now();
                self.announce_index_state(store_id, IndexState::Rebuilding { done, total }).await;
            }
        }
        Ok(Some(done))
    }

    /// What `store_id`'s index is doing on this device (ready when it has
    /// none here).
    pub(crate) fn index_state_of(&self, store_id: StoreId) -> IndexState {
        self.index_states.lock().unwrap().get(&store_id).cloned().unwrap_or_default()
    }

    /// Record `state` for `store_id`'s index and tell its subscribers when
    /// it changed (`IndexStateChanged`).
    pub(super) async fn announce_index_state(&self, store_id: StoreId, state: IndexState) {
        let changed = self.index_states.lock().unwrap().insert(store_id, state.clone()).as_ref() != Some(&state);
        if changed {
            self.notify_store_change(store_id, StoreChangeKind::IndexStateChanged { state }, None).await;
        }
    }

    /// Whether the index open numbered `generation` is still the one
    /// `store_id` waits for (it closed, or closed and opened again, if not).
    pub(super) fn index_open_wanted(&self, store_id: StoreId, generation: u64) -> bool {
        self.pending_indexes.lock().unwrap().get(&store_id).is_some_and(|p| p.generation == generation)
    }

    /// Open (or rebuild, if missing or schema-stale) `store_id`'s search
    /// index in the background and install it when it is ready
    /// (docs/STARTUP_CONTRACT.md "Search never holds a store's opening"): a
    /// store answers its open as soon as its documents are open. Until the
    /// index is installed its events queue (`PendingIndex`), search says the
    /// store is still being indexed, and its state is announced as it moves
    /// (`IndexStateChanged`). Never fails the open; a failure leaves the
    /// store unsearchable, said as `IndexState::Unavailable`.
    pub(super) async fn start_index_open(&self, store_id: StoreId) {
        // Claimed under the lock first, then checked against what is
        // installed: an open installs before it lets go of its claim, so no
        // claim and no index means neither is on its way.
        let generation = NEXT_INDEX_OPEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        {
            let mut pending = self.pending_indexes.lock().unwrap();
            if pending.contains_key(&store_id) {
                return;
            }
            let (tx, rx) = mpsc::unbounded_channel();
            pending.insert(store_id, PendingIndex { generation, tx, rx: Some(rx), task: None });
        }
        if self.indexes.read().await.contains_key(&store_id) {
            let mut pending = self.pending_indexes.lock().unwrap();
            if pending.get(&store_id).is_some_and(|p| p.generation == generation) {
                pending.remove(&store_id);
            }
            return;
        }
        self.announce_index_state(store_id, IndexState::Opening).await;
        let handler = self.clone();
        let task = self.runtime.spawn(async move { handler.open_index_in_background(store_id, generation).await });
        if let Some(pending) = self.pending_indexes.lock().unwrap().get_mut(&store_id).filter(|p| p.generation == generation) {
            pending.task = Some(task);
        }
    }

    pub(super) async fn open_index_in_background(&self, store_id: StoreId, generation: u64) {
        let wanted = || self.index_open_wanted(store_id, generation);
        match self.open_index_for_store(store_id, &wanted).await {
            Ok(Some(index)) => {
                let channel = {
                    let mut pending = self.pending_indexes.lock().unwrap();
                    match pending.get_mut(&store_id) {
                        Some(p) if p.generation == generation => p.rx.take().map(|rx| (p.tx.clone(), rx)),
                        _ => None,
                    }
                };
                let Some((tx, rx)) = channel else {
                    debug!("Store {} closed while its search index opened; letting it go", store_id);
                    return;
                };
                // Installed before the pending entry goes, so an event sent
                // between the two finds one or the other (one channel).
                self.install_index_handle_with(store_id, Arc::new(index), tx, rx).await;
                self.pending_indexes.lock().unwrap().remove(&store_id);
                self.announce_index_state(store_id, IndexState::Ready).await;
            }
            Ok(None) => debug!("Store {} closed while its search index opened; stopped", store_id),
            Err(e) => {
                warn!("Search index for store {} could not be opened: {}", store_id, e);
                if self.index_open_wanted(store_id, generation) {
                    self.pending_indexes.lock().unwrap().remove(&store_id);
                    self.announce_index_state(store_id, IndexState::Unavailable { reason: e.to_string() }).await;
                }
            }
        }
    }

    /// Open `index_dir`'s index, waiting while another program (or another
    /// open in this one) holds it (docs/STARTUP_CONTRACT.md "A locked index
    /// is waited for, not rebuilt over"): briefly at first, then, said as
    /// `IndexState::Held`, every second for as long as the store is wanted.
    /// `Ok(None)`: it stopped being wanted. The inner error is any other
    /// failure to open.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) async fn open_waiting_for_lock(
        &self,
        store_id: StoreId,
        index_dir: &std::path::Path,
        wanted: &(dyn Fn() -> bool + Send + Sync),
    ) -> anyhow::Result<Option<Result<SearchIndex, SearchError>>> {
        let started = self.runtime.now();
        let mut held = false;
        loop {
            if !wanted() {
                return Ok(None);
            }
            let (dir, semantic) = (index_dir.to_path_buf(), self.semantic().await);
            match self.runtime.run_heavy(move || SearchIndex::open(&dir, semantic)).await? {
                Ok(index) => {
                    if held {
                        info!("Search index for store {} was let go; opened it", store_id);
                    }
                    return Ok(Some(Ok(index)));
                }
                Err(e) if e.is_locked() => {
                    if !held && self.runtime.elapsed(started) >= INDEX_LOCK_WAIT {
                        held = true;
                        warn!("Search index for store {} is held by another program ({}); opening it again when it lets go, never rebuilding over it", store_id, e);
                        self.announce_index_state(store_id, IndexState::Held).await;
                    }
                    self.runtime.sleep(if held { INDEX_LOCK_RETRY_HELD } else { INDEX_LOCK_RETRY }).await;
                }
                Err(e) => return Ok(Some(Err(e))),
            }
        }
    }

    /// Open (or rebuild, if missing or schema-stale) `store_id`'s search
    /// index, for [`Self::start_index_open`]; `Ok(None)` when it stopped
    /// being wanted on the way.
    ///
    /// A locked index is waited for and never deleted
    /// ([`Self::open_waiting_for_lock`]): before 2026-11-20 the open-failure
    /// fallback below also caught "data directory is locked", deleted the
    /// directory another live process held, and rebuilt every index after
    /// a hand-over (about ten seconds a store, each inside its open).
    ///
    /// Schema drift is detected by diffing `SCHEMA_HASH_FILE`'s content
    /// before vs. after a successful [`SearchIndex::open`] call, rather than
    /// pre-computing an "expected" hash ourselves: `open` internally ANDs
    /// the `semantic` bool we pass it with its own crate's `semantic`
    /// feature (a cfg gate this crate cannot observe from outside), then
    /// composes and persists the schema that's actually in effect.
    /// `self.semantic_available` is passed through unconditionally — never
    /// gated further here — matching what `open` alone can decide.
    /// Before/after diffing sidesteps needing to replicate that gate:
    /// whatever `open` just wrote is definitionally correct for this build,
    /// whether or not `semantic` ends up honored.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) async fn open_index_for_store(&self, store_id: StoreId, wanted: &(dyn Fn() -> bool + Send + Sync)) -> anyhow::Result<Option<SearchIndex>> {
        let index_dir = self.index_dir_for(store_id).await?;
        let hash_path = index_dir.join(pimble_search::SCHEMA_HASH_FILE);
        let old_hash = std::fs::read_to_string(&hash_path).ok();

        // Whether the open-failure fallback below ran: it always wipes the directory
        // clean, so the reopened index is empty regardless of what `old_hash` says —
        // comparing hashes afterward could otherwise conclude "no schema change" (the
        // wiped-and-reopened index typically has the very same schema) and skip
        // reindexing an index that is, in fact, now blank
        // (docs/history/HARDENING_CONTRACT.md decision 12).
        let mut forced_rebuild = false;

        let index = match self.open_waiting_for_lock(store_id, &index_dir, wanted).await? {
            None => return Ok(None),
            Some(Ok(index)) => Some(index),
            Some(Err(e)) => {
                // `Database::open` couldn't tolerate whatever is on disk
                // (typically a schema mismatch from an older build), and
                // nothing holds it: wipe the directory and start fresh
                // rather than leave the store unsearchable over a derived,
                // rebuildable index.
                warn!(
                    "Search index open failed for store {} ({}); rebuilding the index from scratch",
                    store_id, e
                );
                forced_rebuild = true;
                None
            }
        };

        let new_hash = std::fs::read_to_string(&hash_path).ok();
        let needs_rebuild = forced_rebuild || old_hash.is_none() || old_hash != new_hash;
        if !needs_rebuild {
            return Ok(index);
        }

        // `SearchIndex::clear()` deletes `Node`s in scan order without
        // regard for `Node.parent` still referencing an as-yet-undeleted
        // parent, and rhypedb's delete-restrict policy rejects that
        // (`delete denied: Node:N is referenced by Node.parent`) —
        // reported upstream (see report to Agent A/team lead). Route
        // around it: drop this handle (releasing its file lock) and
        // recreate the directory from scratch instead of calling
        // `clear()` on a populated index.
        drop(index);
        if index_dir.exists() {
            std::fs::remove_dir_all(&index_dir)?;
        }
        let fresh = match self.open_waiting_for_lock(store_id, &index_dir, wanted).await? {
            None => return Ok(None),
            Some(opened) => Arc::new(opened?),
        };
        let Some(count) = self.reindex_in_batches(store_id, &fresh, wanted).await? else {
            return Ok(None);
        };
        info!("Rebuilt search index for store {}: {} node(s) indexed", store_id, count);
        // Only this task holds it now: the batches' blocking threads are done.
        match Arc::try_unwrap(fresh) {
            Ok(index) => Ok(Some(index)),
            Err(_) => anyhow::bail!("the rebuilt index of store {store_id} is still held elsewhere"),
        }
    }

    /// A browser's worker: the index lives in memory and is built from the
    /// store's documents every time the store opens
    /// (docs/ONE_CODEBASE_CONTRACT.md section 3), keyword only.
    #[cfg(target_arch = "wasm32")]
    pub(super) async fn open_index_for_store(&self, store_id: StoreId, wanted: &(dyn Fn() -> bool + Send + Sync)) -> anyhow::Result<Option<SearchIndex>> {
        let fresh = Arc::new(SearchIndex::open_in_memory()?);
        let Some(count) = self.reindex_in_batches(store_id, &fresh, wanted).await? else {
            return Ok(None);
        };
        info!("Built the search index of store {} in memory: {} node(s) indexed", store_id, count);
        match Arc::try_unwrap(fresh) {
            Ok(index) => Ok(Some(index)),
            Err(_) => anyhow::bail!("the index of store {store_id} is still held elsewhere"),
        }
    }

    /// Stop `store_id`'s index work: an open on its way stops at its next
    /// step, an installed index is shut down completely, and its state is
    /// forgotten. Its directory's lock is let go once this returns, but for
    /// an open on its way, whose task is awaited for at most a few seconds.
    pub(super) async fn release_index(&self, store_id: StoreId) {
        let task = self.pending_indexes.lock().unwrap().remove(&store_id).and_then(|p| p.task);
        if let Some(task) = task {
            let _ = self.runtime.timeout(std::time::Duration::from_secs(5), task).await;
        }
        if let Some(handle) = self.indexes.write().await.remove(&store_id) {
            Self::shutdown_index(handle).await;
        }
        self.index_states.lock().unwrap().remove(&store_id);
    }

    /// Delete and rebuild `store_id`'s search index from scratch. Returns the
    /// number of nodes indexed.
    ///
    /// Deletes the directory and reopens fresh rather than calling
    /// `SearchIndex::clear()`, which cannot yet delete a `Node` another
    /// `Node.parent` still references (see `open_index_for_store`'s doc
    /// comment). Shuts down any existing handle first (`shutdown_index`) so
    /// no task anywhere still holds the old `Arc<SearchIndex>` — and so
    /// nothing can land a background upsert mid-delete — before the
    /// directory is removed (docs/history/HARDENING_CONTRACT.md decision 12).
    /// An empty index for `store_id` to fill: its directory deleted and
    /// opened again, or, in a browser's worker, a new one in memory.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) async fn fresh_index(&self, store_id: StoreId) -> anyhow::Result<SearchIndex> {
        let index_dir = self.index_dir_for(store_id).await?;
        if index_dir.exists() {
            std::fs::remove_dir_all(&index_dir)?;
        }
        Ok(SearchIndex::open(&index_dir, self.semantic().await)?)
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) async fn fresh_index(&self, _store_id: StoreId) -> anyhow::Result<SearchIndex> {
        Ok(SearchIndex::open_in_memory()?)
    }

    pub(super) async fn rebuild_store_index(&self, store_id: StoreId) -> anyhow::Result<usize> {
        // An open on its way stops first: this rebuild replaces it.
        self.release_index(store_id).await;

        let index = Arc::new(self.fresh_index(store_id).await?);
        let count = self.reindex_in_batches(store_id, &index, &|| true).await?.unwrap_or(0);
        self.install_index_handle(store_id, index).await;
        self.announce_index_state(store_id, IndexState::Ready).await;
        Ok(count)
    }
}
