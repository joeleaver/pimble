//! Edits of tables and rows, undo, and the choices a link cell offers.

use super::*;

// ── Editing ──────────────────────────────────────────────────────────────

pub(super) fn say(store: AppStore, pane: PaneId, sentence: impl Into<String>) {
    store.pane(pane).sheet_ui.message.set(Some(sentence.into()));
}

/// One local edit of pane `pane`'s sheet: refused (with the sentence) when
/// this device may only read the node, sent through `applyEdit` otherwise.
pub(super) fn local_edit<R>(store: AppStore, pane: PaneId, f: impl FnOnce(&mut doc::SheetsTxn<'_, '_>) -> doc::Result<R>) -> Option<R> {
    let slot = current(pane);
    let held = with_slot(slot, |s| (s.store_id, s.node_id))?;
    if !store.node_access(held.0, held.1).allows_write() {
        say(store, pane, pimble_core::StoreAccess::READ_ONLY_REFUSAL);
        return None;
    }
    let (result, update) = with_slot(slot, |s| {
        let edited = s.sheets.edit(f);
        (edited.result, edited.update)
    })?;
    if let Some(bytes) = update {
        send_update(store, slot, held.0, held.1, bytes);
    }
    let shown = slot_panes(slot);
    let recompute_all = |store: AppStore| {
        recompute(store, pane);
        for other in shown.iter().filter(|p| **p != pane) {
            recompute(store, *other);
        }
    };
    match result {
        Ok(r) => {
            store.pane(pane).sheet_ui.message.set(None);
            recompute_all(store);
            Some(r)
        }
        Err(e) => {
            say(store, pane, e.to_string());
            recompute_all(store);
            None
        }
    }
}

/// Undo (or redo) this pane's last sheet edit.
pub(crate) fn undo(store: AppStore, pane: PaneId, redo: bool) -> bool {
    let slot = current(pane);
    let Some(held) = with_slot(slot, |s| (s.store_id, s.node_id)) else { return false };
    let update = with_slot(slot, |s| s.sheets.undo(&mut s.undo, redo)).flatten();
    if let Some(bytes) = update {
        send_update(store, slot, held.0, held.1, bytes);
        for p in slot_panes(slot) {
            recompute(store, p);
        }
    }
    true
}

pub(super) fn snapshot(pane: PaneId) -> Option<SheetsSnap> {
    with_slot(current(pane), |s| s.sheets.read())
}

pub(super) fn next_table_name(snap: &SheetsSnap, base: &str) -> String {
    let taken = |n: &str| snap.tables.iter().any(|t| t.name.eq_ignore_ascii_case(n));
    (1..).map(|i| format!("{base}{i}")).find(|n| !taken(n)).unwrap_or_else(|| base.to_string())
}

pub(crate) fn add_table(store: AppStore, pane: PaneId) {
    aim(pane, None);
    let Some(snap) = snapshot(pane) else { return };
    let name = next_table_name(&snap, "Table");
    local_edit(store, pane, |t| new_table(t, &name));
}

/// A new plain table named `name`, with a text and a number column.
pub(super) fn new_table(t: &mut doc::SheetsTxn<'_, '_>, name: &str) -> doc::Result<String> {
    let table = t.create_table(name, Placement::Last)?;
    t.add_column(&table, "name", ColumnType::Text, Placement::Last)?;
    t.add_column(&table, "amount", ColumnType::Number, Placement::Last)?;
    Ok(table)
}

/// A summary of the first plain table: grouped by its first link column (or
/// its first column), totalling its first number column.
pub(crate) fn add_summary(store: AppStore, pane: PaneId) {
    aim(pane, None);
    let Some(snap) = snapshot(pane) else { return };
    let Some(src) = snap.tables.iter().find(|t| !t.is_summary()) else {
        say(store, pane, "A summary is made from a table; add a table first.");
        return;
    };
    let by = src
        .columns
        .iter()
        .find(|c| matches!(c.ty, ColumnType::RowLink { .. } | ColumnType::NodeLink { .. }))
        .or_else(|| src.columns.first());
    let Some(by) = by else {
        say(store, pane, "That table has no columns to group by.");
        return;
    };
    let val = src
        .columns
        .iter()
        .find(|c| c.id != by.id && matches!(c.ty, ColumnType::Number | ColumnType::Money | ColumnType::Hours));
    let shown = match val {
        Some(v) => format!("=GROUPBY({}[{}], {}[{}], SUM)", src.name, bracket(&by.name), src.name, bracket(&v.name)),
        None => format!("=GROUPBY({}[{}], {}[{}], COUNTA)", src.name, bracket(&by.name), src.name, bracket(&by.name)),
    };
    let Some(book) = book_for(store, pane) else { return };
    let stored = match formula::to_stored(&book, None, &shown) {
        Ok(s) => s,
        Err(e) => {
            say(store, pane, e.message);
            return;
        }
    };
    let name = next_table_name(&snap, "Summary");
    local_edit(store, pane, |t| {
        let table = t.create_table(&name, Placement::Last)?;
        t.set_source(&table, Some(&stored))
    });
}

