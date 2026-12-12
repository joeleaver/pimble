//! Paint (docs/DRAWING_CONTRACT.md section 3): paint operations on paint
//! layers, and the layers strokes and highlights land in.

use super::*;

impl<'a, 'doc> BoardTxn<'a, 'doc> {
    /// The board-map keys of the paint operations in `layers`.
    pub(super) fn paint_keys_in(&self, layers: &HashSet<String>) -> Vec<String> {
        let Some(board) = self.board.clone() else { return Vec::new() };
        board
            .iter(self.txn)
            .filter_map(|(key, out)| match out {
                Out::YMap(map) if key.starts_with(crate::paint_ops::PAINT_PREFIX) => {
                    string_of(map.get(self.txn, LAYER)).filter(|l| layers.contains(l)).map(|_| key.to_string())
                }
                _ => None,
            })
            .collect()
    }

    /// The map of paint operation `id`.
    fn paint_op_map(&self, id: &str) -> Result<MapRef> {
        match self.board()?.get(self.txn, &crate::paint_ops::paint_key(id)) {
            Some(Out::YMap(map)) => Ok(map),
            _ => Err(BoardError::NoPaintOp(id.to_string())),
        }
    }

    /// Whether paint may go into layer `id`: a paint layer, not locked
    /// (itself or by a group).
    fn judge_paint_into(&self, id: &str) -> Result<()> {
        let ls = self.tree()?;
        let at = ls.entry(id).ok_or_else(|| BoardError::NoLayer(id.to_string()))?;
        let kind = &ls.tree.entries[at].kind;
        if *kind != LayerKind::Paint {
            return Err(BoardError::NotAPaintLayer { id: id.to_string(), kind: kind.clone() });
        }
        match ls.locked(at) {
            Some(locked) => Err(BoardError::LayerLocked(locked)),
            None => Ok(()),
        }
    }

    /// The order key just above every operation of paint layer `layer`.
    fn next_paint_order(&mut self, layer: &str) -> Result<String> {
        let cache_key = format!("\u{0}paint:{layer}");
        let top = match self.tops.get(&cache_key) {
            Some(top) => top.clone(),
            None => {
                let board = self.board()?;
                board
                    .iter(self.txn)
                    .filter_map(|(key, out)| match out {
                        Out::YMap(map) if key.starts_with(crate::paint_ops::PAINT_PREFIX) && string_of(map.get(self.txn, LAYER)).as_deref() == Some(layer) => {
                            string_of(map.get(self.txn, ORDER))
                        }
                        _ => None,
                    })
                    .max()
            }
        };
        let key = order::after(top.as_deref());
        self.tops.insert(cache_key, Some(key.clone()));
        Ok(key)
    }

    fn insert_paint_op(&mut self, layer: &str, body: crate::paint_ops::PaintBody) -> Result<String> {
        self.insert_paint_op_at(layer, body, None)
    }

    /// [`BoardTxn::insert_paint_op`] at `order` (on top when `None`).
    fn insert_paint_op_at(&mut self, layer: &str, body: crate::paint_ops::PaintBody, order: Option<String>) -> Result<String> {
        self.judge_paint_into(layer)?;
        let order = match order {
            Some(o) => o,
            None => self.next_paint_order(layer)?,
        };
        let id = new_id();
        let op = crate::paint_ops::RawPaintOp {
            id: id.clone(),
            layer: layer.to_string(),
            order,
            body,
            author: self.stamp.author.cloned(),
            created_at: self.stamp.now.to_string(),
        };
        let board = self.board()?;
        let map: MapRef = board.insert(self.txn, crate::paint_ops::paint_key(&id), MapPrelim::default());
        write_paint_op(self.txn, &map, &op);
        Ok(id)
    }

    /// Start a brush stroke (or an eraser's, `blend` erase) on top of its
    /// paint layer, with its first points if it has any; answers the op id.
    /// More points come with [`BoardTxn::append_stroke`] while it is drawn,
    /// so others watch it drawn; [`BoardTxn::end_stroke`] when it is done.
    /// Refused when the layer is not a paint layer or is locked.
    pub fn begin_stroke(&mut self, stroke: crate::paint_ops::NewStroke) -> Result<String> {
        let crate::paint_ops::NewStroke { layer, preset, settings, color, blend, points } = stroke;
        let body = crate::paint_ops::PaintBody::Stroke(Arc::new(crate::paint_ops::StrokeOp { preset, settings: settings.sanitized(), color, blend, points }));
        self.insert_paint_op(&layer, body)
    }

