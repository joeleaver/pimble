//! Typing in a cell: starting, moving, committing, and the nodes a link cell creates.

use super::*;

/// A press on a cell: a typed cell starts typing; a computed one shows its
/// formula in the formula bar.
pub(crate) fn cell_pressed(store: AppStore, pane: PaneId, key: CellKey) {
    let ui = store.pane(pane).sheet_ui;
    if untracked(|| ui.editing.get()).as_ref() == Some(&key) {
        return;
    }
    commit(store, pane, Move::Stay);
    aim(pane, Some(&key.table));
    ui.last.set(Some(key.clone()));
    let typed = column_of(pane, &key).is_some_and(|(t, c)| !t.is_summary() && !matches!(c.ty, ColumnType::Formula { .. }));
    if typed {
        ui.selected.set(None);
        begin_typing(store, pane, key);
    } else {
        ui.selected.set(Some(key));
        refresh_formula_bar(store, pane);
    }
}

pub(super) fn begin_typing(store: AppStore, pane: PaneId, key: CellKey) {
    tracing::debug!("sheet typing in {key:?}");
    aim(pane, Some(&key.table));
    let ui = store.pane(pane).sheet_ui;
    let Some((table, col)) = column_of(pane, &key) else { return };
    let text = key
        .row
        .as_ref()
        .and_then(|r| table.row(r))
        .and_then(|r| r.cells.get(&col.id).cloned())
        .map(|stored| {
            let choices = link_choices(store, pane, &col.ty);
            input::edit_text(&stored, &col.ty, &|s: &Stored| {
                choices.iter().find(|(_, v)| v == s).map(|(l, _)| l.clone()).unwrap_or_default()
            })
        })
        .unwrap_or_default();
    ui.edit_text.set(text);
    ui.choices.set(Vec::new());
    ui.choice.set(None);
    ui.editing.set(Some(key));
    if matches!(col.ty, ColumnType::RowLink { .. } | ColumnType::NodeLink { .. }) {
        filter_choices(store, pane, true);
    }
    // The nodes a link-to-a-node column chooses from may not be here yet.
    if let ColumnType::NodeLink { under: Some(u) } = &col.ty {
        store.send(BackendCommand::GetChildren { store_id: u.store, node_id: u.node });
    }
    TYPING.with(|t| t.set(Some(pane)));
    rinch::core::set_keyboard_interceptor(move |data| {
        let key = data.key.clone();
        let handled = matches!(key.as_str(), "Enter" | "Tab" | "Escape" | "ArrowUp" | "ArrowDown");
        // The interceptor hears releases too: act on the press only, and
        // keep the release from the runtime as well.
        if data.kind != rinch::core::KeyEventKind::Down {
            return handled;
        }
        if handled {
            run_on_main_thread(move || typing_key(store, pane, &key));
        }
        handled
    });
    ui::focus_edit_input(pane);
}

thread_local! {
    /// The pane whose cell is being typed into, if any.
    pub(super) static TYPING: Cell<Option<PaneId>> = const { Cell::new(None) };
}

pub(super) fn end_typing() {
    if TYPING.with(|t| t.take()).is_some() {
        rinch::core::clear_keyboard_interceptor();
    }
}

/// A key pressed in one of pane `pane`'s tables in text, which the editor
/// offers its node view before anything else (the keyboard interceptor a
/// sheet node's typing uses never hears it): what typing in a cell or in a
/// one-line field does with it, a turn later. `true` when it was used.
pub(crate) fn key_in_table(store: AppStore, pane: PaneId, key: &str) -> bool {
    if TYPING.with(Cell::get) == Some(pane) {
        if key == "Escape" && untracked(|| store.pane(pane).sheet_ui.choice.get()).is_none() {
            // The edit is dropped and, the cell's input gone, the keyboard
            // goes back to the text after the table: rinch does that with
            // an Escape the view leaves.
            cancel(store, pane);
            return false;
        }
        if !matches!(key, "Enter" | "Tab" | "Escape" | "ArrowUp" | "ArrowDown") {
            return false;
        }
        let key = key.to_string();
        let _ = set_timeout(0, move || typing_key(store, pane, &key));
        return true;
    }
    ui::field_key(store, pane, key)
}

/// Where typing goes after a commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Move {
    Stay,
    Down,
    Up,
    Right,
}

