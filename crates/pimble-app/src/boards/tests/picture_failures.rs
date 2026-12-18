//! Pictures for a canvas, or for a canvas node, that were not added
//! (`crate::pictures::failures`): each is said in the pane, never lost.

use super::paint_layers::op_kinds;
use super::paint_pictures::{answer_puts, png_of, puts};
use super::pictures::{pictures_on, said};
use super::*;

const REFUSED: &str = "The disk said no.";

fn refused() -> Result<StoredBlob, String> {
    Err(REFUSED.to_string())
}

fn canvas(store: AppStore) -> (StoreId, NodeId) {
    let held = (StoreId::new(), NodeId::new());
    start(store, P[0], held.0, held.1, &whiteboard_bytes());
    with_session(P[0], |s| s.view.resize(1600, 1200));
    held
}

/// Of several pictures for a canvas, one that cannot be stored is said and
/// the others still go on; the next one is never held up.
#[test]
fn a_picture_the_store_refuses_leaves_the_others() {
    let (store, commands) = store_with_commands();
    canvas(store);
    let _ = commands.try_iter().count();
    let png = png_of(4, 4, [1, 2, 3, 255]);
    add_to_board(store, P[0], None, vec![(None, png.clone()), (None, png)]);
    let first = puts(&commands);
    crate::pictures::answered(store, first[0].0, &refused());
    assert_eq!(said(store), format!("The picture was not added. {REFUSED}"));
    let second = puts(&commands);
    answer_puts(store, &second);
    assert_eq!(pictures_on(P[0]).len(), 1);
    stop(store, P[0]);
}

/// No canvas in the pane, or a locked layer picked: nothing is stored.
#[test]
fn a_canvas_that_takes_no_picture_says_why() {
    let (store, commands) = store_with_commands();
    add_to_board(store, P[0], None, vec![(None, b"a".to_vec())]);
    assert_eq!(said(store), format!("The picture was not added. {CANVAS_CLOSED}"));
    crate::pictures::forget(store, P[0]);

    canvas(store);
    let layer = tools::target_layer(store, P[0]).unwrap();
    store.pane(P[0]).board_ui.layer.set(Some(layer.clone()));
    local_edit(store, P[0], |t| t.set_layer_locked(&layer, true));
    let _ = commands.try_iter().count();
    store.notice.set(String::new());
    add_to_board(store, P[0], None, vec![(None, b"a".to_vec()), (None, b"b".to_vec())]);
    assert!(said(store).starts_with("2 pictures were not added. ") && said(store).contains("locked"), "{}", said(store));
    assert!(store.notice.get().is_empty(), "said in one place");
    assert!(puts(&commands).is_empty());
    stop(store, P[0]);
}

/// The layer was locked while the picture was being stored.
#[test]
fn a_picture_for_a_layer_locked_meanwhile_is_said() {
    let (store, commands) = store_with_commands();
    canvas(store);
    let layer = tools::target_layer(store, P[0]).unwrap();
    store.pane(P[0]).board_ui.layer.set(Some(layer.clone()));
    let _ = commands.try_iter().count();
    add_to_board(store, P[0], None, vec![(None, png_of(4, 4, [1, 2, 3, 255]))]);
    local_edit(store, P[0], |t| t.set_layer_locked(&layer, true));
    answer_puts(store, &puts(&commands));
    assert!(said(store).contains("locked"), "{}", said(store));
    assert!(pictures_on(P[0]).is_empty());
    stop(store, P[0]);
}

/// A file that is no picture, one that cannot be read, and a picture.
#[test]
fn files_for_a_canvas_are_all_answered() {
    let (store, commands) = store_with_commands();
    canvas(store);
    let _ = commands.try_iter().count();
    let dir = tempfile::tempdir().unwrap();
    let (text, gone, picture) = (dir.path().join("a.txt"), dir.path().join("gone.png"), dir.path().join("b.png"));
    std::fs::write(&text, b"words").unwrap();
    std::fs::write(&picture, png_of(4, 4, [1, 2, 3, 255])).unwrap();
    add_image_files(store, Dest::Board(P[0], None), vec![text, gone, picture]);
    assert_eq!(said(store), format!("2 pictures were not added. The file is not there any more. {NOT_A_PICTURE}"));
    assert_eq!(puts(&commands).len(), 1);
    stop(store, P[0]);
}

