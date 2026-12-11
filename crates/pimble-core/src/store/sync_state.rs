//! A store's link state.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::NodeId;

/// Synchronization state of a store
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SyncState {
    /// Not connected to any remote
    Offline,

    /// Currently synchronizing
    Syncing,

    /// Successfully synchronized
    Synced {
        /// When the last sync completed
        last_sync: DateTime<Utc>,
    },

    /// Has unresolved conflicts
    Conflict {
        /// Details about each conflict
        details: Vec<ConflictInfo>,
    },

    /// One side runs a Pimble too old for the other's documents
    /// (docs/FORMAT_GATE_CONTRACT.md section 4): the link neither reconciles
    /// nor sends until that side is updated. Nothing is changed on either
    /// side meanwhile.
    UpdateRequired {
        /// Which side is too old.
        by: UpdateBy,
    },
}

/// Whose Pimble must be updated for a link to work again
/// (docs/FORMAT_GATE_CONTRACT.md section 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateBy {
    /// This device: the remote refused it (`-32012 update_required`), the
    /// store holds changes from a newer Pimble than this one.
    This,
    /// The other side: its `reads` is below the store's format, so this
    /// side does not send to it.
    Remote,
}

impl UpdateBy {
    /// The sentence that says what is wrong.
    pub fn sentence(self) -> &'static str {
        match self {
            UpdateBy::This => "This store has changes from a newer Pimble.",
            UpdateBy::Remote => "The other side runs an older Pimble that cannot read this store's changes.",
        }
    }
}

impl SyncState {
    /// Check if the store is currently synced
    pub fn is_synced(&self) -> bool {
        matches!(self, SyncState::Synced { .. })
    }

    /// Check if there are conflicts
    pub fn has_conflicts(&self) -> bool {
        matches!(self, SyncState::Conflict { .. })
    }

    /// Whose Pimble must be updated, when that is what stops the link.
    pub fn update_required(&self) -> Option<UpdateBy> {
        match self {
            SyncState::UpdateRequired { by } => Some(*by),
            _ => None,
        }
    }

    /// Whether `other` is the same state as this one but for `Synced`'s
    /// time: a link logs and announces only a change of state, never
    /// `last_sync` advancing.
    pub fn same_kind(&self, other: &SyncState) -> bool {
        match (self, other) {
            (SyncState::Synced { .. }, SyncState::Synced { .. }) => true,
            (SyncState::Conflict { .. }, SyncState::Conflict { .. }) => true,
            (SyncState::UpdateRequired { by: a }, SyncState::UpdateRequired { by: b }) => a == b,
            (a, b) => std::mem::discriminant(a) == std::mem::discriminant(b),
        }
    }
}

/// Information about a sync conflict
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictInfo {
    /// The node with the conflict
    pub node_id: NodeId,

    /// Description of the conflict
    pub description: String,

    /// When the conflict was detected
    pub detected_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_required_says_whose_and_round_trips() {
        let state = SyncState::UpdateRequired { by: UpdateBy::Remote };
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(json, serde_json::json!({ "state": "update_required", "by": "remote" }));
        let back: SyncState = serde_json::from_value(json).unwrap();
        assert_eq!(back.update_required(), Some(UpdateBy::Remote));
        assert_eq!(SyncState::Offline.update_required(), None);
        assert_eq!(UpdateBy::This.sentence(), "This store has changes from a newer Pimble.");
    }
}
