//! The geometry of a gesture: snapping, constraining, and elements moved,
//! resized and rotated, and where a connector's end lands.

use super::*;

// ── Geometry ────────────────────────────────────────────────────────────────

/// The elements a move, resize or rotate acts on, as they are now: the
/// editable ones, leaving out any whose frame or group is also selected (it
/// moves with it) and connectors whose both ends are elements (they follow).
pub(super) fn bases_of(s: &Session, ids: &[String]) -> Vec<Base> {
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
pub(super) fn snap_point(grid: Option<f32>, p: Point) -> Point {
    match grid.filter(|g| g.is_finite() && *g > 0.0) {
        Some(g) => Point::new((p.x / g).round() * g, (p.y / g).round() * g),
        None => p,
    }
}

/// The grid snapping lands on in pane `pane` (`None` while snapping is
/// off): the canvas's grid in its units when it has a scale
/// (docs/MEASURE_CONTRACT.md section 6), [`GRID`] without one.
pub(in crate::boards) fn snap_grid(store: AppStore, pane: PaneId) -> Option<f32> {
    untracked(|| store.board_style.snap.get()).then(|| with_session(pane, |s| super::grid_spacing(s)).unwrap_or(GRID))
}

pub(super) fn snap(store: AppStore, pane: PaneId, p: Point) -> Point {
    snap_point(snap_grid(store, pane), p)
}

/// Shift's constraint (contract section 4): lines at multiples of 45°,
/// squares and circles.
pub(super) fn constrain(kind: &Kind, start: Point, p: Point, shift: bool) -> Point {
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
pub(super) fn shape_geom(kind: &Kind, a: Point, b: Point) -> Geom {
    match kind {
        Kind::Line | Kind::Arrow | Kind::Dimension => Geom::Segment { a, b },
        _ => Geom::Rect(Rect::from_points(a, b)),
    }
}

/// A move's offset: the pointer's, snapped so the selection's corner lands
/// on the grid, and along one axis with shift.
pub(super) fn move_delta(bases: &[Base], start: Point, p: Point, snap_on: Option<f32>, shift: bool) -> (f32, f32) {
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
pub(super) fn translated(b: &Base, dx: f32, dy: f32) -> Option<(String, Option<Geom>, Option<Transform>)> {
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
pub(in crate::boards) fn resized_bounds(handle: Handle, b: &Rect, p: Point, shift: bool) -> Rect {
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
pub(super) fn resized(b: &Base, from: &Rect, to: &Rect) -> Option<(String, Option<Geom>, Option<Transform>)> {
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
pub(in crate::boards) fn rotation_degrees(start: f32, now: f32, shift: bool) -> f32 {
    let d = (now - start).to_degrees();
    if shift {
        (d / 15.0).round() * 15.0
    } else {
        d
    }
}

/// An element turned by `degrees` about board point `center`: its own
/// rotation grows, and its center goes round the selection's.
pub(super) fn rotated(b: &Base, center: Point, degrees: f32) -> Option<(String, Option<Geom>, Option<Transform>)> {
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
pub(super) fn end_at(s: &Session, p: Point, except: Option<&str>) -> End {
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
