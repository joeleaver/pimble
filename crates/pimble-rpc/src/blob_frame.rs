//! The binary blob path's frames (docs/IMAGES_CONTRACT.md "The binary blob
//! path"): a picture's bytes travel as a binary frame on the connection a
//! client already has, beside its JSON-RPC text, never as base64.
//!
//! A blob frame is the payload first, then a JSON header, then the header's
//! length (`u32`, little-endian) and the magic `PBF1`. Decoding reads the
//! tail and truncates the frame to its payload, so the bytes of a picture are
//! never copied to take the header off.

use pimble_core::{BlobId, NodeId, StoreId};
use serde::{Deserialize, Serialize};

use crate::{GetBlobRequest, PutBlobResponse};

/// The WebSocket subprotocol a client offers, and a server that serves
/// frames accepts. Without it a connection carries text alone, and the
/// client uses the JSON methods (`getBlob`, `putBlob`).
pub const FRAMES_SUBPROTOCOL: &str = "pimble.frames.1";

/// The JSON-RPC method that asks a session whether it reads blob frames, on
/// a connection with no handshake of its own to say so (a browser worker's
/// `MessagePort`, which may lead to a worker of another version). A session
/// that reads them answers [`BLOB_FRAMES_VERSION`]; anything older answers
/// "method not found", and the client keeps to the JSON methods. It is the
/// session's own method, not the API's: a connection jsonrpsee serves (a
/// WebSocket without the subprotocol) does not read frames and never
/// answers it.
pub const BLOB_FRAMES_METHOD: &str = "pimble_blobFrames";

/// What a session that reads blob frames answers [`BLOB_FRAMES_METHOD`]:
/// the version of the frames, the `1` of [`FRAMES_SUBPROTOCOL`].
pub const BLOB_FRAMES_VERSION: u32 = 1;

/// The most bytes of a picture one blob frame carries. Small enough that a
/// 20 MiB picture never holds a connection for long while the edits
/// queued behind it wait; large enough that a picture is a handful of them.
pub const BINARY_BLOB_CHUNK_BYTES: usize = 1024 * 1024;

const MAGIC: &[u8; 4] = b"PBF1";
/// The header's length and the magic.
const TAIL: usize = 4 + MAGIC.len();

/// One message on a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// JSON-RPC text: a request, an answer or a notification.
    Text(String),
    /// A blob frame ([`BlobRequest`] from a client, [`BlobAnswer`] from a
    /// server).
    Binary(Vec<u8>),
}

/// A chunk of a picture being put, apart from its bytes: `putBlob`'s fields
/// with `total` always given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PutBlobChunk {
    pub store_id: StoreId,
    pub node_id: NodeId,
    pub mime: String,
    pub offset: u64,
    /// The whole image's length.
    pub total: u64,
    /// The upload this chunk continues; absent on the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_id: Option<BlobId>,
    /// On the first chunk: keep the picture under this id, minted elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_of: Option<BlobId>,
}

/// What a client asks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlobCall {
    /// At most [`BINARY_BLOB_CHUNK_BYTES`] of a picture from `offset`.
    Get(GetBlobRequest),
    /// A chunk of a picture, the frame's payload.
    Put(PutBlobChunk),
}

/// What a server answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlobReply {
    /// The bytes from `offset` are the frame's payload.
    Read { mime: String, offset: u64, total: u64 },
    /// What `putBlob` answers.
    Stored(PutBlobResponse),
    /// What the JSON method would have answered as its error.
    Error { code: i32, message: String },
}

/// A client's blob frame: its call, the id its answer will name, and the
/// bytes of a put (empty for a get).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobRequest {
    pub id: u64,
    pub call: BlobCall,
    pub payload: Vec<u8>,
}

/// A server's blob frame, answering the request with the same `id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobAnswer {
    pub id: u64,
    pub reply: BlobReply,
    pub payload: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
struct RequestHead {
    id: u64,
    call: BlobCall,
}

#[derive(Serialize, Deserialize)]
struct AnswerHead {
    id: u64,
    reply: BlobReply,
}

/// A frame that is not a blob frame this version reads.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a blob frame: {0}")]
pub struct BadFrame(pub String);

fn encode(mut payload: Vec<u8>, head: &impl Serialize) -> Vec<u8> {
    let head = serde_json::to_vec(head).expect("a blob frame's header serializes");
    payload.reserve_exact(head.len() + TAIL);
    payload.extend_from_slice(&head);
    payload.extend_from_slice(&(head.len() as u32).to_le_bytes());
    payload.extend_from_slice(MAGIC);
    payload
}

fn decode<H: for<'de> Deserialize<'de>>(mut frame: Vec<u8>) -> Result<(H, Vec<u8>), BadFrame> {
    let len = frame.len();
    if len < TAIL || &frame[len - MAGIC.len()..] != MAGIC {
        return Err(BadFrame("no magic".to_string()));
    }
    let head_len = u32::from_le_bytes(frame[len - TAIL..len - MAGIC.len()].try_into().expect("four bytes")) as usize;
    let payload_len = (len - TAIL).checked_sub(head_len).ok_or_else(|| BadFrame("a header longer than the frame".to_string()))?;
    let head = serde_json::from_slice(&frame[payload_len..len - TAIL]).map_err(|e| BadFrame(e.to_string()))?;
    frame.truncate(payload_len);
    Ok((head, frame))
}

