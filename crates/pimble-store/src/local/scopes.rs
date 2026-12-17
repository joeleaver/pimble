//! What this device may change in the store, and the shape of a partial
//! replica: its scope roots, the roots whose share ended, and the documents
//! it still awaits (docs/NODE_DOCUMENT_CONTRACT.md section 5).

use std::collections::HashSet;

use chrono::Utc;
use pimble_core::{EntryVersion, NodeId, StoreAccess};

use super::LocalStore;
use crate::error::Result;

impl LocalStore {
    /// What this device may change here (`sync.json`'s `access`; `Full`
    /// when unlinked).
    pub fn access(&self) -> StoreAccess {
        self.link_access.access
    }

    /// The owner's email when this store is someone else's share.
    pub fn shared_by(&self) -> Option<String> {
        self.link_access.shared_by.clone()
    }

    /// The scope roots this device may only read while it edits others
    /// (`sync.json`'s `read_only_roots`; empty when [`LocalStore::access`]
    /// answers for the whole store).
    pub fn read_only_roots(&self) -> Vec<NodeId> {
        self.link_access.read_only_roots.clone()
    }

    /// The commenter's roots among the read-only ones (`sync.json`'s
    /// `comment_roots`).
    pub fn comment_roots(&self) -> Vec<NodeId> {
        self.link_access.comment_roots.clone()
    }

    /// Whether a write of discussions `ids` (or a new discussion on them) is
    /// refused here (docs/DISCUSSIONS_CONTRACT.md section 7): on a replica
    /// held as a reader; on one with a role per root, a document whose every
    /// scope is a reader's (a commenter's root is not) or has ended.
    pub fn comment_refused(&self, ids: &[NodeId]) -> bool {
        let link = &self.link_access;
        if !link.access.allows_comment() {
            return true;
        }
        let ended = &self.manifest.ended_roots;
        ids.iter().any(|id| {
            let reached = self.scope_roots_above(*id);
            !reached.is_empty()
                && reached.iter().all(|root| (link.read_only_roots.contains(root) && !link.comment_roots.contains(root)) || ended.contains(root))
        })
    }

    /// Whether `id` is a live discussion here.
    pub fn is_discussion(&self, id: NodeId) -> bool {
        self.tree.live_fields(id).is_ok_and(|f| f.node_type == pimble_core::node_types::DISCUSSION)
    }

    /// Whether a write touching `ids` is refused here: everything on a
    /// replica held as a reader, and on one held with a role per shared
    /// root, a document whose every scope is a reader's or has ended
    /// (`manifest.ended_roots`: the hosted server takes nothing under it
    /// from this account any more, so an edit accepted here would sit on
    /// this device for good, looking saved). A document under a read-only
    /// root nested in an editable one takes the wider role, as on the
    /// hosted server; one that reaches no scope root at all is not this
    /// check's to judge.
    pub fn write_refused(&self, ids: &[NodeId]) -> bool {
        let link = &self.link_access;
        if !link.access.allows_write() {
            return true;
        }
        let ended = &self.manifest.ended_roots;
        if link.read_only_roots.is_empty() && ended.is_empty() {
            return false;
        }
        ids.iter().any(|id| {
            let reached = self.scope_roots_above(*id);
            !reached.is_empty() && reached.iter().all(|root| link.read_only_roots.contains(root) || ended.contains(root))
        })
    }

    /// The scope roots on `id`'s stored parent chain, itself included
    /// (`Tree::roots_above`: through held documents, tombstones too, and an
    /// attachment is where its host is).
    fn scope_roots_above(&self, id: NodeId) -> Vec<NodeId> {
        self.tree.roots_above(&self.manifest.scope_roots, id)
    }

    /// A partial replica's scope roots (empty for a whole store).
    pub fn scope_roots(&self) -> &[NodeId] {
        &self.manifest.scope_roots
    }

    /// Whether this is a partial replica: a share's recipient, holding only
    /// the documents in its scopes. Still one when every share has ended
    /// (`scope_roots` is never shrunk): it never starts behaving like a
    /// whole store.
    pub fn is_partial(&self) -> bool {
        !self.manifest.scope_roots.is_empty()
    }

