//! A pane's board: the session a pane holds while it shows a board (its
//! document, view, gestures and markup), the pins it draws, and the table
//! of sessions and surfaces per pane slot.

use super::*;

// ── A pane's board ──────────────────────────────────────────────────────────

/// An element as a gesture found it: what the gesture writes is computed from
/// this, never from the moving document.
#[derive(Debug, Clone)]
pub(super) struct Base {
    pub(super) id: String,
    pub(super) kind: Kind,
    pub(super) geom: Geom,
    pub(super) transform: Transform,
    /// Its own geometry's extent (the pivot of its rotation and scale),
    /// element space.
    pub(super) pivot: Rect,
    /// Its parent's world transform as a translation (frames and groups are
    /// moved, not rotated, by the tools).
    pub(super) parent_offset: (f32, f32),
    /// Its world transform is a plain translation (no rotation or scale
    /// anywhere above it): its geometry can be edited directly.
    pub(super) plain: bool,
    /// Its bounds in board units.
    pub(super) bounds: Rect,
}

/// A resize or rotate handle of the selection box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Handle {
    N,
    NE,
    E,
    SE,
    S,
    SW,
    W,
    NW,
    Rotate,
}

/// What the pointer is doing on a board.
pub(super) enum Gesture {
    Idle,
    /// Middle-drag, space-drag or the hand tool: the last position, physical
    /// pixels.
    Pan { last: (f32, f32) },
    /// A pen or highlighter stroke: its element once it is written (its
    /// first ~100 ms of points make it, so a stroke cancelled at once, a
    /// finger that turns out to be the first of a pinch, writes nothing),
    /// what it is made with, and the points not yet appended.
    Stroke { id: Option<String>, kind: Kind, style: Style, layer: String, pending: Vec<[f32; 3]>, appended_at: f64, pencil: bool },
    /// A line, arrow, shape or frame being dragged out from `start`: its
    /// element once the drag has gone far enough to make one.
    Shape { kind: Kind, start: Point, last: Point, id: Option<String>, written_at: f64 },
    /// A connector being dragged from `from`.
    Connector { from: pimble_board::End, last: Point, id: Option<String>, written_at: f64 },
    /// Moving the selection.
    Move { start: Point, last: Point, bases: Vec<Base>, written_at: f64, clicked: Option<String> },
    /// Resizing the selection by a handle.
    Resize { handle: Handle, bounds: Rect, last: Point, bases: Vec<Base>, written_at: f64 },
    /// Rotating the selection about `center`.
    Rotate { center: Point, start: f32, last: f32, bases: Vec<Base>, written_at: f64 },
    /// A marquee from `start` (physical pixels); `base` is the selection it
    /// adds to (shift).
    Marquee { start: (f32, f32), now: (f32, f32), base: Vec<String> },
    /// The eraser, held down.
    Erase,
    /// Two fingers down: their moves pan, their spread zooms (`Pinch`),
    /// until the last of them is lifted.
    Pinch,
    /// The Pen's press, placing an anchor (or closing): the path is the
    /// session's `pen`.
    PenPlace,
    /// Direct select dragging anchors or a handle of the session's
    /// `points` element.
    Points(points::Drag),
    /// Direct select's marquee over anchors, from `start` (physical
    /// pixels); `base` is the anchor selection it adds to.
    PointMarquee { start: (f32, f32), now: (f32, f32), base: Vec<(String, Vec<pimble_board::AnchorRef>)> },
    /// Dragging a handle of the selected element's gradient.
    GradientHandle(gradient::HandleDrag),
    /// A paint stroke (the Brush, the Highlighter, the Eraser in a paint
    /// layer) being drawn.
    Paint(paint::Stroke),
    /// The Eyedropper (or Alt with a brush) held down: the color under the
    /// pointer is picked as it moves.
    Eyedrop,
    /// A paint selection being drawn: a rectangle from `start` to `now`, or
    /// a lasso through `lasso`'s points (board units), of paint layer
    /// `layer`.
    PaintSelect { layer: String, start: Point, now: Point, lasso: Option<Vec<Point>> },
    /// The paint selection's pixels dragged: moved, scaled by a handle or
    /// turned.
    PaintSelDrag(paint_select::SelDrag),
    /// The Stamp, placing its symbol along the pointer.
    Stamp(stamp::Stamping),
    /// An end (0 or 1) of the Scale panel's calibration line being dragged
    /// (docs/MEASURE_CONTRACT.md section 2).
    Calibrate(usize),
}

