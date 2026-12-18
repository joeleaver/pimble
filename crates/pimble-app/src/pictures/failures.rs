//! A picture that was not added (docs/IMAGES_CONTRACT.md "When a picture is
//! not added"). Every way to add one, to a note's text, to a canvas or as a
//! canvas node, says so here and nowhere else: a strip at the top of the pane
//! the person is looking at, which stays until they dismiss it or add another
//! picture, and one warning in the log, which names no file, path or title.
//!
//! [`put`] is the one way a picture being added is sent to be stored. An
//! answer that never comes is a failure too, so what waits for the picture is
//! always told something.

use rinch::prelude::*;

use pimble_core::{NodeId, StoreId};

use crate::panes::PaneId;
use crate::protocol::{BackendCommand, StoredBlob};
use crate::state::AppStore;

/// The command never left this window: there is no backend, or it takes no
/// more.
const NOT_SENT: &str = "Pimble could not save it just now. Try again in a moment.";

/// Nobody answered within [`ANSWER_MS`].
pub(crate) const NO_ANSWER: &str = "Pimble did not answer when asked to save it. Try again, and restart Pimble if it happens again.";

/// The server this window talks to went away.
const NO_CONNECTION: &str = "Pimble lost the connection to its stores. Try again when it is back.";

/// How long a picture may take to be stored. Scaling a huge one and sending
/// it take seconds, and each message to the server gives up after a minute
/// by itself (`pimble_client`), so past this the answer is not coming.
const ANSWER_MS: u32 = 180_000;

/// What a pane says of the pictures that were not added in it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NotAdded {
    count: usize,
    /// Each reason once, in the order they came.
    reasons: Vec<String>,
}

impl NotAdded {
    /// The whole of what the strip says.
    pub fn sentence(&self) -> String {
        let what = match self.count {
            1 => "The picture was not added.".to_string(),
            n => format!("{n} pictures were not added."),
        };
        format!("{what} {}", self.reasons.join(" "))
    }
}

// ── Why, in plain words ─────────────────────────────────────────────────────

/// What was being done when the system refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Doing {
    /// Reading the file the person chose or dropped.
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    Reading,
    /// Writing the picture beside the store.
    Saving,
}

/// Why a picture was not added: for the person, and for the log.
struct Why {
    said: String,
    logged: String,
}

impl Why {
    /// A failure's `message`: a sentence of ours or of the server's, or the
    /// system's own words with their number, which say little to a person
    /// ("Access is denied. (os error 5)").
    fn of(message: &str) -> Why {
        if let Some(code) = os_error_in(message) {
            return Why::system(Doing::Saving, &std::io::Error::from_raw_os_error(code));
        }
        let mut words = message.trim();
        while let Some(rest) = ["Forbidden: ", "Invalid operation: ", "IO error: "].iter().find_map(|said| words.strip_prefix(said)) {
            words = rest;
        }
        // The connection's own words, which are names rather than sentences.
        let said = match words {
            "Timeout" => NO_ANSWER.to_string(),
            "Not connected" => NO_CONNECTION.to_string(),
            _ if words.starts_with("Connection error: ") => NO_CONNECTION.to_string(),
            _ => as_sentence(&crate::plain_words::plain_words(words)),
        };
        Why { logged: crate::protocol::unquoted(words), said }
    }

    /// The operating system refused. Its kind and number go to the log, never
    /// its message: that may hold a path.
    fn system(doing: Doing, error: &std::io::Error) -> Why {
        use std::io::ErrorKind as K;
        let code = error.raw_os_error();
        // Windows: another program has the file open (a sharing or a lock
        // violation), which `ErrorKind` does not tell apart.
        let in_use = cfg!(windows) && matches!(code, Some(32 | 33));
        let number = code.map(|n| format!(" (system error {n})")).unwrap_or_default();
        let said = match (doing, error.kind()) {
            _ if in_use && doing == Doing::Reading => "Another program is using the file. Close it there and try again.".to_string(),
            _ if in_use => "Another program is using the store's folder. Try again in a moment.".to_string(),
            (Doing::Reading, K::PermissionDenied) => "This computer does not let Pimble open the file.".to_string(),
            (Doing::Reading, K::NotFound) => "The file is not there any more.".to_string(),
            (Doing::Reading, _) => format!("The file could not be read{number}."),
            (Doing::Saving, K::PermissionDenied) => "This computer does not let Pimble save files in the store's folder.".to_string(),
            (Doing::Saving, K::ReadOnlyFilesystem) => "The disk the store is on does not take changes.".to_string(),
            (Doing::Saving, K::StorageFull | K::QuotaExceeded) => "There is no room left on the disk the store is on.".to_string(),
            (Doing::Saving, K::NotFound) => "The store's folder could not be found.".to_string(),
            (Doing::Saving, _) => format!("The picture could not be saved in the store's folder{number}."),
        };
        let doing = if doing == Doing::Reading { "reading the file" } else { "saving it" };
        Why { said, logged: format!("{doing}: {:?}{}", error.kind(), code.map(|n| format!(" (os error {n})")).unwrap_or_default()) }
    }
}