    /// The scope roots this account no longer holds (removed from that
    /// share, or the share was stopped). A subset of
    /// [`LocalStore::scope_roots`], or for a whole replica the store's own
    /// root once the account holds the store no more; their documents stay
    /// on disk, read only and unshown, until the replica is removed.
    pub fn ended_roots(&self) -> &[NodeId] {
        &self.manifest.ended_roots
    }

    /// Whether `id` is under a scope root that has ended and under none that
    /// has not (a document in two overlapping shares is shown while either
    /// is held): what the app no longer shows, and a search no longer finds.
    pub fn under_ended_root(&self, id: NodeId) -> bool {
        let ended = &self.manifest.ended_roots;
        if ended.is_empty() {
            return false;
        }
        // A whole replica that has ended has ended everywhere.
        if !self.is_partial() {
            return true;
        }
        let reached = self.scope_roots_above(id);
        !reached.is_empty() && reached.iter().all(|root| ended.contains(root))
    }

    /// Record which scope roots have ended, replacing what was recorded: a
    /// root granted again is un-ended by leaving it out. Only the roots the
    /// store holds count (its scope roots; a whole store's own root), and
    /// anything else in `ended` is dropped; `scope_roots` itself is
    /// untouched, and nothing on disk but the manifest is. Answers the `seq`
    /// the change took (ended roots are a judgement input,
    /// docs/STRUCTURE_INDEX_CONTRACT.md section 2.1), or `None` for an
    /// unchanged set, which writes nothing.
    pub async fn set_ended_roots(&mut self, ended: Vec<NodeId>) -> Result<Option<EntryVersion>> {
        // In scope-root order, so the same set is always the same list.
        let held = if self.is_partial() { self.manifest.scope_roots.clone() } else { vec![self.manifest.root_node_id] };
        let ended: Vec<NodeId> = held.into_iter().filter(|root| ended.contains(root)).collect();
        if ended == self.manifest.ended_roots {
            return Ok(None);
        }
        self.manifest.ended_roots = ended;
        self.manifest.modified_at = Utc::now();
        self.write_manifest().await?;
        Ok(Some(self.tree.judgement_changed()))
    }

    /// The documents a partial replica's lists name and it does not hold
    /// (yet): on their way, or not in the published scope yet. What its
    /// link asks the remote for again, and what keeps a scope from being
    /// repaired meanwhile (see `Tree::repair_held`). Empty for a
    /// whole store, where a list entry with no document is simply missing.
    pub fn awaited_docs(&self) -> Vec<NodeId> {
        if !self.is_partial() {
            return Vec::new();
        }
        let mut awaited: HashSet<NodeId> = HashSet::new();
        for id in self.tree.list_node_ids() {
            let Some(entry) = self.tree.entry(id) else { continue };
            awaited.extend(entry.raw_children.iter().flatten().copied().filter(|child| !self.tree.entry(*child).is_some_and(|held| held.fields.is_some())));
        }
        awaited.into_iter().collect()
    }

    /// The roots this store does not hold (`pimble_core::Store::awaited_roots`):
    /// a replica's, until its pull brings them. A whole replica's is the
    /// manifest's root, which for an encrypted store is a placeholder no
    /// document will ever have: the real root is put in its place when it
    /// arrives (`StoreManager::set_root_node_id`), and nothing is awaited
    /// from then on.
    pub fn awaited_roots(&self) -> Vec<NodeId> {
        let held = |root: &NodeId| self.tree.entry(*root).is_some_and(|held| held.fields.is_some());
        let whole = [self.manifest.root_node_id];
        let roots: &[NodeId] = if self.is_partial() { &self.manifest.scope_roots } else { &whole };
        roots.iter().copied().filter(|root| !held(root)).collect()
    }

    /// Add a scope root to a partial replica (a second share of the same
    /// store reaching this device). The first root stays the tree's root;
    /// adding one already present changes nothing. Answers the `seq` the
    /// change took (scope roots are a judgement input,
    /// docs/STRUCTURE_INDEX_CONTRACT.md section 2.1), or `None` when the
    /// root was there already.
    pub async fn add_scope_root(&mut self, root: NodeId) -> Result<Option<EntryVersion>> {
        if self.manifest.scope_roots.contains(&root) {
            return Ok(None);
        }
        self.manifest.scope_roots.push(root);
        self.manifest.modified_at = Utc::now();
        self.write_manifest().await?;
        Ok(Some(self.tree.judgement_changed()))
    }

