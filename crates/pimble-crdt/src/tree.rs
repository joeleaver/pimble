//! The tree over node documents (docs/NODE_DOCUMENT_CONTRACT.md section 2):
//! a store's node documents, the root's id, and the operations the store
//! document used to offer. There is no tree document: a node's place is in its
//! own document (`parent_id`) and in its parent's (`children`), and
//! [`Tree::repair`] (decision 9 of docs/history/HARDENING_CONTRACT.md, over
//! documents) settles what concurrent edits leave inconsistent.
//!
//! Every operation edits the documents it touches, each in its own
//! transaction, and returns a [`TreeEdit`] naming them with the update each
//! transaction produced, so a caller can persist and broadcast per document.
//!
//! A *node* is a held document that is initialised and not tombstoned. Only
//! nodes are in the tree: a tombstoned document is never listed, appended to
//! a list or read as a parent, and neither is a content-only document (one
//! whose `node` root has not arrived yet). Tombstoned documents keep their
//! children lists as they were, so an undelete finds the subtree again.
//!
//! A node never leaves a share (docs/MOVE_CONTRACT.md). [`Tree::shares`] and
//! [`Tree::leaves_a_share`] say what a move would do, [`Tree::move_or_transplant`]
//! is what every caller moves a node with (a plain [`Tree::move_node`] inside a
//! share or outside all of them, a [`Tree::transplant`] when the move would
//! take the node out of one: new documents where it lands, a tombstone where
//! it was), and repair does not complete a move the operations would not have
//! made (`analyze`, "the list wins").
//!
//! An *attachment* (docs/DISCUSSIONS_CONTRACT.md section 1: a discussion on a
//! node) is a live document whose `node` root names a host (`attached_to`)
//! instead of a parent. It is in no list, repair never places it, and it is
//! shown only while its host is a node ([`Tree::attachments_of`]). A delete of
//! its host hides it and an undelete brings it back; a transplant of its host
//! makes it again under the new host, like the rest of the subtree.

use std::collections::{HashMap, HashSet};

use pimble_core::NodeId;

use crate::error::{CrdtError, Result};
use crate::node_doc::{NodeDoc, NodeFields, NodeUpdateEffect};
use crate::index::{DocMut, Entry, EntryVersion, HeldDoc, StructureIndex};

pub use crate::store_document::{NodeInfo, TreeIssue};

/// What [`Tree::wake`] found.
#[derive(Debug)]
pub enum Woke {
    /// The file is the document the entry was derived from.
    AsIndexed,
    /// The file changed while the document rested: the entry it had (boxed:
    /// an entry is several hundred bytes, `AsIndexed` none).
    Changed { before: Box<Entry> },
}

mod editing;
mod helpers;
mod shape;
mod reads;
mod scopes;
mod shares;

/// What a tree operation changed: per touched document, the v1 update its
/// transaction produced.
#[derive(Debug, Clone, Default)]
pub struct TreeEdit {
    pub touched: Vec<(NodeId, Vec<u8>)>,
}

impl TreeEdit {
    pub fn is_empty(&self) -> bool {
        self.touched.is_empty()
    }

    pub fn node_ids(&self) -> Vec<NodeId> {
        self.touched.iter().map(|(id, _)| *id).collect()
    }

    fn push(&mut self, id: NodeId, update: Option<Vec<u8>>) {
        if let Some(update) = update {
            self.touched.push((id, update));
        }
    }
}

/// A subtree read out of a tree as data ([`Tree::take_cutting`]), to be planted
/// once, in the same tree or another ([`Tree::plant`]): the two halves of a
/// transplant between two stores (docs/MOVE_CONTRACT.md "The operation:
/// transplant"). It holds nothing of the documents it was read from but what
/// they say now: no yrs history, no share marker, no ids but as a record of
/// where each node came from. Planting consumes it, and it cannot be cloned:
/// planted twice, the two plantings' content would be one CRDT history under
/// two ids.
pub struct Cutting {
    nodes: Vec<CuttingNode>,
}

