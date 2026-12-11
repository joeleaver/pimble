//! The tree's shape checked and made well formed again: `validate_tree`, `repair`
//! and the one `analyze` pass both read.

use std::collections::{HashMap, HashSet};

use pimble_core::NodeId;
use yrs::updates::encoder::Encode;
use yrs::{Array, Map, ReadTxn, Transact};

use super::{StoreDocument, TreeAnalysis, TreeIssue, TreeRepair, Touched};
use crate::error::Result;

impl StoreDocument {
    /// Validate the tree structure and return any issues found. Empty exactly when
    /// `StoreDocument::repair` would return `None` (docs/history/HARDENING_CONTRACT.md
    /// decision 9): both are computed from the same `analyze` pass.
    pub fn validate_tree(&self) -> Result<Vec<TreeIssue>> {
        Ok(self.analyze()?.issues)
    }

    /// Make the tree well formed again after concurrent edits merged into a
    /// shape no single replica produced (a child in two parents' lists, a
    /// cycle, an orphan). Deterministic in the merged state, so replicas
    /// that repair the state make the same changes. `None` when the
    /// tree is already well formed (docs/history/HARDENING_CONTRACT.md decision 9).
    ///
    /// Never touches `created_at`/`modified_at` on any node -- only `parent_id` and
    /// children arrays, exactly the fields `analyze` found wrong.
    pub fn repair(&mut self) -> Result<Option<TreeRepair>> {
        let analysis = self.analyze()?;
        if analysis.parent_rewrites.is_empty() && analysis.list_rewrites.is_empty() {
            return Ok(None);
        }

        let before_sv = self.doc.transact().state_vector();

        // Same touched-node tracking as `apply_update`, so a repair's `TreeRepair` is
        // consumed by callers (broadcast, re-index) exactly like a merged update's.
        let touched = Touched::observe(&self.nodes);

        {
            let mut txn = self.doc.transact_mut();
            for (id, new_parent) in &analysis.parent_rewrites {
                let node_map = self.node_map(&txn, *id)?;
                node_map.insert(&mut txn, "parent_id", new_parent.to_string());
            }
            for (owner, remove_indices, appends) in &analysis.list_rewrites {
                let children = self.children_array(&txn, *owner)?;
                // Descending order (guaranteed by `analyze`): removing the highest
                // index first never shifts the position of one still to be removed.
                for &idx in remove_indices {
                    children.remove(&mut txn, idx as u32);
                }
                for child_id in appends {
                    children.push_back(&mut txn, child_id.to_string());
                }
            }
        }

        let touched_ids = touched.ids();
        if touched_ids.is_empty() {
            // Every rewrite matched what was already there byte-for-byte (shouldn't
            // happen given the emptiness check above, but no observed change means
            // nothing to report or broadcast).
            return Ok(None);
        }

        let update = self.diff_since(&before_sv.encode_v1())?;
        Ok(Some(TreeRepair { update, touched: touched_ids }))
    }

