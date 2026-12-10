//! What this device knows of each share's state: derived, in memory only.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, Utc};
use pimble_core::{NodeId, StoreId, SyncState};
use tracing::info;

use crate::handler::RpcHandler;

/// How far the hosted-server half of a share's upkeep is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Reach {
    /// The store's vault link is down.
    #[default]
    Offline,
    /// Connected, and something is still owed: a wrap, the scope.
    Pending,
    /// Every document under the share is wrapped and the scope is published.
    Settled,
}

#[derive(Default)]
pub(super) struct Status {
    pub(super) reach: Reach,
    /// An active member is still without the key (the sweep hands it over).
    pub(super) keys_pending: bool,
    settled_at: Option<DateTime<Utc>>,
    /// The kind of state last sent to subscribers: transitions only.
    told: Option<u8>,
}

impl Status {
    pub(super) fn state(&self) -> SyncState {
        match self.reach {
            Reach::Offline => SyncState::Offline,
            Reach::Pending => SyncState::Syncing,
            Reach::Settled if self.keys_pending => SyncState::Syncing,
            Reach::Settled => SyncState::Synced { last_sync: self.settled_at.unwrap_or_else(Utc::now) },
        }
    }
}

fn state_kind(state: &SyncState) -> u8 {
    match state {
        SyncState::Offline => 0,
        SyncState::Syncing => 1,
        SyncState::Synced { .. } => 2,
        SyncState::Conflict { .. } => 3,
    }
}

/// The shares this server keeps up, as far as their state goes: what
/// `cloudShareInfo` answers and `ShareStateChanged` announces. Derived and
/// in memory only; the shares themselves are the markers in the tree.
pub struct Shares {
    pub(super) sweep_every: Duration,
    statuses: Mutex<HashMap<(StoreId, NodeId), Status>>,
    /// Whether the signed-in account owns a store, as its vault link last
    /// read it at connect. The sweep asks nothing of the accounts service
    /// for a store the account does not own.
    owners: Mutex<HashMap<StoreId, bool>>,
}

impl Shares {
    pub(crate) fn new(sweep_every: Duration) -> Self {
        Self { sweep_every, statuses: Mutex::new(HashMap::new()), owners: Mutex::new(HashMap::new()) }
    }

    async fn update(&self, handler: &RpcHandler, store_id: StoreId, root: NodeId, change: impl FnOnce(&mut Status)) {
        let changed_to = {
            let mut statuses = self.statuses.lock().unwrap();
            let status = statuses.entry((store_id, root)).or_default();
            change(status);
            let state = status.state();
            let kind = state_kind(&state);
            if status.told == Some(kind) {
                None
            } else {
                status.told = Some(kind);
                Some(state)
            }
        };
        if let Some(state) = changed_to {
            info!("Share {} of store {} -> {:?}", root, store_id, state);
            handler.notify_share_state_changed(store_id, root, state).await;
        }
    }

    pub(super) async fn set_reach(&self, handler: &RpcHandler, store_id: StoreId, root: NodeId, reach: Reach) {
        self.update(handler, store_id, root, |status| {
            if reach == Reach::Settled && status.reach != Reach::Settled {
                status.settled_at = Some(Utc::now());
            }
            status.reach = reach;
        })
        .await;
    }

    /// The sweep's half of a share's state. It says nothing by itself
    /// before the link's upkeep has reported on the share: at a connect the
    /// sweep may well finish first, and "offline" would be news of nothing.
    pub(super) async fn set_keys_pending(&self, handler: &RpcHandler, store_id: StoreId, root: NodeId, pending: bool) {
        {
            let mut statuses = self.statuses.lock().unwrap();
            let status = statuses.entry((store_id, root)).or_default();
            if status.told.is_none() {
                status.keys_pending = pending;
                return;
            }
        }
        self.update(handler, store_id, root, |status| status.keys_pending = pending).await;
    }

    /// The share's state for an answer: what upkeep last reported, and
    /// until it has reported anything, whatever the link's state implies.
    pub(super) async fn state_of(&self, handler: &RpcHandler, store_id: StoreId, root: NodeId) -> SyncState {
        if let Some(status) = self.statuses.lock().unwrap().get(&(store_id, root)) {
            return status.state();
        }
        match handler.vault_link_state(store_id).await {
            Some(SyncState::Synced { .. }) => SyncState::Syncing,
            _ => SyncState::Offline,
        }
    }

    pub(super) fn all_settled(&self, store_id: StoreId, roots: &[NodeId]) -> bool {
        let statuses = self.statuses.lock().unwrap();
        roots.iter().all(|root| statuses.get(&(store_id, *root)).is_some_and(|status| status.reach == Reach::Settled))
    }

    pub(super) fn roots_of(&self, store_id: StoreId) -> Vec<NodeId> {
        self.statuses.lock().unwrap().keys().filter(|(store, _)| *store == store_id).map(|(_, root)| *root).collect()
    }

    /// The share is gone (stopped, or its marker went): nothing to report on.
    pub(super) fn forget(&self, store_id: StoreId, root: NodeId) {
        self.statuses.lock().unwrap().remove(&(store_id, root));
    }

    pub(crate) fn forget_store(&self, store_id: StoreId) {
        self.statuses.lock().unwrap().retain(|(store, _), _| *store != store_id);
        self.owners.lock().unwrap().remove(&store_id);
    }

    pub(super) fn set_owner(&self, store_id: StoreId, owner: bool) {
        self.owners.lock().unwrap().insert(store_id, owner);
    }

    pub(super) fn known_not_owner(&self, store_id: StoreId) -> bool {
        self.owners.lock().unwrap().get(&store_id) == Some(&false)
    }
}
