//! Pictures (docs/IMAGES_CONTRACT.md): putting and getting a blob. On a
//! connection that carries blob frames ("The binary blob path") the bytes
//! go as they are, a chunk of `BINARY_BLOB_CHUNK_BYTES` per frame; on one
//! that does not (an older server, the relay) they go as the JSON
//! `putBlob`/`getBlob` calls, base64 in chunks of `BLOB_CHUNK_BYTES`. The
//! caller sees one call either way. Where the transport cannot say whether
//! the server reads frames (a browser worker's port, which may lead to an
//! older worker), the first picture asks with `BLOB_FRAMES_METHOD`, and an
//! older server's "method not found" keeps this connection on JSON.

use pimble_core::{BlobId, BlobUrl, NodeId, StoreId, IMAGE_TOO_LARGE, MAX_IMAGE_BYTES};
use pimble_rpc::blob_frame::{BlobCall, BlobReply, PutBlobChunk};
use jsonrpsee::core::client::ClientT;
use pimble_rpc::{
    GetBlobRequest, PimbleApiClient, PutBlobRequest, PutBlobResponse, BINARY_BLOB_CHUNK_BYTES, BLOB_CHUNK_BYTES, BLOB_FRAMES_METHOD,
    BLOB_FRAMES_VERSION,
};

use pimble_rpc::{HaveBlobsRequest};

use super::{rpc_error, PimbleClient};
use crate::error::{ClientError, Result};
use crate::frames::BlobLink;

/// One chunk of a picture as read: where it starts, the whole picture's
/// length and type, and its bytes.
struct Read {
    mime: String,
    offset: u64,
    total: u64,
    bytes: Vec<u8>,
}

/// One chunk of a picture to put.
struct Chunk<'a> {
    offset: usize,
    bytes: &'a [u8],
    blob_id: Option<BlobId>,
    copy_of: Option<BlobId>,
}

fn lost_track() -> ClientError {
    ClientError::Rpc("The server lost track of this picture's upload.".to_string())
}

fn unexpected() -> ClientError {
    ClientError::Rpc("The server answered a picture's call with something else.".to_string())
}

impl PimbleClient {
    /// The connection's blob calls if the server reads blob frames, `None`
    /// if pictures go as JSON. Asks the server the first time on a
    /// connection whose transport could not say ([`PeerFrames::Ask`]).
    ///
    /// [`PeerFrames::Ask`]: crate::frames::PeerFrames::Ask
    pub(super) async fn blob_link(&self) -> Result<Option<&BlobLink>> {
        let Some(link) = &self.blobs else { return Ok(None) };
        let reads = link.peer_reads(|| self.ask_blob_frames()).await?;
        Ok(reads.then_some(&**link))
    }

    /// Ask the server whether it reads blob frames. Any answer but this
    /// version's is a no: an older session answers "method not found". Only
    /// a connection that failed leaves the question open, for the next
    /// picture to ask again.
    async fn ask_blob_frames(&self) -> Result<bool> {
        match self.client.request::<u32, _>(BLOB_FRAMES_METHOD, jsonrpsee::rpc_params![]).await {
            Ok(version) => Ok(version == BLOB_FRAMES_VERSION),
            Err(jsonrpsee::core::client::Error::Call(_)) => Ok(false),
            Err(e) => Err(rpc_error(e)),
        }
    }

    /// Store `bytes` as a picture about to be inserted in `node_id`'s text
    /// and return the `src` to give the image. `mime` is one of
    /// `pimble_core::ImageMime::ALL` and must be what the bytes are. A
    /// picture too large for one message goes in chunks; the caller sees one
    /// call either way. The server refuses a picture over
    /// `pimble_core::MAX_IMAGE_BYTES` with a sentence.
    pub async fn put_blob(&self, store_id: StoreId, node_id: NodeId, mime: &str, bytes: &[u8]) -> Result<BlobUrl> {
        self.put_blob_as(store_id, node_id, None, mime, bytes).await
    }

    /// Copy a picture minted elsewhere into `store_id` under its own id
    /// (`blob_id`), judged as a write of `node_id`, a node whose document
    /// names it (docs/IMAGES_CONTRACT.md "Replication"). Nothing is sent
    /// twice: a server that holds the picture answers the first chunk as
    /// complete.
    pub async fn put_blob_copy(&self, store_id: StoreId, node_id: NodeId, blob_id: BlobId, mime: &str, bytes: &[u8]) -> Result<BlobUrl> {
        self.put_blob_as(store_id, node_id, Some(blob_id), mime, bytes).await
    }

    async fn put_blob_as(&self, store_id: StoreId, node_id: NodeId, copy_of: Option<BlobId>, mime: &str, bytes: &[u8]) -> Result<BlobUrl> {
        let link = self.blob_link().await?;
        let chunk_bytes = if link.is_some() { BINARY_BLOB_CHUNK_BYTES } else { BLOB_CHUNK_BYTES };
        let mut url: Option<BlobUrl> = None;
        let mut offset = 0usize;
        loop {
            let end = bytes.len().min(offset + chunk_bytes);
            let chunk = Chunk {
                offset,
                bytes: &bytes[offset..end],
                blob_id: url.map(|url| url.blob),
                copy_of: if url.is_none() { copy_of } else { None },
            };
            let response = match link {
                Some(link) => put_frame(link, store_id, node_id, mime, bytes.len(), chunk).await?,
                None => self.put_json(store_id, node_id, mime, bytes.len(), chunk).await?,
            };
            if response.complete {
                return Ok(response.url);
            }
            if response.received != end as u64 || end == bytes.len() {
                return Err(lost_track());
            }
            url = Some(response.url);
            offset = end;
        }
    }

