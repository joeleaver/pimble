//! The API over a Pimble server's JSON-RPC (`pimble_client::PimbleClient`),
//! native and in the browser. How a connection is made and remade is the
//! caller's ([`Connector`]): the desktop's processes join or start the local
//! server (`pimble_server::local`), the browser mints a token first. Every
//! call asks the connector for a live client, so a server that went away is
//! reconnected to on the next call, and a subscription that ended with the
//! old connection is made again by the API above.

use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine as _;
use futures::StreamExt;
use pimble_client::PimbleClient;
use pimble_core::{BlobId, BlobUrl, DeletedNode, LinkResolution, MountRef, MountState, Node, NodeId, Place, Store, StoreId};
use pimble_rpc::{CreateMountRequest, CreateNodeResponse, EditOperation, MatchNodesRequest, MatchNodesResponse, PresenceFrame, SearchResultItem, StorePeople, WhoCanOpenResponse};

use crate::backend::{Backend, ChangeStream, Entries, Made, MaybeSend, MaybeSync, Moved, NodeInit, PresenceStream, StoreChange, SyncedDoc, Unsaved};
use crate::ApiError;

/// `createNode`'s and `createAttachment`'s answer, as the API has it.
fn made(answer: CreateNodeResponse) -> Made {
    Made { node: answer.node_id, unsaved: answer.unsaved }
}

/// How the RPC backend gets a live client.
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
pub trait Connector: MaybeSend + MaybeSync {
    /// A connected client: the one held, or a new connection when it closed.
    async fn client(&self) -> Result<Arc<PimbleClient>, ApiError>;

    /// A call about `store` was refused because the store holds changes
    /// from a newer Pimble than this client reads (`-32012`,
    /// docs/FORMAT_GATE_CONTRACT.md section 5): an app says so over the
    /// store's panes. Told once per refused call, whatever the caller then
    /// does with the error; nothing by default.
    fn update_required(&self, store: StoreId) {
        let _ = store;
    }
}

/// A connection made once, by someone else (a test, a page that owns its
/// own reconnect loop). It is not remade here.
pub struct Connected(pub Arc<PimbleClient>);

#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
impl Connector for Connected {
    async fn client(&self) -> Result<Arc<PimbleClient>, ApiError> {
        Ok(self.0.clone())
    }
}

pub struct RpcBackend {
    connector: Box<dyn Connector>,
}

impl RpcBackend {
    pub fn new(connector: impl Connector + 'static) -> Self {
        Self { connector: Box::new(connector) }
    }

    /// Over a client that is already connected.
    pub fn over(client: PimbleClient) -> Self {
        Self::new(Connected(Arc::new(client)))
    }

    async fn client(&self) -> Result<Arc<PimbleClient>, ApiError> {
        self.connector.client().await
    }
}

impl RpcBackend {
    /// A client error as the API says it; a call that failed because the
    /// connection went is `Offline`, whatever words the transport used. A
    /// format refusal that names its store is told to the connector
    /// ([`Connector::update_required`]).
    fn err(&self, client: &PimbleClient, e: pimble_client::ClientError) -> ApiError {
        match ApiError::from(e) {
            ApiError::Failed { .. } if !client.is_connected() => {
                ApiError::Offline { sentence: "The connection to Pimble's server closed during the call; try again.".into() }
            }
            ApiError::UpdateRequired { store: Some(store) } => {
                self.connector.update_required(store);
                ApiError::UpdateRequired { store: Some(store) }
            }
            other => other,
        }
    }

    /// A client error about one document: a message too big to send names the
    /// document and says what to do (docs/DRAWING_CONTRACT.md "Large canvases").
    fn err_at(&self, client: &PimbleClient, e: pimble_client::ClientError, store: StoreId, node: NodeId) -> ApiError {
        if e.is_too_big() && !e.to_string().contains("pimble:") {
            return ApiError::Failed { sentence: pimble_client::too_big_sentence(store, node) };
        }
        self.err(client, e)
    }
}

fn entries_of(answer: pimble_rpc::EntriesResponse) -> Entries {
    Entries { store: answer.store_id, epoch: answer.epoch, as_of: answer.as_of, entries: answer.entries }
}

#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
impl Backend for RpcBackend {
    async fn list_stores(&self) -> Result<Vec<Store>, ApiError> {
        let c = self.client().await?;
        c.list_stores().await.map_err(|e| self.err(&c, e))
    }

    async fn fetch_one(&self, store: StoreId, node: NodeId) -> Result<Node, ApiError> {
        let c = self.client().await?;
        c.get_node(store, node).await.map_err(|e| self.err_at(&c, e, store, node))
    }

    async fn entries(&self, store: StoreId, nodes: Vec<NodeId>, include_deleted: bool) -> Result<Entries, ApiError> {
        let c = self.client().await?;
        c.get_entries(store, nodes, include_deleted).await.map(entries_of).map_err(|e| self.err(&c, e))
    }

