//! Computing what a slot shows: its tables run through the formula engine, as plain values for the view.

use super::*;

// ── Computing the view ───────────────────────────────────────────────────

pub(super) fn mark_of(ty: &ColumnType, snap: &SheetsSnap, book: &AppBook) -> (String, String) {
    match ty {
        ColumnType::Text => (String::new(), "Text".to_string()),
        ColumnType::Number => ("#".to_string(), "Number".to_string()),
        ColumnType::Money => ("$".to_string(), "Money".to_string()),
        ColumnType::Date => ("date".to_string(), "Date".to_string()),
        ColumnType::Hours => ("h".to_string(), "Hours".to_string()),
        ColumnType::RowLink { table } => {
            let name = snap.table(table).map(|t| t.name.clone()).unwrap_or_else(|| "?".to_string());
            (format!("→ {name}"), format!("Links to a row of {name}"))
        }
        ColumnType::NodeLink { under } => match under.and_then(|u| book.node(&u)) {
            Some(info) => (format!("→ {}", info.title), format!("Links to a node under {}", info.title)),
            None => ("→ node".to_string(), "Links to any node".to_string()),
        },
        ColumnType::Formula { .. } => ("ƒ".to_string(), String::new()),
    }
}

pub(super) fn is_numeric(f: Format) -> bool {
    matches!(f, Format::Number | Format::Money | Format::Hours | Format::Date | Format::Percent)
}

pub(super) fn cell_view(engine: &Engine<'_>, v: &Value, f: Format) -> CellView {
    match v {
        Value::Error(e) => CellView {
            text: if e.code == ErrorCode::Loading { "Loading…".to_string() } else { e.code.code().to_string() },
            error: Some(e.message.clone()),
            chip: None,
        },
        Value::Row(r) => CellView { text: engine.row_label(r), error: None, chip: Some(Chip::Row) },
        Value::Node(n) => CellView { text: engine.format_value(v, f), error: None, chip: Some(Chip::Node(n.store, n.node)) },
        _ => CellView { text: engine.format_value(v, f), error: None, chip: None },
    }
}

