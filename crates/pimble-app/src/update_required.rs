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
//! new build, which the page asks the service worker for at once. With `by:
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
    /// service worker and reload when the new build is ready).
    Check,
    /// A check is running, or the browser is fetching the new build.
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
        Action::Check => platform::check(store),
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
    store.notice.set("A new version of Pimble is ready: reload the page to use it.".to_string());
    if untracked(|| store.update_wanted.get()) {
        platform::finish(store);
    }
}

/// The desktop's updater (docs/UPDATE_CONTRACT.md).
#[cfg(feature = "native")]
mod platform {
    use crate::state::AppStore;

    /// This Pimble must be updated: the desktop waits for Update.
    pub(super) fn this_must_update(_store: AppStore) {}

    /// Update with nothing staged: the updater checks now.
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
    use std::cell::Cell;

    use wasm_bindgen::{JsCast, JsValue};

    use crate::state::AppStore;

    thread_local! {
        /// The new build was asked for by itself already in this page's
        /// life: a refusal of every call does not ask again for each.
        static ASKED: Cell<bool> = const { Cell::new(false) };
    }

    /// This Pimble must be updated: ask the service worker for the new build
    /// at once, not waiting for Update (once; Update asks again).
    pub(super) fn this_must_update(_store: AppStore) {
        if !ASKED.with(|asked| asked.replace(true)) {
            ask_for_new_build();
        }
    }

    /// Update before the new build is ready: ask again, and reload when it is.
    pub(super) fn check(store: AppStore) {
        store.update_wanted.set(true);
        ask_for_new_build();
    }

    /// Update with the new build ready: reload into it.
    pub(super) fn finish(_store: AppStore) {
        if let Some(window) = web_sys::window() {
            let _ = window.location().reload();
        }
    }

    /// `PimbleHub.checkForUpdate` (`web/hub.js`): the registration's
    /// `update()`; a new build that takes over says `pimble-update-ready`.
    fn ask_for_new_build() {
        let Some(window) = web_sys::window() else { return };
        let Some(hub) = js_sys::Reflect::get(&window, &JsValue::from_str("PimbleHub")).ok().filter(|h| h.is_object()) else { return };
        let Some(check) = js_sys::Reflect::get(&hub, &JsValue::from_str("checkForUpdate")).ok().and_then(|f| f.dyn_into::<js_sys::Function>().ok()) else { return };
        if let Err(e) = check.call0(&hub) {
            tracing::warn!("Asking for a new version of Pimble failed: {e:?}");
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
}