pub(super) fn typing_key(store: AppStore, pane: PaneId, key: &str) {
    tracing::debug!("sheet typing key {key}");
    let ui = store.pane(pane).sheet_ui;
    let choices = untracked(|| ui.choices.get());
    let choice = untracked(|| ui.choice.get());
    match key {
        "Escape" if !choices.is_empty() && choice.is_some() => ui.choice.set(None),
        "Escape" => cancel(store, pane),
        "ArrowDown" | "ArrowUp" if !choices.is_empty() => {
            let n = choices.len();
            let next = match (choice, key) {
                (None, "ArrowDown") => 0,
                (None, _) => n - 1,
                (Some(i), "ArrowDown") => (i + 1).min(n - 1),
                (Some(i), _) => i.saturating_sub(1),
            };
            ui.choice.set(Some(next));
        }
        "ArrowDown" => commit(store, pane, Move::Down),
        "ArrowUp" => commit(store, pane, Move::Up),
        "Enter" | "Tab" => {
            if let Some(i) = choice {
                if let Some(label) = choices.get(i) {
                    ui.edit_text.set(label.clone());
                }
            }
            commit(store, pane, if key == "Tab" { Move::Right } else { Move::Down });
        }
        _ => {}
    }
}

/// The text in the cell changed: a link cell's choices follow it.
pub(crate) fn typed(store: AppStore, pane: PaneId, text: String) {
    let ui = store.pane(pane).sheet_ui;
    ui.edit_text.set(text);
    filter_choices(store, pane, false);
}

pub(super) fn filter_choices(store: AppStore, pane: PaneId, all: bool) {
    let ui = store.pane(pane).sheet_ui;
    let Some(key) = untracked(|| ui.editing.get()) else { return };
    let Some((_, col)) = column_of(pane, &key) else { return };
    if !matches!(col.ty, ColumnType::RowLink { .. } | ColumnType::NodeLink { .. }) {
        return;
    }
    let q = if all { String::new() } else { untracked(|| ui.edit_text.get()).trim().to_lowercase() };
    let all: Vec<String> = link_choices(store, pane, &col.ty).into_iter().map(|(l, _)| l).collect();
    let exact = all.iter().any(|l| l.to_lowercase() == q);
    let mut labels: Vec<String> = all.into_iter().filter(|l| l.to_lowercase().contains(&q)).collect();
    // A name that is not there yet can be made under the column's parent
    // (contract section 3).
    let offer = match (&col.ty, q.is_empty() || exact) {
        (ColumnType::NodeLink { under: Some(u) }, false) => {
            let typed = untracked(|| ui.edit_text.get()).trim().to_string();
            let parent = store.display_label(u.store, u.node);
            let label = format!("Create \"{typed}\" under {parent}");
            labels.push(label.clone());
            Some(CreateOffer { label, title: typed, under: *u })
        }
        _ => None,
    };
    OFFER.with(|o| *o.borrow_mut() = offer);
    ui.choice.set(if q.is_empty() || labels.is_empty() { None } else { Some(0) });
    ui.choices.set(labels);
}

/// The "Create ... under ..." choice of the link cell being typed into.
pub(super) struct CreateOffer {
    label: String,
    title: String,
    under: NodeRef,
}

/// A node being made for a link cell: where its link goes when it arrives.
pub(super) struct CreateJob {
    pane: PaneId,
    slot: Slot,
    node: (StoreId, NodeId),
    key: CellKey,
    /// The parent it is made under.
    under: Option<NodeId>,
}

thread_local! {
    pub(super) static OFFER: RefCell<Option<CreateOffer>> = const { RefCell::new(None) };
    pub(super) static CREATES: RefCell<HashMap<u64, CreateJob>> = RefCell::new(HashMap::new());
    /// Request ids of node creations for link cells.
    pub(super) static NEXT_CREATE: Cell<u64> = const { Cell::new(3 << 48) };
}

/// The children of a node arrived: a link-to-a-node cell being typed into
/// that chooses from them shows them.
pub(crate) fn children_loaded(store: AppStore, store_id: StoreId, parent_id: NodeId) {
    let Some(pane) = TYPING.with(Cell::get) else { return };
    let Some(key) = untracked(|| store.pane(pane).sheet_ui.editing.get()) else { return };
    if let Some((_, col)) = column_of(pane, &key) {
        if matches!(col.ty, ColumnType::NodeLink { under: Some(u) } if u.store == store_id && u.node == parent_id) {
            filter_choices(store, pane, false);
        }
    }
}

