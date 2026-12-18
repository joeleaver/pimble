//! Pictures put on boards and made into nodes.

use super::*;
use super::pointers::broadcasts;

/// The next `PutBlob` sent, answered as stored at `size`.
pub(super) fn answer_put(store: AppStore, commands: &crossbeam_channel::Receiver<BackendCommand>, held: (StoreId, NodeId), n: u8, size: (u32, u32)) {
    let request_id = commands
        .try_iter()
        .find_map(|c| match c {
            BackendCommand::PutBlob { store_id, node_id, request_id, .. } => {
                assert_eq!((store_id, node_id), held, "stored as a write of the board's node");
                Some(request_id)
            }
            _ => None,
        })
        .expect("a picture is stored");
    let url = BlobUrl::parse(&format!("pimble-blob:00000000-0000-0000-0000-000000000001/{}", char::from(b'a' + n).to_string().repeat(25) + "a")).unwrap();
    assert!(stored(store, request_id, &Ok(StoredBlob { url, size: Some(size), notice: None })));
}

/// What pane 0 says of pictures that were not added.
pub(super) fn said(store: AppStore) -> String {
    store.pane(P[0]).not_added.get().map(|shown| shown.sentence()).unwrap_or_default()
}

pub(super) fn pictures_on(pane: PaneId) -> Vec<(Rect, String)> {
    with_session(pane, |s| {
        let snapshot = s.snapshot();
        snapshot.elements.iter().filter(|e| e.raw.kind.is_picture()).map(|e| (e.bounds, e.layer.clone())).collect()
    })
    .unwrap()
}

/// Pictures put on a board (contract section 1): stored one at a time as
/// writes of the board's node, then placed together in one edit and one
/// undo step, side by side in order, at one unit per pixel, centered in
/// the view, in a layer that takes them, and selected.
#[test]
fn pictures_go_on_a_board_side_by_side_in_one_step() {
    let (store, commands) = store_with_commands();
    let held = (StoreId::new(), NodeId::new());
    start(store, P[0], held.0, held.1, &whiteboard_bytes());
    with_session(P[0], |s| s.view.resize(1600, 1200));
    let center = with_session(P[0], |s| s.view.center()).unwrap();
    let _ = commands.try_iter().count();

    add_to_board(store, P[0], None, vec![(Some("a.png".into()), b"a".to_vec()), (None, b"b".to_vec())]);
    answer_put(store, &commands, held, 1, (400, 300));
    assert!(pictures_on(P[0]).is_empty(), "nothing is placed until the last is stored");
    answer_put(store, &commands, held, 2, (200, 100));
    let placed = pictures_on(P[0]);
    assert_eq!(placed.len(), 2);
    let (a, b) = (placed[0].0, placed[1].0);
    assert_eq!((a.w, a.h, b.w, b.h), (400.0, 300.0, 200.0, 100.0), "one unit per pixel");
    assert_eq!(b.x - a.right(), 16.0, "side by side, in order");
    assert!(((a.x + b.right()) / 2.0 - center.x).abs() < 0.01, "centered in the view");
    assert!((a.y + a.h / 2.0 - center.y).abs() < 0.01 && (b.y + b.h / 2.0 - center.y).abs() < 0.01);
    let unlocked = with_session(P[0], |s| !s.snapshot().layer(&placed[0].1).unwrap().locked).unwrap();
    assert!(unlocked, "in a layer that takes them, so they can be moved");
    assert_eq!(with_session(P[0], |s| s.selected.len()).unwrap(), 2);
    assert_eq!(broadcasts(&commands), 1, "one applyEdit");
    assert_eq!(untracked(|| store.board_tool.get()), Tool::Select);

    tools::undo(store, P[0], false);
    assert!(pictures_on(P[0]).is_empty(), "one undo step");
    stop(store, P[0]);
}

