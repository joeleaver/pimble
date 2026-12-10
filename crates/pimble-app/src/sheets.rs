//! Sheet nodes (docs/SHEETS_CONTRACT.md section 1, wave 1): a node made of
//! small live tables, shown in a pane instead of the editor, on the desktop
//! and in the browser from this one module.
//!
//! A pane showing a sheet holds the node's document ([`Session`]), the same
//! way a board pane does: it opens from the backend's answer with the node
//! (or another pane's copy), reconciles with
//! the server, takes peers' updates, and sends every edit it makes through
//! `applyEdit` as an ordinary yrs update. Every change, local or remote,
//! recomputes the pane's tables with the formula engine (`pimble-sheet`) and
//! hands the result to the view as plain values ([`TableView`]); the view
//! ([`ui`]) only shows them and turns presses and keys into the edits here.
//!
//! Nothing computed is stored: a cell's value, a row's label, a summary's
//! rows are all derived from the document every time.
//!
//! A pane holding a note in its editor holds a session too, over the note's
//! document ([`text_opened`], wave 2): its tables are the note's sheets in
//! text, each drawn where its `embed` atom is by a rinch node view
//! ([`in_text`]). That session hears the editor's own typing
//! ([`text_delta`]) and hands its table edits to the editors holding the
//! note, so every copy of the document in this window stays whole.

pub(crate) mod in_text;
pub(crate) mod reads;
pub(crate) mod moving;
pub(crate) mod toolbar;
mod ui;
mod book;
mod columns;
mod compute;
mod editing;
mod sessions;
mod summaries;
mod typing;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use pimble_core::{node_types, NodeId, StoreId};
use pimble_crdt::NodeDoc;
use pimble_sheet::doc::{self, Placement, Sheets};
use pimble_sheet::formula::{self, ComputedTable, Engine, ErrorCode, Value};
use pimble_sheet::book::{find_by_path, formulas_of, named_nodes, serial_of, shortest_path};
use pimble_sheet::{input, Book, ColumnType, Format, NodeInfo, NodeRef, Reach, ResultKey, SheetsSnap, Stored, SummaryCell, Titles};
use rinch::prelude::*;

use crate::panes::{PaneId, MAX_PANES};
use crate::protocol::{BackendCommand, NodeInit};
use crate::state::{ActiveEdit, AppStore};

pub(crate) use ui::render_sheet;
pub(crate) use book::*;
pub(crate) use columns::*;
pub(crate) use compute::*;
pub(crate) use editing::*;
pub(crate) use sessions::*;
pub(crate) use summaries::*;
pub(crate) use typing::*;

pub use pimble_sheet::ops::SHEET_ICON;

// ── What the view shows ──────────────────────────────────────────────────

/// A cell, by table, row (`None`: the new-row line) and column key (a
/// column's id, or `r:<index>` for a summary's result column).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellKey {
    pub table: String,
    pub row: Option<String>,
    pub col: String,
}

/// A link cell's chip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Chip {
    Row,
    Node(StoreId, NodeId),
}

