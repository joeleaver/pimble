//! The collaboration plumbing: showing a board in a pane and letting it go,
//! reconciling with the server, remote updates, sending local ones, and
//! marking up a picture in text.

use super::*;

/// Start showing board node `node_id` in pane `pane`: hold its document,
/// subscribe to it (once per node), and reconcile with the server's copy.
/// `content` is the node's document as the cache has it; another pane of
/// this window holding the node is the fresher copy and is joined instead.
pub(crate) fn start(store: AppStore, pane: PaneId, store_id: StoreId, node_id: NodeId, content: &[u8]) {
    // Whatever the pane held goes first: its editor's session, or a board.
    crate::editor::stop_editing(store, pane);
    APP.with(|app| app.set(Some(store)));
    let first = !store.is_editing(store_id, node_id);
    let sibling = store
        .panes_boarding(store_id, node_id)
        .into_iter()
        .find_map(|other| with_session(other, |s| s.doc.save()));
    let bytes = sibling.as_deref().unwrap_or(content);
    let doc = match NodeDoc::load(bytes) {
        Ok(doc) => doc,
        Err(e) => {
            tracing::warn!("board {node_id} could not be read ({e}); showing it empty until the server's copy arrives");
            NodeDoc::new()
        }
    };
    let board = Board::of_node(&doc).with_origin(format!("pimble-board-pane-{}", pane.index()));
    // Its pins are the discussions on it (docs/DISCUSSIONS_CONTRACT.md section 6).
    store.send(BackendCommand::ListAttachments { store_id, node_id });
    let dark = untracked(|| store.dark_mode.get());
    let ui = store.pane(pane).board_ui;
    let mut view = BoardView::new(1, 1, background(dark));
    view.set_paint_cache(paint::shared_cache());
    if untracked(|| store.board_style.grid.get()) {
        view.set_grid(Some(GRID));
    }
    let mut session = Session {
        store_id,
        node_id,
        doc,
        board,
        watch: None,
        undo: None,
        view,
        fitted: false,
        presented_scale: 0.0,
        restore: crate::views::camera(store_id, node_id),
        gesture: Gesture::Idle,
        selected: Vec::new(),
        space: false,
        shift: false,
        settle_generation: 0,
        last_press: (0.0, 0.0, 0.0),
        pointer: (0.0, 0.0),
        over: false,
        driver: None,
        touches: Vec::new(),
        pressure: 0.5,
        text: None,
        options: ViewOptions { color_by_author: untracked(|| ui.by_author.get()), dark, ..ViewOptions::default() },
        nav_generation: 0,
        tool_chosen: false,
        markup: None,
        alt: false,
        pen: None,
        points: None,
        clock: Arc::default(),
        outbox: Vec::new(),
        outbox_at: 0.0,
        version: 0,
        paint_pressure: 1.0,
        paint_sel: None,
        ants: 0.0,
        symbol_camera: None,
        calibration: None,
        typed: None,
        last_drawn: None,
    };
    session.sync_view();
    SESSIONS.with(|sessions| sessions.borrow_mut()[pane.index()] = Some(session));
    let state = store.pane(pane);
    state.board.set(Some(ActiveEdit { store_id, node_id }));
    ui.layer.set(None);
    let _ = first;
    request_reconcile(store, pane);
    after_change(store, pane);
    crate::pictures::retry_missing();
}

