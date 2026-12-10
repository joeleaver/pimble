//! Reading a store through [`Pimble`]: nodes and their documents, lists,
//! walks and the tags in use. Structure is read as entries
//! (docs/STRUCTURE_INDEX_CONTRACT.md section 6.2), held and kept current by
//! the store's subscription; only [`Pimble::node`], [`Pimble::doc`] and the
//! write hold a whole document, in the store's bounded cache.

use super::entries::{Answered, Ask};
use super::*;
use pimble_core::NodeEntry;

impl Pimble {
    /// A node as the server judged it for this principal (access, how many
    /// discussions it has), its document held in the store's cache from now
    /// on and its children the live ones.
    pub async fn node(&self, addr: Addr) -> Result<Node, ApiError> {
        self.node_fetched(addr).await.map(|(node, _)| node)
    }

    /// [`Pimble::node`], and whether its document was fetched just now.
    pub(super) async fn node_fetched(&self, addr: Addr) -> Result<(Node, bool), ApiError> {
        if self.passes_through(addr.store) {
            return Ok((self.backend.fetch_one(addr.store, addr.node).await?, true));
        }
        self.ensure_live(addr.store).await?;
        let (fresh, cached, live) = {
            let mut held = self.held.lock().unwrap();
            let h = held.store_mut(addr.store);
            (h.state.fresh(addr.node), h.docs.contains(addr.node), h.live())
        };
        if !live {
            // Not kept current here: read afresh, and nothing kept.
            return Ok((self.backend.fetch_one(addr.store, addr.node).await?, true));
        }
        let fetched = if cached {
            None
        } else {
            let node = self.backend.fetch_one(addr.store, addr.node).await?;
            let doc = NodeDoc::load(&node.content).map_err(ApiError::unreadable)?;
            self.held.lock().unwrap().store_mut(addr.store).docs.insert(addr.node, doc);
            Some(node)
        };
        if !fresh {
            let ask = Ask::Nodes { ids: vec![addr.node], include_deleted: false };
            let answered = self.ask_entries(addr.store, ask).await?;
            if !answered.entries.iter().any(|e| e.id == addr.node) {
                // Deleted, out of reach or gone since: the server says which.
                let node = match fetched {
                    Some(node) => node,
                    None => self.backend.fetch_one(addr.store, addr.node).await?,
                };
                return Ok((node, true));
            }
        }
        let composed = {
            let mut held = self.held.lock().unwrap();
            let h = held.store_mut(addr.store);
            match (h.live_entry(addr.node), h.docs.get(addr.node).map(NodeDoc::save)) {
                (Some(entry), Some(content)) => {
                    let mut node = Node::from_entry(entry, content);
                    node.children = h.state.live_children(addr.node);
                    Some(node)
                }
                _ => None,
            }
        };
        match composed {
            Some(node) => Ok((node, fetched.is_some())),
            // Deleted while it was read, or its document let go of by a
            // read beside this one: as the server holds it now.
            None => Ok((self.backend.fetch_one(addr.store, addr.node).await?, true)),
        }
    }

    /// A node's entry, live, without asking the server for a fresh
    /// judgement: what walks and lists read. Asked of the server when it is
    /// not held; a node that is deleted or out of reach is the server's
    /// error.
    pub(crate) async fn held_entry(&self, addr: Addr) -> Result<NodeEntry, ApiError> {
        if self.passes_through(addr.store) {
            return Ok(self.backend.fetch_one(addr.store, addr.node).await?.entry());
        }
        self.ensure_live(addr.store).await?;
        {
            let held = self.held.lock().unwrap();
            if let Some(entry) = held.store(addr.store).filter(|h| h.live()).and_then(|h| h.live_entry(addr.node)) {
                return Ok(entry);
            }
        }
        let ask = Ask::Nodes { ids: vec![addr.node], include_deleted: false };
        if let Some(entry) = self.ask_entries(addr.store, ask).await?.entries.into_iter().find(|e| e.id == addr.node) {
            return Ok(entry);
        }
        Ok(self.backend.fetch_one(addr.store, addr.node).await?.entry())
    }

