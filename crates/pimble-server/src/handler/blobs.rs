//! Pictures (docs/IMAGES_CONTRACT.md): who may put and read a blob, and the
//! reads and writes behind both ways of moving one, the blob frames
//! (`pimble_rpc::dispatch::blobs`, "The binary blob path") and the JSON
//! methods `getBlob`/`putBlob` older clients use. Both ways reach the same
//! judgement and the same ranged read here.

use std::collections::HashSet;

use base64::Engine;

use http::Extensions;
use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::{BlobId, BlobUrl, NodeId, StoreId, MAX_LINK_HOPS};
use pimble_rpc::blob_frame::PutBlobChunk;
use pimble_rpc::dispatch::blobs::{BlobApi, BlobRead};
use pimble_rpc::dispatch::async_trait;
use pimble_rpc::{to_rpc_error, GetBlobRequest, GetBlobResponse, HaveBlobsRequest, HaveBlobsResponse, PutBlobRequest, PutBlobResponse, BLOB_CHUNK_BYTES, BLOB_NOT_HERE};
use pimble_store::BlobStore;
use tracing::debug;

use super::reach::{require_in_scope, write_refusal, Reach};
use super::RpcHandler;
use crate::principal::{authorize, no_grant_for_document_error, principal_of, Access, Principal};

impl RpcHandler {
    /// Where a picture for `node_id`'s text is kept, once `principal` is
    /// found to be allowed to write that node: the judgement `applyEdit` on
    /// the node gets (the caller's role, a member's scope, how this device
    /// holds the store). A mount has no text of its own, so a picture put
    /// for one is put for its source node, in the source store, judged
    /// there; the answer names the store the blob lands in.
    async fn blob_target_for_write(&self, principal: &Principal, store_id: StoreId, node_id: NodeId) -> Result<(StoreId, BlobStore), ErrorObjectOwned> {
        let (mut store_id, mut node_id) = (store_id, node_id);
        // A mount may show a mount; a cycle is refused at `createMount`, and
        // this gives up long before one could matter.
        for _ in 0..MAX_LINK_HOPS {
            authorize(principal, store_id, Access::Write)?;
            self.reject_if_vault(store_id).await?;
            let manager = self.store_manager.read().await;
            require_in_scope(&Reach::of(&manager, principal, store_id), node_id, Access::Write)?;
            if let Some(mount_ref) = manager.mount_of(store_id, node_id).map_err(to_rpc_error)? {
                if !manager.is_open(mount_ref.source_store) {
                    return Err(to_rpc_error("This mount's store is not open here, so a picture cannot be added to it."));
                }
                (store_id, node_id) = (mount_ref.source_store, mount_ref.source_node);
                continue;
            }
            if manager.write_refused(store_id, &[node_id]) {
                return Err(write_refusal(&manager, store_id, &[node_id]));
            }
            return Ok((store_id, manager.blobs(store_id).map_err(to_rpc_error)?));
        }
        Err(to_rpc_error("This mount leads through too many mounts to add a picture to."))
    }

    /// The blobs of `store_id`, once `principal` is found to be allowed to
    /// read them, and which of `ids` it may: all of them for the operator and
    /// whole-store readers; for a share's member, those a document it may
    /// read names (docs/IMAGES_CONTRACT.md "Who may read a blob": tombstones
    /// count, so "Put Back" brings a picture back with its text).
    pub(super) async fn blobs_for_read(&self, principal: &Principal, store_id: StoreId, ids: &[BlobId]) -> Result<(BlobStore, HashSet<BlobId>), ErrorObjectOwned> {
        authorize(principal, store_id, Access::Read)?;
        self.reject_if_vault(store_id).await?;
        let (blobs, reach) = {
            let manager = self.store_manager.read().await;
            (manager.blobs(store_id).map_err(to_rpc_error)?, Reach::of(&manager, principal, store_id))
        };
        let readable = match reach {
            None => ids.iter().copied().collect(),
            Some(reach) => self.readable_pictures(store_id, &reach.readable, ids).await,
        };
        Ok((blobs, readable))
    }

    /// At most `max` bytes of a picture from `request.offset`, read from the
    /// file's range alone (`BlobStore::read_chunk`, which checks the hash at
    /// offset 0).
    pub(super) async fn read_blob_chunk(&self, principal: &Principal, request: GetBlobRequest, max: usize) -> Result<BlobRead, ErrorObjectOwned> {
        let (blobs, readable) = self.blobs_for_read(principal, request.store_id, &[request.blob_id]).await?;
        if !readable.contains(&request.blob_id) {
            return Err(no_grant_for_document_error());
        }
        let chunk = blobs
            .read_chunk(request.blob_id, request.offset, max)
            .await
            .map_err(to_rpc_error)?
            .ok_or_else(|| to_rpc_error(BLOB_NOT_HERE))?;
        Ok(BlobRead { mime: chunk.mime.to_string(), offset: chunk.offset, total: chunk.total, bytes: chunk.bytes })
    }