/// A picture placed in a paint layer: more than one at a time, one that is
/// no picture, one the store refuses, and one whose canvas closed.
#[test]
fn a_placed_picture_that_fails_is_said() {
    let (store, commands) = store_with_commands();
    canvas(store);
    store.board_tool.set(Tool::Brush);
    let _ = commands.try_iter().count();
    let png = png_of(8, 8, [30, 60, 220, 255]);

    add_to_board(store, P[0], None, vec![(None, png.clone()), (None, png.clone())]);
    assert!(paint_place::placing(P[0]));
    assert!(said(store).starts_with("The picture was not added. A paint layer takes one"), "{}", said(store));
    crate::pictures::forget(store, P[0]);

    paint_select::commit(store, P[0]);
    crate::pictures::answered(store, puts(&commands)[0].0, &refused());
    assert_eq!(said(store), format!("The picture was not added. {REFUSED}"));
    assert_eq!(untracked(|| store.pane(P[0]).board_ui.rasterizing.get()), None, "no longer placing");
    assert!(op_kinds().is_empty());
    crate::pictures::forget(store, P[0]);

    add_to_board(store, P[0], None, vec![(None, b"words".to_vec())]);
    assert_eq!(said(store), format!("The picture was not added. {NOT_A_PICTURE}"));
    crate::pictures::forget(store, P[0]);

    add_to_board(store, P[0], None, vec![(None, png)]);
    paint_select::commit(store, P[0]);
    let sent = puts(&commands);
    stop(store, P[0]);
    answer_puts(store, &sent);
    assert_eq!(said(store), format!("The picture was not added. {CANVAS_CLOSED}"));
}

/// A canvas node for a picture: its picture is stored, then the node is made,
/// and either can fail. Another request's failure is not a picture's.
#[test]
fn a_picture_whose_canvas_is_not_made_is_said() {
    let (store, commands) = store_with_commands();
    let (store_id, parent) = (StoreId::new(), NodeId::new());
    let png = png_of(4, 4, [1, 2, 3, 255]);
    let made = |commands: &crossbeam_channel::Receiver<BackendCommand>| {
        commands
            .try_iter()
            .find_map(|c| match c {
                BackendCommand::CreateNode { init: Some(init), .. } => init.request,
                _ => None,
            })
            .expect("a canvas is asked for")
    };
    add_image_nodes(store, store_id, parent, vec![(None, png.clone())]);
    answer_puts(store, &puts(&commands));
    let request = made(&commands);
    assert!(node_not_created(store, request, REFUSED));
    assert_eq!(said(store), format!("The picture was not added. {REFUSED}"));

    crate::pictures::forget(store, P[0]);
    assert!(!node_not_created(store, request, REFUSED), "nothing waits for it any more");
    assert_eq!(said(store), "");

    add_image_nodes(store, store_id, parent, vec![(None, png.clone())]);
    crate::pictures::answered(store, puts(&commands)[0].0, &refused());
    assert_eq!(said(store), format!("The picture was not added. {REFUSED}"));

    // No answer comes for the canvas: its timer says so. One that was made
    // is not failed by its timer.
    crate::pictures::forget(store, P[0]);
    add_image_nodes(store, store_id, parent, vec![(None, png.clone())]);
    answer_puts(store, &puts(&commands));
    let request = made(&commands);
    crate::boards::nodes::not_made(store, request, crate::pictures::NO_ANSWER);
    assert_eq!(said(store), format!("The picture was not added. {}", crate::pictures::NO_ANSWER));
    crate::pictures::forget(store, P[0]);
    add_image_nodes(store, store_id, parent, vec![(None, png)]);
    answer_puts(store, &puts(&commands));
    let request = made(&commands);
    crate::boards::node_created(request);
    crate::boards::nodes::not_made(store, request, crate::pictures::NO_ANSWER);
    assert_eq!(said(store), "");
}
