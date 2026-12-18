//! The layer new elements go on, and the style of new elements and of the
//! selection: colors, paints, halos, feathers, text on a path, flips, rules.

use super::*;

// ── Style ───────────────────────────────────────────────────────────────────

/// The layer new elements go into (docs/DRAWING_CONTRACT.md section 1,
/// "Tools pick their layer"): the one picked in the layers panel when it is a
/// vector layer, else the nearest vector layer above it that takes
/// elements, else the topmost; with no vector layer at all, a new "Vector 1"
/// made above the picked layer. `None` (with a sentence) when that layer is
/// locked, or every vector layer is.
pub(in crate::boards) fn target_layer(store: AppStore, pane: PaneId) -> Option<String> {
    match find_target_layer(store, pane) {
        Ok(layer) => Some(layer),
        Err(NotEdited::Closed) => None,
        Err(e) => {
            crate::events::show_notice(store, e.to_string());
            None
        }
    }
}

/// [`target_layer`] that says nothing itself: the caller says why not.
pub(in crate::boards) fn find_target_layer(store: AppStore, pane: PaneId) -> Result<String, NotEdited> {
    let chosen = untracked(|| store.pane(pane).board_ui.layer.get());
    enum Found {
        Layer(String),
        Make(Option<String>, String),
        Refused(pimble_board::BoardError),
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
            Err(e) => Found::Refused(e),
        }
    });
    match found {
        Some(Found::Layer(id)) => Ok(id),
        Some(Found::Make(above, name)) => {
            let placement = above.map(Placement::Above).unwrap_or(Placement::Top);
            let made = try_local_edit(store, pane, |t| t.add_layer(&name, placement))?;
            store.pane(pane).board_ui.layer.set(Some(made.clone()));
            Ok(made)
        }
        Some(Found::Refused(e)) => Err(NotEdited::Refused(e)),
        None => Err(NotEdited::Closed),
    }
}

/// "Vector 1", or the first such name the board does not have yet.
fn new_layer_name(snapshot: &BoardSnapshot) -> String {
    (1..).map(|n| format!("Vector {n}")).find(|name| !snapshot.layers.iter().any(|l| &l.name == name)).unwrap_or_default()
}

pub(super) fn with_layer(element: NewElement, layer: &str) -> NewElement {
    element.in_layer(layer.to_string())
}

/// The style a new element of `kind` takes from the context bar.
pub(in crate::boards) fn new_style(store: AppStore, kind: &Kind) -> Style {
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
pub(in crate::boards) fn load_selection_style(store: AppStore, pane: PaneId) {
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
pub(in crate::boards) fn apply_style(store: AppStore, pane: PaneId, style: Style) {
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
pub(in crate::boards) fn clear_dash_pattern(store: AppStore, pane: PaneId) {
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
pub(in crate::boards) fn apply_paint(store: AppStore, pane: PaneId, well: Well, paint: &Paint) {
    new_undo_step(pane);
    apply_paint_quietly(store, pane, well, paint);
}

/// [`apply_paint`] joining the undo step under way (a stop dragged).
pub(in crate::boards) fn apply_paint_quietly(store: AppStore, pane: PaneId, well: Well, paint: &Paint) {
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
pub(in crate::boards) fn combine(store: AppStore, pane: PaneId, op: CombineOp) {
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
pub(in crate::boards) fn outline_stroke(store: AppStore, pane: PaneId) {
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
pub(in crate::boards) fn apply_halo(store: AppStore, pane: PaneId, fraction: f32, color: &str) {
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
pub(in crate::boards) fn apply_feather(store: AppStore, pane: PaneId, radius: f32, joined: bool) {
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
pub(in crate::boards) fn put_text_on_path(store: AppStore, pane: PaneId) {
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
pub(in crate::boards) fn release_from_path(store: AppStore, pane: PaneId) {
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
pub(in crate::boards) fn flip(store: AppStore, pane: PaneId, axis: FlipAxis) {
    let ids = with_session(pane, |s| s.selected.clone()).unwrap_or_default();
    if ids.is_empty() {
        return;
    }
    new_undo_step(pane);
    local_edit_said(store, pane, |t| t.flip(&ids, axis));
}

/// The selected paths fill by `rule` (holes: nonzero or even-odd).
pub(in crate::boards) fn set_rule(store: AppStore, pane: PaneId, rule: pimble_board::PathRule) {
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
