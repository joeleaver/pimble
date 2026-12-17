//! The stack every test runs against, the counting backend, and waiting
//! for changes to arrive.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::channel::oneshot;
use futures::stream::AbortHandle;
use pimble_api::backend::{ChangeStream, SyncedDoc};
use pimble_api::rpc::RpcBackend;
use pimble_api::{ApiError, Backend, Change, Entries, Made, Moved, NodeInit, Pimble, Unsaved};
use pimble_client::PimbleClient;
use pimble_core::{BlobId, BlobUrl, DeletedNode, LinkResolution, Node, NodeId, Place, Store, StoreId};
use pimble_host::Disk;
use pimble_rpc::{MatchNodesRequest, MatchNodesResponse, PresenceFrame, SearchResultItem};
use pimble_server::{PimbleServer, ServerConfig};

pub(crate) struct Stack {
    pub(crate) server: PimbleServer,
    pub(crate) dir: tempfile::TempDir,
    pub(crate) url: String,
    pub(crate) service: PimbleClient,
}

pub(crate) async fn stack() -> Stack {
    stack_on(Disk::default()).await
}

/// [`stack`], its stores on `disk`.
pub(crate) async fn stack_on(disk: Disk) -> Stack {
    let dir = tempfile::tempdir().unwrap();
    let mut server = PimbleServer::with_config(ServerConfig { disk, ..ServerConfig::in_dir(dir.path()) });
    server.start().await.expect("server starts");
    let url = format!("http://{}", server.addr());
    let service = PimbleClient::connect(&url).await.expect("service connects");
    Stack { server, dir, url, service }
}

/// The RPC backend, counting what it asks the server for, and able to end
/// its subscriptions as a dropped connection would.
pub(crate) struct Counting {
    inner: RpcBackend,
    fetches: Arc<AtomicUsize>,
    applies: Arc<AtomicUsize>,
    subs: Arc<Mutex<Vec<AbortHandle>>>,
    held_fetch: Arc<Mutex<Option<HeldFetch>>>,
    refuse_subscriptions: Arc<AtomicBool>,
}

/// The next fetch, held after the server answered it: it says so on
/// `fetched` and answers once `go` is sent.
pub(crate) struct HeldFetch {
    fetched: oneshot::Sender<()>,
    go: oneshot::Receiver<()>,
}

#[derive(Clone)]
pub(crate) struct Counts {
    fetches: Arc<AtomicUsize>,
    applies: Arc<AtomicUsize>,
    subs: Arc<Mutex<Vec<AbortHandle>>>,
    held_fetch: Arc<Mutex<Option<HeldFetch>>>,
    refuse_subscriptions: Arc<AtomicBool>,
}

impl Counts {
    pub(crate) fn fetches(&self) -> usize {
        self.fetches.load(Ordering::SeqCst)
    }
    pub(crate) fn applies(&self) -> usize {
        self.applies.load(Ordering::SeqCst)
    }
    /// Hold the next `fetch_one` after the server answered it, as a slow
    /// connection would: answers the signal that it was answered, and the
    /// sender that lets it go on.
    pub(crate) fn hold_next_fetch(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (fetched, fetched_rx) = oneshot::channel();
        let (go_tx, go) = oneshot::channel();
        *self.held_fetch.lock().unwrap() = Some(HeldFetch { fetched, go });
        (fetched_rx, go_tx)
    }

    /// Refuse every subscription from now on (or no longer), as a server
    /// that answers reads but cannot take a subscription does.
    pub(crate) fn refuse_subscriptions(&self, refuse: bool) {
        self.refuse_subscriptions.store(refuse, Ordering::SeqCst);
    }

    /// End every subscription, as a connection that went away ends them.
    pub(crate) fn cut(&self) {
        for h in self.subs.lock().unwrap().drain(..) {
            h.abort();
        }
    }
}

pub(crate) fn counting(client: PimbleClient) -> (Counting, Counts) {
    let counts = Counts { fetches: Default::default(), applies: Default::default(), subs: Default::default(), held_fetch: Default::default(), refuse_subscriptions: Default::default() };
    let backend = Counting {
        inner: RpcBackend::over(client),
        fetches: counts.fetches.clone(),
        applies: counts.applies.clone(),
        subs: counts.subs.clone(),
        held_fetch: counts.held_fetch.clone(),
        refuse_subscriptions: counts.refuse_subscriptions.clone(),
    };
    (backend, counts)
}

