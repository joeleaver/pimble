//! Reading and changing nodes and their place in the tree.

use pimble_core::{DeletedNode, LeftShare, Node, NodeId, Place, StoreId};
use serde::{Deserialize, Serialize};

// ============================================================================
// Node Operations
// ============================================================================

/// Request to get a node
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetNodeRequest {
    pub store_id: StoreId,
    pub node_id: NodeId,
}

/// Response with a node
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetNodeResponse {
    pub node: Node,
}

/// Request to get multiple nodes
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetNodesRequest {
    pub store_id: StoreId,
    pub node_ids: Vec<NodeId>,
}

/// Response with multiple nodes
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetNodesResponse {
    pub nodes: Vec<Node>,
}

/// Request to create a new node
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateNodeRequest {
    pub store_id: StoreId,
    pub parent_id: Option<NodeId>,
    pub node_type: String,
    pub title: String,
    /// A yrs update (base64) merged into the new node's document in the same
    /// edit that creates it: what a node starts with that must never be
    /// written twice (a board node's board, docs/IMAGE_MARKUP_CONTRACT.md
    /// section 1: two devices creating one board would keep only one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// `metadata.custom` keys the node starts with (its icon, an explicit
    /// title), written in the same edit.
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub custom: std::collections::HashMap<String, serde_json::Value>,
    /// Where among the parent's children (docs/TREE_CONTRACT.md "Places on
    /// the wire"); the end when left out.
    #[serde(default)]
    pub place: Place,
}

/// Request to create an attachment of a node (docs/DISCUSSIONS_CONTRACT.md
/// section 1): a document that names `host_id` instead of a parent. No list
/// changes, so the host's document is not edited.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateAttachmentRequest {
    pub store_id: StoreId,
    pub host_id: NodeId,
    pub node_type: String,
    pub title: String,
    /// A yrs update (base64) merged into the new document in the edit that
    /// creates it (a discussion's containers, made once).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub custom: std::collections::HashMap<String, serde_json::Value>,
}

/// Keep the personal document in step with the signed-in account's other
/// devices (docs/DISCUSSIONS_CONTRACT.md section 8). `Service`-only.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudPersonalSyncRequest {
    /// This device's copy (base64 of the yrs state).
    pub state: String,
    /// `false`: the person turned it off; the hosted copy is emptied, which
    /// turns it off on their other devices too.
    pub enabled: bool,
    /// The person turned it on here: write even over a copy another device
    /// emptied.
    #[serde(default)]
    pub turn_on: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudPersonalSyncResponse {
    /// The merged copy (base64), to merge into this device's.
    pub state: String,
    /// Another device turned it off: this one stops too.
    #[serde(default)]
    pub off: bool,
}

/// Request for every discussion in a store the caller may read.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListDiscussionsRequest {
    pub store_id: StoreId,
}

/// A store's live discussions (standalone ones and those on a live node),
/// each with its content.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListDiscussionsResponse {
    pub nodes: Vec<Node>,
}

/// Who the caller is, as the server judges it: what a client stamps its
/// writes with when it has no account of its own to read (an agent's
/// discussion messages, docs/DISCUSSIONS_CONTRACT.md section 3).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WhoAmIResponse {
    /// `agent:<id>` for an agent, the account's `sub` for a user; absent for
    /// the server's own operator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub: Option<String>,
    /// An agent's name, a user's email; empty for the operator.
    #[serde(default)]
    pub name: String,
}

/// Request for a node's live attachments.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListAttachmentsRequest {
    pub store_id: StoreId,
    pub node_id: NodeId,
}

/// A node's live attachments, oldest first, each with its content.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListAttachmentsResponse {
    pub nodes: Vec<Node>,
}

/// Response after creating a node
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateNodeResponse {
    pub node_id: NodeId,
    /// The sentence that says the change is not on disk yet, when no file
    /// holds it (docs/DOCS_AT_REST_CONTRACT.md "When a file cannot be written"). It
    /// was made all the same: asking again would make it twice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsaved: Option<String>,
}

/// Answer to `deleteNode` and `undeleteNode`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TreeEditResponse {
    /// As in [`CreateNodeResponse`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsaved: Option<String>,
}

/// Request to delete a node
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteNodeRequest {
    pub store_id: StoreId,
    pub node_id: NodeId,
}

