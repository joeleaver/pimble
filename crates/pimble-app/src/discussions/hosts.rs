//! The discussions on a node (docs/DISCUSSIONS_CONTRACT.md sections 4-8): the
//! list under its content, a discussion shown inline in its text, and
//! View > "Inbox..."'s list of unread ones.

use rinch_tabler_icons::{render_tabler_icon, TablerIcon, TablerIconStyle};

use super::ui::*;
use super::*;
use crate::panes::MAX_PANES;

// ── The discussions on a node ───────────────────────────────────────────

/// The node pane `pane` shows that can hold discussions (a note, a board, a
/// sheet), tracked.
fn pane_host(store: AppStore, pane: PaneId) -> Option<(StoreId, NodeId)> {
    let state = store.pane(pane);
    state.active_edit.get().or_else(|| state.board.get()).or_else(|| state.sheet.get()).map(|e| (e.store_id, e.node_id))
}

/// Under a node's content: the discussions on it, each a line that opens it
/// beside the node, and "Start a Discussion". Shown when the node has any.
/// `in_text`: the instance in a note's text (it scrolls with it); otherwise
/// the one under a board's or a sheet's view.
pub(crate) fn render_host_panel(__scope: &mut RenderScope, store: AppStore, pane: PaneId, in_text: bool) -> NodeHandle {
    let state = store.pane(pane);
    // The pane's node's list is asked for once per node shown, when the
    // node says it has discussions.
    let asked: Signal<Option<(StoreId, NodeId)>> = Signal::new(None);
    let _ = rinch::Effect::new(move || {
        if !in_text {
            return;
        }
        let Some((store_id, node_id)) = pane_host(store, pane) else { return };
        let count = store.node_data.with(|map| map.get(&(store_id, node_id)).copied()).map(|sig| sig.with(crate::state::RowEntry::attachments)).unwrap_or(0);
        let listed = store.attachments.with(|map| map.contains_key(&(store_id, node_id)));
        if count > 0 && !listed && untracked(|| asked.get()) != Some((store_id, node_id)) {
            asked.set(Some((store_id, node_id)));
            store.send(BackendCommand::ListAttachments { store_id, node_id });
        }
    });
    let rows = move || -> Vec<DiscussionRow> {
        store.read_version.get();
        let Some((store_id, host)) = pane_host(store, pane) else { return Vec::new() };
        let now = crate::boards::now_ms();
        host_discussions(store, store_id, host)
            .unwrap_or_default()
            .into_iter()
            .map(|(id, held)| row_of(store_id, id, held.as_ref(), now))
            .collect()
    };
    let shown = move || {
        let s = store.pane(pane);
        let here = if in_text {
            s.show_editor.get() && !s.show_board.get() && !s.show_sheet.get()
        } else {
            (s.show_sheet.get() || s.show_board.get()) && !s.markup.get()
        };
        here && !rows().is_empty()
    };
    let icon = render_tabler_icon(__scope, TablerIcon::Messages, TablerIconStyle::Outline);
    rsx! {
        div {
            class: "pimble-discussions",
            style: {move || if shown() && !state.show_discussion.get() { "" } else { "display: none;" }},
            div {
                class: "pimble-discussions__head",
                span { class: "pimble-discussions__icon", {icon} }
                span { class: "pimble-discussions__title", {move || format!("Discussions ({})", rows().len())} }
                button {
                    class: "pimble-discussion__link-button",
                    onclick: move || {
                        if let Some((store_id, host)) = untracked(|| pane_host(store, pane)) {
                            start_on(store, pane, store_id, host);
                        }
                    },
                    "Start a Discussion"
                }
            }
            for row in rows() {
                div {
                    key: format!("{:?}", row),
                    {host_row(__scope, store, pane, row.clone())}
                }
            }
        }
    }
}

fn host_row(__scope: &mut RenderScope, store: AppStore, pane: PaneId, row: DiscussionRow) -> NodeHandle {
    let (s, n) = (row.store_id, row.node_id);
    let resolved = row.resolved.then(|| rsx! { span { class: "pimble-discussions__resolved", "resolved" } });
    let unread = (row.unread > 0).then(|| rsx! { span { class: "pimble-discussions__unread", {format!("{} new", row.unread)} } });
    let when = (!row.when.is_empty()).then(|| rsx! { span { class: "pimble-discussions__when", {format!(" · {}", row.when)} } });
    rsx! {
        div {
            class: "pimble-discussions__row",
            onclick: move || open_beside(store, pane, s, n),
            div {
                class: "pimble-discussions__topic",
                {row.topic.clone()}
                {resolved}
                {unread}
                span { class: "pimble-discussions__count", {format!("{}", row.count)} }
            }
            div {
                class: "pimble-discussions__latest",
                {row.latest.clone()}
                {when}
            }
        }
    }
}

// ── Discussions in text (contract section 6, wave 2) ────────────────────

/// The discussion an embed's attributes name, if they name one (the node as
/// a `pimble:` link, which any reader of the content counts as a link to it,
/// and its kind, which says this view draws it).
pub(crate) fn embedded_discussion(attrs: &rinch_editor_core::Attrs) -> Option<(StoreId, NodeId)> {
    let embed = crate::rinch_editor::embed_of(attrs)?;
    let url = embed.node_of_kind(pimble_crdt::markdown::embed_attrs::KIND_DISCUSSION)?;
    Some((url.store, url.node))
}

