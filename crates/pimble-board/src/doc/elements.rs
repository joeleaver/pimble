//! Elements: adding them, editing their geometry, style, text, transform,
//! place and lock, what they mean (notes and fields), and deleting them.

use super::*;

impl<'a, 'doc> BoardTxn<'a, 'doc> {
    pub(super) fn element(&self, id: &str) -> Result<MapRef> {
        match self.elements()?.get(self.txn, id) {
            Some(Out::YMap(map)) => Ok(map),
            _ => self.symbol_member(id).map(|(map, _)| map).ok_or_else(|| BoardError::NoElement(id.to_string())),
        }
    }

    /// Element `id` of a symbol's definition, with that symbol's `elements`
    /// map (docs/DRAWING_WAVE6_CONTRACT.md section 2).
    fn symbol_member(&self, id: &str) -> Option<(MapRef, MapRef)> {
        let board = self.board.clone()?;
        board.iter(self.txn).find_map(|(key, out)| {
            let Out::YMap(sym) = out else { return None };
            if !key.starts_with(crate::scatter::SYMBOL_PREFIX) {
                return None;
            }
            let Some(Out::YMap(els)) = sym.get(self.txn, ELEMENTS) else { return None };
            match els.get(self.txn, id) {
                Some(Out::YMap(map)) => Some((map, els)),
                _ => None,
            }
        })
    }

    /// Remove element `id` from wherever it is (the board or a symbol).
    pub(super) fn remove_element(&mut self, id: &str) -> Result<()> {
        let elements = self.elements()?;
        if elements.remove(self.txn, id).is_none() {
            if let Some((_, els)) = self.symbol_member(id) {
                els.remove(self.txn, id);
            }
        }
        Ok(())
    }

    /// Element `id` for an edit the lock guards: refused when it or the
    /// layer it is drawn in is locked.
    pub(super) fn editable(&self, id: &str) -> Result<MapRef> {
        let map = self.element(id)?;
        self.judge_element(id, &map)?;
        Ok(map)
    }

    pub(super) fn judge_element(&self, id: &str, map: &MapRef) -> Result<()> {
        let element_locked = bool_of(map.get(self.txn, LOCKED)).unwrap_or(false);
        // A symbol's member is in no layer: only its own lock guards it.
        if map.get(self.txn, LAYER).is_none() {
            return crate::locks::judge_element(id, element_locked, None);
        }
        let layer = self.drawn_in(map)?;
        crate::locks::judge_element(id, element_locked, self.locked_layer(&layer)?)
    }

    pub(super) fn stamp_element(&mut self, element: &MapRef) {
        if let Some(author) = self.stamp.author {
            element.insert(self.txn, EDITED_BY, author_any(author));
            element.insert(self.txn, EDITED_AT, self.stamp.now.to_string());
        }
    }

    /// Element ids of `layer` with their orders, bottom to top.
    fn element_orders(&self, layer: &str) -> Result<Vec<(String, String)>> {
        let elements = self.elements()?;
        let mut out: Vec<(String, String)> = elements
            .iter(self.txn)
            .filter_map(|(eid, out)| match out {
                Out::YMap(map) if string_of(map.get(self.txn, LAYER)).as_deref() == Some(layer) => {
                    Some((eid.to_string(), string_of(map.get(self.txn, ORDER)).unwrap_or_default()))
                }
                _ => None,
            })
            .collect();
        out.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        Ok(out)
    }

    pub(super) fn top_order(&mut self, layer: &str) -> Result<Option<String>> {
        if let Some(top) = self.tops.get(layer) {
            return Ok(top.clone());
        }
        let top = self.element_orders(layer)?.into_iter().last().map(|(_, o)| o);
        self.tops.insert(layer.to_string(), top.clone());
        Ok(top)
    }

