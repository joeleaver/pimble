//! The parameters of the sheet tools, as an LLM sends them.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::Deserialize;

use super::*;

#[derive(Deserialize, JsonSchema)]
pub struct ListTablesParams {
    /// A node: its tables. With `reads`, the node whose table is read.
    #[serde(default)]
    pub node: Option<String>,
    /// A store (name or id): every table in it.
    #[serde(default)]
    pub store: Option<String>,
    /// The name of a table of `node`: list instead the tables whose formulas
    /// read it, in its store.
    #[serde(default)]
    pub reads: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct GetTableParams {
    /// The node holding the table: a pimble: link, a node id, or a path.
    pub node: String,
    /// The table's name (or id).
    pub table: String,
    /// Only rows whose cells equal these values, by column name (the value as
    /// shown, case-insensitive, or the same number).
    #[serde(default)]
    pub filter: Option<BTreeMap<String, String>>,
    /// At most this many rows (default 100, at most 1000).
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
pub struct EvaluateParams {
    /// The node whose tables the formula reads ("this note").
    pub node: String,
    /// The formula, as typed in Excel, starting with =.
    pub formula: String,
    /// Run it as a formula of this table, so [@column] and bare [column] work.
    #[serde(default)]
    pub table: Option<String>,
    /// With `table`: the row [@column] reads, by its id or first-column value.
    #[serde(default)]
    pub row: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct CreateTableParams {
    /// The node the table goes in: a sheet node, or a text node (the table
    /// goes into its text, see after_text).
    pub node: String,
    /// The table's name: letters, digits and underscores (spaces become
    /// underscores), unique in the note.
    pub name: String,
    /// Its columns, in order.
    #[serde(default)]
    pub columns: Vec<ColumnSpec>,
    /// Its first rows: values by column name, as a person types them.
    #[serde(default)]
    pub rows: Vec<RowValues>,
    /// Keep values that do not parse (or links that match no row) as typed,
    /// instead of refusing them.
    #[serde(default)]
    pub keep_as_typed: bool,
    /// Place it after this table; at the end when left out.
    #[serde(default)]
    pub after: Option<String>,
    /// In a text node: put the table after the top-level block this quote
    /// names (a few words of it, as replace_text quotes); at the end of the
    /// text when left out.
    #[serde(default)]
    pub after_text: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct CreateSheetParams {
    /// Where the new sheet node goes: the parent node (or a store's name).
    pub parent: String,
    /// The sheet node's title.
    pub title: String,
    /// Its first table's name (default Table1).
    #[serde(default)]
    pub table: Option<String>,
    /// The first table's columns, in order (default: name as text, amount as
    /// number). Formulas may read only this table.
    #[serde(default)]
    pub columns: Vec<ColumnSpec>,
    /// Its first rows: values by column name, as a person types them.
    #[serde(default)]
    pub rows: Vec<RowValues>,
    /// Keep values that do not parse as typed, instead of refusing them.
    #[serde(default)]
    pub keep_as_typed: bool,
}

#[derive(Deserialize, JsonSchema)]
pub struct AddRowsParams {
    /// The node holding the table.
    pub node: String,
    /// The table's name.
    pub table: String,
    /// The rows: values by column name, as a person types them ("$12.50",
    /// "yesterday", "1h 30m", a linked row's first-column value like "Civic").
    pub rows: Vec<RowValues>,
    /// Keep values that do not parse (or links that match no row) as typed,
    /// instead of refusing them.
    #[serde(default)]
    pub keep_as_typed: bool,
    /// Insert after this row (its id or first-column value); at the end when
    /// left out.
    #[serde(default)]
    pub after: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct UpdateRowsParams {
    /// The node holding the table.
    pub node: String,
    /// The table's name.
    pub table: String,
    /// The rows to change and their new values; only the cells named change.
    pub updates: Vec<RowUpdate>,
    /// Keep values that do not parse (or links that match no row) as typed,
    /// instead of refusing them.
    #[serde(default)]
    pub keep_as_typed: bool,
}

#[derive(Deserialize, JsonSchema)]
pub struct DeleteRowsParams {
    /// The node holding the table.
    pub node: String,
    /// The table's name.
    pub table: String,
    /// The rows, by id or first-column value.
    pub rows: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct AddColumnParams {
    /// The node holding the table.
    pub node: String,
    /// The table's name.
    pub table: String,
    #[serde(flatten)]
    pub column: ColumnSpec,
}

#[derive(Deserialize, JsonSchema)]
pub struct UpdateColumnParams {
    /// The node holding the table.
    pub node: String,
    /// The table's name.
    pub table: String,
    /// The column's name (or id).
    pub column: String,
    /// A new name.
    #[serde(default)]
    pub new_name: Option<String>,
    /// A new type: text, number, money, date, hours, link or formula. Values
    /// are carried over as typed, as the app does.
    #[serde(rename = "type", default)]
    pub ty: Option<String>,
    /// A link column's table.
    #[serde(default)]
    pub target: Option<String>,
    /// A node_link column's parent (title, path or pimble: link); "" for any
    /// node.
    #[serde(default)]
    pub under: Option<String>,
    /// A new formula, starting with = (makes it a formula column). Read
    /// sheet_formula_guide first.
    #[serde(default)]
    pub formula: Option<String>,
    /// A formula column's format: auto, number, money, date, hours or percent.
    #[serde(default)]
    pub format: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct ColumnParams {
    /// The node holding the table.
    pub node: String,
    /// The table's name.
    pub table: String,
    /// The column's name (or id).
    pub column: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct AddSummaryRowParams {
    /// The node holding the table.
    pub node: String,
    /// The table's name (a plain table, not a summary table).
    pub table: String,
    /// The summary row's name ("Total", "Average"); the next free "Total" when
    /// left out.
    #[serde(default)]
    pub name: Option<String>,
    /// What each column shows, by column name: sum, average, count (the
    /// cells that are not blank), min, max, or a formula starting with = in
    /// which [column] is the rows it sums up (the whole table, or a group
    /// for a subtotal): "=SUM([amount])/SUM([nights])". Columns left out
    /// show nothing.
    #[serde(default)]
    pub cells: std::collections::BTreeMap<String, String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct UpdateSummaryRowParams {
    /// The node holding the table.
    pub node: String,
    /// The table's name.
    pub table: String,
    /// The summary row's name (or id).
    pub row: String,
    /// A new name.
    #[serde(default)]
    pub new_name: Option<String>,
    /// What columns show, as in add_summary_row; "none" shows nothing.
    /// Columns left out keep what they show.
    #[serde(default)]
    pub cells: std::collections::BTreeMap<String, String>,
    /// Move it: first, last, up or down among the table's summary rows.
    #[serde(default)]
    pub position: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct SummaryRowParams {
    /// The node holding the table.
    pub node: String,
    /// The table's name.
    pub table: String,
    /// The summary row's name (or id).
    pub row: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct RotateTableParams {
    /// The node holding the table.
    pub node: String,
    /// The table's name.
    pub table: String,
    /// true draws it rotated (fields down the left, each record a column),
    /// false a record per row.
    pub rotated: bool,
}

#[derive(Deserialize, JsonSchema)]
pub struct GroupTableParams {
    /// The node holding the table.
    pub node: String,
    /// The table's name (a plain table).
    pub table: String,
    /// The column its rows are grouped by (any column, formula columns too,
    /// like a month column =TEXT([@date],"yyyy-mm")); left out or empty to
    /// ungroup.
    #[serde(default)]
    pub column: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct SetSummaryParams {
    /// The sheet node.
    pub node: String,
    /// The summary's name: an existing summary, or a new table's name.
    pub table: String,
    /// A dynamic-array formula (GROUPBY, FILTER, SORT, UNIQUE, HSTACK, LET),
    /// starting with =. Read sheet_formula_guide first.
    pub formula: String,
    /// Names for the result's columns, by position; "" keeps the formula's.
    #[serde(default)]
    pub column_names: Option<Vec<String>>,
}

#[derive(Deserialize, JsonSchema)]
pub struct TableParams {
    /// The node holding the table.
    pub node: String,
    /// The table's name (or id).
    pub table: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct RenameTableParams {
    /// The node holding the table.
    pub node: String,
    /// The table's name (or id).
    pub table: String,
    /// Its new name: letters, digits and underscores, unique in the note.
    pub new_name: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct MoveTableParams {
    /// The node holding the table.
    pub node: String,
    /// The table's name (or id).
    pub table: String,
    /// The node it moves to: a sheet node, or a text node (into its text).
    /// Left out, the table moves within its own node.
    #[serde(default)]
    pub to: Option<String>,
    /// Place it after this table of the node it ends up in; last when left out.
    #[serde(default)]
    pub after: Option<String>,
    /// When it ends up in a text node: after the top-level block this quote
    /// names; at the end of the text when left out (and, within a text node,
    /// where it was).
    #[serde(default)]
    pub after_text: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
pub struct SetFieldsParams {
    /// The node whose fields change.
    pub node: String,
    /// Field names to values as typed ("120", "Acme", "2026-10-20"); null
    /// removes a field. A name matching an existing field in another case is
    /// that field. Fields not named are left as they are.
    pub fields: BTreeMap<String, Option<String>>,
}

#[derive(Deserialize, JsonSchema)]
pub struct RowsPointingHereParams {
    /// The node the rows link to.
    pub node: String,
}
