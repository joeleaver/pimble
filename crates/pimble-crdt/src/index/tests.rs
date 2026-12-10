//! The structure index's wave-1 tests (docs/STRUCTURE_INDEX_CONTRACT.md
//! section 9): derivation, upkeep on every path that changes a document,
//! versions, hashtags and the first line.

use super::*;

use pimble_core::custom_keys::SHARE;
use pimble_core::{plan, Node, Place, StoreId};
use yrs::{Array, Map, Transact};

use crate::node_doc::NodeDoc;
use crate::Tree;

const T0: &str = "2026-12-01T10:00:00Z";
const T1: &str = "2026-12-01T10:00:01Z";
const T2: &str = "2026-12-01T10:00:02Z";
const HERE: StoreId = StoreId(::uuid::Uuid::from_u128(0x1de8));

fn tree() -> (Tree, NodeId) {
    let root = NodeId::new();
    (Tree::new(root, "Store", T0).unwrap(), root)
}

fn note(tree: &mut Tree, parent: NodeId, title: &str) -> NodeId {
    let id = NodeId::new();
    tree.add_node(id, Some(parent), Place::Last, "document", title, T1).unwrap();
    id
}

/// A copy of every document of `tree`, as a replica that reconciled once.
fn replica_of(tree: &Tree) -> Tree {
    let docs = tree.ids().into_iter().map(|id| (id, tree.resident(id).unwrap().to_doc().unwrap())).collect();
    Tree::from_docs(tree.root(), docs)
}

/// Merge into `tree` what `change` does to a copy of `id`'s document: an
/// update arriving from another device.
fn merge(tree: &mut Tree, id: NodeId, change: impl FnOnce(&mut NodeDoc)) -> NodeUpdateEffect {
    let mut copy = tree.resident(id).unwrap().to_doc().unwrap();
    let since = copy.state_vector();
    change(&mut copy);
    let update = copy.diff_since(&since).unwrap();
    let effect = tree.apply_update(id, &update).unwrap();
    tree.check_index();
    effect
}

/// Write `value` under `key` in the `node` root, as no Pimble code would.
fn write_raw(doc: &NodeDoc, key: &str, value: impl Into<yrs::Any>) {
    let node = doc.ydoc().get_or_insert_map("node");
    let mut txn = doc.ydoc().transact_mut();
    node.insert(&mut txn, key, value.into());
}

fn push_raw_child(doc: &NodeDoc, value: &str) {
    let children = doc.ydoc().get_or_insert_array("children");
    let mut txn = doc.ydoc().transact_mut();
    children.push_back(&mut txn, value.to_string());
}

/// A value as JSON, for types that do not compare.
fn json(value: &impl serde::Serialize) -> serde_json::Value {
    serde_json::to_value(value).unwrap()
}

/// Every read an `Entry` answers, against the same read of the document.
fn assert_entry_reads_as(doc: &NodeDoc, id: NodeId, corner: &str) {
    let entry = Entry::of(doc, EntryVersion::default());
    let fields = doc.fields().ok();
    assert_eq!(entry.fields, fields, "{corner}: fields (stored, with the text's tags)");
    assert_eq!(entry.placement(), doc.placement(), "{corner}: placement");
    assert_eq!(entry.is_tombstone(), doc.is_tombstone(), "{corner}: is_tombstone");
    assert_eq!(entry.is_live(), doc.is_live(), "{corner}: is_live");
    assert_eq!(entry.is_initialized(), doc.stored_fields().is_ok(), "{corner}: is_initialized");
    assert_eq!(entry.stored_parent(), doc.stored_parent(), "{corner}: stored_parent");
    assert_eq!(entry.placed_under(), doc.placed_under(), "{corner}: placed_under");
    assert_eq!(entry.attached_to(), doc.attached_to(), "{corner}: attached_to");
    assert_eq!(entry.children(), doc.children(), "{corner}: children");
    assert_eq!(entry.raw_children, doc.raw_children(), "{corner}: raw_children");
    assert_eq!(entry.left, doc.left_children().into_iter().collect(), "{corner}: left");
    assert_eq!(entry.carries_share(), doc.link(SHARE).is_some_and(|(carries, _)| carries), "{corner}: carries_share");
    let custom = |key: &str| fields.as_ref().and_then(|f| f.custom.get(key).cloned());
    assert_eq!(entry.share_marker(), custom(SHARE).and_then(|v| serde_json::from_value(v).ok()), "{corner}: share_marker");
    let mount_ref = custom("mount_ref").and_then(|v| serde_json::from_value::<MountRef>(v).ok());
    assert_eq!(json(&entry.mount_ref()), json(&mount_ref), "{corner}: mount_ref");
    let mut seen = HashSet::new();
    let deduped: Vec<NodeId> = doc.children().into_iter().filter(|&c| c != id && seen.insert(c)).collect();
    assert_eq!(entry.stored_children(id), deduped, "{corner}: stored_children");
    assert_eq!(entry.first_line, plan::first_line(&doc.text()), "{corner}: first_line");
    let node_entry = entry.node_entry(id);
    assert_eq!(node_entry.is_some(), fields.is_some(), "{corner}: a client entry exactly when initialized");
    if let (Some(node_entry), Some(fields)) = (node_entry, fields) {
        assert_eq!(node_entry.deleted_at.is_some(), doc.is_tombstone(), "{corner}: deleted_at");
        let mut node = Node::from_entry(node_entry, Vec::new());
        node.children = Vec::new();
        assert_eq!(json(&node), json(&fields.into_node(id)), "{corner}: into_node is built on into_entry");
    }
}

