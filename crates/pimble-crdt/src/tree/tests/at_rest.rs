//! Documents at rest (docs/DOCS_AT_REST_CONTRACT.md section 3): a held
//! document may be its entry alone, every reader of entries answers the same,
//! and every operation that needs a document at rest refuses with `AtRest`
//! before it changes anything, then does exactly what it would have done once
//! the documents it named are woken.

use super::*;

use crate::matching::{find_in_tree, judge_document, Matcher};
use pimble_core::metanode::{Condition, Order, Query};

/// What a document's file holds: its bytes as saved when it was put to rest.
type Files = HashMap<NodeId, Vec<u8>>;

fn rest(tree: &mut Tree, ids: &[NodeId]) -> Files {
    ids.iter().map(|&id| (id, tree.rest(id).expect("resident").save())).collect()
}

/// Every entry as it reads (version included) and the store's counter: what a
/// refusal must leave exactly as it was.
fn entries(tree: &Tree) -> (BTreeMap<String, String>, EntryVersion) {
    (tree.index().iter().map(|(id, e)| (id.to_string(), format!("{e:?}"))).collect(), tree.index().as_of())
}

/// Put `at_rest` to rest, run `op` (which must refuse, naming only documents
/// at rest and changing nothing), then wake what each refusal names and run it
/// again until it answers. The tree ends exactly as a twin that kept every
/// document resident and ran `op` once.
fn refuses_then_works<T: std::fmt::Debug>(tree: &mut Tree, at_rest: &[NodeId], op: impl Fn(&mut Tree) -> Result<T>) -> T {
    let mut twin = replica_of(tree);
    let expected = op(&mut twin).expect("the operation works with every document resident");

    let mut files = rest(tree, at_rest);
    let before = entries(tree);
    let mut refused = false;
    for _ in 0..8 {
        match op(tree) {
            Err(CrdtError::AtRest(ids)) => {
                assert!(!ids.is_empty());
                assert_eq!(entries(tree), before, "a refusal changes nothing");
                for id in ids {
                    let bytes = files.remove(&id).unwrap_or_else(|| panic!("{id} was named but is not at rest"));
                    assert!(matches!(tree.wake(id, NodeDoc::load(&bytes).unwrap()).unwrap(), Woke::AsIndexed));
                }
                refused = true;
            }
            Ok(answer) => {
                assert!(refused, "an operation needing a document at rest refused first");
                tree.check_index();
                for id in tree.ids() {
                    if tree.is_resident(id) {
                        let (a, b) = (tree.resident(id).unwrap(), twin.resident(id).unwrap());
                        assert_eq!((a.fields().ok(), a.children(), a.text()), (b.fields().ok(), b.children(), b.text()), "{id} differs");
                    } else {
                        // The twin's edits carry its own client ids, so
                        // what the entry derives is compared, not vectors.
                        let (a, b) = (tree.entry(id).unwrap(), twin.entry(id).unwrap());
                        assert_eq!((&a.fields, &a.raw_children, &a.left, &a.first_line), (&b.fields, &b.raw_children, &b.left, &b.first_line), "{id} at rest changed");
                    }
                }
                let _ = expected;
                return answer;
            }
            Err(other) => panic!("unexpected error: {other}"),
        }
    }
    panic!("still refusing after 8 rounds");
}

/// root > folder > (a > a1, b); other under root.
struct Shape {
    tree: Tree,
    root: NodeId,
    folder: NodeId,
    a: NodeId,
    a1: NodeId,
    b: NodeId,
    other: NodeId,
}

fn shape() -> Shape {
    let (mut tree, root) = tree();
    let (folder, a, a1, b, other) = (id(), id(), id(), id(), id());
    tree.add_node(folder, Some(root), Place::Last, "folder", "Folder", T0).unwrap();
    tree.add_node(a, Some(folder), Place::Last, "document", "A", T0).unwrap();
    tree.add_node(a1, Some(a), Place::Last, "document", "A1", T0).unwrap();
    tree.add_node(b, Some(folder), Place::Last, "document", "B", T0).unwrap();
    tree.add_node(other, Some(root), Place::Last, "folder", "Other", T0).unwrap();
    Shape { tree, root, folder, a, a1, b, other }
}

