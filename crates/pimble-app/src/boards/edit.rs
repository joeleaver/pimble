//! Local edits of a pane's board (refused when this device may only read it),
//! the "Meaning" section's writes, sliders, undo steps, and what follows
//! every change.

use super::*;

/// Whether this device may write pane `pane`'s board; says the read-only
/// sentence when it may not.
pub(super) fn writable_or_say(store: AppStore, pane: PaneId) -> bool {
    let Some(held) = with_session(pane, |s| (s.store_id, s.node_id)) else { return false };
    if store.node_access(held.0, held.1).allows_write() {
        return true;
    }
    crate::events::show_notice(store, pimble_core::StoreAccess::READ_ONLY_REFUSAL.to_string());
    false
}

/// One local edit of pane `pane`'s board, stamped with who and when: refused
/// (with the sentence) when this device may only read the node. Answers the
/// closure's result.
pub(super) fn local_edit<R>(store: AppStore, pane: PaneId, f: impl FnOnce(&mut BoardTxn<'_, '_>) -> pimble_board::doc::Result<R>) -> Option<R> {
    local_edit_saying(store, pane, false, f)
}

/// [`local_edit`] that says every refusal (combining, flipping, SVG in:
/// `pimble-board`'s refusals are sentences), not only a lock's.
pub(super) fn local_edit_said<R>(store: AppStore, pane: PaneId, f: impl FnOnce(&mut BoardTxn<'_, '_>) -> pimble_board::doc::Result<R>) -> Option<R> {
    local_edit_saying(store, pane, true, f)
}

/// Why a local edit changed nothing.
#[derive(Debug)]
pub(super) enum NotEdited {
    /// The pane shows no board any more.
    Closed,
    /// This device may only read the node.
    ReadOnly,
    /// The board said no: a lock, or a tool that does not apply.
    Refused(pimble_board::BoardError),
}

impl std::fmt::Display for NotEdited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotEdited::Closed => f.write_str(CANVAS_CLOSED),
            NotEdited::ReadOnly => f.write_str(pimble_core::StoreAccess::READ_ONLY_REFUSAL),
            NotEdited::Refused(e) => write!(f, "{e}"),
        }
    }
}

/// [`local_edit`] that says nothing itself: the caller says why not.
pub(super) fn try_local_edit<R>(store: AppStore, pane: PaneId, f: impl FnOnce(&mut BoardTxn<'_, '_>) -> pimble_board::doc::Result<R>) -> Result<R, NotEdited> {
    let held = with_session(pane, |s| (s.store_id, s.node_id)).ok_or(NotEdited::Closed)?;
    if !store.node_access(held.0, held.1).allows_write() {
        return Err(NotEdited::ReadOnly);
    }
    first_mark(store, pane, held);
    let author = crate::shares::author_in(store, held.0, held.1);
    let now = now_stamp();
    let (result, update) = with_session(pane, |s| {
        let edited = s.board.edit(Stamp::new(author.as_ref(), &now), f);
        s.sync_view();
        (edited.result, edited.update)
    })
    .ok_or(NotEdited::Closed)?;
    if let Some(bytes) = update {
        send_update(store, pane, held.0, held.1, bytes);
    }
    after_change(store, pane);
    result.map_err(NotEdited::Refused)
}

pub(super) fn local_edit_saying<R>(store: AppStore, pane: PaneId, say: bool, f: impl FnOnce(&mut BoardTxn<'_, '_>) -> pimble_board::doc::Result<R>) -> Option<R> {
    match try_local_edit(store, pane, f) {
        Ok(r) => Some(r),
        Err(NotEdited::Closed) => None,
        // The tools check locks before they write; a lock that arrived from
        // someone else in between is said the way the board says it.
        Err(NotEdited::Refused(e)) if !say && !e.is_lock() => {
            tracing::info!("a board edit was refused: {e}");
            None
        }
        Err(e) => {
            crate::events::show_notice(store, e.to_string());
            None
        }
    }
}

