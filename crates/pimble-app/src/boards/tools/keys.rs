//! The keyboard on a board.

use super::*;

// ── Keys ────────────────────────────────────────────────────────────────────

pub(super) fn key_down(store: AppStore, pane: PaneId, key: &SurfaceKeyData) {
    if with_session(pane, |s| s.text.is_some()).unwrap_or(false) {
        return;
    }
    if super::measure::key_down(store, pane, key) {
        return;
    }
    let primary = key.ctrl || key.meta;
    let lower = key.key.to_ascii_lowercase();
    match key.key.as_str() {
        " " => {
            with_session(pane, |s| s.space = true);
        }
        "Shift" => {
            with_session(pane, |s| s.shift = true);
        }
        "Tab" if !primary && !key.alt => {
            store.pane(pane).board_ui.panels_hidden.update(|h| *h = !*h);
        }
        "x" | "X" if !primary && !key.alt => super::rail::swap_colors(store, pane),
        // Shift+H and Shift+V flip the selection (plain H and V are the
        // Hand and Select).
        k if key.shift && !primary && !key.alt && flip_key(k).is_some() && with_session(pane, |s| !s.selected.is_empty()).unwrap_or(false) => {
            if let Some(axis) = flip_key(k) {
                flip(store, pane, axis);
            }
        }
        "Alt" => {
            with_session(pane, |s| s.alt = true);
        }
        // Enter keeps a paint selection's pixels where they are.
        "Enter" if super::paint_select::active(pane) => super::paint_select::commit(store, pane),
        "Enter" => points::finish_pen(store, pane),
        "[" | "]" if !primary && !key.alt && untracked(|| store.board_tool.get()).paints() => {
            super::paint::step_size(store, pane, key.key == "]");
        }
        "Delete" | "Backspace" if points::anchors_selected(pane) => points::delete_anchors(store, pane),
        // Delete clears a paint selection's pixels.
        "Delete" | "Backspace" if super::paint_select::active(pane) => super::paint_select::clear(store, pane),
        "Delete" | "Backspace" => delete_selected(store, pane),
        "Escape" if super::paint_select::active(pane) => {
            // Escape takes a paint selection back: its pixels go back
            // where they were.
            cancel_gesture(store, pane);
            super::paint_select::cancel(store, pane);
        }
        "Escape" if points::drawing(pane) => {
            // Escape finishes the Pen's path (a press under way is taken
            // back first).
            cancel_gesture(store, pane);
            points::finish_pen(store, pane);
        }
        // Escape with nothing selected leaves a symbol being edited.
        "Escape" if super::stamp::editing(pane) && with_session(pane, |s| s.selected.is_empty() && matches!(s.gesture, Gesture::Idle)).unwrap_or(false) => {
            super::stamp::done(store, pane);
        }
        // Escape with nothing selected finishes marking up a picture in
        // text, as Done does (docs/TOOLBAR_CONTRACT.md "Edit and Done").
        "Escape" if with_session(pane, |s| s.markup.is_some() && s.selected.is_empty() && matches!(s.gesture, Gesture::Idle)).unwrap_or(false) => {
            super::end_markup(store, pane);
        }
        "Escape" => {
            // Escape mid-gesture takes the gesture back, as a cancelled
            // pointer does.
            cancel_gesture(store, pane);
            with_session(pane, |s| {
                s.selected.clear();
                s.points = None;
            });
            after_change(store, pane);
        }
        "ArrowUp" | "ArrowDown" | "ArrowLeft" | "ArrowRight" => {
            let step = if let Some(grid) = snap_grid(store, pane) {
                grid
            } else if key.shift {
                NUDGE * 10.0
            } else {
                NUDGE
            };
            let (dx, dy) = match key.key.as_str() {
                "ArrowUp" => (0.0, -step),
                "ArrowDown" => (0.0, step),
                "ArrowLeft" => (-step, 0.0),
                _ => (step, 0.0),
            };
            nudge(store, pane, dx, dy);
        }
        _ if primary => match lower.as_str() {
            "z" => undo(store, pane, key.shift),
            "y" => undo(store, pane, true),
            "d" => duplicate(store, pane),
            "g" if key.shift => ungroup(store, pane),
            // Ctrl+G while the layers panel has the focus groups the picked
            // layers (docs/DRAWING_CONTRACT.md, "Layer groups").
            "g" if untracked(|| store.pane(pane).board_ui.keys.get()) == super::rail::Keys::Layers => super::layers::group_picked(store, pane),
            "g" => group(store, pane),
            "a" => select_all(store, pane),
            "c" => export::copy_picture(store, pane),
            #[cfg(feature = "native")]
            "v" => super::svg_import::paste(store, pane),
            "l" => toggle_lock(store, pane),
            "]" => reorder(store, pane, if key.shift { Order::Front } else { Order::Forward }),
            "[" => reorder(store, pane, if key.shift { Order::Back } else { Order::Backward }),
            _ => {}
        },
        k if !key.alt => {
            if let Some(tool) = Tool::from_chord(k, key.shift) {
                store.board_tool.set(tool);
            }
        }
        _ => {}
    }
}

/// The flip Shift and a letter asks for: H horizontally, V vertically.
pub(in crate::boards) fn flip_key(key: &str) -> Option<FlipAxis> {
    match key {
        "h" | "H" => Some(FlipAxis::Horizontal),
        "v" | "V" => Some(FlipAxis::Vertical),
        _ => None,
    }
}

/// Undo (or redo) this person's last edit of pane `pane`'s board, never a
/// collaborator's (contract section 4).
pub(crate) fn undo(store: AppStore, pane: PaneId, redo: bool) {
    let Some(held) = with_session(pane, |s| (s.store_id, s.node_id)) else { return };
    // A Pen path under way is finished first, so undo takes it back whole;
    // a paint selection ends with its pixels where they are.
    points::finish_pen(store, pane);
    // A picture being placed goes (nothing of it was written), and that
    // is all this undo does.
    if super::paint_select::drop_placing(store, pane) {
        return;
    }
    super::paint_select::commit(store, pane);
    if !store.node_access(held.0, held.1).allows_write() {
        return;
    }
    let update = with_session(pane, |s| {
        let update = s.undo.as_mut().and_then(|undo| s.board.undo(undo, redo));
        s.sync_view();
        update
    })
    .flatten();
    if let Some(bytes) = update {
        send_update(store, pane, held.0, held.1, bytes);
        // The bar shows the selection as it is again (a feather or an
        // opacity taken back).
        load_selection_style(store, pane);
    }
    after_change(store, pane);
}
