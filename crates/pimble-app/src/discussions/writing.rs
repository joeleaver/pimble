//! Writing in a discussion: posting, replying, editing, deleting, resolving,
//! the topic, and the message boxes' keys.

use super::*;

/// Send pane `pane`'s draft: a new message, or a reply to the message it
/// replies to.
pub(crate) fn post(store: AppStore, slot: Slot) {
    let Some(ui) = ui_of(store, slot) else { return };
    let draft = untracked(|| ui.draft.get());
    let body = Body::from_markdown(&draft).with_picked_mentions(&untracked(|| ui.mentioned.get()));
    if body.is_blank() {
        return;
    }
    let reply_to = untracked(|| ui.replying_to.get()).map(|(id, _)| id);
    let me = author_of(store, slot);
    let now = crate::boards::now_stamp();
    let posted = local_edit(store, slot, |t| t.post(Stamp::new(me.as_ref(), &now), reply_to.as_deref(), &body).map(|_| ()));
    if posted {
        ui.draft.set(String::new());
        ui.mentioned.set(Vec::new());
        ui.replying_to.set(None);
        ui.emoji.set(None);
    }
}

/// Reply to message `id`: the message box at the bottom says so.
pub(crate) fn reply_to(store: AppStore, slot: Slot, id: &str) {
    let Some(ui) = ui_of(store, slot) else { return };
    let who = untracked(|| ui.messages.get())
        .into_iter()
        .find(|m| m.id == id)
        .map(|m| if m.author.is_empty() { spans_preview(&m.spans) } else { m.author.clone() })
        .unwrap_or_default();
    ui.replying_to.set(Some((id.to_string(), who)));
    ui::focus_composer(slot, Composer::New);
}

pub(super) fn spans_preview(spans: &[Span]) -> String {
    preview(&Body { spans: spans.to_vec() }, 24)
}

/// Start editing message `id`: its text as Markdown in the edit box.
pub(crate) fn begin_edit(store: AppStore, slot: Slot, id: &str) {
    let Some(body) = with_session(slot, |s| s.discussion.read().message(id).map(|m| m.body.clone())).flatten() else { return };
    let Some(ui) = ui_of(store, slot) else { return };
    ui.edit_text.set(body.to_markdown());
    ui.editing.set(Some(id.to_string()));
    ui::focus_composer(slot, Composer::Edit);
}

pub(crate) fn save_edit(store: AppStore, slot: Slot) {
    let Some(ui) = ui_of(store, slot) else { return };
    let Some(id) = untracked(|| ui.editing.get()) else { return };
    let body = Body::from_markdown(&untracked(|| ui.edit_text.get()));
    let me = author_of(store, slot);
    let now = crate::boards::now_stamp();
    if local_edit(store, slot, |t| t.edit_message(Stamp::new(me.as_ref(), &now), &id, &body)) {
        ui.editing.set(None);
        ui.emoji.set(None);
    }
}

pub(crate) fn cancel_edit(store: AppStore, slot: Slot) {
    let Some(ui) = ui_of(store, slot) else { return };
    ui.editing.set(None);
    ui.emoji.set(None);
}

pub(crate) fn delete_message(store: AppStore, slot: Slot, id: &str) {
    let me = author_of(store, slot);
    let now = crate::boards::now_stamp();
    let id = id.to_string();
    local_edit(store, slot, |t| t.delete_message(Stamp::new(me.as_ref(), &now), &id));
}

pub(crate) fn restore_message(store: AppStore, slot: Slot, id: &str) {
    let id = id.to_string();
    local_edit(store, slot, |t| t.restore_message(&id));
}

/// Show every message of a resolved discussion.
pub(crate) fn show_all(store: AppStore, slot: Slot) {
    if let Some(ui) = ui_of(store, slot) {
        ui.show_all.set(true);
    }
    recompute(store, slot);
}

pub(crate) fn resolve(store: AppStore, slot: Slot, reopen: bool) {
    if let Some(ui) = ui_of(store, slot) {
        ui.show_all.set(false);
    }
    let me = author_of(store, slot);
    let now = crate::boards::now_stamp();
    local_edit(store, slot, |t| if reopen { t.reopen() } else { t.resolve(Stamp::new(me.as_ref(), &now)) });
}