    async fn child_entries(&self, store: StoreId, node: NodeId) -> Result<Entries, ApiError> {
        let c = self.client().await?;
        c.list_entries(store, node).await.map(entries_of).map_err(|e| self.err(&c, e))
    }

    async fn all_entries(&self, store: StoreId) -> Result<Entries, ApiError> {
        let c = self.client().await?;
        c.all_entries(store).await.map(entries_of).map_err(|e| self.err(&c, e))
    }

    async fn match_nodes(&self, request: MatchNodesRequest) -> Result<MatchNodesResponse, ApiError> {
        let c = self.client().await?;
        c.match_nodes(request).await.map_err(|e| self.err(&c, e))
    }

    async fn sync(&self, store: StoreId, have: Vec<(NodeId, Vec<u8>)>, list_unknown: bool) -> Result<(Vec<SyncedDoc>, Vec<NodeId>), ApiError> {
        let c = self.client().await?;
        let (docs, unknown) = c.sync_nodes(store, &have, list_unknown).await.map_err(|e| self.err(&c, e))?;
        Ok((docs.into_iter().map(|(node, diff, state_vector)| SyncedDoc { node, diff, state_vector }).collect(), unknown))
    }

    async fn apply(&self, store: StoreId, node: NodeId, update: Vec<u8>, client_id: &str) -> Result<(), ApiError> {
        let c = self.client().await?;
        let changes = base64::engine::general_purpose::STANDARD.encode(update);
        c.apply_edit(store, node, client_id, EditOperation::IncrementalChanges { changes }).await.map_err(|e| self.err_at(&c, e, store, node))
    }

    async fn create_node(&self, store: StoreId, parent: NodeId, init: NodeInit, place: Place) -> Result<Made, ApiError> {
        let c = self.client().await?;
        c.create_node_with(store, Some(parent), init.node_type, init.title, init.content, init.custom.into_iter().collect(), place)
            .await
            .map(made)
            .map_err(|e| self.err(&c, e))
    }

    async fn create_attachment(&self, store: StoreId, host: NodeId, init: NodeInit) -> Result<Made, ApiError> {
        let c = self.client().await?;
        c.create_attachment(store, host, init.node_type, init.title, init.content, init.custom.into_iter().collect())
            .await
            .map(made)
            .map_err(|e| self.err(&c, e))
    }

    async fn move_node(&self, store: StoreId, node: NodeId, parent: NodeId, place: Place) -> Result<Moved, ApiError> {
        let c = self.client().await?;
        let r = c.move_node(store, node, parent, place).await.map_err(|e| self.err(&c, e))?;
        Ok(Moved { node: r.node_id, left_shares: r.left_shares, unsaved: r.unsaved })
    }

    async fn move_nodes(&self, store: StoreId, nodes: Vec<NodeId>, parent: NodeId, place: Place) -> Result<Vec<Moved>, ApiError> {
        let c = self.client().await?;
        let r = c.move_nodes(store, nodes, parent, place).await.map_err(|e| self.err(&c, e))?;
        Ok(r.moved.into_iter().map(|m| Moved { node: m.node_id, left_shares: m.left_shares, unsaved: m.unsaved }).collect())
    }

    async fn transplant(&self, from: StoreId, node: NodeId, to: StoreId, parent: NodeId, place: Place) -> Result<Moved, ApiError> {
        let c = self.client().await?;
        let r = c.transplant_node(from, node, to, parent, place).await.map_err(|e| self.err(&c, e))?;
        Ok(Moved { node: r.node_id, left_shares: r.left_shares, unsaved: r.unsaved })
    }

    async fn delete(&self, store: StoreId, node: NodeId) -> Result<Unsaved, ApiError> {
        let c = self.client().await?;
        c.delete_node(store, node).await.map_err(|e| self.err(&c, e))
    }

    async fn undelete(&self, store: StoreId, node: NodeId) -> Result<Unsaved, ApiError> {
        let c = self.client().await?;
        c.undelete_node(store, node).await.map_err(|e| self.err(&c, e))
    }

    async fn resolve_link(&self, store: StoreId, node: NodeId) -> Result<LinkResolution, ApiError> {
        let c = self.client().await?;
        c.resolve_link(store, node).await.map_err(|e| self.err(&c, e))
    }

    async fn list_deleted(&self, store: StoreId) -> Result<Vec<DeletedNode>, ApiError> {
        let c = self.client().await?;
        c.list_deleted(store).await.map_err(|e| self.err(&c, e))
    }

    async fn list_attachments(&self, store: StoreId, host: NodeId) -> Result<Vec<Node>, ApiError> {
        let c = self.client().await?;
        c.list_attachments(store, host).await.map_err(|e| self.err(&c, e))
    }

