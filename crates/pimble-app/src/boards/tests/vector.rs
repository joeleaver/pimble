//! Measuring, text on a path, symbols, vector layers, combining, gradients, flipping and SVG in.

use super::*;
use super::editing::{element_count, rect_element};
use super::paths::{mouse_click, mouse_drag, on_screen, only_element};
use super::pointers::broadcasts;

pub(super) fn feet() -> pimble_board::Scale {
    pimble_board::measure::parse_scale("1 in = 10 ft", pimble_board::Unit::Ft).unwrap()
}

pub(super) fn press_key(store: AppStore, k: &str) {
    let key = rinch::render_surface::SurfaceKeyData { key: k.into(), code: String::new(), ctrl: false, shift: false, alt: false, meta: false };
    tools::on_event(store, P[0], SurfaceEvent::KeyDown(key));
}

/// The Measure tool (docs/MEASURE_CONTRACT.md section 5): with no scale
/// it opens the Scale panel and draws nothing; with one it drags out a
/// dimension, labeled in the canvas's units, its ends snapping to an
/// element's corners. Setting the scale is one undo step.
#[test]
fn the_measure_tool_needs_a_scale_and_draws_dimensions() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    with_session(P[0], |s| s.view.resize(800, 600));
    let mu = store.pane(P[0]).board_ui.measure;
    store.board_tool.set(Tool::Measure);
    mouse_drag(store, on_screen(Point::new(10.0, 10.0)), on_screen(Point::new(200.0, 10.0)));
    assert_eq!(texts(P[0]), 0, "nothing without a scale");
    assert!(untracked(|| mu.open.get()), "the Scale panel opened");
    measure::close_scale(store, P[0]);

    assert!(measure::set_scale(store, P[0], Some(&feet())));
    assert_eq!(untracked(|| mu.scale.get()), Some(feet()));
    // A box to snap to: its corner at (96, 48).
    local_edit(store, P[0], |t| t.add_element(NewElement::new(Kind::Rect, Geom::Rect(Rect::new(0.0, 0.0, 96.0, 48.0)))));
    mouse_drag(store, on_screen(Point::new(1.0, 49.0)), on_screen(Point::new(95.0, 47.5)));
    let dim = with_session(P[0], |s| {
        let e = s.snapshot().elements.iter().find(|e| e.raw.kind == Kind::Dimension).expect("a dimension");
        (e.raw.geom.clone(), e.marks.as_ref().map(|m| m.texts.clone()))
    })
    .unwrap();
    assert_eq!(dim.0, Geom::Segment { a: Point::new(0.0, 48.0), b: Point::new(96.0, 48.0) }, "both ends snapped to the corners");
    assert_eq!(dim.1, Some(vec!["10′".to_string()]));
    // The selection's group measures it.
    let sel = untracked(|| mu.selection.get()).expect("measures");
    assert_eq!(sel.length.as_deref(), Some("10′"));
    assert!(sel.length_editable);
    measure::set_size(store, P[0], measure::Size::Length, "12' 6\"");
    let geom = with_session(P[0], |s| s.snapshot().elements.iter().find(|e| e.raw.kind == Kind::Dimension).unwrap().raw.geom.clone()).unwrap();
    assert_eq!(geom, Geom::Segment { a: Point::new(0.0, 48.0), b: Point::new(120.0, 48.0) }, "typed from its start");

    // Undo takes the scale back in one step (after the edits since).
    tools::undo(store, P[0], false);
    tools::undo(store, P[0], false);
    tools::undo(store, P[0], false);
    assert_eq!(with_session(P[0], |s| s.snapshot().scale.clone()).unwrap(), Some(feet()));
    tools::undo(store, P[0], false);
    assert_eq!(with_session(P[0], |s| s.snapshot().scale.clone()).unwrap(), None);
    stop(store, P[0]);
}

