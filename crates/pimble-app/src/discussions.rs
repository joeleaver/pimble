//! Discussions (docs/DISCUSSIONS_CONTRACT.md, wave 1): threaded conversations
//! in a discussion node's own document, shown in a pane instead of the
//! editor, on the desktop and in the browser from this one module.
//!
//! A pane showing a discussion holds the node's document ([`Session`]), the
//! way a sheet pane does: it opens from the backend's answer with the node
//! (or the lists' copy, [`copies`]), reconciles with
//! the server, takes peers' updates, and sends every edit it makes through
//! `applyEdit` as an ordinary yrs update. Every change, local or remote,
//! reads the thread again (`pimble_discussion`) and hands it to the view as
//! plain values ([`MessageView`]).
//!
//! A discussion on a node is an attachment of it (contract section 1): it is
//! in no list, so the explorer never shows it as a row. The node's pane
//! lists its discussions under its content ([`hosts::render_host_panel`]), from
//! `AppStore::attachments`, which `ListAttachments` fills; the row shows how
//! many there are.

mod copies;
mod create;
mod hosts;
mod listed;
pub(crate) mod margin;
mod model;
mod session;
mod ui;
mod writing;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

use pimble_core::{node_types, Node, NodeId, StoreId};
use pimble_crdt::NodeDoc;
use pimble_discussion::{Author, Body, Discussion, DiscussionSnapshot, Span, Stamp};
use rinch::prelude::*;

use crate::panes::PaneId;
use crate::protocol::{BackendCommand, NodeInit};
use crate::state::{ActiveEdit, AppStore, LinkOpen};

pub(crate) use copies::*;
pub(crate) use create::*;
pub(crate) use listed::*;
pub use model::*;
pub(crate) use session::*;
pub(crate) use hosts::{register, render_host_panel, render_unread_modal};
pub(crate) use ui::render_discussion;
pub(crate) use writing::*;

/// How deep replies are indented before they are shown flat, with whom
/// they reply to (Joe, 2026-10-21).
pub const MAX_INDENT: usize = 5;

// ── Where a discussion is shown ─────────────────────────────────────────

/// Where a discussion's document is held and shown: a pane showing the
/// discussion node, or a discussion shown inline in a pane's text (an
/// `embed` atom, docs/DISCUSSIONS_CONTRACT.md section 6), one per atom's node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Slot {
    Pane(PaneId),
    Inline(PaneId, StoreId, NodeId),
}

impl Slot {
    pub fn pane(self) -> PaneId {
        match self {
            Slot::Pane(p) | Slot::Inline(p, _, _) => p,
        }
    }
}

// ── Reading the thread ──────────────────────────────────────────────────

/// "just now", "5 min ago", "3 h ago", "Oct 21": how long ago `at` was.
pub(crate) fn ago(at: &str, now_ms: f64) -> String {
    let Ok(then) = chrono::DateTime::parse_from_rfc3339(at) else { return String::new() };
    let seconds = ((now_ms - then.timestamp_millis() as f64) / 1000.0).max(0.0) as i64;
    match seconds {
        0..=59 => "just now".to_string(),
        60..=3599 => format!("{} min ago", seconds / 60),
        3600..=86_399 => format!("{} h ago", seconds / 3600),
        _ => then.format("%b %-d, %Y").to_string(),
    }
}

/// The thread as the view shows it, from a snapshot.
pub(crate) fn views_of(snap: &DiscussionSnapshot, me: Option<&Author>, now_ms: f64, fresh: &HashSet<String>) -> Vec<MessageView> {
    let named = !snap.authors().is_empty();
    let name_of = |id: &str| -> String {
        snap.message(id)
            .map(|m| match &m.author {
                Some(a) if !a.name.is_empty() => a.name.clone(),
                _ => preview(&m.body, 24),
            })
            .unwrap_or_default()
    };
    snap.thread()
        .into_iter()
        .map(|item| {
            let m = &snap.messages[item.index];
            let indent = item.depth.min(MAX_INDENT);
            let replying_to = if item.waiting {
                Some("a message not here yet".to_string())
            } else if item.depth > MAX_INDENT {
                m.reply_to.as_deref().map(name_of)
            } else {
                None
            };
            let own = match (&m.author, me) {
                (None, _) => true,
                (Some(a), Some(me)) => a.id == me.id,
                (Some(_), None) => false,
            };
            MessageView {
                id: m.id.clone(),
                indent,
                replying_to,
                author: if named { m.author.as_ref().map(|a| a.name.clone()).unwrap_or_else(|| "Someone".into()) } else { String::new() },
                agent: m.author.as_ref().is_some_and(Author::is_agent),
                own,
                when: ago(&m.created, now_ms),
                at: m.created.clone(),
                spans: m.body.spans.clone(),
                deleted: m.deleted_at.is_some(),
                edited: m.edited.is_some(),
                fresh: fresh.contains(&m.id) && !own,
            }
        })
        .collect()
}