#[test]
fn a_document_at_rest_reads_through_its_entry() {
    let Shape { mut tree, root, folder, a, b, .. } = shape();
    let everything_before = (tree.list_node_ids().len(), tree.get_children(folder).unwrap(), tree.subtree_ids(root).unwrap());
    rest(&mut tree, &[folder, a, b]);
    assert!(tree.is_held(folder) && !tree.is_resident(folder));
    assert!(tree.resident(folder).is_none());
    assert_eq!(tree.ids().len(), 6, "held is every entry");
    assert_eq!((tree.list_node_ids().len(), tree.get_children(folder).unwrap(), tree.subtree_ids(root).unwrap()), everything_before);
    assert_eq!(tree.get_node_info(a).unwrap().title, "A");
    assert!(tree.validate_tree().is_empty());
    tree.check_index();
    assert!(!tree.all_resident());
}

#[test]
fn a_wake_says_whether_the_file_is_the_document_the_entry_came_from() {
    let Shape { mut tree, a, .. } = shape();
    let files = rest(&mut tree, &[a]);
    assert!(matches!(tree.wake(a, NodeDoc::load(&files[&a]).unwrap()).unwrap(), Woke::AsIndexed));
    assert!(tree.wake(a, NodeDoc::new()).is_err(), "a resident document is not woken again");
    assert!(tree.wake(id(), NodeDoc::new()).is_err(), "nor one not held");

    // Another process wrote the file while it rested: a rename.
    let files = rest(&mut tree, &[a]);
    let mut changed = NodeDoc::load(&files[&a]).unwrap();
    changed.set_title("Renamed elsewhere", T1).unwrap();
    let version_before = tree.entry(a).unwrap().version;
    match tree.wake(a, changed).unwrap() {
        Woke::Changed { before } => assert_eq!(before.fields.unwrap().title, "A"),
        Woke::AsIndexed => panic!("the file changed"),
    }
    assert_eq!(tree.get_node_info(a).unwrap().title, "Renamed elsewhere", "the entry follows the file");
    assert!(tree.entry(a).unwrap().version.seq > version_before.seq, "a change a client sees");
    tree.check_index();
}

#[test]
fn a_tree_from_entries_holds_every_document_at_rest() {
    let Shape { tree: full, root, folder, a, .. } = shape();
    let entries: Vec<(NodeId, Entry)> = full.index().iter().map(|(&id, e)| (id, e.clone())).collect();
    let files: Files = full.ids().into_iter().map(|id| (id, full.resident(id).unwrap().save())).collect();
    let mut tree = Tree::from_entries(root, entries);
    assert_eq!(tree.resident_ids().count(), 0);
    assert_eq!(tree.get_children(folder).unwrap(), full.get_children(folder).unwrap());
    assert_ne!(tree.index().as_of().epoch, full.index().as_of().epoch, "an open draws a new epoch");
    match tree.set_title(a, "Again", T1) {
        Err(CrdtError::AtRest(ids)) => assert_eq!(ids, vec![a]),
        other => panic!("{other:?}"),
    }
    assert!(matches!(tree.wake(a, NodeDoc::load(&files[&a]).unwrap()).unwrap(), Woke::AsIndexed));
    tree.set_title(a, "Again", T1).unwrap();
    assert_eq!(tree.get_node_info(a).unwrap().title, "Again");
}

#[test]
fn creating_needs_the_parent() {
    let Shape { mut tree, folder, .. } = shape();
    let new = id();
    refuses_then_works(&mut tree, &[folder], |t| t.add_node(new, Some(folder), Place::First, "document", "New", T1));
    let (doc_id, host) = (id(), new);
    let Shape { mut tree, b, .. } = shape();
    refuses_then_works(&mut tree, &[b], |t| t.add_node_with_doc(doc_id, NodeDoc::new(), Some(b), Place::Last, "document", "D", T1));
    let _ = host;
}

