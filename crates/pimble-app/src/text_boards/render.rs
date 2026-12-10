//! The loader that answers a canvas's `<img>`, and rendering: what changed is
//! drawn again at once, one render at a time per source and at most every
//! `RENDER_GAP_MS`.

use super::*;

// ── The loader ──────────────────────────────────────────────────────────────

/// What the loader answers from, shared with the thread rinch calls it on.
#[derive(Default)]
pub(super) struct Rendered {
    /// The latest rendering of each source, as PNG bytes.
    pub(super) images: HashMap<String, Arc<Vec<u8>>>,
    /// Sources asked for and not answered yet.
    pub(super) asked: HashSet<String>,
    /// Sources whose image is their picture as it came in (a canvas with
    /// nothing drawn on it): drawn again, they need no fetch.
    pub(super) plain: HashSet<String>,
}

pub(super) static RENDERED: Mutex<Option<Rendered>> = Mutex::new(None);

pub(super) fn rendered<T>(f: impl FnOnce(&mut Rendered) -> T) -> T {
    let mut r = RENDERED.lock().unwrap_or_else(|p| p.into_inner());
    f(r.get_or_insert_with(Default::default))
}

/// rinch's loader for a picture or board in text (both schemes come here):
/// the latest
/// rendering if there is one, else "not yet" and a render asked for on the
/// UI thread. Never blocks.
pub(crate) fn load(src: &str) -> ImageLoadResult {
    if parse_source(src).is_none() {
        return ImageLoadResult::Failed(format!("{src} is not a picture's address"));
    }
    let (answer, first) = rendered(|r| match r.images.get(src) {
        Some(bytes) => (Some(bytes.to_vec()), false),
        None => (None, r.asked.insert(src.to_string())),
    });
    // Asked again (a reload, another element): it is shown, so the UI
    // thread makes sure it is held and current.
    let src_owned = src.to_string();
    if answer.is_none() || first {
        on_ui_thread(move || wanted(&src_owned));
    }
    match answer {
        Some(bytes) => ImageLoadResult::Loaded(bytes),
        // Not "failed": an `<img>` whose load failed is laid out as nothing,
        // and the line it is in is not wrapped again when the picture comes
        // (seen on the desktop); one pixel that shows nothing is replaced
        // like any picture. Never the picture's original bytes meanwhile:
        // rinch would decode and keep them at full size (`sizes`).
        None => ImageLoadResult::Loaded(nothing_yet()),
    }
}

/// A transparent pixel: what a board shows while it is being drawn.
pub(super) fn nothing_yet() -> Vec<u8> {
    static PIXEL: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    PIXEL
        .get_or_init(|| pimble_board::RgbaImage { width: 1, height: 1, data: vec![0; 4] }.encode_png().unwrap_or_default())
        .clone()
}

/// Run `f` on the UI thread, a turn later (the loader runs on a thread of
/// rinch's own on the desktop, and while rinch is busy in the browser).
pub(crate) fn on_ui_thread(f: impl FnOnce() + Send + 'static) {
    #[cfg(test)]
    {
        let _ = f;
    }
    #[cfg(all(not(test), feature = "native"))]
    rinch::prelude::run_on_main_thread(move || {
        let _ = set_timeout(0, f);
    });
    #[cfg(all(not(test), not(feature = "native")))]
    {
        let _ = set_timeout(0, f);
    }
}

// ── Rendering ───────────────────────────────────────────────────────────────

/// Every marked-up picture of the note that is shown, to be drawn again.
pub(super) fn schedule_marked(store_id: StoreId, node_id: NodeId) {
    let srcs: Vec<String> = rendered(|r| r.asked.iter().chain(r.images.keys()).cloned().collect::<HashSet<_>>())
        .into_iter()
        .filter(|src| matches!(parse_source(src), Some(Source::Marked { .. })))
        .collect();
    // Which host holds a board is cheap to ask, but a board copied in names
    // a host that may not hold it yet: every marked source is looked at.
    let _ = (store_id, node_id);
    schedule(srcs, false);
}

/// Draw `srcs` again (`now`: without waiting out the gap, a picture first
/// shown).
///
/// Nothing here can stop a later change from being drawn: a render's end
/// pumps again whatever became of it, and the only timer is the wake for a
/// gap, which a later pump replaces when it is overdue. Before 2026-11-14 a
/// "render pending" flag waited on a debounce timer, and a timer dropped with
/// the effect that armed it left every canvas in text undrawn for good (Joe:
/// a share member's agent drew on a canvas; the owner's note never showed it).
pub(super) fn schedule(srcs: impl IntoIterator<Item = String>, now: bool) {
    let srcs: Vec<String> = srcs.into_iter().collect();
    if now {
        STARTED.with(|s| {
            let mut s = s.borrow_mut();
            for src in &srcs {
                s.remove(src);
            }
        });
    }
    DIRTY.with(|d| d.borrow_mut().extend(srcs));
    pump();
}

