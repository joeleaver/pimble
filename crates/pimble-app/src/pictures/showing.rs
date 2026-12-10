//! Showing pictures (docs/IMAGES_CONTRACT.md "Showing"): the one place a
//! picture's bytes are fetched from the backend and kept.
//!
//! Two things want a picture's bytes: a picture in text (`text_boards`,
//! which answers rinch for every `pimble-blob:` source with a preview at the
//! size shown or the picture drawn with its board, never these bytes: rinch
//! would decode and keep them at full size), and a board decoding the
//! pictures it draws (`boards`). Both come here ([`want`]), so a picture is fetched
//! once however many ask and however often: while a `GetBlob` is on its way
//! no second one is sent, and the answer ([`loaded`]) is kept in a bounded
//! cache that a picture in use stays in (least recently used goes first).
//!
//! Before 2026-12-07 a canvas in text sent its own `GetBlob` on every
//! render while its picture was not cached, every arrival drew every canvas
//! in text again, and the cache let the oldest go first however much it was
//! used: with more pictures shown than the cache holds, each arrival asked
//! for the evicted ones again, the backend queued thousands of whole
//! pictures, and the app grew past 9 GB.

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use crossbeam_channel::Sender;
use pimble_core::BlobUrl;

use crate::panes::PaneId;
use crate::protocol::BackendCommand;
use crate::state::AppStore;

/// How many bytes of pictures the cache keeps before it lets the least
/// recently used go. rinch keeps what it decoded, and a canvas in text keeps
/// what it shows; this spares a second fetch when something asks again
/// (another pane, a reload, a canvas drawn again).
const CACHE_BYTES: usize = 64 * 1024 * 1024;

/// How long an asked picture counts as on its way, and how long a picture
/// that just arrived is kept for those who waited on it. An answer is always
/// sent, but the backend's event queue is bounded and drops what does not
/// fit (holding every answer would hold every picture's bytes, which is what
/// the bound is for); past this the retry pass asks again.
const ASK_TIMEOUT_MS: f64 = 60_000.0;

/// What [`want`] answers.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Want {
    /// The picture's bytes.
    Held(Arc<Vec<u8>>),
    /// On its way: [`loaded`] says when.
    Coming,
    /// Not here when last asked: asked again by [`retry_missing`].
    Missing,
}

/// What one who asks [`want`] for a picture does when it arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Then {
    /// Reads it from the cache again (a canvas in text, drawn again): the
    /// picture is kept until it has.
    ReadsAgain,
    /// Takes the bytes from the answer itself (a board, `boards::blob_loaded`).
    TakesTheAnswer,
}

/// A picture asked of the backend and not answered yet.
struct Asked {
    /// When the `GetBlob` went (ms); `None` when it could not be sent.
    at: Option<f64>,
    /// Whether one who asked will read it from the cache when it comes
    /// ([`Then::ReadsAgain`]).
    read_again: bool,
}

/// A picture that arrived and has not been read yet by one who waited on
/// it: kept out of eviction until it has, or until `at` is a timeout old
/// (one that never reads it again does not pin it for ever).
struct Pin {
    at: f64,
}

/// What the cache knows, shared with the thread rinch calls [`load`] on.
#[derive(Default)]
struct Shown {
    /// Pictures fetched; `order` is least recently used first.
    held: HashMap<BlobUrl, Arc<Vec<u8>>>,
    order: VecDeque<BlobUrl>,
    held_bytes: usize,
    asked: HashMap<BlobUrl, Asked>,
    pinned: HashMap<BlobUrl, Pin>,
    /// Answered "not here": not asked again until [`retry_missing`].
    missing: HashSet<BlobUrl>,
    /// Where `GetBlob` goes. rinch's loader asks from a thread of its own
    /// on the desktop, where the app's state cannot be reached.
    backend: Option<Sender<BackendCommand>>,
}

