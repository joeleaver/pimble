use super::*;

use yrs::{Array, Map, Transact};

use crate::node_doc::LEFT_PREFIX;

// ── Repair on the index (docs/STRUCTURE_INDEX_CONTRACT.md section 5) ──

/// Write `value` under `key` in a document's `node` root, as no Pimble
/// code would: the corners only a peer's bytes bring.
fn write_raw(doc: &NodeDoc, key: &str, value: impl Into<yrs::Any>) {
    let node = doc.ydoc().get_or_insert_map("node");
    let mut txn = doc.ydoc().transact_mut();
    node.insert(&mut txn, key, value.into());
}

fn write_raw_custom(doc: &NodeDoc, key: &str, value: &str) {
    let node = doc.ydoc().get_or_insert_map("node");
    let mut txn = doc.ydoc().transact_mut();
    let custom: yrs::MapRef = match node.get(&txn, "custom") {
        Some(yrs::Out::YMap(map)) => map,
        _ => node.insert(&mut txn, "custom", yrs::MapPrelim::default()),
    };
    custom.insert(&mut txn, key, value.to_string());
}

fn push_raw_child(doc: &NodeDoc, value: &str) {
    let children = doc.ydoc().get_or_insert_array("children");
    let mut txn = doc.ydoc().transact_mut();
    children.push_back(&mut txn, value.to_string());
}

fn node_doc(parent: Option<NodeId>, title: &str) -> NodeDoc {
    let mut doc = NodeDoc::new();
    doc.init("folder", title, parent, T0).unwrap();
    doc
}

/// Every corner an entry read could differ from its document read in, held
/// at once: the analysis over the index equals the analysis over the
/// documents (issues, parent rewrites, list rewrites, in order), before the
/// repair and after it, and the repair it drives leaves nothing to fix.
#[test]
fn repair_over_the_index_reads_what_repair_over_the_documents_read() {
    let root = id();
    let [share, inside, outside, unparseable, uninitialized, tombstone, host, attachment, looped_a, looped_b, left_behind, not_json] =
        std::array::from_fn(|_| id());

    let mut docs: HashMap<NodeId, NodeDoc> = HashMap::new();
    let root_doc = node_doc(None, "Store");
    for child in [share, outside, unparseable, host, looped_a, not_json] {
        push_raw_child(&root_doc, &child.to_string());
    }
    // A repeated entry, an entry that is no id, the root itself, a
    // document held without its `node` root, a tombstone.
    push_raw_child(&root_doc, &share.to_string());
    push_raw_child(&root_doc, "not-an-id");
    push_raw_child(&root_doc, &root.to_string());
    push_raw_child(&root_doc, &uninitialized.to_string());
    push_raw_child(&root_doc, &tombstone.to_string());
    docs.insert(root, root_doc);

    // A shared folder whose list names a node whose `parent_id` alone says
    // it is outside: the list wins.
    let share_doc = node_doc(Some(root), "Shared");
    write_raw_custom(&share_doc, SHARE, r#"{"key":"k"}"#);
    push_raw_child(&share_doc, &inside.to_string());
    docs.insert(share, share_doc);
    let inside_doc = node_doc(Some(share), "Inside");
    write_raw(&inside_doc, "parent_id", outside.to_string());
    docs.insert(inside, inside_doc);
    docs.insert(outside, node_doc(Some(root), "Outside"));

    // A `parent_id` that does not parse, and a marker that is not JSON.
    let unparseable_doc = node_doc(Some(root), "Unparseable");
    write_raw(&unparseable_doc, "parent_id", "not-an-id");
    docs.insert(unparseable, unparseable_doc);
    let not_json_doc = node_doc(Some(root), "Not JSON");
    write_raw_custom(&not_json_doc, SHARE, "{not json");
    docs.insert(not_json, not_json_doc);

    docs.insert(uninitialized, NodeDoc::new());
    let tombstone_doc = node_doc(Some(root), "Deleted");
    write_raw(&tombstone_doc, "deleted_at", T1);
    docs.insert(tombstone, tombstone_doc);

    // An attachment, in no list and with no parent.
    docs.insert(host, node_doc(Some(root), "Host"));
    let mut attachment_doc = NodeDoc::new();
    attachment_doc.init_attached("discussion", "Talk", host, T0).unwrap();
    docs.insert(attachment, attachment_doc);

    // A cycle, and a node a list's own document says left it.
    let looped_a_doc = node_doc(Some(looped_b), "Loop A");
    push_raw_child(&looped_a_doc, &looped_b.to_string());
    docs.insert(looped_a, looped_a_doc);
    let looped_b_doc = node_doc(Some(looped_a), "Loop B");
    push_raw_child(&looped_b_doc, &looped_a.to_string());
    write_raw(&looped_b_doc, &format!("{LEFT_PREFIX}{left_behind}"), true);
    docs.insert(looped_b, looped_b_doc);
    docs.insert(left_behind, node_doc(Some(looped_b), "Left behind"));

    let mut tree = Tree::from_docs(root, docs);
    tree.check_index();
    let analysis = tree.analyze();
    assert_eq!(analysis, tree.analyze_from_documents());
    let kinds: [fn(&TreeIssue) -> bool; 6] = [
        |i: &TreeIssue| matches!(i, TreeIssue::LeavesShare { .. }),
        |i: &TreeIssue| matches!(i, TreeIssue::Cycle { .. }),
        |i: &TreeIssue| matches!(i, TreeIssue::DuplicateInList { .. }),
        |i: &TreeIssue| matches!(i, TreeIssue::RootInList { .. }),
        |i: &TreeIssue| matches!(i, TreeIssue::MissingChild { .. }),
        |i: &TreeIssue| matches!(i, TreeIssue::DetachedNode { .. }),
    ];
    for wanted in kinds {
        assert!(analysis.issues.iter().any(wanted), "the fixture exercises every kind of issue: {:?}", analysis.issues);
    }

    tree.repair(T2).unwrap().expect("the fixture needs repairs");
    tree.check_index();
    tree.check_analysis();
    assert!(tree.validate_tree().is_empty(), "{:?}", tree.validate_tree());
    assert!(tree.get_children(share).unwrap().contains(&inside), "the share's list kept its node");
}

/// The oracle can fail: an entry that says something its document does not
/// (here a `placed_under` the document never had, which would honour a
/// `parent_id` written on its own) changes the analysis, and
/// `check_analysis` says so.
#[test]
fn the_oracle_fails_when_an_entry_differs_from_its_document() {
    let (mut tree, root) = tree();
    let (share, inside, outside) = (id(), id(), id());
    tree.add_node(share, Some(root), Place::Last, "folder", "Shared", T1).unwrap();
    tree.set_custom(share, SHARE, &serde_json::json!({ "key": "k" }), T1).unwrap();
    tree.add_node(inside, Some(share), Place::Last, "document", "Inside", T1).unwrap();
    tree.add_node(outside, Some(root), Place::Last, "folder", "Outside", T1).unwrap();
    // A client that does not keep the rule: `parent_id` alone, out of the
    // share. The share's list wins, on both sides.
    tamper_parent(&mut tree, inside, Some(outside));
    tree.check_analysis();
    assert!(tree.validate_tree().iter().any(|i| matches!(i, TreeIssue::LeavesShare { .. })));

    let mut wrong = tree.entry(inside).unwrap().clone();
    wrong.fields.as_mut().unwrap().placed_under = Some(outside);
    tree.index.adopt(inside, wrong);
    assert_ne!(tree.analyze(), tree.analyze_from_documents(), "the honoured `parent_id` changes the analysis");
    let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tree.check_analysis()));
    assert!(checked.is_err(), "check_analysis fails on an entry that differs from its document");
}

