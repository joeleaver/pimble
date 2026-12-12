//! Symbols and scatters (docs/DRAWING_WAVE6_CONTRACT.md section 2).

use super::*;

impl<'a, 'doc> BoardTxn<'a, 'doc> {
    pub(super) fn symbol_map(&self, symbol: &str) -> Result<MapRef> {
        match self.board()?.get(self.txn, &crate::scatter::symbol_key(symbol)) {
            Some(Out::YMap(map)) => Ok(map),
            _ => Err(BoardError::Invalid(format!("This canvas has no symbol {symbol}."))),
        }
    }

    fn symbol_elements(&self, symbol: &str) -> Result<MapRef> {
        match self.symbol_map(symbol)?.get(self.txn, ELEMENTS) {
            Some(Out::YMap(map)) => Ok(map),
            _ => Err(BoardError::Invalid(format!("This canvas has no symbol {symbol}."))),
        }
    }

    /// A new, empty symbol named `name` ("Symbol N" when empty); answers its
    /// id. Its key and its `elements` map are made together, in this
    /// transaction.
    pub fn create_symbol(&mut self, name: &str) -> Result<String> {
        let board = self.board()?;
        let name = match name.trim() {
            "" => {
                let taken: HashSet<String> = read_symbols(self.txn, &board).into_iter().map(|s| s.name).collect();
                (1..).map(|n| format!("Symbol {n}")).find(|n| !taken.contains(n)).unwrap_or_default()
            }
            n => n.to_string(),
        };
        let id = new_id();
        let map: MapRef = board.insert(self.txn, crate::scatter::symbol_key(&id), MapPrelim::default());
        map.insert(self.txn, NAME, name);
        map.insert(self.txn, CREATED_AT, self.stamp.now.to_string());
        if let Some(author) = self.stamp.author {
            map.insert(self.txn, AUTHOR, author_any(author));
        }
        map.insert(self.txn, ELEMENTS, MapPrelim::default());
        Ok(id)
    }

    /// Symbol `sym` (read from another canvas) written here under its own
    /// id, unless this canvas has it already: what copying a scatter
    /// between canvases brings along. Answers whether it was written.
    pub fn adopt_symbol(&mut self, sym: &crate::scatter::RawSymbol) -> Result<bool> {
        if self.symbol_map(&sym.id).is_ok() {
            return Ok(false);
        }
        let board = self.board()?;
        write_raw_symbol(self.txn, &board, sym);
        Ok(true)
    }

    pub fn rename_symbol(&mut self, symbol: &str, name: &str) -> Result<()> {
        let map = self.symbol_map(symbol)?;
        if name.trim().is_empty() {
            return Err(BoardError::Invalid("A symbol needs a name.".into()));
        }
        map.insert(self.txn, NAME, name.trim().to_string());
        Ok(())
    }

    /// Delete a symbol's definition: the scatters naming it draw nothing
    /// (and draw again if undo brings it back).
    pub fn delete_symbol(&mut self, symbol: &str) -> Result<()> {
        self.symbol_map(symbol)?;
        self.board()?.remove(self.txn, &crate::scatter::symbol_key(symbol));
        Ok(())
    }

    /// Add `element` to symbol `symbol`'s definition (symbol space), on top.
    pub(super) fn add_to_symbol(&mut self, symbol: &str, element: NewElement) -> Result<String> {
        if matches!(element.kind, Kind::Scatter | Kind::Connector | Kind::Card | Kind::Spotlight) {
            return Err(BoardError::Invalid(crate::scatter::SCATTER_IN_SYMBOL.into()));
        }
        if element.kind.is_stroke() != matches!(element.geom, Geom::Stroke) {
            return Err(BoardError::Invalid(format!("a {} takes {}", element.kind, if element.kind.is_stroke() { "stroke geometry" } else { "geometry of its own" })));
        }
        judge_geom(&element.kind, &element.geom)?;
        let els = self.symbol_elements(symbol)?;
        let top = els
            .iter(self.txn)
            .filter_map(|(_, out)| match out {
                Out::YMap(m) => string_of(m.get(self.txn, ORDER)),
                _ => None,
            })
            .max();
        let key = order::after(top.as_deref());
        Ok(self.insert_element(&els, None, key, &element))
    }

