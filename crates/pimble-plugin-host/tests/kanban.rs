//! The kanban plugin end to end (docs/KANBAN_CONTRACT.md wave 1): the built
//! `kanban_viewer` over a real in-process server, rendering into a mock
//! document. It draws columns and cards in the tree's order, tells the host
//! which card the person is on, moves cards by its "Move to" buttons and by
//! Alt+Shift+arrows (each judged in the metanode first), renames a column in
//! place, adds and deletes a card, holds a move into another store for "Move
//! anyway", shows `plan`'s refusal, follows a move made elsewhere, and draws
//! who is on a card with the app's own chips.
#![cfg(feature = "wasm-host")]

mod common;

use common::{built_plugin, fixture, mount, mount_on, Fixture, Running};
use pimble_api::Addr;
use pimble_core::plan::Refusal;
use pimble_core::{NodeId, Place, StoreId};
use pimble_plugin_abi::{HostRequest, HostState, NodeAddr, NodePeople, PresentPerson};
use pimble_plugin_host::{Approval, Approved};
use rinch_core::dom::{DomContent, DomFocus, DomTree, NodeId as DomId};
use rinch_core::events::{dispatch_event, dispatch_key_handler, set_click_context, ClickContext, EventHandlerId, KeyEventData};

fn children(f: &Fixture, store: StoreId, node: NodeId) -> Vec<String> {
    let (_, nodes) = f.rt.block_on(f.service.get_children(store, node)).unwrap();
    nodes.into_iter().map(|n| n.metadata.title).collect()
}

fn has_class(d: &rinch_core::dom::mock::MockDomDocument, n: DomId, class: &str) -> bool {
    d.get_attribute(n, "class").is_some_and(|c| c.split_whitespace().any(|w| w == class))
}

/// Click the card or header labelled `label` (its element with the class
/// `class` whose text starts with it).
fn choose(r: &Running, class: &str, label: &str) {
    let node = r
        .find(&|d, n| has_class(d, n, class) && d.text_content(n).unwrap_or_default().contains(label))
        .unwrap_or_else(|| panic!("no {class} {label:?} in: {}", r.text()));
    assert!(dispatch_event(EventHandlerId(r.handler(node, "data-rid"))));
}

/// A key on the element of class `class`.
fn key_on(r: &Running, class: &str, key: KeyEventData) -> bool {
    let node = r.find(&|d, n| has_class(d, n, class) && d.get_attribute(n, "data-onkeydown").is_some()).unwrap_or_else(|| panic!("no {class}"));
    dispatch_key_handler(EventHandlerId(r.handler(node, "data-onkeydown")), &key)
}

fn alt(key: &str) -> KeyEventData {
    KeyEventData::new(key, key).with_modifiers(false, true, true, false)
}

