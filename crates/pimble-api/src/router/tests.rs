use std::sync::Mutex as StdMutex;

use super::*;
use futures::executor::block_on;

/// A backend that answers for a few stores and remembers what it was
/// asked; everything else is not there.
struct Fake {
    caps: StoreCapabilities,
    stores: Vec<Store>,
    searched: StdMutex<Vec<Vec<StoreId>>>,
    transplanted: StdMutex<usize>,
}

fn fake(caps: StoreCapabilities, stores: &[StoreId]) -> Fake {
    let stores = stores
        .iter()
        .map(|id| {
            let mut s = Store::new_local("S", std::path::PathBuf::new());
            s.id = *id;
            s
        })
        .collect();
    Fake { caps, stores, searched: StdMutex::new(Vec::new()), transplanted: StdMutex::new(0) }
}

fn nothing<T>() -> Result<T, ApiError> {
    Err(ApiError::not_found("not in this fake"))
}

#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
impl Backend for Fake {
    fn capabilities(&self, _store: StoreId) -> StoreCapabilities {
        self.caps
    }
    async fn list_stores(&self) -> Result<Vec<Store>, ApiError> {
        Ok(self.stores.clone())
    }
    async fn fetch_one(&self, _: StoreId, _: NodeId) -> Result<Node, ApiError> {
        nothing()
    }
    async fn entries(&self, _: StoreId, _: Vec<NodeId>, _: bool) -> Result<Entries, ApiError> {
        nothing()
    }
    async fn child_entries(&self, _: StoreId, _: NodeId) -> Result<Entries, ApiError> {
        nothing()
    }
    async fn all_entries(&self, _: StoreId) -> Result<Entries, ApiError> {
        nothing()
    }
    async fn sync(&self, _: StoreId, _: Vec<(NodeId, Vec<u8>)>, _: bool) -> Result<(Vec<SyncedDoc>, Vec<NodeId>), ApiError> {
        nothing()
    }
    async fn apply(&self, _: StoreId, _: NodeId, _: Vec<u8>, _: &str) -> Result<(), ApiError> {
        Ok(())
    }
    async fn create_node(&self, _: StoreId, _: NodeId, _: NodeInit, _: Place) -> Result<Made, ApiError> {
        Ok(NodeId::new().into())
    }
    async fn create_attachment(&self, _: StoreId, _: NodeId, _: NodeInit) -> Result<Made, ApiError> {
        Ok(NodeId::new().into())
    }
    async fn move_node(&self, _: StoreId, node: NodeId, _: NodeId, _: Place) -> Result<Moved, ApiError> {
        Ok(Moved { node, left_shares: Vec::new(), unsaved: None })
    }
    async fn move_nodes(&self, _: StoreId, _: Vec<NodeId>, _: NodeId, _: Place) -> Result<Vec<Moved>, ApiError> {
        Ok(Vec::new())
    }
    async fn transplant(&self, _: StoreId, _: NodeId, _: StoreId, _: NodeId, _: Place) -> Result<Moved, ApiError> {
        *self.transplanted.lock().unwrap() += 1;
        Ok(Moved { node: NodeId::new(), left_shares: Vec::new(), unsaved: None })
    }
    async fn delete(&self, _: StoreId, _: NodeId) -> Result<Unsaved, ApiError> {
        Ok(None)
    }
    async fn undelete(&self, _: StoreId, _: NodeId) -> Result<Unsaved, ApiError> {
        Ok(None)
    }
    async fn resolve_link(&self, _: StoreId, _: NodeId) -> Result<LinkResolution, ApiError> {
        Ok(LinkResolution::Missing)
    }
    async fn list_deleted(&self, _: StoreId) -> Result<Vec<DeletedNode>, ApiError> {
        nothing()
    }
    async fn list_attachments(&self, _: StoreId, _: NodeId) -> Result<Vec<Node>, ApiError> {
        nothing()
    }
    async fn search(&self, _: &str, stores: Vec<StoreId>, _: bool, _: usize) -> Result<Vec<SearchResultItem>, ApiError> {
        self.searched.lock().unwrap().push(stores.clone());
        Ok(stores
            .into_iter()
            .map(|store_id| SearchResultItem {
                node_id: NodeId::new(),
                store_id,
                score: if self.caps.encrypted { 0.5 } else { 0.9 },
                title: String::new(),
                snippet: String::new(),
                kind: "prose".into(),
                node_type: "document".into(),
                path: String::new(),
                section: Vec::new(),
            })
            .collect())
    }
    /// Each store it is asked for two hits, at even times on the plain
    /// backend and odd ones on the encrypted one, so a merge interleaves
    /// them, and a store sent to the wrong backend shows in the times.
    async fn match_nodes(&self, request: MatchNodesRequest) -> Result<MatchNodesResponse, ApiError> {
        let stores: Vec<StoreId> = request.stores.iter().map(|p| p.store_id).collect();
        let base = if self.caps.encrypted { 1 } else { 0 };
        let mut hits = Vec::new();
        for (i, store_id) in stores.iter().enumerate() {
            for j in 0..2 {
                let time = base + 2 * (2 * i as i64 + j);
                let fields = pimble_crdt::NodeFields { title: format!("t{time}"), ..Default::default() };
                hits.push(MatchHit { store_id: *store_id, entry: fields.into_entry(NodeId::new()), key: pimble_crdt::matching::Key::Time(time) });
            }
        }
        let scanned = stores.iter().map(|&store_id| pimble_rpc::ScannedStore { store_id, epoch: 1, as_of: Default::default() }).collect();
        Ok(MatchNodesResponse { hits, scanned })
    }
    async fn put_blob(&self, _: StoreId, _: NodeId, _: &str, _: &[u8]) -> Result<BlobUrl, ApiError> {
        nothing()
    }
    async fn get_blob(&self, _: StoreId, _: BlobId) -> Result<(String, Vec<u8>), ApiError> {
        nothing()
    }
    async fn publish_presence(&self, _: PresenceFrame, _: &str) -> Result<(), ApiError> {
        Ok(())
    }
    async fn who_am_i(&self) -> Result<(Option<String>, String), ApiError> {
        Ok((None, "fake".into()))
    }
    async fn subscribe(&self, _: StoreId) -> Result<ChangeStream, ApiError> {
        nothing()
    }
}

