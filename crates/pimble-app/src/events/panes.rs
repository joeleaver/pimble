//! What each pane shows for a node it holds: the first time a pane's
//! document arrives its session starts here (the one path a document is
//! opened through), and a pane is judged again when what decides it changed
//! elsewhere (a column's parent arrived or became a kanban, the plugins
//! changed).

use pimble_core::{NodeEntry, NodeId, StoreId};
use rinch::prelude::*;

use crate::editor::start_editing;
use crate::pane_view::opening::{self, Held};
use crate::panes::PaneId;
use crate::state::{parse_tree_value, AppStore};

/// Every pane opened on `node` (of `store_id`) shows it as what it is now.
/// A pane whose view of it has to start takes the node's document from
/// `content`, the backend's answer with it; without one (the pane is
/// judged again from the node's entry) the pane waits for the node, asked
/// for once however many panes wait (`pane_view::opening`), and the answer
/// starts the view. A pane already showing the node keeps its session.
pub(crate) fn open_in_panes(store: AppStore, store_id: StoreId, node: &NodeEntry, content: Option<&[u8]>) {
    let node_id = node.id;
    crate::metanodes::ask_for_parent(store, store_id, node);
    for pane in store.panes_showing(store_id, node_id) {
        if pane == store.focused() {
            store.node_title.set(store.display_label(store_id, node_id));
        }
        // The pane waited for this answer (or could not open the node).
        let was_waiting = content.is_some() && opening::arrived(store, pane, store_id, node_id);
        if open_in_pane(store, pane, store_id, node, content) {
            crate::pane_view::view_started(store, pane);
        } else if was_waiting && opening::held(store, pane, store_id, node_id) == Held::None {
            // It shows nothing of its own (a folder): the text the pane
            // kept while it waited goes.
            opening::hide_views(store, pane);
        }
    }
}

/// Pane `pane`, opened on `node`, shows it as what it is now: a view that is
/// not up yet starts (from `content`, or once the node is asked for and its
/// answer comes), one that stopped applying goes. Answers whether a view
/// started.
fn open_in_pane(store: AppStore, pane: PaneId, store_id: StoreId, node: &NodeEntry, content: Option<&[u8]>) -> bool {
    use pimble_core::node_types::{BOARD, DISCUSSION, DOCUMENT, SHEET, THEME};
    let node_id = node.id;
    let state = store.pane(pane);
    let holds = |edit: Option<crate::state::ActiveEdit>| edit.is_some_and(|e| e.store_id == store_id && e.node_id == node_id);
    // A metanode shows its outline (docs/METANODES_CONTRACT.md), and so
    // does a node a child viewer shows (a kanban's column,
    // docs/PLUGINS_CONTRACT.md ABI 7); one that stopped being either
    // shows as its type again, below.
    let already_metanode = holds(untracked(|| state.metanode.get()));
    if crate::metanodes::shows_as_metanode(store, store_id, node) {
        if already_metanode {
            return false;
        }
        opening::cancel(store, pane);
        crate::metanodes::start(store, pane, store_id, node_id);
        return true;
    }
    if already_metanode {
        crate::metanodes::stop(store, pane);
    }
    let already = match node.node_type.as_str() {
        DOCUMENT => holds(untracked(|| state.active_edit.get())),
        BOARD => holds(untracked(|| state.board.get())),
        SHEET => holds(untracked(|| state.sheet.get())),
        DISCUSSION => holds(untracked(|| state.discussion.get())),
        THEME => holds(untracked(|| state.theme.get())),
        _ => return false,
    };
    if already {
        return false;
    }
    if node.node_type == THEME {
        // A theme node opens in the theme editor (docs/THEMES_CONTRACT.md
        // section 9): a link to one, or a pane's theme at start.
        opening::cancel(store, pane);
        crate::app::start_theme_editor(store, pane, store_id, node_id);
        return true;
    }
    let Some(content) = content else {
        // Its document is asked for; the answer starts the view. A pane
        // waiting for it already has asked.
        if opening::waiting(store, pane) != Some((store_id, node_id)) {
            opening::wait_for(store, pane, store_id, node_id);
        }
        return false;
    };
    // Whatever else the pane held goes: a theme or a sheet (the starts below
    // let go of text, canvases and discussions themselves).
    crate::app::stop_theme_editor(store, pane);
    match node.node_type.as_str() {
        DISCUSSION => {
            // A discussion (docs/DISCUSSIONS_CONTRACT.md).
            opening::hide_views(store, pane);
            state.show_discussion.set(true);
            crate::discussions::start(store, pane, store_id, node_id, content);
        }
        SHEET => {
            // A sheet node (docs/SHEETS_CONTRACT.md section 1).
            opening::hide_views(store, pane);
            state.show_sheet.set(true);
            crate::sheets::start(store, pane, store_id, node_id, content);
        }
        BOARD => {
            // A board node (docs/IMAGE_MARKUP_CONTRACT.md): the pane shows
            // its board, its editor hidden.
            crate::sheets::stop(store, pane);
            opening::hide_views(store, pane);
            state.show_board.set(true);
            crate::boards::start(store, pane, store_id, node_id, content);
        }
        _ => {
            // The pane's document arrived: show it with the session.
            crate::sheets::stop(store, pane);
            opening::hide_views(store, pane);
            state.show_editor.set(true);
            start_editing(store, pane, store_id, node_id, content);
        }
    }
    true
}

/// The nodes the panes hold that the window has, once each.
fn held_in_panes(store: AppStore) -> Vec<(StoreId, NodeEntry)> {
    let mut held: Vec<(StoreId, NodeEntry)> = Vec::new();
    for pane in PaneId::ALL {
        let Some((store_id, Some(node_id))) = untracked(|| store.pane(pane).selected.get()).and_then(|v| parse_tree_value(&v)) else { continue };
        if held.iter().any(|(s, n)| *s == store_id && n.id == node_id) {
            continue;
        }
        if let Some(sig) = store.get_node_signal(store_id, node_id) {
            held.push((store_id, untracked(|| sig.get())));
        }
    }
    held
}

/// Node `parent` (of `store_id`) arrived or changed: each pane holding one of
/// its children is judged again, as a child viewer may show it now or no
/// longer.
pub(super) fn rejudge_children(store: AppStore, store_id: StoreId, parent: NodeId) {
    for (s, node) in held_in_panes(store) {
        if s == store_id && node.parent_id == Some(parent) {
            open_in_panes(store, s, &node, None);
        }
    }
}

/// The plugins changed: every pane is judged again, as a child viewer may
/// show its node now or no longer.
pub(crate) fn rejudge_panes(store: AppStore) {
    for (store_id, node) in held_in_panes(store) {
        open_in_panes(store, store_id, &node, None);
    }
}
