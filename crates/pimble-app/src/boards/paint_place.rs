//! Pictures placed in a paint layer (docs/DRAWING_WAVE6_CONTRACT.md section
//! 5): a paste, a drop or Insert Image with a paint layer picked (or a paint
//! tool in hand) shows the picture over the canvas as a paint selection
//! ([`paint_select`], the same handles), fitted to the view, and nothing is
//! written while it is moved, scaled and turned. Enter, a press outside or
//! another tool commits it: the picture is stored (`PutBlob`, in pieces of at
//! most 2,048 pixels when it is larger, as Flatten tiles a layer) and laid
//! down as `pixels` operations with its rectangle and transform in one edit
//! (one undo step). Escape, Delete, undo or closing the canvas drops it.

use pimble_board::{LayerKind, PixelTransform, Selection};

use super::paint_select::{commit, PaintSel};
use super::*;
use crate::pictures::not_added;

/// A picture being placed in a paint layer.
#[derive(Debug, Clone)]
pub(super) struct Placing {
    pub picture: Arc<Picture>,
    /// The picture as it came (stored as it is when it is one piece).
    pub bytes: Arc<Vec<u8>>,
}

/// `PutBlob` request ids of placed pictures' pieces start here, clear of
/// image nodes' (`1 << 40`) and flattened layers' (`1 << 41`).
const PLACE_BASE: u64 = 1 << 42;

/// What the layers panel says while a placed picture is stored.
const PLACING_WORDS: &str = "Placing the picture...";

/// More than one picture for a paint layer.
const ONE_AT_A_TIME: &str = "A paint layer takes one picture at a time, so only the first was taken.";

/// Whether pane `pane` is placing a picture.
pub(super) fn placing(pane: PaneId) -> bool {
    with_session(pane, |s| s.paint_sel.as_ref().is_some_and(|sel| sel.placing.is_some())).unwrap_or(false)
}

/// Where a picture put on pane `pane`'s board goes as pixels: `Some` when
/// the layers panel's pick is a paint layer (its id) or a paint tool is in
/// hand (empty: the layer the brush would paint into); `None` when it is a
/// picture element as before.
pub(super) fn paints_into(store: AppStore, pane: PaneId) -> Option<String> {
    let picked = untracked(|| store.pane(pane).board_ui.layer.get());
    let paint = with_session(pane, |s| picked.as_deref().and_then(|id| s.snapshot().layer(id)).filter(|l| l.kind == LayerKind::Paint).map(|l| l.id.clone())).flatten();
    if paint.is_some() {
        return paint;
    }
    let tool = untracked(|| store.board_tool.get());
    (tool.paints() || tool.selects_paint() || matches!(tool, Tool::Fill | Tool::Eyedropper)).then(String::new)
}

/// Pictures put on pane `pane`'s board while it paints into `layer`
/// ([`paints_into`]): the first is decoded (off the UI thread on the
/// desktop) and shown for placing, fitted to the view, centered where it
/// was dropped or on the view.
pub(super) fn place_pictures(store: AppStore, pane: PaneId, at: Option<(f32, f32)>, layer: String, mut pictures: Vec<(Option<String>, Vec<u8>)>) {
    if pictures.is_empty() {
        return;
    }
    let Some(held) = with_session(pane, |s| (s.store_id, s.node_id)) else {
        not_added(store, pane, pictures.len(), CANVAS_CLOSED);
        return;
    };
    let access = store.node_access(held.0, held.1);
    if !access.allows_write() {
        not_added(store, pane, pictures.len(), access.refusal());
        return;
    }
    not_added(store, pane, pictures.len() - 1, ONE_AT_A_TIME);
    let (_, bytes) = pictures.swap_remove(0);
    let work = move || -> Result<(Arc<Picture>, Vec<u8>), String> {
        let picture = Picture::decode(&bytes).map_err(|_| NOT_A_PICTURE.to_string())?;
        Ok((Arc::new(picture), bytes))
    };
    #[cfg(all(feature = "native", not(test)))]
    std::thread::spawn(move || {
        let result = work();
        run_on_main_thread(move || begin_placing(store, pane, held, at, layer, result));
    });
    #[cfg(any(not(feature = "native"), test))]
    begin_placing(store, pane, held, at, layer, work());
}

