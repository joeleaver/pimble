//! Node types - the fundamental unit of content in Pimble

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

use crate::{StoreAccess, StoreId};

/// Unique identifier for a node
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct NodeId(pub Uuid);

/// Where among a parent's children a node goes (docs/TREE_CONTRACT.md "Places
/// on the wire"): an anchor, never an index, so a place chosen against one
/// copy of a list means the same in a copy that changed meanwhile. Resolved
/// where the edit is made; `After` a node the list no longer names is `Last`.
/// On the wire: `"first"`, `"last"`, `{ "after": "<node id>" }`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    First,
    #[default]
    Last,
    After(NodeId),
}

impl NodeId {
    /// Create a new random NodeId
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    /// Create a NodeId from an existing UUID
    pub fn from_uuid(uuid: Uuid) -> Self {
        Self(uuid)
    }

    /// Parse a NodeId from a string
    pub fn parse(s: &str) -> Result<Self, uuid::Error> {
        Ok(Self(Uuid::parse_str(s)?))
    }

    /// Get the underlying UUID
    pub fn as_uuid(&self) -> &Uuid {
        &self.0
    }
}

impl Default for NodeId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A Node is the fundamental unit of content in Pimble
///
/// Nodes form trees within Stores. Each node has:
/// - A unique identifier
/// - An optional parent (root nodes have no parent)
/// - A type that determines how content is interpreted
/// - Metadata (title, timestamps, tags)
/// - Content stored as CRDT data
/// - Ordered children
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Node {
    /// Unique identifier for this node
    pub id: NodeId,

    /// Parent node ID (None for root nodes)
    pub parent_id: Option<NodeId>,

    /// Node type identifier (e.g., "document", "folder", "image")
    pub node_type: String,

    /// Node metadata
    pub metadata: NodeMetadata,

    /// Raw CRDT content bytes (a yrs document)
    /// This is managed by pimble-crdt
    #[serde(with = "serde_bytes_base64")]
    pub content: Vec<u8>,

    /// Ordered list of child node IDs
    pub children: Vec<NodeId>,

    /// On a tombstone left by a transplant: the node this one became
    /// (docs/LINKS_CONTRACT.md "`became`"). Following a link to a deleted
    /// node follows this; a live node's is ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub became: Option<crate::PimbleUrl>,

    /// On an attachment (a discussion on a node, docs/DISCUSSIONS_CONTRACT.md
    /// section 1): the node it belongs to. An attachment is in no children
    /// list and has no `parent_id`; it goes where its host goes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attached_to: Option<NodeId>,

    /// How many live attachments (discussions) the node has, as the server
    /// that answered counts them: reported with the answer like `access`,
    /// never stored. 0 is not serialized.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub attachments: u32,

    /// What the device that asked may change of this node, as the server
    /// that answered judges it (docs/NODE_DOCUMENT_CONTRACT.md section 5,
    /// "Roles"): `Read` under a root the account holds as a reader, or for a
    /// caller whose role does not cover a write of this node; `Full`
    /// otherwise. A judgement reported with the answer, never stored in a
    /// node document, and never read from a request: the server that takes a
    /// write judges it again. `Full` is not serialized, and a payload
    /// without the field (an older server) reads as `Full`.
    #[serde(default, skip_serializing_if = "StoreAccess::is_full")]
    pub access: StoreAccess,
}

impl Node {
    /// Create a new node with the given type
    pub fn new(node_type: impl Into<String>) -> Self {
        let now = Utc::now();
        Self {
            id: NodeId::new(),
            parent_id: None,
            node_type: node_type.into(),
            metadata: NodeMetadata {
                title: String::new(),
                created_at: now,
                modified_at: now,
                tags: Vec::new(),
                text_tags: Vec::new(),
                custom: HashMap::new(),
                fields: Vec::new(),
                metanode: None,
            },
            content: Vec::new(),
            children: Vec::new(),
            became: None,
            attached_to: None,
            attachments: 0,
            access: StoreAccess::Full,
        }
    }

    /// Create a new folder node
    pub fn folder(title: impl Into<String>) -> Self {
        let mut node = Self::new("folder");
        node.metadata.title = title.into();
        node
    }

