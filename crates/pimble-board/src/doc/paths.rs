//! Paths (docs/DRAWING_CONTRACT.md section 2): turning elements into paths,
//! combining and outlining them, flipping, and importing SVG.

use super::*;

impl<'a, 'doc> BoardTxn<'a, 'doc> {
    /// Turn an element into a `path` in this same edit (Direct select on a
    /// live shape: "turns it into a path in that same edit"): a rectangle
    /// (with its radius), ellipse, diamond, polygon, star, a line with no
    /// arrow heads, or a pen stroke ([`crate::path::to_path`]). It keeps its
    /// id, layer, order, parent, style, text, meaning and lock; its
    /// transform is adjusted so it stays exactly where it was drawn (a
    /// path's rotation pivots on its own extent). Answers the path written
    /// (in element space); a path is answered as it is, unchanged. Refused
    /// when locked or when the kind has no path ("Only shapes, lines and pen
    /// strokes turn into paths.").
    pub fn convert_to_path(&mut self, id: &str) -> Result<crate::path::PathGeom> {
        let map = self.editable(id)?;
        let raw = read_element(self.txn, id, &map);
        if raw.kind == Kind::Path {
            if let Geom::Path(p) = raw.geom {
                return Ok(p);
            }
        }
        let path = crate::path::to_path(&raw.kind, &raw.geom, &raw.style, &raw.points)
            .ok_or_else(|| BoardError::Invalid("Only shapes, lines without arrow heads and pen strokes turn into paths.".into()))?;
        self.write_as_path(&map, &raw, &path);
        Ok(path)
    }

    /// Finish a Pencil stroke: the pen element `id` streamed while drawing
    /// (others watched it grow, as a pen) becomes a `path` fitted to
    /// `points` (the whole stroke, as the drawer's device holds it) within
    /// `tolerance` board units ([`crate::path::fit_stroke`]), in one write.
    /// It keeps its id, layer, order and style. Refused when it is not a
    /// pen or highlighter stroke, or when the points fit to nothing.
    pub fn stroke_to_path(&mut self, id: &str, points: &[[f32; 3]], tolerance: f32) -> Result<crate::path::PathGeom> {
        let map = self.editable(id)?;
        if !matches!(map.get(self.txn, GEOM), Some(Out::YArray(_))) {
            return Err(BoardError::NotAStroke(id.to_string()));
        }
        let path = crate::path::fit_stroke(points, tolerance);
        if path.is_empty() {
            return Err(BoardError::Invalid("the stroke has no points".into()));
        }
        let mut raw = read_element(self.txn, id, &map);
        // The streamed points' extent is the pivot the transform was made for.
        raw.points = points.to_vec();
        self.write_as_path(&map, &raw, &path);
        Ok(path)
    }

    /// A new `path` element fitted to freehand `points` within `tolerance`
    /// (a Pencil stroke released before anything was streamed); answers its
    /// id. Goes where [`BoardTxn::add_element`] puts `element` (its kind and
    /// geometry are replaced by the fitted path).
    pub fn add_fitted_path(&mut self, points: &[[f32; 3]], tolerance: f32, mut element: NewElement) -> Result<String> {
        let path = crate::path::fit_stroke(points, tolerance);
        if path.is_empty() {
            return Err(BoardError::Invalid("the stroke has no points".into()));
        }
        element.kind = Kind::Path;
        element.geom = Geom::Path(path);
        element.points.clear();
        self.add_element(element)
    }

    /// Write `path` over an element read as `raw`: kind, geometry (a stroke's
    /// point array replaced by one value) and a transform that keeps it in
    /// place.
    fn write_as_path(&mut self, map: &MapRef, raw: &RawElement, path: &crate::path::PathGeom) {
        let style = raw.style.resolved(&raw.kind);
        let old_pivot = crate::snapshot::pivot_of(raw, &style);
        let new_pivot = path.bounds();
        map.insert(self.txn, KIND, Kind::Path.as_str().to_string());
        map.insert(self.txn, GEOM, geom_any(&Geom::Path(path.clone())));
        if let (Some(old), Some(new)) = (old_pivot, new_pivot) {
            let t = repivot(&raw.transform, old, new);
            if t != raw.transform {
                if t.is_identity() {
                    map.remove(self.txn, TRANSFORM);
                } else {
                    map.insert(self.txn, TRANSFORM, transform_any(&t));
                }
            }
        }
        self.stamp_element(map);
    }

