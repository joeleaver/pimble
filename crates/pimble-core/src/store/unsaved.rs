//! A store with changes its folder could not be given
//! (docs/DOCS_AT_REST_CONTRACT.md "When a file cannot be written").

use serde::{Deserialize, Serialize};

use super::StoreId;
use crate::NodeId;

/// An open store holding changes that are on no disk: which, and why. What
/// a save that failed answers, and what closing the store is refused with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnsavedStore {
    pub store_id: StoreId,
    /// The store's name, as this computer calls it.
    pub name: String,
    /// The nodes whose latest edits no file holds. Empty when only the
    /// store's own record (`manifest.json`) could not be written.
    pub nodes: Vec<NodeId>,
    /// Why, in plain words that read after a colon or in parentheses: no
    /// capital, no period.
    pub reason: String,
}

impl UnsavedStore {
    /// The whole sentence, for a client that shows a message as it is and
    /// for logs.
    pub fn sentence(&self) -> String {
        format!("Some changes in \u{201c}{}\u{201d} could not be saved to disk: {}.", self.name, self.reason)
    }
}