/// A text being typed into an element (contract section 4: "typed in a real
/// input overlaid on the surface"). `id` is `None` until the first character
/// makes the element.
pub(super) struct TextEdit {
    pub(super) id: Option<String>,
    pub(super) kind: Kind,
    pub(super) at: Point,
    /// What the input held after the last keystroke.
    pub(super) last: String,
}

/// One pane's board: the node's document, the board in it, and the view.
pub(super) struct Session {
    pub(super) store_id: StoreId,
    pub(super) node_id: NodeId,
    pub(super) doc: NodeDoc,
    pub(super) board: Board,
    /// `None` until the board exists here (its creating update may still be
    /// on its way).
    pub(super) watch: Option<BoardWatch>,
    pub(super) undo: Option<yrs::undo::UndoManager<()>>,
    pub(super) view: BoardView,
    /// Fitted to the visible extent once, the first time it showed a board.
    pub(super) fitted: bool,
    /// The scale (device pixels per CSS pixel) the view was last presented
    /// at. The view's zoom is in device pixels, so a new scale (the window's
    /// zoom, docs/ZOOM_CONTRACT.md, or a display with another scale) scales
    /// it too, and the board keeps its own zoom as the person reads it.
    pub(super) presented_scale: f32,
    /// The camera this device left the board at (`views.rs`), taken instead
    /// of fitting the first time it shows.
    pub(super) restore: Option<crate::views::Camera>,
    pub(super) gesture: Gesture,
    /// The selection, in the order it was made.
    pub(super) selected: Vec<String>,
    /// The space bar is held: a left drag pans.
    pub(super) space: bool,
    /// Shift is held: constrain, add to the selection.
    pub(super) shift: bool,
    /// Bumped by every wheel step; the settle timer of an older one does nothing.
    pub(super) settle_generation: u64,
    /// The last press: when, where (physical pixels), for double-clicks.
    pub(super) last_press: (f64, f32, f32),
    /// The pointer's last position over the surface, physical pixels.
    pub(super) pointer: (f32, f32),
    /// The pointer is over the surface (its frames say where).
    pub(super) over: bool,
    /// The pointer and button whose press the gesture is (one at a time:
    /// another pointer's or button's presses meanwhile start nothing).
    pub(super) driver: Option<(u64, SurfaceMouseButton)>,
    /// The fingers on the surface, in the order they came down, with where
    /// they are (physical pixels).
    pub(super) touches: Vec<(u64, (f32, f32))>,
    /// The pressure of the pointer drawing (0.5 for a mouse).
    pub(super) pressure: f32,
    pub(super) text: Option<TextEdit>,
    /// The way of looking (color by author, card titles).
    pub(super) options: ViewOptions,
    /// Bumped by every change; the navigator's timer of an older one does
    /// nothing.
    pub(super) nav_generation: u64,
    /// The tool this board opens on has been picked (once its board is here).
    pub(super) tool_chosen: bool,
    /// The board view is over a note's text, marking up one of its pictures
    /// (contract section 2): the board is `data["board:<id>"]` of the note.
    pub(super) markup: Option<Markup>,
    /// Alt is held (the Pen and Direct select break a handle's link).
    pub(super) alt: bool,
    /// The Pen's path being drawn.
    pub(super) pen: Option<points::PenSession>,
    /// The element Direct select shows the points of.
    pub(super) points: Option<points::PointEdit>,
    /// The undo manager's held clock ([`undo_options`]).
    pub(super) clock: Arc<std::sync::atomic::AtomicU64>,
    /// Paint edits made here and not sent yet, and when the last went
    /// (`paint::flush`).
    pub(super) outbox: Vec<Vec<u8>>,
    pub(super) outbox_at: f64,
    /// Bumped by every change to the board (the thumbnails wait for it to
    /// settle).
    pub(super) version: u64,
    /// The pressure a paint tool paints with (1 for a mouse).
    pub(super) paint_pressure: f32,
    /// The paint selection (rectangle or lasso) and what was done to its
    /// pixels so far.
    pub(super) paint_sel: Option<paint_select::PaintSel>,
    /// How far the selection's ants have marched.
    pub(super) ants: f32,
    /// While a symbol is edited: the camera the canvas was left at.
    pub(super) symbol_camera: Option<(Point, f32)>,
    /// The Scale panel's calibration line, board units, while it is open
    /// on "Calibrate by drawing" (nothing of it is in the document).
    pub(super) calibration: Option<measure::Calibration>,
    /// A size being typed for what was just drawn (docs/MEASURE_CONTRACT.md
    /// section 4).
    pub(super) typed: Option<measure::Typed>,
    /// The line or box this pane drew last, while it is still what is
    /// selected: typing a size straight after drawing it sizes it.
    pub(super) last_drawn: Option<measure::Drawn>,
}

