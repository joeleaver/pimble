//! The board view's tests: collaboration here, the rest by subject.

use super::*;
use crate::protocol::{BackendEvent, BackendHandle};
use crossbeam_channel::bounded;

const P: [PaneId; MAX_PANES] = PaneId::ALL;

fn store_with_commands() -> (AppStore, crossbeam_channel::Receiver<BackendCommand>) {
    let store = AppStore::new();
    let (cmd_tx, cmd_rx) = bounded::<BackendCommand>(256);
    let (_event_tx, event_rx) = bounded::<BackendEvent>(1);
    store.backend.set(Some(BackendHandle { cmd_tx: cmd_tx.into(), event_rx }));
    (store, cmd_rx)
}

fn whiteboard_bytes() -> Vec<u8> {
    let mut doc = NodeDoc::new();
    doc.init(node_types::BOARD, "Whiteboard", None, "2026-10-09T10:00:00.000Z").unwrap();
    doc.apply_update(&new_board(None).unwrap()).unwrap();
    doc.save()
}

fn texts(pane: PaneId) -> usize {
    with_session(pane, |s| s.view.snapshot().elements.len()).unwrap()
}

/// The same board in two panes (the editors' rule, docs/SPLIT_VIEW_CONTRACT.md):
/// an edit in one reaches the other and goes to the server once; a
/// peer's update reaches both; the node is subscribed once and let go
/// of when the last pane does.
#[test]
fn the_same_board_in_two_panes_stays_in_step() {
    let (store, commands) = store_with_commands();
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    let bytes = whiteboard_bytes();
    start(store, P[0], store_id, node_id, &bytes);
    start(store, P[1], store_id, node_id, &bytes);
    // Both panes reconcile; the node's changes come on its store's
    // subscription, never one of its own.
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert_eq!(sent.iter().filter(|c| matches!(c, BackendCommand::ReconcileNodeContent { .. })).count(), 2);

    let id = local_edit(store, P[0], |t| t.add_element(NewElement::stroke(Kind::Pen, vec![[0.0, 0.0, 0.5], [10.0, 10.0, 0.5]])));
    assert!(id.is_some());
    assert_eq!(texts(P[0]), 1);
    assert_eq!(texts(P[1]), 1, "handed across");
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert_eq!(sent.iter().filter(|c| matches!(c, BackendCommand::BroadcastChanges { .. })).count(), 1);

    // A peer's stroke arrives as `RemoteChanges` would bring it.
    let mut peer = NodeDoc::load(&bytes).unwrap();
    let before = peer.state_vector();
    let peer_board = Board::of_node(&peer);
    peer_board
        .add_element(Stamp::new(None, "2026-10-09T10:00:01.000Z"), NewElement::stroke(Kind::Pen, vec![[5.0, 5.0, 0.5]]))
        .unwrap();
    let delta = peer.diff_since(&before).unwrap();
    peer.apply_update(&delta).unwrap();
    apply_remote(store, store_id, node_id, &delta);
    assert_eq!(texts(P[0]), 2);
    assert_eq!(texts(P[1]), 2);

    // Undo is this pane's own: it takes back the first stroke, never the peer's.
    tools::undo(store, P[0], false);
    assert_eq!(texts(P[0]), 1);
    assert_eq!(texts(P[1]), 1);

    stop(store, P[0]);
    assert_eq!(store.panes_boarding(store_id, node_id), vec![P[1]]);
    stop(store, P[1]);
    assert!(!store.is_editing(store_id, node_id));
}

/// An image node's board: the picture at one unit per pixel in a locked
/// layer of its own, and a layer above it to draw in.
#[test]
fn an_image_board_holds_its_picture_in_a_locked_layer() {
    let url = BlobUrl::parse("pimble-blob:00000000-0000-0000-0000-000000000001/aaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
    let mut doc = NodeDoc::new();
    doc.init(node_types::BOARD, "Shot", None, "2026-10-09T10:00:00.000Z").unwrap();
    doc.apply_update(&new_board(Some((&url, 640, 480))).unwrap()).unwrap();
    let snapshot = Board::of_node(&doc).snapshot();
    assert_eq!(snapshot.layers.len(), 2);
    let picture = &snapshot.elements[0];
    assert!(snapshot.layer(&picture.layer).unwrap().locked);
    assert_eq!(picture.bounds, Rect::new(0.0, 0.0, 640.0, 480.0));
    assert!(!snapshot.top_layer().unwrap().locked, "new marks go above, into a layer that takes them");
    assert_eq!(snapshot.markup_count(), 0);
}

mod editing;
mod paint_layers;
mod paint_pictures;
mod paths;
mod picture_failures;
mod pictures;
mod pointers;
mod vector;
