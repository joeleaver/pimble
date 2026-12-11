use std::collections::HashSet;

use super::*;

#[test]
fn test_new_store_document() {
    let root_id = NodeId::new();
    let doc = StoreDocument::new("Test Store", root_id).unwrap();
    assert_eq!(doc.root_node_id().unwrap(), root_id);
    assert!(doc.has_node(root_id));

    let info = doc.get_node_info(root_id).unwrap();
    assert_eq!(info.title, "Test Store");
    assert_eq!(info.node_type, "folder");
    assert!(info.parent_id.is_none());
}

#[test]
fn test_add_and_get_node() {
    let root_id = NodeId::new();
    let mut doc = StoreDocument::new("Store", root_id).unwrap();

    let child_id = NodeId::new();
    doc.add_node(child_id, Some(root_id), "document", "My Doc").unwrap();

    assert!(doc.has_node(child_id));
    let info = doc.get_node_info(child_id).unwrap();
    assert_eq!(info.title, "My Doc");
    assert_eq!(info.node_type, "document");
    assert_eq!(info.parent_id, Some(root_id));

    let children = doc.get_children(root_id).unwrap();
    assert_eq!(children, vec![child_id]);
}

#[test]
fn test_remove_node() {
    let root_id = NodeId::new();
    let mut doc = StoreDocument::new("Store", root_id).unwrap();

    let child_id = NodeId::new();
    doc.add_node(child_id, Some(root_id), "document", "Doc").unwrap();
    doc.remove_node(child_id).unwrap();

    assert!(!doc.has_node(child_id));
    let children = doc.get_children(root_id).unwrap();
    assert!(children.is_empty());
}

#[test]
fn test_move_node() {
    let root_id = NodeId::new();
    let mut doc = StoreDocument::new("Store", root_id).unwrap();

    let folder_a = NodeId::new();
    let folder_b = NodeId::new();
    let child = NodeId::new();

    doc.add_node(folder_a, Some(root_id), "folder", "A").unwrap();
    doc.add_node(folder_b, Some(root_id), "folder", "B").unwrap();
    doc.add_node(child, Some(folder_a), "document", "Doc").unwrap();

    assert_eq!(doc.get_children(folder_a).unwrap(), vec![child]);
    assert!(doc.get_children(folder_b).unwrap().is_empty());

    doc.move_node(child, folder_b, None).unwrap();

    assert!(doc.get_children(folder_a).unwrap().is_empty());
    assert_eq!(doc.get_children(folder_b).unwrap(), vec![child]);

    let info = doc.get_node_info(child).unwrap();
    assert_eq!(info.parent_id, Some(folder_b));
}

#[test]
fn test_move_node_at_position() {
    let root_id = NodeId::new();
    let mut doc = StoreDocument::new("Store", root_id).unwrap();

    let child_a = NodeId::new();
    let child_b = NodeId::new();
    let child_c = NodeId::new();
    let folder = NodeId::new();

    doc.add_node(folder, Some(root_id), "folder", "Folder").unwrap();
    doc.add_node(child_a, Some(folder), "document", "A").unwrap();
    doc.add_node(child_b, Some(folder), "document", "B").unwrap();
    doc.add_node(child_c, Some(folder), "document", "C").unwrap();

    // Move C to position 0
    doc.move_node(child_c, folder, Some(0)).unwrap();
    let children = doc.get_children(folder).unwrap();
    assert_eq!(children, vec![child_c, child_a, child_b]);
}

#[test]
fn test_set_title() {
    let root_id = NodeId::new();
    let mut doc = StoreDocument::new("Store", root_id).unwrap();

    doc.set_title(root_id, "Renamed Store").unwrap();
    let info = doc.get_node_info(root_id).unwrap();
    assert_eq!(info.title, "Renamed Store");
}

#[test]
fn test_set_tags() {
    let root_id = NodeId::new();
    let mut doc = StoreDocument::new("Store", root_id).unwrap();

    let child = NodeId::new();
    doc.add_node(child, Some(root_id), "document", "Doc").unwrap();

    doc.set_tags(child, &["tag1".into(), "tag2".into()]).unwrap();
    let info = doc.get_node_info(child).unwrap();
    assert_eq!(info.tags, vec!["tag1", "tag2"]);
}