/// Start every dirty source that is not being drawn and whose gap is over,
/// and wake for the first of the rest.
pub(super) fn pump() {
    #[cfg(test)]
    let gap = 0.0;
    #[cfg(not(test))]
    let gap = RENDER_GAP_MS;
    let at = now_ms();
    let (ready, wait) = DIRTY.with(|d| {
        let mut d = d.borrow_mut();
        let (ready, wait) = IN_FLIGHT.with(|f| STARTED.with(|s| plan_renders(&d, &f.borrow(), &s.borrow(), at, gap)));
        for src in &ready {
            d.remove(src);
        }
        (ready, wait)
    });
    for src in ready {
        IN_FLIGHT.with(|f| f.borrow_mut().insert(src.clone()));
        STARTED.with(|s| s.borrow_mut().insert(src.clone(), at));
        start(src);
    }
    if let Some(due) = wait {
        wake_at(due, at);
    }
}

/// Which dirty sources start now (not being drawn, gap over), and when the
/// first of the others that only waits out its gap is due.
pub(super) fn plan_renders(dirty: &HashSet<String>, in_flight: &HashSet<String>, started: &HashMap<String, f64>, at: f64, gap: f64) -> (Vec<String>, Option<f64>) {
    let mut ready = Vec::new();
    let mut wait: Option<f64> = None;
    for src in dirty {
        if in_flight.contains(src) {
            // Drawn again when this render ends.
            continue;
        }
        let due = started.get(src).map_or(at, |t| t + gap);
        if due <= at {
            ready.push(src.clone());
        } else {
            wait = Some(wait.map_or(due, |w: f64| w.min(due)));
        }
    }
    ready.sort();
    (ready, wait)
}

/// Pump again at `due`, unless a wake no later than that is still to come.
pub(super) fn wake_at(due: f64, at: f64) {
    let keep = WAKE.with(|w| w.borrow().as_ref().is_some_and(|(when, _)| *when <= due && *when + 1_000.0 > at));
    if keep {
        return;
    }
    if let Some((_, old)) = WAKE.with(|w| w.borrow_mut().take()) {
        clear_timeout(old);
    }
    #[cfg(test)]
    {
        let _ = (due, at);
    }
    #[cfg(not(test))]
    {
        let delay = (due - at).max(0.0).ceil() as u32;
        // Armed by no owner, so no effect or render that happens to be
        // running takes it with it (rinch `set_timeout`).
        let handle = rinch::core::reactive::unowned(|| {
            set_timeout(delay, || {
                WAKE.with(|w| w.borrow_mut().take());
                pump();
            })
        });
        WAKE.with(|w| *w.borrow_mut() = Some((due, handle)));
    }
}

/// A render of `src` ended, with a picture or without one: it may be drawn
/// again, and is when it changed meanwhile.
pub(super) fn finished(src: &str) {
    IN_FLIGHT.with(|f| f.borrow_mut().remove(src));
    pump();
}

#[cfg(test)]
thread_local! {
    /// How many times each source was drawn: what a test reads to tell a
    /// source drawn again from one left alone.
    pub(super) static DRAWN: RefCell<HashMap<String, usize>> = RefCell::new(HashMap::new());
}

/// Draw `src` now.
pub(super) fn start(src: String) {
    #[cfg(test)]
    DRAWN.with(|d| *d.borrow_mut().entry(src.clone()).or_default() += 1);
    match prepare(&src) {
        None => finished(&src),
        Some(Job::Ready(bytes)) => {
            deliver(src.clone(), bytes, false);
            finished(&src);
        }
        Some(Job::Plain { original, px }) => show_preview(src, original, px),
        Some(Job::Draw { snapshot, pictures, area, scale, width }) => draw(src, snapshot, pictures, area, scale, width),
    }
}

/// A shown source the UI thread has not drawn yet, or should look at again.
pub(super) fn wanted(src: &str) {
    let Some(source) = parse_source(src) else { return };
    rendered(|r| {
        if !r.images.contains_key(src) {
            r.asked.insert(src.to_string());
        }
    });
    if let Source::Embed(url) = &source {
        hold_embed(url, src);
    }
    schedule([src.to_string()], true);
}

