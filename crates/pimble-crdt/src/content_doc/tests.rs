use super::*;
use rinch_editor_core::Fragment;

/// A replacement is an edit of the shared history: a peer holding the old
/// snapshot that merges the delta ends up with exactly the new text, not the
/// old and new paragraphs side by side (which is what merging a document built
/// from scratch produces).
#[test]
fn replace_plain_text_converges_on_the_new_text() {
    let mut doc = ContentDoc::from_plain_text("v1").unwrap();
    let mut peer = ContentDoc::load(&doc.save()).unwrap();

    let delta = doc.replace_plain_text("v2\nsecond line").unwrap();
    assert_eq!(doc.text(), "v2\nsecond line");

    assert!(peer.apply_update(&delta).unwrap());
    assert_eq!(peer.text(), "v2\nsecond line");

    // And again, with a different block count in the other direction.
    let delta = doc.replace_plain_text("v3").unwrap();
    peer.apply_update(&delta).unwrap();
    assert_eq!(doc.text(), "v3");
    assert_eq!(peer.text(), "v3");
}

/// A never-written document has no history to edit; the delta is the whole
/// seeded snapshot and still leaves both sides on the text.
#[test]
fn replace_plain_text_seeds_an_empty_document() {
    let mut doc = ContentDoc::new();
    let mut peer = ContentDoc::new();
    let delta = doc.replace_plain_text("hello").unwrap();
    peer.apply_update(&delta).unwrap();
    assert_eq!(doc.text(), "hello");
    assert_eq!(peer.text(), "hello");
}

/// Rich blocks survive the trip into the CRDT and back out through the
/// projection: headings keep their level, lists nest, marks stay on their
/// runs, and a replica loading the bytes reads the same thing.
#[test]
fn rich_blocks_round_trip_through_the_projection() {
    use crate::blocks::{Align, Block, ListItem, Mark, Run, TableCell, TableRow};
    let blocks = vec![
        Block::Heading { level: 2, runs: vec![Run::plain("Title").into()] },
        Block::Paragraph {
            runs: vec![
                Run::plain("plain ").into(),
                Run::marked("bold", vec![Mark::Bold]).into(),
                Run::marked(" link", vec![Mark::Link { href: "https://example.com".into() }]).into(),
                Run::marked(" red", vec![Mark::TextColor { color: "#ff0000".into() }]).into(),
            ],
            align: Align::Center,
            indent: 1,
        },
        Block::BulletList {
            items: vec![
                ListItem { blocks: vec![Block::plain("one")] },
                ListItem {
                    blocks: vec![
                        Block::plain("two"),
                        Block::OrderedList { start: 3, items: vec![ListItem { blocks: vec![Block::plain("nested")] }] },
                    ],
                },
            ],
        },
        Block::CodeBlock { text: "let x = 1;".into() },
        Block::Blockquote { blocks: vec![Block::plain("quoted"), Block::BulletList { items: vec![ListItem { blocks: vec![Block::plain("inside")] }] }] },
        Block::Table {
            rows: vec![
                TableRow { cells: vec![TableCell::header(vec![Block::plain("h1")]), TableCell::header(vec![Block::plain("h2")])] },
                TableRow { cells: vec![TableCell { colspan: 2, ..TableCell::new(vec![Block::plain("wide")]) }] },
                TableRow { cells: vec![TableCell::new(vec![Block::plain("a")]), TableCell::new(vec![])] },
            ],
        },
    ];
    let doc = ContentDoc::from_blocks(&blocks).unwrap();
    let peer = ContentDoc::load(&doc.save()).unwrap();
    // What was built reads back as the same blocks (an empty cell holds one empty paragraph).
    let session = CollabSession::from_bytes(&peer.save()).unwrap();
    let mut expected = blocks.clone();
    if let Some(Block::Table { rows }) = expected.last_mut() {
        rows[2].cells[1].blocks = vec![Block::Paragraph { runs: vec![], align: Align::Left, indent: 0 }];
    }
    assert_eq!(crate::blocks::read_doc(&session.projected_doc(&Schema::starter_kit()).unwrap()).unwrap(), expected);
    let units = peer.units();
    assert_eq!(units.len(), 6, "one unit per top-level block: {:?}", units);
    assert!(matches!(units[0].kind, UnitKind::Heading(2)));
    assert_eq!(units[0].text, "Title");
    assert_eq!(units[1].text, "plain bold link red");
    assert!(matches!(units[2].kind, UnitKind::Other(ref k) if k == "bullet_list"));
    assert_eq!(units[2].text.replace('\n', "|"), "one|two|nested".to_string(), "{:?}", units[2].text);
    assert!(matches!(units[3].kind, UnitKind::Code));

    // Marks and attrs came back, not just text.
    let session = CollabSession::from_bytes(&peer.save()).unwrap();
    let node = session.projected_doc(&Schema::starter_kit()).unwrap();
    let para = node.child(1);
    assert_eq!(para.attrs().get_str("text_align"), Some("center"));
    assert_eq!(para.attrs().get_int("indent"), Some(1));
    let names: Vec<String> = (0..para.child_count())
        .flat_map(|i| para.child(i).marks().iter().map(|m| m.type_name().to_string()).collect::<Vec<_>>())
        .collect();
    assert_eq!(names, vec!["bold", "link", "text_color"]);
}

