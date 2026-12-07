//! Paint layers (wave 5): fill, smudge, blur, paint selections, flattening and merging.

use super::*;
use super::paths::{mouse_click, mouse_drag, on_screen};
use super::pointers::strokes;

// ── Wave 5 (docs/DRAWING_CONTRACT.md, "Built in wave 5 (UI)") ──────────
use pimble_board::PaintBody;

/// The paint operations on pane 0's board: their kinds, in drawing order.
pub(super) fn op_kinds() -> Vec<String> {
    with_session(P[0], |s| s.snapshot().paint.iter().map(|op| op.raw.body.kind().to_string()).collect()).unwrap()
}

/// A closed ring of brush strokes around board point `c`.
pub(super) fn paint_ring(store: AppStore, c: Point, r: f32) {
    use rinch::render_surface::SurfacePointer;
    let at = |i: usize| {
        let a = i as f32 / 48.0 * std::f32::consts::TAU;
        on_screen(Point::new(c.x + r * a.cos(), c.y + r * a.sin()))
    };
    let (x, y) = at(0);
    tools::pointer_down(store, P[0], x, y, SurfaceMouseButton::Left, SurfacePointer::mouse(true));
    for i in 1..=50 {
        let (x, y) = at(i);
        tools::pointer_move(store, P[0], x, y, SurfacePointer::mouse(true));
    }
    let (x, y) = at(50);
    tools::pointer_up(store, P[0], x, y, SurfaceMouseButton::Left, SurfacePointer::mouse(false));
}

pub(super) fn color_at(p: Point) -> Color {
    with_session(P[0], |s| {
        let (pictures, _) = pictures_of(s.snapshot());
        pimble_board::sample_color(s.snapshot(), &pictures, p, None)
    })
    .unwrap()
}

/// The Fill (G) pours the well's front square inside a painted ring, in
/// the brush's layer, clipped to what is seen with the layer's painting,
/// at the context bar's tolerance; one undo step.
#[test]
fn the_fill_pours_inside_a_ring_in_one_undo_step() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    let st = store.board_style;
    st.stroke.set("#101010".to_string());
    store.board_tool.set(Tool::Brush);
    let c = Point::new(0.0, 0.0);
    paint_ring(store, c, 80.0);
    assert_eq!(op_kinds(), vec!["stroke"]);
    let layer = untracked(|| store.pane(P[0]).board_ui.layer.get()).unwrap();

    st.stroke.set("#20a040".to_string());
    st.tolerance.set(0.3);
    store.board_tool.set(Tool::Fill);
    mouse_click(store, on_screen(c));
    assert_eq!(op_kinds(), vec!["stroke", "fill"]);
    let fill = with_session(P[0], |s| match &s.snapshot().paint[1].raw.body {
        PaintBody::Fill(f) => (s.snapshot().paint[1].raw.layer.clone(), f.clone()),
        _ => unreachable!(),
    })
    .unwrap();
    assert_eq!(fill.0, layer, "into the brush's layer");
    assert_eq!(fill.1.color.to_hex(), "#20a040");
    assert!((fill.1.tolerance - 0.3).abs() < 1e-6 && fill.1.contiguous);
    assert!(fill.1.clip.contains(c) && fill.1.clip.contains(Point::new(80.0, 0.0)), "the ring's painting is in the clip: {:?}", fill.1.clip);
    let inside = color_at(Point::new(10.0, 10.0));
    assert!(inside.g > 140 && inside.r < 60 && inside.a > 250, "filled inside: {inside:?}");
    let outside = color_at(Point::new(120.0, 0.0));
    assert!(outside.g < 100 || outside.a < 10, "not outside the ring: {outside:?}");

    // Everywhere: a second fill is not contiguous.
    st.contiguous.set(false);
    mouse_click(store, on_screen(Point::new(120.0, 0.0)));
    let everywhere = with_session(P[0], |s| match &s.snapshot().paint.last().unwrap().raw.body {
        PaintBody::Fill(f) => f.contiguous,
        _ => true,
    })
    .unwrap();
    assert!(!everywhere);

    tools::undo(store, P[0], false);
    tools::undo(store, P[0], false);
    assert_eq!(op_kinds(), vec!["stroke"], "each fill is one undo step");
    stop(store, P[0]);
}