    /// A whole stroke at once (the MCP's): [`BoardTxn::begin_stroke`] with
    /// every point. Refused when it has no points.
    pub fn add_stroke(&mut self, stroke: crate::paint_ops::NewStroke) -> Result<String> {
        if !stroke.points.iter().any(|p| p[0].is_finite() && p[1].is_finite()) {
            return Err(BoardError::Invalid("A stroke needs at least one point.".into()));
        }
        self.begin_stroke(stroke)
    }

    /// Append points (x, y, pressure, tilt) to a stroke being drawn: one
    /// chunk, as a pen's points are appended. Refused when its layer is
    /// locked.
    pub fn append_stroke(&mut self, id: &str, points: &[crate::brush::BrushPoint]) -> Result<()> {
        let map = self.paint_op_map(id)?;
        let layer = string_of(map.get(self.txn, LAYER)).unwrap_or_default();
        self.judge_paint_into(&layer)?;
        let array = match map.get(self.txn, paint_keys::POINTS) {
            Some(Out::YArray(array)) => array,
            _ => return Err(BoardError::Invalid(format!("paint operation {id} is not a stroke"))),
        };
        if !points.is_empty() {
            array.push_back(self.txn, Any::Buffer(crate::paint_ops::pack_brush_points(points).into()));
        }
        Ok(())
    }

    /// The stroke is done. A stroke that never got a point is removed (it
    /// draws nothing); answers whether the stroke stays.
    pub fn end_stroke(&mut self, id: &str) -> Result<bool> {
        let map = self.paint_op_map(id)?;
        let empty = match map.get(self.txn, paint_keys::POINTS) {
            Some(Out::YArray(array)) => array.iter(self.txn).all(|c| !matches!(c, Out::Any(Any::Buffer(b)) if b.len() >= 16)),
            _ => false,
        };
        if empty {
            self.board()?.remove(self.txn, &crate::paint_ops::paint_key(id));
        }
        Ok(!empty)
    }

    /// A picture (`src`, a `pimble-blob:` URL) laid over `rect` on top of
    /// paint layer `layer`: what Flatten, Merge Down and pasting into a paint
    /// layer make (wave 5). Answers the op id.
    pub fn add_pixels(&mut self, layer: &str, src: &str, rect: Rect) -> Result<String> {
        let rect = rect.normalized();
        if !(rect.w > 0.0 && rect.h > 0.0 && rect.is_finite()) {
            return Err(BoardError::Invalid("pixels need a rectangle with a size".into()));
        }
        self.insert_paint_op(layer, crate::paint_ops::PaintBody::Pixels(crate::paint_ops::PixelsOp::new(src, rect)))
    }

    /// Any operation laid on top of paint layer `layer` as it is (copying a
    /// layer's history to another layer or canvas: docs/DRAWING_CONTRACT.md
    /// "Large canvases"). A stroke's settings are sanitized as a new
    /// stroke's are; an operation of a later version (`PaintBody::Other`)
    /// and one that does not hold up (a stroke or retouch with no points,
    /// a fill or pixels with no area, a move with no selection) are
    /// refused. Judged as every paint operation is (a paint layer, not
    /// locked).
    pub fn add_paint_body(&mut self, layer: &str, body: crate::paint_ops::PaintBody) -> Result<String> {
        use crate::paint_ops::PaintBody;
        let sized = |r: &Rect| r.is_finite() && r.w > 0.0 && r.h > 0.0;
        let body = match body {
            PaintBody::Other(_) => return Err(BoardError::Invalid("an operation of a later version cannot be copied".into())),
            PaintBody::Stroke(s) if s.points.is_empty() => return Err(BoardError::Invalid("a stroke needs at least one point".into())),
            PaintBody::Stroke(s) => {
                let mut s = (*s).clone();
                s.settings = s.settings.sanitized();
                PaintBody::Stroke(Arc::new(s))
            }
            PaintBody::Retouch(r) if r.points.is_empty() => return Err(BoardError::Invalid("a smudge or blur needs at least one point".into())),
            PaintBody::Pixels(p) if !sized(&p.rect.normalized()) => return Err(BoardError::Invalid("pixels need a rectangle with a size".into())),
            PaintBody::Pixels(p) if p.bounds().is_none() => return Err(BoardError::Invalid(crate::paint_ops::PIXELS_FLAT.into())),
            PaintBody::Fill(f) if !sized(&f.clip.normalized()) => return Err(BoardError::Invalid("a fill needs an area".into())),
            PaintBody::Move(m) if !m.selection.is_valid() => return Err(BoardError::Invalid("a move needs a selection".into())),
            other => other,
        };
        self.insert_paint_op(layer, body)
    }

