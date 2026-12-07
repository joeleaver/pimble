//! The explorer's rows in rinch's headless harness: what a row builds, and
//! the inline rename (a box built only while its row is renamed).

use std::cell::Cell;
use std::rc::Rc;

use rinch::prelude::*;
use rinch::testing::TestApp;

use super::explorer::{render_explorer, start_rename};
use crate::protocol::{BackendCommand, BackendHandle};
use crate::state::AppStore;
use pimble_core::{Node, NodeId, Store, StoreId};

struct Explorer {
    app: TestApp,
    store: AppStore,
    tree: UseTreeReturn,
    commands: crossbeam_channel::Receiver<BackendCommand>,
    store_id: StoreId,
    plain: NodeId,
    named: NodeId,
}

/// A store whose root holds a plain document and a folder with a title of
/// its own, drawn by the explorer with the root open.
fn explorer() -> Explorer {
    let store = AppStore::new();
    let (cmd_tx, commands) = crossbeam_channel::unbounded::<BackendCommand>();
    let (_event_tx, event_rx) = crossbeam_channel::bounded(1);
    store.backend.set(Some(BackendHandle { cmd_tx, event_rx }));
    let mut info = Store::new_local("Notes", "/tmp/notes.pimble".into());
    let root = Node::folder("Notes");
    info.root_node_id = root.id;
    let plain = Node::document("");
    let named = Node::folder("Recipes");
    let (store_id, plain_id, named_id) = (info.id, plain.id, named.id);
    store.upsert_store(info);
    store.upsert_node(store_id, root.clone());
    store.upsert_node(store_id, plain);
    store.upsert_node(store_id, named);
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
    Explorer { app, store, tree, commands, store_id, plain: plain_id, named: named_id }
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
