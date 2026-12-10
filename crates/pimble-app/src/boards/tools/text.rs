//! Typing text into a real input over the surface.

use super::*;

// ── Text ────────────────────────────────────────────────────────────────────

/// [`begin_text_new`], for tests.
#[cfg(test)]
pub(in crate::boards) fn begin_text_new_for_test(store: AppStore, pane: PaneId, at: Point) {
    begin_text_new(store, pane, at)
}

/// Start typing a new text element at `at` (created by the first character).
pub(super) fn begin_text_new(store: AppStore, pane: PaneId, at: Point) {
    if !writable_or_say(store, pane) || target_layer(store, pane).is_none() {
        return;
    }
    new_undo_step(pane);
    with_session(pane, |s| {
        s.selected.clear();
        s.text = Some(TextEdit { id: None, kind: Kind::Text, at, last: String::new() });
    });
    open_text_input(store, pane, String::new());
}

/// Start typing into element `id`'s text (a text, a sticky note, the text
/// inside a shape, a frame's name, a connector's label).
pub(super) fn begin_text_existing(store: AppStore, pane: PaneId, id: &str) {
    if !writable_or_say(store, pane) {
        return;
    }
    let found = with_session(pane, |s| {
        let e = s.snapshot().get(id)?;
        let text = e.raw.text.clone().unwrap_or_default();
        s.text = Some(TextEdit { id: Some(id.to_string()), kind: e.raw.kind.clone(), at: Point::new(e.hard_bounds().x, e.hard_bounds().y), last: text.clone() });
        Some(text)
    })
    .flatten();
    let Some(text) = found else { return };
    new_undo_step(pane);
    open_text_input(store, pane, text);
}

fn open_text_input(store: AppStore, pane: PaneId, text: String) {
    let ui = store.pane(pane).board_ui;
    ui.text_value.update(|(n, v)| {
        *n += 1;
        *v = text;
    });
    place_text_box(store, pane);
    // Escape ends the typing; everything else is the input's.
    rinch::core::set_keyboard_interceptor(move |data| {
        if data.key == "Escape" {
            run_on_main_thread(move || end_text(store, pane));
            return true;
        }
        false
    });
    // Focus once the input is shown.
    let _ = set_timeout(0, move || ui::focus_text_input(pane));
}

/// A keystroke in the text input: the element's yrs Text gets the smallest
/// edit from what it holds (so someone typing elsewhere in it keeps theirs);
/// a new text is made by its first character.
pub(in crate::boards) fn text_input(store: AppStore, pane: PaneId, value: String) {
    let Some((id, at)) = with_session(pane, |s| s.text.as_ref().map(|t| (t.id.clone(), t.at))).flatten() else { return };
    match id {
        None => {
            if value.is_empty() {
                return;
            }
            let Some(layer) = target_layer(store, pane) else { return };
            let style = new_style(store, &Kind::Text);
            let element = with_layer(NewElement::new(Kind::Text, Geom::Rect(Rect::new(at.x, at.y, 0.0, 0.0))).with_text(value.clone()).with_style(style), &layer);
            let made = local_edit(store, pane, |t| t.add_element(element));
            with_session(pane, |s| {
                if let (Some(edit), Some(id)) = (s.text.as_mut(), made) {
                    edit.id = Some(id.clone());
                    edit.last = value.clone();
                    s.selected = vec![id];
                }
            });
        }
        Some(id) => {
            with_session(pane, |s| {
                if let Some(edit) = s.text.as_mut() {
                    edit.last = value.clone();
                }
            });
            local_edit(store, pane, |t| t.set_text(&id, &value));
        }
    }
    place_text_box(store, pane);
}

/// Stop typing: an empty text element goes, the input hides.
pub(crate) fn end_text(store: AppStore, pane: PaneId) {
    let Some(edit) = with_session(pane, |s| s.text.take()).flatten() else { return };
    let ui = store.pane(pane).board_ui;
    ui.text_box.set(None);
    rinch::core::clear_keyboard_interceptor();
    ui::release_text_input(pane);
    if let Some(id) = edit.id {
        let empty = with_session(pane, |s| s.snapshot().get(&id).map(|e| e.raw.text.as_deref().unwrap_or("").trim().is_empty())).flatten();
        if empty == Some(true) && edit.kind == Kind::Text {
            local_edit(store, pane, |t| t.delete_element(&id));
        }
    }
    after_change(store, pane);
}

