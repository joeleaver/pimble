//! Store types - containers for trees of nodes

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

use crate::NodeId;

mod computers;
mod index_state;
mod manifest;
mod out_of_step;
mod sync_state;
mod unsaved;

pub use computers::{version_older, OtherComputer};
pub use index_state::IndexState;
pub use manifest::{Readable, StoreManifest};
pub use out_of_step::{waiting_phrase, OutOfStep, OutOfStepKind, WaitingDoc};
pub use sync_state::{ConflictInfo, SyncState, UpdateBy};
pub use unsaved::UnsavedStore;

/// Unique identifier for a store
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct StoreId(pub Uuid);

impl StoreId {
    /// Create a new random StoreId
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    /// Create a StoreId from an existing UUID
    pub fn from_uuid(uuid: Uuid) -> Self {
        Self(uuid)
    }

    /// Parse a StoreId from a string
    pub fn parse(s: &str) -> Result<Self, uuid::Error> {
        Ok(Self(Uuid::parse_str(s)?))
    }

    /// Get the underlying UUID
    pub fn as_uuid(&self) -> &Uuid {
        &self.0
    }
}

impl Default for StoreId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for StoreId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A Store represents an entry point to a tree of nodes
///
/// Stores can be:
/// - Local: Stored on the local filesystem
/// - Remote: Accessed via a remote server
/// - Mounted: A subtree of another store
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Store {
    /// Unique identifier for this store
    pub id: StoreId,

    /// Display name for the store
    pub name: String,

    /// Where the store data lives
    pub location: StoreLocation,

    /// The root node of this store's tree
    pub root_node_id: NodeId,

    /// Current synchronization state
    pub sync_state: SyncState,

    /// Whether this is a replica the server created for a remote store
    /// (`addRemoteStore`), living in the server's replicas directory. Only
    /// a replica can be removed with `removeReplica`. Filled in by the
    /// server on every `Store` it returns.
    #[serde(default)]
    pub is_replica: bool,

    /// `Plain` stores hold readable documents the server merges and indexes;
    /// `Vault` stores hold only encrypted blobs (docs/CRYPTO_CONTRACT.md) and
    /// answer nothing but the vault RPCs. Missing in older serializations:
    /// plain.
    #[serde(default)]
    pub kind: StoreKind,

    /// What this store is currently *linked* to, distinct from `kind` (this
    /// store's own kind, always `Plain` for a desktop store even when it is
    /// vault-linked — docs/CRYPTO_CONTRACT.md: "the local store itself stays
    /// plain on disk"). `Plain` means unlinked or linked by an ordinary
    /// replica sync link to a `Plain` twin; `Vault` means linked by an
    /// encrypting vault link to a `Vault` twin (`cloudHostStore`/
    /// `cloudAddHostedStore`). This is what a UI checks to show "encrypted"
    /// on the sync badge instead of the ordinary sync icon. Missing in
    /// older serializations: plain (unlinked).
    #[serde(default)]
    pub sync_mode: StoreKind,

    /// What this device may change in the store (docs/NODE_DOCUMENT_CONTRACT.md
    /// section 5): `Full` for one's own stores and for an editor's scope, `Read`
    /// for a reader. Missing in older serializations: full.
    #[serde(default)]
    pub access: StoreAccess,

    /// An owner's email when this store reached this device as someone else's
    /// share. `None` for one's own stores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_by: Option<String>,

    /// The roots this device holds of the store: `[root_node_id]` for a whole
    /// store, the scope roots for a partial replica (a share's recipient). Empty
    /// in older serializations: read it as `[root_node_id]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roots: Vec<NodeId>,

    /// The roots among [`Store::roots`] this device may only read while it
    /// edits others (a role per shared root), plus roots the account no
    /// longer holds at all: `sync.json`'s `read_only_roots`. Empty when
    /// `access` answers for the whole store. What a node under one of them
    /// may be used for is on the node itself ([`crate::Node::access`]); this
    /// is here so a client can tell when that judgement has changed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_only_roots: Vec<NodeId>,

    /// The roots among [`Store::held_roots`] the account no longer holds: it
    /// was removed from that share, or the share was stopped
    /// (`StoreManifest::ended_roots`); for a whole replica, its own root once
    /// the account holds the store no more. They are still on this device,
    /// read only, until the replica is removed; they are not shown
    /// ([`Store::shown_roots`]). Missing in older serializations: none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ended_roots: Vec<NodeId>,

    /// The roots among [`Store::held_roots`] this device does not hold yet:
    /// a replica's, while its first pull (or the pull of a share added
    /// since) has not brought them. Nothing can be asked of one, so it is
    /// not shown ([`Store::shown_roots`]) until it arrives, which the server
    /// announces as the link's state again (`SyncStateChanged`). A whole
    /// encrypted replica's `root_node_id` is a placeholder meanwhile, and
    /// changes when the real root arrives. Missing in older serializations:
    /// every root is held.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub awaited_roots: Vec<NodeId>,

    /// Whether the store is reached through Pimble Cloud's relay, and from
    /// which end (docs/RELAY_CONTRACT.md). Beside `sync_mode`, which stays
    /// `Vault` for a relayed store (its link is a vault link, and a client
    /// from before the relay reads it as the encrypted link it is). Missing
    /// in older serializations: not relayed.
    #[serde(default, skip_serializing_if = "RelaySide::is_none")]
    pub relay: RelaySide,

    /// The documents of this store its link is holding back, each with the
    /// sentence that says why (docs/SYNC_LIMITS_CONTRACT.md, "Saying what
    /// waits"): an update the remote would not take, a blob no key held
    /// here opens, parts made by a newer Pimble. Every other document keeps
    /// syncing. Missing in older serializations: nothing waits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting: Vec<WaitingDoc>,

    /// The documents of this store that are out of step on this device
    /// (docs/CONVERGENCE_CONTRACT.md section 4): what this device holds and
    /// what the other devices say they hold have differed, and not closed,
    /// for five minutes of connection. Shown on the note, never on the store
    /// row. Missing in older serializations: none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub out_of_step: Vec<OutOfStep>,

    /// The other computers that open this store's folder through a sync tool
    /// (docs/STORE_FOLDERS_CONTRACT.md rule 5), from the folder's
    /// `computers/` files, most recently seen first. Missing in older
    /// serializations: none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_open_on: Vec<OtherComputer>,

    /// How this store's search index is doing on this device
    /// (docs/STARTUP_CONTRACT.md): a store answers its open before its index
    /// is ready, and its row says "indexing" until it is. Missing in older
    /// serializations (and for a store with no index here): ready.
    #[serde(default, skip_serializing_if = "IndexState::is_ready")]
    pub index: IndexState,
}


