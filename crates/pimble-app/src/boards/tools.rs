//! The pointer and the keyboard on a board (docs/IMAGE_MARKUP_CONTRACT.md
//! section 4): every tool, the selection (hit testing on the shapes' own
//! geometry, a marquee, shift to add), moving, resizing and rotating,
//! typing text into a real input over the surface, and arranging
//! (duplicate, order, group, lock, align and distribute).
//!
//! Everything a gesture writes is one `Board::edit` through
//! [`super::local_edit`], written about every 80 ms while the pointer moves
//! (so others watch it happen) and once more on release.

use pimble_board::recipe::{CARD_SIZE, STICKY_SIZE};
use pimble_board::{End, Side};
use rinch::render_surface::{SurfacePointer, SurfacePointerKind};

use super::rail::{controls_of, Well};
use super::*;
use pimble_board::{CombineOp, FlipAxis, Paint};

/// Two presses closer than this are a double-click.
const DOUBLE_CLICK_MS: f64 = 450.0;
/// How near (logical pixels) a press must be to a handle to take it.
const HANDLE_REACH: f32 = 7.0;
/// How far above the selection box the rotate handle sits, logical pixels.
pub(super) const ROTATE_OFFSET: f32 = 22.0;
/// A drag shorter than this (logical pixels) is a click.
const CLICK_SLOP: f32 = 3.0;
/// How near (logical pixels) the pointer must be to an element to hit it.
const HIT_SLOP: f32 = 5.0;
/// How far an arrow key moves the selection, board units (shift: ten times).
const NUDGE: f32 = 1.0;
/// Where a duplicate lands, board units from the original.
const DUPLICATE_OFFSET: f32 = 16.0;
/// A shape's size when it is clicked rather than dragged out, board units.
/// A sticky note's and a node card's are `pimble-board`'s, which the MCP
/// gives them too.
const CLICKED_SHAPE: (f32, f32) = (160.0, 100.0);

// ── Events ──────────────────────────────────────────────────────────────────

/// Which keys a focused board keeps from the rest of the app.
pub(super) fn claims_key(pane: PaneId, key: &SurfaceKeyData) -> bool {
    // While text is being typed every key is the input's (in the browser the
    // surface still hears the keys of the page it was last pressed in).
    if with_session(pane, |s| s.text.is_some()).unwrap_or(false) {
        return false;
    }
    // A size typed for what is being (or was just) drawn
    // (docs/MEASURE_CONTRACT.md section 4).
    if super::measure::claims_key(pane, key) {
        return true;
    }
    let primary = key.ctrl || key.meta;
    let pointing = points::drawing(pane) || points::editing(pane);
    let active = with_session(pane, |s| !s.selected.is_empty() || !matches!(s.gesture, Gesture::Idle)).unwrap_or(false) || pointing;
    let selected = with_session(pane, |s| !s.selected.is_empty()).unwrap_or(false) || points::anchors_selected(pane);
    let painting = untracked(|| store_tool()).is_some_and(Tool::paints);
    let paint_selection = super::paint_select::active(pane);
    match key.key.as_str() {
        " " | "Shift" => true,
        // Alt breaks a handle's link while the Pen or Direct select works,
        // and picks a color while a brush paints.
        "Alt" => pointing || painting,
        // `[` and `]` resize the brush (Ctrl with them orders the selection).
        "[" | "]" if !primary && !key.alt => painting,
        "Enter" => points::drawing(pane) || paint_selection,
        // Tab hides the panels (docs/DRAWING_CONTRACT.md section 4).
        "Tab" => !primary && !key.alt,
        "x" | "X" if !primary && !key.alt => true,
        "Delete" | "Backspace" => selected || paint_selection,
        "Escape" => active || paint_selection || super::stamp::editing(pane) || with_session(pane, |s| s.markup.is_some()).unwrap_or(false),
        "ArrowUp" | "ArrowDown" | "ArrowLeft" | "ArrowRight" => selected,
        // Ctrl+V is the board's on the desktop; in the browser it is left to
        // the page, whose `paste` brings the clipboard's files
        // (`install_browser_handlers`).
        _ if primary && cfg!(feature = "native") && key.key.eq_ignore_ascii_case("v") => true,
        _ if primary => matches!(
            key.key.to_ascii_lowercase().as_str(),
            "z" | "y" | "d" | "g" | "a" | "c" | "]" | "[" | "l"
        ),
        _ if key.alt => false,
        k => Tool::from_chord(k, key.shift).is_some(),
    }
}

/// The board tool, as the keys that do not know the app see it.
fn store_tool() -> Option<Tool> {
    APP.with(Cell::get).map(|store| store.board_tool.get())
}

/// How far a plain wheel turn moves the board's content (physical pixels
/// are this times the scale): Ctrl+wheel zooms (it arrives as `Pinch`), a
/// wheel pans, vertically unless the event moves sideways or shift is held.
/// The desktop's deltas carry winit's sign (positive: the content moves down
/// or right), the browser's the DOM's (positive: scrolled down or right, so
/// the content moves up or left).
fn wheel_pan(delta_x: f32, delta_y: f32, shift: bool) -> (f32, f32) {
    let (mut x, mut y) = if cfg!(feature = "native") { (delta_x, delta_y) } else { (-delta_x, -delta_y) };
    if shift && x == 0.0 {
        (x, y) = (y, 0.0);
    }
    (x, y)
}

/// The pressure a pointer draws with: a pen's (or a finger's, where the
/// screen measures it) as reported, a mouse's always 0.5.
fn pressure_of(pointer: &SurfacePointer) -> f32 {
    match pointer.kind {
        SurfacePointerKind::Pen | SurfacePointerKind::Eraser | SurfacePointerKind::Touch if pointer.pressure.is_finite() => {
            pointer.pressure.clamp(0.0, 1.0)
        }
        _ => 0.5,
    }
}

