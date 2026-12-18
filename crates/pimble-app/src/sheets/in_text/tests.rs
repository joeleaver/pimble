//! Sheets in text in rinch's headless harness: tables drawn where their
//! atoms are, formulas reading other notes, link cells, embedded sheet nodes.

use super::*;
use crate::protocol::{BackendEvent, BackendHandle};
use crossbeam_channel::bounded;

const P: [PaneId; MAX_PANES] = PaneId::ALL;

fn store_with_commands() -> (AppStore, crossbeam_channel::Receiver<BackendCommand>) {
    let store = AppStore::new();
    let (cmd_tx, cmd_rx) = bounded::<BackendCommand>(512);
    let (_event_tx, event_rx) = bounded::<BackendEvent>(1);
    store.backend.set(Some(BackendHandle { cmd_tx: cmd_tx.into(), event_rx }));
    crate::links::set_app_store(store);
    (store, cmd_rx)
}

fn broadcasts(sent: &[BackendCommand], node: NodeId) -> usize {
    sent.iter().filter(|c| matches!(c, BackendCommand::BroadcastChanges { node_id, .. } if *node_id == node)).count()
}

fn table_ids(pane: PaneId) -> Vec<String> {
    snapshot(pane).map(|s| s.tables.iter().map(|t| t.id.clone()).collect()).unwrap_or_default()
}

/// Insert > "Sheet" (contract section 1): a table in the note's `data`
/// and its atom at the caret, both sent; the text shows it.
#[test]
fn insert_sheet_makes_a_table_and_its_atom() {
    let (store, commands) = store_with_commands();
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    crate::editor::start_editing(store, P[0], store_id, node_id, &[]);
    assert!(holds_text(P[0]));
    let _ = commands.try_iter().count();

    insert_sheet(store);
    let ids = table_ids(P[0]);
    assert_eq!(ids.len(), 1);
    assert_eq!(embedded_ids(P[0]), ids, "the atom names the table");
    assert_eq!(untracked(|| store.pane(P[0]).sheet_ui.embedded.get()), ids);
    assert!(untracked(|| lost_tables(store.pane(P[0]).sheet_ui, P[0])).is_empty());
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert!(broadcasts(&sent, node_id) >= 2, "the table and the atom both travel");
    crate::editor::stop_editing(store, P[0]);
    assert!(!holds_text(P[0]));
}

/// Two panes on one note: a table edit in one reaches the other's tables
/// and its editor's document; typing in the other's editor reaches the
/// first's copy of the document.
#[test]
fn two_panes_on_one_note_share_its_tables() {
    let (store, _commands) = store_with_commands();
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    crate::editor::start_editing(store, P[0], store_id, node_id, &[]);
    crate::editor::start_editing(store, P[1], store_id, node_id, &[]);
    insert_sheet(store);
    let ids = table_ids(P[0]);
    assert_eq!(table_ids(P[1]), ids, "the other pane's tables");
    assert_eq!(embedded_ids(P[1]), ids, "the other pane's text shows the atom");

    // The other editor's document has the table too: its snapshot carries it.
    let snap = crate::editor::editor(P[1]).collab_snapshot().expect("a session");
    let doc = NodeDoc::load(&snap).unwrap();
    assert_eq!(Sheets::of_node(&doc).read().tables.len(), 1);

    // Typing in P[1]: P[0]'s copy takes it.
    let before = with_session(P[0], |s| s.doc.state_vector()).unwrap();
    crate::editor::editor(P[1]).insert_text("hello");
    let after = with_session(P[0], |s| s.doc.state_vector()).unwrap();
    assert_ne!(before, after, "the typing reached the first pane's document");
}