    /// Add an element; answers its new id. It goes into `element.layer` (the
    /// top layer that is not locked when `None`; a locked layer takes no new
    /// elements), at `element.placement` (on top when `None`), stamped
    /// `author` and `created_at`.
    pub fn add_element(&mut self, element: NewElement) -> Result<String> {
        // Into a symbol's definition (what a tool draws while the symbol is
        // being edited, docs/DRAWING_WAVE6_CONTRACT.md section 2).
        if let Some(symbol) = element.layer.as_deref().and_then(|l| l.strip_prefix(crate::scatter::SYMBOL_PREFIX)) {
            let symbol = symbol.to_string();
            return self.add_to_symbol(&symbol, element);
        }
        if element.kind == Kind::Scatter {
            let symbol = element.scatter.as_ref().map(|s| s.symbol.clone()).ok_or_else(|| BoardError::Invalid("a scatter needs its symbol and placements".into()))?;
            self.symbol_map(&symbol)?;
        }
        let layer = self.layer_for_new(element.layer.as_deref())?;
        if element.kind.is_stroke() != matches!(element.geom, Geom::Stroke) {
            return Err(BoardError::Invalid(format!("a {} takes {}", element.kind, if element.kind.is_stroke() { "stroke geometry" } else { "geometry of its own" })));
        }
        judge_geom(&element.kind, &element.geom)?;
        if (element.kind == Kind::Scatter) != matches!(element.geom, Geom::Scatter) {
            return Err(BoardError::Invalid(format!("a {} does not take that geometry", element.kind)));
        }
        let key = self.order_for_new(&layer, element.placement.as_ref())?;
        let elements = self.elements()?;
        Ok(self.insert_element(&elements, Some(&layer), key, &element))
    }

    /// The order key of something new on top of (or at `placement` in)
    /// `layer`.
    pub(super) fn order_for_new(&mut self, layer: &str, placement: Option<&Placement>) -> Result<String> {
        Ok(match placement {
            None | Some(Placement::Top) => {
                let top = self.top_order(layer)?;
                let key = order::after(top.as_deref());
                self.tops.insert(layer.to_string(), Some(key.clone()));
                key
            }
            Some(placement) => {
                let orders = self.element_orders(layer)?;
                let key = place(&orders, None, placement)?;
                self.tops.remove(layer);
                key
            }
        })
    }

    /// Write `element` as a new entry of `elements`, in `layer` (none: a
    /// symbol's member); answers its id.
    pub(super) fn insert_element(&mut self, elements: &MapRef, layer: Option<&str>, key: String, element: &NewElement) -> String {
        let id = new_id();
        let map: MapRef = elements.insert(self.txn, id.clone(), MapPrelim::default());
        if let Some(layer) = layer {
            map.insert(self.txn, LAYER, layer.to_string());
        }
        map.insert(self.txn, ORDER, key);
        if let Some(parent) = &element.parent {
            map.insert(self.txn, PARENT, parent.clone());
        }
        map.insert(self.txn, KIND, element.kind.as_str().to_string());
        match &element.geom {
            Geom::Stroke => {
                let array: ArrayRef = map.insert(self.txn, GEOM, ArrayPrelim::default());
                if !element.points.is_empty() {
                    array.push_back(self.txn, Any::Buffer(pack_points(&element.points).into()));
                }
            }
            Geom::Scatter => {
                let array: ArrayRef = map.insert(self.txn, GEOM, ArrayPrelim::default());
                if let Some(sc) = &element.scatter {
                    map.insert(self.txn, SYMBOL, sc.symbol.clone());
                    for range in sc.chunks() {
                        array.push_back(self.txn, Any::Buffer(crate::scatter::pack(&sc.placements[range]).into()));
                    }
                }
            }
            geom => {
                map.insert(self.txn, GEOM, geom_any(geom));
            }
        }
        if let Some(text) = &element.text {
            map.insert(self.txn, TEXT, TextPrelim::new(text.clone()));
        }
        let style: MapRef = map.insert(self.txn, STYLE, MapPrelim::default());
        write_style(self.txn, &style, &element.style);
        if let Some(transform) = &element.transform {
            if !transform.is_identity() {
                map.insert(self.txn, TRANSFORM, transform_any(transform));
            }
        }
        map.insert(self.txn, LOCKED, false);
        if let Some(author) = self.stamp.author {
            map.insert(self.txn, AUTHOR, author_any(author));
        }
        map.insert(self.txn, CREATED_AT, self.stamp.now.to_string());
        id
    }