/// The middle of the first two fingers down.
fn two_finger_center(touches: &[(u64, (f32, f32))]) -> Option<(f32, f32)> {
    let [(_, a), (_, b), ..] = touches else { return None };
    Some(((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0))
}

/// The pointer is no longer over the board: it left the surface, or went
/// onto the chrome floating over it (where the surface hears no leave):
/// the brush cursor and the Pen's segment to the pointer go, and so does
/// this person's pointer for everyone else.
pub(super) fn pointer_off(store: AppStore, pane: PaneId) {
    let was = with_session(pane, |s| std::mem::replace(&mut s.over, false)).unwrap_or(false);
    if !was {
        return;
    }
    points::refresh_overlay(store, pane);
    present(pane);
    crate::presence::moved(store, pane);
    store.pane(pane).board_ui.tip.set_if_changed(None);
}

pub(super) fn on_event(store: AppStore, pane: PaneId, event: SurfaceEvent) {
    if with_session(pane, |_| ()).is_none() {
        return;
    }
    let scale = scale_of(pane);
    let ui = store.pane(pane).board_ui;
    // A press, a scroll, a pinch or a key on the board is the person here
    // taking it back from whoever it follows.
    if matches!(event, SurfaceEvent::PointerDown { .. } | SurfaceEvent::MouseWheel { .. } | SurfaceEvent::Pinch { .. } | SurfaceEvent::KeyDown(_)) {
        crate::presence::follow::stop(pane);
    }
    match event {
        SurfaceEvent::PointerDown { x, y, button, pointer } => pointer_down(store, pane, x * scale, y * scale, button, pointer),
        SurfaceEvent::PointerMove { x, y, pointer } => {
            ui.hover.set_if_changed(true);
            with_session(pane, |s| {
                s.over = true;
                s.pointer = (x * scale, y * scale);
            });
            pointer_move(store, pane, x * scale, y * scale, pointer);
            crate::presence::moved(store, pane);
        }
        SurfaceEvent::PointerUp { x, y, button, pointer } => {
            let touch = pointer.kind == SurfacePointerKind::Touch;
            pointer_up(store, pane, x * scale, y * scale, button, pointer);
            // A finger lifted is no longer anywhere.
            if touch {
                with_session(pane, |s| s.over = false);
                crate::presence::moved(store, pane);
            }
        }
        SurfaceEvent::PointerCancel { pointer } => pointer_cancel(store, pane, pointer),
        SurfaceEvent::Pinch { x, y, scale: factor } => zoom_about(store, pane, x * scale, y * scale, factor),
        SurfaceEvent::MouseWheel { delta_x, delta_y, .. } => {
            let shift = with_session(pane, |s| s.shift).unwrap_or(false);
            let (dx, dy) = wheel_pan(delta_x, delta_y, shift);
            if dx == 0.0 && dy == 0.0 {
                return;
            }
            with_session(pane, |s| s.view.pan_by(dx * scale, dy * scale));
            camera_moved(store, pane);
        }
        SurfaceEvent::KeyDown(key) => key_down(store, pane, &key),
        SurfaceEvent::KeyUp(key) => {
            with_session(pane, |s| match key.key.as_str() {
                " " => s.space = false,
                "Shift" => s.shift = false,
                "Alt" => s.alt = false,
                _ => {}
            });
        }
        SurfaceEvent::MouseEnter { .. } => ui.hover.set_if_changed(true),
        SurfaceEvent::MouseLeave => {
            with_session(pane, |s| s.space = false);
            pointer_off(store, pane);
            // A moment's grace, so the pointer can reach the markup control.
            let _ = set_timeout(600, move || ui.hover.set_if_changed(false));
        }
        SurfaceEvent::FocusLost => {
            with_session(pane, |s| {
                s.space = false;
                s.shift = false;
                s.alt = false;
            });
        }
        SurfaceEvent::DragOver { x, y } | SurfaceEvent::DragEnter { x, y } => {
            with_session(pane, |s| s.pointer = (x * scale, y * scale));
        }
        SurfaceEvent::Drop { x, y } => {
            with_session(pane, |s| s.pointer = (x * scale, y * scale));
            drop_tree_row(store, pane);
        }
        _ => {}
    }
}

/// Zoom by `factor` about physical pixel (`px`, `py`) (a pinch, Ctrl+wheel),
/// re-rendering at the new zoom once it has been still for a moment.
pub(super) fn zoom_about(store: AppStore, pane: PaneId, px: f32, py: f32, factor: f32) {
    if !factor.is_finite() || factor <= 0.0 {
        return;
    }
    let generation = with_session(pane, |s| {
        s.view.zoom_at(px, py, factor);
        s.settle_generation += 1;
        s.settle_generation
    });
    camera_moved(store, pane);
    if let Some(generation) = generation {
        let _ = set_timeout(SETTLE_MS, move || {
            let settled = with_session(pane, |s| s.settle_generation == generation && s.view.settle(&picture_source()));
            if settled == Some(true) {
                present(pane);
            }
        });
    }
}

// ── Pointers ────────────────────────────────────────────────────────────────

/// A mouse button, pen tip or finger went down. One finger acts as the
/// tool does (the pen draws, the hand pans, select selects); a second finger
/// cancels what the first began and the two pan and zoom; a pen's eraser
/// end erases whatever the tool. One gesture at a time: presses of another
/// pointer, or another button of the same one, meanwhile start nothing.
pub(super) fn pointer_down(store: AppStore, pane: PaneId, px: f32, py: f32, button: SurfaceMouseButton, pointer: SurfacePointer) {
    if pointer.kind == SurfacePointerKind::Touch {
        let fingers = with_session(pane, |s| {
            s.touches.retain(|t| t.0 != pointer.id);
            s.touches.push((pointer.id, (px, py)));
            s.touches.len()
        })
        .unwrap_or(0);
        if fingers >= 2 {
            if fingers == 2 {
                cancel_gesture(store, pane);
                with_session(pane, |s| s.gesture = Gesture::Pinch);
            }
            return;
        }
    }
    let busy = with_session(pane, |s| s.driver.is_some() || matches!(s.gesture, Gesture::Pinch)).unwrap_or(true);
    if busy || button == SurfaceMouseButton::Right {
        return;
    }
    with_session(pane, |s| {
        s.driver = Some((pointer.id, button));
        s.pressure = pressure_of(&pointer);
        s.paint_pressure = super::paint::brush_pressure(pointer.kind, pointer.pressure).unwrap_or(0.0);
    });
    let eraser = pointer.kind == SurfacePointerKind::Eraser;
    press_button(store, pane, px, py, button, eraser.then_some(Tool::Eraser));
}

/// A pointer moved: two fingers pan (their spread zooms through `Pinch`),
/// the pointer driving the gesture carries it on, any other only hovers.
pub(super) fn pointer_move(store: AppStore, pane: PaneId, px: f32, py: f32, pointer: SurfacePointer) {
    if pointer.kind == SurfacePointerKind::Touch {
        let pinching = with_session(pane, |s| {
            let before = two_finger_center(&s.touches);
            if let Some(t) = s.touches.iter_mut().find(|t| t.0 == pointer.id) {
                t.1 = (px, py);
            }
            if !matches!(s.gesture, Gesture::Pinch) {
                return false;
            }
            if let (Some(a), Some(b)) = (before, two_finger_center(&s.touches)) {
                s.view.pan_by(b.0 - a.0, b.1 - a.1);
            }
            true
        })
        .unwrap_or(false);
        if pinching {
            camera_moved(store, pane);
            return;
        }
    }
    let driving = with_session(pane, |s| match s.driver {
        Some((id, _)) if id == pointer.id => {
            // A pen can report no pressure for a moment mid-stroke; keep the
            // last it had rather than drawing a pinch.
            let p = pressure_of(&pointer);
            if p > 0.0 {
                s.pressure = p;
            }
            if let Some(p) = super::paint::brush_pressure(pointer.kind, pointer.pressure) {
                s.paint_pressure = p;
            }
            Some(true)
        }
        Some(_) => None,
        None => Some(false),
    })
    .flatten();
    match driving {
        Some(true) => pointer_moved(store, pane, px, py),
        // Hovering: a mouse or a pen in range, never a finger.
        Some(false) if pointer.kind != SurfacePointerKind::Touch => pointer_moved(store, pane, px, py),
        _ => {}
    }
}

/// A press that started on the surface ended (wherever the pointer is now:
/// the surface keeps the pointer from its press to its release). Only the
/// release of the button that began the gesture ends it.
pub(super) fn pointer_up(store: AppStore, pane: PaneId, px: f32, py: f32, button: SurfaceMouseButton, pointer: SurfacePointer) {
    if pointer.kind == SurfacePointerKind::Touch {
        let pinching = with_session(pane, |s| {
            s.touches.retain(|t| t.0 != pointer.id);
            let pinching = matches!(s.gesture, Gesture::Pinch);
            if pinching && s.touches.is_empty() {
                s.gesture = Gesture::Idle;
            }
            pinching
        })
        .unwrap_or(false);
        if pinching {
            return;
        }
    }
    let ends = with_session(pane, |s| {
        let ends = s.driver == Some((pointer.id, button));
        if ends {
            s.driver = None;
        }
        ends
    })
    .unwrap_or(false);
    if ends {
        pointer_released(store, pane, px, py);
    }
}

/// The platform took a pointer away (a cancelled touch, a palm rejected):
/// what it was doing is undone, as if it had not happened.
pub(super) fn pointer_cancel(store: AppStore, pane: PaneId, pointer: SurfacePointer) {
    let driving = with_session(pane, |s| {
        s.touches.retain(|t| t.0 != pointer.id);
        if matches!(s.gesture, Gesture::Pinch) && s.touches.is_empty() {
            s.gesture = Gesture::Idle;
        }
        s.driver.is_some_and(|(id, _)| id == pointer.id)
    })
    .unwrap_or(false);
    if driving {
        cancel_gesture(store, pane);
    }
}

/// Drop the gesture under way as if it had not happened: a stroke and a
/// shape or connector being made go (nothing is written for a stroke
/// cancelled in its first moments), what a move, resize or rotation wrote is
/// written back as it was, a marquee leaves the selection it started from.
/// Erasing is not taken back (each erase is its own edit; undo has it).
pub(super) fn cancel_gesture(store: AppStore, pane: PaneId) {
    let Some(gesture) = with_session(pane, |s| {
        s.driver = None;
        std::mem::replace(&mut s.gesture, Gesture::Idle)
    }) else {
        return;
    };
    let Err(gesture) = points::cancelled(store, pane, gesture) else { return };
    let Err(gesture) = super::gradient::cancelled(store, pane, gesture) else { return };
    let Err(gesture) = super::paint_select::cancelled(store, pane, gesture) else { return };
    match gesture {
        Gesture::Paint(stroke) => super::paint::cancelled(store, pane, stroke),
        Gesture::Stamp(stamping) => super::stamp::cancelled(store, pane, stamping),
        Gesture::Stroke { id, .. } => {
            with_session(pane, |s| s.view.cancel_stroke());
            if let Some(id) = id {
                local_edit(store, pane, |t| t.delete_element(&id));
            }
        }
        Gesture::Shape { id: Some(id), .. } | Gesture::Connector { id: Some(id), .. } => {
            local_edit(store, pane, |t| t.delete_element(&id));
        }
        Gesture::Move { bases, written_at, .. } if written_at > 0.0 => {
            let writes: Vec<_> = bases.iter().filter_map(|b| translated(b, 0.0, 0.0)).collect();
            write_elements(store, pane, &writes);
        }
        Gesture::Resize { bounds, bases, written_at, .. } if written_at > 0.0 => {
            let writes: Vec<_> = bases.iter().filter_map(|b| resized(b, &bounds, &bounds)).collect();
            write_elements(store, pane, &writes);
        }
        Gesture::Rotate { center, bases, written_at, .. } if written_at > 0.0 => {
            let writes: Vec<_> = bases.iter().filter_map(|b| rotated(b, center, 0.0)).collect();
            write_elements(store, pane, &writes);
        }
        Gesture::Marquee { base, .. } => {
            with_session(pane, |s| s.selected = base);
        }
        _ => {}
    }
    after_change(store, pane);
}

/// A press of `button` at physical pixel (`px`, `py`) with the current tool
/// (or `tool`, a pen's eraser end).
fn press_button(store: AppStore, pane: PaneId, px: f32, py: f32, button: SurfaceMouseButton, tool: Option<Tool>) {
    let scale = scale_of(pane);
    // A press on the board focuses its pane, as a press in an editor does.
    crate::pane_view::focus_pane(store, pane);
    crate::pane_view::give_keyboard_to(store, pane);
    // A press anywhere else ends the text being typed.
    end_text(store, pane);
    let ui = store.pane(pane).board_ui;
    ui.tip.set(None);
    // A press on a gradient handle (they show while the well's picker is
    // open) drags it and leaves the picker open.
    let chosen = tool.unwrap_or_else(|| untracked(|| store.board_tool.get()));
    let spaced = with_session(pane, |s| s.space).unwrap_or(false);
    if button == SurfaceMouseButton::Left && super::gradient::handles_with(chosen) && !spaced && super::gradient::press(store, pane, px, py) {
        after_change(store, pane);
        return;
    }
    // A press on the canvas closes the chrome's popup, and the keys are the
    // canvas's again (Ctrl+G groups elements, not layers).
    ui.popup.set_if_changed(Popup::None);
    ui.keys.set_if_changed(super::rail::Keys::Canvas);
    let now = now_ms();
    let (space, double) = with_session(pane, |s| {
        let (t, lx, ly) = s.last_press;
        let double = now - t < DOUBLE_CLICK_MS && (lx - px).hypot(ly - py) < 6.0 * scale;
        s.last_press = if double { (0.0, 0.0, 0.0) } else { (now, px, py) };
        s.pointer = (px, py);
        (s.space, double)
    })
    .unwrap_or((false, false));
    let tool = tool.unwrap_or_else(|| untracked(|| store.board_tool.get()));
    // The Scale panel calibrating: presses draw its line, or take up an end.
    if button == SurfaceMouseButton::Left && !space && super::measure::calibrate_press(store, pane, px, py) {
        return;
    }
    match button {
        SurfaceMouseButton::Middle => begin_pan(pane, px, py),
        SurfaceMouseButton::Left if space || tool == Tool::Hand => begin_pan(pane, px, py),
        // A picture being placed takes every press, whatever the tool: on
        // it or its handles a drag, elsewhere it is laid down.
        SurfaceMouseButton::Left if super::paint_select::placing(pane) => super::paint_select::press(store, pane, tool, px, py),
        SurfaceMouseButton::Left => {
            if double && tool == Tool::DirectSelect {
                if points::double_click(store, pane, px, py) {
                    return;
                }
            } else if double
                && !matches!(
                    tool,
                    Tool::Eraser | Tool::Pen | Tool::Brush | Tool::Highlighter | Tool::Eyedropper | Tool::Fill | Tool::Smudge | Tool::Blur | Tool::SelectRect | Tool::SelectLasso
                )
                && double_click(store, pane, px, py)
            {
                return;
            }
            press(store, pane, tool, px, py);
        }
        SurfaceMouseButton::Right => {}
    }
}

// ── Pressing ────────────────────────────────────────────────────────────────

fn begin_pan(pane: PaneId, px: f32, py: f32) {
    with_session(pane, |s| s.gesture = Gesture::Pan { last: (px, py) });
}

fn press(store: AppStore, pane: PaneId, tool: Tool, px: f32, py: f32) {
    let Some(p) = with_session(pane, |s| s.view.screen_to_board(px, py)) else { return };
    // The paint tools (docs/DRAWING_CONTRACT.md section 3); the eraser on a
    // vector layer erases elements below, as before.
    if tool.paints() && super::paint::press(store, pane, tool, p, px, py) {
        return;
    }
    match tool {
        Tool::Select | Tool::Hand => begin_select(store, pane, px, py),
        Tool::DirectSelect => points::press(store, pane, px, py),
        Tool::Pen => points::pen_press(store, pane, px, py),
        Tool::Pencil => begin_stroke(store, pane, Kind::Pen, p, true),
        Tool::Stamp => super::stamp::press(store, pane, p),
        // A press the paint tools did not take (they take every one).
        Tool::Brush | Tool::Highlighter | Tool::Smudge | Tool::Blur => {}
        Tool::Fill => super::paint::fill(store, pane, p),
        Tool::SelectRect | Tool::SelectLasso => super::paint_select::press(store, pane, tool, px, py),
        Tool::Eyedropper => {
            with_session(pane, |s| s.gesture = Gesture::Eyedrop);
            super::paint::eyedrop(store, pane, px, py);
        }
        Tool::Measure => {
            // Dimensions measure in the canvas's units: without a scale the
            // Scale panel opens instead.
            if with_session(pane, |s| s.snapshot().measuring().is_none()).unwrap_or(true) {
                crate::events::show_notice(store, super::measure::NEEDS_SCALE.to_string());
                super::measure::open_scale(store, pane);
                return;
            }
            if !writable_or_say(store, pane) || target_layer(store, pane).is_none() {
                return;
            }
            let grid = snap_grid(store, pane);
            let scale = scale_of(pane);
            let start = with_session(pane, |s| super::measure::snap_end(&s.view, p, grid, scale, None)).unwrap_or(p);
            new_undo_step(pane);
            with_session(pane, |s| {
                s.selected.clear();
                s.gesture = Gesture::Shape { kind: Kind::Dimension, start, last: start, id: None, written_at: 0.0 };
            });
            after_change(store, pane);
        }
        Tool::Line | Tool::Arrow | Tool::Rect | Tool::Ellipse | Tool::Diamond | Tool::Polygon | Tool::Star | Tool::Frame => {
            if !writable_or_say(store, pane) || target_layer(store, pane).is_none() {
                return;
            }
            let start = snap(store, pane, p);
            new_undo_step(pane);
            with_session(pane, |s| {
                s.selected.clear();
                s.gesture = Gesture::Shape { kind: tool.kind().unwrap_or(Kind::Rect), start, last: start, id: None, written_at: 0.0 };
            });
            after_change(store, pane);
        }
        Tool::Connector => {
            if !writable_or_say(store, pane) || target_layer(store, pane).is_none() {
                return;
            }
            let from = with_session(pane, |s| end_at(s, p, None)).unwrap_or(End::Point(p));
            new_undo_step(pane);
            with_session(pane, |s| {
                s.selected.clear();
                s.gesture = Gesture::Connector { from, last: p, id: None, written_at: 0.0 };
            });
            after_change(store, pane);
        }
        Tool::Text => {
            // On a text that is there: edit it. Elsewhere: a new one.
            let existing = with_session(pane, |s| hit_at(s, p).filter(|e| e.raw.kind == Kind::Text).map(|e| e.raw.id.clone())).flatten();
            match existing {
                Some(id) => begin_text_existing(store, pane, &id),
                None => begin_text_new(store, pane, snap(store, pane, p)),
            }
        }
        Tool::Step => {
            let Some(layer) = target_layer(store, pane) else { return };
            new_undo_step(pane);
            let style = new_style(store, &Kind::Step);
            let at = snap(store, pane, p);
            if let Some(id) = local_edit(store, pane, |t| t.add_element(with_layer(NewElement::new(Kind::Step, Geom::Anchor(at)).with_style(style), &layer))) {
                select(store, pane, vec![id]);
            }
        }
        Tool::Sticky => {
            let Some(layer) = target_layer(store, pane) else { return };
            new_undo_step(pane);
            let style = new_style(store, &Kind::Sticky);
            let at = snap(store, pane, Point::new(p.x - STICKY_SIZE / 2.0, p.y - STICKY_SIZE / 2.0));
            let rect = Rect::new(at.x, at.y, STICKY_SIZE, STICKY_SIZE);
            let element = with_layer(NewElement::new(Kind::Sticky, Geom::Rect(rect)).with_text("").with_style(style), &layer);
            if let Some(id) = local_edit(store, pane, |t| t.add_element(element)) {
                select(store, pane, vec![id.clone()]);
                begin_text_existing(store, pane, &id);
            }
        }
        Tool::Pin => {
            // A discussion here; the tool goes back to Select (a pin is one
            // click, not a gesture).
            let held = with_session(pane, |s| (s.store_id, s.node_id));
            if let Some((store_id, node_id)) = held {
                crate::discussions::start_pin(store, pane, store_id, node_id, p.x, p.y);
            }
            store.board_tool.set(Tool::Select);
        }
        Tool::Eraser => {
            if !writable_or_say(store, pane) {
                return;
            }
            new_undo_step(pane);
            with_session(pane, |s| {
                s.selected.clear();
                s.gesture = Gesture::Erase;
            });
            erase_at(store, pane, p);
        }
    }
}

/// The element a press at `p` hits, on its own geometry (contract section
/// 4: never just its bounds), skipping elements in locked layers (a locked
/// picture layer is the screenshot under the marks).
pub(super) fn hit_at<'a>(s: &'a Session, p: Point) -> Option<&'a pimble_board::Element> {
    let snapshot = s.snapshot();
    let tolerance = HIT_SLOP * scale_hint(s) / s.view.zoom().max(1e-3);
    // The topmost hit that is not in a locked layer: look again below a
    // locked one.
    let mut hits: Vec<&pimble_board::Element> = snapshot
        .query(&Rect::new(p.x, p.y, 0.0, 0.0).inflate(tolerance))
        .into_iter()
        .map(|i| &snapshot.elements[i])
        .filter(|e| e.hits(p, tolerance))
        .collect();
    hits.reverse();
    hits.into_iter().find(|e| !snapshot.in_locked_layer(e))
}

/// The physical pixels per logical pixel the session last drew at (hit
/// slop is in logical pixels).
fn scale_hint(s: &Session) -> f32 {
    let _ = s;
    1.0
}

/// What clicking `e` selects: the outermost group it is in (a group is
/// picked as one), never a frame.
fn select_target(snapshot: &BoardSnapshot, e: &pimble_board::Element) -> String {
    let mut id = e.raw.id.clone();
    let mut at = e.parent.clone();
    let mut steps = 0;
    while let Some(parent) = at {
        let Some(p) = snapshot.get(&parent) else { break };
        if p.raw.kind != Kind::Group || steps > 64 {
            break;
        }
        id = parent;
        at = p.parent.clone();
        steps += 1;
    }
    id
}

/// Which handle of the selection box is at physical pixel (`px`, `py`).
fn handle_at(s: &Session, px: f32, py: f32, scale: f32) -> Option<Handle> {
    if !s.selected.iter().any(|id| s.editable(id)) {
        return None;
    }
    let b = s.selection_bounds()?;
    handle_of_box(s.to_screen(&b), px, py, scale)
}

/// Which handle of a selection box on screen (physical pixels) is at
/// physical pixel (`px`, `py`): the element selection's, a paint
/// selection's.
pub(super) fn handle_of_box((x, y, w, h): (f32, f32, f32, f32), px: f32, py: f32, scale: f32) -> Option<Handle> {
    let reach = HANDLE_REACH * scale;
    let near = |hx: f32, hy: f32| (px - hx).abs() <= reach && (py - hy).abs() <= reach;
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    if near(cx, y - ROTATE_OFFSET * scale) {
        return Some(Handle::Rotate);
    }
    let handles = [
        (Handle::NW, x, y),
        (Handle::NE, x + w, y),
        (Handle::SE, x + w, y + h),
        (Handle::SW, x, y + h),
        (Handle::N, cx, y),
        (Handle::E, x + w, cy),
        (Handle::S, cx, y + h),
        (Handle::W, x, cy),
    ];
    handles.into_iter().find(|(_, hx, hy)| near(*hx, *hy)).map(|(h, ..)| h)
}