/// A fill with no paint layer makes "Paint 1" with it, and one undo
/// takes both back.
#[test]
fn a_fill_makes_its_paint_layer_in_the_same_undo_step() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    let layers_before = with_session(P[0], |s| s.snapshot().layers.len()).unwrap();
    store.board_tool.set(Tool::Fill);
    mouse_click(store, on_screen(Point::new(0.0, 0.0)));
    assert_eq!(op_kinds(), vec!["fill"]);
    assert_eq!(with_session(P[0], |s| s.snapshot().layers.len()).unwrap(), layers_before + 1);
    tools::undo(store, P[0], false);
    assert!(op_kinds().is_empty());
    assert_eq!(with_session(P[0], |s| s.snapshot().layers.len()).unwrap(), layers_before);
    stop(store, P[0]);
}

/// Smudge (R) and Blur (Shift+R) stream on the paint under them as a
/// stroke does, with their own size and the strength; nowhere painted
/// they say so and write nothing.
#[test]
fn smudge_and_blur_work_the_paint_under_them() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    store.board_tool.set(Tool::Brush);
    mouse_drag(store, on_screen(Point::new(-100.0, 0.0)), on_screen(Point::new(100.0, 0.0)));
    store.pane(P[0]).board_ui.layer.set(None);

    let key = |k: &str, shift: bool| rinch::render_surface::SurfaceKeyData { key: k.into(), code: String::new(), ctrl: false, shift, alt: false, meta: false };
    tools::on_event(store, P[0], SurfaceEvent::KeyDown(key("r", false)));
    assert_eq!(untracked(|| store.board_tool.get()), Tool::Smudge);
    store.board_style.strength.set(0.75);
    paint::step_size(store, P[0], true);
    let size = untracked(|| store.board_style.retouch_size.get());
    assert!(size > paint::RETOUCH_SIZE, "] makes Smudge larger");
    mouse_drag(store, on_screen(Point::new(0.0, -20.0)), on_screen(Point::new(0.0, 40.0)));
    tools::on_event(store, P[0], SurfaceEvent::KeyDown(key("R", true)));
    assert_eq!(untracked(|| store.board_tool.get()), Tool::Blur);
    mouse_drag(store, on_screen(Point::new(-50.0, 0.0)), on_screen(Point::new(50.0, 0.0)));
    let retouches: Vec<(pimble_board::Retouch, f32, f32, usize, String)> = with_session(P[0], |s| {
        s.snapshot()
            .paint
            .iter()
            .filter_map(|op| match &op.raw.body {
                PaintBody::Retouch(r) => Some((r.effect, r.strength, r.settings.size, r.points.len(), op.raw.layer.clone())),
                _ => None,
            })
            .collect()
    })
    .unwrap();
    assert_eq!(retouches.len(), 2);
    assert_eq!(retouches[0].0, pimble_board::Retouch::Smudge);
    assert_eq!(retouches[1].0, pimble_board::Retouch::Blur);
    assert!((retouches[0].1 - 0.75).abs() < 1e-6);
    assert_eq!(retouches[0].2, size);
    assert!(retouches[0].3 >= 5, "streamed: {}", retouches[0].3);
    let stroke_layer = strokes()[0].0.clone();
    assert!(retouches.iter().all(|r| r.4 == stroke_layer), "on the layer painted there");

    // Away from the painting, the layer with painting still takes it.
    mouse_drag(store, on_screen(Point::new(0.0, 500.0)), on_screen(Point::new(50.0, 500.0)));
    assert_eq!(op_kinds().len(), 4);
    tools::undo(store, P[0], false);

    // One undo step each.
    tools::undo(store, P[0], false);
    tools::undo(store, P[0], false);
    assert_eq!(op_kinds(), vec!["stroke"]);
    stop(store, P[0]);
}

pub(super) fn moves() -> Vec<pimble_board::MoveOp> {
    with_session(P[0], |s| {
        s.snapshot()
            .paint
            .iter()
            .filter_map(|op| match &op.raw.body {
                PaintBody::Move(m) => Some(m.clone()),
                _ => None,
            })
            .collect()
    })
    .unwrap()
}

pub(super) fn key_event(store: AppStore, k: &str) {
    let key = rinch::render_surface::SurfaceKeyData { key: k.into(), code: String::new(), ctrl: false, shift: false, alt: false, meta: false };
    tools::on_event(store, P[0], SurfaceEvent::KeyDown(key));
}