#[test]
fn the_kanban_shows_moves_renames_adds_deletes_and_shows_who_is_there() {
    if built_plugin("kanban_viewer").is_none() {
        return;
    }
    let f = fixture("kanban");
    let store = f.store;
    // Columns "Plan" and "Write it"; cards under them.
    let (alpha, bravo, charlie) = f.rt.block_on(async {
        let a = f.service.create_node(store, Some(f.plan), "document", "Alpha").await.unwrap();
        let b = f.service.create_node(store, Some(f.plan), "document", "Bravo").await.unwrap();
        let c = f.service.create_node(store, Some(f.write), "document", "Charlie").await.unwrap();
        // A subtask of Alpha.
        f.service.create_node(store, Some(a), "document", "Step one").await.unwrap();
        (a, b, c)
    });
    let running = mount(&f, Approval { stores: Approved::All, write: true }, "kanban_viewer", "kanban");
    let r = &running;
    r.pump_until(&f, "the board", |r| r.text().contains("Charlie"));
    let text = r.text();
    assert!(text.find("Plan").unwrap() < text.find("Write it").unwrap(), "{text}");
    assert!(text.find("Alpha").unwrap() < text.find("Bravo").unwrap(), "{text}");
    assert!(!text.contains("Step one"), "a subtask is a count on its card, not a card: {text}");
    assert!(r.find(&|d, n| has_class(d, n, "kanban__subtasks") && d.text_content(n).unwrap_or_default().trim() == "1").is_some(), "{text}");
    // Icons come from the host (ABI 9): the viewer carries no icon table, and
    // a card's grip is drawn with the app's own paths for it, stroked.
    let grip = pimble_ui::appearance::icon("grip-vertical").unwrap();
    let drawn = |d: &rinch_core::dom::mock::MockDomDocument, n: DomId| {
        let svg = d.tag_name(n).as_deref() == Some("svg") && d.get_attribute(n, "stroke").as_deref() == Some("currentColor");
        let paths: Vec<String> = d.get_children(n).into_iter().filter_map(|c| d.get_attribute(c, "d")).collect();
        svg && paths.iter().map(String::as_str).eq(grip.paths.iter().map(|p| p.as_ref()))
    };
    assert!(r.find(&|d, n| has_class(d, n, "kanban__grip") && d.get_children(n).into_iter().any(|svg| drawn(d, svg))).is_some(), "no grip icon drawn");

    // A click on a card tells the host the person is on it, and opens it
    // beside the board.
    choose(r, "kanban__card", "Alpha");
    r.pump_until(&f, "the focus", |r| r.requests.borrow().contains(&HostRequest::Focus { node: Some(NodeAddr::from(Addr::new(store, alpha))) }));
    r.pump_until(&f, "the open beside", |r| r.requests.borrow().contains(&HostRequest::OpenBeside { node: NodeAddr::from(Addr::new(store, alpha)) }));
    assert!(!r.requests.borrow().iter().any(|q| matches!(q, HostRequest::Open { .. })), "a plain click does not open in the board's place");

    // Alt+Shift+Right: into Write it at the same height (its top); then
    // Alt+Shift+Down below Charlie.
    assert!(key_on(r, "kanban", alt("ArrowRight")));
    r.pump_until(&f, "the move across", |_| children(&f, store, f.write) == ["Alpha", "Charlie"]);
    // The next key acts on the board as it reads: wait for Alpha in Write it.
    r.pump_until(&f, "the board after the move across", |r| {
        r.doc.borrow().text_content(cell(r, &key(store, f.write))).unwrap_or_default().contains("Alpha")
    });
    assert!(key_on(r, "kanban", alt("ArrowDown")));
    r.pump_until(&f, "the move", |_| children(&f, store, f.write) == ["Charlie", "Alpha"]);
    r.pump_until(&f, "the board after the move", |r| {
        let t = r.text();
        t.find("Charlie").unwrap() < t.find("Alpha").unwrap()
    });

    // Alt+Shift+Up: above Charlie; Alt+Shift+Left: back into Plan at the same height.
    assert!(key_on(r, "kanban", alt("ArrowUp")));
    r.pump_until(&f, "the move up", |_| children(&f, store, f.write) == ["Alpha", "Charlie"]);
    r.pump_until(&f, "the board after the move up", |r| {
        let t = r.text();
        t.find("Alpha").unwrap() < t.find("Charlie").unwrap()
    });
    assert!(key_on(r, "kanban", alt("ArrowLeft")));
    r.pump_until(&f, "the move left", |_| children(&f, store, f.plan) == ["Alpha", "Bravo"]);

    // Ctrl+Enter opens the chosen card in the board's place; a card has no
    // buttons of its own.
    assert!(!r.text().contains("Open"), "{}", r.text());
    assert!(key_on(r, "kanban", KeyEventData::new("Enter", "Enter").with_modifiers(true, false, false, false)));
    r.pump_until(&f, "the open", |r| r.requests.borrow().contains(&HostRequest::Open { node: NodeAddr::from(Addr::new(store, alpha)) }));

    // Rename the column in place, by a double-click on its header (it has no
    // Rename button): the one write, with the explicit title.
    assert!(!r.text().contains("Rename"), "{}", r.text());
    choose(r, "kanban__header", "Plan");
    choose(r, "kanban__header", "Plan");
    r.pump_until(&f, "the name field", |r| r.find(&|d, n| d.tag_name(n).as_deref() == Some("input")).is_some());
    r.type_text("Planning");
    assert!(key_on(r, "kanban__field", KeyEventData::new("Enter", "Enter")));
    r.pump_until(&f, "the rename", |_| f.rt.block_on(f.service.get_node(store, f.plan)).unwrap().metadata.title == "Planning");
    let column = f.rt.block_on(f.service.get_node(store, f.plan)).unwrap();
    assert_eq!(column.metadata.custom.get(pimble_core::custom_keys::EXPLICIT_TITLE), Some(&serde_json::Value::Bool(true)));

    // "+ Add card": a create under the column, last, then named in place.
    r.pump_until(&f, "the renamed header", |r| r.text().contains("Planning"));
    // It shows while the pointer is over the column's cell.
    fire(r, cell(r, &key(store, f.plan)), "data-onenter");
    r.pump_until(&f, "Add card on hover", |r| r.find(&|d, n| has_class(d, n, "kanban__add-card")).is_some());
    let add = r.find(&|d, n| has_class(d, n, "kanban__add-card")).expect("Add card");
    assert!(dispatch_event(EventHandlerId(r.handler(add, "data-rid"))));
    r.pump_until(&f, "the new card", |_| children(&f, store, f.plan).len() == 3);
    r.pump_until(&f, "its name field", |r| r.find(&|d, n| d.tag_name(n).as_deref() == Some("input")).is_some());
    r.type_text("Delta");
    assert!(key_on(r, "kanban__field", KeyEventData::new("Enter", "Enter")));
    r.pump_until(&f, "the new card's name", |_| children(&f, store, f.plan) == ["Alpha", "Bravo", "Delta"]);

    // Delete it: asked of `plan`, then a tombstone.
    r.pump_until(&f, "Delta on the board", |r| r.text().contains("Delta"));
    choose(r, "kanban__card", "Delta");
    r.pump_until(&f, "its trash can", |r| r.find(&|d, n| has_class(d, n, "kanban__trash")).is_some());
    let trash = r.find(&|d, n| has_class(d, n, "kanban__trash")).unwrap();
    assert!(dispatch_event(EventHandlerId(r.handler(trash, "data-rid"))));
    r.pump_until(&f, "the delete", |_| children(&f, store, f.plan) == ["Alpha", "Bravo"]);
    r.pump_until(&f, "the line", |r| r.text().contains("Deleted \u{201c}Delta\u{201d}."));

    // A move made elsewhere shows live.
    f.rt.block_on(f.service.move_node(store, charlie, f.plan, Place::First)).unwrap();
    r.pump_until(&f, "the move from elsewhere", |r| {
        let t = r.text();
        t.find("Charlie").unwrap() < t.find("Alpha").unwrap()
    });

    // Who is on a card, drawn with the app's chips; the pane follows Sam, so
    // Sam's card is edged in Sam's color; a click on the chip follows.
    let sam = PresentPerson { key: "sub-sam".into(), name: "Sam".into(), initials: "S".into(), color: "#aa3300".into(), title: "Sam, on laptop".into(), agent: false };
    let claude = PresentPerson { key: "sub-sam/agent/Claude".into(), name: "Claude".into(), initials: "C".into(), color: "#0033aa".into(), title: "Claude, an AI agent".into(), agent: true };
    let on_bravo = NodeAddr::from(Addr::new(store, bravo));
    assert!(r.instance.set_host_state(&HostState { dark: false, people: vec![NodePeople { node: on_bravo, people: vec![sam, claude] }], following: Some("sub-sam".into()) }));
    r.pump_until(&f, "the chips", |r| r.find(&|d, n| has_class(d, n, "pimble-pane__person--agent")).is_some());
    let card = r.find(&|d, n| has_class(d, n, "kanban__card") && d.text_content(n).unwrap_or_default().contains("Bravo")).unwrap();
    assert!(r.doc.borrow().get_attribute(card, "style").unwrap().contains("2px solid #aa3300"));
    let chip = r
        .find(&|d, n| has_class(d, n, "pimble-pane__person") && !has_class(d, n, "pimble-pane__person--agent"))
        .expect("Sam's chip");
    assert_eq!(r.doc.borrow().get_attribute(chip, "title").as_deref(), Some("Sam, on laptop (click to follow)"));
    assert!(dispatch_event(EventHandlerId(r.handler(chip, "data-rid"))));
    r.pump_until(&f, "the follow", |r| r.requests.borrow().contains(&HostRequest::Follow { person: "sub-sam".into() }));

    // A column that is another store's: a move into it is a new node there,
    // which waits for "Move anyway".
    let (other, mount_column) = f.rt.block_on(async {
        let (other, other_root) = f.service.create_store(f.dir.path().join("home.pimble"), "Home").await.unwrap();
        let (mount, _) = f.service.create_mount(store, f.board, other, other_root, Some("Home".into())).await.unwrap();
        (other, mount)
    });
    r.pump_until(&f, "the mounted column", |r| r.text().contains("Home"));
    // Alpha dropped into the mounted column: a move into another store, held
    // for "Move anyway"; Cancel sends nothing. (A drop into it once its store
    // is gone is refused at the caret: the drag test.)
    let card = sortable(r, &key(store, alpha));
    fire(r, card, "data-ondragstart");
    let list = under(r, cell(r, &key(store, mount_column)), "kanban__cards").expect("the Home column's cards");
    over(700.0, 80.0, 650.0, 60.0, 240.0, 28.0);
    fire(r, list, "data-ondragover");
    fire(r, list, "data-ondrop");
    fire(r, card, "data-ondragend");
    r.pump_until(&f, "the warning", |r| r.text().contains("Move anyway"));
    r.click("button", "Cancel");
    r.pump_until(&f, "the warning gone", |r| !r.text().contains("Move anyway"));
    assert_eq!(children(&f, store, f.plan), ["Charlie", "Alpha", "Bravo"]);
    let _ = other;

    r.instance.unmount();
    assert!(r.doc.borrow().get_children(r.container).is_empty());
}

