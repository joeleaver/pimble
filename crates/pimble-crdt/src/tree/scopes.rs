//! Scopes, and repairing a partial replica one scope at a time: what
//! [`Tree::roots_above`], [`Tree::scope_groups`] and [`Tree::repair_held`]
//! read is the structure index, as repair's own analysis does
//! (docs/STRUCTURE_INDEX_CONTRACT.md section 5).

use std::collections::{HashMap, HashSet};

use pimble_core::NodeId;

use crate::error::Result;

use super::reads::StructureReads;
use super::{Tree, TreeEdit};


impl Tree {
    /// The `roots` on `id`'s stored parent chain, itself included, nearest
    /// first, through held documents (tombstones too: a deleted document
    /// stays with its scope). An attachment is where its host is. The
    /// scopes a document is in: what a partial replica's write guard and
    /// the browser's access judgement read, and where "Put Back" puts a
    /// node no list names. Empty when `roots` is (a whole store) or none is
    /// reached. Bounded, so an unrepaired cycle cannot loop.
    pub fn roots_above(&self, roots: &[NodeId], id: NodeId) -> Vec<NodeId> {
        let mut reached = Vec::new();
        if roots.is_empty() {
            return reached;
        }
        let mut cur = id;
        for _ in 0..=self.ids().len() {
            if roots.contains(&cur) && !reached.contains(&cur) {
                reached.push(cur);
            }
            match self.entry(cur).and_then(|e| e.stored_parent().or(e.attached_to())) {
                Some(parent) if self.entry(parent).is_some() => cur = parent,
                _ => break,
            }
        }
        reached
    }

    /// Which scope each held document belongs to: the last (top-most) of
    /// `scope_roots` on its stored parent chain through held documents
    /// (tombstones included: a deleted document stays with its scope), and
    /// nothing when it reaches none. Bounded, so an unrepaired cycle cannot
    /// loop. The grouping [`Tree::repair_held`] repairs one tree at a time.
    pub fn scope_groups(&self, scope_roots: &[NodeId]) -> HashMap<NodeId, Vec<NodeId>> {
        scope_groups_in(&self.index, scope_roots)
    }

    /// Repair the documents held here (see [`Tree::repair`]): the whole tree
    /// when `scope_roots` is empty, and otherwise, on a partial replica, one
    /// scope at a time. `None` when nothing needed fixing.
    ///
    /// A partial replica's repair (docs/NODE_DOCUMENT_CONTRACT.md section 5)
    /// is an edit that travels to the owner and to every other member, so it
    /// must be one a device holding the whole store would make too; two
    /// devices that disagree about a fix undo each other's for ever. Three
    /// things keep it so, each scope being handed to `Tree::repair` as the
    /// honest tree it is (rooted at its scope root, holding exactly the
    /// documents that lead to it):
    ///
    /// - **A scope root is a root.** Its `parent_id` names a document this
    ///   replica never holds, which is no orphan here, and as the root of
    ///   its own tree it is never re-parented nor listed. A scope root held
    ///   under another (overlapping shares) is an ordinary node of that
    ///   one's tree.
    /// - **A document that leads to no scope root is left alone**: moved
    ///   out of the share by its owner, or not yet under it. A whole store
    ///   knows where it belongs; adopting it here would move it back.
    /// - **A scope whose lists name a document not held yet is not judged
    ///   yet.** The entry is a document on its way (created by someone
    ///   else a moment ago, or not in the published scope yet), and
    ///   removing it would delete a child from the owner's folder. The
    ///   scope is repaired once the document is here, or by any device
    ///   that holds the whole store.
    ///
    /// `Tree::repair` itself never reads "not held" as "missing" (since
    /// 2026-09-21: that was false of a whole store too, whenever a document
    /// was still on its way or its key was), so what the scope pass adds is
    /// the rooting, not the caution.
    pub fn repair_held(&mut self, scope_roots: &[NodeId], now: &str) -> Result<Option<TreeEdit>> {
        if scope_roots.is_empty() {
            return self.repair(now);
        }
        let groups = self.scope_groups(scope_roots);
        #[cfg(any(test, feature = "index-check"))]
        if self.all_resident() {
            self.check_scope_groups(scope_roots, &groups);
        }
        let mut tops: Vec<NodeId> = groups.keys().copied().filter(|top| !awaits_a_document(&self.index, &groups[top])).collect();
        tops.sort_by_key(|id| id.to_string());
        for top in groups.keys().filter(|top| !tops.contains(top)) {
            tracing::debug!("Scope {} lists a document not held yet; not repairing it now", top);
        }

        // Every scope's needs are asked before any scope is repaired: a
        // refusal after the first scope's repair would lose its edit.
        let mut needs = Vec::new();
        for &top in &tops {
            needs.extend(self.in_scope(top, &groups[&top], |scope| Ok(scope.repair_needs()))?);
        }
        self.need(needs)?;

        let mut edit = TreeEdit::default();
        for &top in &tops {
            if let Some(scope_edit) = self.in_scope(top, &groups[&top], |scope| scope.repair(now))? {
                edit.touched.extend(scope_edit.touched);
            }
        }
        Ok((!edit.is_empty()).then_some(edit))
    }