#[test]
fn test_set_custom() {
    let root_id = NodeId::new();
    let mut doc = StoreDocument::new("Store", root_id).unwrap();

    let child = NodeId::new();
    doc.add_node(child, Some(root_id), "document", "Doc").unwrap();

    let val = serde_json::json!(true);
    doc.set_custom(child, "explicit_title", &val).unwrap();
    let info = doc.get_node_info(child).unwrap();
    assert_eq!(info.custom.get("explicit_title"), Some(&val));
}

#[test]
fn test_save_load() {
    let root_id = NodeId::new();
    let mut doc = StoreDocument::new("Store", root_id).unwrap();

    let child = NodeId::new();
    doc.add_node(child, Some(root_id), "document", "Doc").unwrap();

    let bytes = doc.save();
    let loaded = StoreDocument::load(&bytes).unwrap();

    assert_eq!(loaded.root_node_id().unwrap(), root_id);
    assert!(loaded.has_node(child));
    let info = loaded.get_node_info(child).unwrap();
    assert_eq!(info.title, "Doc");
}

#[test]
fn test_list_node_ids() {
    let root_id = NodeId::new();
    let mut doc = StoreDocument::new("Store", root_id).unwrap();

    let child1 = NodeId::new();
    let child2 = NodeId::new();
    doc.add_node(child1, Some(root_id), "document", "A").unwrap();
    doc.add_node(child2, Some(root_id), "document", "B").unwrap();

    let ids = doc.list_node_ids().unwrap();
    assert_eq!(ids.len(), 3); // root + 2 children
    assert!(ids.contains(&root_id));
    assert!(ids.contains(&child1));
    assert!(ids.contains(&child2));
}

#[test]
fn test_validate_tree_clean() {
    let root_id = NodeId::new();
    let mut doc = StoreDocument::new("Store", root_id).unwrap();

    let child = NodeId::new();
    doc.add_node(child, Some(root_id), "document", "Doc").unwrap();

    let issues = doc.validate_tree().unwrap();
    assert!(issues.is_empty());
}

#[test]
fn round_trip_save_load() {
    let root_id = NodeId::new();
    let mut doc = StoreDocument::new("Store", root_id).unwrap();

    let child = NodeId::new();
    doc.add_node(child, Some(root_id), "document", "Doc").unwrap();
    doc.set_tags(child, &["a".to_string(), "b".to_string()]).unwrap();

    let bytes = doc.save();
    let loaded = StoreDocument::load(&bytes).unwrap();

    assert_eq!(loaded.root_node_id().unwrap(), root_id);
    assert_eq!(loaded.get_children(root_id).unwrap(), vec![child]);
    let info = loaded.get_node_info(child).unwrap();
    assert_eq!(info.title, "Doc");
    assert_eq!(info.tags, vec!["a", "b"]);
    assert_eq!(loaded.state_vector(), doc.state_vector());
}

#[test]
fn two_replicas_add_children_converge() {
    // `b` starts as an exact copy of `a` (same underlying object identities), then
    // each replica independently adds a *different* child under the shared root
    // before exchanging state-vector diffs — the scenario `diff_since`/
    // `apply_update` exist for.
    let root_id = NodeId::new();
    let a = StoreDocument::new("Store", root_id).unwrap();
    let mut b = StoreDocument::load(&a.save()).unwrap();
    let mut a = a;

    let child_a = NodeId::new();
    let child_b = NodeId::new();
    a.add_node(child_a, Some(root_id), "document", "A").unwrap();
    b.add_node(child_b, Some(root_id), "document", "B").unwrap();

    let a_sv = a.state_vector();
    let b_sv = b.state_vector();

    let diff_for_b = a.diff_since(&b_sv).unwrap();
    let diff_for_a = b.diff_since(&a_sv).unwrap();

    b.apply_update(&diff_for_b).unwrap();
    a.apply_update(&diff_for_a).unwrap();

    let a_children: std::collections::HashSet<_> = a.get_children(root_id).unwrap().into_iter().collect();
    let b_children: std::collections::HashSet<_> = b.get_children(root_id).unwrap().into_iter().collect();

    assert_eq!(a_children.len(), 2);
    assert!(a_children.contains(&child_a));
    assert!(a_children.contains(&child_b));
    assert_eq!(a_children, b_children);

    assert!(a.validate_tree().unwrap().is_empty());
    assert!(b.validate_tree().unwrap().is_empty());
}