    /// Create a new document node
    pub fn document(title: impl Into<String>) -> Self {
        let mut node = Self::new("document");
        node.metadata.title = title.into();
        node
    }

    /// Set the parent of this node
    pub fn with_parent(mut self, parent_id: NodeId) -> Self {
        self.parent_id = Some(parent_id);
        self
    }

    /// Update the modified timestamp to now
    pub fn touch(&mut self) {
        self.metadata.modified_at = Utc::now();
    }

    /// Add a child node ID
    pub fn add_child(&mut self, child_id: NodeId) {
        if !self.children.contains(&child_id) {
            self.children.push(child_id);
            self.touch();
        }
    }

    /// Remove a child node ID
    pub fn remove_child(&mut self, child_id: &NodeId) -> bool {
        if let Some(pos) = self.children.iter().position(|id| id == child_id) {
            self.children.remove(pos);
            self.touch();
            true
        } else {
            false
        }
    }

    /// Create a new mount node referencing a subtree in another store, with
    /// no `source_path` hint. Prefer [`Node::mount_with_ref`] when a hint is
    /// available (e.g. from the store registry at mount-creation time).
    pub fn mount(source_store: StoreId, source_node: NodeId) -> Self {
        Self::mount_with_ref(MountRef {
            source_store,
            source_node,
            source_path: None,
            source_remote: None,
        })
    }

    /// Create a new mount node from a fully-formed [`MountRef`] (including
    /// any `source_path` hint).
    pub fn mount_with_ref(mount_ref: MountRef) -> Self {
        let mut node = Self::new(node_types::MOUNT);
        node.metadata.custom.insert(
            "mount_ref".to_string(),
            serde_json::to_value(&mount_ref).expect("MountRef serialization should not fail"),
        );
        node
    }

    /// Get the mount reference if this is a mount node
    pub fn mount_ref(&self) -> Option<MountRef> {
        self.metadata
            .custom
            .get("mount_ref")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    /// Check if this node is a mount point
    pub fn is_mount(&self) -> bool {
        self.node_type == node_types::MOUNT
    }
}

/// Keys in [`NodeMetadata::custom`] the app and importers agree on.
pub mod custom_keys {
    /// `true` once a user named the node; the tree stops deriving its label from content.
    pub const EXPLICIT_TITLE: &str = "explicit_title";
    /// A Tabler icon name (kebab-case, e.g. `"star"`) shown instead of the type's icon.
    pub const ICON: &str = "icon";
    /// A CSS colour (`#rrggbb`) for the node's icon and label in the tree.
    pub const COLOR: &str = "color";
    /// A CSS colour (`#rrggbb`) the node's whole row in the tree is tinted with
    /// (Scrivener's full-width binder labels). Independent of [`COLOR`].
    pub const BACKGROUND: &str = "background";
    /// A [`super::ShareMarker`]: this node is a share's root (docs/NODE_DOCUMENT_CONTRACT.md).
    pub const SHARE: &str = "share";
    /// How the node's paragraphs were drawn before themes:
    /// [`super::SPACED_PARAGRAPHS`] or `"compact"` (docs/PARAGRAPHS_CONTRACT.md).
    /// Read only, never written any more: a node that says spaced, under no
    /// node naming a theme, reads as the Document theme
    /// (docs/THEMES_CONTRACT.md section 4).
    pub const PARAGRAPHS: &str = "paragraphs";
    /// The document theme the node and everything under it reads in, unless a
    /// node nearer names another (docs/THEMES_CONTRACT.md section 3.2): a
    /// built-in's id (`builtin:book`) or a theme node's id in the same store.
    /// Looked up on the chain when drawn, never copied to children.
    pub const THEME: &str = "theme";
}

/// [`custom_keys::PARAGRAPHS`]'s value for a gap between paragraphs.
pub const SPACED_PARAGRAPHS: &str = "spaced";

/// What a shared node carries in `metadata.custom["share"]`
/// (docs/NODE_DOCUMENT_CONTRACT.md section 5). The share is the scope
/// `(store, this node)`; the marker names the key its documents' data keys are
/// wrapped under for the share's members, the accounts service that holds the
/// grants, and the name the owner gave it. It is in the node's own document, so
/// it replicates to every copy including a recipient's, which is fine: a
/// recipient may know they are inside a share.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareMarker {
    pub v: u8,
    /// The share key's id (a scope key, docs/NODE_DOCUMENT_CONTRACT.md "Keys").
    pub key_id: Uuid,
    /// The accounts service, e.g. `https://pimble.app`.
    pub url: String,
    /// The share's display name, as the owner typed it.
    pub name: String,
}