    /// Append points (x, y, pressure) to a pen or highlighter stroke: one
    /// chunk, so a stroke being drawn is seen as it is drawn (contract: every
    /// ~100 ms). Appending is the drawing itself, not an edit of someone
    /// else's mark, so it does not stamp `edited_by`.
    pub fn append_points(&mut self, id: &str, points: &[[f32; 3]]) -> Result<()> {
        let map = self.editable(id)?;
        let array = match map.get(self.txn, GEOM) {
            Some(Out::YArray(array)) => array,
            _ => return Err(BoardError::NotAStroke(id.to_string())),
        };
        if !points.is_empty() {
            array.push_back(self.txn, Any::Buffer(pack_points(points).into()));
        }
        Ok(())
    }

    /// Replace a stroke's points whole (smoothing once on release, contract
    /// section 3): the old chunks are removed and one chunk written.
    pub fn replace_points(&mut self, id: &str, points: &[[f32; 3]]) -> Result<()> {
        let map = self.editable(id)?;
        let array = match map.get(self.txn, GEOM) {
            Some(Out::YArray(array)) => array,
            _ => return Err(BoardError::NotAStroke(id.to_string())),
        };
        let len = array.len(self.txn);
        if len > 0 {
            array.remove_range(self.txn, 0, len);
        }
        if !points.is_empty() {
            array.push_back(self.txn, Any::Buffer(pack_points(points).into()));
        }
        self.stamp_element(&map);
        Ok(())
    }

    /// Replace the geometry (one value, last writer wins). A stroke's
    /// geometry is its points: use [`BoardTxn::replace_points`], or move it
    /// with its transform.
    pub fn set_geom(&mut self, id: &str, geom: &Geom) -> Result<()> {
        let map = self.editable(id)?;
        if matches!(geom, Geom::Stroke) || matches!(map.get(self.txn, GEOM), Some(Out::YArray(_))) {
            return Err(BoardError::Invalid("a stroke's geometry is its points".into()));
        }
        let kind = Kind::parse(&string_of(map.get(self.txn, KIND)).unwrap_or_default());
        judge_geom(&kind, geom)?;
        map.insert(self.txn, GEOM, geom_any(geom));
        self.stamp_element(&map);
        Ok(())
    }

    /// Set the style keys that are `Some`; the others stay as they are.
    pub fn set_style(&mut self, id: &str, style: &Style) -> Result<()> {
        let map = self.editable(id)?;
        let style_map = match map.get(self.txn, STYLE) {
            Some(Out::YMap(m)) => m,
            _ => map.insert(self.txn, STYLE, MapPrelim::default()),
        };
        write_style(self.txn, &style_map, style);
        self.stamp_element(&map);
        Ok(())
    }

    /// Clear one style key, back to the kind's default. Clearing `fill` or
    /// `stroke` clears its gradient too (the solid key is the gradient's
    /// fallback, so "No fill" leaves no gradient behind).
    pub fn clear_style(&mut self, id: &str, key: StyleKey) -> Result<()> {
        let map = self.editable(id)?;
        if let Some(Out::YMap(style)) = map.get(self.txn, STYLE) {
            let mut changed = style.remove(self.txn, key.as_str()).is_some();
            let partner = match key {
                StyleKey::Fill => Some(StyleKey::FillGradient),
                StyleKey::Stroke => Some(StyleKey::StrokeGradient),
                _ => None,
            };
            if let Some(partner) = partner {
                changed |= style.remove(self.txn, partner.as_str()).is_some();
            }
            if changed {
                self.stamp_element(&map);
            }
        }
        Ok(())
    }

    /// Put text `text` on `line` (docs/DRAWING_WAVE6_CONTRACT.md section 4,
    /// [`crate::along`]): its `along` key names the line; its offset and
    /// side stay as they were. Refused with a sentence when `text` is not a
    /// text or `line` is not a path, line, arrow or pen stroke of this
    /// canvas.
    pub fn put_on_path(&mut self, text: &str, line: &str) -> Result<()> {
        let map = self.editable(text)?;
        let raw = read_element(self.txn, text, &map);
        if raw.kind != Kind::Text || text == line {
            return Err(BoardError::Invalid(crate::along::NEEDS_TEXT_AND_PATH.into()));
        }
        let target = match self.elements()?.get(self.txn, line) {
            Some(Out::YMap(m)) => read_element(self.txn, line, &m),
            _ => return Err(BoardError::NoElement(line.to_string())),
        };
        if !crate::along::takes_text(&target.kind) {
            return Err(BoardError::Invalid(crate::along::NOT_A_LINE.into()));
        }
        self.set_style(text, &Style { along: Some(line.to_string()), ..Style::default() })
    }

