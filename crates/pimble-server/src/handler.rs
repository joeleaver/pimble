//! RPC method handlers.
//!
//! A store is its node documents (docs/NODE_DOCUMENT_CONTRACT.md): one yrs
//! document per node holding its text, its place in the tree and its
//! metadata, read through `pimble_store::StoreManager`'s `Tree`. Every write
//! reaches a document by one of two paths, and both end the same way:
//!
//! - A tree RPC (`createNode`, `moveNode`, `deleteNode`, `undeleteNode`,
//!   `updateNodeMetadata`, `createMount`) asks the store for the operation
//!   and gets a `TreeEdit` back: per document it touched, the update its
//!   transaction produced. The handler flushes, then broadcasts one
//!   notification per touched document carrying that document's bytes: the
//!   RPC's own kind for the node it acted on, `TreeStructure { [id] }` for
//!   every other document (a parent's list, a descendant's tombstone).
//! - `applyEdit` (a client's keystroke, a sync or vault link relaying a
//!   peer's update) merges any update into a document through
//!   [`RpcHandler::apply_node_update_from`], which derives the kinds from
//!   what the merge changed (see `pimble_crdt::derive_changes`) and broadcasts them with
//!   the same bytes. A merge that changed nothing does nothing at all
//!   (docs/history/HARDENING_CONTRACT.md decision 8).
//!
//! Who may reach what (docs/NODE_DOCUMENT_CONTRACT.md section 5): `authorize`
//! judges the store, and for a share's member (a grant with a role per
//! shared root) every RPC that names a document or a node judges that too,
//! against the scopes of the member's roots ([`Reach`](reach::Reach)): a
//! vault store's published scope sets, a plain store's own tree. Outside
//! every scope is "no grant for this document", whether or not the document
//! exists; in a scope the member only reads, a write is the reader's one
//! sentence. Lists (`getChildren`, `getNodes`, `syncNodes`, `vaultListDocs`,
//! `search`) leave out what is not the member's, and a notification reaches
//! a scoped subscriber only when its document is in scope as it is sent
//! ([`Delivery`](subscriptions::Delivery)), so a member never learns
//! another document's id. The same sentence refuses a write on a replica
//! this device holds as a reader (`reject_if_read_only`).
//!
//! So a subscriber never needs to refetch to stay in step: a sync link
//! forwards the bytes of every document notification as an `applyEdit`, and
//! an editor merges them. The tree is settled by `Tree::repair` after a
//! merged update touched structure, debounced so one peer's edit, which is
//! several documents' updates, is applied whole before repair judges it
//! (see [`Repair`]).
//!
//! This file holds [`RpcHandler`] itself; each module under `handler/` holds
//! one part of its work, and `api` is the RPC trait, each method handing its
//! request to the module that answers it.

mod account;
mod api;
mod app;
mod blobs;
mod cloud;
mod diagnostics;
mod edits;
mod entries;
mod match_nodes;
mod flush;
mod format_gate;
mod hosted;
mod hosted_plain;
mod index;
mod indexer;
mod links;
mod mount_sources;
mod mounts;
mod moves;
mod nodes;
mod notifications;
mod outbox;
mod presence;
mod reach;
mod repair;
mod replicas;
mod search;
mod setup;
mod shares;
mod stores;
mod subscriptions;
mod tree_edits;
mod vault;
mod who_can_open;

pub(crate) use entries::announced_entry;
pub(crate) use format_gate::Writer;
pub(crate) use indexer::index_events_for;
pub(crate) use reach::{plain_scope, scope_set_of};
pub(crate) use repair::{Placement, Repair};
pub(crate) use setup::state_root_beside;
pub use subscriptions::LocalChange;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::Extensions;
use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::{IndexState, StoreId};
use pimble_rpc::to_rpc_error;
use pimble_store::StoreManager;
use tokio::sync::RwLock;

use crate::keystore::Keystore;
use crate::principal::Principal;
use crate::sync_link::SyncLinkHandle;
use crate::vault_link::VaultLinkHandle;

