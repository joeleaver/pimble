//! The Inbox (docs/NOTIFICATIONS_CONTRACT.md sections 4 to 6): the notices
//! this person has received — mentions of them, replies to them and others'
//! changes to notes they watch (`crate::watches`) — shown
//! as they arrive in an operating-system notification (`crate::notice_show`),
//! listed in View > "Inbox..." newest first with the unread on top, and
//! counted in the status bar. Opening one opens the note at the mention (or
//! the discussion), marks it read in the personal document so it clears on
//! the person's other devices, and acknowledges it to the accounts service.
//!
//! The server holds the notices (it drains the account's inbox and opens
//! them); this is only how they are shown.

use pimble_core::{NodeId, StoreId};
use pimble_rpc::{Notice, NoticeKind};
use rinch::prelude::*;

use crate::protocol::{BackendCommand, NoteName};
use crate::state::{AppStore, LinkOpen};

/// The line a notice is shown under: who, and what they did.
pub fn title_of(notice: &Notice) -> String {
    let who = if notice.from_name.trim().is_empty() { "Someone" } else { notice.from_name.trim() };
    match (notice.kind, notice.discussion.is_some()) {
        (NoticeKind::Mention, false) => format!("{who} mentioned you"),
        (NoticeKind::Mention, true) => format!("{who} mentioned you in a discussion"),
        (NoticeKind::Reply, _) => format!("{who} replied in a discussion"),
        (NoticeKind::Watch, _) => pimble_core::watch::watch_title(who, notice.count),
    }
}

/// What the system's notification says under the title: the words around a
/// mention or of a reply, or where a watch notice's change is
/// ([`where_of`]).
pub(crate) fn body_of(store: AppStore, notice: &Notice) -> String {
    match notice.kind {
        NoticeKind::Watch => untracked(|| where_of(store, notice.kind, (notice.store, notice.node))).unwrap_or_default(),
        _ => notice.snippet.clone(),
    }
}

/// Where a watch notice's change is when this device cannot read the note
/// it names.
const UNNAMED_NOTE: &str = "A note you watch";

/// Where a notice points, the one wording for the Inbox's line and the
/// system's notification: the note's name (the accounts service never knows
/// it; this device's own documents do, [`ask_for_names`]), or for a watch
/// notice whose note this device cannot read, [`UNNAMED_NOTE`]; tracked.
pub(crate) fn where_of(store: AppStore, kind: NoticeKind, (store_id, node_id): (StoreId, NodeId)) -> Option<String> {
    name_of(store, store_id, node_id).or_else(|| (kind == NoticeKind::Watch).then(|| UNNAMED_NOTE.to_string()))
}

/// The name of a note a notice names, as the explorer shows it: from the
/// note itself when a view holds it (so a rename shows), else as this
/// device read it for the notice ([`named`], read again when the note
/// changes, [`note_changed`]); tracked, so the Inbox's line fills in when
/// it arrives.
pub(crate) fn name_of(store: AppStore, store_id: StoreId, node_id: NodeId) -> Option<String> {
    if let Some(node) = store.node_data.with(|map| map.get(&(store_id, node_id)).copied()) {
        return Some(node.with(crate::state::entry_label));
    }
    store.notice_names.with(|names| names.get(&(store_id, node_id)).map(|name| name.label.clone()))
}

/// How long a name asked for is waited on before it counts as unanswered
/// and the next notice or listing asks for it again (an answer can be lost
/// with nothing said: a command dropped while the connection went down).
const NAME_ANSWER_WAIT_MS: f64 = 30_000.0;

