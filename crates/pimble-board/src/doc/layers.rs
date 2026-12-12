//! Layers: making, naming, showing, ordering, grouping, merging and
//! deleting them.

use super::*;

impl<'a, 'doc> BoardTxn<'a, 'doc> {
    pub(super) fn layer_map(&self, id: &str) -> Result<MapRef> {
        match self.layers()?.get(self.txn, id) {
            Some(Out::YMap(map)) => Ok(map),
            _ => Err(BoardError::NoLayer(id.to_string())),
        }
    }

    /// The layers as stored, read as a tree once per transaction until a
    /// layer is written ([`BoardTxn::layers_changed`]).
    pub(super) fn tree(&self) -> Result<Rc<Layers>> {
        if let Some(cached) = self.layer_cache.borrow().as_ref() {
            return Ok(cached.clone());
        }
        let raw = read_layers(self.txn, &self.layers()?);
        let tree = crate::layer_tree::resolve(&raw);
        let layers = Rc::new(Layers { raw, tree });
        *self.layer_cache.borrow_mut() = Some(layers.clone());
        Ok(layers)
    }

    /// Forget the tree read so far: a layer was written.
    pub(super) fn layers_changed(&mut self) {
        *self.layer_cache.borrow_mut() = None;
    }

    pub(super) fn bottom_layer(&self) -> Option<String> {
        let ls = self.tree().ok()?;
        ls.tree.entries.iter().position(|e| !e.kind.is_group()).map(|at| ls.id(at).to_string())
    }

    /// The layer `id` when it is locked, itself or by a group it is in: the
    /// lock that guards it, by id and name (the group's when it is the
    /// group's).
    pub(super) fn locked_layer(&self, id: &str) -> Result<Option<LockedLayer>> {
        let ls = self.tree()?;
        let at = ls.entry(id).ok_or_else(|| BoardError::NoLayer(id.to_string()))?;
        Ok(ls.locked(at))
    }

    /// The layer something new goes into: `layer` when given (refused when
    /// it is locked, itself or by a group, or holds no elements), else the
    /// top vector layer that is not locked and not in a hidden group
    /// ([`crate::BoardSnapshot::layer_for_new`] is the same rule, read).
    pub(super) fn layer_for_new(&self, layer: Option<&str>) -> Result<String> {
        let ls = self.tree()?;
        match layer {
            Some(id) => {
                let at = ls.entry(id).ok_or_else(|| BoardError::NoLayer(id.to_string()))?;
                ls.judge_new_into(at)?;
                Ok(id.to_string())
            }
            None => match ls.tree.default_target() {
                Some(at) => Ok(ls.id(at).to_string()),
                None if ls.tree.has_vector() => Err(BoardError::EveryLayerLocked),
                None => Err(BoardError::NoVectorLayer),
            },
        }
    }

    /// The layer an element is drawn in: its own, or the top vector layer
    /// when its own is gone (as [`crate::BoardSnapshot`] resolves it).
    pub(super) fn drawn_in(&self, element: &MapRef) -> Result<String> {
        let own = string_of(element.get(self.txn, LAYER)).unwrap_or_default();
        let ls = self.tree()?;
        ls.tree.home_of(&ls.raw, &own).map(|at| ls.id(at).to_string()).ok_or(BoardError::LastLayer)
    }

    /// A new vector layer at `placement`; answers its id. Placed above or
    /// below a layer in a group, it goes into that group.
    pub fn add_layer(&mut self, name: &str, placement: Placement) -> Result<String> {
        self.add_layer_in(name, LayerKind::Vector, None, placement)
    }

    /// A new group at `placement` in `parent` (top level when `None`);
    /// answers its id. It passes through until a blend mode is set.
    pub fn add_group(&mut self, name: &str, parent: Option<&str>, placement: Placement) -> Result<String> {
        self.add_layer_in(name, LayerKind::Group, parent, placement)
    }

