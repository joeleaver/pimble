//! Summary rows and groups (contract section 4b), and rotated tables.

use super::*;

// ── Summary rows and groups (contract section 4b) ───────────────────────

/// "+ Summary Row": a row named Total (or the next free name) summing every
/// column that shows numbers, its settings open.
pub(crate) fn add_summary_row(store: AppStore, pane: PaneId, table: &str) {
    aim(pane, Some(table));
    let numeric: Vec<(String, SummaryCell)> = untracked(|| store.pane(pane).sheet_ui.tables.get())
        .iter()
        .find(|t| t.id == table)
        .map(|t| t.columns.iter().filter(|c| c.numeric && !c.result).map(|c| (c.key.clone(), SummaryCell::Sum)).collect())
        .unwrap_or_default();
    if let Some(id) = local_edit(store, pane, |t| t.add_summary_row(table, None, &numeric, Placement::Last)) {
        open_summary(store, pane, table, &id, None);
    }
}

/// Open a summary row's settings, about column `col` when one was clicked.
pub(crate) fn open_summary(store: AppStore, pane: PaneId, table: &str, row: &str, col: Option<&str>) {
    let ui = store.pane(pane).sheet_ui;
    commit(store, pane, Move::Stay);
    ui.column_form.set(None);
    aim(pane, Some(table));
    let Some(snap) = snapshot(pane) else { return };
    let Some(t) = snap.table(table) else { return };
    let Some(sr) = t.summary_row(row) else { return };
    let cell = col.and_then(|c| sr.cells.get(c));
    let (choice, formula) = match cell {
        None => ("none".to_string(), "=".to_string()),
        Some(SummaryCell::Formula(f)) => {
            let shown = book_for(store, pane).map(|b| formula::to_shown(&b, Some(table), f)).unwrap_or_else(|| f.clone());
            ("formula".to_string(), format!("={}", shown.trim_start_matches('=')))
        }
        Some(other) => (other.to_stored(), "=".to_string()),
    };
    ui.summary_form.set(Some(SummaryForm {
        table: table.to_string(),
        row: row.to_string(),
        col: col.map(str::to_string),
        name: sr.name.clone(),
        choice,
        formula,
        error: None,
    }));
}

pub(crate) fn close_summary(store: AppStore, pane: PaneId) {
    store.pane(pane).sheet_ui.summary_form.set(None);
}

pub(super) fn summary_error(store: AppStore, pane: PaneId, sentence: impl Into<String>) {
    let s = sentence.into();
    store.pane(pane).sheet_ui.summary_form.update(|f| {
        if let Some(f) = f {
            f.error = Some(s);
        }
    });
}

/// "Done" in a summary row's settings.
pub(crate) fn apply_summary(store: AppStore, pane: PaneId) {
    let ui = store.pane(pane).sheet_ui;
    let Some(form) = untracked(|| ui.summary_form.get()) else { return };
    aim(pane, Some(&form.table));
    let Some(snap) = snapshot(pane) else { return };
    let Some(sr) = snap.table(&form.table).and_then(|t| t.summary_row(&form.row)).cloned() else { return };
    let name = doc::column_name_from(&form.name);
    if name.is_empty() {
        return summary_error(store, pane, "Give the summary row a name.");
    }
    let cell = match form.choice.as_str() {
        "none" => None,
        "formula" => {
            let shown = form.formula.trim();
            if shown.trim_start_matches('=').trim().is_empty() {
                return summary_error(store, pane, "Write the formula, starting with =, like =SUM([amount])/COUNT([nights]).");
            }
            let Some(book) = book_for(store, pane) else { return };
            match formula::to_stored(&book, Some(&form.table), shown) {
                Ok(stored) => Some(SummaryCell::Formula(stored.trim_start().trim_start_matches('=').to_string())),
                Err(e) => return summary_error(store, pane, e.message),
            }
        }
        other => SummaryCell::from_stored(other),
    };
    let done = local_edit(store, pane, |t| {
        if sr.name != name {
            t.rename_summary_row(&form.table, &form.row, &name)?;
        }
        if let Some(col) = &form.col {
            if sr.cells.get(col) != cell.as_ref() {
                t.set_summary_cell(&form.table, &form.row, col, cell.as_ref())?;
            }
        }
        Ok(())
    });
    if done.is_some() {
        ui.summary_form.set(None);
    }
}

