//! Leaving the app (File > Quit, the tray's Quit, closing a window that
//! does not stay in the tray, "Restart to update"): the stores are saved
//! first, and the app goes only when they are, or when the person says to go
//! anyway (`crate::unsaved`). Desktop only.
//!
//! A computer that shuts down, or a session that ends, stops the process
//! without asking: what is written then is what the server had written
//! already, within a second of each change while the disk takes it.

use rinch::prelude::*;

use crate::protocol::BackendCommand;
use crate::state::AppStore;
use crate::unsaved::Leave;

/// How long a save may take before the person is told what Pimble waits for.
const SAY_AFTER_MS: u32 = 600;

/// Leave, once everything is saved. Before there is an app to ask (nothing
/// is open then), leave now.
pub(crate) fn leave(leave: Leave) {
    match crate::links::with_app_store(|store| store) {
        Some(store) => ask_to_leave(store, leave),
        None => go(),
    }
}

pub(crate) fn ask_to_leave(store: AppStore, leave: Leave) {
    crate::unsaved::send_what_waits(store);
    let mut ask = 0;
    let sent = crate::protocol::sent() + 1;
    store.unsaved.update(|u| ask = u.leave(leave, sent));
    store.send(BackendCommand::SaveAll { ask });
    // The answer may be a while (a held file is waited for, or the backend is
    // busy), and may never come (the backend is gone): either way the person
    // can go without it.
    rinch::core::reactive::unowned(|| {
        let _ = set_timeout(SAY_AFTER_MS, move || {
            let mut late = false;
            store.unsaved.update(|u| late = u.waited(ask));
            if late {
                show_window();
            }
        });
    });
}

/// Every store is saved, or the person said to go without.
pub(crate) fn leave_now(store: AppStore, leave: Leave) {
    if leave == Leave::Update {
        // The new version starts here and waits for this process to end.
        if let Err(e) = crate::update::install_and_start() {
            tracing::warn!("restart to update: {e}");
            store.update_ready.set(None);
            store.notice.set(format!("The update could not be installed: {e}"));
            return;
        }
    }
    go();
}

fn go() {
    // The tray goes to a window waiting for it at once, while this one
    // writes what it remembers.
    crate::instance::resign();
    crate::desktop::remember_views(None);
    rinch::prelude::exit();
}

/// The dialog is in the window, which may be hidden in the tray.
pub(crate) fn show_window() {
    crate::desktop::bring_to_front(None);
}