/// A picture in text being marked up in a pane.
pub(super) struct Markup {
    /// The picture's `src`, by which its atom is found again.
    pub(super) src: String,
    /// Where the atom was when the view opened (the nearest such picture to
    /// it is the one).
    pub(super) pos: usize,
    pub(super) board_id: String,
    /// The board, made in this pane's copy of the note when the view opened
    /// so the picture shows, and sent with the first mark ("the first mark
    /// mints the board id"): opening and closing the view writes nothing.
    pub(super) pending: Option<Vec<u8>>,
    /// The atom's `board` is still to be written (with the first mark).
    pub(super) attr_needed: bool,
}

impl Session {
    pub(super) fn snapshot(&self) -> &BoardSnapshot {
        self.view.snapshot()
    }

    /// Bring the view up to date with the document after any change to it:
    /// only what changed is re-read, once the board exists.
    pub(super) fn sync_view(&mut self) {
        match &self.watch {
            Some(watch) => {
                let changes = watch.take();
                if !changes.is_empty() {
                    self.version += 1;
                }
                self.view.update(&self.board, &changes);
            }
            None => {
                if let Some(watch) = self.board.watch() {
                    self.watch = Some(watch);
                    let snapshot = self.board.snapshot().with_options(self.options.clone(), &self.board);
                    self.view.set_snapshot(snapshot);
                    self.version += 1;
                }
            }
        }
        if self.undo.is_none() {
            self.undo = self.board.undo_manager(undo_options(self.clock.clone()));
        }
        let snapshot = self.view.snapshot();
        self.selected.retain(|id| snapshot.get(id).is_some());
    }

    /// A board rectangle on screen, physical pixels (left, top, width, height).
    pub(super) fn to_screen(&self, r: &Rect) -> (f32, f32, f32, f32) {
        let (x0, y0) = self.view.board_to_screen(Point::new(r.x, r.y));
        let (x1, y1) = self.view.board_to_screen(Point::new(r.right(), r.bottom()));
        (x0, y0, x1 - x0, y1 - y0)
    }

    /// The board rectangle the view shows.
    pub(super) fn visible_rect(&self) -> Rect {
        let (w, h) = self.view.size();
        let a = self.view.screen_to_board(0.0, 0.0);
        let b = self.view.screen_to_board(w as f32, h as f32);
        Rect::new(a.x.min(b.x), a.y.min(b.y), (b.x - a.x).abs(), (b.y - a.y).abs())
    }

    /// The union of the selected elements' bounds.
    pub(super) fn selection_bounds(&self) -> Option<Rect> {
        let snapshot = self.snapshot();
        self.selected.iter().filter_map(|id| snapshot.get(id)).map(|e| e.hard_bounds()).reduce(|a, b| a.union(&b))
    }

