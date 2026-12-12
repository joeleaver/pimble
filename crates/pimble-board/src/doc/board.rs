//! [`Board`]: where a board lives in a yrs document, and the writes and
//! reads offered on it whole (each one transaction).

use super::*;

/// Where a board lives in a yrs document, and the origin its writes carry.
#[derive(Clone)]
pub struct Board {
    pub(super) doc: Doc,
    pub(super) root: MapRef,
    pub(super) path: Vec<Arc<str>>,
    origin: Option<Origin>,
}

impl Board {
    /// The board at `root[path[0]][path[1]]...` of `doc`. Intermediate maps
    /// are made by [`BoardTxn::create`]. `root` must be a root-level map of
    /// `doc` (as `NodeDoc::data_root` is): [`Board::watch`] observes it
    /// with a `pimble_crdt::RootWatch`, which panics on a nested map.
    pub fn new(doc: Doc, root: MapRef, path: &[&str]) -> Self {
        assert!(!path.is_empty(), "a board lives under a key");
        Self { doc, root, path: path.iter().map(|k| Arc::from(*k)).collect(), origin: None }
    }

    /// A board node's board: `data.board` (contract section 1).
    pub fn of_node(node: &NodeDoc) -> Self {
        Self::new(node.ydoc().clone(), node.data_root(), &[BOARD_KEY])
    }

    /// The board of a marked-up picture in a node's text:
    /// `data["board:<board_id>"]` (contract section 2).
    pub fn in_text(node: &NodeDoc, board_id: &str) -> Self {
        Self::new(node.ydoc().clone(), node.data_root(), &[&text_board_key(board_id)])
    }

    /// A board in a document of its own (root map `data`, key `board`), for
    /// tests, benches and tools that render a board's bytes.
    pub fn standalone() -> Self {
        let doc = Doc::with_options(yrs::Options { offset_kind: OffsetKind::Utf16, ..Default::default() });
        let root = doc.get_or_insert_map(pimble_crdt::ROOT_DATA);
        Self::new(doc, root, &[BOARD_KEY])
    }

    /// Every write through this handle carries `origin` (yrs
    /// `transact_mut_with`), which is what a per-person `UndoManager` tracks
    /// (contract section 4, "Undo is per person").
    pub fn with_origin(mut self, origin: impl Into<Origin>) -> Self {
        self.origin = Some(origin.into());
        self
    }

    pub fn doc(&self) -> &Doc {
        &self.doc
    }

    /// Whether the board has been created (here or by any peer).
    pub fn exists(&self) -> bool {
        let txn = self.doc.transact();
        self.board_map(&txn).is_some()
    }

    /// The board map, when it exists.
    pub fn board_map<T: ReadTxn>(&self, txn: &T) -> Option<MapRef> {
        let mut map = self.root.clone();
        for key in &self.path {
            match map.get(txn, key) {
                Some(Out::YMap(next)) => map = next,
                _ => return None,
            }
        }
        Some(map)
    }

    /// Run `f` in one write transaction (stamped with `stamp`) and answer
    /// its result with the update the transaction produced.
    pub fn edit<R>(&self, stamp: Stamp<'_>, f: impl FnOnce(&mut BoardTxn<'_, '_>) -> Result<R>) -> Edited<R> {
        let mut txn = match &self.origin {
            Some(origin) => self.doc.transact_mut_with(origin.clone()),
            None => self.doc.transact_mut(),
        };
        let board = self.board_map(&txn);
        let mut bt = BoardTxn { txn: &mut txn, location: self, board, stamp, tops: HashMap::new(), layer_cache: RefCell::new(None) };
        let result = f(&mut bt);
        txn.commit();
        let changed = *txn.before_state() != *txn.after_state() || !txn.delete_set().is_empty();
        let update = changed.then(|| txn.encode_update_v1());
        Edited { result, update }
    }

    /// Create the board: `v`, the markup shown, one layer "Layer 1" and no
    /// elements. Answers the first layer's id. On a board that exists it
    /// writes nothing and answers the bottom layer.
    pub fn create(&self, stamp: Stamp<'_>) -> Result<(String, Option<Vec<u8>>)> {
        self.edit(stamp, |t| t.create()).into_result()
    }

    /// Add one element (see [`BoardTxn::add_element`]).
    pub fn add_element(&self, stamp: Stamp<'_>, element: NewElement) -> Result<(String, Option<Vec<u8>>)> {
        self.edit(stamp, |t| t.add_element(element)).into_result()
    }