impl Shown {
    /// The picture at `url`, for one who does `then` when it comes: held,
    /// or asked for unless it already is. The `bool` says
    /// whether a `GetBlob` was tried just now, so the retry timer must run
    /// (an ask outstanding is looked at again by [`Shown::resend_due`]).
    fn want(&mut self, url: BlobUrl, then: Then, now: f64) -> (Want, bool) {
        if let Some(bytes) = self.held.get(&url).cloned() {
            self.read(url);
            return (Want::Held(bytes), false);
        }
        if self.missing.contains(&url) {
            return (Want::Missing, false);
        }
        let asked = self.asked.entry(url).or_insert(Asked { at: None, read_again: false });
        asked.read_again |= then == Then::ReadsAgain;
        let on_its_way = asked.at.is_some_and(|at| now - at < ASK_TIMEOUT_MS);
        if on_its_way {
            return (Want::Coming, false);
        }
        asked.at = Self::send(self.backend.as_ref(), url, now);
        (Want::Coming, true)
    }

    /// Send `GetBlob` for `url`: when it went, or `None` when the command
    /// queue was full (the retry pass sends it then).
    fn send(backend: Option<&Sender<BackendCommand>>, url: BlobUrl, now: f64) -> Option<f64> {
        let sent = backend.is_some_and(|backend| backend.try_send(BackendCommand::GetBlob { url }).is_ok());
        sent.then_some(now)
    }

    /// The retry pass over what is asked: every ask that never left, or
    /// whose answer has not come in a timeout (lost on a full event queue),
    /// is sent again, whoever waits on it; its answer reaches every waiter
    /// ([`loaded`]: canvases in text, boards). Answers
    /// whether any ask is still outstanding, so the timer runs again.
    fn resend_due(&mut self, now: f64) -> bool {
        let backend = self.backend.clone();
        for (url, asked) in &mut self.asked {
            if asked.at.is_none_or(|at| now - at >= ASK_TIMEOUT_MS) {
                asked.at = Self::send(backend.as_ref(), *url, now);
            }
        }
        !self.asked.is_empty()
    }

    /// `url` was read: used last, and no longer waited on.
    fn read(&mut self, url: BlobUrl) {
        self.used(url);
        self.pinned.remove(&url);
    }

    /// `url` was just used: the last the cache lets go.
    fn used(&mut self, url: BlobUrl) {
        if self.order.back() == Some(&url) {
            return;
        }
        if let Some(at) = self.order.iter().position(|u| *u == url) {
            self.order.remove(at);
        }
        self.order.push_back(url);
    }

    /// Keep `bytes` for `url`, pinned until it is read when one who waited
    /// will read it again (`read_again`), letting the least recently used unpinned pictures go past the
    /// budget (the newest is kept whatever its size, and pinned ones may
    /// hold the cache over budget for at most a timeout).
    fn keep(&mut self, url: BlobUrl, bytes: Arc<Vec<u8>>, read_again: bool, now: f64) {
        let len = bytes.len();
        match self.held.insert(url, bytes) {
            Some(old) => self.held_bytes = self.held_bytes - old.len() + len,
            None => self.held_bytes += len,
        }
        self.used(url);
        self.pinned.retain(|_, pin| now - pin.at < ASK_TIMEOUT_MS);
        if read_again {
            self.pinned.insert(url, Pin { at: now });
        }
        let mut at = 0;
        while self.held_bytes > CACHE_BYTES && at + 1 < self.order.len() {
            let candidate = self.order[at];
            if self.pinned.contains_key(&candidate) {
                at += 1;
                continue;
            }
            self.order.remove(at);
            if let Some(dropped) = self.held.remove(&candidate) {
                self.held_bytes -= dropped.len();
            }
        }
    }

    /// The answer for `url`.
    fn loaded(&mut self, url: BlobUrl, result: &Result<Arc<Vec<u8>>, String>, now: f64) {
        let read_again = self.asked.remove(&url).is_some_and(|asked| asked.read_again);
        match result {
            Ok(bytes) => {
                self.missing.remove(&url);
                self.keep(url, bytes.clone(), read_again, now);
            }
            Err(_) => {
                self.missing.insert(url);
            }
        }
    }
}

#[cfg(not(test))]
static SHOWN: std::sync::Mutex<Option<Shown>> = std::sync::Mutex::new(None);