    /// Keep a picture, or one chunk of it, put for `chunk.node_id`'s text.
    pub(super) async fn write_blob_chunk(&self, principal: &Principal, chunk: PutBlobChunk, bytes: Vec<u8>) -> Result<PutBlobResponse, ErrorObjectOwned> {
        authorize(principal, chunk.store_id, Access::Write)?;
        self.reject_if_vault(chunk.store_id).await?;
        let (store_id, blobs) = self.blob_target_for_write(principal, chunk.store_id, chunk.node_id).await?;
        let len = bytes.len() as u64;

        // A copy (`copy_of`) keeps the id it was minted with elsewhere; a
        // copy whose store is not the node's (through a mount) is refused,
        // since the id would then name a picture in the wrong store.
        if chunk.copy_of.is_some() && store_id != chunk.store_id {
            return Err(to_rpc_error("A picture is copied only into the store it was made in."));
        }
        // The whole picture in one message is written in one step; anything
        // else is a chunk of an upload the store assembles and only names
        // once it is whole.
        let (id, received, complete) = if chunk.blob_id.is_none() && chunk.offset == 0 && chunk.total == len {
            let id = match chunk.copy_of {
                Some(id) => {
                    blobs.put_as(id, &chunk.mime, bytes).await.map_err(to_rpc_error)?;
                    id
                }
                None => blobs.put(&chunk.mime, bytes).await.map_err(to_rpc_error)?,
            };
            (id, len, true)
        } else {
            let copy_of = chunk.copy_of.filter(|_| chunk.blob_id.is_none());
            let upload = blobs
                .upload_chunk_as(chunk.blob_id, copy_of, &chunk.mime, chunk.total, chunk.offset, bytes)
                .await
                .map_err(to_rpc_error)?;
            (upload.id, upload.received, upload.complete)
        };
        if complete {
            debug!("Stored blob {} ({} bytes, {}) in store {}", id, received, chunk.mime, store_id);
        }
        Ok(PutBlobResponse { url: BlobUrl::new(store_id, id), received, complete })
    }

    pub(super) async fn handle_put_blob(
        &self,
        ext: &Extensions,
        request: PutBlobRequest,
    ) -> Result<PutBlobResponse, ErrorObjectOwned> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&request.bytes)
            .map_err(|e| to_rpc_error(format!("Invalid base64: {}", e)))?;
        let total = request.total.unwrap_or(bytes.len() as u64);
        let chunk = PutBlobChunk {
            store_id: request.store_id,
            node_id: request.node_id,
            mime: request.mime,
            offset: request.offset,
            total,
            blob_id: request.blob_id,
            copy_of: request.copy_of,
        };
        self.write_blob_chunk(&principal_of(ext), chunk, bytes).await
    }

    pub(super) async fn handle_get_blob(
        &self,
        ext: &Extensions,
        request: GetBlobRequest,
    ) -> Result<GetBlobResponse, ErrorObjectOwned> {
        // Clients from before the binary blob path: the same ranged read,
        // base64 (docs/IMAGES_CONTRACT.md "The binary blob path").
        let read = self.read_blob_chunk(&principal_of(ext), request, BLOB_CHUNK_BYTES).await?;
        Ok(GetBlobResponse {
            mime: read.mime,
            bytes: base64::engine::general_purpose::STANDARD.encode(&read.bytes),
            offset: read.offset,
            total: read.total,
        })
    }

    pub(super) async fn handle_have_blobs(
        &self,
        ext: &Extensions,
        request: HaveBlobsRequest,
    ) -> Result<HaveBlobsResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        // A picture this principal may not read is not reported missing:
        // whether a store holds one says nothing to someone who cannot read
        // it, and nobody should be asked to send it.
        let (blobs, readable) = self.blobs_for_read(&principal, request.store_id, &request.ids).await?;
        let asked: Vec<BlobId> = request.ids.iter().copied().filter(|id| readable.contains(id)).collect();
        Ok(HaveBlobsResponse { missing: blobs.missing(&asked).await })
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl BlobApi for RpcHandler {
    async fn read_blob(&self, ext: &Extensions, request: GetBlobRequest, max: usize) -> Result<BlobRead, ErrorObjectOwned> {
        self.read_blob_chunk(&principal_of(ext), request, max).await
    }

    async fn write_blob(&self, ext: &Extensions, chunk: PutBlobChunk, bytes: Vec<u8>) -> Result<PutBlobResponse, ErrorObjectOwned> {
        self.write_blob_chunk(&principal_of(ext), chunk, bytes).await
    }
}