/// A picture dropped at a point is centered there; one larger than the
/// view is scaled down to fit it; an image node's board takes pictures
/// beside its own, above its locked picture layer.
#[test]
fn a_dropped_picture_lands_where_it_was_dropped_and_fits_the_view() {
    let (store, commands) = store_with_commands();
    let held = (StoreId::new(), NodeId::new());
    let url = BlobUrl::parse("pimble-blob:00000000-0000-0000-0000-000000000001/aaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
    let mut doc = NodeDoc::new();
    doc.init(node_types::BOARD, "Shot", None, "2026-10-09T10:00:00.000Z").unwrap();
    doc.apply_update(&new_board(Some((&url, 640, 480))).unwrap()).unwrap();
    start(store, P[0], held.0, held.1, &doc.save());
    with_session(P[0], |s| s.view.resize(800, 600));
    let _ = commands.try_iter().count();

    let at = with_session(P[0], |s| s.view.screen_to_board(100.0, 200.0)).unwrap();
    add_to_board(store, P[0], Some((100.0, 200.0)), vec![(None, b"a".to_vec())]);
    answer_put(store, &commands, held, 1, (40, 20));
    let placed = pictures_on(P[0]);
    assert_eq!(placed.len(), 2, "beside the image's own picture");
    let new = placed.iter().find(|(r, _)| r.w == 40.0).expect("at its own size").0;
    assert!((new.x + 20.0 - at.x).abs() < 0.01 && (new.y + 10.0 - at.y).abs() < 0.01, "centered on the drop");

    add_to_board(store, P[0], None, vec![(None, b"big".to_vec())]);
    answer_put(store, &commands, held, 2, (8000, 1000));
    let view_w = with_session(P[0], |s| {
        let a = s.view.screen_to_board(0.0, 0.0);
        let b = s.view.screen_to_board(800.0, 600.0);
        b.x - a.x
    })
    .unwrap();
    let big = pictures_on(P[0]).into_iter().map(|(r, _)| r).find(|r| r.w > 40.0 && r.w != 640.0).unwrap();
    assert!((big.w - view_w * 0.9).abs() < 0.5, "scaled down to fit the view: {} of {view_w}", big.w);
    assert!((big.w / big.h - 8.0).abs() < 0.01, "its proportions kept");
    stop(store, P[0]);
}

/// A board this device may only read takes no pictures, and stores none.
#[test]
fn a_read_only_board_takes_no_pictures() {
    let (store, commands) = store_with_commands();
    let held = (StoreId::new(), NodeId::new());
    start(store, P[0], held.0, held.1, &whiteboard_bytes());
    let mut node = pimble_core::Node::new(node_types::BOARD);
    node.id = held.1;
    node.access = pimble_core::StoreAccess::Read;
    store.upsert_node(held.0, &node);
    let _ = commands.try_iter().count();
    add_to_board(store, P[0], None, vec![(None, b"a".to_vec())]);
    assert!(commands.try_iter().all(|c| !matches!(c, BackendCommand::PutBlob { .. })));
    assert_eq!(said(store), "The picture was not added. You can read this, not change it.");
    assert!(pictures_on(P[0]).is_empty());
    stop(store, P[0]);
}

/// A board closed (or showing another node) before its pictures were
/// stored gets none of them, with a sentence.
#[test]
fn pictures_for_a_board_that_closed_are_not_placed() {
    let (store, commands) = store_with_commands();
    let held = (StoreId::new(), NodeId::new());
    start(store, P[0], held.0, held.1, &whiteboard_bytes());
    let _ = commands.try_iter().count();
    add_to_board(store, P[0], None, vec![(None, b"a".to_vec())]);
    stop(store, P[0]);
    let other = (StoreId::new(), NodeId::new());
    start(store, P[0], other.0, other.1, &whiteboard_bytes());
    answer_put(store, &commands, held, 1, (40, 20));
    assert!(pictures_on(P[0]).is_empty());
    assert_eq!(said(store), "The picture was not added. The canvas was closed before the picture was ready.");
    stop(store, P[0]);
}

#[test]
fn image_titles_come_from_file_names() {
    assert_eq!(image_title(Some("/tmp/Screenshot 1.png")), "Screenshot 1");
    assert_eq!(image_title(None), "Picture");
    assert_eq!(image_title(Some(".png")), ".png");
}
