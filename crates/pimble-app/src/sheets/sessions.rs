//! Which panes and embeds hold which documents, opening and letting go of them, and the updates between them and the backend.

use super::*;

/// The panes showing a slot's tables.
pub(super) fn slot_panes(slot: Slot) -> Vec<PaneId> {
    match slot {
        Slot::Pane(pane) => vec![pane],
        Slot::Embed(s, n) => EMBEDS.with(|e| e.borrow().get(&(s, n)).map(|x| x.panes.iter().copied().collect()).unwrap_or_default()),
    }
}

/// The sheet nodes pane `pane`'s text embeds that this window holds.
pub(super) fn embeds_in(pane: PaneId) -> Vec<(StoreId, NodeId)> {
    let mut out: Vec<(StoreId, NodeId)> = EMBEDS.with(|e| e.borrow().iter().filter(|(_, x)| x.panes.contains(&pane)).map(|(k, _)| *k).collect());
    out.sort_by_key(|(s, n)| (s.0, n.0));
    out
}

/// Aim pane `pane`'s table actions at the slot holding `table` (its own
/// session for `None` or a table of its own).
pub(crate) fn aim(pane: PaneId, table: Option<&str>) {
    let slot = table
        .filter(|t| !with_session(pane, |s| s.sheets.table(t).is_some()).unwrap_or(false))
        .and_then(|t| embeds_in(pane).into_iter().find(|(s, n)| with_slot(Slot::Embed(*s, *n), |x| x.sheets.table(t).is_some()).unwrap_or(false)))
        .map(|(s, n)| Slot::Embed(s, n))
        .unwrap_or(Slot::Pane(pane));
    AIM.with(|a| a.borrow_mut()[pane.index()] = Some(slot));
}

/// Where pane `pane`'s table actions go now.
pub(super) fn current(pane: PaneId) -> Slot {
    let aimed = AIM.with(|a| a.borrow()[pane.index()]);
    match aimed {
        Some(slot @ Slot::Embed(s, n)) if embeds_in(pane).contains(&(s, n)) => slot,
        _ => Slot::Pane(pane),
    }
}

/// Whether `table` is a table of pane `pane`'s own node (not of a sheet
/// node its text embeds).
pub(crate) fn is_own_table(pane: PaneId, table: &str) -> bool {
    with_session(pane, |s| s.sheets.table(table).is_some()).unwrap_or(false)
}

/// Every slot holding node `node_id`'s document in this window.
pub(super) fn holders(store_id: StoreId, node_id: NodeId) -> Vec<Slot> {
    let mut out: Vec<Slot> = panes_holding(store_id, node_id).into_iter().map(Slot::Pane).collect();
    if EMBEDS.with(|e| e.borrow().contains_key(&(store_id, node_id))) {
        out.push(Slot::Embed(store_id, node_id));
    }
    out
}

/// Whether this window holds node `node_id` as a sheet embedded in text
/// (counted with the panes holding nodes, `AppStore::is_editing`).
pub(crate) fn embed_holds(store_id: StoreId, node_id: NodeId) -> bool {
    EMBEDS.with(|e| e.borrow().contains_key(&(store_id, node_id)))
}

thread_local! {
    /// Sheet nodes asked for (`GetNode`) to be embedded once they arrive.
    pub(super) static EMBED_ASKED: RefCell<std::collections::HashSet<(StoreId, NodeId)>> = RefCell::new(std::collections::HashSet::new());
    /// The backend's answers to those: an embedded node's document, until
    /// `sync_embeds` opens its session from it.
    pub(super) static EMBED_ARRIVED: RefCell<HashMap<(StoreId, NodeId), Vec<u8>>> = RefCell::new(HashMap::new());
}