#[test]
fn an_attachment_needs_neither_its_host_nor_anything_but_itself() {
    let Shape { mut tree, a, .. } = shape();
    rest(&mut tree, &[a]);
    tree.add_attachment(id(), a, "discussion", "Talk", None, T1).unwrap();
    tree.check_index();
}

#[test]
fn a_move_needs_the_node_and_both_lists() {
    let Shape { mut tree, folder, a, other, .. } = shape();
    refuses_then_works(&mut tree, &[a, folder, other], |t| t.move_node(a, other, Place::Last, T1));
    let Shape { mut tree, folder, a, b, .. } = shape();
    refuses_then_works(&mut tree, &[folder], |t| t.move_node(b, folder, Place::After(b), T1));
    let _ = a;
}

#[test]
fn a_delete_and_its_undelete_need_the_subtree_and_the_list() {
    let Shape { mut tree, folder, a, a1, .. } = shape();
    refuses_then_works(&mut tree, &[a1, folder], |t| t.remove_node(a, T1));
    refuses_then_works(&mut tree, &[a1, folder], |t| t.undelete_node(a, T2));
    assert_eq!(tree.get_children(a).unwrap(), vec![a1]);
}

#[test]
fn a_metadata_edit_and_a_merge_need_their_document() {
    let Shape { mut tree, b, .. } = shape();
    refuses_then_works(&mut tree, &[b], |t| t.set_tags(b, &["x".into()], T1));
    let mut theirs = NodeDoc::load(&tree.resident(b).unwrap().save()).unwrap();
    let since = theirs.state_vector();
    theirs.set_title("Theirs", T2).unwrap();
    let update = theirs.diff_since(&since).unwrap();
    refuses_then_works(&mut tree, &[b], |t| t.apply_update(b, &update).map(|e| e.changed));
    assert_eq!(tree.get_node_info(b).unwrap().title, "Theirs");
}

#[test]
fn a_transplant_needs_the_subtree_and_the_new_parent() {
    let Shape { mut tree, a, a1, other, .. } = shape();
    let cutting = refuses_then_works(&mut tree, &[a1], |t| t.take_cutting(a).map(|c| c.len()));
    assert_eq!(cutting, 2);
    let cutting = tree.take_cutting(a).unwrap();
    rest(&mut tree, &[other]);
    let mut ids = vec![id(), id()].into_iter();
    match tree.plant(cutting, other, Place::Last, T1, &mut || ids.next().unwrap()) {
        Err(CrdtError::AtRest(at_rest)) => assert_eq!(at_rest, vec![other]),
        result => panic!("{:?}", result.map(|(planted, _)| planted)),
    }
}

/// A move that leaves a share is a transplant: three steps (cut, plant,
/// tombstone), every document of all three asked for before the first changes
/// anything, so the wake and the retry make one copy, never two.
#[test]
fn a_transplant_out_of_a_share_asks_for_everything_before_it_plants() {
    let Shape { mut tree, root, folder, a, a1, b, other } = shape();
    share(&mut tree, folder);
    let talk = id();
    tree.add_attachment(talk, a, "discussion", "Talk", None, T1).unwrap();
    assert!(tree.leaves_a_share(a, other));
    let mut files = rest(&mut tree, &[folder, a, a1, b, other, talk]);
    let store = StoreId::new();
    let mut rounds = 0;
    let (new_root, edit) = loop {
        rounds += 1;
        assert!(rounds <= 8, "still refusing after 8 rounds");
        let before = entries(&tree);
        match tree.move_or_transplant(store, a, other, Place::Last, T2, &mut NodeId::new) {
            Err(CrdtError::AtRest(ids)) => {
                assert_eq!(entries(&tree), before, "a refusal changes nothing");
                for id in ids {
                    let bytes = files.remove(&id).unwrap_or_else(|| panic!("{id} was named but is not at rest"));
                    assert!(matches!(tree.wake(id, NodeDoc::load(&bytes).unwrap()).unwrap(), Woke::AsIndexed));
                }
            }
            Ok(answer) => break answer,
            Err(other) => panic!("unexpected error: {other}"),
        }
    };
    assert_eq!(rounds, 2, "one refusal naming everything, then the transplant");
    assert_eq!(tree.get_children(other).unwrap(), vec![new_root], "one copy");
    assert_eq!(tree.get_children(folder).unwrap(), vec![b]);
    assert!(!tree.has_node(a) && !tree.has_node(a1));
    for id in edit.node_ids() {
        assert!(tree.is_resident(id), "{id} was written, so it is resident");
    }
    assert!(tree.validate_tree().is_empty());
    tree.check_index();
    let _ = root;
}

