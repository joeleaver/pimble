//! [`Router`]: one [`Backend`] over several, chosen per store
//! (docs/API_CONTRACT.md decision 11, wave 4).
//!
//! A client can reach stores in more than one way at once: the browser
//! reads plain stores through a Pimble server's JSON-RPC and encrypted ones
//! through the vault it decrypts in the page, and a store served from its
//! owner's computer has an endpoint of its own. The router is the one place
//! that knows which backend answers for which store, and it owns what no
//! single backend can decide:
//!
//! - **the write gate**: what this principal may change of a store, judged
//!   from what the account says of it before anything is asked of anyone,
//!   so a plain store and an encrypted one are refused the same way and in
//!   the same words ([`Router::gate`]);
//! - **a store whose owner's computer is off** (docs/RELAY_CONTRACT.md): it
//!   is read from what is held of it, which may be nothing, and takes no
//!   change but the edits an editor has already put on screen
//!   ([`Router::set_away`]);
//! - **operations that span two stores**: a transplant between stores two
//!   backends serve, which no backend can do alone (refused with a
//!   sentence), and a search, whose stores each go to their own backend.
//!
//! Every backend still judges for itself; the router's refusals are the
//! ones it can make without asking.

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use pimble_core::{
    node_types, BlobId, BlobUrl, DeletedNode, LinkResolution, MountRef, MountState, Node, NodeId, NodeMetadata, Place, Store, StoreAccess, StoreId,
};
use pimble_core::metanode::Query;
use pimble_crdt::matching::compare;
use pimble_rpc::{MatchHit, MatchNodesRequest, MatchPlace, MatchNodesResponse, PresenceFrame, SearchResultItem, StorePeople, WhoCanOpenResponse};

use crate::backend::{Backend, ChangeStream, Entries, Moved, NodeInit, PresenceStream, StoreCapabilities, SyncedDoc};
use crate::ApiError;

/// Which of a router's backends: the order they were added in, the first
/// (the default for a store nobody routed) `0`.
pub type BackendId = usize;

/// What a change is answered with while the computer a store is served from
/// is off: nothing of such a store is on Pimble Cloud, and a change made
/// here would reach nobody.
pub const OWNER_OFFLINE_REFUSAL: &str =
    "This is shared from its owner's computer, which is offline. It can be changed again once that computer is back.";

/// A transplant between an encrypted store and a plain one
/// (docs/MOVE_CONTRACT.md "Between stores"): the two are not one operation
/// yet.
pub const MIXED_TRANSPLANT_REFUSAL: &str = "Moving a node between an encrypted store and a plain one is not supported yet.";

/// A transplant between two stores different backends serve (two servers):
/// a server plants only into a store it holds.
pub const SPLIT_TRANSPLANT_REFUSAL: &str = "Moving a node between stores on different servers is not supported yet.";

/// What kind of change a write is, for the gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Write {
    /// The tree or a node's place, title, appearance; a picture; anything
    /// that is not one of the two below.
    Structure,
    /// A new discussion: a commenter's to make.
    Discussion,
    /// An edit of one document's content, which may already be on someone's
    /// screen: the backend judges whose document it is (a commenter writes
    /// discussions), and a store whose owner is away keeps it for later.
    Content,
}

#[derive(Debug, Clone, Default)]
struct Route {
    backend: Option<BackendId>,
    /// What the account may change of the store, when it says.
    access: Option<StoreAccess>,
    /// The store's owner's computer is off: the row it is listed as.
    away: Option<Store>,
}

pub struct Router {
    backends: Vec<Box<dyn Backend>>,
    routes: Mutex<HashMap<StoreId, Route>>,
}

impl Router {
    /// A router whose every store goes to `default` until routed elsewhere.
    pub fn new(default: impl Backend + 'static) -> Self {
        Self { backends: vec![Box::new(default)], routes: Mutex::new(HashMap::new()) }
    }

    /// Add a backend; stores reach it once [`Router::serve`] says so.
    pub fn add(&mut self, backend: impl Backend + 'static) -> BackendId {
        self.backends.push(Box::new(backend));
        self.backends.len() - 1
    }

    pub fn backend(&self, id: BackendId) -> &dyn Backend {
        self.backends[id].as_ref()
    }

    /// `store` is answered by backend `id` from now on.
    pub fn serve(&self, store: StoreId, id: BackendId) {
        assert!(id < self.backends.len(), "no backend {id}");
        self.routes.lock().unwrap().entry(store).or_default().backend = Some(id);
    }