/// Typed sizes (docs/MEASURE_CONTRACT.md section 4): digits straight
/// after drawing a line give its length along the drawn direction, and
/// `w x h` sizes a box from where it was started.
#[test]
fn a_size_typed_after_drawing_sets_it() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    with_session(P[0], |s| s.view.resize(800, 600));
    measure::set_scale(store, P[0], Some(&feet()));
    store.board_tool.set(Tool::Line);
    mouse_drag(store, on_screen(Point::new(10.0, 10.0)), on_screen(Point::new(60.0, 10.0)));
    for k in ["1", "0", "'", "Enter"] {
        press_key(store, k);
    }
    let Geom::Segment { a, b } = only_element().raw.geom else { panic!("a line") };
    assert!((a.x - 10.0).abs() < 0.01 && (b.x - 106.0).abs() < 0.01 && (b.y - a.y).abs() < 0.01, "{a:?} {b:?}: ten feet east");
    // A box: 5' x 2' from its start corner.
    store.board_tool.set(Tool::Rect);
    mouse_drag(store, on_screen(Point::new(300.0, 300.0)), on_screen(Point::new(340.0, 330.0)));
    for k in ["5", "'", " ", "x", " ", "2", "'", "Enter"] {
        press_key(store, k);
    }
    let r = with_session(P[0], |s| match &s.snapshot().elements.iter().find(|e| e.raw.kind == Kind::Rect).unwrap().raw.geom {
        Geom::Rect(r) => *r,
        _ => panic!(),
    })
    .unwrap();
    assert!((r.x - 300.0).abs() < 0.01 && (r.w - 48.0).abs() < 0.01 && (r.h - 19.2).abs() < 0.01, "{r:?}");
    // Escape leaves the drawn size.
    mouse_drag(store, on_screen(Point::new(500.0, 100.0)), on_screen(Point::new(540.0, 140.0)));
    press_key(store, "7");
    press_key(store, "Escape");
    let n = with_session(P[0], |s| s.snapshot().elements.iter().filter(|e| matches!(&e.raw.geom, Geom::Rect(r) if (r.w - 40.0).abs() < 0.01)).count()).unwrap();
    assert_eq!(n, 1);
    stop(store, P[0]);
}

/// The Scale panel: calibrating by drawing gives a line whose length it
/// reads; "Show dimensions" and "Show area" write their keys on the
/// selection; with a scale the grid is in its units.
#[test]
fn calibration_labels_and_the_grid_in_units() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    with_session(P[0], |s| s.view.resize(800, 600));
    let mu = store.pane(P[0]).board_ui.measure;
    measure::open_scale(store, P[0]);
    mu.way.set(measure::Way::Calibrate);
    measure::way_changed(store, P[0]);
    mouse_drag(store, on_screen(Point::new(0.0, 0.0)), on_screen(Point::new(120.0, 0.0)));
    assert_eq!(texts(P[0]), 0, "a calibration line is not an element");
    let length = untracked(|| mu.cal_length.get()).expect("the line's length");
    assert!((length - 120.0).abs() < 0.5, "{length}");
    let scale = measure::candidate(measure::Way::Calibrate, 0, "", "5 ft", false, None, Some(length), pimble_board::Unit::Ft, None).unwrap();
    assert!((scale.per_unit - 24.0).abs() < 0.1);
    measure::close_scale(store, P[0]);
    assert!(with_session(P[0], |s| s.calibration.is_none()).unwrap());

    measure::set_scale(store, P[0], Some(&scale));
    let id = local_edit(store, P[0], |t| t.add_element(NewElement::new(Kind::Rect, Geom::Rect(Rect::new(0.0, 0.0, 240.0, 96.0))))).unwrap();
    tools::select(store, P[0], vec![id.clone()]);
    measure::toggle_labels(store, P[0], false);
    measure::toggle_labels(store, P[0], true);
    let texts = with_session(P[0], |s| s.snapshot().get(&id).unwrap().marks.as_ref().map(|m| m.texts.clone())).unwrap();
    assert_eq!(texts, Some(vec!["10′".to_string(), "4′".to_string(), "40 sq ft".to_string()]));
    let sel = untracked(|| mu.selection.get()).unwrap();
    assert!(sel.dims && sel.area_on);
    measure::toggle_labels(store, P[0], false);
    assert!(with_session(P[0], |s| s.snapshot().get(&id).unwrap().raw.style.dims.is_none()).unwrap(), "off clears the key");

    // The grid: 24 units a foot at 100%, 1 ft lines (24 px).
    let spacing = with_session(P[0], |s| grid_spacing(s)).unwrap();
    let zoom = with_session(P[0], |s| s.view.zoom()).unwrap();
    assert!(spacing * zoom >= 16.0 && spacing * zoom <= 60.0 * 2.6, "{spacing} at {zoom}");
    assert_eq!(spacing, pimble_board::measure::grid_step(&scale, zoom));
    stop(store, P[0]);
}

