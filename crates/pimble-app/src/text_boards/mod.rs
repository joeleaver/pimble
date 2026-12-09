//! Boards in text (docs/IMAGE_MARKUP_CONTRACT.md section 2): marked-up
//! pictures and board nodes embedded in a note's text, on the desktop and in
//! the browser from this one module.
//!
//! The text editor draws nothing of its own. A picture in text is rinch's
//! `image` atom; what its `<img>` asks the loader for is chosen from its
//! attributes ([`install_image_source`]):
//!
//! * a canvas in text (a picture, or one that began empty with `src`
//!   [`IN_TEXT_SRC`]) whose atom carries a `data-board` id asks for
//!   `<src>#canvas=<id>` (`#board=` before 2026-10-23, still read), and the
//!   loader answers with the board in the host node's `data["board:<id>"]`
//!   rendered (its visible extent, trimmed), or with the picture itself while
//!   nothing is drawn on it (docs/CANVAS_CONTRACT.md), as a preview no wider
//!   than the text in screen pixels (`sizes`);
//! * a picture with no `data-board` (put in before every picture was a
//!   canvas) asks for its `pimble-blob:` `src`, answered with that preview
//!   too: rinch is never handed a picture's stored bytes, which it would
//!   decode and keep at full size;
//! * a board node embedded in text has `src` `pimble-board:<store>/<node>`
//!   (`#frame=<id>` for one frame), and the loader answers with that board
//!   node rendered, live: while it is shown this window holds the board's
//!   document and its subscription.
//!
//! Rendering happens here on the UI thread's terms: the loader (on a thread
//! of rinch's own on the desktop) answers from [`RENDERED`] or asks for a
//! render; a change of what it shows draws it again at once, one render at a
//! time per source and at most every [`RENDER_GAP_MS`] (`pump`), and
//! `rinch::image::reload_image` hands the new picture to every `<img>` naming
//! it.
//!
//! What a host node's boards are read from is the host's document as this
//! window holds it ([`HOSTS`]): loaded when a pane opens the note, fed every
//! update the panes see (a peer's, a reconcile's, a board edit made here).
//!
//! The rest is the person's side: the floating controls over the picture
//! under the pointer (the markup toggle, and a menu with "Mark Up...",
//! "Convert to Node", "Open"), a click that opens an embed, a
//! double-click that marks up a picture, Insert > "Canvas", a board
//! node's link pasted, a tree row dropped on the text, and the board a
//! pasted marked-up picture brings with it.
//!
//! The parts:
//! * here: the sources a picture's `<img>` asks for, and the constants;
//! * [`render`]: the loader, and rendering on the UI thread's terms;
//! * [`hosts`]: the host documents and the embeds this window holds, and
//!   letting go of what is no longer shown;
//! * [`atoms`]: pictures in the editor's model (the selected item, writing
//!   attributes, inserting canvases and embeds) and pasting them;
//! * [`hover`]: the floating controls' state and actions, and Convert to Node;
//! * [`controls`]: the controls' view (the toggle, the menu, the resize grips).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use pimble_board::{render_area, render_extent, Align, Board, BoardSnapshot, Color, Geom, Kind, NewElement, Picture, Rect, Stamp, Style};
use pimble_core::{BlobUrl, BoardUrl, LinkResolution, NodeId, PimbleUrl, StoreId, MAX_LINK_HOPS};
use pimble_crdt::NodeDoc;
use rinch::image::ImageLoadResult;
use rinch::prelude::*;
use rinch_editor_core::{AttrValue, Attrs, Fragment, Node as EditorNode, SetNodeAttrStep};
use rinch_tabler_icons::TablerIcon;

/// The picture attribute naming its board in the host node's `data` root (`board:<id>`)
/// (contract section 2). A `data-*` attribute, which rinch keeps, writes on
/// the `<img>` and merges per attribute between collaborators; rinch knows
/// nothing of what it means.
pub(crate) const BOARD_ATTR: &str = "data-board";

use crate::appearance::IconGlyph;
use crate::panes::PaneId;
use crate::protocol::BackendCommand;
use crate::state::AppStore;

mod atoms;
mod controls;
mod hosts;
mod hover;
mod render;
mod sizes;

pub use atoms::*;
pub(crate) use controls::*;
pub(crate) use hosts::*;
pub use hover::*;
pub(crate) use render::*;
use sizes::*;

/// The scheme of an embedded board's `src`, without the colon.
pub(crate) const BOARD_SCHEME: &str = "pimble-board";
/// The scheme of a stored picture's `src`, without the colon: answered here
/// too, so rinch is never handed a picture's stored bytes.
const BLOB_SCHEME: &str = "pimble-blob";

/// What the source of a picture in text carries after its blob URL: the id
/// of its canvas in the host note's `data` (docs/CANVAS_CONTRACT.md,
/// decision 5; the same form Markdown export writes).
pub(crate) const CANVAS_FRAGMENT: &str = "#canvas=";

