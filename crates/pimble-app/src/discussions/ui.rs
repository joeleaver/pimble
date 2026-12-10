//! The discussion view's DOM (docs/DISCUSSIONS_CONTRACT.md sections 4-6): the
//! topic, the thread with its replies indented, each message's actions, the
//! message box with its emoji picker. Rendered once per pane slot; a message
//! is keyed by its id and what it shows, so only a message that changed is
//! built again. The lists of discussions on a node are [`super::hosts`].

use std::hash::{Hash, Hasher};

use super::*;

/// The emoji the picker offers (contract section 5: emoji are plain Unicode).
pub(super) const EMOJI: [&str; 40] = [
    "👍", "👎", "😀", "😂", "🙂", "😉", "😍", "🤔", "😮", "😢", "😡", "🙏", "👏", "🙌", "💪", "👀", "🎉", "🔥", "✅", "❌",
    "❓", "❗", "💡", "⭐", "❤️", "💯", "🚀", "📌", "📎", "📅", "⏰", "✏️", "📝", "📷", "🔗", "🤝", "👋", "☕", "🍕", "🌱",
];

thread_local! {
    /// Each slot's message boxes: (document key, node id), for focusing them.
    static BOXES: RefCell<HashMap<(Slot, usize), (u64, u64)>> = RefCell::new(HashMap::new());
}

pub(super) fn box_index(which: Composer) -> usize {
    match which {
        Composer::New => 0,
        Composer::Edit => 1,
        Composer::Topic => 2,
    }
}

pub(super) fn box_class(which: Composer) -> &'static str {
    match which {
        Composer::New => "textarea.pimble-discussion__input",
        Composer::Edit => "textarea.pimble-discussion__edit-input",
        Composer::Topic => "input.pimble-discussion__topic",
    }
}

/// Put the keyboard in one of a slot's message boxes once it shows.
pub(crate) fn focus_composer(slot: Slot, which: Composer) {
    let Some(store) = APP.with(Cell::get) else { return };
    begin_composing(store, slot, which);
    PRESS_IN_BOX.with(|p| p.set(false));
    // The edit box is built when its message is drawn again, a turn or two
    // after the click that asked for it: ask once it is there.
    // Armed by no component: a click on Edit rebuilds the message it is in,
    // and a timer owned by that button would go with it.
    let delay = if which == Composer::Edit { 30 } else { 0 };
    rinch::core::reactive::unowned(|| {
        set_timeout(delay, move || {
            if let Some((doc_key, node)) = BOXES.with(|b| b.borrow().get(&(slot, box_index(which))).copied()) {
                rinch::core::request_focus(doc_key, node);
            }
        })
    });
    #[cfg(not(feature = "native"))]
    {
        use wasm_bindgen::JsCast;
        let selector = box_class(which);
        rinch::core::reactive::unowned(|| set_timeout(delay + 40, move || {
            let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
            let Ok(list) = document.query_selector_all(selector) else { return };
            for i in 0..list.length() {
                let Some(el) = list.get(i).and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) else { continue };
                if el.offset_width() > 0 {
                    let _ = el.focus();
                    return;
                }
            }
        }));
    }
    #[cfg(feature = "native")]
    let _ = box_class(which);
}

pub(super) fn read_only(store: AppStore, slot: Slot) -> bool {
    let held = match slot {
        Slot::Pane(pane) => store.pane(pane).discussion.get().map(|e| (e.store_id, e.node_id)),
        Slot::Inline(_, s, n) => Some((s, n)),
    };
    held.is_some_and(|(s, n)| !store.node_access_tracked(s, n).allows_write())
}

/// Pane `pane`'s discussion view. Rendered once per pane slot.
pub(crate) fn render_discussion(__scope: &mut RenderScope, store: AppStore, pane: PaneId) -> NodeHandle {
    let state = store.pane(pane);
    discussion_view(__scope, store, Slot::Pane(pane), state.discussion_ui, move || state.show_discussion.get())
}

