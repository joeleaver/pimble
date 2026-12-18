//! Making board nodes (whiteboards and image nodes), and adding pictures:
//! a canvas node per picture under a node, or the pictures onto a board.

use super::*;
use crate::pictures::not_added;

/// A picture was stored but no canvas could be made for it.
const NOT_MADE: &str = "Pimble could not make a canvas for it. Try again in a moment.";

// ── Making board nodes ──────────────────────────────────────────────────────

/// The update that makes a new board: one layer to draw in and, for an image
/// node, the picture at one unit per pixel in a locked layer of its own below
/// it (contract sections 1 and 3).
pub(crate) fn new_board(picture: Option<(&BlobUrl, u32, u32)>) -> Option<Vec<u8>> {
    build_board(&Board::standalone(), author().as_ref(), picture)
}

/// Make `board`, empty or starting from a picture, the way every canvas
/// starts (`BoardTxn::start_canvas`, docs/CANVAS_CONTRACT.md). Answers the
/// update that made it.
pub(crate) fn build_board(board: &Board, author: Option<&Author>, picture: Option<(&BlobUrl, u32, u32)>) -> Option<Vec<u8>> {
    let now = now_stamp();
    let src = picture.map(|(url, _, _)| url.to_string());
    let start = picture.zip(src.as_deref()).map(|((_, px_w, px_h), src)| StartingPicture { src, px_w, px_h });
    let edited = board.edit(Stamp::new(author, &now), |t| t.start_canvas(start).map(|_| ()));
    match edited.result {
        Ok(()) => edited.update,
        Err(e) => {
            tracing::warn!("a new board could not be made: {e}");
            None
        }
    }
}

/// Make a board node under `parent_id`, its board written in the edit that
/// creates it (two devices creating one board would keep only one).
/// The node is `pimble_api::recipes::canvas`; `from_picture` picks its icon.
pub(crate) fn create_board_node(store: AppStore, store_id: StoreId, parent_id: NodeId, title: &str, from_picture: bool, board: Vec<u8>, request: Option<u64>) {
    create_board_node_at(store, store_id, parent_id, title, from_picture, board, request, Default::default());
}

#[allow(clippy::too_many_arguments)]
pub(super) fn create_board_node_at(store: AppStore, store_id: StoreId, parent_id: NodeId, title: &str, from_picture: bool, board: Vec<u8>, request: Option<u64>, place: pimble_core::Place) {
    let (title, init) = NodeInit::of(pimble_api::recipes::canvas(title, board, from_picture), request);
    store.send(BackendCommand::CreateNode { store_id, parent_id: Some(parent_id), title, init: Some(init), place });
}

/// "New Canvas": an empty board under `parent_id`, at `place`.
pub(crate) fn new_whiteboard(store: AppStore, store_id: StoreId, parent_id: NodeId, place: pimble_core::Place) {
    if let Some(board) = new_board(None) {
        create_board_node_at(store, store_id, parent_id, "Canvas", false, board, None, place);
    }
}

thread_local! {
    /// The canvas nodes being made for pictures already stored, by request.
    static MAKING: RefCell<HashSet<u64>> = RefCell::new(HashSet::new());
}

/// A stored picture becomes a canvas node of its own under `parent_id`.
fn make_image_node(store: AppStore, store_id: StoreId, parent_id: NodeId, title: &str, board: Vec<u8>) {
    let request = NEXT_REQUEST.with(|n| n.replace(n.get() + 1));
    let (title, init) = NodeInit::of(pimble_api::recipes::canvas(title, board, true), Some(request));
    MAKING.with(|m| m.borrow_mut().insert(request));
    if !store.try_send(BackendCommand::CreateNode { store_id, parent_id: Some(parent_id), title, init: Some(init), place: Default::default() }) {
        not_made(store, request, NOT_MADE);
        return;
    }
    crate::pictures::when_unanswered(move || not_made(store, request, crate::pictures::NO_ANSWER));
}

/// The node a request asked for was made (`NodeCreated`).
pub(crate) fn node_created(request: u64) {
    MAKING.with(|m| m.borrow_mut().remove(&request));
}

/// The node a request asked for was not made. Answers whether it was a
/// picture's canvas, whose failure is then said as any picture's.
/// The backend logged the failure already (`commands::process_command`).
pub(crate) fn node_not_created(store: AppStore, request: u64, message: &str) -> bool {
    let ours = MAKING.with(|m| m.borrow_mut().remove(&request));
    if ours {
        crate::pictures::not_added_logged(store, store.focused(), 1, message);
    }
    ours
}