/// A partial replica's grouping and "awaited" judgement read the index too,
/// and `repair_held` holds them to the documents' before it repairs.
#[test]
fn scope_groups_over_the_index_equal_those_over_the_documents() {
    let (mut whole, root) = tree();
    let (share, folder, note, elsewhere) = (id(), id(), id(), id());
    whole.add_node(share, Some(root), Place::Last, "folder", "Shared", T1).unwrap();
    whole.add_node(folder, Some(share), Place::Last, "folder", "Folder", T1).unwrap();
    whole.add_node(note, Some(folder), Place::Last, "document", "Note", T1).unwrap();
    whole.add_node(elsewhere, Some(root), Place::Last, "document", "Elsewhere", T1).unwrap();

    // The member's replica: the share's documents, and a list naming one
    // more that has not arrived.
    let docs: HashMap<NodeId, NodeDoc> =
        [share, folder, note].into_iter().map(|id| (id, NodeDoc::load(&whole.resident(id).unwrap().save()).unwrap())).collect();
    let mut partial = Tree::from_docs(share, docs);
    let groups = partial.scope_groups(&[share]);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[&share].len(), 3);
    assert!(partial.repair_held(&[share], T2).unwrap().is_none(), "nothing to repair");

    let on_its_way = id();
    let folder_copy = partial.resident(folder).unwrap().to_doc().unwrap();
    let since = folder_copy.state_vector();
    push_raw_child(&folder_copy, &on_its_way.to_string());
    push_raw_child(&folder_copy, &note.to_string());
    partial.apply_update(folder, &folder_copy.diff_since(&since).unwrap()).unwrap();
    // The scope awaits a document (on both sides, or the oracle fails), so
    // the repeated entry is left for now.
    assert!(partial.repair_held(&[share], T2).unwrap().is_none());

    // It arrives: the scope is judged, and the repeat goes.
    partial.apply_update(on_its_way, &node_doc(Some(folder), "Arrived").save()).unwrap();
    let repaired = partial.repair_held(&[share], T2).unwrap().expect("the repeated entry is removed");
    assert_eq!(repaired.node_ids(), vec![folder]);
    assert_eq!(partial.get_children(folder).unwrap(), vec![note, on_its_way]);
}

/// The scope groups' oracle can fail too: an entry whose `parent_id` says
/// what its document does not puts the node in another group.
#[test]
fn the_scope_groups_oracle_fails_when_an_entry_differs_from_its_document() {
    let (mut tree, root) = tree();
    let (first, second, note) = (id(), id(), id());
    tree.add_node(first, Some(root), Place::Last, "folder", "First", T1).unwrap();
    tree.add_node(second, Some(root), Place::Last, "folder", "Second", T1).unwrap();
    tree.add_node(note, Some(first), Place::Last, "document", "Note", T1).unwrap();
    let roots = [first, second];
    tree.check_scope_groups(&roots, &tree.scope_groups(&roots));

    let mut wrong = tree.entry(note).unwrap().clone();
    wrong.fields.as_mut().unwrap().parent_id = Some(second);
    tree.index.adopt(note, wrong);
    let groups = tree.scope_groups(&roots);
    assert!(groups[&second].contains(&note), "the index now groups the note under the other root");
    let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tree.check_scope_groups(&roots, &groups)));
    assert!(checked.is_err(), "check_scope_groups fails on an entry that differs from its document");
}