thread_local! {
    /// Per pane: the note last typed in the "Meaning" section, and for what,
    /// so the box is not given back what it just sent.
    pub(super) static NOTE_TYPED: RefCell<[Option<(MeaningTarget, String)>; MAX_PANES]> = const { RefCell::new([None, None, None, None]) };
}

/// Publish what the "Meaning" section shows for pane `pane`: the one
/// selected element, or else the picked layer (the top unlocked one when none
/// is picked, as the layers panel picks).
pub(crate) fn publish_meaning(pane: PaneId, ui: PaneUi) {
    let picked = untracked(|| ui.layer.get());
    let view = with_session(pane, |s| {
        let snapshot = s.snapshot();
        if !snapshot.exists {
            return None;
        }
        if let [id] = s.selected.as_slice() {
            let e = snapshot.get(id)?;
            let label = tools::kind_label(e);
            let heading = match e.raw.text.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                Some(text) => {
                    let short: String = text.chars().take(32).collect();
                    let more = if text.chars().count() > 32 { "…" } else { "" };
                    format!("{label}: {}{more}", short.replace('\n', " "))
                }
                None => label,
            };
            return Some(MeaningView {
                target: MeaningTarget::Element(id.clone()),
                heading,
                note: e.raw.note.clone().unwrap_or_default(),
                fields: e.raw.fields.clone(),
            });
        }
        let layer = match &picked {
            Some(id) => snapshot.layer(id),
            None => snapshot.layer_for_new(None).ok(),
        }?;
        Some(MeaningView {
            target: MeaningTarget::Layer(layer.id.clone()),
            heading: format!("Layer: {}", layer.name),
            note: layer.note.clone().unwrap_or_default(),
            fields: layer.fields.clone(),
        })
    })
    .flatten();
    let before = untracked(|| ui.meaning.get());
    if let Some(v) = &view {
        let typed = NOTE_TYPED.with(|t| t.borrow()[pane.index()].clone());
        let same_target = before.as_ref().is_some_and(|b| b.target == v.target);
        let echo = typed.as_ref().is_some_and(|(target, text)| *target == v.target && *text == v.note);
        // A new target, or someone else's edit of this note: the box takes it.
        if !same_target || (!echo && before.as_ref().is_some_and(|b| b.note != v.note)) {
            let count = untracked(|| ui.note_value.get().0) + 1;
            ui.note_value.set((count, v.note.clone()));
            if !same_target {
                NOTE_TYPED.with(|t| t.borrow_mut()[pane.index()] = None);
                ui.field_edit.set((String::new(), String::new()));
            }
        }
    }
    ui.meaning.set_if_changed(view);
}

/// The note box was typed in: write it to its target.
pub(crate) fn write_note(store: AppStore, pane: PaneId, note: String) {
    let ui = store.pane(pane).board_ui;
    let Some(target) = untracked(|| ui.meaning.get()).map(|m| m.target) else { return };
    // One undo step per stretch of typing in one note.
    let first = NOTE_TYPED.with(|t| t.borrow()[pane.index()].as_ref().map(|(tg, _)| tg != &target).unwrap_or(true));
    if first {
        new_undo_step(pane);
    }
    NOTE_TYPED.with(|t| t.borrow_mut()[pane.index()] = Some((target.clone(), note.clone())));
    local_edit(store, pane, |t| match &target {
        MeaningTarget::Element(id) => t.set_note(id, &note),
        MeaningTarget::Layer(id) => t.set_layer_note(id, &note),
    });
}

/// Set (or with `None` remove) a field of the "Meaning" section's target.
pub(crate) fn write_field(store: AppStore, pane: PaneId, name: &str, value: Option<&str>) {
    let ui = store.pane(pane).board_ui;
    let Some(target) = untracked(|| ui.meaning.get()).map(|m| m.target) else { return };
    if name.trim().is_empty() {
        return;
    }
    new_undo_step(pane);
    local_edit(store, pane, |t| match &target {
        MeaningTarget::Element(id) => t.set_field(id, name, value),
        MeaningTarget::Layer(id) => t.set_layer_field(id, name, value),
    });
}