    /// [`BoardTxn::add_pixels`] laid on with `blend` (pass-through reads
    /// as normal).
    pub fn add_pixels_blended(&mut self, layer: &str, src: &str, rect: Rect, blend: Blend) -> Result<String> {
        let rect = rect.normalized();
        if !(rect.w > 0.0 && rect.h > 0.0 && rect.is_finite()) {
            return Err(BoardError::Invalid("pixels need a rectangle with a size".into()));
        }
        let blend = if blend == Blend::PassThrough { Blend::Normal } else { blend };
        self.insert_paint_op(layer, crate::paint_ops::PaintBody::Pixels(crate::paint_ops::PixelsOp { src: src.to_string(), rect, blend, transform: None }))
    }

    /// Pictures placed in paint layer `layer` (docs/DRAWING_WAVE6_CONTRACT.md
    /// section 5: a paste, a drop or Insert Image into a paint layer, the
    /// MCP's `paint` with `pictures`): one `pixels` operation per piece, each
    /// `(src, rect)` put through `transform` (`None` or the identity: as the
    /// rectangle says), on top of the layer in the order given, in this one
    /// transaction (one undo step). A large picture comes as several pieces
    /// ([`crate::raster::picture_pieces`]) sharing one transform. Refused,
    /// writing nothing, with no pieces, a piece with no area, a transform
    /// that flattens the picture, or anything but an unlocked paint layer.
    /// Answers the op ids.
    pub fn add_placed_pixels(&mut self, layer: &str, pieces: &[(String, Rect)], transform: Option<crate::paint_ops::PixelTransform>) -> Result<Vec<String>> {
        if pieces.is_empty() {
            return Err(BoardError::Invalid("A placed picture needs at least one piece.".into()));
        }
        let transform = transform.filter(|t| !t.is_identity());
        if transform.is_some_and(|t| !t.is_finite() || t.inverse().is_none()) {
            return Err(BoardError::Invalid(crate::paint_ops::PIXELS_FLAT.into()));
        }
        let bodies = pieces
            .iter()
            .map(|(src, rect)| {
                let rect = rect.normalized();
                if !(rect.w > 0.0 && rect.h > 0.0 && rect.is_finite()) {
                    return Err(BoardError::Invalid("pixels need a rectangle with a size".into()));
                }
                if src.trim().is_empty() {
                    return Err(BoardError::Invalid("pixels need a picture".into()));
                }
                Ok(crate::paint_ops::PixelsOp { src: src.clone(), rect, blend: Blend::Normal, transform })
            })
            .collect::<Result<Vec<_>>>()?;
        self.judge_paint_into(layer)?;
        let mut ids = Vec::with_capacity(bodies.len());
        for body in bodies {
            ids.push(self.insert_paint_op(layer, crate::paint_ops::PaintBody::Pixels(body))?);
        }
        Ok(ids)
    }

