//! The board document in yrs (docs/IMAGE_MARKUP_CONTRACT.md section 3).
//!
//! ```text
//! board: Map {
//!   v: 1,
//!   page: Any { x, y, w, h, fill? }?,       // absent = infinite
//!   scale: Any { unit, per_unit, label?, precision? }?,   // absent = no scale
//!                                   // (docs/MEASURE_CONTRACT.md, crate::measure)
//!   markup_visible: bool,
//!   edited_by: Any { id, name }?, edited_at: String?,   // board-level writes
//!   layers: Map<layer id, Map { name: Text, order: String, visible, locked, opacity,
//!                               kind: String?, blend: String?, parent: String?,
//!                               clip: String?,   // an element id (wave 6, crate::clip)
//!                               blur: f64?, feather: f64?,   // soft edges (wave 6, crate::soft)
//!                               note: Text?, "field:<name>": String... }>,
//!   elements: Map<element id, Map {
//!     layer, order, parent?, kind,
//!     geom: Any {..} (per kind, written whole) | Array<Buffer> (pen, highlighter),
//!           a path's: Any { subpaths: [{ closed, anchors: [x, y, in_dx, in_dy,
//!                     out_dx, out_dy, mode, ...] }], rule } (crate::path),
//!     text: Text?, style: Map { stroke, fill, width, opacity, font_size, align,
//!                               shadow, arrow_heads, dash,
//!                               cap?, join?, miter?, dash_pattern?,   // stroke detail
//!                               radius?, sides?, points?, inner?,   // live shapes
//!                               font?, bold?, italic?, halo_color?, halo_width?,
//!                               tracking?, along?, along_offset?, along_side?,
//!                                                  // lettering (wave 6, crate::along)
//!                               feather?,          // soft edges (wave 6, crate::soft)
//!                               dims?, area?, dim_offset? },   // measurements
//!                                                  // (docs/MEASURE_CONTRACT.md)
//!     transform: Any { tx, ty, rot, sx, sy }?, locked,
//!     author: Any { id, name }?, created_at, edited_by?, edited_at?,
//!     note: Text?, "field:<name>": String...,   // what it means (below)
//!   }>,
//!   "paint:<op id>": Map { layer, order, kind, ... },   // paint operations,
//!                                   // one key each (crate::paint_ops)
//! }
//! ```
//!
//! Which values are one last-writer-wins value and which merge field by
//! field is the point of the layout: `geom` and `transform` are written whole
//! (two people dragging one arrow end with one of the two positions, never a
//! mix), the style map's keys and the element map's keys merge one by one,
//! text merges character by character, and a stroke's points are an array of
//! appended chunks, each chunk a run of little-endian `f32` triples (x, y,
//! pressure), so others see a stroke as it is drawn.
//!
//! **Meaning** (Joe, 2026-10-29): every element and every layer can say
//! what it is, for the people and the assistants reading the canvas: a free
//! `note`, co-edited text, and named fields, each its own key `field:<name>`
//! on the element's or layer's map (one last-writer-wins value per field, so
//! two people setting different fields keep both; never a container made on
//! first use, the rule node fields follow). Nothing reads them to draw; no
//! legend is made from them.
//!
//! A [`Board`] is a handle on where a board lives in a yrs document; it holds
//! no state of its own. Every write runs in one transaction and answers the
//! update it produced, an ordinary yrs update of the node's document, which
//! the caller sends through `applyEdit` like every other edit (CLAUDE.md:
//! "one way to write node content").

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use pimble_crdt::NodeDoc;
use yrs::types::text::TextRef;
use yrs::types::{Event, PathSegment};
use yrs::undo::UndoManager;
use yrs::{
    Any, Array, ArrayPrelim, ArrayRef, Doc, GetString, Map, MapPrelim, MapRef, OffsetKind, Origin, Out, ReadTxn,
    StateVector, Text, TextPrelim, Transact, TransactionMut,
};

use crate::layer_tree::LayerTree;
use tiny_skia::Transform as Affine;
use crate::locks::Deleted;
use crate::model::*;
use crate::order;

mod board;
mod elements;
mod encoding;
mod layers;
mod paint;
mod paint_codec;
mod paths;
mod raw;
mod style_codec;
mod symbols;
mod txn;
mod watch;

pub use board::Board;
pub use encoding::{new_id, repivot, FlipAxis};
pub use layers::{free_layer_name, BARE_HIGHLIGHTS_OPACITY, HIGHLIGHTS_LAYER_NAME, PAINT_ONTO_VECTOR};
pub use raw::{RawBoard, RawElement, RawLayer};
pub use txn::BoardTxn;
pub use watch::{BoardWatch, ChangedElements, Changes};

// What the parts share with each other: each part reads the others' helpers
// through `use super::*`.
use encoding::*;
use paint_codec::*;
use raw::*;
use style_codec::*;
use txn::*;

/// The key of a board node's board in its `data` root.
pub const BOARD_KEY: &str = "board";
/// The prefix of the keys, in a node's `data` root, of the boards of
/// marked-up pictures in its text: `board:<board id>` (contract section 2).
/// Each board is a key of the data root itself, never an entry of a map made
/// on first use: two devices marking up their first pictures in one note
/// while apart would each make that map, and yrs would keep only one of them
/// (and its boards).
pub const TEXT_BOARD_PREFIX: &str = "board:";

/// The `data` key of the board of a marked-up picture in text.
pub fn text_board_key(board_id: &str) -> String {
    format!("{TEXT_BOARD_PREFIX}{board_id}")
}
/// The schema version written to `v`.
pub const VERSION: i64 = 1;
/// The first layer's name.
pub const FIRST_LAYER_NAME: &str = "Layer 1";