#[cfg(not(test))]
fn shown<T>(f: impl FnOnce(&mut Shown) -> T) -> T {
    let mut shown = SHOWN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    f(shown.get_or_insert_with(Default::default))
}

// Under `cargo test` each test is a thread with an app of its own, and one
// test's backend must not be asked for another's pictures.
#[cfg(test)]
thread_local! {
    static SHOWN: std::cell::RefCell<Shown> = std::cell::RefCell::new(Shown::default());
}

#[cfg(test)]
fn shown<T>(f: impl FnOnce(&mut Shown) -> T) -> T {
    SHOWN.with(|shown| f(&mut shown.borrow_mut()))
}

/// A document is opening in pane `pane`: answer for `pimble-blob:` sources
/// (`text_boards`, registered once per process), tell the cache which
/// backend to ask (rinch's loader asks from a thread of its own on the
/// desktop), take the pictures pasted
/// into or dropped on the pane's editor, and ask again for any picture that
/// was not here. All of it before the document's content, so before any
/// picture of it can be asked for.
pub(crate) fn opening(store: AppStore, pane: PaneId) {
    crate::text_boards::install_image_source();
    connect(store);
    super::take_image_input(store, pane);
    retry_missing();
}

/// Point the loader at the backend the app talks to now.
fn connect(store: AppStore) {
    let backend = rinch::prelude::untracked(|| store.backend.with(|b| b.as_ref().map(|b| b.cmd_tx.clone())));
    shown(|shown| shown.backend = backend);
}

/// A picture's bytes for a picture in text or a board: held, on its way, or
/// not here. Fetched once however many ask; never blocks. `then` says what
/// the caller does when it arrives. Called on the UI thread.
pub(crate) fn want(url: &BlobUrl, then: Then) -> Want {
    let now = crate::text_boards::now_ms();
    let (want, tried) = shown(|shown| shown.want(*url, then, now));
    if tried {
        ask_again_later();
    }
    want
}

/// The answer to `GetBlob`: keep the bytes, or remember that the picture is
/// not here. Who waited hears it as `BlobLoaded` too (`events`).
pub(crate) fn loaded(url: BlobUrl, result: &Result<Arc<Vec<u8>>, String>) {
    if let Err(reason) = result {
        tracing::info!("picture {url} is not here: {reason}");
    }
    let now = crate::text_boards::now_ms();
    shown(|shown| shown.loaded(url, result, now));
    match result {
        Ok(_) => RETRY_MS.with(|ms| ms.set(FIRST_RETRY_MS)),
        Err(_) => ask_again_later(),
    }
}

/// The first wait before asking again for a picture that was not here, and
/// the longest (docs/IMAGES_CONTRACT.md "Showing"): a picture arrives on its
/// own a moment after the document that names it (the server's copier), and
/// nothing announces it, so a note or a canvas that is open asks again,
/// sooner at first.
const FIRST_RETRY_MS: u32 = 2_000;
const LAST_RETRY_MS: u32 = 60_000;

thread_local! {
    static RETRY_MS: Cell<u32> = const { Cell::new(FIRST_RETRY_MS) };
    static RETRY_ARMED: Cell<bool> = const { Cell::new(false) };
}

/// Run the retry pass ([`retry_due`]) once, after the current wait; the
/// wait doubles each time until a picture arrives. Armed whenever a picture
/// is not here or a `GetBlob` was tried, and again by the pass while any
/// ask is outstanding. Called on the UI thread, where answers land.
pub(crate) fn ask_again_later() {
    if RETRY_ARMED.with(|armed| armed.replace(true)) {
        return;
    }
    let ms = RETRY_MS.with(|ms| {
        let now = ms.get();
        ms.set((now * 2).min(LAST_RETRY_MS));
        now
    });
    #[cfg(not(test))]
    rinch::core::reactive::unowned(|| rinch::prelude::set_timeout(ms, retry_due));
    #[cfg(test)]
    {
        let _ = ms;
    }
}

