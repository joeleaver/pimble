//! A store that holds changes from a newer Pimble than this one
//! (docs/FORMAT_GATE_CONTRACT.md section 5): which stores, the sentence that
//! says so, and the Update that follows it.
//!
//! A store is in it when its link is `UpdateRequired` (its sync state) or a
//! call about it was refused with `-32012` (`AppStore::update_refused`). With
//! `by: This` the banner over its panes and the status bar say "This store
//! has changes from a newer Pimble." and offer **Update**: on the desktop the
//! updater's (restart into a staged release, check now, or the download page
//! for a copy the updater does not manage); in the browser a reload into the
//! new build, which the page asks the service worker for at once, or, with
//! no worker or nothing newer in it, a reload for the network's newest page.
//! A check that finds nothing says so beside the button
//! (`AppStore::update_found_nothing`) and offers Update again. With `by:
//! Remote` the other side is old: no button, and the sentence names it when
//! it is known.

use pimble_core::{RelaySide, StoreId, StoreKind, SyncState, UpdateBy};
use rinch::prelude::*;

use crate::state::AppStore;

/// Where a copy the updater does not manage gets the new release.
pub const DOWNLOAD_PAGE: &str = "https://pimble.app/download.html";

/// What a store needs updated, if anything: this Pimble when a call about
/// it was refused, else what its link says. Tracked.
pub fn of_store(store: AppStore, store_id: StoreId) -> Option<UpdateBy> {
    if store.update_refused.with(|refused| refused.contains(&store_id)) {
        return Some(UpdateBy::This);
    }
    let sync = store.sync_data.with(|map| map.get(&store_id).copied())?;
    sync.with(|(_, state)| state.update_required())
}

/// The store the status bar speaks of: the first, in the explorer's order,
/// that needs this Pimble updated, else the first whose other side must be.
/// Tracked.
pub fn first(store: AppStore) -> Option<(StoreId, UpdateBy)> {
    let ids = store.store_ids.get();
    let mut remote = None;
    for id in ids {
        match of_store(store, id) {
            Some(UpdateBy::This) => return Some((id, UpdateBy::This)),
            Some(UpdateBy::Remote) if remote.is_none() => remote = Some((id, UpdateBy::Remote)),
            _ => {}
        }
    }
    remote
}

/// The sentence for `store_id`, which needs `by` updated. Tracked.
pub fn sentence(store: AppStore, store_id: StoreId, by: UpdateBy) -> String {
    match by {
        UpdateBy::This => UpdateBy::This.sentence().to_string(),
        UpdateBy::Remote => {
            let info = store.store_data.with(|map| map.get(&store_id).copied()).map(|sig| sig.with(|s| (s.relay, s.shared_by.clone(), s.sync_mode)));
            let remote = store.sync_data.with(|map| map.get(&store_id).copied()).and_then(|sig| sig.with(|(remote, _)| remote.as_ref().and_then(|r| r.url.host_str().map(str::to_string))));
            let (relay, owner, mode) = info.unwrap_or((RelaySide::None, None, StoreKind::Plain));
            remote_sentence(relay, owner.as_deref(), mode, remote.as_deref())
        }
    }
}

/// Whose Pimble is old, in words, when it is known: the owner's computer
/// for a store reached through the relay, the server a plain link goes to;
/// otherwise the contract's sentence. A hosted store's other side is Pimble
/// Cloud, which deploys with every release and is never the old one, so it
/// is not named.
pub fn remote_sentence(relay: RelaySide, owner: Option<&str>, mode: StoreKind, host: Option<&str>) -> String {
    let owner = owner.map(str::trim).filter(|o| !o.is_empty());
    match (relay, owner, mode, host) {
        (RelaySide::Member, Some(owner), _, _) => format!("{owner}'s computer runs an older Pimble that cannot read this store's changes. They need to update it."),
        (RelaySide::None, _, StoreKind::Plain, Some(host)) => format!("The Pimble server at {host} runs an older Pimble that cannot read this store's changes."),
        _ => UpdateBy::Remote.sentence().to_string(),
    }
}

/// What **Update** does now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// An update is staged: restart into it (desktop).
    Restart(String),
    /// Look for one now (desktop: the updater's check; browser: ask the
    /// service worker, then reload).
    Check,
    /// A check is running, or the browser is asking its service worker
    /// (bounded by `checkForUpdate`'s time limit, then a reload).
    Checking,
    /// The updater does not manage this copy: the download page.
    Download,
    /// The new build is ready in the browser: reload into it.
    Reload,
}

impl Action {
    /// The button's words.
    pub fn label(&self) -> String {
        match self {
            Action::Restart(version) => format!("Restart to update to {version}"),
            Action::Check => "Update".to_string(),
            Action::Checking => "Looking for the update...".to_string(),
            Action::Download => "Download the new Pimble".to_string(),
            Action::Reload => "Reload to update".to_string(),
        }
    }