#[test]
fn a_kanban_allowed_only_to_read_is_refused_its_writes() {
    if built_plugin("kanban_viewer").is_none() {
        return;
    }
    let f = fixture("kanban");
    let store = f.store;
    f.rt.block_on(f.service.create_node(store, Some(f.plan), "document", "Alpha")).unwrap();
    // The person may change the store, the plugin only read it: the board
    // shows the gestures (they are the person's), and the host refuses the
    // plugin's write with its sentence before it leaves. (A board the person
    // may only read, a reader's share, shows none: `Node::access` hides
    // them, checked by hand.)
    let running = mount(&f, Approval { stores: Approved::Only(vec![store]), write: false }, "kanban_viewer", "kanban");
    let r = &running;
    r.pump_until(&f, "the board", |r| r.text().contains("Alpha"));
    choose(r, "kanban__card", "Alpha");
    // Alt+Shift+Right: into Write it, which the host refuses.
    assert!(key_on(r, "kanban", alt("ArrowRight")));
    r.pump_until(&f, "the refusal", |r| r.text().contains("The Kanban plugin was allowed to read this store, not to change it."));
    assert_eq!(children(&f, store, f.plan), ["Alpha"]);
    r.instance.unmount();
}

/// A node's key in the board's sortable lists (`board::key_of`).
fn key(store: StoreId, node: NodeId) -> String {
    format!("{store}/{node}")
}

