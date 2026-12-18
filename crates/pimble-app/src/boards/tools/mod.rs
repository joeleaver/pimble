//! The pointer and the keyboard on a board (docs/IMAGE_MARKUP_CONTRACT.md
//! section 4): every tool, the selection (hit testing on the shapes' own
//! geometry, a marquee, shift to add), moving, resizing and rotating,
//! typing text into a real input over the surface, and arranging
//! (duplicate, order, group, lock, align and distribute).
//!
//! Everything a gesture writes is one `Board::edit` through
//! [`super::local_edit`], written about every 80 ms while the pointer moves
//! (so others watch it happen) and once more on release.
//!
//! [`pointer`] takes the surface's events, [`press`] starts a gesture,
//! [`drag`] carries it on and ends it with [`geometry`]'s help; [`arrange`],
//! [`style`], [`text`], [`cards`], [`attribution`] and [`keys`] hold the rest.

use pimble_board::recipe::{CARD_SIZE, STICKY_SIZE};
use pimble_board::{End, Side};
use rinch::render_surface::{SurfacePointer, SurfacePointerKind};

use super::rail::{controls_of, Well};
use super::*;
use pimble_board::{CombineOp, FlipAxis, Paint};

/// Two presses closer than this are a double-click.
const DOUBLE_CLICK_MS: f64 = 450.0;
/// How near (logical pixels) a press must be to a handle to take it.
const HANDLE_REACH: f32 = 7.0;
/// How far above the selection box the rotate handle sits, logical pixels.
pub(super) const ROTATE_OFFSET: f32 = 22.0;
/// A drag shorter than this (logical pixels) is a click.
const CLICK_SLOP: f32 = 3.0;
/// How near (logical pixels) the pointer must be to an element to hit it.
const HIT_SLOP: f32 = 5.0;
/// How far an arrow key moves the selection, board units (shift: ten times).
const NUDGE: f32 = 1.0;
/// Where a duplicate lands, board units from the original.
const DUPLICATE_OFFSET: f32 = 16.0;
/// A shape's size when it is clicked rather than dragged out, board units.
/// A sticky note's and a node card's are `pimble-board`'s, which the MCP
/// gives them too.
const CLICKED_SHAPE: (f32, f32) = (160.0, 100.0);

mod pointer;
mod press;
mod drag;
mod geometry;
mod arrange;
mod style;
mod text;
mod cards;
mod attribution;
mod keys;
#[cfg(test)]
mod tests;

pub(super) use pointer::{claims_key, pointer_off, on_event, zoom_about, cancel_gesture};
#[cfg(test)]
pub(super) use pointer::{pointer_down, pointer_move, pointer_up, pointer_cancel};
#[cfg(test)]
use pointer::wheel_pan;
pub(super) use press::{hit_at, handle_of_box};
use press::{begin_pan, press, select_target, double_click, erase_at};
use drag::{pointer_moved, pointer_released, write_elements};
pub(super) use geometry::{snap_grid, resized_bounds, rotation_degrees};
use geometry::{bases_of, snap_point, snap, constrain, shape_geom, move_delta, translated, resized, rotated, end_at};
pub(crate) use arrange::delete_selected;
pub(super) use arrange::{group, ungroup, duplicate, Order, reorder, toggle_lock, Align2, align, select};
use arrange::{frame_membership, adopt_into_frame, nudge, select_all};
pub(super) use style::{target_layer, find_target_layer, new_style, load_selection_style, apply_style, clear_dash_pattern, apply_paint, apply_paint_quietly, combine, outline_stroke, apply_halo, apply_feather, put_text_on_path, release_from_path, flip, set_rule};
use style::with_layer;
pub(crate) use text::end_text;
pub(super) use text::{text_input, text_changed_elsewhere, place_text_box};
use text::{begin_text_new, begin_text_existing};
#[cfg(test)]
pub(super) use text::begin_text_new_for_test;
pub(super) use cards::drop_tree_row;
pub(super) use attribution::kind_label;
use attribution::hover_attribution;
#[cfg(test)]
use attribution::attribution;
pub(crate) use keys::undo;
pub(super) use keys::flip_key;
use keys::key_down;
