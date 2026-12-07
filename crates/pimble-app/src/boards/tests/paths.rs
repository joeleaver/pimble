//! The pen, the pencil, direct selection, shapes, strokes' styles, outlines and feathering.

use super::*;
use super::editing::{element_count, rect_element};

pub(super) fn mouse_click(store: AppStore, (x, y): (f32, f32)) {
    use rinch::render_surface::SurfacePointer;
    tools::pointer_down(store, P[0], x, y, SurfaceMouseButton::Left, SurfacePointer::mouse(true));
    tools::pointer_up(store, P[0], x, y, SurfaceMouseButton::Left, SurfacePointer::mouse(false));
}

pub(super) fn mouse_drag(store: AppStore, from: (f32, f32), to: (f32, f32)) {
    use rinch::render_surface::SurfacePointer;
    tools::pointer_down(store, P[0], from.0, from.1, SurfaceMouseButton::Left, SurfacePointer::mouse(true));
    for i in 1..=4 {
        let k = i as f32 / 4.0;
        tools::pointer_move(store, P[0], from.0 + (to.0 - from.0) * k, from.1 + (to.1 - from.1) * k, SurfacePointer::mouse(true));
    }
    tools::pointer_up(store, P[0], to.0, to.1, SurfaceMouseButton::Left, SurfacePointer::mouse(false));
}

/// Board point `p` on pane 0's surface, physical pixels.
pub(super) fn on_screen(p: Point) -> (f32, f32) {
    with_session(P[0], |s| s.view.board_to_screen(p)).unwrap()
}

/// An element as a test reads it.
pub(super) struct Seen {
    pub(super) raw: pimble_board::RawElement,
    pub(super) layer: String,
}

pub(super) fn only_element() -> Seen {
    with_session(P[0], |s| {
        assert_eq!(s.snapshot().elements.len(), 1);
        let e = &s.snapshot().elements[0];
        Seen { raw: e.raw.clone(), layer: e.layer.clone() }
    })
    .unwrap()
}

pub(super) fn path_of(e: &Seen) -> pimble_board::PathGeom {
    match &e.raw.geom {
        Geom::Path(p) => p.clone(),
        other => panic!("not a path: {other:?}"),
    }
}

/// The Pen (docs/DRAWING_CONTRACT.md section 2): clicks place corners,
/// a press-drag a smooth anchor, a click on the first anchor closes the
/// path; the element is written from its second anchor on, and the
/// whole path is one undo step.
#[test]
fn the_pen_draws_a_closed_curve_in_one_undo_step() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    with_session(P[0], |s| s.view.resize(800, 600));
    store.board_tool.set(Tool::Pen);
    let a = on_screen(Point::new(0.0, 0.0));
    mouse_click(store, a);
    assert_eq!(element_count(P[0]), 0, "one anchor is not written");
    let b = on_screen(Point::new(200.0, 0.0));
    mouse_drag(store, b, (b.0 + 50.0, b.1 + 50.0));
    let e = only_element();
    assert_eq!(e.raw.kind, Kind::Path);
    let path = path_of(&e);
    assert_eq!(path.anchor_count(), 2);
    let curve = path.subpaths[0].anchors[1];
    assert!((curve.h_out.x - 50.0).abs() < 0.01 && (curve.h_out.y - 50.0).abs() < 0.01, "{curve:?}");
    assert_eq!(curve.mode, pimble_board::AnchorMode::Symmetric);
    // Hovering shows the segment to the pointer; it writes nothing.
    tools::pointer_move(store, P[0], 300.0, 400.0, rinch::render_surface::SurfacePointer::mouse(false));
    mouse_click(store, on_screen(Point::new(100.0, 150.0)));
    mouse_click(store, on_screen(Point::new(1.0, -1.0)));
    let e = only_element();
    let path = path_of(&e);
    assert_eq!(path.anchor_count(), 3);
    assert!(path.subpaths[0].closed, "a click on the first anchor closes it");
    assert!(!points::drawing(P[0]), "closing finishes the path");
    assert_eq!(with_session(P[0], |s| s.selected.clone()).unwrap(), vec![e.raw.id.clone()]);

    tools::undo(store, P[0], false);
    assert_eq!(element_count(P[0]), 0, "the whole path is one undo step");
    stop(store, P[0]);
}

