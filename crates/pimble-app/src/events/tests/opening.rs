//! A pane waiting for the document it opens (docs/STRUCTURE_INDEX_CONTRACT.md
//! section 4.4, `pane_view::opening`): a late answer, one answer for two
//! panes, the node already shown, an answer that is an error, and the
//! keyboard of "Open in Split View".

use super::*;
use crate::pane_view::opening;
use crate::panes::PaneId;

const P: [PaneId; 4] = PaneId::ALL;

/// A document node whose text is `text` (none: a note nothing was ever
/// written to), held by the explorer as a row (its entry, no content).
fn a_note(store: AppStore, store_id: StoreId, title: &str, text: Option<&str>) -> Node {
    let mut node = Node::document(title);
    if let Some(text) = text {
        let mut doc = pimble_crdt::NodeDoc::new();
        doc.init("document", title, None, "2026-12-09T00:00:00Z").unwrap();
        doc.replace_plain_text(text).unwrap();
        node.content = doc.save();
    }
    store.upsert_entry(store_id, node.entry());
    node
}

fn value(store_id: StoreId, node: &Node) -> String {
    format!("node_{store_id}_{}", node.id)
}

fn tree() -> UseTreeReturn {
    UseTreeReturn::new(UseTreeOptions::default())
}

fn asks_for(commands: &[BackendCommand], node: NodeId) -> usize {
    commands.iter().filter(|c| matches!(c, BackendCommand::GetNode { node_id, .. } if *node_id == node)).count()
}

fn editing(store: AppStore, pane: PaneId) -> Option<NodeId> {
    untracked(|| store.pane(pane).active_edit.get()).map(|e| e.node_id)
}

fn text_in(pane: PaneId) -> String {
    let held = crate::editor::editor(pane).collab_snapshot().expect("the editor holds a document");
    pimble_crdt::NodeDoc::text_of(&held).trim().to_string()
}

/// A second row chosen before the first one's answer came: the late answer
/// opens nothing in the pane, which waits for the second, and the second's
/// answer opens it.
#[test]
fn a_late_answer_does_not_open_in_a_pane_chosen_again() {
    let (store, events, commands) = store_with_events();
    let store_id = StoreId::new();
    let first = a_note(store, store_id, "First", Some("The first note."));
    let second = a_note(store, store_id, "Second", Some("The second note."));
    let pane = store.focused();

    crate::app::open_node(store, tree(), value(store_id, &first));
    crate::app::open_node(store, tree(), value(store_id, &second));
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert_eq!((asks_for(&sent, first.id), asks_for(&sent, second.id)), (1, 1));
    assert_eq!(opening::waiting(store, pane), Some((store_id, second.id)));

    events.send(BackendEvent::NodeLoaded { store_id, node: first.clone() }).unwrap();
    pump(store);
    assert_eq!(editing(store, pane), None, "the first note's answer does not open in the pane");
    assert!(!untracked(|| store.pane(pane).show_editor.get()));
    assert_eq!(opening::waiting(store, pane), Some((store_id, second.id)), "it still waits for the second");

    events.send(BackendEvent::NodeLoaded { store_id, node: second.clone() }).unwrap();
    pump(store);
    assert_eq!(editing(store, pane), Some(second.id));
    assert!(untracked(|| store.pane(pane).show_editor.get()));
    assert_eq!(text_in(pane), "The second note.");
    assert_eq!(opening::waiting(store, pane), None);
}

/// Two panes choosing one note before it came: it is asked for once, the
/// answer starts the first pane's session, and the second joins that
/// session from its snapshot rather than hosting the answer of its own (for
/// a note nothing was ever written to, two hosts would merge into two
/// paragraphs).
#[test]
fn two_panes_waiting_on_one_note_take_one_answer() {
    let (store, events, commands) = store_with_events();
    let store_id = StoreId::new();
    let note = a_note(store, store_id, "Empty", None);
    let tree = tree();

    crate::app::open_node_in(store, tree, P[0], value(store_id, &note));
    crate::app::open_node_in(store, tree, P[1], value(store_id, &note));
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert_eq!(asks_for(&sent, note.id), 1, "one answer serves both panes");

    events.send(BackendEvent::NodeLoaded { store_id, node: note.clone() }).unwrap();
    pump(store);
    assert_eq!((editing(store, P[0]), editing(store, P[1])), (Some(note.id), Some(note.id)));
    let first = crate::editor::editor(P[0]).collab_state_vector().expect("the first pane holds a session");
    let second = crate::editor::editor(P[1]).collab_state_vector().expect("the second pane holds a session");
    assert_eq!(first, second, "the second pane joined the first's session");
}