    /// Run `f` over a tree rooted at `top` holding `group`: the scope's
    /// documents (resident or at rest) move with their entries into a tree
    /// of the same history and back, so nothing is derived again and what
    /// `f` changed is stamped on this store's counter.
    fn in_scope<T>(&mut self, top: NodeId, group: &[NodeId], f: impl FnOnce(&mut Tree) -> Result<T>) -> Result<T> {
        let mut scope_tree = Tree::continuing(self, top);
        for id in group {
            if let Some((doc, entry)) = self.take_held(*id) {
                scope_tree.hold_taken(*id, doc, entry);
            }
        }
        let answer = f(&mut scope_tree);
        for id in group {
            if let Some((doc, entry)) = scope_tree.take_held(*id) {
                self.hold_taken(*id, doc, entry);
            }
        }
        self.catch_up(&scope_tree);
        answer
    }

    /// Panic unless the scope groups and each group's "awaited" judgement
    /// over the index equal those over the documents (the repair oracle of
    /// docs/STRUCTURE_INDEX_CONTRACT.md section 5, for a partial replica's
    /// grouping). A group's members are compared as sets: both sides list
    /// them in their map's order.
    #[cfg(any(test, feature = "index-check"))]
    pub(super) fn check_scope_groups(&self, scope_roots: &[NodeId], groups: &HashMap<NodeId, Vec<NodeId>>) {
        let documents = super::reads::Documents(&self.docs);
        let sorted = |groups: &HashMap<NodeId, Vec<NodeId>>| -> std::collections::BTreeMap<String, Vec<String>> {
            groups
                .iter()
                .map(|(top, members)| {
                    let mut members: Vec<String> = members.iter().map(NodeId::to_string).collect();
                    members.sort();
                    (top.to_string(), members)
                })
                .collect()
        };
        let from_documents = scope_groups_in(&documents, scope_roots);
        assert_eq!(sorted(groups), sorted(&from_documents), "scope groups over the index differ from those over the documents");
        for (top, group) in groups {
            assert_eq!(
                awaits_a_document(&self.index, group),
                awaits_a_document(&documents, group),
                "whether scope {top} awaits a document differs between the index and the documents"
            );
        }
    }
}

/// [`Tree::scope_groups`] over `reads`: per held document, the last
/// (top-most) of `scope_roots` on its stored parent chain through held
/// documents, tombstones included. Bounded, so an unrepaired cycle cannot
/// loop.
fn scope_groups_in<R: StructureReads>(reads: &R, scope_roots: &[NodeId]) -> HashMap<NodeId, Vec<NodeId>> {
    let roots: HashSet<NodeId> = scope_roots.iter().copied().collect();
    let ids = reads.held_ids();
    let bound = ids.len();
    let mut groups: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
    for &id in &ids {
        let mut cur = id;
        let mut top = None;
        for _ in 0..=bound {
            if roots.contains(&cur) {
                top = Some(cur);
            }
            match reads.stored_parent(cur) {
                Some(parent) if reads.is_held(parent) => cur = parent,
                _ => break,
            }
        }
        if let Some(top) = top {
            groups.entry(top).or_default().push(id);
        }
    }
    groups
}

/// Whether a node of `group` lists a document not held here, or held
/// without its `node` root: a scope that does is not repaired yet (see
/// [`Tree::repair_held`]). Only a node's list is repaired (a tombstone keeps
/// its own for an undelete), so only a node's list can ask for a removal.
fn awaits_a_document<R: StructureReads>(reads: &R, group: &[NodeId]) -> bool {
    group
        .iter()
        .filter(|&&id| reads.placement(id).is_some())
        .any(|&id| reads.raw_children(id).into_iter().flatten().any(|child| !reads.is_initialized(child)))
}