impl BlobRequest {
    pub fn encode(self) -> Vec<u8> {
        encode(self.payload, &RequestHead { id: self.id, call: self.call })
    }

    pub fn decode(frame: Vec<u8>) -> Result<Self, BadFrame> {
        let (head, payload): (RequestHead, _) = decode(frame)?;
        Ok(Self { id: head.id, call: head.call, payload })
    }

    /// The id a frame's request has, when its header reads at all: what an
    /// error answer to a frame that does not decode names.
    pub fn id_of(frame: &[u8]) -> Option<u64> {
        #[derive(Deserialize)]
        struct IdOnly {
            id: u64,
        }
        let len = frame.len();
        if len < TAIL || &frame[len - MAGIC.len()..] != MAGIC {
            return None;
        }
        let head_len = u32::from_le_bytes(frame[len - TAIL..len - MAGIC.len()].try_into().ok()?) as usize;
        let start = (len - TAIL).checked_sub(head_len)?;
        serde_json::from_slice::<IdOnly>(&frame[start..len - TAIL]).ok().map(|head| head.id)
    }
}

impl BlobAnswer {
    pub fn encode(self) -> Vec<u8> {
        encode(self.payload, &AnswerHead { id: self.id, reply: self.reply })
    }

    pub fn decode(frame: Vec<u8>) -> Result<Self, BadFrame> {
        let (head, payload): (AnswerHead, _) = decode(frame)?;
        Ok(Self { id: head.id, reply: head.reply, payload })
    }

    /// An error answer to request `id`.
    pub fn error(id: u64, code: i32, message: impl Into<String>) -> Self {
        Self { id, reply: BlobReply::Error { code, message: message.into() }, payload: Vec::new() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pimble_core::BlobUrl;

    #[test]
    fn a_request_and_an_answer_come_back_as_they_went() {
        let store_id = StoreId::new();
        let get = BlobRequest { id: 7, call: BlobCall::Get(GetBlobRequest { store_id, blob_id: BlobId::new(), offset: 3 }), payload: Vec::new() };
        assert_eq!(BlobRequest::decode(get.clone().encode()).unwrap(), get);

        let put = BlobRequest {
            id: u64::MAX,
            call: BlobCall::Put(PutBlobChunk {
                store_id,
                node_id: NodeId::new(),
                mime: "image/png".into(),
                offset: 0,
                total: 5,
                blob_id: None,
                copy_of: Some(BlobId::new()),
            }),
            payload: vec![1, 2, 3, 4, 5],
        };
        let encoded = put.clone().encode();
        assert_eq!(BlobRequest::id_of(&encoded), Some(u64::MAX));
        assert_eq!(BlobRequest::decode(encoded).unwrap(), put);

        let read = BlobAnswer { id: 7, reply: BlobReply::Read { mime: "image/jpeg".into(), offset: 0, total: 2 }, payload: vec![0xff, 0xd8] };
        assert_eq!(BlobAnswer::decode(read.clone().encode()).unwrap(), read);
        let stored = BlobAnswer {
            id: 8,
            reply: BlobReply::Stored(PutBlobResponse { url: BlobUrl::new(store_id, BlobId::new()), received: 5, complete: true }),
            payload: Vec::new(),
        };
        assert_eq!(BlobAnswer::decode(stored.clone().encode()).unwrap(), stored);
        let error = BlobAnswer::error(9, -32004, "no grant for this document");
        assert_eq!(BlobAnswer::decode(error.clone().encode()).unwrap(), error);
    }

    #[test]
    fn the_payload_comes_first_and_is_never_base64() {
        let payload: Vec<u8> = (0..=255).collect();
        let frame = BlobAnswer { id: 1, reply: BlobReply::Read { mime: "image/png".into(), offset: 0, total: 256 }, payload: payload.clone() }.encode();
        assert_eq!(&frame[..256], payload.as_slice(), "the bytes as they are, at the front");
        assert!(frame.len() < 256 + 128, "and only a small header after them");
    }

    #[test]
    fn what_is_not_a_blob_frame_is_refused() {
        assert!(BlobRequest::decode(Vec::new()).is_err());
        assert!(BlobRequest::decode(b"{\"jsonrpc\":\"2.0\"}".to_vec()).is_err());
        let mut lying = b"{}".to_vec();
        lying.extend_from_slice(&1000u32.to_le_bytes());
        lying.extend_from_slice(MAGIC);
        assert!(BlobRequest::decode(lying.clone()).is_err(), "a header longer than the frame");
        assert_eq!(BlobRequest::id_of(&lying), None);
        // An answer is not a request.
        let answer = BlobAnswer::error(1, 1, "x").encode();
        assert!(BlobRequest::decode(answer).is_err());
    }
}