thread_local! {
    /// The notes whose names were asked for and not answered yet, each with
    /// when it was asked, so a notice arriving meanwhile asks for none of
    /// them again ([`NAME_ANSWER_WAIT_MS`]).
    static ASKING: std::cell::RefCell<std::collections::HashMap<(StoreId, NodeId), f64>> = std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Whether the name of `key` is asked for and still waited on at `now_ms`.
fn is_asking(key: &(StoreId, NodeId), now_ms: f64) -> bool {
    ASKING.with(|asking| asking.borrow().get(key).is_some_and(|asked| now_ms - asked < NAME_ANSWER_WAIT_MS))
}

/// The app holds only the notes some view showed. A notice can name any
/// note of the person's stores (a watched note deep in a folder nobody
/// opened, on a device that never showed it), so the names of the ones it
/// neither holds, nor has named, nor is asking for already are read from
/// this device's documents (`BackendCommand::NameNodes`, the shared command
/// path on the desktop and in the browser), answered as names alone
/// (`NotesNamed`, [`named`]): nothing of the tree changes for them.
fn ask_for_names(store: AppStore, notices: &[Notice]) {
    let now = crate::text_boards::now_ms();
    let known = |key: &(StoreId, NodeId)| untracked(|| name_of(store, key.0, key.1)).is_some() || is_asking(key, now);
    let nodes = unnamed(notices.iter().map(|n| (n.store, n.node)), known);
    ask(store, nodes, now);
}

/// Ask for the names of `nodes` at `now_ms`, unless there are none.
fn ask(store: AppStore, nodes: Vec<(StoreId, NodeId)>, now_ms: f64) {
    if !nodes.is_empty() {
        ASKING.with(|asking| asking.borrow_mut().extend(nodes.iter().map(|key| (*key, now_ms))));
        store.send(BackendCommand::NameNodes { nodes });
    }
}

/// The names `NameNodes` read (`None` for a note this device cannot read):
/// the Inbox's lines fill in, and the notices waiting to say them go
/// (`crate::notice_show::names_arrived`). One not read is asked again with
/// the next listing (its store may be open by then).
pub(crate) fn named(store: AppStore, names: Vec<((StoreId, NodeId), Option<NoteName>)>) {
    let notes: Vec<(StoreId, NodeId)> = names.iter().map(|(key, _)| *key).collect();
    ASKING.with(|asking| {
        let mut asking = asking.borrow_mut();
        for key in &notes {
            asking.remove(key);
        }
    });
    let read: Vec<((StoreId, NodeId), NoteName)> = names.into_iter().filter_map(|(key, name)| Some((key, name?))).collect();
    if !read.is_empty() {
        store.notice_names.update(|held| held.extend(read));
    }
    crate::notice_show::names_arrived(store, &notes);
}

/// The answers to the names asked for may never come: the backend said an
/// error (which names no request) or the connection went down. Nothing is
/// waited on any more, so the next notice or listing asks again; a name
/// asked twice is answered twice, alike.
pub(crate) fn answers_lost() {
    ASKING.with(|asking| asking.borrow_mut().clear());
}

/// What changed in a note another client wrote to (`RemoteStoreChange`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoteChange {
    /// Its title or metadata: any name may have changed.
    Metadata,
    /// Its text alone: only a name read from the text may have changed.
    Text,
}

/// A note of `store_id` changed elsewhere (this window's own edits never
/// come here). The name read for a notice is not kept in step by any view,
/// so it is read again when it may have changed: a notice named the note,
/// no view holds it (then [`name_of`] reads the held node, which is in step
/// already), and the change can rename it (a text edit renames only a note
/// named by its text, `NoteName::follows_text`). A watched note someone is
/// typing in is read again only if it is named by its text.
pub(crate) fn note_changed(store: AppStore, store_id: StoreId, node_id: NodeId, change: NoteChange) {
    let key = (store_id, node_id);
    if untracked(|| store.node_data.with(|map| map.contains_key(&key))) {
        return;
    }
    let renames = untracked(|| {
        store.notice_names.with(|names| names.get(&key).is_some_and(|name| change == NoteChange::Metadata || name.follows_text))
    });
    let now = crate::text_boards::now_ms();
    if renames && !is_asking(&key, now) {
        ask(store, vec![key], now);
    }
}

/// The notes in `named`, once each, that `known` says are not named yet.
fn unnamed(named: impl Iterator<Item = (StoreId, NodeId)>, known: impl Fn(&(StoreId, NodeId)) -> bool) -> Vec<(StoreId, NodeId)> {
    let mut seen = std::collections::HashSet::new();
    named.filter(|key| !known(key) && seen.insert(*key)).collect()
}