/// Map lettering (docs/DRAWING_WAVE6_CONTRACT.md section 4): Put Text
/// on Path with a text and a line selected, the text options writing
/// font, halo and spacing, the place along the path, duplicating both
/// together, and Release from Path.
#[test]
fn put_text_on_path_and_letter_it() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    let (line, label) = local_edit(store, P[0], |t| {
        let line = t.add_element(NewElement::new(Kind::Line, Geom::Segment { a: Point::new(0.0, 200.0), b: Point::new(400.0, 200.0) }))?;
        let label = t.add_element(NewElement::new(Kind::Text, Geom::Rect(Rect::new(0.0, 0.0, 0.0, 0.0))).with_text("Mill Road"))?;
        Ok((line, label))
    })
    .unwrap();
    let snap = || with_session(P[0], |s| s.snapshot().get(&label).map(|e| (e.raw.style.clone(), e.along.is_some(), e.bounds))).flatten().unwrap();
    // One selected is not enough.
    tools::select(store, P[0], vec![label.clone()]);
    tools::put_text_on_path(store, P[0]);
    assert!(!snap().1);
    tools::select(store, P[0], vec![line.clone(), label.clone()]);
    tools::put_text_on_path(store, P[0]);
    let (style, placed, bounds) = snap();
    assert_eq!(style.along.as_deref(), Some(line.as_str()));
    assert!(placed && bounds.bottom() < 202.0 && bounds.y > 150.0, "{bounds:?}");
    assert_eq!(with_session(P[0], |s| s.selected.clone()).unwrap(), vec![label.clone()], "the text stays selected");
    assert!(untracked(|| store.board_style.on_path.get()));
    // The text options.
    tools::apply_style(store, P[0], Style { font: Some(pimble_board::FontFamily::Serif), bold: Some(true), tracking: Some(0.25), along_side: Some(pimble_board::AlongSide::Below), ..Style::default() });
    tools::apply_halo(store, P[0], 0.12, "#ffffff");
    let (style, ..) = snap();
    assert_eq!((style.font, style.bold, style.tracking), (Some(pimble_board::FontFamily::Serif), Some(true), Some(0.25)));
    assert_eq!(style.along_side, Some(pimble_board::AlongSide::Below));
    assert!((style.halo_width.unwrap() - 0.12 * 24.0).abs() < 1e-4 && style.halo_color == Some(Color::WHITE));
    tools::apply_halo(store, P[0], 0.0, "#ffffff");
    assert_eq!(snap().0.halo_width, None);
    // Duplicated with its line, the copy follows the copied line.
    tools::select(store, P[0], vec![line.clone(), label.clone()]);
    tools::duplicate(store, P[0]);
    let copies = with_session(P[0], |s| s.selected.clone()).unwrap();
    let (copy_line, copy_label) = (copies[0].clone(), copies[1].clone());
    let along = with_session(P[0], |s| s.snapshot().get(&copy_label).and_then(|e| e.raw.style.along.clone())).flatten();
    assert_eq!(along, Some(copy_line));
    // Release from Path.
    tools::select(store, P[0], vec![label.clone()]);
    tools::release_from_path(store, P[0]);
    let (style, placed, _) = snap();
    assert!(!placed && style.along.is_none() && style.along_side.is_none());
    assert_eq!(style.font, Some(pimble_board::FontFamily::Serif), "the lettering stays");
    tools::undo(store, P[0], false);
    assert!(snap().1, "one undo puts it back on");
    stop(store, P[0]);
}