/// A node made for a link cell: the cell links to it.
pub(crate) fn node_created(store: AppStore, request: u64, store_id: StoreId, node_id: NodeId) {
    let Some(job) = CREATES.with(|c| c.borrow_mut().remove(&request)) else { return };
    // It gets its siblings' field names, empty (contract section 3).
    let names: Vec<String> = {
        let mut names: Vec<String> = Vec::new();
        let all: Vec<(StoreId, NodeId)> = untracked(|| store.node_data.with(|m| m.keys().copied().collect()));
        for (s, n) in all {
            if s != store_id || n == node_id {
                continue;
            }
            let Some(sig) = store.get_node_signal(s, n) else { continue };
            let (parent, fields) = untracked(|| sig.with(|node| (node.parent_id, node.metadata.fields.clone())));
            if parent.is_some() && parent == job.under {
                for (name, _) in fields {
                    if !names.iter().any(|x| x.eq_ignore_ascii_case(&name)) {
                        names.push(name);
                    }
                }
            }
        }
        names
    };
    for name in names {
        crate::fields::write(store, store_id, node_id, &name, Some(""));
    }
    if with_slot(job.slot, |s| (s.store_id, s.node_id)) != Some(job.node) {
        return;
    }
    aim(job.pane, Some(&job.key.table));
    let value = Stored::Node(node_ref(store_id, node_id));
    match &job.key.row {
        Some(row) => {
            local_edit(store, job.pane, |t| t.set_cell(&job.key.table, row, &job.key.col, Some(&value)));
        }
        None => {
            local_edit(store, job.pane, |t| t.add_row(&job.key.table, Placement::Last, &[(job.key.col.clone(), value.clone())]));
        }
    }
}

/// A press on one of a link cell's choices.
pub(crate) fn choose(store: AppStore, pane: PaneId, label: String) {
    store.pane(pane).sheet_ui.edit_text.set(label);
    commit(store, pane, Move::Stay);
}

pub(crate) fn cancel(store: AppStore, pane: PaneId) {
    end_typing();
    let ui = store.pane(pane).sheet_ui;
    ui.editing.set(None);
    ui.choices.set(Vec::new());
}

/// A press in pane `pane` outside its tables (in its text, its strip): a
/// cell of a table in its text stops being typed in (what was typed is
/// written) and stops being chosen, so the toolbar follows the press to the
/// text (docs/TOOLBAR_CONTRACT.md "Which toolbar"). A sheet node's pane keeps
/// its cell.
pub(crate) fn pressed_outside(store: AppStore, pane: PaneId) {
    let state = store.pane(pane);
    if untracked(|| state.show_sheet.get()) {
        return;
    }
    let ui = state.sheet_ui;
    if untracked(|| ui.editing.get()).is_some() {
        commit(store, pane, Move::Stay);
    }
    if untracked(|| ui.selected.get()).is_some() {
        ui.selected.set(None);
    }
}

/// Write what was typed into the cell being edited, then move.
pub(crate) fn commit(store: AppStore, pane: PaneId, mv: Move) {
    let ui = store.pane(pane).sheet_ui;
    let Some(key) = untracked(|| ui.editing.get()) else { return };
    end_typing();
    ui.editing.set(None);
    ui.choices.set(Vec::new());
    let text = untracked(|| ui.edit_text.get());
    let Some((table, col)) = column_of(pane, &key) else { return };
    // "Create ... under ...": the node is made, and the cell links to it
    // when it arrives.
    if let Some(offer) = OFFER.with(|o| o.borrow_mut().take()).filter(|o| o.label == text) {
        let slot = current(pane);
        let Some(node) = with_slot(slot, |s| (s.store_id, s.node_id)) else { return };
        let request = NEXT_CREATE.with(|n| n.replace(n.get() + 1));
        CREATES.with(|c| c.borrow_mut().insert(request, CreateJob { pane, slot, node, key: key.clone(), under: Some(offer.under.node) }));
        store.send(BackendCommand::CreateNode {
            store_id: offer.under.store,
            parent_id: Some(offer.under.node),
            title: offer.title,
            init: Some(NodeInit {
                node_type: node_types::DOCUMENT.to_string(),
                content: Vec::new(),
                custom: vec![(pimble_core::custom_keys::EXPLICIT_TITLE.to_string(), serde_json::json!(true))],
                request: Some(request),
            }),
            place: pimble_core::Place::Last,
        });
        return;
    }
    let trimmed = text.trim();
    let mut row_id = key.row.clone();
    if trimmed.starts_with('=') && trimmed.len() > 1 {
        // Excel Tables: a formula typed into an empty column becomes the
        // whole column's formula.
        let others_empty = table.rows.iter().all(|r| Some(&r.id) == key.row.as_ref() || !r.cells.contains_key(&col.id));
        if !others_empty {
            say(store, pane, format!("{} holds typed values. To make it a formula column, change its type.", col.name));
            return;
        }
        let Some(book) = book_for(store, pane) else { return };
        match formula::to_stored(&book, Some(&table.id), trimmed) {
            Ok(stored) => {
                let format = col.ty.format();
                local_edit(store, pane, |t| {
                    if let Some(r) = &key.row {
                        t.set_cell(&table.id, r, &col.id, None)?;
                    }
                    t.set_column_type(&table.id, &col.id, ColumnType::Formula { formula: stored, format })?;
                    if table.rows.is_empty() {
                        t.add_row(&table.id, Placement::Last, &[])?;
                    }
                    Ok(())
                });
            }
            Err(e) => say(store, pane, e.message),
        }
        return;
    }
    let choices = link_choices(store, pane, &col.ty);
    let value = input::parse_input(&col.ty, &text, today(), &|label: &str| {
        choices.iter().find(|(l, _)| l.eq_ignore_ascii_case(label.trim())).map(|(_, v)| v.clone())
    });
    let current = key.row.as_ref().and_then(|r| table.row(r)).and_then(|r| r.cells.get(&col.id).cloned());
    if value == current {
        // Nothing changed: no edit.
    } else if let Some(row) = &key.row {
        local_edit(store, pane, |t| t.set_cell(&table.id, row, &col.id, value.as_ref()));
    } else if let Some(v) = &value {
        row_id = local_edit(store, pane, |t| t.add_row(&table.id, Placement::Last, &[(col.id.clone(), v.clone())]));
    }
    move_typing(store, pane, &key, row_id, mv);
}

