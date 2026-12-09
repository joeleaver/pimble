//! What repair reads of each held document (docs/STRUCTURE_INDEX_CONTRACT.md
//! section 5): the analysis behind [`Tree::repair`], the share claims it
//! judges by and the scope groups of a partial replica are written once,
//! over [`StructureReads`], and read the structure index ([`StructureIndex`]).
//!
//! The same analysis over the documents themselves ([`Documents`], test
//! builds and the `index-check` feature only) is the differential oracle the
//! contract gates wave 2 on: `Tree::check_analysis` asserts that both give
//! the same issues and the same rewrites, in the same order, so an entry read
//! that differs from the document read it replaced in any corner (an
//! unparseable id, an uninitialized document, a repeated list entry, a
//! `left:` key, a share marker that is not JSON) fails on some seed.
//!
//! [`Tree::repair`]: super::Tree::repair

use std::collections::HashSet;

use pimble_core::NodeId;

use crate::index::StructureIndex;

/// The reads of one held document that repair, share claims and scope
/// groups make. Each method gives exactly the `NodeDoc` read of the same
/// name (the index's `entry_matches_document_reads` holds the entry to it),
/// and `None`/empty for a document that is not held.
pub(crate) trait StructureReads {
    /// Every held document, in no particular order.
    fn held_ids(&self) -> Vec<NodeId>;
    /// Whether `id`'s document is held, initialized or not.
    fn is_held(&self, id: NodeId) -> bool;
    /// Whether `id`'s document is held and its `node` root has arrived.
    fn is_initialized(&self, id: NodeId) -> bool;
    /// `NodeDoc::placement`: the stored `parent_id` of a node, `None` when
    /// `id` is not one (not held, uninitialized or tombstoned).
    fn placement(&self, id: NodeId) -> Option<Option<NodeId>>;
    /// The stored `parent_id` of an initialized document, tombstoned or not
    /// (`NodeDoc::stored_fields().parent_id`).
    fn stored_parent(&self, id: NodeId) -> Option<NodeId>;
    /// `NodeDoc::is_tombstone`.
    fn is_tombstone(&self, id: NodeId) -> bool;
    /// `NodeDoc::attached_to`.
    fn attached_to(&self, id: NodeId) -> Option<NodeId>;
    /// `NodeDoc::placed_under`.
    fn placed_under(&self, id: NodeId) -> Option<NodeId>;
    /// `NodeDoc::raw_children`: the list as stored, unparseable entries as `None`.
    fn raw_children(&self, id: NodeId) -> Vec<Option<NodeId>>;
    /// `NodeDoc::left_children`: what the list's own document says left it.
    fn left_children(&self, id: NodeId) -> HashSet<NodeId>;
    /// `NodeDoc::link(SHARE)`: for an initialized document, whether it
    /// carries a share marker, and its stored `parent_id`.
    fn share_link(&self, id: NodeId) -> Option<(bool, Option<NodeId>)>;
}

impl StructureReads for StructureIndex {
    fn held_ids(&self) -> Vec<NodeId> {
        self.iter().map(|(&id, _)| id).collect()
    }

    fn is_held(&self, id: NodeId) -> bool {
        self.get(id).is_some()
    }

    fn is_initialized(&self, id: NodeId) -> bool {
        self.get(id).is_some_and(|e| e.is_initialized())
    }

    fn placement(&self, id: NodeId) -> Option<Option<NodeId>> {
        self.get(id).and_then(|e| e.placement())
    }

    fn stored_parent(&self, id: NodeId) -> Option<NodeId> {
        self.get(id).and_then(|e| e.stored_parent())
    }

    fn is_tombstone(&self, id: NodeId) -> bool {
        self.get(id).is_some_and(|e| e.is_tombstone())
    }

    fn attached_to(&self, id: NodeId) -> Option<NodeId> {
        self.get(id).and_then(|e| e.attached_to())
    }

    fn placed_under(&self, id: NodeId) -> Option<NodeId> {
        self.get(id).and_then(|e| e.placed_under())
    }

    fn raw_children(&self, id: NodeId) -> Vec<Option<NodeId>> {
        self.get(id).map(|e| e.raw_children.clone()).unwrap_or_default()
    }

    fn left_children(&self, id: NodeId) -> HashSet<NodeId> {
        self.get(id).map(|e| e.left.iter().copied().collect()).unwrap_or_default()
    }

    fn share_link(&self, id: NodeId) -> Option<(bool, Option<NodeId>)> {
        self.get(id).filter(|e| e.is_initialized()).map(|e| (e.carries_share(), e.stored_parent()))
    }
}

/// The documents themselves, read as repair read them before the index: the
/// oracle side of `Tree::check_analysis`.
#[cfg(any(test, feature = "index-check"))]
pub(crate) struct Documents<'a>(pub(crate) &'a std::collections::HashMap<NodeId, crate::node_doc::NodeDoc>);

#[cfg(any(test, feature = "index-check"))]
impl StructureReads for Documents<'_> {
    fn held_ids(&self) -> Vec<NodeId> {
        self.0.keys().copied().collect()
    }

    fn is_held(&self, id: NodeId) -> bool {
        self.0.contains_key(&id)
    }

    fn is_initialized(&self, id: NodeId) -> bool {
        self.0.get(&id).is_some_and(|d| d.stored_fields().is_ok())
    }

    fn placement(&self, id: NodeId) -> Option<Option<NodeId>> {
        self.0.get(&id).and_then(|d| d.placement())
    }

    fn stored_parent(&self, id: NodeId) -> Option<NodeId> {
        self.0.get(&id).and_then(|d| d.stored_fields().ok()).and_then(|f| f.parent_id)
    }

    fn is_tombstone(&self, id: NodeId) -> bool {
        self.0.get(&id).is_some_and(|d| d.is_tombstone())
    }

    fn attached_to(&self, id: NodeId) -> Option<NodeId> {
        self.0.get(&id).and_then(|d| d.attached_to())
    }

    fn placed_under(&self, id: NodeId) -> Option<NodeId> {
        self.0.get(&id).and_then(|d| d.placed_under())
    }

    fn raw_children(&self, id: NodeId) -> Vec<Option<NodeId>> {
        self.0.get(&id).map(|d| d.raw_children()).unwrap_or_default()
    }

    fn left_children(&self, id: NodeId) -> HashSet<NodeId> {
        self.0.get(&id).map(|d| d.left_children()).unwrap_or_default()
    }

    fn share_link(&self, id: NodeId) -> Option<(bool, Option<NodeId>)> {
        self.0.get(&id).and_then(|d| d.link(pimble_core::custom_keys::SHARE))
    }
}