/// A picture's canvas was never asked for, or no answer came: said and
/// logged here, since nothing else did.
pub(super) fn not_made(store: AppStore, request: u64, message: &str) {
    if MAKING.with(|m| m.borrow_mut().remove(&request)) {
        not_added(store, store.focused(), 1, message);
    }
}

/// Where pictures that are being added go.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Dest {
    /// A canvas node per picture under a node: dropped on a tree row, "New
    /// Canvas from Picture...", a paste with a row selected.
    Under(StoreId, NodeId),
    /// On pane `pane`'s board (contract section 1: "Pictures go on any
    /// board"): at a point over its surface (physical pixels), or in the
    /// middle of the view.
    Board(PaneId, Option<(f32, f32)>),
}

impl Dest {
    /// The pane that says what could not be added: the canvas's own, or the
    /// one the person is in when the pictures go into the tree.
    pub(crate) fn pane(self, store: AppStore) -> PaneId {
        match self {
            Dest::Under(..) => store.focused(),
            Dest::Board(pane, _) => pane,
        }
    }
}

/// A picture on its way to becoming an image node, or onto a board.
pub(super) struct QueuedImage {
    pub(super) store_id: StoreId,
    /// The node the picture is stored as a write of: the image node's parent,
    /// or the board's own node.
    pub(super) node_id: NodeId,
    pub(super) title: String,
    pub(super) bytes: Vec<u8>,
    /// The board batch it belongs to, for a picture going onto a board.
    pub(super) batch: Option<u64>,
}

/// Pictures going onto one board together (one paste, drop or pick): placed
/// in one edit once the last of them is stored, side by side in order.
pub(super) struct BoardBatch {
    pub(super) pane: PaneId,
    /// The board's node when the pictures were added; a pane that holds
    /// another by then gets none of them.
    pub(super) held: (StoreId, NodeId),
    pub(super) at: Option<(f32, f32)>,
    /// What came back so far, in order.
    pub(super) stored: Vec<(BlobUrl, u32, u32)>,
    pub(super) remaining: usize,
}

thread_local! {
    /// Pictures to store, in order: one at a time, so image nodes appear and
    /// pictures line up in the order the files came.
    pub(super) static IMAGE_QUEUE: RefCell<VecDeque<QueuedImage>> = const { RefCell::new(VecDeque::new()) };
    /// The picture being stored now: its request id, where it goes, its title.
    pub(super) static IN_FLIGHT: RefCell<Option<(u64, StoreId, NodeId, String, Option<u64>)>> = const { RefCell::new(None) };
    pub(super) static NEXT_REQUEST: Cell<u64> = const { Cell::new(REQUEST_BASE) };
    pub(super) static BATCHES: RefCell<HashMap<u64, BoardBatch>> = RefCell::new(HashMap::new());
    pub(super) static NEXT_BATCH: Cell<u64> = const { Cell::new(0) };
}

/// The title an image node takes: its file's name without the extension, or
/// "Picture" for a pasted bitmap.
pub(super) fn image_title(name: Option<&str>) -> String {
    let Some(name) = name.map(|n| n.rsplit(['/', '\\']).next().unwrap_or(n)) else { return "Picture".to_string() };
    let stem = match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    };
    if stem.is_empty() {
        "Picture".to_string()
    } else {
        stem.to_string()
    }
}

/// Add pictures, in order, where `dest` says. Each picture is fitted and
/// stored as text pictures are (`PutBlob`: scaled to fit, refused with a
/// sentence), then becomes a `picture` element at one unit per pixel: of a
/// new image node's board, or of the board in a pane.
pub(crate) fn add_pictures(store: AppStore, dest: Dest, pictures: Vec<(Option<String>, Vec<u8>)>) {
    match dest {
        Dest::Under(store_id, parent_id) => add_image_nodes(store, store_id, parent_id, pictures),
        Dest::Board(pane, at) => add_to_board(store, pane, at, pictures),
    }
}

/// Make an image node per picture under `parent_id`, in order: dropped
/// files, "New Canvas from Picture...", a paste on a tree row.
pub(crate) fn add_image_nodes(store: AppStore, store_id: StoreId, parent_id: NodeId, pictures: Vec<(Option<String>, Vec<u8>)>) {
    let access = store.node_access(store_id, parent_id);
    if !access.allows_write() {
        not_added(store, store.focused(), pictures.len(), access.refusal());
        return;
    }
    IMAGE_QUEUE.with(|q| {
        let mut q = q.borrow_mut();
        for (name, bytes) in pictures {
            q.push_back(QueuedImage { store_id, node_id: parent_id, title: image_title(name.as_deref()), bytes, batch: None });
        }
    });
    pump(store);
}

