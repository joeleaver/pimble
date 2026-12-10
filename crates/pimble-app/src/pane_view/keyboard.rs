//! Where the keyboard goes as panes take the focus and their views start.
//!
//! The keyboard follows the pane focus (Joe, 2026-10-08: "Focus should work
//! as expected"): a pane taking the focus gives its editor the keyboard when
//! it shows a document, and no editor when it shows none. Only a change of
//! the focus moves it, so opening a note from the tree leaves the keyboard on
//! the tree. A pane whose view is still to start (its document is on its way,
//! `opening`) is owed the keyboard when something meant it to have it ("Open
//! in Split View"): the view starting there gives it, if the pane still has
//! the focus.

use std::cell::Cell;

use rinch::prelude::*;

use crate::editor::editor;
use crate::panes::PaneId;
use crate::state::AppStore;

thread_local! {
    /// The pane owed the keyboard once its view starts.
    static OWED: Cell<Option<PaneId>> = const { Cell::new(None) };
    /// What each `give_keyboard_to` decided, for the tests: the pane, and
    /// whether its editor was given the keyboard.
    #[cfg(test)]
    static GIVEN: std::cell::RefCell<Vec<(PaneId, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The keyboard follows the pane focus, however it moved (a press in the
/// pane, a split, a close, the View menu). The effect lives as long as the
/// app.
pub(crate) fn keyboard_follows_focus(store: AppStore) {
    let _ = rinch::Effect::new(move || {
        let pane = store.focused_pane.get();
        untracked(|| give_keyboard_to(store, pane));
    });
}

/// Give the keyboard to pane `pane`: to its editor when it shows its text,
/// and to no editor otherwise. An editor that already has the keyboard is
/// left alone, and an editor that does not hold it is not touched by `blur`,
/// so a tree row or a text field keeps what is its own. A pane still waiting
/// for its document shows nothing to type into yet: it takes no editor's
/// keyboard until its view starts.
pub(crate) fn give_keyboard_to(store: AppStore, pane: PaneId) {
    // The keyboard is meant for this pane now, not for one still owed it.
    if OWED.with(|o| o.get()).is_some_and(|owed| owed != pane) {
        OWED.with(|o| o.set(None));
    }
    let waiting = super::opening::waiting(store, pane).is_some();
    // A picture being marked up over the text has the board's keys.
    let to_editor = !waiting && untracked(|| store.pane(pane).show_editor.get() && !store.pane(pane).show_board.get());
    if to_editor {
        editor(pane).focus();
    } else {
        for other in PaneId::ALL {
            editor(other).blur();
        }
    }
    #[cfg(test)]
    GIVEN.with(|g| g.borrow_mut().push((pane, to_editor)));
}

/// Pane `pane` is to have the keyboard once it shows what it was just opened
/// on: now, when its view is up, or when the view starts.
pub(crate) fn keyboard_when_shown(store: AppStore, pane: PaneId) {
    if super::opening::waiting(store, pane).is_some() {
        OWED.with(|o| o.set(Some(pane)));
    } else {
        give_keyboard_to(store, pane);
    }
}

/// Pane `pane` is no longer owed the keyboard: it was opened on something
/// else, or its document could not be opened.
pub(crate) fn keyboard_not_owed(pane: PaneId) {
    if OWED.with(|o| o.get()) == Some(pane) {
        OWED.with(|o| o.set(None));
    }
}

/// A view started in pane `pane`: the keyboard it is owed goes to it, while
/// it still has the focus.
pub(crate) fn view_started(store: AppStore, pane: PaneId) {
    if OWED.with(|o| o.get()) != Some(pane) {
        return;
    }
    OWED.with(|o| o.set(None));
    if store.focused() == pane {
        give_keyboard_to(store, pane);
    }
}

/// What `give_keyboard_to` decided since the last call, for the tests.
#[cfg(test)]
pub(crate) fn take_given() -> Vec<(PaneId, bool)> {
    GIVEN.with(|g| std::mem::take(&mut *g.borrow_mut()))
}