/// Choosing the note (or theme) a pane already shows leaves it as it is:
/// nothing is asked, the session goes on.
#[test]
fn choosing_what_a_pane_shows_keeps_its_session() {
    let (store, events, commands) = store_with_events();
    let store_id = StoreId::new();
    let note = a_note(store, store_id, "Plans", Some("Paint the shed."));
    let pane = store.focused();
    crate::app::open_node(store, tree(), value(store_id, &note));
    events.send(BackendEvent::NodeLoaded { store_id, node: note.clone() }).unwrap();
    pump(store);
    assert_eq!(editing(store, pane), Some(note.id));
    let before = crate::editor::editor(pane).collab_state_vector();
    let _ = commands.try_iter().count();

    crate::app::open_node(store, tree(), value(store_id, &note));
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert_eq!(asks_for(&sent, note.id), 0, "nothing is asked for");
    assert!(!sent.iter().any(|c| matches!(c, BackendCommand::ReconcileNodeContent { .. })), "no session starts again: {sent:?}");
    assert_eq!(editing(store, pane), Some(note.id));
    assert!(untracked(|| store.pane(pane).show_editor.get()), "the text stays shown");
    assert_eq!(opening::waiting(store, pane), None);
    assert_eq!(crate::editor::editor(pane).collab_state_vector(), before);

    let theme = Node::new(pimble_core::node_types::THEME);
    store.upsert_entry(store_id, theme.entry());
    crate::app::open_node(store, tree(), value(store_id, &theme));
    assert!(untracked(|| store.pane(pane).show_theme.get()));
    let _ = commands.try_iter().count();
    crate::app::open_node(store, tree(), value(store_id, &theme));
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert!(!sent.iter().any(|c| matches!(c, BackendCommand::Themes(_))), "the theme editor does not start again: {sent:?}");
    assert!(untracked(|| store.pane(pane).show_theme.get()));
}

/// Another note chosen: the pane keeps showing the text it showed, its
/// session ended, until the answer. An answer that is an error says so in
/// the pane, and the note is asked for again when its store is heard from
/// again; that answer opens it.
#[test]
fn a_note_that_could_not_be_opened_says_so_and_opens_when_it_can() {
    let (store, events, commands) = store_with_events();
    let store_id = StoreId::new();
    let shown = a_note(store, store_id, "Shown", Some("What the pane showed."));
    let wanted = a_note(store, store_id, "Plans", Some("Paint the shed."));
    let pane = store.focused();
    crate::app::open_node(store, tree(), value(store_id, &shown));
    events.send(BackendEvent::NodeLoaded { store_id, node: shown.clone() }).unwrap();
    pump(store);

    crate::app::open_node(store, tree(), value(store_id, &wanted));
    assert!(untracked(|| store.pane(pane).show_editor.get()), "the pane does not blank while it waits");
    assert_eq!(editing(store, pane), None, "the text it keeps has no session: nothing typed reaches it");
    assert_eq!(opening::waiting(store, pane), Some((store_id, wanted.id)));

    let message = "Pimble's server is not connected; try again in a moment.";
    events.send(BackendEvent::NodeNotLoaded { store_id, node_id: wanted.id, message: message.into() }).unwrap();
    pump(store);
    assert!(!untracked(|| store.pane(pane).show_editor.get()), "the text it kept goes");
    assert_eq!(untracked(|| opening::failure(store, pane)), Some(format!("Plans could not be opened: {message}")));
    assert!(store.notice.get().is_empty(), "said once, where the note would be");
    let _ = commands.try_iter().count();

    events.send(BackendEvent::Resynced { store_id }).unwrap();
    pump(store);
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert_eq!(asks_for(&sent, wanted.id), 1, "asked for again");
    assert_eq!(untracked(|| opening::failure(store, pane)), None);
    assert_eq!(opening::waiting(store, pane), Some((store_id, wanted.id)));

    events.send(BackendEvent::NodeLoaded { store_id, node: wanted.clone() }).unwrap();
    pump(store);
    assert_eq!(editing(store, pane), Some(wanted.id));
    assert_eq!(text_in(pane), "Paint the shed.");
}

/// "Open in Split View": the new pane takes the focus before its view
/// exists, so the keyboard goes to its editor when the answer starts it.
/// A note opened afterwards from the tree leaves the keyboard where it is.
#[test]
fn open_in_split_view_gives_the_new_pane_the_keyboard_once_its_view_starts() {
    let (store, events, _commands) = store_with_events();
    let store_id = StoreId::new();
    let note = a_note(store, store_id, "Plans", Some("Paint the shed."));
    let other = a_note(store, store_id, "Other", Some("Another note."));
    crate::pane_view::keyboard_follows_focus(store);
    let _ = crate::pane_view::take_given();

    crate::app::open_in_split(store, tree(), value(store_id, &note));
    let new = store.focused();
    assert_ne!(new, P[0], "the new half has the focus");
    assert!(!crate::pane_view::take_given().contains(&(new, true)), "no editor to give the keyboard to yet");

    events.send(BackendEvent::NodeLoaded { store_id, node: note.clone() }).unwrap();
    pump(store);
    assert_eq!(editing(store, new), Some(note.id));
    assert_eq!(crate::pane_view::take_given(), vec![(new, true)], "its editor takes the keyboard");

    crate::app::open_node(store, tree(), value(store_id, &other));
    events.send(BackendEvent::NodeLoaded { store_id, node: other.clone() }).unwrap();
    pump(store);
    assert_eq!(editing(store, new), Some(other.id));
    assert_eq!(crate::pane_view::take_given(), Vec::new(), "opened from the tree, the keyboard stays in the tree");
}
