//! The explorer's rows in rinch's headless harness: what a row builds, and
//! the inline rename (a box built only while its row is renamed).

use std::cell::Cell;
use std::rc::Rc;

use rinch::prelude::*;
use rinch::testing::TestApp;

use super::explorer::{render_explorer, start_rename};
use crate::protocol::{BackendCommand, BackendEvent, BackendHandle};
use crate::state::{AppStore, RowEntry};
use pimble_core::{Node, NodeEntry, NodeId, Store, StoreId};

struct Explorer {
    app: TestApp,
    store: AppStore,
    tree: UseTreeReturn,
    commands: crossbeam_channel::Receiver<BackendCommand>,
    events: crossbeam_channel::Sender<BackendEvent>,
    store_id: StoreId,
    root: NodeId,
    plain: NodeId,
    named: NodeId,
}

/// A store whose root holds a plain document and a folder with a title of
/// its own, drawn by the explorer with the root open.
fn explorer() -> Explorer {
    let store = AppStore::new();
    let (cmd_tx, commands) = crossbeam_channel::unbounded::<BackendCommand>();
    let (events, event_rx) = crossbeam_channel::unbounded();
    store.backend.set(Some(BackendHandle { cmd_tx: cmd_tx.into(), event_rx }));
    let mut info = Store::new_local("Notes", "/tmp/notes.pimble".into());
    let root = Node::folder("Notes");
    info.root_node_id = root.id;
    let plain = Node::document("");
    let named = Node::folder("Recipes");
    let (store_id, plain_id, named_id) = (info.id, plain.id, named.id);
    let root = root.entry();
    store.upsert_store(info);
    store.upsert_entry(store_id, root.clone());
    store.upsert_node(store_id, &plain);
    store.upsert_node(store_id, &named);
    store.set_children(store_id, root.id, vec![(store_id, plain_id), (store_id, named_id)]);

    let tree_cell: Rc<Cell<Option<UseTreeReturn>>> = Rc::new(Cell::new(None));
    let cell = tree_cell.clone();
    let app = TestApp::mount(move |__scope: &mut RenderScope| {
        let tree = UseTreeReturn::new(UseTreeOptions {
            multiple: true,
            initial_expanded: [format!("store_{store_id}")].into_iter().collect(),
            ..Default::default()
        });
        cell.set(Some(tree));
        let last_click = Rc::new(Cell::new((0.0, String::new())));
        let (tree_scroll, _cancel_rename) = render_explorer(__scope, store, tree, last_click, DragContext::new());
        tree_scroll
    });
    let tree = tree_cell.get().expect("the explorer was built");
    Explorer { app, store, tree, commands, events, store_id, root: root.id, plain: plain_id, named: named_id }
}

fn row_value(store_id: StoreId, node_id: NodeId) -> String {
    format!("node_{store_id}_{node_id}")
}

/// The elements a row builds, by tag in document order: its list item and
/// its content box, less the rows under it.
fn elements_in_row(app: &TestApp, value: &str) -> Vec<String> {
    fn collect(node: &NodeHandle, into: &mut Vec<String>) {
        if node.node_type() != Some(1) {
            return;
        }
        let nested = node.get_attribute("class").is_some_and(|c| c.contains("rinch-tree__subtree"));
        if nested {
            return;
        }
        into.push(node.tag_name().unwrap_or_default().to_lowercase());
        for child in node.children() {
            collect(&child, into);
        }
    }
    let row = app
        .query_all(".rinch-tree__node")
        .into_iter()
        .find(|li| li.get_attribute("data-value").as_deref() == Some(value))
        .expect("the row is drawn");
    let mut tags = Vec::new();
    collect(&row, &mut tags);
    tags
}

fn rename_boxes(app: &TestApp) -> usize {
    app.query_all("input").len()
}

#[test]
fn a_plain_row_builds_only_what_it_shows() {
    let e = explorer();
    let value = row_value(e.store_id, e.plain);
    // rinch's: the list item (and the marker its document gives a list
    // item), the content box, the spacer. Pimble's six: the row, the icon
    // box, its svg and two paths, the label.
    assert_eq!(elements_in_row(&e.app, &value), ["li", "rinch-marker", "div", "span", "div", "span", "svg", "path", "path", "span"]);
    assert_eq!(rename_boxes(&e.app), 0, "no row has a rename box until it is renamed");
}

#[test]
fn a_rename_builds_the_box_focused_and_escape_takes_it_away() {
    let mut e = explorer();
    let value = row_value(e.store_id, e.named);
    assert!(start_rename(e.store, e.tree, &value));
    e.app.settle();
    let boxes = e.app.query_all("input");
    assert_eq!(boxes.len(), 1, "the renamed row has its box, and no other row has one");
    assert_eq!(e.app.value(&boxes[0]).as_deref(), Some("Recipes"));
    assert_eq!(e.app.focused().map(|f| f.node_id()), Some(boxes[0].node_id()), "the box has the keyboard");

    e.app.press_key("Escape");
    e.app.settle();
    assert_eq!(untracked(|| e.store.renaming_node.get()), None);
    assert_eq!(rename_boxes(&e.app), 0, "the box goes with the rename");
    assert!(e.commands.try_iter().all(|c| !matches!(c, BackendCommand::RenameNode { .. })), "Escape renames nothing");
}

