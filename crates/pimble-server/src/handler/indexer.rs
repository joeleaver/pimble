//! The search index feed: the events that reach a store's index
//! ([`IndexEvent`]), the task that applies them ([`StoreIndexer`], content
//! debounced per node), and what a node is indexed as.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pimble_core::{Node, NodeId, StoreId};
use pimble_crdt::NodeDoc;
use pimble_rpc::StoreChangeKind;
use pimble_search::{IndexNode, SearchIndex};
use pimble_store::StoreManager;
use tokio::sync::{mpsc, RwLock};
use tracing::warn;

/// How long to wait, after a node's content last changed, before reading its
/// units and upserting them into the search index. `applyEdit` fires on every
/// keystroke; this coalesces a burst of edits into one re-index per node,
/// independent of the (unrelated) content-flush debounce above.
pub(super) const CONTENT_INDEX_DEBOUNCE: Duration = Duration::from_millis(2_000);

/// How often an index in memory (a browser's worker) runs the work rhypedb
/// leaves for later, between its events: it has no threads to do it.
pub(super) const DEFERRED_INDEX_WORK_EVERY: Duration = Duration::from_secs(1);

/// In-process notification fed to a store's [`StoreIndexer`] task, enqueued
/// next to the existing `notify_store_change`/`notify_node_content_change`
/// calls (never over the WebSocket). `Upsert` and `Remove` are applied
/// immediately; `ContentChanged` is debounced per node.
pub(crate) enum IndexEvent {
    /// A node's metadata, tree position, or existence changed (created,
    /// title/tags edited, or moved — moving re-upserts the node with its new
    /// `parent`). Applied immediately: cheap and infrequent relative to
    /// keystrokes.
    Upsert(NodeId),
    /// A node's content changed (`applyEdit`/`updateNodeContent`). Debounced
    /// [`CONTENT_INDEX_DEBOUNCE`] per node so a burst of keystrokes re-indexes
    /// once, not per edit.
    ContentChanged(NodeId),
    /// A node was deleted.
    Remove(NodeId),
}

/// A store's open search index, the channel that feeds its indexing task, and
/// everything needed to shut that task (and every debounced upsert it has
/// spawned) down completely — see [`RpcHandler::shutdown_index`]
/// (docs/history/HARDENING_CONTRACT.md decision 12).
pub(super) struct IndexHandle {
    pub(super) index: Arc<SearchIndex>,
    pub(super) events: mpsc::UnboundedSender<IndexEvent>,
    /// The `StoreIndexer::run` task.
    pub(super) main_task: pimble_host::Task,
    /// Every debounced content-upsert task currently sleeping or running,
    /// shared with the `StoreIndexer` that spawns into it (`schedule_content_upsert`).
    pub(super) debounce_tasks: Arc<tokio::sync::Mutex<pimble_host::TaskSet>>,
}

/// A store's index on its way (docs/STARTUP_CONTRACT.md): the channel its
/// events queue on until [`RpcHandler::open_index_in_background`] installs
/// it, numbered so that an open outlived by a close (and a reopen) knows it
/// is not wanted any more.
pub(super) struct PendingIndex {
    pub(super) generation: u64,
    pub(super) tx: mpsc::UnboundedSender<IndexEvent>,
    pub(super) rx: Option<mpsc::UnboundedReceiver<IndexEvent>>,
    pub(super) task: Option<pimble_host::Task>,
}

pub(super) static NEXT_INDEX_OPEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// How long a locked index is retried quietly before the store's row says
/// another program holds it, and how often: a server handing over lets go
/// within a second.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const INDEX_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

#[cfg(not(target_arch = "wasm32"))]
pub(super) const INDEX_LOCK_RETRY: std::time::Duration = std::time::Duration::from_millis(100);

/// After that, how often it is tried again, for as long as the store is open.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const INDEX_LOCK_RETRY_HELD: std::time::Duration = std::time::Duration::from_secs(1);

/// How often a rebuild says how far it is.
pub(super) const INDEX_PROGRESS_EVERY: std::time::Duration = std::time::Duration::from_millis(250);