/// The attributes of an inline discussion of node `(store_id, node_id)`, with
/// its topic when it was put there (shown until the node arrives).
pub(crate) fn embed_attrs(store: AppStore, store_id: StoreId, node_id: NodeId) -> rinch_editor_core::Attrs {
    let url = pimble_core::PimbleUrl::node(store_id, node_id);
    crate::rinch_editor::embed_attrs(&pimble_crdt::markdown::Embed::discussion(url, Some(store.display_label(store_id, node_id))))
}

thread_local! {
    /// Each pane's editor's node view for discussions, registered once.
    static REGISTERED: RefCell<[Option<crate::rinch_editor::NodeViewRegistration>; MAX_PANES]> = const { RefCell::new([None, None, None, None]) };
}

/// Draw discussions inline in pane `pane`'s editor (once per editor; the
/// editors live as long as the window).
pub(crate) fn register(store: AppStore, pane: PaneId) {
    if REGISTERED.with(|r| r.borrow()[pane.index()].is_some()) {
        return;
    }
    let spec = crate::rinch_editor::NodeViewSpec::new("embed", move |__scope: &mut RenderScope, ctx: crate::rinch_editor::NodeViewCtx| render_inline(__scope, store, pane, ctx))
        .matches(|attrs: &rinch_editor_core::Attrs| embedded_discussion(attrs).is_some());
    let registration = crate::editor::editor(pane).register_node_view(spec);
    REGISTERED.with(|r| r.borrow_mut()[pane.index()] = Some(registration));
}

/// An inline discussion: the same view a discussion pane has, its thread in
/// a box of its own, holding the node for as long as the atom is shown.
fn render_inline(__scope: &mut RenderScope, store: AppStore, pane: PaneId, ctx: crate::rinch_editor::NodeViewCtx) -> NodeHandle {
    let attrs = untracked(|| ctx.attrs.get());
    let Some((store_id, node_id)) = embedded_discussion(&attrs) else {
        return rsx! { div { class: "pimble-discussion__empty", "This discussion could not be read." } };
    };
    let slot = Slot::Inline(pane, store_id, node_id);
    let ui = DiscussionUi::new();
    inline_opened(store, slot, ui);
    __scope.on_cleanup(move || inline_closed(store, slot));
    let view = discussion_view(__scope, store, slot, ui, || true);
    rsx! {
        div {
            class: "pimble-discussion-inline",
            contenteditable: "false",
            onmousedown: move || crate::pane_view::press_in_view(),
            {view}
        }
    }
}

// ── View > "Inbox..." (contract section 8; docs/NOTIFICATIONS_CONTRACT.md
// section 5, which renamed it from "Discussions...") ─────────────────────

/// The window listing the notices this person received (mentions and
/// replies, `crate::inbox`), then every discussion with unread messages in
/// the open stores, newest first; a line opens where it points in the
/// focused pane.
pub(crate) fn render_unread_modal(__scope: &mut RenderScope, store: AppStore) -> NodeHandle {
    let rows = move || unread_rows(store);
    rsx! {
        Modal {
            opened_fn: move || store.discussions_modal.get(),
            onclose: move || store.discussions_modal.set(false),
            title: "Inbox",
            size: "md",
            {crate::inbox::render_notices(__scope, store)}
            {crate::watches::render_watched(__scope, store)}
            div {
                class: "pimble-discussions pimble-discussions--modal",
                div { class: "pimble-inbox__heading", "Unread discussions" }
                if rows().is_empty() {
                    div { class: "pimble-discussion__empty", "Nothing unread." }
                }
                for row in rows() {
                    div {
                        key: format!("{:?}", row),
                        onclick: {
                            let (s, n) = (row.store_id, row.node_id);
                            move || {
                                store.discussions_modal.set(false);
                                let pane = untracked(|| store.focused_pane.get());
                                store.link_open.set(Some(LinkOpen { value: format!("node_{s}_{n}"), store_id: s, node_id: n, anchor: None, pane: Some(pane) }));
                            }
                        },
                        {host_row_static(__scope, store, row.clone())}
                    }
                }
            }
        }
    }
}

/// A row of the unread list: as a host's row, with what it is on.
fn host_row_static(__scope: &mut RenderScope, store: AppStore, row: DiscussionRow) -> NodeHandle {
    let on = store
        .get_node_signal(row.store_id, row.node_id)
        .and_then(|sig| untracked(|| sig.with(|n| n.attached_to)))
        .map(|host| format!(" · on {}", store.display_label(row.store_id, host)))
        .unwrap_or_default();
    rsx! {
        div {
            class: "pimble-discussions__row",
            div {
                class: "pimble-discussions__topic",
                {row.topic.clone()}
                span { class: "pimble-discussions__unread", {format!("{} new", row.unread)} }
            }
            div {
                class: "pimble-discussions__latest",
                {format!("{}{on}", row.latest)}
            }
        }
    }
}