    /// A new scatter of `symbol` with `placements` (in board units), in
    /// `layer` (the top layer that takes elements when `None`), with an
    /// optional tint over all of it; answers its id. One chunk per
    /// [`crate::scatter::CHUNK_PLACEMENTS`].
    pub fn add_scatter(&mut self, layer: Option<&str>, symbol: &str, placements: &[crate::scatter::Placement], tint: Option<Color>) -> Result<String> {
        self.symbol_map(symbol)?;
        if placements.len() > crate::scatter::MAX_PLACEMENTS {
            return Err(BoardError::Invalid(crate::scatter::TOO_MANY.into()));
        }
        let layer = self.layer_for_new(layer)?;
        let key = self.order_for_new(&layer, None)?;
        let mut element = NewElement::new(Kind::Scatter, Geom::Scatter).with_scatter(Some(Arc::new(crate::scatter::RawScatter::of(symbol, placements))));
        element.style.tint = tint;
        let elements = self.elements()?;
        Ok(self.insert_element(&elements, Some(&layer), key, &element))
    }

    /// Append placements to scatter `id` (a stamp stroke growing): one
    /// chunk per [`crate::scatter::CHUNK_PLACEMENTS`]. Like a stroke's
    /// points, appending does not stamp `edited_by`.
    pub fn append_placements(&mut self, id: &str, placements: &[crate::scatter::Placement]) -> Result<()> {
        let map = self.editable(id)?;
        let array = match (string_of(map.get(self.txn, KIND)).as_deref(), map.get(self.txn, GEOM)) {
            (Some("scatter"), Some(Out::YArray(array))) => array,
            _ => return Err(BoardError::Invalid(format!("element {id} is not a scatter"))),
        };
        let have: usize = array
            .iter(self.txn)
            .map(|c| match c {
                Out::Any(Any::Buffer(b)) => b.len() / crate::scatter::PLACEMENT_BYTES,
                _ => 0,
            })
            .sum();
        if have + placements.len() > crate::scatter::MAX_PLACEMENTS {
            return Err(BoardError::Invalid(crate::scatter::TOO_MANY.into()));
        }
        for chunk in crate::scatter::chunked(placements) {
            array.push_back(self.txn, Any::Buffer(crate::scatter::pack(chunk).into()));
        }
        Ok(())
    }

    /// Scatter `id` draws symbol `symbol` from now on.
    pub fn set_scatter_symbol(&mut self, id: &str, symbol: &str) -> Result<()> {
        let map = self.editable(id)?;
        if string_of(map.get(self.txn, KIND)).as_deref() != Some("scatter") {
            return Err(BoardError::Invalid(format!("element {id} is not a scatter")));
        }
        self.symbol_map(symbol)?;
        map.insert(self.txn, SYMBOL, symbol.to_string());
        self.stamp_element(&map);
        Ok(())
    }

