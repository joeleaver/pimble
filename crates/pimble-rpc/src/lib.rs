//! Pimble RPC - JSON-RPC protocol definitions
//!
//! This crate defines:
//! - RPC method types and parameters
//! - Request/response types
//! - Server and client traits

pub mod account;
pub mod agent_key;
pub mod app_links;
pub mod blob_frame;
pub mod diagnostics;
pub mod dispatch;
pub mod error;
pub mod message_limit;
pub mod methods;
pub mod notices;
pub mod openers;
pub mod types;
pub mod vault;
pub mod vault_cursor;

pub use account::*;
pub use agent_key::{agent_id_of_key, agent_key, AGENT_KEY_PREFIX};
pub use app_links::*;
pub use blob_frame::{Frame, BINARY_BLOB_CHUNK_BYTES, BLOB_FRAMES_METHOD, BLOB_FRAMES_VERSION, FRAMES_SUBPROTOCOL};
pub use diagnostics::*;
pub use error::*;
pub use methods::*;
pub use notices::*;
pub use openers::*;
pub use types::*;
pub use vault_cursor::VaultCursor;

/// The largest JSON-RPC message a Pimble server or client sends or takes:
/// big enough that no document a person makes stops syncing (a 4.9 MB canvas,
/// base64 in a sync answer, passed jsonrpsee's 10 MB default on 2026-11-18).
pub const MAX_MESSAGE_BYTES: u32 = 512 * 1024 * 1024;