impl Store {
    /// The roots to show. A whole store (no root listed) shows its own root.
    /// A partial replica shows the roots it lists, less the ones that have
    /// ended ([`Store::ended_roots`]); when every one has ended that is no
    /// root at all, never the fallback to `root_node_id`, which is a whole
    /// store's alone (a partial replica's `root_node_id` is its first scope
    /// root: the very folder that is no longer shared).
    ///
    /// A whole replica whose account holds the store no more (removed from
    /// it, or another account signed in on this device) has its own root
    /// ended, and so shows nothing either: it is what a share's replica is
    /// once every share ended (Joe, 2026-09-21), the same row and the same
    /// "Remove Replica...".
    ///
    /// A root still on its way ([`Store::awaited_roots`]) is not shown
    /// either: there is no node to show, or to ask for, until it arrives.
    pub fn shown_roots(&self) -> Vec<NodeId> {
        self.held_roots().into_iter().filter(|root| !self.ended_roots.contains(root) && !self.awaited_roots.contains(root)).collect()
    }

    /// Whether a root this store would show has not arrived on this device
    /// yet ([`Store::awaited_roots`]).
    pub fn awaits_roots(&self) -> bool {
        self.awaited_roots.iter().any(|root| !self.ended_roots.contains(root))
    }

    /// The roots this store can show: the ones a partial replica lists, or
    /// a whole store's own root. What [`Store::ended_roots`] is a subset of.
    pub fn held_roots(&self) -> Vec<NodeId> {
        if self.roots.is_empty() {
            vec![self.root_node_id]
        } else {
            self.roots.clone()
        }
    }

    /// Whether this is a replica the account holds nothing of any more: a
    /// share's replica whose every share has ended, or a whole replica whose
    /// root has. It shows no root at all.
    pub fn every_share_ended(&self) -> bool {
        !self.ended_roots.is_empty() && self.held_roots().iter().all(|root| self.ended_roots.contains(root))
    }