/// The element being typed into changed under the input (a collaborator
/// typed in it too): the input shows the merged text.
pub(in crate::boards) fn text_changed_elsewhere(store: AppStore, pane: PaneId) {
    let merged = with_session(pane, |s| {
        let edit = s.text.as_ref()?;
        let id = edit.id.as_ref()?;
        let e = s.snapshot().get(id);
        match e {
            None => Some(None),
            Some(e) => {
                let now = e.raw.text.clone().unwrap_or_default();
                (now != edit.last).then_some(Some(now))
            }
        }
    })
    .flatten();
    match merged {
        // The element went (deleted by someone else).
        Some(None) => end_text(store, pane),
        Some(Some(text)) => {
            with_session(pane, |s| {
                if let Some(edit) = s.text.as_mut() {
                    edit.last = text.clone();
                }
            });
            store.pane(pane).board_ui.text_value.update(|(n, v)| {
                *n += 1;
                *v = text;
            });
        }
        None => {}
    }
}

/// Where the text input sits over the board: on the text being typed, at
/// its size on screen.
pub(in crate::boards) fn place_text_box(store: AppStore, pane: PaneId) {
    let scale = scale_of(pane);
    let dark = untracked(|| store.dark_mode.get());
    let st = store.board_style;
    let (stroke, font_size, align) = untracked(|| (st.stroke.get(), st.font_size.get(), st.align.get()));
    let placed = with_session(pane, |s| {
        let edit = s.text.as_ref()?;
        let zoom = s.view.zoom();
        let bg = background(dark);
        let board_bg = format!("rgba({}, {}, {}, 0.92)", bg.r, bg.g, bg.b);
        let (rect, font, color, background_css, align) = match edit.id.as_ref().and_then(|id| s.snapshot().get(id)) {
            None => {
                let w = (font_size * 6.0).max(120.0 / zoom * scale);
                (Rect::new(edit.at.x, edit.at.y, w, font_size * 1.3), font_size, stroke.clone(), board_bg, align)
            }
            Some(e) => {
                let k = (e.world.sx * e.world.sy - e.world.kx * e.world.ky).abs().sqrt().max(1e-3);
                let font = e.style.font_size * k;
                let world_rect = |r: &Rect| Rect::new(r.x * e.world.sx + e.world.tx, r.y * e.world.sy + e.world.ty, r.w * e.world.sx, r.h * e.world.sy);
                let pivot = world_rect(&e.pivot_bounds);
                let color = Color { a: 255, ..e.style.stroke }.to_hex();
                match e.raw.kind {
                    Kind::Sticky => {
                        let fill = e.style.fill.unwrap_or(pimble_board::STICKY_YELLOW);
                        let tb = e.text_box.map(|r| world_rect(&r)).unwrap_or(pivot);
                        let h = tb.h.max(pivot.h - (tb.y - pivot.y) * 2.0);
                        (Rect::new(tb.x, tb.y, tb.w, h), font, color, fill.to_hex(), e.style.align)
                    }
                    Kind::Rect | Kind::Ellipse | Kind::Diamond | Kind::Callout => {
                        let pad = font * 0.4;
                        let r = Rect::new(pivot.x + pad, pivot.center().y - font * 0.75, (pivot.w - 2.0 * pad).max(font * 4.0), font * 1.5);
                        (r, font, color, board_bg, e.style.align)
                    }
                    Kind::Frame => {
                        let r = Rect::new(pivot.x, pivot.y - font * 1.5, pivot.w.max(font * 8.0), font * 1.35);
                        (r, font, "#616161".to_string(), board_bg, Align::Left)
                    }
                    Kind::Connector => {
                        let (a, b) = e.route.unwrap_or_default();
                        let mid = Point::new((a.x + b.x) / 2.0, (a.y + b.y) / 2.0);
                        (Rect::new(mid.x - font * 4.0, mid.y - font * 0.7, font * 8.0, font * 1.4), font, color, board_bg, Align::Center)
                    }
                    _ => {
                        let tb = e.text_box.map(|r| world_rect(&r)).unwrap_or(pivot);
                        let w = tb.w.max(font * 6.0);
                        (Rect::new(tb.x, tb.y, w, tb.h.max(font * 1.3)), font, color, board_bg, e.style.align)
                    }
                }
            }
        };
        let (x, y, w, h) = s.to_screen(&rect);
        Some(TextBox {
            x: x / scale,
            y: y / scale,
            w: (w / scale).max(40.0),
            h: (h / scale).max(18.0),
            font_px: (font * zoom / scale).max(6.0),
            color,
            background: background_css,
            align,
        })
    })
    .flatten();
    store.pane(pane).board_ui.text_box.set_if_changed(placed);
}
