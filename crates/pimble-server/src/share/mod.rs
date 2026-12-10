//! Sharing, the owner's half (docs/NODE_DOCUMENT_CONTRACT.md section 5).
//!
//! A share is a scoped grant on the owner's own hosted store: the shared
//! documents live in one place, the hosted twin, and everyone who holds the
//! share's key edits them there directly. An owner's device is never in the
//! path of anyone's edit. What it does is hand things over, and keep them
//! handed over:
//!
//! - **The share key**, a scope key made when the node is shared, named by
//!   the [`ShareMarker`] the node carries, wrapped to the owner's own
//!   account (so their other devices hold it too) and to every member.
//! - **Wraps of data keys**: every document under the node has its data key
//!   wrapped under the share key, and a document a member created, which
//!   the hosted server holds wrapped under the share key alone, gets the
//!   store key's wrap, so the owner's other devices and web app read it.
//! - **The scope set**: which documents are under the node, published to
//!   the hosted server from this device's own tree. What is published only
//!   grows until the share is stopped (docs/MOVE_CONTRACT.md, "Repair"):
//!   this device's own tree can reach fewer documents than a member
//!   already holds (a tombstone's chain still includes it, but a
//!   vandalized `parent_id` that also unlists a node, or another owner
//!   device mid-sync, can not), so a pass grows the hosted server's own
//!   account of the set rather than replacing it (see
//!   [`grown_scope`](upkeep::grown_scope)).
//!
//! Three pieces:
//!
//! - The `cloudShare*` RPC bodies (the `impl RpcHandler` in
//!   `rpc`), `Service`
//!   only, authorized by their stubs in `crate::handler`.
//! - [`Upkeep`], the hosted-server half of keeping a store's shares up. It
//!   rides the store's vault link (its connection, its keyring, its task;
//!   see `crate::vault_link`, "Share upkeep"), at every connect and a second
//!   after the tree last changed, whoever changed it. It reads the markers
//!   off the tree each time, so a marker that arrives through replication
//!   starts upkeep on that device and one that goes stops it, with nothing
//!   to keep in step.
//! - The key sweep ([`run_sweeper`]), a task of its own beside each vault
//!   link, because it talks to the accounts service and nothing else: at
//!   connect, every minute, and after an invite, every active member of a
//!   share who has no key yet is handed it. It also fetches the owner's own
//!   envelope of a share key this device lacks.
//!
//! **Nothing is hosted unless the person asked for it** (`CLAUDE.md`):
//! sharing never hosts. A store that is neither hosted nor shared from this
//! computer (docs/RELAY_CONTRACT.md) is refused with [`NOT_HOSTED_REFUSAL`]
//! before anything is asked of anyone. For a store that is shared from this
//! computer everything here is the same: "the hosted twin" is the twin on
//! this machine's relay face, and the vault link the upkeep rides is the
//! link to it.
//!
//! Only an owner's device keeps shares up: the accounts service takes
//! `PUT members` and the hosted server `setScope` from an owner and nobody
//! else, and only an owner's account holds its own envelope of a share key.

mod rpc;
mod status;
mod sweep;
mod upkeep;
mod wraps;

#[cfg(test)]
mod tests;

pub use status::Shares;
pub(crate) use sweep::run_sweeper;
pub(crate) use upkeep::{until, ShareCommand, Upkeep};

use std::time::Duration;

use pimble_core::{NodeId, ShareMarker, StoreId};
use pimble_crdt::Tree;
use pimble_store::StoreManager;

use crate::handler::RpcHandler;
use crate::keystore::SignedInAccount;

/// What "Share..." answers on a store that is neither hosted nor shared
/// from this computer. Sharing never hosts anything and never chooses for
/// the person: only "Host on Pimble Cloud..." uploads a store (Joe,
/// 2026-09-18), only `cloudRelayStore` shares one from this computer, and
/// the app offers both (docs/RELAY_CONTRACT.md).
pub const NOT_HOSTED_REFUSAL: &str = "Sharing needs this store hosted on Pimble Cloud or shared from this computer.";

/// What sharing from a store one does not own answers: a share's recipient,
/// or an editor of the whole store.
pub const ONLY_AN_OWNER_REFUSAL: &str = "Only an owner of this store can share from it. Nothing was changed.";

/// What changing a share (inviting, removing, stopping) answers on a device
/// that holds the store as a share's recipient or a reader. The accounts
/// service would refuse most of it anyway; all of it is refused here, so
/// that nothing half happens (a member may remove themself there, which is
/// leaving a share, not stopping one).
pub const NOT_YOURS_TO_CHANGE_REFUSAL: &str = "Only an owner of this store can change its shares. Nothing was changed.";

/// What stopping a share answers when Pimble Cloud cannot be reached:
/// stopping takes the members off the accounts service and the scope off
/// the hosted server, and half of that is worse than none.
pub const STOP_UNREACHABLE_REFUSAL: &str = "Pimble Cloud cannot be reached, so nothing was changed. Stop sharing again once this store is back online.";

const NOT_SIGNED_IN: &str = "no Pimble Cloud account is signed in";

