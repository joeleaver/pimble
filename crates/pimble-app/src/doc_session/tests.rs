//! Typing, and what others type, through a burst between the window and its
//! backend (`protocol::channels`): all of it arrives, in order. Until
//! 2026-12-17 the queues dropped what did not fit, and a dropped edit was
//! lost unless its pane was still open at the next reconcile.

use super::*;
use crate::editor::{doc_text, editor, start_editing, stop_editing};
use crate::panes::PaneId;
use crate::protocol::{channels, BackendEvent, BackendSide};
use crate::rinch_editor::{create_editor, EditorHandle};
use pimble_crdt::NodeDoc;
use rinch::prelude::{UseTreeOptions, UseTreeReturn};
use rinch_editor_core::{Pos, Selection};

const PANE: PaneId = PaneId::ALL[0];
/// Longer than either queue ever was.
const BURST: usize = 3000;

/// A window over the app's own queues, whose backend is this test.
fn window() -> (AppStore, BackendSide) {
    let store = AppStore::new();
    let (handle, side) = channels();
    store.backend.set(Some(handle));
    (store, side)
}

fn type_at_end(handle: &EditorHandle, text: &str) {
    let end = handle.doc().content_size().saturating_sub(1);
    handle.set_selection(Selection::cursor(Pos(end)));
    assert!(handle.insert_text(text));
}

/// Take every command that waits, as the server takes them: each write of
/// `node_id` merged in the order it was sent, none of them waiting there for
/// one that never came.
fn serve(side: &BackendSide, node_id: NodeId, server: &mut NodeDoc) {
    for cmd in side.commands.try_iter() {
        match cmd {
            BackendCommand::ApplyUpdate { node_id: n, update, .. } | BackendCommand::BroadcastChanges { node_id: n, update, .. } if n == node_id => {
                server.apply_update(&update).unwrap();
                assert!(server.missing().is_none(), "an edit before this one never arrived");
            }
            _ => {}
        }
    }
}

/// A person types while the backend is busy and reads pile up in front of
/// every letter, then closes the note: the server has all they typed.
#[test]
fn what_is_typed_during_a_burst_of_reads_reaches_the_server() {
    let (store, side) = window();
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    let mut server = NodeDoc::new();
    start_editing(store, PANE, store_id, node_id, &[]);
    serve(&side, node_id, &mut server);

    let typed = "typed while a share arrives";
    for letter in typed.chars() {
        for _ in 0..BURST / typed.len() {
            store.send(BackendCommand::GetNode { store_id, node_id: NodeId::new() });
        }
        type_at_end(&editor(PANE), &letter.to_string());
    }
    assert!(side.commands.len() >= BURST, "nothing was dropped from in front of them either");
    stop_editing(store, PANE);

    serve(&side, node_id, &mut server);
    assert_eq!(server.text().trim_end(), typed);
}

/// Someone else types while this window is busy drawing and a sync announces
/// thousands of changes: the note shows all they typed, in order, and the
/// window has nothing to ask for again.
#[test]
fn what_others_type_during_a_burst_of_changes_reaches_the_window() {
    let (store, side) = window();
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    start_editing(store, PANE, store_id, node_id, &[]);
    type_at_end(&editor(PANE), "Mine. ");

    let peer = create_editor();
    let typed = std::rc::Rc::new(std::cell::RefCell::new(Vec::<Vec<u8>>::new()));
    let out = typed.clone();
    peer.start_collaboration_guest(&editor(PANE).collab_snapshot().unwrap(), move |update| out.borrow_mut().push(update)).unwrap();

    let theirs = "Theirs, typed meanwhile.";
    for letter in theirs.chars() {
        for _ in 0..BURST / theirs.len() {
            assert!(side.events.send(BackendEvent::NodeContentUpdated { store_id, node_id: NodeId::new() }));
        }
        type_at_end(&peer, &letter.to_string());
        for update in typed.borrow_mut().drain(..) {
            side.events.send(BackendEvent::RemoteChanges { store_id, node_id, update });
        }
    }

    let tree = UseTreeReturn::new(UseTreeOptions::default());
    while crate::events::process_backend_events(store, tree) {}
    assert_eq!(doc_text(&editor(PANE)), format!("Mine. {theirs}"));
    stop_editing(store, PANE);
}
