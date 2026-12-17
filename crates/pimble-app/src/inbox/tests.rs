//! The Inbox's words, unread counts and names, and opening a notice.

use super::*;

fn notice(kind: NoticeKind, discussion: Option<NodeId>, snippet: &str) -> Notice {
    Notice { id: "n".into(), kind, from: "joe".into(), from_name: "Joe".into(), store: StoreId::new(), node: NodeId::new(), discussion, anchor: Some("m1".into()), snippet: snippet.into(), at: "2026-11-23T10:00:00.000Z".into(), count: 0 }
}

#[test]
fn a_notice_says_who_and_what() {
    assert_eq!(title_of(&notice(NoticeKind::Mention, None, "")), "Joe mentioned you");
    assert_eq!(title_of(&notice(NoticeKind::Mention, Some(NodeId::new()), "")), "Joe mentioned you in a discussion");
    assert_eq!(title_of(&notice(NoticeKind::Reply, Some(NodeId::new()), "")), "Joe replied in a discussion");
    let mut nameless = notice(NoticeKind::Reply, None, "");
    nameless.from_name = " ".into();
    assert_eq!(title_of(&nameless), "Someone replied in a discussion");
    let mut watched = notice(NoticeKind::Watch, None, "");
    watched.count = 3;
    assert_eq!(title_of(&watched), "Joe edited a note you watch 3 times");
    let (_, node, anchor) = target_of(&watched);
    assert_eq!(node, watched.node, "a watch notice opens the note changed");
    assert!(anchor.is_none());
}

#[test]
fn the_status_bar_says_what_it_counts() {
    assert_eq!(unread_line(0, 0, 0), None);
    assert_eq!(unread_line(1, 0, 0).as_deref(), Some("1 new mention"));
    assert_eq!(unread_line(0, 2, 0).as_deref(), Some("2 new replies"));
    assert_eq!(unread_line(2, 1, 0).as_deref(), Some("3 new mentions and replies"));
    assert_eq!(unread_line(0, 0, 1).as_deref(), Some("1 change to a note you watch"));
    assert_eq!(unread_line(0, 0, 4).as_deref(), Some("4 changes to notes you watch"));
    assert_eq!(unread_line(1, 0, 1).as_deref(), Some("2 new notices"), "a watch notice is not called a mention");
}

/// The notes notices name that the app does not hold are asked for, each
/// once.
#[test]
fn the_notes_not_held_are_asked_for_once() {
    let (s, held, missing) = (StoreId::new(), NodeId::new(), NodeId::new());
    let asked = unnamed([(s, held), (s, missing), (s, missing)].into_iter(), |key| key.1 == held);
    assert_eq!(asked, vec![(s, missing)]);
}

/// A store whose commands this test reads.
fn store_and_commands() -> (AppStore, crossbeam_channel::Receiver<BackendCommand>) {
    let store = AppStore::new();
    let (cmd_tx, cmd_rx) = crossbeam_channel::bounded::<BackendCommand>(16);
    let (_event_tx, event_rx) = crossbeam_channel::bounded(1);
    store.backend.set(Some(crate::protocol::BackendHandle { cmd_tx: cmd_tx.into(), event_rx }));
    (store, cmd_rx)
}

/// A note named by an explicit title, which a text edit cannot change.
fn titled(label: &str) -> NoteName {
    NoteName { label: label.to_string(), follows_text: false }
}

fn asked(commands: &crossbeam_channel::Receiver<BackendCommand>) -> Vec<Vec<(StoreId, NodeId)>> {
    commands.try_iter().filter_map(|c| match c { BackendCommand::NameNodes { nodes } => Some(nodes), _ => None }).collect()
}

/// A name is asked for once: not again while it is asked, nor on a
/// reconnect once it came; it arrives as a name alone, which the Inbox
/// and the system's notification both say, and the tree does not move.
/// A note this device cannot read is said the same way in both, and
/// asked again with the next listing.
#[test]
fn names_are_asked_for_once_and_answered_without_the_tree() {
    let (store, commands) = store_and_commands();
    let watched = notice(NoticeKind::Watch, None, "");
    let unreadable = Notice { id: "m".into(), node: NodeId::new(), ..notice(NoticeKind::Watch, None, "") };
    let (here, there) = ((watched.store, watched.node), (unreadable.store, unreadable.node));
    listed(store, vec![watched.clone(), unreadable.clone()], true);
    assert_eq!(asked(&commands), vec![vec![here, there]]);
    ask_for_names(store, std::slice::from_ref(&watched));
    assert!(asked(&commands).is_empty(), "asked already");

    let tree = untracked(|| store.tree_structure_version.get());
    named(store, vec![(here, Some(titled("Garden plan"))), (there, None)]);
    assert_eq!(untracked(|| store.tree_structure_version.get()), tree, "the tree is not touched");
    assert!(store.get_node_signal(here.0, here.1).is_none(), "no node is taken for it");
    assert_eq!(untracked(|| where_of(store, NoticeKind::Watch, here)).as_deref(), Some("Garden plan"));
    assert_eq!(body_of(store, &watched), "Garden plan");
    assert_eq!(untracked(|| where_of(store, NoticeKind::Watch, there)).as_deref(), Some(UNNAMED_NOTE), "the Inbox's line");
    assert_eq!(body_of(store, &unreadable), UNNAMED_NOTE, "and the system's notification, alike");
    assert_eq!(untracked(|| where_of(store, NoticeKind::Mention, there)), None, "a mention says its words instead");

    listed(store, vec![watched, unreadable], true);
    assert_eq!(asked(&commands), vec![vec![there]], "a reconnect asks only for what was not named");
}

