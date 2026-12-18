//! Closing a store, or Pimble, while changes are on no disk
//! (docs/DOCS_AT_REST_CONTRACT.md "When a file cannot be written"): the
//! person is told which stores and why, and chooses to try again or to close
//! anyway. What the dialog says and when it shows is decided here, in
//! [`Unsaved`]; `app/unsaved_modal.rs` draws it, and the desktop's quitting
//! goes through `crate::leaving`.

use pimble_core::{StoreId, UnsavedStore};
use rinch::prelude::*;

use crate::protocol::BackendCommand;
use crate::state::AppStore;

/// How the whole app is being left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leave {
    Quit,
    /// "Restart to update".
    Update,
}

/// The one dialog's state: the stores that were not closed, or the app that
/// is being left and waits for its stores to be saved.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unsaved {
    /// The stores with changes on no disk, as last answered.
    pub stores: Vec<UnsavedStore>,
    /// The app is being left; `None` while it is stores that are closed.
    pub leaving: Option<Leave>,
    /// A save was asked for and has not answered.
    pub trying: bool,
    /// Whether the dialog shows. Leaving shows it only when a save failed or
    /// takes long ([`Unsaved::waited`]).
    pub shown: bool,
    /// Which question the next answer is to; an answer to an older one (the
    /// person dismissed the dialog, or asked again) changes nothing.
    ask: u64,
    /// How many commands the window had sent when the question went out
    /// (`crate::protocol::sent`).
    sent: u64,
}

/// What an answer to "is everything saved?" means for an app being left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// Everything is on disk: leave now.
    Go(Leave),
    /// Everything was, but the window has sent more since: ask again.
    Again(Leave),
    /// Something is not, and the dialog says so.
    Ask,
    /// Nobody is waiting for this answer any more.
    Stale,
}

impl Unsaved {
    /// A store was not closed. While the app is being left the question is
    /// about all of them already, and this says nothing new.
    pub fn refused(&mut self, unsaved: UnsavedStore) {
        if self.leaving.is_some() {
            return;
        }
        match self.stores.iter_mut().find(|s| s.store_id == unsaved.store_id) {
            Some(known) => *known = unsaved,
            None => self.stores.push(unsaved),
        }
        self.trying = false;
        self.shown = true;
    }

    /// A store closed, or is gone: nothing more to ask about it.
    pub fn closed(&mut self, store_id: StoreId) {
        let before = self.stores.len();
        self.stores.retain(|s| s.store_id != store_id);
        if self.leaving.is_none() && self.stores.is_empty() && before > 0 {
            self.dismiss();
        }
    }

    /// Closing failed for another reason than a disk: the buttons work again.
    pub fn close_failed(&mut self) {
        if self.leaving.is_none() {
            self.trying = false;
        }
    }

    /// The app is asked to be left, or to try again: the question to send.
    /// `sent`: how many commands went out before it, itself included.
    pub fn leave(&mut self, leave: Leave, sent: u64) -> u64 {
        if self.leaving.is_none() {
            // A dialog about closed stores gives way to the one about all.
            self.stores.clear();
            self.shown = false;
        }
        self.leaving = Some(leave);
        self.trying = true;
        self.sent = sent;
        self.ask += 1;
        self.ask
    }

    /// Question `ask` has been waiting a moment: the dialog says so, and
    /// offers to leave without the answer, or to ask again (a question the
    /// backend was too far behind to take is never answered).
    pub fn waited(&mut self, ask: u64) -> bool {
        if ask != self.ask || self.leaving.is_none() || !self.trying {
            return false;
        }
        self.trying = false;
        !std::mem::replace(&mut self.shown, true)
    }

    /// The answer to question `ask`: the stores that are not saved. `sent`:
    /// how many commands have gone out by now; the answer knows nothing of
    /// the ones after the question.
    pub fn answered(&mut self, ask: u64, unsaved: Vec<UnsavedStore>, sent: u64) -> Answer {
        let Some(leave) = self.leaving.filter(|_| ask == self.ask) else { return Answer::Stale };
        if unsaved.is_empty() && sent != self.sent {
            return Answer::Again(leave);
        }
        if unsaved.is_empty() {
            self.dismiss();
            return Answer::Go(leave);
        }
        self.stores = unsaved;
        self.trying = false;
        self.shown = true;
        Answer::Ask
    }