/// Put pictures on pane `pane`'s board (a paste, files dropped on it, the
/// toolbar's picture button): refused on a board this device may only read
/// and when every layer is locked, before anything is stored.
pub(crate) fn add_to_board(store: AppStore, pane: PaneId, at: Option<(f32, f32)>, pictures: Vec<(Option<String>, Vec<u8>)>) {
    if pictures.is_empty() {
        return;
    }
    let Some(held) = with_session(pane, |s| (s.store_id, s.node_id)) else {
        not_added(store, pane, pictures.len(), CANVAS_CLOSED);
        return;
    };
    // Into a paint layer (picked, or a paint tool in hand) a picture is
    // placed as pixels (docs/DRAWING_WAVE6_CONTRACT.md section 5).
    if let Some(layer) = paint_place::paints_into(store, pane) {
        paint_place::place_pictures(store, pane, at, layer, pictures);
        return;
    }
    let access = store.node_access(held.0, held.1);
    if !access.allows_write() {
        not_added(store, pane, pictures.len(), access.refusal());
        return;
    }
    if let Err(e) = tools::find_target_layer(store, pane) {
        not_added(store, pane, pictures.len(), &e.to_string());
        return;
    }
    let batch = NEXT_BATCH.with(|n| n.replace(n.get() + 1));
    BATCHES.with(|b| b.borrow_mut().insert(batch, BoardBatch { pane, held, at, stored: Vec::new(), remaining: pictures.len() }));
    IMAGE_QUEUE.with(|q| {
        let mut q = q.borrow_mut();
        for (name, bytes) in pictures {
            q.push_back(QueuedImage { store_id: held.0, node_id: held.1, title: image_title(name.as_deref()), bytes, batch: Some(batch) });
        }
    });
    pump(store);
}

pub(super) fn pump(store: AppStore) {
    if IN_FLIGHT.with(|f| f.borrow().is_some()) {
        return;
    }
    let Some(next) = IMAGE_QUEUE.with(|q| q.borrow_mut().pop_front()) else { return };
    let request_id = NEXT_REQUEST.with(|n| n.replace(n.get() + 1));
    IN_FLIGHT.with(|f| *f.borrow_mut() = Some((request_id, next.store_id, next.node_id, next.title, next.batch)));
    // The picture is stored as a write of the node it goes under (which is
    // what making a child there is), or of the board it goes on.
    crate::pictures::put(store, next.store_id, next.node_id, next.bytes, request_id);
}

/// The answer to an image node's or a board picture's `PutBlob`; answers
/// whether it was one.
pub(crate) fn stored(store: AppStore, request_id: u64, result: &Result<StoredBlob, String>) -> bool {
    // A flattened layer's picture (Flatten, a merge as pixels).
    if layers::raster_stored(store, request_id, result) {
        return true;
    }
    // A picture placed in a paint layer.
    if paint_place::placed_stored(store, request_id, result) {
        return true;
    }
    let Some((_, store_id, parent_id, title, batch)) = IN_FLIGHT.with(|f| f.borrow_mut().take_if(|(id, ..)| *id == request_id)) else {
        return false;
    };
    // Where a failure is said: the canvas's own pane for a picture going onto
    // one, the one the person is in for a canvas of its own.
    let pane = batch.and_then(|batch| BATCHES.with(|b| b.borrow().get(&batch).map(|b| b.pane))).unwrap_or_else(|| store.focused());
    let size = match result {
        Ok(blob) => match blob.size {
            Some((w, h)) if w > 0 && h > 0 => {
                if let Some(notice) = &blob.notice {
                    crate::events::show_notice(store, notice.clone());
                }
                Some((blob.url, w, h))
            }
            _ => {
                not_added(store, pane, 1, NOT_A_PICTURE);
                None
            }
        },
        Err(message) => {
            not_added(store, pane, 1, message);
            None
        }
    };
    match batch {
        None => {
            if let Some((url, w, h)) = size {
                match new_board(Some((&url, w, h))) {
                    Some(board) => make_image_node(store, store_id, parent_id, &title, board),
                    None => not_added(store, pane, 1, NOT_MADE),
                }
            }
        }
        Some(batch) => {
            let done = BATCHES.with(|b| {
                let mut b = b.borrow_mut();
                let entry = b.get_mut(&batch)?;
                entry.stored.extend(size);
                entry.remaining = entry.remaining.saturating_sub(1);
                if entry.remaining == 0 { b.remove(&batch) } else { None }
            });
            if let Some(done) = done {
                place_batch(store, done);
            }
        }
    }
    pump(store);
    true
}

