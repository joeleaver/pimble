//! The structure index (docs/STRUCTURE_INDEX_CONTRACT.md): per document a
//! [`Tree`] holds, an [`Entry`] of everything a reader other than a content
//! reader needs, derived from that document alone.
//!
//! **Derived and read-only.** An entry is a function of its document and
//! nothing else (but its [`EntryVersion`], which the index stamps). It is
//! never written into a document, never sent as an edit, never persisted
//! (rebuilt at every open), and never edited on its own: the tree refreshes
//! it on every path that changes the document, under the same `&mut Tree`
//! borrow, so no reader sees a document and its entry disagree.
//!
//! [`Tree`]: crate::Tree

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use pimble_core::custom_keys;
use pimble_core::{plan, MountRef, Node, NodeEntry, NodeId, ShareMarker};
use yrs::{Map, Transact};

use crate::node_doc::{NodeDoc, NodeFields, NodeUpdateEffect};

pub use pimble_core::{DataKinds, EntryVersion};

mod held;

pub use held::{DocMut, HeldDoc};

/// One held document's structure: everything any reader other than content
/// readers needs, derived from that one document alone.
#[derive(Debug, Clone)]
pub struct Entry {
    /// The `node` root as values (`NodeDoc::stored_fields`), with `text_tags`
    /// filled from the content (`hashtags::tags_in`, the one derivation).
    /// `None` while the document's `node` root has not arrived: the document
    /// is held but not initialized, which repair treats as "held, unknown".
    pub fields: Option<NodeFields>,
    /// The children list as stored (`NodeDoc::raw_children`): order kept,
    /// repeats kept, an entry that does not parse as an id kept as `None`.
    pub raw_children: Vec<Option<NodeId>>,
    /// The ids the list's own document says left it (`LEFT_PREFIX` keys,
    /// `NodeDoc::left_children`), sorted.
    pub left: BTreeSet<NodeId>,
    /// The first non-empty line of the text, trimmed, cut at
    /// `plan::LABEL_CHARS + 1` characters (enough for the label to decide the
    /// ellipsis exactly). Empty for a node with no text.
    pub first_line: String,
    /// Which kinds of plugin data the `data` root holds, read from its keys only.
    pub data_kinds: DataKinds,
    /// `NodeDoc::state_vector`, encoded.
    pub state_vector: Vec<u8>,
    /// `NodeDoc::delete_set_digest`: with the state vector, what a convergence
    /// report says of the document (docs/DOCS_AT_REST_CONTRACT.md section 3),
    /// so a report over the store reads no document.
    pub deletes: [u8; 32],
    /// `NodeDoc::missing`: what a parked update waits for, `None` when nothing
    /// is parked. Read again after every merge, even one that integrated
    /// nothing, since a merge that only parks changes this and nothing else.
    pub parked: Option<Vec<u8>>,
    /// When the document part of this entry last changed
    /// (docs/STRUCTURE_INDEX_FRESHNESS.md). Not derived from the document:
    /// the index stamps it.
    pub version: EntryVersion,
}

impl Entry {
    /// Everything derived from `doc`, stamped `version`.
    pub(crate) fn of(doc: &NodeDoc, version: EntryVersion) -> Entry {
        let mut fields = doc.stored_fields().ok();
        if let Some(fields) = fields.as_mut() {
            fields.text_tags = doc.text_tags();
        }
        Entry {
            fields,
            raw_children: doc.raw_children(),
            left: doc.left_children().into_iter().collect(),
            first_line: plan::first_line(&doc.text()),
            data_kinds: data_kinds_of(doc),
            state_vector: doc.state_vector(),
            deletes: doc.delete_set_digest(),
            parked: doc.missing(),
            version,
        }
    }

    /// Everything derived from `doc`, for a tree built from entries
    /// ([`crate::Tree::from_entries`], which stamps the version): what an open
    /// that does not keep its documents derives from each as it reads it.
    pub fn derive(doc: &NodeDoc) -> Entry {
        Entry::of(doc, EntryVersion::default())
    }