    // ── Combining, flipping, SVG in (drawing wave 3) ─────────────────────

    /// The board as it stands in this transaction, resolved (world
    /// transforms, extents, z-order).
    pub(super) fn snapshot_now(&self) -> Result<crate::BoardSnapshot> {
        let board = self.board()?;
        Ok(crate::BoardSnapshot::build(Some(read_board(self.txn, &board, true))))
    }

    /// Combine two or more elements into one `path` (docs/DRAWING_CONTRACT.md
    /// section 2, "Combining"), in this one transaction (one undo): their
    /// filled areas, each by its own fill rule and through its transform
    /// (and its group's), combined by `op` ([`crate::combine::combine`]).
    ///
    /// The result keeps the id, layer, order, group, style, text and meaning
    /// of the **top** operand (z-order), except for
    /// [`CombineOp::Subtract`], which is the bottom operand minus everything
    /// above it and keeps the **bottom** one's (Illustrator's "Minus
    /// Front"). Its geometry is written in its group's space with no
    /// transform of its own; the other operands are deleted. Answers the
    /// result's id.
    ///
    /// Refused, before anything is written: fewer than two elements; an
    /// element that has no outline to combine ("Only shapes, lines without
    /// arrow heads, pen strokes and paths combine: a text and a sticky note
    /// do not."); a locked one; a result with nothing left ("The shapes do
    /// not overlap, so intersecting them leaves nothing.").
    pub fn combine(&mut self, ids: &[String], op: crate::combine::CombineOp) -> Result<String> {
        use crate::combine::CombineOp;
        let mut seen = HashSet::new();
        let ids: Vec<&String> = ids.iter().filter(|id| seen.insert(id.as_str())).collect();
        if ids.len() < 2 {
            return Err(BoardError::Invalid("Combining takes two or more elements.".into()));
        }
        for id in &ids {
            self.editable(id)?;
        }
        let snap = self.snapshot_now()?;
        let mut found: Vec<(usize, crate::path::PathGeom)> = Vec::with_capacity(ids.len());
        let mut refused: Vec<String> = Vec::new();
        for id in &ids {
            let at = snap.elements.iter().position(|e| e.id() == id.as_str()).ok_or_else(|| BoardError::NoElement(id.to_string()))?;
            let e = &snap.elements[at];
            match crate::path::to_path(&e.raw.kind, &e.raw.geom, &e.raw.style, &e.raw.points) {
                Some(p) => {
                    let w = e.world;
                    found.push((at, p.map(|q| map_point(&w, q))));
                }
                None => {
                    let word = e.raw.kind.with_article();
                    if !refused.contains(&word) {
                        refused.push(word);
                    }
                }
            }
        }
        if !refused.is_empty() {
            let list = match refused.as_slice() {
                [one] => format!("{one} does not"),
                [rest @ .., last] => format!("{} and {last} do not", rest.join(", ")),
                [] => unreachable!(),
            };
            return Err(BoardError::Invalid(format!("Only shapes, lines without arrow heads, pen strokes and paths combine: {list}.")));
        }
        found.sort_by_key(|(at, _)| *at);
        let operands: Vec<crate::path::PathGeom> = found.iter().map(|(_, p)| p.clone()).collect();
        let result = crate::combine::combine(&operands, op).ok_or_else(|| {
            BoardError::Invalid(
                match op {
                    CombineOp::Intersect => "The shapes do not overlap, so intersecting them leaves nothing.",
                    CombineOp::Subtract => "Nothing is left: the shapes in front cover the one at the back.",
                    _ => "Nothing is left of the shapes.",
                }
                .into(),
            )
        })?;
        let keep_at = if op == CombineOp::Subtract { found[0].0 } else { found[found.len() - 1].0 };
        let keeper = &snap.elements[keep_at];
        let keep_id = keeper.id().to_string();
        // Into the keeper's group's space.
        let parent_world = keeper.parent.as_deref().and_then(|p| snap.get(p)).map(|p| p.world).unwrap_or_default();
        let inv = parent_world.invert().unwrap_or_default();
        let geom = result.map(|q| map_point(&inv, q));
        let map = self.element(&keep_id)?;
        map.insert(self.txn, KIND, Kind::Path.as_str().to_string());
        map.insert(self.txn, GEOM, geom_any(&Geom::Path(geom)));
        map.remove(self.txn, TRANSFORM);
        self.stamp_element(&map);
        let elements = self.elements()?;
        for (at, _) in &found {
            if *at != keep_at {
                elements.remove(self.txn, snap.elements[*at].id());
            }
        }
        Ok(keep_id)
    }