/// The rest of the collaboration scope: a rule, and the inline atoms (an
/// image with its attrs and marks, a hard break) inside a paragraph, a
/// heading, a list item, a quote and a table cell. What `from_blocks`
/// builds, `blocks()` reads back the same, on a replica too.
#[test]
fn rules_images_and_hard_breaks_round_trip_through_the_projection() {
    use crate::blocks::{Block, Image, Inline, ListItem, Mark, Run, TableCell, TableRow};
    use crate::NodeDoc;
    let src = "pimble-blob:6f1c2b1e-8d3a-4f63-9a54-2c0f5a1e7b90/aaaaaaaaaaaaaaaaaaaaaaaaaa";
    let text = |t: &str| Inline::Text(Run::plain(t));
    let image = |alt: &str| Inline::Image(Image::new(src, alt));
    let blocks = vec![
        Block::Heading { level: 1, runs: vec![text("Title "), image("in a heading")] },
        Block::paragraph(vec![
            text("before "),
            Inline::Image(Image {
                src: src.into(),
                alt: "a cat".into(),
                title: "Tibbles".into(),
                marks: vec![Mark::Link { href: "https://example.com".into() }],
            }),
            text(" after"),
            Inline::HardBreak,
            Inline::Text(Run::marked("next line", vec![Mark::Bold])),
            Inline::HardBreak,
            Inline::HardBreak,
            image(""),
            image(""),
        ]),
        Block::HorizontalRule,
        Block::BulletList { items: vec![ListItem { blocks: vec![Block::paragraph(vec![image("in a list"), Inline::HardBreak, text("x")])] }] },
        Block::Blockquote { blocks: vec![Block::paragraph(vec![image("in a quote")]), Block::HorizontalRule] },
        Block::Table { rows: vec![TableRow { cells: vec![TableCell::new(vec![Block::paragraph(vec![text("a"), Inline::HardBreak, image("in a cell")])])] }] },
        Block::HorizontalRule,
        Block::paragraph(vec![Inline::HardBreak]),
    ];
    let doc = NodeDoc::from_blocks(&blocks).unwrap();
    assert_eq!(doc.blocks().unwrap(), blocks);
    let peer = NodeDoc::load(&doc.save()).unwrap();
    assert_eq!(peer.blocks().unwrap(), blocks);
    assert_eq!(blocks[1].plain_text(), "before  after\nnext line\n\n");
    assert_eq!(blocks[2].plain_text(), "");

    // What the editor's model holds is the schema's own nodes.
    let model = project(&peer.save(), "test").unwrap();
    assert_eq!(model.child(2).type_name(), "horizontal_rule");
    let para = model.child(1);
    let picture = para.child(1);
    assert_eq!(picture.type_name(), "image");
    assert_eq!(picture.attrs().get_str("src"), Some(src));
    assert_eq!(picture.attrs().get_str("alt"), Some("a cat"));
    assert_eq!(picture.attrs().get_str("title"), Some("Tibbles"));
    assert_eq!(picture.marks().iter().map(|m| m.type_name().to_string()).collect::<Vec<_>>(), vec!["link"]);
    assert_eq!(para.child(3).type_name(), "hard_break");
}