    /// A flood fill on top of its paint layer (docs/DRAWING_CONTRACT.md
    /// section 3): `fill.clip` is what the filler's device computed
    /// ([`crate::raster::fill_clip`]). Refused when the seed is outside the
    /// clip, the clip is larger than [`crate::raster::MAX_FILL_UNITS`] on
    /// a side, or the layer is not a paint layer or is locked.
    pub fn add_fill(&mut self, fill: crate::paint_ops::NewFill) -> Result<String> {
        let crate::paint_ops::NewFill { layer, seed, color, tolerance, clip, contiguous } = fill;
        let clip = clip.normalized();
        if !(clip.is_finite() && clip.w > 0.0 && clip.h > 0.0 && seed.x.is_finite() && seed.y.is_finite()) {
            return Err(BoardError::Invalid("A fill needs a seed point and an area with a size.".into()));
        }
        if !clip.contains(seed) {
            return Err(BoardError::Invalid("A fill starts inside the area it may fill.".into()));
        }
        let max = crate::raster::MAX_FILL_UNITS;
        if clip.w > max + 1.0 || clip.h > max + 1.0 {
            return Err(BoardError::Invalid(format!("A fill covers at most {max} units on a side.")));
        }
        let tolerance = if tolerance.is_finite() { tolerance.clamp(0.0, 1.0) } else { crate::paint_ops::DEFAULT_TOLERANCE };
        self.insert_paint_op(&layer, crate::paint_ops::PaintBody::Fill(crate::paint_ops::FillOp { seed, color, tolerance, clip, contiguous }))
    }

    /// Start a smudge or blur stroke on top of its paint layer, with its
    /// first points if it has any; answers the op id. It streams as a
    /// stroke does: [`BoardTxn::append_stroke`] and
    /// [`BoardTxn::end_stroke`] take it too.
    pub fn begin_retouch(&mut self, retouch: crate::paint_ops::NewRetouch) -> Result<String> {
        let crate::paint_ops::NewRetouch { layer, effect, preset, settings, strength, points } = retouch;
        let strength = if strength.is_finite() { strength.clamp(0.0, 1.0) } else { crate::paint_ops::DEFAULT_STRENGTH };
        let body = crate::paint_ops::PaintBody::Retouch(Arc::new(crate::paint_ops::RetouchOp { effect, preset, settings: settings.sanitized(), strength, points }));
        self.insert_paint_op(&layer, body)
    }

    /// A whole smudge or blur at once (the MCP's). Refused with no points.
    pub fn add_retouch(&mut self, retouch: crate::paint_ops::NewRetouch) -> Result<String> {
        if !retouch.points.iter().any(|p| p[0].is_finite() && p[1].is_finite()) {
            return Err(BoardError::Invalid("A smudge or blur needs at least one point.".into()));
        }
        self.begin_retouch(retouch)
    }

    /// Move a paint selection (docs/DRAWING_CONTRACT.md section 3, "Select"):
    /// the pixels of `layer` inside `selection` are lifted and put down
    /// through `transform`; `None` puts nothing down (Delete clears the
    /// selection). On top of the layer; answers the op id.
    pub fn add_move(&mut self, layer: &str, selection: crate::paint_ops::Selection, transform: Option<crate::paint_ops::PixelTransform>) -> Result<String> {
        if !selection.is_valid() {
            return Err(BoardError::Invalid("A selection needs an area: a rectangle with a size, or a lasso of three or more points.".into()));
        }
        if transform.is_some_and(|t| !t.is_finite() || t.inverse().is_none()) {
            return Err(BoardError::Invalid("That transform flattens the selection to nothing.".into()));
        }
        self.insert_paint_op(layer, crate::paint_ops::PaintBody::Move(crate::paint_ops::MoveOp { selection, transform }))
    }

    /// Change where a move puts its pixels down (the selection dragged on,
    /// scaled or turned after it was first moved): one value, last writer
    /// wins. `None` makes it a Delete.
    pub fn set_move_transform(&mut self, id: &str, transform: Option<crate::paint_ops::PixelTransform>) -> Result<()> {
        let map = self.paint_op_map(id)?;
        let layer = string_of(map.get(self.txn, LAYER)).unwrap_or_default();
        self.judge_paint_into(&layer)?;
        if string_of(map.get(self.txn, KIND)).as_deref() != Some("move") {
            return Err(BoardError::Invalid(format!("paint operation {id} is not a move")));
        }
        match transform {
            Some(t) if !t.is_finite() || t.inverse().is_none() => Err(BoardError::Invalid("That transform flattens the selection to nothing.".into())),
            Some(t) => {
                map.insert(self.txn, paint_keys::TRANSFORM, pixel_transform_any(&t));
                Ok(())
            }
            None => {
                map.remove(self.txn, paint_keys::TRANSFORM);
                Ok(())
            }
        }
    }