#[test]
fn apply_update_returns_the_id_of_a_created_node() {
    let root_id = NodeId::new();
    let a = StoreDocument::new("Store", root_id).unwrap();
    let mut b = StoreDocument::load(&a.save()).unwrap();
    let mut a = a;

    let b_sv = b.state_vector();
    let new_id = NodeId::new();
    a.add_node(new_id, Some(root_id), "document", "New").unwrap();
    let diff = a.diff_since(&b_sv).unwrap();

    // The new node itself, plus the root whose children array gained an entry.
    let touched: HashSet<_> = b.apply_update(&diff).unwrap().touched.into_iter().collect();
    assert_eq!(touched, HashSet::from([new_id, root_id]));
}

#[test]
fn apply_update_returns_the_id_of_a_node_whose_title_changed() {
    let root_id = NodeId::new();
    let a = StoreDocument::new("Store", root_id).unwrap();
    let mut b = StoreDocument::load(&a.save()).unwrap();
    let mut a = a;

    let child = NodeId::new();
    a.add_node(child, Some(root_id), "document", "Doc").unwrap();
    b.apply_update(&a.diff_since(&b.state_vector()).unwrap()).unwrap();

    let b_sv = b.state_vector();
    a.set_title(child, "Renamed").unwrap();
    let diff = a.diff_since(&b_sv).unwrap();

    let touched = b.apply_update(&diff).unwrap().touched;
    assert_eq!(touched, vec![child]);
}

#[test]
fn apply_update_returns_ids_of_a_moved_node_and_both_parents() {
    let root_id = NodeId::new();
    let a = StoreDocument::new("Store", root_id).unwrap();
    let mut b = StoreDocument::load(&a.save()).unwrap();
    let mut a = a;

    let folder_a = NodeId::new();
    let folder_b = NodeId::new();
    let child = NodeId::new();
    a.add_node(folder_a, Some(root_id), "folder", "A").unwrap();
    a.add_node(folder_b, Some(root_id), "folder", "B").unwrap();
    a.add_node(child, Some(folder_a), "document", "Doc").unwrap();
    b.apply_update(&a.diff_since(&b.state_vector()).unwrap()).unwrap();

    let b_sv = b.state_vector();
    a.move_node(child, folder_b, None).unwrap();
    let diff = a.diff_since(&b_sv).unwrap();

    let touched: HashSet<_> = b.apply_update(&diff).unwrap().touched.into_iter().collect();
    // The moved node itself (new parent_id) plus both parents' children arrays.
    assert_eq!(touched, HashSet::from([child, folder_a, folder_b]));
}

#[test]
fn apply_update_returns_the_id_of_a_removed_node() {
    let root_id = NodeId::new();
    let a = StoreDocument::new("Store", root_id).unwrap();
    let mut b = StoreDocument::load(&a.save()).unwrap();
    let mut a = a;

    let child = NodeId::new();
    a.add_node(child, Some(root_id), "document", "Doc").unwrap();
    b.apply_update(&a.diff_since(&b.state_vector()).unwrap()).unwrap();

    let b_sv = b.state_vector();
    a.remove_node(child).unwrap();
    let diff = a.diff_since(&b_sv).unwrap();

    let touched: HashSet<_> = b.apply_update(&diff).unwrap().touched.into_iter().collect();
    assert!(touched.contains(&child), "expected the removed node's id in {:?}", touched);
    assert!(!b.has_node(child));
}

// ── `diff_if_peer_lacks_it` (decision 7) ────────────────────────────

