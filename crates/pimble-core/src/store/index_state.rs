//! How a store's search index is doing on this device.

use serde::{Deserialize, Serialize};

/// How a store's search index is doing on this device
/// (docs/STARTUP_CONTRACT.md "Search never holds a store's opening").
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum IndexState {
    /// Searchable (and the state of a store that has no index here).
    #[default]
    Ready,
    /// Being opened.
    Opening,
    /// Being built from the store's notes: `done` of `total` so far.
    Rebuilding { done: usize, total: usize },
    /// Another program on this computer holds it (a Pimble server that is
    /// handing over): it is opened again when that one lets go, never
    /// rebuilt over.
    Held,
    /// It could not be opened: the sentence that says why. Search skips the
    /// store until "Rebuild search index".
    Unavailable { reason: String },
}

impl IndexState {
    pub fn is_ready(&self) -> bool {
        matches!(self, IndexState::Ready)
    }

    /// Whether search over the store may miss notes because its index is
    /// still on its way (not ready, and not given up on).
    pub fn is_indexing(&self) -> bool {
        matches!(self, IndexState::Opening | IndexState::Rebuilding { .. } | IndexState::Held)
    }

    /// The quiet words on the store's row while its index is on its way:
    /// "indexing 484 notes", "indexing 120 of 484 notes", "opening search";
    /// empty when there is nothing to say.
    pub fn row_words(&self) -> String {
        let notes = |n: usize| if n == 1 { "1 note".to_string() } else { format!("{n} notes") };
        match self {
            IndexState::Ready => String::new(),
            IndexState::Opening => "opening search".to_string(),
            IndexState::Rebuilding { done: 0, total } => format!("indexing {}", notes(*total)),
            IndexState::Rebuilding { done, total } => format!("indexing {done} of {}", notes(*total)),
            IndexState::Held => "search waiting".to_string(),
            IndexState::Unavailable { .. } => "search unavailable".to_string(),
        }
    }

    /// The row's tooltip for the same.
    pub fn row_tooltip(&self) -> String {
        match self {
            IndexState::Ready => String::new(),
            IndexState::Opening => "Opening this store's search index. Search may miss its notes until it is open.".to_string(),
            IndexState::Rebuilding { .. } => "Building this store's search index. Search may miss its notes until it is done.".to_string(),
            IndexState::Held => "Another Pimble program on this computer still holds this store's search index. It opens as soon as that program lets go.".to_string(),
            IndexState::Unavailable { reason } => format!("This store's search index could not be opened: {reason}. View > Rebuild search index tries again."),
        }
    }

    /// What a search covering stores still being indexed says above its
    /// results: "Personal is still being indexed; results may be
    /// incomplete." Empty for none.
    pub fn search_note(names: &[String]) -> String {
        match names {
            [] => String::new(),
            [one] => format!("{one} is still being indexed; results may be incomplete."),
            [init @ .., last] => format!("{} and {last} are still being indexed; results may be incomplete.", init.join(", ")),
        }
    }
}