    /// Release text `text` from the path it is set along: its `along`,
    /// `along_offset` and `along_side` keys go, and it is drawn in its own
    /// box again. Nothing changes for a text on no path.
    pub fn release_from_path(&mut self, text: &str) -> Result<()> {
        for key in [StyleKey::Along, StyleKey::AlongOffset, StyleKey::AlongSide] {
            self.clear_style(text, key)?;
        }
        Ok(())
    }

    /// What fills an element: nothing (the fill and its gradient cleared),
    /// a solid color (any gradient removed), or a gradient (its first stop's
    /// color written as the solid fallback an older app draws). What the
    /// color well writes; `set_style` alone would leave a gradient winning
    /// over a solid color picked after it.
    pub fn set_fill_paint(&mut self, id: &str, paint: &Paint) -> Result<()> {
        self.set_paint(id, paint, StyleKey::Fill, StyleKey::FillGradient)
    }

    /// What an element's stroke is painted with: a solid color or a
    /// gradient. A stroke is never "none" here (refused with a sentence): a
    /// stroke goes by giving it width 0.
    pub fn set_stroke_paint(&mut self, id: &str, paint: &Paint) -> Result<()> {
        if *paint == Paint::None {
            return Err(BoardError::Invalid("A stroke cannot be none; set its width to 0 instead.".into()));
        }
        self.set_paint(id, paint, StyleKey::Stroke, StyleKey::StrokeGradient)
    }

    fn set_paint(&mut self, id: &str, paint: &Paint, solid: StyleKey, gradient: StyleKey) -> Result<()> {
        let map = self.editable(id)?;
        if let Paint::Gradient(g) = paint {
            if !g.is_valid() {
                return Err(BoardError::Invalid("A gradient needs at least one stop and handles that are numbers (a radial one some radius).".into()));
            }
        }
        let style = match map.get(self.txn, STYLE) {
            Some(Out::YMap(m)) => m,
            _ => map.insert(self.txn, STYLE, MapPrelim::default()),
        };
        match paint {
            Paint::None => {
                style.remove(self.txn, solid.as_str());
                style.remove(self.txn, gradient.as_str());
            }
            Paint::Solid(c) => {
                style.insert(self.txn, solid.as_str(), c.to_hex());
                style.remove(self.txn, gradient.as_str());
            }
            Paint::Gradient(g) => {
                style.insert(self.txn, gradient.as_str(), gradient_any(g));
                style.insert(self.txn, solid.as_str(), g.fallback().to_hex());
            }
        }
        self.stamp_element(&map);
        Ok(())
    }

    /// The transform, written whole (identity removes it).
    pub fn set_transform(&mut self, id: &str, transform: &Transform) -> Result<()> {
        let map = self.editable(id)?;
        if transform.is_identity() {
            map.remove(self.txn, TRANSFORM);
        } else {
            map.insert(self.txn, TRANSFORM, transform_any(transform));
        }
        self.stamp_element(&map);
        Ok(())
    }

    /// The text, edited as the smallest change from what is there (the
    /// common start and end kept), so someone typing elsewhere in the same
    /// sticky note keeps their typing.
    pub fn set_text(&mut self, id: &str, text: &str) -> Result<()> {
        let map = self.editable(id)?;
        let text_ref = match map.get(self.txn, TEXT) {
            Some(Out::YText(t)) => t,
            _ => map.insert(self.txn, TEXT, TextPrelim::new("")),
        };
        edit_text(self.txn, &text_ref, text);
        self.stamp_element(&map);
        Ok(())
    }