    /// A new layer of `kind` in group `parent` (top level when `None`) at
    /// `placement` among that group's layers; answers its id. Placed above
    /// or below a layer, it goes where that layer is (refused when that is
    /// not `parent`, when `parent` is given).
    pub fn add_layer_in(&mut self, name: &str, kind: LayerKind, parent: Option<&str>, placement: Placement) -> Result<String> {
        if let LayerKind::Other(k) = &kind {
            return Err(BoardError::Invalid(format!("a layer is vector, paint or group, not {k}")));
        }
        let ls = self.tree()?;
        let parent = ls.target_parent(None, parent.map(Some), &placement)?;
        let key = place(&ls.sibling_orders(parent), None, &placement)?;
        let id = new_id();
        let layers = self.layers()?;
        insert_layer(self.txn, &layers, &id, name, &key);
        if let Some(Out::YMap(map)) = layers.get(self.txn, &id) {
            map.insert(self.txn, KIND, kind.as_str().to_string());
            if let Some(p) = parent {
                map.insert(self.txn, PARENT, ls.id(p).to_string());
            }
        }
        self.layers_changed();
        self.stamp_board();
        Ok(id)
    }

    /// Rename in place: the name is text, edited as the smallest change.
    pub fn rename_layer(&mut self, id: &str, name: &str) -> Result<()> {
        let layer = self.layer_map(id)?;
        let text = match layer.get(self.txn, NAME) {
            Some(Out::YText(text)) => text,
            _ => layer.insert(self.txn, NAME, TextPrelim::new("")),
        };
        edit_text(self.txn, &text, name);
        self.layers_changed();
        self.stamp_board();
        Ok(())
    }

    pub fn set_layer_visible(&mut self, id: &str, visible: bool) -> Result<()> {
        self.layer_map(id)?.insert(self.txn, VISIBLE, visible);
        self.layers_changed();
        self.stamp_board();
        Ok(())
    }

    pub fn set_layer_locked(&mut self, id: &str, locked: bool) -> Result<()> {
        self.layer_map(id)?.insert(self.txn, LOCKED, locked);
        self.layers_changed();
        self.stamp_board();
        Ok(())
    }

    pub fn set_layer_opacity(&mut self, id: &str, opacity: f32) -> Result<()> {
        self.layer_map(id)?.insert(self.txn, OPACITY, opacity.clamp(0.0, 1.0) as f64);
        self.layers_changed();
        self.stamp_board();
        Ok(())
    }

    /// A layer's or group's blur radius in board units
    /// (docs/DRAWING_WAVE6_CONTRACT.md section 3): everything it draws is
    /// softened, non-destructively. 0 (or less) removes the key.
    pub fn set_layer_blur(&mut self, id: &str, radius: f32) -> Result<()> {
        self.set_layer_soft(id, LAYER_BLUR, radius)
    }

    /// A layer's or group's feather radius in board units: the edge of what
    /// it draws fades out, its inside kept. 0 (or less) removes the key.
    pub fn set_layer_feather(&mut self, id: &str, radius: f32) -> Result<()> {
        self.set_layer_soft(id, LAYER_FEATHER, radius)
    }

    fn set_layer_soft(&mut self, id: &str, key: &str, radius: f32) -> Result<()> {
        if !radius.is_finite() {
            return Err(BoardError::Invalid("a radius is a number of canvas units".into()));
        }
        let layer = self.layer_map(id)?;
        let radius = crate::soft::radius(Some(radius));
        if radius > 0.0 {
            layer.insert(self.txn, key, radius as f64);
        } else if layer.get(self.txn, key).is_some() {
            layer.remove(self.txn, key);
        } else {
            return Ok(());
        }
        self.layers_changed();
        self.stamp_board();
        Ok(())
    }

    /// A layer's blend mode (docs/DRAWING_CONTRACT.md section 1). Pass
    /// through is a group's alone.
    pub fn set_layer_blend(&mut self, id: &str, blend: Blend) -> Result<()> {
        let ls = self.tree()?;
        let at = ls.entry(id).ok_or_else(|| BoardError::NoLayer(id.to_string()))?;
        if blend == Blend::PassThrough && !ls.tree.entries[at].kind.is_group() {
            return Err(BoardError::Invalid("Pass Through is for groups. Pick another blend mode for a layer.".into()));
        }
        self.layer_map(id)?.insert(self.txn, BLEND, blend.as_str());
        self.layers_changed();
        self.stamp_board();
        Ok(())
    }

