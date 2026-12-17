//! [`Pimble`]: the API every client uses (docs/API_CONTRACT.md decisions 3,
//! 4 and 11, section 3b). Structure is read from held entries
//! (docs/STRUCTURE_INDEX_CONTRACT.md section 6.2), and the few documents a
//! caller reads whole are held in a bounded cache per store; the one write
//! runs a closure on a cached document and sends what it changed; the
//! structural calls go to the backend, which merges and repairs them. The
//! store subscriptions that keep what is held current are drained before
//! every read, so no task has to be spawned to listen (the library runs in
//! the browser and in tokio alike); a caller that wants every change as it
//! comes awaits [`Pimble::next_change`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures::channel::mpsc;
use futures::stream::{AbortHandle, SelectAll};
use futures::{FutureExt, Stream, StreamExt};
use pimble_core::{node_types, BlobId, BlobUrl, DeletedNode, Node, NodeEntry, NodeId, Place, Store, StoreId};
use pimble_crdt::NodeDoc;
use pimble_rpc::BoardPresence;

use crate::backend::{Backend, Entries, MaybeSend, NodeInit, StoreChange, Unsaved};
use crate::held::Held;
use crate::identity::Me;
use crate::presence::{PresenceFrames, Whereabouts, AGENT_TTL_MS};
use crate::{Addr, ApiError};

pub(crate) mod entries;
pub use entries::Footprint;
mod fetch;
mod reading;
mod search;
mod subscriptions;

/// What a held store's subscription brought, or that it ended, tagged with
/// the session the subscription began (its acknowledgement).
enum Event {
    Change(u64, StoreChange),
    Ended(StoreId, u64),
}

#[cfg(not(target_arch = "wasm32"))]
type Events = Pin<Box<dyn Stream<Item = Event> + Send>>;
#[cfg(target_arch = "wasm32")]
type Events = Pin<Box<dyn Stream<Item = Event>>>;

/// A change, after [`Pimble`] merged it into what it holds.
#[derive(Debug, Clone)]
pub enum Change {
    /// A store's change as its subscription said it.
    Store(StoreChange),
    /// A store's subscription was made again (the connection came back); what
    /// is held there was brought up to date. `changed` names the held
    /// entries and documents the refresh changed or let go of, which is
    /// what anything shown of the store has to read again.
    Resynced { store: StoreId, changed: Vec<NodeId> },
    /// What this principal may do with these held nodes was derived again
    /// from where a change put them (`Held::apply`), and differs from what
    /// it was: nothing in their own documents changed to say so.
    Rejudged { store: StoreId, nodes: Vec<NodeId> },
    /// How this principal holds `store` changed on the server (a role, a
    /// read-only root, a scope root): every judgement held of it is no
    /// longer current, and no document says which changed. Whatever shows
    /// the store's nodes asks them again ([`Pimble::rejudge`]).
    AccessChanged { store: StoreId },
}

/// What one write did. `changed` is whether merging it into the document
/// as it was changes anything: an edit that would not is not sent.
#[derive(Debug, Clone)]
pub struct Edited<T> {
    pub value: T,
    pub changed: bool,
    /// Where the edit left off in the text (a sticky index), for presence.
    pub caret: Option<Vec<u8>>,
    /// The node the edited document is attached to (a discussion's host).
    pub host: Option<NodeId>,
    /// What was sent, when anything was: the views this client holds of
    /// the node take the same bytes (the server relays a write to everyone
    /// but its sender).
    pub delta: Option<Vec<u8>>,
}

/// Where a move left the node.
#[derive(Debug, Clone)]
pub struct MovedTo {
    pub addr: Addr,
    /// It has a new id (it left a share, or its store).
    pub new_link: bool,
    pub left_shares: usize,
    /// What to tell the person when no file holds the move yet.
    pub unsaved: Unsaved,
}

/// One node of a walk through a store (`Pimble::walk`): where it is in the
/// tree as the person sees it, mounts included, as its entry (no document
/// is read by a walk).
#[derive(Debug, Clone)]
pub struct Walked {
    pub addr: Addr,
    pub entry: NodeEntry,
    pub parent: Option<Addr>,
    /// Titles from the store's name down to it.
    pub path: String,
}