/// One node of a [`Cutting`].
#[non_exhaustive]
pub struct CuttingNode {
    /// The id the node had where it was read. The planted node gets a new one.
    pub source_id: NodeId,
    /// Its parent's index in [`Cutting::nodes`]; `None` for the first, the
    /// subtree's root. For an attachment, its host's index.
    pub parent: Option<usize>,
    /// An attachment of the node at `parent`, not a child of it: planted as
    /// one. Attachments come after every node of the subtree.
    pub attached: bool,
    pub node_type: String,
    pub title: String,
    pub tags: Vec<String>,
    /// Every custom field but the share marker.
    pub custom: HashMap<String, serde_json::Value>,
    /// The node's fields, name and value (`field:<name>` keys).
    pub fields: Vec<(String, String)>,
    /// A metanode's viewer and source as stored: a kanban stays a kanban
    /// (until 2026-11-04 a move between stores dropped both).
    pub metanode_viewer: Option<String>,
    pub metanode_source: Option<String>,
    pub created_at: String,
    /// The plugin root as JSON (`NodeDoc::data_json`).
    pub data: serde_json::Value,
    /// The plugin root copied with its yrs types (`NodeDoc::fresh_data`):
    /// what is planted, since a board's shapes do not survive JSON. `None`
    /// when it is empty.
    data_copy: Option<Vec<u8>>,
    /// The content as a new document's bytes (`NodeDoc::fresh_content`);
    /// `None` when the node has no projection.
    content: Option<Vec<u8>>,
}

/// What [`Tree::plant`] made: the new root and, per node of the cutting, the
/// id it had where it was read and the id it has now, in the cutting's
/// preorder. The source tree records the pairs on its tombstones
/// ([`Tree::remove_transplanted`]) so a link to an original follows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planted {
    pub root: NodeId,
    pub ids: Vec<(NodeId, NodeId)>,
}

impl Cutting {
    /// The nodes in preorder: the subtree's root first, every node after its
    /// parent, siblings in their list's order.
    pub fn nodes(&self) -> &[CuttingNode] {
        &self.nodes
    }

    /// How many nodes it holds (at least one).
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

impl CuttingNode {
    pub fn has_content(&self) -> bool {
        self.content.is_some()
    }
}

// A server carries a cutting from one store's lock to another's, across an
// `.await`. Fail here, not there.
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<Cutting>();
};

/// A walk up the tree from a document by stored `parent_id`s, through held,
/// initialised documents, tombstoned or not (a deleted document stays where it
/// was, and with its share).
struct Ancestry {
    /// The document the walk started at, then its ancestors, nearest first;
    /// with each, whether it carries a share marker.
    chain: Vec<(NodeId, bool)>,
    /// Whether the walk ended knowing everything above its start: at the
    /// tree's root, at a document with no parent, or where it met itself (a
    /// cycle, every member of it held). `false` when it ended at a document
    /// this device does not hold, or holds without its `node` root: what is
    /// above that is unknown here.
    complete: bool,
}

impl Ancestry {
    fn names(&self, id: NodeId) -> bool {
        self.chain.iter().any(|(member, _)| *member == id)
    }

    fn shares(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.chain.iter().filter(|(_, carries)| *carries).map(|(id, _)| *id)
    }
}

/// What the lists that name a node say against where its `parent_id` would
/// put it (`Tree::share_claim`).
enum ShareClaim {
    /// No list naming it is in a share the destination is outside of.
    None,
    /// This list is, and the destination is known to be outside: the list wins.
    Wins(NodeId),
    /// A list is in a share the destination is not known to be in, and what
    /// is above the destination is not all held: not judged.
    Unknown,
}

/// A store's node documents, and the structure index beside them
/// (docs/STRUCTURE_INDEX_CONTRACT.md section 3): an entry for every held
/// document, tombstones and uninitialized documents included, and for
/// nothing else, kept under the same `&mut Tree` borrow as the documents.
///
/// A held document is *resident* (decoded in `docs`) or *at rest* (its entry
/// alone; its file is the document: docs/DOCS_AT_REST_CONTRACT.md). Every
/// operation names the documents it needs from the index before it changes
/// anything and answers [`CrdtError::AtRest`] when one of them is at rest.
///
/// [`CrdtError::AtRest`]: crate::CrdtError::AtRest
pub struct Tree {
    root: NodeId,
    docs: HashMap<NodeId, NodeDoc>,
    index: StructureIndex,
}

/// What one document gets from a repair: the node, its new `parent_id` if
/// any, the list indices to remove (descending) and the ids to append.
type DocRepair = (NodeId, Option<(NodeId, bool)>, Vec<usize>, Vec<NodeId>);