/// The retry pass: ask again for the pictures that were not here (text's
/// and canvases'), send again every `GetBlob` that never left or whose
/// answer never came (`Shown::resend_due`), and run again while any is
/// outstanding. Nobody has to look at a picture again for it to come.
fn retry_due() {
    RETRY_ARMED.with(|armed| armed.set(false));
    retry_missing();
    crate::boards::retry_missing_pictures();
    let now = crate::text_boards::now_ms();
    if shown(|shown| shown.resend_due(now)) {
        ask_again_later();
    }
}

/// A picture's bytes, when the cache holds them (a board shows the same
/// pictures, decoded; a canvas in text shows it while drawing). Asks for
/// nothing, and counts as a use.
pub(crate) fn held_bytes(url: &BlobUrl) -> Option<Arc<Vec<u8>>> {
    shown(|shown| {
        let bytes = shown.held.get(url).cloned()?;
        shown.read(*url);
        Some(bytes)
    })
}

/// Ask again for every picture that was not here: it may have arrived since.
/// Called when a document opens, when the connection comes back, and by the
/// retry pass.
pub(crate) fn retry_missing() {
    let urls: Vec<BlobUrl> = shown(|shown| shown.missing.drain().collect());
    if urls.is_empty() {
        return;
    }
    crate::text_boards::blobs_may_have_arrived(&urls);
}


#[cfg(all(test, feature = "native"))]
mod tests {
    use super::*;
    use crate::protocol::{BackendEvent, BackendHandle};
    use crossbeam_channel::{bounded, Receiver};
    use pimble_core::{BlobId, StoreId};

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n-not-really-a-picture";

    fn store_with_commands(capacity: usize) -> (AppStore, Receiver<BackendCommand>) {
        let store = AppStore::new();
        let (cmd_tx, cmd_rx) = bounded::<BackendCommand>(capacity);
        let (_event_tx, event_rx) = bounded::<BackendEvent>(1);
        store.backend.set(Some(BackendHandle { cmd_tx, event_rx }));
        connect(store);
        (store, cmd_rx)
    }

    fn asked(commands: &Receiver<BackendCommand>, url: BlobUrl) -> usize {
        commands.try_iter().filter(|c| matches!(c, BackendCommand::GetBlob { url: u } if *u == url)).count()
    }

    fn new_url() -> BlobUrl {
        BlobUrl::new(StoreId::new(), BlobId::new())
    }

    /// A picture not held is asked for once and answered "coming"; when the
    /// bytes come it is held; one that is not there is not asked for again
    /// until something says it may have arrived.
    #[test]
    fn a_picture_is_asked_once_and_answered_from_what_arrived() {
        let (store, commands) = store_with_commands(256);

        let url = new_url();
        assert_eq!(want(&url, Then::ReadsAgain), Want::Coming);
        assert_eq!(want(&url, Then::ReadsAgain), Want::Coming);
        assert_eq!(asked(&commands, url), 1, "once, however many ask");

        loaded(url, &Ok(Arc::new(PNG.to_vec())));
        assert_eq!(want(&url, Then::ReadsAgain), Want::Held(Arc::new(PNG.to_vec())));
        assert_eq!(asked(&commands, url), 0);

        let absent = new_url();
        assert_eq!(want(&absent, Then::ReadsAgain), Want::Coming);
        connect(store);
        assert_eq!(asked(&commands, absent), 1);
        loaded(absent, &Err("Blob not found".to_string()));
        assert_eq!(want(&absent, Then::ReadsAgain), Want::Missing);
        assert_eq!(asked(&commands, absent), 0, "a picture that is not here is not asked for on every look");
        retry_missing();
        assert_eq!(want(&absent, Then::ReadsAgain), Want::Coming);
        assert_eq!(asked(&commands, absent), 1, "until it may have arrived");
    }

