//! A node as a listing answers it (docs/STRUCTURE_INDEX_CONTRACT.md section
//! 2.2): everything a [`Node`] carries except the document. The server's
//! structure index (`pimble_crdt::index`) derives one per held document; a
//! client learns a node's structure from it without decoding any content.
//!
//! An entry has two parts with two clocks. The *document part* is every field
//! but [`NodeEntry::judged`]: a function of the node's own document, the same
//! for every principal, and [`NodeEntry::version`] says when it last changed.
//! The *judgement* is per principal and per connection, and
//! [`Judgement::as_of`] says which state of the store it was read from
//! (docs/STRUCTURE_INDEX_FRESHNESS.md).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{MountRef, Node, NodeId, NodeMetadata, PimbleUrl, StoreAccess};

/// A point in one open store's history: `epoch` is drawn at random each
/// time the store's index is built (every open), `seq` is that index's own
/// counter. A `seq` is only ever compared with another `seq` of the same
/// epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct EntryVersion {
    pub epoch: u64,
    pub seq: u64,
}

/// Which kinds of plugin data a node document's `data` root holds, read from
/// its keys only: a small bit set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DataKinds(u8);

impl DataKinds {
    /// Tables: a `sheet` or `sheet:<id>` key (docs/SHEETS_CONTRACT.md).
    pub const TABLES: DataKinds = DataKinds(1);
    /// Boards: a `board` key (a canvas node) or `board:<id>` (a picture in
    /// text) (docs/IMAGE_MARKUP_CONTRACT.md).
    pub const BOARDS: DataKinds = DataKinds(1 << 1);
    /// A discussion's thread: the `discussion` key (docs/DISCUSSIONS_CONTRACT.md).
    pub const DISCUSSION: DataKinds = DataKinds(1 << 2);
    /// Any other key: a metanode viewer's shared settings, which live under
    /// the viewer's id (docs/METANODES_CONTRACT.md).
    pub const SETTINGS: DataKinds = DataKinds(1 << 3);

    /// What kinds of data a `data` root holding these keys has.
    pub fn of_keys<'a>(keys: impl IntoIterator<Item = &'a str>) -> DataKinds {
        keys.into_iter().fold(DataKinds::default(), |kinds, key| kinds | DataKinds::of_key(key))
    }

    /// The kind of data one key of the `data` root holds.
    pub fn of_key(key: &str) -> DataKinds {
        match key {
            "sheet" => DataKinds::TABLES,
            "board" => DataKinds::BOARDS,
            "discussion" => DataKinds::DISCUSSION,
            _ if key.starts_with("sheet:") => DataKinds::TABLES,
            _ if key.starts_with("board:") => DataKinds::BOARDS,
            _ => DataKinds::SETTINGS,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0 == 0
    }

    /// Whether every kind in `other` is here.
    pub fn contains(&self, other: DataKinds) -> bool {
        self.0 & other.0 == other.0
    }
}

impl std::ops::BitOr for DataKinds {
    type Output = DataKinds;

    fn bitor(self, rhs: DataKinds) -> DataKinds {
        DataKinds(self.0 | rhs.0)
    }
}

/// What the server judged of a node for the principal that asked, which no
/// document says. Separate from the document part on purpose: it changes
/// without any document changing, and has its own freshness rule
/// (docs/STRUCTURE_INDEX_FRESHNESS.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Judgement {
    /// As on [`Node::access`].
    pub access: StoreAccess,
    /// As on [`Node::attachments`].
    pub attachments: u32,
    /// The store's counter when the answer was read.
    pub as_of: EntryVersion,
}

/// A node as a listing answers it: everything [`Node`] carries except the
/// document. The one way a client learns a node's structure.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeEntry {
    pub id: NodeId,
    pub parent_id: Option<NodeId>,
    pub node_type: String,
    /// Title, timestamps, tags (entered, then the text's), text tags,
    /// custom keys, fields, metanode.
    pub metadata: NodeMetadata,
    /// The node's own stored list, each id once (first occurrence kept), the
    /// node itself dropped. A function of the node's own document, so not
    /// what [`Node::children`] is (the live list, filtered by the other
    /// documents).
    pub stored_children: Vec<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub became: Option<PimbleUrl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attached_to: Option<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<DateTime<Utc>>,
    /// The first non-empty line of the text, trimmed, cut at
    /// [`crate::plan::LABEL_CHARS`] + 1 characters: enough for the label to
    /// decide its ellipsis exactly ([`crate::plan::entry_label`]).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub first_line: String,
    #[serde(default, skip_serializing_if = "DataKinds::is_empty")]
    pub data_kinds: DataKinds,
    /// When the document part last changed.
    pub version: EntryVersion,
    /// The judgement, in every answer; `None` on a notification's entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judged: Option<Judgement>,
}

impl NodeEntry {
    /// The mount's reference, when the node is one ([`Node::mount_ref`]).
    pub fn mount_ref(&self) -> Option<MountRef> {
        self.metadata.custom.get("mount_ref").and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    /// Whether the node is live: not deleted.
    pub fn is_live(&self) -> bool {
        self.deleted_at.is_none()
    }

    /// What the principal may do with the node as judged, or `fallback`
    /// (the store's access) when it carries no judgement.
    pub fn access_or(&self, fallback: StoreAccess) -> StoreAccess {
        self.judged.map_or(fallback, |j| j.access)
    }
}

impl Node {
    /// This node as an entry: its `children` as the stored list, no
    /// `deleted_at` (a `Node` does not carry one), no first line, data kinds
    /// or version (a whole node has its content instead), and the judgement
    /// of its `access` and `attachments`, as of nothing.
    pub fn entry(&self) -> NodeEntry {
        NodeEntry {
            id: self.id,
            parent_id: self.parent_id,
            node_type: self.node_type.clone(),
            metadata: self.metadata.clone(),
            stored_children: self.children.clone(),
            became: self.became.clone(),
            attached_to: self.attached_to,
            deleted_at: None,
            first_line: String::new(),
            data_kinds: DataKinds::default(),
            version: EntryVersion::default(),
            judged: Some(Judgement { access: self.access, attachments: self.attachments, as_of: EntryVersion::default() }),
        }
    }

    /// The node an entry describes, with `content` as its document. Its
    /// `children` are the entry's stored list; a caller answering the live
    /// list sets them. `access` and `attachments` are the judgement's, or
    /// `Full` and 0 without one.
    pub fn from_entry(entry: NodeEntry, content: Vec<u8>) -> Node {
        let (access, attachments) = entry.judged.map_or((StoreAccess::Full, 0), |j| (j.access, j.attachments));
        Node {
            id: entry.id,
            parent_id: entry.parent_id,
            node_type: entry.node_type,
            metadata: entry.metadata,
            content,
            children: entry.stored_children,
            became: entry.became,
            attached_to: entry.attached_to,
            attachments,
            access,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_kinds_read_each_key_kind() {
        let kinds = DataKinds::of_keys(["sheet:t1", "board:p", "kanban-viewer"]);
        assert!(kinds.contains(DataKinds::TABLES));
        assert!(kinds.contains(DataKinds::BOARDS));
        assert!(kinds.contains(DataKinds::SETTINGS));
        assert!(!kinds.contains(DataKinds::DISCUSSION));
        assert_eq!(DataKinds::of_key("board"), DataKinds::BOARDS);
        assert_eq!(DataKinds::of_key("sheet"), DataKinds::TABLES);
        assert_eq!(DataKinds::of_key("discussion"), DataKinds::DISCUSSION);
        assert!(DataKinds::of_keys(std::iter::empty()).is_empty());
    }
}
