//! The documents discussion views hold ([`Session`], one per [`Slot`]):
//! opening one from the freshest copy, taking peers' updates and the
//! server's reconcile, and sending every edit made in it.

use super::*;

pub(super) struct Session {
    pub(super) store_id: StoreId,
    pub(super) node_id: NodeId,
    pub(super) doc: NodeDoc,
    pub(super) discussion: Discussion,
    /// The messages that were unread while this slot showed them: they stay
    /// marked new for as long as it does, though they count as read.
    pub(super) fresh: HashSet<String>,
    /// A mark-as-read is due.
    pub(super) marking: bool,
}

thread_local! {
    pub(super) static SESSIONS: RefCell<HashMap<Slot, Session>> = RefCell::new(HashMap::new());
    /// Each inline discussion's view state (a pane's own is its `PaneState`'s).
    pub(super) static INLINE_UI: RefCell<HashMap<Slot, DiscussionUi>> = RefCell::new(HashMap::new());
    pub(super) static APP: Cell<Option<AppStore>> = const { Cell::new(None) };
    /// What a create asked for once it is made: open the new discussion,
    /// from this pane.
    pub(super) static OPEN_AFTER: RefCell<HashMap<u64, PaneId>> = RefCell::new(HashMap::new());
    pub(super) static NEXT_REQUEST: Cell<u64> = const { Cell::new(0xD15C_0000) };
    /// What `insert_inline` asked for: the pane and the note the atom goes in.
    pub(super) static INSERT_AFTER: RefCell<HashMap<u64, (PaneId, StoreId, NodeId, Option<Vec<u8>>)>> = RefCell::new(HashMap::new());
}

pub(super) fn with_session<R>(slot: Slot, f: impl FnOnce(&mut Session) -> R) -> Option<R> {
    SESSIONS.with(|sessions| sessions.borrow_mut().get_mut(&slot).map(f))
}

/// Every slot holding node `node_id`'s document in this window.
pub(super) fn slots_holding(store_id: StoreId, node_id: NodeId) -> Vec<Slot> {
    let mut out: Vec<Slot> = SESSIONS.with(|s| s.borrow().iter().filter(|(_, x)| (x.store_id, x.node_id) == (store_id, node_id)).map(|(k, _)| *k).collect());
    out.sort_by_key(|slot| format!("{slot:?}"));
    out
}

/// The view state of a slot: a pane's own, or an inline discussion's.
pub(crate) fn ui_of(store: AppStore, slot: Slot) -> Option<DiscussionUi> {
    match slot {
        Slot::Pane(p) => Some(store.pane(p).discussion_ui),
        Slot::Inline(..) => INLINE_UI.with(|u| u.borrow().get(&slot).copied()),
    }
}

/// The node a slot holds, if any.
pub(crate) fn held_by(slot: Slot) -> Option<(StoreId, NodeId)> {
    with_session(slot, |s| (s.store_id, s.node_id))
}

/// The node pane `pane`'s discussion view holds, if any.
pub(crate) fn held(pane: PaneId) -> Option<(StoreId, NodeId)> {
    held_by(Slot::Pane(pane))
}

/// Whether this window holds node `(store_id, node_id)` as a discussion
/// shown inline in some text (counted with the panes holding nodes,
/// `AppStore::is_editing`).
pub(crate) fn inline_holds(store_id: StoreId, node_id: NodeId) -> bool {
    slots_holding(store_id, node_id).iter().any(|s| matches!(s, Slot::Inline(..)))
}

/// Whether pane `pane`'s text shows discussion `(store_id, node_id)` inline.
pub(crate) fn inline_in(pane: PaneId, store_id: StoreId, node_id: NodeId) -> bool {
    INLINE_UI.with(|u| u.borrow().contains_key(&Slot::Inline(pane, store_id, node_id)))
}

pub(super) fn origin(slot: Slot) -> String {
    match slot {
        Slot::Pane(p) => format!("pimble-discussion-pane-{}", p.index()),
        Slot::Inline(p, _, n) => format!("pimble-discussion-inline-{}-{n}", p.index()),
    }
}

/// Hold node `node_id`'s document in `slot`, from the freshest copy this
/// window has (another slot's) or `content`.
pub(super) fn open_session(store: AppStore, slot: Slot, store_id: StoreId, node_id: NodeId, content: &[u8]) {
    APP.with(|app| app.set(Some(store)));
    let first = !store.is_editing(store_id, node_id);
    let sibling = slots_holding(store_id, node_id).into_iter().find_map(|other| with_session(other, |s| s.doc.save()));
    let bytes = sibling.as_deref().unwrap_or(content);
    let doc = match NodeDoc::load(bytes) {
        Ok(doc) => doc,
        Err(e) => {
            tracing::warn!("discussion {node_id} could not be read ({e}); showing it empty until the server's copy arrives");
            NodeDoc::new()
        }
    };
    let discussion = Discussion::of_node(&doc).with_origin(origin(slot));
    SESSIONS.with(|sessions| sessions.borrow_mut().insert(slot, Session { store_id, node_id, doc, discussion, fresh: HashSet::new(), marking: false }));
    let _ = first;
    request_reconcile(store, slot);
    recompute(store, slot);
}

