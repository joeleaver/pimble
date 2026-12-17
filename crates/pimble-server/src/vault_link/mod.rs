//! Vault link: keeps a local `Plain` store's node documents mirrored,
//! encrypted, to its hosted `Vault` twin under the same store id
//! (docs/CRYPTO_CONTRACT.md "Desktop (E, after B): sign-in and the
//! encrypting link"). Started by `RpcHandler::ensure_vault_link_started`
//! (`cloudHostStore`, `cloudAddHostedStore`, and `openStore` restarting one
//! from `sync.json`'s `mode: "vault"`), replacing [`crate::sync_link::SyncLink`]
//! for a vault-linked store.
//!
//! Unlike a plain sync link — two independent CRDT peers reconciling by yrs
//! state vector — a vault link has only one real peer: the local `Plain`
//! store. The hosted twin is an opaque, append-only, encrypted log per
//! document that this link authors together with every other device on the
//! account. A vault document is a node document (`VaultDocId::Node`,
//! docs/NODE_DOCUMENT_CONTRACT.md section 4): text, place in the tree and
//! metadata in one, so the link knows nothing about content or structure.
//! The `tree` document of the layout before is never written; one a hosted
//! twin still lists is skipped on pull, its content superseded by the
//! migrated node documents.
//!
//! - **At start** (and after every reconnect): `vaultListDocs`, then for
//!   every node document the remote already has, `vaultFetch` from the
//!   remembered `last_seq` for that document (`sync-state.json`, written only
//!   once the documents it covers are on the disk), decrypt every
//!   snapshot/update with [`pimble_crypto::Blob::decrypt`] (the key looked
//!   up in the keystore by the blob's own key id — logged and skipped, not
//!   fatal, on an unknown one) and apply it locally through the handler's
//!   own `apply_node_update_from` with `client_id = "vault-link:<uuid>"`,
//!   repairing the tree once every document is pulled (a repair between two
//!   documents would judge a half-arrived tree). Then, for every document
//!   this store holds, the link pushes whatever the remote lacks: the whole
//!   document when the remote has never seen it (head `0`) — this is what
//!   makes `cloudHostStore` upload a store's pre-existing content, since
//!   nothing about creating the hosted twin itself produces local-change
//!   notifications for what already existed before the link started — and
//!   otherwise the diff since the state the remote is known to hold (see
//!   `Progress`).
//! - **Live**: subscribes to the hosted store's `storeChanged` and applies
//!   every `VaultAppended` blob the same way, recognizing (and dropping) its
//!   own appends echoed back through that same subscription by their
//!   `client_id` (`pimble_rpc::vault::should_apply`) and, as a second guard,
//!   by the `(doc_id, seq)` pairs it remembers handing back from `vaultAppend`.
//!   The subscription is read by a task of its own from before the reconcile
//!   until the connection ends ([`Inbox`]), so it never fills up behind a
//!   link that is busy; what the link says itself is dropped there.
//! - **Outbound**: subscribes to this server's local-change broadcast; every
//!   notification about a document carries that document's update bytes,
//!   which are encrypted and appended as they are, structure and content
//!   alike; one with no bytes (an older server's) pushes that document's
//!   current whole state instead. What changes while the link is busy with
//!   something long (a reconcile, a comparing of reports, share upkeep) is
//!   heard as it happens and each document sent once after it
//!   ([`LocalChanges`]).
//! - **Snapshots**: whenever an append leaves a document's log
//!   `pimble_rpc::vault::SNAPSHOT_EVERY` entries past its last snapshot, or
//!   (by the sizes the append's answer gives) past twice its snapshot's size
//!   and at least 1 MiB, and this device has read through it
//!   (`pimble_rpc::vault::snapshot_due_by`), the link uploads that document's
//!   current full state as a `vaultSnapshot` covering everything up to that
//!   sequence, so a fresh peer's first `vaultFetch` never replays the whole
//!   history and no log grows to its limit.
//! - **Parts** (docs/SYNC_LIMITS_CONTRACT.md): a snapshot or an append larger
//!   than `pimble_rpc::vault::PART_BYTES` goes as parts when the remote takes
//!   them (`VaultListDocsResponse::parts`), and a group that arrives in parts
//!   is applied once every part is here (`pimble_rpc::vault::PartBuffer`).
//! - **State reports** (docs/CONVERGENCE_CONTRACT.md, wave 1): the twin
//!   cannot say what it holds, so the devices say what they hold. After the
//!   reconcile, and 5 s after the last change to a document
//!   (`pimble_rpc::vault::REPORT_DEBOUNCE_MS`), the link seals the
//!   document's state vector and delete digest under its key and stores it
//!   in this device's slot (`vaultReport`; the device id is kept in the
//!   store's `sync-state.json`, outside the store's folder, `crate::devices`). At
//!   connect it reads every device's reports of the documents it holds
//!   (`vaultReports`), and live it hears each new one (`VaultReported`):
//!   where this device holds something a report lacks, it appends the diff
//!   from that report (`pimble_rpc::vault::Comparing`). This is what heals a
//!   wrong `pushed_sv` (2026-11-19: twelve structs that never left one
//!   device). A remote from before reports answers method-not-found, and the
//!   link carries on without them.
//! - **What waits** ([`Waiting`]): a document the link holds back, for any
//!   reason (an update the remote would not take, a blob no key opens, parts
//!   made by a newer Pimble), is listed with a sentence that says why, and
//!   every other document keeps syncing. `getStoreSync` and `listStores`
//!   carry the list; a change to it is announced as the link's state again.
//!
//! **Keys** (docs/NODE_DOCUMENT_CONTRACT.md section 5): the protocol is
//! `pimble_rpc::vault`'s, shared with the browser's vault client: a blob's
//! key is resolved by its header's key id (the document's data key, kept in
//! memory for the life of the link and never written down; its wraps opened
//! with a scope key the keystore holds; a scope key held directly, for a
//! blob from before data keys), and a document the remote has never seen
//! gets a data key from the device that creates it, wrapped under every
//! scope key this device holds that covers the node. A blob goes out under
//! the document's data key when it has one and under the link's scope key
//! when it does not (a document from before data keys, until its owner
//! gives it one). What is particular to the link (which documents the
//! remote holds, which were pulled in this connection) is [`Keyring`]'s,
//! and how a blob is sealed is `seal_plan`'s.
//!
//! **A share's recipient** links a partial replica: the hosted server lists
//! and sends it exactly its scope, so the pull needs to know nothing about
//! scopes; a document entering the scope later is fetched whole the first
//! time anything is heard of it, and asked for again while a held list
//! names a child that is not here (`pull_pending`). Held as a reader
//! (`sync.json`'s `access: read`), the link pulls and never pushes. A push
//! the server refuses for one document (it left the scope, or it is under
//! a root this account only reads) leaves that document marked and the link
//! up. How the account holds the store is read again from the accounts
//! service at every connect (`refresh_grant`), and asked about every two
//! minutes while connected (`crate::grant::grant_shape`): a role the owner changed,
//! another share of the store or a removal ends the connection, and the
//! next one is made with a token minted from the grant as it is now. A
//! scope root the account's rows no longer name (a removal, a share its
//! owner stopped) is recorded as ended in the manifest and announced once
//! (`crate::grant::record_ended_roots`, `StoreChangeKind::SharesEnded`): it stays on this
//! device, read only, until the replica is removed, and the app stops
//! showing it. The scope roots themselves are never shrunk.
//!
//! **Share upkeep** (docs/NODE_DOCUMENT_CONTRACT.md section 5, the owner's
//! half; `crate::share`): on an owner's device the link's task also runs
//! the hosted-server half of keeping the store's shares up, the scope sets
//! and the wraps of data keys, at every connect and a moment after the
//! tree changes. It rides this connection, this keyring and this task on
//! purpose: giving a document from before data keys its data key has to be
//! serialized with this device's own appends to that document, and the
//! keyring already knows every document's wraps from the pull
//! ([`LinkSession`] is the narrow view of the link it works through). The
//! accounts-service half, the key sweep, is a task of its own beside the
//! link's (`crate::share::run_sweeper`), so a slow accounts service never
//! holds up an edit on its way out. None of it is in the path of anyone
//! else's edit.
//!
//! **Connecting**: `sync.json` never holds a credential (matching
//! `crate::sync_link`'s decision 4) — a vault link instead asks
//! `RpcHandler::keystore` for the currently signed-in account fresh on
//! every connect attempt, mints a JWT via `POST {cloud url}/api/v1/token`,
//! and connects to the store's hosted RPC url with that as `Bearer`. With no
//! account signed in, or its session expired, the link is `Offline` and
//! tries nothing until someone signs in. A mint the accounts service fails
//! (unreachable, a server error) is `Offline` retried with a longer backoff
//! and said once (`crate::link_retry`); any other failure is `Offline`
//! retried with the ordinary backoff.
//!
//! **The relay tier** (docs/RELAY_CONTRACT.md) is this same link with
//! another remote ([`LinkEndpoint`]). A store shared from this computer
//! (`sync.json`'s `mode: "relay"`) links to this process's own relay face
//! (`crate::relay_face`), which the link has started, with the store's twin
//! open on it, before every connect; once it has reconciled and the shares'
//! upkeep has settled it tells the relay host the twin is whole, and the
//! tunnel announces the store. A member's replica of such a store connects
//! where the accounts service's `/token` says the store is reached (its
//! entry in `stores`, with that entry's own `token` when it carries one),
//! which is Pimble Cloud's relay; an owner who is not there answers close
//! code 4404, `owner offline`, which is `Offline` with the usual backoff
//! and nothing to report. A twin is derived and disposable: one that was
//! deleted is built again by its owner's link, with logs that start again
//! from 1, and its new `epoch` (`vaultListDocs`) is how every link that
//! read the old logs knows to forget its cursors and what it believed the
//! remote held (`Progress::forget_remote_logs`).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::{DateTime, Utc};
use pimble_client::PimbleClient;
use pimble_core::{AuthMethod, NodeId, StoreAccess, StoreId, SyncState};
use pimble_crypto::SymmetricKey;
use pimble_core::WaitingDoc;
use pimble_rpc::vault::{self as protocol, DocKeys, LogSizes, NewDocument, PartBuffer, SealKey, Unit, Unopened};
use pimble_rpc::{StoreChangeKind, StoreChangedNotification, VaultAppendRequest, VaultCursor, VaultDocId, VaultDocKeys, VaultSnapshotRequest};
use tokio::sync::{broadcast, mpsc, watch, Notify};
use pimble_host::{Instant, Runtime, Task};
use tracing::{debug, info, warn};
use url::Url;
use uuid::Uuid;

