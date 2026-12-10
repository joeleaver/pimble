//! Making a discussion: a new node, one on a node, one in a note's text,
//! and opening it once the server made it.

use super::*;

pub(super) fn next_request() -> u64 {
    NEXT_REQUEST.with(|n| {
        let r = n.get();
        n.set(r + 1);
        r
    })
}

/// A new discussion as `pimble_api::recipes::discussion` makes one (its
/// title and first message are written by the caller).
pub(super) fn init(request: u64) -> NodeInit {
    let recipe = pimble_api::recipes::discussion("", None, None).expect("an empty discussion is always made");
    NodeInit::of(recipe, Some(request)).1
}

/// A row's "New Discussion": a discussion node of its own under `parent_id`,
/// opened in the focused pane once it is made.
pub(crate) fn new_discussion(store: AppStore, store_id: StoreId, parent_id: NodeId, place: pimble_core::Place) {
    let request = next_request();
    OPEN_AFTER.with(|o| o.borrow_mut().insert(request, store.focused()));
    store.send(BackendCommand::CreateNode { store_id, parent_id: Some(parent_id), title: String::new(), init: Some(init(request)), place });
}

/// "Start a Discussion" on node `host_id`: an attachment of it, opened beside
/// `from` (split to the right when there is room) once it is made.
pub(crate) fn start_on(store: AppStore, from: PaneId, store_id: StoreId, host_id: NodeId) {
    // A commenter starts one on what they read (docs/DISCUSSIONS_CONTRACT.md
    // section 7); it writes only the new discussion.
    if !store.node_access(store_id, host_id).allows_comment() {
        store.notice.set(store.node_access(store_id, host_id).refusal().to_string());
        return;
    }
    let request = next_request();
    OPEN_AFTER.with(|o| o.borrow_mut().insert(request, from));
    store.send(BackendCommand::CreateAttachment { store_id, host_id, title: String::new(), init: init(request) });
}

/// Start a discussion on the node the focused pane shows (Edit menu).
pub(crate) fn start_on_focused(store: AppStore) {
    let pane = store.focused();
    let held = untracked(|| {
        let p = store.pane(pane);
        p.active_edit.get().or_else(|| p.board.get()).or_else(|| p.sheet.get())
    });
    match held {
        Some(edit) => start_on(store, pane, edit.store_id, edit.node_id),
        None => store.notice.set("Open a note to start a discussion on it.".to_string()),
    }
}

/// "Start a Discussion Here" (the Edit menu, the toolbar): a discussion on
/// the focused pane's note anchored at the caret, a marker in the margin
/// there, opened beside the note once it is made. A commenter's too: it
/// writes only the new discussion (docs/DISCUSSIONS_CONTRACT.md section 6).
pub(crate) fn start_here(store: AppStore) {
    let pane = store.focused();
    let Some(active) = untracked(|| store.pane(pane).active_edit.get()) else {
        crate::events::show_notice(store, "Open a note to start a discussion in it.".to_string());
        return;
    };
    let access = store.node_access(active.store_id, active.node_id);
    if !access.allows_comment() {
        crate::events::show_notice(store, access.refusal().to_string());
        return;
    }
    let handle = crate::editor::editor(pane);
    let at = handle.selection().from();
    let anchor = handle.collab_sticky_index_with(at, rinch_editor_collab::StickyAssoc::After).map(|sticky| pimble_discussion::Anchor::Text { sticky });
    let request = next_request();
    OPEN_AFTER.with(|o| o.borrow_mut().insert(request, pane));
    let mut init = init(request);
    init.content = pimble_discussion::new_content(anchor.as_ref());
    store.send(BackendCommand::CreateAttachment { store_id: active.store_id, host_id: active.node_id, title: String::new(), init });
}