    /// A node's entry even when it is a tombstone (what "it was deleted"
    /// needs to say its title): asked of the server when not held.
    pub(crate) async fn any_entry(&self, addr: Addr) -> Option<NodeEntry> {
        if !self.passes_through(addr.store) {
            if let Some(entry) = self.held_any(addr) {
                return Some(entry);
            }
        }
        let ask = Ask::Nodes { ids: vec![addr.node], include_deleted: true };
        self.ask_entries(addr.store, ask).await.ok()?.entries.into_iter().find(|e| e.id == addr.node)
    }

    /// A copy of a node's document, to read from: the store's cached copy,
    /// kept current by its subscription, fetched into the cache when it is
    /// not there.
    pub async fn doc(&self, addr: Addr) -> Result<NodeDoc, ApiError> {
        if !self.passes_through(addr.store) {
            self.ensure_live(addr.store).await?;
            let mut held = self.held.lock().unwrap();
            let h = held.store_mut(addr.store);
            if h.live() {
                if let Some(doc) = h.docs.get(addr.node) {
                    return NodeDoc::load(&doc.save()).map_err(ApiError::unreadable);
                }
            }
        }
        let node = self.backend.fetch_one(addr.store, addr.node).await?;
        let doc = NodeDoc::load(&node.content).map_err(ApiError::unreadable)?;
        if !self.passes_through(addr.store) {
            let mut held = self.held.lock().unwrap();
            let h = held.store_mut(addr.store);
            if h.live() {
                h.docs.insert(addr.node, NodeDoc::load(&node.content).map_err(ApiError::unreadable)?);
            }
        }
        Ok(doc)
    }

    /// A node's children, through a mount to its source's: each with the
    /// address it lives at (a mount's children live in the source store).
    pub async fn children(&self, addr: Addr) -> Result<Vec<(Addr, NodeEntry)>, ApiError> {
        let (store, entries) = self.listing(addr).await?;
        Ok(entries.into_iter().map(|e| (Addr { store, node: e.id }, e)).collect())
    }

    /// [`Pimble::children`] as a list answers it: the store the children
    /// live in (a mount's source store, for a mount, even when it has none
    /// yet), and their entries, in order.
    pub async fn listing(&self, addr: Addr) -> Result<(StoreId, Vec<NodeEntry>), ApiError> {
        if self.passes_through(addr.store) {
            let (store, nodes) = self.backend.children(addr.store, addr.node).await?;
            return Ok((store, nodes.iter().map(Node::entry).collect()));
        }
        let parent = self.held_entry(addr).await?;
        if parent.node_type == node_types::MOUNT && parent.mount_ref().is_some() {
            // The server resolves a mount (opening or replicating its
            // source), so its children are always asked of it, and held
            // under the source.
            let Answered { store, entries, .. } = self.ask_entries(addr.store, Ask::Children(addr.node)).await?;
            return Ok((store, entries));
        }
        let missing = {
            let held = self.held.lock().unwrap();
            held.store(addr.store)
                .filter(|h| h.live())
                .map(|h| parent.stored_children.iter().copied().filter(|c| !h.state.holds(*c) && !h.state.absent.contains(c)).collect::<Vec<_>>())
        };
        let Some(missing) = missing else {
            // Not kept current here: the server's list as it answers it.
            let answered = self.ask_entries(addr.store, Ask::Children(addr.node)).await?;
            return Ok((addr.store, answered.entries));
        };
        if !missing.is_empty() {
            let answered = self.ask_entries(addr.store, Ask::Children(addr.node)).await?;
            if !answered.held {
                return Ok((addr.store, answered.entries));
            }
            let mut held = self.held.lock().unwrap();
            let h = held.store_mut(addr.store);
            for id in missing {
                if !answered.entries.iter().any(|e| e.id == id) && !h.state.holds(id) {
                    h.state.absent.insert(id);
                }
            }
        }
        let held = self.held.lock().unwrap();
        let Some(h) = held.store(addr.store) else { return Ok((addr.store, Vec::new())) };
        let ids = h.state.live_children(addr.node);
        Ok((addr.store, ids.into_iter().filter_map(|id| h.live_entry(id)).collect()))
    }