use pimble_store::sync_state;

use crate::handler::{LocalChange, Placement, Repair, RpcHandler, Writer};
use crate::share::{ShareCommand, Upkeep};

/// How long a store shared from this computer waits, once its link has
/// reconciled, for the shares' upkeep to settle before the tunnel announces
/// it anyway (see [`crate::relay_face::RelayHost::ready`]). Upkeep that
/// cannot settle (a share key this device was never handed) must not keep
/// every other share of the store from its members.
const ANNOUNCE_WAIT: Duration = Duration::from_secs(20);
const ANNOUNCE_CHECK_EVERY: Duration = Duration::from_millis(250);
/// `ProgressFile::cursor_version` once a replica's cursors are gap-aware. A
/// record below it (or none) was written when `last_seq` meant "the
/// highest number seen", which may sit beyond an entry that never arrived; one
/// full refetch of every document settles it.
const CURSOR_VERSION: u32 = 1;
/// To a remote that takes nothing in parts (an older server), a reconnect's
/// catch-up push is one blob per document, kept under that server's blob
/// limit (256 MiB since 0.26.1): one refused blob must not take the link
/// down, and the document waits with a sentence. A remote that takes parts
/// has no such limit.
/// While the sign-in is expired, how often a link looks for a new one.
const SIGN_IN_CHECK: Duration = Duration::from_secs(5);
const MAX_CATCH_UP_BLOB: usize = 200 * 1024 * 1024;
/// JSON-RPC code of "upload a snapshot before appending more"
/// (`pimble_rpc::RpcError::SnapshotRequired`).
const SNAPSHOT_REQUIRED: i32 = -32006;
/// How often the live loop writes the link's state (`sync-state.json`) when
/// it has changed.
const PROGRESS_SAVE_EVERY: Duration = Duration::from_secs(5);
/// How soon after a cursor moves it is written (with its documents put on the
/// disk first): past the content flush's debounce, so usually there is
/// nothing left to write but the cursor.
const CURSOR_SAVE_AFTER: Duration = Duration::from_secs(1);
/// How long a share's recipient waits before asking the remote again for a
/// document a held list names and the scope did not hold yet, doubling up
/// to [`MAX_AWAITED_POLL`] while nothing new arrives.
const AWAITED_POLL: Duration = Duration::from_secs(5);
/// How long a document's difference from what the other devices hold must
/// last, with this link connected, before it is out of step
/// (docs/CONVERGENCE_CONTRACT.md section 4), unless
/// `ServerConfig::out_of_step_after` says otherwise.
pub(crate) const OUT_OF_STEP_AFTER: Duration = Duration::from_secs(protocol::OUT_OF_STEP_AFTER_SECS);

