//! A pane waiting for the document it opens (docs/STRUCTURE_INDEX_CONTRACT.md
//! section 4.4). A row holds no content, so a pane choosing a document asks
//! for it (`GetNode`) and the answer starts its view
//! (`events::panes::open_in_panes`, the one path a document is opened
//! through). Meanwhile the pane keeps showing the text it showed, its session
//! already ended and its editor locked (`pane.rs`), so nothing typed can reach
//! either document. One ask serves every pane waiting on the node; an answer
//! that is an error is said in the pane, and the document is asked for again
//! when that can succeed (the connection is back, or its store opened again or
//! was heard from again).

use std::collections::HashSet;

use pimble_core::{NodeId, StoreId};
use rinch::prelude::*;

use crate::panes::PaneId;
use crate::protocol::BackendCommand;
use crate::state::{ActiveEdit, AppStore, Opening};

/// The node pane `pane` waits for, untracked: `None` when it waits for
/// nothing or its document could not be opened.
pub(crate) fn waiting(store: AppStore, pane: PaneId) -> Option<(StoreId, NodeId)> {
    untracked(|| store.pane(pane).opening.get()).filter(|o| o.failed.is_none()).map(|o| (o.store_id, o.node_id))
}

/// Whether pane `pane` waits for a document, tracked.
pub(crate) fn is_waiting(store: AppStore, pane: PaneId) -> bool {
    store.pane(pane).opening.with(|o| o.as_ref().is_some_and(|o| o.failed.is_none()))
}

/// The sentence pane `pane` shows because its document could not be opened,
/// tracked.
pub(crate) fn failure(store: AppStore, pane: PaneId) -> Option<String> {
    store.pane(pane).opening.with(|o| o.as_ref().and_then(|o| o.failed.clone()))
}

/// Pane `pane` waits for node `node_id`'s document: it is asked for, unless
/// a pane (this one or another) already waits for it, since its one answer
/// opens every pane showing the node.
pub(crate) fn wait_for(store: AppStore, pane: PaneId, store_id: StoreId, node_id: NodeId) {
    let asked = PaneId::ALL.into_iter().any(|p| waiting(store, p) == Some((store_id, node_id)));
    store.pane(pane).opening.set(Some(Opening { store_id, node_id, failed: None }));
    if !asked {
        store.send(BackendCommand::GetNode { store_id, node_id });
    }
}

/// Node `node_id`'s document arrived: pane `pane` stops waiting for it.
/// Answers whether it was waiting for it (or could not open it before).
pub(crate) fn arrived(store: AppStore, pane: PaneId, store_id: StoreId, node_id: NodeId) -> bool {
    let state = store.pane(pane);
    let was = untracked(|| state.opening.get()).is_some_and(|o| (o.store_id, o.node_id) == (store_id, node_id));
    if was {
        state.opening.set(None);
    }
    was
}

/// Pane `pane` waits for nothing any more (it shows something that needs no
/// document, or nothing).
pub(crate) fn cancel(store: AppStore, pane: PaneId) {
    if untracked(|| store.pane(pane).opening.get()).is_some() {
        store.pane(pane).opening.set(None);
    }
}

/// Pane `pane` shows none of its document views: the text it kept while it
/// waited goes too.
pub(crate) fn hide_views(store: AppStore, pane: PaneId) {
    let state = store.pane(pane);
    state.show_editor.set(false);
    state.show_board.set(false);
    state.show_sheet.set(false);
    state.show_discussion.set(false);
}

/// The answer to node `node_id`'s ask was an error (`message`): every pane
/// waiting for it says so in a sentence, in place of what it kept showing.
/// Answers whether a pane was waiting for it.
pub(crate) fn failed(store: AppStore, store_id: StoreId, node_id: NodeId, message: &str) -> bool {
    let panes: Vec<PaneId> = PaneId::ALL.into_iter().filter(|p| waiting(store, *p) == Some((store_id, node_id))).collect();
    if panes.is_empty() {
        return false;
    }
    let sentence = not_opened(&store.display_label(store_id, node_id), message);
    for pane in panes {
        hide_views(store, pane);
        super::keyboard_not_owed(pane);
        store.pane(pane).opening.set(Some(Opening { store_id, node_id, failed: Some(sentence.clone()) }));
    }
    true
}

/// What a pane says of a document it could not open, as a store's row says
/// it of a store ("… could not be opened: …").
pub(crate) fn not_opened(label: &str, message: &str) -> String {
    let message = message.trim();
    if message.is_empty() {
        format!("{label} could not be opened.")
    } else {
        format!("{label} could not be opened: {message}")
    }
}

/// Ask again for the documents panes could not open, of store `only` or of
/// every store, once each; with `waiting_too`, also those still waited for
/// (the connection came back, and an answer on its way may have been lost
/// with the old one).
pub(crate) fn retry(store: AppStore, only: Option<StoreId>, waiting_too: bool) {
    let mut asked: HashSet<(StoreId, NodeId)> = HashSet::new();
    for pane in PaneId::ALL {
        let Some(opening) = untracked(|| store.pane(pane).opening.get()) else { continue };
        if only.is_some_and(|s| s != opening.store_id) || (opening.failed.is_none() && !waiting_too) {
            continue;
        }
        let key = (opening.store_id, opening.node_id);
        store.pane(pane).opening.set(Some(Opening { store_id: key.0, node_id: key.1, failed: None }));
        if asked.insert(key) {
            store.send(BackendCommand::GetNode { store_id: key.0, node_id: key.1 });
        }
    }
}

/// What pane `pane` already shows of a node: its live view of it, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Held {
    None,
    /// Its document, in a session: text, a canvas, a sheet or a discussion.
    Document,
    Metanode,
    Theme,
}

/// What pane `pane` already shows of node `node_id`, untracked.
pub(crate) fn held(store: AppStore, pane: PaneId, store_id: StoreId, node_id: NodeId) -> Held {
    let state = store.pane(pane);
    let is = |edit: Option<ActiveEdit>| edit.is_some_and(|e| (e.store_id, e.node_id) == (store_id, node_id));
    untracked(|| {
        if (is(state.active_edit.get()) && state.show_editor.get())
            || (is(state.board.get()) && state.show_board.get())
            || (is(state.sheet.get()) && state.show_sheet.get())
            || (is(state.discussion.get()) && state.show_discussion.get())
        {
            Held::Document
        } else if is(state.metanode.get()) && state.show_metanode.get() {
            Held::Metanode
        } else if is(state.theme.get()) && state.show_theme.get() {
            Held::Theme
        } else {
            Held::None
        }
    })
}