/// How long after the tree last changed the upkeep waits before its pass
/// (one person's edit is several documents' updates), and how long a run of
/// changes can put it off.
const UPKEEP_DEBOUNCE: Duration = Duration::from_secs(1);
const UPKEEP_MAX_WAIT: Duration = Duration::from_secs(5);
/// How many round trips for documents' keys one pass makes before it lets
/// the link's loop turn: the pass runs in the link's task, and a folder of
/// hundreds of documents shared for the first time must not hold this
/// device's own edits up for the length of it. The pass picks up where it
/// left off (what is wrapped is remembered), and publishes once all is.
const PASS_BUDGET: usize = 64;
/// When a pass left something undone (a share key not here yet, a document
/// whose log this device has not read to its head), how soon it looks
/// again, doubling up to [`UPKEEP_MAX_RETRY`] while nothing else changes.
const UPKEEP_RETRY: Duration = Duration::from_secs(15);
const UPKEEP_MAX_RETRY: Duration = Duration::from_secs(300);
/// How often a store's key sweep runs unless the server's configuration
/// says otherwise (`ServerConfig::share_sweep_interval`).
pub(crate) const DEFAULT_SWEEP_EVERY: Duration = Duration::from_secs(60);
/// How long `cloudShareNode` waits for the pass it asked for. Past it the
/// answer says `Syncing`, and the pass still runs.
const PASS_WAIT: Duration = Duration::from_secs(30);
/// How long stopping a share waits for the link to take its scope down.
const RETIRE_WAIT: Duration = Duration::from_secs(20);
/// How long `deleteNode` lets the stopping of one share hold it up.
const STOP_BEFORE_DELETE_WAIT: Duration = Duration::from_secs(20);

/// The envelope context of a share key: what the key is for.
fn share_context(store_id: StoreId, root: NodeId) -> String {
    format!("share:{store_id}/{root}")
}

// ── Markers ──────────────────────────────────────────────────────────────

fn marker_of(tree: &Tree, id: NodeId) -> Option<ShareMarker> {
    let info = tree.get_node_info(id).ok()?;
    serde_json::from_value(info.custom.get(pimble_core::custom_keys::SHARE)?.clone()).ok()
}

/// Every live node that carries a marker, in id order.
pub(crate) fn markers_in(tree: &Tree) -> Vec<(NodeId, ShareMarker)> {
    let mut markers: Vec<(NodeId, ShareMarker)> = tree.list_node_ids().into_iter().filter_map(|id| Some((id, marker_of(tree, id)?))).collect();
    markers.sort_by_key(|(id, _)| id.to_string());
    markers
}

/// Whether this device holds `store_id` in a way that lets it keep shares
/// up at all: the whole store, writable. (Whether the account is an owner
/// is the accounts service's to say; see [`Upkeep::connected`].)
fn holds_whole_store(manager: &StoreManager, store_id: StoreId) -> bool {
    manager.scope_roots(store_id).is_empty() && manager.store_access(store_id).allows_write()
}

/// Whether any node of the store carries a share's marker: what
/// `cloudStopRelaying` refuses on (its shares are stopped first).
pub(crate) fn has_shares(manager: &StoreManager, store_id: StoreId) -> bool {
    manager.tree(store_id).is_ok_and(|tree| !markers_in(tree).is_empty())
}

/// Whether the upkeep of every share of the store has settled on this
/// device: every document under each is wrapped under its key on the twin,
/// and its scope is published. True for a store with no shares. What a store
/// shared from this computer waits for before its members are let in
/// (`crate::relay_face::RelayHost::ready`).
pub(crate) async fn settled(handler: &RpcHandler, store_id: StoreId) -> bool {
    let roots: Vec<NodeId> = {
        let manager = handler.store_manager_handle();
        let manager = manager.read().await;
        match manager.tree(store_id) {
            Ok(tree) => markers_in(tree).into_iter().map(|(root, _)| root).collect(),
            Err(_) => return false,
        }
    };
    handler.shares().all_settled(store_id, &roots)
}

/// The share roots in `node_id`'s subtree (itself included), for
/// `deleteNode`. Empty on a device that could not stop a share anyway, and
/// for the store's root, whose deletion is refused: no share is stopped for
/// a deletion that will not happen.
pub(crate) fn shared_roots_under(manager: &StoreManager, store_id: StoreId, node_id: NodeId) -> Vec<NodeId> {
    if !holds_whole_store(manager, store_id) {
        return Vec::new();
    }
    let Ok(tree) = manager.tree(store_id) else { return Vec::new() };
    if tree.root() == node_id {
        return Vec::new();
    }
    tree.subtree_ids(node_id).unwrap_or_default().into_iter().filter(|id| marker_of(tree, *id).is_some()).collect()
}

/// Whether a marker's accounts service is the one the account is signed in
/// to. A share made under another service is not this account's to keep up.
fn same_service(marker: &ShareMarker, account: &SignedInAccount) -> bool {
    marker.url.trim_end_matches('/') == account.url.trim_end_matches('/')
}