const MAX_AWAITED_POLL: Duration = Duration::from_secs(60);

/// A running vault link for one store, mirroring [`crate::sync_link::SyncLinkHandle`]'s API.
pub struct VaultLinkHandle {
    state_rx: watch::Receiver<SyncState>,
    last_sync: Arc<Mutex<Option<DateTime<Utc>>>>,
    /// Whether the link is down because the relay says the store's owner is
    /// not there (see `run_loop`).
    owner_offline: Arc<std::sync::atomic::AtomicBool>,
    join: Task,
    /// The store's key sweep (`crate::share::run_sweeper`), which lives and
    /// dies with the link.
    sweep: Task,
    sweep_kick: Arc<Notify>,
    /// What a `cloudShare*` RPC asks of the share upkeep in the link's task.
    share_tx: mpsc::UnboundedSender<ShareCommand>,
    /// The documents the link is holding back, and why.
    waiting: Waiting,
}

impl VaultLinkHandle {
    /// The documents the link is holding back, each with its reason
    /// (`GetStoreSyncResponse::waiting`).
    pub fn waiting(&self) -> Vec<WaitingDoc> {
        self.waiting.list()
    }

    /// The documents out of step on this device, each with since when and
    /// why (`GetStoreSyncResponse::out_of_step`). What this device could not
    /// send says the step that fits what stopped it, as the link knows it
    /// now (Joe, 2026-11-20): `session_expired` is the keystore's word.
    pub fn out_of_step(&self, session_expired: bool) -> Vec<pimble_core::OutOfStep> {
        let step = if session_expired {
            Some(protocol::STEP_SIGN_IN)
        } else if matches!(self.state(), SyncState::Offline) {
            Some(protocol::STEP_ONLINE)
        } else {
            None
        };
        self.waiting.out_of_step_list(step)
    }