/// A share a node left in a move (docs/MOVE_CONTRACT.md): a move that would
/// take a node out of a share is, for that share, a delete, and where it lands
/// a new node is made. Named by the share's root node and the display name on
/// its marker (`ShareMarker.name`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftShare {
    pub root: NodeId,
    pub name: String,
}

/// One entry of "Recently Deleted..." (docs/MOVE_CONTRACT.md "Seeing and
/// undoing what was removed"): a top-most tombstone (the node a deletion
/// started at; `undeleteNode` brings back what it took with it), or a live
/// node no held list names.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeletedNode {
    pub node: Node,
    /// The title of the folder it was in, when that folder is held here.
    pub parent_title: Option<String>,
    /// When it was deleted (RFC 3339); `None` for a live node no list names.
    pub deleted_at: Option<String>,
    /// For a live node no list names: where "Put Back" moves it (the root of
    /// the scope that reaches it, or the store's root). `None` for a
    /// tombstone, which `undeleteNode` puts back where it was.
    pub put_back_under: Option<NodeId>,
}

impl ShareMarker {
    pub const VERSION: u8 = 1;
}

/// Metadata associated with a node
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeMetadata {
    /// Display title for the node
    pub title: String,

    /// When the node was created
    pub created_at: DateTime<Utc>,

    /// When the node was last modified
    pub modified_at: DateTime<Utc>,

    /// Tags for categorization and search: the tags entered for the node,
    /// then the #hashtags in its text that no entered tag already is
    /// (docs/HASHTAGS_CONTRACT.md). Only the entered ones are stored.
    pub tags: Vec<String>,

    /// Which of `tags` are #hashtags in the node's text, each once as first
    /// written: worked out from the text when the node is read, never stored.
    /// A tag both entered and in the text is listed here too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_tags: Vec<String>,

    /// Custom metadata fields
    pub custom: HashMap<String, serde_json::Value>,

    /// The node's own fields (docs/SHEETS_CONTRACT.md section 8): a person's
    /// named values on the node (a project's rate, a person's phone), name
    /// and value as typed, ordered by name. Pimble's own keys are `custom`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<(String, String)>,

    /// What the node shows when it is a metanode
    /// (docs/METANODES_CONTRACT.md): its viewer and source, read from the
    /// `metanode:*` keys of its `node` root. `None` for any node without a viewer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metanode: Option<crate::metanode::Metanode>,
}

impl NodeMetadata {
    /// The custom icon name, if one is set (see [`custom_keys::ICON`]).
    pub fn icon(&self) -> Option<&str> {
        self.custom.get(custom_keys::ICON).and_then(|v| v.as_str()).filter(|s| !s.is_empty())
    }

    /// Whether the node was made spaced before themes
    /// ([`custom_keys::PARAGRAPHS`]): it reads as the Document theme when no
    /// node on its chain names a theme.
    pub fn spaced_paragraphs(&self) -> bool {
        self.custom.get(custom_keys::PARAGRAPHS).and_then(|v| v.as_str()) == Some(SPACED_PARAGRAPHS)
    }

    /// The document theme the node names, if any ([`custom_keys::THEME`]).
    pub fn theme(&self) -> Option<&str> {
        self.custom.get(custom_keys::THEME).and_then(|v| v.as_str()).filter(|s| !s.is_empty())
    }

    /// The custom colour, if one is set (see [`custom_keys::COLOR`]).
    pub fn color(&self) -> Option<&str> {
        self.custom.get(custom_keys::COLOR).and_then(|v| v.as_str()).filter(|s| !s.is_empty())
    }

    /// Set or clear the custom icon.
    pub fn set_icon(&mut self, icon: Option<String>) {
        match icon.filter(|s| !s.is_empty()) {
            Some(icon) => {
                self.custom.insert(custom_keys::ICON.to_string(), serde_json::Value::String(icon));
            }
            None => {
                self.custom.remove(custom_keys::ICON);
            }
        }
    }