/// What drawing a source takes.
pub(super) enum Job {
    /// Bytes at hand (a placeholder).
    Ready(Arc<Vec<u8>>),
    /// The picture as it came in (no board yet, nothing drawn on it, or its
    /// board's pictures still on their way): its stored bytes, to be shown
    /// at most `px` screen pixels wide ([`show_preview`]).
    Plain { original: Arc<Vec<u8>>, px: u32 },
    /// A board to render, at `scale` pixels per unit into text `width` CSS
    /// pixels wide: the whole visible extent, or one frame's rectangle.
    Draw { snapshot: BoardSnapshot, pictures: HashMap<String, Arc<Picture>>, area: Option<Rect>, scale: f32, width: f32 },
}

/// The job that draws `snapshot` (`area` of it, or all it shows) for `src`
/// in text `width` CSS pixels wide, with its pictures at the detail drawn,
/// and whether some picture is not here at all yet (one held coarser than
/// it is drawn at is drawn meanwhile, and `src` drawn again when the finer
/// one comes). `None` when it shows nothing.
fn draw_job(src: &str, snapshot: BoardSnapshot, area: Option<Rect>, width: f32) -> Option<(Job, bool)> {
    let rect = area.or_else(|| snapshot.render_rect())?;
    let scale = fit_scale(&rect, width);
    let (pictures, all) = crate::boards::pictures_for_text(src, &snapshot, scale);
    let mut absent = false;
    if !all {
        wait_for_board_pictures(src);
        absent = snapshot.picture_srcs().iter().any(|s| !pictures.contains_key(s));
    }
    Some((Job::Draw { snapshot, pictures, area, scale, width }, absent))
}

/// The picture `blob` that `src` shows as it came in, for text `px` screen
/// pixels wide: nothing to do when it shows so already.
fn plain_job(src: &str, blob: &BlobUrl, px: u32) -> Option<Job> {
    if preview_is_current(src, px) {
        return None;
    }
    held_picture(src, blob).map(|original| Job::Plain { original, px })
}

pub(super) fn prepare(src: &str) -> Option<Job> {
    let width = text_width();
    let px = shown_px(width);
    match parse_source(src)? {
        Source::Marked { blob, board } => {
            let snapshot = HOSTS.with(|hosts| {
                hosts.borrow().values().find_map(|host| {
                    let b = Board::in_text(&host.doc, &board);
                    b.exists().then(|| b.snapshot())
                })
            });
            let Some(blob) = blob else {
                // A canvas that began empty.
                return match snapshot {
                    None => Some(Job::Ready(placeholder(NOT_ARRIVED))),
                    Some(snapshot) if snapshot.render_rect().is_none() => Some(Job::Ready(placeholder(EMPTY_IN_TEXT))),
                    Some(snapshot) => draw_job(src, snapshot, None, width).map(|(job, _)| job),
                };
            };
            let Some(snapshot) = snapshot else {
                // No board here (yet): the picture as it came in.
                return plain_job(src, &blob, px);
            };
            if shows_only_its_picture(&snapshot, &blob) {
                // Nothing drawn on it: the original picture, sharp at the
                // screen's scale (docs/CANVAS_CONTRACT.md, decision 2).
                return plain_job(src, &blob, px);
            }
            match draw_job(src, snapshot, None, width)? {
                // Its picture is on its way: the plain picture meanwhile.
                (_, true) => plain_job(src, &blob, px),
                (job, false) => Some(job),
            }
        }
        Source::Bare(blob) => plain_job(src, &blob, px),
        Source::Embed(url) => {
            let key = (url.store, url.node);
            let state = EMBEDS.with(|embeds| {
                embeds.borrow().get(&key).map(|e| match &e.state {
                    EmbedState::Resolving => Err(None),
                    EmbedState::Gone(sentence) => Err(Some(*sentence)),
                    EmbedState::Live { doc: None, .. } => Err(None),
                    EmbedState::Live { doc: Some(doc), .. } => {
                        let board = Board::of_node(doc);
                        if board.exists() {
                            Ok(board.snapshot())
                        } else if doc.fields().is_ok_and(|f| f.deleted_at.is_some()) {
                            Err(Some(DELETED))
                        } else {
                            Err(Some(NOT_ARRIVED))
                        }
                    }
                })
            })?;
            let snapshot = match state {
                Ok(snapshot) => snapshot,
                Err(Some(sentence)) => return Some(Job::Ready(placeholder(sentence))),
                Err(None) => return None,
            };
            let area = url.frame.as_deref().and_then(|frame| {
                let e = snapshot.get(frame).filter(|e| e.raw.kind == Kind::Frame)?;
                let r = e.pivot_bounds;
                Some(Rect::new(r.x + e.world.tx, r.y + e.world.ty, r.w * e.world.sx, r.h * e.world.sy))
            });
            if snapshot.render_rect().is_none() && area.is_none() {
                return Some(Job::Ready(placeholder(EMPTY)));
            }
            draw_job(src, snapshot, area, width).map(|(job, _)| job)
        }
    }
}