pub(super) fn bracket(name: &str) -> String {
    if name.chars().all(|c| c.is_alphanumeric() || c == '_') {
        name.to_string()
    } else {
        format!("[{name}]")
    }
}

pub(crate) fn rename_table(store: AppStore, pane: PaneId, table: &str, text: &str) {
    aim(pane, Some(table));
    let name = doc::table_name_from(text);
    let current = snapshot(pane).and_then(|s| s.table(table).map(|t| t.name.clone()));
    if current.as_deref() == Some(name.as_str()) {
        return;
    }
    local_edit(store, pane, |t| t.rename_table(table, &name));
}

/// A table's "×": in a sheet node the table goes; in text its atom leaves
/// the text and the table is listed under it ([`in_text::remove_embeds`]).
pub(crate) fn delete_table(store: AppStore, pane: PaneId, table: &str) {
    if holds_text(pane) && !is_own_table(pane, table) {
        // A table of an embedded sheet node: the embed leaves the text, the
        // sheet node keeps its tables.
        if let Some((s, n)) = embeds_in(pane).into_iter().find(|(s, n)| with_slot(Slot::Embed(*s, *n), |x| x.sheets.table(table).is_some()).unwrap_or(false)) {
            in_text::remove_node_embeds(pane, s, n);
        }
    } else if holds_text(pane) {
        in_text::remove_embeds(pane, table);
    } else {
        discard_table(store, pane, table);
    }
}

/// Delete a table and everything in it.
pub(crate) fn discard_table(store: AppStore, pane: PaneId, table: &str) {
    aim(pane, Some(table));
    local_edit(store, pane, |t| t.delete_table(table));
}

pub(crate) fn set_source(store: AppStore, pane: PaneId, table: &str, shown: &str) {
    aim(pane, Some(table));
    let Some(book) = book_for(store, pane) else { return };
    match formula::to_stored(&book, Some(table), shown) {
        Ok(stored) => {
            // What still names a result column by position moves to its key
            // first, so the new formula cannot move it (contract section 4).
            let rekey = formula::rekey_note(&book);
            local_edit(store, pane, |t| {
                rekey.apply(t)?;
                t.set_source(table, Some(&stored))
            });
        }
        Err(e) => say(store, pane, e.message),
    }
}

pub(crate) fn delete_row(store: AppStore, pane: PaneId, table: &str, row: &str) {
    aim(pane, Some(table));
    local_edit(store, pane, |t| t.delete_row(table, row));
}

/// The labels a link column's cells can name, with what each stores.
pub(super) fn link_choices(store: AppStore, pane: PaneId, ty: &ColumnType) -> Vec<(String, Stored)> {
    match ty {
        ColumnType::RowLink { table } => {
            let tables = untracked(|| store.pane(pane).sheet_ui.tables.get());
            let Some(view) = tables.iter().find(|t| &t.id == table) else { return Vec::new() };
            view.rows
                .iter()
                .filter_map(|r| r.cells.first().map(|c| (c.text.clone(), Stored::Row(r.id.clone()))))
                .filter(|(label, _)| !label.is_empty())
                .collect()
        }
        ColumnType::NodeLink { under } => {
            let all: Vec<(StoreId, NodeId)> = untracked(|| store.node_data.with(|m| m.keys().copied().collect()));
            let mut out: Vec<(String, Stored)> = all
                .into_iter()
                .filter_map(|(s, n)| {
                    let sig = store.get_node_signal(s, n)?;
                    let (stored_title, parent) = untracked(|| sig.with(|node| (node.metadata.title.clone(), node.parent_id)));
                    let fits = match under {
                        Some(u) => u.store == s && parent == Some(u.node),
                        None => true,
                    };
                    if !fits {
                        return None;
                    }
                    // As the tree shows it: an untitled note by its first words.
                    let title = if stored_title.is_empty() { store.display_label(s, n) } else { stored_title };
                    (!title.is_empty()).then(|| (title, Stored::Node(node_ref(s, n))))
                })
                .collect();
            out.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
            out
        }
        _ => Vec::new(),
    }
}

pub(super) fn today() -> chrono::NaiveDate {
    chrono::Local::now().date_naive()
}

/// The column a cell key names, in this pane's document.
pub(super) fn column_of(pane: PaneId, key: &CellKey) -> Option<(pimble_sheet::TableSnap, pimble_sheet::ColumnSnap)> {
    let snap = snapshot(pane)?;
    let table = snap.table(&key.table)?.clone();
    let col = table.column(&key.col)?.clone();
    Some((table, col))
}