/// A discussion's view in `slot`: the topic, the thread, the message box.
pub(super) fn discussion_view(__scope: &mut RenderScope, store: AppStore, slot: Slot, ui: DiscussionUi, shown: impl Fn() -> bool + 'static) -> NodeHandle {
    let inline = matches!(slot, Slot::Inline(..));
    let shown = std::rc::Rc::new(shown);

    // The topic line follows the node's title, except while it is typed in.
    let _ = rinch::Effect::new(move || {
        let title = topic_of(store, slot);
        let typing = untracked(|| COMPOSING.with(Cell::get)) == Some((slot, Composer::Topic));
        if !typing {
            ui.topic.set(title);
        }
    });

    let topic = rsx! {
        input {
            class: "pimble-discussion__topic",
            placeholder: "Topic",
            value: move || ui.topic.get(),
            oninput: move |v: String| ui.topic.set(v),
            onkeydown: move |k: &rinch::core::KeyEventData| crate::discussions::composer_key(store, slot, Composer::Topic, &k.key, k.shift),
            onmousedown: move || {
                crate::pane_view::press_in_view();
                begin_composing(store, slot, Composer::Topic)
            },
        }
    };
    BOXES.with(|b| b.borrow_mut().insert((slot, 2), (topic.doc_key(), topic.node_id().0)));

    let input = rsx! {
        textarea {
            class: "pimble-discussion__input",
            placeholder: "Write a message",
            rows: "3",
            value: move || ui.draft.get(),
            oninput: move |v: String| ui.draft.set(v),
            onkeydown: move |k: &rinch::core::KeyEventData| crate::discussions::composer_key(store, slot, Composer::New, &k.key, k.shift),
            onmousedown: move || {
                crate::pane_view::press_in_view();
                begin_composing(store, slot, Composer::New)
            },
        }
    };
    BOXES.with(|b| b.borrow_mut().insert((slot, 0), (input.doc_key(), input.node_id().0)));
    let picker = emoji_picker(__scope, store, slot, ui, Composer::New);
    // Inline: a link to open the discussion in a pane of its own.
    let open_link = inline.then(|| {
        rsx! {
            button {
                class: "pimble-discussion__head-button",
                title: "Open this discussion beside the text",
                onclick: move || {
                    if let Slot::Inline(pane, s, n) = slot {
                        open_beside(store, pane, s, n);
                    }
                },
                "Open"
            }
        }
    });

    rsx! {
        div {
            class: if inline { "pimble-discussion pimble-discussion--inline" } else { "pimble-discussion" },
            style: {
                let shown = shown.clone();
                move || if shown() { "" } else { "display: none;" }
            },
            div {
                class: "pimble-discussion__head",
                {topic}
                {open_link}
                if ui.resolved.get().is_some() {
                    button { class: "pimble-discussion__head-button", disabled: {move || read_only(store, slot)}, onclick: move || resolve(store, slot, true), "Reopen" }
                } else {
                    button { class: "pimble-discussion__head-button", title: "Close this discussion", disabled: {move || read_only(store, slot)}, onclick: move || resolve(store, slot, false), "Resolve" }
                }
            }
            if let Some(resolved) = ui.resolved.get() {
                div { class: "pimble-discussion__resolved", {resolved} }
            }
            if let Some(message) = ui.message.get() {
                div { class: "pimble-discussion__message", {message} }
            }
            div {
                class: "pimble-discussion__thread",
                if ui.messages.get().is_empty() {
                    div { class: "pimble-discussion__empty", "No messages yet. Write the first one below." }
                }
                for (i, m) in ui.messages.get().into_iter().enumerate() {
                    div {
                        key: message_key(&m, ui.editing.get().as_deref() == Some(m.id.as_str())),
                        // Where what is new begins (contract section 8).
                        if m.fresh && ui.messages.with(|all| all.iter().position(|m| m.fresh) == Some(i)) {
                            div {
                                class: "pimble-discussion__new",
                                {move || {
                                    let n = ui.messages.with(|all| all.iter().filter(|m| m.fresh).count());
                                    format!("{n} new")
                                }}
                            }
                        }
                        {message_node(__scope, store, slot, ui, m.clone())}
                    }
                }
            }
            if ui.hidden.get() > 0 {
                div {
                    class: "pimble-discussion__deleted",
                    button {
                        class: "pimble-discussion__link-button",
                        onclick: move || show_all(store, slot),
                        {move || format!("Show all {} messages", ui.hidden.get() + 1)}
                    }
                }
            }
            if !ui.deleted.get().is_empty() {
                div {
                    class: "pimble-discussion__deleted",
                    button {
                        class: "pimble-discussion__link-button",
                        onclick: move || ui.show_deleted.update(|v| *v = !*v),
                        {move || format!("{} deleted message{}", ui.deleted.get().len(), if ui.deleted.get().len() == 1 { "" } else { "s" })}
                    }
                    if ui.show_deleted.get() {
                        for (id, text) in ui.deleted.get() {
                            div {
                                key: id.clone(),
                                class: "pimble-discussion__deleted-row",
                                span { class: "pimble-discussion__deleted-text", {text.clone()} }
                                button {
                                    class: "pimble-discussion__link-button",
                                    disabled: {move || read_only(store, slot)},
                                    onclick: {
                                        let id = id.clone();
                                        move || restore_message(store, slot, &id)
                                    },
                                    "Put Back"
                                }
                            }
                        }
                    }
                }
            }
            div {
                class: "pimble-discussion__composer",
                style: {move || if read_only(store, slot) { "display: none;" } else { "" }},
                if let Some((_, who)) = ui.replying_to.get() {
                    div {
                        class: "pimble-discussion__replying",
                        {format!("Replying to {who}")}
                        button { class: "pimble-discussion__link-button", title: "Not a reply", onclick: move || ui.replying_to.set(None), "×" }
                    }
                }
                {input}
                // The people an `@` at the end of the box can mention
                // (docs/NOTIFICATIONS_CONTRACT.md section 1): a click, Tab or
                // Enter picks one.
                div {
                    class: "pimble-discussion__mention-offers",
                    style: {move || if crate::mentions::box_offers(store, slot, ui).is_empty() { "display: none;" } else { "" }},
                    for person in crate::mentions::box_offers(store, slot, ui) {
                        button {
                            key: person.user_id.clone(),
                            class: "pimble-discussion__mention-offer",
                            onclick: {
                                let person = person.clone();
                                move || {
                                    crate::mentions::box_pick(ui, &person);
                                    focus_composer(slot, Composer::New);
                                }
                            },
                            {format!("@{}", person.name)}
                        }
                    }
                }
                div {
                    class: "pimble-discussion__composer-row",
                    button {
                        class: "pimble-discussion__emoji-button",
                        title: "Emoji",
                        onclick: move || ui.emoji.update(|e| *e = if *e == Some(Composer::New) { None } else { Some(Composer::New) }),
                        "🙂"
                    }
                    span { class: "pimble-discussion__hint", "Enter sends · Shift+Enter: new line" }
                    button { class: "pimble-discussion__send", onclick: move || post(store, slot), "Send" }
                }
                {picker}
            }
            div {
                class: "pimble-discussion__read-only",
                style: {move || if read_only(store, slot) { "" } else { "display: none;" }},
                {pimble_core::StoreAccess::READ_ONLY_REFUSAL.to_string()}
            }
        }
    }
}

