use super::*;

use std::collections::HashMap;

use yrs::{Array, Map, Transact};

use crate::node_doc::NodeDoc;

const T: &str = "2026-11-02T00:00:00Z";

fn tree() -> (Tree, NodeId) {
    let root = NodeId::new();
    (Tree::new(root, "Store", T).unwrap(), root)
}

fn add(tree: &mut Tree, parent: NodeId, title: &str) -> NodeId {
    let id = NodeId::new();
    tree.add_node(id, Some(parent), Place::Last, pimble_core::node_types::FOLDER, title, T).unwrap();
    id
}

const T1: &str = "2026-11-02T00:00:01Z";

fn replica_of(tree: &Tree) -> Tree {
    let docs = tree.ids().into_iter().map(|id| (id, NodeDoc::load(&tree.resident(id).unwrap().save()).unwrap())).collect();
    Tree::from_docs(tree.root(), docs)
}

/// The entries `id` has in `before` and `after`: what a merge's
/// notification is derived from.
fn entries(before: &Tree, after: &Tree, id: NodeId) -> (Option<Entry>, Option<Entry>) {
    (before.entry(id).cloned(), after.entry(id).cloned())
}

fn structural() -> NodeUpdateEffect {
    NodeUpdateEffect { changed: true, stored: true, structure: true, content: false, data: false }
}

#[test]
fn derive_changes_from_entries_names_each_kind() {
    let (mut tree, root) = tree();
    let (p, q) = (add(&mut tree, root, "P"), add(&mut tree, root, "Q"));
    let x = NodeId::new();

    // Created: the node is new, the parent's list changed.
    let before = replica_of(&tree);
    tree.add_node(x, Some(p), Place::Last, "document", "X", T).unwrap();
    let (b, a) = entries(&before, &tree, x);
    assert_eq!(derive_changes(x, root, b.as_ref(), a.as_ref(), structural()), vec![NodeChange::NodeCreated { node_id: x, parent_id: p }]);
    let (b, a) = entries(&before, &tree, p);
    assert_eq!(derive_changes(p, root, b.as_ref(), a.as_ref(), structural()), vec![NodeChange::TreeStructure { node_ids: vec![p] }]);

    // Moved.
    let before = replica_of(&tree);
    tree.move_node(x, q, Place::Last, T1).unwrap();
    let (b, a) = entries(&before, &tree, x);
    assert_eq!(
        derive_changes(x, root, b.as_ref(), a.as_ref(), structural()),
        vec![NodeChange::NodeMoved { node_id: x, old_parent_id: p, new_parent_id: q }]
    );

    // Renamed.
    let before = replica_of(&tree);
    tree.set_title(x, "Y", T1).unwrap();
    let (b, a) = entries(&before, &tree, x);
    assert_eq!(derive_changes(x, root, b.as_ref(), a.as_ref(), structural()), vec![NodeChange::MetadataUpdated { node_id: x }]);

    // Content, on top of nothing structural.
    let content = NodeUpdateEffect { changed: true, stored: true, structure: false, content: true, data: false };
    let (b, a) = entries(&tree, &tree, x);
    assert_eq!(derive_changes(x, root, b.as_ref(), a.as_ref(), content), vec![NodeChange::ContentUpdated { node_id: x }]);

    // Deleted, and back.
    let before = replica_of(&tree);
    tree.remove_node(x, T1).unwrap();
    let (b, a) = entries(&before, &tree, x);
    assert_eq!(derive_changes(x, root, b.as_ref(), a.as_ref(), structural()), vec![NodeChange::NodeDeleted { node_id: x, parent_id: q }]);
    let before = replica_of(&tree);
    tree.undelete_node(x, T1).unwrap();
    let (b, a) = entries(&before, &tree, x);
    assert_eq!(derive_changes(x, root, b.as_ref(), a.as_ref(), structural()), vec![NodeChange::NodeCreated { node_id: x, parent_id: q }]);

    // A tombstone arriving whole on a replica that never had the node.
    let mut fresh = Tree::from_docs(root, HashMap::new());
    tree.remove_node(x, T1).unwrap();
    fresh.apply_update(x, &tree.resident(x).unwrap().save()).unwrap();
    let a = fresh.entry(x).cloned();
    assert_eq!(derive_changes(x, root, None, a.as_ref(), structural()), vec![NodeChange::NodeDeleted { node_id: x, parent_id: q }]);

    // The root arriving on an empty replica: no parent to name.
    fresh.apply_update(root, &tree.resident(root).unwrap().save()).unwrap();
    let a = fresh.entry(root).cloned();
    assert_eq!(derive_changes(root, root, None, a.as_ref(), structural()), vec![NodeChange::TreeStructure { node_ids: vec![root] }]);

    // A structural change that reads the same still earns bytes to forward.
    let (b, a) = entries(&tree, &tree, root);
    assert!(matches!(derive_changes(root, root, b.as_ref(), a.as_ref(), structural())[..], [NodeChange::TreeStructure { .. }]));
}

