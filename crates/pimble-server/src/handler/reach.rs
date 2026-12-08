//! Who may reach what in a store (docs/NODE_DOCUMENT_CONTRACT.md section 5):
//! the scope sets of a share's roots, [`Reach`] and the judgements every
//! RPC that names a document or a node makes with it, and the refusals of
//! scoped grants and read-only replicas.

use std::collections::HashSet;

use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::{NodeId, StoreAccess, StoreId, StoreKind};
use pimble_crdt::Tree;
use pimble_rpc::VaultDocId;
use pimble_store::StoreManager;

use crate::principal::{Access, authorize, comment_only_error, no_grant_for_document_error, Principal, read_only_error, scope_roots_of};

use super::RpcHandler;

/// The documents a principal scoped to `roots` reaches in `store_id`
/// (docs/NODE_DOCUMENT_CONTRACT.md section 5): a vault store's published
/// scope sets (the server holds no tree of it, so the owner's devices say
/// what is under each root, and each root is in its own scope); a plain
/// store's own tree under each root, computed and stored nowhere. A store
/// that is not open reaches nothing, and the RPC fails on that afterwards.
/// [`scope_set`], for `crate::presence`.
pub(crate) fn scope_set_of(manager: &StoreManager, store_id: StoreId, roots: &[NodeId]) -> HashSet<NodeId> {
    scope_set(manager, store_id, roots)
}

pub(super) fn scope_set(manager: &StoreManager, store_id: StoreId, roots: &[NodeId]) -> HashSet<NodeId> {
    match manager.store_kind(store_id) {
        Some(StoreKind::Vault) => manager.vault_scope_union(store_id, roots).unwrap_or_default(),
        Some(StoreKind::Plain) => manager.tree(store_id).map(|tree| plain_scope(tree, roots)).unwrap_or_default(),
        None => HashSet::new(),
    }
}

/// A plain store's scope for `roots`: every root's subtree, plus every held
/// document whose stored parent chain leads into it. The second half is
/// what the subtree walk leaves out and a member must still reach: a
/// tombstone (a scoped member's delete is one, and the document stays theirs
/// to undelete, the same as a vault store's set keeps a deleted document's
/// id), and a document just created whose parent's list does not name it
/// yet (a create is two documents' updates, and `parent_id` is the
/// authoritative half).
pub(crate) fn plain_scope(tree: &Tree, roots: &[NodeId]) -> HashSet<NodeId> {
    let mut scope: HashSet<NodeId> = HashSet::new();
    for root in roots {
        if let Ok(ids) = tree.subtree_ids(*root) {
            scope.extend(ids);
        } else if tree.doc(*root).is_some() {
            // A tombstoned root is still the member's document.
            scope.insert(*root);
        }
    }
    let mut outside: Vec<(NodeId, NodeId)> = tree
        .ids()
        .into_iter()
        .filter(|id| !scope.contains(id))
        // An attachment is in the scopes its host is in
        // (docs/DISCUSSIONS_CONTRACT.md section 1).
        .filter_map(|id| {
            let fields = tree.entry(id)?.fields.as_ref()?;
            Some((id, fields.parent_id.or(fields.attached_to)?))
        })
        .collect();
    // A deleted folder's deleted children point at the folder, so admit
    // until a pass admits none.
    loop {
        let before = scope.len();
        outside.retain(|(id, parent)| {
            if scope.contains(parent) {
                scope.insert(*id);
                false
            } else {
                true
            }
        });
        if scope.len() == before {
            break;
        }
    }
    scope
}

/// What a scoped principal reaches in one store: the documents it may read
/// (every root's scope) and, among them, the ones it may write (the scopes
/// of the roots it edits; a document in a read scope and a write scope
/// takes the wider role, docs/NODE_DOCUMENT_CONTRACT.md section 5).
pub(super) struct Reach {
    pub(super) readable: HashSet<NodeId>,
    pub(super) writable: HashSet<NodeId>,
    /// Where discussions may be written (docs/DISCUSSIONS_CONTRACT.md
    /// section 7): the scopes of the roots held as a commenter or more.
    pub(super) commentable: HashSet<NodeId>,
}

impl Reach {
    pub(super) fn of(manager: &StoreManager, principal: &Principal, store_id: StoreId) -> Option<Self> {
        let read_roots = scope_roots_of(principal, store_id, Access::Read)?;
        let write_roots = scope_roots_of(principal, store_id, Access::Write).unwrap_or_default();
        let comment_roots = scope_roots_of(principal, store_id, Access::Comment).unwrap_or_default();
        let readable = scope_set(manager, store_id, &read_roots);
        // The common case, one role for every root, computes one set.
        let set_of = |roots: &[NodeId]| {
            if roots.len() == read_roots.len() {
                readable.clone()
            } else if roots.is_empty() {
                HashSet::new()
            } else {
                scope_set(manager, store_id, roots)
            }
        };
        let writable = set_of(&write_roots);
        let commentable = set_of(&comment_roots);
        Some(Self { readable, writable, commentable })
    }

    /// A document outside every scope is refused without saying whether it
    /// exists; one the member may read and not write, as a reader is.
    pub(super) fn require(&self, id: NodeId, needed: Access) -> Result<(), ErrorObjectOwned> {
        if !self.readable.contains(&id) {
            return Err(no_grant_for_document_error());
        }
        match needed {
            Access::Write if !self.writable.contains(&id) => Err(read_only_error()),
            _ => Ok(()),
        }
    }
}