/// Lay pictures out side by side, in order, `GAP` apart, centered on a
/// board point, each at one unit per pixel, all scaled down together until
/// they fit inside `view` (a board rectangle). Answers each picture's rectangle.
pub(super) fn lay_out(sizes: &[(u32, u32)], center: Point, view: Rect) -> Vec<Rect> {
    const GAP: f32 = 16.0;
    /// How much of the view placed pictures may take at most.
    const FILL: f32 = 0.9;
    let total_w = sizes.iter().map(|s| s.0 as f32).sum::<f32>() + GAP * sizes.len().saturating_sub(1) as f32;
    let max_h = sizes.iter().map(|s| s.1 as f32).fold(0.0, f32::max);
    let mut factor = 1.0_f32;
    if total_w > 0.0 && view.w > 0.0 {
        factor = factor.min(view.w * FILL / total_w);
    }
    if max_h > 0.0 && view.h > 0.0 {
        factor = factor.min(view.h * FILL / max_h);
    }
    let mut x = center.x - total_w * factor / 2.0;
    sizes
        .iter()
        .map(|&(w, h)| {
            let (w, h) = (w as f32 * factor, h as f32 * factor);
            let rect = Rect::new(x, center.y - h / 2.0, w, h);
            x += w + GAP * factor;
            rect
        })
        .collect()
}

/// A board batch is all stored: its pictures go on the board in one edit (one
/// undo step), in the layer new elements go to, and are selected.
pub(super) fn place_batch(store: AppStore, batch: BoardBatch) {
    if batch.stored.is_empty() {
        return;
    }
    let (pane, count) = (batch.pane, batch.stored.len());
    if with_session(pane, |s| (s.store_id, s.node_id)) != Some(batch.held) {
        not_added(store, pane, count, CANVAS_CLOSED);
        return;
    }
    let layer = match tools::find_target_layer(store, pane) {
        Ok(layer) => layer,
        Err(e) => {
            not_added(store, pane, count, &e.to_string());
            return;
        }
    };
    let Some((center, view)) = with_session(pane, |s| {
        let (w, h) = s.view.size();
        let center = match batch.at {
            Some((x, y)) => s.view.screen_to_board(x, y),
            None => s.view.center(),
        };
        let a = s.view.screen_to_board(0.0, 0.0);
        let b = s.view.screen_to_board(w as f32, h as f32);
        (center, Rect::new(a.x.min(b.x), a.y.min(b.y), (b.x - a.x).abs(), (b.y - a.y).abs()))
    }) else {
        return;
    };
    let sizes: Vec<(u32, u32)> = batch.stored.iter().map(|&(_, w, h)| (w, h)).collect();
    let rects = lay_out(&sizes, center, view);
    new_undo_step(pane);
    let placed = try_local_edit(store, pane, |t| {
        let mut ids = Vec::new();
        for ((url, w, h), rect) in batch.stored.iter().zip(rects) {
            let geom = PictureGeom { rect, src: url.to_string(), px_w: *w, px_h: *h, crop: None };
            ids.push(t.add_element(NewElement::new(Kind::Picture, Geom::Picture(geom)).in_layer(layer.clone()))?);
        }
        Ok(ids)
    });
    match placed {
        Ok(ids) => {
            // Placed pictures are moved and sized next, so the select tool.
            if untracked(|| store.focused_pane.get()) == pane {
                store.board_tool.set(Tool::Select);
            }
            tools::select(store, pane, ids);
            request_wanted_pictures();
        }
        Err(e) => not_added(store, pane, count, &e.to_string()),
    }
}

/// A row's "New Canvas from Picture..." (an image node of each picture picked), or the
/// tool rail's picture button (each picture onto the board).
pub(crate) fn pick_images(store: AppStore, dest: Dest) {
    #[cfg(feature = "native")]
    {
        // Driving the app over rinch's debug port cannot work a file dialog:
        // this names files to take instead (`:`-separated). Never set in
        // ordinary use.
        let paths: Vec<std::path::PathBuf> = match std::env::var("PIMBLE_DEBUG_IMAGES") {
            Ok(list) => std::env::split_paths(&list).collect(),
            Err(_) => rinch::dialogs::open_file()
                .set_title(if matches!(dest, Dest::Board(..)) { "Insert Pictures" } else { "New Canvas from Picture" })
                .add_filter("Pictures", &["png", "jpg", "jpeg", "gif", "webp"])
                .pick_files()
                .unwrap_or_default(),
        };
        add_image_files(store, dest, paths);
    }
    #[cfg(not(feature = "native"))]
    pick_in_browser(store, dest);
}