/// The element of the sortable item keyed `key`.
fn sortable(r: &Running, key: &str) -> DomId {
    r.find(&|d, n| d.get_attribute(n, "data-sortable-key").as_deref() == Some(key))
        .unwrap_or_else(|| panic!("no sortable {key} in: {}", r.text()))
}

/// The cell of the column keyed `key` (its cards, in one lane).
fn cell(r: &Running, key: &str) -> DomId {
    r.find(&|d, n| d.get_attribute(n, "data-kanban-column").as_deref() == Some(key))
        .unwrap_or_else(|| panic!("no column cell {key} in: {}", r.text()))
}

/// The first element under `node` (or `node`) of class `class`.
fn under(r: &Running, node: DomId, class: &str) -> Option<DomId> {
    fn walk(d: &rinch_core::dom::mock::MockDomDocument, n: DomId, class: &str) -> Option<DomId> {
        if has_class(d, n, class) {
            return Some(n);
        }
        d.get_children(n).into_iter().find_map(|c| walk(d, c, class))
    }
    walk(&r.doc.borrow(), node, class)
}

/// The runtime's click context for a drag step over a box at `(x, y, w, h)`
/// with the pointer at `(px, py)`, as the desktop sets it for `data-ondragover`.
fn over(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32) {
    set_click_context(ClickContext {
        mouse_x: px,
        mouse_y: py,
        element_x: x,
        element_y: y,
        element_width: w,
        element_height: h,
        ..ClickContext::default()
    });
}