pub(crate) fn delete_summary_row(store: AppStore, pane: PaneId) {
    let ui = store.pane(pane).sheet_ui;
    let Some(form) = untracked(|| ui.summary_form.get()) else { return };
    aim(pane, Some(&form.table));
    if local_edit(store, pane, |t| t.delete_summary_row(&form.table, &form.row)).is_some() {
        ui.summary_form.set(None);
    }
}

/// Move the open summary row one place up (`up`) or down.
pub(crate) fn move_summary_row(store: AppStore, pane: PaneId, up: bool) {
    let Some(form) = untracked(|| store.pane(pane).sheet_ui.summary_form.get()) else { return };
    aim(pane, Some(&form.table));
    let Some(snap) = snapshot(pane) else { return };
    let Some(t) = snap.table(&form.table) else { return };
    let ids: Vec<&str> = t.summary_rows.iter().map(|s| s.id.as_str()).collect();
    let Some(i) = ids.iter().position(|id| *id == form.row) else { return };
    let placement = match (up, i) {
        (true, 0) => return,
        (true, i) => Placement::Before(ids[i - 1].to_string()),
        (false, i) if i + 1 >= ids.len() => return,
        (false, i) => Placement::After(ids[i + 1].to_string()),
    };
    local_edit(store, pane, |t| t.move_summary_row(&form.table, &form.row, placement));
}

/// Draw a table rotated, or a record per row again (contract section 4c).
pub(crate) fn rotate_table(store: AppStore, pane: PaneId, table: &str, rotated: bool) {
    aim(pane, Some(table));
    local_edit(store, pane, |t| t.set_rotated(table, rotated));
}

/// Group a table's rows by a column, or (with `None`) ungroup them.
pub(crate) fn group_by(store: AppStore, pane: PaneId, table: &str, col: Option<&str>) {
    aim(pane, Some(table));
    if local_edit(store, pane, |t| t.set_group_by(table, col)).is_some() {
        store.pane(pane).sheet_ui.column_form.set(None);
    }
}

/// The end of a drag on a column header's edge: the column's width, set in
/// the document for everyone (`None` clears it).
pub(crate) fn set_column_width(store: AppStore, pane: PaneId, table: &str, col: &ColView, width: Option<f64>) {
    aim(pane, Some(table));
    if width == col.width {
        return;
    }
    local_edit(store, pane, |t| match &col.result_key {
        Some(key) => t.set_result_width(table, key, width),
        None => t.set_column_width(table, &col.key, width),
    });
}

/// Collapse or open one group (this pane's view only).
pub(crate) fn toggle_group(store: AppStore, pane: PaneId, table: &str, key: &str) {
    let k = (table.to_string(), key.to_string());
    store.pane(pane).sheet_ui.collapsed.update(|c| {
        if !c.remove(&k) {
            c.insert(k);
        }
    });
}

/// Collapse every group of a table, or open them all when they all are.
pub(crate) fn toggle_all_groups(store: AppStore, pane: PaneId, table: &str) {
    let ui = store.pane(pane).sheet_ui;
    let keys: Vec<String> = untracked(|| ui.tables.get()).iter().find(|t| t.id == table).map(|t| t.groups.iter().map(|g| g.key.clone()).collect()).unwrap_or_default();
    ui.collapsed.update(|c| {
        let all = keys.iter().all(|k| c.contains(&(table.to_string(), k.clone())));
        for k in keys {
            let k = (table.to_string(), k);
            if all {
                c.remove(&k);
            } else {
                c.insert(k);
            }
        }
    });
}
