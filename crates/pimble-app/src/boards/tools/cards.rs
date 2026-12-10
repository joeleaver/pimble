//! Node cards: a tree row dropped on a board.

use super::*;

// ── Node cards ──────────────────────────────────────────────────────────────

/// A tree row dropped on a board becomes a node card where it was dropped
/// (contract section 4): a `pimble:` link to the row's node, which shows its
/// icon, color and title live.
pub(in crate::boards) fn drop_tree_row(store: AppStore, pane: PaneId) {
    let Some(ctx) = TREE_DRAG.with(Cell::get) else { return };
    let Some(value) = ctx.take() else { return };
    store.drop_hint.set(None);
    let Some((store_id, Some(node_id))) = crate::state::parse_tree_value(&value) else { return };
    let Some(layer) = target_layer(store, pane) else { return };
    let title = store
        .get_node_signal(store_id, node_id)
        .map(|sig| untracked(|| sig.with(|n| n.metadata.title.clone())))
        .unwrap_or_default();
    let link = pimble_core::PimbleUrl { store: store_id, node: node_id, anchor: None }.to_string();
    let Some(at) = with_session(pane, |s| s.view.screen_to_board(s.pointer.0, s.pointer.1)) else { return };
    let (w, h) = CARD_SIZE;
    let at = snap(store, pane, Point::new(at.x - w / 2.0, at.y - h / 2.0));
    let rect = Rect::new(at.x, at.y, w, h);
    new_undo_step(pane);
    let mut element = with_layer(NewElement::new(Kind::Card, Geom::Card { rect, link }), &layer);
    // The title when it was dropped: what shows where the node cannot be
    // read (the live title wins wherever it can).
    element.text = Some(title);
    if let Some(id) = local_edit(store, pane, |t| t.add_element(element)) {
        select(store, pane, vec![id]);
    }
}