/// Let go of `slot`'s document: the lists' copy is the slot's as it last
/// had it.
pub(super) fn close_session(store: AppStore, slot: Slot) {
    let Some(session) = SESSIONS.with(|sessions| sessions.borrow_mut().remove(&slot)) else { return };
    if COMPOSING.with(Cell::get).is_some_and(|(s, _)| s == slot) {
        end_composing();
    }
    hold(store, session.store_id, session.node_id, session.doc.save());
}

/// An inline discussion's view came: it holds the node (from another view's
/// copy or the lists', else once the node is loaded) and its view state.
pub(crate) fn inline_opened(store: AppStore, slot: Slot, ui: DiscussionUi) {
    INLINE_UI.with(|u| u.borrow_mut().insert(slot, ui));
    margin::inline_changed();
    if let Slot::Inline(_, store_id, node_id) = slot {
        if held_by(slot).is_some() {
            return;
        }
        let copy = copy_of(store, store_id, node_id);
        if copy.is_some() || !slots_holding(store_id, node_id).is_empty() {
            // `open_session` starts from another view's document first.
            open_session(store, slot, store_id, node_id, copy.as_deref().unwrap_or_default());
        } else {
            store.send(BackendCommand::GetNode { store_id, node_id });
        }
    }
}

/// The node an inline discussion waits for arrived.
pub(crate) fn node_loaded(store: AppStore, store_id: StoreId, node_id: NodeId, content: &[u8]) {
    let waiting: Vec<Slot> = INLINE_UI.with(|u| u.borrow().keys().copied().filter(|s| matches!(s, Slot::Inline(_, st, n) if (*st, *n) == (store_id, node_id))).collect());
    for slot in waiting {
        if held_by(slot).is_none() {
            open_session(store, slot, store_id, node_id, content);
        }
    }
}

/// An inline discussion's view went (its atom left the text, or the text
/// its pane showed).
pub(crate) fn inline_closed(store: AppStore, slot: Slot) {
    INLINE_UI.with(|u| u.borrow_mut().remove(&slot));
    margin::inline_changed();
    close_session(store, slot);
}

/// Who discussion messages are stamped as: the signed-in account (contract
/// section 3), the same identity board markup uses, or nobody.
pub(super) fn author() -> Option<Author> {
    crate::boards::current_author().map(|a| Author::new(a.id, a.name))
}

/// [`author`] as stamped on a message in `slot`'s discussion: by the name the
/// account goes by in that discussion's share (docs/PRESENCE_CONTRACT.md
/// section 3), never one made from its email.
pub(super) fn author_of(store: AppStore, slot: Slot) -> Option<Author> {
    match with_session(slot, |s| (s.store_id, s.node_id)) {
        Some((store_id, node_id)) => crate::shares::author_in(store, store_id, node_id).map(|a| Author::new(a.id, a.name)),
        None => author(),
    }
}

/// Every author in `snap` by the name they go by in the share now, where
/// this device knows it; the stamp otherwise.
pub(super) fn relabel(mut snap: DiscussionSnapshot, names: &crate::shares::Names) -> DiscussionSnapshot {
    for m in &mut snap.messages {
        if let Some(a) = &mut m.author {
            a.name = names.named(&a.id, &a.name);
        }
    }
    if let Some(by) = snap.resolved.as_mut().and_then(|r| r.by.as_mut()) {
        by.name = names.named(&by.id, &by.name);
    }
    snap
}

/// Show discussion node `node_id` in pane `pane`.
pub(crate) fn start(store: AppStore, pane: PaneId, store_id: StoreId, node_id: NodeId, content: &[u8]) {
    crate::editor::stop_editing(store, pane);
    crate::boards::stop(store, pane);
    crate::sheets::stop(store, pane);
    stop(store, pane);
    let state = store.pane(pane);
    let ui = state.discussion_ui;
    ui.draft.set(String::new());
    ui.replying_to.set(None);
    ui.editing.set(None);
    ui.message.set(None);
    ui.emoji.set(None);
    ui.show_deleted.set(false);
    ui.show_all.set(false);
    state.discussion.set(Some(ActiveEdit { store_id, node_id }));
    open_session(store, Slot::Pane(pane), store_id, node_id, content);
}

/// Stop showing pane `pane`'s discussion, if it shows one.
pub(crate) fn stop(store: AppStore, pane: PaneId) {
    if held(pane).is_none() {
        return;
    }
    let state = store.pane(pane);
    state.discussion_ui.messages.set(Vec::new());
    state.discussion.set(None);
    close_session(store, Slot::Pane(pane));
}

