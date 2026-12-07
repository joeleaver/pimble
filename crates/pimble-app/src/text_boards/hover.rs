//! The floating controls over the picture under the pointer: what is hovered,
//! showing and hiding them, a click or double-click on a picture, the markup
//! toggle, and Convert to Node.

use super::*;

// ── The floating controls ───────────────────────────────────────────────────

/// The picture under the pointer in a pane's text, and what its controls
/// show.
#[derive(Debug, Clone, PartialEq)]
pub struct PictureHover {
    /// The position before the image.
    pub pos: usize,
    pub src: String,
    pub alt: String,
    /// The board of its markup, for a picture.
    pub board: Option<String>,
    /// The board node it shows, for an embed.
    pub embed: Option<BoardUrl>,
    /// Its box (left, top, width, height), in the frame a fixed overlay uses.
    pub rect: (f32, f32, f32, f32),
    /// How many marks its board has and whether they are shown, when it has
    /// a board.
    pub marks: Option<(usize, bool)>,
}

impl PictureHover {
    /// Whether it is a canvas in text (a store's picture, or a canvas that
    /// began empty), not an embed and not a web picture.
    pub fn is_picture(&self) -> bool {
        self.embed.is_none() && (BlobUrl::parse(&self.src).is_some() || (self.src == IN_TEXT_SRC && self.board.is_some()))
    }
}

/// The marks of what `hover` shows, read now.
pub(super) fn marks_of(store: AppStore, pane: PaneId, hover: &PictureHover) -> Option<(usize, bool)> {
    let count = |s: &BoardSnapshot| (s.markup_count(), s.markup_visible);
    if let Some(url) = &hover.embed {
        return EMBEDS.with(|embeds| match &embeds.borrow().get(&(url.store, url.node))?.state {
            EmbedState::Live { doc: Some(doc), .. } => {
                let board = Board::of_node(doc);
                board.exists().then(|| count(&board.snapshot()))
            }
            _ => None,
        });
    }
    let board = hover.board.as_deref()?;
    let active = untracked(|| store.pane(pane).active_edit.get())?;
    board_snapshot(active.store_id, active.node_id, board).map(|s| count(&s))
}

/// The editor's image hover (rinch's `on_image_hover`): the controls follow
/// the picture under the pointer, and stay a moment after it leaves.
pub(crate) fn hovered(store: AppStore, pane: PaneId, hover: Option<&crate::rinch_editor::ImageHover>) {
    let Some(h) = hover else {
        hide_later(store, pane);
        return;
    };
    let src = h.attrs.get_str("src").unwrap_or_default().to_string();
    let embed = BoardUrl::parse(&src);
    if embed.is_none() && !is_canvas_src(&src) {
        hide_later(store, pane);
        return;
    }
    cancel_hide(pane);
    let mut picture = PictureHover {
        pos: h.pos.0,
        alt: h.attrs.get_str("alt").unwrap_or_default().to_string(),
        board: h.attrs.get_str(BOARD_ATTR).filter(|b| !b.is_empty()).map(str::to_string),
        embed,
        src,
        rect: (h.rect.x, h.rect.y, h.rect.width, h.rect.height),
        marks: None,
    };
    picture.marks = marks_of(store, pane, &picture);
    store.pane(pane).picture.set_if_changed(Some(picture));
}

/// The marks of every shown control, read again (a board changed).
pub(super) fn refresh_hovers(store: AppStore) {
    for pane in PaneId::ALL {
        let Some(mut hover) = untracked(|| store.pane(pane).picture.get()) else { continue };
        hover.marks = marks_of(store, pane, &hover);
        store.pane(pane).picture.set_if_changed(Some(hover));
    }
}

pub(super) fn cancel_hide(pane: PaneId) {
    if let Some(old) = HIDE.with(|h| h.borrow_mut()[pane.index()].take()) {
        clear_timeout(old);
    }
}

pub(super) fn hide_later(store: AppStore, pane: PaneId) {
    cancel_hide(pane);
    let handle = set_timeout(HIDE_GRACE_MS, move || {
        HIDE.with(|h| h.borrow_mut()[pane.index()] = None);
        if !OVER.with(|o| o.borrow()[pane.index()]) {
            store.pane(pane).picture.set(None);
        }
    });
    HIDE.with(|h| h.borrow_mut()[pane.index()] = Some(handle));
}

/// The pane's text scrolled: the picture moved from under the controls
/// (rinch reports nothing on a scroll, and on the desktop never clears its
/// hover then: joeleaver/rinch#1506).
pub(crate) fn scrolled(store: AppStore, pane: PaneId) {
    cancel_hide(pane);
    OVER.with(|o| o.borrow_mut()[pane.index()] = false);
    if untracked(|| store.pane(pane).picture.with(Option::is_some)) {
        store.pane(pane).picture.set(None);
    }
}