/// A slider's change in `pane` about to be written: when the last one came
/// moments ago (the slider is being dragged), the undo clock is held at that
/// change's time so this one joins its undo step however long the frames
/// between them took, and true is answered (call [`slider_done`] after the
/// edit). A drag is then one undo step.
pub(crate) fn slider_dragging(pane: PaneId) -> bool {
    thread_local! {
        static LAST: std::cell::RefCell<HashMap<PaneId, (f64, u64)>> = std::cell::RefCell::new(HashMap::new());
    }
    let now = now_ms();
    let last = LAST.with(|l| l.borrow().get(&pane).copied());
    match last.filter(|(t, _)| now - t < 1500.0) {
        Some((_, stamp)) => {
            LAST.with(|l| l.borrow_mut().insert(pane, (now, stamp)));
            with_session(pane, |s| s.clock.store(stamp, std::sync::atomic::Ordering::Relaxed));
            true
        }
        None => {
            // This change is written at the held time too, so the ones that
            // follow (held at the same time) are never "before" it.
            let stamp = now.max(1.0) as u64;
            LAST.with(|l| l.borrow_mut().insert(pane, (now, stamp)));
            with_session(pane, |s| s.clock.store(stamp, std::sync::atomic::Ordering::Relaxed));
            false
        }
    }
}

/// After a slider's change written: the undo clock is the real one again.
pub(crate) fn slider_done(pane: PaneId) {
    with_session(pane, |s| s.clock.store(0, std::sync::atomic::Ordering::Relaxed));
}

/// Start a new undo step: the next edit is taken back on its own, however
/// soon after the last.
pub(super) fn new_undo_step(pane: PaneId) {
    with_session(pane, |s| {
        if let Some(undo) = s.undo.as_mut() {
            undo.reset();
        }
    });
}