/// The sheet nodes the panes' texts embed, held: a session opened for each
/// newly embedded node (from a pane's copy, else from the backend's answer
/// with the node, asked for once), subscribed unless held already; and let
/// go of when no text embeds it.
pub(crate) fn sync_embeds(store: AppStore) {
    let mut wanted: HashMap<(StoreId, NodeId), std::collections::HashSet<PaneId>> = HashMap::new();
    for pane in PaneId::ALL {
        if holds_text(pane) {
            for node in in_text::embedded_nodes(pane) {
                wanted.entry(node).or_default().insert(pane);
            }
        }
    }
    let mut touched: std::collections::HashSet<PaneId> = std::collections::HashSet::new();
    // Let go of what no text embeds.
    let gone: Vec<(StoreId, NodeId)> = EMBEDS.with(|e| e.borrow().keys().filter(|k| !wanted.contains_key(k)).copied().collect());
    for key in gone {
        let Some(x) = EMBEDS.with(|e| e.borrow_mut().remove(&key)) else { continue };
        touched.extend(x.panes.iter().copied());
    }
    for (key, panes) in wanted {
        let held = EMBEDS.with(|e| {
            let mut e = e.borrow_mut();
            match e.get_mut(&key) {
                Some(x) => {
                    if x.panes != panes {
                        touched.extend(x.panes.symmetric_difference(&panes).copied());
                        x.panes = panes.clone();
                    }
                    true
                }
                None => false,
            }
        });
        if held {
            continue;
        }
        // A pane showing the sheet node has the freshest copy, then the
        // backend's answer to the ask.
        let sibling = panes_holding(key.0, key.1).into_iter().find_map(|p| with_session(p, |s| s.doc.save()));
        let arrived = EMBED_ARRIVED.with(|a| a.borrow_mut().remove(&key));
        let Some(bytes) = sibling.or(arrived) else {
            if EMBED_ASKED.with(|a| a.borrow_mut().insert(key)) {
                store.send(BackendCommand::GetNode { store_id: key.0, node_id: key.1 });
            }
            continue;
        };
        EMBED_ASKED.with(|a| a.borrow_mut().remove(&key));
        let Ok(doc) = NodeDoc::load(&bytes) else { continue };
        let sheets = Sheets::of_node(&doc).with_origin(format!("pimble-sheet-embed-{}", key.1));
        let undo = sheets.undo_manager(undo_options());
        let session = Session { store_id: key.0, node_id: key.1, doc, sheets, undo, in_text: false, reads: Vec::new() };
        touched.extend(panes.iter().copied());
        EMBEDS.with(|e| e.borrow_mut().insert(key, Embedded { session, panes }));
        request_reconcile_slot(store, Slot::Embed(key.0, key.1));
    }
    for pane in touched {
        recompute(store, pane);
    }
}

/// The connection came back (or `only` was heard again after a gap):
/// every embedded sheet node (of that store) reconciles.
pub(crate) fn embeds_reconnected(store: AppStore, only: Option<StoreId>) {
    let keys: Vec<(StoreId, NodeId)> = EMBEDS.with(|e| e.borrow().keys().copied().collect());
    for (s, n) in keys.into_iter().filter(|(s, _)| only.is_none_or(|o| o == *s)) {
        request_reconcile_slot(store, Slot::Embed(s, n));
    }
}

/// The panes holding node `node_id`'s tables, as a sheet node or in text.
pub(super) fn panes_holding(store_id: StoreId, node_id: NodeId) -> Vec<PaneId> {
    PaneId::ALL
        .into_iter()
        .filter(|pane| with_session(*pane, |s| (s.store_id, s.node_id) == (store_id, node_id)).unwrap_or(false))
        .collect()
}

/// Whether pane `pane` holds a note's sheets in text.
pub(crate) fn holds_text(pane: PaneId) -> bool {
    with_session(pane, |s| s.in_text).unwrap_or(false)
}

pub(super) fn origin(pane: PaneId) -> String {
    format!("pimble-sheet-pane-{}", pane.index())
}

pub(super) fn undo_options() -> yrs::undo::Options<()> {
    // One edit is one undo step: a cell committed, a column changed.
    // Spelled out: the browser build of yrs has no default clock.
    yrs::undo::Options {
        capture_timeout_millis: 0,
        tracked_origins: Default::default(),
        capture_transaction: None,
        timestamp: std::sync::Arc::new(|| crate::boards::now_ms() as u64),
        init_undo_stack: Vec::new(),
        init_redo_stack: Vec::new(),
    }
}

