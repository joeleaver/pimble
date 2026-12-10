//! Sheets in text (docs/SHEETS_CONTRACT.md sections 1 and 9, wave 2): a
//! note's tables, each drawn where its `embed` atom (`data-sheet=<table id>`)
//! sits in the text, by a rinch node view registered on every pane's editor.
//!
//! The tables are the note's own `data["sheet:<id>"]` keys, held by the
//! pane's sheet session over the note's document (`text_opened`); the atom
//! only says where one is shown. The view draws the same table component a
//! sheet node does, from the same per-pane view state. A table no atom names
//! any more (its atom deleted, or never put back after an undo) is listed
//! under the text, "Tables no longer in the text", with "Put Back": nothing
//! is deleted behind the person's back.

use pimble_crdt::markdown::{embed_attrs, Embed};
use rinch_editor_core::Attrs;

use super::*;
use crate::rinch_editor::{EditorKey, NodeViewCtx, NodeViewRegistration, NodeViewSpec};

/// The embed attribute naming its table (a `data-*` attribute, which rinch
/// keeps and merges per attribute; rinch knows nothing of what it means).
pub(crate) const SHEET_ATTR: &str = embed_attrs::SHEET;

/// The sheet node an embed's attributes name, if they name one (contract
/// section 1, "a sheet node embedded": the node as a `pimble:` link, its
/// kind, which says this view draws it, and optionally the one table shown).
fn embedded_node(attrs: &Attrs) -> Option<(StoreId, NodeId)> {
    let embed = crate::rinch_editor::embed_of(attrs)?;
    let url = embed.node_of_kind(embed_attrs::KIND_SHEET)?;
    Some((url.store, url.node))
}

/// The sheet node an embed shows and the one table it shows, if it shows
/// one (the toolbar's "Which toolbar": an embedded sheet node selected).
pub(crate) fn embedded_sheet(attrs: &Attrs) -> Option<((StoreId, NodeId), Option<String>)> {
    let node = embedded_node(attrs)?;
    Some((node, attrs.get_str(embed_attrs::TABLE).filter(|t| !t.is_empty()).map(str::to_string)))
}

/// Insert > "Sheet" with no note to put it in.
const NO_NOTE: &str = "Open a note to put a table in it.";

thread_local! {
    /// Each pane's editor's node view, registered once for the editor's life.
    static REGISTERED: RefCell<[Vec<NodeViewRegistration>; MAX_PANES]> = const { RefCell::new([Vec::new(), Vec::new(), Vec::new(), Vec::new()]) };
}