/// The first `n` characters of a body, on one line.
fn preview(body: &Body, n: usize) -> String {
    let text = body.text().replace('\n', " ");
    if text.chars().count() > n {
        text.chars().take(n).collect::<String>() + "…"
    } else {
        text
    }
}

/// Every slot reads its discussion again (read state came from another device).
pub(crate) fn recompute_all(store: AppStore) {
    let slots: Vec<Slot> = SESSIONS.with(|s| s.borrow().keys().copied().collect());
    for slot in slots {
        recompute(store, slot);
    }
    crate::boards::pins_changed(store);
}

/// Read `slot`'s discussion again into its view.
pub(crate) fn recompute(store: AppStore, slot: Slot) {
    let Some((snap, store_id, node_id)) = with_session(slot, |s| (s.discussion.read(), s.store_id, s.node_id)) else { return };
    let snap = relabel(snap, &crate::shares::Names::of(store, store_id, node_id));
    let Some(ui) = ui_of(store, slot) else { return };
    let now = crate::boards::now_ms();
    let me = author();
    let unread = crate::personal::with(|p| p.unread(&store_id.to_string(), &node_id.to_string(), &snap, me.as_ref().map(|a| a.id.as_str())));
    let fresh = with_session(slot, |s| {
        s.fresh.extend(unread.iter().cloned());
        s.fresh.clone()
    })
    .unwrap_or_default();
    if !unread.is_empty() {
        mark_soon(store, slot);
    }
    let mut views = views_of(&snap, me.as_ref(), now, &fresh);
    let collapsed = snap.resolved.is_some() && !untracked(|| ui.show_all.get()) && views.len() > 1;
    ui.hidden.set(if collapsed { views.len() - 1 } else { 0 });
    if collapsed {
        views.truncate(1);
    }
    ui.messages.set(views);
    ui.resolved.set(snap.resolved.as_ref().map(|r| {
        let by = r.by.as_ref().map(|a| format!(" by {}", a.name)).unwrap_or_default();
        format!("Resolved{by}, {}", ago(&r.at, now))
    }));
    ui.deleted.set(snap.deleted().into_iter().map(|m| (m.id.clone(), preview(&m.body, 60))).collect());
}

/// Whether `slot` is on screen: a pane the tiling shows, holding its
/// discussion; or an inline discussion (shown while its atom is).
fn slot_visible(store: AppStore, slot: Slot) -> bool {
    match slot {
        Slot::Pane(p) => untracked(|| store.pane(p).show_discussion.get() && store.tiling.with(|t| t.rect_of(p).is_some())),
        Slot::Inline(p, ..) => untracked(|| store.pane(p).show_editor.get() && store.tiling.with(|t| t.rect_of(p).is_some())),
    }
}