/// Request to undelete a node (docs/NODE_DOCUMENT_CONTRACT.md section 2:
/// a deletion is a tombstone, and this clears it).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndeleteNodeRequest {
    pub store_id: StoreId,
    pub node_id: NodeId,
}

/// Request to move a node to a new parent
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MoveNodeRequest {
    pub store_id: StoreId,
    pub node_id: NodeId,
    pub new_parent_id: NodeId,
    /// Where among the new parent's children (docs/TREE_CONTRACT.md "Places
    /// on the wire"); the end when left out.
    #[serde(default)]
    pub place: Place,
}

/// Answer to `moveNode` (docs/MOVE_CONTRACT.md): the id the node has now.
/// The request's `node_id` after a plain move. After a transplant (the move
/// would have taken the node out of a share, so the node is a tombstone where
/// it was and a new node where it landed) the new root's id, with
/// `left_shares` naming the shares it left, nearest first.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MoveNodeResponse {
    pub node_id: NodeId,
    #[serde(default)]
    pub left_shares: Vec<LeftShare>,
    /// As in [`CreateNodeResponse`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsaved: Option<String>,
}

/// Request to move several nodes of one store under one new parent, kept in
/// the order given (docs/TREE_CONTRACT.md "Places on the wire",
/// `moveNodes`): the first lands at `place` and each next one right after
/// the one before. Every node is judged before any is moved: one refusal
/// refuses them all.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MoveNodesRequest {
    pub store_id: StoreId,
    pub node_ids: Vec<NodeId>,
    pub new_parent_id: NodeId,
    #[serde(default)]
    pub place: Place,
}

/// Answer to `moveNodes`: one `MoveNodeResponse` per node, in the order of
/// the request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MoveNodesResponse {
    pub moved: Vec<MoveNodeResponse>,
}

/// Request to move a node into another store (docs/MOVE_CONTRACT.md "Between
/// stores"): always a transplant, since two stores hold different documents.
/// Write on `node_id` and the list it leaves in `from_store_id`, Write on
/// `new_parent_id` in `to_store_id`, each judged in its own store (through a
/// mount: the source store, as everywhere).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransplantNodeRequest {
    pub from_store_id: StoreId,
    pub node_id: NodeId,
    pub to_store_id: StoreId,
    pub new_parent_id: NodeId,
    /// Where among the new parent's children (docs/TREE_CONTRACT.md "Places
    /// on the wire"); the end when left out.
    #[serde(default)]
    pub place: Place,
}

/// Answer to `transplantNode`: the new root's id in `to_store_id`, and the
/// shares the node left in `from_store_id` (see `MoveNodeResponse`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransplantNodeResponse {
    pub node_id: NodeId,
    #[serde(default)]
    pub left_shares: Vec<LeftShare>,
    /// As in [`CreateNodeResponse`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsaved: Option<String>,
}

/// Request for what "Recently Deleted..." shows (docs/MOVE_CONTRACT.md
/// "Seeing and undoing what was removed"). Judged like `getChildren`: a
/// scoped member gets their scope's entries only.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListDeletedRequest {
    pub store_id: StoreId,
}

/// Answer to `listDeleted`: the most recently deleted first, then the live
/// nodes no list names.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListDeletedResponse {
    pub nodes: Vec<DeletedNode>,
}

/// Request to follow a link to `node_id` in `store_id` to where it leads
/// now (docs/LINKS_CONTRACT.md "Following a link"). Judged hop by hop like
/// `getNode`; never an error for a link that leads nowhere, which is an
/// answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolveLinkRequest {
    pub store_id: StoreId,
    pub node_id: NodeId,
}

/// Answer to `resolveLink`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolveLinkResponse {
    pub resolution: pimble_core::LinkResolution,
}

/// Request to get children of a node
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetChildrenRequest {
    pub store_id: StoreId,
    pub node_id: NodeId,
}

/// Response with children nodes
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetChildrenResponse {
    /// The canonical store the returned children live in: the request's
    /// `store_id` for an ordinary node, the mount's source store for a mount
    /// point (its node documents are what actually hold them). Clients
    /// address every child by `(store_id, child.id)`.
    pub store_id: StoreId,
    pub children: Vec<Node>,
}