/// What the status bar says of the notices not opened yet, worded for what
/// it counts; `None` when there are none.
pub(crate) fn unread_line(mentions: usize, replies: usize, watches: usize) -> Option<String> {
    let total = mentions + replies + watches;
    let plural = |n: usize, one: &str, many: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
    Some(match (mentions, replies, watches) {
        (0, 0, 0) => return None,
        (_, 0, 0) => plural(mentions, "new mention", "new mentions"),
        (0, _, 0) => plural(replies, "new reply", "new replies"),
        (0, 0, _) => plural(watches, "change to a note you watch", "changes to notes you watch"),
        (_, _, 0) => format!("{total} new mentions and replies"),
        _ => plural(total, "new notice", "new notices"),
    })
}

/// The status bar's line for the notices not opened yet; tracked.
pub fn unread_status(store: AppStore) -> Option<String> {
    let notices = store.notices.get();
    let unread: Vec<&Notice> = notices.iter().filter(|n| !is_read(store, n)).collect();
    let of = |kind: NoticeKind| unread.iter().filter(|n| n.kind == kind).count();
    unread_line(of(NoticeKind::Mention), of(NoticeKind::Reply), of(NoticeKind::Watch))
}

/// Whether the person has opened `notice`, on any of their devices; tracked
/// on the personal document.
pub(crate) fn is_read(store: AppStore, notice: &Notice) -> bool {
    store.read_version.get();
    crate::personal::with(|p| p.notice_read(&notice.id))
}

/// How many notices wait unopened (the status bar's count); tracked.
pub fn unread_count(store: AppStore) -> usize {
    let notices = store.notices.get();
    notices.iter().filter(|n| !is_read(store, n)).count()
}

/// The notices as the Inbox lists them: unread first, then newest first;
/// tracked. Each with whether it was read, and apart, the time it came and
/// the note it names, which the row's live labels keep for themselves.
pub(crate) fn rows(store: AppStore) -> Vec<(Notice, bool, String, (NoticeKind, (StoreId, NodeId)))> {
    let mut rows: Vec<(Notice, bool, String, (NoticeKind, (StoreId, NodeId)))> = store.notices.get().into_iter().map(|n| {
        let read = is_read(store, &n);
        let (at, place) = (n.at.clone(), (n.kind, (n.store, n.node)));
        (n, read, at, place)
    }).collect();
    rows.sort_by(|(a, a_read, ..), (b, b_read, ..)| a_read.cmp(b_read).then_with(|| b.at.cmp(&a.at)));
    rows
}

/// The server's list arrived (at connect, or after the switch). A name
/// asked for on an earlier connection and never answered is asked again.
pub(crate) fn listed(store: AppStore, notices: Vec<Notice>, on: bool) {
    answers_lost();
    ask_for_names(store, &notices);
    store.notices.set(notices);
    store.notifications_on.set(on);
    open_wanted(store);
}

/// Wave 2's channels, as the server last heard them from the accounts
/// service; in the browser, this browser's push subscription follows them.
pub(crate) fn channels(store: AppStore, email: bool, push: bool, push_key: Option<String>) {
    store.notify_email.set(email);
    store.notify_push.set(push);
    // Nobody signed in lists no key: the server answers its empty list.
    let on = untracked(|| store.notifications_on.get());
    browser_push::follow(store, on && push, push_key);
}

/// The email fallback's switch (wave 2), for the account.
pub(crate) fn set_email(store: AppStore, on: bool) {
    store.notify_email.set(on);
    store.send(BackendCommand::SetNotificationChannels { email: Some(on), push: None });
}

/// Web push's switch (wave 2), for the account.
pub(crate) fn set_push(store: AppStore, on: bool) {
    store.notify_push.set(on);
    store.send(BackendCommand::SetNotificationChannels { email: None, push: Some(on) });
    if on {
        ask_permission();
    }
}