fn begin_select(store: AppStore, pane: PaneId, px: f32, py: f32) {
    let scale = scale_of(pane);
    let writable = with_session(pane, |s| store.node_access(s.store_id, s.node_id).allows_write()).unwrap_or(false);
    with_session(pane, |s| {
        let p = s.view.screen_to_board(px, py);
        if writable {
            if let Some(handle) = handle_at(s, px, py, scale) {
                let bounds = s.selection_bounds().unwrap_or_default();
                let bases = bases_of(s, &s.selected.clone());
                s.gesture = match handle {
                    Handle::Rotate => {
                        let c = bounds.center();
                        let a = (p.y - c.y).atan2(p.x - c.x);
                        Gesture::Rotate { center: c, start: a, last: a, bases, written_at: 0.0 }
                    }
                    _ => Gesture::Resize { handle, bounds, last: p, bases, written_at: 0.0 },
                };
                if let Some(undo) = s.undo.as_mut() {
                    undo.reset();
                }
                return;
            }
        }
        let hit = hit_at(s, p).map(|e| select_target(s.snapshot(), e));
        match hit {
            Some(id) => {
                if s.shift {
                    // Shift adds to the selection, or takes it back out.
                    if let Some(i) = s.selected.iter().position(|x| *x == id) {
                        s.selected.remove(i);
                        s.gesture = Gesture::Idle;
                        return;
                    }
                    s.selected.push(id.clone());
                } else if !s.selected.contains(&id) {
                    s.selected = vec![id.clone()];
                }
                let bases = bases_of(s, &s.selected.clone());
                s.gesture = Gesture::Move { start: p, last: p, bases, written_at: 0.0, clicked: Some(id) };
                if let Some(undo) = s.undo.as_mut() {
                    undo.reset();
                }
            }
            None => {
                let base = if s.shift { s.selected.clone() } else { Vec::new() };
                s.selected = base.clone();
                s.gesture = Gesture::Marquee { start: (px, py), now: (px, py), base };
            }
        }
    });
    load_selection_style(store, pane);
    after_change(store, pane);
}

/// A pen or highlighter stroke from `p`; `pencil`: a Pencil stroke, fitted
/// to a path on release.
fn begin_stroke(store: AppStore, pane: PaneId, kind: Kind, p: Point, pencil: bool) {
    if !writable_or_say(store, pane) {
        return;
    }
    let Some(layer) = target_layer(store, pane) else { return };
    let style = new_style(store, &kind);
    // A new stroke is a new undo step, however soon after the last.
    new_undo_step(pane);
    with_session(pane, |s| {
        let point = [p.x, p.y, s.pressure];
        s.view.begin_stroke(kind.clone(), &style, point);
        s.selected.clear();
        // Its element is written with its first append (`Write::MakeStroke`).
        s.gesture = Gesture::Stroke { id: None, kind, style, layer, pending: vec![point], appended_at: now_ms(), pencil };
    });
    after_change(store, pane);
}

/// A double-click: a node card opens its node, an element with text is typed
/// into. Answers whether it did something.
fn double_click(store: AppStore, pane: PaneId, px: f32, py: f32) -> bool {
    let target = with_session(pane, |s| {
        let p = s.view.screen_to_board(px, py);
        hit_at(s, p).map(|e| (e.raw.id.clone(), e.raw.kind.clone(), e.raw.geom.clone()))
    })
    .flatten();
    let Some((id, kind, geom)) = target else { return false };
    match (kind, geom) {
        (Kind::Card, Geom::Card { link, .. }) => {
            // Opens in the focused pane, as a followed link does.
            crate::links::follow_href(store, &link);
            true
        }
        (Kind::Text | Kind::Sticky | Kind::Rect | Kind::Ellipse | Kind::Diamond | Kind::Frame | Kind::Connector | Kind::Callout, _) => {
            if with_session(pane, |s| s.editable(&id)) != Some(true) {
                crate::events::show_notice(store, LOCKED.to_string());
                return true;
            }
            select(store, pane, vec![id.clone()]);
            begin_text_existing(store, pane, &id);
            true
        }
        _ => false,
    }
}

// ── Moving the pointer ──────────────────────────────────────────────────────

/// What a pointer move asks of the document, worked out under the session's
/// borrow and written after it.
enum Write {
    Nothing,
    Redraw,
    Append(String, Vec<[f32; 3]>),
    /// A stroke's first ~100 ms of points: its element.
    MakeStroke(Kind, Style, String, Vec<[f32; 3]>),
    /// Element writes: geometry and transform per element.
    Elements(Vec<(String, Option<Geom>, Option<Transform>)>),
    MakeShape(Kind, Point, Point),
    ShapeGeom(String, Geom),
    MakeConnector(End, Point),
    Erase(Point),
    /// A paint stroke's next point.
    Paint(String, pimble_board::BrushPoint),
    /// The Stamp's next placements.
    Stamp(String, Vec<pimble_board::scatter::Placement>),
    Eyedrop,
}

fn pointer_moved(store: AppStore, pane: PaneId, px: f32, py: f32) {
    with_session(pane, |s| s.pointer = (px, py));
    if super::measure::calibrate_moved(store, pane, px, py) || points::moved(store, pane, px, py) || super::gradient::moved(store, pane, px, py) || super::paint_select::moved(store, pane, px, py) {
        return;
    }
    let writable = with_session(pane, |s| store.node_access(s.store_id, s.node_id).allows_write()).unwrap_or(false);
    let snap_on = snap_grid(store, pane);
    let scale = scale_of(pane);
    let next = with_session(pane, |s| {
        s.pointer = (px, py);
        let p = s.view.screen_to_board(px, py);
        let shift = s.shift;
        let zoom = s.view.zoom().max(1e-3);
        let due = |written_at: &mut f64| {
            if now_ms() - *written_at < DRAG_WRITE_EVERY_MS {
                return false;
            }
            *written_at = now_ms();
            true
        };
        match &mut s.gesture {
            Gesture::Idle => Write::Nothing,
            Gesture::Pan { last } => {
                let (dx, dy) = (px - last.0, py - last.1);
                *last = (px, py);
                s.view.pan_by(dx, dy);
                Write::Redraw
            }
            Gesture::Stroke { id, kind, style, layer, pending, appended_at, .. } => {
                let point = [p.x, p.y, s.pressure];
                pending.push(point);
                let batch = if now_ms() - *appended_at >= APPEND_EVERY_MS {
                    *appended_at = now_ms();
                    Some(std::mem::take(pending))
                } else {
                    None
                };
                let write = match (batch, id) {
                    (Some(points), Some(id)) => Write::Append(id.clone(), points),
                    (Some(points), None) => Write::MakeStroke(kind.clone(), style.clone(), layer.clone(), points),
                    (None, _) => Write::Redraw,
                };
                s.view.extend_stroke(&[point]);
                write
            }
            Gesture::Shape { kind, start, last, id, written_at } => {
                // A dimension's end snaps to element points (then the grid).
                let p = if *kind == Kind::Dimension { super::measure::snap_end(&s.view, p, snap_on, scale, id.as_deref()) } else { snap_point(snap_on, p) };
                let p = constrain(kind, *start, p, shift);
                *last = p;
                let far = (p.x - start.x).hypot(p.y - start.y) * zoom > CLICK_SLOP * scale;
                match id {
                    None if far && writable => Write::MakeShape(kind.clone(), *start, p),
                    Some(id) if due(written_at) => Write::ShapeGeom(id.clone(), shape_geom(kind, *start, p)),
                    _ => Write::Redraw,
                }
            }
            Gesture::Connector { from, last, id, written_at } => {
                let p = constrain(&Kind::Connector, from.last_point(), p, shift);
                *last = p;
                let far = (p.x - from.last_point().x).hypot(p.y - from.last_point().y) * zoom > CLICK_SLOP * scale;
                match id {
                    None if far && writable => Write::MakeConnector(from.clone(), p),
                    Some(id) if due(written_at) => Write::ShapeGeom(id.clone(), Geom::Connector { from: from.clone(), to: End::Point(p) }),
                    _ => Write::Redraw,
                }
            }
            Gesture::Move { start, last, bases, written_at, .. } => {
                if !writable {
                    return Write::Nothing;
                }
                *last = p;
                if !due(written_at) {
                    return Write::Nothing;
                }
                let (dx, dy) = move_delta(bases, *start, p, snap_on, shift);
                Write::Elements(bases.iter().filter_map(|b| translated(b, dx, dy)).collect())
            }
            Gesture::Resize { handle, bounds, last, bases, written_at } => {
                *last = p;
                if !writable || !due(written_at) {
                    return Write::Nothing;
                }
                let to = resized_bounds(*handle, bounds, snap_point(snap_on, p), shift);
                Write::Elements(bases.iter().filter_map(|b| resized(b, bounds, &to)).collect())
            }
            Gesture::Rotate { center, start, last, bases, written_at } => {
                let a = (p.y - center.y).atan2(p.x - center.x);
                *last = a;
                if !writable || !due(written_at) {
                    return Write::Nothing;
                }
                let degrees = rotation_degrees(*start, a, shift);
                Write::Elements(bases.iter().filter_map(|b| rotated(b, *center, degrees)).collect())
            }
            Gesture::Marquee { start, now, base } => {
                *now = (px, py);
                let a = s.view.screen_to_board(start.0.min(px), start.1.min(py));
                let b = s.view.screen_to_board(start.0.max(px), start.1.max(py));
                let rect = Rect::new(a.x, a.y, b.x - a.x, b.y - a.y);
                let snapshot = s.view.snapshot();
                let mut chosen = base.clone();
                for e in snapshot.within(&rect) {
                    if snapshot.in_locked_layer(e) {
                        continue;
                    }
                    let id = select_target(snapshot, e);
                    if !chosen.contains(&id) {
                        chosen.push(id);
                    }
                }
                s.selected = chosen;
                Write::Redraw
            }
            Gesture::Erase => Write::Erase(p),
            Gesture::Paint(stroke) => {
                let point = [p.x, p.y, s.paint_pressure, 0.0];
                if (point[0] - stroke.last[0]).hypot(point[1] - stroke.last[1]) <= 1e-3 {
                    return Write::Nothing;
                }
                stroke.last = point;
                Write::Paint(stroke.id.clone(), point)
            }
            Gesture::Eyedrop => Write::Eyedrop,
            Gesture::Stamp(stamping) => match super::stamp::walk(stamping, p) {
                Some((id, placed)) => Write::Stamp(id, placed),
                None => Write::Nothing,
            },
            Gesture::Pinch
            | Gesture::PenPlace
            | Gesture::Points(_)
            | Gesture::PointMarquee { .. }
            | Gesture::GradientHandle(_)
            | Gesture::PaintSelect { .. }
            | Gesture::PaintSelDrag(_)
            | Gesture::Calibrate(_) => Write::Nothing,
        }
    });
    let Some(next) = next else { return };
    match next {
        Write::Nothing => {
            hover_attribution(store, pane, px, py);
            points::hovered(store, pane);
            // The brush cursor follows the pointer.
            if untracked(|| store.board_tool.get()).paints() {
                points::refresh_overlay(store, pane);
                present(pane);
            }
        }
        Write::Paint(id, point) => super::paint::moved(store, pane, id, point),
        Write::Eyedrop => super::paint::eyedrop(store, pane, px, py),
        Write::Redraw => after_change(store, pane),
        Write::Append(id, points) => {
            local_edit(store, pane, |t| t.append_points(&id, &points));
        }
        Write::MakeStroke(kind, style, layer, points) => {
            let element = with_layer(NewElement::stroke(kind, points).with_style(style), &layer);
            let id = local_edit(store, pane, |t| t.add_element(element));
            with_session(pane, |s| match id {
                Some(id) => {
                    if let Gesture::Stroke { id: slot, .. } = &mut s.gesture {
                        *slot = Some(id);
                    }
                }
                None => {
                    s.view.cancel_stroke();
                    s.gesture = Gesture::Idle;
                }
            });
            after_change(store, pane);
        }
        Write::Elements(writes) => write_elements(store, pane, &writes),
        Write::MakeShape(kind, start, p) => {
            let Some(layer) = target_layer(store, pane) else { return };
            let style = new_style(store, &kind);
            let mut element = with_layer(NewElement::new(kind.clone(), shape_geom(&kind, start, p)).with_style(style), &layer);
            if kind == Kind::Frame {
                // A frame sits below what it holds.
                element.placement = Some(Placement::Bottom);
                let n = with_session(pane, |s| s.snapshot().frames().len()).unwrap_or(0) + 1;
                element.text = Some(format!("Frame {n}"));
            }
            let id = local_edit(store, pane, |t| t.add_element(element));
            with_session(pane, |s| {
                if let Gesture::Shape { id: slot, written_at, .. } = &mut s.gesture {
                    *slot = id;
                    *written_at = now_ms();
                }
            });
        }
        Write::ShapeGeom(id, geom) => {
            local_edit(store, pane, |t| t.set_geom(&id, &geom));
        }
        Write::MakeConnector(from, p) => {
            let Some(layer) = target_layer(store, pane) else { return };
            let style = new_style(store, &Kind::Connector);
            let element = with_layer(NewElement::new(Kind::Connector, Geom::Connector { from, to: End::Point(p) }).with_style(style), &layer);
            let id = local_edit(store, pane, |t| t.add_element(element));
            with_session(pane, |s| {
                if let Gesture::Connector { id: slot, written_at, .. } = &mut s.gesture {
                    *slot = id;
                    *written_at = now_ms();
                }
            });
        }
        Write::Erase(p) => erase_at(store, pane, p),
        Write::Stamp(id, placed) => super::stamp::moved(store, pane, id, placed),
    }
}

