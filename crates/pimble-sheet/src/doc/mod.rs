//! The sheet document in yrs (docs/SHEETS_CONTRACT.md section 2).
//!
//! ```text
//! data root (shared with boards and plugins), one key per table:
//! "sheet:<table id>": Map {
//!   v: 1, name: String, order: String, source: String?, headers: Map<"k:<key>" | "<index>", String>,
//!   columns: Map<column id, Map {
//!     name, order, type: "text" | "number" | "money" | "date" | "hours" | "row_link" | "node_link" | "formula",
//!     target: String? (row_link: the table id),
//!     under: Any? (node_link: [store uuid, node uuid], absent = anywhere),
//!     formula: String? (stored form), format: String?,
//!     width: Number? (the column's width in pixels; absent = as wide as its contents),
//!   }>,
//!   "width:<result key>": Number? (a summary's result column's width),
//!   rows: Map<row id, Map { order: String, cells: Map<column id, cell> }>,
//! }
//! ```
//!
//! A cell is plain data: a number, a string, `{date}`, `{row}`, `{node}` or
//! `{typed}` (text that did not parse). Names, formulas, orders and cells are
//! each one last-writer-wins value, never a yrs `Text`: two people editing
//! one formula end with one person's whole formula (contract section 2).
//! Ids never move inside arrays, so concurrent edits to different rows,
//! columns and cells merge.
//!
//! A [`Sheets`] is a handle on where a node's tables live in its yrs document;
//! it holds no state of its own. Every write runs in one transaction and
//! answers the update it produced, an ordinary yrs update of the node's
//! document, which the caller sends through `applyEdit` like every other edit
//! (CLAUDE.md: "one way to write node content").
//!
//! The layout is flat on purpose: each table is a key of the node's `data`
//! root, prefixed `sheet:`, and there is no `sheets` container map. The data
//! root is a yrs root type and always exists, so two devices that each make a
//! node's first table while apart add two different keys and the merge keeps
//! both. A lazily created container map would be made by both, and the merge
//! would keep one of them whole and drop the other's tables. Keys without the
//! prefix (boards, plugins) belong to others and are never read or written.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use pimble_core::{NodeId, StoreId};
use pimble_crdt::{order, NodeDoc};
use yrs::types::{Event, PathSegment};
use yrs::undo::UndoManager;
use yrs::{Any, Doc, Map, MapPrelim, MapRef, OffsetKind, Origin, Out, ReadTxn, StateVector, Transact, TransactionMut};

use crate::model::*;

mod columns;
mod encoding;
mod read;
mod rows;
mod sheets;
mod txn;
mod watch;

pub use read::{MAX_COLUMN_WIDTH, MIN_COLUMN_WIDTH};
pub use sheets::Sheets;
pub use txn::SheetsTxn;
pub use watch::{Changes, SheetsWatch};

// What the parts share with each other: each part reads the others' helpers
// through `use super::*`.
use columns::*;
use encoding::*;
use read::*;
use txn::*;

/// What a table's key in a node's `data` root starts with.
pub const TABLE_KEY_PREFIX: &str = "sheet:";

/// The key of the table `id` in the `data` root.
pub fn table_key(id: &str) -> String {
    format!("{TABLE_KEY_PREFIX}{id}")
}

/// The tables of a data root: `(table id, table map)`.
fn tables_of<T: ReadTxn>(txn: &T, root: &MapRef) -> Vec<(String, MapRef)> {
    root.iter(txn)
        .filter_map(|(k, v)| match (k.strip_prefix(TABLE_KEY_PREFIX), v) {
            (Some(id), Out::YMap(m)) => Some((id.to_string(), m)),
            _ => None,
        })
        .collect()
}
/// The schema version written to `v`.
pub const VERSION: i64 = 1;