#[test]
fn empty_blocks_build_one_empty_paragraph() {
    let doc = ContentDoc::from_blocks(&[]).unwrap();
    assert_eq!(doc.units().len(), 1);
    assert_eq!(doc.text(), "");
}

#[test]
fn round_trip_plain_text() {
    let doc = ContentDoc::from_plain_text("a\nb").unwrap();
    let bytes = doc.save();
    let loaded = ContentDoc::load(&bytes).unwrap();
    assert_eq!(loaded.text(), "a\nb");
}

/// Build doc(heading[level=2]("Title"), code_block("fn f() {}"), custom_block("x"))
/// directly through the schema builders (bypassing `from_plain_text`, which only
/// produces paragraphs) to exercise every arm of `project_units`.
fn mixed_blocks_doc() -> ContentDoc {
    use rinch_editor_core::Attrs;

    let schema = Rc::new(Schema::starter_kit());
    let heading = schema
        .create_node(
            "heading",
            Attrs::new().with("level", 2i64),
            Fragment::from_node(schema.text("Title").unwrap()),
        )
        .unwrap();
    let code = schema
        .create_node(
            "code_block",
            Attrs::new(),
            Fragment::from_node(schema.text("fn f() {}").unwrap()),
        )
        .unwrap();
    // A block kind `project_units` doesn't special-case. `bullet_list` is a
    // collab-supported list container (unlike e.g. `blockquote`, which
    // `CollabSession::new` below would reject outright), so it exercises the
    // `Other` arm without failing document construction.
    let list_item = schema
        .branch(
            "list_item",
            Fragment::from_node(
                schema
                    .branch("paragraph", Fragment::from_node(schema.text("quoted").unwrap()))
                    .unwrap(),
            ),
        )
        .unwrap();
    let other = schema
        .branch("bullet_list", Fragment::from_node(list_item))
        .unwrap();
    let doc_node = schema
        .branch("doc", Fragment::from_children(vec![heading, code, other]))
        .unwrap();
    let state = EditorState::create(schema.clone(), doc_node, default_plugins());
    let session = CollabSession::new(&state).unwrap();
    ContentDoc::load(&session.snapshot()).unwrap()
}

#[test]
fn units_map_heading_level_code_and_other() {
    let doc = mixed_blocks_doc();
    let units = doc.units();
    assert_eq!(units.len(), 3);

    assert_eq!(units[0].kind, UnitKind::Heading(2));
    assert_eq!(units[0].path, "b:0");
    assert_eq!(units[0].text, "Title");

    assert_eq!(units[1].kind, UnitKind::Code);
    assert_eq!(units[1].path, "b:1");
    assert_eq!(units[1].text, "fn f() {}");

    assert_eq!(units[2].kind, UnitKind::Other("bullet_list".to_string()));
    assert_eq!(units[2].path, "b:2");
    assert_eq!(units[2].text, "quoted");
}

#[test]
fn text_is_units_joined_by_newline() {
    let doc = mixed_blocks_doc();
    assert_eq!(doc.text(), "Title\nfn f() {}\nquoted");
}