fn pointer_released(store: AppStore, pane: PaneId, px: f32, py: f32) {
    let snap_on = snap_grid(store, pane);
    let gesture = with_session(pane, |s| std::mem::replace(&mut s.gesture, Gesture::Idle));
    let Some(gesture) = gesture else { return };
    let shift = with_session(pane, |s| s.shift).unwrap_or(false);
    let p = with_session(pane, |s| s.view.screen_to_board(px, py)).unwrap_or_default();
    let Err(gesture) = points::released(store, pane, gesture, px, py) else { return };
    let Err(gesture) = super::gradient::released(store, pane, gesture, px, py) else { return };
    let Err(gesture) = super::paint_select::released(store, pane, gesture, px, py) else { return };
    match gesture {
        Gesture::Paint(stroke) => {
            let point = with_session(pane, |s| [p.x, p.y, s.paint_pressure, 0.0]).unwrap_or(stroke.last);
            super::paint::released(store, pane, stroke, point);
        }
        Gesture::Eyedrop => {
            super::paint::eyedrop(store, pane, px, py);
            after_change(store, pane);
        }
        Gesture::Stamp(stamping) => super::stamp::released(store, pane, stamping, p),
        Gesture::Stroke { id, kind, style, layer, mut pending, pencil, .. } => {
            let (points, min_gap) = with_session(pane, |s| {
                // The release's own pressure is none: the stroke ends at the
                // last it was drawn with.
                let last = [p.x, p.y, s.pressure];
                pending.push(last);
                s.view.extend_stroke(&pending[pending.len() - 1..]);
                let mut points = s.view.end_stroke();
                points.push(last);
                (points, 0.75 / s.view.zoom().max(1e-3))
            })
            .unwrap_or_default();
            // Smoothed once, on release, and never edited after.
            let smoothed = smooth_stroke(&points, min_gap);
            if pencil {
                finish_pencil(store, pane, id, kind, style, layer, &smoothed);
                return;
            }
            match id {
                Some(id) => {
                    local_edit(store, pane, |t| t.replace_points(&id, &smoothed));
                }
                None => {
                    // Released within its first moments: written once, whole.
                    let element = with_layer(NewElement::stroke(kind, smoothed).with_style(style), &layer);
                    if local_edit(store, pane, |t| t.add_element(element)).is_none() {
                        with_session(pane, |s| s.view.invalidate_all());
                    }
                }
            }
            after_change(store, pane);
        }
        Gesture::Shape { kind, start, last, id, .. } => match id {
            Some(id) => {
                let geom = shape_geom(&kind, start, last);
                local_edit(store, pane, |t| t.set_geom(&id, &geom));
                if kind == Kind::Frame {
                    adopt_into_frame(store, pane, &id);
                }
                // Digits typed now size it (docs/MEASURE_CONTRACT.md
                // section 4).
                super::measure::drawn(pane, &id, &kind, start, last);
                select(store, pane, vec![id]);
            }
            None if matches!(kind, Kind::Rect | Kind::Ellipse | Kind::Diamond | Kind::Polygon | Kind::Star) => {
                // A click: a shape of the usual size, centered there.
                let Some(layer) = target_layer(store, pane) else { return };
                let (w, h) = CLICKED_SHAPE;
                let rect = Rect::new(start.x - w / 2.0, start.y - h / 2.0, w, h);
                let element = with_layer(NewElement::new(kind.clone(), Geom::Rect(rect)).with_style(new_style(store, &kind)), &layer);
                if let Some(id) = local_edit(store, pane, |t| t.add_element(element)) {
                    select(store, pane, vec![id]);
                }
            }
            None => after_change(store, pane),
        },
        Gesture::Connector { from, last, id, .. } => {
            if let Some(id) = id {
                let to = with_session(pane, |s| end_at(s, last, Some(&id))).unwrap_or(End::Point(last));
                // A connector joining an element to itself is a point.
                let to = match (&from, &to) {
                    (End::Element { id: a, .. }, End::Element { id: b, .. }) if a == b => End::Point(last),
                    _ => to,
                };
                local_edit(store, pane, |t| t.set_geom(&id, &Geom::Connector { from, to }));
                select(store, pane, vec![id]);
            } else {
                after_change(store, pane);
            }
        }
        Gesture::Move { start, last, bases, clicked, .. } => {
            let moved = (last.x - start.x).abs() > f32::EPSILON || (last.y - start.y).abs() > f32::EPSILON;
            if moved {
                let (dx, dy) = move_delta(&bases, start, last, snap_on, shift);
                let writes: Vec<_> = bases.iter().filter_map(|b| translated(b, dx, dy)).collect();
                write_elements(store, pane, &writes);
                let ids: Vec<String> = bases.iter().map(|b| b.id.clone()).collect();
                frame_membership(store, pane, &ids);
            } else if let Some(id) = clicked {
                // A click on one of several selected: just that one.
                if !shift {
                    with_session(pane, |s| s.selected = vec![id]);
                }
            }
            load_selection_style(store, pane);
            after_change(store, pane);
        }
        Gesture::Resize { handle, bounds, last, bases, .. } => {
            let to = resized_bounds(handle, &bounds, snap_point(snap_on, last), shift);
            let writes: Vec<_> = bases.iter().filter_map(|b| resized(b, &bounds, &to)).collect();
            write_elements(store, pane, &writes);
            after_change(store, pane);
        }
        Gesture::Rotate { center, start, last, bases, .. } => {
            let degrees = rotation_degrees(start, last, shift);
            let writes: Vec<_> = bases.iter().filter_map(|b| rotated(b, center, degrees)).collect();
            write_elements(store, pane, &writes);
            after_change(store, pane);
        }
        Gesture::Marquee { .. } => {
            load_selection_style(store, pane);
            after_change(store, pane);
        }
        _ => after_change(store, pane),
    }
}

/// A Pencil stroke released (docs/DRAWING_CONTRACT.md section 2): the pen
/// element it streamed becomes a path fitted to its points within the
/// smoothing setting (logical pixels at the zoom it was drawn at), in one
/// write; a stroke released before anything was streamed is written as that
/// path at once. Should fitting be refused, the stroke stays a pen stroke.
fn finish_pencil(store: AppStore, pane: PaneId, id: Option<String>, kind: Kind, style: Style, layer: String, points: &[[f32; 3]]) {
    let scale = scale_of(pane);
    let smoothing = untracked(|| store.board_style.smoothing.get());
    let tolerance = with_session(pane, |s| smoothing * scale / s.view.zoom().max(1e-3)).unwrap_or(1.0).max(0.05);
    match id {
        Some(id) => {
            if local_edit(store, pane, |t| t.stroke_to_path(&id, points, tolerance)).is_none() {
                local_edit(store, pane, |t| t.replace_points(&id, points));
            }
        }
        None => {
            let element = with_layer(NewElement::stroke(kind.clone(), points.to_vec()).with_style(style.clone()), &layer);
            if local_edit(store, pane, |t| t.add_fitted_path(points, tolerance, element)).is_none() {
                let element = with_layer(NewElement::stroke(kind, points.to_vec()).with_style(style), &layer);
                if local_edit(store, pane, |t| t.add_element(element)).is_none() {
                    with_session(pane, |s| s.view.invalidate_all());
                }
            }
        }
    }
    after_change(store, pane);
}

/// Write each element's new geometry and transform in one edit.
fn write_elements(store: AppStore, pane: PaneId, writes: &[(String, Option<Geom>, Option<Transform>)]) {
    if writes.is_empty() {
        return;
    }
    local_edit(store, pane, |t| {
        for (id, geom, transform) in writes {
            if let Some(geom) = geom {
                t.set_geom(id, geom)?;
            }
            if let Some(transform) = transform {
                t.set_transform(id, transform)?;
            }
        }
        Ok(())
    });
}

// ── Geometry ────────────────────────────────────────────────────────────────

/// The elements a move, resize or rotate acts on, as they are now: the
/// editable ones, leaving out any whose frame or group is also selected (it
/// moves with it) and connectors whose both ends are elements (they follow).
fn bases_of(s: &Session, ids: &[String]) -> Vec<Base> {
    let snapshot = s.snapshot();
    let selected: HashSet<&str> = ids.iter().map(|s| s.as_str()).collect();
    let ancestor_selected = |e: &pimble_board::Element| {
        let mut at = e.parent.clone();
        let mut steps = 0;
        while let Some(p) = at {
            if selected.contains(p.as_str()) {
                return true;
            }
            at = snapshot.get(&p).and_then(|x| x.parent.clone());
            steps += 1;
            if steps > 64 {
                break;
            }
        }
        false
    };
    ids.iter()
        .filter(|id| s.editable(id))
        .filter_map(|id| snapshot.get(id))
        .filter(|e| !ancestor_selected(e))
        .filter(|e| !matches!(&e.raw.geom, Geom::Connector { from: End::Element { .. }, to: End::Element { .. } }))
        .map(|e| base_of(snapshot, e))
        .collect()
}

fn base_of(snapshot: &BoardSnapshot, e: &pimble_board::Element) -> Base {
    let parent_offset = e.parent.as_ref().and_then(|p| snapshot.get(p)).map(|p| (p.world.tx, p.world.ty)).unwrap_or((0.0, 0.0));
    let w = e.world;
    let plain = (w.sx - 1.0).abs() < 1e-5 && (w.sy - 1.0).abs() < 1e-5 && w.kx.abs() < 1e-5 && w.ky.abs() < 1e-5;
    Base {
        id: e.raw.id.clone(),
        kind: e.raw.kind.clone(),
        geom: e.raw.geom.clone(),
        transform: e.raw.transform,
        pivot: e.pivot_bounds,
        parent_offset,
        plain,
        bounds: e.hard_bounds(),
    }
}

/// Snap a board point to the grid when snapping is on.
/// `p` on the grid of spacing `grid` (snapping on), or as it is.
fn snap_point(grid: Option<f32>, p: Point) -> Point {
    match grid.filter(|g| g.is_finite() && *g > 0.0) {
        Some(g) => Point::new((p.x / g).round() * g, (p.y / g).round() * g),
        None => p,
    }
}

/// The grid snapping lands on in pane `pane` (`None` while snapping is
/// off): the canvas's grid in its units when it has a scale
/// (docs/MEASURE_CONTRACT.md section 6), [`GRID`] without one.
pub(super) fn snap_grid(store: AppStore, pane: PaneId) -> Option<f32> {
    untracked(|| store.board_style.snap.get()).then(|| with_session(pane, |s| super::grid_spacing(s)).unwrap_or(GRID))
}

fn snap(store: AppStore, pane: PaneId, p: Point) -> Point {
    snap_point(snap_grid(store, pane), p)
}

/// Shift's constraint (contract section 4): lines at multiples of 45°,
/// squares and circles.
fn constrain(kind: &Kind, start: Point, p: Point, shift: bool) -> Point {
    if !shift {
        return p;
    }
    let (dx, dy) = (p.x - start.x, p.y - start.y);
    match kind {
        Kind::Line | Kind::Arrow | Kind::Connector | Kind::Dimension => {
            let len = dx.hypot(dy);
            let step = std::f32::consts::FRAC_PI_4;
            let a = (dy.atan2(dx) / step).round() * step;
            Point::new(start.x + len * a.cos(), start.y + len * a.sin())
        }
        Kind::Rect | Kind::Ellipse | Kind::Diamond | Kind::Polygon | Kind::Star | Kind::Frame => {
            let d = dx.abs().max(dy.abs());
            Point::new(start.x + d * dx.signum(), start.y + d * dy.signum())
        }
        _ => p,
    }
}

/// A line or arrow from `a` to `b`, or a shape spanning them.
fn shape_geom(kind: &Kind, a: Point, b: Point) -> Geom {
    match kind {
        Kind::Line | Kind::Arrow | Kind::Dimension => Geom::Segment { a, b },
        _ => Geom::Rect(Rect::from_points(a, b)),
    }
}

/// A move's offset: the pointer's, snapped so the selection's corner lands
/// on the grid, and along one axis with shift.
fn move_delta(bases: &[Base], start: Point, p: Point, snap_on: Option<f32>, shift: bool) -> (f32, f32) {
    let (mut dx, mut dy) = (p.x - start.x, p.y - start.y);
    if shift {
        if dx.abs() > dy.abs() {
            dy = 0.0;
        } else {
            dx = 0.0;
        }
    }
    if let Some(grid) = snap_on {
        if let Some(b) = bases.iter().map(|b| b.bounds).reduce(|a, b| a.union(&b)) {
            let x = ((b.x + dx) / grid).round() * grid;
            let y = ((b.y + dy) / grid).round() * grid;
            if !(shift && dx == 0.0) {
                dx = x - b.x;
            }
            if !(shift && dy == 0.0) {
                dy = y - b.y;
            }
        }
    }
    (dx, dy)
}

/// An element moved by (`dx`, `dy`): its transform, or a free connector's
/// points.
fn translated(b: &Base, dx: f32, dy: f32) -> Option<(String, Option<Geom>, Option<Transform>)> {
    if let Geom::Connector { from, to } = &b.geom {
        let shift = |end: &End| match end {
            End::Point(p) => End::Point(Point::new(p.x + dx, p.y + dy)),
            other => other.clone(),
        };
        return Some((b.id.clone(), Some(Geom::Connector { from: shift(from), to: shift(to) }), None));
    }
    let t = Transform { tx: b.transform.tx + dx, ty: b.transform.ty + dy, ..b.transform };
    Some((b.id.clone(), None, Some(t)))
}

/// The selection box after dragging `handle` to `p` (shift on a corner keeps
/// the proportions).
pub(super) fn resized_bounds(handle: Handle, b: &Rect, p: Point, shift: bool) -> Rect {
    let (mut x0, mut y0, mut x1, mut y1) = (b.x, b.y, b.right(), b.bottom());
    match handle {
        Handle::N => y0 = p.y,
        Handle::S => y1 = p.y,
        Handle::E => x1 = p.x,
        Handle::W => x0 = p.x,
        Handle::NE => {
            y0 = p.y;
            x1 = p.x;
        }
        Handle::NW => {
            y0 = p.y;
            x0 = p.x;
        }
        Handle::SE => {
            y1 = p.y;
            x1 = p.x;
        }
        Handle::SW => {
            y1 = p.y;
            x0 = p.x;
        }
        Handle::Rotate => {}
    }
    let corner = matches!(handle, Handle::NE | Handle::NW | Handle::SE | Handle::SW);
    if shift && corner && b.w > 0.0 && b.h > 0.0 {
        let k = ((x1 - x0).abs() / b.w).max((y1 - y0).abs() / b.h);
        let (w, h) = (b.w * k, b.h * k);
        match handle {
            Handle::SE => {
                x1 = x0 + w;
                y1 = y0 + h;
            }
            Handle::NE => {
                x1 = x0 + w;
                y0 = y1 - h;
            }
            Handle::SW => {
                x0 = x1 - w;
                y1 = y0 + h;
            }
            _ => {
                x0 = x1 - w;
                y0 = y1 - h;
            }
        }
    }
    let r = Rect::from_points(Point::new(x0, y0), Point::new(x1, y1));
    Rect::new(r.x, r.y, r.w.max(1.0), r.h.max(1.0))
}

/// An element after the selection box went from `from` to `to`: its
/// geometry edited where it is a plain shape (so a rectangle's outline keeps
/// its width), else its transform scaled about the box.
fn resized(b: &Base, from: &Rect, to: &Rect) -> Option<(String, Option<Geom>, Option<Transform>)> {
    let kx = to.w / from.w.max(1e-3);
    let ky = to.h / from.h.max(1e-3);
    let map = |p: Point| Point::new(to.x + (p.x - from.x) * kx, to.y + (p.y - from.y) * ky);
    let t = b.transform;
    let geometric = b.plain
        && t.rot.abs() < 1e-3
        && (t.sx - 1.0).abs() < 1e-5
        && (t.sy - 1.0).abs() < 1e-5
        && !matches!(b.kind, Kind::Text | Kind::Pen | Kind::Highlighter | Kind::Group | Kind::Step);
    if geometric {
        let off = (b.parent_offset.0 + t.tx, b.parent_offset.1 + t.ty);
        let mp = |p: &Point| {
            let q = map(Point::new(p.x + off.0, p.y + off.1));
            Point::new(q.x - off.0, q.y - off.1)
        };
        let mr = |r: &Rect| Rect::from_points(mp(&Point::new(r.x, r.y)), mp(&Point::new(r.right(), r.bottom())));
        let geom = match &b.geom {
            Geom::Rect(r) => Some(Geom::Rect(mr(r))),
            Geom::Picture(p) => Some(Geom::Picture(PictureGeom { rect: mr(&p.rect), ..p.clone() })),
            Geom::Card { rect, link } => Some(Geom::Card { rect: mr(rect), link: link.clone() }),
            Geom::Segment { a, b } => Some(Geom::Segment { a: mp(a), b: mp(b) }),
            Geom::Callout { rect, tip } => Some(Geom::Callout { rect: mr(rect), tip: mp(tip) }),
            // A path's anchors and handles are mapped, so its outline keeps
            // its width (scaling its transform would thicken it).
            Geom::Path(path) => Some(Geom::Path(path.map(|q| mp(&q)))),
            Geom::Connector { from, to } => {
                let end = |e: &End| match e {
                    End::Point(p) => End::Point(mp(p)),
                    other => other.clone(),
                };
                Some(Geom::Connector { from: end(from), to: end(to) })
            }
            _ => None,
        };
        if let Some(geom) = geom {
            return Some((b.id.clone(), Some(geom), None));
        }
    }
    if matches!(b.geom, Geom::Connector { .. }) {
        return None;
    }
    // Scaled about the box: uniformly for a rotated element (a non-uniform
    // scale of a rotated shape would shear it).
    let (sx, sy) = if t.rot.abs() > 1e-3 {
        let k = (kx * ky).abs().sqrt();
        (k, k)
    } else {
        (kx, ky)
    };
    let c = b.pivot.center();
    let cw = Point::new(b.parent_offset.0 + c.x + t.tx, b.parent_offset.1 + c.y + t.ty);
    let ncw = map(cw);
    let transform = Transform {
        tx: ncw.x - c.x - b.parent_offset.0,
        ty: ncw.y - c.y - b.parent_offset.1,
        rot: t.rot,
        sx: t.sx * sx,
        sy: t.sy * sy,
    };
    Some((b.id.clone(), None, Some(transform)))
}