/// Stop showing pane `pane`'s board, if it shows one: the node cache gets the
/// document as this pane last had it.
pub(crate) fn stop(store: AppStore, pane: PaneId) {
    tools::end_text(store, pane);
    // A picture not placed yet goes; a paint selection's pixels stay where
    // they were put.
    let _ = paint_select::drop_placing(store, pane);
    paint_select::commit(store, pane);
    remember_camera(pane, scale_of(pane));
    // A paint stroke under way ends here, and what it held goes out.
    let painting = with_session(pane, |s| match std::mem::replace(&mut s.gesture, Gesture::Idle) {
        Gesture::Paint(stroke) => Some(stroke),
        other => {
            s.gesture = other;
            None
        }
    })
    .flatten();
    if let Some(stroke) = painting {
        let last = stroke.last;
        paint::released(store, pane, stroke, last);
    }
    paint::flush(store, pane, true);
    paint::forget_thumbs(store, pane);
    let Some(session) = SESSIONS.with(|sessions| sessions.borrow_mut()[pane.index()].take()) else { return };
    let state = store.pane(pane);
    if session.markup.is_some() {
        // The note's own editor holds the note: the board view over it goes,
        // and the text shows again. The pane's copy (which may hold a board
        // made for a mark that never came) is dropped.
        state.markup.set(false);
        state.show_board.set(false);
    } else if let Some(sig) = store.get_node_signal(session.store_id, session.node_id) {
        let bytes = session.doc.save();
        sig.update(|node| node.content = bytes);
    }
    state.board.set(None);
    state.board_marks.set((0, true));
    let ui = state.board_ui;
    ui.outlines.set(Vec::new());
    ui.handles.set(None);
    ui.selected.set(0);
    ui.marquee.set(None);
    ui.tip.set(None);
    ui.layers.set(Vec::new());
    ui.frames.set(Vec::new());
    ui.others.set_if_changed(Default::default());
}

/// Ask the server for what it has beyond pane `pane`'s copy of its board.
pub(crate) fn request_reconcile(store: AppStore, pane: PaneId) {
    if let Some((store_id, node_id, state_vector)) = with_session(pane, |s| (s.store_id, s.node_id, s.doc.state_vector())) {
        crate::doc_session::ask(store, store_id, node_id, state_vector);
    }
}

/// Every board pane holding the node asks again (the connection came back).
pub(crate) fn request_reconcile_all(store: AppStore, store_id: StoreId, node_id: NodeId) {
    for pane in store.panes_boarding(store_id, node_id) {
        request_reconcile(store, pane);
    }
}

/// The server's answer to a reconcile: merge it into every board pane
/// holding the node, then send back what the server lacks.
pub(crate) fn apply_reconcile(store: AppStore, store_id: StoreId, node_id: NodeId, diff: &[u8], server_state_vector: &[u8]) {
    let writable = crate::doc_session::writable(store, store_id, node_id);
    for pane in store.panes_boarding(store_id, node_id) {
        let ours = with_session(pane, |s| {
            if !diff.is_empty() {
                if let Err(e) = s.doc.apply_update(diff) {
                    tracing::warn!("a board's reconcile did not apply: {e}");
                }
                s.sync_view();
            }
            if writable {
                s.doc.diff_if_peer_lacks_it(server_state_vector, diff).ok().flatten()
            } else {
                None
            }
        })
        .flatten();
        crate::doc_session::send_back(store, store_id, node_id, ours);
        after_change(store, pane);
    }
}

/// A peer's update of a node: applied to the board of every pane holding it.
pub(crate) fn apply_remote(store: AppStore, store_id: StoreId, node_id: NodeId, bytes: &[u8]) {
    for pane in store.panes_boarding(store_id, node_id) {
        apply_to(store, pane, store_id, node_id, bytes);
    }
}

pub(super) fn apply_to(store: AppStore, pane: PaneId, store_id: StoreId, node_id: NodeId, bytes: &[u8]) {
    let applied = with_session(pane, |s| {
        if (s.store_id, s.node_id) != (store_id, node_id) {
            return false;
        }
        if let Err(e) = s.doc.apply_update(bytes) {
            tracing::warn!("a board update did not apply: {e}");
        }
        s.sync_view();
        true
    });
    if applied == Some(true) {
        tools::text_changed_elsewhere(store, pane);
        after_change(store, pane);
    }
}