/// Whether a canvas in text shows nothing but the picture it began with, as
/// it began: no marks, no page, and the picture alone, at one unit per pixel
/// where it was put, uncropped.
pub(super) fn shows_only_its_picture(snapshot: &BoardSnapshot, blob: &BlobUrl) -> bool {
    let [only] = snapshot.elements.as_slice() else { return false };
    let Geom::Picture(p) = &only.raw.geom else { return false };
    snapshot.page.is_none()
        && p.src == blob.to_string()
        && p.crop.is_none()
        && p.rect == Rect::new(0.0, 0.0, p.px_w as f32, p.px_h as f32)
        && only.raw.transform == pimble_board::Transform::IDENTITY
}

/// The stored bytes of the picture `src` shows as it came in: the cache's,
/// else asked for (once, however often this is called), and `src` drawn
/// again when it arrives ([`blob_arrived`]).
pub(super) fn held_picture(src: &str, blob: &BlobUrl) -> Option<Arc<Vec<u8>>> {
    match crate::pictures::want(blob, crate::pictures::Then::ReadsAgain) {
        crate::pictures::Want::Held(bytes) => Some(bytes),
        crate::pictures::Want::Coming | crate::pictures::Want::Missing => {
            WAITING_BLOB.with(|w| w.borrow_mut().entry(*blob).or_default().insert(src.to_string()));
            None
        }
    }
}

/// `src` was drawn without some of its board's pictures: drawn again when
/// the boards' pictures arrive ([`board_pictures_arrived`]).
pub(super) fn wait_for_board_pictures(src: &str) {
    WAITING_BOARD.with(|w| w.borrow_mut().insert(src.to_string()));
}

/// Render a board at `scale` pixels per unit, off the UI thread on the
/// desktop.
pub(super) fn draw(src: String, snapshot: BoardSnapshot, pictures: HashMap<String, Arc<Picture>>, area: Option<Rect>, scale: f32, width: f32) {
    if let Some(rect) = area.or_else(|| snapshot.render_rect()) {
        drawn(&src, &rect, scale, width);
    }
    // Paint layers draw from the app's one tile cache, so a picture in text
    // keeps its tiles from one render to the next (each render's snapshot is
    // new) and shares them with a board pane showing the same canvas.
    let snapshot = snapshot.with_paint_cache(crate::boards::shared_paint_cache());
    let work = move || -> Option<Vec<u8>> {
        let rendered = match area {
            Some(rect) => {
                let fill = snapshot.page.as_ref().and_then(|p| p.fill).unwrap_or(Color::WHITE);
                render_area(&snapshot, &pictures, rect, scale, Some(fill), None, false)
            }
            None => render_extent(&snapshot, &pictures, scale),
        }?;
        rendered.image.encode_png().ok()
    };
    #[cfg(all(feature = "native", not(test)))]
    std::thread::spawn(move || {
        let bytes = work();
        run_on_main_thread(move || {
            if let Some(bytes) = bytes {
                deliver(src.clone(), Arc::new(bytes), false);
            }
            finished(&src);
        });
    });
    #[cfg(any(not(feature = "native"), test))]
    {
        if let Some(bytes) = work() {
            deliver(src.clone(), Arc::new(bytes), false);
        }
        finished(&src);
    }
}

/// A new picture for `src` (`plain`: its picture as it came in): kept for
/// the loader, and every `<img>` naming it asks again. Nothing happens when
/// it is the picture already shown, or when nothing shows `src` any more (a
/// render that ended after its note closed).
pub(super) fn deliver(src: String, bytes: Arc<Vec<u8>>, plain: bool) {
    let changed = rendered(|r| {
        if !r.asked.remove(&src) && !r.images.contains_key(&src) {
            return false;
        }
        if plain {
            r.plain.insert(src.clone());
        } else {
            r.plain.remove(&src);
        }
        match r.images.get(&src) {
            Some(old) if Arc::ptr_eq(old, &bytes) || **old == *bytes => false,
            _ => {
                r.images.insert(src.clone(), bytes);
                true
            }
        }
    });
    if changed {
        rinch::image::reload_image(&src);
    }
}