#[test]
fn diff_if_peer_lacks_it_is_none_once_both_sides_have_exchanged() {
    let root = NodeId::new();
    let mut local = StoreDocument::new("Store", root).unwrap();
    let child = NodeId::new();
    local.add_node(child, Some(root), "document", "Doc").unwrap();
    let remote = StoreDocument::load(&local.save()).unwrap(); // already has everything

    let remote_sv = remote.state_vector();
    let local_sv = local.state_vector();
    let remote_diff = remote.diff_since(&local_sv).unwrap();

    let push = local.diff_if_peer_lacks_it(&remote_sv, &remote_diff).unwrap();
    assert!(push.is_none(), "expected nothing to push, got {:?}", push);
}

#[test]
fn diff_if_peer_lacks_it_is_some_when_a_struct_is_missing() {
    let root = NodeId::new();
    let local = StoreDocument::new("Store", root).unwrap();
    let remote = StoreDocument::load(&[]).unwrap(); // an uninitialized replica

    let remote_sv = remote.state_vector();
    let remote_diff = remote.diff_since(&remote_sv).unwrap();

    let push = local.diff_if_peer_lacks_it(&remote_sv, &remote_diff).unwrap();
    assert!(push.is_some(), "expected local's whole tree to be pushed to the empty remote");
}

#[test]
fn diff_if_peer_lacks_it_is_some_when_a_deletion_is_missing() {
    let root = NodeId::new();
    let mut local = StoreDocument::new("Store", root).unwrap();
    let child = NodeId::new();
    local.add_node(child, Some(root), "document", "Doc").unwrap();
    let mut remote = StoreDocument::load(&local.save()).unwrap();

    // remote deletes a node local still has.
    remote.remove_node(child).unwrap();

    let local_sv = local.state_vector();
    let local_diff = local.diff_since(&local_sv).unwrap(); // local's self-diff: no new structs

    let push = remote.diff_if_peer_lacks_it(&local_sv, &local_diff).unwrap();
    assert!(push.is_some(), "expected remote's deletion to be pushed back to local");
}

// ── `repair`/`validate_tree` (decision 9) ───────────────────────────

#[test]
fn repair_fixes_a_self_referential_parent() {
    let root = NodeId::new();
    let mut doc = StoreDocument::new("Store", root).unwrap();
    let child = NodeId::new();
    doc.add_node(child, Some(root), "document", "Doc").unwrap();
    doc.set_parent_id(child, Some(child)).unwrap();

    let issues = doc.validate_tree().unwrap();
    assert!(
        issues.iter().any(|i| matches!(i, TreeIssue::OrphanNode { node_id, missing_parent } if *node_id == child && *missing_parent == child)),
        "expected an OrphanNode issue for the self-reference, got {:?}", issues
    );

    let repair = doc.repair().unwrap().expect("a self-referential parent needs a repair");
    assert!(repair.touched.contains(&child));
    assert!(doc.validate_tree().unwrap().is_empty());
    assert!(doc.repair().unwrap().is_none(), "repair should be idempotent");

    assert_eq!(doc.get_node_info(child).unwrap().parent_id, Some(root));
    assert_eq!(doc.get_children(root).unwrap(), vec![child]);
}

#[test]
fn repair_fixes_a_dangling_parent_reference() {
    let root = NodeId::new();
    let mut doc = StoreDocument::new("Store", root).unwrap();
    let child = NodeId::new();
    doc.add_node(child, Some(root), "document", "Doc").unwrap();
    doc.set_parent_id(child, Some(NodeId::new())).unwrap(); // names no node in the document

    assert!(doc.validate_tree().unwrap().iter().any(|i| matches!(i, TreeIssue::OrphanNode { .. })));

    doc.repair().unwrap().expect("a dangling parent needs a repair");
    assert!(doc.validate_tree().unwrap().is_empty());
    assert_eq!(doc.get_node_info(child).unwrap().parent_id, Some(root));
    assert_eq!(doc.get_children(root).unwrap(), vec![child]);
}