const ENCRYPTED: StoreCapabilities = StoreCapabilities {
    encrypted: true,
    mounts: false,
    pictures: false,
    sync_links: false,
    semantic_search: false,
    index_rebuild: false,
};

/// A plain backend (the default) and an encrypted one, with two stores
/// each.
fn two() -> (Router, [StoreId; 4]) {
    let ids = [StoreId::new(), StoreId::new(), StoreId::new(), StoreId::new()];
    let mut router = Router::new(fake(StoreCapabilities::SERVER, &ids[..2]));
    let vault = router.add(fake(ENCRYPTED, &ids[2..]));
    router.serve(ids[2], vault);
    router.serve(ids[3], vault);
    (router, ids)
}

#[test]
fn a_transplant_is_one_backend_s_or_refused_with_a_sentence() {
    let (router, [p1, p2, v1, v2]) = two();
    let (node, parent) = (NodeId::new(), NodeId::new());
    block_on(router.transplant(p1, node, p2, parent, Place::Last)).expect("two plain stores of one server");
    block_on(router.transplant(v1, node, v2, parent, Place::Last)).expect("two encrypted stores of one page");
    for (from, to) in [(p1, v1), (v2, p2)] {
        let refused = block_on(router.transplant(from, node, to, parent, Place::Last)).unwrap_err();
        assert_eq!(refused, ApiError::not_available(MIXED_TRANSPLANT_REFUSAL));
    }

    // Two plain stores two servers serve.
    let mut router = Router::new(fake(StoreCapabilities::SERVER, &[p1]));
    let other = router.add(fake(StoreCapabilities::SERVER, &[p2]));
    router.serve(p2, other);
    let refused = block_on(router.transplant(p1, node, p2, parent, Place::Last)).unwrap_err();
    assert_eq!(refused, ApiError::not_available(SPLIT_TRANSPLANT_REFUSAL));
}

#[test]
fn a_transplant_is_gated_on_both_sides() {
    let (router, [p1, p2, ..]) = two();
    router.set_access(p2, Some(StoreAccess::Read));
    let refused = block_on(router.transplant(p1, NodeId::new(), p2, NodeId::new(), Place::Last)).unwrap_err();
    assert_eq!(refused, ApiError::ReadOnly);
}

/// Each store's half of a search goes to the backend that serves it,
/// never the plain stores through the vault's endpoint; hits merge by
/// score.
#[test]
fn a_search_asks_each_backend_for_its_own_stores() {
    let (router, [p1, p2, v1, v2]) = two();
    let hits = block_on(router.search("q", vec![v1, p1, v2, p2], true, 10)).unwrap();
    assert_eq!(hits.iter().map(|h| h.store_id).collect::<Vec<_>>(), vec![p1, p2, v1, v2], "by score, the plain stores' first here");
    let hits = block_on(router.search("q", vec![v1, p1], true, 1)).unwrap();
    assert_eq!(hits.len(), 1, "the limit holds across backends");
}