/// Symbols and scatter (docs/DRAWING_WAVE6_CONTRACT.md section 2): Make
/// Symbol replacing the selection with one placement, the Stamp placing
/// it along a drag into one scatter (one undo step, its appends sent
/// together), a second drag with the scatter selected appending to it,
/// Edit Symbol showing the symbol alone and a recolor reaching every
/// placement, Done going back, Scatter in Shape filling a rectangle.
#[test]
fn make_a_symbol_stamp_it_edit_it_and_fill_a_shape() {
    use rinch::render_surface::SurfacePointer;
    let left = SurfaceMouseButton::Left;
    let (store, commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    with_session(P[0], |s| {
        s.view.resize(800, 600);
        s.view.set_camera(Point::new(400.0, 300.0), 1.0);
    });
    let fill = |c: Color| Style { fill: Some(c), stroke: Some(c), width: Some(0.0), ..Style::default() };
    let (crown, trunk) = local_edit(store, P[0], |t| {
        let trunk = t.add_element(NewElement::new(Kind::Rect, Geom::Rect(Rect::new(98.0, 100.0, 4.0, 10.0))).with_style(fill(Color::rgb(110, 70, 30))))?;
        let crown = t.add_element(NewElement::new(Kind::Ellipse, Geom::Rect(Rect::new(90.0, 85.0, 20.0, 20.0))).with_style(fill(Color::rgb(30, 140, 40))))?;
        Ok((crown, trunk))
    })
    .unwrap();
    // Nothing to stamp yet: said, nothing written.
    store.board_tool.set(Tool::Stamp);
    tools::pointer_down(store, P[0], 300.0, 300.0, left, SurfacePointer::mouse(true));
    tools::pointer_up(store, P[0], 300.0, 300.0, left, SurfacePointer::mouse(false));
    assert_eq!(texts(P[0]), 2);
    // Make Symbol.
    tools::select(store, P[0], vec![crown.clone(), trunk.clone()]);
    stamp::make_symbol(store, P[0]);
    let (instance, symbol) = with_session(P[0], |s| {
        let snap = s.snapshot();
        assert_eq!(snap.elements.len(), 1);
        (snap.elements[0].raw.id.clone(), snap.symbols[0].id.clone())
    })
    .unwrap();
    assert_eq!(with_session(P[0], |s| s.selected.clone()).unwrap(), vec![instance.clone()]);
    assert_eq!(untracked(|| store.board_style.stamp.symbol.get()), Some(symbol.clone()));
    assert_eq!(untracked(|| store.pane(P[0]).board_ui.symbols.get()).len(), 1, "the picker lists it");
    // The Stamp: a drag of 300 pixels at a spacing of one symbol size
    // (28 units) places about eleven, into a new scatter.
    tools::select(store, P[0], vec![]);
    let _ = broadcasts(&commands);
    tools::pointer_down(store, P[0], 200.0, 400.0, left, SurfacePointer::mouse(true));
    for i in 1..=30 {
        tools::pointer_move(store, P[0], 200.0 + i as f32 * 10.0, 400.0, SurfacePointer::mouse(true));
    }
    tools::pointer_up(store, P[0], 500.0, 400.0, left, SurfacePointer::mouse(false));
    let scatters = || with_session(P[0], |s| s.snapshot().elements.iter().filter_map(|e| e.raw.scatter.clone().map(|sc| (e.raw.id.clone(), sc.placements.len()))).collect::<Vec<_>>()).unwrap();
    let all = scatters();
    assert_eq!(all.len(), 2);
    let row = all.iter().find(|(id, _)| *id != instance).unwrap().clone();
    assert!((9..=14).contains(&row.1), "{} placements", row.1);
    assert!(broadcasts(&commands) <= 6, "sent together, not one per move");
    assert_eq!(with_session(P[0], |s| s.selected.clone()).unwrap(), vec![row.0.clone()], "the scatter is selected");
    // With it selected, another drag appends to it.
    tools::pointer_down(store, P[0], 200.0, 500.0, left, SurfacePointer::mouse(true));
    tools::pointer_move(store, P[0], 350.0, 500.0, SurfacePointer::mouse(true));
    tools::pointer_up(store, P[0], 350.0, 500.0, left, SurfacePointer::mouse(false));
    let grown = scatters().into_iter().find(|(id, _)| *id == row.0).unwrap().1;
    assert!(grown > row.1 + 3, "{grown}");
    assert_eq!(scatters().len(), 2);
    // One undo takes back the second drag only.
    tools::undo(store, P[0], false);
    assert_eq!(scatters().into_iter().find(|(id, _)| *id == row.0).unwrap().1, row.1);
    // Edit Symbol: the symbol alone, with its two elements.
    tools::select(store, P[0], vec![row.0.clone()]);
    stamp::edit_symbol(store, P[0]);
    assert!(untracked(|| store.pane(P[0]).board_ui.editing_symbol.get()).is_some());
    let (members, layers) = with_session(P[0], |s| (s.snapshot().elements.iter().map(|e| e.raw.id.clone()).collect::<Vec<_>>(), s.snapshot().layers.len())).unwrap();
    assert_eq!((members.len(), layers), (2, 1));
    let crown_copy = with_session(P[0], |s| s.snapshot().elements.iter().find(|e| e.raw.kind == Kind::Ellipse).map(|e| e.raw.id.clone())).flatten().unwrap();
    tools::select(store, P[0], vec![crown_copy]);
    tools::apply_style(store, P[0], Style { fill: Some(Color::rgb(200, 120, 0)), ..Style::default() });
    stamp::done(store, P[0]);
    assert!(untracked(|| store.pane(P[0]).board_ui.editing_symbol.get()).is_none());
    let orange = with_session(P[0], |s| s.snapshot().symbol(&symbol).unwrap().elements.iter().any(|e| e.raw.style.fill == Some(Color::rgb(200, 120, 0)))).unwrap();
    assert!(orange, "the symbol changed, so every placement did");
    assert_eq!(texts(P[0]), 2, "back on the canvas");
    // Scatter in Shape: one rectangle filled.
    let rect = local_edit(store, P[0], |t| t.add_element(NewElement::new(Kind::Rect, Geom::Rect(Rect::new(0.0, 600.0, 400.0, 200.0))))).unwrap();
    tools::select(store, P[0], vec![rect.clone()]);
    stamp::scatter_in_shape(store, P[0]);
    let filled = with_session(P[0], |s| {
        let id = s.selected.first()?.clone();
        let e = s.snapshot().get(&id)?;
        Some(e.raw.scatter.as_ref()?.placements.iter().all(|p| p.x >= 0.0 && p.x <= 400.0 && p.y >= 600.0 && p.y <= 800.0) as usize * e.raw.scatter.as_ref()?.placements.len())
    })
    .flatten()
    .unwrap();
    assert!(filled > 20, "{filled} placements, all inside");
    stop(store, P[0]);
}

/// Tools pick their layer (docs/DRAWING_CONTRACT.md section 1): with no
/// vector layer to draw in, the Pen makes "Vector 1" and draws there.
#[test]
fn the_pen_makes_a_vector_layer_when_there_is_none() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    with_session(P[0], |s| s.view.resize(800, 600));
    let vector = with_session(P[0], |s| s.snapshot().layers[0].id.clone()).unwrap();
    local_edit(store, P[0], |t| {
        t.add_layer_in("Paint 1", pimble_board::LayerKind::Paint, None, Placement::Top)?;
        t.delete_layer(&vector)
    })
    .unwrap();
    store.board_tool.set(Tool::Pen);
    mouse_click(store, on_screen(Point::new(0.0, 0.0)));
    mouse_click(store, on_screen(Point::new(100.0, 0.0)));
    let e = only_element();
    let (name, vector) = with_session(P[0], |s| {
        let l = s.snapshot().layer(&e.layer).unwrap();
        (l.name.clone(), l.kind.is_vector())
    })
    .unwrap();
    assert_eq!(name, "Vector 1");
    assert!(vector);
    stop(store, P[0]);
}