    /// Lay down what [`crate::raster::rasterize`] drew, `srcs` its tiles'
    /// `pimble-blob:` URLs in tile order (none when it drew nothing), in one
    /// transaction (one undo), one `pixels` operation per tile:
    ///
    /// - **Flatten**: the operations it drew are deleted and the tiles'
    ///   `pixels` operations take the lowest one's place; operations painted
    ///   since it was drawn stay, above them.
    /// - **Merge Down** onto a paint layer: the pixels go on top of the
    ///   layer below with the merged layer's blend, and the merged layer
    ///   goes with its elements or operations. Refused when the layer below
    ///   is no longer the one it was drawn for.
    /// - **Merge Group** holding a paint layer: the group becomes one paint
    ///   layer (its id, name, visibility, opacity and blend; pass-through
    ///   reads as normal) holding the pixels; what was in it goes.
    ///
    /// Locks are judged as for the merges and deleting operations; a
    /// refusal writes nothing. Answers the `pixels` operations' ids.
    pub fn apply_raster(&mut self, raster: &crate::raster::LayerRaster, srcs: &[String]) -> Result<Vec<String>> {
        use crate::raster::RasterJob;
        if srcs.len() != raster.tiles.len() {
            return Err(BoardError::Invalid(format!(
                "The pixels need one blob URL per tile: {} tiles, {} URLs.",
                raster.tiles.len(),
                srcs.len()
            )));
        }
        let pixels = |blend: Blend| -> Vec<crate::paint_ops::PaintBody> {
            raster
                .tiles
                .iter()
                .zip(srcs)
                .map(|(tile, src)| crate::paint_ops::PaintBody::Pixels(crate::paint_ops::PixelsOp { src: src.clone(), rect: tile.rect, blend, transform: None }))
                .collect()
        };
        match &raster.job {
            RasterJob::Flatten(layer) => {
                self.judge_paint_into(layer)?;
                let board = self.board()?;
                let mut lowest: Option<String> = None;
                let mut doomed = Vec::new();
                for id in &raster.ops {
                    let Ok(map) = self.paint_op_map(id) else { continue };
                    if string_of(map.get(self.txn, LAYER)).as_deref() != Some(layer.as_str()) {
                        continue;
                    }
                    let o = string_of(map.get(self.txn, ORDER)).unwrap_or_default();
                    if lowest.as_ref().is_none_or(|l| o < *l) {
                        lowest = Some(o);
                    }
                    doomed.push(crate::paint_ops::paint_key(id));
                }
                for key in doomed {
                    board.remove(self.txn, &key);
                }
                // Its blur and feather are in the pixels now
                // (docs/DRAWING_WAVE6_CONTRACT.md section 3): taken off the
                // layer, unless someone changed them meanwhile.
                let (blur, feather) = raster.baked;
                if blur > 0.0 || feather > 0.0 {
                    let map = self.layer_map(layer)?;
                    for (key, was) in [(LAYER_BLUR, blur), (LAYER_FEATHER, feather)] {
                        if was > 0.0 && crate::soft::radius(number_of(map.get(self.txn, key))) == was {
                            map.remove(self.txn, key);
                        }
                    }
                    self.layers_changed();
                }
                // The tiles do not overlap, so they share the lowest one's
                // place in the order (ties break by id, the same on every
                // device).
                let mut out = Vec::with_capacity(srcs.len());
                for body in pixels(Blend::Normal) {
                    out.push(self.insert_paint_op_at(layer, body, lowest.clone())?);
                }
                Ok(out)
            }
            RasterJob::MergeDown(id) => {
                let ls = self.tree()?;
                let at = ls.entry(id).ok_or_else(|| BoardError::NoLayer(id.to_string()))?;
                if ls.tree.entries[at].kind.is_group() {
                    return Err(BoardError::Invalid("That is a group. Merge it with Merge Group.".into()));
                }
                let siblings = ls.tree.siblings(at);
                let pos = siblings.iter().position(|s| *s == at).unwrap_or(0);
                let below = pos.checked_sub(1).map(|p| siblings[p]).ok_or_else(|| BoardError::Invalid("the bottom layer has nothing below it".into()))?;
                if ls.tree.entries[below].kind != LayerKind::Paint {
                    return Err(BoardError::Invalid("The layer below is not a paint layer.".into()));
                }
                if raster.onto.as_deref() != Some(ls.id(below)) {
                    return Err(BoardError::Invalid("The layers changed while the layer was being drawn as pixels; merge it again.".into()));
                }
                if let Some(locked) = ls.locked(at) {
                    return Err(BoardError::LayerLockedAgainstRemoval(locked));
                }
                if let Some(locked) = ls.locked(below) {
                    return Err(BoardError::LayerLocked(locked));
                }
                let below = ls.id(below).to_string();
                let mut out = Vec::with_capacity(srcs.len());
                for body in pixels(raster.blend) {
                    out.push(self.insert_paint_op(&below, body)?);
                }
                self.remove_layers_with_contents(&[id.to_string()].into_iter().collect())?;
                self.layers_changed();
                self.stamp_board();
                Ok(out)
            }
            RasterJob::MergeGroup(id) => {
                let ls = self.tree()?;
                let at = ls.entry(id).ok_or_else(|| BoardError::NoLayer(id.to_string()))?;
                if !ls.tree.entries[at].kind.is_group() {
                    return Err(BoardError::Invalid("That layer is not a group.".into()));
                }
                if let Some(locked) = ls.locked(at) {
                    return Err(BoardError::LayerLockedAgainstRemoval(locked));
                }
                let inside = ls.tree.descendants(at);
                if let Some(inner) = inside.iter().find(|d| ls.raw_of(**d).locked) {
                    return Err(BoardError::LayerLockedAgainstRemoval(ls.locked_layer(*inner)));
                }
                let doomed: HashSet<String> = inside.iter().map(|d| ls.id(*d).to_string()).collect();
                let pass_through = ls.tree.entries[at].blend == Blend::PassThrough;
                self.remove_layers_with_contents(&doomed)?;
                let group = self.layer_map(id)?;
                group.insert(self.txn, KIND, LayerKind::Paint.as_str().to_string());
                if pass_through {
                    group.remove(self.txn, BLEND);
                }
                self.layers_changed();
                let mut out = Vec::with_capacity(srcs.len());
                for body in pixels(Blend::Normal) {
                    out.push(self.insert_paint_op(id, body)?);
                }
                self.stamp_board();
                Ok(out)
            }
        }
    }