    /// The share marker, if this node is a share's root (see [`custom_keys::SHARE`]).
    pub fn share(&self) -> Option<ShareMarker> {
        self.custom.get(custom_keys::SHARE).and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    /// Set or clear the share marker.
    pub fn set_share(&mut self, marker: Option<&ShareMarker>) {
        match marker.and_then(|m| serde_json::to_value(m).ok()) {
            Some(value) => {
                self.custom.insert(custom_keys::SHARE.to_string(), value);
            }
            None => {
                self.custom.remove(custom_keys::SHARE);
            }
        }
    }

    /// The row colour, if one is set (see [`custom_keys::BACKGROUND`]).
    pub fn background(&self) -> Option<&str> {
        self.custom.get(custom_keys::BACKGROUND).and_then(|v| v.as_str()).filter(|s| !s.is_empty())
    }

    /// Set or clear the row colour.
    pub fn set_background(&mut self, color: Option<String>) {
        match color.filter(|s| !s.is_empty()) {
            Some(color) => {
                self.custom.insert(custom_keys::BACKGROUND.to_string(), serde_json::Value::String(color));
            }
            None => {
                self.custom.remove(custom_keys::BACKGROUND);
            }
        }
    }

    /// Set or clear the custom colour.
    pub fn set_color(&mut self, color: Option<String>) {
        match color.filter(|s| !s.is_empty()) {
            Some(color) => {
                self.custom.insert(custom_keys::COLOR.to_string(), serde_json::Value::String(color));
            }
            None => {
                self.custom.remove(custom_keys::COLOR);
            }
        }
    }
}

/// Reference to a subtree in another store
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MountRef {
    /// The store containing the source subtree
    pub source_store: StoreId,
    /// The node to use as root of the mounted subtree
    pub source_node: NodeId,
    /// A filesystem-path hint for reopening the source store after a
    /// restart, when it is not otherwise in the store registry. Filled by
    /// `createMount` from the registry's `Local` endpoint at creation time;
    /// `None` for a source that was never local or never open. Omitted from
    /// JSON when absent, and optional on the way in so an older-shaped
    /// `MountRef` (without this field) still deserializes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<PathBuf>,
    /// The Pimble server the source store can be replicated from when it is
    /// not on this machine (docs/history/REMOTE_MOUNTS_CONTRACT.md decision 2). A
    /// URL only, never a credential: a mount ref is replicated with its
    /// store. Filled by `createMount` when the source store is a linked
    /// replica on the creating server; `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_remote: Option<Url>,
}

/// Current state of a mount point
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum MountState {
    /// Source is connected and live
    Live,
    /// The source's replica exists but its link is down or reconciling;
    /// the replica's content still shows.
    Cached { last_sync: DateTime<Utc> },
    /// Nothing can reach the source. `reason` says why, in words a user can
    /// act on ("remote http://host:7463 refused the credentials").
    Unavailable {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The source's replica is being created or reconciling for the first
    /// time.
    Connecting,
}

/// Well-known node types
pub mod node_types {
    /// Folder node - container with no content, just children
    pub const FOLDER: &str = "folder";

    /// Document node - markdown/rich text content
    pub const DOCUMENT: &str = "document";

    /// Store node - entry point to a subtree (mounted store)
    pub const STORE: &str = "store";

    /// Image node - image content with optional annotations
    pub const IMAGE: &str = "image";

    /// Canvas node - freeform visual content
    pub const CANVAS: &str = "canvas";

    /// Mount node - reference to a subtree in another store
    pub const MOUNT: &str = "mount";

    /// Board node - a co-edited canvas (a "canvas" in the interface)
    /// (docs/IMAGE_MARKUP_CONTRACT.md section 1). Its document's
    /// `data.board` is the board; its `content` is unused.
    pub const BOARD: &str = "board";

    /// Sheet node - small live tables (docs/SHEETS_CONTRACT.md section 1).
    /// Its document's `data` root holds its tables, one `sheet:<id>` key
    /// each; its `content` is unused.
    pub const SHEET: &str = "sheet";

    /// Discussion node - a threaded conversation (docs/DISCUSSIONS_CONTRACT.md).
    /// Its document's `data.discussion` holds the messages; its title is the
    /// topic; its `content` is unused. A standalone one is a tree node; one
    /// on a node is an attachment of it (`attached_to`).
    pub const DISCUSSION: &str = "discussion";

    /// Theme node - a document theme (docs/THEMES_CONTRACT.md section 3.1).
    /// Its document's `data.theme` holds the tokens it sets and its base;
    /// its title is the theme's name. Internal: hidden by its kind
    /// ([`crate::internal::InternalKind::Theme`]).
    pub const THEME: &str = "theme";
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Helper module for base64 encoding of bytes in serde
mod serde_bytes_base64 {
    use serde::{Deserialize, Deserializer, Serializer};
    use serde::de::Error;

    pub fn serialize<S>(bytes: &Vec<u8>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        use base64::Engine;
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        serializer.serialize_str(&encoded)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: Deserializer<'de>,
    {
        use base64::Engine;
        let s = String::deserialize(deserializer)?;
        base64::engine::general_purpose::STANDARD
            .decode(&s)
            .map_err(|e| Error::custom(format!("base64 decode error: {}", e)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_node_roundtrip() {
        let store_id = StoreId::new();
        let node_id = NodeId::new();

        let mount = Node::mount(store_id, node_id);
        assert!(mount.is_mount());
        assert_eq!(mount.node_type, node_types::MOUNT);

        let mount_ref = mount.mount_ref().expect("should have mount_ref");
        assert_eq!(mount_ref.source_store, store_id);
        assert_eq!(mount_ref.source_node, node_id);
    }

    #[test]
    fn mount_ref_serialization_roundtrip() {
        let mount_ref = MountRef {
            source_store: StoreId::new(),
            source_node: NodeId::new(),
            source_path: Some(PathBuf::from("/tmp/source.pimble")),
            source_remote: Some(Url::parse("http://host:7463").unwrap()),
        };

        let json = serde_json::to_string(&mount_ref).unwrap();
        let deserialized: MountRef = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.source_store, mount_ref.source_store);
        assert_eq!(deserialized.source_node, mount_ref.source_node);
        assert_eq!(deserialized.source_path, mount_ref.source_path);
        assert_eq!(deserialized.source_remote, mount_ref.source_remote);
    }

    #[test]
    fn mount_ref_deserializes_without_source_path() {
        let source_store = StoreId::new();
        let source_node = NodeId::new();
        let json = format!(
            r#"{{"source_store":"{}","source_node":"{}"}}"#,
            source_store.as_uuid(),
            source_node.as_uuid(),
        );

        let mount_ref: MountRef = serde_json::from_str(&json)
            .expect("a MountRef with no source_path field should still deserialize");

        assert_eq!(mount_ref.source_store, source_store);
        assert_eq!(mount_ref.source_node, source_node);
        assert!(mount_ref.source_path.is_none());
        assert!(mount_ref.source_remote.is_none());
    }

    #[test]
    fn mount_state_unavailable_deserializes_without_reason() {
        let state: MountState = serde_json::from_str(r#"{"state":"unavailable"}"#)
            .expect("an Unavailable state with no reason should still deserialize");
        assert!(matches!(state, MountState::Unavailable { reason: None }));
    }

    #[test]
    fn is_mount_returns_false_for_other_types() {
        let folder = Node::folder("test");
        assert!(!folder.is_mount());

        let doc = Node::document("test");
        assert!(!doc.is_mount());
    }

    #[test]
    fn mount_ref_returns_none_for_non_mount() {
        let folder = Node::folder("test");
        assert!(folder.mount_ref().is_none());
    }

    /// `access` is a judgement that rides an answer: `Full` is not written at
    /// all, so a payload is what it always was, and a payload from before the
    /// field reads as `Full`.
    #[test]
    fn node_access_is_absent_when_full_and_defaults_to_full() {
        let mut node = Node::document("test");
        let json = serde_json::to_value(&node).unwrap();
        assert!(json.get("access").is_none(), "{json}");
        let back: Node = serde_json::from_value(json).unwrap();
        assert_eq!(back.access, StoreAccess::Full);

        node.access = StoreAccess::Read;
        let json = serde_json::to_value(&node).unwrap();
        assert_eq!(json["access"], "read");
        let back: Node = serde_json::from_value(json).unwrap();
        assert_eq!(back.access, StoreAccess::Read);
    }
}