    /// Outline Stroke (docs/DRAWING_CONTRACT.md decision 9): each element's
    /// stroke becomes a filled path of the stroke's outline (its width,
    /// ends, corners, miter limit and dashes), in this one transaction (one
    /// undo). The outline is filled with the stroke's color (or its
    /// gradient) and has no stroke of its own; it is in the element's own
    /// space under a transform that keeps it exactly where the stroke was
    /// drawn.
    ///
    /// An element with nothing else to show (no fill, no text) **becomes**
    /// the outline, keeping its id, layer, order, group and meaning. One
    /// that has a fill or text keeps them and loses its stroke, and the
    /// outline is a new path right above it, in its group. Answers the
    /// outlines' ids, in the order asked.
    ///
    /// Refused, before anything is written: an element that has no outline
    /// ("Only shapes, lines without arrow heads, pen strokes and paths have
    /// a stroke to outline: a text does not."), one with no stroke ("... has
    /// no stroke to outline."), a locked one.
    pub fn outline_stroke(&mut self, ids: &[String]) -> Result<Vec<String>> {
        let mut seen = HashSet::new();
        let ids: Vec<&String> = ids.iter().filter(|id| seen.insert(id.as_str())).collect();
        if ids.is_empty() {
            return Err(BoardError::Invalid("Select a stroked shape, line or path to outline its stroke.".into()));
        }
        for id in &ids {
            self.editable(id)?;
        }
        let snap = self.snapshot_now()?;
        struct Plan {
            id: String,
            raw: RawElement,
            outline: crate::path::PathGeom,
            transform: Transform,
            keep: bool,
            style: Style,
        }
        let mut plans: Vec<Plan> = Vec::new();
        let mut refused: Vec<String> = Vec::new();
        for id in &ids {
            let e = snap.get(id).ok_or_else(|| BoardError::NoElement(id.to_string()))?;
            let Some(path) = crate::path::to_path(&e.raw.kind, &e.raw.geom, &e.raw.style, &e.raw.points) else {
                let word = e.raw.kind.with_article();
                if !refused.contains(&word) {
                    refused.push(word);
                }
                continue;
            };
            let s = &e.style;
            if s.width <= 0.0 {
                return Err(BoardError::Invalid(format!("{} has no stroke to outline.", capitalized(&e.raw.kind.with_article()))));
            }
            let outline = crate::path::outline_stroke(&path, &crate::paint::StrokeStyle::of(s).tiny())
                .ok_or_else(|| BoardError::Invalid(format!("{} has no stroke to outline.", capitalized(&e.raw.kind.with_article()))))?;
            let Some(new_pivot) = outline.bounds() else { continue };
            let old_pivot = crate::snapshot::pivot_of(&e.raw, s).unwrap_or(new_pivot);
            let transform = repivot(&e.raw.transform, old_pivot, new_pivot);
            let has_text = e.raw.text.as_ref().is_some_and(|t| !t.trim().is_empty());
            let keep = s.fill.is_some() || has_text;
            let style = Style {
                fill: Some(s.stroke),
                fill_gradient: s.stroke_gradient.clone(),
                width: Some(0.0),
                opacity: e.raw.style.opacity,
                ..Style::default()
            };
            plans.push(Plan { id: id.to_string(), raw: e.raw.clone(), outline, transform, keep, style });
        }
        if !refused.is_empty() {
            let list = match refused.as_slice() {
                [one] => format!("{one} does not"),
                [rest @ .., last] => format!("{} and {last} do not", rest.join(", ")),
                [] => unreachable!(),
            };
            return Err(BoardError::Invalid(format!("Only shapes, lines without arrow heads, pen strokes and paths have a stroke to outline: {list}.")));
        }
        let mut out = Vec::with_capacity(plans.len());
        for plan in plans {
            if plan.keep {
                // The fill (and text) stay; the stroke goes to a new path above.
                let map = self.element(&plan.id)?;
                let layer = string_of(map.get(self.txn, LAYER)).unwrap_or_default();
                let mut element = NewElement::new(Kind::Path, Geom::Path(plan.outline)).with_style(plan.style);
                element.layer = Some(layer);
                element.parent = plan.raw.parent.clone();
                element.placement = Some(Placement::Above(plan.id.clone()));
                element.transform = Some(plan.transform);
                let new = self.add_element(element)?;
                self.set_style(&plan.id, &Style { width: Some(0.0), ..Style::default() })?;
                out.push(new);
            } else {
                let map = self.element(&plan.id)?;
                map.insert(self.txn, KIND, Kind::Path.as_str().to_string());
                map.insert(self.txn, GEOM, geom_any(&Geom::Path(plan.outline)));
                if plan.transform.is_identity() {
                    map.remove(self.txn, TRANSFORM);
                } else {
                    map.insert(self.txn, TRANSFORM, transform_any(&plan.transform));
                }
                // The stroke's detail means nothing on a fill.
                let style_map: MapRef = map.insert(self.txn, STYLE, MapPrelim::default());
                write_style(self.txn, &style_map, &plan.style);
                self.stamp_element(&map);
                out.push(plan.id);
            }
        }
        Ok(out)
    }

