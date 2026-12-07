//! Pictures in the editor's model: the selected item, finding and writing an
//! image atom's attributes, inserting canvases and embeds, and the boards
//! pasted pictures bring with them.

use super::*;

// ── Pictures in the editor's model ──────────────────────────────────────────

/// Every image in `doc`, with the position before it.
pub(super) fn images(doc: &EditorNode) -> Vec<(usize, Attrs)> {
    let mut out = Vec::new();
    doc.nodes_between(0, doc.content_size(), &mut |node, pos, _| {
        if node.type_name() == "image" {
            out.push((pos, node.attrs().clone()));
            return false;
        }
        true
    });
    out
}

/// What pane `pane`'s text selection is exactly, for the toolbar
/// (docs/TOOLBAR_CONTRACT.md "Which toolbar"): a canvas (a picture of the
/// store's, a canvas that began empty, an embedded canvas node), a sheet (a
/// table of the note's, an embedded sheet node), or text (everything else).
pub(crate) fn selected_item(store: AppStore, pane: PaneId) -> crate::toolbar::Item {
    let state = crate::editor::editor(pane).state();
    let (from, to) = (state.selection.from().0, state.selection.to().0);
    if to != from + 1 {
        return crate::toolbar::Item::Text;
    }
    item_at(store, pane, &state.doc, from)
}

/// The atom at `pos` in `doc` as [`selected_item`] answers it.
pub(super) fn item_at(store: AppStore, pane: PaneId, doc: &EditorNode, pos: usize) -> crate::toolbar::Item {
    use crate::toolbar::{Item, Picked};
    let mut found = None;
    doc.nodes_between(pos, pos + 1, &mut |node, at, _| {
        if at == pos && found.is_none() && matches!(node.type_name(), "image" | "embed") {
            found = Some((node.type_name().to_string(), node.attrs().clone()));
        }
        found.is_none()
    });
    let Some((kind, attrs)) = found else { return Item::Text };
    if kind == "embed" {
        if let Some(table) = attrs.get_str(crate::sheets::in_text::SHEET_ATTR).filter(|t| !t.is_empty()) {
            return Item::Sheet(Some(table.to_string()));
        }
        return match crate::sheets::in_text::embedded_sheet(&attrs) {
            Some((node, only)) => {
                let first = || {
                    let tables = untracked(|| store.pane(pane).sheet_ui.tables.get());
                    tables.into_iter().find(|t| t.node == node).map(|t| t.id)
                };
                Item::Sheet(only.or_else(first))
            }
            None => Item::Text,
        };
    }
    let Some(src) = attrs.get_str("src").map(str::to_string) else { return Item::Text };
    let board = attrs.get_str(BOARD_ATTR).filter(|b| !b.is_empty()).map(str::to_string);
    let embed = BoardUrl::parse(&src);
    let canvas = embed.is_some() || BlobUrl::parse(&src).is_some() || (src == IN_TEXT_SRC && board.is_some());
    if !canvas {
        return Item::Text;
    }
    Item::Canvas(Picked { pane, pos, src, board, embed })
}

/// The canvas node an embed shows read whole, while this window holds it.
pub(crate) fn embed_raw(url: &BoardUrl) -> Option<pimble_board::RawBoard> {
    EMBEDS.with(|embeds| match &embeds.borrow().get(&(url.store, url.node))?.state {
        EmbedState::Live { doc: Some(doc), .. } => Board::of_node(doc).read(),
        _ => None,
    })
}

/// A canvas of `node`'s text read whole, as this window holds it.
pub(crate) fn raw_board(store_id: StoreId, node_id: NodeId, board: &str) -> Option<pimble_board::RawBoard> {
    HOSTS.with(|hosts| {
        let hosts = hosts.borrow();
        let host = hosts.get(&(store_id, node_id))?;
        Board::in_text(&host.doc, board).read()
    })
}

/// "Mark Up..." on the picture at `pos` (`src`, its board) in pane `pane`'s
/// text, as a double-click does: the board view over the text.
pub(crate) fn mark_up_at(store: AppStore, pane: PaneId, pos: usize, src: &str, board: Option<String>) {
    if let Some(url) = BoardUrl::parse(src) {
        open_embed(store, pane, &url, false);
        return;
    }
    let Some(active) = untracked(|| store.pane(pane).active_edit.get()) else { return };
    store.pane(pane).picture.set(None);
    crate::boards::start_markup(store, pane, active.store_id, active.node_id, src, pos, board);
}

