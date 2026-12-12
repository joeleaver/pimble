//! [`BoardTxn`], the write transaction on a board, its layers read as a
//! tree for the judgements of a write, and the board's own values.

use super::*;

/// A write transaction on a board. Every write checks what it needs before
/// it writes, so a refused write changes nothing.
///
/// **Locks** (contract section 5) are judged here, for every caller: an
/// element that is locked, or drawn in a locked layer, takes no edit of its
/// geometry, text, style, place or membership, and is not deleted; a locked
/// layer takes no new elements and is neither deleted nor merged away. What
/// stays open on a locked thing: its lock (an element's own lock, while its
/// layer is not locked), what it means (notes and fields: a locked picture
/// can still be described), and a layer's name, visibility, opacity and
/// place among the layers.
pub struct BoardTxn<'a, 'doc> {
    pub(super) txn: &'a mut TransactionMut<'doc>,
    pub(super) location: &'a Board,
    pub(super) board: Option<MapRef>,
    pub(super) stamp: Stamp<'a>,
    /// The top `order` per layer, found once per transaction and kept up to
    /// date as elements are added, so adding many elements in one
    /// transaction is not quadratic.
    pub(super) tops: HashMap<String, Option<String>>,
    /// The layers read as a tree, until a layer is written.
    pub(super) layer_cache: RefCell<Option<Rc<Layers>>>,
}

/// A board's layers as stored and read as a tree, for the judgements of a
/// write.
pub(super) struct Layers {
    pub(super) raw: Vec<RawLayer>,
    pub(super) tree: LayerTree,
}

impl Layers {
    /// The entry of layer `id`.
    pub(super) fn entry(&self, id: &str) -> Option<usize> {
        self.tree.entries.iter().position(|e| self.raw[e.index].id == id)
    }

    pub(super) fn raw_of(&self, entry: usize) -> &RawLayer {
        &self.raw[self.tree.entries[entry].index]
    }

    pub(super) fn id(&self, entry: usize) -> &str {
        &self.raw_of(entry).id
    }

    pub(super) fn locked_layer(&self, entry: usize) -> LockedLayer {
        let l = self.raw_of(entry);
        LockedLayer { id: l.id.clone(), name: l.name.clone() }
    }

    /// The lock that guards `entry` (its own, or a group's above it).
    pub(super) fn locked(&self, entry: usize) -> Option<LockedLayer> {
        self.tree.entries[entry].locked_by.map(|by| self.locked_layer(by))
    }

    /// Whether new elements may go into `entry`: a vector layer, not locked.
    pub(super) fn judge_new_into(&self, entry: usize) -> Result<()> {
        let e = &self.tree.entries[entry];
        if !e.kind.is_vector() {
            return Err(BoardError::NotAVectorLayer { id: self.id(entry).to_string(), kind: e.kind.clone() });
        }
        match self.locked(entry) {
            Some(locked) => Err(BoardError::LayerLocked(locked)),
            None => Ok(()),
        }
    }

    /// The ids and orders of the layers in group `parent` (top level when
    /// `None`), bottom to top.
    pub(super) fn sibling_orders(&self, parent: Option<usize>) -> Vec<(String, String)> {
        let list = match parent {
            Some(p) => &self.tree.entries[p].children,
            None => &self.tree.roots,
        };
        list.iter().map(|at| (self.id(*at).to_string(), self.raw_of(*at).order.clone())).collect()
    }