    /// Flip elements horizontally or vertically about the center of their
    /// combined bounds, in one transaction. Judged first: a locked element
    /// refuses the whole flip.
    ///
    /// - Paths, shapes without text, lines, arrows, pen and highlighter
    ///   strokes and pictures are **mirrored** through their transform
    ///   (its scale negated on one axis and its rotation reflected), so
    ///   their geometry, gradients and handles are untouched and a second
    ///   flip gives back exactly what was there.
    /// - Text, sticky notes, cards, steps, callouts, frames, and shapes
    ///   that hold text are **moved** to their mirrored place, keeping
    ///   their rotation: glyphs are never mirrored. A frame's members ride
    ///   with it.
    /// - A group flips what is in it, each member as above (members of a
    ///   flipped frame ride with the frame).
    /// - A connector's free ends are mirrored; ends on elements follow
    ///   those elements.
    pub fn flip(&mut self, ids: &[String], axis: FlipAxis) -> Result<()> {
        let snap = self.snapshot_now()?;
        let index_of = |id: &str| snap.elements.iter().position(|e| e.id() == id);
        let mut center_box: Option<Rect> = None;
        let mut picked: Vec<usize> = Vec::new();
        let mut groups: Vec<usize> = Vec::new();
        let mut stack: Vec<usize> = Vec::new();
        for id in ids {
            let at = index_of(id).ok_or_else(|| BoardError::NoElement(id.clone()))?;
            let b = snap.elements[at].bounds;
            center_box = Some(center_box.map_or(b, |c| c.union(&b)));
            stack.push(at);
        }
        let Some(center_box) = center_box else { return Ok(()) };
        let mut seen = HashSet::new();
        while let Some(at) = stack.pop() {
            if !seen.insert(at) {
                continue;
            }
            let e = &snap.elements[at];
            if e.raw.kind == Kind::Group {
                groups.push(at);
                for (j, m) in snap.elements.iter().enumerate() {
                    if m.parent.as_deref() == Some(e.id()) {
                        stack.push(j);
                    }
                }
            } else {
                picked.push(at);
            }
        }
        // Members of a frame that is flipped ride with it.
        let frames: HashSet<&str> = picked.iter().map(|&i| &snap.elements[i]).filter(|e| e.raw.kind == Kind::Frame).map(|e| e.id()).collect();
        let rides = |i: usize| -> bool {
            let mut parent = snap.elements[i].parent.as_deref();
            let mut hops = 0;
            while let Some(p) = parent {
                if frames.contains(p) {
                    return true;
                }
                hops += 1;
                if hops > snap.elements.len() {
                    break;
                }
                parent = snap.get(p).and_then(|pe| pe.parent.as_deref());
            }
            false
        };
        let picked: Vec<usize> = picked.into_iter().filter(|&i| !rides(i)).collect();
        for &at in &picked {
            self.editable(snap.elements[at].id())?;
        }
        for &at in &groups {
            self.editable(snap.elements[at].id())?;
        }
        let c = center_box.center();
        let board_flip = match axis {
            FlipAxis::Horizontal => Affine::from_row(-1.0, 0.0, 0.0, 1.0, 2.0 * c.x, 0.0),
            FlipAxis::Vertical => Affine::from_row(1.0, 0.0, 0.0, -1.0, 0.0, 2.0 * c.y),
        };
        for &at in &picked {
            let e = &snap.elements[at];
            let map = self.element(e.id())?;
            if let Geom::Connector { .. } = &e.raw.geom {
                if let Some(g) = e.raw.geom.mapped(|p| map_point(&board_flip, p)) {
                    map.insert(self.txn, GEOM, geom_any(&g));
                    self.stamp_element(&map);
                }
                continue;
            }
            let parent = e.parent.as_deref().and_then(|p| snap.get(p)).map(|p| p.world).unwrap_or_default();
            let Some(inv) = parent.invert() else { continue };
            // The board's mirror, seen in the element's group's space.
            let l = inv.pre_concat(board_flip).pre_concat(parent);
            let t = e.raw.transform;
            let p = e.pivot_bounds.center();
            let moved_only = matches!(e.raw.kind, Kind::Text | Kind::Sticky | Kind::Card | Kind::Step | Kind::Callout | Kind::Frame | Kind::Spotlight)
                || (e.raw.kind.is_shape() && e.raw.text.as_deref().is_some_and(|s| !s.trim().is_empty()));
            let mut nt = t;
            if moved_only {
                // What it paints lands mirrored: its bounds' center goes to
                // its mirror, moved in its group's space.
                let bc = e.bounds.center();
                let (from, to) = (map_point(&inv, bc), map_point(&inv, map_point(&board_flip, bc)));
                nt.tx += to.x - from.x;
                nt.ty += to.y - from.y;
            } else {
                let there = map_point(&l, Point::new(p.x + t.tx, p.y + t.ty));
                nt.tx = there.x - p.x;
                nt.ty = there.y - p.y;
                // l's linear part is a reflection across a line at angle φ:
                // [cos 2φ, sin 2φ; sin 2φ, -cos 2φ] = R(2φ + 180°)·diag(-1, 1),
                // and diag(-1, 1)·R(θ)·S = R(-θ)·S(-sx, sy), so the flip is
                // R(2φ + 180° - θ)·S(-sx, sy).
                let two_phi = l.ky.atan2(l.sx).to_degrees();
                nt.rot = normalize_degrees(two_phi + 180.0 - t.rot);
                nt.sx = -t.sx;
            }
            if nt.is_identity() {
                map.remove(self.txn, TRANSFORM);
            } else {
                map.insert(self.txn, TRANSFORM, transform_any(&nt));
            }
            self.stamp_element(&map);
        }
        // A turned or scaled group pivots on its members' extent, which the
        // flip moved: keep it where it was, innermost groups first.
        let depth_of = |at: usize| {
            let mut d = 0;
            let mut e = &snap.elements[at];
            while let Some(p) = e.parent.as_deref().and_then(|p| snap.get(p)) {
                d += 1;
                e = p;
            }
            d
        };
        let mut groups: Vec<(usize, usize)> = groups.into_iter().map(|g| (depth_of(g), g)).collect();
        groups.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, at) in groups {
            let g = &snap.elements[at];
            let t = g.raw.transform;
            if t.rot == 0.0 && t.sx == 1.0 && t.sy == 1.0 {
                continue;
            }
            let now = self.snapshot_now()?;
            let Some(after) = now.get(g.id()) else { continue };
            let nt = repivot(&t, g.pivot_bounds, after.pivot_bounds);
            if nt != t {
                let map = self.element(g.id())?;
                map.insert(self.txn, TRANSFORM, transform_any(&nt));
            }
        }
        Ok(())
    }

    /// Put what [`crate::svg_in::parse`] read into the board, in this one
    /// transaction: every element in order (bottom to top), into `layer`
    /// (`None`: where [`BoardTxn::add_element`] puts new elements; a board
    /// with no vector layer refuses with [`BoardError::NoVectorLayer`], and
    /// the tools make "Vector 1" first, as for any new element), and the
    /// SVG's groups as board groups. Answers the new ids, as `import.items`.
    pub fn import_svg(&mut self, import: &crate::svg_in::SvgImport, layer: Option<&str>) -> Result<Vec<String>> {
        let mut ids: Vec<String> = Vec::with_capacity(import.items.len());
        for item in &import.items {
            let mut element = item.element.clone();
            element.layer = layer.map(str::to_string).or(element.layer);
            element.parent = None;
            ids.push(self.add_element(element)?);
        }
        for (item, id) in import.items.iter().zip(&ids) {
            if let Some(g) = item.group {
                let parent = ids.get(g).cloned().ok_or_else(|| BoardError::Invalid("an SVG group names no element".into()))?;
                self.set_parent(id, Some(&parent))?;
            }
        }
        Ok(ids)
    }
}