/// The image in `doc` that is the picture `src` (with board `board`, or none)
/// nearest to `hint`: a picture is found again by what it is, wherever typing
/// has moved it.
pub(super) fn find_image(doc: &EditorNode, src: &str, board: Option<&str>, hint: usize) -> Option<usize> {
    images(doc)
        .into_iter()
        .filter(|(_, attrs)| attrs.get_str("src") == Some(src) && attrs.get_str(BOARD_ATTR).filter(|b| !b.is_empty()) == board)
        .min_by_key(|(pos, _)| pos.abs_diff(hint))
        .map(|(pos, _)| pos)
}

/// Write `board` on the picture `src` in pane `pane`'s text: the atom's
/// attribute, through the editor, so it is one more edit of the text.
pub(crate) fn write_board_attr(pane: PaneId, src: &str, hint: usize, board: &str) -> bool {
    let (src, board) = (src.to_string(), board.to_string());
    crate::editor::editor(pane).update(move |state| {
        let pos = find_image(&state.doc, &src, None, hint)?;
        let mut tr = state.tr();
        tr.step(Box::new(SetNodeAttrStep::new(pos, BOARD_ATTR, AttrValue::from(board.as_str())))).ok()?;
        Some(tr)
    })
}

/// Set the width the picture `src` (with markup board `board`) shows at in
/// pane `pane`'s text: the atom's `width`, through the editor, so it is one
/// more co-edited edit of the text and every device shows the same size.
pub(super) fn write_width(pane: PaneId, src: &str, board: Option<&str>, hint: usize, width: i64) -> bool {
    let (src, board) = (src.to_string(), board.map(str::to_string));
    crate::editor::editor(pane).update(move |state| {
        let pos = find_image(&state.doc, &src, board.as_deref(), hint)?;
        let mut tr = state.tr();
        tr.step(Box::new(SetNodeAttrStep::new(pos, "width", AttrValue::Int(width)))).ok()?;
        Some(tr)
    })
}

/// The narrowest a picture can be made by dragging a grip.
pub(super) const MIN_PICTURE_PX: f32 = 32.0;

/// An image atom showing board node `url`, titled `title`.
pub(crate) fn embed_node(schema: &rinch_editor_core::Schema, url: &BoardUrl, title: &str) -> Option<EditorNode> {
    let attrs = Attrs::new().with("src", AttrValue::from(url.to_string())).with("alt", AttrValue::from(title));
    schema.create_node("image", attrs, Fragment::empty()).ok()
}

/// Put board node `url` into pane `pane`'s text over `at` (a range; the
/// caret when `None`), as a picture.
pub(crate) fn insert_embed(store: AppStore, pane: PaneId, url: BoardUrl, at: Option<(usize, usize)>) -> bool {
    let Some(active) = untracked(|| store.pane(pane).active_edit.get()) else {
        crate::events::show_notice(store, NO_NOTE.to_string());
        return false;
    };
    if !store.node_access(active.store_id, active.node_id).allows_write() {
        crate::events::show_notice(store, pimble_core::StoreAccess::READ_ONLY_REFUSAL.to_string());
        return false;
    }
    let title = board_title(store, url.store, url.node);
    crate::editor::editor(pane).update(move |state| {
        let node = embed_node(state.schema(), &url, &title)?;
        let mut tr = state.tr();
        if let Some((from, to)) = at {
            tr.set_selection(rinch_editor_core::Selection::text(rinch_editor_core::Pos(from), rinch_editor_core::Pos(to)));
        }
        tr.replace_selection_with(node).ok()?;
        Some(tr)
    })
}

/// A board node's title as this window knows it.
pub(super) fn board_title(store: AppStore, store_id: StoreId, node_id: NodeId) -> String {
    store
        .get_node_signal(store_id, node_id)
        .map(|sig| untracked(|| sig.with(|n| n.metadata.title.clone())))
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| "Canvas".to_string())
}

/// Whether node `node_id` is a board node, as this window knows it.
pub(crate) fn is_board_node(store: AppStore, store_id: StoreId, node_id: NodeId) -> bool {
    store
        .get_node_signal(store_id, node_id)
        .is_some_and(|sig| untracked(|| sig.with(|n| n.node_type == pimble_core::node_types::BOARD)))
}

/// A tree row dropped on pane `pane`'s text: a board node goes in as an
/// embed, at the caret. Anything else is not this drop's business.
pub(crate) fn drop_tree_row(store: AppStore, pane: PaneId, value: &str) -> bool {
    let Some((store_id, Some(node_id))) = crate::state::parse_tree_value(value) else { return false };
    if !is_board_node(store, store_id, node_id) {
        return false;
    }
    insert_embed(store, pane, BoardUrl::new(store_id, node_id), None)
}

