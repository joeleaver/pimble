//! Sharing (docs/NODE_DOCUMENT_CONTRACT.md section 5): scopes, members and
//! shares.

use pimble_core::{BlobId, NodeId, StoreId, SyncState};
use serde::{Deserialize, Serialize};

/// One share's scope on the hosted server: the documents under its root, as
/// its owner's devices publish them (docs/NODE_DOCUMENT_CONTRACT.md section 5,
/// "Scope sets"). A plain store needs none: the server reads its own tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    pub root: NodeId,
    pub doc_ids: Vec<NodeId>,
}

/// Replace a scope's document set (owner). An empty `doc_ids` with `remove`
/// deletes the scope.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetScopeRequest {
    pub store_id: StoreId,
    pub scope: Scope,
    #[serde(default)]
    pub remove: bool,
    /// The discussions in the scope, each with the node it is on
    /// (docs/DISCUSSIONS_CONTRACT.md section 7): added to the store's
    /// discussion set, which only grows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discussions: Vec<(NodeId, NodeId)>,
}

/// Add pictures to a share's scope (owner): the blobs its documents name
/// (docs/IMAGES_CONTRACT.md "Replication"). A scope's pictures only grow,
/// until the scope is removed: a blob never changes, and "Put Back" can bring
/// back the text that names one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddScopeBlobsRequest {
    pub store_id: StoreId,
    pub root: NodeId,
    pub blob_ids: Vec<BlobId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetScopesRequest {
    pub store_id: StoreId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetScopesResponse {
    pub scopes: Vec<Scope>,
}

/// A member's role on a store or a share.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemberRole {
    Owner,
    Editor,
    /// Reads, and writes discussions (docs/DISCUSSIONS_CONTRACT.md section 7).
    Commenter,
    Reader,
}

impl MemberRole {
    pub fn as_str(self) -> &'static str {
        match self {
            MemberRole::Owner => "owner",
            MemberRole::Editor => "editor",
            MemberRole::Commenter => "commenter",
            MemberRole::Reader => "reader",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "owner" => Some(MemberRole::Owner),
            "commenter" => Some(MemberRole::Commenter),
            "editor" => Some(MemberRole::Editor),
            "reader" => Some(MemberRole::Reader),
            _ => None,
        }
    }
}

/// How far a member is from opening the share.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShareMemberStatus {
    /// Invited by email; no verified account with that address yet.
    Invited,
    /// Has the grant, but no device of the owner's has been online since to
    /// hand them the share key.
    WaitingForKey,
    Active,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareMember {
    /// `""` unless this device's account owns the store: members of a share
    /// never see each other's emails (docs/PRESENCE_CONTRACT.md section 3).
    pub email: String,
    pub role: MemberRole,
    pub status: ShareMemberStatus,
    /// What they go by in this share; `""` for an invitation, and from a
    /// server from before names.
    #[serde(default)]
    pub name: String,
}

/// One share: the scope `(store, node)` and what this device knows of it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareInfo {
    pub store_id: StoreId,
    pub node_id: NodeId,
    pub name: String,
    /// The share's state on this device: whether the scope is published and
    /// every member has the key.
    pub state: SyncState,
}

/// Share a node: a scoped grant for the owner on the accounts service, the
/// share key, its wrap of every document under the node, the marker, and the
/// scope published to the hosted server. Nothing is uploaded that was not
/// hosted already: a store that is not hosted is refused with a sentence that
/// says so, until the relay serves it (docs/NODE_DOCUMENT_CONTRACT.md 5b).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudShareNodeRequest {
    pub store_id: StoreId,
    pub node_id: NodeId,
    /// The share's display name, visible to Pimble Cloud and in invitations.
    pub name: String,
}

/// Names a shared node (`cloudShareInfo`, `cloudStopSharing`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudShareRef {
    pub store_id: StoreId,
    pub node_id: NodeId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudShareInviteRequest {
    pub store_id: StoreId,
    pub node_id: NodeId,
    pub email: String,
    /// `Editor` or `Reader`; `Owner` is refused.
    pub role: MemberRole,
}

/// Removes a member or a pending invitation, by address.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudShareRemoveMemberRequest {
    pub store_id: StoreId,
    pub node_id: NodeId,
    pub email: String,
}

/// The share and everyone on it, as the accounts service reports them now.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudShareInfoResponse {
    pub share: ShareInfo,
    pub members: Vec<ShareMember>,
}