/// The angle a rotate drag has turned, degrees clockwise; shift snaps to 15°.
pub(super) fn rotation_degrees(start: f32, now: f32, shift: bool) -> f32 {
    let d = (now - start).to_degrees();
    if shift {
        (d / 15.0).round() * 15.0
    } else {
        d
    }
}

/// An element turned by `degrees` about board point `center`: its own
/// rotation grows, and its center goes round the selection's.
fn rotated(b: &Base, center: Point, degrees: f32) -> Option<(String, Option<Geom>, Option<Transform>)> {
    if matches!(b.geom, Geom::Connector { .. }) {
        return None;
    }
    let t = b.transform;
    let c = b.pivot.center();
    let cw = Point::new(b.parent_offset.0 + c.x + t.tx, b.parent_offset.1 + c.y + t.ty);
    let (sin, cos) = degrees.to_radians().sin_cos();
    let (rx, ry) = (cw.x - center.x, cw.y - center.y);
    let ncw = Point::new(center.x + rx * cos - ry * sin, center.y + rx * sin + ry * cos);
    let mut rot = t.rot + degrees;
    while rot > 180.0 {
        rot -= 360.0;
    }
    while rot <= -180.0 {
        rot += 360.0;
    }
    let transform = Transform { tx: t.tx + ncw.x - cw.x, ty: t.ty + ncw.y - cw.y, rot, ..t };
    Some((b.id.clone(), None, Some(transform)))
}

/// Where a connector end at `p` attaches: the element under it (not
/// `except`, not another connector), on the side whose middle it is near,
/// or a free point.
fn end_at(s: &Session, p: Point, except: Option<&str>) -> End {
    let snapshot = s.snapshot();
    let tolerance = HIT_SLOP / s.view.zoom().max(1e-3);
    let target = snapshot
        .query(&Rect::new(p.x, p.y, 0.0, 0.0).inflate(tolerance))
        .into_iter()
        .rev()
        .map(|i| &snapshot.elements[i])
        .find(|e| {
            Some(e.raw.id.as_str()) != except
                && e.raw.kind != Kind::Connector
                && !e.global
                && e.visible
                && (e.hits(p, tolerance) || (e.raw.kind != Kind::Frame && e.hard_bounds().contains(p)))
        });
    match target {
        Some(e) => {
            let b = e.hard_bounds();
            let c = b.center();
            let reach = (12.0 / s.view.zoom().max(1e-3)).max(b.w.min(b.h) * 0.15);
            let sides = [
                (Side::Top, Point::new(c.x, b.y)),
                (Side::Right, Point::new(b.right(), c.y)),
                (Side::Bottom, Point::new(c.x, b.bottom())),
                (Side::Left, Point::new(b.x, c.y)),
            ];
            let side = sides.iter().find(|(_, q)| (q.x - p.x).hypot(q.y - p.y) <= reach).map(|(side, _)| *side);
            End::Element { id: e.raw.id.clone(), side, last: p }
        }
        None => End::Point(p),
    }
}

// ── Frames and groups ───────────────────────────────────────────────────────

/// A frame's own rectangle on the board (without its name label).
fn frame_rect(e: &pimble_board::Element) -> Rect {
    let r = e.pivot_bounds;
    Rect::new(r.x + e.world.tx, r.y + e.world.ty, r.w * e.world.sx, r.h * e.world.sy)
}

/// After elements moved: each one whose center is now in a frame belongs to
/// it, and one that left its frame belongs to none (contract section 3,
/// `parent`: "moving a frame moves what is in it"). Members of groups are
/// left to their group.
fn frame_membership(store: AppStore, pane: PaneId, ids: &[String]) {
    let changes: Vec<(String, Option<String>, Transform)> = with_session(pane, |s| {
        let snapshot = s.snapshot();
        let frames: Vec<&pimble_board::Element> = snapshot.frames();
        let mut out = Vec::new();
        for id in ids {
            let Some(e) = snapshot.get(id) else { continue };
            if matches!(e.raw.kind, Kind::Frame | Kind::Connector) {
                continue;
            }
            let current = e.parent.clone();
            if current.as_ref().and_then(|p| snapshot.get(p)).is_some_and(|p| p.raw.kind == Kind::Group) {
                continue;
            }
            let c = e.hard_bounds().center();
            let next = frames.iter().rev().find(|f| f.raw.id != *id && frame_rect(f).contains(c)).map(|f| f.raw.id.clone());
            if next == current {
                continue;
            }
            let old = current.as_ref().and_then(|p| snapshot.get(p)).map(|p| (p.world.tx, p.world.ty)).unwrap_or((0.0, 0.0));
            let new = next.as_ref().and_then(|p| snapshot.get(p)).map(|p| (p.world.tx, p.world.ty)).unwrap_or((0.0, 0.0));
            let t = e.raw.transform;
            out.push((id.clone(), next, Transform { tx: t.tx + old.0 - new.0, ty: t.ty + old.1 - new.1, ..t }));
        }
        out
    })
    .unwrap_or_default();
    if changes.is_empty() {
        return;
    }
    local_edit(store, pane, |t| {
        for (id, parent, transform) in &changes {
            t.set_parent(id, parent.as_deref())?;
            t.set_transform(id, transform)?;
        }
        Ok(())
    });
}

/// A frame just drawn takes in every element wholly inside it that belongs
/// to no frame or group yet.
fn adopt_into_frame(store: AppStore, pane: PaneId, frame: &str) {
    let members: Vec<(String, Transform)> = with_session(pane, |s| {
        let snapshot = s.snapshot();
        let Some(f) = snapshot.get(frame) else { return Vec::new() };
        let rect = frame_rect(f);
        let offset = (f.world.tx, f.world.ty);
        snapshot
            .within(&rect)
            .into_iter()
            .filter(|e| e.raw.id != frame && e.parent.is_none() && e.raw.kind != Kind::Frame && e.layer == f.layer)
            // A locked element is not taken in: its membership is an edit the lock guards.
            .filter(|e| snapshot.editable(&e.raw.id))
            .map(|e| {
                let t = e.raw.transform;
                (e.raw.id.clone(), Transform { tx: t.tx - offset.0, ty: t.ty - offset.1, ..t })
            })
            .collect()
    })
    .unwrap_or_default();
    if members.is_empty() {
        return;
    }
    local_edit(store, pane, |t| {
        for (id, transform) in &members {
            t.set_parent(id, Some(frame))?;
            t.set_transform(id, transform)?;
        }
        Ok(())
    });
}

/// Ctrl+G: the selection becomes one group (a `group` element they all name
/// as their parent), picked and moved as one.
pub(super) fn group(store: AppStore, pane: PaneId) {
    let plan = with_session(pane, |s| {
        let bases = bases_of(s, &s.selected.clone());
        if bases.len() < 2 {
            return None;
        }
        let snapshot = s.snapshot();
        let parents: HashSet<Option<String>> = bases.iter().map(|b| snapshot.get(&b.id).and_then(|e| e.parent.clone())).collect();
        let common = if parents.len() == 1 { parents.into_iter().next().flatten() } else { None };
        let offset = common.as_ref().and_then(|p| snapshot.get(p)).map(|p| (p.world.tx, p.world.ty)).unwrap_or((0.0, 0.0));
        let layer = snapshot.get(&bases[0].id).map(|e| e.layer.clone())?;
        let members: Vec<(String, Transform)> = bases
            .iter()
            .map(|b| {
                let t = b.transform;
                (b.id.clone(), Transform { tx: t.tx + b.parent_offset.0 - offset.0, ty: t.ty + b.parent_offset.1 - offset.1, ..t })
            })
            .collect();
        Some((common, layer, members))
    })
    .flatten();
    let Some((common, layer, members)) = plan else { return };
    new_undo_step(pane);
    let group = local_edit(store, pane, |t| {
        let mut element = NewElement::new(Kind::Group, Geom::None).in_layer(layer.clone());
        element.parent = common.clone();
        let g = t.add_element(element)?;
        for (id, transform) in &members {
            t.set_parent(id, Some(&g))?;
            t.set_transform(id, transform)?;
        }
        Ok(g)
    });
    if let Some(g) = group {
        select(store, pane, vec![g]);
    }
}

/// Ctrl+Shift+G: every selected group lets go of its members, which keep
/// where they are.
pub(super) fn ungroup(store: AppStore, pane: PaneId) {
    let plan: Vec<(String, Option<String>, Vec<(String, Transform)>)> = with_session(pane, |s| {
        let snapshot = s.snapshot();
        s.selected
            .iter()
            .filter(|id| s.editable(id))
            .filter_map(|id| snapshot.get(id))
            .filter(|g| g.raw.kind == Kind::Group)
            .map(|g| {
                let gt = g.raw.transform;
                let members = snapshot
                    .elements
                    .iter()
                    .filter(|e| e.parent.as_deref() == Some(g.raw.id.as_str()))
                    .map(|e| {
                        let t = e.raw.transform;
                        // The group's own move goes to each member (a turned
                        // or scaled group keeps its members' offsets only).
                        (e.raw.id.clone(), Transform { tx: t.tx + gt.tx, ty: t.ty + gt.ty, ..t })
                    })
                    .collect();
                (g.raw.id.clone(), g.parent.clone(), members)
            })
            .collect()
    })
    .unwrap_or_default();
    if plan.is_empty() {
        return;
    }
    new_undo_step(pane);
    let freed: Vec<String> = plan.iter().flat_map(|(_, _, m)| m.iter().map(|(id, _)| id.clone())).collect();
    local_edit(store, pane, |t| {
        for (group, parent, members) in &plan {
            for (id, transform) in members {
                t.set_parent(id, parent.as_deref())?;
                t.set_transform(id, transform)?;
            }
            t.delete_element(group)?;
        }
        Ok(())
    });
    select(store, pane, freed);
}

// ── Arranging ───────────────────────────────────────────────────────────────

/// Delete the selection (a group with its members). Locked elements stay,
/// and the notice says how many (`BoardTxn::delete_elements`, docs/API_CONTRACT.md
/// open decision 5); a locked group keeps its members too.
pub(crate) fn delete_selected(store: AppStore, pane: PaneId) {
    let ids: Vec<String> = with_session(pane, |s| {
        let snapshot = s.snapshot();
        let mut out: Vec<String> = Vec::new();
        for id in s.selected.iter().filter(|id| snapshot.get(id).is_some()) {
            if s.editable(id) {
                collect_with_members(snapshot, id, &mut out);
            } else if !out.contains(id) {
                out.push(id.clone());
            }
        }
        out
    })
    .unwrap_or_default();
    if ids.is_empty() {
        return;
    }
    if with_session(pane, |s| ids.iter().all(|id| !s.editable(id))) == Some(true) {
        crate::events::show_notice(store, LOCKED.to_string());
        return;
    }
    new_undo_step(pane);
    let deleted = local_edit(store, pane, |t| t.delete_elements(&ids));
    if let Some(sentence) = deleted.and_then(|d| d.kept_sentence()) {
        crate::events::show_notice(store, sentence);
    }
}

/// `id` and, for a group, everything in it.
fn collect_with_members(snapshot: &BoardSnapshot, id: &str, out: &mut Vec<String>) {
    if out.iter().any(|x| x == id) {
        return;
    }
    out.push(id.to_string());
    if snapshot.get(id).is_some_and(|e| e.raw.kind == Kind::Group) {
        for e in &snapshot.elements {
            if e.parent.as_deref() == Some(id) {
                collect_with_members(snapshot, &e.raw.id, out);
            }
        }
    }
}

/// Ctrl+D: a copy of the selection (a group with its members), a little
/// below and to the right, selected.
pub(super) fn duplicate(store: AppStore, pane: PaneId) {
    let plan: Vec<(pimble_board::RawElement, Vec<pimble_board::RawElement>)> = with_session(pane, |s| {
        let snapshot = s.snapshot();
        s.selected
            .iter()
            .filter_map(|id| snapshot.get(id))
            .map(|e| {
                let mut members = Vec::new();
                let mut ids = Vec::new();
                collect_with_members(snapshot, &e.raw.id, &mut ids);
                for id in ids.iter().skip(1) {
                    if let Some(m) = snapshot.get(id) {
                        members.push(m.raw.clone());
                    }
                }
                (e.raw.clone(), members)
            })
            .collect()
    })
    .unwrap_or_default();
    if plan.is_empty() {
        return;
    }
    if !writable_or_say(store, pane) {
        return;
    }
    new_undo_step(pane);
    let copies = local_edit(store, pane, |t| {
        let mut out = Vec::new();
        // Every copy by its original, for text on a path duplicated with
        // its path (it follows the copy).
        let mut all: HashMap<String, String> = HashMap::new();
        for (top, members) in &plan {
            let mut map: HashMap<String, String> = HashMap::new();
            let first = copy_element(t, top, top.parent.clone(), DUPLICATE_OFFSET)?;
            map.insert(top.id.clone(), first.clone());
            // Members after their parents (collected parents first).
            for m in members {
                let parent = m.parent.as_ref().and_then(|p| map.get(p)).cloned();
                let id = copy_element(t, m, parent, 0.0)?;
                map.insert(m.id.clone(), id);
            }
            all.extend(map);
            out.push(first);
        }
        for e in plan.iter().flat_map(|(top, members)| std::iter::once(top).chain(members)) {
            if let (Some(copy), Some(line)) = (all.get(&e.id), e.style.along.as_ref().and_then(|a| all.get(a))) {
                t.set_style(copy, &Style { along: Some(line.clone()), ..Style::default() })?;
            }
        }
        Ok(out)
    });
    if let Some(copies) = copies {
        select(store, pane, copies);
    }
}