/// Edit > "Insert Discussion": a discussion on the focused pane's note,
/// anchored at the caret and shown there inline once it is made.
pub(crate) fn insert_inline(store: AppStore) {
    let pane = store.focused();
    let Some(active) = untracked(|| store.pane(pane).active_edit.get()) else {
        crate::events::show_notice(store, "Open a note to put a discussion in it.".to_string());
        return;
    };
    // Inline is an edit of the text: an editor's (a commenter starts one on
    // the note instead, Edit > "Start a Discussion").
    match store.node_access(active.store_id, active.node_id) {
        pimble_core::StoreAccess::Full => {}
        pimble_core::StoreAccess::Comment => {
            crate::events::show_notice(store, "Only editors can put a discussion in the text; Start a Discussion puts one on the note.".to_string());
            return;
        }
        pimble_core::StoreAccess::Read => {
            crate::events::show_notice(store, pimble_core::StoreAccess::READ_ONLY_REFUSAL.to_string());
            return;
        }
    }
    let handle = crate::editor::editor(pane);
    let at = handle.selection().from();
    let sticky = handle.collab_sticky_index_with(at, rinch_editor_collab::StickyAssoc::After);
    let anchor = sticky.clone().map(|sticky| pimble_discussion::Anchor::Text { sticky });
    let request = next_request();
    INSERT_AFTER.with(|o| o.borrow_mut().insert(request, (pane, active.store_id, active.node_id, sticky)));
    let mut init = init(request);
    init.content = pimble_discussion::new_content(anchor.as_ref());
    store.send(BackendCommand::CreateAttachment { store_id: active.store_id, host_id: active.node_id, title: String::new(), init });
}

/// The discussion `insert_inline` asked for was made: its atom goes in at
/// the place its anchor names now (where the caret was, moved with what was
/// typed since), when the pane still shows the note.
pub(super) fn insert_made(store: AppStore, request: u64, store_id: StoreId, node_id: NodeId) -> bool {
    let Some((pane, host_store, host, sticky)) = INSERT_AFTER.with(|o| o.borrow_mut().remove(&request)) else { return false };
    store.send(BackendCommand::ListAttachments { store_id, node_id: host });
    store.send(BackendCommand::GetNode { store_id, node_id: host });
    let still = untracked(|| store.pane(pane).active_edit.get()).is_some_and(|e| (e.store_id, e.node_id) == (host_store, host));
    if !still {
        return true;
    }
    let handle = crate::editor::editor(pane);
    if let Some(place) = sticky.and_then(|bytes| handle.collab_locate_sticky(&bytes)) {
        handle.set_selection(rinch_editor_core::selection::Selection::cursor(place.pos));
    }
    handle.focus();
    if handle.insert_embed(hosts::embed_attrs(store, store_id, node_id)) {
        crate::sheets::in_text::paragraph_after(pane);
    }
    true
}

/// Open discussion `node_id` from pane `from`: in a new pane to its right
/// when there is room for one, in `from` otherwise.
pub(crate) fn open_beside(store: AppStore, from: PaneId, store_id: StoreId, node_id: NodeId) {
    let pane = untracked(|| {
        // A pane already showing it takes the focus instead.
        PaneId::ALL.into_iter().find(|p| store.pane(*p).discussion.get().is_some_and(|e| (e.store_id, e.node_id) == (store_id, node_id)) && store.tiling.with(|t| t.rect_of(*p).is_some()))
    });
    if let Some(pane) = pane {
        crate::pane_view::focus_pane(store, pane);
        return;
    }
    // Another pane shown that holds nothing, or another discussion, takes it;
    // otherwise `from` is split, and with no room left `from` shows it.
    let reuse = untracked(|| {
        PaneId::ALL.into_iter().find(|p| {
            let state = store.pane(*p);
            *p != from
                && store.tiling.with(|t| t.rect_of(*p).is_some())
                && (state.discussion.get().is_some()
                    || (!state.show_editor.get() && !state.show_board.get() && !state.show_sheet.get() && !state.show_discussion.get()))
        })
    });
    let target = reuse.or_else(|| crate::pane_view::split_pane(store, from, crate::panes::Direction::Right)).unwrap_or(from);
    store.link_open.set(Some(LinkOpen { value: format!("node_{store_id}_{node_id}"), store_id, node_id, anchor: None, pane: Some(target) }));
}

/// A create this module asked for was made: open it.
pub(crate) fn created(store: AppStore, request: u64, store_id: StoreId, node_id: NodeId, host: Option<NodeId>) {
    if host.is_some() && insert_made(store, request, store_id, node_id) {
        return;
    }
    let Some(from) = OPEN_AFTER.with(|o| o.borrow_mut().remove(&request)) else { return };
    match host {
        Some(host) => {
            store.send(BackendCommand::ListAttachments { store_id, node_id: host });
            store.send(BackendCommand::GetNode { store_id, node_id: host });
            open_beside(store, from, store_id, node_id);
        }
        None => store.link_open.set(Some(LinkOpen { value: format!("node_{store_id}_{node_id}"), store_id, node_id, anchor: None, pane: Some(from) })),
    }
}