/// The time a write is stamped with: RFC 3339 UTC with milliseconds, the
/// one shape every writer uses (messages and steps sort by it as a string).
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub struct Pimble {
    backend: Box<dyn Backend>,
    client_id: String,
    pub(crate) held: Mutex<Held>,
    subs: futures::lock::Mutex<SelectAll<Events>>,
    /// Subscriptions made while someone awaited the others; joined to them
    /// at the next drain.
    new_subs: Mutex<Vec<Events>>,
    /// Each store's current subscription, to end when a newer one replaces
    /// it or the store is forgotten.
    streams: Mutex<HashMap<StoreId, AbortHandle>>,
    /// Rung when a subscription is added, so a listener waiting with none
    /// (or only quiet ones) takes it in.
    wake: mpsc::UnboundedSender<()>,
    woken: futures::lock::Mutex<mpsc::UnboundedReceiver<()>>,
    /// The stores a caller asked to hear ([`Pimble::watch`]): subscribed
    /// again whenever their subscription ends, for as long as they are.
    watched: Mutex<HashSet<StoreId>>,
    /// Stores whose subscription is being made, so two reads make one.
    subscribing: Mutex<std::collections::HashSet<StoreId>>,
    /// Changes kept for [`Pimble::next_change`] once someone listens.
    queue: Mutex<VecDeque<Change>>,
    listening: AtomicBool,
    me: futures::lock::Mutex<Option<Option<Me>>>,
    frames: PresenceFrames,
    whereabouts: Whereabouts,
    /// What walks for references found, per store ([`crate::references`]).
    pub(crate) refs: Mutex<crate::references::Cache>,
    /// The identity each node's content edits are written as ([`crate::editors`]).
    pub(crate) editors: crate::editors::Editors,
}

impl Pimble {
    /// The API over `backend`, writing as `client_id` (`agent:<id>` for an
    /// agent, so notifications and logs say where an edit came from).
    pub fn new(backend: impl Backend + 'static, client_id: impl Into<String>) -> Self {
        Self::with_presence_ttl(backend, client_id, AGENT_TTL_MS)
    }