    /// Clip a layer or group to element `clip` (docs/DRAWING_WAVE6_CONTRACT.md
    /// section 1), or with `None` release its clip. Refused with a sentence
    /// when the layer is locked (itself or by a group), the element is not
    /// in this canvas, is not a closed shape or closed path, or is drawn
    /// inside the layer or group it would clip.
    pub fn set_layer_clip(&mut self, id: &str, clip: Option<&str>) -> Result<()> {
        let ls = self.tree()?;
        let at = ls.entry(id).ok_or_else(|| BoardError::NoLayer(id.to_string()))?;
        if let Some(locked) = ls.locked(at) {
            return Err(BoardError::LayerLocked(locked));
        }
        let layer = self.layer_map(id)?;
        match clip {
            None => {
                if layer.get(self.txn, LAYER_CLIP).is_none() {
                    return Ok(());
                }
                layer.remove(self.txn, LAYER_CLIP);
            }
            Some(element) => {
                let map = match self.elements()?.get(self.txn, element) {
                    Some(Out::YMap(map)) => map,
                    _ => return Err(BoardError::Invalid(format!("This canvas has no element {element} to clip to."))),
                };
                let raw = read_element(self.txn, element, &map);
                if !crate::clip::is_closed(&raw.kind, &raw.geom) {
                    return Err(BoardError::Invalid(crate::clip::NOT_CLOSED.into()));
                }
                let home = self.drawn_in(&map)?;
                let home_at = ls.entry(&home).ok_or_else(|| BoardError::NoLayer(home.clone()))?;
                if ls.tree.is_within(home_at, at) {
                    return Err(BoardError::Invalid(crate::clip::CLIP_CYCLE.into()));
                }
                layer.insert(self.txn, LAYER_CLIP, element.to_string());
            }
        }
        self.layers_changed();
        self.stamp_board();
        Ok(())
    }

    /// Move a layer among its siblings: one key of one map, so two people
    /// moving the same layer at once leave it in one place, never twice.
    /// Placed above or below a layer in another group, it moves into that
    /// group.
    pub fn move_layer(&mut self, id: &str, placement: Placement) -> Result<()> {
        self.relocate(id, None, placement)
    }

    /// Move a layer into group `parent` (top level when `None`) at
    /// `placement` among that group's layers. Refused when `parent` is not
    /// a group, or is the layer itself or inside it.
    pub fn move_layer_into(&mut self, id: &str, parent: Option<&str>, placement: Placement) -> Result<()> {
        self.relocate(id, Some(parent), placement)
    }

    /// Put a layer on top of group `parent` (top level when `None`).
    pub fn set_layer_parent(&mut self, id: &str, parent: Option<&str>) -> Result<()> {
        self.relocate(id, Some(parent), Placement::Top)
    }

    /// Where a layer goes: `parent` `None` keeps its group (unless the
    /// placement names a layer elsewhere).
    fn relocate(&mut self, id: &str, parent: Option<Option<&str>>, placement: Placement) -> Result<()> {
        let ls = self.tree()?;
        let at = ls.entry(id).ok_or_else(|| BoardError::NoLayer(id.to_string()))?;
        if let Placement::Above(other) | Placement::Below(other) = &placement {
            if other == id {
                return Err(BoardError::Invalid("a layer is placed next to another layer, not itself".into()));
            }
        }
        let parent = ls.target_parent(Some(at), parent, &placement)?;
        if parent.is_some_and(|p| ls.tree.is_within(p, at)) {
            return Err(BoardError::Invalid("A group cannot go inside itself or a group it holds.".into()));
        }
        let key = place(&ls.sibling_orders(parent), Some(id), &placement)?;
        let map = self.layer_map(id)?;
        map.insert(self.txn, ORDER, key);
        match parent {
            Some(p) => {
                map.insert(self.txn, PARENT, ls.id(p).to_string());
            }
            None => {
                map.remove(self.txn, PARENT);
            }
        }
        self.layers_changed();
        self.stamp_board();
        Ok(())
    }

