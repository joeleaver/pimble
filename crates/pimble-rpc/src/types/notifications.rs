//! What a store's subscription sends, and what a subscriber asks of it.

use pimble_core::{EntryVersion, MountState, NodeEntry, NodeId, StoreId, SyncState};
use serde::{Deserialize, Serialize};

use super::{EditOperation, VaultDocId, VaultPart};

// ============================================================================
// Subscription Notification Types
// ============================================================================

/// Notification that one of a store's documents changed
/// (docs/NODE_DOCUMENT_CONTRACT.md section 4). Every document kind
/// (`NodeCreated`, `NodeDeleted`, `NodeMoved`, `MetadataUpdated`,
/// `ContentUpdated`, `TreeStructure`) is about exactly one node document and
/// carries that document's update bytes in `update`, so a subscriber (a sync
/// link, an editor) applies them and never refetches.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoreChangedNotification {
    pub store_id: StoreId,
    /// What changed (for client-side routing)
    pub change_kind: StoreChangeKind,
    /// Which client caused this change (for echo suppression). `None` for
    /// an edit the server made itself (a repair, a `modified_at` stamp).
    #[serde(default)]
    pub source_client_id: Option<String>,
    /// The yrs v1 update (base64-encoded) to the one node document the kind
    /// names, so subscribers can apply it directly instead of refetching.
    /// `None` only for the kinds that are not about a document
    /// (`SyncStateChanged`, `MountStateChanged`).
    #[serde(default)]
    pub update: Option<String>,
    /// The node's entry after the change (docs/STRUCTURE_INDEX_CONTRACT.md
    /// section 6.2), with no judgement: sent when the change altered what
    /// an entry shows (its `version` moved). A keystroke that moved neither
    /// the text's tags, its first line nor its kinds of data carries none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<NodeEntry>,
    /// The point in the store's history this change took, on every
    /// notification that took one; with an entry, `at == entry.version`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<EntryVersion>,
    /// The store's gate format as this was sent (docs/FORMAT_GATE_CONTRACT.md
    /// section 3): `update` is of at most that format, and a replica merging
    /// it rises to it first. Absent from a server from before the format
    /// travelled with the bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<u32>,
}

/// Kind of store change. The server derives it from what an update changed
/// in a node document: newly initialised is `NodeCreated`, a set tombstone
/// is `NodeDeleted`, a changed `parent_id` is `NodeMoved`, any other change
/// to the `node` root is `MetadataUpdated`, a changed `content` (or plugin
/// `data`) root is `ContentUpdated`, and a changed children list is
/// `TreeStructure`. The tree RPCs emit the same kinds for the node they act
/// on. Structural kinds name every parent whose children list changed, so a
/// subscriber can refetch exactly those lists.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreChangeKind {
    NodeCreated { node_id: NodeId, parent_id: NodeId },
    /// `node_id` and its whole subtree were removed from `parent_id`.
    NodeDeleted { node_id: NodeId, parent_id: NodeId },
    NodeMoved { node_id: NodeId, old_parent_id: NodeId, new_parent_id: NodeId },
    MetadataUpdated { node_id: NodeId },
    ContentUpdated { node_id: NodeId },
    /// A node document changed in a way no other kind names: its children
    /// list (a parent of a created, moved or deleted node; a repair), or a
    /// root node arriving on a replica. `node_ids` names that document; a
    /// subscriber refetches its list and its parent's.
    TreeStructure { node_ids: Vec<NodeId> },
    /// The store's replica sync link changed state (docs/SYNC_CONTRACT.md).
    SyncStateChanged { state: SyncState },
    /// A mount node in this store changed state because its source store's
    /// link did, or its source's replica finished (or failed) being created
    /// (docs/history/REMOTE_MOUNTS_CONTRACT.md decision 5). Derived state: sync
    /// links never forward it.
    MountStateChanged { node_id: NodeId, state: MountState },
    /// A blob was appended to a vault store's document (`vaultAppend`,
    /// docs/CRYPTO_CONTRACT.md); the notification's `update` carries the blob
    /// (base64url) so a live subscriber never re-fetches.
    VaultAppended {
        doc_id: VaultDocId,
        seq: u64,
        /// Which part of an append sealed in parts the blob is: a reader
        /// applies the group once it holds every part. An older reader
        /// ignores the field, and the part does not decrypt as a whole blob.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        part: Option<VaultPart>,
    },
    /// A device stored its state report of a vault document (`vaultReport`,
    /// docs/CONVERGENCE_CONTRACT.md section 2): the sealed report rides here
    /// (base64url) so a subscriber compares without asking. Sent only to a
    /// subscriber that asked for reports (`StoreSubscribeOptions::reports`),
    /// and to a share's member only for a document of their scope.
    VaultReported {
        doc_id: VaultDocId,
        device: String,
        blob: String,
        /// The sending device's account, as on `VaultReport::account`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
    },
    /// The share rooted at `node_id` in this store changed state on this
    /// device (its key handover, its scope publishing, docs/NODE_DOCUMENT_CONTRACT.md
    /// section 5). Derived state: links never forward it.
    ShareStateChanged { node_id: NodeId, state: SyncState },
    /// On a share's replica: the account no longer holds the shares rooted
    /// at `node_ids` (it was removed from them, or their owner stopped
    /// sharing), as the replica's link learned just now from the accounts
    /// service (docs/NODE_DOCUMENT_CONTRACT.md section 5). Sent whenever the
    /// set of ended roots changes, naming the roots that ended with this
    /// notification, not every root that ever has (`Store::ended_roots` and
    /// `getStoreSync` are that): empty when the change was a share granted
    /// again. A client stops showing the ones named; nothing is deleted
    /// before the replica is removed. Derived state: links never forward it.
    SharesEnded { node_ids: Vec<NodeId> },
    /// How this store is held on this server changed: a role, the roots
    /// only read or commented on, the scope roots
    /// (docs/STRUCTURE_INDEX_CONTRACT.md sections 2.1 and 7). What this
    /// principal may do with any node of it may have changed, and no
    /// document says so: a subscriber asks the judgements again. The
    /// notification's `at` is the `seq` the change took; an answer read at
    /// or after it carries the new judgement. Derived state: links never
    /// forward it. An older client cannot parse it and skips it.
    AccessChanged,
    /// An attachment of `host_id` was created, deleted or put back
    /// (docs/DISCUSSIONS_CONTRACT.md section 1); `live` says which it is now.
    /// A subscriber refetches the host's attachments.
    AttachmentChanged { node_id: NodeId, host_id: NodeId, live: bool },
    /// Who is who in this store's shares changed on this device: a name
    /// chosen, someone joining or leaving (`cloudPeople` answers the new
    /// list; docs/PRESENCE_CONTRACT.md section 3). Derived state: links
    /// never forward it.
    PeopleChanged,
    /// This store's search index on this device changed state: opening,
    /// being built, held by another program, ready (docs/STARTUP_CONTRACT.md).
    /// Derived state: links never forward it.
    IndexStateChanged { state: pimble_core::IndexState },
}

