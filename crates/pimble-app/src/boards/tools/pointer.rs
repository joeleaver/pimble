//! The pointer's events reaching a board: which keys it keeps, wheels and
//! pinches, and the pointers going down, moving, up and away.

use super::*;

// ── Events ──────────────────────────────────────────────────────────────────

/// Which keys a focused board keeps from the rest of the app.
pub(in crate::boards) fn claims_key(pane: PaneId, key: &SurfaceKeyData) -> bool {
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
pub(super) fn wheel_pan(delta_x: f32, delta_y: f32, shift: bool) -> (f32, f32) {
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
pub(in crate::boards) fn pointer_off(store: AppStore, pane: PaneId) {
    let was = with_session(pane, |s| std::mem::replace(&mut s.over, false)).unwrap_or(false);
    if !was {
        return;
    }
    points::refresh_overlay(store, pane);
    present(pane);
    crate::presence::moved(store, pane);
    store.pane(pane).board_ui.tip.set_if_changed(None);
}

pub(in crate::boards) fn on_event(store: AppStore, pane: PaneId, event: SurfaceEvent) {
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
pub(in crate::boards) fn zoom_about(store: AppStore, pane: PaneId, px: f32, py: f32, factor: f32) {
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
pub(in crate::boards) fn pointer_down(store: AppStore, pane: PaneId, px: f32, py: f32, button: SurfaceMouseButton, pointer: SurfacePointer) {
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
pub(in crate::boards) fn pointer_move(store: AppStore, pane: PaneId, px: f32, py: f32, pointer: SurfacePointer) {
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
pub(in crate::boards) fn pointer_up(store: AppStore, pane: PaneId, px: f32, py: f32, button: SurfaceMouseButton, pointer: SurfacePointer) {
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
pub(in crate::boards) fn pointer_cancel(store: AppStore, pane: PaneId, pointer: SurfacePointer) {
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
pub(in crate::boards) fn cancel_gesture(store: AppStore, pane: PaneId) {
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