/// The table's "×" in text takes its atom out; the table is listed under
/// the text, "Put Back" brings it back, "Delete" deletes it.
#[test]
fn a_table_out_of_the_text_is_listed_and_put_back() {
    let (store, _commands) = store_with_commands();
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    crate::editor::start_editing(store, P[0], store_id, node_id, &[]);
    insert_sheet(store);
    let id = table_ids(P[0]).remove(0);
    let ui = store.pane(P[0]).sheet_ui;

    delete_table(store, P[0], &id);
    assert!(embedded_ids(P[0]).is_empty());
    assert_eq!(table_ids(P[0]), vec![id.clone()], "the table stays");
    assert_eq!(untracked(|| lost_tables(ui, P[0])).into_iter().map(|(i, _)| i).collect::<Vec<_>>(), vec![id.clone()]);

    put_back(P[0], &id);
    assert_eq!(embedded_ids(P[0]), vec![id.clone()]);
    assert!(untracked(|| lost_tables(ui, P[0])).is_empty());

    delete_table(store, P[0], &id);
    discard_table(store, P[0], &id);
    assert!(table_ids(P[0]).is_empty());
    assert!(untracked(|| lost_tables(ui, P[0])).is_empty());
}

/// "Convert to Sheet Node": a sheet node under the note with the table
/// (ids kept); once made, the table's place in the text is a link to it
/// and the note no longer holds the table. A table another reads stays.
#[test]
fn convert_moves_a_table_to_a_sheet_node_of_its_own() {
    let (store, commands) = store_with_commands();
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    crate::editor::start_editing(store, P[0], store_id, node_id, &[]);
    insert_sheet(store);
    let id = table_ids(P[0]).remove(0);
    let _ = commands.try_iter().count();

    convert_to_sheet_node(store, P[0], &id);
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    let (request, content) = sent
        .iter()
        .find_map(|c| match c {
            BackendCommand::CreateNode { parent_id: Some(p), init: Some(init), .. } if *p == node_id => {
                Some((init.request.expect("a request"), init.content.clone()))
            }
            _ => None,
        })
        .expect("a sheet node under the note");
    let made = NodeDoc::load(&content).unwrap();
    assert!(Sheets::of_node(&made).table(&id).is_some(), "the table, under its own id");

    let new_node = NodeId::new();
    node_created(store, request, store_id, new_node);
    assert!(embedded_ids(P[0]).is_empty());
    assert!(table_ids(P[0]).is_empty(), "the note no longer holds it");
    assert_eq!(embedded_nodes(P[0]), vec![(store_id, new_node)], "its place in the text shows the sheet node");

    // Two tables, one linking to the other: neither moves.
    insert_sheet(store);
    insert_sheet(store);
    let ids = table_ids(P[0]);
    local_edit(store, P[0], |t| t.add_column(&ids[0], "other", ColumnType::RowLink { table: ids[1].clone() }, Placement::Last).map(|_| ()));
    let _ = commands.try_iter().count();
    convert_to_sheet_node(store, P[0], &ids[1]);
    assert!(commands.try_iter().all(|c| !matches!(c, BackendCommand::CreateNode { .. })));
    assert!(untracked(|| store.pane(P[0]).sheet_ui.message.get()).is_some_and(|m| m.contains("cannot move")));

    // A formula reading the moved table: it names the new node after.
    let third = local_edit(store, P[0], |t| new_table(t, "Totals")).unwrap();
    local_edit(store, P[0], |t| {
        t.add_column(&third, "sum", ColumnType::Formula { formula: format!("=SUM({{t:{}}}[{{c:x}}])", ids[0]), format: pimble_sheet::Format::Auto }, Placement::Last)
            .map(|_| ())
    });
    let link = snapshot(P[0]).unwrap().table(&ids[0]).unwrap().columns.last().unwrap().id.clone();
    local_edit(store, P[0], |t| t.delete_column(&ids[0], &link));
    let _ = commands.try_iter().count();
    convert_to_sheet_node(store, P[0], &ids[0]);
    let request = commands
        .try_iter()
        .find_map(|c| match c {
            BackendCommand::CreateNode { init: Some(init), .. } => init.request,
            _ => None,
        })
        .expect("it moves: only a row link ties a table");
    let new_node = NodeId::new();
    node_created(store, request, store_id, new_node);
    let totals = snapshot(P[0]).unwrap().table(&third).cloned().unwrap();
    let formula = totals.columns.iter().find_map(|c| match &c.ty {
        ColumnType::Formula { formula, .. } => Some(formula.clone()),
        _ => None,
    });
    let token = formula::note_token(&node_ref(store_id, new_node));
    assert_eq!(formula, Some(format!("=SUM({token}!{{t:{}}}[{{c:x}}])", ids[0])));
}

