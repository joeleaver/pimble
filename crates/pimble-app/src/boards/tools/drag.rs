//! The pointer moving and released: what each gesture writes as it goes and
//! when it ends.

use super::*;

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

pub(super) fn pointer_moved(store: AppStore, pane: PaneId, px: f32, py: f32) {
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

pub(super) fn pointer_released(store: AppStore, pane: PaneId, px: f32, py: f32) {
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
pub(super) fn write_elements(store: AppStore, pane: PaneId, writes: &[(String, Option<Geom>, Option<Transform>)]) {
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