    /// The dialog is put away: the stores stay open, and so does the app.
    pub fn dismiss(&mut self) {
        *self = Unsaved { ask: self.ask + 1, ..Unsaved::default() };
    }

    /// What closing anyway is called here.
    pub fn anyway(&self) -> &'static str {
        match self.leaving {
            None => "Close Anyway",
            Some(Leave::Quit) => "Quit Anyway",
            Some(Leave::Update) => "Update Anyway",
        }
    }

    /// What stands now and what is lost by going on. `synced`: one of these
    /// stores also syncs, so what already went out is on the other side.
    pub fn consequence(&self, synced: bool) -> String {
        if self.stores.is_empty() {
            let going = if self.leaving == Some(Leave::Update) { "update" } else { "quit" };
            return format!("Pimble is still busy, and will {going} as soon as your changes are saved. If you {going} now instead, some may be lost.");
        }
        let (stands, going) = match self.leaving {
            None if self.stores.len() == 1 => ("The store is still open, with those changes in it.", "close it"),
            None => ("The stores are still open, with those changes in them.", "close them"),
            Some(Leave::Quit) => ("Pimble is still open, with those changes in it.", "quit"),
            Some(Leave::Update) => ("Pimble is still open, with those changes in it.", "update"),
        };
        let except = if synced { ", except what has already synced" } else { "" };
        format!("{stands} If you {going} anyway, they are lost{except}.")
    }
}

/// Close `store_id`, as the store row's menu and File > Close Store ask.
pub fn close(store: AppStore, store_id: StoreId) {
    store.send(BackendCommand::CloseStore { store_id, force: false });
}

/// "Try Again".
pub fn try_again(store: AppStore) {
    let now = untracked(|| store.unsaved.get());
    match now.leaving {
        Some(leave) => ask_to_leave(store, leave),
        None => close_all(store, &now, false),
    }
}

/// "Close Anyway", "Quit Anyway".
pub fn go_anyway(store: AppStore) {
    let now = untracked(|| store.unsaved.get());
    match now.leaving {
        Some(leave) => {
            store.unsaved.update(Unsaved::dismiss);
            leave_now(store, leave);
        }
        None => close_all(store, &now, true),
    }
}

fn close_all(store: AppStore, now: &Unsaved, force: bool) {
    store.unsaved.update(|u| u.trying = true);
    for s in &now.stores {
        store.send(BackendCommand::CloseStore { store_id: s.store_id, force });
    }
}

/// Send the edits a view holds back for a moment to send them together.
pub(crate) fn send_what_waits(store: AppStore) {
    crate::boards::send_held(store);
}

/// `BackendEvent::AllSaved`.
pub(crate) fn all_saved(store: AppStore, ask: u64, unsaved: Vec<UnsavedStore>) {
    let mut answer = Answer::Stale;
    send_what_waits(store);
    let sent = crate::protocol::sent();
    store.unsaved.update(|u| answer = u.answered(ask, unsaved, sent));
    match answer {
        Answer::Go(leave) => leave_now(store, leave),
        Answer::Again(leave) => ask_to_leave(store, leave),
        Answer::Ask => show_window(),
        Answer::Stale => {}
    }
}

#[cfg(feature = "native")]
use crate::leaving::{ask_to_leave, leave_now, show_window};

/// A browser tab closes without asking the page: there is no quitting to
/// hold back, and nothing here asks to.
#[cfg(not(feature = "native"))]
mod tab {
    use super::{AppStore, Leave};

    pub(super) fn ask_to_leave(_store: AppStore, _leave: Leave) {}
    pub(super) fn leave_now(_store: AppStore, _leave: Leave) {}
    pub(super) fn show_window() {}
}
#[cfg(not(feature = "native"))]
use tab::{ask_to_leave, leave_now, show_window};

#[cfg(test)]
mod tests {
    use super::*;

    fn unsaved(name: &str) -> UnsavedStore {
        UnsavedStore { store_id: StoreId::new(), name: name.into(), nodes: Vec::new(), reason: "its folder /x is no longer there".into() }
    }

    #[test]
    fn stores_refused_one_after_another_share_one_dialog() {
        let (a, b) = (unsaved("A"), unsaved("B"));
        let mut u = Unsaved::default();
        u.refused(a.clone());
        u.refused(b.clone());
        u.refused(UnsavedStore { reason: "its disk can only be read".into(), ..a.clone() });
        assert_eq!(u.stores.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["A", "B"]);
        assert_eq!(u.stores[0].reason, "its disk can only be read", "the latest answer");
        assert!(u.shown && u.consequence(false).contains("stores are still open"));
        u.closed(a.store_id);
        assert!(u.shown, "B is still asked about");
        u.closed(b.store_id);
        assert!(!u.shown);
    }