#[test]
fn repair_reads_entries_and_needs_only_what_it_rewrites() {
    let Shape { mut tree, root, folder, a, b, other, .. } = shape();
    // A list that names a node twice: repair rewrites that list alone.
    tree.resident_mut(folder).unwrap().insert_child(99, a).unwrap();
    let mut probe = replica_of(&tree);
    rest(&mut probe, &[root, folder, a, b, other]);
    assert_eq!(probe.validate_tree().len(), 1, "the analysis reads entries");
    let edit = refuses_then_works(&mut tree, &[root, folder, a, b, other], |t| t.repair(T1)).expect("a repair");
    assert_eq!(edit.node_ids(), vec![folder]);
    assert!(!tree.is_resident(a) && !tree.is_resident(b), "what it did not rewrite stayed at rest");
}

#[test]
fn a_partial_replica_asks_for_every_scope_before_it_repairs_any() {
    let (mut whole, root) = tree();
    let (s1, n1, s2, n2) = (id(), id(), id(), id());
    whole.add_node(s1, Some(root), Place::Last, "folder", "S1", T0).unwrap();
    whole.add_node(n1, Some(s1), Place::Last, "document", "N1", T0).unwrap();
    whole.add_node(s2, Some(root), Place::Last, "folder", "S2", T0).unwrap();
    whole.add_node(n2, Some(s2), Place::Last, "document", "N2", T0).unwrap();
    let docs: HashMap<NodeId, NodeDoc> =
        [s1, n1, s2, n2].into_iter().map(|id| (id, NodeDoc::load(&whole.resident(id).unwrap().save()).unwrap())).collect();
    let mut partial = Tree::from_docs(s1, docs);
    // Each scope's list names its child twice: both scopes repair.
    partial.resident_mut(s1).unwrap().insert_child(99, n1).unwrap();
    partial.resident_mut(s2).unwrap().insert_child(99, n2).unwrap();
    let files = rest(&mut partial, &[s2]);
    let before = entries(&partial);
    match partial.repair_held(&[s1, s2], T1) {
        Err(CrdtError::AtRest(ids)) => assert_eq!(ids, vec![s2]),
        other => panic!("{other:?}"),
    }
    assert_eq!(entries(&partial), before, "the first scope was not repaired either");
    partial.wake(s2, NodeDoc::load(&files[&s2]).unwrap()).unwrap();
    let edit = partial.repair_held(&[s1, s2], T1).unwrap().expect("both scopes repaired");
    let mut touched = edit.node_ids();
    touched.sort_by_key(|id| id.to_string());
    let mut want = vec![s1, s2];
    want.sort_by_key(|id| id.to_string());
    assert_eq!(touched, want);
}

#[test]
fn a_merge_that_only_parks_is_in_the_entry() {
    let Shape { mut tree, b, .. } = shape();
    let mut theirs = NodeDoc::load(&tree.resident(b).unwrap().save()).unwrap();
    let start = theirs.state_vector();
    // Inserts only: an update's delete set applies at once, parked or not.
    let (x, y) = (id(), id());
    theirs.insert_child(0, x).unwrap();
    let middle = theirs.state_vector();
    theirs.insert_child(1, y).unwrap();
    // The second edit arrives without the first: it parks, and nothing integrates.
    let second = theirs.diff_since(&middle).unwrap();
    let effect = tree.apply_update(b, &second).unwrap();
    assert!(!effect.changed);
    assert!(tree.entry(b).unwrap().parked.is_some(), "the entry says what it waits for");
    tree.check_index();
    let first = theirs.diff_since(&start).unwrap();
    tree.apply_update(b, &first).unwrap();
    assert!(tree.entry(b).unwrap().parked.is_none());
    assert_eq!(tree.entry(b).unwrap().raw_children, vec![Some(x), Some(y)]);
    tree.check_index();
}