    async fn list_discussions(&self, store: StoreId) -> Result<Vec<Node>, ApiError> {
        let c = self.client().await?;
        c.list_discussions(store).await.map_err(|e| self.err(&c, e))
    }

    async fn search(&self, query: &str, stores: Vec<StoreId>, semantic: bool, limit: usize) -> Result<Vec<SearchResultItem>, ApiError> {
        let c = self.client().await?;
        c.search(query, stores, semantic, limit).await.map_err(|e| self.err(&c, e))
    }

    async fn backlinks(&self, store: StoreId, node: NodeId) -> Result<Vec<NodeId>, ApiError> {
        let c = self.client().await?;
        c.backlinks(store, node).await.map_err(|e| self.err(&c, e))
    }

    async fn put_blob(&self, store: StoreId, node: NodeId, mime: &str, bytes: &[u8]) -> Result<BlobUrl, ApiError> {
        let c = self.client().await?;
        c.put_blob(store, node, mime, bytes).await.map_err(|e| self.err(&c, e))
    }

    async fn get_blob(&self, store: StoreId, blob: BlobId) -> Result<(String, Vec<u8>), ApiError> {
        let c = self.client().await?;
        c.get_blob(store, blob).await.map_err(|e| self.err(&c, e))
    }

    async fn publish_presence(&self, frame: PresenceFrame, client_id: &str) -> Result<(), ApiError> {
        let c = self.client().await?;
        c.publish_presence(frame, client_id).await.map_err(|e| self.err(&c, e))
    }

    async fn who_am_i(&self) -> Result<(Option<String>, String), ApiError> {
        let c = self.client().await?;
        c.who_am_i().await.map_err(|e| self.err(&c, e))
    }

    async fn subscribe(&self, store: StoreId) -> Result<ChangeStream, ApiError> {
        let c = self.client().await?;
        let sub = c.subscribe_store_changes(store).await.map_err(|e| self.err(&c, e))?;
        // A notification that does not parse is skipped: the next one, or the
        // reconcile after a resubscribe, brings the document along anyway.
        let b64 = base64::engine::general_purpose::STANDARD;
        let stream = sub.filter_map(move |item| {
            let change = match item {
                Ok(n) => Some(StoreChange {
                    store: n.store_id,
                    update: n.update.as_deref().and_then(|u| b64.decode(u).ok()),
                    kind: n.change_kind,
                    source: n.source_client_id,
                    entry: n.entry,
                    at: n.at,
                }),
                Err(e) => {
                    tracing::debug!("a change notification did not parse: {e}");
                    None
                }
            };
            futures::future::ready(change)
        });
        Ok(Box::pin(stream))
    }

    async fn presence(&self, store: StoreId, client_id: &str) -> Result<(Vec<PresenceFrame>, PresenceStream), ApiError> {
        let c = self.client().await?;
        let sub = c.subscribe_presence(store, client_id).await.map_err(|e| self.err(&c, e))?;
        // Subscribed first, so a frame sent between the two is heard by one
        // of them; the frames held now leave out this client's own.
        let mine = client_id.to_string();
        let now: Vec<PresenceFrame> = c.get_presence(store).await.unwrap_or_default().into_iter().filter(|f| f.client() != mine).collect();
        let stream = sub.filter_map(move |item| {
            futures::future::ready(match item {
                Ok(frame) if frame.client() != mine => Some(frame),
                Ok(_) => None,
                Err(e) => {
                    tracing::debug!("a presence frame did not parse: {e}");
                    None
                }
            })
        });
        Ok((now, Box::pin(stream)))
    }

    async fn people(&self, store: StoreId) -> Result<StorePeople, ApiError> {
        let c = self.client().await?;
        c.cloud_people(store).await.map_err(|e| self.err(&c, e))
    }

    async fn who_can_open(&self, store: StoreId, node: NodeId) -> Result<WhoCanOpenResponse, ApiError> {
        let c = self.client().await?;
        c.who_can_open(store, node).await.map_err(|e| self.err_at(&c, e, store, node))
    }

    async fn create_mount(&self, store: StoreId, parent: NodeId, source_store: StoreId, source_node: NodeId, title: Option<String>) -> Result<(Made, MountRef), ApiError> {
        let c = self.client().await?;
        let request = CreateMountRequest { store_id: store, parent_id: parent, source_store_id: source_store, source_node_id: source_node, title };
        let m = c.make_mount(request).await.map_err(|e| self.err(&c, e))?;
        Ok((Made { node: m.node_id, unsaved: m.unsaved }, m.mount_ref))
    }

    async fn mount_state(&self, store: StoreId, node: NodeId) -> Result<(MountState, MountRef), ApiError> {
        let c = self.client().await?;
        c.get_mount_state(store, node).await.map_err(|e| self.err(&c, e))
    }
}