    /// Create a new local store
    pub fn new_local(name: impl Into<String>, path: PathBuf) -> Self {
        Self {
            id: StoreId::new(),
            name: name.into(),
            location: StoreLocation::Local { path },
            root_node_id: NodeId::new(),
            sync_state: SyncState::Offline,
            is_replica: false,
            kind: StoreKind::Plain,
            sync_mode: StoreKind::Plain,
            access: StoreAccess::Full,
            shared_by: None,
            roots: Vec::new(),
            read_only_roots: Vec::new(),
            ended_roots: Vec::new(),
            awaited_roots: Vec::new(),
            relay: RelaySide::None,
            waiting: Vec::new(),
            out_of_step: Vec::new(),
            also_open_on: Vec::new(),
            index: IndexState::Ready,
        }
    }

    /// Create a new remote store
    pub fn new_remote(name: impl Into<String>, url: Url, auth: AuthMethod) -> Self {
        Self {
            id: StoreId::new(),
            name: name.into(),
            location: StoreLocation::Remote { url, auth },
            root_node_id: NodeId::new(),
            sync_state: SyncState::Offline,
            is_replica: false,
            kind: StoreKind::Plain,
            sync_mode: StoreKind::Plain,
            access: StoreAccess::Full,
            shared_by: None,
            roots: Vec::new(),
            read_only_roots: Vec::new(),
            ended_roots: Vec::new(),
            awaited_roots: Vec::new(),
            relay: RelaySide::None,
            waiting: Vec::new(),
            out_of_step: Vec::new(),
            also_open_on: Vec::new(),
            index: IndexState::Ready,
        }
    }

    /// Check if this is a local store
    pub fn is_local(&self) -> bool {
        matches!(self.location, StoreLocation::Local { .. })
    }

    /// Check if this is a remote store
    pub fn is_remote(&self) -> bool {
        matches!(self.location, StoreLocation::Remote { .. })
    }

    /// Get the local path if this is a local store
    pub fn local_path(&self) -> Option<&PathBuf> {
        match &self.location {
            StoreLocation::Local { path } => Some(path),
            _ => None,
        }
    }
}

/// Where a store's data is located
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StoreLocation {
    /// Local filesystem directory
    Local {
        /// Path to the .pimble directory
        path: PathBuf,
    },

    /// Remote server
    Remote {
        /// Server URL
        url: Url,
        /// Authentication method
        auth: AuthMethod,
    },

    /// Mounted subtree of another store
    Mounted {
        /// The parent store
        store_id: StoreId,
        /// The node to use as root
        node_id: NodeId,
    },
}

/// How to reach another Pimble server: the URL of its RPC endpoint and how
/// to authenticate. Used by replica sync links (`docs/SYNC_CONTRACT.md`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteEndpoint {
    pub url: Url,
    pub auth: AuthMethod,
}

/// What a store holds on the server (docs/CRYPTO_CONTRACT.md "Data model").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum StoreKind {
    #[default]
    Plain,
    Vault,
}

/// Whether a store is reached through Pimble Cloud's relay, and which end of
/// it this device is (docs/RELAY_CONTRACT.md). A relayed store is not hosted:
/// its encrypted twin lives on its owner's own machine, and Pimble Cloud
/// pipes members' connections to it and keeps nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RelaySide {
    /// Not relayed: unlinked, linked to another Pimble server, or linked to
    /// a twin hosted on Pimble Cloud.
    #[default]
    None,
    /// Shared from this computer (`cloudRelayStore`): this server holds the
    /// twin and serves it through the relay. People reach it while this
    /// computer is on and online.
    Owner,
    /// Served from its owner's computer: this device's link reaches it
    /// through the relay, and is `Offline` whenever the owner's computer is.
    Member,
}

impl RelaySide {
    /// Whether this is `None`, the value an answer leaves out.
    pub fn is_none(&self) -> bool {
        matches!(self, RelaySide::None)
    }
}

/// What this device may change in a store (docs/NODE_DOCUMENT_CONTRACT.md
/// section 5): an editor edits everything in scope, a reader reads, a
/// commenter reads and writes discussions only (docs/DISCUSSIONS_CONTRACT.md
/// section 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StoreAccess {
    #[default]
    Full,
    Read,
    Comment,
}

impl StoreAccess {
    /// What a refused write answers with, everywhere (the server's `-32004`,
    /// the browser backend's own refusal, the app's notice): the sentence
    /// alone, written for the person, shown as it is.
    pub const READ_ONLY_REFUSAL: &'static str = "You can read this, not change it.";