#[test]
fn entry_matches_document_reads() {
    let id = NodeId::new();
    let (a, b) = (NodeId::new(), NodeId::new());

    assert_entry_reads_as(&NodeDoc::new(), id, "uninitialized");

    let mut plain = NodeDoc::new();
    plain.init("document", "Plain", Some(a), T0).unwrap();
    plain.replace_plain_text("\n  First line #tag\nsecond").unwrap();
    assert_entry_reads_as(&plain, id, "plain");

    let tombstone = NodeDoc::load(&plain.save()).unwrap();
    write_raw(&tombstone, "deleted_at", T1);
    assert_entry_reads_as(&tombstone, id, "tombstone");
    let odd_tombstone = NodeDoc::load(&plain.save()).unwrap();
    write_raw(&odd_tombstone, "deleted_at", true);
    assert_entry_reads_as(&odd_tombstone, id, "tombstone whose deleted_at is not a string");

    let unparseable = NodeDoc::load(&plain.save()).unwrap();
    write_raw(&unparseable, "parent_id", "not-an-id");
    write_raw(&unparseable, "placed_under", "not-an-id either");
    assert_entry_reads_as(&unparseable, id, "unparseable parent_id");

    let list = NodeDoc::load(&plain.save()).unwrap();
    for value in [a.to_string(), b.to_string(), a.to_string(), "junk".to_string(), id.to_string()] {
        push_raw_child(&list, &value);
    }
    assert_entry_reads_as(&list, id, "repeated, unparseable and self list entries");

    let left = NodeDoc::load(&plain.save()).unwrap();
    write_raw(&left, &format!("{}{b}", crate::node_doc::LEFT_PREFIX), true);
    write_raw(&left, &format!("{}junk", crate::node_doc::LEFT_PREFIX), true);
    assert_entry_reads_as(&left, id, "left keys");

    let mut attachment = NodeDoc::new();
    attachment.init_attached("discussion", "Topic", a, T0).unwrap();
    assert_entry_reads_as(&attachment, id, "attachment");

    let mut shared = NodeDoc::load(&plain.save()).unwrap();
    shared.set_custom(SHARE, &serde_json::json!({ "v": 1, "key_id": "5b0f6c1e-0000-4000-8000-00000000c0de", "url": "https://pimble.example", "name": "S" }), T1).unwrap();
    assert_entry_reads_as(&shared, id, "share marker");
    let mut odd_share = NodeDoc::load(&plain.save()).unwrap();
    odd_share.set_custom(SHARE, &serde_json::json!({ "not": "a marker" }), T1).unwrap();
    assert_entry_reads_as(&odd_share, id, "share key that is no marker");

    let mut mount = NodeDoc::new();
    mount.init("mount", "Mounted", Some(a), T0).unwrap();
    let mount_ref = MountRef { source_store: HERE, source_node: b, source_path: None, source_remote: None };
    mount.set_custom("mount_ref", &serde_json::to_value(&mount_ref).unwrap(), T1).unwrap();
    assert_entry_reads_as(&mount, id, "mount");
    assert_eq!(json(&Entry::of(&mount, EntryVersion::default()).mount_ref()), json(&Some(mount_ref)));
}

