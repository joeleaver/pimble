//! Pointers, pressure, the brush, the color pick and the highlighter.

use super::*;
use super::paths::{mouse_click, mouse_drag, on_screen};

pub(super) fn pen(id: u64, pressure: f32) -> rinch::render_surface::SurfacePointer {
    rinch::render_surface::SurfacePointer { id, kind: rinch::render_surface::SurfacePointerKind::Pen, pressure, primary: true }
}

pub(super) fn finger(id: u64) -> rinch::render_surface::SurfacePointer {
    rinch::render_surface::SurfacePointer { id, kind: rinch::render_surface::SurfacePointerKind::Touch, pressure: 0.5, primary: id == 10 }
}

pub(super) fn broadcasts(commands: &crossbeam_channel::Receiver<BackendCommand>) -> usize {
    commands.try_iter().filter(|c| matches!(c, BackendCommand::BroadcastChanges { .. })).count()
}

/// The paint operations on pane 0's board, in drawing order.
pub(super) fn strokes() -> Vec<(String, std::sync::Arc<pimble_board::StrokeOp>)> {
    with_session(P[0], |s| {
        s.snapshot()
            .paint
            .iter()
            .filter_map(|op| match &op.raw.body {
                pimble_board::PaintBody::Stroke(st) => Some((op.raw.layer.clone(), st.clone())),
                _ => None,
            })
            .collect()
    })
    .unwrap()
}

/// Pointer events (rinch's `set_pointer_events`) on a paint tool: a
/// pen's pressure is stored with each point, a mouse paints at full
/// pressure; a cancelled stroke and a finger that turns out to be the
/// first of a pinch leave nothing; the pen's eraser end erases whatever
/// the tool; one gesture at a time. The highlighter paints into a
/// multiply "Highlights" layer.
#[test]
fn pointers_paint_with_their_pressure_and_cancelled_strokes_leave_nothing() {
    use rinch::render_surface::{SurfacePointer, SurfacePointerKind};
    let left = SurfaceMouseButton::Left;
    let (store, commands) = store_with_commands();
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    start(store, P[0], store_id, node_id, &whiteboard_bytes());
    store.board_tool.set(Tool::Highlighter);
    let _ = broadcasts(&commands);

    // A pen pressed harder as it goes.
    tools::pointer_down(store, P[0], 0.0, 0.0, left, pen(7, 0.2));
    for i in 1..=10 {
        tools::pointer_move(store, P[0], i as f32 * 8.0, 0.0, pen(7, 0.2 + i as f32 * 0.07));
    }
    // A second pointer's press meanwhile starts nothing.
    tools::pointer_down(store, P[0], 50.0, 50.0, left, SurfacePointer::mouse(true));
    tools::pointer_up(store, P[0], 50.0, 50.0, left, SurfacePointer::mouse(false));
    tools::pointer_up(store, P[0], 80.0, 0.0, left, pen(7, 0.0));
    let all = strokes();
    assert_eq!(all.len(), 1);
    let pressures: Vec<f32> = all[0].1.points.iter().map(|p| p[2]).collect();
    assert!(pressures.first().unwrap() < &0.35 && pressures.last().unwrap() > &0.8, "{pressures:?}");
    assert_eq!(all[0].1.preset, "highlighter");
    // Into "Highlights" (no picture here: the bottom layer, a
    // translucent normal layer, since multiply on bare canvas smears on
    // a dark theme).
    let layer = with_session(P[0], |s| s.snapshot().layer(&all[0].0).cloned()).flatten().unwrap();
    assert_eq!(layer.name, pimble_board::doc::HIGHLIGHTS_LAYER_NAME);
    assert_eq!(layer.blend, pimble_board::Blend::Normal);
    assert!((layer.opacity - pimble_board::BARE_HIGHLIGHTS_OPACITY).abs() < 1e-6);
    assert_eq!(layer.kind, pimble_board::LayerKind::Paint);
    // Begun on the press, the appends sent together about every 100 ms
    // (here, mostly on release), never one per point.
    let sent = broadcasts(&commands);
    assert!((2..=6).contains(&sent), "{sent}");

    // A mouse paints at full pressure, whatever it reports.
    let mut mouse = SurfacePointer::mouse(true);
    mouse.pressure = 0.5;
    tools::pointer_down(store, P[0], 0.0, 40.0, left, mouse);
    tools::pointer_move(store, P[0], 30.0, 40.0, mouse);
    tools::pointer_up(store, P[0], 30.0, 40.0, left, SurfacePointer::mouse(false));
    let all = strokes();
    assert_eq!(all.len(), 2);
    assert!(all[1].1.points.iter().all(|p| p[2] == 1.0), "{:?}", all[1].1.points);
    assert_eq!(all[1].0, all[0].0, "the same Highlights layer, reused");

    // A stroke the platform cancels is gone.
    tools::pointer_down(store, P[0], 0.0, 80.0, left, pen(7, 0.5));
    tools::pointer_move(store, P[0], 40.0, 80.0, pen(7, 0.6));
    tools::pointer_cancel(store, P[0], pen(7, 0.0));
    assert_eq!(strokes().len(), 2);
    assert!(with_session(P[0], |s| matches!(s.gesture, Gesture::Idle) && s.driver.is_none() && s.outbox.is_empty()).unwrap());

    // One finger starts a stroke; a second makes it a pinch: the stroke
    // goes, and moving the fingers pans.
    tools::pointer_down(store, P[0], 0.0, 120.0, left, finger(10));
    tools::pointer_move(store, P[0], 10.0, 120.0, finger(10));
    tools::pointer_down(store, P[0], 100.0, 120.0, left, finger(11));
    assert!(with_session(P[0], |s| matches!(s.gesture, Gesture::Pinch)).unwrap());
    let before = with_session(P[0], |s| s.view.screen_to_board(0.0, 0.0)).unwrap();
    tools::pointer_move(store, P[0], 30.0, 140.0, finger(10));
    tools::pointer_move(store, P[0], 120.0, 140.0, finger(11));
    let after = with_session(P[0], |s| s.view.screen_to_board(0.0, 0.0)).unwrap();
    let zoom = with_session(P[0], |s| s.view.zoom()).unwrap();
    assert!(((before.x - after.x) * zoom - 20.0).abs() < 1e-3 && ((before.y - after.y) * zoom - 20.0).abs() < 1e-3, "{before:?} {after:?}");
    tools::pointer_up(store, P[0], 30.0, 140.0, left, finger(10));
    tools::pointer_move(store, P[0], 200.0, 200.0, finger(11));
    tools::pointer_up(store, P[0], 200.0, 200.0, left, finger(11));
    assert_eq!(strokes().len(), 2);
    assert!(with_session(P[0], |s| matches!(s.gesture, Gesture::Idle) && s.touches.is_empty()).unwrap());

    // The pen's eraser end erases with the highlighter still chosen:
    // nothing picked and no element there, so the paint layer under it,
    // with an erasing stroke.
    let on_first = on_screen(Point::new(all[0].1.points[3][0], all[0].1.points[3][1]));
    let eraser = SurfacePointer { kind: SurfacePointerKind::Eraser, ..pen(8, 0.5) };
    tools::pointer_down(store, P[0], on_first.0, on_first.1, left, eraser);
    tools::pointer_move(store, P[0], on_first.0 + 10.0, on_first.1, eraser);
    tools::pointer_up(store, P[0], on_first.0 + 10.0, on_first.1, left, eraser);
    let all = strokes();
    assert_eq!(all.len(), 3);
    assert_eq!(all[2].1.blend, pimble_board::StrokeBlend::Erase);
    assert_eq!(all[2].0, all[0].0);
    assert_eq!(untracked(|| store.board_tool.get()), Tool::Highlighter);
    stop(store, P[0]);
}