/// After the pane's board or view changed: what floats over the board and the
/// panels follow, then the surface is handed a frame if one is due.
pub(super) fn after_change(store: AppStore, pane: PaneId) {
    let scale = scale_of(pane);
    remember_camera(pane, scale);
    let state = store.pane(pane);
    let ui = state.board_ui;
    // Set after the session is let go of: a signal set while it is held
    // runs effects that may want it.
    let mut pins_out: Option<Vec<PinView>> = None;
    let published = with_session(pane, |s| {
        let snapshot = s.snapshot();
        let marks = (snapshot.markup_count(), snapshot.markup_visible);
        let logical = |r: (f32, f32, f32, f32)| (r.0 / scale, r.1 / scale, r.2 / scale, r.3 / scale);
        // Direct select shows the points of what it edits, not its box.
        let pointing: Option<Vec<String>> = s.points.as_ref().map(|p| p.ids().cloned().collect());
        let outlines: Vec<(f32, f32, f32, f32)> = s
            .selected
            .iter()
            .filter(|id| !pointing.as_ref().is_some_and(|ids| ids.contains(*id)))
            .filter_map(|id| snapshot.get(id))
            .map(|e| logical(s.to_screen(&e.hard_bounds())))
            .collect();
        let handles = if let Some(b) = s.paint_sel.as_ref().and_then(|sel| sel.box_now()) {
            // A paint selection's handles, on its pixels where they are now.
            Some(logical(s.to_screen(&b)))
        } else if pointing.is_none() && s.selected.iter().any(|id| s.editable(id)) {
            s.selection_bounds().map(|b| logical(s.to_screen(&b)))
        } else {
            None
        };
        let layers = layers::rows_of(snapshot);
        let kinds: Vec<Kind> = s.selected.iter().filter_map(|id| snapshot.get(id)).map(|e| e.raw.kind.clone()).collect();
        let zoom = (s.view.zoom() / scale * 100.0).round();
        let frames: Vec<(String, String)> = snapshot
            .frames()
            .into_iter()
            .map(|e| (e.raw.id.clone(), e.raw.text.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "Frame".to_string())))
            .collect();
        let picture = s.selected.len() == 1 && snapshot.get(&s.selected[0]).is_some_and(|e| e.raw.kind.is_picture());
        let authors = snapshot.authors().len();
        let marquee = match &s.gesture {
            Gesture::Marquee { start, now, .. } | Gesture::PointMarquee { start, now, .. } => {
                let (x0, y0) = (start.0.min(now.0), start.1.min(now.1));
                Some(logical((x0, y0, (start.0 - now.0).abs(), (start.1 - now.1).abs())))
            }
            _ => None,
        };
        // Pins (a board node's own board only; markup on a picture in text
        // has none yet).
        let pins: Vec<PinView> = if untracked(|| state.markup.get()) {
            Vec::new()
        } else {
            crate::discussions::board_pins(store, s.store_id, s.node_id)
                .into_iter()
                .enumerate()
                .map(|(i, pin)| {
                    let (x, y) = s.view.board_to_screen(Point::new(pin.x, pin.y));
                    PinView { store_id: s.store_id, node_id: pin.node_id, x: x / scale, y: y / scale, number: i + 1, title: pin.title, count: pin.count, unread: pin.unread }
                })
                .collect()
        };
        pins_out = Some(pins);
        (marks, outlines, handles, layers, frames, picture, authors, marquee, s.selected.len(), kinds, zoom)
    });
    if let Some(pins) = pins_out {
        ui.pins.set(pins);
    }
    // An image opens on the arrow, a whiteboard on select (contract section
    // 4), once its board is here.
    let opening = with_session(pane, |s| {
        if s.tool_chosen || !s.snapshot().exists {
            return None;
        }
        s.tool_chosen = true;
        // An image's picture is in a locked layer of its own; pictures put on
        // a whiteboard are not.
        let snapshot = s.snapshot();
        Some(snapshot.elements.iter().any(|e| e.raw.kind.is_picture() && snapshot.in_locked_layer(e)))
    })
    .flatten();
    if let Some(picture) = opening {
        if untracked(|| store.focused_pane.get()) == pane {
            store.board_tool.set(if picture { Tool::Arrow } else { Tool::Select });
        }
    }
    match published {
        Some((marks, outlines, handles, layers, frames, picture, authors, marquee, count, kinds, zoom)) => {
            state.board_marks.set_if_changed(marks);
            ui.outlines.set_if_changed(outlines);
            ui.handles.set_if_changed(handles);
            ui.selected.set_if_changed(count);
            ui.selected_kinds.set_if_changed(kinds);
            ui.zoom.set_if_changed(zoom);
            // The selected layer must still exist.
            let chosen = untracked(|| ui.layer.get());
            if chosen.as_ref().is_some_and(|id| !layers.iter().any(|l| &l.id == id)) {
                ui.layer.set(None);
            }
            let extra = untracked(|| ui.picked_layers.get());
            if extra.iter().any(|id| !layers.iter().any(|l| &l.id == id)) {
                ui.picked_layers.set(extra.into_iter().filter(|id| layers.iter().any(|l| &l.id == id)).collect());
            }
            ui.layers.set_if_changed(layers);
            publish_meaning(pane, ui);
            ui.frames.set_if_changed(frames);
            ui.picture_selected.set_if_changed(picture);
            ui.authors.set_if_changed(authors);
            ui.marquee.set_if_changed(marquee);
            tools::place_text_box(store, pane);
            ui::refresh_card_labels(store, pane);
        }
        None => {
            ui.outlines.set_if_changed(Vec::new());
            ui.handles.set_if_changed(None);
        }
    }
    stamp::publish(store, pane);
    measure::publish(store, pane);
    points::refresh_overlay(store, pane);
    present(pane);
    nav::changed(store, pane);
    paint::thumbs_due(store, pane);
    draw_others(store, pane);
    crate::presence::moved(store, pane);
}