    pub fn state(&self) -> SyncState {
        self.state_rx.borrow().clone()
    }

    /// True while the link is `Offline` and the reason is known to be that
    /// the store's owner's computer is off (`GetStoreSyncResponse::owner_offline`).
    pub fn owner_offline(&self) -> bool {
        self.owner_offline.load(std::sync::atomic::Ordering::Relaxed) && matches!(self.state(), SyncState::Offline)
    }

    pub fn last_sync(&self) -> Option<DateTime<Utc>> {
        *self.last_sync.lock().unwrap()
    }

    /// Stop the link's background tasks. Safe to call more than once.
    pub fn stop(&self) {
        self.join.abort();
        self.sweep.abort();
    }

    /// Hand the link's share upkeep a command. `false` when the link's task
    /// has ended.
    pub(crate) fn share_command(&self, command: ShareCommand) -> bool {
        self.share_tx.send(command).is_ok()
    }

    /// Run the key sweep now rather than at its next tick.
    pub(crate) fn kick_sweep(&self) {
        self.sweep_kick.notify_one();
    }
}

/// Where a vault link's remote is.
#[derive(Debug, Clone)]
pub enum LinkEndpoint {
    /// A twin held elsewhere: the hosted server at this URL (`sync.json`'s
    /// `remote.url`), or, when the accounts service's `/token` names an
    /// endpoint of the store's own, that one (a store served from its
    /// owner's computer through Pimble Cloud's relay).
    Remote(Url),
    /// This process's own relay face: the store is shared from this
    /// computer (docs/RELAY_CONTRACT.md). No URL, because the face's port
    /// is new every run; the link asks for it at every connect.
    RelayFace,
}

impl std::fmt::Display for LinkEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LinkEndpoint::Remote(url) => write!(f, "{url}"),
            LinkEndpoint::RelayFace => f.write_str("this computer's relay face"),
        }
    }
}

/// Namespace for [`VaultLink::start`].
pub struct VaultLink;

