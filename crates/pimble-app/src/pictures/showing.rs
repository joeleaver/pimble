//! Showing pictures (docs/IMAGES_CONTRACT.md "Showing"): the one place a
//! picture's bytes are fetched from the backend and kept.
//!
//! Three things want a picture's bytes: rinch, through [`load`], for every
//! `pimble-blob:` source; a canvas in text drawn as its picture alone
//! (`text_boards`); and a board decoding the pictures it draws (`boards`).
//! All of them come here ([`want`] or [`load`]), so a picture is fetched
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
use rinch::image::ImageLoadResult;

use crate::panes::PaneId;
use crate::protocol::BackendCommand;
use crate::state::AppStore;

/// The scheme of a picture's `src`, without the colon, as rinch registers it.
const SCHEME: &str = "pimble-blob";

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

/// Who asks for a picture.
#[derive(Debug, Clone, Copy)]
enum Asker<'a> {
    /// rinch's loader, under the `src` the document spelled.
    Rinch(&'a str),
    Other(Then),
}

/// Who waits on a picture and will read it from the cache when it comes:
/// the `src`s rinch asked under (rinch reloads by the string the document
/// spelled), and whether anything else (a canvas in text) will.
#[derive(Default)]
struct Waiters {
    sources: HashSet<String>,
    others: bool,
}

impl Waiters {
    fn add(&mut self, asker: Asker) {
        match asker {
            Asker::Rinch(src) => {
                self.sources.insert(src.to_string());
            }
            Asker::Other(Then::ReadsAgain) => self.others = true,
            Asker::Other(Then::TakesTheAnswer) => {}
        }
    }
}

/// A picture asked of the backend and not answered yet.
struct Asked {
    /// When the `GetBlob` went (ms); `None` when it could not be sent.
    at: Option<f64>,
    waiters: Waiters,
}

/// A picture that arrived and has not been read yet by all who waited on
/// it: kept out of eviction until they have, or until `at` is a timeout
/// old (one that never reads it again does not pin it for ever).
struct Pin {
    at: f64,
    waiters: Waiters,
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
    /// Answered "not here": not asked again until [`retry_missing`], with
    /// the `src`s rinch asked under meanwhile.
    missing: HashMap<BlobUrl, HashSet<String>>,
    /// Where `GetBlob` goes. The loader runs on a thread of rinch's own on
    /// the desktop, where the app's state cannot be reached.
    backend: Option<Sender<BackendCommand>>,
}