/// The picture was decoded: it shows over the canvas with the selection's
/// handles. A selection or placement under way is kept where it is first.
fn begin_placing(store: AppStore, pane: PaneId, held: (StoreId, NodeId), at: Option<(f32, f32)>, layer: String, decoded: Result<(Arc<Picture>, Vec<u8>), String>) {
    let (picture, bytes) = match decoded {
        Ok(d) => d,
        Err(sentence) => {
            not_added(store, pane, 1, &sentence);
            return;
        }
    };
    if with_session(pane, |s| (s.store_id, s.node_id)) != Some(held) {
        not_added(store, pane, 1, CANVAS_CLOSED);
        return;
    }
    commit(store, pane);
    with_session(pane, |s| {
        let (w, h) = s.view.size();
        let center = match at {
            Some((x, y)) => s.view.screen_to_board(x, y),
            None => s.view.center(),
        };
        let a = s.view.screen_to_board(0.0, 0.0);
        let b = s.view.screen_to_board(w as f32, h as f32);
        let view = Rect::new(a.x.min(b.x), a.y.min(b.y), (b.x - a.x).abs(), (b.y - a.y).abs());
        // Large pictures are fitted to the view at first.
        let rect = super::lay_out(&[(picture.width(), picture.height())], center, view)[0];
        s.selected.clear();
        s.paint_sel = Some(PaintSel {
            layer,
            selection: Selection::Rect(rect),
            transform: PixelTransform::IDENTITY,
            move_id: None,
            placing: Some(Placing { picture, bytes: Arc::new(bytes) }),
        });
    });
    after_change(store, pane);
}

/// A placed picture whose pieces are being stored. Their `PutBlob` request
/// ids are `first .. first + pieces`.
struct PendingPlace {
    pane: PaneId,
    held: (StoreId, NodeId),
    layer: String,
    transform: PixelTransform,
    /// Each piece's rectangle, and its URL once stored.
    rects: Vec<Rect>,
    srcs: Vec<Option<String>>,
    first: u64,
    /// One piece stored as it came: this window's picture cache gets the
    /// decoded picture (a picture in pieces is fetched as any is).
    whole: Option<(Arc<Picture>, Arc<Vec<u8>>)>,
}

thread_local! {
    static PLACES: RefCell<Vec<PendingPlace>> = const { RefCell::new(Vec::new()) };
    static NEXT_PLACE: Cell<u64> = const { Cell::new(PLACE_BASE) };
}

/// A placement committed: its pieces (the picture as it came, or a grid
/// of tiles past 2,048 pixels on a side, cut off the UI thread on the
/// desktop) go to be stored; nothing is written until they all are.
pub(super) fn store_placed(store: AppStore, pane: PaneId, sel: PaintSel) {
    let Some(placing) = sel.placing else { return };
    let Some(rect) = sel.selection.bounds() else { return };
    let Some(held) = with_session(pane, |s| (s.store_id, s.node_id)) else { return };
    let ui = store.pane(pane).board_ui;
    ui.rasterizing.set(Some(PLACING_WORDS));
    let (layer, transform) = (sel.layer, sel.transform);
    let picture = placing.picture.clone();
    let work = move || -> Result<Vec<(Vec<u8>, Rect)>, String> {
        let pieces = pimble_board::picture_pieces(&picture, rect).map_err(|e| e.to_string())?;
        Ok(pieces.into_iter().map(|p| (p.bytes, p.rect)).collect())
    };
    if !pimble_board::needs_pieces(placing.picture.width(), placing.picture.height()) {
        let pieces = vec![((*placing.bytes).clone(), rect)];
        send_pieces(store, PendingPlace { pane, held, layer, transform, rects: Vec::new(), srcs: Vec::new(), first: 0, whole: Some((placing.picture, placing.bytes)) }, pieces);
        return;
    }
    let pending = PendingPlace { pane, held, layer, transform, rects: Vec::new(), srcs: Vec::new(), first: 0, whole: None };
    #[cfg(all(feature = "native", not(test)))]
    std::thread::spawn(move || {
        let result = work();
        run_on_main_thread(move || cut(store, pending, result));
    });
    #[cfg(any(not(feature = "native"), test))]
    cut(store, pending, work());
}