/// Read-only analysis of the tree's current shape, shared by
/// [`Tree::validate_tree`] and [`Tree::repair`] so the two can never drift
/// apart: `validate_tree` reports exactly the issues, `repair` applies exactly
/// the fixes computed alongside them.
#[derive(Debug, PartialEq, Eq)]
struct TreeAnalysis {
    issues: Vec<TreeIssue>,
    /// `(node, new_parent, placed)` whose stored `parent_id` needs to change
    /// (decision 9 step 3). `placed` is whether `placed_under` is written with
    /// it: yes for a decision made from lists and shares (a share's claim, an
    /// orphan or a detached node put under the root), which every device is
    /// then to honour; no for a cycle broken by sending its smallest member
    /// to the root, which a list in a share may still claim (`NodeDoc::write_parent_only`).
    parent_rewrites: Vec<(NodeId, NodeId, bool)>,
    /// Per-owner children-list surgery (decision 9 steps 4-5): `remove_indices`
    /// are indices into the *current* stored array, in descending order (so
    /// removing one never shifts one still to be removed); `appends` go at the
    /// end. Entries not named here are left alone: a wholesale rebuild would
    /// make fresh copies of the correct entries too, and two replicas
    /// rebuilding the same list would then hold two copies of each once
    /// exchanged.
    list_rewrites: Vec<(NodeId, Vec<usize>, Vec<NodeId>)>,
}

impl TreeAnalysis {
    /// The documents the repair of this analysis writes.
    fn rewritten(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.parent_rewrites.iter().map(|(id, _, _)| *id).chain(self.list_rewrites.iter().map(|(owner, _, _)| *owner))
    }
}

impl Tree {
    /// A new store: a root folder named `name`.
    pub fn new(root: NodeId, name: &str, now: &str) -> Result<Self> {
        let mut doc = NodeDoc::new();
        doc.init(pimble_core::node_types::FOLDER, name, None, now)?;
        Ok(Self::from_docs(root, HashMap::from([(root, doc)])))
    }

    /// The documents a store holds, as loaded from disk, and their index,
    /// built here with a new epoch (an open; the index is never persisted).
    /// Nothing is repaired here; the caller runs [`Tree::repair`] after
    /// loading.
    pub fn from_docs(root: NodeId, docs: HashMap<NodeId, NodeDoc>) -> Self {
        let mut index = StructureIndex::opened();
        for (&id, doc) in &docs {
            index.build(id, doc);
        }
        Self { root, docs, index }
    }

    /// The entries of a store's documents with none of them resident: an
    /// open that read each file, derived its entry and dropped it
    /// (docs/DOCS_AT_REST_CONTRACT.md section 7). A new epoch, as
    /// [`Tree::from_docs`].
    pub fn from_entries(root: NodeId, entries: impl IntoIterator<Item = (NodeId, Entry)>) -> Self {
        let mut index = StructureIndex::opened();
        let as_of = index.as_of();
        for (id, mut entry) in entries {
            entry.version = as_of;
            index.adopt(id, entry);
        }
        Self { root, docs: HashMap::new(), index }
    }

    /// An empty tree rooted at `root` continuing `from`'s history: documents
    /// move into it with their entries ([`Tree::take_held`]) for a while (a
    /// scope's repair), and what it changes is a change of `from`'s store.
    pub(crate) fn continuing(from: &Tree, root: NodeId) -> Self {
        Self { root, docs: HashMap::new(), index: StructureIndex::continuing(&from.index) }
    }

    /// Take back the counter of a tree made with [`Tree::continuing`].
    pub(crate) fn catch_up(&mut self, with: &Tree) {
        self.index.catch_up(&with.index);
    }

    pub(crate) fn set_root(&mut self, root: NodeId) {
        self.root = root;
    }

    pub fn root(&self) -> NodeId {
        self.root
    }

    // ── Documents ────────────────────────────────────────────────────────

    /// `id`'s document when it is resident: `None` for one at rest as for one
    /// not held. A reader that needs the document whatever its residency asks
    /// the store, which can read it from its file.
    pub fn resident(&self, id: NodeId) -> Option<&HeldDoc> {
        self.docs.get(&id).map(HeldDoc::of)
    }