    /// Every way in shares one fetch: pictures in text and boards asking
    /// again and again all wait on the one `GetBlob`, and all are answered
    /// by it.
    #[test]
    fn many_asks_of_one_picture_are_one_fetch() {
        let (_store, commands) = store_with_commands(256);
        let url = new_url();
        for _ in 0..100 {
            assert_eq!(want(&url, Then::ReadsAgain), Want::Coming);
        }
        assert_eq!(want(&url, Then::TakesTheAnswer), Want::Coming);
        assert_eq!(asked(&commands, url), 1);

        loaded(url, &Ok(Arc::new(PNG.to_vec())));
        for _ in 0..100 {
            assert_eq!(want(&url, Then::ReadsAgain), Want::Held(Arc::new(PNG.to_vec())));
        }
        assert_eq!(asked(&commands, url), 0, "held, so never fetched again");
    }

    /// A `GetBlob` that could not be sent (the command queue was full) is
    /// not waited on: the next look sends it. One that was sent is waited
    /// on until it has been on its way too long to still come.
    #[test]
    fn an_ask_that_never_left_is_asked_again() {
        let (_store, commands) = store_with_commands(1);
        let (first, second) = (new_url(), new_url());
        assert_eq!(want(&first, Then::ReadsAgain), Want::Coming);
        assert_eq!(want(&second, Then::ReadsAgain), Want::Coming, "the queue is full: not sent");
        assert_eq!(asked(&commands, first), 1);
        assert_eq!(want(&second, Then::ReadsAgain), Want::Coming);
        assert_eq!(asked(&commands, second), 1, "sent on the next look");

        let mut shown = Shown { backend: shown(|s| s.backend.clone()), ..Shown::default() };
        let url = new_url();
        assert_eq!(shown.want(url, Then::ReadsAgain, 0.0), (Want::Coming, true));
        assert_eq!(shown.want(url, Then::ReadsAgain, ASK_TIMEOUT_MS - 1.0), (Want::Coming, false));
        assert_eq!(asked(&commands, url), 1);
        assert_eq!(shown.want(url, Then::ReadsAgain, ASK_TIMEOUT_MS + 1.0), (Want::Coming, true));
        assert_eq!(asked(&commands, url), 1, "an answer lost on the way is asked for again");
    }

    /// Nobody has to look again for a picture to come: an ask whose
    /// `GetBlob` could not be sent, or whose answer was lost on a full event
    /// queue, is sent again by the retry pass, and the timer runs while any
    /// ask is outstanding. The answer then reaches every waiter (canvases
    /// and boards hear `BlobLoaded`).
    #[test]
    fn the_timer_sends_again_what_never_left_or_was_never_answered() {
        let (_store, commands) = store_with_commands(1);
        let (first, second) = (new_url(), new_url());
        assert_eq!(want(&first, Then::ReadsAgain), Want::Coming);
        assert_eq!(want(&second, Then::ReadsAgain), Want::Coming, "the queue is full: not sent");
        assert!(RETRY_ARMED.with(Cell::get), "a tried ask arms the timer");
        assert_eq!(asked(&commands, first), 1);

        // The timer fires; nothing looks at either picture again.
        retry_due();
        assert_eq!(asked(&commands, second), 1, "the ask that never left is sent by the timer");
        assert_eq!(asked(&commands, first), 0, "one on its way is not sent twice");
        assert!(RETRY_ARMED.with(Cell::get), "armed again while asks are outstanding");

        // An answer lost on the way: sent again once it is a timeout old.
        let mut shown = Shown { backend: shown(|s| s.backend.clone()), ..Shown::default() };
        let url = new_url();
        assert_eq!(shown.want(url, Then::ReadsAgain, 0.0), (Want::Coming, true));
        assert_eq!(asked(&commands, url), 1);
        assert!(shown.resend_due(ASK_TIMEOUT_MS - 1.0), "outstanding");
        assert_eq!(asked(&commands, url), 0, "not before the timeout");
        assert!(shown.resend_due(ASK_TIMEOUT_MS + 1.0));
        assert_eq!(asked(&commands, url), 1, "the lost answer is asked for again");
        shown.loaded(url, &Ok(Arc::new(PNG.to_vec())), ASK_TIMEOUT_MS + 2.0);
        assert!(shown.pinned.contains_key(&url), "kept for the one who waited");
        assert!(!shown.resend_due(ASK_TIMEOUT_MS * 3.0), "nothing outstanding: the timer stops");
        assert_eq!(asked(&commands, url), 0);
    }

