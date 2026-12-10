//! Making a sheet node, and what formulas see: the other notes and nodes they read ([`AppBook`]).

use super::*;

// ── Making one ───────────────────────────────────────────────────────────

/// A row's "New Sheet": a sheet node under `parent_id`.
pub(crate) fn new_sheet(store: AppStore, store_id: StoreId, parent_id: NodeId, place: pimble_core::Place) {
    let recipe = match pimble_api::recipes::sheet("Sheet", None) {
        Ok(recipe) => recipe,
        Err(e) => {
            tracing::warn!("a new sheet could not be made: {e}");
            return;
        }
    };
    let (title, init) = NodeInit::of(recipe, None);
    store.send(BackendCommand::CreateNode { store_id, parent_id: Some(parent_id), title, init: Some(init), place });
}

// ── What formulas see ────────────────────────────────────────────────────

/// The engine's view of the world from pane `pane`: this node's tables from
/// the pane's own document, other notes' from the documents the sheets read
/// ([`reads`]), other nodes' titles and fields from their entries.
pub(super) struct AppBook {
    store: AppStore,
    pub(super) home: NodeRef,
    pub(super) snaps: HashMap<NodeRef, SheetsSnap>,
    /// Read notes whose tables cannot be read, and why.
    absent: HashMap<NodeRef, reads::Where>,
    /// The other notes its formulas read.
    pub(super) reads: Vec<NodeRef>,
    /// Untitled notes' shown labels (their first words), worked out once.
    labels: RefCell<HashMap<NodeRef, String>>,
    today: f64,
}

pub(super) fn node_ref(store_id: StoreId, node_id: NodeId) -> NodeRef {
    NodeRef { store: store_id, node: node_id }
}

/// Note `node`'s tables as this window holds them: a pane's (or an
/// embed's) copy, the freshest there is, else the copy the reads hold.
pub(super) fn read_sheets(node: &NodeRef) -> Option<SheetsSnap> {
    if let Some(live) = holders(node.store, node.node).into_iter().find_map(|slot| with_slot(slot, |s| s.sheets.read())) {
        return Some(live);
    }
    reads::sheets_of(node)
}

impl AppBook {
    fn new(store: AppStore, home: NodeRef, snap: SheetsSnap) -> Self {
        let mut snaps = HashMap::new();
        let mut absent = HashMap::new();
        let mut read_notes = Vec::new();
        let mut pending: Vec<NodeRef> = Vec::new();
        for f in formulas_of(&snap) {
            pending.extend(named_nodes(f));
        }
        snaps.insert(home, snap);
        // Other notes' tables, and the notes their formulas name, a few
        // hops deep (each read once).
        let mut hops = 0;
        while !pending.is_empty() && hops < 4 {
            let mut next = Vec::new();
            for node in pending.drain(..) {
                if snaps.contains_key(&node) || absent.contains_key(&node) {
                    continue;
                }
                read_notes.push(node);
                match reads::reach(store, &node) {
                    reads::Where::Read(at) => {
                        if let Some(s) = read_sheets(&at) {
                            for f in formulas_of(&s) {
                                next.extend(named_nodes(f));
                            }
                            snaps.insert(node, s);
                        } else {
                            reads::fetch(store, at);
                        }
                    }
                    other => {
                        absent.insert(node, other);
                    }
                }
            }
            pending = next;
            hops += 1;
        }
        // The nodes its cells link to show by title: fetch any not here yet
        // (`node_loaded` recomputes when one arrives).
        if let Some(home_snap) = snaps.get(&home) {
            let mut asked = std::collections::HashSet::new();
            for t in &home_snap.tables {
                for r in &t.rows {
                    for v in r.cells.values() {
                        if let Stored::Node(n) = v {
                            if store.get_node_signal(n.store, n.node).is_none() && asked.insert(*n) {
                                store.send(BackendCommand::GetNode { store_id: n.store, node_id: n.node });
                            }
                        }
                    }
                }
            }
        }
        let today = serial_of(chrono::Local::now().date_naive());
        Self { store, home, snaps, absent, reads: read_notes, labels: RefCell::new(HashMap::new()), today }
    }

    /// A note's name as the tree shows it: its title, or for an untitled
    /// note its first words (what a person reads there and types in a
    /// formula), and its parent.
    fn title(&self, node: &NodeRef) -> Option<(String, Option<NodeId>)> {
        let sig = self.store.get_node_signal(node.store, node.node)?;
        let (title, parent) = untracked(|| sig.with(|n| (n.metadata.title.clone(), n.parent_id)));
        if !title.is_empty() {
            return Some((title, parent));
        }
        let label = self
            .labels
            .borrow_mut()
            .entry(*node)
            .or_insert_with(|| untracked(|| sig.with(crate::state::entry_label)))
            .clone();
        Some((label, parent))
    }
}

impl Titles for AppBook {
    fn candidates(&self) -> Vec<NodeRef> {
        untracked(|| self.store.node_data.with(|m| m.keys().map(|(s, n)| node_ref(*s, *n)).collect()))
    }

    fn title_and_parent(&self, node: &NodeRef) -> Option<(String, Option<NodeRef>)> {
        self.title(node).map(|(title, parent)| (title, parent.map(|p| node_ref(node.store, p))))
    }
}

impl Book for AppBook {
    fn home(&self) -> NodeRef {
        self.home
    }

    fn sheets(&self, node: &NodeRef) -> Reach<'_> {
        if let Some(s) = self.snaps.get(node) {
            return Reach::Ready(s);
        }
        match self.absent.get(node) {
            Some(reads::Where::Deleted) => return Reach::Deleted,
            Some(reads::Where::NoAccess) => return Reach::NoAccess,
            Some(reads::Where::Missing) => return Reach::Missing,
            _ => {}
        }
        // Asked for (`AppBook::new`) and not here yet, or held but not
        // readable as a document yet.
        Reach::Loading
    }

    fn node(&self, node: &NodeRef) -> Option<NodeInfo> {
        let (title, parent) = self.title(node)?;
        let fields = self.store.get_node_signal(node.store, node.node).map(|sig| untracked(|| sig.with(|n| n.metadata.fields.clone()))).unwrap_or_default();
        Some(NodeInfo { title, fields, parent: parent.map(|p| node_ref(node.store, p)) })
    }

    fn find_nodes(&self, name_or_path: &str) -> Vec<NodeRef> {
        find_by_path(self, name_or_path)
    }

    fn display_name(&self, node: &NodeRef) -> String {
        shortest_path(self, node)
    }

    fn today(&self) -> f64 {
        self.today
    }
}

pub(super) fn book_for(store: AppStore, pane: PaneId) -> Option<AppBook> {
    book_in(store, current(pane))
}

pub(super) fn book_in(store: AppStore, slot: Slot) -> Option<AppBook> {
    let (home, snap) = with_slot(slot, |s| (node_ref(s.store_id, s.node_id), s.sheets.read()))?;
    Some(AppBook::new(store, home, snap))
}