    /// This entry after a merge into `doc` that changed what `effect` says:
    /// only the parts those roots hold are read again (a keystroke reads the
    /// text's tags and first line, never the `node` root).
    fn refreshed(&self, doc: &NodeDoc, effect: NodeUpdateEffect) -> Entry {
        let mut next = self.clone();
        if effect.structure {
            let text_tags = match (&self.fields, effect.content) {
                (Some(fields), false) => fields.text_tags.clone(),
                _ => doc.text_tags(),
            };
            next.fields = doc.stored_fields().ok().map(|mut fields| {
                fields.text_tags = text_tags;
                fields
            });
            next.raw_children = doc.raw_children();
            next.left = doc.left_children().into_iter().collect();
        } else if effect.content {
            if let Some(fields) = next.fields.as_mut() {
                fields.text_tags = doc.text_tags();
            }
        }
        if effect.content {
            next.first_line = plan::first_line(&doc.text());
        }
        if effect.data {
            next.data_kinds = data_kinds_of(doc);
        }
        next.state_vector = doc.state_vector();
        next.deletes = doc.delete_set_digest();
        next.parked = doc.missing();
        next
    }

    /// Whether `other` says everything this entry derives (every field but
    /// `version`): what `Tree::check_index` asks of an entry against its
    /// document read again.
    pub fn derives_the_same(&self, other: &Entry) -> bool {
        self.fields == other.fields
            && self.raw_children == other.raw_children
            && self.left == other.left
            && self.first_line == other.first_line
            && self.data_kinds == other.data_kinds
            && self.state_vector == other.state_vector
            && self.deletes == other.deletes
            && self.parked == other.parked
    }

    /// Whether a client would see a difference between the two (every part of
    /// `NodeEntry` but the judgement): `placed_under`, the raw list's repeats
    /// and unparseable entries, the `left:` keys and the state vector are not
    /// shown, so a change to them alone keeps the version.
    fn shows_the_same(&self, other: &Entry, id: NodeId) -> bool {
        let shown = |fields: &Option<NodeFields>| {
            fields.as_ref().map(|f| NodeFields { placed_under: None, ..f.clone() })
        };
        shown(&self.fields) == shown(&other.fields)
            && self.stored_children(id) == other.stored_children(id)
            && self.first_line == other.first_line
            && self.data_kinds == other.data_kinds
    }

    /// What a client is shown of this entry (`NodeEntry`), without a
    /// judgement: `None` while the document is not initialized.
    pub fn node_entry(&self, id: NodeId) -> Option<NodeEntry> {
        let fields = self.fields.clone()?;
        Some(NodeEntry {
            stored_children: self.stored_children(id),
            first_line: self.first_line.clone(),
            data_kinds: self.data_kinds,
            version: self.version,
            ..fields.into_entry(id)
        })
    }

    /// Whether the two agree on the `node` root as stored: `fields` compared
    /// with `text_tags` left out (they are content, not stored keys), so a
    /// hashtag typed in the same update as a structural change does not read
    /// as a changed `node` root (`derive_changes`).
    pub fn stored_eq(before: &Entry, after: &Entry) -> bool {
        let stored = |fields: &Option<NodeFields>| fields.as_ref().map(|f| NodeFields { text_tags: Vec::new(), ..f.clone() });
        stored(&before.fields) == stored(&after.fields)
    }

    // ── Derived reads: each gives exactly what the `NodeDoc` read of the
    //    same name gives, since repair's determinism depends on it.

    /// `NodeDoc::placement`: the stored `parent_id` of a node, `None` when
    /// this is not one (uninitialized or tombstoned).
    pub fn placement(&self) -> Option<Option<NodeId>> {
        self.fields.as_ref().filter(|f| f.deleted_at.is_none()).map(|f| f.parent_id)
    }

    /// `NodeDoc::is_tombstone`: initialized and deleted.
    pub fn is_tombstone(&self) -> bool {
        self.fields.as_ref().is_some_and(|f| f.deleted_at.is_some())
    }

    /// `NodeDoc::is_live`: initialized and not deleted.
    pub fn is_live(&self) -> bool {
        self.placement().is_some()
    }

    /// `NodeDoc::stored_fields().is_ok()`: the `node` root has arrived.
    pub fn is_initialized(&self) -> bool {
        self.fields.is_some()
    }

    /// `NodeDoc::stored_parent`: the stored `parent_id`, tombstoned or not.
    pub fn stored_parent(&self) -> Option<NodeId> {
        self.fields.as_ref().and_then(|f| f.parent_id)
    }

    /// `NodeDoc::placed_under`.
    pub fn placed_under(&self) -> Option<NodeId> {
        self.fields.as_ref().and_then(|f| f.placed_under)
    }

    /// `NodeDoc::attached_to`.
    pub fn attached_to(&self) -> Option<NodeId> {
        self.fields.as_ref().and_then(|f| f.attached_to)
    }