#[test]
fn every_tree_edit_keeps_the_index() {
    let (mut tree, root) = tree();
    tree.check_index();
    let a = note(&mut tree, root, "A");
    tree.check_index();
    let b = note(&mut tree, root, "B");
    let with_doc = NodeId::new();
    let mut doc = NodeDoc::new();
    doc.replace_plain_text("brought along").unwrap();
    tree.add_node_with_doc(with_doc, doc, Some(a), Place::First, "document", "", T1).unwrap();
    tree.check_index();
    let topic = NodeId::new();
    tree.add_attachment(topic, a, "discussion", "Topic", None, T1).unwrap();
    tree.check_index();
    tree.move_node(with_doc, b, Place::Last, T1).unwrap();
    tree.check_index();
    tree.set_title(a, "A2", T1).unwrap();
    tree.check_index();
    tree.set_tags(a, &["x".to_string()], T1).unwrap();
    tree.check_index();
    tree.set_custom(a, "icon", &serde_json::json!("star"), T1).unwrap();
    tree.check_index();
    tree.remove_custom(a, "icon", T1).unwrap();
    tree.check_index();
    tree.set_node_type(a, "folder", T1).unwrap();
    tree.check_index();
    tree.touch_modified(a, T2).unwrap();
    tree.check_index();
    tree.remove_node(b, T2).unwrap();
    tree.check_index();
    tree.undelete_node(b, T2).unwrap();
    tree.check_index();

    // A transplant: out of a share, so the subtree is made again.
    let shared = note(&mut tree, root, "Shared");
    tree.set_custom(shared, SHARE, &serde_json::json!({ "v": 1, "key_id": "5b0f6c1e-0000-4000-8000-00000000c0de", "url": "https://pimble.example", "name": "S" }), T1).unwrap();
    let inside = note(&mut tree, shared, "Inside");
    tree.check_index();
    tree.move_or_transplant(HERE, inside, a, Place::Last, T2, &mut NodeId::new).unwrap();
    tree.check_index();

    // A cutting planted in another tree, and the original removed.
    let (mut other, other_root) = self::tree();
    let cutting = tree.take_cutting(b).unwrap();
    let (planted, _) = other.plant(cutting, other_root, Place::Last, T2, &mut NodeId::new).unwrap();
    other.check_index();
    tree.remove_transplanted(b, HERE, &planted, T2).unwrap();
    tree.check_index();

    // A merge from a replica, a write through `doc_mut`, and documents in
    // and out by hand.
    let mut replica = replica_of(&tree);
    let edit = replica.set_title(a, "From the replica", T2).unwrap();
    for (id, update) in &edit.touched {
        tree.apply_update(*id, update).unwrap();
    }
    tree.check_index();
    tree.resident_mut(a).unwrap().insert_child(0, NodeId::new()).unwrap();
    tree.check_index();
    let loose = NodeId::new();
    let mut loose_doc = NodeDoc::new();
    loose_doc.init("document", "Loose", Some(root), T2).unwrap();
    tree.insert_doc(loose, loose_doc);
    tree.check_index();
    assert!(tree.take_doc(loose).is_some());
    tree.check_index();

    // Repair, whole and per scope root, of what the `doc_mut` write broke.
    tree.repair(T2).unwrap();
    tree.check_index();
    tree.resident_mut(a).unwrap().insert_child(0, NodeId::new()).unwrap();
    tree.repair_held(&[shared], T2).unwrap();
    tree.check_index();
}

#[test]
fn doc_mut_refreshes_on_drop() {
    let (mut tree, root) = tree();
    let a = note(&mut tree, root, "Before");
    tree.resident_mut(a).unwrap().set_title("After", T1).unwrap();
    assert_eq!(tree.live_fields(a).unwrap().title, "After");
    assert_eq!(tree.entry(a).unwrap().fields.as_ref().unwrap().title, "After");
}