/// Owns one store's [`SearchIndex`] and reduces the store's mutations
/// (`IndexEvent`s) into `upsert`/`remove` calls on it. One instance is
/// spawned as a task per open store.
pub(super) struct StoreIndexer {
    pub(super) store_id: StoreId,
    pub(super) index: Arc<SearchIndex>,
    pub(super) store_manager: Arc<RwLock<StoreManager>>,
    /// What its debounce tasks run and sleep on.
    pub(super) runtime: pimble_host::Runtime,
    /// Per-node debounce generation: `schedule_content_upsert` increments a
    /// node's counter and captures it; the sleeping task that follows only
    /// does the work if its captured value is still current when it wakes,
    /// so a newer edit silently supersedes an older, still-sleeping one.
    pub(super) content_gen: Mutex<HashMap<NodeId, u64>>,
    /// Shared with this store's [`IndexHandle`], so a shutdown can find and
    /// cancel every debounce task this indexer has spawned, not just the ones
    /// it happens to know about at the moment it starts shutting down.
    pub(super) debounce_tasks: Arc<tokio::sync::Mutex<pimble_host::TaskSet>>,
}

impl StoreIndexer {
    /// Drive `rx` until the sender side (the store's `IndexHandle`) is
    /// dropped, e.g. on `closeStore`. Ends only once `rx` is both closed and
    /// drained, so every `IndexEvent` sent before the handle was dropped —
    /// including one that spawns a fresh debounce task — is still seen.
    pub(super) async fn run(self: Arc<Self>, mut rx: mpsc::UnboundedReceiver<IndexEvent>) {
        // An index in memory (a browser's worker) runs what rhypedb left for
        // later here, on a timer, when no event is waiting; one on disk has
        // its own threads for it.
        let mut deferred = self.index.is_in_memory().then(|| self.runtime.interval(DEFERRED_INDEX_WORK_EVERY));
        loop {
            let event = match deferred.as_mut() {
                None => rx.recv().await,
                Some(deferred) => tokio::select! {
                    biased;
                    event = rx.recv() => event,
                    _ = deferred.tick() => {
                        self.index.run_deferred_work();
                        continue;
                    }
                },
            };
            let Some(event) = event else { break };
            match event {
                IndexEvent::Upsert(node_id) => {
                    if let Err(e) = self.upsert_now(node_id).await {
                        warn!("Indexing node {} in store {} failed: {}", node_id, self.store_id, e);
                    }
                }
                IndexEvent::Remove(node_id) => {
                    if let Err(e) = self.index.remove(node_id) {
                        warn!("Removing node {} from index for store {} failed: {}", node_id, self.store_id, e);
                    }
                }
                IndexEvent::ContentChanged(node_id) => {
                    Arc::clone(&self).schedule_content_upsert(node_id).await;
                }
            }
        }
    }

    /// Bump `node_id`'s debounce generation and spawn a task that, after
    /// [`CONTENT_INDEX_DEBOUNCE`], re-indexes the node if no newer edit has
    /// arrived in the meantime. The task is spawned into `debounce_tasks`
    /// (not a bare spawn) so a shutdown can find and cancel it instead
    /// of it quietly outliving the `SearchIndex` handle it holds.
    pub(super) async fn schedule_content_upsert(self: Arc<Self>, node_id: NodeId) {
        let generation = {
            let mut gens = self.content_gen.lock().unwrap();
            let g = gens.entry(node_id).or_insert(0);
            *g += 1;
            *g
        };
        let indexer = Arc::clone(&self);
        let mut tasks = self.debounce_tasks.lock().await;
        // The set keeps a finished task until it's pruned, and `applyEdit`
        // calls this once per keystroke — without reaping here, a long
        // editing session would grow the set by one dead entry per
        // keystroke, all sitting unjoined until the store closes.
        // `prune_finished` only drops tasks that have ended, so this never
        // waits on a still-sleeping task.
        tasks.prune_finished();
        let runtime = self.runtime.clone();
        tasks.spawn(&self.runtime, async move {
            runtime.sleep(CONTENT_INDEX_DEBOUNCE).await;
            let still_current = {
                let gens = indexer.content_gen.lock().unwrap();
                gens.get(&node_id).copied() == Some(generation)
            };
            if still_current {
                if let Err(e) = indexer.upsert_now(node_id).await {
                    warn!("Indexing node {} in store {} failed: {}", node_id, indexer.store_id, e);
                }
            }
        });
    }

