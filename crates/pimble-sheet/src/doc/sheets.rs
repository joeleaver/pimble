//! [`Sheets`]: where a node's tables live in a yrs document, and the writes
//! and reads offered on them whole (each one transaction).

use super::*;

/// Where a node's tables live in a yrs document, and the origin its writes
/// carry.
#[derive(Clone)]
pub struct Sheets {
    pub(super) doc: Doc,
    pub(super) root: MapRef,
    origin: Option<Origin>,
}

impl Sheets {
    /// The tables of a node: `data.sheets` (contract section 2). Sheet nodes
    /// and text nodes keep them in the same place.
    pub fn of_node(node: &NodeDoc) -> Self {
        Self { doc: node.ydoc().clone(), root: node.data_root(), origin: None }
    }

    /// Tables in a document of their own (root map `data`), for tests,
    /// benches and tools that read a document's bytes.
    pub fn standalone() -> Self {
        let doc = Doc::with_options(yrs::Options { offset_kind: OffsetKind::Utf16, ..Default::default() });
        let root = doc.get_or_insert_map(pimble_crdt::ROOT_DATA);
        Self { doc, root, origin: None }
    }

    /// Every write through this handle carries `origin` (yrs
    /// `transact_mut_with`), which is what a per-person `UndoManager` tracks.
    pub fn with_origin(mut self, origin: impl Into<Origin>) -> Self {
        self.origin = Some(origin.into());
        self
    }

    pub fn doc(&self) -> &Doc {
        &self.doc
    }

    /// Whether the node has at least one table (made here or by any peer).
    pub fn exists(&self) -> bool {
        let txn = self.doc.transact();
        !tables_of(&txn, &self.root).is_empty()
    }

    /// The node's `data` root, where the tables live beside other keys.
    pub fn root(&self) -> &MapRef {
        &self.root
    }

    /// The map of table `id`, when it exists.
    pub fn table_map<T: ReadTxn>(&self, txn: &T, id: &str) -> Option<MapRef> {
        match self.root.get(txn, &table_key(id)) {
            Some(Out::YMap(m)) => Some(m),
            _ => None,
        }
    }

    /// Run `f` in one write transaction and answer its result with the
    /// update the transaction produced.
    pub fn edit<R>(&self, f: impl FnOnce(&mut SheetsTxn<'_, '_>) -> Result<R>) -> Edited<R> {
        let mut txn = match &self.origin {
            Some(origin) => self.doc.transact_mut_with(origin.clone()),
            None => self.doc.transact_mut(),
        };
        let mut st = SheetsTxn { txn: &mut txn, location: self };
        let result = f(&mut st);
        txn.commit();
        let changed = *txn.before_state() != *txn.after_state() || !txn.delete_set().is_empty();
        let update = changed.then(|| txn.encode_update_v1());
        Edited { result, update }
    }

    /// Every table, read in one transaction (empty when there are none).
    /// Tables, columns and rows come in order (then id); an entry that is not
    /// shaped like one is skipped, and two tables or columns with one name
    /// (a merge can make them) are both read.
    pub fn read(&self) -> SheetsSnap {
        let txn = self.doc.transact();
        read_sheets(&txn, &self.root)
    }

    /// One table, when it exists.
    pub fn table(&self, id: &str) -> Option<TableSnap> {
        let txn = self.doc.transact();
        let t = self.table_map(&txn, id)?;
        Some(read_table(&txn, id, &t))
    }


    /// A per-person undo manager over the tables: it tracks only transactions
    /// carrying this handle's origin (set one with [`Sheets::with_origin`]),
    /// so undo takes back my edits and never a collaborator's. The scope is
    /// the whole `data` root, so use an origin of its own for sheet edits.
    pub fn undo_manager(&self, mut options: yrs::undo::Options<()>) -> UndoManager<()> {
        if let Some(origin) = &self.origin {
            options.tracked_origins.insert(origin.clone());
        }
        let mut manager = UndoManager::with_options(options);
        manager.expand_scope(&self.doc, &self.root);
        manager
    }

    /// Undo (or with `redo`, redo) one step of `manager`, answering the
    /// update to send: what the undo changed, as a diff from the state before.
    pub fn undo(&self, manager: &mut UndoManager<()>, redo: bool) -> Option<Vec<u8>> {
        let before = self.doc.transact().state_vector();
        let done = if redo { manager.redo_blocking() } else { manager.undo_blocking() };
        if !done {
            return None;
        }
        // A diff, not a state-vector comparison: an undo that only deletes
        // does not move the state vector.
        Some(self.doc.transact().encode_diff_v1(&before))
    }

    /// Everything this document has that a peer at `sv` lacks.
    pub fn diff_since(&self, sv: &StateVector) -> Vec<u8> {
        self.doc.transact().encode_diff_v1(sv)
    }
}