    /// A picture that just arrived is not evicted before those who waited
    /// on it have read it (a canvas draws a turn later), however many arrive meanwhile; once read, or a timeout
    /// later, it is an ordinary cache entry. Reading through `held_bytes`
    /// counts as a use.
    #[test]
    fn a_picture_is_kept_until_its_waiters_have_read_it() {
        let mut shown = Shown::default();
        let big = || Arc::new(vec![0u8; CACHE_BYTES / 2 + 1]);
        let (a, b, c) = (new_url(), new_url(), new_url());
        let _ = shown.want(a, Then::ReadsAgain, 0.0);
        let _ = shown.want(b, Then::ReadsAgain, 0.0);
        shown.loaded(a, &Ok(big()), 1.0);
        shown.loaded(b, &Ok(big()), 2.0);
        assert!(shown.held.contains_key(&a) && shown.held.contains_key(&b), "each is pinned until it is read");

        // Both read. A third arrives and the least recently used go.
        assert!(matches!(shown.want(a, Then::ReadsAgain, 3.0).0, Want::Held(_)));
        assert!(matches!(shown.want(b, Then::ReadsAgain, 3.0).0, Want::Held(_)));
        assert!(shown.pinned.is_empty());
        shown.keep(c, big(), false, 4.0);
        assert!(!shown.held.contains_key(&a), "read, then least recently used: let go");
        assert!(shown.held_bytes <= CACHE_BYTES || shown.held.len() == 1);

        // A pin nobody reads ends a timeout later.
        let mut shown = Shown::default();
        let (d, e) = (new_url(), new_url());
        let _ = shown.want(d, Then::ReadsAgain, 0.0);
        shown.loaded(d, &Ok(big()), 0.0);
        shown.keep(e, big(), false, ASK_TIMEOUT_MS + 1.0);
        assert!(!shown.held.contains_key(&d));

        // `held_bytes` is a use: the picture read that way is the last let go.
        let (_store, _commands) = store_with_commands(8);
        let (f, g) = (new_url(), new_url());
        loaded(f, &Ok(Arc::new(PNG.to_vec())));
        loaded(g, &Ok(Arc::new(PNG.to_vec())));
        assert!(held_bytes(&f).is_some());
        assert_eq!(super::shown(|s| s.order.back().copied()), Some(f));
    }

    /// The cache lets the least recently used picture go, never one that is
    /// being looked at: with more pictures shown than it holds, the ones
    /// drawn again and again stay, and nothing is fetched in a loop.
    #[test]
    fn eviction_keeps_what_is_used_and_does_not_refetch_in_a_loop() {
        let (_store, commands) = store_with_commands(1024);
        let picture = || Arc::new(vec![0u8; CACHE_BYTES / 4]);
        let busy = new_url();
        assert_eq!(want(&busy, Then::ReadsAgain), Want::Coming);
        loaded(busy, &Ok(picture()));
        // Twelve more pictures pass through, three times the budget, while
        // the busy one is drawn between each.
        let others: Vec<BlobUrl> = (0..12).map(|_| new_url()).collect();
        for url in &others {
            assert_eq!(want(url, Then::TakesTheAnswer), Want::Coming);
            loaded(*url, &Ok(picture()));
            assert!(matches!(want(&busy, Then::ReadsAgain), Want::Held(_)), "the picture in use stays");
        }
        let _ = commands.try_iter().count();
        assert!(shown(|s| s.held_bytes) <= CACHE_BYTES);

        // Every one asked again: each evicted picture is fetched once, and
        // asking again while it is on its way sends nothing more.
        for _ in 0..10 {
            for url in &others {
                let _ = want(url, Then::TakesTheAnswer);
            }
        }
        let sent: Vec<BackendCommand> = commands.try_iter().collect();
        let evicted = others.iter().filter(|u| shown(|s| !s.held.contains_key(u))).count();
        assert_eq!(sent.len(), evicted, "one fetch per evicted picture, however often asked");
        assert!(evicted >= 9);
    }
}