pub(super) fn message_key(m: &MessageView, editing: bool) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    format!("{m:?}").hash(&mut h);
    editing.hash(&mut h);
    format!("{}:{:x}", m.id, h.finish())
}

pub(super) fn emoji_picker(__scope: &mut RenderScope, _store: AppStore, slot: Slot, ui: DiscussionUi, which: Composer) -> NodeHandle {
    let buttons: Vec<NodeHandle> = EMOJI
        .iter()
        .map(|e| {
            let e = *e;
            rsx! {
                button {
                    class: "pimble-discussion__emoji",
                    onclick: move || {
                        let target = if which == Composer::New { ui.draft } else { ui.edit_text };
                        target.update(|t| t.push_str(e));
                        ui.emoji.set(None);
                        focus_composer(slot, which);
                    },
                    {e.to_string()}
                }
            }
        })
        .collect();
    rsx! {
        div {
            class: "pimble-discussion__emoji-picker",
            style: {move || if ui.emoji.get() == Some(which) { "" } else { "display: none;" }},
            {buttons}
        }
    }
}

/// A message's text: its spans, each bold, italic or a link as it is. A
/// mention shows `@` and the name its person goes by in the discussion's
/// share now, greyed when they can no longer open it
/// (docs/NOTIFICATIONS_CONTRACT.md section 1); `discussion` is the
/// discussion's node, whose share that is.
pub(super) fn body_node(__scope: &mut RenderScope, store: AppStore, discussion: Option<(pimble_core::StoreId, pimble_core::NodeId)>, spans: &[Span]) -> NodeHandle {
    let body = pimble_discussion::Body { spans: spans.to_vec() };
    let mut mentions = body.mentions().into_iter();
    // The href of the mention being drawn: its other spans are drawn with it.
    let mut drawn: Option<String> = None;
    let parts: Vec<NodeHandle> = spans
        .iter()
        .filter_map(|span| {
            let href = span.link.as_deref().filter(|h| pimble_core::mention::parse_href(h).is_some());
            match href {
                Some(href) if drawn.as_deref() == Some(href) => return None,
                Some(href) => drawn = Some(href.to_string()),
                None => drawn = None,
            }
            let mention = href.and_then(|_| mentions.next());
            Some((span, mention))
        })
        .map(|(span, mention)| {
            if let Some(mention) = mention {
                let (name, gone) = match discussion {
                    Some((s, n)) => crate::mentions::shown(store, s, n, &mention),
                    None => (mention.name.clone(), false),
                };
                let class = if gone { "pimble-discussion__mention pimble-discussion__mention--gone" } else { "pimble-discussion__mention" };
                let tip = if gone { format!("{} can no longer open this discussion", mention.name) } else { format!("A mention of {name}") };
                return rsx! { span { class: class, title: tip, {format!("@{name}")} } };
            }
            let mut style = String::new();
            if span.bold {
                style.push_str("font-weight: 600;");
            }
            if span.italic {
                style.push_str("font-style: italic;");
            }
            let text = span.text.clone();
            match span.link.clone() {
                Some(href) => {
                    let tip = crate::links::tooltip_target(store, &href);
                    rsx! {
                    span {
                        class: "pimble-discussion__a",
                        style: style,
                        title: tip,
                        onclick: move || { crate::links::follow_href(store, &href); },
                        {text}
                    }
                    }
                }
                None => rsx! { span { style: style, {text} } },
            }
        })
        .collect();
    rsx! { div { class: "pimble-discussion__body", {parts} } }
}