pub(crate) fn now_ms() -> f64 {
    #[cfg(feature = "native")]
    {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
    }
    #[cfg(not(feature = "native"))]
    {
        js_sys::Date::now()
    }
}

/// A release in pane `pane`: Ctrl/Cmd on an embed opens its board, as a link
/// is followed; a plain click leaves the embed selected, like any picture
/// (Joe, 2026-10-20: clicking an embedded board should not navigate). The
/// second of a double-click opens an embed's board, or marks a picture up.
/// Releases over the controls are theirs.
pub(crate) fn pane_mouseup(store: AppStore, pane: PaneId) {
    if OVER.with(|o| o.borrow()[pane.index()]) {
        return;
    }
    let Some(hover) = untracked(|| store.pane(pane).picture.get()) else { return };
    let ctx = rinch::core::get_click_context();
    if ctx.button != rinch::core::MouseButton::Left {
        return;
    }
    let (x, y, w, h) = hover.rect;
    if !(ctx.mouse_x >= x && ctx.mouse_x <= x + w && ctx.mouse_y >= y && ctx.mouse_y <= y + h) {
        return;
    }
    // A drag that selected text and ended on the picture is not a click.
    let selection = crate::editor::editor(pane).selection();
    if selection.from() != selection.to() && (selection.from().0, selection.to().0) != (hover.pos, hover.pos + 1) {
        return;
    }
    if let (Some(url), true) = (&hover.embed, ctx.modifiers.ctrl || ctx.modifiers.meta) {
        open_embed(store, pane, url, false);
        return;
    }
    let now = now_ms();
    let double = LAST_UP.with(|l| {
        let mut l = l.borrow_mut();
        let (at, pos) = l[pane.index()];
        let double = pos == hover.pos && now - at < DOUBLE_CLICK_MS;
        l[pane.index()] = if double { (0.0, usize::MAX) } else { (now, hover.pos) };
        double
    });
    if double {
        match &hover.embed {
            Some(url) => open_embed(store, pane, url, false),
            None if hover.is_picture() => mark_up(store, pane, &hover),
            None => {}
        }
    }
}

/// Open the board node an embed shows: in pane `pane`, or beside it.
pub(super) fn open_embed(store: AppStore, pane: PaneId, url: &BoardUrl, split: bool) {
    let target = if split { crate::pane_view::split_pane(store, pane, crate::panes::Direction::Right).unwrap_or(pane) } else { pane };
    store.link_from.set(Some(target));
    crate::links::follow_href(store, &url.link().to_string());
}

/// "Mark Up...": a picture's board in the board view over the pane; on an
/// embed, the board node itself (there is never a second copy of its marks).
pub(super) fn mark_up(store: AppStore, pane: PaneId, hover: &PictureHover) {
    if let Some(url) = &hover.embed {
        open_embed(store, pane, url, false);
        return;
    }
    let Some(active) = untracked(|| store.pane(pane).active_edit.get()) else { return };
    store.pane(pane).picture.set(None);
    crate::boards::start_markup(store, pane, active.store_id, active.node_id, &hover.src, hover.pos, hover.board.clone());
}

/// The controls' eye: show or hide the markup of what they are over, for
/// everyone (contract section 5). An embed writes the board node itself.
pub(super) fn toggle(store: AppStore, pane: PaneId) {
    let Some(hover) = untracked(|| store.pane(pane).picture.get()) else { return };
    let Some((_, visible)) = hover.marks else { return };
    if let Some(url) = &hover.embed {
        let target = EMBEDS.with(|embeds| match &embeds.borrow().get(&(url.store, url.node))?.state {
            EmbedState::Live { store_id, node_id, doc: Some(doc) } => Some((*store_id, *node_id, Board::of_node(doc))),
            _ => None,
        });
        let Some((store_id, node_id, board)) = target else { return };
        if !store.node_access(store_id, node_id).allows_write() {
            crate::events::show_notice(store, pimble_core::StoreAccess::READ_ONLY_REFUSAL.to_string());
            return;
        }
        let author = crate::shares::author_in(store, store_id, node_id);
        let now = crate::boards::now_stamp();
        if let Some(update) = board.edit(Stamp::new(author.as_ref(), &now), |t| t.set_markup_visible(!visible)).update {
            crate::boards::send_node_update(store, store_id, node_id, update);
        }
        return;
    }
    let Some(board_id) = hover.board.as_deref() else { return };
    let Some(active) = untracked(|| store.pane(pane).active_edit.get()) else { return };
    if !store.node_access(active.store_id, active.node_id).allows_write() {
        crate::events::show_notice(store, pimble_core::StoreAccess::READ_ONLY_REFUSAL.to_string());
        return;
    }
    let update = HOSTS.with(|hosts| {
        let hosts = hosts.borrow();
        let host = hosts.get(&(active.store_id, active.node_id))?;
        let author = crate::shares::author_in(store, active.store_id, active.node_id);
        let now = crate::boards::now_stamp();
        Board::in_text(&host.doc, board_id).edit(Stamp::new(author.as_ref(), &now), |t| t.set_markup_visible(!visible)).update
    });
    if let Some(update) = update {
        crate::boards::send_node_update(store, active.store_id, active.node_id, update);
    }
}