pub(crate) mod keys {
    pub const V: &str = "v";
    pub const PAGE: &str = "page";
    pub const SCALE: &str = "scale";
    pub const MARKUP_VISIBLE: &str = "markup_visible";
    pub const LAYERS: &str = "layers";
    pub const ELEMENTS: &str = "elements";
    pub const NAME: &str = "name";
    pub const ORDER: &str = "order";
    pub const VISIBLE: &str = "visible";
    pub const LOCKED: &str = "locked";
    pub const OPACITY: &str = "opacity";
    pub const LAYER: &str = "layer";
    pub const PARENT: &str = "parent";
    pub const KIND: &str = "kind";
    pub const GEOM: &str = "geom";
    pub const TEXT: &str = "text";
    pub const STYLE: &str = "style";
    pub const TRANSFORM: &str = "transform";
    pub const AUTHOR: &str = "author";
    pub const CREATED_AT: &str = "created_at";
    pub const EDITED_BY: &str = "edited_by";
    pub const EDITED_AT: &str = "edited_at";
    pub const NOTE: &str = "note";
    pub const BLEND: &str = "blend";
    /// A layer's or group's clip: the id of a closed element
    /// (docs/DRAWING_WAVE6_CONTRACT.md section 1, [`crate::clip`]).
    pub const LAYER_CLIP: &str = "clip";
    /// A layer's or group's blur and feather radii, board units
    /// (docs/DRAWING_WAVE6_CONTRACT.md section 3, [`crate::soft`]).
    pub const LAYER_BLUR: &str = "blur";
    pub const LAYER_FEATHER: &str = "feather";
    /// A scatter's symbol id (docs/DRAWING_WAVE6_CONTRACT.md section 2).
    pub const SYMBOL: &str = "symbol";
}

/// The prefix of an element's or layer's named fields (see the module doc).
pub const FIELD_PREFIX: &str = "field:";
use keys::*;

/// Why a board write was refused. A refused single write changed nothing.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum BoardError {
    #[error("this node has no canvas")]
    NoBoard,
    #[error("the canvas has no element {0}")]
    NoElement(String),
    #[error("the canvas has no layer {0}")]
    NoLayer(String),
    #[error("a canvas keeps at least one layer")]
    LastLayer,
    #[error("element {0} is not a pen or highlighter stroke")]
    NotAStroke(String),
    /// An edit of an element that is locked, itself or by the layer it is
    /// drawn in (`layer` names that layer when it is the layer's lock).
    #[error("{}", crate::locks::ELEMENT_LOCKED)]
    ElementLocked { id: String, layer: Option<LockedLayer> },
    /// Something new was to go into a locked layer: an element added or
    /// moved there, or a layer merged down into it.
    #[error("{}", crate::locks::LAYER_LOCKED)]
    LayerLocked(LockedLayer),
    /// A locked layer was to be deleted or merged away.
    #[error("{}", crate::locks::LAYER_LOCKED_AGAINST_REMOVAL)]
    LayerLockedAgainstRemoval(LockedLayer),
    /// Nothing named a layer and every layer is locked.
    #[error("{}", crate::locks::EVERY_LAYER_LOCKED)]
    EveryLayerLocked,
    /// Elements were to go into a layer that holds none: a paint layer or a
    /// group (docs/DRAWING_CONTRACT.md section 1).
    #[error("{}", crate::locks::not_a_vector_layer(kind))]
    NotAVectorLayer { id: String, kind: LayerKind },
    /// Paint went to a layer that is not a paint layer
    /// (docs/DRAWING_CONTRACT.md section 3).
    #[error("{}", crate::locks::not_a_paint_layer(kind))]
    NotAPaintLayer { id: String, kind: LayerKind },
    /// No paint operation has this id.
    #[error("the canvas has no paint operation {0}")]
    NoPaintOp(String),
    /// Nothing named a layer and the board has no vector layer.
    #[error("{}", crate::locks::NO_VECTOR_LAYER)]
    NoVectorLayer,
    /// A merge onto or into a paint layer draws the merged layers as pixels
    /// first (docs/DRAWING_CONTRACT.md "Built in wave 5 (model)"):
    /// [`crate::raster::rasterize`], put each tile as a blob, then
    /// [`BoardTxn::apply_raster`] with their URLs.
    #[error("{0}")]
    NeedsPixels(String),
    /// Pictures the pixels would show have not been loaded yet (how many).
    #[error("{0} picture(s) this needs have not arrived yet; try again once they show.")]
    PicturesNotLoaded(usize),
    #[error("{0}")]
    Invalid(String),
}

/// The locked layer a refusal is about, by id and by the name a person sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedLayer {
    pub id: String,
    pub name: String,
}

impl BoardError {
    /// Whether this is a lock's refusal (contract section 5: a guard
    /// against accidents, not a permission), which a person is told about,
    /// rather than a mistake of the caller's.
    pub fn is_lock(&self) -> bool {
        matches!(
            self,
            BoardError::ElementLocked { .. } | BoardError::LayerLocked(_) | BoardError::LayerLockedAgainstRemoval(_) | BoardError::EveryLayerLocked
        )
    }
}

pub type Result<T> = std::result::Result<T, BoardError>;

/// What [`Board::edit`] answers: the closure's result, and the update the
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
    /// nothing written (true of every single write [`BoardTxn`] offers: each
    /// checks before it writes).
    pub fn into_result(self) -> Result<(R, Option<Vec<u8>>)> {
        let Edited { result, update } = self;
        result.map(|r| (r, update))
    }
}

/// What [`BoardTxn::make_symbol`] made: the symbol, and the scatter that
/// replaced the elements (none when they were kept).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MadeSymbol {
    pub symbol: String,
    pub instance: Option<String>,
}