/// Fire the host handler `attr` of `node`, as the drag runtime does.
fn fire(r: &Running, node: DomId, attr: &str) {
    assert!(dispatch_event(EventHandlerId(r.handler(node, attr))), "{attr}");
}

#[test]
fn cards_and_columns_drag_through_the_host_and_a_refused_drop_says_why() {
    if built_plugin("kanban_viewer").is_none() {
        return;
    }
    let f = fixture("kanban");
    let store = f.store;
    let (alpha, bravo, charlie) = f.rt.block_on(async {
        let a = f.service.create_node(store, Some(f.plan), "document", "Alpha").await.unwrap();
        let b = f.service.create_node(store, Some(f.plan), "document", "Bravo").await.unwrap();
        let c = f.service.create_node(store, Some(f.write), "document", "Charlie").await.unwrap();
        (a, b, c)
    });
    let running = mount(&f, Approval { stores: Approved::All, write: true }, "kanban_viewer", "kanban");
    let r = &running;
    r.pump_until(&f, "the board", |r| r.text().contains("Charlie"));

    // Alpha dragged over the upper half of Charlie, in the other column: the
    // list opens a gap before Charlie, and it lands there, one moveNode.
    let card = sortable(r, &key(store, alpha));
    rinch_core::events::reset_drag_ghost_visibility();
    fire(r, card, "data-ondragstart");
    // The kanban asks for the window's own picture of the card under the
    // pointer (`SortPreview::Snapshot`): the host leaves the ghost shown.
    assert!(rinch_core::events::is_drag_ghost_visible());
    rinch_core::events::reset_drag_ghost_visibility();
    // The card collapses out of its column while it is carried.
    assert!(has_class(&r.doc.borrow(), card, "rinch-sortable__item--collapsed"));
    let target = sortable(r, &key(store, charlie));
    over(150.0, 110.0, 100.0, 100.0, 240.0, 40.0);
    fire(r, target, "data-ondragover");
    assert!(has_class(&r.doc.borrow(), target, "rinch-sortable__item--shifted"), "the gap before Charlie");
    fire(r, card, "data-ondragmove");
    fire(r, target, "data-ondrop");
    fire(r, card, "data-ondragend");
    r.pump_until(&f, "the card's drop", |_| children(&f, store, f.write) == ["Alpha", "Charlie"]);
    assert_eq!(children(&f, store, f.plan), ["Bravo"]);
    r.pump_until(&f, "the board after the drop", |r| {
        r.doc.borrow().text_content(cell(r, &key(store, f.write))).unwrap_or_default().contains("Alpha")
    });

    // The "Write it" column dragged by its header over the left half of
    // "Plan": first on the board, a move of the column node.
    let column = sortable(r, &key(store, f.write));
    assert!(r.find(&|d, n| has_class(d, n, "rinch-sortable__handle") && d.get_attribute(n, "draggable").as_deref() == Some("true")).is_some());
    fire(r, column, "data-ondragstart");
    let plan_column = sortable(r, &key(store, f.plan));
    over(110.0, 50.0, 100.0, 40.0, 260.0, 400.0);
    fire(r, plan_column, "data-ondragover");
    assert!(has_class(&r.doc.borrow(), plan_column, "rinch-sortable__item--shifted"), "the gap before Plan");
    fire(r, plan_column, "data-ondrop");
    fire(r, column, "data-ondragend");
    r.pump_until(&f, "the column's drop", |_| children(&f, store, f.board) == ["Write it", "Plan"]);
    rinch_core::events::reset_drag_ghost_visibility();

    // A column mounted from another store, whose store is then gone from
    // this computer: a card dragged into it is refused at the caret with
    // `plan`'s sentence, and the drop sends nothing.
    let (other, mount) = f.rt.block_on(async {
        let (other, other_root) = f.service.create_store(f.dir.path().join("home.pimble"), "Home").await.unwrap();
        let (mount, _) = f.service.create_mount(store, f.board, other, other_root, Some("Home".into())).await.unwrap();
        (other, mount)
    });
    r.pump_until(&f, "the mounted column", |r| r.text().contains("Home"));
    f.rt.block_on(f.service.close_store(other)).unwrap();
    std::fs::remove_dir_all(f.dir.path().join("home.pimble")).unwrap();
    // A change elsewhere reads the board, and its stores, again.
    f.rt.block_on(f.service.move_node(store, bravo, f.write, Place::First)).unwrap();
    r.pump_until(&f, "the board read again", |r| {
        let t = r.text();
        t.find("Bravo").unwrap() < t.find("Charlie").unwrap()
    });
    let home = cell(r, &key(store, mount));
    let card = sortable(r, &key(store, charlie));
    fire(r, card, "data-ondragstart");
    let list = under(r, home, "kanban__cards").expect("the Home column's cards");
    over(700.0, 80.0, 650.0, 60.0, 240.0, 28.0);
    fire(r, list, "data-ondragover");
    let reason = under(r, list, "rinch-sortable__reason").expect("the list's reason slot");
    assert!(has_class(&r.doc.borrow(), list, "rinch-sortable--refused"));
    assert!(has_class(&r.doc.borrow(), reason, "rinch-sortable__reason--shown"));
    assert_eq!(r.doc.borrow().text_content(reason).as_deref(), Some(Refusal::MountNotHere.sentence()));
    fire(r, list, "data-ondrop");
    fire(r, card, "data-ondragend");
    // Nothing was asked of the server: no call waits, and the lists stand.
    assert!(r.calls.borrow().iter().all(|(_, c)| !format!("{c:?}").contains("Move")), "{:?}", r.calls.borrow());
    r.pump_until(&f, "the caret gone", |r| r.find(&|d, n| has_class(d, n, "rinch-sortable__reason--shown")).is_none());
    assert_eq!(children(&f, store, f.write), ["Bravo", "Alpha", "Charlie"]);
    r.instance.unmount();
}