/// A peer's table and its atom, arriving together (the MCP's
/// create_table): the text shows it, and it is not listed as lost.
#[test]
fn a_peers_table_in_text_is_shown_not_lost() {
    let (store, _commands) = store_with_commands();
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    crate::editor::start_editing(store, P[0], store_id, node_id, &[]);
    crate::editor::editor(P[0]).insert_text("Trip");
    let mut peer = NodeDoc::load(&crate::editor::editor(P[0]).collab_snapshot().unwrap()).unwrap();
    let before = peer.state_vector();
    let made = Sheets::of_node(&peer).edit(|t| new_table(t, "Budget"));
    let id = made.result.unwrap();
    peer.append_markdown(&format!("<div data-pm-type=\"embed\" data-sheet=\"{id}\"></div>\n")).unwrap();
    let bytes = peer.diff_since(&before).unwrap();

    crate::editor::apply_remote(store, store_id, node_id, &bytes);
    crate::sheets::apply_remote(store, store_id, node_id, &bytes);
    assert_eq!(embedded_ids(P[0]), vec![id.clone()]);
    assert_eq!(untracked(|| store.pane(P[0]).sheet_ui.embedded.get()), vec![id]);
    assert!(untracked(|| lost_tables(store.pane(P[0]).sheet_ui, P[0])).is_empty());
}