/// Rectangle select (M) over paint: a drag inside moves the pixels (a
/// move written on the first drag, changed while dragging), a handle
/// scales them; Enter keeps them and the whole lift and place is one
/// undo step. Escape takes a selection back; a lasso (L) and Delete
/// clear the pixels.
#[test]
fn paint_selections_move_scale_and_clear_pixels() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    store.board_tool.set(Tool::Brush);
    mouse_drag(store, on_screen(Point::new(-100.0, 0.0)), on_screen(Point::new(100.0, 0.0)));

    key_event(store, "m");
    assert_eq!(untracked(|| store.board_tool.get()), Tool::SelectRect);
    mouse_drag(store, on_screen(Point::new(-50.0, -30.0)), on_screen(Point::new(50.0, 30.0)));
    let sel = with_session(P[0], |s| s.paint_sel.clone()).unwrap().expect("a selection");
    assert_eq!(sel.selection.bounds().map(|b| (b.w.round(), b.h.round())), Some((100.0, 60.0)));
    assert!(moves().is_empty(), "nothing written until it is dragged");
    assert!(untracked(|| store.pane(P[0]).board_ui.handles.get()).is_some(), "the handles show");
    assert!(with_session(P[0], |s| paint_select::overlay(s).is_some_and(|o| o.dashed.len() == 1)).unwrap(), "the ants march");

    // Dragged inside: moved 40 down, twice (one move operation).
    mouse_drag(store, on_screen(Point::new(0.0, 0.0)), on_screen(Point::new(0.0, 20.0)));
    mouse_drag(store, on_screen(Point::new(0.0, 20.0)), on_screen(Point::new(0.0, 40.0)));
    let all = moves();
    assert_eq!(all.len(), 1);
    let t = all[0].transform.unwrap();
    assert!((t.f - 40.0).abs() < 0.01 && t.e.abs() < 0.01, "{t:?}");
    // The bottom right handle: twice as wide and tall.
    let b = with_session(P[0], |s| s.paint_sel.as_ref().unwrap().box_now().unwrap()).unwrap();
    mouse_drag(store, on_screen(Point::new(b.right(), b.bottom())), on_screen(Point::new(b.x + b.w * 2.0, b.y + b.h * 2.0)));
    let t = moves()[0].transform.unwrap();
    assert!((t.a - 2.0).abs() < 0.01 && (t.d - 2.0).abs() < 0.01, "{t:?}");
    key_event(store, "Enter");
    assert!(with_session(P[0], |s| s.paint_sel.is_none()).unwrap());
    assert_eq!(moves().len(), 1, "kept");
    tools::undo(store, P[0], false);
    assert!(moves().is_empty(), "the whole lift and place is one undo step");
    assert_eq!(op_kinds(), vec!["stroke"]);

    // Escape after a drag: the move goes.
    mouse_drag(store, on_screen(Point::new(-50.0, -30.0)), on_screen(Point::new(50.0, 30.0)));
    mouse_drag(store, on_screen(Point::new(0.0, 0.0)), on_screen(Point::new(30.0, 0.0)));
    assert_eq!(moves().len(), 1);
    key_event(store, "Escape");
    assert!(moves().is_empty() && with_session(P[0], |s| s.paint_sel.is_none()).unwrap());

    // A lasso, and Delete: a move that puts nothing down.
    key_event(store, "l");
    assert_eq!(untracked(|| store.board_tool.get()), Tool::SelectLasso);
    {
        use rinch::render_surface::SurfacePointer;
        let pts = [(-40.0, -20.0), (40.0, -20.0), (40.0, 20.0), (-40.0, 20.0)];
        let (x, y) = on_screen(Point::new(pts[0].0, pts[0].1));
        tools::pointer_down(store, P[0], x, y, SurfaceMouseButton::Left, SurfacePointer::mouse(true));
        for &(bx, by) in &pts[1..] {
            let (x, y) = on_screen(Point::new(bx, by));
            tools::pointer_move(store, P[0], x, y, SurfacePointer::mouse(true));
        }
        tools::pointer_up(store, P[0], x - 0.1, y, SurfaceMouseButton::Left, SurfacePointer::mouse(false));
    }
    assert!(matches!(with_session(P[0], |s| s.paint_sel.clone()).unwrap().map(|s| s.selection), Some(pimble_board::Selection::Lasso(_))));
    key_event(store, "Delete");
    let all = moves();
    assert_eq!(all.len(), 1);
    assert!(all[0].transform.is_none(), "cleared");
    let gone = color_at(Point::new(0.0, 0.0));
    assert!(gone.a < 10, "the pixels inside are gone: {gone:?}");
    let kept = color_at(Point::new(80.0, 0.0));
    assert!(kept.a > 200, "the ones outside stay: {kept:?}");
    tools::undo(store, P[0], false);
    assert!(moves().is_empty());

    // Another tool keeps a selection's pixels where they are.
    key_event(store, "m");
    mouse_drag(store, on_screen(Point::new(-50.0, -30.0)), on_screen(Point::new(50.0, 30.0)));
    mouse_drag(store, on_screen(Point::new(0.0, 0.0)), on_screen(Point::new(10.0, 0.0)));
    store.board_tool.set(Tool::Brush);
    points::tool_changed(store, P[0]);
    assert!(with_session(P[0], |s| s.paint_sel.is_none()).unwrap());
    assert_eq!(moves().len(), 1);

    stop(store, P[0]);

    // A board with no painting: a sentence, and no selection.
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    store.board_tool.set(Tool::SelectRect);
    mouse_drag(store, on_screen(Point::new(0.0, 400.0)), on_screen(Point::new(50.0, 450.0)));
    assert!(with_session(P[0], |s| s.paint_sel.is_none()).unwrap());
    stop(store, P[0]);
}