    /// "Group Layers": a new group named `name` at the place of the topmost
    /// of `ids`, holding them in their order. A layer whose group is also
    /// picked stays in that group. Answers the group's id.
    pub fn group_layers(&mut self, ids: &[String], name: &str) -> Result<String> {
        let ls = self.tree()?;
        let mut picked: Vec<usize> = Vec::with_capacity(ids.len());
        for id in ids {
            let at = ls.entry(id).ok_or_else(|| BoardError::NoLayer(id.clone()))?;
            if !picked.contains(&at) {
                picked.push(at);
            }
        }
        let outer: Vec<usize> = picked.iter().copied().filter(|at| !ls.tree.ancestors(*at).any(|a| picked.contains(&a))).collect();
        // Entries are in draw order: the largest is the topmost.
        let Some(&topmost) = outer.iter().max() else {
            return Err(BoardError::Invalid("pick the layers to group".into()));
        };
        let parent = ls.tree.entries[topmost].parent;
        let key = place(&ls.sibling_orders(parent), None, &Placement::Above(ls.id(topmost).to_string()))?;
        let gid = new_id();
        let layers = self.layers()?;
        insert_layer(self.txn, &layers, &gid, name, &key);
        if let Some(Out::YMap(map)) = layers.get(self.txn, &gid) {
            map.insert(self.txn, KIND, LayerKind::Group.as_str().to_string());
            if let Some(p) = parent {
                map.insert(self.txn, PARENT, ls.id(p).to_string());
            }
        }
        let mut members = outer;
        members.sort_unstable();
        let keys = order::n_between(None, None, members.len());
        for (at, key) in members.iter().zip(keys) {
            let map = self.layer_map(ls.id(*at))?;
            map.insert(self.txn, PARENT, gid.clone());
            map.insert(self.txn, ORDER, key);
        }
        self.layers_changed();
        self.stamp_board();
        Ok(gid)
    }

    /// "Ungroup": the group's layers move up to its place, in their order,
    /// and the group goes (its own visibility, lock and opacity with it;
    /// the layers keep theirs). Refused when the group is locked.
    pub fn ungroup(&mut self, id: &str) -> Result<()> {
        let ls = self.tree()?;
        let at = ls.entry(id).ok_or_else(|| BoardError::NoLayer(id.to_string()))?;
        if !ls.tree.entries[at].kind.is_group() {
            return Err(BoardError::Invalid("That layer is not a group.".into()));
        }
        if let Some(locked) = ls.locked(at) {
            return Err(BoardError::LayerLockedAgainstRemoval(locked));
        }
        let parent = ls.tree.entries[at].parent;
        let siblings = ls.sibling_orders(parent);
        let i = siblings.iter().position(|(s, _)| s == id).unwrap_or(0);
        let below = i.checked_sub(1).map(|b| siblings[b].1.clone());
        let above = siblings.get(i + 1).map(|(_, o)| o.clone());
        let children = ls.tree.entries[at].children.clone();
        let keys = order::n_between(below.as_deref(), above.as_deref(), children.len());
        for (child, key) in children.iter().zip(keys) {
            let map = self.layer_map(ls.id(*child))?;
            map.insert(self.txn, ORDER, key);
            match parent {
                Some(p) => {
                    map.insert(self.txn, PARENT, ls.id(p).to_string());
                }
                None => {
                    map.remove(self.txn, PARENT);
                }
            }
        }
        self.layers()?.remove(self.txn, id);
        self.layers_changed();
        self.stamp_board();
        Ok(())
    }