    /// A resident document to write: its entry is refreshed when the guard drops.
    pub fn resident_mut(&mut self, id: NodeId) -> Option<DocMut<'_>> {
        let doc = self.docs.get_mut(&id)?;
        Some(DocMut::new(id, doc, &mut self.index))
    }

    /// Whether `id` is held and decoded.
    pub fn is_resident(&self, id: NodeId) -> bool {
        self.docs.contains_key(&id)
    }

    /// Whether `id` is held (an entry), resident or at rest.
    pub fn is_held(&self, id: NodeId) -> bool {
        self.index.get(id).is_some()
    }

    /// The resident documents' ids.
    pub fn resident_ids(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.docs.keys().copied()
    }

    /// Stop holding `id` decoded and keep its entry: the document is at rest,
    /// its file being all of it. Only the store calls this, and only for a
    /// document its file holds exactly (written since its last change).
    /// `None` when `id` is not resident.
    pub fn rest(&mut self, id: NodeId) -> Option<NodeDoc> {
        self.docs.remove(&id)
    }

    /// Hold `doc`, read from its file, decoded for `id`, which is held at
    /// rest. [`Woke::AsIndexed`] when the document derives exactly the entry
    /// held; otherwise the file changed while the document rested (another
    /// process wrote it): the entry is derived again and the one it replaced
    /// is answered, for the caller to announce as a folder merge
    /// (docs/DOCS_AT_REST_CONTRACT.md section 5). An error for an id that is
    /// resident or not held, leaving the tree as it was.
    pub fn wake(&mut self, id: NodeId, doc: NodeDoc) -> Result<Woke> {
        if self.docs.contains_key(&id) {
            return Err(CrdtError::Serialization(format!("node {id} is already resident")));
        }
        let Some(held) = self.index.get(id) else {
            return Err(CrdtError::KeyNotFound(format!("node {id}")));
        };
        let woke = if held.derives_the_same(&Entry::of(&doc, held.version)) {
            Woke::AsIndexed
        } else {
            let before = Box::new(held.clone());
            self.index.refresh(id, &doc);
            Woke::Changed { before }
        };
        self.docs.insert(id, doc);
        Ok(woke)
    }

    /// Hold a document (a peer's, the importer's). Replaces one already held,
    /// resident or at rest.
    pub fn insert_doc(&mut self, id: NodeId, doc: NodeDoc) {
        self.index.refresh(id, &doc);
        self.docs.insert(id, doc);
    }

    /// Stop holding a document (a purge): its entry goes, and its document
    /// when resident. Not a delete: see [`Tree::remove_node`]. Whether it was
    /// held at all is [`Tree::is_held`] before.
    pub fn take_doc(&mut self, id: NodeId) -> Option<NodeDoc> {
        self.index.remove(id);
        self.docs.remove(&id)
    }

    /// Stop holding a document, handing back its entry with it (and its
    /// decoded document when resident), so that a tree of the same history
    /// ([`Tree::hold_taken`]) holds both without deriving anything again.
    /// Every resident document has an entry, so a missing one is a broken
    /// index: debug builds stop there, and release builds derive the entry
    /// rather than hand on a tree without it.
    pub(crate) fn take_held(&mut self, id: NodeId) -> Option<(Option<NodeDoc>, Entry)> {
        let doc = self.docs.remove(&id);
        let held = self.index.remove(id);
        match (doc, held) {
            (doc, Some(entry)) => Some((doc, entry)),
            (Some(doc), None) => {
                debug_assert!(false, "document {id} is held without an index entry");
                let entry = Entry::of(&doc, self.index.as_of());
                Some((Some(doc), entry))
            }
            (None, None) => None,
        }
    }

    /// Hold what [`Tree::take_held`] took from a tree of the same history.
    pub(crate) fn hold_taken(&mut self, id: NodeId, doc: Option<NodeDoc>, entry: Entry) {
        self.index.adopt(id, entry);
        if let Some(doc) = doc {
            self.docs.insert(id, doc);
        }
    }

    /// Every held document, tombstones included, whose stored `parent_id` is
    /// one of `parents`: the documents a repair of those lists judged. Sent
    /// again whole when two devices keep undoing each other's repair of a
    /// list (one of them lacks part of a child's document, most often its
    /// tombstone).
    pub fn documents_under(&self, parents: &HashSet<NodeId>) -> Vec<NodeId> {
        let mut ids: Vec<NodeId> =
            self.index.iter().filter(|(_, e)| e.stored_parent().is_some_and(|p| parents.contains(&p))).map(|(&id, _)| id).collect();
        ids.sort_by_key(|id| id.to_string());
        ids
    }

    /// Every held document's id, tombstoned ones included, resident or at rest.
    pub fn ids(&self) -> Vec<NodeId> {
        self.index.iter().map(|(&id, _)| id).collect()
    }

    /// Merge a peer's update into `id`'s document, creating it when unknown,
    /// and refresh its entry from what the merge changed. `AtRest` when `id`
    /// is held at rest.
    ///
    /// An unknown id is held only when the merge worked and left something
    /// to keep (it integrated, or it parked structs or deletes): a document
    /// made from bytes that do not merge, or from an update that holds
    /// nothing, would be an entry with nothing worth a file behind it, and
    /// once put to rest one with no file at all.
    pub fn apply_update(&mut self, id: NodeId, update: &[u8]) -> Result<NodeUpdateEffect> {
        self.need([id])?;
        let Some(doc) = self.docs.get_mut(&id) else {
            let mut doc = NodeDoc::new();
            let effect = doc.apply_update(update)?;
            if !doc.is_blank() {
                self.index.refresh(id, &doc);
                self.docs.insert(id, doc);
            }
            return Ok(effect);
        };
        let merged = doc.apply_update(update);
        match &merged {
            Ok(effect) => self.index.refresh_after(id, doc, *effect),
            // A failed merge may have integrated part of the update before it
            // failed: the entry follows whatever the document holds now.
            Err(_) => self.index.refresh(id, doc),
        }
        merged
    }

    // ── The index ────────────────────────────────────────────────────────

    /// `id`'s index entry: held exactly when its document is.
    pub fn entry(&self, id: NodeId) -> Option<&Entry> {
        self.index.get(id)
    }

    /// The structure index: every held document's entry, and the store's counter.
    pub fn index(&self) -> &StructureIndex {
        &self.index
    }

    /// A judgement input changed (docs/STRUCTURE_INDEX_CONTRACT.md section
    /// 2.1): take a `seq` for it.
    pub fn judgement_changed(&mut self) -> EntryVersion {
        self.index.judgement_changed()
    }


    /// Panic unless the index is exactly what building it again would give:
    /// an entry for every resident document, each equal to [`Entry::of`] its
    /// document (every field but `version`, which the index stamps). A
    /// document at rest has only its entry, which its file is checked against
    /// when it wakes ([`Tree::wake`]). What tests call after every path that
    /// changes a document, so a path that forgets to refresh an entry fails
    /// there.
    #[cfg(any(test, debug_assertions, feature = "index-check"))]
    pub fn check_index(&self) {
        for (&id, doc) in &self.docs {
            let entry = self.index.get(id).unwrap_or_else(|| panic!("resident document {id} has no index entry"));
            let rebuilt = Entry::of(doc, entry.version);
            assert!(entry.derives_the_same(&rebuilt), "the entry of {id} is stale:\n  held:    {entry:?}\n  rebuilt: {rebuilt:?}");
        }
        assert!(self.index.attachments_agree(), "the attachments held by host are what the entries name");
    }

    /// Whether every held document is resident: what the differential
    /// oracles over the documents need (`check_analysis`).
    pub fn all_resident(&self) -> bool {
        self.docs.len() == self.index.len()
    }

    // ── Reading ──────────────────────────────────────────────────────────

    /// Held, initialised and not deleted.
    pub fn has_node(&self, id: NodeId) -> bool {
        self.index.get(id).is_some_and(Entry::is_live)
    }

    /// Every undeleted node.
    pub fn list_node_ids(&self) -> Vec<NodeId> {
        self.index.iter().filter(|(_, e)| e.is_live()).map(|(&id, _)| id).collect()
    }

    pub fn get_node_info(&self, id: NodeId) -> Result<NodeInfo> {
        let f = self.require_node(id)?;
        Ok(NodeInfo {
            id,
            parent_id: f.parent_id,
            node_type: f.node_type,
            title: f.title,
            tags: f.tags,
            custom: f.custom,
            created_at: f.created_at,
            modified_at: f.modified_at,
        })
    }

    /// The fields of a live node (what [`Tree::get_node_info`] is built
    /// from), for [`NodeFields::into_node`]: an error for an id that is not
    /// held, not initialised or deleted. The text tags are the index's
    /// (docs/HASHTAGS_CONTRACT.md): derived from the text when it changed,
    /// never stored, and not walked for again here.
    pub fn live_fields(&self, id: NodeId) -> Result<NodeFields> {
        self.require_node(id)
    }

    /// The undeleted, held children of `id` in stored order, each once: the
    /// stored list with every entry that is not a node dropped and a repeat
    /// collapsed to its first occurrence, which is what repair keeps of it.
    /// What repair would add (a node listed nowhere yet) or move (a node
    /// listed here whose `parent_id` says elsewhere) is not settled until it
    /// runs; between a merge and its repair a node can show in two lists or
    /// none (docs/NODE_DOCUMENT_CONTRACT.md section 2).
    pub fn get_children(&self, id: NodeId) -> Result<Vec<NodeId>> {
        self.require_node(id)?;
        let entry = self.index.get(id).expect("a node has an entry");
        Ok(entry.stored_children(id).into_iter().filter(|&child| self.has_node(child)).collect())
    }

    /// `root` and everything under it, preorder, undeleted; a node counts as
    /// a child where its `parent_id` and the parent's list agree.
    pub fn subtree_ids(&self, root: NodeId) -> Result<Vec<NodeId>> {
        self.require_node(root)?;
        Ok(self.collect_subtree(root, &|f| f.deleted_at.is_none()))
    }
}

#[cfg(test)]
mod tests;
