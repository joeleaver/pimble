//! The sheet tools (docs/SHEETS_CONTRACT.md section 10, wave 1). Each fetches
//! the node, fills a book with what its formulas read, runs one operation of
//! `crate::sheets::ops` on the node's document, and sends the update that
//! made through `applyEdit` (`Pimble::edit`): a cell edit writes that cell,
//! never the table.
use pimble_api::book::UNDER_MARK;
use pimble_api::Addr;
use pimble_core::{node_types, NodeEntry};
use pimble_crdt::markdown::Embed;
use pimble_crdt::NodeDoc;
use pimble_sheet::doc::Sheets;
use pimble_sheet::SheetsSnap;
use rmcp::handler::server::router::tool::ToolRouter;

use super::{type_name, Pimble};
use crate::sheets::ops::{self, ColumnSpec, Filter, RowUpdate, RowValues, Work};
use crate::sheets::{guide, ops::find_table};

/// How many rows get_node shows of each table.
const NODE_ROWS: usize = 50;

mod fields;
mod params;
mod reading;
mod rendering;
mod rows_columns;
mod summaries;
mod tables;
#[cfg(test)]
mod tests;

// ── Plumbing ─────────────────────────────────────────────────────────────

/// Every formula of a column spec, as typed.
/// What the book is loaded for: the specs' formulas, and their `under`s
/// (marked, see `UNDER_MARK`).
fn shown_of(columns: &[ColumnSpec]) -> Vec<String> {
    let mut out: Vec<String> = columns.iter().filter_map(|c| c.formula.clone()).collect();
    out.extend(columns.iter().filter_map(|c| c.under.as_ref()).map(|u| format!("{}{u}", UNDER_MARK)));
    out
}

fn as_strs(shown: &[String]) -> Vec<&str> {
    shown.iter().map(String::as_str).collect()
}

impl Pimble {
    /// Read a node's tables: `op` over its document and a book of what its
    /// formulas (and `shown`, formulas about to be checked) read.
    async fn sheet_read(&self, addr: Addr, shown: &[&str], op: impl FnOnce(&Work) -> Result<String, String>) -> Result<String, String> {
        let node = self.api.node(addr).await?;
        self.present(addr).await;
        let mut book = self.api.sheet_book(addr, shown).await?;
        let doc = NodeDoc::load(&node.content).map_err(|e| format!("The node's document could not be read: {e}"))?;
        let work = Work::new(Sheets::of_node(&doc), &mut book);
        op(&work)
    }

    /// Edit a node's tables: `op` changes its document, and what it changed
    /// goes through `applyEdit`. A refused `op` sends nothing.
    async fn sheet_edit(&self, addr: Addr, shown: &[&str], op: impl FnOnce(&mut Work) -> Result<String, String> + Send) -> Result<String, String> {
        let mut book = self.api.sheet_book(addr, shown).await?;
        let mut answer = String::new();
        let answer_ref = &mut answer;
        self.edit(addr, move |doc| {
            let mut work = Work::new(Sheets::of_node(doc), &mut book);
            *answer_ref = op(&mut work)?;
            Ok(())
        })
        .await?;
        Ok(answer)
    }

    /// A store's nodes that keep tables, with their paths and tables, walked
    /// through the tree as the person sees it (entries: the first walk holds
    /// the store's, the next ones are lookups; only the documents with
    /// tables are read, through the API's document cache).
    async fn walk_store(&self, store: &pimble_core::Store) -> Vec<(Addr, NodeEntry, String, SheetsSnap)> {
        let Ok(walked) = self.api.walk(store).await else { return Vec::new() };
        let mut out = Vec::new();
        for w in walked {
            let snap = self.api.sheets_at(w.addr, &w.entry).await;
            if !snap.tables.is_empty() {
                out.push((w.addr, w.entry, w.path, snap));
            }
        }
        out
    }
}

/// The embed atom of table `id` as Markdown.
fn embed_markdown(id: &str) -> String {
    Embed::Table { id: id.to_string() }.to_markdown()
}

fn place_of(node_type: &str) -> &'static str {
    if node_type == node_types::SHEET {
        "in the sheet node"
    } else {
        "in the text node"
    }
}

// ── Tools ────────────────────────────────────────────────────────────────

impl Pimble {
    /// Every sheet tool's route, from the routers of the modules above.
    pub(super) fn sheet_router() -> ToolRouter<Self> {
        Self::reading_router() + Self::tables_router() + Self::rows_columns_router() + Self::summaries_router() + Self::fields_router()
    }
}
