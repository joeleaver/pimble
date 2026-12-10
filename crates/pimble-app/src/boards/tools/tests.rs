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