    /// Whether `message` is the refusal (with or without a `Forbidden: ` in front).
    pub fn refusal_in(message: &str) -> Option<&'static str> {
        let sentence = message.strip_prefix("Forbidden: ").unwrap_or(message);
        [Self::READ_ONLY_REFUSAL, Self::COMMENT_ONLY_REFUSAL].into_iter().find(|r| *r == sentence)
    }

    /// What a commenter's refused write answers with.
    pub const COMMENT_ONLY_REFUSAL: &'static str = "You can comment here, not change it.";

    pub fn allows_write(self) -> bool {
        matches!(self, StoreAccess::Full)
    }

    /// The sentence a write refused under this access answers with: a
    /// commenter's, or a reader's.
    pub fn refusal(self) -> &'static str {
        match self {
            StoreAccess::Comment => Self::COMMENT_ONLY_REFUSAL,
            _ => Self::READ_ONLY_REFUSAL,
        }
    }

    /// Whether discussions may be started and written (a commenter's or an
    /// editor's).
    pub fn allows_comment(self) -> bool {
        matches!(self, StoreAccess::Full | StoreAccess::Comment)
    }

    /// Whether this is `Full`, the value an answer leaves out
    /// (`Node::access`'s `skip_serializing_if`).
    pub fn is_full(&self) -> bool {
        matches!(self, StoreAccess::Full)
    }

    // ── The role judgement (docs/NODE_DOCUMENT_CONTRACT.md section 5,
    // "Roles"; docs/DISCUSSIONS_CONTRACT.md section 7). One rule, read by
    // the hosted server, a desktop's replica and the browser's vault client:
    // a role's access, the widest of the roles that reach a document, held
    // no wider than the device holds the store, and a commenter writing a
    // discussion as an editor does.

    /// What a grant's role lets its holder do, by the accounts service's
    /// names: a reader reads, a commenter writes discussions, an editor or
    /// owner edits. Any other name reads as an editor's: the server that
    /// takes the write judges it again, from the token.
    pub fn of_role(role: &str) -> StoreAccess {
        match role {
            "reader" => StoreAccess::Read,
            "commenter" => StoreAccess::Comment,
            _ => StoreAccess::Full,
        }
    }

    /// How much this access allows, for comparing two.
    fn rank(self) -> u8 {
        match self {
            StoreAccess::Read => 0,
            StoreAccess::Comment => 1,
            StoreAccess::Full => 2,
        }
    }

    /// The widest of several roles' access (`None` for none): a document
    /// under a reader's root nested in an editor's takes the wider role,
    /// and a reader of one folder who edits another is `Full` in the store
    /// as a whole, the writes under the read-only root refused one at a time.
    pub fn widest(accesses: impl IntoIterator<Item = StoreAccess>) -> Option<StoreAccess> {
        accesses.into_iter().max_by_key(|access| access.rank())
    }

    /// The narrower of two: what a role allows, held no wider than the
    /// device holds the store (a replica held to read refuses an owner's
    /// writes too).
    pub fn narrower(self, other: StoreAccess) -> StoreAccess {
        if other.rank() < self.rank() {
            other
        } else {
            self
        }
    }

    /// What this access allows of one document: a commenter writes a
    /// discussion as an editor does, and only comments on anything else.
    pub fn on_document(self, is_discussion: bool) -> StoreAccess {
        match self {
            StoreAccess::Comment if is_discussion => StoreAccess::Full,
            access => access,
        }
    }
}

/// Authentication method for remote stores
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum AuthMethod {
    /// No authentication
    None,

    /// API key authentication
    ApiKey {
        /// The API key (should be stored securely)
        key: String,
    },

    /// Bearer token authentication
    Bearer {
        /// The bearer token
        token: String,
    },

    /// OAuth2 authentication
    OAuth2 {
        /// Client ID
        client_id: String,
        /// Refresh token (access token is obtained dynamically)
        refresh_token: String,
    },

    /// A Pimble Cloud account session (docs/CRYPTO_CONTRACT.md "Desktop (E,
    /// after B)"): `url` is the accounts service's base URL (not the Pimble
    /// server the link actually connects to — that is `RemoteEndpoint.url`),
    /// `session` is the long-lived session token `POST /api/v1/login`
    /// returned. Never connected with directly: a caller mints a short-lived
    /// JWT via `POST {url}/api/v1/token` (`Authorization: Bearer <session>`)
    /// first and connects with that as `Bearer`.
    CloudSession {
        url: String,
        session: String,
    },
}