/// Joe, 2026-11-23: a drop below a column's last card, or in the empty foot
/// of a column the row stretched, missed. The cards' list is the whole cell
/// (its padding and foot are the list's own), so a drag over the cell
/// anywhere but a card is a drag over the list, and with the pointer past
/// every card it lands last.
#[test]
fn a_drop_in_the_foot_of_a_column_lands_last() {
    if built_plugin("kanban_viewer").is_none() {
        return;
    }
    let f = fixture("kanban");
    let store = f.store;
    let (_alpha, _bravo, charlie) = f.rt.block_on(async {
        let a = f.service.create_node(store, Some(f.plan), "document", "Alpha").await.unwrap();
        let b = f.service.create_node(store, Some(f.plan), "document", "Bravo").await.unwrap();
        let c = f.service.create_node(store, Some(f.write), "document", "Charlie").await.unwrap();
        (a, b, c)
    });
    let running = mount(&f, Approval { stores: Approved::All, write: true }, "kanban_viewer", "kanban");
    let r = &running;
    r.pump_until(&f, "the board", |r| r.text().contains("Charlie"));

    let plan = cell(r, &key(store, f.plan));
    let list = under(r, plan, "kanban__cards").expect("the Plan column's cards");
    assert_eq!(r.doc.borrow().parent_node(list), Some(plan), "the list is the cell's own, not inside a box of it");

    let card = sortable(r, &key(store, charlie));
    fire(r, card, "data-ondragstart");
    // Over the list itself, below both cards: no card under the pointer.
    over(150.0, 600.0, 100.0, 60.0, 280.0, 560.0);
    fire(r, list, "data-ondragover");
    fire(r, card, "data-ondragmove");
    fire(r, list, "data-ondrop");
    fire(r, card, "data-ondragend");
    r.pump_until(&f, "the drop in the foot", |_| children(&f, store, f.plan) == ["Alpha", "Bravo", "Charlie"]);
    assert!(children(&f, store, f.write).is_empty());
    r.instance.unmount();
}