/// Escape finishes an open Pen path as it is; a path of one anchor is
/// never written.
#[test]
fn escape_finishes_an_open_pen_path() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    with_session(P[0], |s| s.view.resize(800, 600));
    store.board_tool.set(Tool::Pen);
    let escape = rinch::render_surface::SurfaceKeyData { key: "Escape".into(), code: "Escape".into(), ctrl: false, shift: false, alt: false, meta: false };
    mouse_click(store, on_screen(Point::new(0.0, 0.0)));
    tools::on_event(store, P[0], SurfaceEvent::KeyDown(escape.clone()));
    assert!(!points::drawing(P[0]));
    assert_eq!(element_count(P[0]), 0);
    mouse_click(store, on_screen(Point::new(0.0, 0.0)));
    mouse_click(store, on_screen(Point::new(100.0, 0.0)));
    mouse_click(store, on_screen(Point::new(100.0, 100.0)));
    tools::on_event(store, P[0], SurfaceEvent::KeyDown(escape));
    let path = path_of(&only_element());
    assert_eq!(path.anchor_count(), 3);
    assert!(!path.subpaths[0].closed);
    assert!(!points::drawing(P[0]));
    stop(store, P[0]);
}

/// The Pencil streams a pen stroke while drawing (others watch it) and
/// leaves a path fitted to it on release; one released at once is
/// written as that path directly.
#[test]
fn the_pencil_streams_a_stroke_and_leaves_a_path() {
    use rinch::render_surface::SurfacePointer;
    let left = SurfaceMouseButton::Left;
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    with_session(P[0], |s| s.view.resize(800, 600));
    store.board_tool.set(Tool::Pencil);
    tools::pointer_down(store, P[0], 100.0, 100.0, left, SurfacePointer::mouse(true));
    for i in 1..=20 {
        let x = 100.0 + i as f32 * 10.0;
        let y = 100.0 + (i as f32 * 0.4).sin() * 40.0;
        tools::pointer_move(store, P[0], x, y, SurfacePointer::mouse(true));
        if i == 10 {
            std::thread::sleep(std::time::Duration::from_millis(APPEND_EVERY_MS as u64 + 20));
        }
    }
    assert_eq!(only_element().raw.kind, Kind::Pen, "streamed as a pen stroke");
    tools::pointer_up(store, P[0], 300.0, 100.0, left, SurfacePointer::mouse(false));
    let e = only_element();
    assert_eq!(e.raw.kind, Kind::Path, "a path once released");
    assert!(e.raw.points.is_empty());
    let n = path_of(&e).anchor_count();
    assert!(n >= 2 && n < 20, "fitted to a few anchors: {n}");

    // Released before anything streamed.
    mouse_drag(store, (100.0, 300.0), (300.0, 320.0));
    let kinds: Vec<Kind> = with_session(P[0], |s| s.snapshot().elements.iter().map(|e| e.raw.kind.clone()).collect()).unwrap();
    assert_eq!(kinds, vec![Kind::Path, Kind::Path]);
    stop(store, P[0]);
}

/// Direct select on a live rectangle: dragging a corner turns it into a
/// path in that same edit (one undo takes both back).
#[test]
fn direct_select_turns_a_shape_into_a_path_when_a_point_moves() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    with_session(P[0], |s| s.view.resize(800, 600));
    let id = local_edit(store, P[0], |t| t.add_element(NewElement::new(Kind::Rect, Geom::Rect(Rect::new(100.0, 100.0, 200.0, 100.0))))).unwrap();
    store.board_tool.set(Tool::DirectSelect);
    let corner = on_screen(Point::new(100.0, 100.0));
    mouse_drag(store, corner, (corner.0 + 40.0, corner.1));
    let e = only_element();
    assert_eq!(e.raw.id, id, "it keeps its id");
    assert_eq!(e.raw.kind, Kind::Path);
    let path = path_of(&e);
    assert_eq!(path.anchor_count(), 4);
    let anchors: Vec<Point> = path.subpaths[0].anchors.iter().map(|a| a.p).collect();
    assert!(anchors.iter().any(|p| (p.x - 140.0).abs() < 0.01 && (p.y - 100.0).abs() < 0.01), "{anchors:?}");
    assert!(anchors.iter().any(|p| (p.x - 300.0).abs() < 0.01 && (p.y - 200.0).abs() < 0.01), "the rest stay");
    assert!(points::anchors_selected(P[0]));

    // Delete removes the selected anchor.
    points::delete_anchors(store, P[0]);
    assert_eq!(path_of(&only_element()).anchor_count(), 3);
    tools::undo(store, P[0], false);
    assert_eq!(path_of(&only_element()).anchor_count(), 4);
    tools::undo(store, P[0], false);
    assert_eq!(only_element().raw.kind, Kind::Rect, "one undo takes the move and the conversion back");
    stop(store, P[0]);
}