#[test]
fn repair_fixes_a_detached_node() {
    let root = NodeId::new();
    let mut doc = StoreDocument::new("Store", root).unwrap();
    let stray = NodeId::new();
    // No parent given at all: not in any list, no `parent_id` field.
    doc.add_node(stray, None, "document", "Stray").unwrap();

    let issues = doc.validate_tree().unwrap();
    assert!(issues.iter().any(|i| matches!(i, TreeIssue::DetachedNode { node_id } if *node_id == stray)));

    doc.repair().unwrap().expect("a detached node needs a repair");
    assert!(doc.validate_tree().unwrap().is_empty());
    assert_eq!(doc.get_node_info(stray).unwrap().parent_id, Some(root));
    assert_eq!(doc.get_children(root).unwrap(), vec![stray]);
}

#[test]
fn repair_fixes_a_duplicate_within_one_list() {
    let root = NodeId::new();
    let mut doc = StoreDocument::new("Store", root).unwrap();
    let child = NodeId::new();
    doc.add_node(child, Some(root), "document", "Doc").unwrap();
    doc.append_child(root, child).unwrap(); // now listed twice under root

    assert!(
        doc.validate_tree().unwrap().iter().any(|i| matches!(i, TreeIssue::DuplicateInList { .. }))
    );

    doc.repair().unwrap().expect("a duplicate entry needs a repair");
    assert!(doc.validate_tree().unwrap().is_empty());
    assert_eq!(doc.get_children(root).unwrap(), vec![child]);
}

#[test]
fn repair_fixes_a_child_in_the_wrong_list() {
    let root = NodeId::new();
    let mut doc = StoreDocument::new("Store", root).unwrap();
    let folder_a = NodeId::new();
    let folder_b = NodeId::new();
    let child = NodeId::new();
    doc.add_node(folder_a, Some(root), "folder", "A").unwrap();
    doc.add_node(folder_b, Some(root), "folder", "B").unwrap();
    doc.add_node(child, Some(folder_a), "document", "Doc").unwrap();
    doc.append_child(folder_b, child).unwrap(); // wrongly also listed under B

    assert!(doc.validate_tree().unwrap().iter().any(|i| matches!(i, TreeIssue::WrongList { .. })));

    doc.repair().unwrap().expect("a wrong-list entry needs a repair");
    assert!(doc.validate_tree().unwrap().is_empty());
    assert_eq!(doc.get_children(folder_a).unwrap(), vec![child]);
    assert!(doc.get_children(folder_b).unwrap().is_empty());
}

#[test]
fn repair_fixes_the_root_appearing_in_a_list() {
    let root = NodeId::new();
    let mut doc = StoreDocument::new("Store", root).unwrap();
    let folder = NodeId::new();
    doc.add_node(folder, Some(root), "folder", "Folder").unwrap();
    doc.append_child(folder, root).unwrap();

    assert!(doc.validate_tree().unwrap().iter().any(|i| matches!(i, TreeIssue::RootInList { .. })));

    doc.repair().unwrap().expect("root-in-list needs a repair");
    assert!(doc.validate_tree().unwrap().is_empty());
    assert!(doc.get_children(folder).unwrap().is_empty());
}

#[test]
fn repair_fixes_a_two_node_cycle() {
    let root = NodeId::new();
    let mut doc = StoreDocument::new("Store", root).unwrap();
    let folder_a = NodeId::new();
    let folder_b = NodeId::new();
    doc.add_node(folder_a, Some(root), "folder", "A").unwrap();
    doc.add_node(folder_b, Some(root), "folder", "B").unwrap();

    doc.set_parent_id(folder_a, Some(folder_b)).unwrap();
    doc.set_parent_id(folder_b, Some(folder_a)).unwrap();

    let issues = doc.validate_tree().unwrap();
    assert!(
        issues.iter().any(|i| matches!(i, TreeIssue::Cycle { .. })),
        "expected a Cycle issue, got {:?}", issues
    );

    let repair = doc.repair().unwrap().expect("a cycle needs a repair");
    assert!(!repair.touched.is_empty());
    assert!(doc.validate_tree().unwrap().is_empty());
    assert!(doc.repair().unwrap().is_none(), "repair should be idempotent");

    let (top, bottom) = if doc.get_node_info(folder_a).unwrap().parent_id == Some(root) {
        (folder_a, folder_b)
    } else {
        (folder_b, folder_a)
    };
    assert_eq!(doc.get_node_info(top).unwrap().parent_id, Some(root));
    assert_eq!(doc.get_node_info(bottom).unwrap().parent_id, Some(top));
    assert_eq!(doc.get_children(root).unwrap(), vec![top]);
    assert_eq!(doc.get_children(top).unwrap(), vec![bottom]);
    assert!(doc.get_children(bottom).unwrap().is_empty());
}