    /// Which backend answers for `store`.
    pub fn served_by(&self, store: StoreId) -> BackendId {
        self.route(store).backend.unwrap_or(0)
    }

    /// What the account may change of `store` (`None`: nothing is known,
    /// which is no reason to refuse anything).
    pub fn set_access(&self, store: StoreId, access: Option<StoreAccess>) {
        self.routes.lock().unwrap().entry(store).or_default().access = access;
    }

    /// The computer `store` is served from is off (`Some`, with the row it
    /// is listed as while it is: for a store never opened here, what the
    /// account's own list says of it) or back (`None`).
    pub fn set_away(&self, store: StoreId, row: Option<Store>) {
        self.routes.lock().unwrap().entry(store).or_default().away = row;
    }

    pub fn is_away(&self, store: StoreId) -> bool {
        self.route(store).away.is_some()
    }

    /// Whether a change of kind `write` to `store` is refused before it is
    /// sent: a reader's, a commenter's that is not a discussion's, anything
    /// but an on-screen edit while the store's owner is away. The same
    /// sentences whichever backend serves the store.
    pub fn gate(&self, store: StoreId, write: Write) -> Result<(), ApiError> {
        let route = self.route(store);
        match route.access {
            Some(StoreAccess::Read) => return Err(ApiError::ReadOnly),
            Some(StoreAccess::Comment) if write == Write::Structure => return Err(ApiError::CommentOnly),
            _ => {}
        }
        if route.away.is_some() && write != Write::Content {
            return Err(ApiError::OwnerOffline { sentence: OWNER_OFFLINE_REFUSAL.to_string() });
        }
        Ok(())
    }

    fn route(&self, store: StoreId) -> Route {
        self.routes.lock().unwrap().get(&store).cloned().unwrap_or_default()
    }

    fn of(&self, store: StoreId) -> &dyn Backend {
        self.backends[self.served_by(store)].as_ref()
    }

    /// The row of a store whose owner is away, and the placeholder root it
    /// is listed with, when `node` is that root.
    fn away_root(&self, store: StoreId, node: NodeId) -> Option<Store> {
        self.route(store).away.filter(|row| row.root_node_id == node)
    }

    /// A node of a store whose owner is away, as it is handed out: to be
    /// read, whatever the account may do there, since a change would reach
    /// nobody.
    fn while_away(&self, store: StoreId, mut node: Node) -> Node {
        if self.is_away(store) {
            node.access = StoreAccess::Read;
        }
        node
    }

    /// Entries of a store whose owner is away, as they are handed out: each
    /// judged to be read, as [`Router::while_away`] hands out a node.
    fn entries_while_away(&self, mut answer: Entries) -> Entries {
        if self.is_away(answer.store) {
            for judged in answer.entries.iter_mut().filter_map(|entry| entry.judged.as_mut()) {
                judged.access = StoreAccess::Read;
            }
        }
        answer
    }
}

/// Hits of one match from several answers (each in the match's order),
/// put in the order one server holding every store would have answered
/// them: by the key each server sorted by, then title and id as
/// `pimble_crdt::matching::rank` breaks ties, each node once, cut to the
/// source's limit.
pub(crate) fn merge_hits(hits: &mut Vec<MatchHit>, source: &pimble_core::metanode::Source) {
    let Query::Match { descending, .. } = &source.query else { return };
    let title = |hit: &MatchHit| hit.entry.metadata.title.trim().to_lowercase();
    hits.sort_by(|a, b| compare((&a.key, &title(a), a.entry.id), (&b.key, &title(b), b.entry.id), *descending));
    hits.dedup_by_key(|hit| (hit.store_id, hit.entry.id));
    hits.truncate(source.limit());
}

/// An answer of entries made here for a store that cannot be reached: of no
/// epoch and as of nothing (`EntryVersion::default`), so any answer its
/// server gives later is newer than it; each entry judged to be read, as of
/// nothing too.
fn placeholder_entries(store: StoreId, entries: Vec<pimble_core::NodeEntry>) -> Entries {
    let as_of = pimble_core::EntryVersion::default();
    Entries { store, epoch: as_of.epoch, as_of, entries }
}

/// What the placeholder root of a store that cannot be reached answers as:
/// an empty folder named after the store, to be read.
fn empty_folder(node_id: NodeId, title: &str) -> Node {
    let now = chrono::Utc::now();
    Node {
        id: node_id,
        parent_id: None,
        node_type: node_types::FOLDER.to_string(),
        metadata: NodeMetadata {
            title: title.to_string(),
            created_at: now,
            modified_at: now,
            tags: Vec::new(),
            text_tags: Vec::new(),
            custom: HashMap::new(),
            fields: Vec::new(),
            metanode: None,
        },
        content: Vec::new(),
        children: Vec::new(),
        became: None,
        attached_to: None,
        attachments: 0,
        access: StoreAccess::Read,
    }
}

