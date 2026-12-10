//! The formula bar and the column settings form.

use super::*;

// ── The formula bar ──────────────────────────────────────────────────────

pub(super) fn refresh_formula_bar(store: AppStore, pane: PaneId) {
    let ui = store.pane(pane).sheet_ui;
    let Some(key) = untracked(|| ui.selected.get()) else { return };
    let Some(book) = book_for(store, pane) else { return };
    let note = untracked(|| ui.tables.get())
        .iter()
        .find(|t| t.id == key.table)
        .and_then(|t| {
            let ci = t.columns.iter().position(|c| c.key == key.col)?;
            let row = t.rows.iter().find(|r| Some(&r.id) == key.row.as_ref())?;
            row.cells.get(ci)?.error.clone()
        });
    ui.formula_note.set(note);
    if let Some((_, col)) = column_of(pane, &key) {
        if let ColumnType::Formula { formula, .. } = &col.ty {
            ui.formula_text.set(formula::to_shown(&book, Some(&key.table), formula));
        }
    }
}

/// The formula bar's text was committed: the column's formula changes.
pub(crate) fn set_formula(store: AppStore, pane: PaneId, shown: String) {
    let ui = store.pane(pane).sheet_ui;
    let Some(key) = untracked(|| ui.selected.get()) else { return };
    aim(pane, Some(&key.table));
    let Some((table, col)) = column_of(pane, &key) else { return };
    let ColumnType::Formula { format, .. } = col.ty else { return };
    let Some(book) = book_for(store, pane) else { return };
    match formula::to_stored(&book, Some(&table.id), &shown) {
        Ok(stored) => {
            local_edit(store, pane, |t| t.set_column_type(&table.id, &col.id, ColumnType::Formula { formula: stored, format }));
        }
        Err(e) => ui.formula_note.set(Some(e.message)),
    }
}

// ── Column settings ──────────────────────────────────────────────────────

pub(super) fn kind_of(ty: &ColumnType) -> &'static str {
    ty.kind()
}

pub(crate) fn open_column(store: AppStore, pane: PaneId, table: &str, col: Option<&str>) {
    let ui = store.pane(pane).sheet_ui;
    commit(store, pane, Move::Stay);
    aim(pane, Some(table));
    let Some(snap) = snapshot(pane) else { return };
    let Some(t) = snap.table(table) else { return };
    if let Some(index) = col.and_then(|c| c.strip_prefix("r:")).and_then(|i| i.parse::<usize>().ok()) {
        let name = untracked(|| ui.tables.get())
            .iter()
            .find(|v| v.id == table)
            .and_then(|v| v.columns.iter().find(|c| c.key == format!("r:{index}")).map(|c| c.name.clone()))
            .unwrap_or_default();
        ui.column_form.set(Some(ColumnForm {
            table: table.to_string(),
            col: None,
            result: Some(index),
            name,
            kind: "formula".to_string(),
            target: String::new(),
            under: String::new(),
            formula: String::new(),
            format: "auto".to_string(),
            error: None,
        }));
        return;
    }
    let book = book_for(store, pane);
    let column = col.and_then(|c| t.column(c));
    let first_table = snap.tables.iter().find(|x| !x.is_summary()).map(|x| x.id.clone()).unwrap_or_default();
    let form = match column {
        Some(c) => ColumnForm {
            table: table.to_string(),
            col: Some(c.id.clone()),
            result: None,
            name: c.name.clone(),
            kind: kind_of(&c.ty).to_string(),
            target: match &c.ty {
                ColumnType::RowLink { table } => table.clone(),
                _ => first_table,
            },
            under: match (&c.ty, &book) {
                (ColumnType::NodeLink { under: Some(u) }, Some(b)) => b.display_name(u),
                _ => String::new(),
            },
            formula: match (&c.ty, &book) {
                (ColumnType::Formula { formula, .. }, Some(b)) => formula::to_shown(b, Some(table), formula),
                _ => "=".to_string(),
            },
            format: c.ty.format().as_str().to_string(),
            error: None,
        },
        None => ColumnForm {
            table: table.to_string(),
            col: None,
            result: None,
            name: String::new(),
            kind: if t.is_summary() { "formula".to_string() } else { "text".to_string() },
            target: first_table,
            under: String::new(),
            formula: "=".to_string(),
            format: "auto".to_string(),
            error: None,
        },
    };
    ui.column_form.set(Some(form));
}

pub(crate) fn close_column(store: AppStore, pane: PaneId) {
    store.pane(pane).sheet_ui.column_form.set(None);
}

pub(super) fn form_error(store: AppStore, pane: PaneId, sentence: impl Into<String>) {
    let s = sentence.into();
    store.pane(pane).sheet_ui.column_form.update(|f| {
        if let Some(f) = f {
            f.error = Some(s);
        }
    });
}