/// A kanban's column opened on its own (the `kanban-column` child viewer)
/// shows that column alone, its cards in order, with nothing to add beside
/// it; a card added there lands in it.
#[test]
fn a_column_opened_on_its_own_shows_as_that_column() {
    if built_plugin("kanban_viewer").is_none() {
        return;
    }
    let f = fixture("kanban");
    let store = f.store;
    f.rt.block_on(async {
        f.service.create_node(store, Some(f.plan), "document", "Alpha").await.unwrap();
        f.service.create_node(store, Some(f.plan), "document", "Bravo").await.unwrap();
        f.service.create_node(store, Some(f.write), "document", "Charlie").await.unwrap();
    });
    let running = mount_on(&f, Approval { stores: Approved::All, write: true }, "kanban_viewer", "kanban-column", f.plan);
    let r = &running;
    r.pump_until(&f, "the column", |r| r.text().contains("Bravo"));
    let text = r.text();
    assert!(text.contains("Plan") && text.contains("Alpha"), "the column's name and cards: {text}");
    assert!(!text.contains("Write it") && !text.contains("Charlie"), "no other column: {text}");
    assert!(!text.contains("+ Add column") && !text.contains("+ Add lane"), "nothing to add beside it: {text}");
    assert!(text.find("Alpha") < text.find("Bravo"), "cards in their order: {text}");
    r.instance.unmount();
}

fn lifted(r: &Running, card: DomId) -> bool {
    has_class(&r.doc.borrow(), card, "rinch-sortable__item--lifted")
}