    /// Whether element `id` may be changed by the tools: neither it nor its
    /// layer is locked (contract section 5, judged by `pimble-board`).
    pub(super) fn editable(&self, id: &str) -> bool {
        self.snapshot().editable(id)
    }
}

/// A discussion pinned to a board, as the board view draws it.
#[derive(Debug, Clone, PartialEq)]
pub struct PinView {
    pub store_id: StoreId,
    pub node_id: NodeId,
    pub x: f32,
    pub y: f32,
    pub number: usize,
    pub title: String,
    pub count: usize,
    pub unread: bool,
}

/// The discussions pinned to some board changed: every board pane draws its
/// pins again.
pub(crate) fn pins_changed(store: AppStore) {
    for pane in PaneId::ALL {
        if with_session(pane, |_| ()).is_some() {
            after_change(store, pane);
        }
    }
}

thread_local! {
    pub(super) static SESSIONS: RefCell<[Option<Session>; MAX_PANES]> = const { RefCell::new([None, None, None, None]) };
    /// Each pane slot's surface, made once (the slot is mounted once).
    pub(super) static SURFACES: RefCell<[Option<RenderSurfaceHandle>; MAX_PANES]> = const { RefCell::new([None, None, None, None]) };
    /// Each surface's box in logical pixels, for the desktop's pixel scale
    /// (pointer events are logical, frames physical).
    pub(super) static BOUNDS: RefCell<[Option<Signal<rinch::core::ElementBounds>>; MAX_PANES]> = const { RefCell::new([None, None, None, None]) };
    /// The app, for the callbacks rinch calls with nothing in hand.
    pub(super) static APP: Cell<Option<AppStore>> = const { Cell::new(None) };
    /// The tree's drag (a row's tree value), so a row dropped on a board
    /// becomes a node card (contract section 4).
    pub(super) static TREE_DRAG: Cell<Option<DragContext<String>>> = const { Cell::new(None) };
}

/// The tree's drag-and-drop context, handed over once by the app.
pub(crate) fn set_tree_drag(ctx: DragContext<String>) {
    TREE_DRAG.with(|d| d.set(Some(ctx)));
}

/// The tree row being dragged (its tree value), when a drop takes it.
/// `take` decides whether it is taken: a drop that does not want it leaves
/// it to whoever else might.
pub(crate) fn take_tree_drag(take: impl FnOnce(&str) -> bool) -> bool {
    let Some(ctx) = TREE_DRAG.with(Cell::get) else { return false };
    let Some(value) = ctx.get() else { return false };
    if !take(&value) {
        return false;
    }
    ctx.take();
    true
}

pub(super) fn with_session<R>(pane: PaneId, f: impl FnOnce(&mut Session) -> R) -> Option<R> {
    SESSIONS.with(|sessions| sessions.borrow_mut()[pane.index()].as_mut().map(f))
}

pub(super) fn surface_of(pane: PaneId) -> Option<RenderSurfaceHandle> {
    SURFACES.with(|s| s.borrow()[pane.index()].clone())
}

/// Logical to physical pixels on pane `pane`'s surface.
pub(super) fn scale_of(pane: PaneId) -> f32 {
    #[cfg(not(feature = "native"))]
    {
        let _ = pane;
        web_sys::window().map(|w| w.device_pixel_ratio() as f32).filter(|s| *s > 0.0).unwrap_or(1.0)
    }
    #[cfg(feature = "native")]
    {
        let physical = surface_of(pane).map(|s| s.layout_size().0).unwrap_or(0);
        let logical = BOUNDS.with(|b| b.borrow()[pane.index()]).map(|sig| untracked(|| sig.get().width)).unwrap_or(0.0);
        if physical > 0 && logical > 0.0 {
            physical as f32 / logical
        } else {
            1.0
        }
    }
}

/// The board's background on the current theme.
pub(super) fn background(dark: bool) -> Color {
    if dark {
        Color::rgb(0x1f, 0x20, 0x24)
    } else {
        Color::rgb(0xf8, 0xf9, 0xfa)
    }
}
