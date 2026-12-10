//! Opening a node in a pane, and stepping through a pane's history.

use pimble_core::{NodeEntry, StoreId};
use rinch::prelude::*;

use crate::protocol::BackendCommand;
use crate::editor::stop_editing;
use crate::panes::PaneId;
use crate::state::{parse_tree_value, AppStore};

/// Select and open a node or store root identified by a tree value
/// (`"store_{uuid}"` / `"node_{store_uuid}_{node_uuid}"`) — the single
/// implementation behind both a tree click and a search-result click, per
/// CLAUDE.md's "one way to write node content": there is one way to open one.
///
/// It opens in the focused pane (docs/SPLIT_VIEW_CONTRACT.md "What the
/// person sees"); [`open_node_in`] names another.
pub(crate) fn open_node(store: AppStore, tree_state: UseTreeReturn, value: String) {
    open_node_in(store, tree_state, store.focused(), value);
}

/// Open a tree value in pane `pane`. The tree's selected row follows when
/// the pane has the focus, and the pane's history ([`crate::nav`]) records it.
pub(crate) fn open_node_in(store: AppStore, tree_state: UseTreeReturn, pane: PaneId, value: String) {
    // A grouping row ("Themes") is no node: there is nothing to
    // open, and a cursor resting on it leaves the pane as it is.
    if crate::state::is_internal_group(&value) {
        return;
    }
    store.pane(pane).history.update(|h| h.visit(&value));
    show_in_pane(store, tree_state, pane, value);
}

/// The explorer's back (or forward) arrow: the focused pane steps through
/// what it has shown, skipping anything in a store that is no longer open.
pub(super) fn step_history(store: AppStore, tree_state: UseTreeReturn, back: bool) {
    let pane = store.focused();
    let history = store.pane(pane).history;
    loop {
        let mut to = None;
        history.update(|h| to = if back { h.back() } else { h.forward() });
        let Some(value) = to else { return };
        let opens = parse_tree_value(&value).is_some_and(|(s_id, _)| store.get_store_signal(s_id).is_some());
        if opens {
            show_in_pane(store, tree_state, pane, value);
            return;
        }
        history.update(|h| h.forget(&value));
    }
}

/// Open a tree value in pane `pane` without touching its history: what both
/// an ordinary open and a step back or forward end in.
fn show_in_pane(store: AppStore, tree_state: UseTreeReturn, pane: PaneId, value: String) {
    // A mount row is a placeholder: the pane shows the node it mounts (a
    // mounted kanban is the kanban), and the explorer keeps the mount's row
    // chosen.
    if let Some((s_id, Some(n_id))) = parse_tree_value(&value) {
        if store.is_mount(s_id, n_id) {
            let source = pimble_core::plan::TreeView::mount_source(&store.view(), s_id, n_id);
            if let Some((source_store, source_node)) = source {
                show_in_pane(store, tree_state, pane, format!("node_{source_store}_{source_node}"));
                if pane == store.focused() {
                    tree_state.controller.set_selection([value.clone()]);
                    tree_state.controller.set_anchor(Some(&value));
                }
                return;
            }
        }
    }
    let focused = pane == store.focused();
    let state = store.pane(pane);
    store.select_in_pane(pane, Some(value.clone()));
    // Whatever the saved layout meant this pane for, the person chose this.
    state.restore.set(None);
    if focused {
        tree_state.controller.set_selection([value.clone()]);
        // The open row is where the next Shift run starts.
        tree_state.controller.set_anchor(Some(&value));
    }

    // What the pane shows is decided from the node's entry; its document
    // comes with the backend's answer (`GetNode`, then `NodeLoaded`, whose
    // `open_in_panes` starts the view: the one path a document is opened
    // through), and the view then reconciles with the server. A row holds
    // no content (docs/STRUCTURE_INDEX_CONTRACT.md section 4.4).
    let parsed = parse_tree_value(&value);
    let mut shows = Shows::Nothing;
    let (title_opt, sel_ids) = match parsed {
        Some((s_id, Some(n_id))) => {
            let judged = store.get_node_signal(s_id, n_id).map(|sig| {
                sig.with(|node| {
                    let label = if node.metadata.title.is_empty() { "Untitled".to_string() } else { node.metadata.title.clone() };
                    // A node with no viewer of its own may be shown by its
                    // parent's child viewer (a kanban's column).
                    crate::metanodes::ask_for_parent(store, s_id, node);
                    (label, Shows::of(store, s_id, node))
                })
            });
            match judged {
                Some((label, judged)) => {
                    shows = judged;
                    (Some(label), Some((s_id, n_id)))
                }
                None => {
                    store.send(BackendCommand::GetNode { store_id: s_id, node_id: n_id });
                    (None, None)
                }
            }
        }
        Some((s_id, None)) => (store.get_store_signal(s_id).map(|sig| sig.with(|s| s.name.clone())), None),
        None => (None, None),
    };

    // A view shows once its document is here (`open_in_panes`).
    state.show_editor.set(false);
    state.show_board.set(false);
    state.show_sheet.set(false);
    state.show_discussion.set(false);

    if let Some(title) = title_opt.filter(|_| focused) {
        store.node_title.set(title);
    }

    if shows == Shows::Theme {
        if let Some((s_id, n_id)) = sel_ids {
            super::start_theme_editor(store, pane, s_id, n_id);
        }
        store.editor_dirty.set(false);
        return;
    }
    // Whatever theme the pane showed, it shows this instead.
    super::stop_theme_editor(store, pane);

    if shows == Shows::Metanode {
        if let Some((s_id, n_id)) = sel_ids {
            crate::metanodes::start(store, pane, s_id, n_id);
        }
        store.editor_dirty.set(false);
        return;
    }
    // Whatever metanode the pane showed, it shows this instead.
    crate::metanodes::stop(store, pane);

    // Whatever document the pane held, it lets go of it.
    stop_editing(store, pane);
    crate::boards::stop(store, pane);
    crate::sheets::stop(store, pane);
    crate::discussions::stop(store, pane);
    if let (Shows::Document, Some((s_id, n_id))) = (shows, sel_ids) {
        store.send(BackendCommand::GetNode { store_id: s_id, node_id: n_id });
    }
    store.editor_dirty.set(false);
}

/// What a pane shows for a node, judged from its entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shows {
    Nothing,
    /// Its outline (docs/METANODES_CONTRACT.md section 1.4), whatever its
    /// type: a metanode, or a node a child viewer shows.
    Metanode,
    /// The theme editor (docs/THEMES_CONTRACT.md section 9).
    Theme,
    /// Its document, in the view its type has: text, a canvas, a sheet or
    /// a discussion.
    Document,
}

impl Shows {
    fn of(store: AppStore, store_id: StoreId, node: &NodeEntry) -> Shows {
        use pimble_core::node_types::{BOARD, DISCUSSION, DOCUMENT, SHEET, THEME};
        if crate::metanodes::shows_as_metanode(store, store_id, node) {
            return Shows::Metanode;
        }
        match node.node_type.as_str() {
            THEME => Shows::Theme,
            DOCUMENT | BOARD | SHEET | DISCUSSION => Shows::Document,
            _ => Shows::Nothing,
        }
    }
}