thread_local! {
    /// A notice to open once it is listed: the one a pushed notification
    /// that was clicked names (wave 2).
    static WANTED: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Open the notice `id` now if it is held, else as soon as it arrives.
pub fn open_when_held(store: AppStore, id: String) {
    WANTED.with(|w| *w.borrow_mut() = Some(id));
    open_wanted(store);
}

fn open_wanted(store: AppStore) {
    let Some(id) = WANTED.with(|w| w.borrow().clone()) else { return };
    let held = untracked(|| store.notices.with(|all| all.iter().find(|n| n.id == id).cloned()));
    if let Some(notice) = held {
        WANTED.with(|w| *w.borrow_mut() = None);
        open(store, &notice);
    }
}

/// A notice arrived: it heads the list, and unless it was opened already
/// (on another device) the system shows it.
pub(crate) fn received(store: AppStore, notice: Notice) {
    let fresh = untracked(|| store.notices.with(|all| !all.iter().any(|n| n.id == notice.id)));
    if !fresh {
        return;
    }
    ask_for_names(store, std::slice::from_ref(&notice));
    store.notices.update(|all| all.insert(0, notice.clone()));
    if WANTED.with(|w| w.borrow().as_deref() == Some(notice.id.as_str())) {
        open_wanted(store);
        return;
    }
    if untracked(|| is_read(store, &notice)) {
        return;
    }
    if crate::notice_show::notifies_here() {
        crate::notice_show::show(store, notice);
    } else {
        #[cfg(feature = "native")]
        crate::shown_notices::held_back(&notice.id);
    }
}

/// This window process took the tray over from one that quit
/// (`crate::tray::became_primary`): the notices that reached it while it
/// was not yet the primary, which the old one never showed and the person
/// has not opened, are shown now, each once (`crate::shown_notices`).
#[cfg(feature = "native")]
pub(crate) fn took_over(store: AppStore) {
    let held = untracked(|| store.notices.get());
    let unread = |id: &str| held.iter().find(|n| n.id == id).is_some_and(|n| !untracked(|| is_read(store, n)));
    for id in crate::shown_notices::take_over(unread) {
        if let Some(notice) = held.iter().find(|n| n.id == id) {
            crate::notice_show::show(store, notice.clone());
        }
    }
}

/// Open a notice: where it points, read everywhere, acknowledged.
pub fn open(store: AppStore, notice: &Notice) {
    let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    if crate::personal::with(|p| p.mark_notice_read(&notice.id, &at)) {
        crate::personal::changed(store);
    }
    store.send(BackendCommand::AcknowledgeNotices { ids: vec![notice.id.clone()] });
    store.discussions_modal.set(false);
    let pane = untracked(|| store.focused_pane.get());
    let (store_id, node_id, anchor) = target_of(notice);
    store.link_open.set(Some(LinkOpen { value: format!("node_{store_id}_{node_id}"), store_id, node_id, anchor, pane: Some(pane) }));
}

/// Where a notice opens: a discussion itself, or the note at the mention
/// (found by the words around it, as a deep link without a sticky index is).
pub(crate) fn target_of(notice: &Notice) -> (StoreId, NodeId, Option<pimble_core::Anchor>) {
    if let Some(discussion) = notice.discussion {
        return (notice.store, discussion, None);
    }
    let quote = notice.snippet.find('@').map(|at| notice.snippet[at..].trim_end_matches('…').to_string());
    (notice.store, notice.node, quote.filter(|q| !q.is_empty()).map(|q| pimble_core::Anchor::new(None, &q)))
}

/// Mark every notice read (the Inbox's "Mark All Read").
pub(crate) fn mark_all_read(store: AppStore) {
    let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let notices = untracked(|| store.notices.get());
    let ids: Vec<String> = notices.iter().map(|n| n.id.clone()).collect();
    let changed = crate::personal::with(|p| notices.iter().fold(false, |any, n| p.mark_notice_read(&n.id, &at) || any));
    if changed {
        crate::personal::changed(store);
    }
    if !ids.is_empty() {
        store.send(BackendCommand::AcknowledgeNotices { ids });
    }
}

/// The switch (section 6): for the whole account; off stops sending and
/// receiving and deletes what is queued.
pub(crate) fn set_on(store: AppStore, on: bool) {
    store.notifications_on.set(on);
    store.send(BackendCommand::SetNotifications { on });
    if on {
        ask_permission();
    }
}

/// View > "Inbox...": the notices, and the discussions with unread messages.
pub(crate) fn open_inbox(store: AppStore) {
    ask_permission();
    store.send(BackendCommand::ListNotices);
    crate::discussions::open_unread(store);
}

/// The browser asks the person once whether Pimble may show notifications,
/// from something they did (opening the Inbox, turning the switch on).
#[cfg(all(feature = "web", not(feature = "native")))]
fn ask_permission() {
    if web_sys::Notification::permission() == web_sys::NotificationPermission::Default {
        if let Ok(asked) = web_sys::Notification::request_permission() {
            // Allowed: the next listing subscribes this browser to pushes.
            wasm_bindgen_futures::spawn_local(async move {
                let _ = wasm_bindgen_futures::JsFuture::from(asked).await;
                if web_sys::Notification::permission() == web_sys::NotificationPermission::Granted {
                    if let Some(store) = browser_push::store() {
                        store.send(BackendCommand::ListNotices);
                    }
                }
            });
        }
    }
}

#[cfg(not(all(feature = "web", not(feature = "native"))))]
fn ask_permission() {}

// ── Web push in the browser (wave 2) ──────────────────────────────────────

/// This browser's push subscription (docs/NOTIFICATIONS_CONTRACT.md, wave 2),
/// made through hub.js (`PimbleHub.pushSubscribe`) and handed to the
/// browser's own server, which gives it to the accounts service under the
/// signed-in account and takes it back at sign-out. The service worker shows
/// what arrives (build/sw.template.js).
#[cfg(all(feature = "web", not(feature = "native")))]
pub mod browser_push {
    use super::*;
    use wasm_bindgen::{JsCast, JsValue};

    thread_local! {
        static STORE: std::cell::Cell<Option<AppStore>> = const { std::cell::Cell::new(None) };
        /// What was registered from this page: (key, endpoint).
        static REGISTERED: std::cell::RefCell<Option<(String, String)>> = const { std::cell::RefCell::new(None) };
    }

    pub(crate) fn store() -> Option<AppStore> {
        STORE.with(|s| s.get())
    }

    fn hub_call(name: &str, arg: Option<&JsValue>) -> Option<js_sys::Promise> {
        let window = web_sys::window()?;
        let hub = js_sys::Reflect::get(&window, &JsValue::from_str("PimbleHub")).ok().filter(|h| h.is_object())?;
        let f: js_sys::Function = js_sys::Reflect::get(&hub, &JsValue::from_str(name)).ok()?.dyn_into().ok()?;
        let answer = match arg {
            Some(arg) => f.call1(&hub, arg),
            None => f.call0(&hub),
        };
        answer.ok()?.dyn_into().ok()
    }

    fn field(value: &JsValue, name: &str) -> Option<String> {
        js_sys::Reflect::get(value, &JsValue::from_str(name)).ok()?.as_string()
    }

    /// Subscribed when `wanted` (notifications and push on, signed in) and the
    /// service sends pushes, unsubscribed otherwise.
    pub(crate) fn follow(store: AppStore, wanted: bool, push_key: Option<String>) {
        STORE.with(|s| s.set(Some(store)));
        match push_key.filter(|_| wanted) {
            Some(key) => {
                if web_sys::Notification::permission() != web_sys::NotificationPermission::Granted {
                    return;
                }
                if REGISTERED.with(|r| r.borrow().as_ref().is_some_and(|(k, _)| *k == key)) {
                    return;
                }
                let Some(promise) = hub_call("pushSubscribe", Some(&JsValue::from_str(&key))) else { return };
                wasm_bindgen_futures::spawn_local(async move {
                    match wasm_bindgen_futures::JsFuture::from(promise).await {
                        Ok(sub) if sub.is_object() => {
                            let (Some(endpoint), Some(p256dh), Some(auth)) = (field(&sub, "endpoint"), field(&sub, "p256dh"), field(&sub, "auth")) else { return };
                            REGISTERED.with(|r| *r.borrow_mut() = Some((key, endpoint.clone())));
                            store.send(BackendCommand::RegisterPush { endpoint, p256dh, auth });
                        }
                        Ok(_) => {}
                        Err(e) => tracing::info!("This browser did not subscribe to pushes: {e:?}"),
                    }
                });
            }
            None => {
                if !wanted {
                    wasm_bindgen_futures::spawn_local(async move {
                        if let Some(endpoint) = end().await {
                            store.send(BackendCommand::UnregisterPush { endpoint });
                        }
                    });
                }
            }
        }
    }

    /// End this browser's push subscription; its endpoint, when it had one.
    /// Signing out calls it before the server takes the subscription back.
    pub async fn end() -> Option<String> {
        REGISTERED.with(|r| *r.borrow_mut() = None);
        let promise = hub_call("pushUnsubscribe", None)?;
        wasm_bindgen_futures::JsFuture::from(promise).await.ok()?.as_string()
    }

    /// What the page was opened for by a notification or an email: `?notice=`
    /// (a pushed notice, opened once it is listed) or `?inbox` (the Inbox);
    /// and, while it is open, a notification clicked in another tab or with
    /// no notice inside (`pimble-open-notice` from hub.js).
    pub fn hear_clicks(store: AppStore) {
        STORE.with(|s| s.set(Some(store)));
        let Some(window) = web_sys::window() else { return };
        let search = window.location().search().unwrap_or_default();
        let pairs: Vec<(String, String)> = url::form_urlencoded::parse(search.trim_start_matches('?').as_bytes()).into_owned().collect();
        if let Some((_, id)) = pairs.iter().find(|(k, _)| k == "notice") {
            open_when_held(store, id.clone());
        } else if pairs.iter().any(|(k, _)| k == "inbox") {
            open_inbox(store);
        }
        let heard = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::CustomEvent)>::new(move |event: web_sys::CustomEvent| {
            let detail = event.detail();
            match field(&detail, "notice") {
                Some(id) => open_when_held(store, id),
                None => open_inbox(store),
            }
        });
        let _ = window.add_event_listener_with_callback("pimble-open-notice", heard.as_ref().unchecked_ref());
        heard.forget();
    }
}