#[derive(Debug, Clone, PartialEq)]
pub struct CellView {
    pub text: String,
    /// The error's sentence, when the cell is one (`text` is its code).
    pub error: Option<String>,
    pub chip: Option<Chip>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ColView {
    pub key: String,
    pub name: String,
    /// The faint mark after the name (`#`, `$`, `ƒ`, `→ Vehicles`).
    pub mark: String,
    /// The full type, or the formula, for the tooltip.
    pub tip: String,
    pub numeric: bool,
    pub computed: bool,
    /// A summary's result column (renamed, not edited).
    pub result: bool,
    /// Its width in pixels when someone set one; otherwise it is as wide as
    /// its contents (contract "Layout").
    pub width: Option<f64>,
    /// A result column's key, which its width is stored by.
    pub result_key: Option<ResultKey>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RowView {
    pub id: String,
    pub cells: Vec<CellView>,
}

/// A summary row as it shows (contract section 4b).
#[derive(Debug, Clone, PartialEq)]
pub struct SummaryRowView {
    pub id: String,
    pub name: String,
    /// One per column; empty text where the row shows nothing.
    pub cells: Vec<CellView>,
}

/// One group of a grouped table.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupView {
    /// As shown; "(blank)" for the rows with nothing in the grouping column.
    pub label: String,
    /// What collapsing it is remembered by.
    pub key: String,
    /// Its rows, as indices into the table's `rows`.
    pub rows: Vec<usize>,
    pub subtotals: Vec<SummaryRowView>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TableView {
    pub id: String,
    /// The node it is a table of: the pane's own, or a sheet node its text
    /// embeds.
    pub node: (StoreId, NodeId),
    pub name: String,
    pub summary: bool,
    /// A summary's formula, shown with names.
    pub source: String,
    /// A summary whose formula fails: its code and sentence.
    pub error: Option<String>,
    pub columns: Vec<ColView>,
    pub rows: Vec<RowView>,
    /// Its summary rows over every row, top to bottom.
    pub summary_rows: Vec<SummaryRowView>,
    /// Its groups, when it is grouped.
    pub groups: Vec<GroupView>,
    /// The key of the column it is grouped by.
    pub group_by: Option<String>,
    /// Drawn with its fields down the left (contract section 4c).
    pub rotated: bool,
    /// Two summary rows of one name (a merge of two devices' edits): the
    /// sentence that says so.
    pub note: Option<String>,
    /// Changes whenever anything above does: the view keys a table by id and
    /// version, so a table that did not change keeps its DOM.
    pub version: u64,
}

/// A column's settings, being changed (`col` is `None` for a new column).
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnForm {
    pub table: String,
    pub col: Option<String>,
    /// Renaming a summary's result column: only the name changes.
    pub result: Option<usize>,
    pub name: String,
    pub kind: String,
    pub target: String,
    /// A link-to-a-node column's "Nodes under": a node's title or path, as
    /// typed; empty for anywhere.
    pub under: String,
    pub formula: String,
    pub format: String,
    pub error: Option<String>,
}

/// A summary row's settings, being changed: its name, and what one of its
/// cells shows (`col`), from the menu or as a formula.
#[derive(Debug, Clone, PartialEq)]
pub struct SummaryForm {
    pub table: String,
    pub row: String,
    pub col: Option<String>,
    pub name: String,
    /// `none`, `sum`, `average`, `count`, `min`, `max` or `formula`.
    pub choice: String,
    pub formula: String,
    pub error: Option<String>,
}

/// One pane's sheet view state. Signals only, so it is `Copy`.
#[derive(Clone, Copy)]
pub struct SheetUi {
    pub tables: Signal<Vec<TableView>>,
    /// The cell being typed into.
    pub editing: Signal<Option<CellKey>>,
    pub edit_text: Signal<String>,
    /// A link cell's choices while typing, and the highlighted one.
    pub choices: Signal<Vec<String>>,
    pub choice: Signal<Option<usize>>,
    /// The computed cell the formula bar is about.
    pub selected: Signal<Option<CellKey>>,
    pub formula_text: Signal<String>,
    /// The formula bar's sentence (a formula's error, a cell's).
    pub formula_note: Signal<Option<String>>,
    pub column_form: Signal<Option<ColumnForm>>,
    /// A refused edit's sentence, shown over the tables until the next edit.
    pub message: Signal<Option<String>>,
    /// The tables a note's text shows (its `embed` atoms), in order.
    pub embedded: Signal<Vec<String>>,
    pub summary_form: Signal<Option<SummaryForm>>,
    /// The groups this pane shows collapsed, by table and group key: the
    /// viewer's own, never in the document (contract section 4b).
    pub collapsed: Signal<std::collections::HashSet<(String, String)>>,
    /// A column being resized: (table, column key, width in pixels), shown
    /// while the drag lasts and written to the document when it ends.
    pub resizing: Signal<Option<(String, String, f32)>>,
    /// The cell last pressed, which the sheet toolbar's row, column and
    /// table buttons act on once the typing in it is over.
    pub last: Signal<Option<CellKey>>,
    /// The row (table, row id) the pointer is over, whose grip shows.
    pub hover_row: Signal<Option<(String, String)>>,
    /// The header (table, column key) the pointer is over, whose grip shows.
    pub hover_col: Signal<Option<(String, String)>>,
    /// The row or column being dragged by its grip, and where it would land.
    pub moving: Signal<Option<moving::Moving>>,
    pub slide: Signal<Option<moving::Slide>>,
    /// A plain table's row following the pointer (`moving::press_row`).
    pub row_drag: Signal<Option<moving::RowDrag>>,
    /// Whether one is under way: the grips read this, not every move.
    pub row_dragging: Signal<bool>,
}

impl SheetUi {
    pub fn new() -> Self {
        Self {
            tables: Signal::new(Vec::new()),
            editing: Signal::new(None),
            edit_text: Signal::new(String::new()),
            choices: Signal::new(Vec::new()),
            choice: Signal::new(None),
            selected: Signal::new(None),
            formula_text: Signal::new(String::new()),
            formula_note: Signal::new(None),
            column_form: Signal::new(None),
            message: Signal::new(None),
            embedded: Signal::new(Vec::new()),
            summary_form: Signal::new(None),
            collapsed: Signal::new(std::collections::HashSet::new()),
            resizing: Signal::new(None),
            last: Signal::new(None),
            hover_row: Signal::new(None),
            hover_col: Signal::new(None),
            moving: Signal::new(None),
            slide: Signal::new(None),
            row_drag: Signal::new(None),
            row_dragging: Signal::new(false),
        }
    }
}

impl Default for SheetUi {
    fn default() -> Self {
        Self::new()
    }
}

// ── Sessions ─────────────────────────────────────────────────────────────

/// One pane's sheet node: its document and the handle on its tables.
struct Session {
    store_id: StoreId,
    node_id: NodeId,
    doc: NodeDoc,
    sheets: Sheets,
    undo: yrs::undo::UndoManager<()>,
    /// The note's sheets in text: the pane's editor holds the note, and its
    /// subscription is the editor's.
    in_text: bool,
    /// The other notes its formulas read, as of the last recompute
    /// ([`reads`] holds them).
    reads: Vec<NodeRef>,
}

thread_local! {
    static SESSIONS: RefCell<[Option<Session>; MAX_PANES]> = const { RefCell::new([None, None, None, None]) };
    static APP: Cell<Option<AppStore>> = const { Cell::new(None) };
}

fn with_session<R>(pane: PaneId, f: impl FnOnce(&mut Session) -> R) -> Option<R> {
    SESSIONS.with(|sessions| sessions.borrow_mut()[pane.index()].as_mut().map(f))
}

/// Where a table's document is held: a pane's own session (its note, or
/// its sheet node), or the session of a sheet node embedded in this
/// window's text, shared by every pane whose text shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Slot {
    Pane(PaneId),
    Embed(StoreId, NodeId),
}

/// A sheet node embedded in text: its document, and the panes showing it.
struct Embedded {
    session: Session,
    panes: std::collections::HashSet<PaneId>,
}

thread_local! {
    static EMBEDS: RefCell<HashMap<(StoreId, NodeId), Embedded>> = RefCell::new(HashMap::new());
    /// Per pane, the slot its last table action named (a table of the
    /// pane's own, or of a sheet node its text embeds): where edits, the
    /// formula bar, undo and lookups of that pane go.
    static AIM: RefCell<[Option<Slot>; MAX_PANES]> = const { RefCell::new([None, None, None, None]) };
}

fn with_slot<R>(slot: Slot, f: impl FnOnce(&mut Session) -> R) -> Option<R> {
    match slot {
        Slot::Pane(pane) => with_session(pane, f),
        Slot::Embed(s, n) => EMBEDS.with(|e| e.borrow_mut().get_mut(&(s, n)).map(|x| f(&mut x.session))),
    }
}