/// Ask the server for what it has beyond `slot`'s copy.
pub(super) fn request_reconcile(store: AppStore, slot: Slot) {
    if let Some((store_id, node_id, state_vector)) = with_session(slot, |s| (s.store_id, s.node_id, s.doc.state_vector())) {
        crate::doc_session::ask(store, store_id, node_id, state_vector);
    }
}

/// Every pane holding the node asks again (the connection came back).
pub(crate) fn request_reconcile_all(store: AppStore, store_id: StoreId, node_id: NodeId) {
    for slot in slots_holding(store_id, node_id) {
        request_reconcile(store, slot);
    }
}

/// The server's answer to a reconcile: merged into every pane holding the
/// node, then what the server lacks goes back.
pub(crate) fn apply_reconcile(store: AppStore, store_id: StoreId, node_id: NodeId, diff: &[u8], server_state_vector: &[u8]) {
    let writable = crate::doc_session::writable(store, store_id, node_id);
    for slot in slots_holding(store_id, node_id) {
        let ours = with_session(slot, |s| {
            if !diff.is_empty() {
                if let Err(e) = s.doc.apply_update(diff) {
                    tracing::warn!("a discussion's reconcile did not apply: {e}");
                }
            }
            if writable {
                s.doc.diff_if_peer_lacks_it(server_state_vector, diff).ok().flatten()
            } else {
                None
            }
        })
        .flatten();
        crate::doc_session::send_back(store, store_id, node_id, ours);
        refresh_cache(store, slot);
        recompute(store, slot);
    }
}

/// A peer's update of a node: applied in every pane holding it, else to the
/// lists' copy.
pub(crate) fn apply_remote(store: AppStore, store_id: StoreId, node_id: NodeId, bytes: &[u8]) {
    let slots = slots_holding(store_id, node_id);
    if slots.is_empty() {
        merge(store, store_id, node_id, bytes);
        crate::boards::pins_changed(store);
    }
    for slot in slots {
        apply_to(store, slot, bytes);
    }
}

pub(super) fn apply_to(store: AppStore, slot: Slot, bytes: &[u8]) {
    let applied = with_session(slot, |s| {
        if let Err(e) = s.doc.apply_update(bytes) {
            tracing::warn!("a discussion update did not apply: {e}");
        }
    });
    if applied.is_some() {
        refresh_cache(store, slot);
        recompute(store, slot);
    }
}

/// The lists take `slot`'s copy of its discussion: what this window shows
/// of it elsewhere (its host's list, a board's pin) follows the view.
pub(super) fn refresh_cache(store: AppStore, slot: Slot) {
    let Some((store_id, node_id, bytes)) = with_session(slot, |s| (s.store_id, s.node_id, s.doc.save())) else { return };
    hold(store, store_id, node_id, bytes);
    // A pin's count follows.
    crate::boards::pins_changed(store);
}

/// Send an update this pane made: to the server through `applyEdit`, and to
/// every other pane of this window holding the discussion, a turn later.
pub(super) fn send_update(store: AppStore, from: Slot, store_id: StoreId, node_id: NodeId, bytes: Vec<u8>) {
    crate::doc_session::send(store, store_id, node_id, bytes.clone());
    let others: Vec<Slot> = slots_holding(store_id, node_id).into_iter().filter(|p| *p != from).collect();
    if others.is_empty() {
        return;
    }
    let deliver = move || {
        for other in others {
            apply_to(store, other, &bytes);
        }
    };
    #[cfg(test)]
    deliver();
    // Armed by no component: the button that made the edit may be rebuilt
    // by the edit itself (Delete), which would cancel it.
    #[cfg(not(test))]
    rinch::core::reactive::unowned(|| set_timeout(0, deliver));
}

pub(super) fn say(store: AppStore, slot: Slot, sentence: impl Into<String>) {
    if let Some(ui) = ui_of(store, slot) {
        ui.message.set(Some(sentence.into()));
    }
}

/// One write of pane `pane`'s discussion, sent once it is made. `false`
/// (with the reason said) when it was refused.
pub(super) fn local_edit(store: AppStore, slot: Slot, f: impl FnOnce(&mut pimble_discussion::DiscussionTxn<'_, '_>) -> pimble_discussion::doc::Result<()>) -> bool {
    let Some((store_id, node_id)) = held_by(slot) else { return false };
    if !store.node_access(store_id, node_id).allows_write() {
        say(store, slot, pimble_core::StoreAccess::READ_ONLY_REFUSAL);
        return false;
    }
    let Some(edited) = with_session(slot, |s| s.discussion.edit(f)) else { return false };
    let ok = match edited.result {
        Ok(()) => {
            if let Some(ui) = ui_of(store, slot) {
                ui.message.set(None);
            }
            true
        }
        Err(e) => {
            say(store, slot, e.to_string());
            false
        }
    };
    if let Some(update) = edited.update {
        send_update(store, slot, store_id, node_id, update);
        // No echo of our own edit refreshes the lists' copy either.
        refresh_cache(store, slot);
    }
    recompute(store, slot);
    ok
}