/// The fragment sources carried before canvases (2026-10-23); still read.
const BOARD_FRAGMENT: &str = "#board=";

/// The `src` of a canvas in text that began empty (Insert > "Canvas"):
/// there is no picture, and the atom's `data-board` names its canvas.
pub(crate) const IN_TEXT_SRC: &str = "pimble-board:in-text";

/// The shortest time between two renders of one source's picture in text
/// (contract section 2: a stroke being drawn appears as it is drawn, without
/// a render per point). A change draws at once when the last render of that
/// source began longer ago than this and is done; otherwise when it is.
#[cfg_attr(test, allow(dead_code))]
const RENDER_GAP_MS: f64 = 100.0;

/// How long the floating controls stay after the pointer leaves the picture,
/// so it can reach them.
const HIDE_GRACE_MS: u32 = 300;

/// Two releases this close on one picture are a double-click.
const DOUBLE_CLICK_MS: f64 = 450.0;

/// One board unit to one CSS pixel: a picture in text is its own size, and
/// the pane caps it.
const TEXT_SCALE: f32 = 1.0;

/// A rendered board in text is never wider or taller than this.
const MAX_TEXT_PX: f32 = 4096.0;

/// The placeholders an embed shows instead of someone else's pixels (contract
/// section 2, "It is a link").
const DELETED: &str = "This canvas was deleted.";
const NOT_ARRIVED: &str = "This canvas has not arrived yet.";
const NO_ACCESS: &str = "You cannot see this canvas.";
const EMPTY: &str = "This canvas is empty.";
/// An empty canvas in text, before anything is drawn on it.
const EMPTY_IN_TEXT: &str = "An empty canvas. Double-click to draw on it.";

/// "Convert to Node" refused.
const CONVERT_FAILED: &str = "The canvas could not be made into a node.";

/// Insert > "Canvas" with no note to put it in.
const NO_NOTE: &str = "Open a note to put a canvas in it.";

// ── Sources ─────────────────────────────────────────────────────────────────

/// What a picture source shown by this module names.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    /// A canvas in text: its picture (none for one that began empty) and its
    /// board in the host note's `data`.
    Marked { blob: Option<BlobUrl>, board: String },
    /// A board node embedded in text.
    Embed(BoardUrl),
    /// A picture put in text before every picture was a canvas: no board,
    /// shown as it came in (a preview at the size shown, like a canvas with
    /// nothing drawn on it).
    Bare(BlobUrl),
}

fn parse_source(src: &str) -> Option<Source> {
    if let Some(url) = BoardUrl::parse(src) {
        return Some(Source::Embed(url));
    }
    if !is_marked_src(src) {
        return BlobUrl::parse(src).map(Source::Bare);
    }
    let (blob, board) = src.split_once(CANVAS_FRAGMENT).or_else(|| src.split_once(BOARD_FRAGMENT))?;
    let blob = if blob == IN_TEXT_SRC { None } else { Some(BlobUrl::parse(blob)?) };
    let board = board.trim();
    if board.is_empty() || !board.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return None;
    }
    Some(Source::Marked { blob, board: board.to_string() })
}

/// The source a canvas in text's `<img>` asks for.
pub(crate) fn marked_src(blob_src: &str, board: &str) -> String {
    format!("{blob_src}{CANVAS_FRAGMENT}{board}")
}

/// Whether `src` names a canvas in text (a picture with its board), not a
/// picture alone.
pub(super) fn is_marked_src(src: &str) -> bool {
    src.contains(CANVAS_FRAGMENT) || src.contains(BOARD_FRAGMENT)
}

/// Whether `src` is a canvas in text: a store's picture, or one that began empty.
pub(crate) fn is_canvas_src(src: &str) -> bool {
    src == IN_TEXT_SRC || BlobUrl::parse(src).is_some()
}

/// Choose each picture's source from its attributes, once per process: a
/// `board` on a blob picture asks for that board rendered over it. A
/// function of the attributes alone, as rinch asks.
pub(crate) fn install_image_source() {
    thread_local! {
        static INSTALLED: Cell<bool> = const { Cell::new(false) };
    }
    if INSTALLED.with(|i| i.replace(true)) {
        return;
    }
    // Outside any render, so it lasts as long as the app.
    untracked(|| {
        crate::rinch_editor::set_image_source(|attrs: &Attrs| {
            let board = attrs.get_str(BOARD_ATTR).filter(|b| !b.is_empty())?;
            let src = attrs.get_str("src")?;
            is_canvas_src(src).then(|| marked_src(src, board))
        })
    });
    static REGISTERED: std::sync::Once = std::sync::Once::new();
    REGISTERED.call_once(|| {
        rinch::image::register_image_scheme(BOARD_SCHEME, load);
        rinch::image::register_image_scheme(BLOB_SCHEME, load);
    });
}

#[cfg(all(test, feature = "native"))]
mod tests;