    /// Lock or unlock an element. Its own lock never stands in the way of
    /// this (it is how a locked element is unlocked); a locked layer does.
    pub fn set_locked(&mut self, id: &str, locked: bool) -> Result<()> {
        let map = self.element(id)?;
        let layer = self.drawn_in(&map)?;
        crate::locks::judge_element(id, false, self.locked_layer(&layer)?)?;
        map.insert(self.txn, LOCKED, locked);
        self.stamp_element(&map);
        Ok(())
    }

    /// Membership in a frame or group (`None`: none).
    pub fn set_parent(&mut self, id: &str, parent: Option<&str>) -> Result<()> {
        let map = self.editable(id)?;
        if let Some(p) = parent {
            if p == id {
                return Err(BoardError::Invalid("an element cannot contain itself".into()));
            }
            self.element(p)?;
            map.insert(self.txn, PARENT, p.to_string());
        } else {
            map.remove(self.txn, PARENT);
        }
        self.stamp_element(&map);
        Ok(())
    }

    /// Bring forward or send back within the element's layer (writes
    /// `order`).
    pub fn move_element(&mut self, id: &str, placement: Placement) -> Result<()> {
        let map = self.editable(id)?;
        let layer = string_of(map.get(self.txn, LAYER)).unwrap_or_default();
        let orders = self.element_orders(&layer)?;
        let key = place(&orders, Some(id), &placement)?;
        map.insert(self.txn, ORDER, key);
        self.tops.remove(&layer);
        self.stamp_element(&map);
        Ok(())
    }

    // ── Meaning ──────────────────────────────────────────────────────────
    //
    // What an element or layer means is not what a lock guards
    // (docs/API_CONTRACT.md open decision 5, taken): a locked picture can
    // still be described, so none of these judge locks.

    /// An element's note, edited as the smallest change (someone typing in
    /// it keeps their typing).
    pub fn set_note(&mut self, id: &str, note: &str) -> Result<()> {
        let map = self.element(id)?;
        write_note(self.txn, &map, note);
        self.stamp_element(&map);
        Ok(())
    }

    /// An element's field `name` (matched without regard to case, keeping
    /// the name it was first given); `None` removes it.
    pub fn set_field(&mut self, id: &str, name: &str, value: Option<&str>) -> Result<()> {
        let map = self.element(id)?;
        write_field(self.txn, &map, name, value)?;
        self.stamp_element(&map);
        Ok(())
    }

    /// A layer's note.
    pub fn set_layer_note(&mut self, id: &str, note: &str) -> Result<()> {
        let map = self.layer_map(id)?;
        write_note(self.txn, &map, note);
        self.stamp_board();
        Ok(())
    }

    /// A layer's field `name`; `None` removes it.
    pub fn set_layer_field(&mut self, id: &str, name: &str, value: Option<&str>) -> Result<()> {
        let map = self.layer_map(id)?;
        write_field(self.txn, &map, name, value)?;
        self.stamp_board();
        Ok(())
    }

    /// Remove an element (its key goes; a concurrent edit of it is lost,
    /// which the contract accepts). Members of a deleted frame or group read
    /// as having no parent. Refused when it is locked.
    pub fn delete_element(&mut self, id: &str) -> Result<()> {
        self.editable(id)?;
        self.remove_element(id)
    }

    /// Remove several elements, skipping the locked ones (contract open
    /// decision 5, taken: a delete of a selection that holds locked elements
    /// deletes the rest and says how many it kept). Refused, before anything
    /// is written, when an id names no element; an id given twice counts
    /// once.
    pub fn delete_elements(&mut self, ids: &[String]) -> Result<Deleted> {
        let mut seen = HashSet::new();
        let mut judged = Vec::with_capacity(ids.len());
        for id in ids {
            if seen.insert(id.as_str()) {
                let map = self.element(id)?;
                let free = match self.judge_element(id, &map) {
                    Ok(()) => true,
                    Err(e) if e.is_lock() => false,
                    Err(e) => return Err(e),
                };
                judged.push((id.clone(), free));
            }
        }
        let mut out = Deleted::default();
        for (id, free) in judged {
            if free {
                self.remove_element(&id)?;
                out.deleted.push(id);
            } else {
                out.kept.push(id);
            }
        }
        Ok(out)
    }
}