    /// Hold the entry of every node of `store` this principal may read, in
    /// one `allEntries`, not a walk, and no document. After it, names and
    /// lists in the store are lookups, and a node made there is heard of
    /// and held.
    pub async fn hold_store(&self, store: StoreId) -> Result<(), ApiError> {
        self.store_entries(store).await.map(|_| ())
    }

    /// Every entry of `store`, tombstones included: as held once the store
    /// is held whole, or as the server answers when it cannot be kept
    /// current here.
    pub(crate) async fn store_entries(&self, store: StoreId) -> Result<Vec<NodeEntry>, ApiError> {
        if self.passes_through(store) {
            return Ok(self.backend.all_entries(store).await?.entries);
        }
        self.ensure_live(store).await?;
        {
            let held = self.held.lock().unwrap();
            if let Some(h) = held.store(store).filter(|h| h.state.complete && h.live()) {
                return Ok(h.state.entries().filter_map(|e| h.shown(e.id)).collect());
            }
        }
        let answered = self.ask_entries(store, Ask::All).await?;
        if !answered.held {
            return Ok(answered.entries);
        }
        let mut held = self.held.lock().unwrap();
        let h = held.store_mut(store);
        h.state.complete = true;
        h.state.absent.clear();
        Ok(h.state.entries().filter_map(|e| h.shown(e.id)).collect())
    }

    /// The tags used anywhere in `store` (its nodes not deleted), each once
    /// whatever its case (the spelling met first), sorted case-insensitively:
    /// what the Properties panel suggests as a tag is typed
    /// (docs/PROPERTIES_CONTRACT.md section 4). Read from the entries, which
    /// carry entered tags and #hashtags in the text alike
    /// (docs/HASHTAGS_CONTRACT.md).
    pub async fn tags_in(&self, store: StoreId) -> Result<Vec<String>, ApiError> {
        let mut entries = self.store_entries(store).await?;
        entries.sort_by_key(|e| e.id);
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for entry in entries.iter().filter(|e| e.is_live()) {
            for tag in &entry.metadata.tags {
                let tag = tag.trim().to_string();
                if !tag.is_empty() && seen.insert(tag.to_lowercase()) {
                    out.push(tag);
                }
            }
        }
        out.sort_by_key(|t| t.to_lowercase());
        Ok(out)
    }

    /// Every node of `store` as the person sees its tree: its top (the root,
    /// or a partial replica's shared roots) and everything under it, through
    /// mounts, each with its path of titles from the store's name. Entries
    /// only: no document is read.
    pub async fn walk(&self, store: &Store) -> Result<Vec<Walked>, ApiError> {
        // A store whose backend holds its documents is read through it.
        if !self.passes_through(store.id) {
            self.hold_store(store.id).await?;
        }
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let tops = crate::names::store_tops(store);
        let mut queue: Vec<(Addr, String)> = Vec::new();
        for (i, top) in tops.iter().enumerate() {
            if i == 0 {
                if let Ok(entry) = self.held_entry(*top).await {
                    out.push(Walked { addr: *top, entry, parent: None, path: store.name.clone() });
                }
            }
            queue.push((*top, store.name.clone()));
        }
        while let Some((at, path)) = queue.pop() {
            if !seen.insert(at) {
                continue;
            }
            let Ok(children) = self.children(at).await else { continue };
            for (addr, entry) in children {
                let child_path = format!("{path}/{}", crate::names::label(&entry));
                queue.push((addr, child_path.clone()));
                out.push(Walked { addr, entry, parent: Some(at), path: child_path });
            }
        }
        Ok(out)
    }
}