#[async_trait]
impl Backend for Counting {
    async fn list_stores(&self) -> Result<Vec<Store>, ApiError> {
        self.inner.list_stores().await
    }
    async fn fetch_one(&self, store: StoreId, node: NodeId) -> Result<Node, ApiError> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        let answer = self.inner.fetch_one(store, node).await;
        let held = self.held_fetch.lock().unwrap().take();
        if let Some(HeldFetch { fetched, go }) = held {
            let _ = fetched.send(());
            let _ = go.await;
        }
        answer
    }
    async fn entries(&self, store: StoreId, nodes: Vec<NodeId>, include_deleted: bool) -> Result<Entries, ApiError> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        self.inner.entries(store, nodes, include_deleted).await
    }
    async fn child_entries(&self, store: StoreId, node: NodeId) -> Result<Entries, ApiError> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        self.inner.child_entries(store, node).await
    }
    async fn all_entries(&self, store: StoreId) -> Result<Entries, ApiError> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        self.inner.all_entries(store).await
    }
    async fn sync(&self, store: StoreId, have: Vec<(NodeId, Vec<u8>)>, list_unknown: bool) -> Result<(Vec<SyncedDoc>, Vec<NodeId>), ApiError> {
        self.inner.sync(store, have, list_unknown).await
    }
    async fn apply(&self, store: StoreId, node: NodeId, update: Vec<u8>, client_id: &str) -> Result<(), ApiError> {
        self.applies.fetch_add(1, Ordering::SeqCst);
        self.inner.apply(store, node, update, client_id).await
    }
    async fn create_node(&self, store: StoreId, parent: NodeId, init: NodeInit, place: Place) -> Result<Made, ApiError> {
        self.inner.create_node(store, parent, init, place).await
    }
    async fn create_attachment(&self, store: StoreId, host: NodeId, init: NodeInit) -> Result<Made, ApiError> {
        self.inner.create_attachment(store, host, init).await
    }
    async fn move_node(&self, store: StoreId, node: NodeId, parent: NodeId, place: Place) -> Result<Moved, ApiError> {
        self.inner.move_node(store, node, parent, place).await
    }
    async fn move_nodes(&self, store: StoreId, nodes: Vec<NodeId>, parent: NodeId, place: Place) -> Result<Vec<Moved>, ApiError> {
        self.inner.move_nodes(store, nodes, parent, place).await
    }
    async fn transplant(&self, from: StoreId, node: NodeId, to: StoreId, parent: NodeId, place: Place) -> Result<Moved, ApiError> {
        self.inner.transplant(from, node, to, parent, place).await
    }
    async fn delete(&self, store: StoreId, node: NodeId) -> Result<Unsaved, ApiError> {
        self.inner.delete(store, node).await
    }
    async fn undelete(&self, store: StoreId, node: NodeId) -> Result<Unsaved, ApiError> {
        self.inner.undelete(store, node).await
    }
    async fn resolve_link(&self, store: StoreId, node: NodeId) -> Result<LinkResolution, ApiError> {
        self.inner.resolve_link(store, node).await
    }
    async fn list_deleted(&self, store: StoreId) -> Result<Vec<DeletedNode>, ApiError> {
        self.inner.list_deleted(store).await
    }
    async fn list_attachments(&self, store: StoreId, host: NodeId) -> Result<Vec<Node>, ApiError> {
        self.inner.list_attachments(store, host).await
    }
    async fn search(&self, query: &str, stores: Vec<StoreId>, semantic: bool, limit: usize) -> Result<Vec<SearchResultItem>, ApiError> {
        self.inner.search(query, stores, semantic, limit).await
    }
    async fn match_nodes(&self, request: MatchNodesRequest) -> Result<MatchNodesResponse, ApiError> {
        self.inner.match_nodes(request).await
    }
    async fn backlinks(&self, store: StoreId, node: NodeId) -> Result<Vec<NodeId>, ApiError> {
        self.inner.backlinks(store, node).await
    }
    async fn put_blob(&self, store: StoreId, node: NodeId, mime: &str, bytes: &[u8]) -> Result<BlobUrl, ApiError> {
        self.inner.put_blob(store, node, mime, bytes).await
    }
    async fn get_blob(&self, store: StoreId, blob: BlobId) -> Result<(String, Vec<u8>), ApiError> {
        self.inner.get_blob(store, blob).await
    }
    async fn publish_presence(&self, frame: PresenceFrame, client_id: &str) -> Result<(), ApiError> {
        self.inner.publish_presence(frame, client_id).await
    }
    async fn who_am_i(&self) -> Result<(Option<String>, String), ApiError> {
        self.inner.who_am_i().await
    }
    async fn subscribe(&self, store: StoreId) -> Result<ChangeStream, ApiError> {
        if self.refuse_subscriptions.load(Ordering::SeqCst) {
            return Err(ApiError::Offline { sentence: "subscriptions refused by the test".into() });
        }
        let stream = self.inner.subscribe(store).await?;
        let (stream, handle) = futures::stream::abortable(stream);
        self.subs.lock().unwrap().push(handle);
        Ok(Box::pin(stream))
    }
}

pub(crate) async fn api(stack: &Stack) -> (Pimble, Counts) {
    let client = PimbleClient::connect(&stack.url).await.expect("connects");
    let (backend, counts) = counting(client);
    (Pimble::new(backend, "test:api"), counts)
}

/// Wait for `api` to hear a change about `node`.
pub(crate) async fn heard(api: &Pimble, node: NodeId) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match api.next_change().await {
                Some(Change::Store(c)) if pimble_api::backend::document_of(&c.kind) == Some(node) => return,
                Some(_) => continue,
                None => panic!("nothing is subscribed"),
            }
        }
    })
    .await
    .expect("the change arrives");
}

/// Wait until `api` has heard a change of every kind `wanted` names, and
/// answer the rows and lists they touched, as a client shows them.
pub(crate) async fn heard_all(api: &Pimble, store: StoreId, mut wanted: Vec<fn(&pimble_rpc::StoreChangeKind) -> bool>) -> pimble_api::Affected {
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut affected = pimble_api::Affected::default();
        while !wanted.is_empty() {
            match api.next_change().await {
                Some(Change::Store(c)) if c.store == store => {
                    affected = affected.and(pimble_api::Affected::of(&c.kind));
                    wanted.retain(|w| !w(&c.kind));
                }
                Some(_) => continue,
                None => panic!("nothing is subscribed"),
            }
        }
        affected
    })
    .await
    .expect("the changes arrive")
}