use flush::FlushDebouncer;
use indexer::{IndexHandle, PendingIndex};
use mounts::MountTracking;
use repair::RepairDebouncer;
use subscriptions::SubscriptionRegistry;

/// A request the person can fix, in a sentence.
fn invalid_params(message: impl Into<String>) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(jsonrpsee::types::error::INVALID_PARAMS_CODE, message.into(), None::<()>)
}

/// Whether an `applyEdit`'s `client_id` is a link of another server
/// relaying a peer's edit (`crate::sync_link`, `crate::vault_link`) rather
/// than a person editing here. The id is the one thing a relayed edit
/// carries that says so.
fn is_link_client(client_id: &str) -> bool {
    client_id.starts_with("sync-link:") || client_id.starts_with("vault-link:")
}

/// Whether a call's writes are this device's own: the operator's (the app,
/// the CLI, an MCP server on loopback) or an agent's acting for the account
/// signed in here. A member connected with their own token (to a hosted
/// server, a relay face) writes on their own device, which notifies for
/// them (docs/NOTIFICATIONS_CONTRACT.md section 1).
fn writes_here(ext: &Extensions, principal: &Principal) -> bool {
    matches!(principal, Principal::Service) || ext.get::<crate::agents::AgentConnection>().is_some()
}

/// RPC handler implementation.
///
/// A bag of `Arc`s, `Clone` for that reason: a store's `SyncLink` owns a
/// clone so it can apply a peer's updates on the same live state as every
/// other client (docs/SYNC_CONTRACT.md decision 1).
#[derive(Clone)]
pub struct RpcHandler {
    store_manager: Arc<RwLock<StoreManager>>,
    subscriptions: Arc<RwLock<SubscriptionRegistry>>,
    flush_debouncer: Arc<FlushDebouncer>,
    /// Debounced tree repairs after merged structural updates (see [`Repair`]).
    repairs: Arc<RepairDebouncer>,
    /// One open `SearchIndex` per open store, under `<store dir>/index/rhypedb/`.
    /// Opened when a store opens, closed (removed) when it closes.
    indexes: Arc<RwLock<HashMap<StoreId, IndexHandle>>>,
    /// The indexes on their way: opened (and rebuilt when they must be) in
    /// the background after their store answered its open
    /// (docs/STARTUP_CONTRACT.md).
    pending_indexes: Arc<Mutex<HashMap<StoreId, PendingIndex>>>,
    /// What each open store's index is doing (`IndexState`); a store with
    /// no entry is ready, or has no index here.
    index_states: Arc<Mutex<HashMap<StoreId, IndexState>>>,
    /// One lock per store being loaded outside the manager's lock, so two
    /// opens of one store never load it twice (`openStore`).
    loading: Arc<tokio::sync::Mutex<HashMap<StoreId, Arc<tokio::sync::Mutex<()>>>>>,
    /// Which answer about who is in a store's shares is the latest
    /// (`crate::people`).
    people_refreshes: Arc<crate::people::Refreshes>,
    /// Whether every `SearchIndex::open` call below should ask for semantic
    /// search. `true` unless `PimbleServer::start`'s model warm-up (see
    /// `warm_embedding_model` there) failed — a failure means the model
    /// isn't cached and probably can't be downloaded, so passing `true`
    /// anyway would just start a background worker that lazily retries (and
    /// re-fails) the same download per store. `false` here makes every store
    /// open keyword-only instead; it never disables an already-open index.
    /// (A browser's worker opens every index in memory, keyword only.)
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    semantic_available: bool,
    /// The embedding model's warm-up, when the server started it beside
    /// itself rather than before (docs/STARTUP_CONTRACT.md "Built"): an index
    /// open waits for its answer, nothing else does.
    semantic_warmup: Option<(tokio::sync::watch::Receiver<Option<bool>>, Arc<tokio::sync::Notify>)>,
    /// One running [`SyncLinkHandle`] per replica-linked store
    /// (docs/SYNC_CONTRACT.md). Populated by `openStore` (from `sync.json`)
    /// and `setStoreSync`/`addRemoteStore`; removed (after `stop()`) by
    /// `closeStore` and `setStoreSync(None)`.
    links: Arc<RwLock<HashMap<StoreId, SyncLinkHandle>>>,
    /// Saved per-remote credentials (docs/history/HARDENING_CONTRACT.md decision 4),
    /// resolved whenever this server connects to a remote and consulted (or
    /// updated) only by `add_remote_store`, `set_store_sync`,
    /// `list_remote_stores` and the sync link's own connect.
    credentials: Arc<crate::credentials::CredentialStore>,
    /// Where this server creates replicas (`addRemoteStore` with
    /// `path: None`, and every replica a remote mount's resolution creates)
    /// and, equivalently, which directory makes a store a replica for
    /// `Store::is_replica` and `removeReplica`.
    /// [`default_replicas_dir`](setup::default_replicas_dir) unless `ServerConfig::replicas_dir` overrides it.
    replicas_dir: Arc<PathBuf>,
    /// Mounts resolved so far and replica creations in flight
    /// (docs/history/REMOTE_MOUNTS_CONTRACT.md decisions 5 and 8).
    mounts: Arc<Mutex<MountTracking>>,
    /// One running [`VaultLinkHandle`] per vault-linked store
    /// (docs/CRYPTO_CONTRACT.md), the vault-mode counterpart of `links`.
    /// Populated by `openStore` (from `sync.json`'s `mode: "vault"`),
    /// `cloudHostStore` and `cloudAddHostedStore`; removed (after `stop()`)
    /// by `closeStore`.
    vault_links: Arc<RwLock<HashMap<StoreId, VaultLinkHandle>>>,
    /// This server's signed-in Pimble Cloud account and unwrapped store
    /// keys (docs/CRYPTO_CONTRACT.md), consulted by the `cloud*` RPCs and by
    /// every `VaultLink`.
    keystore: Arc<Keystore>,
    /// What this device knows of the shares it keeps up, as their owner's
    /// (docs/NODE_DOCUMENT_CONTRACT.md section 5; `crate::share`).
    shares: Arc<crate::share::Shares>,
    /// What is shared from this computer (docs/RELAY_CONTRACT.md): the relay
    /// face, the twins it holds and the tunnel to Pimble Cloud's relay
    /// (`crate::relay_face`). Nothing of it runs until a store is relayed.
    relay: Arc<crate::relay_face::RelayHost>,
    /// How often a connected vault link asks whether the account's grant on
    /// its store has changed (`crate::grant::GRANT_CHECK_EVERY` unless
    /// `ServerConfig::grant_check_interval` says otherwise).
    grant_check_every: Duration,
    /// How a link that lost its connection spaces its attempts
    /// (`crate::link_retry`; `ServerConfig::link_retry`).
    link_retry: crate::link_retry::LinkRetry,
    /// Whether this server's vault links report what they hold and compare
    /// it with the other devices' reports (docs/CONVERGENCE_CONTRACT.md wave
    /// 1). Always, but for a test showing what happens without.
    vault_reports: bool,
    /// How long a document's difference must last, with the link connected,
    /// before it is out of step (docs/CONVERGENCE_CONTRACT.md section 4).
    out_of_step_after: Duration,
    /// How long a parked update waits, every reporting device lacking what it
    /// waits for, before it is set aside (docs/CONVERGENCE_CONTRACT.md
    /// section 5).
    set_aside_after: Duration,
    /// Faults a test injects into the vault links (`crate::faults`).
    link_faults: Option<Arc<crate::faults::LinkFaults>>,
    /// This computer's device id in each vault-linked store, and the reports
    /// it has answered (`crate::devices`: the `device` section of each store's
    /// `sync-state.json` in its state directory, never in a store's folder).
    devices: Arc<crate::devices::Devices>,
    /// This device's AI agents (docs/AGENTS_CONTRACT.md), on the app's own
    /// server; `None` elsewhere, where the agent RPCs answer that there are
    /// none here.
    agents: Option<Arc<crate::agents::AgentRegistry>>,
    /// The running server's own handle, and whether it hands over to a newer
    /// local one (`handOver`): set by `PimbleServer::start` for the app's
    /// loopback server only.
    hand_over: Arc<std::sync::Mutex<Option<ListenerHandle>>>,
    hands_over: bool,
    /// The MCP endpoint the running server serves, ended with it when it
    /// hands over as `PimbleServer::stop` ends it (docs/MCP_CONTRACT.md).
    #[cfg(not(target_arch = "wasm32"))]
    mcp: Arc<std::sync::Mutex<Option<crate::mcp_http::McpEndpoint>>>,
    /// What `serverInfo` says this server is: this build's version.
    version: Arc<str>,
    /// Who is in which document, in memory only (docs/PRESENCE_CONTRACT.md;
    /// `crate::presence`).
    presence: Arc<crate::presence::PresenceHub>,
    /// Bumped whenever something Pimble Cloud's state is made of may have
    /// changed (a link's state, a sign-in or out); the tunnel has its own
    /// watch (`RelayHost::watch_tunnel`). `subscribeCloudConnection` hears both.
    cloud_changes: Arc<tokio::sync::watch::Sender<u64>>,
    /// The Pimble windows hearing `openInApp`, oldest first.
    app_links: Arc<crate::app_links::AppLinks>,
    /// Notices sent and received (docs/NOTIFICATIONS_CONTRACT.md, `crate::notices`).
    notices: Arc<crate::notices::Notices>,
    /// Writes signed-in people made here, for watches (`crate::writes`).
    writes: Arc<crate::writes::Writes>,
    /// Which pictures each document names, per its state vector
    /// (docs/IMAGES_CONTRACT.md "Who may read a blob", "Replication").
    pictures: Arc<crate::pictures::PictureRefs>,
    /// One folder task per plain store open here (docs/STORE_FOLDERS_CONTRACT.md
    /// rule 3, `crate::folder_watch`): its folder watched, merged, announced.
    folders: Arc<std::sync::Mutex<HashMap<StoreId, crate::folder_watch::FolderTask>>>,
    /// The other computers each open store's folder names (rule 5).
    computers: Arc<std::sync::Mutex<HashMap<StoreId, Vec<pimble_core::OtherComputer>>>>,
    /// The disk this server keeps everything on (docs/ONE_CODEBASE_CONTRACT.md
    /// seam B): its store manager's, so the stores, their state directories,
    /// the keystore, the credentials, the agents file and the relay twins
    /// are on one disk.
    disk: pimble_host::Disk,
    /// How this server reaches the accounts service (seam D).
    http: Arc<dyn pimble_host::http::Http>,
    /// What every task, timer and clock of this server goes through (seam
    /// C): its store manager's, like the disk.
    runtime: pimble_host::Runtime,
    /// The document formats this server's build reads and writes
    /// (docs/FORMAT_GATE_CONTRACT.md): its store manager's, like the disk.
    formats: pimble_core::format::Formats,
}

/// What a whole replica of a store shared from another computer is called
/// here until the person names it: the accounts service holds no name for a
/// relayed store (docs/RELAY_CONTRACT.md), by design.
const RELAYED_PLACEHOLDER_NAME: &str = "Shared from another computer";

/// What `handOver` stops: the desktop's jsonrpsee server. A browser's worker
/// listens on nothing, so it never holds one.
#[cfg(not(target_arch = "wasm32"))]
pub type ListenerHandle = jsonrpsee::server::ServerHandle;
#[cfg(target_arch = "wasm32")]
pub type ListenerHandle = std::convert::Infallible;

#[cfg(not(target_arch = "wasm32"))]
fn stop_listener(handle: ListenerHandle) {
    let _ = handle.stop();
}

#[cfg(target_arch = "wasm32")]
fn stop_listener(handle: ListenerHandle) {
    match handle {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_clients_are_told_apart_by_their_id() {
        assert!(is_link_client("sync-link:1234"));
        assert!(is_link_client("vault-link:1234"));
        assert!(!is_link_client("pimble-cli"));
        assert!(!is_link_client("app-7f3a"));
    }
}