pub(super) fn table_view(engine: &Engine<'_>, book: &AppBook, snap: &SheetsSnap, computed: &ComputedTable) -> TableView {
    let table = snap.table(&computed.id);
    let mut result_index = 0;
    let columns: Vec<ColView> = computed
        .columns
        .iter()
        .map(|c| {
            let own = c.id.as_ref().and_then(|id| table.and_then(|t| t.column(id)));
            match own {
                Some(col) => {
                    let (mark, mut tip) = mark_of(&col.ty, snap, book);
                    if let ColumnType::Formula { formula, .. } = &col.ty {
                        tip = format!("Formula: {}", formula::to_shown(book, Some(&computed.id), formula));
                    }
                    ColView {
                        key: col.id.clone(),
                        name: col.name.clone(),
                        mark,
                        tip,
                        numeric: is_numeric(c.format),
                        computed: c.computed,
                        result: false,
                        width: col.width,
                        result_key: None,
                    }
                }
                None => {
                    let key = format!("r:{result_index}");
                    let result_key = c.result_key.clone().map(ResultKey::Key).unwrap_or(ResultKey::Pos(result_index));
                    let width = table.and_then(|t| t.result_widths.get(&result_key).copied());
                    result_index += 1;
                    ColView {
                        key,
                        name: c.name.clone(),
                        mark: String::new(),
                        tip: "From the summary's formula".to_string(),
                        numeric: is_numeric(c.format),
                        computed: true,
                        result: true,
                        width,
                        result_key: Some(result_key),
                    }
                }
            }
        })
        .collect();
    let rows = computed
        .rows
        .iter()
        .map(|r| RowView {
            id: r.id.clone(),
            cells: r.values.iter().zip(&computed.columns).map(|(v, c)| cell_view(engine, v, c.format)).collect(),
        })
        .collect();
    let source = table
        .and_then(|t| t.source.as_deref())
        .map(|s| formula::to_shown(book, Some(&computed.id), s))
        .unwrap_or_default();
    let summary_view = |s: &pimble_sheet::formula::ComputedSummaryRow| SummaryRowView {
        id: s.id.clone(),
        name: s.name.clone(),
        cells: s.values.iter().zip(&s.formats).map(|(v, f)| cell_view(engine, v, *f)).collect(),
    };
    let summary_rows = computed.summary_rows.iter().map(summary_view).collect();
    let row_index: HashMap<&str, usize> = computed.rows.iter().enumerate().map(|(i, r)| (r.id.as_str(), i)).collect();
    let groups = computed
        .groups
        .iter()
        .map(|g| GroupView {
            label: if g.label.is_empty() { "(blank)".to_string() } else { g.label.clone() },
            key: g.label.to_lowercase(),
            rows: g.rows.iter().filter_map(|id| row_index.get(id.as_str()).copied()).collect(),
            subtotals: g.subtotals.iter().map(summary_view).collect(),
        })
        .collect();
    let group_by = computed.group_by.and_then(|i| columns.get(i)).map(|c| c.key.clone());
    let mut view = TableView {
        id: computed.id.clone(),
        node: (book.home.store, book.home.node),
        name: computed.name.clone(),
        summary: computed.summary,
        source,
        error: computed.error.as_ref().map(|e| format!("{} {}", e.code.code(), e.message)),
        columns,
        rows,
        summary_rows,
        groups,
        group_by,
        rotated: table.is_some_and(|t| t.rotated),
        note: table.and_then(duplicate_summary_rows),
        version: 0,
    };
    let mut h = std::collections::hash_map::DefaultHasher::new();
    format!("{view:?}").hash(&mut h);
    view.version = h.finish();
    view
}

/// "Two summary rows here are called Total; rename one." when a merge left
/// two of one name (contract section 5).
pub(super) fn duplicate_summary_rows(t: &pimble_sheet::TableSnap) -> Option<String> {
    let mut seen: Vec<String> = Vec::new();
    for s in &t.summary_rows {
        let n = s.name.to_lowercase();
        if seen.contains(&n) {
            return Some(format!("Two summary rows here are called {}; rename one.", s.name));
        }
        seen.push(n);
    }
    None
}

/// Recompute pane `pane`'s tables and hand them to the view.
pub(crate) fn recompute(store: AppStore, pane: PaneId) {
    let Some(mut views) = compute_slot(store, Slot::Pane(pane)) else { return };
    // The sheet nodes its text embeds.
    for (s, n) in embeds_in(pane) {
        views.extend(compute_slot(store, Slot::Embed(s, n)).unwrap_or_default());
    }
    let ui = store.pane(pane).sheet_ui;
    ui.tables.set(views);
    refresh_formula_bar(store, pane);
    // A peer's update may have brought or taken a table's atom, and the
    // editor tells of its own changes only.
    in_text::text_changed(pane);
}

/// A slot's tables computed (and what its formulas read, held).
pub(super) fn compute_slot(store: AppStore, slot: Slot) -> Option<Vec<TableView>> {
    let book = book_in(store, slot)?;
    let home = book.home;
    let engine = Engine::new(&book);
    let snap = book.snaps.get(&home).cloned().unwrap_or_default();
    let views = match engine.compute_node(&home) {
        Ok(tables) => tables.iter().map(|t| table_view(&engine, &book, &snap, t)).collect(),
        Err(e) => {
            tracing::warn!("a sheet could not be computed: {e}");
            Vec::new()
        }
    };
    let read = book.reads.clone();
    let changed = with_slot(slot, |s| std::mem::replace(&mut s.reads, read.clone()) != read).unwrap_or(false);
    if changed {
        reads::sync(store);
    }
    Some(views)
}