impl VaultLink {
    /// Start a vault link for `store_id`, whose twin is at `endpoint` (the
    /// hosted server's RPC endpoint from `mint_token`, saved in
    /// `sync.json`'s `remote.url`; or this process's relay face) and whose
    /// blobs this link encrypts with `key_id` (the key `cloudHostStore`/
    /// `cloudAddHostedStore`/`cloudRelayStore` recorded in `sync.json` as
    /// `vault_key_id`, looked up in the keystore fresh each connect — never
    /// cached here, so a key added to the keystore after this link started
    /// is picked up on the next reconnect).
    pub fn start(handler: RpcHandler, store_id: StoreId, endpoint: LinkEndpoint, key_id: Uuid, last_sync: Option<DateTime<Utc>>) -> VaultLinkHandle {
        let link_id = format!("vault-link:{}", Uuid::new_v4());
        let (state_tx, state_rx) = watch::channel(SyncState::Syncing);
        let last_sync = Arc::new(Mutex::new(last_sync));

        let owner_offline = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let state = LinkState { store_id, state_tx, last_sync: Arc::clone(&last_sync), owner_offline: Arc::clone(&owner_offline) };
        let sweep_kick = Arc::new(Notify::new());
        let (share_tx, share_rx) = mpsc::unbounded_channel();
        let runtime = handler.runtime().clone();
        let sweep = runtime.spawn(crate::share::run_sweeper(handler.clone(), store_id, Arc::clone(&sweep_kick)));
        let shares = ShareSide { commands: share_rx, upkeep: Upkeep::new(runtime.clone()), sweep_kick: Arc::clone(&sweep_kick) };
        let waiting = Waiting::default();
        let join = runtime.spawn(run_loop(handler, endpoint, key_id, link_id, state, shares, waiting.clone()));

        VaultLinkHandle { state_rx, last_sync, owner_offline, join, sweep, sweep_kick, share_tx, waiting }
    }
}

/// What the link's task holds for the store's shares (see the module doc,
/// "Share upkeep"): the upkeep's state, which outlives a connection, the
/// commands the `cloudShare*` RPCs send it, and the key sweep's bell.
struct ShareSide {
    commands: mpsc::UnboundedReceiver<ShareCommand>,
    upkeep: Upkeep,
    sweep_kick: Arc<Notify>,
}

impl ShareSide {
    /// The next command. A closed channel (the handle is gone, and this
    /// task about to be) never resolves, so the select it sits in does not spin.
    async fn next_command(&mut self) -> ShareCommand {
        match self.commands.recv().await {
            Some(command) => command,
            None => std::future::pending().await,
        }
    }
}

struct LinkState {
    store_id: StoreId,
    state_tx: watch::Sender<SyncState>,
    last_sync: Arc<Mutex<Option<DateTime<Utc>>>>,
    owner_offline: Arc<std::sync::atomic::AtomicBool>,
}

async fn set_state(handler: &RpcHandler, link: &LinkState, state: SyncState) {
    let previous = link.state_tx.borrow().clone();
    let transitioned = !previous.same_kind(&state);

    if let SyncState::Synced { last_sync } = &state {
        *link.last_sync.lock().unwrap() = Some(*last_sync);
    }
    let _ = link.state_tx.send(state.clone());

    if !transitioned {
        return;
    }
    info!("Vault link for store {} -> {:?}", link.store_id, state);
    handler.notify_sync_state_changed(link.store_id, state).await;
}

/// How long a link stopped by the format gate waits between notes of what
/// changed here: it waits for nothing but being stopped.
const UPDATE_REQUIRED_NOTE_EVERY: Duration = Duration::from_secs(3600);

