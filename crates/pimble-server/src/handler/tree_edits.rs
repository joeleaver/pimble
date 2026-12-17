//! Tree edits other than moves: creating a node or an attachment, deleting
//! and undeleting, and editing a node's metadata keys.

use http::Extensions;
use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::{Node, NodeId, StoreId};
use pimble_crdt::TreeEdit;
use pimble_rpc::{CreateAttachmentRequest, CreateNodeRequest, CreateNodeResponse, DeleteNodeRequest, EmptyResponse, StoreChangeKind, to_rpc_error, UndeleteNodeRequest};
use pimble_store::StoreManager;
use tracing::info;

use crate::principal::{Access, authorize, comment_only_error, Principal, principal_of, read_only_error};

use super::indexer::IndexEvent;
use super::reach::{may_comment, Reach, require_in_scope, write_refusal};
use super::{RpcHandler, writes_here};

impl RpcHandler {
    /// Whether `principal` may delete `node_id`. A delete edits the node
    /// (and everything under it, which is in every scope the node is in)
    /// and its parent's list: a member cannot delete their share's own
    /// root, whose parent is not theirs.
    pub(super) fn may_delete(manager: &StoreManager, principal: &Principal, store_id: StoreId, node_id: NodeId) -> Result<(), ErrorObjectOwned> {
        if let Some(reach) = Reach::of(manager, principal, store_id) {
            reach.require(node_id, Access::Write)?;
            if let Some(parent_id) = manager.get_node_without_content(store_id, node_id).map_err(to_rpc_error)?.parent_id {
                reach.require(parent_id, Access::Write)?;
            }
        }
        if manager.write_refused(store_id, &[node_id]) {
            return Err(write_refusal(&manager, store_id, &[node_id]));
        }
        Ok(())
    }

    /// Change `node_id`'s metadata under one lock and send the change out
    /// as a metadata edit: how a share's marker is set and removed, so that
    /// it replicates like any other metadata. Only the keys that differ are
    /// written, and the read and the write share the lock.
    pub(crate) async fn edit_node_metadata(
        &self,
        store_id: StoreId,
        node_id: NodeId,
        change: impl FnOnce(&mut pimble_core::NodeMetadata),
    ) -> Result<(), ErrorObjectOwned> {
        let mut manager = self.store_manager.write().await;
        let mut metadata = manager.get_node_without_content(store_id, node_id).map_err(to_rpc_error)?.metadata;
        change(&mut metadata);
        let edit = manager.update_node_metadata(store_id, node_id, metadata).await.map_err(to_rpc_error)?;
        self.publish_metadata_edit(manager, store_id, node_id, edit).await
    }

    /// The tail of every metadata write: flush, broadcast, index. Takes the
    /// manager's lock from the caller that made `edit` under it.
    pub(super) async fn publish_metadata_edit(
        &self,
        mut manager: tokio::sync::RwLockWriteGuard<'_, StoreManager>,
        store_id: StoreId,
        node_id: NodeId,
        edit: TreeEdit,
    ) -> Result<(), ErrorObjectOwned> {
        if edit.is_empty() {
            // The store writes only what differs, and nothing did: no
            // flush, no broadcast (decision 8 applies to a client's resend
            // of the same metadata as much as to a peer's).
            return Ok(());
        }
        self.flush_now(&mut manager, store_id).await.map_err(to_rpc_error)?;
        drop(manager);

        self.broadcast_tree_edit(store_id, &edit, &[(node_id, StoreChangeKind::MetadataUpdated { node_id })], None).await;
        self.enqueue_index_event(store_id, IndexEvent::Upsert(node_id)).await;
        Ok(())
    }