pub(super) fn move_typing(store: AppStore, pane: PaneId, key: &CellKey, row: Option<String>, mv: Move) {
    tracing::debug!("sheet move {mv:?} from {key:?} (row now {row:?})");
    if mv == Move::Stay {
        return;
    }
    let Some(snap) = snapshot(pane) else { return };
    let Some(table) = snap.table(&key.table) else { return };
    // Rotated, the screen's down is the record's next field and its right the
    // next record (contract section 4c).
    let mv = match (table.rotated, mv) {
        (false, mv) => mv,
        (true, Move::Down) => return move_rotated(store, pane, table, key, row, true),
        (true, Move::Up) => return move_rotated(store, pane, table, key, row, false),
        (true, Move::Right) => Move::Down,
        (true, Move::Stay) => Move::Stay,
    };
    let typed: Vec<&str> = table
        .columns
        .iter()
        .filter(|c| !matches!(c.ty, ColumnType::Formula { .. }))
        .map(|c| c.id.as_str())
        .collect();
    let rows: Vec<Option<String>> = table.rows.iter().map(|r| Some(r.id.clone())).chain(std::iter::once(None)).collect();
    let at = rows.iter().position(|r| *r == row).unwrap_or(rows.len() - 1);
    let next = match mv {
        Move::Right => {
            let i = typed.iter().position(|c| *c == key.col).map(|i| i + 1).unwrap_or(0);
            match typed.get(i) {
                Some(c) => CellKey { table: key.table.clone(), row: row.clone(), col: c.to_string() },
                // Past the last column: the next row's first.
                None => CellKey {
                    table: key.table.clone(),
                    row: rows.get(at + 1).cloned().flatten(),
                    col: typed.first().map(|c| c.to_string()).unwrap_or_default(),
                },
            }
        }
        Move::Down if row.is_none() => {
            // Enter on the new-row line that made a row: the line again,
            // first column, for the next entry.
            CellKey { table: key.table.clone(), row: None, col: typed.first().map(|c| c.to_string()).unwrap_or_default() }
        }
        Move::Down => CellKey { table: key.table.clone(), row: rows.get(at + 1).cloned().flatten(), col: key.col.clone() },
        Move::Up => CellKey { table: key.table.clone(), row: rows.get(at.saturating_sub(1)).cloned().flatten(), col: key.col.clone() },
        Move::Stay => return,
    };
    let next = if key.row.is_none() && mv == Move::Down && row.is_some() {
        CellKey { table: key.table.clone(), row: None, col: typed.first().map(|c| c.to_string()).unwrap_or_default() }
    } else {
        next
    };
    if !next.col.is_empty() {
        begin_typing(store, pane, next);
    }
}

/// In a rotated table, the record's next (or previous) typed field.
pub(super) fn move_rotated(store: AppStore, pane: PaneId, table: &pimble_sheet::TableSnap, key: &CellKey, row: Option<String>, down: bool) {
    let typed: Vec<&str> = table.columns.iter().filter(|c| !matches!(c.ty, ColumnType::Formula { .. })).map(|c| c.id.as_str()).collect();
    let Some(i) = typed.iter().position(|c| *c == key.col) else { return };
    let next = if down { typed.get(i + 1) } else { i.checked_sub(1).and_then(|j| typed.get(j)) };
    if let Some(col) = next {
        begin_typing(store, pane, CellKey { table: key.table.clone(), row, col: col.to_string() });
    }
}