/// `Ok` when `reach` is `None` (the principal reaches the whole store, and
/// `authorize` has judged its role) or covers `id` for `needed`.
pub(super) fn require_in_scope(reach: &Option<Reach>, id: NodeId, needed: Access) -> Result<(), ErrorObjectOwned> {
    match reach {
        Some(reach) => reach.require(id, needed),
        None => Ok(()),
    }
}

/// Whether `principal` may write discussions at `id` (a discussion, or the
/// node one is started on): a commenter's role or more, in a scope held so.
pub(super) fn may_comment(principal: &Principal, reach: &Option<Reach>, store_id: StoreId, id: NodeId) -> bool {
    authorize(principal, store_id, Access::Comment).is_ok() && reach.as_ref().is_none_or(|r| r.commentable.contains(&id))
}

/// What a replica answers a write it refuses: a commenter's sentence where
/// the person may comment on what they tried to change, the reader's
/// otherwise (docs/DISCUSSIONS_CONTRACT.md section 7).
pub(super) fn write_refusal(manager: &StoreManager, store_id: StoreId, ids: &[NodeId]) -> ErrorObjectOwned {
    if manager.comment_refused(store_id, ids) {
        read_only_error()
    } else {
        comment_only_error()
    }
}

/// The one judgement of a write of document `id` (docs/DISCUSSIONS_CONTRACT.md
/// section 7): an editor's in their scope, or a commenter's of a discussion
/// they reach. The refusal names which: a commenter's sentence for a
/// commenter, a reader's for a reader, "no grant" outside every scope.
pub(super) fn require_doc_write(manager: &StoreManager, principal: &Principal, reach: &Option<Reach>, store_id: StoreId, id: NodeId) -> Result<(), ErrorObjectOwned> {
    if authorize(principal, store_id, Access::Write).is_ok() && require_in_scope(reach, id, Access::Write).is_ok() {
        return Ok(());
    }
    if may_comment(principal, reach, store_id, id) {
        return if manager.is_discussion(store_id, id) { Ok(()) } else { Err(comment_only_error()) };
    }
    authorize(principal, store_id, Access::Write)?;
    require_in_scope(reach, id, Access::Write)
}

/// What `principal` may change of node `id` in plain store `store_id`: the
/// judgement every `Node` an RPC returns carries as [`Node::access`]
/// (docs/NODE_DOCUMENT_CONTRACT.md section 5, "Roles"), so a client knows
/// before it offers an edit what a write of this node would be answered
/// with. It reports, and decides nothing: a write is judged again where it
/// lands. Both of the things that refuse one are asked, in the order a write
/// RPC asks them: the caller's role (`authorize` for a whole-store grant,
/// `reach` for a share's member, whose document under a reader's root nested
/// in an editor's takes the wider role) and how this device holds the store
/// (`write_refused`: a reader's replica, or a root held to read among roots
/// that are edited). `Read` if either refuses, else `Full`. `reach` is the
/// caller's in `store_id`, computed once for a list.
pub(super) fn judge_access(manager: &StoreManager, principal: &Principal, reach: &Option<Reach>, store_id: StoreId, id: NodeId) -> StoreAccess {
    let role = if authorize(principal, store_id, Access::Write).is_ok() && require_in_scope(reach, id, Access::Write).is_ok() {
        StoreAccess::Full
    } else if may_comment(principal, reach, store_id, id) {
        StoreAccess::Comment
    } else {
        StoreAccess::Read
    };
    let held = if !manager.write_refused(store_id, &[id]) {
        StoreAccess::Full
    } else if !manager.comment_refused(store_id, &[id]) {
        StoreAccess::Comment
    } else {
        StoreAccess::Read
    };
    // A commenter writes a discussion as an editor does, and starts one on
    // anything else they reach (docs/DISCUSSIONS_CONTRACT.md section 7): the
    // rule the browser's vault client judges its nodes by too.
    role.narrower(held).on_document(manager.is_discussion(store_id, id))
}

impl RpcHandler {
    /// A scoped principal's read or write of vault document `doc_id`: it must
    /// be a node document in the principal's scope. The retired tree
    /// document is in no scope, and a document that does not exist answers
    /// exactly as one that is someone else's.
    pub(super) fn require_vault_doc_in_scope(
        &self,
        manager: &StoreManager,
        principal: &Principal,
        store_id: StoreId,
        doc_id: &VaultDocId,
        needed: Access,
    ) -> Result<(), ErrorObjectOwned> {
        let Some(reach) = Reach::of(manager, principal, store_id) else {
            return Ok(());
        };
        match doc_id {
            VaultDocId::Node(id) => reach.require(*id, needed),
            VaultDocId::Tree => Err(no_grant_for_document_error()),
            // A picture is read by whoever's scope holds it; nobody scoped
            // writes one already there (it never changes).
            VaultDocId::Blob(blob) => {
                let roots = scope_roots_of(principal, store_id, Access::Read).unwrap_or_default();
                match needed {
                    Access::Read if manager.vault_scope_blobs(store_id, &roots).contains(blob) => Ok(()),
                    _ => Err(no_grant_for_document_error()),
                }
            }
        }
    }

    /// What `principal` reaches in `store_id`: `None` when it reaches the
    /// whole store (see [`Reach`]). Call after `authorize`.
    pub(super) async fn reach_of(&self, principal: &Principal, store_id: StoreId) -> Option<Reach> {
        let manager = self.store_manager.read().await;
        Reach::of(&manager, principal, store_id)
    }
}