    /// Fetch `node_id` fresh from the store and upsert it into the index.
    /// A node that no longer exists (deleted, or the store closed, before
    /// this ran) is silently skipped rather than treated as an error.
    pub(super) async fn upsert_now(&self, node_id: NodeId) -> pimble_search::Result<()> {
        let node = {
            let manager = self.store_manager.read().await;
            match manager.get_node(self.store_id, node_id).await {
                Ok(node) => node,
                Err(_) => return Ok(()),
            }
        };
        let index_node = build_index_node(self.store_id, &node);
        self.index.upsert(&index_node)
    }
}

/// The title a search result shows for `node`, given its already-projected
/// `content_text` (the same joined-units text as `IndexNode::text`): an
/// explicit title wins; otherwise the first non-empty line of the content
/// (truncated to 25 chars with "…"); otherwise the raw title; otherwise
/// `"Untitled"`. This is also what gets written to `IndexNode.title`, so
/// title search matches the same fallback.
///
/// Exactly mirrors `pimble_app::state::label_from_title_and_content` (the
/// tree's display label), so a search result's title agrees with what the
/// tree shows for a node with no explicit title. Duplicated here rather than
/// shared through a `pimble-core` helper: this step's scope excludes editing
/// `pimble-core` or `pimble-app`, so the ~20 lines are copied verbatim
/// instead of factored out.
pub(super) fn index_title(node: &Node, content_text: &str) -> String {
    let has_explicit_title = node
        .metadata
        .custom
        .get("explicit_title")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let title = &node.metadata.title;

    if has_explicit_title && !title.is_empty() {
        return title.clone();
    }

    let first_line = content_text
        .lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if !first_line.is_empty() {
        let char_count = first_line.chars().count();
        return if char_count > 25 {
            let truncated: String = first_line.chars().take(25).collect();
            format!("{truncated}…")
        } else {
            first_line.to_string()
        };
    }

    if !title.is_empty() {
        return title.clone();
    }

    "Untitled".to_string()
}