#[test]
fn repair_is_a_no_op_on_a_well_formed_tree() {
    let root = NodeId::new();
    let mut doc = StoreDocument::new("Store", root).unwrap();
    let child = NodeId::new();
    doc.add_node(child, Some(root), "document", "Doc").unwrap();

    assert!(doc.repair().unwrap().is_none());
}

// ── Concurrency scenarios (decision 9): two replicas exchanging updates
// converge on the same well-formed tree within two rounds of
// exchange-and-repair. ─────────────────────────────────────────────

/// Exchange every diff both ways (both replicas must already share a common base,
/// e.g. one loaded from the other's `save()`, before diverging).
fn sync(a: &mut StoreDocument, b: &mut StoreDocument) {
    let a_sv = a.state_vector();
    let b_sv = b.state_vector();
    let to_b = a.diff_since(&b_sv).unwrap();
    let to_a = b.diff_since(&a_sv).unwrap();
    b.apply_update(&to_b).unwrap();
    a.apply_update(&to_a).unwrap();
}

/// One round as the server actually performs it: exchange, then each side repairs
/// its own (now-merged) state, and the repair's own update — like any other
/// structural change with `source_client_id: None` — is forwarded to the other side
/// too.
fn sync_and_repair_round(a: &mut StoreDocument, b: &mut StoreDocument) {
    sync(a, b);
    let repair_a = a.repair().unwrap();
    let repair_b = b.repair().unwrap();
    if let Some(r) = &repair_a {
        b.apply_update(&r.update).unwrap();
    }
    if let Some(r) = &repair_b {
        a.apply_update(&r.update).unwrap();
    }
}

/// Both replicas are well formed, `repair` finds nothing left to do on either, and
/// every node has the same parent and the same ordered children on both sides.
fn assert_converged(a: &mut StoreDocument, b: &mut StoreDocument, root: NodeId) {
    let a_issues = a.validate_tree().unwrap();
    assert!(a_issues.is_empty(), "a not well formed: {:?}", a_issues);
    let b_issues = b.validate_tree().unwrap();
    assert!(b_issues.is_empty(), "b not well formed: {:?}", b_issues);
    assert!(a.repair().unwrap().is_none(), "a should have nothing left to repair");
    assert!(b.repair().unwrap().is_none(), "b should have nothing left to repair");

    let mut stack = vec![root];
    let mut seen = HashSet::new();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        assert_eq!(
            a.get_node_info(id).unwrap().parent_id,
            b.get_node_info(id).unwrap().parent_id,
            "node {} parent differs between replicas", id
        );
        let a_children = a.get_children(id).unwrap();
        let b_children = b.get_children(id).unwrap();
        assert_eq!(a_children, b_children, "node {} children differ between replicas", id);
        stack.extend(a_children);
    }
}

#[test]
fn concurrent_moves_of_one_node_to_two_parents_converge() {
    let root = NodeId::new();
    let mut a = StoreDocument::new("Store", root).unwrap();
    let folder_a = NodeId::new();
    let folder_b = NodeId::new();
    let child = NodeId::new();
    a.add_node(folder_a, Some(root), "folder", "A").unwrap();
    a.add_node(folder_b, Some(root), "folder", "B").unwrap();
    a.add_node(child, Some(folder_a), "document", "Doc").unwrap();
    let mut b = StoreDocument::load(&a.save()).unwrap();

    // Diverge: each replica moves the same node to a different destination without
    // having seen the other's move.
    a.move_node(child, folder_b, None).unwrap();
    b.move_node(child, root, None).unwrap();

    sync_and_repair_round(&mut a, &mut b);
    sync_and_repair_round(&mut a, &mut b);

    assert_converged(&mut a, &mut b, root);
    // The node landed under exactly one of the two contended destinations.
    let winner = a.get_node_info(child).unwrap().parent_id.unwrap();
    assert!(winner == folder_b || winner == root, "unexpected winner {}", winner);
    let winner_children = a.get_children(winner).unwrap();
    assert_eq!(
        winner_children.iter().filter(|&&id| id == child).count(), 1,
        "expected child exactly once under its winning parent, got {:?}", winner_children
    );
    assert!(a.get_children(folder_a).unwrap().is_empty(), "child must be gone from its original parent");
}