#[test]
fn two_docs_converge_via_diff_exchange() {
    use yrs::{GetString, Text, Transact};

    let mut a = ContentDoc::new();
    let mut b = ContentDoc::new();

    // Diverge: each replica edits the same named text field independently, with
    // neither having seen the other's insertions yet.
    {
        let txt = a.doc.get_or_insert_text("scratch");
        let mut txn = a.doc.transact_mut();
        txt.insert(&mut txn, 0, "hello ");
    }
    {
        let txt = b.doc.get_or_insert_text("scratch");
        let mut txn = b.doc.transact_mut();
        txt.insert(&mut txn, 0, "world");
    }

    let a_sv = a.state_vector();
    let b_sv = b.state_vector();

    let diff_for_b = a.diff_since(&b_sv).unwrap();
    let diff_for_a = b.diff_since(&a_sv).unwrap();

    b.apply_update(&diff_for_b).unwrap();
    a.apply_update(&diff_for_a).unwrap();

    // Both replicas have now seen the same insertions; state vectors converge and
    // so does the merged text (yrs's own convergence, exercised through
    // ContentDoc's state-vector/diff/apply_update primitives).
    // Compare decoded state vectors: the v1 encoding iterates a HashMap, so
    // byte order is not stable across replicas even when the vectors are equal.
    assert_eq!(
        StateVector::decode_v1(&a.state_vector()).unwrap(),
        StateVector::decode_v1(&b.state_vector()).unwrap()
    );
    let a_text = a
        .doc
        .get_or_insert_text("scratch")
        .get_string(&a.doc.transact());
    let b_text = b
        .doc
        .get_or_insert_text("scratch")
        .get_string(&b.doc.transact());
    assert_eq!(a_text, b_text);
}

#[test]
fn load_empty_is_empty() {
    let doc = ContentDoc::load(&[]).unwrap();
    assert_eq!(doc.text(), "");
}

#[test]
fn text_of_garbage_is_empty_string() {
    assert_eq!(ContentDoc::text_of(b"garbage"), "");
}

#[test]
fn new_is_default_and_empty() {
    let doc = ContentDoc::default();
    assert_eq!(doc.text(), "");
}

#[test]
fn apply_update_reports_whether_it_changed_anything() {
    let a = ContentDoc::from_plain_text("hello").unwrap();
    let mut b = ContentDoc::new();

    let b_sv = b.state_vector();
    let diff = a.diff_since(&b_sv).unwrap();

    assert!(b.apply_update(&diff).unwrap(), "merging new content must report changed");
    assert!(
        !b.apply_update(&diff).unwrap(),
        "resending an already-merged update must report unchanged"
    );
}

#[test]
fn diff_if_peer_lacks_it_is_none_once_both_sides_have_exchanged() {
    let local = ContentDoc::from_plain_text("hello").unwrap();
    let remote = ContentDoc::load(&local.save()).unwrap(); // remote already has everything

    let remote_sv = remote.state_vector();
    let local_sv = local.state_vector();
    // What remote would send local, from local's own state vector: since remote has
    // exactly what local has, this carries no new structs — just remote's (empty)
    // delete set.
    let remote_diff = remote.diff_since(&local_sv).unwrap();

    let push = local.diff_if_peer_lacks_it(&remote_sv, &remote_diff).unwrap();
    assert!(push.is_none(), "expected nothing to push, remote already has everything: {:?}", push);
}

#[test]
fn diff_if_peer_lacks_it_is_some_when_a_struct_is_missing() {
    let a = ContentDoc::from_plain_text("hello").unwrap();
    let b = ContentDoc::new();

    let b_sv = b.state_vector();
    // b's diff to a (an empty document to an empty state) carries nothing.
    let diff_for_a = b.diff_since(&b_sv).unwrap();

    let push = a.diff_if_peer_lacks_it(&b_sv, &diff_for_a).unwrap();
    assert!(push.is_some(), "expected a's content to be pushed to empty b");
}

#[test]
fn diff_if_peer_lacks_it_is_some_when_a_deletion_is_missing() {
    use yrs::{Text, Transact};

    let a = ContentDoc::new();
    {
        let txt = a.doc.get_or_insert_text("scratch");
        let mut txn = a.doc.transact_mut();
        txt.insert(&mut txn, 0, "hello");
    }
    let b = ContentDoc::load(&a.save()).unwrap();

    // b deletes content a still has.
    {
        let txt = b.doc.get_or_insert_text("scratch");
        let mut txn = b.doc.transact_mut();
        txt.remove_range(&mut txn, 0, 5);
    }

    // a's diff to b (from a's stale state vector) carries none of b's deletion.
    let a_sv = a.state_vector();
    let diff_for_b = a.diff_since(&a_sv).unwrap();

    let push = b.diff_if_peer_lacks_it(&a_sv, &diff_for_b).unwrap();
    assert!(push.is_some(), "expected b's deletion to be pushed back to a");
}