    pub(super) async fn handle_create_node(
        &self,
        ext: &Extensions,
        request: CreateNodeRequest,
    ) -> Result<CreateNodeResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Write)?;
        self.require_readable(ext, request.store_id).await?;
        self.reject_if_vault(request.store_id).await?;
        info!("Creating {} node in store {}", request.node_type, request.store_id);

        let notices_wanted = writes_here(ext, &principal) && request.content.is_some();
        let mut node = Node::new(&request.node_type);
        node.metadata.title = request.title;
        // What the node starts with goes in with the create, one edit
        // (`LocalStore::create_node` merges it into the new document).
        if let Some(content) = &request.content {
            use base64::Engine;
            node.content = base64::engine::general_purpose::STANDARD
                .decode(content)
                .map_err(|e| to_rpc_error(format!("the new node's content is not base64: {e}")))?;
        }
        node.metadata.custom = request.custom;

        let mut manager = self.store_manager.write().await;
        // `parent_id: None` creates under the root.
        let parent_id = match request.parent_id {
            Some(parent_id) => parent_id,
            None => manager.root_node_id(request.store_id).map_err(to_rpc_error)?,
        };
        // The parent is the document a create edits; the new node is under
        // it, so in every scope the parent is in.
        require_in_scope(&Reach::of(&manager, &principal, request.store_id), parent_id, Access::Write)?;
        if manager.write_refused(request.store_id, &[parent_id]) {
            return Err(write_refusal(&manager, request.store_id, &[parent_id]));
        }
        let (node_id, edit) = manager
            .create_node_at(request.store_id, node, Some(parent_id), request.place)
            .await
            .map_err(to_rpc_error)?;

        // A node that is created and never edited again has no other flush
        // point; without this it exists only in memory until shutdown.
        // When its file cannot be written the node still stands, in memory
        // until a later flush writes it: it is announced like any other, and
        // the answer says so and names it, so nobody makes it twice.
        let not_saved = match self.flush_now(&mut manager, request.store_id).await {
            Err(e) if manager.unsaved_nodes(request.store_id).map_err(to_rpc_error)?.contains(&node_id) => Some(e),
            // What failed was some other document's, which its own writer is
            // told of or will be.
            _ => None,
        };

        drop(manager);
        self.broadcast_tree_edit(request.store_id, &edit, &[(node_id, StoreChangeKind::NodeCreated { node_id, parent_id })], None).await;
        self.enqueue_index_event(request.store_id, IndexEvent::Upsert(node_id)).await;
        if notices_wanted {
            self.notice_write(request.store_id, node_id, None);
        }

        match not_saved {
            Some(e) => Err(pimble_rpc::not_saved_error(node_id, e)),
            None => Ok(CreateNodeResponse { node_id }),
        }
    }

    pub(super) async fn handle_create_attachment(
        &self,
        ext: &Extensions,
        request: CreateAttachmentRequest,
    ) -> Result<CreateNodeResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Comment)?;
        self.require_readable(ext, request.store_id).await?;
        self.reject_if_vault(request.store_id).await?;
        info!("Creating {} attachment of node {} in store {}", request.node_type, request.host_id, request.store_id);

        let notices_wanted = writes_here(ext, &principal) && request.content.is_some();
        let mut node = Node::new(&request.node_type);
        node.metadata.title = request.title;
        if let Some(content) = &request.content {
            use base64::Engine;
            node.content = base64::engine::general_purpose::STANDARD
                .decode(content)
                .map_err(|e| to_rpc_error(format!("the new attachment's content is not base64: {e}")))?;
        }
        node.metadata.custom = request.custom;

        let host_id = request.host_id;
        let mut manager = self.store_manager.write().await;
        // The attachment is in every scope its host is in, and only the new
        // document is written: an editor's write there, or a commenter's
        // start of a discussion on what they reach
        // (docs/DISCUSSIONS_CONTRACT.md section 7).
        let reach = Reach::of(&manager, &principal, request.store_id);
        require_in_scope(&reach, host_id, Access::Read)?;
        let edits = authorize(&principal, request.store_id, Access::Write).is_ok() && require_in_scope(&reach, host_id, Access::Write).is_ok();
        let discussion = request.node_type == pimble_core::node_types::DISCUSSION;
        if !edits {
            if !(discussion && may_comment(&principal, &reach, request.store_id, host_id)) {
                return Err(if may_comment(&principal, &reach, request.store_id, host_id) { comment_only_error() } else { read_only_error() });
            }
        }
        let refused = if discussion { manager.comment_refused(request.store_id, &[host_id]) } else { manager.write_refused(request.store_id, &[host_id]) };
        if refused {
            return Err(read_only_error());
        }
        let (node_id, edit) = manager.create_attachment(request.store_id, node, host_id).await.map_err(to_rpc_error)?;
        self.flush_now(&mut manager, request.store_id).await.map_err(to_rpc_error)?;
        drop(manager);
        self.broadcast_tree_edit(request.store_id, &edit, &[(node_id, StoreChangeKind::AttachmentChanged { node_id, host_id, live: true })], None).await;
        self.enqueue_index_event(request.store_id, IndexEvent::Upsert(node_id)).await;
        if notices_wanted {
            self.notice_write(request.store_id, node_id, None);
        }
        Ok(CreateNodeResponse { node_id })
    }

    pub(super) async fn handle_delete_node(
        &self,
        ext: &Extensions,
        request: DeleteNodeRequest,
    ) -> Result<EmptyResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Write)?;
        self.require_readable(ext, request.store_id).await?;
        self.reject_if_vault(request.store_id).await?;
        info!(
            "Deleting node {} from store {}",
            request.node_id, request.store_id
        );

        // A share rooted in what is about to go is stopped first, best
        // effort (`crate::share`): its members and its scope would
        // otherwise outlive the node they are of. Judged before anything
        // is asked of Pimble Cloud, and again under the lock the deletion
        // is made under.
        let shared_roots = {
            let manager = self.store_manager.read().await;
            Self::may_delete(&manager, &principal, request.store_id, request.node_id)?;
            crate::share::shared_roots_under(&manager, request.store_id, request.node_id)
        };
        if !shared_roots.is_empty() {
            self.stop_shares_before_delete(request.store_id, request.node_id, shared_roots).await;
        }

        let mut manager = self.store_manager.write().await;
        Self::may_delete(&manager, &principal, request.store_id, request.node_id)?;
        let (removal, edit) = manager
            .delete_node(request.store_id, request.node_id)
            .await
            .map_err(to_rpc_error)?;

        // Flushed at once like every other tree RPC: until 2026-09-14 this
        // one was not, and a deletion lived only in memory until something
        // else happened to flush the store, so a hard kill brought a deleted
        // node (a mount, in the bug report) back on restart.
        self.flush_now(&mut manager, request.store_id).await.map_err(to_rpc_error)?;

        drop(manager);
        // A deleted subtree may contain mount nodes; stop reporting their
        // source's state to a client that no longer has them.
        self.forget_mounts(request.store_id, &removal.removed);
        // The node's own tombstone is the `NodeDeleted`; every descendant's
        // tombstone and the parent's list go as `TreeStructure`.
        let node_id = request.node_id;
        self.broadcast_tree_edit(
            request.store_id,
            &edit,
            &[(node_id, StoreChangeKind::NodeDeleted { node_id, parent_id: removal.parent_id })],
            None,
        )
        .await;
        for node_id in removal.removed {
            self.enqueue_index_event(request.store_id, IndexEvent::Remove(node_id)).await;
        }

        Ok(EmptyResponse {})
    }

    pub(super) async fn handle_undelete_node(
        &self,
        ext: &Extensions,
        request: UndeleteNodeRequest,
    ) -> Result<EmptyResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Write)?;
        self.require_readable(ext, request.store_id).await?;
        self.reject_if_vault(request.store_id).await?;
        info!("Undeleting node {} in store {}", request.node_id, request.store_id);
        let (store_id, node_id) = (request.store_id, request.node_id);

        let (edit, parent_id, restored) = {
            let mut manager = self.store_manager.write().await;
            // The tombstone and the list it goes back into, like a delete.
            if let Some(reach) = Reach::of(&manager, &principal, store_id) {
                reach.require(node_id, Access::Write)?;
                let stored_parent = manager.tree(store_id).ok().and_then(|tree| tree.entry(node_id)?.fields.as_ref()?.parent_id);
                if let Some(parent_id) = stored_parent {
                    reach.require(parent_id, Access::Write)?;
                }
            }
            if manager.write_refused(store_id, &[node_id]) {
                return Err(write_refusal(&manager, store_id, &[node_id]));
            }
            let edit = manager.undelete_node(store_id, node_id).await.map_err(to_rpc_error)?;
            let node = manager.get_node_without_content(store_id, node_id).map_err(to_rpc_error)?;
            let parent_id = node.parent_id.unwrap_or_else(|| manager.root_node_id(store_id).unwrap_or(node_id));
            let restored = manager.tree(store_id).map_err(to_rpc_error)?.subtree_ids(node_id).unwrap_or_else(|_| vec![node_id]);
            self.flush_now(&mut manager, store_id).await.map_err(to_rpc_error)?;
            (edit, parent_id, restored)
        };

        // Back under its parent: `NodeCreated` is what a subscriber does
        // about a node it does not have appearing in a list.
        self.broadcast_tree_edit(store_id, &edit, &[(node_id, StoreChangeKind::NodeCreated { node_id, parent_id })], None).await;
        for id in restored {
            self.enqueue_index_event(store_id, IndexEvent::Upsert(id)).await;
        }

        Ok(EmptyResponse {})
    }
}
