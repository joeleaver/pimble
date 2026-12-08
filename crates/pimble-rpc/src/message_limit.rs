//! The limit on one JSON-RPC message, and the answers to a message over it.
//!
//! A message larger than [`crate::MAX_MESSAGE_BYTES`] is refused as a call,
//! never by ending the connection: the session answers a request over it
//! with "Request is too big" (`-32007`) and replaces an answer over it with
//! "Response is too big" (`-32008`), the codes and words jsonrpsee's server
//! used, and a client refuses to send a request over it with the same
//! answer (`pimble_client`'s frames). What callers make of those errors
//! (naming the document, "flatten or split this canvas") is in
//! docs/DRAWING_CONTRACT.md "Large canvases". Every answer names the
//! request's own id, so the call it refuses fails and nothing else: a
//! client cannot tell whose an answer without an id is, and jsonrpsee's ends
//! the connection on one.
//!
//! The transport under a session takes messages up to
//! [`TRANSPORT_MESSAGE_BYTES`], above the limit, so a message just over it
//! reaches the session and is answered. A message over the transport's own
//! limit still ends the connection (tungstenite cannot skip the rest of a
//! message it stopped reading), which only a client that ignored the limit
//! can send.

use jsonrpsee::types::error::{reject_too_big_request, ErrorObject, OVERSIZED_RESPONSE_CODE, OVERSIZED_RESPONSE_MSG};
use jsonrpsee::types::{ErrorObjectOwned, Id, Response, ResponsePayload};
use serde::Deserialize;

use crate::MAX_MESSAGE_BYTES;

/// How far a transport's limit on one message sits above
/// [`MAX_MESSAGE_BYTES`]: room for a request that is over the limit by a
/// little (an edit that grew a document past it) to be read and answered.
pub const TRANSPORT_HEADROOM_BYTES: usize = 64 * 1024 * 1024;

/// The most a WebSocket under a session reads as one message (and as one
/// frame): [`MAX_MESSAGE_BYTES`] and [`TRANSPORT_HEADROOM_BYTES`] more.
pub const TRANSPORT_MESSAGE_BYTES: usize = MAX_MESSAGE_BYTES as usize + TRANSPORT_HEADROOM_BYTES;

/// The error a request over `limit` bytes is answered with: jsonrpsee's.
pub fn too_big_request_error(limit: usize) -> ErrorObjectOwned {
    reject_too_big_request(u32::try_from(limit).unwrap_or(u32::MAX))
}

/// The error an answer over `limit` bytes is replaced with: jsonrpsee's.
pub fn too_big_response_error(limit: usize) -> ErrorObjectOwned {
    ErrorObject::owned(OVERSIZED_RESPONSE_CODE, OVERSIZED_RESPONSE_MSG, Some(format!("Exceeded max limit of {limit}")))
}

#[derive(Deserialize)]
struct IdOnly<'a> {
    #[serde(borrow)]
    id: Id<'a>,
}

/// The answer to the request text `text`, which is over `limit` bytes:
/// `-32007` naming the request's id, or each id of a batch. `None` for a
/// notification (or a batch of them), which is never answered. Text that
/// names no id at all is answered with a null id, as jsonrpsee answered
/// text it could not read.
pub fn answer_to_too_big(text: &str, limit: usize) -> Option<String> {
    let error = too_big_request_error(limit);
    let answer = |id: Id<'_>| serde_json::to_string(&Response::new(ResponsePayload::<()>::error(error.clone()), id)).ok();
    if text.trim_start().starts_with('[') {
        let answers: Vec<String> = match serde_json::from_str::<Vec<&serde_json::value::RawValue>>(text) {
            // An item with no id is a notification, never answered.
            Ok(items) => items.into_iter().filter_map(|item| serde_json::from_str::<IdOnly<'_>>(item.get()).ok()).filter_map(|item| answer(item.id)).collect(),
            Err(_) => return answer(Id::Null),
        };
        return (!answers.is_empty()).then(|| format!("[{}]", answers.join(",")));
    }
    match serde_json::from_str::<IdOnly<'_>>(text) {
        Ok(request) => answer(request.id),
        // A notification: an object with no id.
        Err(_) if serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(text).is_ok_and(|m| !m.contains_key("id")) => None,
        Err(_) => answer(Id::Null),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> serde_json::Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn a_request_over_the_limit_is_answered_with_its_own_id() {
        let answer = answer_to_too_big(r#"{"jsonrpc":"2.0","id":7,"method":"pimble_getNode","params":["xxxx"]}"#, 10).unwrap();
        let answer = parsed(&answer);
        assert_eq!(answer["id"], 7);
        assert_eq!(answer["error"]["code"], -32007);
        assert_eq!(answer["error"]["message"], "Request is too big");

        let answer = parsed(&answer_to_too_big(r#"{"jsonrpc":"2.0","id":"a","method":"m"}"#, 10).unwrap());
        assert_eq!(answer["id"], "a");
    }

    #[test]
    fn a_batch_is_answered_per_id_and_a_notification_not_at_all() {
        let answer = answer_to_too_big(r#"[{"jsonrpc":"2.0","id":1,"method":"m"},{"jsonrpc":"2.0","method":"n"},{"jsonrpc":"2.0","id":2,"method":"m"}]"#, 10).unwrap();
        let answer = parsed(&answer);
        let ids: Vec<_> = answer.as_array().unwrap().iter().map(|a| a["id"].clone()).collect();
        assert_eq!(ids, vec![serde_json::json!(1), serde_json::json!(2)]);
        assert!(answer_to_too_big(r#"{"jsonrpc":"2.0","method":"n","params":[]}"#, 10).is_none());
        assert!(answer_to_too_big(r#"[{"jsonrpc":"2.0","method":"n"}]"#, 10).is_none());
        assert_eq!(parsed(&answer_to_too_big("not json at all", 10).unwrap())["id"], serde_json::Value::Null);
    }

    #[test]
    fn the_transport_reads_more_than_the_limit() {
        assert!(TRANSPORT_MESSAGE_BYTES > MAX_MESSAGE_BYTES as usize);
        assert_eq!(too_big_response_error(5).code(), -32008);
    }
}