    /// As [`Pimble::new`], with presence frames that hold `ttl_ms`.
    pub fn with_presence_ttl(backend: impl Backend + 'static, client_id: impl Into<String>, ttl_ms: u64) -> Self {
        let client_id = client_id.into();
        let (wake, woken) = mpsc::unbounded();
        Self {
            backend: Box::new(backend),
            frames: PresenceFrames::new(client_id.clone(), ttl_ms),
            client_id,
            held: Mutex::new(Held::default()),
            subs: futures::lock::Mutex::new(SelectAll::new()),
            new_subs: Mutex::new(Vec::new()),
            streams: Mutex::new(HashMap::new()),
            wake,
            woken: futures::lock::Mutex::new(woken),
            watched: Mutex::new(HashSet::new()),
            subscribing: Mutex::new(Default::default()),
            queue: Mutex::new(VecDeque::new()),
            listening: AtomicBool::new(false),
            me: futures::lock::Mutex::new(None),
            whereabouts: Whereabouts::default(),
            refs: Mutex::new(Default::default()),
            editors: Default::default(),
        }
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    /// The transport, for what the API does not wrap yet.
    pub fn backend(&self) -> &dyn Backend {
        self.backend.as_ref()
    }

    // ── Stores ───────────────────────────────────────────────────────────

    /// The stores this principal may read, asked of the server now.
    pub async fn stores(&self) -> Result<Vec<Store>, ApiError> {
        let stores = self.backend.list_stores().await?;
        let mut held = self.held.lock().unwrap();
        for s in &stores {
            if let Some(h) = held.held.get_mut(&s.id) {
                h.store_access = s.access;
            }
        }
        held.stores = stores.clone();
        held.listed = true;
        Ok(stores)
    }

    /// The stores as last listed (listed now if they never were).
    pub async fn known_stores(&self) -> Result<Vec<Store>, ApiError> {
        let listed = {
            let held = self.held.lock().unwrap();
            held.listed.then(|| held.stores.clone())
        };
        match listed {
            Some(stores) => Ok(stores),
            None => self.stores().await,
        }
    }

    /// A store by its name or id, listed again when the last listing has
    /// none by that name (a store opened since).
    pub async fn find_store(&self, name: &str) -> Result<Store, ApiError> {
        let stores = self.known_stores().await?;
        match crate::names::find_store(&stores, name) {
            Ok(store) => Ok(store.clone()),
            Err(ApiError::NotFound { .. }) => crate::names::find_store(&self.stores().await?, name).cloned(),
            Err(e) => Err(e),
        }
    }

    /// One store's row: from the last listing, or listed again when it is
    /// not in it (a store opened since).
    pub async fn store_row(&self, id: StoreId) -> Option<Store> {
        if let Some(row) = self.held.lock().unwrap().store_row(id).cloned() {
            return Some(row);
        }
        self.stores().await.ok()?.into_iter().find(|s| s.id == id)
    }

    // ── The one write ────────────────────────────────────────────────────

    /// Change a node's document and send what changed as one `applyEdit`
    /// (docs/API_CONTRACT.md decision 4): the one way anything in a node is
    /// written. The document (held in the store's cache from now on) is
    /// brought up to date first, so `edit` judges
    /// what the server holds now (a quote, a table's name); a write this
    /// principal may not make is refused before anything is sent (the
    /// server judges again); `edit` gets a copy of the document and the time
    /// to stamp; what it changed is sent only when merging it into the
    /// document as it was changes anything (never the state vector: a
    /// deletion alone does not move it). A refusal from `edit` sends
    /// nothing.
    pub async fn edit<T, E, F>(&self, addr: Addr, edit: F) -> Result<Edited<T>, ApiError>
    where
        F: FnOnce(&mut NodeDoc, &str) -> Result<T, E> + MaybeSend,
        E: Into<ApiError>,
        T: MaybeSend,
    {
        let (node, fetched) = self.node_fetched(addr).await?;
        if let Some(refusal) = ApiError::of_access(node.access) {
            return Err(refusal);
        }
        if !fetched {
            self.refresh(addr).await?;
        }
        // A document fetched just now is the server's copy (and, in a store
        // kept current here, what the cache now holds); one that was not is
        // the cached copy as `refresh` brought it up to date. A cached copy
        // is never taken beside a fetch: in a store not kept current here it
        // may be from before the subscription ended, and an edit made on it
        // would be measured against text the server no longer holds.
        let cached = if fetched {
            None
        } else {
            let mut held = self.held.lock().unwrap();
            held.store_mut(addr.store).docs.get(addr.node).map(NodeDoc::save)
        };
        let before_bytes = cached.unwrap_or_else(|| node.content.clone());
        // The documents are dropped before anything is awaited.
        let (value, caret, delta, changed, editor) = {
            let mut doc = NodeDoc::load(&before_bytes).map_err(ApiError::unreadable)?;
            self.editors.lend(addr, &mut doc);
            let before = doc.state_vector();
            let text_before = doc.textblock_texts();
            let value = edit(&mut doc, &now());
            let editor = doc.take_editor();
            let value = match value {
                Ok(value) => value,
                Err(refusal) => {
                    self.editors.keep(addr, editor);
                    return Err(refusal.into());
                }
            };
            let caret = doc.sticky_after_change(&text_before);
            let delta = doc.diff_since(&before)?;
            let mut untouched = NodeDoc::load(&before_bytes).map_err(ApiError::unreadable)?;
            let changed = untouched.apply_update(&delta)?.changed;
            (value, caret, delta, changed, editor)
        };
        if changed {
            self.backend.apply(addr.store, addr.node, delta.clone(), &self.client_id).await?;
            self.held.lock().unwrap().store_mut(addr.store).hear_update(addr.node, &delta);
        }
        self.editors.keep(addr, editor);
        Ok(Edited { value, changed, caret: caret.filter(|_| changed), host: node.attached_to, delta: changed.then_some(delta) })
    }

    /// Bring one cached document up to date with the server's.
    async fn refresh(&self, addr: Addr) -> Result<(), ApiError> {
        let sv = {
            let mut held = self.held.lock().unwrap();
            match held.store_mut(addr.store).docs.get(addr.node) {
                Some(doc) => doc.state_vector(),
                None => return Ok(()),
            }
        };
        let (docs, _) = self.backend.sync(addr.store, vec![(addr.node, sv)], false).await?;
        let mut held = self.held.lock().unwrap();
        let h = held.store_mut(addr.store);
        for d in docs {
            h.merge_doc(d.node, &d.diff);
        }
        Ok(())
    }

    // ── Structure ────────────────────────────────────────────────────────

    /// Make a node from `init` (a [`crate::recipes`] recipe) under `parent`,
    /// at `place`, in the one `createNode` that makes it.
    pub async fn create(&self, parent: Addr, place: Place, init: NodeInit) -> Result<Addr, ApiError> {
        self.create_telling(parent, place, init).await.map(|(addr, _)| addr)
    }

    /// [`Pimble::create`], for a caller that tells the person when no file
    /// holds the new node yet.
    pub async fn create_telling(&self, parent: Addr, place: Place, init: NodeInit) -> Result<(Addr, Unsaved), ApiError> {
        let parent = self.create_parent(parent).await?;
        let made = self.backend.create_node(parent.store, parent.node, init, place).await?;
        Ok((Addr { store: parent.store, node: made.node }, made.unsaved))
    }

    /// Make an attachment of `host` (a discussion on it) from `init`; with
    /// it, what to tell the person when no file holds it yet.
    pub async fn create_attached(&self, host: Addr, init: NodeInit) -> Result<(Addr, Unsaved), ApiError> {
        let host = self.attachment_host(host).await?;
        let made = self.backend.create_attachment(host.store, host.node, init).await?;
        Ok((Addr { store: host.store, node: made.node }, made.unsaved))
    }

    /// Move a node under `parent` (a mount's source for a mount) at
    /// `place`: within its store a move, into another a transplant. A move
    /// out of a share or a store gives the node a new id
    /// (docs/MOVE_CONTRACT.md). Planned first ([`Pimble::plan_move`]), so it
    /// is refused as the app refuses it; a node already there stays.
    pub async fn move_node(&self, node: Addr, parent: Addr, place: Place) -> Result<MovedTo, ApiError> {
        let plan = self.plan_move(&[node], parent, place).await?;
        let moved = self.move_nodes(&plan).await?;
        Ok(moved.into_iter().next().unwrap_or(MovedTo { addr: node, new_link: false, left_shares: 0, unsaved: None }))
    }

    /// Delete a node and its subtree (a tombstone; [`Pimble::undelete`]). The
    /// answer is what to tell the person when no file holds that yet.
    pub async fn delete(&self, addr: Addr) -> Result<Unsaved, ApiError> {
        self.backend.delete(addr.store, addr.node).await
    }

    /// Take a deletion back, answering as [`Pimble::delete`] does.
    pub async fn undelete(&self, addr: Addr) -> Result<Unsaved, ApiError> {
        self.backend.undelete(addr.store, addr.node).await
    }

    // ── Pass-throughs ────────────────────────────────────────────────────

    pub async fn list_deleted(&self, store: StoreId) -> Result<Vec<DeletedNode>, ApiError> {
        self.backend.list_deleted(store).await
    }

    /// A node's attachments (its discussions), as the server answers them:
    /// nothing of them is held.
    pub async fn attachments(&self, host: Addr) -> Result<Vec<Node>, ApiError> {
        self.backend.list_attachments(host.store, host.node).await
    }

    /// Every discussion of `store` (a host's list is [`Pimble::attachments`]).
    pub async fn discussions(&self, store: StoreId) -> Result<Vec<Node>, ApiError> {
        self.backend.list_discussions(store).await
    }

    /// The stateless reconcile of one document a view holds (an editor's
    /// session, a board's): everything the backend has beyond
    /// `state_vector`, and the backend's own state vector, so the view can
    /// send back what the backend lacks. What it brings is merged into the
    /// cached document too, when there is one.
    pub async fn reconcile(&self, addr: Addr, state_vector: Vec<u8>) -> Result<(Vec<u8>, Vec<u8>), ApiError> {
        let (docs, _) = self.backend.sync(addr.store, vec![(addr.node, state_vector)], false).await?;
        let Some(d) = docs.into_iter().find(|d| d.node == addr.node) else {
            return Err(ApiError::node_not_found(addr.node));
        };
        {
            let mut held = self.held.lock().unwrap();
            if let Some(h) = held.held.get_mut(&addr.store) {
                h.hear_update(addr.node, &d.diff);
            }
        }
        Ok((d.diff, d.state_vector))
    }

    /// Merge `update` into a node's document, as a view of this client made
    /// it (typing, a stroke on a canvas): the view already holds it, so this
    /// only sends it and keeps what is held in step. The access judgement
    /// is the view's (a locked editor makes no update) and the backend's.
    pub async fn apply(&self, addr: Addr, update: Vec<u8>) -> Result<(), ApiError> {
        self.backend.apply(addr.store, addr.node, update.clone(), &self.client_id).await?;
        {
            let mut held = self.held.lock().unwrap();
            if let Some(h) = held.held.get_mut(&addr.store) {
                h.hear_update(addr.node, &update);
            }
        }
        Ok(())
    }

    /// Store a picture as a blob of `addr`'s store, as a write of `addr`.
    pub async fn put_blob(&self, addr: Addr, mime: &str, bytes: &[u8]) -> Result<BlobUrl, ApiError> {
        self.backend.put_blob(addr.store, addr.node, mime, bytes).await
    }

    pub async fn get_blob(&self, store: StoreId, blob: BlobId) -> Result<(String, Vec<u8>), ApiError> {
        self.backend.get_blob(store, blob).await
    }

    // ── Who, and where ───────────────────────────────────────────────────

    /// Who this connection is, asked once: `None` for a principal with no
    /// account (the server's own operator, someone signed out). A failed
    /// ask is not kept, so the next write asks again.
    pub async fn me(&self) -> Option<Me> {
        let mut me = self.me.lock().await;
        if let Some(known) = me.as_ref() {
            return known.clone();
        }
        let asked = self.backend.who_am_i().await.ok()?;
        let known = match asked {
            (Some(id), name) => Some(Me { id, name }),
            (None, _) => None,
        };
        *me = Some(known.clone());
        known
    }

    /// The MCP client app (or other device) this client works through.
    pub fn set_device(&self, name: &str) {
        self.whereabouts.set_device(name);
    }

    /// Say this client is in `addr`'s text, its caret where it just wrote
    /// (`None` keeps the last). A frame that cannot be sent fails nothing.
    pub async fn say(&self, addr: Addr, caret: Option<Vec<u8>>) {
        let frame = self.whereabouts.frame(&self.frames, addr, caret, None);
        if let Err(e) = self.backend.publish_presence(frame, &self.client_id).await {
            tracing::debug!("presence in {} not sent: {e}", addr.link());
        }
    }

    /// Say this client is on the canvas in `addr`.
    pub async fn say_on_board(&self, addr: Addr, board: BoardPresence) {
        let frame = self.whereabouts.frame(&self.frames, addr, None, Some(board));
        if let Err(e) = self.backend.publish_presence(frame, &self.client_id).await {
            tracing::debug!("presence in {} not sent: {e}", addr.link());
        }
    }

    /// The frame builder, for a client that names its own sessions (the
    /// app's panes).
    pub fn frames(&self) -> &PresenceFrames {
        &self.frames
    }
}

/// A `Pimble` shared between tasks.
pub type SharedPimble = Arc<Pimble>;