/// "Done" in the column settings.
pub(crate) fn apply_column(store: AppStore, pane: PaneId) {
    let ui = store.pane(pane).sheet_ui;
    let Some(form) = untracked(|| ui.column_form.get()) else { return };
    aim(pane, Some(&form.table));
    let name = doc::column_name_from(&form.name);
    if name.is_empty() {
        return form_error(store, pane, "Give the column a name.");
    }
    if let Some(index) = form.result {
        // Renamed by the column's key, so the rename stays with the column
        // when the summary's formula changes (contract section 4).
        let key = book_for(store, pane)
            .and_then(|book| {
                let engine = Engine::new(&book);
                let ct = engine.compute_table(&book.home, &form.table).ok()?;
                ct.columns.iter().filter(|c| c.id.is_none()).nth(index).and_then(|c| c.result_key.clone())
            })
            .map(ResultKey::Key)
            .unwrap_or(ResultKey::Pos(index));
        let edited = local_edit(store, pane, |t| {
            t.set_header(&form.table, &ResultKey::Pos(index), None)?;
            t.set_header(&form.table, &key, Some(&name))
        });
        if edited.is_some() {
            ui.column_form.set(None);
        }
        return;
    }
    let Some(snap) = snapshot(pane) else { return };
    let Some(table) = snap.table(&form.table) else { return };
    if table.columns.iter().any(|c| Some(&c.id) != form.col.as_ref() && c.name.eq_ignore_ascii_case(&name)) {
        return form_error(store, pane, format!("{} already has a column called \"{name}\".", table.name));
    }
    let Some(book) = book_for(store, pane) else { return };
    let spec = pimble_sheet::ops::ColumnSpec {
        kind: Some(form.kind.as_str()),
        target: Some(form.target.as_str()),
        under: Some(form.under.as_str()),
        formula: Some(form.formula.as_str()),
        format: Some(form.format.as_str()),
    };
    let ty = match pimble_sheet::ops::column_type(&book, &snap, Some(&form.table), &spec, None, &|e| e.message.clone()) {
        Ok(ty) => ty,
        Err(sentence) => return form_error(store, pane, sentence),
    };
    let done = match &form.col {
        None => local_edit(store, pane, |t| t.add_column(&form.table, &name, ty, Placement::Last).map(|_| ())),
        Some(col) => {
            let Some(old) = table.column(col).cloned() else {
                ui.column_form.set(None);
                return;
            };
            let carried = if pimble_sheet::ops::carries_over(&old.ty, &ty) { carry_over(store, pane, table, &old, &ty) } else { Vec::new() };
            let rename = (old.name != name).then_some(name.as_str());
            let retyped = (old.ty != ty).then_some(&ty);
            local_edit(store, pane, |t| pimble_sheet::ops::change_column(t, table, col, rename, retyped, &carried))
        }
    };
    if done.is_some() {
        ui.column_form.set(None);
    }
}

/// Each row's value carried over to a new type (`pimble_sheet::ops::carry_over`):
/// computed values as this pane shows them, and links by the labels its
/// picker offers.
pub(super) fn carry_over(store: AppStore, pane: PaneId, table: &pimble_sheet::TableSnap, old: &pimble_sheet::ColumnSnap, ty: &ColumnType) -> Vec<(String, Option<Stored>)> {
    let shown = untracked(|| store.pane(pane).sheet_ui.tables.get());
    let view = shown.iter().find(|t| t.id == table.id);
    let ci = view.and_then(|v| v.columns.iter().position(|c| c.key == old.id));
    let text_of = |row: &str| {
        view.and_then(|v| v.rows.iter().find(|x| x.id == row))
            .and_then(|x| ci.and_then(|i| x.cells.get(i)))
            .filter(|c| c.error.is_none())
            .map(|c| c.text.clone())
    };
    pimble_sheet::ops::carry_over(table, old, ty, &text_of, &link_choices(store, pane, ty), today())
}

pub(crate) fn delete_column(store: AppStore, pane: PaneId) {
    let ui = store.pane(pane).sheet_ui;
    let Some(form) = untracked(|| ui.column_form.get()) else { return };
    aim(pane, Some(&form.table));
    if let Some(col) = &form.col {
        if local_edit(store, pane, |t| t.delete_column(&form.table, col)).is_some() {
            ui.column_form.set(None);
        }
    }
}

/// Delete column `col` of `table` (the sheet toolbar's "Delete Column").
pub(crate) fn delete_column_of(store: AppStore, pane: PaneId, table: &str, col: &str) {
    commit(store, pane, Move::Stay);
    aim(pane, Some(table));
    if local_edit(store, pane, |t| t.delete_column(table, col)).is_some() {
        let ui = store.pane(pane).sheet_ui;
        if untracked(|| ui.column_form.get()).is_some_and(|f| f.table == table && f.col.as_deref() == Some(col)) {
            ui.column_form.set(None);
        }
    }
}

/// The tables a link column can point at, for the column settings.
pub(crate) fn plain_tables(pane: PaneId) -> Vec<(String, String)> {
    snapshot(pane)
        .map(|s| s.tables.iter().filter(|t| !t.is_summary()).map(|t| (t.id.clone(), t.name.clone())).collect())
        .unwrap_or_default()
}