#[test]
fn entry_versions_advance() {
    let (mut tree, root) = tree();
    let a = note(&mut tree, root, "A");
    let version = |tree: &Tree| tree.entry(a).unwrap().version;

    let before = version(&tree);
    merge(&mut tree, a, |doc| doc.set_title("Renamed", T1).unwrap());
    assert!(version(&tree).seq > before.seq, "a rename takes a seq");

    tree.set_tags(a, &["x".to_string(), "y".to_string()], T1).unwrap();
    let before = version(&tree);
    let effect = merge(&mut tree, a, |doc| {
        let node = doc.ydoc().get_or_insert_map("node");
        let mut txn = doc.ydoc().transact_mut();
        let Some(yrs::Out::YArray(tags)) = node.get(&txn, "tags") else { panic!("tags are an array") };
        tags.remove(&mut txn, 0);
    });
    assert!(effect.structure, "the removal merged");
    assert_eq!(tree.live_fields(a).unwrap().tags, vec!["y".to_string()]);
    assert!(version(&tree).seq > before.seq, "a tag removed by a delete-only update takes a seq");

    merge(&mut tree, a, |doc| {
        doc.replace_plain_text("The first line\nbody").unwrap();
    });
    let before = version(&tree);
    merge(&mut tree, a, |doc| {
        doc.replace_plain_text("The first line\nbody #idea").unwrap();
    });
    assert!(version(&tree).seq > before.seq, "a typed hashtag takes a seq");

    let before = version(&tree);
    let effect = merge(&mut tree, a, |doc| {
        doc.replace_plain_text("The first line\nbody #idea, more").unwrap();
    });
    assert!(effect.content, "the keystroke merged");
    assert_eq!(version(&tree), before, "a keystroke a client does not see keeps the version");

    let versions: Vec<(NodeId, EntryVersion)> = tree.index().iter().map(|(id, e)| (*id, e.version)).collect();
    let as_of = tree.index().as_of();
    let taken = tree.judgement_changed();
    assert_eq!(taken.epoch, as_of.epoch);
    assert_eq!(taken.seq, as_of.seq + 1, "a judgement input takes a seq");
    assert_eq!(tree.index().as_of(), taken);
    for (id, was) in versions {
        assert_eq!(tree.entry(id).unwrap().version, was, "no entry's version moves with a judgement");
    }

    let rebuilt = replica_of(&tree);
    assert_ne!(rebuilt.index().as_of().epoch, tree.index().as_of().epoch, "a rebuilt index is a new epoch");
    assert_eq!(rebuilt.index().as_of().seq, 0);
}

#[test]
fn text_tags_come_from_the_index() {
    let (mut tree, root) = tree();
    let a = note(&mut tree, root, "A");
    let stored_keys = |tree: &Tree| {
        let doc = tree.resident(a).unwrap().to_doc().unwrap();
        let node = doc.ydoc().get_or_insert_map("node");
        let txn = doc.ydoc().transact();
        let mut keys: Vec<String> = node.keys(&txn).map(str::to_string).collect();
        keys.sort();
        keys
    };
    let keys_before = stored_keys(&tree);
    let stored_before = tree.resident(a).unwrap().stored_fields().unwrap();

    merge(&mut tree, a, |doc| {
        doc.replace_plain_text("an #idea").unwrap();
    });
    assert_eq!(tree.live_fields(a).unwrap().text_tags, vec!["idea".to_string()]);
    assert_eq!(stored_keys(&tree), keys_before, "no `node` root key was written");
    assert_eq!(tree.resident(a).unwrap().stored_fields().unwrap(), stored_before, "nothing stored changed");
}

#[test]
fn first_line_follows_text() {
    let (mut tree, root) = tree();
    let a = note(&mut tree, root, "");
    let label = |tree: &Tree| {
        let entry = tree.entry(a).unwrap().node_entry(a).unwrap();
        let from_entry = plan::entry_label(&entry);
        let from_document = plan::display_label(&tree.node(a).unwrap(), NodeDoc::text_of);
        assert_eq!(from_entry, from_document, "the entry's label is the document's");
        from_entry
    };
    assert_eq!(label(&tree), plan::UNTITLED);

    merge(&mut tree, a, |doc| {
        doc.replace_plain_text("\n   Short line   \nmore").unwrap();
    });
    assert_eq!(label(&tree), "Short line");

    merge(&mut tree, a, |doc| {
        doc.replace_plain_text("abcdefghijklmnopqrstuvwxyz0123").unwrap();
    });
    assert_eq!(label(&tree), "abcdefghijklmnopqrstuvwxy…", "cut at 25 characters with the ellipsis");

    merge(&mut tree, a, |doc| {
        doc.replace_plain_text("abcdefghijklmnopqrstuvwxy").unwrap();
    });
    assert_eq!(label(&tree), "abcdefghijklmnopqrstuvwxy", "exactly 25 characters take no ellipsis");
}
