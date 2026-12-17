//! Nodes: reading, creating, deleting and moving them, mounts, and the
//! one way anything is written (`applyEdit`).

use pimble_core::{MountRef, Node, NodeId, Place, StoreId};

use pimble_rpc::{
    ApplyEditRequest, CreateMountRequest, CreateMountResponse, CreateNodeRequest, CreateNodeResponse, DeleteNodeRequest, EditOperation,
    GetChildrenRequest, GetMountStateRequest, GetNodeRequest, GetNodesRequest, ListDeletedRequest,
    MoveNodeRequest, MoveNodeResponse, MoveNodesRequest, MoveNodesResponse, PimbleApiClient,
    ResolveLinkRequest, TransplantNodeRequest, TransplantNodeResponse, UndeleteNodeRequest,
};

use super::{rpc_error, PimbleClient};
use crate::error::{ClientError, Result};

impl PimbleClient {
    // ========================================================================
    // Node Operations
    // ========================================================================

    /// Get a single node
    pub async fn get_node(&self, store_id: StoreId, node_id: NodeId) -> Result<Node> {
        let request = GetNodeRequest { store_id, node_id };

        let response = self.client.get_node(request).await.map_err(rpc_error)?;

        Ok(response.node)
    }

    /// Get multiple nodes
    pub async fn get_nodes(&self, store_id: StoreId, node_ids: Vec<NodeId>) -> Result<Vec<Node>> {
        let request = GetNodesRequest { store_id, node_ids };

        let response = self.client.get_nodes(request).await.map_err(rpc_error)?;

        Ok(response.nodes)
    }

    /// Create a new node. Whether a file holds it yet is
    /// [`PimbleClient::create_node_with`]'s to say.
    pub async fn create_node(
        &self,
        store_id: StoreId,
        parent_id: Option<NodeId>,
        node_type: impl Into<String>,
        title: impl Into<String>,
    ) -> Result<NodeId> {
        self.create_node_with(
            store_id,
            parent_id,
            node_type,
            title,
            None,
            Default::default(),
            Place::Last,
        )
        .await
        .map(|made| made.node_id)
    }

