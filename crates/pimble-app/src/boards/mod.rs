//! Boards in panes (docs/IMAGE_MARKUP_CONTRACT.md): image nodes and
//! whiteboards, made, shown, drawn on and co-edited, on the desktop and in
//! the browser from this one module.
//!
//! A board node's document is held by the pane showing it, as an editor holds
//! a note's: one `NodeDoc` per pane, loaded from the node's bytes (or from a
//! sibling pane's copy, as an editor joins from a sibling's session), with
//! `pimble_board::Board::of_node` over it. Collaboration is the editor's shape
//! exactly (CLAUDE.md "Collaboration shape"):
//!
//! * a local edit is one `Board::edit` transaction, whose update goes out as
//!   [`BackendCommand::BroadcastChanges`] (`applyEdit`, the one write path) and
//!   to every other pane of this window holding the board, a turn later;
//! * a peer's update arrives as `BackendEvent::RemoteChanges` and is applied to
//!   the document of every pane holding the node ([`apply_remote`]);
//! * the node is subscribed once however many panes hold it, and reconciled
//!   with the server's copy when it opens and when the connection comes back.
//!
//! What a pane shows is a rinch `RenderSurface` painted by
//! `pimble_board::BoardView`, the raster cache, after rinch's `paint` example:
//! every change re-renders only what it touched, and a frame is handed to the
//! surface only when something changed. The pane's editor stays mounted and
//! hidden (docs/SPLIT_VIEW_CONTRACT.md: four editors, never re-mounted).
//!
//! The parts:
//! * here: the tools' defaults, who is drawing, and the clock;
//! * [`tool`]: the board tools;
//! * [`pane_ui`]: the board view's signals (the style, the layers panel's
//!   rows, popups, the "Meaning" section, the text box);
//! * [`session`]: the pane's session (its document, view and gestures);
//! * [`collab`]: the collaboration plumbing (showing and letting go of a
//!   board, reconciling, remote updates, marking up a picture in text);
//! * [`edit`]: local edits, the "Meaning" section's writes, and what
//!   follows every change;
//! * [`view`]: presenting frames, others' presence, the camera, and the
//!   view's own settings;
//! * [`picture_cache`]: pictures on boards, decoded and fetched at the detail drawn;
//!   [`picture_keep`]: which are kept;
//! * [`nodes`]: making board nodes, and adding pictures to nodes and boards;
//! * [`files`]: picture files picked, dropped or pasted, on the desktop and
//!   in the browser;
//! * [`tools`]: the pointer and the keyboard (every tool, selection, moving,
//!   resizing, rotating, typing text, arranging);
//! * [`ui`]: the board view's DOM (the surface and what floats over it, the
//!   panels: layers, meaning, frames);
//! * [`rail`]: the floating chrome (docs/DRAWING_CONTRACT.md section 4): the
//!   tool rail, the context bar, the color well, the minimap corner, its keys;
//! * [`toolbar`]: the main toolbar's canvas groups (view, snap, people,
//!   export, history; docs/TOOLBAR_CONTRACT.md);
//! * [`layers`]: the layers panel, a tree of layers and groups;
//! * [`nav`]: the navigator's own surface (the minimap in the corner);
//! * [`export`]: Copy Picture, Save Picture As, Save Original As, Flatten.
//! * [`measure`]: the canvas's scale and the Scale panel, the Measure tool's
//!   ends, live readouts, typed sizes, the selection's measures
//!   (docs/MEASURE_CONTRACT.md).
//!
//! Pictures on a board come from the same blob cache text pictures do
//! (`GetBlob`/`BlobLoaded`), decoded off the UI thread on the desktop.

mod collab;
mod edit;
mod export;
pub(crate) use export::{copy_picked_from_text, save_picked_png};
mod files;
mod gradient;
mod layers;
mod measure;
mod nav;
mod nodes;
mod paint;
mod paint_place;
mod paint_select;
mod pane_ui;
mod full_pictures;
mod picture_cache;
mod picture_keep;
mod points;
mod rail;
mod session;
mod stamp;
mod svg_import;
mod tool;
mod toolbar;
mod tools;
mod ui;
mod view;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use pimble_board::{
    smooth_stroke, Align, ArrowHeads, Author, Board, BoardSnapshot, BoardTxn, BoardView, BoardWatch, CardLabel, Color, Dash,
    Geom, Kind, NewElement, Picture, PictureGeom, Placement, Point, Rect, Stamp, StartingPicture, Style, Transform, ViewOptions,
};
use pimble_core::{BlobUrl, NodeId, StoreId};
#[cfg(test)]
use pimble_core::node_types;
use pimble_crdt::NodeDoc;
use rinch::prelude::*;
use rinch_tabler_icons::TablerIcon;

use crate::panes::{PaneId, MAX_PANES};
use crate::protocol::{BackendCommand, NodeInit, StoredBlob};
use crate::state::{ActiveEdit, AppStore};

pub(crate) use paint::shared_cache as shared_paint_cache;
/// Send the paint edits every pane holds back for a moment ([`paint`]).
pub(crate) fn send_held(store: AppStore) {
    for pane in PaneId::ALL {
        paint::flush(store, pane, true);
    }
}

pub(crate) use tools::delete_selected;
pub(crate) use rail::status_hint;
pub(crate) use toolbar::render_canvas_toolbar;
pub(crate) use ui::render_board;

pub(crate) use collab::*;
pub(crate) use edit::*;
pub(crate) use files::*;
pub(crate) use nodes::*;
pub use pane_ui::*;
pub(crate) use picture_cache::*;
pub use session::*;
pub use tool::*;
pub(crate) use view::*;

