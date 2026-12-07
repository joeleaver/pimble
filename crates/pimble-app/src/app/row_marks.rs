//! The marks an explorer row carries after its title: the share badge, the
//! out-of-step mark, a found row's arrow, a store row's notes (shared by,
//! indexing, sync) and the spinner of children slow to come.
//!
//! Each is built only for a row that can show it, and is `None` otherwise:
//! every element costs rinch a slab entry, styles and a layout box, and with
//! a thousand rows shown the elements a row never shows were most of the
//! explorer's memory. A plain leaf row built 28 elements before, 9 now
//! (2026-12-07; `tree_row_tests`).

use pimble_core::{NodeId, StoreId};
use rinch::prelude::*;
use rinch_tabler_icons::{render_tabler_icon, TablerIcon, TablerIconStyle};

use super::status::{badge_with_waiting, sync_badge_text};
use crate::state::{AppStore, FoundRow};

/// The badge a shared node's row carries after its label. Drawn from the
/// render-time snapshot, like the type icon: the row's data holds the
/// marker, so it re-renders when one appears or goes
/// (docs/NODE_DOCUMENT_CONTRACT.md section 5).
pub(super) fn share_badge(__scope: &mut RenderScope, shared: bool) -> Option<NodeHandle> {
    if !shared {
        return None;
    }
    let badge_icon = render_tabler_icon(__scope, TablerIcon::Share, TablerIconStyle::Outline);
    Some(rsx! {
        span {
            class: "pimble-tree__share",
            title: "Shared with other people",
            {badge_icon}
        }
    })
}

/// A note out of step on this device says so on its row
/// (docs/CONVERGENCE_CONTRACT.md section 4), the reason and since when as
/// the tooltip. Drawn from the render-time snapshot: the row's data carries
/// the mark (`out_of_step::row_snapshot`).
pub(super) fn out_of_step_mark(__scope: &mut RenderScope, store: AppStore, node: Option<(StoreId, NodeId)>) -> Option<NodeHandle> {
    let (s_id, n_id) = node?;
    let entry = untracked(|| store.out_of_step_shown(s_id, n_id))?;
    let mark = render_tabler_icon(__scope, TablerIcon::AlertTriangle, TablerIconStyle::Outline);
    Some(rsx! {
        span {
            class: "pimble-tree__out-of-step",
            title: crate::out_of_step::row_tooltip(&entry),
            {mark}
        }
    })
}

/// A found row's arrow at its end: it lives elsewhere, and the tooltip says
/// where (docs/QUERY_METANODES_CONTRACT.md section 6).
pub(super) fn found_arrow(__scope: &mut RenderScope, store: AppStore, found: Option<&FoundRow>) -> Option<NodeHandle> {
    let f = found?;
    let arrow = render_tabler_icon(__scope, TablerIcon::ArrowUpRight, TablerIconStyle::Outline);
    let title = if f.lives_in.is_empty() { "Lives elsewhere".to_string() } else { format!("Lives in {}", f.lives_in) };
    Some(rsx! {
        span {
            class: "pimble-tree__found",
            title: title,
            style: {move || format!("color: {};", crate::appearance::gathered_violet(store.dark_mode.get()))},
            {arrow}
        }
    })
}

/// Children asked for and slow to come: a spinner where the chevron goes
/// (the row's data has no children meanwhile, so rinch drew its spacer
/// there). A snapshot: the data carries it.
pub(super) fn children_spinner(__scope: &mut RenderScope, loading: bool, level: usize) -> Option<NodeHandle> {
    if !loading {
        return None;
    }
    Some(rsx! {
        span {
            class: "pimble-tree__children-loading",
            style: format!("left: calc(var(--tree-level-offset) * {level});"),
            title: "Loading...",
            Loader { size: "xs" }
        }
    })
}

/// The notes a store row carries after its name, in order: who shared it
/// with this account, its search index opening or being built, and its
/// sync badge. Each follows the store's own signals, no rebuild.
pub(super) fn store_notes(__scope: &mut RenderScope, store: AppStore, s_id: StoreId) -> [NodeHandle; 3] {
    let store_sig = store.get_store_signal(s_id);
    [shared_by_note(__scope, store_sig), index_note(__scope, store_sig), sync_badge(__scope, store, s_id)]
}

/// A store someone else shared with this account says so on its row, and
/// what it lets this device do. Reactive on the store's own signal so it
/// appears as soon as the store arrives.
fn shared_by_note(__scope: &mut RenderScope, store_sig: Option<Signal<pimble_core::Store>>) -> NodeHandle {
    // The sidebar is narrow enough to clip this, so the same sentence is
    // the row's tooltip. Once every share of it has ended the words are
    // "no longer shared", in place of whose it was and what it allowed.
    let shared_by_text = move || -> String { store_sig.map(|sig| sig.with(crate::state::shared_by_words)).unwrap_or_default() };
    rsx! {
        span {
            class: "pimble-tree__shared-by",
            style: {move || if shared_by_text().is_empty() { "display: none;" } else { "" }},
            title: {move || shared_by_text()},
            {move || shared_by_text()}
        }
    }
}