#[cfg(test)]
mod tests {
    /// docs/STARTUP_CONTRACT.md: what a store row and a search say while a
    /// store's index is on its way, and that an older server's store (no
    /// `index`) reads as ready.
    #[test]
    fn index_states_say_what_they_are() {
        use super::IndexState;
        assert_eq!(IndexState::Rebuilding { done: 0, total: 484 }.row_words(), "indexing 484 notes");
        assert_eq!(IndexState::Rebuilding { done: 120, total: 484 }.row_words(), "indexing 120 of 484 notes");
        assert_eq!(IndexState::Rebuilding { done: 0, total: 1 }.row_words(), "indexing 1 note");
        assert_eq!(IndexState::Held.row_words(), "search waiting");
        assert_eq!(IndexState::Ready.row_words(), "");
        assert!(IndexState::Held.is_indexing() && IndexState::Opening.is_indexing());
        assert!(!IndexState::Unavailable { reason: "x".into() }.is_indexing());
        assert_eq!(IndexState::search_note(&["Personal".into()]), "Personal is still being indexed; results may be incomplete.");
        assert_eq!(
            IndexState::search_note(&["Personal".into(), "Family".into(), "Work".into()]),
            "Personal, Family and Work are still being indexed; results may be incomplete."
        );
        assert_eq!(IndexState::search_note(&[]), "");
        let mut store = super::Store::new_local("Notes", "/tmp/n.pimble".into());
        let json = serde_json::to_value(&store).unwrap();
        assert!(json.get("index").is_none(), "ready is not written");
        store.index = IndexState::Rebuilding { done: 3, total: 9 };
        let back: super::Store = serde_json::from_value(serde_json::to_value(&store).unwrap()).unwrap();
        assert_eq!(back.index, store.index);
        let older: super::Store = serde_json::from_value(json).unwrap();
        assert!(older.index.is_ready());
    }

    use super::*;


    fn partial(roots: Vec<NodeId>, ended: Vec<NodeId>) -> Store {
        let mut store = Store::new_local("Shared by ana@example.com", PathBuf::from("/tmp/replica.pimble"));
        store.root_node_id = roots[0];
        store.roots = roots;
        store.ended_roots = ended;
        store
    }

    #[test]
    fn a_whole_store_shows_its_own_root() {
        let store = Store::new_local("Notes", PathBuf::from("/tmp/notes.pimble"));
        assert_eq!(store.shown_roots(), vec![store.root_node_id]);
        assert!(!store.every_share_ended());
    }

    #[test]
    fn an_ended_root_is_not_shown() {
        let (trips, recipes) = (NodeId::new(), NodeId::new());
        let store = partial(vec![trips, recipes], vec![trips]);
        assert_eq!(store.shown_roots(), vec![recipes]);
        assert!(!store.every_share_ended());
    }

    /// The fallback to `root_node_id` is a whole store's: a partial replica's
    /// `root_node_id` is its first scope root, the folder that ended.
    #[test]
    fn a_replica_whose_every_root_ended_shows_nothing() {
        let (trips, recipes) = (NodeId::new(), NodeId::new());
        let store = partial(vec![trips, recipes], vec![recipes, trips]);
        assert_eq!(store.shown_roots(), Vec::<NodeId>::new());
        assert!(store.every_share_ended());
    }

    /// A whole replica the account holds no more (Joe, 2026-09-21's ended
    /// share, for a whole-store grant): its own root has ended, so it shows
    /// nothing and reads as a replica whose every share ended.
    #[test]
    fn a_whole_replica_whose_root_ended_shows_nothing() {
        let mut store = Store::new_local("Notes", PathBuf::from("/tmp/notes.pimble"));
        assert_eq!(store.held_roots(), vec![store.root_node_id]);
        store.ended_roots = vec![store.root_node_id];
        assert_eq!(store.shown_roots(), Vec::<NodeId>::new());
        assert!(store.every_share_ended());
        store.ended_roots = vec![NodeId::new()];
        assert_eq!(store.shown_roots(), vec![store.root_node_id], "only its own root ends a whole store");
        assert!(!store.every_share_ended());
    }

    #[test]
    fn ended_roots_are_absent_from_older_serializations_and_skipped_when_empty() {
        let trips = NodeId::new();
        let store = partial(vec![trips], Vec::new());
        let json = serde_json::to_value(&store).unwrap();
        assert!(json.get("ended_roots").is_none(), "skipped when empty: {json}");
        let back: Store = serde_json::from_value(json).unwrap();
        assert!(back.ended_roots.is_empty());

        let ended = partial(vec![trips], vec![trips]);
        let back: Store = serde_json::from_value(serde_json::to_value(&ended).unwrap()).unwrap();
        assert_eq!(back.ended_roots, vec![trips]);
    }

}