    /// Rename a partial replica. Its name is this device's own label for the
    /// shares it holds (the share's name, or "Shared by ..." once there are
    /// several), never the owner's name for the store, which a member is
    /// not told. A whole store's name is not this function's to change.
    pub async fn set_partial_replica_name(&mut self, name: &str) -> Result<()> {
        if self.manifest.scope_roots.is_empty() || self.manifest.name == name {
            return Ok(());
        }
        self.manifest.name = name.to_string();
        self.manifest.modified_at = Utc::now();
        self.write_manifest().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::{SyncConfig, SyncMode};
    use pimble_core::{Node, RemoteEndpoint};
    use pimble_host::disk::testfs as tfs;
    use tempfile::tempdir;

    /// A partial replica (docs/NODE_DOCUMENT_CONTRACT.md section 5) repairs
    /// each scope as its own tree: a scope root's `parent_id` (a node the
    /// replica never holds) is left alone and it is listed under nobody; a
    /// document whose chain reaches the second root stays in that scope; one
    /// whose chain reaches no root (moved out of the share by its owner) is
    /// left exactly as it is, where a single tree would adopt it under the
    /// root and so move it back into the share for everyone.
    #[tokio::test]
    async fn a_partial_replica_repairs_each_scope_as_its_own_tree() {
        let dir = tempdir().unwrap();
        let owner_path = dir.path().join("owner.pimble");
        let mut owner = LocalStore::create(&owner_path, "Owner").await.unwrap();
        let root = owner.root_node_id();
        let (r1, _) = owner.create_node(Node::folder("Share 1"), Some(root)).await.unwrap();
        let (r2, _) = owner.create_node(Node::folder("Share 2"), Some(root)).await.unwrap();
        let (a, _) = owner.create_node(Node::document("A"), Some(r1)).await.unwrap();
        let (b, _) = owner.create_node(Node::document("B"), Some(r2)).await.unwrap();
        let (b2, _) = owner.create_node(Node::document("B2"), Some(b)).await.unwrap();
        let (elsewhere, _) = owner.create_node(Node::folder("Elsewhere"), Some(root)).await.unwrap();
        let (stray, _) = owner.create_node(Node::document("Stray"), Some(elsewhere)).await.unwrap();

        let mut partial = LocalStore::create_replica_with_scope(dir.path().join("partial.pimble"), owner.id, "Owner", root, vec![r1, r2]).await.unwrap();
        assert!(partial.is_partial());
        assert_eq!(partial.root_node_id(), r1);
        assert_eq!(partial.document_root(), None);
        // Both scopes whole, `b2` before its parent's list names it (the
        // shape a half-arrived edit has), and a stray whose parent is held
        // by nobody here.
        for id in [r1, r2, a, b, b2, stray] {
            partial.apply_node_update(id, &owner.node_doc_bytes(id).await.unwrap()).await.unwrap();
        }
        partial.node_doc(b).await.unwrap().remove_child(b2).unwrap();

        let edit = partial.repair_tree().await.unwrap().expect("the half-arrived child needs listing");
        partial.tree().check_index();
        let touched: HashSet<_> = edit.node_ids().into_iter().collect();
        assert_eq!(touched, [b].into_iter().collect::<HashSet<_>>(), "{touched:?}");

        assert_eq!(partial.get_node(r1).await.unwrap().parent_id, Some(root), "a scope root's parent is never rewritten");
        assert_eq!(partial.get_node(r2).await.unwrap().parent_id, Some(root));
        assert_eq!(partial.get_node(b2).await.unwrap().parent_id, Some(b), "in its own scope's tree, listed by its parent again");
        assert_eq!(partial.get_children(b).await.unwrap().iter().map(|n| n.id).collect::<Vec<_>>(), vec![b2]);
        assert_eq!(partial.get_node(stray).await.unwrap().parent_id, Some(elsewhere), "a document that leads to no scope root is not adopted");
        assert_eq!(partial.get_children(r1).await.unwrap().iter().map(|n| n.id).collect::<Vec<_>>(), vec![a]);
        assert_eq!(partial.get_children(r2).await.unwrap().iter().map(|n| n.id).collect::<Vec<_>>(), vec![b]);
        assert!(partial.repair_tree().await.unwrap().is_none(), "settled");
        partial.tree().check_index();

        // A reopen keeps the roots and repairs nothing more.
        partial.flush().await.unwrap();
        let path = partial.path.clone();
        drop(partial);
        let reopened = LocalStore::open(&path).await.unwrap();
        assert_eq!(reopened.scope_roots(), &[r1, r2]);
        assert_eq!(reopened.get_node(r2).await.unwrap().parent_id, Some(root));
        assert_eq!(reopened.get_children(r2).await.unwrap().iter().map(|n| n.id).collect::<Vec<_>>(), vec![b]);
        assert_eq!(reopened.get_node(stray).await.unwrap().parent_id, Some(elsewhere));
    }

    /// A single scope root is a root too (one root was repaired as a whole
    /// store's tree until it was noticed that this adopts strays), and a
    /// list entry naming a document that has not arrived is not a missing
    /// child to a recipient: the scope waits, nothing is removed, and the
    /// repair it was owed happens once the document is here.
    #[tokio::test]
    async fn a_partial_replica_does_not_judge_a_scope_that_awaits_a_document() {
        let dir = tempdir().unwrap();
        let mut owner = LocalStore::create(dir.path().join("owner.pimble"), "Owner").await.unwrap();
        let root = owner.root_node_id();
        let (share, _) = owner.create_node(Node::folder("Share"), Some(root)).await.unwrap();
        let (a, _) = owner.create_node(Node::document("A"), Some(share)).await.unwrap();
        let (late, _) = owner.create_node(Node::document("Late"), Some(share)).await.unwrap();
        let (moved_out, _) = owner.create_node(Node::document("Moved out"), Some(root)).await.unwrap();

        let mut partial = LocalStore::create_replica_with_scope(dir.path().join("partial.pimble"), owner.id, "Share", root, vec![share]).await.unwrap();
        for id in [share, a, moved_out] {
            partial.apply_node_update(id, &owner.node_doc_bytes(id).await.unwrap()).await.unwrap();
        }
        // Something for repair to want: `a` dropped from the share's list.
        partial.node_doc(share).await.unwrap().remove_child(a).unwrap();

        assert!(partial.repair_tree().await.unwrap().is_none(), "the share lists `late`, which is not here yet: not judged");
        partial.tree().check_index();
        assert!(partial.peek(share).await.unwrap().unwrap().children().contains(&late), "and the entry is still there for the owner's folder");
        assert_eq!(partial.get_node(moved_out).await.unwrap().parent_id, Some(root), "a stray is not adopted under a single root either");

        partial.apply_node_update(late, &owner.node_doc_bytes(late).await.unwrap()).await.unwrap();
        let edit = partial.repair_tree().await.unwrap().expect("judged now");
        partial.tree().check_index();
        assert_eq!(edit.node_ids(), vec![share]);
        assert_eq!(partial.get_children(share).await.unwrap().iter().map(|n| n.id).collect::<Vec<_>>(), vec![late, a]);
        assert_eq!(partial.get_node(share).await.unwrap().parent_id, Some(root));
    }

    /// Overlapping shares: a scope root held under another scope root is an
    /// ordinary node of that one's tree. Treated as a tree of its own, its
    /// parent's list would name a document "missing" from the parent's tree
    /// and repair would delete the inner share from the owner's folder.
    #[tokio::test]
    async fn a_scope_root_under_another_stays_in_its_parents_list() {
        let dir = tempdir().unwrap();
        let mut owner = LocalStore::create(dir.path().join("owner.pimble"), "Owner").await.unwrap();
        let root = owner.root_node_id();
        let (outer, _) = owner.create_node(Node::folder("Outer"), Some(root)).await.unwrap();
        let (inner, _) = owner.create_node(Node::folder("Inner"), Some(outer)).await.unwrap();
        let (leaf, _) = owner.create_node(Node::document("Leaf"), Some(inner)).await.unwrap();

        let mut partial = LocalStore::create_replica_with_scope(dir.path().join("partial.pimble"), owner.id, "Outer", root, vec![inner, outer]).await.unwrap();
        for id in [outer, inner, leaf] {
            partial.apply_node_update(id, &owner.node_doc_bytes(id).await.unwrap()).await.unwrap();
        }
        assert!(partial.repair_tree().await.unwrap().is_none(), "nothing to fix, and nothing removed");
        partial.tree().check_index();
        assert_eq!(partial.get_children(outer).await.unwrap().iter().map(|n| n.id).collect::<Vec<_>>(), vec![inner]);
        assert_eq!(partial.get_children(inner).await.unwrap().iter().map(|n| n.id).collect::<Vec<_>>(), vec![leaf]);
    }

    /// `sync.json` says what this device may change: everything, nothing,
    /// or (a role per shared root) everything but what is only under a
    /// root it reads. A document under a read root nested in an edited one
    /// takes the wider role.
    #[tokio::test]
    async fn a_replicas_write_guard_follows_sync_json() {
        let dir = tempdir().unwrap();
        let mut owner = LocalStore::create(dir.path().join("owner.pimble"), "Owner").await.unwrap();
        let root = owner.root_node_id();
        let (edited, _) = owner.create_node(Node::folder("Edited"), Some(root)).await.unwrap();
        let (read, _) = owner.create_node(Node::folder("Read"), Some(root)).await.unwrap();
        let (under_edited, _) = owner.create_node(Node::document("E"), Some(edited)).await.unwrap();
        let (under_read, _) = owner.create_node(Node::document("R"), Some(read)).await.unwrap();
        let (read_inside_edited, _) = owner.create_node(Node::folder("Read inside"), Some(edited)).await.unwrap();
        let (deep, _) = owner.create_node(Node::document("Deep"), Some(read_inside_edited)).await.unwrap();

        let path = dir.path().join("partial.pimble");
        let mut partial = LocalStore::create_replica_with_scope(&path, owner.id, "Shares", root, vec![edited, read, read_inside_edited]).await.unwrap();
        for id in [edited, read, under_edited, under_read, read_inside_edited, deep] {
            partial.apply_node_update(id, &owner.node_doc_bytes(id).await.unwrap()).await.unwrap();
        }
        assert!(!partial.write_refused(&[under_read]), "unlinked: full");

        let config = |access, read_only_roots| SyncConfig {
            remote: RemoteEndpoint { url: "ws://127.0.0.1:1/rpc".parse().unwrap(), auth: pimble_core::AuthMethod::None },
            last_sync: None,
            mode: SyncMode::Vault,
            via_relay: false,
            via_account: false,
            last_seq: Default::default(),
            vault_key_id: None,
            access,
            shared_by: Some("ann@example.com".into()),
            read_only_roots,
            comment_roots: Vec::new(),
        };
        // Each change of how the store is held takes a `seq` of the structure
        // index (docs/STRUCTURE_INDEX_CONTRACT.md section 2.1); the same
        // judgement written again takes none.
        let before = partial.tree().index().as_of();
        let taken = partial.write_sync_config(&config(StoreAccess::Full, vec![read, read_inside_edited])).await.unwrap();
        assert_eq!(taken.map(|at| at.seq), Some(before.seq + 1));
        assert_eq!(partial.tree().index().as_of(), taken.unwrap());
        assert!(partial.write_sync_config(&config(StoreAccess::Full, vec![read, read_inside_edited])).await.unwrap().is_none());
        assert!(partial.write_refused(&[under_read]));
        assert!(partial.write_refused(&[under_edited, read]), "one refused document refuses the write");
        assert!(!partial.write_refused(&[under_edited, edited]));
        assert!(!partial.write_refused(&[deep, read_inside_edited]), "also under a root this device edits: the wider role");
        assert_eq!(partial.shared_by().as_deref(), Some("ann@example.com"));

        assert!(partial.write_sync_config(&config(StoreAccess::Read, Vec::new())).await.unwrap().is_some());
        assert!(partial.write_refused(&[under_edited]));
        partial.flush().await.unwrap();
        drop(partial);
        let mut reopened = LocalStore::open(&path).await.unwrap();
        assert_eq!(reopened.access(), StoreAccess::Read, "read at open");
        assert!(reopened.write_refused(&[under_edited]));
        assert!(reopened.clear_sync_config().await.unwrap().is_some(), "unlinked reads as full: a change");
        assert!(!reopened.write_refused(&[under_edited]));
        assert!(reopened.clear_sync_config().await.unwrap().is_none(), "nothing left to change");
    }

    /// A share that ended (the member was removed, or the owner stopped
    /// sharing) is recorded beside the scope roots, never by dropping one:
    /// the replica stays partial, the ended root takes no edits, nothing is
    /// deleted, and a root granted again is simply left out of the next set.
    #[tokio::test]
    async fn an_ended_root_is_recorded_and_the_replica_stays_partial_and_read_only() {
        let dir = tempdir().unwrap();
        let mut owner = LocalStore::create(dir.path().join("owner.pimble"), "Owner").await.unwrap();
        let root = owner.root_node_id();
        let (trips, _) = owner.create_node(Node::folder("Trips"), Some(root)).await.unwrap();
        let (recipes, _) = owner.create_node(Node::folder("Recipes"), Some(root)).await.unwrap();
        let (under_trips, _) = owner.create_node(Node::document("Lisbon"), Some(trips)).await.unwrap();
        let (under_recipes, _) = owner.create_node(Node::document("Soup"), Some(recipes)).await.unwrap();

        let path = dir.path().join("partial.pimble");
        let mut partial = LocalStore::create_replica_with_scope(&path, owner.id, "Shares", root, vec![trips, recipes]).await.unwrap();
        for id in [trips, recipes, under_trips, under_recipes] {
            partial.apply_node_update(id, &owner.node_doc_bytes(id).await.unwrap()).await.unwrap();
        }
        partial.flush().await.unwrap();
        assert!(partial.ended_roots().is_empty());
        assert!(partial.set_ended_roots(Vec::new()).await.unwrap().is_none(), "unchanged: nothing written");

        // One of two ends. Something that is no scope root is not recorded.
        assert!(partial.set_ended_roots(vec![trips, under_recipes]).await.unwrap().is_some());
        assert_eq!(partial.ended_roots(), &[trips]);
        assert_eq!(partial.scope_roots(), &[trips, recipes], "the scope roots are never shrunk");
        assert!(partial.write_refused(&[under_trips]), "an ended root takes no edits");
        assert!(!partial.write_refused(&[under_recipes]), "the share still held does");
        assert!(partial.under_ended_root(under_trips) && partial.under_ended_root(trips));
        assert!(!partial.under_ended_root(under_recipes));
        assert!(partial.set_ended_roots(vec![trips]).await.unwrap().is_none(), "the same set again changes nothing");

        // Every share ended: still partial, read only throughout, and every
        // document still here.
        assert!(partial.set_ended_roots(vec![recipes, trips]).await.unwrap().is_some());
        assert_eq!(partial.ended_roots(), &[trips, recipes], "in scope-root order");
        assert!(partial.is_partial(), "never a whole store");
        assert!(partial.write_refused(&[under_trips]) && partial.write_refused(&[under_recipes]));
        assert_eq!(partial.get_node(under_trips).await.unwrap().metadata.title, "Lisbon", "nothing was deleted");
        assert!(tfs::exists(&path.join("nodes").join(format!("{}.yrs", under_trips))));

        // The manifest round trip: a reopen reads what was recorded.
        drop(partial);
        let mut reopened = LocalStore::open(&path).await.unwrap();
        assert_eq!(reopened.ended_roots(), &[trips, recipes]);
        assert_eq!(reopened.scope_roots(), &[trips, recipes]);
        assert!(reopened.is_partial());
        assert!(reopened.write_refused(&[under_recipes]));
        assert_eq!(reopened.get_node(under_recipes).await.unwrap().metadata.title, "Soup");

        // Invited again to one of them: left out of the next set.
        assert!(reopened.set_ended_roots(vec![trips]).await.unwrap().is_some());
        assert_eq!(reopened.ended_roots(), &[trips]);
        assert!(!reopened.write_refused(&[under_recipes]));

        // A manifest written before ended roots existed has none.
        assert!(reopened.set_ended_roots(Vec::new()).await.unwrap().is_some());
        let written = tfs::read_to_string(path.join("manifest.json")).unwrap();
        assert!(!written.contains("ended_roots"), "skipped when empty, so an old manifest is what an unended one looks like: {written}");
        drop(reopened);
        assert!(LocalStore::open(&path).await.unwrap().ended_roots().is_empty());
    }
}