    /// The group a layer placed at `placement` goes into: where the layer
    /// the placement names is, else `parent` (`Some(None)` top level, `None`
    /// where `moving` is now, top level for a new layer). Refused when
    /// `parent` names no group, or disagrees with the named layer's place.
    pub(super) fn target_parent(&self, moving: Option<usize>, parent: Option<Option<&str>>, placement: &Placement) -> Result<Option<usize>> {
        let named = match parent {
            Some(Some(pid)) => {
                let p = self.entry(pid).ok_or_else(|| BoardError::NoLayer(pid.to_string()))?;
                if !self.tree.entries[p].kind.is_group() {
                    return Err(BoardError::Invalid("Layers go only into a group.".into()));
                }
                Some(Some(p))
            }
            Some(None) => Some(None),
            None => None,
        };
        match placement {
            Placement::Above(other) | Placement::Below(other) => {
                let o = self.entry(other).ok_or_else(|| BoardError::NoLayer(other.clone()))?;
                let there = self.tree.entries[o].parent;
                if named.is_some_and(|p| p != there) {
                    return Err(BoardError::Invalid("That layer is not in that group.".into()));
                }
                Ok(there)
            }
            Placement::Top | Placement::Bottom => Ok(match named {
                Some(p) => p,
                None => moving.and_then(|m| self.tree.entries[m].parent),
            }),
        }
    }
}

impl<'a, 'doc> BoardTxn<'a, 'doc> {
    // ── The board ────────────────────────────────────────────────────────

    /// See [`Board::create`].
    pub fn create(&mut self) -> Result<String> {
        if self.board.is_some() {
            return self.bottom_layer().ok_or(BoardError::LastLayer);
        }
        // Intermediate maps (`boards` for a picture in text).
        let mut map = self.location.root.clone();
        let path = self.location.path.clone();
        for key in &path {
            map = match map.get(self.txn, key) {
                Some(Out::YMap(next)) => next,
                _ => map.insert(self.txn, key.clone(), MapPrelim::default()),
            };
        }
        let board = map;
        board.insert(self.txn, V, Any::from(VERSION));
        board.insert(self.txn, MARKUP_VISIBLE, true);
        let layers: MapRef = board.insert(self.txn, LAYERS, MapPrelim::default());
        board.insert(self.txn, ELEMENTS, MapPrelim::default());
        let id = new_id();
        insert_layer(self.txn, &layers, &id, FIRST_LAYER_NAME, &order::after(None));
        self.board = Some(board);
        self.stamp_board();
        Ok(id)
    }

    pub(super) fn board(&self) -> Result<MapRef> {
        self.board.clone().ok_or(BoardError::NoBoard)
    }

    /// Make this board a copy of `raw` (another board read whole,
    /// [`Board::read`]): its layers and elements with their ids, orders,
    /// styles, text, authors and timestamps, its page and its markup switch.
    /// The marks of a picture in text copied to another node, or to a new
    /// canvas node ("Convert to Node"), keep saying who made them
    /// (contract section 6: the name is stamped, not looked up). Refused
    /// when this board exists already: a copy is a new board.
    pub fn copy_from(&mut self, raw: &RawBoard) -> Result<()> {
        if self.board.is_some() {
            return Err(BoardError::Invalid("a canvas is copied only into a new one".into()));
        }
        let mut map = self.location.root.clone();
        let path = self.location.path.clone();
        for key in &path {
            map = match map.get(self.txn, key) {
                Some(Out::YMap(next)) => next,
                _ => map.insert(self.txn, key.clone(), MapPrelim::default()),
            };
        }
        let board = map;
        board.insert(self.txn, V, Any::from(VERSION));
        board.insert(self.txn, MARKUP_VISIBLE, raw.markup_visible);
        let layers: MapRef = board.insert(self.txn, LAYERS, MapPrelim::default());
        let elements: MapRef = board.insert(self.txn, ELEMENTS, MapPrelim::default());
        self.board = Some(board);
        if let Some(page) = &raw.page {
            self.set_page(Some(page))?;
        }
        if let Some(scale) = &raw.scale {
            self.set_scale(Some(scale))?;
        }
        if raw.layers.is_empty() {
            insert_layer(self.txn, &layers, &new_id(), FIRST_LAYER_NAME, &order::after(None));
        }
        for layer in &raw.layers {
            insert_layer(self.txn, &layers, &layer.id, &layer.name, &layer.order);
            if let Some(Out::YMap(map)) = layers.get(self.txn, &layer.id) {
                map.insert(self.txn, VISIBLE, layer.visible);
                map.insert(self.txn, LOCKED, layer.locked);
                map.insert(self.txn, OPACITY, layer.opacity as f64);
                if !layer.kind.is_vector() {
                    map.insert(self.txn, KIND, layer.kind.as_str().to_string());
                }
                if let Some(blend) = layer.blend {
                    map.insert(self.txn, BLEND, blend.as_str());
                }
                if let Some(parent) = &layer.parent {
                    map.insert(self.txn, PARENT, parent.clone());
                }
                if let Some(clip) = &layer.clip {
                    map.insert(self.txn, LAYER_CLIP, clip.clone());
                }
                if layer.blur > 0.0 {
                    map.insert(self.txn, LAYER_BLUR, layer.blur as f64);
                }
                if layer.feather > 0.0 {
                    map.insert(self.txn, LAYER_FEATHER, layer.feather as f64);
                }
                copy_meaning(self.txn, &map, layer.note.as_deref(), &layer.fields);
            }
        }
        for e in &raw.elements {
            write_raw_element(self.txn, &elements, e);
        }
        if let Some(board) = self.board.clone() {
            for sym in &raw.symbols {
                write_raw_symbol(self.txn, &board, sym);
            }
        }
        if let Some(board) = self.board.clone() {
            for op in &raw.paint {
                let map: MapRef = board.insert(self.txn, crate::paint_ops::paint_key(&op.id), MapPrelim::default());
                write_paint_op(self.txn, &map, op);
            }
        }
        if let (Some(by), Some(at)) = (&raw.edited_by, &raw.edited_at) {
            if let Some(board) = self.board.clone() {
                board.insert(self.txn, EDITED_BY, author_any(by));
                board.insert(self.txn, EDITED_AT, at.clone());
            }
        }
        Ok(())
    }


