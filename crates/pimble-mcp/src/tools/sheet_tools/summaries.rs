//! The sheet tools for summaries: a summary table's formula, the summary
//! rows under a plain table, and grouping a table's rows.

use rmcp::handler::server::wrapper::Parameters;
use rmcp::{tool, tool_router};

use super::params::*;
use super::*;

#[tool_router(router = summaries_router, vis = "pub(super)")]
impl Pimble {
    /// Set a summary's formula (a table whose rows come from GROUPBY, FILTER,
    /// SORT, UNIQUE, HSTACK or LET), making the summary when no table has
    /// that name, and name its result columns. Checked like add_column; the
    /// answer shows its first rows. Read sheet_formula_guide first.
    #[tool(name = "set_summary")]
    pub(super) async fn set_summary(&self, Parameters(p): Parameters<SetSummaryParams>) -> Result<String, String> {
        let addr = self.resolve(&p.node).await?;
        let formula = p.formula.trim().to_string();
        self.sheet_edit(addr, &[&formula], |w| ops::set_summary(w, &p.table, &formula, p.column_names.as_deref()))
            .await
    }

    /// Add a summary row under a plain table's rows: totals, averages, counts
    /// or a formula per column (docs: summary rows). The bottom rows sum
    /// every row; a grouped table (group_table) also shows them under each
    /// group as subtotals. Other formulas read a summary row by name:
    /// Table[[#Total],[column]], Table[[#Average],[column]].
    #[tool(name = "add_summary_row")]
    async fn add_summary_row(&self, Parameters(p): Parameters<AddSummaryRowParams>) -> Result<String, String> {
        let addr = self.resolve(&p.node).await?;
        let shown: Vec<String> = p.cells.values().filter(|v| v.trim_start().starts_with('=')).cloned().collect();
        let shown = as_strs(&shown);
        self.sheet_edit(addr, &shown, |w| ops::add_summary_row(w, &p.table, p.name.as_deref(), &p.cells)).await
    }

    /// Change a summary row: its name, what columns show (as in
    /// add_summary_row), or its place among the summary rows.
    #[tool(name = "update_summary_row")]
    async fn update_summary_row(&self, Parameters(p): Parameters<UpdateSummaryRowParams>) -> Result<String, String> {
        let addr = self.resolve(&p.node).await?;
        let shown: Vec<String> = p.cells.values().filter(|v| v.trim_start().starts_with('=')).cloned().collect();
        let shown = as_strs(&shown);
        self.sheet_edit(addr, &shown, |w| ops::update_summary_row(w, &p.table, &p.row, p.new_name.as_deref(), &p.cells, p.position.as_deref()))
            .await
    }

    /// Remove a summary row; formulas that read it show #REF!.
    #[tool(name = "remove_summary_row")]
    async fn remove_summary_row(&self, Parameters(p): Parameters<SummaryRowParams>) -> Result<String, String> {
        let addr = self.resolve(&p.node).await?;
        self.sheet_edit(addr, &[], |w| ops::remove_summary_row(w, &p.table, &p.row)).await
    }

    /// Group a table's rows by a column, with the summary rows computed under
    /// each group as subtotals; or, without a column, ungroup it. Everyone
    /// sees the grouping.
    #[tool(name = "group_table")]
    async fn group_table(&self, Parameters(p): Parameters<GroupTableParams>) -> Result<String, String> {
        let addr = self.resolve(&p.node).await?;
        self.sheet_edit(addr, &[], |w| ops::group_table(w, &p.table, p.column.as_deref())).await
    }
}