/// Send an update this pane made: to the server through `applyEdit`, and to
/// every other pane of this window holding the board, a turn later (the
/// server relays to other clients, not back to this one).
pub(super) fn send_update(store: AppStore, from: PaneId, store_id: StoreId, node_id: NodeId, bytes: Vec<u8>) {
    crate::doc_session::send(store, store_id, node_id, bytes.clone());
    // A board shown in text (a picture's markup, an embed) follows.
    crate::text_boards::local_update(store_id, node_id, &bytes);
    let others: Vec<PaneId> = store.panes_boarding(store_id, node_id).into_iter().filter(|p| *p != from).collect();
    if others.is_empty() {
        return;
    }
    let deliver = move || {
        for other in others {
            apply_to(store, other, store_id, node_id, &bytes);
        }
    };
    #[cfg(test)]
    deliver();
    #[cfg(not(test))]
    let _ = set_timeout(0, deliver);
}

/// Send an update of node `node_id` made outside any pane's board view (the
/// markup toggle over a picture in text or an embed, a board copied in with a
/// paste): to the server, to every board pane holding the node, and to what
/// shows it in text.
pub(crate) fn send_node_update(store: AppStore, store_id: StoreId, node_id: NodeId, bytes: Vec<u8>) {
    crate::doc_session::send(store, store_id, node_id, bytes.clone());
    crate::text_boards::local_update(store_id, node_id, &bytes);
    for pane in store.panes_boarding(store_id, node_id) {
        apply_to(store, pane, store_id, node_id, &bytes);
    }
}

/// The first mark on a picture in text: the board made when the view
/// opened goes out first, then the atom's `board` is written, so the text
/// names a board that exists.
pub(super) fn first_mark(store: AppStore, pane: PaneId, held: (StoreId, NodeId)) {
    let Some((pending, attr)) = with_session(pane, |s| {
        let markup = s.markup.as_mut()?;
        let pending = markup.pending.take();
        let attr = std::mem::take(&mut markup.attr_needed).then(|| (markup.src.clone(), markup.pos, markup.board_id.clone()));
        Some((pending, attr))
    })
    .flatten() else {
        return;
    };
    if let Some(bytes) = pending {
        send_update(store, pane, held.0, held.1, bytes);
    }
    if let Some((src, pos, board)) = attr {
        if !crate::text_boards::write_board_attr(pane, &src, pos, &board) {
            tracing::warn!("the picture {src} was not in the text any more; its board {board} stays in the note's data");
        }
    }
}