#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
impl Backend for Router {
    fn capabilities(&self, store: StoreId) -> StoreCapabilities {
        self.of(store).capabilities(store)
    }

    /// Every backend's stores, each once, as the backend that serves it
    /// lists it; a store whose owner is away and that nobody lists, as the
    /// account's row of it. The default backend not answering is an error;
    /// another not answering leaves its stores out.
    async fn list_stores(&self) -> Result<Vec<Store>, ApiError> {
        let mut listed: Vec<(BackendId, Store)> = Vec::new();
        for (id, backend) in self.backends.iter().enumerate() {
            match backend.list_stores().await {
                Ok(rows) => listed.extend(rows.into_iter().map(|row| (id, row))),
                Err(e) if id == 0 => return Err(e),
                Err(e) => tracing::debug!("backend {id} did not list its stores: {e}"),
            }
        }
        let mut out: Vec<Store> = Vec::new();
        for (id, row) in &listed {
            if out.iter().any(|s| s.id == row.id) {
                continue;
            }
            let serving = self.served_by(row.id);
            let chosen = if *id == serving { row } else { listed.iter().find(|(b, r)| *b == serving && r.id == row.id).map_or(row, |(_, r)| r) };
            out.push(chosen.clone());
        }
        let away: Vec<Store> = self.routes.lock().unwrap().values().filter_map(|r| r.away.clone()).collect();
        for row in away {
            if !out.iter().any(|s| s.id == row.id) {
                out.push(row);
            }
        }
        Ok(out)
    }

    async fn fetch_one(&self, store: StoreId, node: NodeId) -> Result<Node, ApiError> {
        match self.of(store).fetch_one(store, node).await {
            Ok(n) => Ok(self.while_away(store, n)),
            Err(e) if !e.is_refusal() => match self.away_root(store, node) {
                Some(row) => Ok(empty_folder(node, &row.name)),
                None => Err(e),
            },
            Err(e) => Err(e),
        }
    }

    async fn fetch(&self, store: StoreId, nodes: Vec<NodeId>) -> Result<Vec<Node>, ApiError> {
        let got = self.of(store).fetch(store, nodes).await?;
        Ok(got.into_iter().map(|n| self.while_away(store, n)).collect())
    }

    async fn children(&self, store: StoreId, node: NodeId) -> Result<(StoreId, Vec<Node>), ApiError> {
        match self.of(store).children(store, node).await {
            Ok((at, nodes)) => Ok((at, nodes.into_iter().map(|n| self.while_away(at, n)).collect())),
            // A store never opened here, whose owner is away: its placeholder
            // root is an empty folder, and nothing has gone wrong.
            Err(e) if !e.is_refusal() && self.away_root(store, node).is_some() => Ok((store, Vec::new())),
            Err(e) => Err(e),
        }
    }

    async fn entries(&self, store: StoreId, nodes: Vec<NodeId>, include_deleted: bool) -> Result<Entries, ApiError> {
        match self.of(store).entries(store, nodes.clone(), include_deleted).await {
            Ok(got) => Ok(self.entries_while_away(got)),
            // A store never opened here, whose owner is away: of the nodes
            // named, its placeholder root answers, an empty folder, as
            // `fetch_one` answers it; nothing else of it is known here.
            Err(e) if !e.is_refusal() => match self.route(store).away.filter(|row| nodes.contains(&row.root_node_id)) {
                Some(row) => Ok(placeholder_entries(store, vec![empty_folder(row.root_node_id, &row.name).entry()])),
                None => Err(e),
            },
            Err(e) => Err(e),
        }
    }

    async fn child_entries(&self, store: StoreId, node: NodeId) -> Result<Entries, ApiError> {
        match self.of(store).child_entries(store, node).await {
            Ok(got) => Ok(self.entries_while_away(got)),
            // As `children`: the placeholder root of a store never opened
            // here, whose owner is away, lists nothing, and nothing has gone
            // wrong.
            Err(e) if !e.is_refusal() && self.away_root(store, node).is_some() => Ok(placeholder_entries(store, Vec::new())),
            Err(e) => Err(e),
        }
    }

    async fn all_entries(&self, store: StoreId) -> Result<Entries, ApiError> {
        let got = self.of(store).all_entries(store).await?;
        Ok(self.entries_while_away(got))
    }