#[test]
fn a_match_on_text_leaves_documents_at_rest_to_the_caller() {
    let Shape { mut tree, root, a, b, .. } = shape();
    tree.resident_mut(a).unwrap().replace_plain_text("the needle is here").unwrap();
    tree.resident_mut(b).unwrap().replace_plain_text("nothing").unwrap();
    let files = rest(&mut tree, &[a, b]);
    let query = Query::Match { within: None, all: vec![Condition::Text { text: "needle".into() }], order: Order::default(), descending: false, limit: 50 };
    let matcher = Matcher::of(&query, chrono::NaiveDate::from_ymd_opt(2026, 12, 10).unwrap()).unwrap();
    let mut at_rest = Vec::new();
    let hits = find_in_tree(&tree, HERE, &[root], &matcher, &Order::Title, &|_| true, &|_| false, &mut at_rest);
    assert!(hits.is_empty(), "every resident node is judged; none has the word");
    at_rest.sort_by_key(|id| id.to_string());
    let mut want = vec![a, b];
    want.sort_by_key(|id| id.to_string());
    assert_eq!(at_rest, want);
    let found: Vec<NodeId> = at_rest
        .iter()
        .filter_map(|&id| {
            let doc = NodeDoc::load(&files[&id]).unwrap();
            judge_document(HERE, id, tree.entry(id).unwrap(), doc.as_ref(), &matcher, &Order::Title).map(|hit| hit.node)
        })
        .collect();
    assert_eq!(found, vec![a]);
}

/// A merge into an id the tree does not hold makes a document only when it
/// worked and left something: otherwise the store would hold an entry with no
/// file behind it once it put the document to rest.
#[test]
fn a_merge_that_fails_or_holds_nothing_makes_no_document() {
    let Shape { mut tree, a, .. } = shape();
    let before = entries(&tree);
    let unknown = id();
    assert!(tree.apply_update(unknown, &[0xff, 0x13, 0x07]).is_err(), "bytes that are no update");
    let nothing = NodeDoc::new().save();
    let effect = tree.apply_update(unknown, &nothing).unwrap();
    assert!(!effect.changed);
    assert!(!tree.is_held(unknown) && !tree.is_resident(unknown), "neither makes a document");
    assert_eq!(entries(&tree), before, "nor changes any entry");

    // An attachment whose content does not merge is not made either.
    let talk = id();
    assert!(tree.add_attachment(talk, a, "discussion", "Talk", Some(&[0xff, 0x13, 0x07]), T1).is_err());
    assert!(!tree.is_held(talk) && !tree.is_resident(talk));
    assert_eq!(entries(&tree), before);
    tree.check_index();

    // Deletes that arrive before what they delete wait in the document, and
    // the document is kept for them: dropping it would lose the deletes.
    let deletes_first = id();
    let peer = yrs::Doc::new();
    let words = peer.get_or_insert_text("content");
    {
        use yrs::{ReadTxn, Text, Transact};
        words.insert(&mut peer.transact_mut(), 0, "gone soon");
        let seen = peer.transact().state_vector();
        words.remove_range(&mut peer.transact_mut(), 0, 4);
        let only_deletes = peer.transact().encode_diff_v1(&seen);
        assert!(!tree.apply_update(deletes_first, &only_deletes).unwrap().changed);
    }
    assert!(tree.is_held(deletes_first), "the waiting deletes keep their document");
    tree.check_index();

    // An update that does hold something still makes its document.
    let theirs = NodeDoc::from_plain_text("arrived first").unwrap().save();
    assert!(tree.apply_update(unknown, &theirs).unwrap().changed);
    assert!(tree.is_held(unknown));
    tree.check_index();
}