pub(super) fn ellipse_element(x: f32) -> NewElement {
    NewElement::new(Kind::Ellipse, Geom::Rect(Rect::new(x, 0.0, 100.0, 100.0)))
}

/// Combining (docs/DRAWING_CONTRACT.md section 2): two overlapping
/// circles become one path, selected; a text refuses with the board's
/// sentence and nothing changes.
#[test]
fn combining_selects_the_result_and_says_a_refusal() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    let a = local_edit(store, P[0], |t| t.add_element(ellipse_element(0.0))).unwrap();
    let b = local_edit(store, P[0], |t| t.add_element(ellipse_element(50.0))).unwrap();
    tools::select(store, P[0], vec![a.clone(), b.clone()]);
    tools::combine(store, P[0], pimble_board::CombineOp::Union);
    let e = only_element();
    assert_eq!(e.raw.kind, Kind::Path);
    assert_eq!(with_session(P[0], |s| s.selected.clone()).unwrap(), vec![e.raw.id.clone()]);
    // One undo brings both circles back.
    tools::undo(store, P[0], false);
    assert_eq!(element_count(P[0]), 2);

    let text = local_edit(store, P[0], |t| t.add_element(NewElement::new(Kind::Text, Geom::Rect(Rect::new(0.0, 200.0, 80.0, 30.0))).with_text("Hi"))).unwrap();
    tools::select(store, P[0], vec![a.clone(), text.clone()]);
    tools::combine(store, P[0], pimble_board::CombineOp::Subtract);
    assert_eq!(element_count(P[0]), 3, "nothing written");
    assert!(untracked(|| store.notice.get()).contains("combine"), "{}", untracked(|| store.notice.get()));
    stop(store, P[0]);
}