impl From<pimble_crdt::NodeChange> for StoreChangeKind {
    /// What a merged update changed, as `pimble_crdt::derive_changes` says
    /// it (the one derivation, the server's and the vault client's).
    fn from(change: pimble_crdt::NodeChange) -> Self {
        use pimble_crdt::NodeChange as C;
        match change {
            C::NodeCreated { node_id, parent_id } => StoreChangeKind::NodeCreated { node_id, parent_id },
            C::NodeDeleted { node_id, parent_id } => StoreChangeKind::NodeDeleted { node_id, parent_id },
            C::NodeMoved { node_id, old_parent_id, new_parent_id } => StoreChangeKind::NodeMoved { node_id, old_parent_id, new_parent_id },
            C::MetadataUpdated { node_id } => StoreChangeKind::MetadataUpdated { node_id },
            C::ContentUpdated { node_id } => StoreChangeKind::ContentUpdated { node_id },
            C::TreeStructure { node_ids } => StoreChangeKind::TreeStructure { node_ids },
            C::AttachmentChanged { node_id, host_id, live } => StoreChangeKind::AttachmentChanged { node_id, host_id, live },
        }
    }
}

/// Notification that a node's content has changed.
/// Carries the edit operation so the receiving client can apply it directly.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeContentChangedNotification {
    pub store_id: StoreId,
    pub node_id: NodeId,
    /// Which client caused this change (for echo suppression)
    #[serde(default)]
    pub source_client_id: Option<String>,
    /// The edit operation to apply. When present, the client can apply it
    /// directly via the CE API without fetching the full document.
    #[serde(default)]
    pub operation: Option<EditOperation>,
}


/// What a `subscribeStoreChanges` subscriber asks for beyond the default.
///
/// A `StoreChangeKind` a client does not know fails to deserialize there,
/// which a vault link reads as a broken subscription. So a kind added since
/// is sent only to a subscriber that says it reads it (2026-11-19: a desktop
/// from before state reports would drop its connection at every report).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StoreSubscribeOptions {
    /// Send `VaultReported` notifications too (docs/CONVERGENCE_CONTRACT.md).
    #[serde(default)]
    pub reports: bool,
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::GetStoreSyncResponse;

    /// `SharesEnded` on the wire, and `getStoreSync`'s answer from a server
    /// from before ended roots: none.
    #[test]
    fn ended_shares_on_the_wire() {
        let root = NodeId::new();
        let kind = StoreChangeKind::SharesEnded { node_ids: vec![root] };
        let json = serde_json::to_value(&kind).unwrap();
        assert_eq!(json, serde_json::json!({ "shares_ended": { "node_ids": [root] } }));
        assert!(matches!(serde_json::from_value(json).unwrap(), StoreChangeKind::SharesEnded { node_ids } if node_ids == vec![root]));

        let older: GetStoreSyncResponse = serde_json::from_str(r#"{ "remote": null, "state": { "state": "offline" } }"#).unwrap();
        assert!(older.ended_roots.is_empty());
        let mut answer = older;
        assert!(serde_json::to_value(&answer).unwrap().get("ended_roots").is_none(), "skipped when empty");
        answer.ended_roots = vec![root];
        let back: GetStoreSyncResponse = serde_json::from_value(serde_json::to_value(&answer).unwrap()).unwrap();
        assert_eq!(back.ended_roots, vec![root]);
    }

    /// `AccessChanged` on the wire carries its `seq` in the notification's
    /// `at`, and nothing of its own.
    #[test]
    fn access_changed_on_the_wire() {
        let at = EntryVersion { epoch: 7, seq: 41 };
        let notification = StoreChangedNotification {
            store_id: StoreId::new(),
            change_kind: StoreChangeKind::AccessChanged,
            source_client_id: None,
            update: None,
            entry: None,
            at: Some(at),
            format: None,
        };
        let json = serde_json::to_value(&notification).unwrap();
        assert_eq!(json["change_kind"], "access_changed");
        let back: StoreChangedNotification = serde_json::from_value(json).unwrap();
        assert!(matches!(back.change_kind, StoreChangeKind::AccessChanged));
        assert_eq!(back.at, Some(at));
    }
}