/// What `slot` shows unread counts as read once it has been on screen for
/// about a second (contract section 8).
fn mark_soon(store: AppStore, slot: Slot) {
    let already = with_session(slot, |s| std::mem::replace(&mut s.marking, true)).unwrap_or(true);
    if already {
        return;
    }
    rinch::core::reactive::unowned(|| {
        set_timeout(1000, move || {
            with_session(slot, |s| s.marking = false);
            if !slot_visible(store, slot) {
                return;
            }
            let Some((snap, store_id, node_id)) = with_session(slot, |s| (s.discussion.read(), s.store_id, s.node_id)) else { return };
            let me = author();
            let changed = crate::personal::with(|p| {
                let (s, n) = (store_id.to_string(), node_id.to_string());
                let unread = p.unread(&s, &n, &snap, me.as_ref().map(|a| a.id.as_str()));
                p.mark_read(&s, &n, &snap, &unread)
            });
            if changed {
                crate::personal::changed(store);
                crate::boards::pins_changed(store);
            }
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-10-21T12:00:00.000Z";

    fn now_ms() -> f64 {
        chrono::DateTime::parse_from_rfc3339(NOW).unwrap().timestamp_millis() as f64
    }

    #[test]
    fn ago_reads_like_a_person() {
        assert_eq!(ago("2026-10-21T11:59:30.000Z", now_ms()), "just now");
        assert_eq!(ago("2026-10-21T11:55:00.000Z", now_ms()), "5 min ago");
        assert_eq!(ago("2026-10-21T09:00:00.000Z", now_ms()), "3 h ago");
        assert_eq!(ago("2026-10-01T09:00:00.000Z", now_ms()), "Oct 1, 2026");
    }

    #[test]
    fn deep_replies_are_shown_flat_with_whom_they_answer() {
        let d = Discussion::standalone();
        {
            use yrs::updates::decoder::Decode;
            use yrs::Transact;
            d.doc().transact_mut().apply_update(yrs::Update::decode_v1(&pimble_discussion::new_content(None)).unwrap()).unwrap();
        }
        let alice = Author::new("a", "Alice");
        let bob = Author::new("b", "Bob");
        let mut parent: Option<String> = None;
        for i in 0..8 {
            let who = if i % 2 == 0 { &alice } else { &bob };
            let at = format!("2026-10-21T11:0{i}:00.000Z");
            let id = d.edit(|t| t.post(Stamp::new(Some(who), &at), parent.as_deref(), &Body::plain(format!("m{i}")))).into_result().unwrap().0;
            parent = Some(id);
        }
        let views = views_of(&d.read(), Some(&alice), now_ms(), &HashSet::new());
        assert_eq!(views.iter().map(|v| v.indent).collect::<Vec<_>>(), vec![0, 1, 2, 3, 4, 5, 5, 5]);
        assert_eq!(views[6].replying_to.as_deref(), Some("Bob"));
        assert!(views[0].own && !views[1].own, "Alice's are hers, Bob's are not");
        assert_eq!(views[1].author, "Bob");
    }

    #[test]
    fn a_row_names_the_latest_message() {
        let d = Discussion::standalone();
        {
            use yrs::updates::decoder::Decode;
            use yrs::Transact;
            d.doc().transact_mut().apply_update(yrs::Update::decode_v1(&pimble_discussion::new_content(None)).unwrap()).unwrap();
        }
        let mut doc = NodeDoc::new();
        doc.apply_update(&pimble_discussion::new_content(None)).unwrap();
        let alice = Author::new("a", "Alice");
        Discussion::of_node(&doc).edit(|t| t.post(Stamp::new(Some(&alice), "2026-10-21T11:55:00.000Z"), None, &Body::plain("first thoughts"))).into_result().unwrap();
        let listed = Listed { title: String::new(), snap: Discussion::of_node(&doc).read() };
        let row = row_of(StoreId::new(), NodeId::new(), Some(&listed), now_ms());
        assert_eq!(row.topic, "first thoughts", "an empty topic shows the first message");
        assert_eq!(row.count, 1);
        assert_eq!(row.latest, "Alice: first thoughts");
        assert_eq!(row.when, "5 min ago");
    }

    /// The lists read a discussion from their own copy (no row holds its
    /// document): taken from the backend's answer, following a peer's
    /// update while no view holds it, and gone with its store.
    #[test]
    fn the_lists_copy_follows_a_peer_and_goes_with_its_store() {
        use pimble_discussion::{Author, Body, Stamp};
        let store = AppStore::new();
        let store_id = StoreId::new();
        let mut node = pimble_core::Node::new(pimble_core::node_types::DISCUSSION);
        node.metadata.title = "Roof".to_string();
        let mut doc = NodeDoc::new();
        doc.apply_update(&pimble_discussion::new_content(None)).unwrap();
        let alice = Author::new("alice", "Alice");
        let post = |doc: &NodeDoc, at: &str, text: &str| {
            let before = doc.state_vector();
            Discussion::of_node(doc).edit(|t| t.post(Stamp::new(Some(&alice), at), None, &Body::plain(text))).into_result().unwrap();
            doc.diff_since(&before).unwrap()
        };
        post(&doc, NOW, "look at this");
        node.content = doc.save();
        take(store, store_id, &node);
        let count = || untracked(|| listed(store, store_id, node.id)).map(|l| (l.title, l.snap.messages.len()));
        assert_eq!(count(), Some(("Roof".to_string(), 1)), "the answer's document is the list's");

        let update = post(&doc, "2026-10-21T12:01:00.000Z", "and this");
        apply_remote(store, store_id, node.id, &update);
        assert_eq!(count(), Some(("Roof".to_string(), 2)), "a peer's message is merged into the copy");

        forget_store(store, store_id);
        assert_eq!(count(), None, "the store closed: nothing is kept");
    }
}