    #[test]
    fn the_app_leaves_once_everything_is_saved() {
        let mut u = Unsaved::default();
        let ask = u.leave(Leave::Quit, 7);
        assert!(!u.shown, "a save that takes no time shows nothing");
        assert_eq!(u.answered(ask, Vec::new(), 7), Answer::Go(Leave::Quit));
        assert!(!u.waited(ask), "answered already");
    }

    #[test]
    fn the_app_stays_while_something_is_not_saved() {
        let mut u = Unsaved::default();
        let ask = u.leave(Leave::Update, 7);
        assert_eq!(u.answered(ask, vec![unsaved("A")], 7), Answer::Ask);
        assert!(u.shown && !u.trying);
        assert_eq!(u.anyway(), "Update Anyway");
        let again = u.leave(Leave::Update, 7);
        assert!(u.shown && u.trying && u.stores.len() == 1, "Try Again keeps the dialog as it is");
        assert_eq!(u.answered(again, Vec::new(), 7), Answer::Go(Leave::Update));
    }

    #[test]
    fn a_slow_save_is_said_and_can_be_dismissed() {
        let mut u = Unsaved::default();
        let ask = u.leave(Leave::Quit, 7);
        assert!(u.waited(ask) && u.shown);
        assert!(!u.trying, "Try Again can ask once more");
        assert!(u.consequence(false).contains("will quit as soon as your changes are saved"));
        u.dismiss();
        assert_eq!(u.answered(ask, Vec::new(), 7), Answer::Stale, "a quit that was called off does not happen later");
        assert!(!u.waited(ask));
    }

    #[test]
    fn a_question_that_is_never_answered_can_be_asked_again() {
        let mut u = Unsaved::default();
        let first = u.leave(Leave::Quit, 7);
        u.answered(first, vec![unsaved("A")], 7);
        let lost = u.leave(Leave::Quit, 8);
        assert!(u.trying && !u.waited(lost), "shown already");
        assert!(!u.trying);
        let ask = u.leave(Leave::Quit, 9);
        assert_eq!(u.answered(ask, Vec::new(), 9), Answer::Go(Leave::Quit));
    }

    #[test]
    fn only_the_last_question_is_answered() {
        let mut u = Unsaved::default();
        let first = u.leave(Leave::Quit, 7);
        let second = u.leave(Leave::Quit, 7);
        assert_eq!(u.answered(first, Vec::new(), 7), Answer::Stale);
        assert_eq!(u.answered(second, Vec::new(), 7), Answer::Go(Leave::Quit));
    }

    /// Typed while the stores were being written: the answer does not cover
    /// it, so it is asked again before the app goes.
    #[test]
    fn an_edit_after_the_question_is_saved_too() {
        let mut u = Unsaved::default();
        let ask = u.leave(Leave::Quit, 7);
        assert_eq!(u.answered(ask, Vec::new(), 8), Answer::Again(Leave::Quit));
        assert!(u.leaving.is_some(), "still leaving");
        let again = u.leave(Leave::Quit, 9);
        assert_eq!(u.answered(again, Vec::new(), 9), Answer::Go(Leave::Quit));
    }

    #[test]
    fn quitting_takes_over_a_dialog_about_a_store() {
        let mut u = Unsaved::default();
        u.refused(unsaved("A"));
        let ask = u.leave(Leave::Quit, 7);
        assert!(!u.shown && u.stores.is_empty());
        u.refused(unsaved("B"));
        assert!(u.stores.is_empty(), "the answer names every store");
        assert_eq!(u.answered(ask, vec![unsaved("A"), unsaved("B")], 7), Answer::Ask);
        assert_eq!(u.stores.len(), 2);
    }

    #[test]
    fn what_is_lost_is_said_as_it_is() {
        let mut u = Unsaved::default();
        u.refused(unsaved("A"));
        assert_eq!(u.consequence(false), "The store is still open, with those changes in it. If you close it anyway, they are lost.");
        assert!(u.consequence(true).ends_with("they are lost, except what has already synced."));
    }
}
