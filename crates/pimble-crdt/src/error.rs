//! Error types for pimble-crdt

use thiserror::Error;

#[derive(Error, Debug)]
pub enum CrdtError {
    #[error("Key not found: {0}")]
    KeyNotFound(String),

    #[error("Serialization error: {0}")]
    Serialization(String),

    #[error("yrs error: {0}")]
    Yrs(String),

    #[error("collab error: {0}")]
    Collab(String),

    /// An edit refused before anything was written, as a sentence for whoever asked
    /// (a person, or an LLM through `pimble-mcp`): what is wrong and what to do.
    #[error("{0}")]
    Refused(String),

    /// The documents an operation needs are held at rest, not decoded
    /// (docs/DOCS_AT_REST_CONTRACT.md section 3): nothing was changed, and the
    /// caller wakes these and asks again. Never reaches a person: the store
    /// answers it itself.
    #[error("documents at rest: {}", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join(", "))]
    AtRest(Vec<pimble_core::NodeId>),
}

pub type Result<T> = std::result::Result<T, CrdtError>;