/// "Mark Up..." on a picture in pane `pane`'s text (contract section 2):
/// the board view over the pane, on the picture's board in the note's
/// `data["board:<id>"]`. A picture with no board yet (one put in before every
/// picture was a canvas, docs/CANVAS_CONTRACT.md) gets one in this pane's copy
/// of the note, shown at once and written with the first mark. An empty canvas
/// in text (`src` [`crate::text_boards::IN_TEXT_SRC`]) always has its board.
pub(crate) fn start_markup(store: AppStore, pane: PaneId, store_id: StoreId, node_id: NodeId, src: &str, pos: usize, board: Option<String>) {
    let blob = BlobUrl::parse(src);
    if blob.is_none() && (src != crate::text_boards::IN_TEXT_SRC || board.is_none()) {
        return;
    }
    if !store.node_access(store_id, node_id).allows_write() {
        crate::events::show_notice(store, pimble_core::StoreAccess::READ_ONLY_REFUSAL.to_string());
        return;
    }
    stop(store, pane);
    APP.with(|app| app.set(Some(store)));
    let bytes = crate::text_boards::host_bytes(store_id, node_id)
        .or_else(|| crate::editor::editor(pane).collab_snapshot())
        .unwrap_or_default();
    let doc = NodeDoc::load(&bytes).unwrap_or_else(|_| NodeDoc::new());
    let attr_needed = board.is_none();
    let board_id = board.unwrap_or_else(pimble_board::doc::new_id);
    let board = Board::in_text(&doc, &board_id).with_origin(format!("pimble-board-pane-{}", pane.index()));
    if blob.is_none() && !board.exists() {
        crate::events::show_notice(store, "This canvas has not arrived yet.".to_string());
        return;
    }
    let pending = match &blob {
        Some(blob) if !board.exists() => {
            let size = crate::pictures::held_bytes(blob)
                .and_then(|bytes| Picture::decode(&bytes).ok())
                .map(|p| (p.width(), p.height()))
                .unwrap_or((640, 480));
            build_board(&Board::in_text(&doc, &board_id), author().as_ref(), Some((blob, size.0, size.1)))
        }
        _ => None,
    };
    let dark = untracked(|| store.dark_mode.get());
    let ui = store.pane(pane).board_ui;
    let mut view = BoardView::new(1, 1, background(dark));
    view.set_paint_cache(paint::shared_cache());
    if untracked(|| store.board_style.grid.get()) {
        view.set_grid(Some(GRID));
    }
    let mut session = Session {
        store_id,
        node_id,
        doc,
        board,
        watch: None,
        undo: None,
        view,
        fitted: false,
        presented_scale: 0.0,
        restore: None,
        gesture: Gesture::Idle,
        selected: Vec::new(),
        space: false,
        shift: false,
        settle_generation: 0,
        last_press: (0.0, 0.0, 0.0),
        pointer: (0.0, 0.0),
        over: false,
        driver: None,
        touches: Vec::new(),
        pressure: 0.5,
        text: None,
        options: ViewOptions { color_by_author: untracked(|| ui.by_author.get()), dark, ..ViewOptions::default() },
        nav_generation: 0,
        tool_chosen: false,
        markup: Some(Markup { src: src.to_string(), pos, board_id, pending, attr_needed }),
        alt: false,
        pen: None,
        points: None,
        clock: Arc::default(),
        outbox: Vec::new(),
        outbox_at: 0.0,
        version: 0,
        paint_pressure: 1.0,
        paint_sel: None,
        ants: 0.0,
        symbol_camera: None,
        calibration: None,
        typed: None,
        last_drawn: None,
    };
    // The watch and the undo manager start after the board was made here,
    // so undo never takes back the board itself.
    session.sync_view();
    SESSIONS.with(|sessions| sessions.borrow_mut()[pane.index()] = Some(session));
    let state = store.pane(pane);
    state.board.set(Some(ActiveEdit { store_id, node_id }));
    state.markup.set(true);
    state.show_board.set(true);
    ui.layer.set(None);
    after_change(store, pane);
    crate::pictures::retry_missing();
    // The keyboard goes to the board (its tools' letters, Escape).
    crate::editor::editor(pane).blur();
}

/// A mark on pane `pane`'s board, as a tool would make one (tests).
#[cfg(test)]
pub(crate) fn mark_for_test(store: AppStore, pane: PaneId) {
    local_edit(store, pane, |t| t.add_element(NewElement::new(Kind::Rect, Geom::Rect(Rect::new(10.0, 10.0, 20.0, 20.0)))));
}

/// A highlighter stroke from board point `from` to `to` on pane `pane`'s
/// board, by mouse events (tests).
#[cfg(test)]
pub(crate) fn highlight_for_test(store: AppStore, pane: PaneId, from: Point, to: Point) {
    use rinch::render_surface::SurfacePointer;
    store.board_tool.set(Tool::Highlighter);
    let screen = |p: Point| with_session(pane, |s| s.view.board_to_screen(p)).unwrap_or_default();
    let (a, b) = (screen(from), screen(to));
    tools::pointer_down(store, pane, a.0, a.1, SurfaceMouseButton::Left, SurfacePointer::mouse(true));
    for i in 1..=4 {
        let k = i as f32 / 4.0;
        tools::pointer_move(store, pane, a.0 + (b.0 - a.0) * k, a.1 + (b.1 - a.1) * k, SurfacePointer::mouse(true));
    }
    tools::pointer_up(store, pane, b.0, b.1, SurfaceMouseButton::Left, SurfacePointer::mouse(false));
}

/// "Done" on the board view over pane `pane`'s text: back to the text.
pub(crate) fn end_markup(store: AppStore, pane: PaneId) {
    if with_session(pane, |s| s.markup.is_some()) != Some(true) {
        return;
    }
    stop(store, pane);
    crate::toolbar::bump_toolbar(pane);
    crate::editor::editor(pane).focus();
}
