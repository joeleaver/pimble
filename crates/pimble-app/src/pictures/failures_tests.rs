//! Pictures that were not added, and what is said of each.

use std::sync::{Arc, Mutex};

use crossbeam_channel::bounded;
use rinch::testing::TestApp;

use super::*;
use crate::protocol::{BackendEvent, BackendHandle};

const P: [PaneId; crate::panes::MAX_PANES] = PaneId::ALL;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n-not-really-a-picture";

fn store_with_commands() -> (AppStore, crossbeam_channel::Receiver<BackendCommand>) {
    let store = AppStore::new();
    let (cmd_tx, cmd_rx) = bounded::<BackendCommand>(256);
    let (_event_tx, event_rx) = bounded::<BackendEvent>(1);
    store.backend.set(Some(BackendHandle { cmd_tx: cmd_tx.into(), event_rx }));
    (store, cmd_rx)
}

/// A note open in pane 0.
fn note(store: AppStore) -> (StoreId, NodeId) {
    let held = (StoreId::new(), NodeId::new());
    crate::editor::start_editing(store, P[0], held.0, held.1, &[]);
    held
}

fn add(store: AppStore) {
    crate::pictures::add_picture(store, P[0], PNG.to_vec(), String::new(), crate::editor::editor(P[0]).anchor_selection());
}

fn said(store: AppStore, pane: PaneId) -> String {
    store.pane(pane).not_added.get().map(|shown| shown.sentence()).unwrap_or_default()
}

fn puts(commands: &crossbeam_channel::Receiver<BackendCommand>) -> Vec<u64> {
    commands
        .try_iter()
        .filter_map(|c| match c {
            BackendCommand::PutBlob { request_id, .. } => Some(request_id),
            _ => None,
        })
        .collect()
}