impl Shown {
    /// The picture at `url`, for `asker`: held, or asked for unless it
    /// already is. The `bool` says
    /// whether a `GetBlob` was tried just now, so the retry timer must run
    /// (an ask outstanding is looked at again by [`Shown::resend_due`]).
    fn want(&mut self, url: BlobUrl, asker: Asker, now: f64) -> (Want, bool) {
        let src = match asker {
            Asker::Rinch(src) => Some(src),
            Asker::Other(_) => None,
        };
        if let Some(bytes) = self.held.get(&url).cloned() {
            self.read(url, src);
            return (Want::Held(bytes), false);
        }
        if let Some(sources) = self.missing.get_mut(&url) {
            sources.extend(src.map(str::to_string));
            return (Want::Missing, false);
        }
        let asked = self.asked.entry(url).or_insert(Asked { at: None, waiters: Waiters::default() });
        asked.waiters.add(asker);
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
    /// ([`loaded`]: rinch's sources, canvases in text, boards). Answers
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

    /// `url` was read (by rinch under `src`, or by something else with
    /// none): used last, and no longer waited on by that reader.
    fn read(&mut self, url: BlobUrl, src: Option<&str>) {
        self.used(url);
        if let Some(pin) = self.pinned.get_mut(&url) {
            match src {
                Some(src) => {
                    pin.waiters.sources.remove(src);
                }
                None => pin.waiters.others = false,
            }
            if pin.waiters.sources.is_empty() && !pin.waiters.others {
                self.pinned.remove(&url);
            }
        }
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

    /// Keep `bytes` for `url`, pinned for `waiters` until they have read
    /// it, letting the least recently used unpinned pictures go past the
    /// budget (the newest is kept whatever its size, and pinned ones may
    /// hold the cache over budget for at most a timeout).
    fn keep(&mut self, url: BlobUrl, bytes: Arc<Vec<u8>>, waiters: Waiters, now: f64) {
        let len = bytes.len();
        match self.held.insert(url, bytes) {
            Some(old) => self.held_bytes = self.held_bytes - old.len() + len,
            None => self.held_bytes += len,
        }
        self.used(url);
        self.pinned.retain(|_, pin| now - pin.at < ASK_TIMEOUT_MS);
        if !waiters.sources.is_empty() || waiters.others {
            self.pinned.insert(url, Pin { at: now, waiters });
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

    /// The answer for `url`: the `src`s rinch asked under, to reload.
    fn loaded(&mut self, url: BlobUrl, result: &Result<Arc<Vec<u8>>, String>, now: f64) -> HashSet<String> {
        let waiters = self.asked.remove(&url).map(|asked| asked.waiters).unwrap_or_default();
        match result {
            Ok(bytes) => {
                self.missing.remove(&url);
                let sources = waiters.sources.clone();
                self.keep(url, bytes.clone(), waiters, now);
                sources
            }
            Err(_) => {
                self.missing.entry(url).or_default().extend(waiters.sources);
                HashSet::new()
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
/// (registered once per process), tell the loader which backend to ask (it
/// runs on a thread of rinch's own on the desktop), take the pictures pasted
/// into or dropped on the pane's editor, and ask again for any picture that
/// was not here. All of it before the document's content, so before any
/// picture of it can be asked for.
pub(crate) fn opening(store: AppStore, pane: PaneId) {
    static REGISTERED: std::sync::Once = std::sync::Once::new();
    REGISTERED.call_once(|| rinch::image::register_image_scheme(SCHEME, load));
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

/// A picture's bytes for a canvas in text or a board: held, on its way, or
/// not here. Fetched once however many ask; never blocks. `then` says what
/// the caller does when it arrives. Called on the UI thread.
pub(crate) fn want(url: &BlobUrl, then: Then) -> Want {
    let now = crate::text_boards::now_ms();
    let (want, tried) = shown(|shown| shown.want(*url, Asker::Other(then), now));
    if tried {
        ask_again_later();
    }
    want
}

/// rinch's loader for `pimble-blob:` sources: the picture's encoded bytes if
/// they are here, else "not yet" and a request for them. Never blocks, and
/// never reads a store's files: the server is the one way in.
fn load(src: &str) -> ImageLoadResult {
    // A picture with a board asks for the board drawn over it
    // (docs/IMAGE_MARKUP_CONTRACT.md section 2).
    if crate::text_boards::is_marked_src(src) {
        return crate::text_boards::load(src);
    }
    let Some(url) = BlobUrl::parse(src) else {
        return ImageLoadResult::Failed(format!("{src} is not a picture's address"));
    };
    let now = crate::text_boards::now_ms();
    let (want, tried) = shown(|shown| shown.want(url, Asker::Rinch(src), now));
    if tried {
        // The timer lives on the UI thread; this may be rinch's own.
        crate::text_boards::on_ui_thread(ask_again_later);
    }
    match want {
        Want::Held(bytes) => ImageLoadResult::Loaded(bytes.to_vec()),
        Want::Coming | Want::Missing => ImageLoadResult::Failed("This picture has not arrived yet.".to_string()),
    }
}

/// The answer to `GetBlob`: keep the bytes and have rinch ask again, or
/// remember that the picture is not here.
pub(crate) fn loaded(url: BlobUrl, result: &Result<Arc<Vec<u8>>, String>) {
    if let Err(reason) = result {
        tracing::info!("picture {url} is not here: {reason}");
    }
    let now = crate::text_boards::now_ms();
    let sources = shown(|shown| shown.loaded(url, result, now));
    match result {
        Ok(_) => RETRY_MS.with(|ms| ms.set(FIRST_RETRY_MS)),
        Err(_) => ask_again_later(),
    }
    for src in sources {
        rinch::image::reload_image(&src);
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
        shown.read(*url, None);
        Some(bytes)
    })
}

/// Ask again for every picture that was not here: it may have arrived since.
/// Called when a document opens, when the connection comes back, and by the
/// retry pass.
pub(crate) fn retry_missing() {
    let missing: Vec<(BlobUrl, HashSet<String>)> = shown(|shown| shown.missing.drain().collect());
    if missing.is_empty() {
        return;
    }
    let urls: Vec<BlobUrl> = missing.iter().map(|(url, _)| *url).collect();
    for src in missing.into_iter().flat_map(|(_, sources)| sources) {
        rinch::image::reload_image(&src);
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

    /// The loader: a picture it does not hold is asked for once and answered
    /// "not yet"; when the bytes come it has them; one that is not there is
    /// not asked for again until something says it may have arrived.
    #[test]
    fn the_loader_asks_once_and_answers_from_what_arrived() {
        let (store, commands) = store_with_commands(256);

        let url = new_url();
        let src = url.to_string();
        assert!(matches!(load(&src), ImageLoadResult::Failed(_)));
        assert!(matches!(load(&src), ImageLoadResult::Failed(_)));
        assert_eq!(asked(&commands, url), 1, "once, however many elements name it");

        loaded(url, &Ok(Arc::new(PNG.to_vec())));
        match load(&src) {
            ImageLoadResult::Loaded(bytes) => assert_eq!(bytes, PNG),
            ImageLoadResult::Failed(e) => panic!("{e}"),
            ImageLoadResult::Decoded { .. } => panic!("a blob is handed over encoded"),
        }
        assert_eq!(asked(&commands, url), 0);

        let absent = new_url();
        let absent_src = absent.to_string();
        assert!(matches!(load(&absent_src), ImageLoadResult::Failed(_)));
        connect(store);
        assert_eq!(asked(&commands, absent), 1);
        loaded(absent, &Err("Blob not found".to_string()));
        assert!(matches!(load(&absent_src), ImageLoadResult::Failed(_)));
        assert_eq!(asked(&commands, absent), 0, "a picture that is not here is not asked for on every look");
        retry_missing();
        assert!(matches!(load(&absent_src), ImageLoadResult::Failed(_)));
        assert_eq!(asked(&commands, absent), 1, "until it may have arrived");

        assert!(matches!(load("pimble-blob:nonsense"), ImageLoadResult::Failed(_)));
        assert!(matches!(load("https://example.com/a.png"), ImageLoadResult::Failed(_)));
    }

    /// Every way in shares one fetch: rinch under any spelling of the
    /// source, canvases in text and boards asking again and again, all wait
    /// on the one `GetBlob`, and all are answered by it.
    #[test]
    fn many_asks_of_one_picture_are_one_fetch() {
        let (_store, commands) = store_with_commands(256);
        let url = new_url();
        for _ in 0..100 {
            assert_eq!(want(&url, Then::ReadsAgain), Want::Coming);
        }
        assert!(matches!(load(&url.to_string()), ImageLoadResult::Failed(_)));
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
        assert_eq!(shown.want(url, Asker::Other(Then::ReadsAgain), 0.0), (Want::Coming, true));
        assert_eq!(shown.want(url, Asker::Other(Then::ReadsAgain), ASK_TIMEOUT_MS - 1.0), (Want::Coming, false));
        assert_eq!(asked(&commands, url), 1);
        assert_eq!(shown.want(url, Asker::Other(Then::ReadsAgain), ASK_TIMEOUT_MS + 1.0), (Want::Coming, true));
        assert_eq!(asked(&commands, url), 1, "an answer lost on the way is asked for again");
    }

    /// Nobody has to look again for a picture to come: an ask whose
    /// `GetBlob` could not be sent, or whose answer was lost on a full event
    /// queue, is sent again by the retry pass, and the timer runs while any
    /// ask is outstanding. The answer then reaches every waiter (rinch's
    /// sources here; canvases and boards hear `BlobLoaded` too).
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
        let src = url.to_string();
        assert_eq!(shown.want(url, Asker::Rinch(&src), 0.0), (Want::Coming, true));
        assert_eq!(asked(&commands, url), 1);
        assert!(shown.resend_due(ASK_TIMEOUT_MS - 1.0), "outstanding");
        assert_eq!(asked(&commands, url), 0, "not before the timeout");
        assert!(shown.resend_due(ASK_TIMEOUT_MS + 1.0));
        assert_eq!(asked(&commands, url), 1, "the lost answer is asked for again");
        let woken = shown.loaded(url, &Ok(Arc::new(PNG.to_vec())), ASK_TIMEOUT_MS + 2.0);
        assert_eq!(woken, HashSet::from([src]), "rinch reloads what waited");
        assert!(!shown.resend_due(ASK_TIMEOUT_MS * 3.0), "nothing outstanding: the timer stops");
        assert_eq!(asked(&commands, url), 0);
    }

    /// A picture that just arrived is not evicted before those who waited
    /// on it have read it (rinch reloads a turn later, a canvas draws a
    /// turn later), however many arrive meanwhile; once read, or a timeout
    /// later, it is an ordinary cache entry. Reading through `held_bytes`
    /// counts as a use.
    #[test]
    fn a_picture_is_kept_until_its_waiters_have_read_it() {
        let mut shown = Shown::default();
        let big = || Arc::new(vec![0u8; CACHE_BYTES / 2 + 1]);
        let (a, b, c) = (new_url(), new_url(), new_url());
        let a_src = a.to_string();
        let _ = shown.want(a, Asker::Rinch(&a_src), 0.0);
        let _ = shown.want(b, Asker::Other(Then::ReadsAgain), 0.0);
        shown.loaded(a, &Ok(big()), 1.0);
        shown.loaded(b, &Ok(big()), 2.0);
        assert!(shown.held.contains_key(&a) && shown.held.contains_key(&b), "a is pinned until rinch reads it");

        // Read: a by rinch, b by a canvas. A third arrives and the least
        // recently used go.
        assert!(matches!(shown.want(a, Asker::Rinch(&a_src), 3.0).0, Want::Held(_)));
        assert!(matches!(shown.want(b, Asker::Other(Then::ReadsAgain), 3.0).0, Want::Held(_)));
        assert!(shown.pinned.is_empty());
        shown.keep(c, big(), Waiters::default(), 4.0);
        assert!(!shown.held.contains_key(&a), "read, then least recently used: let go");
        assert!(shown.held_bytes <= CACHE_BYTES || shown.held.len() == 1);

        // A pin nobody reads ends a timeout later.
        let mut shown = Shown::default();
        let (d, e) = (new_url(), new_url());
        let _ = shown.want(d, Asker::Rinch("never-read"), 0.0);
        shown.loaded(d, &Ok(big()), 0.0);
        shown.keep(e, big(), Waiters::default(), ASK_TIMEOUT_MS + 1.0);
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
