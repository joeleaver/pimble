//! The sheet tools that edit a table's rows and columns.

use rmcp::handler::server::wrapper::Parameters;
use rmcp::{tool, tool_router};

use super::params::*;
use super::*;

#[tool_router(router = rows_columns_router, vis = "pub(super)")]
impl Pimble {
    /// Add rows to a table. Values by column name, as a person types them:
    /// "$12.50", "yesterday", "1h 30m", and a link as the linked row's
    /// first-column value ("Civic"). A value that does not parse, or a link
    /// that matches no row, is refused unless keep_as_typed.
    #[tool(name = "add_rows")]
    async fn add_rows(&self, Parameters(p): Parameters<AddRowsParams>) -> Result<String, String> {
        let addr = self.resolve(&p.node).await?;
        self.sheet_edit(addr, &[], |w| {
            let ids = ops::add_rows(w, &p.table, &p.rows, p.keep_as_typed, p.after.as_deref())?;
            Ok(format!("Added {} row(s) to {} (ids {}).", ids.len(), p.table, ids.join(", ")))
        })
        .await
    }

    /// Change rows' cells, rows named by id or by their first column's value.
    /// Only the cells named are written; values as a person types them.
    #[tool(name = "update_rows")]
    async fn update_rows(&self, Parameters(p): Parameters<UpdateRowsParams>) -> Result<String, String> {
        let addr = self.resolve(&p.node).await?;
        self.sheet_edit(addr, &[], |w| {
            let n = ops::update_rows(w, &p.table, &p.updates, p.keep_as_typed)?;
            Ok(format!("Changed {n} cell(s) in {}.", p.table))
        })
        .await
    }

    /// Delete rows, by id or by their first column's value.
    #[tool(name = "delete_rows")]
    async fn delete_rows(&self, Parameters(p): Parameters<DeleteRowsParams>) -> Result<String, String> {
        let addr = self.resolve(&p.node).await?;
        self.sheet_edit(addr, &[], |w| {
            let n = ops::delete_rows(w, &p.table, &p.rows)?;
            Ok(format!("Deleted {n} row(s) from {}.", p.table))
        })
        .await
    }

    /// Add a column: name, type (text, number, money, date, hours, link with
    /// `target`, or formula), and for a formula column its formula and
    /// format. A formula that does not parse, names something unknown, gives
    /// a list (#SPILL!) or reads itself (#CIRC!) is refused; an accepted one
    /// answers its first values. Read sheet_formula_guide first.
    #[tool(name = "add_column")]
    pub(super) async fn add_column(&self, Parameters(p): Parameters<AddColumnParams>) -> Result<String, String> {
        let addr = self.resolve(&p.node).await?;
        let shown = shown_of(std::slice::from_ref(&p.column));
        let shown = as_strs(&shown);
        self.sheet_edit(addr, &shown, |w| ops::add_column(w, &p.table, &p.column)).await
    }

    /// Change a column: rename it, change its type (values carry over as
    /// typed, as in the app), its link target, formula or format. Formulas
    /// are checked as add_column checks them. Read sheet_formula_guide first.
    #[tool(name = "update_column")]
    async fn update_column(&self, Parameters(p): Parameters<UpdateColumnParams>) -> Result<String, String> {
        let addr = self.resolve(&p.node).await?;
        let spec = ColumnSpec {
            name: String::new(),
            ty: p.ty.clone(),
            target: p.target.clone(),
            under: p.under.clone(),
            formula: p.formula.clone(),
            format: p.format.clone(),
        };
        let shown = shown_of(std::slice::from_ref(&spec));
        let shown = as_strs(&shown);
        self.sheet_edit(addr, &shown, |w| ops::update_column(w, &p.table, &p.column, p.new_name.as_deref(), &spec))
            .await
    }

    /// Delete a column and its values; formulas that read it show #REF!.
    #[tool(name = "delete_column")]
    async fn delete_column(&self, Parameters(p): Parameters<ColumnParams>) -> Result<String, String> {
        let addr = self.resolve(&p.node).await?;
        self.sheet_edit(addr, &[], |w| ops::delete_column(w, &p.table, &p.column)).await
    }
}