    /// Whether a click does anything now.
    pub fn enabled(&self) -> bool {
        !matches!(self, Action::Checking)
    }
}

/// What Update does, from what the updater (desktop) or the service worker
/// (browser) says. Tracked.
pub fn action(store: AppStore) -> Action {
    let ready = store.update_ready.get();
    if cfg!(feature = "native") {
        desktop_action(ready, &store.update_status.get())
    } else {
        match ready {
            Some(_) => Action::Reload,
            None if store.update_wanted.get() => Action::Checking,
            None => Action::Check,
        }
    }
}

/// The desktop's Update: a staged release first, then whatever the updater
/// can do.
pub fn desktop_action(ready: Option<String>, status: &crate::state::UpdateStatus) -> Action {
    use crate::state::UpdateStatus;
    match (ready, status) {
        (Some(version), _) => Action::Restart(version),
        (None, UpdateStatus::Ready { version }) => Action::Restart(version.clone()),
        (None, UpdateStatus::NotInstalled) => Action::Download,
        (None, UpdateStatus::Checking) => Action::Checking,
        (None, _) => Action::Check,
    }
}

/// **Update** clicked.
pub fn act(store: AppStore) {
    match untracked(|| action(store)) {
        Action::Checking => {}
        Action::Check => {
            store.update_found_nothing.set(None);
            store.update_wanted.set(true);
            platform::check(store);
        }
        Action::Restart(_) | Action::Reload => platform::finish(store),
        Action::Download => {
            if let Err(e) = crate::links::open_external(DOWNLOAD_PAGE) {
                store.notice.set(format!("The download page could not be opened: {e}"));
            }
        }
    }
}

/// `BackendEvent::UpdateRequired`: a call about `store_id` was refused with
/// `-32012`.
pub fn refused(store: AppStore, store_id: StoreId) {
    let new = untracked(|| store.update_refused.with(|refused| !refused.contains(&store_id)));
    if new {
        tracing::warn!("Store {store_id} holds changes from a newer Pimble: this one must be updated to work on it");
        store.update_refused.update(|refused| {
            refused.insert(store_id);
        });
    }
    platform::this_must_update(store);
}

/// A store's link state arrived: when it says this Pimble must be updated,
/// the browser asks for the new build at once.
pub fn link_state(store: AppStore, state: &SyncState) {
    if state.update_required() == Some(UpdateBy::This) {
        platform::this_must_update(store);
    }
}

/// `BackendEvent::WebUpdateReady`: the browser has the new build. The
/// status bar says so, and a page whose Update was clicked reloads into it.
pub fn web_update_ready(store: AppStore, build: &str) {
    tracing::info!("A new version of Pimble is ready: {build}");
    store.update_ready.set(Some(build.to_string()));
    store.update_found_nothing.set(None);
    store.notice.set("A new version of Pimble is ready: reload the page to use it.".to_string());
    if untracked(|| store.update_wanted.get()) {
        platform::finish(store);
    }
}

/// The browser's sentence when Update's reload brought the same build back.
pub const NOTHING_NEWER_HERE: &str = "No newer Pimble is available here yet.";

/// The desktop's updater reported `status` (`update.rs`): when Update asked
/// for the check and it found nothing, the sentence beside the button says
/// so; a found update needs none.
pub fn updater_reported(store: AppStore, status: &crate::state::UpdateStatus) {
    use crate::state::UpdateStatus;
    if matches!(status, UpdateStatus::Checking) || !untracked(|| store.update_wanted.get()) {
        return;
    }
    store.update_wanted.set(false);
    store.update_found_nothing.set(found_nothing(status));
}

/// What a finished check that Update asked for says beside the button:
/// nothing newer, or why it could not tell. `None` when it found one.
pub fn found_nothing(status: &crate::state::UpdateStatus) -> Option<String> {
    use crate::state::UpdateStatus;
    match status {
        UpdateStatus::UpToDate { .. } => Some("No newer Pimble is available yet.".to_string()),
        UpdateStatus::Failed { reason, .. } => Some(format!("Looking for the update failed: {reason}.")),
        _ => None,
    }
}

/// What the browser's Update does once its service worker answered
/// (`PimbleHub.checkForUpdate`, `web/hub.js`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterAsking {
    /// A newer build took over: reload into it.
    Reload,
    /// No service worker, nothing newer in it, a failure or no answer: a
    /// reload asks the network for the newest page, and this page's build
    /// is noted so the page it brings can tell whether it is another.
    ReloadNoted,
}

/// The answer `checkForUpdate` gave, as what Update does next.
pub fn after_asking(answer: &str) -> AfterAsking {
    if answer == "ready" {
        AfterAsking::Reload
    } else {
        AfterAsking::ReloadNoted
    }
}