    /// Create a new node that starts with `content` (a yrs update merged into
    /// its document) and `custom` metadata, in the one edit that creates it, at `place` among the parent's children.
    pub async fn create_node_with(
        &self,
        store_id: StoreId,
        parent_id: Option<NodeId>,
        node_type: impl Into<String>,
        title: impl Into<String>,
        content: Option<Vec<u8>>,
        custom: std::collections::HashMap<String, serde_json::Value>,
        place: Place,
    ) -> Result<CreateNodeResponse> {
        use base64::Engine;
        let request = CreateNodeRequest {
            store_id,
            parent_id,
            node_type: node_type.into(),
            title: title.into(),
            content: content.map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes)),
            custom,
            place,
        };

        self.client.create_node(request).await.map_err(rpc_error)
    }

    /// Create an attachment of `host_id` (a discussion on it) that starts
    /// with `content` and `custom`, in the one edit that creates it.
    pub async fn create_attachment(
        &self,
        store_id: StoreId,
        host_id: NodeId,
        node_type: impl Into<String>,
        title: impl Into<String>,
        content: Option<Vec<u8>>,
        custom: std::collections::HashMap<String, serde_json::Value>,
    ) -> Result<CreateNodeResponse> {
        use base64::Engine;
        let request = pimble_rpc::types::CreateAttachmentRequest {
            store_id,
            host_id,
            node_type: node_type.into(),
            title: title.into(),
            content: content.map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes)),
            custom,
        };
        self.client
            .create_attachment(request)
            .await
            .map_err(rpc_error)
    }

    /// Who this connection is, as the server judges it: `(sub, name)`, the
    /// sub absent for the server's own operator.
    pub async fn who_am_i(&self) -> Result<(Option<String>, String)> {
        self.client
            .who_am_i()
            .await
            .map(|r| (r.sub, r.name))
            .map_err(rpc_error)
    }

    /// Merge `state` (this device's personal document) with the signed-in
    /// account's hosted one; answers the merged state.
    /// `(merged, off)`: `off` when another device turned it off.
    pub async fn cloud_personal_sync(
        &self,
        state: &[u8],
        enabled: bool,
        turn_on: bool,
    ) -> Result<(Vec<u8>, bool)> {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD;
        let request = pimble_rpc::types::CloudPersonalSyncRequest {
            state: b64.encode(state),
            enabled,
            turn_on,
        };
        let answer = self
            .client
            .cloud_personal_sync(request)
            .await
            .map_err(rpc_error)?;
        let merged = b64
            .decode(answer.state)
            .map_err(|e| crate::ClientError::Rpc(e.to_string()))?;
        Ok((merged, answer.off))
    }

    /// Every discussion in a store this connection may read, with content.
    pub async fn list_discussions(&self, store_id: StoreId) -> Result<Vec<Node>> {
        let request = pimble_rpc::types::ListDiscussionsRequest { store_id };
        self.client
            .list_discussions(request)
            .await
            .map(|r| r.nodes)
            .map_err(rpc_error)
    }

    /// A node's live attachments, oldest first, with their content.
    pub async fn list_attachments(&self, store_id: StoreId, node_id: NodeId) -> Result<Vec<Node>> {
        let request = pimble_rpc::types::ListAttachmentsRequest { store_id, node_id };
        self.client
            .list_attachments(request)
            .await
            .map(|r| r.nodes)
            .map_err(rpc_error)
    }

    /// Delete a node and its subtree (a tombstone; see `undelete_node`). The
    /// answer is the sentence that says no file holds the change yet, when
    /// that is so.
    pub async fn delete_node(&self, store_id: StoreId, node_id: NodeId) -> Result<Option<String>> {
        let request = DeleteNodeRequest { store_id, node_id };

        self.client.delete_node(request).await.map(|done| done.unsaved).map_err(rpc_error)
    }

    /// Bring a deleted node and what the same deletion took with it back.
    /// Answers as `delete_node` does.
    pub async fn undelete_node(&self, store_id: StoreId, node_id: NodeId) -> Result<Option<String>> {
        let request = UndeleteNodeRequest { store_id, node_id };

        self.client
            .undelete_node(request)
            .await
            .map(|done| done.unsaved)
            .map_err(rpc_error)
    }

    /// Move a node to a new parent. The answer names the id the node has
    /// now: `node_id` after a plain move, a new one after a transplant (the
    /// move left a share, docs/MOVE_CONTRACT.md), with the shares it left.
    pub async fn move_node(
        &self,
        store_id: StoreId,
        node_id: NodeId,
        new_parent_id: NodeId,
        place: Place,
    ) -> Result<MoveNodeResponse> {
        let request = MoveNodeRequest {
            store_id,
            node_id,
            new_parent_id,
            place,
        };

        self.client.move_node(request).await.map_err(rpc_error)
    }

    /// Move several nodes of one store under one parent, in order, all or
    /// none (`moveNodes`).
    pub async fn move_nodes(
        &self,
        store_id: StoreId,
        node_ids: Vec<NodeId>,
        new_parent_id: NodeId,
        place: Place,
    ) -> Result<MoveNodesResponse> {
        self.client
            .move_nodes(MoveNodesRequest {
                store_id,
                node_ids,
                new_parent_id,
                place,
            })
            .await
            .map_err(rpc_error)
    }

    /// Move a node into another store: always a transplant
    /// (docs/MOVE_CONTRACT.md "Between stores"). The answer names the new
    /// root's id in `to_store_id`.
    pub async fn transplant_node(
        &self,
        from_store_id: StoreId,
        node_id: NodeId,
        to_store_id: StoreId,
        new_parent_id: NodeId,
        place: Place,
    ) -> Result<TransplantNodeResponse> {
        let request = TransplantNodeRequest {
            from_store_id,
            node_id,
            to_store_id,
            new_parent_id,
            place,
        };

        self.client
            .transplant_node(request)
            .await
            .map_err(rpc_error)
    }

    /// What "Recently Deleted..." shows for a store.
    pub async fn list_deleted(&self, store_id: StoreId) -> Result<Vec<pimble_core::DeletedNode>> {
        let request = ListDeletedRequest { store_id };

        self.client
            .list_deleted(request)
            .await
            .map(|answer| answer.nodes)
            .map_err(rpc_error)
    }

    /// Where a link to `node_id` in `store_id` leads now (`resolveLink`).
    pub async fn resolve_link(
        &self,
        store_id: StoreId,
        node_id: NodeId,
    ) -> Result<pimble_core::LinkResolution> {
        self.client
            .resolve_link(ResolveLinkRequest { store_id, node_id })
            .await
            .map(|answer| answer.resolution)
            .map_err(rpc_error)
    }

    /// Get children of a node. Returns the canonical store the children live
    /// in (the mount's source store when `node_id` is a mount point) and the
    /// children themselves; address each child by `(store, child.id)`.
    pub async fn get_children(
        &self,
        store_id: StoreId,
        node_id: NodeId,
    ) -> Result<(StoreId, Vec<Node>)> {
        let request = GetChildrenRequest { store_id, node_id };

        let response = self.client.get_children(request).await.map_err(rpc_error)?;

        Ok((response.store_id, response.children))
    }

    // ========================================================================
    // Mount Operations
    // ========================================================================

    /// Create a mount point node in a store. Whether a file holds it yet is
    /// [`PimbleClient::make_mount`]'s to say.
    pub async fn create_mount(
        &self,
        store_id: StoreId,
        parent_id: NodeId,
        source_store_id: StoreId,
        source_node_id: NodeId,
        title: Option<String>,
    ) -> Result<(NodeId, MountRef)> {
        let request = CreateMountRequest {
            store_id,
            parent_id,
            source_store_id,
            source_node_id,
            title,
        };

        let made = self.make_mount(request).await?;

        Ok((made.node_id, made.mount_ref))
    }

    /// [`PimbleClient::create_mount`], with the server's whole answer.
    pub async fn make_mount(&self, request: CreateMountRequest) -> Result<CreateMountResponse> {
        self.client.create_mount(request).await.map_err(rpc_error)
    }

    /// Get the state of a mount point
    pub async fn get_mount_state(
        &self,
        store_id: StoreId,
        node_id: NodeId,
    ) -> Result<(pimble_core::MountState, MountRef)> {
        let request = GetMountStateRequest { store_id, node_id };

        let response = self
            .client
            .get_mount_state(request)
            .await
            .map_err(rpc_error)?;

        Ok((response.state, response.mount_ref))
    }

    // ========================================================================
    // Edit Operations (collaborative editing)
    // ========================================================================

    /// Change a node's document and send what changed as one `applyEdit`,
    /// the one way anything in a node is written (docs/API_CONTRACT.md):
    /// fetch the document, let `edit` change it (it gets the time to stamp,
    /// RFC 3339 UTC with milliseconds), send the delta under `client_id`.
    /// A rename, a tag or an icon touches only the keys it names, so a
    /// concurrent edit of another key on another device is kept. An edit
    /// that changes nothing still sends a no-op update, which the server
    /// merges as one.
    pub async fn edit_node(
        &self,
        store_id: StoreId,
        node_id: NodeId,
        client_id: &str,
        edit: impl FnOnce(&mut pimble_crdt::NodeDoc, &str) -> pimble_crdt::Result<()>,
    ) -> Result<()> {
        use base64::Engine as _;
        let node = self.get_node(store_id, node_id).await?;
        let mut doc = pimble_crdt::NodeDoc::load(&node.content)
            .map_err(|e| ClientError::Rpc(format!("The node's document could not be read: {e}")))?;
        let before = doc.state_vector();
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        edit(&mut doc, &now).map_err(|e| ClientError::Rpc(e.to_string()))?;
        let delta = doc
            .diff_since(&before)
            .map_err(|e| ClientError::Rpc(e.to_string()))?;
        let changes = base64::engine::general_purpose::STANDARD.encode(delta);
        self.apply_edit(
            store_id,
            node_id,
            client_id,
            EditOperation::IncrementalChanges { changes },
        )
        .await
    }

    /// Apply an edit operation to a node and broadcast to other clients.
    pub async fn apply_edit(
        &self,
        store_id: StoreId,
        node_id: NodeId,
        client_id: &str,
        operation: EditOperation,
    ) -> Result<()> {
        self.apply_edit_stated(store_id, node_id, client_id, operation, None).await
    }

    /// [`PimbleClient::apply_edit`] of an update relayed from a store of
    /// `format` (`ApplyEditRequest::format`): the server's store rises to it
    /// before announcing the update.
    pub async fn apply_edit_stated(
        &self,
        store_id: StoreId,
        node_id: NodeId,
        client_id: &str,
        operation: EditOperation,
        format: Option<u32>,
    ) -> Result<()> {
        let request = ApplyEditRequest {
            store_id,
            node_id,
            client_id: client_id.to_string(),
            operation,
            format,
        };

        self.client.apply_edit(request).await.map_err(rpc_error)?;

        Ok(())
    }
}