/// The next `PutBlob` of a flattened layer, answered as stored at its
/// own size.
pub(super) fn answer_raster(store: AppStore, commands: &crossbeam_channel::Receiver<BackendCommand>) -> (u32, u32) {
    let (request_id, bytes) = commands
        .try_iter()
        .find_map(|c| match c {
            BackendCommand::PutBlob { request_id, bytes, .. } => Some((request_id, bytes)),
            _ => None,
        })
        .expect("the picture is stored");
    assert!(request_id >= 1 << 41, "a raster's request: {request_id}");
    let size = Picture::decode(&bytes).map(|p| (p.width(), p.height())).unwrap();
    let url = BlobUrl::parse(&format!("pimble-blob:00000000-0000-0000-0000-000000000001/{}a", "c".repeat(25))).unwrap();
    assert!(stored(store, request_id, &Ok(StoredBlob { url, size: Some(size), notice: None })));
    size
}

/// Flatten Layer: drawn, stored, laid down as one `pixels` operation
/// that looks the same, in one undo step; the panel says so meanwhile.
/// Merge Down of a vector layer onto a paint layer goes the same way.
#[test]
fn flatten_and_merge_down_go_through_the_blob_flow() {
    let (store, commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    store.board_style.stroke.set("#c02020".to_string());
    store.board_tool.set(Tool::Brush);
    mouse_drag(store, on_screen(Point::new(-100.0, 0.0)), on_screen(Point::new(100.0, 0.0)));
    mouse_drag(store, on_screen(Point::new(0.0, -60.0)), on_screen(Point::new(0.0, 60.0)));
    assert_eq!(op_kinds(), vec!["stroke", "stroke"]);
    let layer = untracked(|| store.pane(P[0]).board_ui.layer.get()).unwrap();
    let before = color_at(Point::new(50.0, 0.0));
    let _ = commands.try_iter().count();

    layers::rasterize_layer(store, P[0], pimble_board::RasterJob::Flatten(layer.clone()));
    assert_eq!(untracked(|| store.pane(P[0]).board_ui.rasterizing.get()), Some("Flattening..."));
    assert_eq!(op_kinds(), vec!["stroke", "stroke"], "nothing changes until the picture is stored");
    answer_raster(store, &commands);
    assert_eq!(untracked(|| store.pane(P[0]).board_ui.rasterizing.get()), None);
    assert_eq!(op_kinds(), vec!["pixels"]);
    let after = color_at(Point::new(50.0, 0.0));
    assert!(before.r.abs_diff(after.r) <= 4 && before.a.abs_diff(after.a) <= 4, "looks the same: {before:?} {after:?}");
    tools::undo(store, P[0], false);
    assert_eq!(op_kinds(), vec!["stroke", "stroke"], "one undo step");

    // A vector layer above the paint layer, merged down onto it.
    let rect = local_edit(store, P[0], |t| {
        let vector = t.add_layer("Shapes", Placement::Above(layer.clone()))?;
        t.add_element(NewElement::new(Kind::Rect, Geom::Rect(Rect::new(150.0, -20.0, 40.0, 40.0))).with_style(Style { fill: Color::parse("#2040c0"), stroke: Color::parse("#2040c0"), ..Style::default() }).in_layer(vector.clone()))?;
        Ok(vector)
    })
    .unwrap();
    let rows = untracked(|| store.pane(P[0]).board_ui.layers.get());
    let row = rows.iter().find(|r| r.id == rect).unwrap().clone();
    layers::merge(store, P[0], &row);
    answer_raster(store, &commands);
    let layers_now: Vec<String> = with_session(P[0], |s| s.snapshot().layers.iter().map(|l| l.id.clone()).collect()).unwrap();
    assert!(!layers_now.contains(&rect), "the vector layer went");
    assert_eq!(op_kinds(), vec!["stroke", "stroke", "pixels"]);
    let blue = color_at(Point::new(170.0, 0.0));
    assert!(blue.b > 150 && blue.r < 80, "the rectangle is pixels now: {blue:?}");
    assert_eq!(untracked(|| store.pane(P[0]).board_ui.layer.get()), Some(layer.clone()), "the layer it went into is picked");
    stop(store, P[0]);
}

/// A paint layer wider than one tile (docs/DRAWING_CONTRACT.md "Large
/// canvases"): Flatten stores a picture per tile and lays them all down
/// in one edit once the last is stored (one undo step); nothing changes
/// before, and a tile that fails to store writes nothing.
#[test]
fn a_wide_layer_flattens_in_tiles_in_one_edit() {
    let (store, commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    let layer = local_edit(store, P[0], |t| {
        let paint = t.paint_layer_for(None)?;
        let points: Vec<pimble_board::BrushPoint> = (0..120).map(|i| [-1500.0 + i as f32 * 25.0, 0.0, 1.0, 0.0]).collect();
        t.add_stroke(pimble_board::NewStroke::new(&paint, &pimble_board::brush::ROUND, Color::rgb(200, 30, 30)).with_size(10.0).with_points(points))?;
        Ok(paint)
    })
    .unwrap();
    let _ = commands.try_iter().count();
    let blobs = |commands: &crossbeam_channel::Receiver<BackendCommand>| -> Vec<u64> {
        commands.try_iter().filter_map(|c| match c {
            BackendCommand::PutBlob { request_id, .. } => Some(request_id),
            _ => None,
        }).collect()
    };
    let url = |i: u64| {
        let blob = pimble_core::BlobId::from_bytes([i as u8 + 1; 16]);
        BlobUrl::parse(&format!("pimble-blob:00000000-0000-0000-0000-000000000001/{blob}")).unwrap()
    };
    // A tile that fails: nothing written, the panel free again.
    layers::rasterize_layer(store, P[0], pimble_board::RasterJob::Flatten(layer.clone()));
    let ids = blobs(&commands);
    assert!(ids.len() >= 3, "a picture per tile: {}", ids.len());
    assert!(stored(store, ids[0], &Ok(StoredBlob { url: url(0), size: None, notice: None })));
    assert!(stored(store, ids[1], &Err("The disk is full.".into())));
    assert_eq!(untracked(|| store.pane(P[0]).board_ui.rasterizing.get()), None);
    assert!(!stored(store, ids[2], &Ok(StoredBlob { url: url(2), size: None, notice: None })), "the job is gone");
    assert_eq!(op_kinds(), vec!["stroke"]);
    // Every tile stored: one edit, one undo.
    layers::rasterize_layer(store, P[0], pimble_board::RasterJob::Flatten(layer.clone()));
    let ids = blobs(&commands);
    for (k, id) in ids.iter().enumerate() {
        assert_eq!(op_kinds(), vec!["stroke"], "nothing changes until the last picture is stored");
        assert!(stored(store, *id, &Ok(StoredBlob { url: url(k as u64), size: None, notice: None })));
    }
    assert_eq!(op_kinds(), vec!["pixels"; ids.len()]);
    tools::undo(store, P[0], false);
    assert_eq!(op_kinds(), vec!["stroke"], "one undo step");
    stop(store, P[0]);
}