/// Draw sheets in pane `pane`'s editor (once per editor; the editors live as
/// long as the window).
pub(crate) fn register(store: AppStore, pane: PaneId) {
    if REGISTERED.with(|r| !r.borrow()[pane.index()].is_empty()) {
        return;
    }
    let own = NodeViewSpec::new("embed", move |__scope: &mut RenderScope, ctx: NodeViewCtx| render_embed(__scope, store, pane, ctx))
        .matches(|attrs: &Attrs| attrs.get_str(SHEET_ATTR).is_some_and(|id| !id.is_empty()))
        .on_key(move |key: &EditorKey<'_>| key_in_view(store, pane, key));
    let node = NodeViewSpec::new("embed", move |__scope: &mut RenderScope, ctx: NodeViewCtx| render_node_embed(__scope, store, pane, ctx))
        .matches(|attrs: &Attrs| embedded_node(attrs).is_some())
        .on_key(move |key: &EditorKey<'_>| key_in_view(store, pane, key));
    let handle = crate::editor::editor(pane);
    let registrations = vec![handle.register_node_view(own), handle.register_node_view(node)];
    REGISTERED.with(|r| r.borrow_mut()[pane.index()] = registrations);
}

/// The tables of pane `pane` named `id` (one, or none before it arrives).
fn tables_named(ui: SheetUi, id: &str) -> Vec<TableView> {
    ui.tables.get().into_iter().filter(|t| t.id == id).collect()
}

fn render_embed(__scope: &mut RenderScope, store: AppStore, pane: PaneId, ctx: NodeViewCtx) -> NodeHandle {
    let ui = store.pane(pane).sheet_ui;
    let attrs = ctx.attrs;
    let id = move || attrs.get().get_str(SHEET_ATTR).unwrap_or_default().to_string();
    rsx! {
        div {
            class: "pimble-sheet pimble-sheet--in-text",
            onmousedown: move || crate::pane_view::press_in_view(),
            for table in tables_named(ui, &id()) {
                div {
                    key: format!("{}:{}", table.id, table.version),
                    {super::ui::table_node(__scope, store, pane, table.clone())}
                }
            }
            if tables_named(ui, &id()).is_empty() {
                div { class: "pimble-sheet__empty", "This table has not arrived yet." }
            }
        }
    }
}

/// The tables of sheet node `node` that pane `pane` holds, or its one
/// table `only`.
fn node_tables(ui: SheetUi, node: (StoreId, NodeId), only: Option<String>) -> Vec<TableView> {
    ui.tables.get().into_iter().filter(|t| t.node == node && only.as_ref().is_none_or(|o| *o == t.id)).collect()
}

/// A sheet node embedded in the text: its title (a link to it) over its
/// tables, edited as the node's own.
fn render_node_embed(__scope: &mut RenderScope, store: AppStore, pane: PaneId, ctx: NodeViewCtx) -> NodeHandle {
    let ui = store.pane(pane).sheet_ui;
    let attrs = ctx.attrs;
    let node = move || embedded_node(&attrs.get());
    let only = move || attrs.get().get_str(embed_attrs::TABLE).filter(|t| !t.is_empty()).map(str::to_string);
    let title = move || match node() {
        Some((s, n)) if store.get_node_signal(s, n).is_some() => store.display_label(s, n),
        _ => attrs.get().get_str(embed_attrs::TITLE).unwrap_or("Sheet").to_string(),
    };
    let open = move || {
        if let Some(href) = untracked(|| attrs.get()).get_str(embed_attrs::NODE).map(str::to_string) {
            crate::links::follow_href(store, &href);
        }
    };
    let tables = move || node().map(|n| node_tables(ui, n, only())).unwrap_or_default();
    rsx! {
        div {
            class: "pimble-sheet pimble-sheet--in-text pimble-sheet--embedded",
            onmousedown: move || crate::pane_view::press_in_view(),
            div {
                class: "pimble-sheet__embed-title",
                title: "Open this sheet",
                onclick: open,
                {move || title()}
            }
            for table in tables() {
                div {
                    key: format!("{}:{}", table.id, table.version),
                    {super::ui::table_node(__scope, store, pane, table.clone())}
                }
            }
            if tables().is_empty() {
                div { class: "pimble-sheet__empty", "This sheet has not arrived yet, or was deleted." }
            }
        }
    }
}

/// The sheet nodes pane `pane`'s text embeds, each once, in document order.
pub(crate) fn embedded_nodes(pane: PaneId) -> Vec<(StoreId, NodeId)> {
    let doc = crate::editor::editor(pane).doc();
    let mut out = Vec::new();
    doc.nodes_between(0, doc.content_size(), &mut |node, _, _| {
        if node.type_name() == "embed" {
            if let Some(n) = embedded_node(node.attrs()) {
                if !out.contains(&n) {
                    out.push(n);
                }
            }
        }
        !node.is_textblock()
    });
    out
}

/// The attributes of an embed of sheet node `(store_id, node_id)`.
pub(crate) fn node_embed_attrs(store: AppStore, store_id: StoreId, node_id: NodeId) -> Attrs {
    sheet_node_attrs(store_id, node_id, store.display_label(store_id, node_id))
}

/// The attributes of an embed of sheet node `(store_id, node_id)` titled `title`.
fn sheet_node_attrs(store_id: StoreId, node_id: NodeId, title: String) -> Attrs {
    crate::rinch_editor::embed_attrs(&Embed::sheet_node(pimble_core::PimbleUrl::node(store_id, node_id), Some(title)))
}

/// Insert > "Sheet from a Node...": the picker, sheet nodes only; the pick
/// goes in at the caret, shown live.
pub fn insert_sheet_node(store: AppStore) {
    let pane = store.focused();
    let Some(active) = untracked(|| store.pane(pane).active_edit.get()) else {
        crate::events::show_notice(store, NO_NOTE.to_string());
        return;
    };
    if !store.node_access(active.store_id, active.node_id).allows_write() {
        crate::events::show_notice(store, store.node_access(active.store_id, active.node_id).refusal().to_string());
        return;
    }
    let handle = crate::editor::editor(pane);
    let at = handle.selection().from().0;
    let (x, y) = handle.caret_rect(handle.selection().head()).map(|r| (r.x, r.y + r.height + 4.0)).unwrap_or((40.0, 80.0));
    crate::link_picker::open(store, crate::link_picker::PickerKind::Sheet { at }, x, y);
    handle.focus();
}

/// Sheet node `(store_id, node_id)` embedded in pane `pane`'s text at
/// `from..to` (a query typed there goes), with a paragraph after it when it
/// ends the text.
pub(crate) fn insert_node_embed(store: AppStore, pane: PaneId, store_id: StoreId, node_id: NodeId, range: Option<(usize, usize)>) -> bool {
    let handle = crate::editor::editor(pane);
    if let Some((from, to)) = range.filter(|(f, t)| t > f) {
        handle.update(move |state| {
            let mut tr = state.tr();
            tr.delete(from, to).ok()?;
            Some(tr)
        });
    }
    handle.focus();
    let ok = handle.insert_embed(node_embed_attrs(store, store_id, node_id));
    if ok {
        paragraph_after(pane);
    }
    text_changed(pane);
    ok
}

/// Every embed of sheet node `(s, n)` leaves pane `pane`'s text (the node
/// keeps its tables).
pub(crate) fn remove_node_embeds(pane: PaneId, s: StoreId, n: NodeId) {
    crate::editor::editor(pane).update(|state| {
        let mut at = Vec::new();
        state.doc.nodes_between(0, state.doc.content_size(), &mut |node, pos, _| {
            if node.type_name() == "embed" && embedded_node(node.attrs()) == Some((s, n)) {
                at.push((pos, node.node_size()));
            }
            !node.is_textblock()
        });
        if at.is_empty() {
            return None;
        }
        let mut tr = state.tr();
        for (pos, size) in at.into_iter().rev() {
            tr.delete(pos, pos + size).ok()?;
        }
        Some(tr)
    });
    text_changed(pane);
}

/// A key while the keyboard is in a table (an input of it): typing's own
/// keys, then the sheet's own undo unless a cell is being typed into (the
/// input undoes its text). An Escape nobody used gives the keyboard back to
/// the text.
fn key_in_view(store: AppStore, pane: PaneId, key: &EditorKey<'_>) -> bool {
    if !key.primary && !key.alt && key_in_table(store, pane, key.key) {
        return true;
    }
    if !key.primary || key.alt || TYPING.with(Cell::get).is_some() {
        return false;
    }
    let redo = match key.key {
        "z" | "Z" => key.shift,
        "y" | "Y" => true,
        _ => return false,
    };
    undo(store, pane, redo);
    true
}

/// The ids of the tables pane `pane`'s text shows, in document order.
fn embedded_ids(pane: PaneId) -> Vec<String> {
    let doc = crate::editor::editor(pane).doc();
    let mut ids = Vec::new();
    doc.nodes_between(0, doc.content_size(), &mut |node, _, _| {
        if node.type_name() == "embed" {
            if let Some(id) = node.attrs().get_str(SHEET_ATTR).filter(|id| !id.is_empty()) {
                ids.push(id.to_string());
            }
        }
        !node.is_textblock()
    });
    ids
}

/// Pane `pane`'s text changed (typed, a peer's edit, an undo): which tables
/// it shows follows, for the "no longer in the text" list.
pub(crate) fn text_changed(pane: PaneId) {
    let Some(store) = APP.with(Cell::get) else { return };
    if !holds_text(pane) {
        return;
    }
    let ids = embedded_ids(pane);
    let ui = store.pane(pane).sheet_ui;
    if untracked(|| ui.embedded.get()) != ids {
        ui.embedded.set(ids);
    }
    // The sheet nodes it embeds: held while shown (a turn later, as this
    // runs inside the editor's change).
    let nodes = embedded_nodes(pane);
    let changed = EMBEDDED_NODES.with(|e| {
        let mut e = e.borrow_mut();
        let changed = e[pane.index()] != nodes;
        e[pane.index()] = nodes;
        changed
    });
    if changed {
        #[cfg(test)]
        super::sync_embeds(store);
        #[cfg(not(test))]
        let _ = set_timeout(0, move || super::sync_embeds(store));
    }
}

/// Pane `pane`'s session stopped: what its text embedded is unknown again,
/// so the next look holds it afresh.
pub(crate) fn forget(pane: PaneId) {
    EMBEDDED_NODES.with(|e| e.borrow_mut()[pane.index()].clear());
}

thread_local! {
    /// Per pane, the sheet nodes its text embedded at the last look.
    static EMBEDDED_NODES: RefCell<[Vec<(StoreId, NodeId)>; MAX_PANES]> = const { RefCell::new([Vec::new(), Vec::new(), Vec::new(), Vec::new()]) };
}

/// Insert > "Sheet": a new table in the focused pane's note, at the caret.
pub fn insert_sheet(store: AppStore) {
    let pane = store.focused();
    let Some(active) = untracked(|| store.pane(pane).active_edit.get()) else {
        crate::events::show_notice(store, NO_NOTE.to_string());
        return;
    };
    if !store.node_access(active.store_id, active.node_id).allows_write() {
        crate::events::show_notice(store, store.node_access(active.store_id, active.node_id).refusal().to_string());
        return;
    }
    if !holds_text(pane) {
        return;
    }
    aim(pane, None);
    let Some(snap) = snapshot(pane) else { return };
    let name = next_table_name(&snap, "Table");
    let Some(id) = local_edit(store, pane, |t| new_table(t, &name)) else { return };
    if !put_in(pane, &id) {
        tracing::warn!("table {id} was made but the editor refused its embed; it is listed under the text");
    }
    text_changed(pane);
}

/// Table `table`'s atom at pane `pane`'s caret, with a paragraph after it
/// when it ends the text: Escape out of a table puts the caret there, and
/// with nothing after it the table itself would be selected and the next
/// key typed over it.
fn put_in(pane: PaneId, table: &str) -> bool {
    let handle = crate::editor::editor(pane);
    handle.focus();
    if !handle.insert_embed(Attrs::new().with(SHEET_ATTR, table)) {
        return false;
    }
    paragraph_after(pane);
    true
}

/// A paragraph after the text's last block when that is an embed: Escape
/// out of an embed puts the caret there, and with nothing after it the
/// embed itself would be selected and the next key typed over it.
pub(crate) fn paragraph_after(pane: PaneId) {
    crate::editor::editor(pane).update(|state| {
        let doc = &state.doc;
        let last = doc.child_count().checked_sub(1).map(|i| doc.child(i))?;
        if last.type_name() != "embed" {
            return None;
        }
        let paragraph = state.schema().create_node("paragraph", Attrs::new(), rinch_editor_core::Fragment::empty()).ok()?;
        let end = doc.content_size();
        let mut tr = state.tr();
        tr.replace_with(end, end, rinch_editor_core::Fragment::from_node(paragraph)).ok()?;
        tr.set_selection(rinch_editor_core::Selection::cursor(rinch_editor_core::Pos(end + 1)));
        Some(tr)
    });
}

/// The table's "×" in text: its atom leaves the text (one undo step of the
/// text), and the table is listed under it until put back or deleted.
pub(crate) fn remove_embeds(pane: PaneId, table: &str) {
    let handle = crate::editor::editor(pane);
    handle.update(|state| {
        let mut at = Vec::new();
        state.doc.nodes_between(0, state.doc.content_size(), &mut |node, pos, _| {
            if node.type_name() == "embed" && node.attrs().get_str(SHEET_ATTR) == Some(table) {
                at.push((pos, node.node_size()));
            }
            !node.is_textblock()
        });
        if at.is_empty() {
            return None;
        }
        let mut tr = state.tr();
        for (pos, size) in at.into_iter().rev() {
            tr.delete(pos, pos + size).ok()?;
        }
        Some(tr)
    });
    text_changed(pane);
}

/// "Put Back": the table's atom at the caret.
fn put_back(pane: PaneId, table: &str) {
    put_in(pane, table);
    text_changed(pane);
}

/// The tables of pane `pane`'s note that its text does not show.
fn lost_tables(ui: SheetUi, pane: PaneId) -> Vec<(String, String)> {
    let shown = ui.embedded.get();
    // The note's own tables only: an embedded sheet node's are its node's.
    ui.tables.get().into_iter().filter(|t| !shown.contains(&t.id) && is_own_table(pane, &t.id)).map(|t| (t.id, t.name)).collect()
}

/// "Tables no longer in the text", under pane `pane`'s text.
pub(crate) fn render_lost(__scope: &mut RenderScope, store: AppStore, pane: PaneId) -> NodeHandle {
    let state = store.pane(pane);
    let ui = state.sheet_ui;
    rsx! {
        div {
            class: "pimble-sheet-lost",
            style: {move || if state.show_editor.get() && !lost_tables(ui, pane).is_empty() { "" } else { "display: none;" }},
            span { class: "pimble-sheet-lost__title", "Tables no longer in the text:" }
            for (id, name) in lost_tables(ui, pane) {
                span {
                    key: id.clone(),
                    class: "pimble-sheet-lost__item",
                    span { {name.clone()} }
                    button {
                        class: "pimble-sheet__adder",
                        title: "Put this table back at the caret",
                        onclick: {
                            let id = id.clone();
                            move || put_back(pane, &id)
                        },
                        "Put Back"
                    }
                    button {
                        class: "pimble-sheet__adder",
                        title: "Delete this table and everything in it",
                        onclick: {
                            let id = id.clone();
                            move || discard_table(store, pane, &id)
                        },
                        "Delete"
                    }
                }
            }
        }
    }
}

// ── Convert to Sheet Node ────────────────────────────────────────────────

/// A table on its way to a sheet node of its own.
struct ConvertJob {
    pane: PaneId,
    host: (StoreId, NodeId),
    table: String,
    title: String,
}

thread_local! {
    static CONVERTS: RefCell<HashMap<u64, ConvertJob>> = RefCell::new(HashMap::new());
    /// Request ids of this module (the boards in text count from 1 << 48).
    static NEXT_REQUEST: Cell<u64> = const { Cell::new(2 << 48) };
}

/// "Convert to Sheet Node" (contract section 1): a sheet node under the note
/// holding the table, ids kept; when it is made, the table's place in the
/// text becomes a link to it and the table leaves the note.
pub(crate) fn convert_to_sheet_node(store: AppStore, pane: PaneId, table: &str) {
    aim(pane, None);
    let Some((store_id, node_id)) = with_session(pane, |s| (s.store_id, s.node_id)) else { return };
    if !store.node_access(store_id, node_id).allows_write() {
        say(store, pane, store.node_access(store_id, node_id).refusal());
        return;
    }
    let Some(snap) = snapshot(pane) else { return };
    let Some(t) = snap.table(table).cloned() else { return };
    if pimble_sheet::ops::tied(&snap, &t) {
        say(store, pane, pimble_sheet::ops::tied_sentence(&t.name));
        return;
    }
    // Its formulas name this note's tables with the note (references across
    // notes); the ones left here name it in its new node once that is made.
    let from = node_ref(store_id, node_id);
    let moved = t.map_formulas(|f| formula::rehome::moved_out(f, &t.id, &from, None));
    let copied = Sheets::standalone().edit(|x| x.copy_table(&moved));
    let content = match (copied.result, copied.update) {
        (Ok(()), Some(content)) => content,
        (Err(e), _) => {
            say(store, pane, e.to_string());
            return;
        }
        (Ok(()), None) => return,
    };
    let request = NEXT_REQUEST.with(|n| n.replace(n.get() + 1));
    CONVERTS.with(|c| c.borrow_mut().insert(request, ConvertJob { pane, host: (store_id, node_id), table: t.id.clone(), title: t.name.clone() }));
    store.send(BackendCommand::CreateNode {
        store_id,
        parent_id: Some(node_id),
        title: t.name.clone(),
        init: Some(NodeInit {
            node_type: node_types::SHEET.to_string(),
            content,
            custom: vec![
                (pimble_core::custom_keys::ICON.to_string(), serde_json::json!(SHEET_ICON)),
                (pimble_core::custom_keys::EXPLICIT_TITLE.to_string(), serde_json::json!(true)),
            ],
            request: Some(request),
        }),
        place: pimble_core::Place::Last,
    });
}

/// A node made for a request of this module: the converted table's place
/// in the text becomes a link to it, and the table leaves the note.
pub(crate) fn node_created(store: AppStore, request: u64, store_id: StoreId, node_id: NodeId) {
    let Some(job) = CONVERTS.with(|c| c.borrow_mut().remove(&request)) else { return };
    let holds = holds_text(job.pane) && with_session(job.pane, |s| (s.store_id, s.node_id)) == Some(job.host);
    if !holds {
        crate::events::show_notice(store, "The note was closed before the sheet node was made; the table is in both.".to_string());
        return;
    }
    let attrs = sheet_node_attrs(store_id, node_id, job.title.clone());
    let table = job.table.clone();
    crate::editor::editor(job.pane).update(move |state| {
        let mut at = Vec::new();
        state.doc.nodes_between(0, state.doc.content_size(), &mut |node, pos, _| {
            if node.type_name() == "embed" && node.attrs().get_str(SHEET_ATTR) == Some(table.as_str()) {
                at.push((pos, node.node_size()));
            }
            !node.is_textblock()
        });
        if at.is_empty() {
            return None;
        }
        // In its place, the sheet node it now is, shown live (as "Make Canvas
        // Node" leaves an embed of the canvas node).
        let embed = state.schema().create_node("embed", attrs, rinch_editor_core::Fragment::empty()).ok()?;
        let mut tr = state.tr();
        for (pos, size) in at.into_iter().rev() {
            tr.replace_with(pos, pos + size, rinch_editor_core::Fragment::from_node(embed.clone())).ok()?;
        }
        Some(tr)
    });
    let to = node_ref(store_id, node_id);
    let rest: Vec<pimble_sheet::TableSnap> = snapshot(job.pane)
        .map(|s| s.tables.into_iter().filter(|t| t.id != job.table).collect())
        .unwrap_or_default();
    aim(job.pane, None);
    local_edit(store, job.pane, |t| {
        t.delete_table(&job.table)?;
        for table in &rest {
            let after = table.map_formulas(|f| formula::rehome::left_behind(f, &job.table, &to));
            pimble_sheet::ops::write_formulas(t, table, &after)?;
        }
        Ok(())
    });
    text_changed(job.pane);
}

#[cfg(test)]
mod tests;