// ── Convert to Node ────────────────────────────────────────────────────

/// A conversion waiting for its node.
pub(super) struct Convert {
    pub(super) pane: PaneId,
    pub(super) host: (StoreId, NodeId),
    pub(super) src: String,
    pub(super) board: Option<String>,
    pub(super) pos: usize,
    pub(super) title: String,
}

/// "Convert to Node" (docs/CANVAS_CONTRACT.md): a canvas node under the note
/// with a copy of the canvas in the text (naming the same blob), and the
/// canvas in the text replaced by an embed of it, in one edit of the text.
pub(super) fn convert(store: AppStore, pane: PaneId, hover: &PictureHover) {
    let Some(active) = untracked(|| store.pane(pane).active_edit.get()) else { return };
    if !store.node_access(active.store_id, active.node_id).allows_write() {
        crate::events::show_notice(store, pimble_core::StoreAccess::READ_ONLY_REFUSAL.to_string());
        return;
    }
    let blob = BlobUrl::parse(&hover.src);
    if blob.is_none() && !hover.is_picture() {
        return;
    }
    let raw = hover.board.as_deref().and_then(|b| {
        HOSTS.with(|hosts| hosts.borrow().get(&(active.store_id, active.node_id)).and_then(|h| Board::in_text(&h.doc, b).read()))
    });
    let board = match raw {
        Some(raw) => {
            let author = crate::shares::author_in(store, active.store_id, active.node_id);
            let now = crate::boards::now_stamp();
            Board::standalone().edit(Stamp::new(author.as_ref(), &now), |t| t.copy_from(&raw)).update
        }
        None => match &blob {
            Some(blob) => {
                let size = crate::pictures::held_bytes(blob)
                    .and_then(|bytes| Picture::decode(&bytes).ok())
                    .map(|p| (p.width(), p.height()))
                    .unwrap_or((hover.rect.2.max(1.0) as u32, hover.rect.3.max(1.0) as u32));
                crate::boards::new_board(Some((blob, size.0, size.1)))
            }
            None => None,
        },
    };
    let Some(board) = board else {
        crate::events::show_notice(store, CONVERT_FAILED.to_string());
        return;
    };
    let fallback = if blob.is_some() { "Picture" } else { "Canvas" };
    let title = if hover.alt.trim().is_empty() { fallback.to_string() } else { hover.alt.clone() };
    let request = NEXT_REQUEST.with(|n| n.replace(n.get() + 1));
    CONVERTS.with(|c| {
        c.borrow_mut().insert(
            request,
            Convert { pane, host: (active.store_id, active.node_id), src: hover.src.clone(), board: hover.board.clone(), pos: hover.pos, title: title.clone() },
        )
    });
    store.pane(pane).picture.set(None);
    crate::boards::create_board_node(store, active.store_id, active.node_id, &title, blob.is_some(), board, Some(request));
}

/// A node made for a request of this module: the picture it was made from
/// becomes an embed of it.
pub(crate) fn node_created(store: AppStore, request: u64, store_id: StoreId, node_id: NodeId) {
    let Some(job) = CONVERTS.with(|c| c.borrow_mut().remove(&request)) else { return };
    let holds = untracked(|| store.pane(job.pane).active_edit.get()).is_some_and(|e| (e.store_id, e.node_id) == job.host);
    if !holds {
        crate::events::show_notice(store, "The note was closed before the canvas node was made; the picture was left as it was.".to_string());
        return;
    }
    let url = BoardUrl::new(store_id, node_id);
    let replaced = crate::editor::editor(job.pane).update(move |state| {
        let pos = find_image(&state.doc, &job.src, job.board.as_deref(), job.pos)?;
        let mut tr = state.tr();
        tr.step(Box::new(SetNodeAttrStep::new(pos, "src", AttrValue::from(url.to_string())))).ok()?;
        tr.step(Box::new(SetNodeAttrStep::new(pos, "alt", AttrValue::from(job.title.as_str())))).ok()?;
        tr.step(Box::new(SetNodeAttrStep { pos, attr: BOARD_ATTR.into(), value: None })).ok()?;
        Some(tr)
    });
    if !replaced {
        crate::events::show_notice(store, "The picture was no longer in the text, so it was not replaced.".to_string());
    }
}