/// The marks' first color: the marks' red.
pub const DEFAULT_COLOR: &str = "#e53935";
/// The pen's first width, in board units.
pub const DEFAULT_WIDTH: f32 = 4.0;
/// The first font size, in board units.
pub const DEFAULT_FONT_SIZE: f32 = 24.0;
/// The quick colors the toolbar offers (the marks' red first, then the
/// appearance palette's, then black and white).
pub(crate) fn palette() -> Vec<String> {
    let mut colors = vec![DEFAULT_COLOR.to_string()];
    colors.extend(crate::appearance::COLOR_CHOICES.iter().map(|(_, c)| c.to_string()));
    colors.push("#212121".to_string());
    colors.push("#ffffff".to_string());
    colors
}
/// The widths the style panel offers (thin to extra thick), board units.
pub(crate) const WIDTHS: [f32; 4] = [2.0, 4.0, 8.0, 16.0];
/// The font sizes the style panel offers (S, M, L, XL), board units.
pub(crate) const FONT_SIZES: [(&str, f32); 4] = [("S", 16.0), ("M", 24.0), ("L", 36.0), ("XL", 56.0)];
/// The grid's spacing, in board units (contract section 4, "grid").
pub(crate) const GRID: f32 = 20.0;

/// How long after the last wheel step the cache is re-rendered at the new zoom.
const SETTLE_MS: u32 = 150;
/// How often a stroke being drawn is appended to the document (contract
/// section 3: others watch it being drawn).
const APPEND_EVERY_MS: f64 = 100.0;
/// How often a dragged element's position is written while it moves.
const DRAG_WRITE_EVERY_MS: f64 = 80.0;
/// `PutBlob` request ids of image nodes start here, clear of the ones
/// `pictures.rs` numbers for pictures in text.
const REQUEST_BASE: u64 = 1 << 40;

/// "New Canvas from Picture..." on a store that refuses pictures, or with nothing picked.
pub(crate) const NOT_A_PICTURE: &str = "That file is not a picture Pimble can show.";
/// The canvas a picture was for is not in its pane any more.
pub(crate) const CANVAS_CLOSED: &str = "The canvas was closed before the picture was ready.";

/// A tool refused on a locked layer or element (a guard against accidents,
/// contract section 5, not a permission): `pimble-board`'s sentence.
const LOCKED: &str = pimble_board::locks::ELEMENT_LOCKED;

// ── Who is drawing ──────────────────────────────────────────────────────────

thread_local! {
    /// The signed-in account (contract section 6), or nobody.
    static AUTHOR: RefCell<Option<Author>> = const { RefCell::new(None) };
}

/// Who board edits are stamped as: the signed-in Pimble Cloud account (its
/// `sub` and its email's local part), or nobody when nobody is signed in.
/// The desktop calls this from `CloudStatusChanged`, the browser once its
/// session is unlocked.
pub fn set_author(user_id: Option<String>, email: Option<String>) {
    let author = match (user_id, email) {
        (Some(id), email) if !id.is_empty() => {
            let name = email.as_deref().and_then(|e| e.split('@').next()).filter(|n| !n.is_empty()).unwrap_or(id.as_str()).to_string();
            Some(Author::new(id.clone(), name))
        }
        _ => None,
    };
    tracing::info!("board edits are stamped as {:?}", author.as_ref().map(|a| &a.name));
    AUTHOR.with(|a| *a.borrow_mut() = author);
}

/// The name the account goes by where no share names it otherwise (its
/// default name, docs/PRESENCE_CONTRACT.md section 3), once the accounts
/// service has said it: stamps stop carrying the email's local part.
pub fn set_author_name(name: &str) {
    let name = name.trim();
    if name.is_empty() {
        return;
    }
    AUTHOR.with(|a| {
        if let Some(author) = a.borrow_mut().as_mut() {
            author.name = name.to_string();
        }
    });
}

fn author() -> Option<Author> {
    AUTHOR.with(|a| a.borrow().clone())
}

/// Who board edits made outside a pane's board view are stamped as.
pub(crate) fn current_author() -> Option<Author> {
    author()
}

/// Milliseconds since the epoch, on both targets.
pub(crate) fn now_ms() -> f64 {
    #[cfg(feature = "native")]
    {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
    }
    #[cfg(not(feature = "native"))]
    {
        js_sys::Date::now()
    }
}

/// A board timestamp: RFC 3339 UTC with milliseconds, the one shape every
/// writer uses (steps sort by it as a string).
pub(crate) fn now_stamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// A per-person undo manager's options (contract section 4), with a clock
/// that works in the browser too.
/// The undo manager's options. `held` is the session's held clock: while it
/// is not zero the manager reads that time, so every edit made meanwhile
/// joins one undo step however long it takes (a Pen path drawn anchor by
/// anchor, a point dragged with pauses); zero is the real clock.
fn undo_options(held: Arc<std::sync::atomic::AtomicU64>) -> yrs::undo::Options<()> {
    yrs::undo::Options {
        capture_timeout_millis: 500,
        tracked_origins: Default::default(),
        capture_transaction: None,
        timestamp: Arc::new(move || match held.load(std::sync::atomic::Ordering::Relaxed) {
            0 => now_ms() as u64,
            t => t,
        }),
        init_undo_stack: Vec::new(),
        init_redo_stack: Vec::new(),
    }
}

#[cfg(all(test, feature = "native"))]
mod tests;