/// A link-to-a-node column under a parent: typing a name that is not
/// there offers "Create ... under ...", which makes the node there and
/// links the cell to it when it arrives.
#[test]
fn a_node_link_cell_creates_the_node_it_names() {
    let (store, commands) = store_with_commands();
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    let projects = NodeId::new();
    let mut parent = pimble_core::Node::new("document");
    parent.id = projects;
    parent.metadata.title = "Projects".into();
    store.upsert_node(store_id, &parent);
    // A project already there, with a field.
    let mut deck = pimble_core::Node::new("document");
    deck.metadata.title = "Fence".into();
    deck.parent_id = Some(projects);
    deck.metadata.fields = vec![("rate".into(), "90".into())];
    store.upsert_node(store_id, &deck);
    crate::editor::start_editing(store, P[0], store_id, node_id, &[]);
    insert_sheet(store);
    let table = table_ids(P[0]).remove(0);
    let col = local_edit(store, P[0], |t| {
        t.add_column(&table, "project", ColumnType::NodeLink { under: Some(node_ref(store_id, projects)) }, Placement::Last)
    })
    .unwrap();
    let _ = commands.try_iter().count();

    let key = CellKey { table: table.clone(), row: None, col: col.clone() };
    begin_typing(store, P[0], key);
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert!(sent.iter().any(|c| matches!(c, BackendCommand::GetChildren { node_id, .. } if *node_id == projects)), "its choices are fetched");
    typed(store, P[0], "Deck repair".to_string());
    let ui = store.pane(P[0]).sheet_ui;
    assert_eq!(untracked(|| ui.choices.get()), vec!["Create \"Deck repair\" under Projects".to_string()]);
    // (Fence does not match "Deck repair".)
    typing_key(store, P[0], "Enter");
    let request = commands
        .try_iter()
        .find_map(|c| match c {
            BackendCommand::CreateNode { parent_id: Some(p), title, init: Some(init), .. } if p == projects && title == "Deck repair" => init.request,
            _ => None,
        })
        .expect("the node is made under Projects");
    let made = NodeId::new();
    crate::sheets::node_created(store, request, store_id, made);
    // It got its siblings' field names, empty.
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    let fields: Vec<(String, Option<String>)> = sent
        .iter()
        .filter_map(|c| match c {
            BackendCommand::SetField { node_id: n, name, value, .. } if *n == made => Some((name.clone(), value.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(fields, vec![("rate".to_string(), Some(String::new()))]);
    let snap = snapshot(P[0]).unwrap();
    let row = &snap.table(&table).unwrap().rows[0];
    assert_eq!(row.cells.get(&col), Some(&Stored::Node(node_ref(store_id, made))));
    end_typing();
}

/// A note with one table of `amounts`, whose row this window holds (its
/// entry, no content), and its document.
fn a_note(store: AppStore, store_id: StoreId, title: &str, amounts: &[f64]) -> (NodeId, String, String, NodeDoc) {
    let doc = NodeDoc::new();
    let made = Sheets::of_node(&doc).edit(|t| {
        let table = t.create_table("Costs", Placement::Last)?;
        let col = t.add_column(&table, "amount", ColumnType::Number, Placement::Last)?;
        for a in amounts {
            t.add_row(&table, Placement::Last, &[(col.clone(), Stored::Number(*a))])?;
        }
        Ok((table, col))
    });
    let (table, col) = made.result.unwrap();
    let mut node = pimble_core::Node::new("document");
    node.metadata.title = title.into();
    node.content = doc.save();
    let id = node.id;
    store.upsert_node(store_id, &node);
    (id, table, col, doc)
}

fn cell_text(store: AppStore, pane: PaneId, table: &str, col_name: &str) -> String {
    let tables = untracked(|| store.pane(pane).sheet_ui.tables.get());
    let t = tables.iter().find(|t| t.id == table).unwrap();
    let i = t.columns.iter().position(|c| c.name == col_name).unwrap();
    t.rows[0].cells[i].text.clone()
}

/// Another note a formula reads (contract sections 6 and 7): resolved,
/// subscribed while read and let go after, a peer's edit of it shown,
/// and a deleted one `#REF!` with its sentence.
#[test]
fn a_note_a_formula_reads_is_resolved_held_and_followed() {
    let (store, commands) = store_with_commands();
    let store_id = StoreId::new();
    let (b, b_table, b_col, b_doc) = a_note(store, store_id, "Budget", &[40.0]);
    let node_id = NodeId::new();
    crate::editor::start_editing(store, P[0], store_id, node_id, &[]);
    insert_sheet(store);
    let table = table_ids(P[0]).remove(0);
    let token = formula::note_token(&node_ref(store_id, b));
    let total = format!("=SUM({token}!{{t:{b_table}}}[{{c:{b_col}}}])");
    let col = local_edit(store, P[0], |t| t.add_column(&table, "total", ColumnType::Formula { formula: total.clone(), format: pimble_sheet::Format::Auto }, Placement::Last)).unwrap();
    local_edit(store, P[0], |t| t.add_row(&table, Placement::Last, &[]).map(|_| ()));
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    let url = pimble_core::PimbleUrl::node(store_id, b);
    assert!(sent.iter().any(|c| matches!(c, BackendCommand::ResolveLink { url: u, .. } if *u == url)), "its resolution is asked");
    assert!(sent.iter().any(|c| matches!(c, BackendCommand::GetNode { node_id: n, .. } if *n == b)), "and its document, which no row holds");
    assert_ne!(cell_text(store, P[0], &table, "total"), "40", "nothing to read until it comes");
    crate::sheets::node_loaded(store, store_id, b, &b_doc.save());
    assert_eq!(cell_text(store, P[0], &table, "total"), "40", "the answer is read");

    assert!(reads::link_resolved(store, &url, &pimble_core::LinkResolution::Live { store_id, node_id: b }));
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert!(sent.iter().any(|c| matches!(c, BackendCommand::GetNode { node_id: n, .. } if *n == b)), "read afresh while read");
    assert!(store.is_editing(store_id, b));

    // A peer adds a row to Budget: the total follows.
    let before = b_doc.state_vector();
    Sheets::of_node(&b_doc).edit(|t| t.add_row(&b_table, Placement::Last, &[(b_col.clone(), Stored::Number(2.0))]).map(|_| ())).result.unwrap();
    let update = b_doc.diff_since(&before).unwrap();
    crate::sheets::apply_remote(store, store_id, b, &update);
    assert_eq!(cell_text(store, P[0], &table, "total"), "42");

    // No longer read: let go.
    local_edit(store, P[0], |t| t.delete_column(&table, &col));
    assert!(!store.is_editing(store_id, b));

    // A deleted note: #REF!, and why.
    let (gone, g_table, g_col, _) = a_note(store, store_id, "Old plan", &[1.0]);
    let token = formula::note_token(&node_ref(store_id, gone));
    let f = format!("=SUM({token}!{{t:{g_table}}}[{{c:{g_col}}}])");
    local_edit(store, P[0], |t| t.add_column(&table, "old", ColumnType::Formula { formula: f.clone(), format: pimble_sheet::Format::Auto }, Placement::Last).map(|_| ()));
    let url = pimble_core::PimbleUrl::node(store_id, gone);
    assert!(reads::link_resolved(store, &url, &pimble_core::LinkResolution::Deleted { store_id, node_id: gone }));
    let tables = untracked(|| store.pane(P[0]).sheet_ui.tables.get());
    let t = tables.iter().find(|t| t.id == table).unwrap();
    let i = t.columns.iter().position(|c| c.name == "old").unwrap();
    let cell = &t.rows[0].cells[i];
    assert_eq!(cell.text, "#REF!");
    assert!(cell.error.as_deref().is_some_and(|e| e.contains("deleted")), "{:?}", cell.error);
}

/// A sheet node embedded in a note (contract section 1): held while the
/// text shows it, its tables drawn among the pane's, an edit of them an
/// edit of the sheet node (reaching a pane that shows that node), and let
/// go when the embed leaves the text.
#[test]
fn an_embedded_sheet_node_is_held_shown_and_edited_as_itself() {
    let (store, commands) = store_with_commands();
    let store_id = StoreId::new();
    let (sheet, s_table, s_col, s_doc) = a_note(store, store_id, "Rates", &[10.0]);
    if let Some(sig) = store.get_node_signal(store_id, sheet) {
        sig.update(|n| n.node_type = pimble_core::node_types::SHEET.to_string());
    }
    let note = NodeId::new();
    crate::editor::start_editing(store, P[0], store_id, note, &[]);
    let content = s_doc.save();
    crate::sheets::start(store, P[1], store_id, sheet, &content);
    let _ = commands.try_iter().count();

    assert!(insert_node_embed(store, P[0], store_id, sheet, None));
    assert_eq!(embedded_nodes(P[0]), vec![(store_id, sheet)]);
    assert!(untracked(|| lost_tables(store.pane(P[0]).sheet_ui, P[0])).is_empty(), "its tables are not the note's lost ones");
    assert!(embed_holds(store_id, sheet));
    let tables = untracked(|| store.pane(P[0]).sheet_ui.tables.get());
    assert!(tables.iter().any(|t| t.id == s_table && t.node == (store_id, sheet)), "its table is among the pane's");
    assert!(!is_own_table(P[0], &s_table));

    // Typing in its table edits the sheet node.
    let _ = commands.try_iter().count();
    let row = Sheets::of_node(&NodeDoc::load(&content).unwrap()).read().tables[0].rows[0].id.clone();
    cell_pressed(store, P[0], CellKey { table: s_table.clone(), row: Some(row), col: s_col.clone() });
    typed(store, P[0], "12".into());
    typing_key(store, P[0], "Escape");
    cell_pressed(store, P[0], CellKey { table: s_table.clone(), row: None, col: s_col.clone() });
    typed(store, P[0], "5".into());
    commit(store, P[0], Move::Stay);
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert!(sent.iter().any(|c| matches!(c, BackendCommand::BroadcastChanges { node_id, .. } if *node_id == sheet)), "an edit of the sheet node");
    assert!(!sent.iter().any(|c| matches!(c, BackendCommand::BroadcastChanges { node_id, .. } if *node_id == note)), "not of the note");
    let other = with_session(P[1], |s| s.sheets.read().tables[0].rows.len()).unwrap();
    assert_eq!(other, 2, "the pane showing the sheet node has the new row");

    // Out of the text: let go.
    remove_node_embeds(P[0], store_id, sheet);
    assert!(!embed_holds(store_id, sheet));
    assert!(untracked(|| store.pane(P[0]).sheet_ui.tables.get()).iter().all(|t| t.node != (store_id, sheet)));
    end_typing();
}