/// Project a [`Node`] into the search index's [`IndexNode`]: its title and
/// metadata, and its content's [`pimble_core::IndexUnit`]s for its node type
/// ([`pimble_plugins::index_units_for`]: `NodeDoc::units()` and more for
/// `document` nodes; `node.content` is the node document's bytes, title and
/// text alike). A node type it does not know (e.g. `mount`) indexes with no
/// units/text. Its links are the `pimble:` link marks in its content,
/// whatever its type (docs/LINKS_CONTRACT.md "Where a link lives"): only those
/// into `store_id`, since the index is per store.
pub(super) fn build_index_node(store_id: StoreId, node: &Node) -> IndexNode {
    let units = pimble_plugins::index_units_for(&node.node_type, &node.content);
    let text = units
        .iter()
        .map(|u| u.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let title = index_title(node, &text);
    let mut links: Vec<NodeId> = NodeDoc::links_of(&node.content)
        .into_iter()
        .filter(|link| link.target.store == store_id && link.target.node != node.id)
        .map(|link| link.target.node)
        .collect();
    // A table's link-to-a-node cells link too (docs/SHEETS_CONTRACT.md
    // section 8, "rows that point here").
    if let Ok(doc) = NodeDoc::load(&node.content) {
        links.extend(
            pimble_sheet::index::linked_nodes(&doc)
                .into_iter()
                .filter(|n| n.store == store_id && n.node != node.id)
                .map(|n| n.node),
        );
    }
    links.sort_by_key(|id| id.0);
    links.dedup();

    IndexNode {
        node_id: node.id,
        kind: node.node_type.clone(),
        title,
        text,
        modified_at: node.metadata.modified_at.timestamp_millis(),
        parent: node.parent_id,
        tags: node.metadata.tags.clone(),
        links,
        units,
    }
}

/// What the index does about a derived kind. A tombstone is removed; a
/// content change goes through the per-node debounce; everything else is an
/// upsert, which skips a node that is not there to index.
pub(crate) fn index_events_for(kind: &StoreChangeKind) -> Vec<IndexEvent> {
    match kind {
        StoreChangeKind::NodeCreated { node_id, .. }
        | StoreChangeKind::NodeMoved { node_id, .. }
        | StoreChangeKind::MetadataUpdated { node_id } => vec![IndexEvent::Upsert(*node_id)],
        StoreChangeKind::NodeDeleted { node_id, .. } => vec![IndexEvent::Remove(*node_id)],
        StoreChangeKind::AttachmentChanged { node_id, live: true, .. } => vec![IndexEvent::Upsert(*node_id)],
        StoreChangeKind::AttachmentChanged { node_id, live: false, .. } => vec![IndexEvent::Remove(*node_id)],
        StoreChangeKind::ContentUpdated { node_id } => vec![IndexEvent::ContentChanged(*node_id)],
        StoreChangeKind::TreeStructure { node_ids } => node_ids.iter().map(|id| IndexEvent::Upsert(*id)).collect(),
        StoreChangeKind::SyncStateChanged { .. }
        | StoreChangeKind::MountStateChanged { .. }
        | StoreChangeKind::ShareStateChanged { .. }
        | StoreChangeKind::SharesEnded { .. }
        | StoreChangeKind::AccessChanged
        | StoreChangeKind::PeopleChanged
        | StoreChangeKind::IndexStateChanged { .. }
        | StoreChangeKind::VaultAppended { .. }
        | StoreChangeKind::VaultReported { .. } => Vec::new(),
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use pimble_crdt::Tree;

    const T0: &str = "2026-09-18T10:00:00Z";

    /// A node's index entry links to what the `pimble:` link marks in its
    /// text name in the same store, whatever else they name
    /// (docs/LINKS_CONTRACT.md "Where a link lives").
    #[test]
    fn a_nodes_index_links_are_the_links_in_its_text_into_its_own_store() {
        use pimble_core::PimbleUrl;
        use pimble_crdt::{Block, Mark, Run};

        let (here, elsewhere) = (StoreId::new(), StoreId::new());
        let (me, a, b, far) = (NodeId::new(), NodeId::new(), NodeId::new(), NodeId::new());
        let link = |text: &str, store: StoreId, node: NodeId| {
            Run::marked(text, vec![Mark::Link { href: PimbleUrl::node(store, node).to_string() }])
        };
        let content = NodeDoc::from_blocks(&[
            Block::paragraph(vec![link("b", here, b), Run::plain(" and "), link("a", here, a)]),
            Block::paragraph(vec![
                link("a again", here, a),
                link("far away", elsewhere, far),
                link("myself", here, me),
                Run::marked("web", vec![Mark::Link { href: "https://example.com".into() }]),
            ]),
        ])
        .unwrap();
        let mut node = Node::document("Linker");
        node.id = me;
        node.content = content.save();

        let indexed = build_index_node(here, &node);
        let mut want = vec![a, b];
        want.sort_by_key(|id| id.0);
        assert_eq!(indexed.links, want, "same store only, once each, never itself");
        assert!(indexed.text.contains("far away"), "the words are indexed as ever");
    }

    /// docs/HASHTAGS_CONTRACT.md: the index's tags follow the node's, the
    /// #hashtags in its text among them, read from the document each time it
    /// is indexed (so a content edit, already reindexed, brings them).
    #[test]
    fn the_index_takes_the_text_tags_with_the_entered_ones() {
        let root = NodeId::new();
        let mut tree = Tree::new(root, "Store", T0).unwrap();
        let x = NodeId::new();
        tree.add_node(x, Some(root), pimble_core::Place::Last, "document", "Garden", T0).unwrap();
        tree.set_tags(x, &["Outdoors".into()], T0).unwrap();
        let mut doc = NodeDoc::load(&tree.resident(x).unwrap().save()).unwrap();
        let update = doc.replace_content_markdown("Plant #marigold and #outdoors, not `#code`.").unwrap();
        tree.apply_update(x, &update).unwrap();
        let indexed = build_index_node(StoreId::new(), &tree.node(x).unwrap());
        assert_eq!(indexed.tags, vec!["Outdoors".to_string(), "marigold".to_string()]);
    }
}