/// The number in "... (os error 5)", as a system error is written.
fn os_error_in(message: &str) -> Option<i32> {
    let (_, rest) = message.rsplit_once("(os error ")?;
    rest.split_once(')')?.0.parse().ok()
}

/// `words` with a capital first and a full stop last.
fn as_sentence(words: &str) -> String {
    let mut chars = words.chars();
    let mut out: String = chars.next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
    out.push_str(chars.as_str());
    if !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}

// ── Saying it ───────────────────────────────────────────────────────────────

/// The pane a failure in `pane` is said in: that one, or the focused one when
/// it has been closed since.
fn said_in(store: AppStore, pane: PaneId) -> PaneId {
    if untracked(|| store.tiling.with(|tiling| tiling.contains(pane))) {
        pane
    } else {
        store.focused()
    }
}

/// `count` pictures on their way into pane `pane` were not added, because of
/// `message`.
pub(crate) fn not_added(store: AppStore, pane: PaneId, count: usize, message: &str) {
    say(store, pane, count, Why::of(message), true);
}

/// As [`not_added`], for a failure the backend has logged already: a command
/// answered with an error is warned of where it failed, with its ids
/// (`commands::process_command`), and a failure is logged once.
pub(crate) fn not_added_logged(store: AppStore, pane: PaneId, count: usize, message: &str) {
    say(store, pane, count, Why::of(message), false);
}

/// A picture's file could not be read.
#[cfg(feature = "native")]
pub(crate) fn unreadable(store: AppStore, pane: PaneId, error: &std::io::Error) {
    say(store, pane, 1, Why::system(Doing::Reading, error), true);
}

fn say(store: AppStore, pane: PaneId, count: usize, why: Why, log: bool) {
    if count == 0 {
        return;
    }
    if log {
        tracing::warn!("{count} picture(s) not added: {}", why.logged);
    }
    store.pane(said_in(store, pane)).not_added.update(|shown| {
        let shown = shown.get_or_insert_with(NotAdded::default);
        shown.count += count;
        if !shown.reasons.contains(&why.said) {
            shown.reasons.push(why.said);
        }
    });
}

/// The person adds pictures to pane `pane` anew, or dismissed the strip: what
/// failed before is no longer said.
pub(crate) fn forget(store: AppStore, pane: PaneId) {
    let shown = store.pane(said_in(store, pane)).not_added;
    if untracked(|| shown.with(Option::is_some)) {
        shown.set(None);
    }
}

/// The strip at the top of pane `pane`, over whatever the pane shows.
pub(crate) fn render_not_added(__scope: &mut RenderScope, store: AppStore, pane: PaneId) -> NodeHandle {
    let shown = store.pane(pane).not_added;
    rsx! {
        div {
            class: "pimble-pane__not-added",
            style: {move || if shown.with(Option::is_some) { "" } else { "display: none;" }},
            span { {move || shown.with(|s| s.as_ref().map(NotAdded::sentence)).unwrap_or_default()} }
            span {
                class: "pimble-pane__not-added-dismiss",
                onclick: move || forget(store, pane),
                "Dismiss"
            }
        }
    }
}

// ── Sending one to be stored ────────────────────────────────────────────────

/// Send a picture to be stored in `store_id` as a write of `node_id`. The
/// answer reaches [`answered`] under `request_id`, whatever happens: at once
/// when the command cannot be sent, and as a failure when none comes in
/// [`ANSWER_MS`]. Note what waits for it before calling this.
pub(crate) fn put(store: AppStore, store_id: StoreId, node_id: NodeId, bytes: Vec<u8>, request_id: u64) {
    if !store.try_send(BackendCommand::PutBlob { store_id, node_id, bytes, request_id }) {
        answered(store, request_id, &Err(NOT_SENT.to_string()));
        return;
    }
    when_unanswered(move || unanswered(store, request_id));
}

/// Run `then` once the time for an answer is up; it finds nothing waiting
/// when the answer came.
pub(crate) fn when_unanswered(then: impl FnOnce() + 'static) {
    let _ = set_timeout(ANSWER_MS, then);
}

/// The time for an answer is up. Nothing waits for one that came.
pub(super) fn unanswered(store: AppStore, request_id: u64) {
    answered(store, request_id, &Err(NO_ANSWER.to_string()));
}

/// The answer to a `PutBlob`: a canvas's picture, or a picture for a note's
/// text. One nothing waits for (any more) is ignored.
pub(crate) fn answered(store: AppStore, request_id: u64, result: &Result<StoredBlob, String>) {
    if !crate::boards::stored(store, request_id, result) {
        super::stored(store, request_id, result);
    }
}

#[cfg(all(test, feature = "native"))]
#[path = "failures_tests.rs"]
pub(super) mod tests;