    /// One chunk as `putBlob`, the bytes in base64.
    async fn put_json(&self, store_id: StoreId, node_id: NodeId, mime: &str, total: usize, chunk: Chunk<'_>) -> Result<PutBlobResponse> {
        use base64::Engine;
        let request = PutBlobRequest {
            store_id,
            node_id,
            mime: mime.to_string(),
            bytes: base64::engine::general_purpose::STANDARD.encode(chunk.bytes),
            offset: chunk.offset as u64,
            // `putBlob` leaves `total` out of a picture sent whole.
            total: (total > BLOB_CHUNK_BYTES).then_some(total as u64),
            blob_id: chunk.blob_id,
            copy_of: chunk.copy_of,
        };
        self.client.put_blob(request).await.map_err(rpc_error)
    }

    /// Which of `ids` the server does not hold in `store_id`, in the order
    /// given.
    pub async fn have_blobs(&self, store_id: StoreId, ids: &[BlobId]) -> Result<Vec<BlobId>> {
        self.client
            .have_blobs(HaveBlobsRequest { store_id, ids: ids.to_vec() })
            .await
            .map(|answer| answer.missing)
            .map_err(rpc_error)
    }

    /// Read a picture: its MIME type and its bytes, fetched in as many
    /// messages as its size needs.
    pub async fn get_blob(&self, store_id: StoreId, blob_id: BlobId) -> Result<(String, Vec<u8>)> {
        let link = self.blob_link().await?;
        let mut bytes: Vec<u8> = Vec::new();
        loop {
            let request = GetBlobRequest { store_id, blob_id, offset: bytes.len() as u64 };
            let read = match link {
                Some(link) => get_frame(link, request).await?,
                None => self.get_json(request).await?,
            };
            // No picture is larger than a store keeps, so a larger total is
            // a broken server, and room is never made for it.
            if read.total > MAX_IMAGE_BYTES {
                return Err(ClientError::Rpc(format!("The server sent a picture of {} bytes; {IMAGE_TOO_LARGE}", read.total)));
            }
            // A blob never changes, so the chunks of one are always chunks
            // of the same bytes; an answer that does not continue where the
            // last one stopped is a broken server, not a new version.
            if read.offset != bytes.len() as u64 || read.bytes.is_empty() || (bytes.len() + read.bytes.len()) as u64 > read.total {
                return Err(ClientError::Rpc("The server sent this picture out of order.".to_string()));
            }
            if bytes.is_empty() && read.bytes.len() as u64 == read.total {
                // The whole picture in one answer: its buffer is the result.
                return Ok((read.mime, read.bytes));
            }
            // Room for the whole picture at once (at most `MAX_IMAGE_BYTES`,
            // checked above), rather than the doubling that would leave up
            // to twice its size allocated.
            if bytes.is_empty() {
                bytes.reserve_exact(read.total as usize);
            }
            bytes.extend_from_slice(&read.bytes);
            if bytes.len() as u64 == read.total {
                return Ok((read.mime, bytes));
            }
        }
    }

    /// One chunk as `getBlob`, the bytes in base64.
    async fn get_json(&self, request: GetBlobRequest) -> Result<Read> {
        use base64::Engine;
        let response = self.client.get_blob(request).await.map_err(rpc_error)?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&response.bytes)
            .map_err(|e| ClientError::Rpc(format!("Invalid base64: {}", e)))?;
        Ok(Read { mime: response.mime, offset: response.offset, total: response.total, bytes })
    }
}

/// One chunk as a blob frame, its bytes the frame's payload.
async fn put_frame(link: &BlobLink, store_id: StoreId, node_id: NodeId, mime: &str, total: usize, chunk: Chunk<'_>) -> Result<PutBlobResponse> {
    let call = BlobCall::Put(PutBlobChunk {
        store_id,
        node_id,
        mime: mime.to_string(),
        offset: chunk.offset as u64,
        total: total as u64,
        blob_id: chunk.blob_id,
        copy_of: chunk.copy_of,
    });
    match link.call(call, chunk.bytes.to_vec()).await? {
        (BlobReply::Stored(response), _) => Ok(response),
        _ => Err(unexpected()),
    }
}

/// One chunk as a blob frame, the bytes the answer's payload.
async fn get_frame(link: &BlobLink, request: GetBlobRequest) -> Result<Read> {
    match link.call(BlobCall::Get(request), Vec::new()).await? {
        (BlobReply::Read { mime, offset, total }, bytes) => Ok(Read { mime, offset, total, bytes }),
        _ => Err(unexpected()),
    }
}
