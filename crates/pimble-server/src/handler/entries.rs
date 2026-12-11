//! Reading a store's structure as entries (docs/STRUCTURE_INDEX_CONTRACT.md
//! sections 2.2 and 7): `listEntries`, `getEntries` and `allEntries`, and
//! the entry a change notification carries. Every answer is read from the
//! structure index under one read lock of the store manager, entries,
//! judgements and the store's counter together, so its `as_of` names the one
//! state it read (docs/STRUCTURE_INDEX_FRESHNESS.md); no document is encoded.

use http::Extensions;
use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::{EntryVersion, Judgement, NodeEntry, NodeId, StoreId};
use pimble_crdt::{Entry, Tree};
use pimble_rpc::{AllEntriesRequest, EntriesResponse, GetEntriesRequest, ListEntriesRequest, MAX_GET_ENTRIES, to_rpc_error};
use pimble_store::{StoreError, StoreManager};
use tracing::debug;

use crate::principal::{Access, authorize, Principal, principal_of};

use super::reach::{judge_access, Reach, require_in_scope};
use super::RpcHandler;

/// The entry a change of `id`'s document announces: the entry after it,
/// when what a client sees of it moved (its `version`: a document new here,
/// or a change that took a `seq`), and none for a change only of what no
/// entry shows (a keystroke that moved neither the text's tags, its first
/// line nor its kinds of data). `None` too while the document is not
/// initialized.
pub(crate) fn announced_entry(id: NodeId, before: Option<&Entry>, after: Option<&Entry>) -> Option<NodeEntry> {
    let after = after?;
    if before.is_some_and(|before| before.version == after.version) {
        return None;
    }
    after.node_entry(id)
}

/// One answer's judgements: what `principal` may do with each entry of
/// `store_id`, read from the same lock as the entries, and the counter they
/// were read at. Each entry's attachments are counted for that entry alone
/// (`Tree::attachment_count`), so an answer naming a few nodes of a large
/// store reads only those.
pub(super) struct Judge<'a> {
    manager: &'a StoreManager,
    pub(super) tree: &'a Tree,
    principal: &'a Principal,
    reach: Option<Reach>,
    store_id: StoreId,
    pub(super) as_of: EntryVersion,
}

impl<'a> Judge<'a> {
    pub(super) fn of(manager: &'a StoreManager, principal: &'a Principal, store_id: StoreId) -> Result<Self, ErrorObjectOwned> {
        let tree = manager.tree(store_id).map_err(to_rpc_error)?;
        Ok(Self {
            manager,
            tree,
            principal,
            reach: Reach::of(manager, principal, store_id),
            store_id,
            as_of: tree.index().as_of(),
        })
    }

    /// Whether the principal may read `id`: the whole store, or `id` in its
    /// reach.
    pub(super) fn readable(&self, id: NodeId) -> bool {
        require_in_scope(&self.reach, id, Access::Read).is_ok()
    }

    /// `id`'s entry, judged; `None` when no document is held under it or
    /// its `node` root has not arrived.
    pub(super) fn entry(&self, id: NodeId) -> Option<NodeEntry> {
        let mut entry = self.tree.entry(id)?.node_entry(id)?;
        entry.judged = Some(Judgement {
            access: judge_access(self.manager, self.principal, &self.reach, self.store_id, id),
            attachments: self.tree.attachment_count(id) as u32,
            as_of: self.as_of,
        });
        Some(entry)
    }

    fn answer(&self, entries: Vec<NodeEntry>) -> EntriesResponse {
        EntriesResponse { store_id: self.store_id, epoch: self.as_of.epoch, as_of: self.as_of, entries }
    }
}

impl RpcHandler {
    pub(super) async fn handle_list_entries(&self, ext: &Extensions, request: ListEntriesRequest) -> Result<EntriesResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Read)?;
        self.require_readable(ext, request.store_id).await?;
        self.reject_if_vault(request.store_id).await?;
        debug!("Listing the entries under node {} in store {}", request.node_id, request.store_id);

        // A mount's children are its source's, resolved and judged exactly
        // as `getChildren` resolves and judges them.
        let (store_id, node_id) = match self.resolve_listed_mount(&principal, request.store_id, request.node_id).await? {
            Some(mount_ref) => (mount_ref.source_store, mount_ref.source_node),
            None => (request.store_id, request.node_id),
        };

        let manager = self.store_manager.read().await;
        let judge = Judge::of(&manager, &principal, store_id)?;
        let children = judge.tree.get_children(node_id).map_err(|_| to_rpc_error(StoreError::NodeNotFound(node_id)))?;
        // Children outside the caller's scope in the store they live in are
        // left out: a member never learns another document's id.
        let entries = children.into_iter().filter(|&id| judge.readable(id)).filter_map(|id| judge.entry(id)).collect();
        Ok(judge.answer(entries))
    }

    pub(super) async fn handle_get_entries(&self, ext: &Extensions, request: GetEntriesRequest) -> Result<EntriesResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Read)?;
        self.require_readable(ext, request.store_id).await?;
        self.reject_if_vault(request.store_id).await?;
        debug!("Getting {} entries from store {}", request.node_ids.len(), request.store_id);
        if request.node_ids.len() > MAX_GET_ENTRIES {
            return Err(to_rpc_error(format!("getEntries takes at most {MAX_GET_ENTRIES} nodes per request, got {}", request.node_ids.len())));
        }

        let manager = self.store_manager.read().await;
        let judge = Judge::of(&manager, &principal, request.store_id)?;
        // One the caller may not read is left out like one that is not
        // there, which is all this call says about either.
        let entries = request
            .node_ids
            .into_iter()
            .filter(|&id| judge.readable(id))
            .filter_map(|id| judge.entry(id))
            .filter(|entry| request.include_deleted || entry.deleted_at.is_none())
            .collect();
        Ok(judge.answer(entries))
    }

    pub(super) async fn handle_all_entries(&self, ext: &Extensions, request: AllEntriesRequest) -> Result<EntriesResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Read)?;
        self.require_readable(ext, request.store_id).await?;
        self.reject_if_vault(request.store_id).await?;
        debug!("Getting every entry of store {}", request.store_id);

        let manager = self.store_manager.read().await;
        let judge = Judge::of(&manager, &principal, request.store_id)?;
        // Tombstones too: a client holding a store whole keeps them, and a
        // refresh that left them out would drop them.
        let entries = judge
            .tree
            .index()
            .iter()
            .map(|(&id, _)| id)
            .filter(|&id| judge.readable(id))
            .filter_map(|id| judge.entry(id))
            .collect();
        Ok(judge.answer(entries))
    }
}