/// The topic, as typed: the discussion node's title.
pub(crate) fn set_topic(store: AppStore, slot: Slot, text: &str) {
    let Some((store_id, node_id)) = held_by(slot) else { return };
    store.send(BackendCommand::RenameNode { store_id, node_id, title: text.trim().to_string() });
}

/// The discussion node's title, for the topic field.
pub(crate) fn topic_of(store: AppStore, slot: Slot) -> String {
    let held = match slot {
        Slot::Pane(pane) => store.pane(pane).discussion.get().map(|e| (e.store_id, e.node_id)),
        Slot::Inline(_, s, n) => Some((s, n)),
    };
    let Some((store_id, node_id)) = held else { return String::new() };
    let sig = store.node_data.with(|map| map.get(&(store_id, node_id)).copied());
    sig.map(|s| s.with(|n| n.metadata.title.clone())).unwrap_or_default()
}

// ── The message boxes' keys ─────────────────────────────────────────────

thread_local! {
    /// The message box being typed in: its pane and which one.
    pub(super) static COMPOSING: Cell<Option<(Slot, Composer)>> = const { Cell::new(None) };
    /// A press landed in a message box this turn (heard before the pane's).
    pub(super) static PRESS_IN_BOX: Cell<bool> = const { Cell::new(false) };
}

/// A press in one of a slot's message boxes: it is the one being typed in
/// (the topic line keeps what is typed while it is).
pub(crate) fn begin_composing(_store: AppStore, slot: Slot, which: Composer) {
    PRESS_IN_BOX.with(|p| p.set(true));
    COMPOSING.with(|c| c.set(Some((slot, which))));
}

/// A key in one of slot `p`'s message boxes (its own `onkeydown`): Enter
/// sends (or saves), Shift+Enter starts a new line, Escape cancels. Answers
/// whether the box keeps the key from its default.
pub(crate) fn composer_key(store: AppStore, p: Slot, which: Composer, key: &str, shift: bool) -> bool {
    COMPOSING.with(|c| c.set(Some((p, which))));
    // Tab or Enter with people offered for the `@` the box ends in picks the
    // first (docs/NOTIFICATIONS_CONTRACT.md section 1).
    if which == Composer::New && (key == "Tab" || (key == "Enter" && !shift)) {
        if let Some(ui) = ui_of(store, p) {
            if let Some(first) = untracked(|| crate::mentions::box_offers(store, p, ui)).into_iter().next() {
                let _ = set_timeout(0, move || crate::mentions::box_pick(ui, &first));
                return true;
            }
        }
    }
    let escape = match key {
        "Enter" if !shift => false,
        "Escape" => true,
        _ => return false,
    };
    // A turn later: what it does rebuilds the box that heard the key.
    let _ = set_timeout(0, move || match (which, escape) {
        (Composer::New, false) => post(store, p),
        (Composer::New, true) => {
            if let Some(ui) = ui_of(store, p) {
                ui.replying_to.set(None);
                ui.emoji.set(None);
            }
        }
        (Composer::Edit, false) => save_edit(store, p),
        (Composer::Edit, true) => cancel_edit(store, p),
        (Composer::Topic, false) => {
            let text = ui_of(store, p).map(|ui| untracked(|| ui.topic.get())).unwrap_or_default();
            set_topic(store, p, &text);
            end_composing();
        }
        (Composer::Topic, true) => {
            if let Some(ui) = ui_of(store, p) {
                ui.topic.set(untracked(|| topic_of(store, p)));
            }
            end_composing();
        }
    });
    true
}

/// A press anywhere in a pane: one outside the message boxes ends typing in
/// them, so the next Enter goes where the press went.
pub(crate) fn pane_pressed() {
    if PRESS_IN_BOX.with(|p| p.replace(false)) {
        return;
    }
    end_composing();
}

pub(super) fn end_composing() {
    COMPOSING.with(|c| c.take());
}