/// One element written again as a new one, `offset` board units down and
/// right.
fn copy_element(t: &mut BoardTxn<'_, '_>, e: &pimble_board::RawElement, parent: Option<String>, offset: f32) -> pimble_board::doc::Result<String> {
    let mut element = NewElement::new(e.kind.clone(), e.geom.clone()).in_layer(e.layer.clone()).with_style(e.style.clone());
    element.parent = parent;
    element.text = e.text.clone();
    element.points = e.points.clone();
    let mut transform = e.transform;
    if let Geom::Connector { from, to } = &e.geom {
        let shift = |end: &End| match end {
            End::Point(p) => End::Point(Point::new(p.x + offset, p.y + offset)),
            other => other.clone(),
        };
        element.geom = Geom::Connector { from: shift(from), to: shift(to) };
    } else {
        transform.tx += offset;
        transform.ty += offset;
    }
    element.transform = Some(transform);
    t.add_element(element)
}

/// Which way an element goes in its layer's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Order {
    Forward,
    Backward,
    Front,
    Back,
}

/// Bring forward / send back (writes `order`, contract section 4), within
/// each element's layer.
pub(super) fn reorder(store: AppStore, pane: PaneId, order: Order) {
    let plan: Vec<(String, Placement)> = with_session(pane, |s| {
        let snapshot = s.snapshot();
        let mut ids: Vec<&String> = s.selected.iter().filter(|id| s.editable(id)).collect();
        // Forward from the top down, backward from the bottom up, so
        // neighbours in the selection do not trade places.
        let z = |id: &String| snapshot.elements.iter().position(|e| &e.raw.id == id).unwrap_or(0);
        ids.sort_by_key(|id| z(id));
        if matches!(order, Order::Forward | Order::Front) {
            ids.reverse();
        }
        ids.into_iter()
            .filter_map(|id| {
                let e = snapshot.get(id)?;
                let same: Vec<&pimble_board::Element> = snapshot.elements.iter().filter(|x| x.layer == e.layer).collect();
                let i = same.iter().position(|x| x.raw.id == *id)?;
                let placement = match order {
                    Order::Front => Placement::Top,
                    Order::Back => Placement::Bottom,
                    Order::Forward => Placement::Above(same.get(i + 1)?.raw.id.clone()),
                    Order::Backward => Placement::Below(same.get(i.checked_sub(1)?)?.raw.id.clone()),
                };
                Some((id.clone(), placement))
            })
            .collect()
    })
    .unwrap_or_default();
    if plan.is_empty() {
        return;
    }
    new_undo_step(pane);
    local_edit(store, pane, |t| {
        for (id, placement) in &plan {
            t.move_element(id, placement.clone())?;
        }
        Ok(())
    });
}

/// Lock or unlock the selection (a guard against accidents, for everyone).
pub(super) fn toggle_lock(store: AppStore, pane: PaneId) {
    let plan = with_session(pane, |s| {
        let snapshot = s.snapshot();
        let any_unlocked = s.selected.iter().filter_map(|id| snapshot.get(id)).any(|e| !e.raw.locked);
        (s.selected.clone(), any_unlocked)
    });
    let Some((ids, lock)) = plan else { return };
    if ids.is_empty() {
        return;
    }
    new_undo_step(pane);
    local_edit(store, pane, |t| {
        for id in &ids {
            t.set_locked(id, lock)?;
        }
        Ok(())
    });
}

/// How a selection lines up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Align2 {
    Left,
    Center,
    Right,
    Top,
    Middle,
    Bottom,
    /// Equal gaps across, or down.
    SpreadAcross,
    SpreadDown,
}

/// Align or distribute the selection (contract section 4, "Arranging").
pub(super) fn align(store: AppStore, pane: PaneId, how: Align2) {
    let writes = with_session(pane, |s| {
        let bases = bases_of(s, &s.selected.clone());
        if bases.len() < 2 {
            return Vec::new();
        }
        let all = bases.iter().map(|b| b.bounds).reduce(|a, b| a.union(&b)).unwrap_or_default();
        let mut deltas: Vec<(usize, f32, f32)> = Vec::new();
        match how {
            Align2::SpreadAcross | Align2::SpreadDown => {
                if bases.len() < 3 {
                    return Vec::new();
                }
                let across = how == Align2::SpreadAcross;
                let mut order: Vec<usize> = (0..bases.len()).collect();
                let key = |i: &usize| if across { bases[*i].bounds.center().x } else { bases[*i].bounds.center().y };
                order.sort_by(|a, b| key(a).partial_cmp(&key(b)).unwrap_or(std::cmp::Ordering::Equal));
                let size: f32 = bases.iter().map(|b| if across { b.bounds.w } else { b.bounds.h }).sum();
                let span = if across { all.w } else { all.h };
                let gap = (span - size) / (bases.len() - 1) as f32;
                let mut at = if across { all.x } else { all.y };
                for i in order {
                    let b = bases[i].bounds;
                    if across {
                        deltas.push((i, at - b.x, 0.0));
                        at += b.w + gap;
                    } else {
                        deltas.push((i, 0.0, at - b.y));
                        at += b.h + gap;
                    }
                }
            }
            _ => {
                for (i, b) in bases.iter().enumerate() {
                    let r = b.bounds;
                    let (dx, dy) = match how {
                        Align2::Left => (all.x - r.x, 0.0),
                        Align2::Center => (all.center().x - r.center().x, 0.0),
                        Align2::Right => (all.right() - r.right(), 0.0),
                        Align2::Top => (0.0, all.y - r.y),
                        Align2::Middle => (0.0, all.center().y - r.center().y),
                        Align2::Bottom => (0.0, all.bottom() - r.bottom()),
                        _ => (0.0, 0.0),
                    };
                    deltas.push((i, dx, dy));
                }
            }
        }
        deltas.into_iter().filter(|(_, dx, dy)| dx.abs() > 1e-4 || dy.abs() > 1e-4).filter_map(|(i, dx, dy)| translated(&bases[i], dx, dy)).collect()
    })
    .unwrap_or_default();
    if writes.is_empty() {
        return;
    }
    new_undo_step(pane);
    write_elements(store, pane, &writes);
}

/// Arrow keys: the selection moves by a unit (shift: ten; a grid step while
/// snapping).
fn nudge(store: AppStore, pane: PaneId, dx: f32, dy: f32) {
    let writes = with_session(pane, |s| {
        let bases = bases_of(s, &s.selected.clone());
        bases.iter().filter_map(|b| translated(b, dx, dy)).collect::<Vec<_>>()
    })
    .unwrap_or_default();
    write_elements(store, pane, &writes);
}

/// Ctrl+A: every element that can be picked.
fn select_all(store: AppStore, pane: PaneId) {
    let ids = with_session(pane, |s| {
        let snapshot = s.snapshot();
        let mut out: Vec<String> = Vec::new();
        for e in &snapshot.elements {
            if !e.visible || snapshot.in_locked_layer(e) {
                continue;
            }
            let id = select_target(snapshot, e);
            if !out.contains(&id) {
                out.push(id);
            }
        }
        out
    })
    .unwrap_or_default();
    select(store, pane, ids);
}

/// Replace the selection.
pub(super) fn select(store: AppStore, pane: PaneId, ids: Vec<String>) {
    with_session(pane, |s| s.selected = ids);
    load_selection_style(store, pane);
    after_change(store, pane);
}

// ── The eraser ──────────────────────────────────────────────────────────────

/// The eraser removes whole elements (contract section 3: "there are no
/// pixels"), never locked ones.
fn erase_at(store: AppStore, pane: PaneId, p: Point) {
    let target = with_session(pane, |s| {
        let e = hit_at(s, p)?;
        let id = e.raw.id.clone();
        s.editable(&id).then_some(id)
    })
    .flatten();
    if let Some(id) = target {
        local_edit(store, pane, |t| t.delete_element(&id));
    }
}

// ── Style ───────────────────────────────────────────────────────────────────

/// The layer new elements go into (docs/DRAWING_CONTRACT.md section 1,
/// "Tools pick their layer"): the one picked in the layers panel when it is a
/// vector layer, else the nearest vector layer above it that takes
/// elements, else the topmost; with no vector layer at all, a new "Vector 1"
/// made above the picked layer. `None` (with a sentence) when that layer is
/// locked, or every vector layer is.
pub(super) fn target_layer(store: AppStore, pane: PaneId) -> Option<String> {
    let chosen = untracked(|| store.pane(pane).board_ui.layer.get());
    enum Found {
        Layer(String),
        Make(Option<String>, String),
        Refused(String),
    }
    let found = with_session(pane, |s| {
        let snapshot = s.snapshot();
        // A picked layer someone else deleted is no pick.
        let picked = chosen.as_deref().filter(|id| snapshot.layer(id).is_some());
        match snapshot.layer_for_new(picked) {
            Ok(l) => Found::Layer(l.id.clone()),
            Err(pimble_board::BoardError::NotAVectorLayer { id, .. }) => {
                // The nearest vector layer above the picked one, else a new one.
                let rows = layers::rows_of(snapshot);
                let at = rows.iter().position(|r| r.id == id).unwrap_or(0);
                let above = rows[..at].iter().rev().find(|r| r.kind.is_vector() && r.shown && !r.held).map(|r| r.id.clone());
                match above {
                    Some(id) => Found::Layer(id),
                    None => Found::Make(Some(id), new_layer_name(snapshot)),
                }
            }
            Err(pimble_board::BoardError::NoVectorLayer) => Found::Make(picked.map(str::to_string), new_layer_name(snapshot)),
            Err(e) => Found::Refused(e.to_string()),
        }
    });
    match found {
        Some(Found::Layer(id)) => Some(id),
        Some(Found::Make(above, name)) => {
            let placement = above.map(Placement::Above).unwrap_or(Placement::Top);
            let made = local_edit(store, pane, |t| t.add_layer(&name, placement));
            if let Some(id) = &made {
                store.pane(pane).board_ui.layer.set(Some(id.clone()));
            }
            made
        }
        Some(Found::Refused(sentence)) => {
            crate::events::show_notice(store, sentence);
            None
        }
        None => None,
    }
}

/// "Vector 1", or the first such name the board does not have yet.
fn new_layer_name(snapshot: &BoardSnapshot) -> String {
    (1..).map(|n| format!("Vector {n}")).find(|name| !snapshot.layers.iter().any(|l| &l.name == name)).unwrap_or_default()
}

fn with_layer(element: NewElement, layer: &str) -> NewElement {
    element.in_layer(layer.to_string())
}

/// The style a new element of `kind` takes from the context bar.
pub(super) fn new_style(store: AppStore, kind: &Kind) -> Style {
    let st = store.board_style;
    let (stroke, fill, width, opacity, dash, font_size, align, heads) = untracked(|| {
        (
            Color::parse(&st.stroke.get()),
            st.fill.get().and_then(|c| Color::parse(&c)),
            st.width.get(),
            st.opacity.get(),
            st.dash.get(),
            st.font_size.get(),
            st.align.get(),
            st.heads.get(),
        )
    });
    let opacity = (opacity < 0.999).then_some(opacity);
    let dash = (dash != Dash::Solid).then_some(dash);
    let (cap, join, radius, sides, points, inner) =
        untracked(|| (st.cap.get(), st.join.get(), st.radius.get(), st.sides.get(), st.points.get(), st.inner.get()));
    // The miter limit only where corners are mitered and it is not the
    // default; a custom dash pattern wins over the preset.
    let (miter, dash_pattern) = untracked(|| (st.miter.get(), pimble_board::parse_dash_pattern(&st.dash_text.get())));
    let miter = (join == Some(pimble_board::Join::Miter) && (miter - pimble_board::DEFAULT_MITER).abs() > 1e-3).then_some(miter);
    // The well's gradients (a fill's only when there is a fill).
    let (fill_gradient, stroke_gradient) = untracked(|| (st.fill_gradient.get().filter(|_| fill.is_some()), st.stroke_gradient.get()));
    // Lettering: only what is not the default is written (an older app
    // draws the text as before).
    let (font, bold, italic, tracking, halo, halo_color) =
        untracked(|| (st.font.get(), st.bold.get(), st.italic.get(), st.tracking.get(), st.halo.get(), st.halo_color.get()));
    let lettering = |size: f32| Style {
        font: (font != pimble_board::FontFamily::Sans).then_some(font),
        bold: bold.then_some(true),
        italic: italic.then_some(true),
        tracking: (tracking.abs() > 1e-4).then_some(tracking),
        halo_width: (halo > 0.0).then_some(halo * size),
        halo_color: (halo > 0.0).then(|| Color::parse(&halo_color)).flatten(),
        ..Style::default()
    };
    let shape = |kind_extra: Style| Style {
        stroke,
        fill,
        fill_gradient: fill_gradient.clone(),
        stroke_gradient: stroke_gradient.clone(),
        width: Some(width),
        opacity,
        dash,
        dash_pattern: dash_pattern.clone(),
        cap,
        join,
        miter,
        font_size: Some(font_size),
        align: Some(align),
        font: lettering(font_size).font,
        bold: lettering(font_size).bold,
        italic: lettering(font_size).italic,
        tracking: lettering(font_size).tracking,
        halo_width: lettering(font_size).halo_width,
        halo_color: lettering(font_size).halo_color,
        ..kind_extra
    };
    match kind {
        Kind::Pen => Style { stroke, width: Some(width), opacity, dash, dash_pattern, ..Style::default() },
        // The marks' red multiplied over a picture reads as a dark smear: a
        // highlighter left on the first color is the highlighter's yellow.
        Kind::Highlighter => {
            let stroke = stroke.filter(|c| c.to_hex() != DEFAULT_COLOR);
            Style { stroke, width: Some(width * 5.0), opacity, ..Style::default() }
        }
        Kind::Line => Style { stroke, stroke_gradient, width: Some(width), opacity, dash, dash_pattern, cap, arrow_heads: Some(ArrowHeads::None), ..Style::default() },
        Kind::Arrow => Style { stroke, stroke_gradient, width: Some(width), opacity, dash, dash_pattern, cap, arrow_heads: Some(heads), ..Style::default() },
        Kind::Connector => Style { stroke, width: Some((width / 2.0).max(1.0)), opacity, dash, dash_pattern, arrow_heads: Some(heads), ..Style::default() },
        Kind::Rect => shape(Style { radius: (radius > 0.0).then_some(radius), ..Style::default() }),
        Kind::Ellipse | Kind::Diamond => shape(Style::default()),
        Kind::Polygon => shape(Style { sides: Some(sides), ..Style::default() }),
        Kind::Star => shape(Style { points: Some(points), inner: Some(inner), ..Style::default() }),
        Kind::Path => Style { stroke, fill, fill_gradient, stroke_gradient, width: Some(width), opacity, dash, dash_pattern, cap, join, miter, ..Style::default() },
        Kind::Text => Style { stroke, fill, opacity, font_size: Some(font_size), align: Some(align), ..lettering(font_size) },
        Kind::Sticky => Style { fill, opacity, font_size: Some(font_size * 0.85), align: Some(align), ..lettering(font_size * 0.85) },
        Kind::Step => Style { stroke, opacity, font_size: Some(font_size), ..Style::default() },
        Kind::Frame => Style::default(),
        // A dimension keeps its own drafting look unless a color other
        // than the marks' red was picked.
        Kind::Dimension => Style { stroke: stroke.filter(|c| c.to_hex() != DEFAULT_COLOR), opacity, ..Style::default() },
        _ => Style { stroke, opacity, ..Style::default() },
    }
}

