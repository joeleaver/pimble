//! Making board nodes (whiteboards and image nodes), and adding pictures:
//! a canvas node per picture under a node, or the pictures onto a board.

use super::*;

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
    if !store.node_access(store_id, parent_id).allows_write() {
        crate::events::show_notice(store, pimble_core::StoreAccess::READ_ONLY_REFUSAL.to_string());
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
    let Some(held) = with_session(pane, |s| (s.store_id, s.node_id)) else { return };
    // Into a paint layer (picked, or a paint tool in hand) a picture is
    // placed as pixels (docs/DRAWING_WAVE6_CONTRACT.md section 5).
    if let Some(layer) = paint_select::paints_into(store, pane) {
        paint_select::place_pictures(store, pane, at, layer, pictures);
        return;
    }
    if pictures.is_empty() || !writable_or_say(store, pane) || tools::target_layer(store, pane).is_none() {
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
    store.send(BackendCommand::PutBlob { store_id: next.store_id, node_id: next.node_id, bytes: next.bytes, request_id });
}

/// The answer to an image node's or a board picture's `PutBlob`; answers
/// whether it was one.
pub(crate) fn stored(store: AppStore, request_id: u64, result: &Result<StoredBlob, String>) -> bool {
    // A flattened layer's picture (Flatten, a merge as pixels).
    if layers::raster_stored(store, request_id, result) {
        return true;
    }
    // A picture placed in a paint layer.
    if paint_select::placed_stored(store, request_id, result) {
        return true;
    }
    let Some((_, store_id, parent_id, title, batch)) = IN_FLIGHT.with(|f| f.borrow_mut().take_if(|(id, ..)| *id == request_id)) else {
        return false;
    };
    let size = match result {
        Ok(blob) => match blob.size {
            Some((w, h)) if w > 0 && h > 0 => {
                if let Some(notice) = &blob.notice {
                    crate::events::show_notice(store, notice.clone());
                }
                Some((blob.url, w, h))
            }
            _ => {
                crate::events::show_notice(store, NOT_A_PICTURE.to_string());
                None
            }
        },
        Err(sentence) => {
            crate::events::show_notice(store, sentence.clone());
            None
        }
    };
    match batch {
        None => {
            if let Some((url, w, h)) = size {
                if let Some(board) = new_board(Some((&url, w, h))) {
                    create_board_node(store, store_id, parent_id, &title, true, board, None);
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
    let pane = batch.pane;
    if with_session(pane, |s| (s.store_id, s.node_id)) != Some(batch.held) {
        crate::events::show_notice(store, "The canvas was closed before its pictures were ready, so they were not added.".to_string());
        return;
    }
    let Some(layer) = tools::target_layer(store, pane) else { return };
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
    let ids = local_edit(store, pane, |t| {
        let mut ids = Vec::new();
        for ((url, w, h), rect) in batch.stored.iter().zip(rects) {
            let geom = PictureGeom { rect, src: url.to_string(), px_w: *w, px_h: *h, crop: None };
            ids.push(t.add_element(NewElement::new(Kind::Picture, Geom::Picture(geom)).in_layer(layer.clone()))?);
        }
        Ok(ids)
    });
    if let Some(ids) = ids {
        // Placed pictures are moved and sized next, so the select tool.
        if untracked(|| store.focused_pane.get()) == pane {
            store.board_tool.set(Tool::Select);
        }
        tools::select(store, pane, ids);
        request_wanted_pictures();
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