/// A page that started after Update's reload: `noted` is the build the
/// reload left, `page` this page's. The same build means the network had
/// nothing newer: the sentence for the next refusal, and Update is offered
/// again. Another build, or no reload, says nothing.
pub fn after_reload(noted: Option<&str>, page: &str) -> Option<&'static str> {
    (noted == Some(page)).then_some(NOTHING_NEWER_HERE)
}

/// The page started (`web/src/worker_mode`): take what Update's reload
/// noted, if anything.
pub fn page_started() {
    platform::page_started();
}

/// The desktop's updater (docs/UPDATE_CONTRACT.md).
#[cfg(feature = "native")]
mod platform {
    use crate::state::AppStore;

    /// Nothing reloads on the desktop.
    pub(super) fn page_started() {}

    /// This Pimble must be updated: the desktop waits for Update.
    pub(super) fn this_must_update(_store: AppStore) {}

    /// Update with nothing staged: the updater checks now, and what it
    /// finds comes back through `updater_reported`.
    pub(super) fn check(_store: AppStore) {
        crate::update::check_now();
    }

    /// Update with a release staged: install it and restart.
    pub(super) fn finish(store: AppStore) {
        crate::update::restart_to_update(store);
    }
}

/// The browser's service worker (`web/hub.js`, `build/sw.template.js`).
#[cfg(not(feature = "native"))]
mod platform {
    use std::cell::{Cell, RefCell};

    use rinch::prelude::*;
    use wasm_bindgen::{JsCast, JsValue};

    use crate::state::AppStore;

    /// Where Update's reload notes the build it left (`sessionStorage`, so
    /// the page it brings, in the same tab, reads it once).
    const RELOADED_FROM: &str = "pimble.update-reloaded-from";

    thread_local! {
        /// The new build was asked for by itself already in this page's
        /// life: a refusal of every call does not ask again for each.
        static ASKED: Cell<bool> = const { Cell::new(false) };
        /// Update's reload brought this same build back: the sentence the
        /// first refusal shows beside Update (`after_reload`).
        static NOTHING_NEWER: RefCell<Option<&'static str>> = const { RefCell::new(None) };
    }

    /// The page started: take what a reload by Update noted, so a later
    /// reload by anything else is not mistaken for one.
    pub(super) fn page_started() {
        let Some(storage) = session_storage() else { return };
        let noted = storage.get_item(RELOADED_FROM).ok().flatten();
        let _ = storage.remove_item(RELOADED_FROM);
        let found = super::after_reload(noted.as_deref(), &page_build());
        NOTHING_NEWER.with(|n| *n.borrow_mut() = found);
    }

    /// This Pimble must be updated: say what Update's reload found, if it
    /// brought the same build back, and ask the service worker for the new
    /// build at once, not waiting for Update (once; Update asks again).
    pub(super) fn this_must_update(store: AppStore) {
        if let Some(sentence) = NOTHING_NEWER.with(|n| n.borrow_mut().take()) {
            store.update_found_nothing.set(Some(sentence.to_string()));
        }
        if !ASKED.with(|asked| asked.replace(true)) {
            // A new build that takes over says `pimble-update-ready`; the
            // answer itself matters only to Update.
            let _ = ask_for_new_build();
        }
    }

    /// Update before the new build is ready: ask the service worker, then
    /// reload, into the new build when one took over, else for the newest
    /// page the network has, noting this page's build so the page it brings
    /// says when it is the same (never a disabled button for ever, never a
    /// reload loop: only a click reloads).
    pub(super) fn check(store: AppStore) {
        let Some(asked) = ask_for_new_build() else {
            reload_noted();
            return;
        };
        wasm_bindgen_futures::spawn_local(async move {
            let answer = wasm_bindgen_futures::JsFuture::from(asked).await.ok().and_then(|a| a.as_string()).unwrap_or_default();
            tracing::info!("Asking for a new version of Pimble: {answer}");
            if !untracked(|| store.update_wanted.get()) {
                return;
            }
            match super::after_asking(&answer) {
                super::AfterAsking::Reload => finish(store),
                super::AfterAsking::ReloadNoted => reload_noted(),
            }
        });
    }

    /// Update with the new build ready: reload into it.
    pub(super) fn finish(_store: AppStore) {
        if let Some(window) = web_sys::window() {
            let _ = window.location().reload();
        }
    }

    /// Reload for the newest page the network has, noting this page's build.
    fn reload_noted() {
        if let Some(storage) = session_storage() {
            let _ = storage.set_item(RELOADED_FROM, &page_build());
        }
        if let Some(window) = web_sys::window() {
            let _ = window.location().reload();
        }
    }