/// Insert > "Canvas": an empty canvas at the caret (docs/CANVAS_CONTRACT.md,
/// decision 4). An existing canvas node goes into text by dragging its row
/// onto the text, or by pasting its link.
pub fn insert_board(store: AppStore) {
    let pane = store.focused();
    let Some(active) = untracked(|| store.pane(pane).active_edit.get()) else {
        crate::events::show_notice(store, NO_NOTE.to_string());
        return;
    };
    if !store.node_access(active.store_id, active.node_id).allows_write() {
        crate::events::show_notice(store, pimble_core::StoreAccess::READ_ONLY_REFUSAL.to_string());
        return;
    }
    if !insert_canvas(store, pane, active.store_id, active.node_id, None, "", None) {
        crate::events::show_notice(store, "A canvas cannot go where the caret is.".to_string());
    }
    crate::editor::editor(pane).focus();
}

/// Put a new canvas into pane `pane`'s text, the note `(store_id, node_id)`:
/// empty, or starting from `picture` (its URL and pixel size) with `alt`. It
/// goes over `at` (the caret when `None`), and the person's own selection is
/// kept where it is in the text.
///
/// Two updates, the canvas first (docs/CANVAS_CONTRACT.md, decision 6): the
/// canvas in the note's `data`, then the atom naming it as one edit of the
/// text, so a peer never sees a picture naming a canvas it has not got.
/// `false` when the text took nothing; the canvas then stays in `data`
/// unreferenced, as a deleted picture's does.
pub(crate) fn insert_canvas(
    store: AppStore,
    pane: PaneId,
    store_id: StoreId,
    node_id: NodeId,
    picture: Option<(&BlobUrl, u32, u32)>,
    alt: &str,
    at: Option<rinch_editor_core::Selection>,
) -> bool {
    let board_id = pimble_board::doc::new_id();
    let author = crate::shares::author_in(store, store_id, node_id);
    let update = HOSTS.with(|hosts| {
        let hosts = hosts.borrow();
        let host = hosts.get(&(store_id, node_id))?;
        crate::boards::build_board(&Board::in_text(&host.doc, &board_id), author.as_ref(), picture)
    });
    let Some(update) = update else { return false };
    crate::boards::send_node_update(store, store_id, node_id, update);
    let src = picture.map(|(url, _, _)| url.to_string()).unwrap_or_else(|| IN_TEXT_SRC.to_string());
    let alt = alt.to_string();
    crate::editor::editor(pane).update(move |state| {
        let attrs = Attrs::new()
            .with("src", AttrValue::from(src.as_str()))
            .with("alt", AttrValue::from(alt.as_str()))
            .with(BOARD_ATTR, AttrValue::from(board_id.as_str()));
        let node = state.schema().create_node("image", attrs, Fragment::empty()).ok()?;
        let mut tr = state.tr();
        let moved = at.as_ref().is_some_and(|at| *at != state.selection);
        if let Some(at) = at.clone() {
            tr.set_selection(at);
        }
        tr.replace_selection_with(node).ok()?;
        if moved {
            let live = state.selection.map(tr.doc(), tr.mapping());
            tr.set_selection(live);
        }
        Some(tr)
    })
}

// ── Pasting pictures ─────────────────────────────────────────────────────────

/// What a pasted picture's canvas is made from.
pub(super) enum PastedCanvas {
    /// A copy of the canvas (by its old id) the picture named.
    Copy(String),
    /// A new canvas from the picture alone (its URL and pixel size): a
    /// picture copied from text written before every picture was a canvas.
    Fresh(BlobUrl, u32, u32),
    /// A new empty canvas: one that began empty, from a canvas this window
    /// does not hold.
    Empty,
}