/// Direct select: Shift keeps a dragged anchor at a multiple of 45°
/// from where it was, and with snapping on it lands on the grid.
#[test]
fn direct_select_constrains_and_snaps_points() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    with_session(P[0], |s| s.view.resize(800, 600));
    local_edit(store, P[0], |t| t.add_element(NewElement::new(Kind::Rect, Geom::Rect(Rect::new(100.0, 100.0, 200.0, 100.0)))));
    store.board_tool.set(Tool::DirectSelect);
    let corner = on_screen(Point::new(100.0, 100.0));
    with_session(P[0], |s| s.shift = true);
    mouse_drag(store, corner, (corner.0 + 50.0, corner.1 + 38.0));
    with_session(P[0], |s| s.shift = false);
    let moved = path_of(&only_element()).subpaths[0].anchors.iter().map(|a| a.p).find(|p| p.x > 101.0 && p.y > 101.0 && p.x < 200.0).unwrap();
    assert!(((moved.x - 100.0) - (moved.y - 100.0)).abs() < 0.01, "on the diagonal: {moved:?}");

    // Snapping: the pressed anchor lands on the grid.
    store.board_style.snap.set(true);
    let from = on_screen(moved);
    mouse_drag(store, from, (from.0 + 33.0, from.1 + 7.0));
    let anchors: Vec<Point> = path_of(&only_element()).subpaths[0].anchors.iter().map(|a| a.p).collect();
    let on_grid = |v: f32| ((v / GRID).round() * GRID - v).abs() < 0.01;
    assert!(anchors.iter().any(|p| on_grid(p.x) && on_grid(p.y) && p.x > 100.0 && p.x < 300.0 && p.y > 100.0), "{anchors:?}");
    stop(store, P[0]);
}

/// Direct select across elements: a marquee picks anchors of two
/// rectangles, a drag of one of them moves them all, and Delete takes
/// them from both in one undo step.
#[test]
fn direct_select_moves_anchors_of_several_elements() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    with_session(P[0], |s| s.view.resize(800, 600));
    let a = local_edit(store, P[0], |t| t.add_element(NewElement::new(Kind::Rect, Geom::Rect(Rect::new(100.0, 100.0, 100.0, 100.0))))).unwrap();
    let b = local_edit(store, P[0], |t| t.add_element(NewElement::new(Kind::Rect, Geom::Rect(Rect::new(300.0, 100.0, 100.0, 100.0))))).unwrap();
    store.board_tool.set(Tool::DirectSelect);
    mouse_drag(store, on_screen(Point::new(50.0, 50.0)), on_screen(Point::new(450.0, 150.0)));
    let (shown, others) = with_session(P[0], |s| {
        let pe = s.points.as_ref().unwrap();
        (pe.anchors.len(), pe.others.iter().map(|o| o.anchors.len()).collect::<Vec<_>>())
    })
    .unwrap();
    assert_eq!((shown, others), (2, vec![2]), "the top corners of both");
    let geom_of = |id: &str| with_session(P[0], |s| s.snapshot().get(id).unwrap().raw.geom.clone()).unwrap();
    let tops = |id: &str| match geom_of(id) {
        Geom::Path(p) => p.subpaths[0].anchors.iter().filter(|a| a.p.y < 99.0).count(),
        _ => 0,
    };
    let from = on_screen(Point::new(100.0, 100.0));
    mouse_drag(store, from, (from.0, from.1 - 30.0));
    assert_eq!((tops(&a), tops(&b)), (2, 2), "both rectangles' top corners moved up");

    points::delete_anchors(store, P[0]);
    let count = |id: &str| match geom_of(id) {
        Geom::Path(p) => p.anchor_count(),
        _ => 4,
    };
    assert_eq!((count(&a), count(&b)), (2, 2));
    tools::undo(store, P[0], false);
    assert_eq!((count(&a), count(&b)), (4, 4), "one undo puts the anchors back on both");
    tools::undo(store, P[0], false);
    assert!(matches!(geom_of(&a), Geom::Rect(_)) && matches!(geom_of(&b), Geom::Rect(_)), "one undo for the drag of both");
    stop(store, P[0]);
}