    /// Delete a layer with its elements; a group with every layer in it and
    /// their elements (one write, so one undo). A board keeps at least one
    /// layer that is not a group, and a locked layer stays: locked itself,
    /// by a group it is in, or (deleting a group) any layer inside it. The
    /// lock judged is the layers': deleting a layer is a deliberate act on
    /// the layer, and takes its elements with it whether or not they are
    /// locked one by one.
    pub fn delete_layer(&mut self, id: &str) -> Result<()> {
        let ls = self.tree()?;
        let at = ls.entry(id).ok_or_else(|| BoardError::NoLayer(id.to_string()))?;
        if let Some(locked) = ls.locked(at) {
            return Err(BoardError::LayerLockedAgainstRemoval(locked));
        }
        let mut doomed = ls.tree.descendants(at);
        if let Some(inner) = doomed.iter().find(|d| ls.raw_of(**d).locked) {
            return Err(BoardError::LayerLockedAgainstRemoval(ls.locked_layer(*inner)));
        }
        doomed.push(at);
        let left = ls.tree.entries.iter().enumerate().filter(|(i, e)| !e.kind.is_group() && !doomed.contains(i)).count();
        if left == 0 {
            return Err(BoardError::LastLayer);
        }
        let doomed_ids: HashSet<String> = doomed.iter().map(|d| ls.id(*d).to_string()).collect();
        let elements = self.elements()?;
        let gone: Vec<String> = elements
            .iter(self.txn)
            .filter_map(|(eid, out)| match out {
                Out::YMap(map) if string_of(map.get(self.txn, LAYER)).is_some_and(|l| doomed_ids.contains(&l)) => Some(eid.to_string()),
                _ => None,
            })
            .collect();
        for eid in gone {
            elements.remove(self.txn, &eid);
        }
        let board = self.board()?;
        for key in self.paint_keys_in(&doomed_ids) {
            board.remove(self.txn, &key);
        }
        let layers = self.layers()?;
        for d in &doomed_ids {
            layers.remove(self.txn, d);
            self.tops.remove(d);
        }
        self.layers_changed();
        self.stamp_board();
        Ok(())
    }

    /// "Merge Down": the layer's elements go on top of the layer below it in
    /// its group, in their order, and the layer goes. Refused when either
    /// layer is locked; elements locked one by one go along, still locked
    /// (as with [`BoardTxn::delete_layer`], the act is on the layer). Only
    /// vector layers merge for now: a group merges with
    /// [`BoardTxn::merge_group`], and paint layers wait for painting.
    pub fn merge_layer_down(&mut self, id: &str) -> Result<()> {
        let ls = self.tree()?;
        let at = ls.entry(id).ok_or_else(|| BoardError::NoLayer(id.to_string()))?;
        if ls.tree.entries[at].kind.is_group() {
            return Err(BoardError::Invalid("That is a group. Merge it with Merge Group.".into()));
        }
        let siblings = ls.tree.siblings(at);
        let pos = siblings.iter().position(|s| *s == at).unwrap_or(0);
        if pos == 0 {
            return Err(BoardError::Invalid("the bottom layer has nothing below it".into()));
        }
        let below = siblings[pos - 1];
        let (kind, below_kind) = (&ls.tree.entries[at].kind, &ls.tree.entries[below].kind);
        if below_kind.is_group() {
            return Err(BoardError::Invalid("The layer below is a group. Move this layer into it, or merge the group first.".into()));
        }
        match (kind.is_vector(), below_kind.is_vector()) {
            (true, true) => {}
            (false, true) => return Err(BoardError::Invalid(PAINT_ONTO_VECTOR.into())),
            (_, false) => return Err(BoardError::NeedsPixels("Merging onto a paint layer draws the layer as pixels first.".into())),
        }
        if let Some(locked) = ls.locked(at) {
            return Err(BoardError::LayerLockedAgainstRemoval(locked));
        }
        if let Some(locked) = ls.locked(below) {
            return Err(BoardError::LayerLocked(locked));
        }
        let below = ls.id(below).to_string();
        let ids = self.element_ids_in_layer(id)?;
        self.move_into_layer(&ids, &below, false)?;
        self.layers()?.remove(self.txn, id);
        self.tops.remove(id);
        self.layers_changed();
        Ok(())
    }

