//! The sheet tools that read: a node's or a store's tables, one table, a
//! formula run without storing it, the formula guide, and the rows that
//! choose a node.

use std::collections::HashSet;

use pimble_api::book::{node_ref, reads_table, sheets_of, SheetBook};
use pimble_api::Addr;
use pimble_core::NodeEntry;
use pimble_sheet::{ColumnType, SheetsSnap};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::{tool, tool_router};

use super::params::*;
use super::*;

#[tool_router(router = reading_router, vis = "pub(super)")]
impl Pimble {
    /// Sheet tables: a node's (name, kind, columns with types, rows), every
    /// table in a store, or (with `reads`) the tables whose formulas read a
    /// given one.
    #[tool(name = "list_tables")]
    pub(super) async fn list_tables(&self, Parameters(p): Parameters<ListTablesParams>) -> Result<String, String> {
        if let Some(reads) = &p.reads {
            let name = p.node.as_deref().ok_or("Name the node whose table is read, with `node`.")?;
            let addr = self.resolve(name).await?;
            let node = self.api.node(addr).await?;
            let snap = sheets_of(&node);
            let target = find_table(&snap, reads)?.clone();
            let store = self.api.store_row(addr.store).await.ok_or("That node's store is not open.")?;
            let mut out = String::new();
            for (at, _, path, snap) in self.walk_store(&store).await {
                let book = SheetBook::new(node_ref(at), snap, SheetBook::local_today());
                for t in &book.home_snap().tables {
                    let mut formulas: Vec<&str> = t.source.as_deref().into_iter().collect();
                    formulas.extend(t.columns.iter().filter_map(|c| match &c.ty {
                        ColumnType::Formula { formula, .. } => Some(formula.as_str()),
                        _ => None,
                    }));
                    if formulas.iter().any(|f| reads_table(f, &node_ref(at), &node_ref(addr), &target.id)) {
                        out.push_str(&format!("- {} in {path} ({})\n", t.name, at.link()));
                    }
                }
            }
            if out.is_empty() {
                return Ok(format!("No table's formulas read {}.", target.name));
            }
            return Ok(format!("Tables that read {}:\n{out}", target.name));
        }
        let mut found: Vec<(Addr, NodeEntry, String, SheetsSnap)> = Vec::new();
        match (&p.node, &p.store) {
            (Some(name), _) => {
                let addr = self.resolve(name).await?;
                let node = self.api.node(addr).await?;
                self.present(addr).await;
                let path = self.api.path(addr).await;
                let snap = sheets_of(&node);
                found.push((addr, node.entry(), path, snap));
            }
            (None, Some(store)) => {
                let store = self.find_store(store).await?;
                found = self.walk_store(&store).await;
            }
            (None, None) => return Err("Name a node (`node`) or a store (`store`).".into()),
        }
        let mut out = String::new();
        for (addr, node, path, snap) in &found {
            if snap.tables.is_empty() {
                continue;
            }
            // The same book get_table computes with: the notes and fields its
            // formulas read, not this node's tables alone.
            let book = self.api.sheet_book(*addr, &[]).await?;
            out.push_str(&format!("{} {path} ({}):\n", place_of(&node.node_type), addr.link()));
            for t in &snap.tables {
                out.push_str(&format!("- {}\n", ops::table_summary(&book, snap, t)));
            }
        }
        if out.is_empty() {
            return Ok(match &p.node {
                Some(_) => "That node has no tables.".into(),
                None => "That store has no tables.".into(),
            });
        }
        Ok(out)
    }

    /// One table: its columns (name, type, link target, formula, format) and
    /// its rows, typed values as typed and computed values as they show, with
    /// each error's code and sentence. Filters by column value; a row limit
    /// for big tables.
    #[tool(name = "get_table")]
    pub(super) async fn get_table(&self, Parameters(p): Parameters<GetTableParams>) -> Result<String, String> {
        let addr = self.resolve(&p.node).await?;
        let limit = p.limit.unwrap_or(100).clamp(1, 1000);
        let equals: Vec<(String, String)> = p.filter.clone().unwrap_or_default().into_iter().collect();
        self.sheet_read(addr, &[], |w| {
            let id = find_table(w.snap(), &p.table)?.id.clone();
            ops::render_table(w, &id, &Filter { equals, limit, ..Default::default() })
        })
        .await
    }

    /// Run a formula without storing it, in a note's context (and a table's
    /// and one row's): to check a formula before setting it, or to answer a
    /// question from the data ("what did we spend on gas in September?").
    /// Formulas are Excel's; read sheet_formula_guide first.
    #[tool(name = "evaluate")]
    async fn evaluate(&self, Parameters(p): Parameters<EvaluateParams>) -> Result<String, String> {
        let addr = self.resolve(&p.node).await?;
        let formula = p.formula.trim().to_string();
        self.sheet_read(addr, &[&formula], |w| ops::evaluate(w, p.table.as_deref(), p.row.as_deref(), &formula))
            .await
    }

    /// The guide to sheet formulas: Excel Table syntax, the dot that follows
    /// a link, 'Note'! references, the functions Pimble has, what differs
    /// from Excel, and worked examples. Read it before writing a formula.
    #[tool(name = "sheet_formula_guide")]
    async fn sheet_formula_guide(&self) -> Result<String, String> {
        Ok(guide::text())
    }

    /// Every row of every table, in every open store, whose link-to-a-node
    /// column links to this node, grouped by table with totals for its number
    /// columns (contract section 8, "rows that point here"). Computed values
    /// are computed as the app does.
    #[tool(name = "rows_pointing_here")]
    pub(super) async fn rows_pointing_here(&self, Parameters(p): Parameters<RowsPointingHereParams>) -> Result<String, String> {
        let target = self.resolve(&p.node).await?;
        // The walk is the API's, shared with the app's Properties panel.
        let mut out = String::new();
        for here in self.api.rows_pointing_here(target).await? {
            let (at, node, path) = (here.at, &here.node, &here.path);
            let rows: HashSet<String> = here.rows.iter().map(|(id, _)| id.clone()).collect();
            let Ok(mut book) = self.api.sheet_book(at, &[]).await else { continue };
            let Ok(doc) = self.api.doc(at).await else { continue };
            let work = Work::new(Sheets::of_node(&doc), &mut book);
            let n = rows.len();
            let filter = Filter { limit: NODE_ROWS, rows: Some(rows), totals: n > 1, ..Default::default() };
            match ops::render_table(&work, &here.table, &filter) {
                Ok(text) => out.push_str(&format!("{} {path} ({}):\n{text}\n", place_of(&node.node_type), at.link())),
                Err(e) => out.push_str(&format!("(a table in {path} could not be shown: {e})\n")),
            }
        }
        if out.is_empty() {
            return Ok("No table links to that node.".into());
        }
        Ok(out)
    }
}
