use std::cell::Cell;

use pimble_core::metanode::{Condition, Order, Query};
use pimble_core::{NodeId, Place};

use super::*;
use crate::{NodeDoc, Tree};

const T0: &str = "2026-11-04T10:00:00Z";

fn today() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, 4).unwrap()
}

fn query(all: Vec<Condition>) -> Query {
    Query::Match { within: None, all, order: Order::default(), descending: false, limit: 50 }
}

/// A tree with one note under its root whose text is `markdown`.
fn tree_with(markdown: &str) -> (Tree, NodeId) {
    let root = NodeId::new();
    let mut tree = Tree::new(root, "Store", T0).unwrap();
    let id = NodeId::new();
    tree.add_node(id, Some(root), Place::Last, "document", "Note", T0).unwrap();
    tree.resident_mut(id).unwrap().replace_content_markdown(markdown).unwrap();
    (tree, id)
}

#[test]
fn values_read_as_typed() {
    assert_eq!(Value::read("$1,200", today()), Some(Value::Number(1200.0)));
    assert_eq!(Value::read("2026-11-06", today()), Some(Value::Date("2026-11-06".into())));
    assert_eq!(Value::read("Open", today()), Some(Value::Text("open".into())));
    assert_eq!(Value::read("  ", today()), None);
    let fri = Value::read("2026-11-06", today()).unwrap();
    let mon = Value::read("2026-11-09", today()).unwrap();
    assert_eq!(fri.compare(&mon), Some(Ordering::Less));
    assert_eq!(fri.compare(&Value::Number(3.0)), None);
}

/// A tag condition holds for a #hashtag in the text as for an entered tag,
/// in any case, read from the entry: the index derives the text's tags
/// (docs/HASHTAGS_CONTRACT.md).
#[test]
fn a_tag_condition_finds_a_hashtag_in_the_text() {
    let tagged = Matcher::of(&query(vec![Condition::Tag { tag: "#Waiting".into() }]), today()).unwrap();
    let untagged = Matcher::of(&query(vec![Condition::NoTag { no_tag: "waiting".into() }]), today()).unwrap();
    let no_doc = || -> Option<&HeldDoc> { panic!("a tag is read from the entry") };

    let (mut tree, id) = tree_with("Still #waiting on the plumber.");
    assert!(tagged.matches(tree.entry(id).unwrap(), no_doc));
    assert!(!untagged.matches(tree.entry(id).unwrap(), no_doc));
    tree.resident_mut(id).unwrap().replace_content_markdown("Done, `#waiting` no more.").unwrap();
    assert!(!tagged.matches(tree.entry(id).unwrap(), no_doc));
    assert!(untagged.matches(tree.entry(id).unwrap(), no_doc));

    let mut doc = NodeDoc::new();
    doc.init("document", "Note", None, T0).unwrap();
    doc.replace_content_markdown("Still #waiting on the plumber.").unwrap();
    assert!(tagged.matches_fields(&doc.fields().unwrap(), || Some(&doc)));
}

/// Text and links-to conditions read the document, once, and only for a
/// node every cheaper condition let through.
#[test]
fn the_document_is_read_only_after_the_entry_passes() {
    let (tree, id) = tree_with("An #invoice from the plumber.");
    let entry = tree.entry(id).unwrap();
    let reads = Cell::new(0);
    let doc = || {
        reads.set(reads.get() + 1);
        tree.resident(id)
    };

    let text_and_tag = |tag: &str| Matcher::of(&query(vec![Condition::Text { text: "plumber".into() }, Condition::Tag { tag: tag.into() }]), today()).unwrap();
    assert!(!text_and_tag("receipt").matches(entry, doc));
    assert_eq!(reads.get(), 0, "the tag failed first, so the text was not read");

    let both = Matcher::of(
        &query(vec![
            Condition::Text { text: "PLUMBER".into() },
            Condition::Text { text: "invoice".into() },
            Condition::LinksTo { links_to: format!("{}/{}", StoreId::new(), NodeId::new()) },
        ]),
        today(),
    )
    .unwrap();
    assert!(!both.matches(entry, doc), "the text holds, the link does not");
    assert_eq!(reads.get(), 1, "the document is read once for every condition that needs it");

    assert!(text_and_tag("invoice").matches(entry, doc));
    assert!(!text_and_tag("invoice").matches(entry, || -> Option<&HeldDoc> { None }), "a document that cannot be reached holds no text");
}

/// The walk finds what the conditions hold for below the tops, passes over
/// what `reaches` refuses and what `skip` names, and `rank` sorts, dedups
/// and cuts.
#[test]
fn the_walk_finds_ranks_and_limits() {
    let root = NodeId::new();
    let store = StoreId::new();
    let mut tree = Tree::new(root, "Store", T0).unwrap();
    let mut add = |parent: NodeId, title: &str| {
        let id = NodeId::new();
        tree.add_node(id, Some(parent), Place::Last, "document", title, T0).unwrap();
        tree.set_tags(id, &["x".to_string()], T0).unwrap();
        id
    };
    let b = add(root, "B");
    let a = add(b, "a");
    let hidden = add(root, "Hidden");
    let under_hidden = add(hidden, "Under hidden");
    let skipped = add(root, "Skipped");
    let matcher = Matcher::of(&query(vec![Condition::Tag { tag: "x".into() }]), today()).unwrap();

    let mut hits = find_in_tree(&tree, store, &[root, root], &matcher, &Order::Title, &|id| id != hidden, &|id| id == skipped, &mut Vec::new());
    hits.extend(find_in_tree(&tree, store, &[b], &matcher, &Order::Title, &|_| true, &|_| false, &mut Vec::new()));
    rank(&mut hits, false, 50);
    assert_eq!(hits.iter().map(|h| h.node).collect::<Vec<_>>(), vec![a, b], "each once, by title; the hidden subtree and the skipped node left out");
    let _ = under_hidden;

    rank(&mut hits, true, 1);
    assert_eq!(hits.iter().map(|h| h.node).collect::<Vec<_>>(), vec![b]);
}