    fn session_storage() -> Option<web_sys::Storage> {
        web_sys::window()?.session_storage().ok().flatten()
    }

    /// The hub's `name`, a function, if the page has the hub.
    fn hub_fn(name: &str) -> Option<(JsValue, js_sys::Function)> {
        let window = web_sys::window()?;
        let hub = js_sys::Reflect::get(&window, &JsValue::from_str("PimbleHub")).ok().filter(|h| h.is_object())?;
        let f = js_sys::Reflect::get(&hub, &JsValue::from_str(name)).ok()?.dyn_into::<js_sys::Function>().ok()?;
        Some((hub, f))
    }

    /// `PimbleHub.pageBuild` (`web/hub.js`): this page's files, by name.
    fn page_build() -> String {
        hub_fn("pageBuild").and_then(|(hub, f)| f.call0(&hub).ok()).and_then(|b| b.as_string()).unwrap_or_default()
    }

    /// `PimbleHub.checkForUpdate` (`web/hub.js`): the registration's
    /// `update()`, answering what came of it within its own time limit; a
    /// new build that takes over also says `pimble-update-ready`.
    fn ask_for_new_build() -> Option<js_sys::Promise> {
        let (hub, check) = hub_fn("checkForUpdate")?;
        match check.call0(&hub) {
            Ok(answer) => answer.dyn_into::<js_sys::Promise>().ok(),
            Err(e) => {
                tracing::warn!("Asking for a new version of Pimble failed: {e:?}");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::UpdateStatus;

    #[test]
    fn the_other_side_is_named_when_it_is_known() {
        let owner = remote_sentence(RelaySide::Member, Some("ann@example.com"), StoreKind::Vault, Some("pimble.app"));
        assert_eq!(owner, "ann@example.com's computer runs an older Pimble that cannot read this store's changes. They need to update it.");
        let server = remote_sentence(RelaySide::None, None, StoreKind::Plain, Some("10.0.0.4"));
        assert_eq!(server, "The Pimble server at 10.0.0.4 runs an older Pimble that cannot read this store's changes.");
        // Pimble Cloud is never the old side; nothing known says the sentence.
        assert_eq!(remote_sentence(RelaySide::None, None, StoreKind::Vault, Some("pimble.app")), UpdateBy::Remote.sentence());
        assert_eq!(remote_sentence(RelaySide::Member, Some(" "), StoreKind::Vault, None), UpdateBy::Remote.sentence());
    }

    #[test]
    fn the_desktop_update_follows_the_updater() {
        let at = String::new();
        assert_eq!(desktop_action(Some("0.39.0".into()), &UpdateStatus::Waiting), Action::Restart("0.39.0".into()));
        assert_eq!(desktop_action(None, &UpdateStatus::Ready { version: "0.39.0".into() }), Action::Restart("0.39.0".into()));
        assert_eq!(desktop_action(None, &UpdateStatus::NotInstalled), Action::Download);
        assert_eq!(desktop_action(None, &UpdateStatus::Checking), Action::Checking);
        assert_eq!(desktop_action(None, &UpdateStatus::UpToDate { at: at.clone() }), Action::Check);
        assert_eq!(desktop_action(None, &UpdateStatus::Failed { reason: "offline".into(), at }), Action::Check);
        assert_eq!(Action::Restart("0.39.0".into()).label(), "Restart to update to 0.39.0");
        assert!(!Action::Checking.enabled() && Action::Check.enabled());
    }

    #[test]
    fn a_desktop_check_that_finds_nothing_says_so() {
        let at = String::new();
        assert_eq!(found_nothing(&UpdateStatus::UpToDate { at: at.clone() }).as_deref(), Some("No newer Pimble is available yet."));
        assert_eq!(found_nothing(&UpdateStatus::Failed { reason: "offline".into(), at }).as_deref(), Some("Looking for the update failed: offline."));
        assert_eq!(found_nothing(&UpdateStatus::Ready { version: "0.39.0".into() }), None);
    }

    #[test]
    fn the_browser_reloads_unless_a_reload_brought_the_same_build() {
        // Only a new build that took over reloads without a note; anything
        // else (no worker, nothing newer, a failure, no answer) reloads for
        // the network's newest page and notes this one.
        assert_eq!(after_asking("ready"), AfterAsking::Reload);
        for answer in ["none", "current", "failed", "timeout", ""] {
            assert_eq!(after_asking(answer), AfterAsking::ReloadNoted, "{answer}");
        }
        // The page that reload brings says so only when it is the same build.
        assert_eq!(after_reload(Some("a.js b.wasm"), "a.js b.wasm"), Some(NOTHING_NEWER_HERE));
        assert_eq!(after_reload(Some("a.js b.wasm"), "c.js d.wasm"), None);
        assert_eq!(after_reload(None, "a.js b.wasm"), None);
    }
}