    /// Each backend matches over the places it serves; their hits are merged
    /// in the match's order by the key each server sorted by, each node
    /// once, cut to the limit, as one server holding every store would
    /// answer. A backend that cannot match is an error, so the caller does
    /// not show a partial match as a whole one.
    async fn match_nodes(&self, request: MatchNodesRequest) -> Result<MatchNodesResponse, ApiError> {
        let mut by_backend: Vec<(BackendId, Vec<MatchPlace>)> = Vec::new();
        for place in &request.stores {
            let id = self.served_by(place.store_id);
            match by_backend.iter_mut().find(|(b, _)| *b == id) {
                Some((_, places)) => places.push(place.clone()),
                None => by_backend.push((id, vec![place.clone()])),
            }
        }
        let mut answer = MatchNodesResponse { hits: Vec::new(), scanned: Vec::new() };
        let merging = by_backend.len() > 1;
        for (id, stores) in by_backend {
            let got = self.backends[id].match_nodes(MatchNodesRequest { stores, ..request.clone() }).await?;
            answer.hits.extend(got.hits);
            answer.scanned.extend(got.scanned);
        }
        if merging {
            merge_hits(&mut answer.hits, &request.source);
        }
        for hit in &mut answer.hits {
            if let Some(judged) = hit.entry.judged.as_mut().filter(|_| self.is_away(hit.store_id)) {
                judged.access = StoreAccess::Read;
            }
        }
        Ok(answer)
    }

    async fn sync(&self, store: StoreId, have: Vec<(NodeId, Vec<u8>)>, list_unknown: bool) -> Result<(Vec<SyncedDoc>, Vec<NodeId>), ApiError> {
        self.of(store).sync(store, have, list_unknown).await
    }

    async fn apply(&self, store: StoreId, node: NodeId, update: Vec<u8>, client_id: &str) -> Result<(), ApiError> {
        self.gate(store, Write::Content)?;
        self.of(store).apply(store, node, update, client_id).await
    }

    async fn create_node(&self, store: StoreId, parent: NodeId, init: NodeInit, place: Place) -> Result<NodeId, ApiError> {
        self.gate(store, Write::Structure)?;
        self.of(store).create_node(store, parent, init, place).await
    }

    async fn create_attachment(&self, store: StoreId, host: NodeId, init: NodeInit) -> Result<NodeId, ApiError> {
        let write = if init.node_type == node_types::DISCUSSION { Write::Discussion } else { Write::Structure };
        self.gate(store, write)?;
        self.of(store).create_attachment(store, host, init).await
    }

    async fn move_node(&self, store: StoreId, node: NodeId, parent: NodeId, place: Place) -> Result<Moved, ApiError> {
        self.gate(store, Write::Structure)?;
        self.of(store).move_node(store, node, parent, place).await
    }

    async fn move_nodes(&self, store: StoreId, nodes: Vec<NodeId>, parent: NodeId, place: Place) -> Result<Vec<Moved>, ApiError> {
        self.gate(store, Write::Structure)?;
        self.of(store).move_nodes(store, nodes, parent, place).await
    }

    /// Between two stores: both gated first, then refused with a sentence
    /// when the two are not one operation (an encrypted store and a plain
    /// one, or two backends), otherwise the one backend that serves both.
    async fn transplant(&self, from: StoreId, node: NodeId, to: StoreId, parent: NodeId, place: Place) -> Result<Moved, ApiError> {
        self.gate(from, Write::Structure)?;
        self.gate(to, Write::Structure)?;
        if self.capabilities(from).encrypted != self.capabilities(to).encrypted {
            return Err(ApiError::not_available(MIXED_TRANSPLANT_REFUSAL));
        }
        if self.served_by(from) != self.served_by(to) {
            return Err(ApiError::not_available(SPLIT_TRANSPLANT_REFUSAL));
        }
        self.of(from).transplant(from, node, to, parent, place).await
    }

    async fn delete(&self, store: StoreId, node: NodeId) -> Result<(), ApiError> {
        self.gate(store, Write::Structure)?;
        self.of(store).delete(store, node).await
    }

    async fn undelete(&self, store: StoreId, node: NodeId) -> Result<(), ApiError> {
        self.gate(store, Write::Structure)?;
        self.of(store).undelete(store, node).await
    }

    async fn resolve_link(&self, store: StoreId, node: NodeId) -> Result<LinkResolution, ApiError> {
        self.of(store).resolve_link(store, node).await
    }

