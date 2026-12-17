//! "Changes not saved": a store was not closed, or Pimble does not quit yet,
//! because changes are on no disk. What it says and does is
//! `crate::unsaved`'s.

use rinch::prelude::*;

use crate::state::AppStore;
use crate::unsaved::{go_anyway, try_again, Unsaved};

/// The stores the dialog names (a bare call for the rsx `for`).
fn stores(store: AppStore) -> Vec<pimble_core::UnsavedStore> {
    store.unsaved.with(|u| u.stores.clone())
}

pub(super) fn render(__scope: &mut RenderScope, store: AppStore) -> NodeHandle {
    let consequence = move || {
        store.unsaved.with(|u| {
            let synced = u.stores.iter().any(|s| store.is_linked(s.store_id));
            u.consequence(synced)
        })
    };
    rsx! {
        Modal {
            opened_fn: move || store.unsaved.with(|u| u.shown),
            onclose: move || store.unsaved.update(Unsaved::dismiss),
            title: "Changes not saved",
            size: "md",

            div {
                style: "display: flex; flex-direction: column; gap: 12px;",

                for unsaved in stores(store) {
                    div {
                        key: format!("{} {}", unsaved.store_id, unsaved.reason),
                        style: "overflow-wrap: anywhere;",
                        {unsaved.sentence()}
                    }
                }

                div { {|| consequence()} }

                div {
                    style: "display: flex; justify-content: flex-end; gap: 8px;",
                    Button {
                        variant: "outline",
                        color: "red",
                        size: "sm",
                        onclick: move || go_anyway(store),
                        {|| store.unsaved.with(|u| u.anyway().to_string())}
                    }
                    Button {
                        variant: "filled",
                        size: "sm",
                        loading: {|| store.unsaved.with(|u| u.trying)},
                        disabled: {|| store.unsaved.with(|u| u.trying)},
                        onclick: move || try_again(store),
                        "Try Again"
                    }
                }
            }
        }
    }
}