/// Merge into `tree` one update of `id`'s document that makes `structural`
/// change and types `#idea` in the text, and answer what `derive_changes`
/// derives from it.
fn one_update_with_a_hashtag(tree: &mut Tree, root: NodeId, id: NodeId, structural: impl FnOnce(&NodeDoc)) -> Vec<NodeChange> {
    let mut copy = NodeDoc::load(&tree.resident(id).unwrap().save()).unwrap();
    let since = copy.state_vector();
    structural(&copy);
    copy.replace_plain_text("an #idea").unwrap();
    let update = copy.diff_since(&since).unwrap();
    let before = tree.entry(id).cloned();
    let effect = tree.apply_update(id, &update).unwrap();
    assert!(effect.structure && effect.content, "one update, both roots: {effect:?}");
    let after = tree.entry(id).cloned();
    assert_eq!(after.as_ref().unwrap().fields.as_ref().unwrap().text_tags, vec!["idea".to_string()]);
    derive_changes(id, root, before.as_ref(), after.as_ref(), effect)
}

#[test]
fn derive_changes_ignores_text_tags() {
    let (mut tree, root) = tree();
    let p = add(&mut tree, root, "P");
    let q = add(&mut tree, root, "Q");

    // A child added to the list and a hashtag typed, in one update.
    let kinds = one_update_with_a_hashtag(&mut tree, root, p, |doc| {
        let children = doc.ydoc().get_or_insert_array("children");
        let mut txn = doc.ydoc().transact_mut();
        children.push_back(&mut txn, NodeId::new().to_string());
    });
    assert_eq!(kinds, vec![NodeChange::TreeStructure { node_ids: vec![p] }, NodeChange::ContentUpdated { node_id: p }]);

    // A structural value written again as it was, and a hashtag typed.
    let kinds = one_update_with_a_hashtag(&mut tree, root, q, |doc| {
        let node = doc.ydoc().get_or_insert_map("node");
        let mut txn = doc.ydoc().transact_mut();
        node.insert(&mut txn, "title", "Q");
    });
    assert_eq!(kinds, vec![NodeChange::TreeStructure { node_ids: vec![q] }, NodeChange::ContentUpdated { node_id: q }]);
}

#[test]
fn a_move_is_checked_before_anything_is_touched() {
    let (mut tree, root) = tree();
    let a = add(&mut tree, root, "a");
    let b = add(&mut tree, a, "b");
    assert_eq!(tree.check_move(root, a), Err(MoveRefused::Root));
    assert_eq!(tree.check_move(a, a), Err(MoveRefused::IntoItself));
    assert_eq!(tree.check_move(a, b), Err(MoveRefused::IntoDescendant));
    let gone = NodeId::new();
    assert_eq!(tree.check_move(gone, a), Err(MoveRefused::NotFound(gone)));
    assert_eq!(tree.check_move(b, root), Ok(()));
}

#[test]
fn several_nodes_move_once_each_the_last_first_unless_at_the_end() {
    let (a, b, c) = (NodeId::new(), NodeId::new(), NodeId::new());
    assert_eq!(move_order(&[a, b, a, c], Place::Last), (vec![a, b, c], vec![a, b, c]));
    assert_eq!(move_order(&[a, b, a, c], Place::First), (vec![a, b, c], vec![c, b, a]));
}

#[test]
fn a_link_walk_follows_became_and_gives_up_on_a_loop() {
    let (s, x, y) = (StoreId::new(), NodeId::new(), NodeId::new());
    let mut walk = LinkWalk::new(s, x);
    assert_eq!(walk.next(), Some((s, x)));
    assert_eq!(walk.took(LinkHop::Became((s, y))), None);
    assert_eq!(walk.next(), Some((s, y)));
    assert_eq!(walk.took(LinkHop::Became((s, x))), None);
    assert_eq!(walk.next(), None, "back where it started");
    assert_eq!(walk.nowhere(), LinkResolution::Missing);
}

#[test]
fn the_documents_root_is_the_one_node_with_no_parent() {
    let (tree, root) = tree();
    assert_eq!(tree.document_root(root), Some(root));
    assert_eq!(tree.document_root(NodeId::new()), Some(root), "a placeholder gives way to the documents' root");
    let empty = Tree::from_docs(NodeId::new(), HashMap::new());
    assert_eq!(empty.document_root(empty.root()), None);
}

#[test]
fn deleted_lists_top_tombstones_then_nodes_no_list_names() {
    let (mut tree, root) = tree();
    let a = add(&mut tree, root, "a");
    let b = add(&mut tree, a, "b");
    tree.remove_node(a, T).unwrap();
    let entries = tree.deleted(root, &[], |_| true, |_| false);
    assert_eq!(entries.len(), 1, "b went with a: only the top-most tombstone is listed");
    assert_eq!(entries[0].id, a);
    assert_eq!(entries[0].parent_title.as_deref(), Some("Store"));
    assert!(entries[0].deleted_at.is_some());
    let _ = b;
}
