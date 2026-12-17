//! Replica sync links (docs/SYNC_CONTRACT.md).

use std::path::PathBuf;

use pimble_core::{NodeId, RelaySide, RemoteEndpoint, StoreAccess, StoreId, StoreKind, SyncState};
use serde::{Deserialize, Serialize};

// ============================================================================
// Replica Sync Operations (docs/SYNC_CONTRACT.md)
// ============================================================================

/// Create a local replica of `remote_store_id` as it exists on `remote`,
/// at `path`, linked to it. Answers with the opened store once the first
/// reconcile has finished (or after a timeout, with the current state).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddRemoteStoreRequest {
    pub remote: RemoteEndpoint,
    pub remote_store_id: StoreId,
    /// Where to create the replica. `None` lets the server choose:
    /// `<data dir>/pimble/replicas/<store id>.pimble`.
    #[serde(default)]
    pub path: Option<PathBuf>,
}

/// Link a local store to the same store on a remote server (`Some`) or
/// unlink it (`None`). The link is persisted in the store directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetStoreSyncRequest {
    pub store_id: StoreId,
    pub remote: Option<RemoteEndpoint>,
}

/// Ask for a store's sync link and its current state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetStoreSyncRequest {
    pub store_id: StoreId,
}

/// A store's sync link (`None` when unlinked) and the link's current state
/// (`SyncState::Offline` for an unlinked store as well). `remote.auth` is
/// always `AuthMethod::None`: a server never returns a credential.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetStoreSyncResponse {
    pub remote: Option<RemoteEndpoint>,
    pub state: SyncState,
    /// `Plain` (an ordinary sync link, or unlinked) or `Vault` (an
    /// encrypting vault link, docs/CRYPTO_CONTRACT.md) — mirrors
    /// `Store::sync_mode`. Missing in an older client's expectations: plain.
    #[serde(default)]
    pub sync_mode: StoreKind,
    /// What this device may change in the store, mirroring `Store::access`.
    #[serde(default)]
    pub access: StoreAccess,
    /// The roots only read while others are edited, mirroring
    /// `Store::read_only_roots`. With `access`, what a client watches to
    /// know that the `Node::access` of what it holds may have changed (a
    /// role the owner changed reaches a replica's `sync.json` when its link
    /// connects again).
    #[serde(default)]
    pub read_only_roots: Vec<NodeId>,
    /// The roots the account no longer holds (removed from that share, or
    /// the share was stopped), mirroring `Store::ended_roots`: still on this
    /// device, read only, and not shown. Missing from an older server: none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ended_roots: Vec<NodeId>,
    /// The roots that have not arrived on this device yet, mirroring
    /// `Store::awaited_roots`. A change to them, or to `root_node_id`, is
    /// announced as the link's state again (`SyncStateChanged`), as a change
    /// to `waiting` is. Missing from an older server: none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub awaited_roots: Vec<NodeId>,
    /// The store's own root, mirroring `Store::root_node_id`: an encrypted
    /// replica learns it from its first pull, after it was opened. Missing
    /// from an older server: as the store was opened with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_node_id: Option<NodeId>,
    /// A share's replica's roots, mirroring `Store::roots`: the link adds
    /// one itself when it finds the account was given another share of the
    /// store. Missing from an older server: as the store was opened with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roots: Option<Vec<NodeId>>,
    /// Whether the store is reached through Pimble Cloud's relay and from
    /// which end, mirroring `Store::relay` (docs/RELAY_CONTRACT.md).
    /// `sync_mode` is `Vault` for a relayed store either way.
    #[serde(default, skip_serializing_if = "RelaySide::is_none")]
    pub relay: RelaySide,
    /// Why a member's link to a relayed store is `Offline`, when the server
    /// knows: the relay answered that the owner's computer is not there
    /// (docs/RELAY_CONTRACT.md, close code 4404). False for every other
    /// reason a link is down, this device having no network included, so
    /// that nobody is told somebody else's computer is off when it is not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub owner_offline: bool,
    /// The documents the store's link is holding back, each with the
    /// sentence that says why (docs/SYNC_LIMITS_CONTRACT.md, "Saying what
    /// waits"), mirroring `Store::waiting`. Missing from an older server:
    /// none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting: Vec<pimble_core::WaitingDoc>,
    /// The documents out of step on this device (docs/CONVERGENCE_CONTRACT.md
    /// section 4), mirroring `Store::out_of_step`. A change to the list is
    /// announced as the link's state again (`SyncStateChanged`), as a change
    /// to `waiting` is. Missing from an older server: none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub out_of_step: Vec<pimble_core::OutOfStep>,
    /// How the store's search index is doing on this device, mirroring
    /// `Store::index` (docs/STARTUP_CONTRACT.md): asked after subscribing,
    /// so a client never misses the change to ready. Missing from an older
    /// server: ready.
    #[serde(default, skip_serializing_if = "pimble_core::IndexState::is_ready")]
    pub index: pimble_core::IndexState,
}

/// Ask this server for the stores a remote Pimble server has open. The
/// server connects to the remote itself, with `remote.auth` when it is not
/// `None` and otherwise with the credential it saved for that remote
/// (docs/history/HARDENING_CONTRACT.md decisions 4 and 5). Answers with
/// `ListStoresResponse`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListRemoteStoresRequest {
    pub remote: RemoteEndpoint,
}

/// Remove a replica: stop its sync link, close it, and delete its
/// directory. Refused for a store outside the server's replicas directory,
/// and for a replica whose link is not `Synced` unless `force`
/// (docs/history/HARDENING_CONTRACT.md decision 6).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoveReplicaRequest {
    pub store_id: StoreId,
    #[serde(default)]
    pub force: bool,
}
