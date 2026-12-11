//! What a board's watch hears (`Board::watch`): it observes the root map the
//! board lives under, so it must pass over writes beside the board (another
//! picture's board in the same text, a sheet, a plugin's data) and take
//! the board itself being replaced or removed as a change of everything.

use pimble_board::*;
use pimble_crdt::NodeDoc;
use yrs::{Map, MapPrelim, MapRef, Transact};

const T0: &str = "2026-12-11T10:00:00.000Z";

fn sam() -> Author {
    Author::new("sub-sam", "sam")
}

fn note() -> NodeDoc {
    let mut doc = NodeDoc::new();
    doc.init("document", "Note", None, T0).unwrap();
    doc
}

/// A board in a note's text, created, with a watch that has heard nothing
/// yet.
fn watched(doc: &NodeDoc, board_id: &str) -> (Board, BoardWatch) {
    let board = Board::in_text(doc, board_id);
    let author = sam();
    board.create(Stamp::new(Some(&author), T0)).unwrap();
    let watch = board.watch().expect("the board exists");
    assert!(watch.take().is_empty());
    (board, watch)
}

#[test]
fn writes_beside_the_board_are_not_its_changes() {
    let mut doc = note();
    let (_board, watch) = watched(&doc, "a");
    let author = sam();
    let stamp = Stamp::new(Some(&author), T0);

    // Another picture's board in the same text, made and then drawn on.
    let other = Board::in_text(&doc, "b");
    other.create(stamp).unwrap();
    other.add_element(stamp, NewElement::new(Kind::Step, Geom::Anchor(Point::new(1.0, 2.0)))).unwrap();
    assert!(watch.take().is_empty(), "another board in the same text");

    // A plugin's data and a sheet beside it, set and then changed.
    doc.set_data("kanban", &serde_json::json!({ "columns": ["To do", "Done"] })).unwrap();
    doc.set_data("sheet", &serde_json::json!({ "rows": [{ "a": 1 }] })).unwrap();
    doc.set_data("kanban", &serde_json::json!({ "columns": ["To do"] })).unwrap();
    assert!(watch.take().is_empty(), "plugin data and a sheet");

    // The same arriving from a peer.
    let mut peer = NodeDoc::load(&doc.save()).unwrap();
    let sv = doc.state_vector();
    peer.set_data("kanban", &serde_json::json!({ "columns": [] })).unwrap();
    Board::in_text(&peer, "b").add_element(stamp, NewElement::new(Kind::Step, Geom::Anchor(Point::new(3.0, 4.0)))).unwrap();
    doc.apply_update(&peer.diff_since(&sv).unwrap()).unwrap();
    assert!(watch.take().is_empty(), "a peer's writes beside the board");
}

#[test]
fn replacing_or_removing_the_board_changes_everything() {
    let doc = note();
    let (board, watch) = watched(&doc, "a");
    let key = text_board_key("a");

    doc.data_root().insert(&mut doc.ydoc().transact_mut(), key.clone(), MapPrelim::default());
    assert!(watch.take().all, "the board replaced by another map");
    assert!(board.exists());

    doc.data_root().remove(&mut doc.ydoc().transact_mut(), &key);
    assert!(watch.take().all, "the board removed");
    assert!(!board.exists());
}

/// A board two maps down: replacing the map that holds it is a change of
/// everything; a write beside it in that map is not.
#[test]
fn a_map_on_the_way_to_the_board_replaced_changes_everything() {
    let doc = note();
    let board = Board::new(doc.ydoc().clone(), doc.data_root(), &["holder", "board"]);
    let author = sam();
    board.create(Stamp::new(Some(&author), T0)).unwrap();
    let watch = board.watch().expect("the board exists");
    watch.take();

    let holder: MapRef = {
        let txn = doc.ydoc().transact();
        match doc.data_root().get(&txn, "holder") {
            Some(yrs::Out::YMap(map)) => map,
            other => panic!("the holder is a map, not {other:?}"),
        }
    };
    holder.insert(&mut doc.ydoc().transact_mut(), "beside", "x");
    assert!(watch.take().is_empty(), "a key beside the board in the map that holds it");

    doc.data_root().insert(&mut doc.ydoc().transact_mut(), "holder", MapPrelim::default());
    assert!(watch.take().all, "the map that holds the board replaced");
    assert!(!board.exists());
}