/// A note a notice named, renamed elsewhere while no view holds it, is
/// named again, and the Inbox says its new name; a change to a note no
/// notice named asks for nothing.
#[test]
fn a_rename_elsewhere_names_the_note_again() {
    let (store, commands) = store_and_commands();
    let watched = notice(NoticeKind::Watch, None, "");
    let here = (watched.store, watched.node);
    listed(store, vec![watched.clone()], true);
    named(store, vec![(here, Some(titled("Garden plan")))]);
    let _ = asked(&commands);

    note_changed(store, here.0, here.1, NoteChange::Text);
    assert!(asked(&commands).is_empty(), "its text cannot rename a titled note");
    note_changed(store, here.0, here.1, NoteChange::Metadata);
    assert_eq!(asked(&commands), vec![vec![here]], "read again");
    note_changed(store, here.0, here.1, NoteChange::Metadata);
    assert!(asked(&commands).is_empty(), "not again while it is asked");
    named(store, vec![(here, Some(titled("Vegetable plan")))]);
    assert_eq!(untracked(|| where_of(store, NoticeKind::Watch, here)).as_deref(), Some("Vegetable plan"));
    assert_eq!(body_of(store, &watched), "Vegetable plan");

    note_changed(store, here.0, NodeId::new(), NoteChange::Metadata);
    assert!(asked(&commands).is_empty(), "a note no notice named");
}

/// Someone typing in a watched note named by its text renames it, so it
/// is read again; once a view holds the note it is said from the held
/// node and never asked for.
#[test]
fn a_text_edit_renames_only_a_note_named_by_its_text() {
    let (store, commands) = store_and_commands();
    let watched = notice(NoticeKind::Watch, None, "");
    let here = (watched.store, watched.node);
    listed(store, vec![watched], true);
    named(store, vec![(here, Some(NoteName { label: "Pack the tent".into(), follows_text: true }))]);
    let _ = asked(&commands);

    note_changed(store, here.0, here.1, NoteChange::Text);
    assert_eq!(asked(&commands), vec![vec![here]], "its name is its text");
    named(store, vec![(here, Some(NoteName { label: "Pack the tents".into(), follows_text: true }))]);

    store.upsert_node(here.0, &pimble_core::Node { id: here.1, ..pimble_core::Node::new("text") });
    note_changed(store, here.0, here.1, NoteChange::Text);
    note_changed(store, here.0, here.1, NoteChange::Metadata);
    assert!(asked(&commands).is_empty(), "a held note is said from what is held");
}

/// A name asked for whose answer never comes (an error, a lost
/// connection, or none for too long) is asked again by the next notice
/// naming it.
#[test]
fn a_name_whose_answer_is_lost_is_asked_again() {
    let (store, commands) = store_and_commands();
    let watched = notice(NoticeKind::Watch, None, "");
    let here = (watched.store, watched.node);
    ask_for_names(store, std::slice::from_ref(&watched));
    assert_eq!(asked(&commands), vec![vec![here]]);
    ask_for_names(store, std::slice::from_ref(&watched));
    assert!(asked(&commands).is_empty(), "waited on");

    answers_lost();
    ask_for_names(store, std::slice::from_ref(&watched));
    assert_eq!(asked(&commands), vec![vec![here]], "after an error or a disconnect");

    answers_lost();
    ask(store, vec![here], crate::text_boards::now_ms() - NAME_ANSWER_WAIT_MS - 1.0);
    let _ = asked(&commands);
    ask_for_names(store, std::slice::from_ref(&watched));
    assert_eq!(asked(&commands), vec![vec![here]], "after waiting too long");
}

#[test]
fn a_mention_opens_its_note_at_the_words_and_a_discussion_opens_itself() {
    let n = notice(NoticeKind::Mention, None, "…we need @Will can you check the oven…");
    let (store_id, node_id, anchor) = target_of(&n);
    assert_eq!((store_id, node_id), (n.store, n.node));
    assert_eq!(anchor.expect("an anchor").quote, pimble_core::Anchor::new(None, "@Will can you check the oven").quote);
    let d = NodeId::new();
    let (_, node_id, anchor) = target_of(&notice(NoticeKind::Reply, Some(d), "I will."));
    assert_eq!((node_id, anchor), (d, None));
}