pub(super) fn message_node(__scope: &mut RenderScope, store: AppStore, slot: Slot, ui: DiscussionUi, m: MessageView) -> NodeHandle {
    let editing = untracked(|| ui.editing.get()).as_deref() == Some(m.id.as_str());
    let indent_level = m.indent;
    let indent = format!("margin-left: {}px;", m.indent * 22);
    let (author, agent, at, when) = (m.author.clone(), m.agent, m.at.clone(), m.when.clone());
    let (edited, deleted, own, fresh) = (m.edited && !m.deleted, m.deleted, m.own, m.fresh);
    let replying = m.replying_to.clone().map(|to| format!("replying to {to}"));
    let author_node = (!author.is_empty()).then(|| rsx! { span { class: "pimble-discussion__author", {author} } });
    let agent_node = agent.then(|| rsx! { span { class: "pimble-discussion__agent", "agent" } });
    let edited_node = edited.then(|| rsx! { span { class: "pimble-discussion__edited", "edited" } });
    let replying_node = replying.map(|text| rsx! { span { class: "pimble-discussion__to", {text} } });
    let meta = rsx! {
        div {
            class: "pimble-discussion__meta",
            {author_node}
            {agent_node}
            span { class: "pimble-discussion__when", title: at, {when} }
            {edited_node}
            {replying_node}
        }
    };
    let content = if deleted {
        rsx! { div { class: "pimble-discussion__body pimble-discussion__body--deleted", "Message deleted" } }
    } else if editing {
        let edit = rsx! {
            textarea {
                class: "pimble-discussion__edit-input",
                rows: "3",
                value: move || ui.edit_text.get(),
                oninput: move |v: String| ui.edit_text.set(v),
                onkeydown: move |k: &rinch::core::KeyEventData| crate::discussions::composer_key(store, slot, Composer::Edit, &k.key, k.shift),
                onmousedown: move || {
                    crate::pane_view::press_in_view();
                    begin_composing(store, slot, Composer::Edit)
                },
            }
        };
        BOXES.with(|b| b.borrow_mut().insert((slot, 1), (edit.doc_key(), edit.node_id().0)));
        let picker = emoji_picker(__scope, store, slot, ui, Composer::Edit);
        rsx! {
            div {
                class: "pimble-discussion__editing",
                {edit}
                div {
                    class: "pimble-discussion__composer-row",
                    button {
                        class: "pimble-discussion__emoji-button",
                        title: "Emoji",
                        onclick: move || ui.emoji.update(|e| *e = if *e == Some(Composer::Edit) { None } else { Some(Composer::Edit) }),
                        "🙂"
                    }
                    span { class: "pimble-discussion__hint", "Enter saves · Escape cancels" }
                    button { class: "pimble-discussion__link-button", onclick: move || cancel_edit(store, slot), "Cancel" }
                    button { class: "pimble-discussion__send", onclick: move || save_edit(store, slot), "Save" }
                }
                {picker}
            }
        }
    } else {
        body_node(__scope, store, crate::discussions::held_by(slot), &m.spans)
    };
    let (reply_id, edit_id, delete_id) = (m.id.clone(), m.id.clone(), m.id.clone());
    let mine = own.then(|| {
        rsx! {
            span {
                class: "pimble-discussion__actions",
                button { class: "pimble-discussion__link-button", onclick: move || begin_edit(store, slot, &edit_id), "Edit" }
                button { class: "pimble-discussion__link-button", onclick: move || delete_message(store, slot, &delete_id), "Delete" }
            }
        }
    });
    let actions = (!deleted && !editing).then(|| {
        rsx! {
            div {
                class: "pimble-discussion__actions",
                style: {move || if read_only(store, slot) { "display: none;" } else { "" }},
                button { class: "pimble-discussion__link-button", onclick: move || reply_to(store, slot, &reply_id), "Reply" }
                {mine}
            }
        }
    });
    rsx! {
        div {
            class: match (indent_level > 0, fresh) {
                (true, true) => "pimble-discussion__msg pimble-discussion__msg--reply pimble-discussion__msg--fresh",
                (true, false) => "pimble-discussion__msg pimble-discussion__msg--reply",
                (false, true) => "pimble-discussion__msg pimble-discussion__msg--fresh",
                (false, false) => "pimble-discussion__msg",
            },
            style: indent,
            {meta}
            {content}
            {actions}
        }
    }
}