    /// Remove the layers `ids` with their elements and paint operations
    /// (no lock judged: the caller has).
    fn remove_layers_with_contents(&mut self, ids: &HashSet<String>) -> Result<()> {
        let elements = self.elements()?;
        let gone: Vec<String> = elements
            .iter(self.txn)
            .filter_map(|(eid, out)| match out {
                Out::YMap(map) if string_of(map.get(self.txn, LAYER)).is_some_and(|l| ids.contains(&l)) => Some(eid.to_string()),
                _ => None,
            })
            .collect();
        for eid in gone {
            elements.remove(self.txn, &eid);
        }
        let board = self.board()?;
        for key in self.paint_keys_in(ids) {
            board.remove(self.txn, &key);
        }
        let layers = self.layers()?;
        for d in ids {
            layers.remove(self.txn, d);
            self.tops.remove(d);
        }
        Ok(())
    }

    /// Remove one paint operation (a tool's cancel). Refused when its layer
    /// is locked. Undo takes back a person's own last operation through the
    /// board's undo manager, as it does for elements.
    pub fn delete_paint_op(&mut self, id: &str) -> Result<()> {
        let map = self.paint_op_map(id)?;
        let layer = string_of(map.get(self.txn, LAYER)).unwrap_or_default();
        let ls = self.tree()?;
        if let Some(at) = ls.entry(&layer) {
            if let Some(locked) = ls.locked(at) {
                return Err(BoardError::LayerLocked(locked));
            }
        }
        self.board()?.remove(self.txn, &crate::paint_ops::paint_key(id));
        Ok(())
    }