#[test]
fn enter_commits_what_was_typed() {
    let mut e = explorer();
    let value = row_value(e.store_id, e.named);
    assert!(start_rename(e.store, e.tree, &value));
    e.app.settle();
    e.app.type_text(" and more");
    e.app.press_key("Enter");
    e.app.settle();
    assert_eq!(rename_boxes(&e.app), 0);
    let renamed: Vec<String> = e
        .commands
        .try_iter()
        .filter_map(|c| match c {
            BackendCommand::RenameNode { node_id, title, .. } if node_id == e.named => Some(title),
            _ => None,
        })
        .collect();
    assert_eq!(renamed, ["Recipes and more"]);
}

// ── What a row builds when shown, after it is drawn ─────────────────────
//
// The parts a row rarely shows are built by rinch's `if`, which runs again
// when a signal it reads changes. These change the state after the row is
// drawn and check that the same row (not a rebuilt one) follows.

/// The list item of the row of `value`.
fn row_item(app: &TestApp, value: &str) -> NodeHandle {
    app.query_all(".rinch-tree__node")
        .into_iter()
        .find(|li| li.get_attribute("data-value").as_deref() == Some(value))
        .expect("the row is drawn")
}

/// Node `id` of the explorer's store as it is now, changed by `f`.
fn change_node(e: &Explorer, id: NodeId, f: impl FnOnce(&mut NodeEntry)) {
    let mut node = e.store.get_node_signal(e.store_id, id).map(|sig| untracked(|| sig.get())).expect("the node is held");
    f(&mut node);
    e.store.upsert_entry(e.store_id, node);
}

#[test]
fn discussions_appear_and_go_on_a_row_already_drawn() {
    let mut e = explorer();
    let value = row_value(e.store_id, e.named);
    let item = row_item(&e.app, &value).node_id();
    assert!(e.app.query_all(".pimble-tree-discussions").is_empty(), "no discussions, no count");

    change_node(&e, e.named, |n| n.set_attachments(2));
    e.app.settle();
    let shown = e.app.query_all(".pimble-tree-discussions");
    assert_eq!(shown.len(), 1, "the count appears when a discussion does");
    assert!(e.app.text(&shown[0]).contains('2'), "and says how many");
    assert_eq!(row_item(&e.app, &value).node_id(), item, "the row was not drawn again");

    change_node(&e, e.named, |n| n.set_attachments(0));
    e.app.settle();
    assert!(e.app.query_all(".pimble-tree-discussions").is_empty(), "the count goes with the last one");
    assert_eq!(row_item(&e.app, &value).node_id(), item);
}

#[test]
fn people_appear_and_go_on_a_row_already_drawn() {
    use crate::presence::Present;
    use pimble_rpc::PresenceWho;

    let mut e = explorer();
    let value = row_value(e.store_id, e.plain);
    let item = row_item(&e.app, &value).node_id();
    assert!(e.app.query_all(".pimble-tree-people").is_empty(), "nobody there, no people box");

    let sam = Present {
        session: "sam1:0".to_string(),
        who: Some(PresenceWho { sub: "sam".to_string(), agent: None }),
        device: "laptop".to_string(),
        focused: true,
        text: None,
        board: None,
        moved_ms: 0.0,
        expires_ms: f64::MAX,
    };
    e.store.presence.set([((e.store_id, e.plain), vec![sam])].into_iter().collect());
    e.app.settle();
    let boxes = e.app.query_all(".pimble-tree-people");
    assert_eq!(boxes.len(), 1, "someone opened the note: its row has the people box");
    assert_eq!(e.app.query_all(".pimble-tree-people__dot").len(), 1, "a dot for them");
    assert_eq!(row_item(&e.app, &value).node_id(), item, "the row was not drawn again");

    e.store.presence.set(Default::default());
    e.app.settle();
    assert!(e.app.query_all(".pimble-tree-people").is_empty(), "they left: the box goes");
    assert_eq!(row_item(&e.app, &value).node_id(), item);
}