/// The pasted pictures' canvases (docs/IMAGE_MARKUP_CONTRACT.md section 2, "Copy
/// and paste", and docs/CANVAS_CONTRACT.md section 3): every image in `slice`
/// with a `data-board` gets a fresh id, and the canvas it names is copied under
/// that id into pane `pane`'s note a turn later; a store's picture with none
/// gets a new canvas of its own. A canvas this window does not hold (copied in
/// another window) cannot come along, nor can a picture whose bytes it has
/// not got be measured: the picture is pasted as it came in, and becomes a
/// canvas at its first mark. Answers the slice to paste, or `None` when no
/// pasted picture changed.
pub(crate) fn rebind_pasted_boards(schema: &rinch_editor_core::Schema, slice: &rinch_editor_core::Slice, pane: PaneId) -> Option<rinch_editor_core::Slice> {
    fn canvas_for(attrs: &Attrs) -> Option<PastedCanvas> {
        if let Some(old) = attrs.get_str(BOARD_ATTR).filter(|b| !b.is_empty() && find_board(b).is_some()) {
            return Some(PastedCanvas::Copy(old.to_string()));
        }
        let src = attrs.get_str("src")?;
        if src == IN_TEXT_SRC {
            return Some(PastedCanvas::Empty);
        }
        let blob = BlobUrl::parse(src)?;
        let picture = crate::pictures::held_bytes(&blob).and_then(|bytes| Picture::decode(&bytes).ok())?;
        Some(PastedCanvas::Fresh(blob, picture.width(), picture.height()))
    }
    fn concerns(node: &EditorNode) -> bool {
        node.type_name() == "image" && (node.attrs().get_str(BOARD_ATTR).is_some_and(|b| !b.is_empty()) || node.attrs().get_str("src").is_some_and(is_canvas_src))
    }
    fn walk(node: &EditorNode, schema: &rinch_editor_core::Schema, jobs: &mut Vec<(PastedCanvas, String)>) -> EditorNode {
        if node.type_name() == "image" {
            if !concerns(node) {
                return node.clone();
            }
            let mut attrs = node.attrs().without(BOARD_ATTR);
            if let Some(canvas) = canvas_for(node.attrs()) {
                let fresh = pimble_board::doc::new_id();
                jobs.push((canvas, fresh.clone()));
                attrs = attrs.with(BOARD_ATTR, AttrValue::from(fresh.as_str()));
            }
            return schema
                .create_node("image", attrs, Fragment::empty())
                .map(|n| n.with_marks(node.marks().to_vec()))
                .unwrap_or_else(|_| node.clone());
        }
        if node.is_text() || node.child_count() == 0 {
            return node.clone();
        }
        let children: Vec<EditorNode> = node.content().iter().map(|child| walk(child, schema, jobs)).collect();
        node.copy_with_content(Fragment::from_children(children))
    }
    let mut any = false;
    slice.content.iter().for_each(|n| {
        n.nodes_between(0, n.content_size(), &mut |c, _, _| {
            any |= concerns(c);
            true
        });
        any |= concerns(n);
    });
    if !any {
        return None;
    }
    let mut jobs = Vec::new();
    let top: Vec<EditorNode> = slice.content.iter().map(|n| walk(n, schema, &mut jobs)).collect();
    if !jobs.is_empty() {
        // The paste is mid-dispatch: the canvases are made a turn later
        // (they touch nothing of the editor; under `cargo test` no timer
        // runs, so at once). The text's update follows the paste, so a peer
        // can see a picture a moment before its canvas, which is drawn as the
        // plain picture meanwhile.
        #[cfg(not(test))]
        crate::links::later(move |store| copy_boards(store, pane, jobs));
        #[cfg(test)]
        if let Some(store) = crate::links::with_app_store(|store| store) {
            copy_boards(store, pane, jobs);
        }
    }
    Some(rinch_editor_core::Slice::new(Fragment::from_children(top), slice.open_start, slice.open_end))
}

/// Make each pasted picture's canvas in pane `pane`'s note under its new id.
pub(super) fn copy_boards(store: AppStore, pane: PaneId, jobs: Vec<(PastedCanvas, String)>) {
    let Some(active) = untracked(|| store.pane(pane).active_edit.get()) else { return };
    let author = crate::shares::author_in(store, active.store_id, active.node_id);
    for (canvas, new) in jobs {
        let raw = match &canvas {
            PastedCanvas::Copy(old) => match find_board(old) {
                Some((_, raw)) => Some(raw),
                None => continue,
            },
            PastedCanvas::Fresh(..) | PastedCanvas::Empty => None,
        };
        let Some(update) = HOSTS.with(|hosts| {
            let hosts = hosts.borrow();
            let host = hosts.get(&(active.store_id, active.node_id))?;
            let board = Board::in_text(&host.doc, &new);
            match (&canvas, raw) {
                (_, Some(raw)) => {
                    let now = crate::boards::now_stamp();
                    board.edit(Stamp::new(author.as_ref(), &now), |t| t.copy_from(&raw)).update
                }
                (PastedCanvas::Fresh(blob, w, h), None) => crate::boards::build_board(&board, author.as_ref(), Some((blob, *w, *h))),
                (PastedCanvas::Empty, None) => crate::boards::build_board(&board, author.as_ref(), None),
                (PastedCanvas::Copy(_), None) => None,
            }
        }) else {
            continue;
        };
        crate::boards::send_node_update(store, active.store_id, active.node_id, update);
    }
}