    fn sub(&self, key: &str) -> Result<MapRef> {
        let board = self.board()?;
        match board.get(self.txn, key) {
            Some(Out::YMap(map)) => Ok(map),
            _ => Err(BoardError::NoBoard),
        }
    }

    pub(super) fn layers(&self) -> Result<MapRef> {
        self.sub(LAYERS)
    }

    pub(super) fn elements(&self) -> Result<MapRef> {
        self.sub(ELEMENTS)
    }

    pub(super) fn stamp_board(&mut self) {
        if let (Some(board), Some(author)) = (self.board.clone(), self.stamp.author) {
            board.insert(self.txn, EDITED_BY, author_any(author));
            board.insert(self.txn, EDITED_AT, self.stamp.now.to_string());
        }
    }

    /// The markup toggle (contract section 5): off hides every element that
    /// is not a picture, for everyone.
    pub fn set_markup_visible(&mut self, visible: bool) -> Result<()> {
        let board = self.board()?;
        board.insert(self.txn, MARKUP_VISIBLE, visible);
        self.stamp_board();
        Ok(())
    }

    /// Give the board a page, or with `None` make it infinite again.
    pub fn set_page(&mut self, page: Option<&Page>) -> Result<()> {
        let board = self.board()?;
        match page {
            Some(page) => {
                let mut m = rect_fields(&page.rect);
                if let Some(fill) = page.fill {
                    m.insert("fill".into(), Any::String(fill.to_hex().into()));
                }
                board.insert(self.txn, PAGE, Any::Map(Arc::new(m)));
            }
            None => {
                board.remove(self.txn, PAGE);
            }
        }
        self.stamp_board();
        Ok(())
    }

    /// Give the board a scale (docs/MEASURE_CONTRACT.md section 1), or with
    /// `None` take it away. Written whole, one value: two people setting
    /// scales end with one of them. Refused when it is not finite and
    /// positive.
    pub fn set_scale(&mut self, scale: Option<&crate::measure::Scale>) -> Result<()> {
        let board = self.board()?;
        match scale {
            Some(scale) => {
                if !scale.is_valid() {
                    return Err(BoardError::Invalid("a scale needs a positive number of board units per unit".into()));
                }
                board.insert(self.txn, SCALE, scale_any(scale));
            }
            None => {
                board.remove(self.txn, SCALE);
            }
        }
        self.stamp_board();
        Ok(())
    }
}