/// The context bar shows the first selected element's style (and new
/// elements take it, as in most drawing tools).
pub(super) fn load_selection_style(store: AppStore, pane: PaneId) {
    let style = with_session(pane, |s| {
        let snapshot = s.snapshot();
        let e = s.selected.first().and_then(|id| snapshot.get(id))?;
        let rule = match &e.raw.geom {
            Geom::Path(p) => Some(p.rule),
            _ => None,
        };
        (!matches!(e.raw.kind, Kind::Picture | Kind::Group | Kind::Card)).then(|| (e.raw.kind.clone(), e.style.clone(), e.raw.style.clone(), rule, e.along.is_some()))
    })
    .flatten();
    let Some((kind, s, raw, rule, placed)) = style else { return };
    let st = store.board_style;
    // Stroke detail and the live shapes' parameters.
    if controls_of(&kind).cap {
        st.cap.set_if_changed(raw.cap);
    }
    if controls_of(&kind).join {
        st.join.set_if_changed(raw.join);
        st.miter.set_if_changed(raw.miter.unwrap_or(pimble_board::DEFAULT_MITER));
    }
    if controls_of(&kind).dash {
        st.dash_text.set_if_changed(raw.dash_pattern.as_deref().map(pimble_board::dash_pattern_text).unwrap_or_default());
    }
    match kind {
        Kind::Rect => st.radius.set_if_changed(s.radius),
        Kind::Polygon => st.sides.set_if_changed(s.sides),
        Kind::Star => {
            st.points.set_if_changed(s.points);
            st.inner.set_if_changed(s.inner);
        }
        _ => {}
    }
    if let Some(rule) = rule {
        st.rule.set_if_changed(rule);
    }
    // The well shows the element's gradients where its kind takes them.
    let before = untracked(|| (st.fill_gradient.get(), st.stroke_gradient.get()));
    if takes_gradient(&kind, Well::Fill) {
        st.fill_gradient.set_if_changed(s.fill_gradient.clone());
    } else if controls_of(&kind).fill {
        st.fill_gradient.set_if_changed(None);
    }
    if takes_gradient(&kind, Well::Stroke) {
        st.stroke_gradient.set_if_changed(s.stroke_gradient.clone());
    } else if controls_of(&kind).stroke {
        st.stroke_gradient.set_if_changed(None);
    }
    if untracked(|| (st.fill_gradient.get(), st.stroke_gradient.get())) != before {
        st.stop.set(0);
    }
    match kind {
        // A sticky note's color is its own: shapes drawn next do not take it.
        Kind::Sticky => {}
        Kind::Highlighter => {
            st.stroke.set_if_changed(s.stroke.to_hex());
            st.width.set_if_changed((s.width / 5.0).max(1.0));
        }
        _ => {
            st.stroke.set_if_changed(Color { a: 255, ..s.stroke }.to_hex());
            if matches!(kind, Kind::Rect | Kind::Ellipse | Kind::Diamond | Kind::Polygon | Kind::Star | Kind::Path | Kind::Text) {
                st.fill.set_if_changed(s.fill.map(|c| c.to_hex()));
            }
            if s.width > 0.0 {
                st.width.set_if_changed(s.width);
            }
            if matches!(kind, Kind::Arrow | Kind::Connector) {
                st.heads.set_if_changed(s.arrow_heads);
            }
        }
    }
    st.opacity.set_if_changed(s.opacity);
    st.dash.set_if_changed(s.dash);
    // A sticky note's text is drawn smaller than the size picked (`new_style`).
    st.font_size.set_if_changed(if kind == Kind::Sticky { (s.font_size / 0.85).round() } else { s.font_size });
    st.align.set_if_changed(s.align);
    // Lettering (docs/DRAWING_WAVE6_CONTRACT.md section 4).
    if controls_of(&kind).font {
        st.font.set_if_changed(s.text.font.family);
        st.bold.set_if_changed(s.text.font.bold);
        st.italic.set_if_changed(s.text.font.italic);
        st.tracking.set_if_changed(s.text.tracking);
        st.halo.set_if_changed(s.halo.map_or(0.0, |h| super::rail::halo_step(h.width / s.font_size.max(1.0))));
        if let Some(h) = s.halo {
            st.halo_color.set_if_changed(Color { a: 255, ..h.color }.to_hex());
        }
    }
    if controls_of(&kind).feather {
        st.feather.set_if_changed(s.feather);
    }
    let on_path = kind == Kind::Text && placed;
    st.on_path.set_if_changed(on_path);
    if on_path {
        st.along_offset.set_if_changed(s.along_offset.unwrap_or(match s.align {
            Align::Left => 0.0,
            Align::Center => 0.5,
            Align::Right => 1.0,
        }));
        st.along_side.set_if_changed(s.along_side);
    }
}

/// One style key changed in the panel: written to every selected element
/// that has it (contract section 4, "Style").
pub(super) fn apply_style(store: AppStore, pane: PaneId, style: Style) {
    let ids = with_session(pane, |s| s.selected.iter().filter(|id| s.editable(id)).cloned().collect::<Vec<_>>()).unwrap_or_default();
    if ids.is_empty() {
        return;
    }
    let kinds: HashMap<String, Kind> =
        with_session(pane, |s| ids.iter().filter_map(|id| s.snapshot().get(id).map(|e| (id.clone(), e.raw.kind.clone()))).collect())
            .unwrap_or_default();
    let has_pattern: HashSet<String> = with_session(pane, |s| {
        ids.iter().filter(|id| s.snapshot().get(id).is_some_and(|e| e.raw.style.dash_pattern.is_some())).cloned().collect()
    })
    .unwrap_or_default();
    new_undo_step(pane);
    local_edit(store, pane, |t| {
        for id in &ids {
            let Some(kind) = kinds.get(id) else { continue };
            if matches!(kind, Kind::Picture | Kind::Group) {
                continue;
            }
            let mut s = style.clone();
            // Each live shape's own parameters, and stroke detail where
            // strokes have it.
            if *kind != Kind::Rect {
                s.radius = None;
            }
            if *kind != Kind::Polygon {
                s.sides = None;
            }
            if *kind != Kind::Star {
                s.points = None;
                s.inner = None;
            }
            if !controls_of(kind).cap {
                s.cap = None;
            }
            if !controls_of(kind).join {
                s.join = None;
                s.miter = None;
            }
            if !controls_of(kind).dash {
                s.dash_pattern = None;
            }
            // Lettering only where there is text; a place along a path only
            // on a text.
            if !controls_of(kind).font {
                (s.font, s.bold, s.italic, s.tracking, s.halo_color, s.halo_width) = (None, None, None, None, None, None);
            }
            if *kind != Kind::Text {
                (s.along, s.along_offset, s.along_side) = (None, None, None);
            }
            if !controls_of(kind).feather {
                s.feather = None;
            }
            if s == Style::default() && style != Style::default() {
                continue;
            }
            if *kind == Kind::Highlighter {
                s.width = s.width.map(|w| w * 5.0);
            }
            if !matches!(kind, Kind::Line | Kind::Arrow | Kind::Connector) {
                s.arrow_heads = None;
            }
            if *kind == Kind::Sticky {
                // A sticky note's color is its fill; its text stays dark.
                if let Some(c) = s.stroke.take() {
                    s.fill = Some(c);
                }
            }
            t.set_style(id, &s)?;
            if style == Style::default() {
                // "No fill" is clearing the key.
                t.clear_style(id, pimble_board::StyleKey::Fill)?;
            }
            if style.dash.is_some() && has_pattern.contains(id) {
                // A dash preset picked: a custom pattern would still win.
                t.clear_style(id, pimble_board::StyleKey::DashPattern)?;
            }
        }
        Ok(())
    });
}

/// The custom dash pattern cleared on the selection (its text emptied):
/// the dash preset draws again.
pub(super) fn clear_dash_pattern(store: AppStore, pane: PaneId) {
    let ids = with_session(pane, |s| {
        s.selected.iter().filter(|id| s.editable(id) && s.snapshot().get(id).is_some_and(|e| e.raw.style.dash_pattern.is_some())).cloned().collect::<Vec<_>>()
    })
    .unwrap_or_default();
    if ids.is_empty() {
        return;
    }
    new_undo_step(pane);
    local_edit(store, pane, |t| {
        for id in &ids {
            t.clear_style(id, pimble_board::StyleKey::DashPattern)?;
        }
        Ok(())
    });
}

/// Whether an element of `kind` draws a gradient on square `well` (what
/// `pimble-board` paints with one: closed shapes' fills, their strokes and
/// lines' and arrows'; connectors, pen strokes and text keep a solid color).
pub(super) fn takes_gradient(kind: &Kind, well: Well) -> bool {
    let shape = matches!(kind, Kind::Rect | Kind::Ellipse | Kind::Diamond | Kind::Polygon | Kind::Star | Kind::Path);
    match well {
        Well::Fill => shape,
        Well::Stroke => shape || matches!(kind, Kind::Line | Kind::Arrow),
    }
}

/// A color or gradient picked for the well's square `well`: written to every
/// selected element that has that paint, as one undo step. The color well
/// writes through here, never `set_style` of the solid key alone, so a
/// gradient under a color picked does not keep showing.
pub(super) fn apply_paint(store: AppStore, pane: PaneId, well: Well, paint: &Paint) {
    new_undo_step(pane);
    apply_paint_quietly(store, pane, well, paint);
}

/// [`apply_paint`] joining the undo step under way (a stop dragged).
pub(super) fn apply_paint_quietly(store: AppStore, pane: PaneId, well: Well, paint: &Paint) {
    let targets: Vec<(String, Kind)> = with_session(pane, |s| {
        let snapshot = s.snapshot();
        s.selected.iter().filter(|id| s.editable(id)).filter_map(|id| snapshot.get(id).map(|e| (id.clone(), e.raw.kind.clone()))).collect()
    })
    .unwrap_or_default();
    if targets.is_empty() {
        return;
    }
    local_edit(store, pane, |t| {
        for (id, kind) in &targets {
            let c = controls_of(kind);
            // A sticky note's color is its fill.
            let (well, taken) = match (well, kind) {
                (Well::Stroke, Kind::Sticky) => (Well::Fill, true),
                (Well::Fill, _) => (Well::Fill, c.fill),
                (Well::Stroke, _) => (Well::Stroke, c.stroke),
            };
            if !taken {
                continue;
            }
            // A gradient where none can be drawn is its first color.
            let paint = match paint {
                Paint::Gradient(g) if !takes_gradient(kind, well) => Paint::Solid(g.fallback()),
                Paint::None if *kind == Kind::Sticky => continue,
                p => p.clone(),
            };
            match well {
                Well::Fill => t.set_fill_paint(id, &paint)?,
                Well::Stroke => t.set_stroke_paint(id, &paint)?,
            }
        }
        Ok(())
    });
}

/// Combine the selection (docs/DRAWING_CONTRACT.md section 2, "Combining"):
/// one path in its place, selected; a refusal is said.
pub(super) fn combine(store: AppStore, pane: PaneId, op: CombineOp) {
    let ids = with_session(pane, |s| s.selected.clone()).unwrap_or_default();
    if ids.len() < 2 {
        crate::events::show_notice(store, "Combining takes two or more elements.".to_string());
        return;
    }
    new_undo_step(pane);
    if let Some(id) = local_edit_said(store, pane, |t| t.combine(&ids, op)) {
        select(store, pane, vec![id]);
    }
}

/// Outline Stroke (docs/DRAWING_CONTRACT.md decision 9): each selected
/// stroke becomes a filled path of its outline, one undo step; the outlines
/// are selected (a filled shape keeps its fill below its outline); a
/// refusal is said.
pub(super) fn outline_stroke(store: AppStore, pane: PaneId) {
    let ids = with_session(pane, |s| s.selected.clone()).unwrap_or_default();
    if ids.is_empty() {
        return;
    }
    new_undo_step(pane);
    if let Some(out) = local_edit_said(store, pane, |t| t.outline_stroke(&ids)) {
        new_undo_step(pane);
        select(store, pane, out);
    }
}

/// A halo on every selected element with text: `fraction` of each one's
/// own font size wide (0 takes it off), in `color`.
pub(super) fn apply_halo(store: AppStore, pane: PaneId, fraction: f32, color: &str) {
    let targets: Vec<(String, f32)> = with_session(pane, |s| {
        let snapshot = s.snapshot();
        s.selected
            .iter()
            .filter(|id| s.editable(id))
            .filter_map(|id| snapshot.get(id).filter(|e| controls_of(&e.raw.kind).font).map(|e| (id.clone(), e.style.font_size)))
            .collect()
    })
    .unwrap_or_default();
    if targets.is_empty() {
        return;
    }
    let color = Color::parse(color);
    new_undo_step(pane);
    local_edit(store, pane, |t| {
        for (id, size) in &targets {
            if fraction <= 0.0 {
                t.clear_style(id, pimble_board::StyleKey::HaloWidth)?;
                t.clear_style(id, pimble_board::StyleKey::HaloColor)?;
            } else {
                t.set_style(id, &Style { halo_width: Some(fraction * size), halo_color: color, ..Style::default() })?;
            }
        }
        Ok(())
    });
}

/// A feather of `radius` board units on every selected element that takes
/// one (docs/DRAWING_WAVE6_CONTRACT.md section 3); 0 takes it off. One undo
/// step, or part of the last one when `joined`.
pub(super) fn apply_feather(store: AppStore, pane: PaneId, radius: f32, joined: bool) {
    let ids: Vec<String> = with_session(pane, |s| {
        let snapshot = s.snapshot();
        s.selected.iter().filter(|id| s.editable(id) && snapshot.get(id).is_some_and(|e| controls_of(&e.raw.kind).feather)).cloned().collect()
    })
    .unwrap_or_default();
    if ids.is_empty() {
        return;
    }
    // `joined`: a slider being dragged, one undo step for the drag (its
    // moves come within the undo manager's capture time of each other).
    if !joined {
        new_undo_step(pane);
    }
    local_edit(store, pane, |t| {
        for id in &ids {
            if radius <= 0.0 {
                t.clear_style(id, pimble_board::StyleKey::Feather)?;
            } else {
                t.set_style(id, &Style { feather: Some(radius), ..Style::default() })?;
            }
        }
        Ok(())
    });
}

/// Put Text on Path (docs/DRAWING_WAVE6_CONTRACT.md section 4): with one
/// text and one path, line or pen stroke selected, the text is set along
/// it; the text stays selected. A refusal is said.
pub(super) fn put_text_on_path(store: AppStore, pane: PaneId) {
    let pair = with_session(pane, |s| {
        let snapshot = s.snapshot();
        let kinds: Vec<(String, Kind)> = s.selected.iter().filter_map(|id| snapshot.get(id).map(|e| (id.clone(), e.raw.kind.clone()))).collect();
        match kinds.as_slice() {
            [(a, ka), (b, kb)] if *ka == Kind::Text && *kb != Kind::Text => Some((a.clone(), b.clone())),
            [(a, ka), (b, kb)] if *kb == Kind::Text && *ka != Kind::Text => Some((b.clone(), a.clone())),
            _ => None,
        }
    })
    .flatten();
    let Some((text, line)) = pair else {
        crate::events::show_notice(store, pimble_board::along::NEEDS_TEXT_AND_PATH.to_string());
        return;
    };
    new_undo_step(pane);
    if local_edit_said(store, pane, |t| t.put_on_path(&text, &line)).is_some() {
        select(store, pane, vec![text]);
    }
}

