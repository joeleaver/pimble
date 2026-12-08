//! Blob frames through the dispatch (docs/IMAGES_CONTRACT.md "The binary
//! blob path"): what a server implements to answer them, and [`answer`],
//! which a session hands every binary frame to.
//!
//! The judgement is the server's and is the JSON methods' own: a frame comes
//! on a connection the transport has admitted and carries its
//! [`Extensions`] (the principal), exactly as a `getBlob` or `putBlob` call
//! on that connection would.

use jsonrpsee::types::error::ErrorCode;
use jsonrpsee::types::{ErrorObject, ErrorObjectOwned, Id, Response, ResponsePayload};

use super::Extensions;
use crate::blob_frame::{BlobAnswer, BlobCall, BlobReply, BlobRequest, Frame, PutBlobChunk, BINARY_BLOB_CHUNK_BYTES};
use crate::{GetBlobRequest, PutBlobResponse};

/// Part of a picture as a server read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobRead {
    pub mime: String,
    /// Where `bytes` starts in the image.
    pub offset: u64,
    /// The whole image's length.
    pub total: u64,
    pub bytes: Vec<u8>,
}

/// What a server does with blob frames: the reads and writes behind
/// `getBlob` and `putBlob`, with the bytes as they are.
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
pub trait BlobApi {
    /// At most `max` bytes of the picture from `request.offset`, judged as
    /// `getBlob` is.
    async fn read_blob(&self, ext: &Extensions, request: GetBlobRequest, max: usize) -> Result<BlobRead, ErrorObjectOwned>;

    /// A chunk of a picture (or the whole of one), judged and kept as
    /// `putBlob` keeps it.
    async fn write_blob(&self, ext: &Extensions, chunk: PutBlobChunk, bytes: Vec<u8>) -> Result<PutBlobResponse, ErrorObjectOwned>;
}

/// The answer to the blob frame `frame`: a blob frame naming the request's
/// id, or, for a frame whose header does not even name a request, JSON-RPC
/// "Invalid request" with a null id, the answer the session gives text it
/// cannot read. Neither is ever left unanswered. A client cannot tell whose
/// call a null id answers (jsonrpsee's ends the connection on one, failing
/// its calls at once rather than after their timeout); only a client that
/// does not encode its frames as [`BlobRequest::encode`] does sends one.
pub async fn answer<S: BlobApi + ?Sized>(server: &S, ext: &Extensions, frame: Vec<u8>) -> Frame {
    let Some(id) = BlobRequest::id_of(&frame) else {
        let refusal = ErrorObject::owned(ErrorCode::InvalidRequest.code(), ErrorCode::InvalidRequest.message(), Some("a blob frame that names no request"));
        let text = serde_json::to_string(&Response::new(ResponsePayload::<()>::error(refusal), Id::Null)).expect("an error answer serializes");
        return Frame::Text(text);
    };
    let request = match BlobRequest::decode(frame) {
        Ok(request) => request,
        Err(e) => return Frame::Binary(BlobAnswer::error(id, ErrorCode::InvalidRequest.code(), e.to_string()).encode()),
    };
    let answer = match request.call {
        BlobCall::Get(get) => match server.read_blob(ext, get, BINARY_BLOB_CHUNK_BYTES).await {
            Ok(read) => BlobAnswer { id, reply: BlobReply::Read { mime: read.mime, offset: read.offset, total: read.total }, payload: read.bytes },
            Err(e) => BlobAnswer::error(id, e.code(), e.message()),
        },
        BlobCall::Put(chunk) => match server.write_blob(ext, chunk, request.payload).await {
            Ok(stored) => BlobAnswer { id, reply: BlobReply::Stored(stored), payload: Vec::new() },
            Err(e) => BlobAnswer::error(id, e.code(), e.message()),
        },
    };
    Frame::Binary(answer.encode())
}