/// Each backend matches over its own stores, and their hits merge in the
/// match's order by the keys the servers sorted by, cut to the limit.
#[test]
fn a_match_asks_each_backend_for_its_own_stores_and_merges_in_order() {
    let (router, [p1, _, v1, _]) = two();
    let source = |limit, descending| pimble_core::metanode::Source {
        query: Query::Match { within: None, all: Vec::new(), order: Default::default(), descending, limit },
        ..Default::default()
    };
    let request = |limit, descending| MatchNodesRequest {
        stores: vec![MatchPlace { store_id: v1, under: None }, MatchPlace { store_id: p1, under: None }],
        source: source(limit, descending),
        skip: Vec::new(),
        today: chrono::NaiveDate::from_ymd_opt(2026, 11, 4).unwrap(),
    };
    let titles = |answer: &MatchNodesResponse| answer.hits.iter().map(|h| h.entry.metadata.title.clone()).collect::<Vec<_>>();

    let answer = block_on(router.match_nodes(request(3, false))).unwrap();
    assert_eq!(titles(&answer), vec!["t0", "t1", "t2"], "interleaved by key across backends, cut to the limit");
    assert_eq!(answer.scanned.iter().map(|s| s.store_id).collect::<Vec<_>>(), vec![v1, p1]);
    let answer = block_on(router.match_nodes(request(50, true))).unwrap();
    assert_eq!(titles(&answer), vec!["t3", "t2", "t1", "t0"]);
}

#[test]
fn the_gate_refuses_what_the_account_may_not_change() {
    let (router, [p1, ..]) = two();
    assert!(router.gate(p1, Write::Structure).is_ok(), "nothing known refuses nothing");
    router.set_access(p1, Some(StoreAccess::Read));
    for write in [Write::Structure, Write::Discussion, Write::Content] {
        assert_eq!(router.gate(p1, write).unwrap_err(), ApiError::ReadOnly);
    }
    router.set_access(p1, Some(StoreAccess::Comment));
    assert_eq!(router.gate(p1, Write::Structure).unwrap_err(), ApiError::CommentOnly);
    assert!(router.gate(p1, Write::Discussion).is_ok());
    assert!(router.gate(p1, Write::Content).is_ok(), "the backend judges whose document an edit is of");
    let discussion = NodeInit { node_type: node_types::DISCUSSION.into(), ..Default::default() };
    block_on(router.create_attachment(p1, NodeId::new(), discussion)).expect("a commenter starts a discussion");
    assert_eq!(block_on(router.create_attachment(p1, NodeId::new(), NodeInit::default())).unwrap_err(), ApiError::CommentOnly);
}

#[test]
fn a_store_whose_owner_is_away_takes_only_what_is_on_screen() {
    let (router, [_, _, v1, _]) = two();
    let mut row = Store::new_local("Recipes", std::path::PathBuf::new());
    row.id = v1;
    row.root_node_id = NodeId(v1.0);
    router.set_away(v1, Some(row));
    let away = ApiError::OwnerOffline { sentence: OWNER_OFFLINE_REFUSAL.into() };
    assert_eq!(block_on(router.create_node(v1, NodeId::new(), NodeInit::default(), Place::Last)).unwrap_err(), away);
    assert_eq!(block_on(router.delete(v1, NodeId::new())).unwrap_err(), away);
    block_on(router.apply(v1, NodeId::new(), Vec::new(), "c")).expect("an edit on screen goes to the backend to keep");

    // Not held anywhere: the placeholder root is an empty folder.
    let root = NodeId(v1.0);
    let folder = block_on(router.fetch_one(v1, root)).unwrap();
    assert_eq!((folder.metadata.title.as_str(), folder.access), ("Recipes", StoreAccess::Read));
    assert!(block_on(router.list_deleted(v1)).unwrap().is_empty());
    assert!(block_on(router.fetch_one(v1, NodeId::new())).is_err(), "only the placeholder answers");

    // The same as entries: the placeholder root lists nothing, and named
    // with others answers as the empty folder alone, to be read, as of
    // nothing, so whatever its server answers later is newer.
    let listed = block_on(router.child_entries(v1, root)).expect("an away store's root lists empty");
    assert_eq!((listed.store, listed.entries.len(), listed.as_of), (v1, 0, pimble_core::EntryVersion::default()));
    let named = block_on(router.entries(v1, vec![NodeId::new(), root], false)).expect("the placeholder root is an entry");
    assert_eq!(named.entries.iter().map(|e| e.id).collect::<Vec<_>>(), vec![root]);
    let folder = &named.entries[0];
    assert_eq!((folder.metadata.title.as_str(), folder.node_type.as_str()), ("Recipes", pimble_core::node_types::FOLDER));
    assert_eq!(folder.judged.map(|j| (j.access, j.as_of)), Some((StoreAccess::Read, pimble_core::EntryVersion::default())));
    assert!(block_on(router.child_entries(v1, NodeId::new())).is_err(), "only the placeholder root lists empty");
    assert!(block_on(router.entries(v1, vec![NodeId::new()], false)).is_err(), "only the placeholder root answers");

    router.set_away(v1, None);
    block_on(router.create_node(v1, NodeId::new(), NodeInit::default(), Place::Last)).expect("back");
}

#[test]
fn the_stores_are_every_backend_s_once() {
    let (router, ids) = two();
    let listed = block_on(router.list_stores()).unwrap();
    assert_eq!(listed.iter().map(|s| s.id).collect::<Vec<_>>(), ids.to_vec());
    assert_eq!(router.capabilities(ids[2]), ENCRYPTED);
    assert_eq!(router.capabilities(ids[0]), StoreCapabilities::SERVER);
}
