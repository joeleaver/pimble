//! A press on a board: what each tool starts there, hit testing, handles,
//! a double-click, and the eraser.

use super::*;

// ── Pressing ────────────────────────────────────────────────────────────────

pub(super) fn begin_pan(pane: PaneId, px: f32, py: f32) {
    with_session(pane, |s| s.gesture = Gesture::Pan { last: (px, py) });
}

pub(super) fn press(store: AppStore, pane: PaneId, tool: Tool, px: f32, py: f32) {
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
pub(in crate::boards) fn hit_at<'a>(s: &'a Session, p: Point) -> Option<&'a pimble_board::Element> {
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
pub(super) fn select_target(snapshot: &BoardSnapshot, e: &pimble_board::Element) -> String {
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
pub(in crate::boards) fn handle_of_box((x, y, w, h): (f32, f32, f32, f32), px: f32, py: f32, scale: f32) -> Option<Handle> {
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
pub(super) fn double_click(store: AppStore, pane: PaneId, px: f32, py: f32) -> bool {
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


// ── The eraser ──────────────────────────────────────────────────────────────

/// The eraser removes whole elements (contract section 3: "there are no
/// pixels"), never locked ones.
pub(super) fn erase_at(store: AppStore, pane: PaneId, p: Point) {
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