/// The color well writes paints: a gradient picked replaces the solid
/// fill, a solid color picked after it takes the gradient away (never
/// the solid key alone), and new shapes take the well's gradient.
#[test]
fn the_well_writes_gradients_and_solid_colors_replace_them() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    let rect = local_edit(store, P[0], |t| t.add_element(rect_element(0.0))).unwrap();
    tools::select(store, P[0], vec![rect.clone()]);
    let st = store.board_style;
    st.front.set(rail::Well::Fill);
    gradient::switch_to(store, P[0], Some(pimble_board::GradientKind::Linear));
    let fill = |id: &str| with_session(P[0], |s| s.snapshot().get(id).unwrap().style.fill_gradient.clone()).unwrap();
    let g = fill(&rect).expect("a gradient fill");
    assert_eq!(g.kind, pimble_board::GradientKind::Linear);
    // A stop added, and the radial switch keeps the stops.
    gradient::press_bar(store, P[0], 0.5);
    assert_eq!(untracked(|| st.stop.get()), 1);
    assert_eq!(fill(&rect).unwrap().stops.len(), 3);
    gradient::switch_to(store, P[0], Some(pimble_board::GradientKind::Radial));
    let radial = fill(&rect).unwrap();
    assert_eq!((radial.kind, radial.stops.len()), (pimble_board::GradientKind::Radial, 3));
    // The picked stop takes a picked color.
    assert!(gradient::color_picked(store, P[0], "#00ff00"));
    assert_eq!(fill(&rect).unwrap().stops[1].color, Color::rgb(0, 255, 0));
    // New shapes take the well's gradient.
    let style = tools::new_style(store, &Kind::Rect);
    assert_eq!(style.fill_gradient.map(|g| g.kind), Some(pimble_board::GradientKind::Radial));
    // A solid color replaces it.
    rail::set_color(store, P[0], rail::Well::Fill, Some("#123456"));
    assert_eq!(fill(&rect), None);
    let solid = with_session(P[0], |s| s.snapshot().get(&rect).unwrap().style.fill).unwrap();
    assert_eq!(solid, Color::parse("#123456"));
    assert_eq!(untracked(|| st.fill_gradient.get()), None);
    stop(store, P[0]);
}

/// The gradient's end handle shows while the well's picker is open and
/// drags with the Select tool, as one undo step.
#[test]
fn a_gradient_handle_drags_on_the_canvas() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    with_session(P[0], |s| s.view.resize(800, 600));
    let rect = local_edit(store, P[0], |t| {
        let id = t.add_element(NewElement::new(Kind::Rect, Geom::Rect(Rect::new(0.0, 0.0, 200.0, 100.0))))?;
        t.set_fill_paint(&id, &pimble_board::Paint::Gradient(pimble_board::Gradient::default_linear(Color::rgb(255, 0, 0))))?;
        Ok(id)
    })
    .unwrap();
    tools::select(store, P[0], vec![rect.clone()]);
    let st = store.board_style;
    st.front.set(rail::Well::Fill);
    store.pane(P[0]).board_ui.popup.set(Popup::Well);
    store.board_tool.set(Tool::Select);
    // The end handle sits at the box's right middle; dragged to its
    // bottom right.
    mouse_drag(store, on_screen(Point::new(200.0, 50.0)), on_screen(Point::new(200.0, 100.0)));
    let (g, bounds) = with_session(P[0], |s| {
        let e = s.snapshot().get(&rect).unwrap();
        (e.style.fill_gradient.clone().unwrap(), e.bounds)
    })
    .unwrap();
    assert!((g.to.x - 1.0).abs() < 0.03 && (g.to.y - 1.0).abs() < 0.03, "{:?}", g.to);
    assert_eq!(g.from, Point::new(0.0, 0.5));
    assert!(bounds.x < 1.0, "the rectangle did not move: {bounds:?}");
    tools::undo(store, P[0], false);
    let back = with_session(P[0], |s| s.snapshot().get(&rect).unwrap().style.fill_gradient.clone().unwrap()).unwrap();
    assert_eq!(back.to, Point::new(1.0, 0.5), "one undo step");
    stop(store, P[0]);
}