pub(crate) mod keys {
    pub const V: &str = "v";
    pub const NAME: &str = "name";
    pub const ORDER: &str = "order";
    pub const SOURCE: &str = "source";
    pub const HEADERS: &str = "headers";
    pub const COLUMNS: &str = "columns";
    pub const ROWS: &str = "rows";
    pub const CELLS: &str = "cells";
    pub const TYPE: &str = "type";
    pub const TARGET: &str = "target";
    pub const UNDER: &str = "under";
    pub const FORMULA: &str = "formula";
    pub const FORMAT: &str = "format";
    pub const GROUP_BY: &str = "group_by";
    pub const ROTATED: &str = "rotated";
    pub const WIDTH: &str = "width";
    /// The prefix of a summary's result column's width in its table's map.
    pub const WIDTH_PREFIX: &str = "width:";
    /// The prefix of a summary row's key in its table's map (contract 4b).
    pub const SUMMARY_ROW_PREFIX: &str = "sum:";
    // Cell shapes.
    pub const DATE: &str = "date";
    pub const ROW: &str = "row";
    pub const NODE: &str = "node";
    pub const TYPED: &str = "typed";
}
use keys::*;

/// Why a sheet write was refused. A refused single write changed nothing.
/// The messages are whole sentences, for the person.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum SheetError {
    #[error("This note has no table {0}.")]
    NoTable(String),
    #[error("The table has no column {0}.")]
    NoColumn(String),
    #[error("The table has no row {0}.")]
    NoRow(String),
    #[error("A table needs a name.")]
    EmptyTableName,
    #[error("A column needs a name.")]
    EmptyColumnName,
    #[error("\"{0}\" is not a table name; use letters, digits and underscores, and don't start with a digit.")]
    InvalidTableName(String),
    #[error("This note already has a table called \"{0}\".")]
    DuplicateTable(String),
    #[error("{table} already has a column called \"{name}\".")]
    DuplicateColumn { table: String, name: String },
    #[error("The table has no summary row {0}.")]
    NoSummaryRow(String),
    #[error("A summary row needs a name.")]
    EmptySummaryRowName,
    #[error("{table} already has a summary row called \"{name}\".")]
    DuplicateSummaryRow { table: String, name: String },
    #[error("\"{0}\" is one of Excel's names for a part of a table; call the summary row something else.")]
    ReservedSummaryRowName(String),
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, SheetError>;

/// What [`Sheets::edit`] answers: the closure's result, and the update the
/// transaction produced whether or not the closure succeeded (yrs has no
/// rollback, so a closure that fails after writing has still written, and the
/// caller must still send those bytes). `None` when nothing changed.
#[derive(Debug)]
pub struct Edited<R> {
    pub result: Result<R>,
    pub update: Option<Vec<u8>>,
}

impl<R> Edited<R> {
    /// The result with the update, for a caller that treats a failure as
    /// nothing written (true of every single write [`SheetsTxn`] offers: each
    /// checks before it writes).
    pub fn into_result(self) -> Result<(R, Option<Vec<u8>>)> {
        let Edited { result, update } = self;
        result.map(|r| (r, update))
    }
}

/// Where a new table, column or row goes among its siblings.
#[derive(Debug, Clone, PartialEq)]
pub enum Placement {
    First,
    Last,
    /// After the sibling with this id.
    After(String),
    /// Before the sibling with this id.
    Before(String),
}

/// A random id for a table, column or row: a v4 uuid without hyphens.
pub fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Typed text as a table name: spaces become underscores, anything that is
/// not a letter, digit or underscore is dropped (Excel's table naming). A
/// leading digit is kept (the result may still be refused by
/// [`SheetsTxn::create_table`]; prefix it if a name is required).
pub fn table_name_from(text: &str) -> String {
    text.trim()
        .chars()
        .filter_map(|c| match c {
            c if c.is_whitespace() => Some('_'),
            c if c.is_alphanumeric() || c == '_' => Some(c),
            _ => None,
        })
        .collect()
}

/// Typed text as a column name: `[ ] @ #` dropped, trimmed, inner whitespace
/// collapsed to single spaces.
pub fn column_name_from(text: &str) -> String {
    let cleaned: String = text.chars().filter(|c| !matches!(c, '[' | ']' | '@' | '#')).collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `name` is a well-formed table name.
pub fn is_table_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_alphabetic() || c == '_' => chars.all(|c| c.is_alphanumeric() || c == '_'),
        _ => false,
    }
}

fn same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}
