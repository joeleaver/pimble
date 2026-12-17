//! Pimble's rinch application, as a library.
//!
//! The desktop binary (`src/main.rs`, feature `native`) and the browser app
//! (`web/`, the separate trunk workspace) are two entry points onto the *same*
//! UI. Everything they share lives here:
//!
//! - [`app::build_view`] makes the application state and the root component.
//!   [`desktop::run`] is the desktop entry point: it wraps that component in a
//!   window, a menu bar and the theme. The web entry point hands the same
//!   component to `rinch_web::mount`.
//! - [`protocol`] is the seam between the UI and whatever is behind it: the UI
//!   sends [`BackendCommand`]s and consumes [`BackendEvent`]s, and knows
//!   nothing else. The desktop implementation is [`backend`] (a tokio thread
//!   with an embedded `PimbleServer`); the web app runs the same loop on
//!   `wasm_bindgen_futures::spawn_local` against a hosted server.
//!
//! The collaboration invariants in `CLAUDE.md` hold on both: four pane slots,
//! each with its own `EditorHandle` in one thread-local table, edits travelling
//! as yrs bytes through `BroadcastChanges` and `RemoteChanges` (one plumbing
//! for every view that holds a document, [`doc_session`]), and never a
//! document model in the sync path. Behind the seam, every command that reads
//! or writes a store is a call on `pimble_api::Pimble` ([`commands`]).

pub mod about;
pub mod diagnostics_ui;
pub mod agents;
pub mod app;
#[cfg(feature = "native")]
pub mod brand;
pub mod appearance;
pub mod boards;
pub mod creating;
pub mod pasting;
pub mod commands;
pub mod editor;
pub(crate) mod editor_keys;
pub mod events;
pub mod fields;
pub mod hashtags;
pub mod inbox;
mod notice_show;
mod notification_settings;
pub mod watches;
pub mod import;
pub(crate) mod internal_drop;
pub mod link_picker;
pub mod links;
pub mod app_links;
pub mod web_links;
pub mod markdown_shortcuts;
pub mod mentions;
pub mod menus;
pub mod metanodes;
pub mod metanode_setup;
pub mod nav;
pub mod out_of_step;
pub mod pane_view;
pub mod panes;
pub mod paragraph_roles;
pub mod persistence;
pub mod pictures;
pub mod protocol;
pub mod rinch_editor;
pub mod state;
pub mod styles;
pub mod text_color;
pub mod themes;
pub mod sheets;
pub mod settings;
pub mod shortcuts;
pub mod spelling;
pub mod splitting;
pub mod shares;
pub mod discussions;
pub mod doc_session;
pub mod personal;
pub mod places;
mod plain_words;
pub mod properties;
pub mod views;
pub mod startup;
pub mod presence;
pub mod text_boards;
pub mod toolbar;
pub mod toolbar_fit;
#[cfg(feature = "native")]
pub mod update;
pub mod update_required;
pub mod unsaved;
/// The desktop window's life: opening, bringing to the front, closing into
/// the tray or out of the app.
#[cfg(feature = "native")]
pub mod desktop;
/// The font files document themes draw with, carried by the desktop.
#[cfg(feature = "native")]
pub mod fonts;
/// Which window process owns the tray and the notifications.
#[cfg(feature = "native")]
pub mod instance;
/// The notices the window owning the tray showed, so one taking over shows
/// the rest once.
#[cfg(feature = "native")]
mod shown_notices;
/// The tray icon and closing the window into it.
#[cfg(feature = "native")]
pub mod tray;
#[cfg(feature = "native")]
mod leaving;
/// The Ed25519 key releases are signed with, the raw 32 bytes in base64
/// (`tools/update-key.sh` writes it): desktop updates and the plugin library's
/// plugins verify against it. Anything that is not such a key refuses both.
pub(crate) const RELEASE_KEY: &str = include_str!("../update-key.pub");
/// Plugins (docs/PLUGINS_CONTRACT.md): where they live on this device, what
/// each was allowed, and the metanode viewers they provide, on the desktop and
/// in the browser alike; only the engine differs.
pub mod plugins;
/// Plugins' calls through the Pimble API, on either backend.
pub mod plugin_calls;
pub mod task_lists;
pub mod tree_drop;
pub mod tree_keys;
pub(crate) mod tree_pages;
pub mod tree_view;
pub mod zoom;

/// The desktop backend: a background thread with a tokio runtime, an embedded
/// [`pimble_server::PimbleServer`] and the WebSocket client that talks to it.
/// The browser build has no equivalent here: `web/` drives
/// [`commands::process_command`] from its own `spawn_local` loop against a
/// hosted server.
#[cfg(feature = "native")]
pub mod backend;

#[cfg(not(any(feature = "native", feature = "web")))]
compile_error!(
    "pimble-app needs one of its two backends: `native` for the desktop shell \
     (the embedded server, the window, menus) or `web` for the browser build."
);

pub use protocol::{BackendCommand, BackendEvent, BackendHandle};