/// What `f` writes in the log at the level of a warning or above.
pub(crate) fn logged(f: impl FnOnce()) -> String {
    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Log {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt().with_max_level(tracing::Level::WARN).with_ansi(false).with_writer(move || writer.clone()).finish();
    tracing::subscriber::with_default(subscriber, f);
    let bytes = log.0.lock().unwrap().clone();
    String::from_utf8(bytes).unwrap()
}

/// The numbers this system gives a refusal, a full disk and a disk that
/// takes no changes.
#[cfg(unix)]
const CODES: [i32; 3] = [13, 28, 30];
#[cfg(windows)]
const CODES: [i32; 3] = [5, 112, 19];

/// The system's words mean little to a person: what it refused is said in
/// ours, and a number only when we have no words for it.
#[test]
fn a_system_error_is_said_in_plain_words() {
    let of = |code: i32| Why::of(&format!("IO error: Access is denied. (os error {code})")).said;
    assert_eq!(of(CODES[0]), "This computer does not let Pimble save files in the store's folder.");
    assert_eq!(of(CODES[1]), "There is no room left on the disk the store is on.");
    assert_eq!(of(CODES[2]), "The disk the store is on does not take changes.");
    assert_eq!(of(9999), "The picture could not be saved in the store's folder (system error 9999).");
    let reading = |code: i32| Why::system(Doing::Reading, &std::io::Error::from_raw_os_error(code)).said;
    assert_eq!(reading(CODES[0]), "This computer does not let Pimble open the file.");
    assert_eq!(reading(2), "The file is not there any more.");
}

/// A sentence of ours or the server's is said as it is, less the kind of
/// error it was wrapped in.
#[test]
fn a_refusal_is_said_as_a_sentence() {
    assert_eq!(Why::of("Invalid operation: Pictures can be at most 20 MiB.").said, "Pictures can be at most 20 MiB.");
    assert_eq!(Why::of("Forbidden: You can read this, not change it.").said, "You can read this, not change it.");
    for words in ["Timeout", "Not connected", "Connection error: closed"] {
        let said = Why::of(words).said;
        assert!(said.ends_with('.') && said.contains(' ') && said != format!("{words}."), "{words} is said as {said:?}");
    }
}

/// A picture the disk refuses: said at the top of the note, in words, until
/// dismissed, and logged once, with nothing in the log that names anything.
#[test]
fn a_picture_the_disk_refuses_is_said_in_its_pane_and_logged_once() {
    let (store, commands) = store_with_commands();
    note(store);
    add(store);
    let sent = puts(&commands);
    let refused = Err(format!("IO error: /home/ann/Secret Plans.pimble/blobs/x: Permission denied (os error {})", CODES[0]));
    let log = logged(|| answered(store, sent[0], &refused));
    assert_eq!(said(store, P[0]), "The picture was not added. This computer does not let Pimble save files in the store's folder.");
    assert_eq!(log.matches("WARN").count(), 1, "{log}");
    assert!(log.contains("PermissionDenied") && log.contains(&format!("os error {}", CODES[0])), "{log}");
    assert!(!log.contains("Secret") && !log.contains("/home"), "{log}");
    assert!(store.notice.get().is_empty(), "said once");
    forget(store, P[0]);
    assert_eq!(said(store, P[0]), "");
    crate::editor::stop_editing(store, P[0]);
}

/// Several that fail are counted, and one reason is given once.
#[test]
fn several_failures_are_counted_and_a_reason_given_once() {
    let store = AppStore::new();
    not_added(store, P[0], 0, "Nothing.");
    assert_eq!(store.pane(P[0]).not_added.get(), None);
    not_added(store, P[0], 2, "One reason.");
    not_added(store, P[0], 1, "One reason.");
    not_added(store, P[0], 1, "Another.");
    assert_eq!(said(store, P[0]), "4 pictures were not added. One reason. Another.");
}

/// Nobody answers: that is a failure as well, and an answer that comes
/// after all finds nothing waiting.
#[test]
fn a_picture_nobody_answers_for_is_said() {
    let (store, commands) = store_with_commands();
    let held = note(store);
    add(store);
    let sent = puts(&commands);
    unanswered(store, sent[0]);
    assert_eq!(said(store, P[0]), format!("The picture was not added. {NO_ANSWER}"));
    let url = pimble_core::BlobUrl::new(held.0, pimble_core::BlobId::new());
    let before = crate::editor::editor(P[0]).doc();
    answered(store, sent[0], &Ok(StoredBlob { url, size: None, notice: None }));
    assert_eq!(crate::editor::editor(P[0]).doc(), before, "not put in late");

    // One that was answered is not failed by its timer.
    forget(store, P[0]);
    add(store);
    let sent = puts(&commands);
    answered(store, sent[0], &Ok(StoredBlob { url, size: None, notice: None }));
    unanswered(store, sent[0]);
    assert_eq!(said(store, P[0]), "");
    crate::editor::stop_editing(store, P[0]);
}

/// There is no backend, or it takes no more: said at once.
#[test]
fn a_picture_that_cannot_be_sent_is_said() {
    let store = AppStore::new();
    note(store);
    add(store);
    assert_eq!(said(store, P[0]), format!("The picture was not added. {NOT_SENT}"));
    crate::editor::stop_editing(store, P[0]);

    let store = AppStore::new();
    // The backend is gone (the app's queues are unbounded: this is how one fails).
    let (cmd_tx, gone) = bounded::<BackendCommand>(1);
    drop(gone);
    let (_event_tx, event_rx) = bounded::<BackendEvent>(1);
    store.backend.set(Some(BackendHandle { cmd_tx: cmd_tx.into(), event_rx }));
    note(store);
    add(store);
    assert_eq!(said(store, P[0]), format!("The picture was not added. {NOT_SENT}"));
    crate::editor::stop_editing(store, P[0]);
}

/// The pane was closed while its picture was on the way: the person is in
/// another, and is told there.
#[test]
fn a_failure_for_a_closed_pane_is_said_in_the_focused_one() {
    let (store, commands) = store_with_commands();
    let mut tiling = untracked(|| store.tiling.get());
    let second = tiling.split(P[0], crate::panes::Direction::Right).expect("room for another pane");
    store.tiling.set(tiling);
    let held = (StoreId::new(), NodeId::new());
    crate::editor::start_editing(store, second, held.0, held.1, &[]);
    crate::pictures::add_picture(store, second, PNG.to_vec(), String::new(), crate::editor::editor(second).anchor_selection());
    not_added(store, second, 1, "Said before it closed.");
    store.focus_pane(second);
    crate::pane_view::close_focused(store);
    assert_eq!(said(store, second), "", "a pane opened there next starts clean");
    let sent = puts(&commands);
    answered(store, sent[0], &Err("Timeout".to_string()));
    assert!(said(store, P[0]).starts_with("The picture was not added. "));
    assert_eq!(said(store, second), "");
}

/// Files dropped on a note that its editor left alone: what is no picture
/// and what cannot be read are said together, and a picture still goes in.
#[test]
fn files_dropped_on_a_note_are_all_answered() {
    let (store, commands) = store_with_commands();
    note(store);
    let dir = tempfile::tempdir().unwrap();
    let (text, gone, picture) = (dir.path().join("private.txt"), dir.path().join("gone.png"), dir.path().join("a.avif"));
    std::fs::write(&text, b"words").unwrap();
    std::fs::write(&picture, PNG).unwrap();
    let log = logged(|| crate::pictures::add_dropped_files(store, P[0], vec![text, gone, picture]));
    assert_eq!(said(store, P[0]), format!("2 pictures were not added. {} The file is not there any more.", crate::boards::NOT_A_PICTURE));
    assert!(!log.contains("private") && !log.contains("gone"), "{log}");
    assert_eq!(puts(&commands).len(), 1, "the picture is on its way");
    crate::editor::stop_editing(store, P[0]);
}

/// The strip shows what failed, and goes when dismissed.
#[test]
fn the_strip_shows_until_dismissed() {
    let store = AppStore::new();
    let mut app = TestApp::mount(move |__scope: &mut RenderScope| render_not_added(__scope, store, P[0]));
    let hidden = |app: &TestApp| app.query(".pimble-pane__not-added").unwrap().get_attribute("style").unwrap_or_default().contains("none");
    assert!(hidden(&app));
    not_added(store, P[0], 1, "A reason.");
    app.settle();
    assert!(!hidden(&app));
    assert!(app.text(".pimble-pane__not-added").contains("The picture was not added. A reason."));
    app.click_on(".pimble-pane__not-added-dismiss");
    app.settle();
    assert!(hidden(&app));
}