/// Show sheet node `node_id` in pane `pane`.
pub(crate) fn start(store: AppStore, pane: PaneId, store_id: StoreId, node_id: NodeId, content: &[u8]) {
    crate::editor::stop_editing(store, pane);
    crate::boards::stop(store, pane);
    stop(store, pane);
    open(store, pane, store_id, node_id, content, false);
}

/// Pane `pane`'s editor opened note `node_id` from `content`: hold its
/// document for the sheets in its text.
pub(crate) fn text_opened(store: AppStore, pane: PaneId, store_id: StoreId, node_id: NodeId, content: &[u8]) {
    stop(store, pane);
    open(store, pane, store_id, node_id, content, true);
}

/// Pane `pane`'s editor let go of its note.
pub(crate) fn text_closed(store: AppStore, pane: PaneId) {
    if holds_text(pane) {
        stop(store, pane);
    }
}

pub(super) fn open(store: AppStore, pane: PaneId, store_id: StoreId, node_id: NodeId, content: &[u8], in_text: bool) {
    APP.with(|app| app.set(Some(store)));
    let first = !store.is_editing(store_id, node_id);
    // A pane opening a sheet another pane holds starts from that pane's copy.
    let sibling = panes_holding(store_id, node_id)
        .into_iter()
        .find_map(|other| with_session(other, |s| s.doc.save()));
    let bytes = sibling.as_deref().unwrap_or(content);
    let doc = match NodeDoc::load(bytes) {
        Ok(doc) => doc,
        Err(e) => {
            tracing::warn!("sheet {node_id} could not be read ({e}); showing it empty until the server's copy arrives");
            NodeDoc::new()
        }
    };
    let sheets = Sheets::of_node(&doc).with_origin(origin(pane));
    let undo = sheets.undo_manager(undo_options());
    SESSIONS.with(|sessions| sessions.borrow_mut()[pane.index()] = Some(Session { store_id, node_id, doc, sheets, undo, in_text, reads: Vec::new() }));
    let state = store.pane(pane);
    let ui = state.sheet_ui;
    ui.editing.set(None);
    ui.selected.set(None);
    ui.column_form.set(None);
    ui.message.set(None);
    if !in_text {
        state.sheet.set(Some(ActiveEdit { store_id, node_id }));
    }
    let _ = first;
    request_reconcile(store, pane);
    recompute(store, pane);
    if in_text {
        in_text::text_changed(pane);
    }
}

/// Stop showing pane `pane`'s sheet, if it shows one.
pub(crate) fn stop(store: AppStore, pane: PaneId) {
    let Some(session) = SESSIONS.with(|sessions| sessions.borrow_mut()[pane.index()].take()) else { return };
    end_typing();
    let state = store.pane(pane);
    state.sheet_ui.tables.set(Vec::new());
    state.sheet_ui.editing.set(None);
    state.sheet_ui.embedded.set(Vec::new());
    AIM.with(|a| a.borrow_mut()[pane.index()] = None);
    in_text::forget(pane);
    // What it read, or embedded, may be read or embedded by nothing now.
    reads::sync(store);
    sync_embeds(store);
    if session.in_text {
        return;
    }
    state.sheet.set(None);
}

/// An edit typed in an editor of this window holding note `node_id`: the
/// sessions holding the note's sheets take it too (nothing to recompute
/// unless it touched the tables).
pub(crate) fn text_delta(store: AppStore, store_id: StoreId, node_id: NodeId, delta: &[u8]) {
    for pane in panes_holding(store_id, node_id) {
        let data = with_session(pane, |s| s.doc.apply_update(delta).map(|e| e.data).unwrap_or(false)).unwrap_or(false);
        if data {
            recompute(store, pane);
        }
    }
}

/// Ask the server for what it has beyond pane `pane`'s copy of its sheet.
pub(crate) fn request_reconcile(store: AppStore, pane: PaneId) {
    request_reconcile_slot(store, Slot::Pane(pane));
}

pub(super) fn request_reconcile_slot(store: AppStore, slot: Slot) {
    if let Some((store_id, node_id, state_vector)) = with_slot(slot, |s| (s.store_id, s.node_id, s.doc.state_vector())) {
        crate::doc_session::ask(store, store_id, node_id, state_vector);
    }
}

