//! What a row holds of a node: its entry (`pimble_core::NodeEntry`,
//! docs/STRUCTURE_INDEX_CONTRACT.md section 2.2), never its document. A view
//! that shows a document holds it through its own session (`doc_session`)
//! or asks the backend for it (`BackendCommand::GetNode`); a row only ever
//! needs the node's structure, its label and what its menu snapshots.
//!
//! The API still answers whole nodes (until wave 5 of the contract), so the
//! entry of each node that arrives is taken here, once: its first line and
//! the kinds of data it holds are read from the document as it arrives, and
//! the document itself is let go of.

use pimble_core::{DataKinds, MountRef, Node, NodeEntry, NodeId, NodeMetadata, StoreAccess};
use yrs::{Map, Transact};

/// The entry of a node as the backend answered it: everything a row holds.
/// Its stored children are the list the answer carried (the live list: the
/// API filters it today), its judgement the answer's `access` and
/// `attachments`, and its first line and data kinds read from its document,
/// the one decode a row's label ever costs.
pub fn row_entry(node: &Node) -> NodeEntry {
    let mut entry = node.entry();
    if let Ok(doc) = pimble_crdt::NodeDoc::load(&node.content) {
        entry.first_line = pimble_core::plan::first_line(&doc.text());
        let txn = doc.ydoc().transact();
        entry.data_kinds = DataKinds::of_keys(doc.data_root().keys(&txn));
    }
    entry
}

/// What a row reads of an entry beyond its fields: the judgement the
/// backend answered with it.
pub trait RowEntry {
    /// What this device may do to the node, as the server judged it; `Full`
    /// before any judgement (as `Node::from_entry` reads it).
    fn access(&self) -> StoreAccess;
    /// How many attachments (discussions) the node hosts, as judged.
    fn attachments(&self) -> u32;
    /// The node judged `access`, its attachments as they were.
    fn set_access(&mut self, access: StoreAccess);
    /// The node judged to host `attachments`, its access as it was.
    fn set_attachments(&mut self, attachments: u32);
}

impl RowEntry for NodeEntry {
    fn access(&self) -> StoreAccess {
        self.judged.map_or(StoreAccess::Full, |j| j.access)
    }

    fn attachments(&self) -> u32 {
        self.judged.map_or(0, |j| j.attachments)
    }

    fn set_access(&mut self, access: StoreAccess) {
        let attachments = self.attachments();
        let as_of = self.judged.map(|j| j.as_of).unwrap_or_default();
        self.judged = Some(pimble_core::Judgement { access, attachments, as_of });
    }

    fn set_attachments(&mut self, attachments: u32) {
        let access = self.access();
        let as_of = self.judged.map(|j| j.as_of).unwrap_or_default();
        self.judged = Some(pimble_core::Judgement { access, attachments, as_of });
    }
}

/// The parts of a node that what decides how it is shown reads (its viewer,
/// its icon, whether it is a mount): the same of a row's entry and of a
/// whole node the backend answered, so one rule serves both.
pub trait NodeShape {
    fn id(&self) -> NodeId;
    fn node_type(&self) -> &str;
    fn metadata(&self) -> &NodeMetadata;
    fn parent_id(&self) -> Option<NodeId>;

    /// Whether the node is a mount placeholder (`Node::is_mount`).
    fn is_mount(&self) -> bool {
        self.node_type() == pimble_core::node_types::MOUNT
    }

    /// The mount's reference, when it reads as one (`Node::mount_ref`).
    fn mount_ref(&self) -> Option<MountRef> {
        self.metadata().custom.get("mount_ref").and_then(|v| serde_json::from_value(v.clone()).ok())
    }
}

impl NodeShape for NodeEntry {
    fn id(&self) -> NodeId {
        self.id
    }

    fn node_type(&self) -> &str {
        &self.node_type
    }

    fn metadata(&self) -> &NodeMetadata {
        &self.metadata
    }

    fn parent_id(&self) -> Option<NodeId> {
        self.parent_id
    }
}

impl NodeShape for Node {
    fn id(&self) -> NodeId {
        self.id
    }

    fn node_type(&self) -> &str {
        &self.node_type
    }

    fn metadata(&self) -> &NodeMetadata {
        &self.metadata
    }

    fn parent_id(&self) -> Option<NodeId> {
        self.parent_id
    }
}

/// What a row calls its node (`pimble_core::plan::entry_label`, the same
/// rule as `display_label`): its title, or an untitled note's first line.
pub fn entry_label(entry: &NodeEntry) -> String {
    pimble_core::plan::entry_label(entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pimble_crdt::NodeDoc;

    /// The entry a row takes is the node's, its label the one the document
    /// gives (first line cut at 25 characters with the ellipsis), and it
    /// carries no document.
    #[test]
    fn a_row_entry_labels_as_the_document_does() {
        let mut doc = NodeDoc::new();
        doc.init("document", "", None, "2026-12-09T00:00:00Z").unwrap();
        doc.replace_plain_text("A first line that runs well past the cut\nsecond").unwrap();
        let mut node = doc.fields().unwrap().into_node(pimble_core::NodeId::new());
        node.content = doc.save();
        node.attachments = 2;
        node.access = StoreAccess::Read;

        let entry = row_entry(&node);
        assert_eq!(entry_label(&entry), crate::state::display_label_from_node(&node));
        assert_eq!(entry_label(&entry), "A first line that runs we…");
        assert_eq!((entry.access(), entry.attachments()), (StoreAccess::Read, 2));
        assert!(entry.data_kinds.is_empty());

        let mut titled = node.clone();
        titled.metadata.title = "Named".into();
        titled.metadata.custom.insert(pimble_core::custom_keys::EXPLICIT_TITLE.into(), serde_json::Value::Bool(true));
        assert_eq!(entry_label(&row_entry(&titled)), "Named");
    }
}