/// The Brush (docs/DRAWING_CONTRACT.md section 3): a stroke goes into a
/// new "Paint 1" made with it (picked in the panel) in one undo step,
/// with the preset and settings of the context bar; the next stroke
/// goes into the picked layer; `]` makes the brush larger; the eraser
/// on the picked paint layer erases with a stroke; the eyedropper picks
/// the color under the pointer into the well's front square.
#[test]
fn the_brush_paints_into_a_paint_layer_in_one_undo_step() {
    let (store, commands) = store_with_commands();
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    start(store, P[0], store_id, node_id, &whiteboard_bytes());
    let st = store.board_style;
    st.stroke.set("#00c000".to_string());
    st.brush.set("ink");
    store.board_tool.set(Tool::Brush);
    let layers_before = with_session(P[0], |s| s.snapshot().layers.len()).unwrap();
    let _ = broadcasts(&commands);

    mouse_drag(store, (100.0, 100.0), (300.0, 100.0));
    let all = strokes();
    assert_eq!(all.len(), 1);
    let (layer_id, stroke) = &all[0];
    assert_eq!(stroke.preset, "ink");
    assert_eq!(stroke.color.to_hex(), "#00c000");
    assert!(stroke.points.len() >= 5, "{:?}", stroke.points);
    let layer = with_session(P[0], |s| s.snapshot().layer(layer_id).cloned()).flatten().unwrap();
    assert_eq!((layer.name.as_str(), layer.kind.clone()), ("Paint 1", pimble_board::LayerKind::Paint));
    assert_eq!(untracked(|| store.pane(P[0]).board_ui.layer.get()).as_deref(), Some(layer_id.as_str()));
    assert_eq!(with_session(P[0], |s| s.snapshot().layers.len()).unwrap(), layers_before + 1);
    let sent = broadcasts(&commands);
    assert!((2..=4).contains(&sent), "begun on the press, the rest batched: {sent}");

    // `]`: larger; the next stroke takes the new size, in the same layer.
    let size = untracked(|| paint::current_settings(store)).unwrap().size;
    paint::step_size(store, P[0], true);
    let larger = untracked(|| paint::current_settings(store)).unwrap().size;
    assert!(larger > size);
    mouse_drag(store, (100.0, 200.0), (300.0, 200.0));
    let all = strokes();
    assert_eq!(all.len(), 2);
    assert_eq!(all[1].0, *layer_id);
    assert_eq!(all[1].1.settings.size, larger);

    // The eyedropper picks the green under the first stroke into the
    // front square (the stroke's), and the recent colors.
    st.stroke.set("#000000".to_string());
    store.board_tool.set(Tool::Eyedropper);
    let at = on_screen(Point::new(200.0, 100.0));
    mouse_click(store, at);
    let picked = Color::parse(&untracked(|| st.stroke.get())).unwrap();
    assert!(picked.g > 150 && picked.r < 60 && picked.b < 60, "{picked:?}");
    assert_eq!(untracked(|| st.recent.get()).first(), Some(&picked.to_hex()));

    // The eraser on the picked paint layer erases with a stroke.
    store.board_tool.set(Tool::Eraser);
    mouse_drag(store, (150.0, 100.0), (250.0, 100.0));
    let all = strokes();
    assert_eq!(all.len(), 3);
    assert_eq!(all[2].1.blend, pimble_board::StrokeBlend::Erase);
    assert_eq!(all[2].0, *layer_id);

    // Undo takes each stroke back whole, then the first with its layer.
    tools::undo(store, P[0], false);
    assert_eq!(strokes().len(), 2);
    tools::undo(store, P[0], false);
    assert_eq!(strokes().len(), 1);
    tools::undo(store, P[0], false);
    assert_eq!(strokes().len(), 0);
    assert_eq!(with_session(P[0], |s| s.snapshot().layers.len()).unwrap(), layers_before, "the layer went with its first stroke");
    stop(store, P[0]);
}