/// Every sheet holding the node asks again (the connection came back).
pub(crate) fn request_reconcile_all(store: AppStore, store_id: StoreId, node_id: NodeId) {
    for slot in holders(store_id, node_id) {
        request_reconcile_slot(store, slot);
    }
}

/// The server's answer to a reconcile: merged into every sheet pane holding
/// the node, then what the server lacks goes back.
pub(crate) fn apply_reconcile(store: AppStore, store_id: StoreId, node_id: NodeId, diff: &[u8], server_state_vector: &[u8]) {
    let writable = crate::doc_session::writable(store, store_id, node_id);
    for slot in holders(store_id, node_id) {
        let ours = with_slot(slot, |s| {
            if !diff.is_empty() {
                if let Err(e) = s.doc.apply_update(diff) {
                    tracing::warn!("a sheet's reconcile did not apply: {e}");
                }
            }
            if writable {
                s.doc.diff_if_peer_lacks_it(server_state_vector, diff).ok().flatten()
            } else {
                None
            }
        })
        .flatten();
        crate::doc_session::send_back(store, store_id, node_id, ours);
        for pane in slot_panes(slot) {
            recompute(store, pane);
        }
    }
}

/// A peer's update of a node: applied in every pane holding it as a sheet.
pub(crate) fn apply_remote(store: AppStore, store_id: StoreId, node_id: NodeId, bytes: &[u8]) {
    // A note a sheet reads: its cached copy, which formulas read, takes it.
    reads::remote(store, store_id, node_id, bytes);
    for slot in holders(store_id, node_id) {
        apply_to(store, slot, store_id, node_id, bytes);
    }
    // A formula elsewhere may read this node.
    recompute_others(store, store_id, node_id);
}

pub(super) fn apply_to(store: AppStore, slot: Slot, store_id: StoreId, node_id: NodeId, bytes: &[u8]) {
    let applied = with_slot(slot, |s| {
        if (s.store_id, s.node_id) != (store_id, node_id) {
            return false;
        }
        if let Err(e) = s.doc.apply_update(bytes) {
            tracing::warn!("a sheet update did not apply: {e}");
        }
        true
    });
    if applied == Some(true) {
        for pane in slot_panes(slot) {
            recompute(store, pane);
        }
    }
}

/// The backend answered with node `node_id` and its document `content`: a
/// text embedding it waiting for it opens it, a note a formula reads takes
/// it, and sheets whose formulas name nodes recompute (its title may be
/// what they read).
pub(crate) fn node_loaded(store: AppStore, store_id: StoreId, node_id: NodeId, content: &[u8]) {
    // A sheet node a text embeds may be the one that arrived.
    if EMBED_ASKED.with(|a| a.borrow().contains(&(store_id, node_id))) {
        EMBED_ARRIVED.with(|a| a.borrow_mut().insert((store_id, node_id), content.to_vec()));
        sync_embeds(store);
    }
    reads::node_loaded(node_ref(store_id, node_id), content);
    for pane in PaneId::ALL {
        if with_session(pane, |_| ()).is_some() {
            recompute(store, pane);
        }
    }
}

pub(super) fn recompute_others(store: AppStore, store_id: StoreId, node_id: NodeId) {
    for pane in PaneId::ALL {
        let other = with_session(pane, |s| (s.store_id, s.node_id) != (store_id, node_id)).unwrap_or(false);
        if other {
            recompute(store, pane);
        }
    }
}

/// Send an update this pane made: to the server through `applyEdit`, and to
/// every other pane of this window holding the sheet, a turn later.
pub(super) fn send_update(store: AppStore, from: Slot, store_id: StoreId, node_id: NodeId, bytes: Vec<u8>) {
    crate::doc_session::send(store, store_id, node_id, bytes.clone());
    let others: Vec<Slot> = holders(store_id, node_id).into_iter().filter(|p| *p != from).collect();
    let deliver = move || {
        for other in others {
            apply_to(store, other, store_id, node_id, &bytes);
        }
        // The note's text is open in editors here: their documents take it.
        for pane in store.panes_editing(store_id, node_id) {
            crate::editor::editor(pane).collab_receive(&bytes);
        }
        recompute_others(store, store_id, node_id);
    };
    #[cfg(test)]
    deliver();
    #[cfg(not(test))]
    let _ = set_timeout(0, deliver);
}