    /// `NodeDoc::children`: the stored list, unparseable entries dropped.
    pub fn children(&self) -> Vec<NodeId> {
        self.raw_children.iter().flatten().copied().collect()
    }

    /// The list a client is shown (`NodeEntry::stored_children`): each id
    /// once, first occurrence kept, `id` itself dropped.
    pub fn stored_children(&self, id: NodeId) -> Vec<NodeId> {
        let mut seen = HashSet::new();
        self.raw_children.iter().flatten().copied().filter(|&child| child != id && seen.insert(child)).collect()
    }

    /// Whether the node carries a share marker: the `custom` key is there
    /// and holds JSON (what `NodeDoc::link(SHARE)` reads).
    pub fn carries_share(&self) -> bool {
        self.custom(custom_keys::SHARE).is_some()
    }

    /// The share marker, when it reads as one.
    pub fn share_marker(&self) -> Option<ShareMarker> {
        self.custom(custom_keys::SHARE).and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    /// A mount's `MountRef`, when it reads as one.
    pub fn mount_ref(&self) -> Option<MountRef> {
        self.custom("mount_ref").and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    /// The theme the node names (`custom_keys::THEME`).
    pub fn theme(&self) -> Option<&str> {
        self.custom_str(custom_keys::THEME)
    }

    /// The custom icon (`custom_keys::ICON`).
    pub fn icon(&self) -> Option<&str> {
        self.custom_str(custom_keys::ICON)
    }

    /// The custom color (`custom_keys::COLOR`).
    pub fn color(&self) -> Option<&str> {
        self.custom_str(custom_keys::COLOR)
    }

    fn custom(&self, key: &str) -> Option<&serde_json::Value> {
        self.fields.as_ref().and_then(|f| f.custom.get(key))
    }

    fn custom_str(&self, key: &str) -> Option<&str> {
        self.custom(key).and_then(|v| v.as_str()).filter(|s| !s.is_empty())
    }
}

/// The kinds of plugin data `doc`'s `data` root holds, from its keys.
/// The entry of a node answered whole (`Node::entry`), with what only its
/// document says: its first line and the kinds of data it holds. A
/// document that does not load leaves them empty.
pub fn entry_of_node(node: &Node) -> NodeEntry {
    let mut entry = node.entry();
    if let Ok(doc) = NodeDoc::load(&node.content) {
        entry.first_line = plan::first_line(&doc.text());
        entry.data_kinds = data_kinds_of(&doc);
    }
    entry
}

fn data_kinds_of(doc: &NodeDoc) -> DataKinds {
    let txn = doc.ydoc().transact();
    DataKinds::of_keys(doc.data_root().keys(&txn))
}

/// The last epoch drawn in this process: an index built again (a store
/// reopened) never takes the epoch the one before it had.
static LAST_EPOCH: AtomicU64 = AtomicU64::new(0);

fn draw_epoch() -> u64 {
    loop {
        let epoch = uuid::Uuid::new_v4().as_u64_pair().0;
        if LAST_EPOCH.swap(epoch, Ordering::Relaxed) != epoch {
            return epoch;
        }
    }
}

/// The entries of every document a tree holds, and the store's counter.
#[derive(Debug)]
pub struct StructureIndex {
    entries: HashMap<NodeId, Entry>,
    /// Which documents name each host as the one they are attached to
    /// ([`Entry::attached_to`]), live or not: kept with `entries` on every
    /// path that holds or drops one, so a host's attachments are found
    /// without reading every entry.
    attached: HashMap<NodeId, BTreeSet<NodeId>>,
    epoch: u64,
    /// The last `seq` taken. Starts at 0 at every open.
    seq: u64,
}

impl StructureIndex {
    /// An empty index with a new epoch: a store opening.
    pub(crate) fn opened() -> Self {
        Self { entries: HashMap::new(), attached: HashMap::new(), epoch: draw_epoch(), seq: 0 }
    }

    /// An empty index continuing `from`'s history: a tree made for a while
    /// out of another's documents (a scope's repair), whose changes are
    /// changes of that history.
    pub(crate) fn continuing(from: &StructureIndex) -> Self {
        Self { entries: HashMap::new(), attached: HashMap::new(), epoch: from.epoch, seq: from.seq }
    }

    /// Take back what a tree made with [`StructureIndex::continuing`] counted.
    pub(crate) fn catch_up(&mut self, with: &StructureIndex) {
        debug_assert_eq!(self.epoch, with.epoch, "only a continuation's counter is taken back");
        self.seq = self.seq.max(with.seq);
    }

    pub fn get(&self, id: NodeId) -> Option<&Entry> {
        self.entries.get(&id)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&NodeId, &Entry)> {
        self.entries.iter()
    }

    /// The documents attached to `host`, live or not, in id order.
    pub fn attached_to(&self, host: NodeId) -> impl Iterator<Item = (NodeId, &Entry)> {
        self.attached.get(&host).into_iter().flatten().filter_map(|id| Some((*id, self.entries.get(id)?)))
    }

    /// Whether the attachments held by host are exactly what the entries
    /// name ([`crate::Tree::check_index`]).
    #[cfg(any(test, debug_assertions, feature = "index-check"))]
    pub(crate) fn attachments_agree(&self) -> bool {
        let mut derived: HashMap<NodeId, BTreeSet<NodeId>> = HashMap::new();
        for (&id, entry) in &self.entries {
            if let Some(host) = entry.attached_to() {
                derived.entry(host).or_default().insert(id);
            }
        }
        derived == self.attached
    }

    /// The store's counter now: the last `seq` taken, in this epoch. What an
    /// answer reads as its `as_of`.
    pub fn as_of(&self) -> EntryVersion {
        EntryVersion { epoch: self.epoch, seq: self.seq }
    }

    /// A judgement input changed (docs/STRUCTURE_INDEX_CONTRACT.md section
    /// 2.1, kind 2): take a `seq` for it. No entry's version moves.
    pub fn judgement_changed(&mut self) -> EntryVersion {
        self.take()
    }

    fn take(&mut self) -> EntryVersion {
        self.seq += 1;
        self.as_of()
    }

    /// Hold an entry for a document present when the index is built: stamped
    /// with the counter as it is (nothing has changed since the open).
    pub(crate) fn build(&mut self, id: NodeId, doc: &NodeDoc) {
        let entry = Entry::of(doc, self.as_of());
        self.put(id, entry);
    }

    /// Derive `id`'s entry from `doc` again: a change a client sees takes a
    /// `seq` and is stamped with it; one it does not see (or none) keeps the
    /// version. A document not held before is a change.
    pub(crate) fn refresh(&mut self, id: NodeId, doc: &NodeDoc) {
        let next = Entry::of(doc, EntryVersion::default());
        self.settle(id, next);
    }

    /// [`StructureIndex::refresh`] after a merge, reading again only what the
    /// merge's `effect` says changed.
    pub(crate) fn refresh_after(&mut self, id: NodeId, doc: &NodeDoc, effect: NodeUpdateEffect) {
        match self.entries.get_mut(&id) {
            // Nothing integrated, but an update may have parked (or a parked
            // one may still wait): only `parked` can differ, and no client
            // sees it, so the version stays.
            Some(held) if !effect.changed => held.parked = doc.missing(),
            Some(held) => {
                let next = held.refreshed(doc, effect);
                self.settle(id, next);
            }
            None => self.refresh(id, doc),
        }
    }

    fn settle(&mut self, id: NodeId, mut next: Entry) {
        match self.entries.get(&id) {
            Some(held) if held.shows_the_same(&next, id) => next.version = held.version,
            _ => next.version = self.take(),
        }
        self.put(id, next);
    }

    /// Hold an entry that moves with its document from another tree of the
    /// same history (`Tree::take_held`), as it is.
    pub(crate) fn adopt(&mut self, id: NodeId, entry: Entry) {
        self.put(id, entry);
    }

    /// Stop holding `id`'s entry (its document left the tree).
    pub(crate) fn remove(&mut self, id: NodeId) -> Option<Entry> {
        let held = self.entries.remove(&id)?;
        self.unattach(id, held.attached_to());
        Some(held)
    }

    /// The one way an entry is held: it and the host it names together.
    fn put(&mut self, id: NodeId, entry: Entry) {
        let host = entry.attached_to();
        if let Some(held) = self.entries.insert(id, entry) {
            if held.attached_to() == host {
                return;
            }
            self.unattach(id, held.attached_to());
        }
        if let Some(host) = host {
            self.attached.entry(host).or_default().insert(id);
        }
    }

    fn unattach(&mut self, id: NodeId, host: Option<NodeId>) {
        let Some(host) = host else { return };
        if let Some(ids) = self.attached.get_mut(&host) {
            ids.remove(&id);
            if ids.is_empty() {
                self.attached.remove(&host);
            }
        }
    }
}

#[cfg(test)]
mod tests;