async fn run_loop(handler: RpcHandler, endpoint: LinkEndpoint, key_id: Uuid, link_id: String, link: LinkState, mut shares: ShareSide, waiting: Waiting) {
    let store_id = link.store_id;
    // Subscribed once, for the life of the task: a change made while the link
    // is down still arrives here, which is how the link knows what to push
    // once it is back (see `Progress`).
    let mut local = LocalChanges::new(handler.subscribe_local_changes().await);
    let mut progress = Progress::load(&handler, store_id).await;
    progress.waiting = waiting;
    let mut backoff = crate::link_retry::Backoff::new(handler.link_retry());
    // A store served from its owner's computer is there while that computer
    // is, and for the rest of the time the relay answers `owner offline`:
    // this link being offline, the ordinary way, for hours or days. While
    // that is what the last attempt met, the next one asks the relay first
    // and stays `Offline`, quietly, until the owner is back (see `connect`).
    let mut owner_offline = false;
    loop {
        let mut reached_synced = false;
        let mut reached: Option<Reached> = None;
        let result =
            connect_and_sync(&handler, &endpoint, key_id, &link_id, &link, &mut local, &mut progress, &mut reached_synced, &mut reached, owner_offline, &mut shares).await;
        local.leave_to_reconcile(&mut progress).await;
        if reached_synced && backoff.connected() {
            info!("Vault link for store {}: Pimble Cloud answers again, and the link is back", store_id);
        }
        // `Ok` is a connection given up on purpose (the grant changed):
        // the next one is made at once.
        owner_offline = false;
        if let Some(by) = result.as_ref().err().and_then(crate::format_link::update_required_in) {
            // Retrying would be refused again until somebody updates: the
            // link stays stopped, its state saying whose Pimble, until it is
            // started again (`crate::format_link`). What changes here
            // meanwhile is recorded for the next link's reconcile.
            warn!("Vault link for store {} to {} stopped: {}", store_id, endpoint, by.sentence());
            set_state(&handler, &link, SyncState::UpdateRequired { by }).await;
            shares.upkeep.link_down(&handler, store_id).await;
            progress.parts.clear();
            flush_waiting(&handler, &link, &progress).await;
            loop {
                note_local_changes_for(&mut local, &mut progress, store_id, &link_id, UPDATE_REQUIRED_NOTE_EVERY).await;
            }
        }
        if let Err(e) = result {
            // Why, before saying so: whoever hears `Offline` asks at once
            // how the store is held (`getStoreSync`), and the answer has to
            // carry the reason already. A link that stays `Offline` while
            // the reason changes (the owner's computer came back and this
            // one lost its network, or the other way round) says `Offline`
            // again, which is what makes the app ask again.
            owner_offline = e.is::<OwnerOffline>()
                || match &reached {
                    Some(reached) if reached.via_relay => crate::relay_probe::owner_is_offline(handler.http(), &reached.url, &reached.token).await,
                    _ => false,
                };
            let reason_changed = link.owner_offline.swap(owner_offline, std::sync::atomic::Ordering::Relaxed) != owner_offline;
            let was_offline = matches!(*link.state_tx.borrow(), SyncState::Offline);
            set_state(&handler, &link, SyncState::Offline).await;
            if was_offline && reason_changed {
                handler.notify_sync_state_changed(store_id, SyncState::Offline).await;
            }
            shares.upkeep.link_down(&handler, store_id).await;
            progress.parts.clear();
            flush_waiting(&handler, &link, &progress).await;
            if crate::grant::waits_for_sign_in(&e) {
                // An expired session is said once, by `crate::grant::mint`;
                // no account at all is this link's to say. Until someone
                // signs in, the link only gathers what changes here,
                // checking every few seconds whether a sign-in came.
                if e.is::<crate::grant::NotSignedIn>() {
                    info!("Vault link for store {} waits for a Pimble Cloud sign-in: {}", store_id, e);
                }
                while !crate::grant::may_mint(&handler).await {
                    note_local_changes_for(&mut local, &mut progress, store_id, &link_id, SIGN_IN_CHECK).await;
                }
                backoff = crate::link_retry::Backoff::new(handler.link_retry());
                continue;
            }
            let next = backoff.failed(&e);
            if owner_offline {
                debug!("Vault link for store {}: its owner's computer is offline ({}); trying again later", store_id, e);
            } else if e.is::<crate::grant::CloudUnavailable>() {
                if next.news {
                    warn!("Vault link for store {} to {} dropped: {}; trying again less often until Pimble Cloud answers", store_id, endpoint, e);
                } else {
                    debug!("Vault link for store {} to {}: Pimble Cloud still fails ({}); next try in {:?}", store_id, endpoint, e, next.wait);
                }
            } else {
                warn!("Vault link for store {} to {} dropped: {}", store_id, endpoint, e);
            }
            note_local_changes_for(&mut local, &mut progress, store_id, &link_id, next.wait).await;
        }
    }
}

mod waiting;
mod connection;
mod progress;
mod convergence;
mod keyring;
mod reconcile;
mod inbound;
mod inbox;
mod local_changes;
mod outbound;
mod reports;
mod out_of_step;
mod share_session;
mod echo;

use waiting::*;
use connection::*;
use progress::*;
use convergence::*;
use keyring::*;
use reconcile::*;
use inbound::*;
use inbox::*;
use local_changes::*;
use outbound::*;
use reports::*;
use out_of_step::*;
use share_session::*;
use echo::*;

// What the rest of the crate names as `crate::vault_link::...`.
pub(crate) use connection::fetch_scope_keys;
pub(crate) use progress::forget_progress;
pub(crate) use reconcile::is_refusal;
pub(crate) use share_session::{LinkSession, Rekeyed, RemoteKeys};