    /// Make a symbol of elements `ids` (with their groups' and frames'
    /// members), in this one transaction (one undo). Their copies become the
    /// symbol's definition, in symbol space: (0, 0) is the middle of what
    /// they cover. Unless `keep`, the elements are deleted and replaced by
    /// one scatter with one placement where they were, in the layer of the
    /// topmost, so the canvas looks the same; with `keep` they stay and
    /// nothing else is added. Refused, writing nothing: no ids, an id that
    /// names nothing, a locked element (unless `keep`), a scatter,
    /// connector, node card or spotlight among them.
    pub fn make_symbol(&mut self, ids: &[String], name: &str, keep: bool) -> Result<MadeSymbol> {
        let snapshot = self.snapshot_now()?;
        let mut chosen: Vec<usize> = Vec::new();
        let mut seen = HashSet::new();
        let mut stack: Vec<String> = ids.to_vec();
        while let Some(id) = stack.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            let e = snapshot.get(&id).ok_or_else(|| BoardError::NoElement(id.clone()))?;
            if matches!(e.raw.kind, Kind::Scatter | Kind::Connector | Kind::Card | Kind::Spotlight) {
                return Err(BoardError::Invalid(crate::scatter::SCATTER_IN_SYMBOL.into()));
            }
            if !keep {
                let map = self.element(&id)?;
                self.judge_element(&id, &map)?;
            }
            chosen.push(snapshot.elements.iter().position(|x| x.raw.id == id).unwrap_or(0));
            for m in &snapshot.elements {
                if m.parent.as_deref() == Some(id.as_str()) {
                    stack.push(m.raw.id.clone());
                }
            }
        }
        if chosen.is_empty() {
            return Err(BoardError::Invalid(crate::scatter::NO_SYMBOL_ELEMENTS.into()));
        }
        chosen.sort_unstable();
        // What the top-level ones cover.
        let in_set: HashSet<&str> = chosen.iter().map(|i| snapshot.elements[*i].raw.id.as_str()).collect();
        let tops: Vec<usize> = chosen.iter().copied().filter(|i| snapshot.elements[*i].parent.as_deref().is_none_or(|p| !in_set.contains(p))).collect();
        let bounds = tops
            .iter()
            .map(|i| &snapshot.elements[*i])
            .filter(|e| e.has_extent)
            .map(|e| e.bounds)
            .reduce(|a, b| a.union(&b))
            .ok_or_else(|| BoardError::Invalid(crate::scatter::NO_SYMBOL_ELEMENTS.into()))?;
        let c = bounds.center();
        let symbol = self.create_symbol(name)?;
        let els = self.symbol_elements(&symbol)?;
        let fresh: HashMap<String, String> = chosen.iter().map(|i| (snapshot.elements[*i].raw.id.clone(), new_id())).collect();
        for (k, i) in chosen.iter().enumerate() {
            let e = &snapshot.elements[*i];
            let mut raw = e.raw.clone();
            raw.id = fresh[&raw.id].clone();
            raw.layer = String::new();
            raw.order = format!("a{k:06}");
            raw.locked = false;
            let top = tops.contains(i);
            raw.parent = if top { None } else { e.parent.as_ref().and_then(|p| fresh.get(p)).cloned() };
            if top {
                // A member of something left out is placed as it was drawn.
                let world = e.world;
                let mut t = raw.transform;
                if e.parent.is_some() && !world.is_identity() {
                    let pivot = e.pivot_bounds;
                    let own = crate::snapshot::own_affine(&t, pivot);
                    let parent = world.pre_concat(own.invert().unwrap_or_default());
                    t.tx += parent.tx;
                    t.ty += parent.ty;
                }
                t.tx -= c.x;
                t.ty -= c.y;
                raw.transform = t;
            }
            raw.style.along = raw.style.along.as_ref().and_then(|a| fresh.get(a)).cloned();
            write_raw_element(self.txn, &els, &raw);
        }
        if keep {
            return Ok(MadeSymbol { symbol, instance: None });
        }
        let top = &snapshot.elements[*tops.last().expect("one top")];
        let layer = top.layer.clone();
        let deleted: Vec<String> = chosen.iter().map(|i| snapshot.elements[*i].raw.id.clone()).collect();
        for id in &deleted {
            self.remove_element(id)?;
        }
        self.tops.remove(&layer);
        // Where the topmost of them was in the drawing order.
        let key = top.raw.order.clone();
        let instance = self.add_scatter_in(&layer, key, &symbol, &[crate::scatter::Placement::at(c.x, c.y)])?;
        Ok(MadeSymbol { symbol, instance: Some(instance) })
    }

    /// [`BoardTxn::add_scatter`] into `layer` as it is (the layer the
    /// elements it replaces were in, locked or not).
    fn add_scatter_in(&mut self, layer: &str, key: String, symbol: &str, placements: &[crate::scatter::Placement]) -> Result<String> {
        let element = NewElement::new(Kind::Scatter, Geom::Scatter).with_scatter(Some(Arc::new(crate::scatter::RawScatter::of(symbol, placements))));
        let elements = self.elements()?;
        Ok(self.insert_element(&elements, Some(layer), key, &element))
    }

    /// Fill closed element `shape` with placements of `symbol` ("Scatter in
    /// Shape"): one new scatter just above the shape, in its layer (or in
    /// `layer` when given). Refused with a sentence when the shape is not
    /// closed, nothing fits, or too much would.
    pub fn scatter_in_shape(&mut self, shape: &str, symbol: &str, fill: &crate::scatter::RegionFill, layer: Option<&str>) -> Result<String> {
        let snapshot = self.snapshot_now()?;
        let e = snapshot.get(shape).ok_or_else(|| BoardError::NoElement(shape.to_string()))?;
        let region = crate::clip::Clip::of(e).ok_or_else(|| BoardError::Invalid(crate::scatter::NEEDS_CLOSED_SHAPE.into()))?;
        self.scatter_in_region(&region, symbol, fill, Some(layer.unwrap_or(&e.layer)), layer.is_none().then_some(shape)).map(|(id, _)| id)
    }

    /// Fill `region` (board units) with placements of `symbol`: a new
    /// scatter in `layer` (the top layer that takes elements when `None`),
    /// just above element `above` when given. Answers its id and how many
    /// placements it holds.
    pub fn scatter_in_region(&mut self, region: &crate::clip::Clip, symbol: &str, fill: &crate::scatter::RegionFill, layer: Option<&str>, above: Option<&str>) -> Result<(String, usize)> {
        self.symbol_map(symbol)?;
        let placements = crate::scatter::fill_region(region, fill).map_err(BoardError::Invalid)?;
        let layer = self.layer_for_new(layer)?;
        let placement = above.map(|a| Placement::Above(a.to_string()));
        let key = self.order_for_new(&layer, placement.as_ref())?;
        let element = NewElement::new(Kind::Scatter, Geom::Scatter).with_scatter(Some(Arc::new(crate::scatter::RawScatter::of(symbol, &placements))));
        let elements = self.elements()?;
        Ok((self.insert_element(&elements, Some(&layer), key, &element), placements.len()))
    }
}