    /// "Merge Group": every vector layer in the group, at any depth, becomes
    /// one vector layer in the group's place, with the group's id, name,
    /// visibility, opacity and blend (pass-through reads as normal), the
    /// elements in their drawing order. The layers' own opacity, blend and
    /// visibility are not carried into the elements. Refused when the group
    /// or any layer in it is locked, and (until painting) when it holds a
    /// paint layer.
    pub fn merge_group(&mut self, id: &str) -> Result<()> {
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
        if inside.iter().any(|d| ls.tree.entries[*d].kind == LayerKind::Paint) {
            return Err(BoardError::NeedsPixels("That group holds a paint layer, so merging it draws it as pixels first.".into()));
        }
        let rank: HashMap<String, usize> = inside.iter().map(|d| (ls.id(*d).to_string(), *d)).collect();
        let elements = self.elements()?;
        let mut moving: Vec<(usize, String, String, MapRef)> = elements
            .iter(self.txn)
            .filter_map(|(eid, out)| match out {
                Out::YMap(map) => {
                    let r = *rank.get(&string_of(map.get(self.txn, LAYER))?)?;
                    Some((r, string_of(map.get(self.txn, ORDER)).unwrap_or_default(), eid.to_string(), map))
                }
                _ => None,
            })
            .collect();
        moving.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));
        let keys = order::n_between(None, None, moving.len());
        for ((_, _, _, map), key) in moving.into_iter().zip(keys.iter()) {
            map.insert(self.txn, LAYER, id.to_string());
            map.insert(self.txn, ORDER, key.clone());
        }
        let group = self.layer_map(id)?;
        group.insert(self.txn, KIND, LayerKind::Vector.as_str().to_string());
        if ls.tree.entries[at].blend == Blend::PassThrough {
            group.remove(self.txn, BLEND);
        }
        let layers = self.layers()?;
        for d in rank.keys() {
            layers.remove(self.txn, d);
            self.tops.remove(d);
        }
        self.tops.insert(id.to_string(), keys.last().cloned());
        self.layers_changed();
        self.stamp_board();
        Ok(())
    }

    /// "Move Selection to Layer": the elements go on top of `layer`, keeping
    /// their order among themselves. Refused, before anything is written,
    /// when `layer` is locked (itself or by a group), is not a vector layer,
    /// or any of the elements is locked.
    pub fn move_to_layer(&mut self, ids: &[String], layer: &str) -> Result<()> {
        let ls = self.tree()?;
        let at = ls.entry(layer).ok_or_else(|| BoardError::NoLayer(layer.to_string()))?;
        ls.judge_new_into(at)?;
        self.move_into_layer(ids, layer, true)
    }

    fn move_into_layer(&mut self, ids: &[String], layer: &str, judge_locks: bool) -> Result<()> {
        self.layer_map(layer)?;
        let elements = self.elements()?;
        let mut found = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(Out::YMap(map)) = elements.get(self.txn, id) else {
                return Err(BoardError::NoElement(id.clone()));
            };
            if judge_locks {
                self.judge_element(id, &map)?;
            }
            let key = string_of(map.get(self.txn, ORDER)).unwrap_or_default();
            let from = string_of(map.get(self.txn, LAYER)).unwrap_or_default();
            found.push((from, key, id.clone(), map));
        }
        found.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        let top = self.top_order(layer)?;
        let keys = order::n_between(top.as_deref(), None, found.len());
        for ((_, _, _, map), key) in found.into_iter().zip(keys.iter()) {
            map.insert(self.txn, LAYER, layer.to_string());
            map.insert(self.txn, ORDER, key.clone());
            self.stamp_element(&map);
        }
        if let Some(last) = keys.last() {
            self.tops.insert(layer.to_string(), Some(last.clone()));
        }
        Ok(())
    }

    fn element_ids_in_layer(&self, layer: &str) -> Result<Vec<String>> {
        let elements = self.elements()?;
        Ok(elements
            .iter(self.txn)
            .filter_map(|(eid, out)| match out {
                Out::YMap(map) if string_of(map.get(self.txn, LAYER)).as_deref() == Some(layer) => Some(eid.to_string()),
                _ => None,
            })
            .collect())
    }
}

/// The refusal of Merge Down from a paint layer onto a vector layer.
pub const PAINT_ONTO_VECTOR: &str = "A paint layer cannot merge onto a vector layer: pixels do not become shapes.";

/// The name of the paint layer the highlighter makes on a picture.
pub const HIGHLIGHTS_LAYER_NAME: &str = "Highlights";

/// The opacity of a Highlights layer made on bare canvas (normal blend).
pub const BARE_HIGHLIGHTS_OPACITY: f32 = 0.4;

/// "`stem` N" with the smallest N no layer is named.
pub fn free_layer_name(layers: &[RawLayer], stem: &str) -> String {
    (1..).map(|n| format!("{stem} {n}")).find(|name| !layers.iter().any(|l| &l.name == name)).expect("a free number")
}