    /// Read-only pass computing effective parents (after cycle resolution), every
    /// `TreeIssue` they and the children lists reveal, and exactly the writes
    /// `repair` would make to fix them (docs/history/HARDENING_CONTRACT.md decision 9). An
    /// uninitialized document -- a freshly created replica before its first reconcile
    /// has no root yet -- analyzes as empty rather than erroring.
    fn analyze(&self) -> Result<TreeAnalysis> {
        let empty = || TreeAnalysis { issues: Vec::new(), parent_rewrites: Vec::new(), list_rewrites: Vec::new() };
        let Ok(root) = self.root_node_id() else {
            return Ok(empty());
        };

        let txn = self.doc.transact();
        let node_ids = self.list_node_ids()?;
        if node_ids.is_empty() {
            return Ok(empty());
        }
        let node_set: HashSet<NodeId> = node_ids.iter().copied().collect();

        let mut issues = Vec::new();
        let mut raw_parent: HashMap<NodeId, Option<NodeId>> = HashMap::new();
        let mut effective_parent: HashMap<NodeId, NodeId> = HashMap::new();

        // Step 1: effective parent for every node but the root.
        for &id in &node_ids {
            if id == root {
                continue;
            }
            let p = self.parent_id_of(&txn, id)?;
            raw_parent.insert(id, p);
            let e = match p {
                None => {
                    issues.push(TreeIssue::DetachedNode { node_id: id });
                    root
                }
                Some(p) if p == id || !node_set.contains(&p) => {
                    issues.push(TreeIssue::OrphanNode { node_id: id, missing_parent: p });
                    root
                }
                Some(p) => p,
            };
            effective_parent.insert(id, e);
        }

        // Step 2: break every cycle in the effective-parent functional graph by
        // redirecting the smallest-id member (string order) of each to the root.
        let bound = node_ids.len();
        let mut visited: HashSet<NodeId> = HashSet::new();
        for &start in &node_ids {
            if start == root || visited.contains(&start) {
                continue;
            }
            let mut cur = start;
            let mut reaches_root = false;
            for _ in 0..=bound {
                if cur == root {
                    reaches_root = true;
                    break;
                }
                cur = effective_parent[&cur];
            }
            if reaches_root {
                continue;
            }

            // `start`'s chain loops without reaching the root. Walk it again,
            // recording the path, to find exactly the cycle's members (a walk from a
            // node outside the cycle first crosses a non-cyclic "tail" that needs no
            // change of its own once the cycle it feeds is broken).
            let mut path = Vec::new();
            let mut index_of: HashMap<NodeId, usize> = HashMap::new();
            let mut cur = start;
            loop {
                if let Some(&i) = index_of.get(&cur) {
                    let cycle_members: Vec<NodeId> = path[i..].to_vec();
                    let smallest = cycle_members
                        .iter()
                        .min_by_key(|id| id.to_string())
                        .copied()
                        .expect("a cycle has at least one member");
                    effective_parent.insert(smallest, root);
                    issues.push(TreeIssue::Cycle { node_ids: cycle_members });
                    break;
                }
                index_of.insert(cur, path.len());
                path.push(cur);
                visited.insert(cur);
                cur = effective_parent[&cur];
            }
        }

        // Step 3: parent_id rewrites -- anywhere the stored value differs from the
        // (possibly cycle-corrected) effective parent.
        let mut parent_rewrites = Vec::new();
        for &id in &node_ids {
            if id == root {
                continue;
            }
            let e = effective_parent[&id];
            if raw_parent[&id] != Some(e) {
                parent_rewrites.push((id, e));
            }
        }

        // Steps 4-5: targeted surgery on every children list from the (now well formed)
        // effective-parent map: remove exactly the entries that don't belong, append
        // exactly the children left with no remaining entry anywhere. Every entry not
        // named by a removal is left completely alone — a wholesale clear-and-rebuild
        // would recreate even the already-correct entries as brand new CRDT items,
        // which is harmless on one replica alone but never converges once two replicas
        // both repair the same state and exchange the result: each would fabricate its
        // own fresh copy of every "kept" entry, and those copies would never be
        // recognized as the same entry.
        //
        // Kept as `Option<NodeId>` (not `filter_map`-ed away) so index `i` here always
        // means index `i` in the live array — an unparseable entry (never written by
        // this crate, but not a shape repair should tolerate either) is simply queued
        // for removal like any other invalid one.
        let mut raw_lists: HashMap<NodeId, Vec<Option<NodeId>>> = HashMap::new();
        for &id in &node_ids {
            let strs = self.raw_children_strings(&txn, id)?;
            raw_lists.insert(id, strs.iter().map(|s| NodeId::parse(s).ok()).collect());
        }

        let mut remove_indices: HashMap<NodeId, Vec<usize>> = HashMap::new();
        let mut placed: HashSet<NodeId> = HashSet::new();

        for &owner in &node_ids {
            let mut seen: HashSet<NodeId> = HashSet::new();
            for (idx, entry) in raw_lists[&owner].iter().enumerate() {
                let Some(child_id) = *entry else {
                    remove_indices.entry(owner).or_default().push(idx);
                    continue;
                };
                if child_id == root {
                    issues.push(TreeIssue::RootInList { parent_id: owner });
                    remove_indices.entry(owner).or_default().push(idx);
                    continue;
                }
                if !node_set.contains(&child_id) {
                    issues.push(TreeIssue::MissingChild { parent_id: owner, child_id });
                    remove_indices.entry(owner).or_default().push(idx);
                    continue;
                }
                if !seen.insert(child_id) {
                    issues.push(TreeIssue::DuplicateInList { parent_id: owner, child_id });
                    remove_indices.entry(owner).or_default().push(idx);
                    continue;
                }
                let e = effective_parent[&child_id];
                if e != owner {
                    issues.push(TreeIssue::WrongList { parent_id: owner, child_id, effective_parent: e });
                    remove_indices.entry(owner).or_default().push(idx);
                    continue;
                }
                placed.insert(child_id);
            }
        }

        let mut appends: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
        let mut missing: Vec<NodeId> = node_ids
            .iter()
            .copied()
            .filter(|&id| id != root && !placed.contains(&id))
            .collect();
        missing.sort_by_key(|id| id.to_string());
        for child_id in missing {
            let owner = effective_parent[&child_id];
            issues.push(TreeIssue::MissingFromList { parent_id: owner, child_id });
            appends.entry(owner).or_default().push(child_id);
        }

        let mut list_rewrites = Vec::new();
        for &owner in &node_ids {
            let mut removals = remove_indices.remove(&owner).unwrap_or_default();
            let owner_appends = appends.remove(&owner).unwrap_or_default();
            if removals.is_empty() && owner_appends.is_empty() {
                continue;
            }
            // Descending order: `repair` removes the highest index first so an
            // earlier removal never shifts the position of one still to come.
            removals.sort_unstable_by(|a, b| b.cmp(a));
            list_rewrites.push((owner, removals, owner_appends));
        }

        Ok(TreeAnalysis { issues, parent_rewrites, list_rewrites })
    }
}