fn cut(store: AppStore, pending: PendingPlace, result: Result<Vec<(Vec<u8>, Rect)>, String>) {
    match result {
        Ok(pieces) => send_pieces(store, pending, pieces),
        Err(sentence) => {
            store.pane(pending.pane).board_ui.rasterizing.set(None);
            not_added(store, pending.pane, 1, &sentence);
        }
    }
}

fn send_pieces(store: AppStore, mut pending: PendingPlace, pieces: Vec<(Vec<u8>, Rect)>) {
    let first = NEXT_PLACE.with(|n| n.replace(n.get() + pieces.len() as u64));
    pending.first = first;
    pending.rects = pieces.iter().map(|(_, r)| *r).collect();
    pending.srcs = vec![None; pieces.len()];
    let held = pending.held;
    PLACES.with(|p| p.borrow_mut().push(pending));
    for (i, (bytes, _)) in pieces.into_iter().enumerate() {
        crate::pictures::put(store, held.0, held.1, bytes, first + i as u64);
    }
}

/// The answer to a placed picture's piece's `PutBlob`; answers whether it
/// was one. Once every piece is stored the picture is laid down in one edit
/// (one undo step): the paint layer (made when needed) and a `pixels`
/// operation per piece, with the placement's transform. A piece that could
/// not be stored ends it with its sentence and nothing written.
pub(super) fn placed_stored(store: AppStore, request_id: u64, result: &Result<StoredBlob, String>) -> bool {
    let at = PLACES.with(|p| p.borrow().iter().position(|p| (p.first..p.first + p.srcs.len() as u64).contains(&request_id)));
    let Some(at) = at else { return false };
    let blob = match result {
        Err(message) => {
            let pending = PLACES.with(|p| p.borrow_mut().remove(at));
            store.pane(pending.pane).board_ui.rasterizing.set(None);
            not_added(store, pending.pane, 1, message);
            return true;
        }
        Ok(blob) => blob,
    };
    if let Some(notice) = &blob.notice {
        crate::events::show_notice(store, notice.clone());
    }
    let done = PLACES.with(|p| {
        let mut p = p.borrow_mut();
        let index = (request_id - p[at].first) as usize;
        p[at].srcs[index] = Some(blob.url.to_string());
        p[at].srcs.iter().all(Option::is_some)
    });
    if !done {
        return true;
    }
    let PendingPlace { pane, held, layer, transform, rects, srcs, whole, .. } = PLACES.with(|p| p.borrow_mut().remove(at));
    store.pane(pane).board_ui.rasterizing.set(None);
    if with_session(pane, |s| (s.store_id, s.node_id)) != Some(held) {
        not_added(store, pane, 1, CANVAS_CLOSED);
        return true;
    }
    let pieces: Vec<(String, Rect)> = srcs.into_iter().flatten().zip(rects).collect();
    if let (Some((picture, bytes)), [(src, _)]) = (whole, pieces.as_slice()) {
        if blob.size == Some((picture.width(), picture.height())) {
            super::seed_picture(src, picture, (*bytes).clone());
        }
    }
    let picked = untracked(|| store.pane(pane).board_ui.layer.get());
    new_undo_step(pane);
    let laid = try_local_edit(store, pane, |t| {
        let into = if layer.is_empty() { t.paint_layer_for(picked.as_deref())? } else { layer.clone() };
        t.add_placed_pixels(&into, &pieces, Some(transform))?;
        Ok(into)
    });
    new_undo_step(pane);
    match laid {
        Ok(into) => {
            store.pane(pane).board_ui.layer.set_if_changed(Some(into));
            super::request_wanted_pictures();
        }
        Err(e) => not_added(store, pane, 1, &e.to_string()),
    }
    true
}

/// A picture being placed goes without being laid down (undo, the canvas
/// closing); answers whether there was one.
pub(super) fn drop_placing(store: AppStore, pane: PaneId) -> bool {
    let had = with_session(pane, |s| {
        if !s.paint_sel.as_ref().is_some_and(|sel| sel.placing.is_some()) {
            return false;
        }
        if matches!(s.gesture, Gesture::PaintSelDrag(_)) {
            s.gesture = Gesture::Idle;
        }
        s.paint_sel = None;
        true
    })
    .unwrap_or(false);
    if had {
        after_change(store, pane);
    }
    had
}
