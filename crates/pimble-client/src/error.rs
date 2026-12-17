//! Error types for pimble-client

use thiserror::Error;

#[derive(Error, Debug)]
pub enum ClientError {
    #[error("Connection error: {0}")]
    Connection(String),

    /// A call the server answered with an error: its JSON-RPC code
    /// (`pimble_rpc::RpcError::code`, e.g. `-32004` for a refusal) and its
    /// message as is, which is what a person reads.
    #[error("{message}")]
    Server { code: i32, message: String },

    /// The server refused the call because the store holds changes from a
    /// newer Pimble than this connection said it reads (`-32012
    /// update_required`, docs/FORMAT_GATE_CONTRACT.md section 4), with the
    /// store it named: an app says so over that store's panes.
    #[error("{message}")]
    UpdateRequired { data: pimble_rpc::UpdateRequiredData, message: String },

    /// The server did not close a store, or hand over, because changes could
    /// not be written to disk (`-32013 unsaved_changes`), with the stores
    /// holding them: whoever asked says so and asks again, or closes anyway.
    #[error("{message}")]
    UnsavedChanges { stores: Vec<pimble_core::UnsavedStore>, message: String },

    /// A transport failure during a call, or an answer this client could
    /// not read.
    #[error("{0}")]
    Rpc(String),

    #[error("Not connected")]
    NotConnected,

    #[error("Timeout")]
    Timeout,

    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
}

impl ClientError {
    /// The server's JSON-RPC code, for an error the server returned.
    pub fn code(&self) -> Option<i32> {
        match self {
            ClientError::Server { code, .. } => Some(*code),
            ClientError::UpdateRequired { .. } => Some(pimble_rpc::UPDATE_REQUIRED_CODE),
            ClientError::UnsavedChanges { .. } => Some(pimble_rpc::UNSAVED_CHANGES_CODE),
            _ => None,
        }
    }

    /// Whether the server refused the call (`-32004`): no grant, read-only,
    /// comment-only, or a Service-only operation.
    pub fn is_forbidden(&self) -> bool {
        self.code() == Some(-32004)
    }

    /// Whether `cloudSignIn` was refused because the account's address is not
    /// verified yet (`-32011`, `pimble_rpc::RpcError::EmailUnverified`): a
    /// sign-in page then offers to send the verification link again.
    pub fn is_email_unverified(&self) -> bool {
        self.code() == Some(-32011)
    }

    /// Whether the server refused the call because the store holds changes
    /// from a newer Pimble than this connection said it reads (`-32012`,
    /// docs/FORMAT_GATE_CONTRACT.md section 4).
    pub fn is_update_required(&self) -> bool {
        self.code() == Some(pimble_rpc::UPDATE_REQUIRED_CODE)
    }

    /// The store a `-32012` refusal named, when the server said which.
    pub fn update_required_store(&self) -> Option<pimble_core::StoreId> {
        match self {
            ClientError::UpdateRequired { data, .. } => Some(data.store_id),
            _ => None,
        }
    }

    /// Whether the server does not know the method (`-32601`): a server from
    /// before it, which a caller treats as "not here" and carries on.
    pub fn is_method_not_found(&self) -> bool {
        self.code() == Some(-32601)
    }

    /// Whether the call failed because a message was larger than one
    /// message may be (`pimble_rpc::MAX_MESSAGE_BYTES`): jsonrpsee's
    /// "Request is too big" (`-32007`) or "Response is too big"
    /// (`-32008`) from the server, or the transport refusing a message.
    pub fn is_too_big(&self) -> bool {
        match self {
            ClientError::Server { code, .. } => *code == TOO_BIG_REQUEST || *code == TOO_BIG_RESPONSE,
            ClientError::Rpc(text) => {
                let text = text.to_ascii_lowercase();
                text.contains("too big") || text.contains("too large")
            }
            _ => false,
        }
    }
}

/// jsonrpsee's code for a request over the server's limit.
pub const TOO_BIG_REQUEST: i32 = -32007;
/// jsonrpsee's code for an answer over the server's limit.
pub const TOO_BIG_RESPONSE: i32 = -32008;

/// What a person or an agent reads when one document is larger than one
/// message may be (docs/DRAWING_CONTRACT.md "Large canvases"): which
/// document, and what to do about it.
pub fn too_big_sentence(store: pimble_core::StoreId, node: pimble_core::NodeId) -> String {
    format!(
        "The document of node pimble:{store}/{node} is larger than Pimble sends in one message ({} MB), so it cannot be loaded or changed from here. \
         If it is a canvas, flatten its paint layers (Flatten in the layers panel, or flatten_layer) or split it into several canvases.",
        pimble_rpc::MAX_MESSAGE_BYTES / (1024 * 1024)
    )
}

pub type Result<T> = std::result::Result<T, ClientError>;

#[cfg(test)]
mod tests {
    use super::*;

    /// The server's code for an unverified address is what a sign-in page
    /// reads, never the words.
    #[test]
    fn an_unverified_address_is_known_by_its_code() {
        let code = pimble_rpc::RpcError::EmailUnverified(String::new()).code();
        assert!(ClientError::Server { code, message: "Check your inbox".into() }.is_email_unverified());
        assert!(!ClientError::Server { code: -32000, message: "Check your inbox".into() }.is_email_unverified());
        assert!(!ClientError::Rpc("connection closed".into()).is_email_unverified());
    }

    /// A `-32012` refusal keeps the store it named, and still reads as the
    /// refusal it is by its code.
    #[test]
    fn an_update_required_refusal_names_its_store() {
        let store_id = pimble_core::StoreId::new();
        let e = ClientError::UpdateRequired { data: pimble_rpc::UpdateRequiredData { store_id, format: 2, reads: 1 }, message: pimble_rpc::UPDATE_REQUIRED_MESSAGE.into() };
        assert!(e.is_update_required());
        assert_eq!(e.update_required_store(), Some(store_id));
        assert_eq!(e.to_string(), pimble_rpc::UPDATE_REQUIRED_MESSAGE);
        let bare = ClientError::Server { code: pimble_rpc::UPDATE_REQUIRED_CODE, message: "x".into() };
        assert!(bare.is_update_required());
        assert_eq!(bare.update_required_store(), None);
    }

    /// jsonrpsee's "too big" answers and the transport's refusal are told
    /// apart from every other error, and the sentence names the document
    /// and what to do (docs/DRAWING_CONTRACT.md "Large canvases").
    #[test]
    fn too_big_is_recognized_and_said() {
        assert!(ClientError::Server { code: TOO_BIG_RESPONSE, message: "Response is too big".into() }.is_too_big());
        assert!(ClientError::Server { code: TOO_BIG_REQUEST, message: "Request is too big".into() }.is_too_big());
        assert!(ClientError::Rpc("The message was too large".into()).is_too_big());
        assert!(!ClientError::Server { code: -32004, message: "no grant".into() }.is_too_big());
        assert!(!ClientError::Rpc("connection closed".into()).is_too_big());
        let (store, node) = (pimble_core::StoreId::new(), pimble_core::NodeId::new());
        let sentence = too_big_sentence(store, node);
        assert!(sentence.contains(&format!("pimble:{store}/{node}")), "{sentence}");
        assert!(sentence.contains("flatten") && sentence.contains(&format!("{} MB", pimble_rpc::MAX_MESSAGE_BYTES >> 20)), "{sentence}");
    }
}