    /// The paint layer a paint tool draws into (docs/DRAWING_CONTRACT.md
    /// section 1, "Tools pick their layer"): `picked` when it is a paint
    /// layer that is not locked and not in a hidden or locked group; else the
    /// nearest such paint layer above it that shows; else a new paint layer
    /// "Paint N" (the first free number) made just above `picked`, in its
    /// group (above the top-level layer holding it when that group is hidden
    /// or locked). With nothing picked: the topmost such paint layer that
    /// shows, else a new one on top. **The model makes the layer**, in the
    /// same transaction as whatever the caller does next (one undo with the
    /// first stroke); answers its id, and the UI picks it.
    pub fn paint_layer_for(&mut self, picked: Option<&str>) -> Result<String> {
        let ls = self.tree()?;
        let entries = &ls.tree.entries;
        let takes = |at: usize| {
            let e = &entries[at];
            e.kind == LayerKind::Paint && !e.effective_locked && e.parent.is_none_or(|p| entries[p].effective_visible)
        };
        let picked = picked.and_then(|id| ls.entry(id));
        if let Some(at) = picked {
            if takes(at) {
                return Ok(ls.id(at).to_string());
            }
            if let Some(found) = (at + 1..entries.len()).find(|j| takes(*j) && entries[*j].effective_visible) {
                return Ok(ls.id(found).to_string());
            }
        } else if let Some(found) = (0..entries.len()).rev().find(|j| takes(*j) && entries[*j].effective_visible) {
            return Ok(ls.id(found).to_string());
        }
        let name = free_layer_name(&ls.raw, "Paint");
        let (parent, placement) = match picked {
            Some(at) => {
                let group = entries[at].parent;
                let open = group.is_none_or(|g| entries[g].effective_visible && !entries[g].effective_locked);
                if open {
                    (group.map(|g| ls.id(g).to_string()), Placement::Above(ls.id(at).to_string()))
                } else {
                    // Above the top-level layer that holds the pick.
                    let top = ls.tree.ancestors(at).last().unwrap_or(at);
                    (None, Placement::Above(ls.id(top).to_string()))
                }
            }
            None => (None, Placement::Top),
        };
        self.add_layer_in(&name, LayerKind::Paint, parent.as_deref(), placement)
    }

    /// The paint layer the highlighter preset draws into on a picture
    /// (docs/DRAWING_CONTRACT.md section 1): the paint layer named
    /// "Highlights" just above the picture's layer when there is one, else a
    /// new one made there, blended multiply. With no picture (a canvas whose
    /// picture is under everything) it is the bottom layer of the canvas.
    /// Refused when that "Highlights" layer is locked.
    pub fn highlights_layer(&mut self, picture: Option<&str>) -> Result<String> {
        let ls = self.tree()?;
        let (parent, placement) = match picture {
            Some(id) => {
                let map = self.element(id)?;
                let layer = self.drawn_in(&map)?;
                let at = ls.entry(&layer).ok_or_else(|| BoardError::NoLayer(layer.clone()))?;
                let siblings = ls.tree.siblings(at);
                let pos = siblings.iter().position(|s| *s == at).unwrap_or(0);
                if let Some(&above) = siblings.get(pos + 1) {
                    if is_highlights(&ls, above) {
                        return reuse_highlights(&ls, above);
                    }
                }
                (ls.tree.entries[at].parent.map(|p| ls.id(p).to_string()), Placement::Above(layer))
            }
            None => {
                if let Some(&bottom) = ls.tree.roots.first() {
                    if is_highlights(&ls, bottom) {
                        return reuse_highlights(&ls, bottom);
                    }
                }
                (None, Placement::Bottom)
            }
        };
        let id = self.add_layer_in(HIGHLIGHTS_LAYER_NAME, LayerKind::Paint, parent.as_deref(), placement)?;
        if picture.is_some() {
            // Over a picture the highlighter filters it, as ink on paper.
            self.set_layer_blend(&id, crate::brush::HIGHLIGHTER.layer_blend)?;
        } else {
            // On bare canvas there is nothing to filter, and multiply over a
            // dark theme's background reads as a dark smear (Joe,
            // 2026-11-17): a translucent normal layer reads as a band on both.
            self.set_layer_opacity(&id, BARE_HIGHLIGHTS_OPACITY)?;
        }
        Ok(id)
    }
}

fn is_highlights(ls: &Layers, at: usize) -> bool {
    ls.tree.entries[at].kind == LayerKind::Paint && ls.raw_of(at).name == HIGHLIGHTS_LAYER_NAME
}

fn reuse_highlights(ls: &Layers, at: usize) -> Result<String> {
    match ls.locked(at) {
        Some(locked) => Err(BoardError::LayerLocked(locked)),
        None => Ok(ls.id(at).to_string()),
    }
}