#[test]
fn concurrent_moves_of_a_under_b_and_b_under_a_converge() {
    let root = NodeId::new();
    let mut a = StoreDocument::new("Store", root).unwrap();
    let folder_a = NodeId::new();
    let folder_b = NodeId::new();
    a.add_node(folder_a, Some(root), "folder", "A").unwrap();
    a.add_node(folder_b, Some(root), "folder", "B").unwrap();
    let mut b = StoreDocument::load(&a.save()).unwrap();

    // Diverge: each replica moves the other folder underneath the first, forming a
    // 2-cycle once merged.
    a.move_node(folder_b, folder_a, None).unwrap();
    b.move_node(folder_a, folder_b, None).unwrap();

    sync_and_repair_round(&mut a, &mut b);
    sync_and_repair_round(&mut a, &mut b);

    assert_converged(&mut a, &mut b, root);
    // Exactly one of the two now sits directly under the root.
    let a_parent = a.get_node_info(folder_a).unwrap().parent_id;
    let b_parent = a.get_node_info(folder_b).unwrap().parent_id;
    assert!(
        (a_parent == Some(root)) ^ (b_parent == Some(root)),
        "expected exactly one of the cycle's members under the root, got {:?}/{:?}", a_parent, b_parent
    );
}

#[test]
fn deleting_a_folder_while_the_other_side_adds_a_child_to_it_converges() {
    let root = NodeId::new();
    let mut a = StoreDocument::new("Store", root).unwrap();
    let folder = NodeId::new();
    a.add_node(folder, Some(root), "folder", "Folder").unwrap();
    let mut b = StoreDocument::load(&a.save()).unwrap();

    // Diverge: a deletes the folder; b, unaware, adds a child to it.
    a.remove_node(folder).unwrap();
    let new_child = NodeId::new();
    b.add_node(new_child, Some(folder), "document", "New").unwrap();

    sync_and_repair_round(&mut a, &mut b);
    sync_and_repair_round(&mut a, &mut b);

    assert_converged(&mut a, &mut b, root);
    // The folder is gone; its would-be child survives, reparented to the root
    // rather than lost (decision 10).
    assert!(!a.has_node(folder));
    assert_eq!(a.get_node_info(new_child).unwrap().parent_id, Some(root));
    assert!(a.get_children(root).unwrap().contains(&new_child));
}

#[test]
fn deleting_a_node_while_the_other_side_moves_it_converges() {
    let root = NodeId::new();
    let mut a = StoreDocument::new("Store", root).unwrap();
    let folder_a = NodeId::new();
    let folder_b = NodeId::new();
    let child = NodeId::new();
    a.add_node(folder_a, Some(root), "folder", "A").unwrap();
    a.add_node(folder_b, Some(root), "folder", "B").unwrap();
    a.add_node(child, Some(folder_a), "document", "Doc").unwrap();
    let mut b = StoreDocument::load(&a.save()).unwrap();

    // Diverge: a deletes the child; b, unaware, moves it elsewhere.
    a.remove_node(child).unwrap();
    b.move_node(child, folder_b, None).unwrap();

    sync_and_repair_round(&mut a, &mut b);
    sync_and_repair_round(&mut a, &mut b);

    assert_converged(&mut a, &mut b, root);
    // The delete wins: the node is gone from both replicas, and the list entry the
    // move left behind was cleaned up rather than left dangling.
    assert!(!a.has_node(child));
    assert!(!a.get_children(folder_b).unwrap().contains(&child));
}