#[cfg(not(all(feature = "web", not(feature = "native"))))]
pub mod browser_push {
    use super::*;

    pub(crate) fn follow(_store: AppStore, _wanted: bool, _push_key: Option<String>) {}
}

// ── The Inbox's rows ──────────────────────────────────────────────────────

/// How often the Inbox's relative times are told again.
const TICK_MS: u32 = 60_000;

/// The notices section of View > "Inbox...".
pub(crate) fn render_notices(__scope: &mut RenderScope, store: AppStore) -> NodeHandle {
    // "just now" and "5 min ago" move on while the Inbox is open: a tick a
    // minute, read only by the time labels; it stops with the Inbox.
    let now = Signal::new(crate::boards::now_ms());
    let _ = set_interval(TICK_MS, move || now.set(crate::boards::now_ms()));
    rsx! {
        div {
            class: "pimble-inbox",
            div {
                class: "pimble-inbox__head",
                span { class: "pimble-inbox__heading", "Notices" }
                if unread_count(store) > 0 {
                    Button { variant: "subtle", size: "xs", onclick: move || mark_all_read(store), "Mark All Read" }
                }
            }
            if !store.cloud_signed_in.get() {
                div { class: "pimble-discussion__empty", "Sign in to hear when people who share notes with you write to you." }
            }
            if store.cloud_signed_in.get() && !store.notifications_on.get() {
                div { class: "pimble-discussion__empty", "Notifications are off (Settings > Account)." }
            }
            if store.cloud_signed_in.get() && store.notifications_on.get() && store.notices.get().is_empty() {
                div { class: "pimble-discussion__empty", "Nothing yet: mentions, replies and changes to notes you watch show here." }
            }
            for (notice, read, at, place) in rows(store) {
                div {
                    key: format!("{}:{read}", notice.id),
                    class: if read { "pimble-inbox__row" } else { "pimble-inbox__row pimble-inbox__row--unread" },
                    onclick: {
                        let notice = notice.clone();
                        move || open(store, &notice)
                    },
                    div {
                        class: "pimble-inbox__title",
                        {title_of(&notice)}
                        span {
                            class: "pimble-inbox__when",
                            {move || crate::discussions::ago(&at, now.get())}
                        }
                    }
                    if !notice.snippet.is_empty() {
                        div { class: "pimble-inbox__snippet", {notice.snippet.clone()} }
                    }
                    div {
                        class: "pimble-inbox__where",
                        {move || where_of(store, place.0, place.1).unwrap_or_default()}
                        // A change in a note watched: stop watching it from
                        // here (its own watch, or the subtree watch above).
                        if notice.kind == NoticeKind::Watch && crate::watches::can_watch(store) {
                            Button {
                                variant: "subtle",
                                size: "xs",
                                onclick: {
                                    let (s_id, n_id) = (notice.store, notice.node);
                                    move || crate::watches::unwatch(store, s_id, n_id)
                                },
                                "Unwatch"
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
