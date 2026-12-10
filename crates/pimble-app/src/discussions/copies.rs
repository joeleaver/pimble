//! The discussions' documents the lists read (a host's panel, a board's
//! pins, the margin's markers, View > "Discussions..."): the lists are views
//! of those documents, so they hold their own copies here, and a row of the
//! explorer holds only the node's entry (docs/STRUCTURE_INDEX_CONTRACT.md
//! section 4.4).
//!
//! A copy is taken from what the backend answered with the node
//! (`ListAttachments`, `ListDiscussions`, a node shown or loaded), from a
//! view holding the discussion as that view changes it, and from a peer's
//! update when no view holds it. A view opening the discussion starts from
//! the copy.

use super::*;

/// A discussion's document as the lists hold it: its bytes (what a view
/// opening it starts from, and what a peer's update merges into) and the
/// thread they hold, read once when they change.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ListedDoc {
    pub content: Vec<u8>,
    pub snap: DiscussionSnapshot,
}

impl ListedDoc {
    fn of(content: Vec<u8>) -> Self {
        let snap = NodeDoc::load(&content).map(|doc| Discussion::of_node(&doc).read()).unwrap_or_default();
        Self { content, snap }
    }
}

/// A discussion as a list shows it: its node's title and its thread.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Listed {
    pub title: String,
    pub snap: DiscussionSnapshot,
}

/// Keep `content` as the lists' copy of discussion `(store_id, node_id)`.
pub(crate) fn hold(store: AppStore, store_id: StoreId, node_id: NodeId, content: Vec<u8>) {
    let doc = ListedDoc::of(content);
    let unchanged = untracked(|| store.discussion_docs.with(|map| map.get(&(store_id, node_id)) == Some(&doc)));
    if !unchanged {
        store.discussion_docs.update(|map| {
            map.insert((store_id, node_id), doc);
        });
    }
}

/// A node the backend answered: its row takes the entry, and a discussion's
/// document is kept for the lists.
pub(crate) fn take(store: AppStore, store_id: StoreId, node: &Node) {
    store.upsert_node(store_id, node);
    if node.node_type == node_types::DISCUSSION {
        hold(store, store_id, node.id, node.content.clone());
    }
}

/// Discussion `(store_id, node_id)` left this window: its copy goes.
pub(crate) fn forget(store: AppStore, store_id: StoreId, node_id: NodeId) {
    let held = untracked(|| store.discussion_docs.with(|map| map.contains_key(&(store_id, node_id))));
    if held {
        store.discussion_docs.update(|map| {
            map.remove(&(store_id, node_id));
        });
    }
}

/// Every copy of store `store_id` goes (the store closed).
pub(crate) fn forget_store(store: AppStore, store_id: StoreId) {
    store.discussion_docs.update(|map| map.retain(|(s, _), _| *s != store_id));
}

/// A peer's update of a discussion no view holds: merged into the lists'
/// copy, so what they show follows.
pub(crate) fn merge(store: AppStore, store_id: StoreId, node_id: NodeId, update: &[u8]) {
    let Some(content) = copy_of(store, store_id, node_id) else { return };
    let Ok(mut doc) = NodeDoc::load(&content) else { return };
    match doc.apply_update(update) {
        Ok(_) => hold(store, store_id, node_id, doc.save()),
        Err(e) => tracing::warn!("a discussion update did not apply to the listed copy: {e}"),
    }
}

/// The lists' copy of discussion `(store_id, node_id)`'s document, untracked.
pub(crate) fn copy_of(store: AppStore, store_id: StoreId, node_id: NodeId) -> Option<Vec<u8>> {
    untracked(|| store.discussion_docs.with(|map| map.get(&(store_id, node_id)).map(|d| d.content.clone())))
}

/// Discussion `(store_id, node_id)` as a list shows it, tracked: `None`
/// until its document is here.
pub(crate) fn listed(store: AppStore, store_id: StoreId, node_id: NodeId) -> Option<Listed> {
    let snap = store.discussion_docs.with(|map| map.get(&(store_id, node_id)).map(|d| d.snap.clone()))?;
    let entry = store.node_data.with(|map| map.get(&(store_id, node_id)).copied());
    let title = entry.map(|sig| sig.with(|n| n.metadata.title.clone())).unwrap_or_default();
    Some(Listed { title, snap })
}