    /// Append points to a stroke being drawn (see [`BoardTxn::append_points`]).
    pub fn append_points(&self, stamp: Stamp<'_>, id: &str, points: &[[f32; 3]]) -> Result<Option<Vec<u8>>> {
        self.edit(stamp, |t| t.append_points(id, points)).into_result().map(|(_, u)| u)
    }

    pub fn delete_element(&self, stamp: Stamp<'_>, id: &str) -> Result<Option<Vec<u8>>> {
        self.edit(stamp, |t| t.delete_element(id)).into_result().map(|(_, u)| u)
    }

    /// Everything the renderer needs, read in one transaction.
    pub fn snapshot(&self) -> crate::BoardSnapshot {
        crate::BoardSnapshot::build(self.read())
    }

    /// The document as plain values (`None` when there is no board).
    pub fn read(&self) -> Option<RawBoard> {
        let txn = self.doc.transact();
        let board = self.board_map(&txn)?;
        Some(read_board(&txn, &board, true))
    }

    /// The board's own values and layers, and only the elements named in
    /// `ids` (each `None` when it is gone): what [`crate::BoardSnapshot::update`]
    /// re-reads after a change.
    pub fn read_some(&self, ids: &HashSet<String>) -> Option<(RawBoard, ChangedElements)> {
        let txn = self.doc.transact();
        let board = self.board_map(&txn)?;
        let raw = read_board(&txn, &board, false);
        let elements = match board.get(&txn, ELEMENTS) {
            Some(Out::YMap(map)) => map,
            _ => return Some((raw, ids.iter().map(|id| (id.clone(), None)).collect())),
        };
        let found = ids
            .iter()
            .map(|id| {
                let el = match elements.get(&txn, id) {
                    Some(Out::YMap(el)) => Some(read_element(&txn, id, &el)),
                    _ => None,
                };
                (id.clone(), el)
            })
            .collect();
        Some((raw, found))
    }

    /// The paint operations named in `ids` (each `None` when it is gone):
    /// what [`crate::BoardSnapshot::update`] re-reads after a stroke grows.
    pub fn read_paint_some(&self, ids: &HashSet<String>) -> Vec<(String, Option<crate::paint_ops::RawPaintOp>)> {
        let txn = self.doc.transact();
        let Some(board) = self.board_map(&txn) else {
            return ids.iter().map(|id| (id.clone(), None)).collect();
        };
        ids.iter()
            .map(|id| {
                let op = match board.get(&txn, &crate::paint_ops::paint_key(id)) {
                    Some(Out::YMap(map)) => Some(read_paint_op(&txn, id, &map)),
                    _ => None,
                };
                (id.clone(), op)
            })
            .collect()
    }

    /// Append points to a brush stroke being drawn (see
    /// [`BoardTxn::append_stroke`]).
    pub fn append_stroke(&self, stamp: Stamp<'_>, id: &str, points: &[crate::brush::BrushPoint]) -> Result<Option<Vec<u8>>> {
        self.edit(stamp, |t| t.append_stroke(id, points)).into_result().map(|(_, u)| u)
    }


    /// A per-person undo manager over this board (contract section 4): it
    /// tracks only transactions carrying this handle's origin (set one with
    /// [`Board::with_origin`]), so undo takes back my edits and never a
    /// collaborator's. `None` until the board exists. `options` carries the
    /// clock (`yrs::undo::Options::default()` on native targets; the browser
    /// supplies its own clock).
    pub fn undo_manager(&self, mut options: yrs::undo::Options<()>) -> Option<UndoManager<()>> {
        let board = {
            let txn = self.doc.transact();
            self.board_map(&txn)?
        };
        if let Some(origin) = &self.origin {
            options.tracked_origins.insert(origin.clone());
        }
        let mut manager = UndoManager::with_options(options);
        manager.expand_scope(&self.doc, &board);
        Some(manager)
    }

    /// Undo (or with `redo`, redo) one step of `manager`, answering the
    /// update to send: what the undo changed, as a diff from the state
    /// before it.
    pub fn undo(&self, manager: &mut UndoManager<()>, redo: bool) -> Option<Vec<u8>> {
        let before = self.doc.transact().state_vector();
        let done = if redo { manager.redo_blocking() } else { manager.undo_blocking() };
        if !done {
            return None;
        }
        // A diff from the state before, not a state-vector comparison: an
        // undo that only deletes does not move the state vector, and the
        // diff still carries its deletions.
        Some(self.doc.transact().encode_diff_v1(&before))
    }

    /// Everything this board's document has that a peer at `sv` lacks.
    pub fn diff_since(&self, sv: &StateVector) -> Vec<u8> {
        self.doc.transact().encode_diff_v1(sv)
    }
}