    async fn list_deleted(&self, store: StoreId) -> Result<Vec<DeletedNode>, ApiError> {
        match self.of(store).list_deleted(store).await {
            Err(e) if !e.is_refusal() && self.is_away(store) => Ok(Vec::new()),
            other => other,
        }
    }

    /// Asked of the backend that serves the store; nothing while its owner
    /// is away (the relay that would answer is not there).
    async fn backlinks(&self, store: StoreId, node: NodeId) -> Result<Vec<NodeId>, ApiError> {
        match self.of(store).backlinks(store, node).await {
            Err(e) if !e.is_refusal() && self.is_away(store) => Ok(Vec::new()),
            other => other,
        }
    }

    async fn list_attachments(&self, store: StoreId, host: NodeId) -> Result<Vec<Node>, ApiError> {
        let nodes = self.of(store).list_attachments(store, host).await?;
        Ok(nodes.into_iter().map(|n| self.while_away(store, n)).collect())
    }

    async fn list_discussions(&self, store: StoreId) -> Result<Vec<Node>, ApiError> {
        let nodes = self.of(store).list_discussions(store).await?;
        Ok(nodes.into_iter().map(|n| self.while_away(store, n)).collect())
    }

    /// Each store to the backend that serves it (so a plain store is never
    /// searched through an encrypted store's endpoint), the hits merged by
    /// score. A backend that fails leaves its stores out; every one failing
    /// is the first failure.
    async fn search(&self, query: &str, stores: Vec<StoreId>, semantic: bool, limit: usize) -> Result<Vec<SearchResultItem>, ApiError> {
        let mut groups: Vec<(BackendId, Vec<StoreId>)> = Vec::new();
        for store in stores {
            let id = self.served_by(store);
            match groups.iter_mut().find(|(b, _)| *b == id) {
                Some((_, group)) => group.push(store),
                None => groups.push((id, vec![store])),
            }
        }
        let mut results = Vec::new();
        let mut first_error = None;
        let mut answered = groups.is_empty();
        for (id, group) in groups {
            match self.backends[id].search(query, group, semantic, limit).await {
                Ok(mut hits) => {
                    answered = true;
                    results.append(&mut hits);
                }
                Err(e) => {
                    tracing::warn!("searching through backend {id} failed: {e}");
                    first_error.get_or_insert(e);
                }
            }
        }
        if !answered {
            return Err(first_error.expect("a group failed"));
        }
        results.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        results.truncate(limit);
        Ok(results)
    }

    async fn put_blob(&self, store: StoreId, node: NodeId, mime: &str, bytes: &[u8]) -> Result<BlobUrl, ApiError> {
        self.gate(store, Write::Structure)?;
        self.of(store).put_blob(store, node, mime, bytes).await
    }

    async fn get_blob(&self, store: StoreId, blob: BlobId) -> Result<(String, Vec<u8>), ApiError> {
        self.of(store).get_blob(store, blob).await
    }

    /// Nobody is there to hear a frame while a store's owner is away, and
    /// nobody to say so to.
    async fn publish_presence(&self, frame: PresenceFrame, client_id: &str) -> Result<(), ApiError> {
        if self.is_away(frame.store_id) {
            return Ok(());
        }
        self.of(frame.store_id).publish_presence(frame, client_id).await
    }

    async fn who_am_i(&self) -> Result<(Option<String>, String), ApiError> {
        self.backends[0].who_am_i().await
    }

    async fn subscribe(&self, store: StoreId) -> Result<ChangeStream, ApiError> {
        self.of(store).subscribe(store).await
    }

    async fn presence(&self, store: StoreId, client_id: &str) -> Result<(Vec<PresenceFrame>, PresenceStream), ApiError> {
        self.of(store).presence(store, client_id).await
    }

    async fn people(&self, store: StoreId) -> Result<StorePeople, ApiError> {
        self.of(store).people(store).await
    }

    async fn who_can_open(&self, store: StoreId, node: NodeId) -> Result<WhoCanOpenResponse, ApiError> {
        self.of(store).who_can_open(store, node).await
    }

    /// Gated like any structural write; the store's backend says whether it
    /// can mount at all.
    async fn create_mount(&self, store: StoreId, parent: NodeId, source_store: StoreId, source_node: NodeId, title: Option<String>) -> Result<(NodeId, MountRef), ApiError> {
        self.gate(store, Write::Structure)?;
        self.of(store).create_mount(store, parent, source_store, source_node, title).await
    }

    async fn mount_state(&self, store: StoreId, node: NodeId) -> Result<(MountState, MountRef), ApiError> {
        self.of(store).mount_state(store, node).await
    }
}

#[cfg(test)]
mod tests;