/// Flipping a selection mirrors it through its transform.
#[test]
fn flipping_mirrors_the_selection() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    let star = local_edit(store, P[0], |t| t.add_element(NewElement::new(Kind::Star, Geom::Rect(Rect::new(0.0, 0.0, 100.0, 100.0))))).unwrap();
    tools::select(store, P[0], vec![star.clone()]);
    tools::flip(store, P[0], pimble_board::FlipAxis::Vertical);
    let t = with_session(P[0], |s| s.snapshot().get(&star).unwrap().raw.transform).unwrap();
    assert!(t.sy < 0.0 || t.sx < 0.0 || t.rot.abs() > 1.0, "{t:?}");
    tools::flip(store, P[0], pimble_board::FlipAxis::Vertical);
    let t = with_session(P[0], |s| s.snapshot().get(&star).unwrap().raw.transform).unwrap();
    assert!(t.tx.abs() < 1e-3 && t.ty.abs() < 1e-3 && t.rot.abs() < 1e-3 && (t.sx - 1.0).abs() < 1e-4 && (t.sy - 1.0).abs() < 1e-4, "flipped twice: {t:?}");
    assert_eq!(tools::flip_key("H"), Some(pimble_board::FlipAxis::Horizontal));
    assert_eq!(tools::flip_key("v"), Some(pimble_board::FlipAxis::Vertical));
    assert_eq!(tools::flip_key("x"), None);
    stop(store, P[0]);
}

/// SVG in: pasted markup lands centered in the view, its group as a
/// group, selected, in a new "Vector 1" when the board has no vector
/// layer, in one undo step; what was left out is said.
#[test]
fn svg_markup_is_drawn_in() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    with_session(P[0], |s| s.view.resize(800, 600));
    let vector = with_session(P[0], |s| s.snapshot().layers[0].id.clone()).unwrap();
    local_edit(store, P[0], |t| {
        t.add_layer_in("Paint 1", pimble_board::LayerKind::Paint, None, Placement::Top)?;
        t.delete_layer(&vector)
    })
    .unwrap();
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">
            <defs><linearGradient id="g"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient>
            <mask id="m"><rect width="10" height="10" fill="white"/></mask></defs>
            <g transform="translate(10 10)"><rect width="40" height="40" fill="url(#g)"/><circle cx="60" cy="60" r="20" fill="green"/></g>
            <path d="M0 90 L100 90" stroke="black" mask="url(#m)"/>
        </svg>"##;
    assert!(svg_import::is_svg_markup(svg));
    svg_import::import_text(store, P[0], svg, None);
    let (count, selected, layer, center) = with_session(P[0], |s| {
        let snap = s.snapshot();
        let top: Vec<_> = s.selected.clone();
        let layer = snap.layer(&snap.get(&top[0]).unwrap().layer).unwrap().name.clone();
        (snap.elements.len(), top, layer, s.selection_bounds().unwrap().center())
    })
    .unwrap();
    assert_eq!(count, 4, "a group of two and a path");
    assert_eq!(selected.len(), 2, "the group and the path");
    assert_eq!(layer, "Vector 1");
    let view = with_session(P[0], |s| s.view.center()).unwrap();
    assert!((center.x - view.x).abs() < 15.0 && (center.y - view.y).abs() < 15.0, "{center:?} {view:?}");
    assert!(untracked(|| store.notice.get()).contains("skipped: masks"), "{}", untracked(|| store.notice.get()));
    assert_eq!(untracked(|| store.board_tool.get()), Tool::Select);
    tools::undo(store, P[0], false);
    assert_eq!(element_count(P[0]), 0, "one undo step");
    stop(store, P[0]);
}