#[test]
fn the_unread_dot_follows_what_is_read() {
    use pimble_core::node_types;
    use pimble_crdt::NodeDoc;
    use pimble_discussion::{Author, Body, Discussion, Stamp};

    let mut e = explorer();
    let value = row_value(e.store_id, e.named);
    // A discussion on the folder with one message from someone else.
    let mut discussion = Node::new(node_types::DISCUSSION);
    let mut doc = NodeDoc::new();
    doc.apply_update(&pimble_discussion::new_content(None)).unwrap();
    let alice = Author::new("alice", "Alice");
    Discussion::of_node(&doc)
        .edit(|t| t.post(Stamp::new(Some(&alice), "2026-12-07T10:00:00.000Z"), None, &Body::plain("look at this")))
        .into_result()
        .unwrap();
    discussion.content = doc.save();
    let discussion_id = discussion.id;
    crate::discussions::take(e.store, e.store_id, &discussion);
    e.store.attachments.update(|map| {
        map.insert((e.store_id, e.named), vec![discussion_id]);
    });
    change_node(&e, e.named, |n| n.set_attachments(1));
    e.app.settle();
    let item = row_item(&e.app, &value).node_id();
    let dot_shown = |app: &TestApp| {
        let dots = app.query_all(".pimble-tree-discussions__unread");
        assert_eq!(dots.len(), 1, "the discussions count has its dot");
        !dots[0].get_attribute("style").unwrap_or_default().contains("display: none")
    };
    assert!(dot_shown(&e.app), "Alice's message is unread");

    // Read it, as the discussion view does when it shows the message.
    let snap = Discussion::of_node(&doc).read();
    let ids: Vec<String> = snap.messages.iter().map(|m| m.id.clone()).collect();
    assert!(crate::personal::with(|p| p.mark_read(&e.store_id.to_string(), &discussion_id.to_string(), &snap, &ids)));
    crate::personal::changed(e.store);
    e.app.settle();
    assert!(!dot_shown(&e.app), "read: the dot goes");
    assert_eq!(row_item(&e.app, &value).node_id(), item, "the row was not drawn again");
}

#[test]
fn a_node_just_made_mounts_with_an_empty_focused_rename_box() {
    let mut e = explorer();
    let root = untracked(|| e.store.get_store_signal(e.store_id).map(|s| s.with(|st| st.root_node_id))).expect("the store is held");
    // The explorer asked for a node under the root (its keyboard, "+"),
    // and it came.
    let made = Node::document("Untitled");
    let made_id = made.id;
    crate::state::set_pending_create(e.store_id, root, String::new());
    let value = crate::state::take_pending_create(e.store_id, root, made_id).expect("the node the explorer asked for");
    assert_eq!(value, row_value(e.store_id, made_id));
    e.store.upsert_node(e.store_id, &made);
    e.store.set_children(e.store_id, root, vec![(e.store_id, e.plain), (e.store_id, e.named), (e.store_id, made_id)]);
    e.store.bump_tree_structure();
    e.app.settle();

    row_item(&e.app, &value);
    assert_eq!(untracked(|| e.store.renaming_node.get()).as_deref(), Some(value.as_str()), "its row started renaming it");
    let boxes = e.app.query_all("input");
    assert_eq!(boxes.len(), 1, "the new row has its rename box");
    assert_eq!(e.app.value(&boxes[0]).as_deref(), Some(""), "typed from nothing, not after the name it was made with");
    assert_eq!(e.app.focused().map(|f| f.node_id()), Some(boxes[0].node_id()), "the box has the keyboard");
    assert!(!crate::state::take_pending_rename(&value), "the rename was taken once");
}

/// The label a row draws.
fn row_label(app: &TestApp, value: &str) -> String {
    fn find(node: &NodeHandle) -> Option<NodeHandle> {
        if node.get_attribute("class").is_some_and(|c| c.split_whitespace().any(|c| c == "rinch-tree__label")) {
            return Some(node.clone());
        }
        node.children().iter().find_map(find)
    }
    let label = find(&row_item(app, value)).expect("the row has a label");
    app.text(&label).trim().to_string()
}

/// A folder's children loaded: each row holds the child's entry (its
/// `first_line`, never its document), and its label is drawn from that
/// line, so a row whose line changes with no document anywhere follows it.
#[test]
fn rows_hold_no_content() {
    let mut e = explorer();
    let mut soup = Node::document("");
    let mut doc = pimble_crdt::NodeDoc::new();
    doc.init("document", "", None, "2026-12-09T00:00:00Z").unwrap();
    doc.replace_plain_text("Soup for four\nThen the bread.").unwrap();
    soup.content = doc.save();
    // The entry the API answers: its first line read from the document,
    // the document itself not sent.
    let listed = vec![untracked(|| e.store.get_node_signal(e.store_id, e.plain).unwrap().get()), crate::state::row_entry(&soup)];
    e.events
        .send(BackendEvent::ChildrenLoaded { store_id: e.store_id, parent_id: e.root, children_store_id: e.store_id, children: listed })
        .unwrap();
    crate::events::process_backend_events(e.store, e.tree);
    e.app.settle();

    let held = untracked(|| e.store.get_node_signal(e.store_id, soup.id).expect("its row is held").get());
    assert_eq!(held.first_line, "Soup for four", "the row holds the entry's first line");
    let value = row_value(e.store_id, soup.id);
    assert_eq!(row_label(&e.app, &value), "Soup for four", "and draws its label from it");
    assert!(untracked(|| e.store.discussion_docs.with(|d| d.is_empty())), "nothing keeps a document of a row");

    // No document holds this line: a label drawn from content would not
    // follow it.
    change_node(&e, soup.id, |n| n.first_line = "Stew".to_string());
    e.app.settle();
    assert_eq!(row_label(&e.app, &value), "Stew");
}