/// Alt held with a brush picks the color under the press instead of
/// painting.
#[test]
fn alt_with_a_brush_picks_a_color() {
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &whiteboard_bytes());
    let st = store.board_style;
    st.stroke.set("#2050e0".to_string());
    store.board_tool.set(Tool::Brush);
    mouse_drag(store, on_screen(Point::new(0.0, 0.0)), on_screen(Point::new(200.0, 0.0)));
    assert_eq!(strokes().len(), 1);
    st.stroke.set("#000000".to_string());
    let alt = rinch::render_surface::SurfaceKeyData { key: "Alt".into(), code: "AltLeft".into(), ctrl: false, shift: false, alt: true, meta: false };
    tools::on_event(store, P[0], SurfaceEvent::KeyDown(alt.clone()));
    mouse_click(store, on_screen(Point::new(100.0, 0.0)));
    assert_eq!(strokes().len(), 1, "nothing painted");
    assert_eq!(untracked(|| st.stroke.get()), "#2050e0");
    tools::on_event(store, P[0], SurfaceEvent::KeyUp(alt));
    assert_eq!(untracked(|| store.board_tool.get()), Tool::Brush);
    stop(store, P[0]);
}

/// The highlighter over a picture paints into a "Highlights" layer
/// right above the picture's (multiply), and hiding the markup hides it.
#[test]
fn the_highlighter_marks_a_picture_in_a_highlights_layer() {
    let url = BlobUrl::parse("pimble-blob:00000000-0000-0000-0000-000000000001/aaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
    let mut doc = NodeDoc::new();
    doc.init(node_types::BOARD, "Shot", None, "2026-10-09T10:00:00.000Z").unwrap();
    doc.apply_update(&new_board(Some((&url, 640, 480))).unwrap()).unwrap();
    let (store, _commands) = store_with_commands();
    start(store, P[0], StoreId::new(), NodeId::new(), &doc.save());
    store.board_tool.set(Tool::Highlighter);
    let from = on_screen(Point::new(100.0, 100.0));
    let to = on_screen(Point::new(300.0, 100.0));
    mouse_drag(store, from, to);
    let all = strokes();
    assert_eq!(all.len(), 1);
    let (picture_layer, rows) = with_session(P[0], |s| {
        let snapshot = s.snapshot();
        (snapshot.elements[0].layer.clone(), layers::rows_of(snapshot))
    })
    .unwrap();
    // Top first: the Highlights row sits right above the picture's.
    let at = rows.iter().position(|r| r.id == picture_layer).unwrap();
    assert!(at > 0);
    assert_eq!(rows[at - 1].id, all[0].0);
    assert_eq!(rows[at - 1].name, pimble_board::doc::HIGHLIGHTS_LAYER_NAME);
    assert_eq!(rows[at - 1].blend, pimble_board::Blend::Multiply);
    // Its yellow, not the marks' red.
    assert_eq!(all[0].1.color, pimble_board::brush::HIGHLIGHTER.color);
    // Hiding the markup hides it.
    toggle_markup(store, P[0]);
    let shown = with_session(P[0], |s| {
        let snapshot = s.snapshot();
        let i = snapshot.layers.iter().position(|l| l.id == all[0].0).unwrap();
        snapshot.paint_shown(i)
    })
    .unwrap();
    assert!(!shown);
    stop(store, P[0]);
}