/// Shapes stay live: a star's points and a rectangle's radius change
/// from the context bar, each only on the kinds that have them.
#[test]
fn live_shapes_take_their_own_parameters() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    let star = local_edit(store, P[0], |t| t.add_element(NewElement::new(Kind::Star, Geom::Rect(Rect::new(0.0, 0.0, 100.0, 100.0))))).unwrap();
    let rect = local_edit(store, P[0], |t| t.add_element(rect_element(200.0))).unwrap();
    tools::select(store, P[0], vec![star.clone(), rect.clone()]);
    tools::apply_style(store, P[0], Style { points: Some(8), ..Style::default() });
    tools::apply_style(store, P[0], Style { radius: Some(12.0), ..Style::default() });
    let (star_e, rect_e) = with_session(P[0], |s| (s.snapshot().get(&star).unwrap().raw.clone(), s.snapshot().get(&rect).unwrap().raw.clone())).unwrap();
    assert_eq!(star_e.kind, Kind::Star);
    assert_eq!(star_e.style.points, Some(8));
    assert_eq!(star_e.style.radius, None, "a star has no corner radius");
    assert_eq!(rect_e.style.radius, Some(12.0));
    assert_eq!(rect_e.style.points, None);
    // A dash preset clears a custom pattern, which would still win.
    local_edit(store, P[0], |t| t.set_style(&rect, &Style { dash_pattern: Some(vec![6.0, 3.0]), ..Style::default() }));
    tools::apply_style(store, P[0], Style { dash: Some(Dash::Dashed), ..Style::default() });
    let pattern = with_session(P[0], |s| s.snapshot().get(&rect).unwrap().raw.style.dash_pattern.clone()).unwrap();
    assert_eq!(pattern, None);
    stop(store, P[0]);
}

/// The miter limit and a custom dash pattern: new paths take them, the
/// miter only while corners are mitered, and the selection is written.
#[test]
fn miter_limit_and_dash_pattern_reach_new_and_selected_elements() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    let st = store.board_style;
    st.miter.set(10.0);
    st.dash_text.set("6 3 1 3".into());
    let round = tools::new_style(store, &Kind::Path);
    assert_eq!(round.miter, None, "no miter limit without mitered corners");
    assert_eq!(round.dash_pattern, Some(vec![6.0, 3.0, 1.0, 3.0]));
    st.join.set(Some(pimble_board::Join::Miter));
    assert_eq!(tools::new_style(store, &Kind::Path).miter, Some(10.0));
    assert_eq!(tools::new_style(store, &Kind::Line).miter, None, "a line has no corners");
    st.dash_text.set("6 x".into());
    assert_eq!(tools::new_style(store, &Kind::Rect).dash_pattern, None, "an unreadable pattern is none");

    let rect = local_edit(store, P[0], |t| t.add_element(rect_element(0.0))).unwrap();
    tools::select(store, P[0], vec![rect.clone()]);
    tools::apply_style(store, P[0], Style { miter: Some(8.0), dash_pattern: Some(vec![4.0, 2.0]), ..Style::default() });
    let raw = with_session(P[0], |s| s.snapshot().get(&rect).unwrap().raw.style.clone()).unwrap();
    assert_eq!((raw.miter, raw.dash_pattern.clone()), (Some(8.0), Some(vec![4.0, 2.0])));
    // Selecting it shows them in the bar.
    tools::load_selection_style(store, P[0]);
    assert_eq!((st.miter.get(), st.dash_text.get()), (8.0, "4 2".to_string()));
    tools::clear_dash_pattern(store, P[0]);
    let raw = with_session(P[0], |s| s.snapshot().get(&rect).unwrap().raw.style.clone()).unwrap();
    assert_eq!(raw.dash_pattern, None);
    stop(store, P[0]);
}