/// A picture of one of the placeholder sentences.
pub(super) fn placeholder(sentence: &'static str) -> Arc<Vec<u8>> {
    if let Some(bytes) = PLACEHOLDERS.with(|p| p.borrow().get(sentence).cloned()) {
        return bytes;
    }
    let board = Board::standalone();
    let width = (sentence.chars().count() as f32 * 8.5 + 48.0).max(240.0);
    // An empty canvas in text is a space to draw in, not a notice.
    let (width, height) = if sentence == EMPTY_IN_TEXT { (width.max(480.0), 200.0) } else { (width, 52.0) };
    let style = Style {
        stroke: Some(Color::rgb(0x9e, 0x9e, 0x9e)),
        fill: Some(Color::rgb(0xf1, 0xf3, 0xf5)),
        width: Some(1.0),
        font_size: Some(15.0),
        align: Some(Align::Center),
        ..Style::default()
    };
    let _ = board.edit(Stamp::new(None, "1970-01-01T00:00:00.000Z"), |t| {
        t.create()?;
        t.add_element(NewElement::new(Kind::Rect, Geom::Rect(Rect::new(0.0, 0.0, width, height))).with_style(style).with_text(sentence))
    });
    let bytes = render_extent(&board.snapshot(), &pimble_board::NoPictures, 1.0)
        .and_then(|r| r.image.encode_png().ok())
        .unwrap_or_default();
    let bytes = Arc::new(bytes);
    PLACEHOLDERS.with(|p| p.borrow_mut().insert(sentence, bytes.clone()));
    bytes
}

/// A picture's bytes arrived (`BlobLoaded`): what waited for it as it came
/// in is drawn again, and nothing else.
pub(crate) fn blob_arrived(url: &BlobUrl) {
    let srcs = WAITING_BLOB.with(|w| w.borrow_mut().remove(url)).unwrap_or_default();
    schedule_shown(srcs);
}

/// Pictures that were not here may have arrived ([`crate::pictures::retry_missing`]):
/// what waits for them looks again, which asks for them again.
pub(crate) fn blobs_may_have_arrived(urls: &[BlobUrl]) {
    let srcs: HashSet<String> = WAITING_BLOB.with(|w| {
        let mut w = w.borrow_mut();
        urls.iter().filter_map(|url| w.remove(url)).flatten().collect()
    });
    schedule_shown(srcs);
}

/// A board picture was decoded (`boards`): what was drawn without some of
/// its board's pictures is drawn again, and nothing else.
pub(crate) fn board_pictures_arrived() {
    let srcs = WAITING_BOARD.with(|w| std::mem::take(&mut *w.borrow_mut()));
    schedule_shown(srcs);
}

/// Draw again those of `srcs` that something still shows.
pub(super) fn schedule_shown(srcs: HashSet<String>) {
    let srcs: Vec<String> = rendered(|r| srcs.into_iter().filter(|s| r.asked.contains(s) || r.images.contains_key(s)).collect());
    if !srcs.is_empty() {
        schedule(srcs, false);
    }
}

#[cfg(test)]
mod render_plan_tests {
    use super::plan_renders;
    use std::collections::{HashMap, HashSet};

    fn set(items: &[&str]) -> HashSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_change_draws_at_once_one_render_at_a_time_and_waits_out_only_the_gap() {
        let started: HashMap<String, f64> = [("a".to_string(), 1_000.0), ("b".to_string(), 1_050.0)].into();
        // Never drawn: at once. Drawn 150 ms ago: at once. Drawn 100 ms ago
        // with a 100 ms gap: at once too.
        let (ready, wait) = plan_renders(&set(&["new", "a"]), &set(&[]), &started, 1_150.0, 100.0);
        assert_eq!((ready, wait), (vec!["a".to_string(), "new".to_string()], None));
        // Drawn 50 ms ago: due at its start plus the gap, not before.
        let (ready, wait) = plan_renders(&set(&["b"]), &set(&[]), &started, 1_100.0, 100.0);
        assert_eq!((ready, wait), (Vec::<String>::new(), Some(1_150.0)));
        // Being drawn: neither started again nor woken for; its render's end
        // pumps again.
        let (ready, wait) = plan_renders(&set(&["a"]), &set(&["a"]), &started, 5_000.0, 100.0);
        assert_eq!((ready, wait), (Vec::<String>::new(), None));
        // The wake is for the first due.
        let started: HashMap<String, f64> = [("x".to_string(), 990.0), ("y".to_string(), 960.0)].into();
        let (_, wait) = plan_renders(&set(&["x", "y"]), &set(&[]), &started, 1_000.0, 100.0);
        assert_eq!(wait, Some(1_060.0));
    }
}