/// While a store's search index opens or is built, its row says so,
/// quietly (docs/STARTUP_CONTRACT.md "Indexing is said where search is").
fn index_note(__scope: &mut RenderScope, store_sig: Option<Signal<pimble_core::Store>>) -> NodeHandle {
    let words = move || store_sig.map(|sig| sig.with(|s| s.index.row_words())).unwrap_or_default();
    rsx! {
        span {
            class: "pimble-tree__indexing",
            style: {move || if words().is_empty() { "display: none;" } else { "" }},
            title: {move || store_sig.map(|sig| sig.with(|s| s.index.row_tooltip())).unwrap_or_default()},
            {move || words()}
        }
    }
}

/// The sync badge of a linked store's row (docs/SYNC_CONTRACT.md "B: app
/// side"), and the documents its link holds back
/// (docs/SYNC_LIMITS_CONTRACT.md). A store whose owner's computer is known
/// to be off says so whether or not the backend calls what reaches it a
/// link (the browser holds no links, docs/RELAY_CONTRACT.md).
fn sync_badge(__scope: &mut RenderScope, store: AppStore, s_id: StoreId) -> NodeHandle {
    // Looked up once: an entry always exists by the time a registered
    // store's row renders (`ensure_sync_entry`).
    let sync_sig = store.get_sync_signal(s_id);
    let store_sig = store.get_store_signal(s_id);
    let owner_offline = move || store.owner_offline.with(|set| set.contains(&s_id));
    let waits = move || store.waiting.with(|m| m.get(&s_id).map_or(0, Vec::len));
    let linked = move || sync_sig.is_some_and(|sig| sig.with(|(remote, _)| remote.is_some()));
    rsx! {
        span {
            style: {
                move || {
                    // A replica whose every share has ended has a link that
                    // can reach nothing: "no longer shared" is said once,
                    // beside the name, and how that link is doing is not.
                    let ended = store_sig.is_some_and(|sig| sig.with(|s| s.every_share_ended()));
                    // A store shared from this computer has no badge: its
                    // link is to its own twin here, so it says nothing about
                    // the people it is shared with, and the shared nodes
                    // carry the share icon (Joe, 2026-11-06).
                    let owner = store_sig.is_some_and(|sig| sig.with(|s| s.relay == pimble_core::RelaySide::Owner));
                    // Documents the link is holding back are said on every
                    // store row, an owner's and the browser's included.
                    if badge_shown(linked(), owner_offline(), owner, waits(), ended) {
                        "margin-left: 6px; cursor: default; font-size: 10px; font-weight: 400; \
                         text-transform: none; letter-spacing: normal; opacity: 0.6;"
                    } else {
                        "display: none;"
                    }
                }
            },
            {move || {
                // The mode is the store's own signal (decision 4), read here
                // so the badge follows a new vault link; so is which end of
                // the relay this device is.
                let (mode, relay) = store_sig.map(|sig| sig.with(|s| (s.sync_mode, s.relay))).unwrap_or_default();
                let offline = owner_offline();
                let base = sync_sig
                    .filter(|_| linked() || offline)
                    .map(|sig| sig.with(|(_, state)| sync_badge_text(state, mode, relay, offline).to_string()))
                    .unwrap_or_default();
                badge_with_waiting(&base, waits())
            }}
        }
    }
}

/// Whether a store row shows its sync badge: a link (or an owner known to be
/// off) on a store not shared from here, or documents held back, unless
/// every share of it has ended.
pub(super) fn badge_shown(linked: bool, owner_offline: bool, owner: bool, waits: usize, ended: bool) -> bool {
    ((linked || owner_offline) && !owner || waits > 0) && !ended
}

#[cfg(test)]
mod tests {
    use super::badge_shown;

    #[test]
    fn the_sync_badge_shows_for_a_link_or_held_back_documents() {
        assert!(badge_shown(true, false, false, 0, false));
        assert!(badge_shown(false, true, false, 0, false), "an owner known to be off");
        assert!(!badge_shown(true, false, true, 0, false), "shared from here: no badge");
        assert!(badge_shown(true, false, true, 2, false), "held back documents are said anyway");
        assert!(!badge_shown(true, false, false, 2, true), "every share ended");
        assert!(!badge_shown(false, false, false, 0, false));
    }
}