/// Outline Stroke from the selection's "more" menu: the line becomes a
/// filled path, selected, in one undo step; a text is refused with a
/// sentence and nothing changes.
#[test]
fn outline_stroke_turns_the_selection_into_filled_outlines() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    let line = local_edit(store, P[0], |t| {
        t.add_element(NewElement::new(Kind::Line, Geom::Segment { a: Point::new(0.0, 0.0), b: Point::new(100.0, 0.0) }).with_style(Style {
            width: Some(6.0),
            arrow_heads: Some(ArrowHeads::None),
            ..Style::default()
        }))
    })
    .unwrap();
    tools::select(store, P[0], vec![line.clone()]);
    tools::outline_stroke(store, P[0]);
    let e = only_element();
    assert_eq!(e.raw.kind, Kind::Path);
    assert!(e.raw.style.fill.is_some());
    assert_eq!(with_session(P[0], |s| s.selected.clone()).unwrap(), vec![line.clone()]);
    tools::undo(store, P[0], false);
    assert_eq!(only_element().raw.kind, Kind::Line, "one undo");
    stop(store, P[0]);
}

/// Soft edges (docs/DRAWING_WAVE6_CONTRACT.md section 3): the
/// context bar's feather on a filled selection (not a line), the
/// selection's feather shown, one undo step; the layers panel's blur and
/// feather on the picked layer, its row reading them.
#[test]
fn feather_a_shape_and_blur_a_layer() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    let (shape, line) = local_edit(store, P[0], |t| {
        let shape = t.add_element(NewElement::new(Kind::Ellipse, Geom::Rect(Rect::new(0.0, 0.0, 200.0, 100.0))).with_style(Style { fill: Some(Color::rgb(40, 140, 60)), ..Style::default() }))?;
        let line = t.add_element(NewElement::new(Kind::Line, Geom::Segment { a: Point::new(0.0, 200.0), b: Point::new(100.0, 200.0) }))?;
        Ok((shape, line))
    })
    .unwrap();
    let feather_of = |id: &str| with_session(P[0], |s| s.snapshot().get(id).map(|e| (e.raw.style.feather, e.soft))).flatten().unwrap();
    tools::select(store, P[0], vec![shape.clone(), line.clone()]);
    tools::apply_feather(store, P[0], 40.0, false);
    assert_eq!(feather_of(&shape), (Some(40.0), 60.0));
    assert_eq!(feather_of(&line), (None, 0.0), "a line takes no feather");
    // Selected again, the bar shows it.
    tools::select(store, P[0], vec![]);
    untracked(|| store.board_style.feather.set(0.0));
    tools::select(store, P[0], vec![shape.clone()]);
    assert_eq!(untracked(|| store.board_style.feather.get()), 40.0);
    tools::apply_feather(store, P[0], 0.0, false);
    assert_eq!(feather_of(&shape).0, None, "0 takes it off");
    tools::undo(store, P[0], false);
    assert_eq!(feather_of(&shape).0, Some(40.0), "one undo puts it back");
    assert_eq!(untracked(|| store.board_style.feather.get()), 40.0, "and the bar shows it");
    // The layers panel: blur and feather on the layer, read by its row.
    let layer = with_session(P[0], |s| s.snapshot().get(&shape).unwrap().layer.clone()).unwrap();
    layers::layer_edit(store, P[0], |t| t.set_layer_blur(&layer, 25.0));
    layers::layer_edit(store, P[0], |t| t.set_layer_feather(&layer, 10.0));
    let row = with_session(P[0], |s| layers::rows_of(s.snapshot()).into_iter().find(|r| r.id == layer)).flatten().unwrap();
    assert_eq!((row.blur, row.feather), (25.0, 10.0));
    assert_eq!(feather_of(&shape).1, 60.0 + 37.5 + 15.0, "the layer's reach adds to the element's");
    tools::undo(store, P[0], false);
    let row = with_session(P[0], |s| layers::rows_of(s.snapshot()).into_iter().find(|r| r.id == layer)).flatten().unwrap();
    assert_eq!((row.blur, row.feather), (25.0, 0.0), "each is its own undo step");
    stop(store, P[0]);
}