#[test]
fn space_lifts_a_focused_card_but_not_from_a_field_and_enter_opens() {
    if built_plugin("kanban_viewer").is_none() {
        return;
    }
    let f = fixture("kanban");
    let store = f.store;
    let alpha = f.rt.block_on(f.service.create_node(store, Some(f.plan), "document", "Alpha")).unwrap();
    let running = mount(&f, Approval { stores: Approved::All, write: true }, "kanban_viewer", "kanban");
    let r = &running;
    r.pump_until(&f, "the board", |r| r.text().contains("Alpha"));
    let item = sortable(r, &key(store, alpha));
    let keys = |r: &Running| EventHandlerId(r.handler(sortable(r, &key(store, alpha)), "data-onkeydown"));

    // Enter on the focused card is not a lift key here: it stays the board's.
    r.doc.borrow_mut().focus_element(item);
    dispatch_key_handler(keys(r), &KeyEventData::new("Enter", "Enter"));
    assert!(!lifted(r, item));
    // Space on the card itself lifts it; Escape puts it down.
    assert!(dispatch_key_handler(keys(r), &KeyEventData::new(" ", "Space")));
    assert!(lifted(r, item));
    assert!(dispatch_key_handler(keys(r), &KeyEventData::new("Escape", "Escape")));
    assert!(!lifted(r, item));

    // A Space typed in the card's name field is the field's: the host names
    // the field as the key's target, and the card is not lifted.
    // A double-click on a card renames it.
    choose(r, "kanban__card", "Alpha");
    choose(r, "kanban__card", "Alpha");
    r.pump_until(&f, "the name field", |r| r.find(&|d, n| d.tag_name(n).as_deref() == Some("input")).is_some());
    let field = r.find(&|d, n| d.tag_name(n).as_deref() == Some("input")).unwrap();
    r.doc.borrow_mut().focus_element(field);
    let item = sortable(r, &key(store, alpha));
    assert!(!dispatch_key_handler(keys(r), &KeyEventData::new(" ", "Space")));
    assert!(!lifted(r, item));
    r.instance.unmount();
}

#[test]
fn a_drag_whose_card_a_remote_edit_redrew_ends_when_the_host_says() {
    if built_plugin("kanban_viewer").is_none() {
        return;
    }
    let f = fixture("kanban");
    let store = f.store;
    let (alpha, charlie) = f.rt.block_on(async {
        let a = f.service.create_node(store, Some(f.plan), "document", "Alpha").await.unwrap();
        let c = f.service.create_node(store, Some(f.write), "document", "Charlie").await.unwrap();
        (a, c)
    });
    let running = mount(&f, Approval { stores: Approved::All, write: true }, "kanban_viewer", "kanban");
    let r = &running;
    r.pump_until(&f, "the board", |r| r.text().contains("Charlie"));

    // Alpha is dragged over Charlie's upper half: the gap opens before Charlie.
    let card = sortable(r, &key(store, alpha));
    fire(r, card, "data-ondragstart");
    let target = sortable(r, &key(store, charlie));
    over(150.0, 110.0, 100.0, 100.0, 240.0, 40.0);
    fire(r, target, "data-ondragover");
    assert!(has_class(&r.doc.borrow(), target, "rinch-sortable__item--shifted"));

    // Someone renames Alpha meanwhile: its card is drawn again as a new node,
    // and the old one's `data-ondragend` has nowhere to go.
    f.rt.block_on(f.service.edit_node(store, alpha, "someone", |doc, now| doc.set_title("Alpha two", now))).unwrap();
    r.pump_until(&f, "the card drawn again", |r| r.text().contains("Alpha two"));
    assert_ne!(sortable(r, &key(store, alpha)), card, "the card is a new node");

    // The drag is cancelled (Escape): the target hears it leave, and the host
    // tells the plugin the drag ended. The gap closes and nothing moved.
    fire(r, target, "data-ondragleave");
    assert!(r.instance.drag_ended());
    assert!(!has_class(&r.doc.borrow(), target, "rinch-sortable__item--shifted"));
    assert_eq!(children(&f, store, f.plan), ["Alpha two"]);

    // A later drop over Charlie delivers only what that drag carries: a drag
    // of nothing (a drop with no drag start) moves nothing.
    over(150.0, 135.0, 100.0, 100.0, 240.0, 40.0);
    fire(r, target, "data-ondragover");
    fire(r, target, "data-ondrop");
    r.pump_until(&f, "a turn", |_| true);
    assert_eq!(children(&f, store, f.write), ["Charlie"]);
    r.instance.unmount();
}