/// Release from Path: each selected text set along a path is drawn in its
/// own box again.
pub(super) fn release_from_path(store: AppStore, pane: PaneId) {
    let ids: Vec<String> = with_session(pane, |s| {
        let snapshot = s.snapshot();
        s.selected.iter().filter(|id| snapshot.get(id).is_some_and(|e| e.raw.style.along.is_some())).cloned().collect()
    })
    .unwrap_or_default();
    if ids.is_empty() {
        crate::events::show_notice(store, "Select a text that is on a path to release it.".to_string());
        return;
    }
    new_undo_step(pane);
    local_edit_said(store, pane, |t| {
        for id in &ids {
            t.release_from_path(id)?;
        }
        Ok(())
    });
    load_selection_style(store, pane);
}

/// Flip the selection about its middle (docs/DRAWING_CONTRACT.md section 2,
/// "Arranging"); a lock refuses it with a sentence.
pub(super) fn flip(store: AppStore, pane: PaneId, axis: FlipAxis) {
    let ids = with_session(pane, |s| s.selected.clone()).unwrap_or_default();
    if ids.is_empty() {
        return;
    }
    new_undo_step(pane);
    local_edit_said(store, pane, |t| t.flip(&ids, axis));
}

/// The selected paths fill by `rule` (holes: nonzero or even-odd).
pub(super) fn set_rule(store: AppStore, pane: PaneId, rule: pimble_board::PathRule) {
    let writes: Vec<(String, Geom)> = with_session(pane, |s| {
        let snapshot = s.snapshot();
        s.selected
            .iter()
            .filter(|id| s.editable(id))
            .filter_map(|id| match &snapshot.get(id)?.raw.geom {
                Geom::Path(p) if p.rule != rule => Some((id.clone(), Geom::Path(pimble_board::PathGeom { rule, ..p.clone() }))),
                _ => None,
            })
            .collect()
    })
    .unwrap_or_default();
    if writes.is_empty() {
        return;
    }
    new_undo_step(pane);
    let writes: Vec<_> = writes.into_iter().map(|(id, g)| (id, Some(g), None)).collect();
    write_elements(store, pane, &writes);
}

// ── Text ────────────────────────────────────────────────────────────────────

/// [`begin_text_new`], for tests.
#[cfg(test)]
pub(super) fn begin_text_new_for_test(store: AppStore, pane: PaneId, at: Point) {
    begin_text_new(store, pane, at)
}

/// Start typing a new text element at `at` (created by the first character).
fn begin_text_new(store: AppStore, pane: PaneId, at: Point) {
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
pub(super) fn text_input(store: AppStore, pane: PaneId, value: String) {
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
pub(super) fn text_changed_elsewhere(store: AppStore, pane: PaneId) {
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
pub(super) fn place_text_box(store: AppStore, pane: PaneId) {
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

// ── Node cards ──────────────────────────────────────────────────────────────

/// A tree row dropped on a board becomes a node card where it was dropped
/// (contract section 4): a `pimble:` link to the row's node, which shows its
/// icon, color and title live.
pub(super) fn drop_tree_row(store: AppStore, pane: PaneId) {
    let Some(ctx) = TREE_DRAG.with(Cell::get) else { return };
    let Some(value) = ctx.take() else { return };
    store.drop_hint.set(None);
    let Some((store_id, Some(node_id))) = crate::state::parse_tree_value(&value) else { return };
    let Some(layer) = target_layer(store, pane) else { return };
    let title = store
        .get_node_signal(store_id, node_id)
        .map(|sig| untracked(|| sig.with(|n| n.metadata.title.clone())))
        .unwrap_or_default();
    let link = pimble_core::PimbleUrl { store: store_id, node: node_id, anchor: None }.to_string();
    let Some(at) = with_session(pane, |s| s.view.screen_to_board(s.pointer.0, s.pointer.1)) else { return };
    let (w, h) = CARD_SIZE;
    let at = snap(store, pane, Point::new(at.x - w / 2.0, at.y - h / 2.0));
    let rect = Rect::new(at.x, at.y, w, h);
    new_undo_step(pane);
    let mut element = with_layer(NewElement::new(Kind::Card, Geom::Card { rect, link }), &layer);
    // The title when it was dropped: what shows where the node cannot be
    // read (the live title wins wherever it can).
    element.text = Some(title);
    if let Some(id) = local_edit(store, pane, |t| t.add_element(element)) {
        select(store, pane, vec![id]);
    }
}

// ── Attribution ─────────────────────────────────────────────────────────────

/// What an element is called in its attribution (contract section 6).
pub(super) fn kind_label(e: &pimble_board::Element) -> String {
    match &e.raw.kind {
        Kind::Picture => "Picture".to_string(),
        Kind::Pen => "Drawing".to_string(),
        Kind::Highlighter => "Highlight".to_string(),
        Kind::Line => "Line".to_string(),
        Kind::Arrow => "Arrow".to_string(),
        Kind::Rect => "Rectangle".to_string(),
        Kind::Ellipse => "Ellipse".to_string(),
        Kind::Diamond => "Diamond".to_string(),
        Kind::Text => "Text".to_string(),
        Kind::Sticky => "Sticky note".to_string(),
        Kind::Step => format!("Step {}", e.step_number.unwrap_or(0)),
        Kind::Callout => "Callout".to_string(),
        Kind::Connector => "Connector".to_string(),
        Kind::Frame => "Frame".to_string(),
        Kind::Group => "Group".to_string(),
        Kind::Card => "Node card".to_string(),
        Kind::Spotlight => "Spotlight".to_string(),
        Kind::Path => "Path".to_string(),
        Kind::Polygon => "Polygon".to_string(),
        Kind::Star => "Star".to_string(),
        Kind::Scatter => "Scatter".to_string(),
        Kind::Dimension => "Dimension".to_string(),
        Kind::Other(k) => k.clone(),
    }
}

/// "2 hours ago", from an RFC 3339 stamp.
fn ago(stamp: &str) -> String {
    let Ok(t) = chrono::DateTime::parse_from_rfc3339(stamp) else { return String::new() };
    let secs = (chrono::Utc::now() - t.with_timezone(&chrono::Utc)).num_seconds().max(0);
    let plural = |n: i64, unit: &str| if n == 1 { format!("1 {unit} ago") } else { format!("{n} {unit}s ago") };
    match secs {
        0..=44 => "just now".to_string(),
        45..=3599 => plural((secs + 30) / 60, "minute"),
        3600..=86_399 => plural(secs / 3600, "hour"),
        86_400..=2_591_999 => plural(secs / 86_400, "day"),
        _ => t.format("%Y-%m-%d").to_string(),
    }
}

/// "Arrow, by Sam, 2 hours ago (changed by Joe, 5 minutes ago)".
pub(super) fn attribution(e: &pimble_board::Element) -> String {
    attribution_named(e, |_, stamped| stamped.to_string())
}

/// [`attribution`], each person named by `named(id, stamped name)`: the
/// name they go by in the board's share now.
fn attribution_named(e: &pimble_board::Element, named: impl Fn(&str, &str) -> String) -> String {
    let by = match &e.raw.author {
        Some(a) => format!("by {}", named(&a.id, &a.name)),
        None => "before sign-in".to_string(),
    };
    let mut out = format!("{}, {by}, {}", kind_label(e), ago(&e.raw.created_at));
    if let (Some(who), Some(when)) = (&e.raw.edited_by, &e.raw.edited_at) {
        let same = e.raw.author.as_ref().is_some_and(|a| a.id == who.id);
        if *when != e.raw.created_at && !(same && ago(when) == ago(&e.raw.created_at)) {
            out.push_str(&format!(" (changed by {}, {})", named(&who.id, &who.name), ago(when)));
        }
    }
    out
}

/// The pointer rests over the board: on a board with two or more authors,
/// the element under it says who made it (contract section 6: attribution
/// shows only when it says something).
fn hover_attribution(store: AppStore, pane: PaneId, px: f32, py: f32) {
    let scale = scale_of(pane);
    let ui = store.pane(pane).board_ui;
    let names = with_session(pane, |s| crate::shares::Names::of(store, s.store_id, s.node_id));
    let tip = with_session(pane, |s| {
        if s.snapshot().authors().len() < 2 || s.text.is_some() {
            return None;
        }
        let p = s.view.screen_to_board(px, py);
        let e = hit_at(s, p)?;
        let text = match &names {
            Some(names) => attribution_named(e, |id, stamped| names.named(id, stamped)),
            None => attribution(e),
        };
        Some((px / scale + 14.0, py / scale + 16.0, text))
    })
    .flatten();
    ui.tip.set_if_changed(tip);
}

// ── Keys ────────────────────────────────────────────────────────────────────

fn key_down(store: AppStore, pane: PaneId, key: &SurfaceKeyData) {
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
pub(super) fn flip_key(key: &str) -> Option<FlipAxis> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn base(kind: Kind, geom: Geom) -> Base {
        Base {
            id: "e".into(),
            kind,
            geom,
            transform: Transform::IDENTITY,
            pivot: Rect::new(0.0, 0.0, 100.0, 50.0),
            parent_offset: (0.0, 0.0),
            plain: true,
            bounds: Rect::new(0.0, 0.0, 100.0, 50.0),
        }
    }

    /// A plain wheel pans (Ctrl+wheel zooms, as `Pinch`): turned toward the
    /// person it shows what is below, so the content moves up, on both
    /// backends whatever their sign; shift turns a vertical wheel sideways.
    #[test]
    fn a_wheel_pans_the_way_the_page_would_scroll() {
        // Toward the person: winit's delta is negative, the DOM's positive.
        let toward = if cfg!(feature = "native") { -40.0 } else { 40.0 };
        assert_eq!(wheel_pan(0.0, toward, false), (0.0, -40.0));
        assert_eq!(wheel_pan(0.0, toward, true), (-40.0, 0.0));
        // A sideways wheel (or the browser's shift+wheel) moves sideways.
        assert_eq!(wheel_pan(toward, 0.0, false), (-40.0, 0.0));
        assert_eq!(wheel_pan(toward, 0.0, true), (-40.0, 0.0));
    }

    #[test]
    fn shift_constrains_lines_to_45_degrees_and_shapes_to_squares() {
        let p = constrain(&Kind::Line, Point::new(0.0, 0.0), Point::new(100.0, 10.0), true);
        assert!(p.y.abs() < 1e-3 && (p.x - 100.5).abs() < 1.0, "{p:?}");
        let p = constrain(&Kind::Arrow, Point::new(0.0, 0.0), Point::new(100.0, 90.0), true);
        assert!((p.x - p.y).abs() < 1e-3, "{p:?}");
        let p = constrain(&Kind::Rect, Point::new(0.0, 0.0), Point::new(100.0, -40.0), true);
        assert_eq!(p, Point::new(100.0, -100.0));
        assert_eq!(constrain(&Kind::Rect, Point::new(0.0, 0.0), Point::new(100.0, -40.0), false), Point::new(100.0, -40.0));
    }

    #[test]
    fn resizing_a_rectangle_edits_its_geometry_and_a_stroke_its_transform() {
        let from = Rect::new(0.0, 0.0, 100.0, 50.0);
        let to = Rect::new(0.0, 0.0, 200.0, 100.0);
        let (_, geom, t) = resized(&base(Kind::Rect, Geom::Rect(from)), &from, &to).unwrap();
        assert_eq!(geom, Some(Geom::Rect(to)));
        assert!(t.is_none());
        let (_, geom, t) = resized(&base(Kind::Pen, Geom::Stroke), &from, &to).unwrap();
        assert!(geom.is_none());
        let t = t.unwrap();
        assert_eq!((t.sx, t.sy), (2.0, 2.0));
        // The pivot's center (50, 25) lands on the new box's (100, 50).
        assert_eq!((t.tx, t.ty), (50.0, 25.0));
    }

    #[test]
    fn a_handle_drag_with_shift_keeps_proportions() {
        let b = Rect::new(0.0, 0.0, 100.0, 50.0);
        let r = resized_bounds(Handle::SE, &b, Point::new(300.0, 60.0), true);
        assert_eq!(r, Rect::new(0.0, 0.0, 300.0, 150.0));
        let r = resized_bounds(Handle::E, &b, Point::new(300.0, 60.0), false);
        assert_eq!(r, Rect::new(0.0, 0.0, 300.0, 50.0));
    }

    #[test]
    fn rotating_turns_about_the_selection_center() {
        let b = base(Kind::Rect, Geom::Rect(Rect::new(0.0, 0.0, 100.0, 50.0)));
        // About its own center: only the rotation changes.
        let (_, _, t) = rotated(&b, Point::new(50.0, 25.0), 90.0).unwrap();
        let t = t.unwrap();
        assert_eq!(t.rot, 90.0);
        assert!(t.tx.abs() < 1e-3 && t.ty.abs() < 1e-3);
        // About a point to its left: its center goes round it.
        let (_, _, t) = rotated(&b, Point::new(0.0, 25.0), 180.0).unwrap();
        let t = t.unwrap();
        assert!((t.tx + 100.0).abs() < 1e-3 && t.ty.abs() < 1e-3, "{t:?}");
        assert_eq!(rotation_degrees(0.0, 0.3, true), 15.0);
    }

    #[test]
    fn moves_snap_the_selection_corner_to_the_grid() {
        let mut b = base(Kind::Rect, Geom::Rect(Rect::new(3.0, 7.0, 10.0, 10.0)));
        b.bounds = Rect::new(3.0, 7.0, 10.0, 10.0);
        let (dx, dy) = move_delta(&[b], Point::new(0.0, 0.0), Point::new(25.0, 9.0), Some(GRID), false);
        assert_eq!((3.0 + dx, 7.0 + dy), (20.0, 20.0));
    }

    #[test]
    fn attribution_names_the_author_and_the_last_change() {
        let mut board = pimble_board::Board::standalone();
        board = board.with_origin("t");
        let sam = Author::new("s", "sam");
        let joe = Author::new("j", "joe");
        let then = (chrono::Utc::now() - chrono::Duration::hours(2)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let later = (chrono::Utc::now() - chrono::Duration::minutes(5)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        board.create(Stamp::new(Some(&sam), &then)).unwrap();
        let (id, _) = board
            .add_element(Stamp::new(Some(&sam), &then), NewElement::new(Kind::Arrow, Geom::Segment { a: Point::new(0.0, 0.0), b: Point::new(9.0, 9.0) }))
            .unwrap();
        board.edit(Stamp::new(Some(&joe), &later), |t| t.set_transform(&id, &Transform::translate(5.0, 0.0))).into_result().unwrap();
        let snapshot = board.snapshot();
        let e = snapshot.get(&id).unwrap();
        assert_eq!(attribution(e), "Arrow, by sam, 2 hours ago (changed by joe, 5 minutes ago)");
    }
}
