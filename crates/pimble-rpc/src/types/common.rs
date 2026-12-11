//! Responses many RPCs share.

use serde::{Deserialize, Serialize};

// ============================================================================
// Common Response Types
// ============================================================================

/// Empty success response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmptyResponse {}

/// What a server says about itself (`serverInfo`): the Pimble version it was
/// built as. A local client that finds an older one asks it to hand over
/// (docs/MCP_CONTRACT.md "Which server it talks to").
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerInfoResponse {
    pub version: String,
    /// Whether this server stops when a newer local client asks it to
    /// (`handOver`): the app's own loopback server, never a hosted one.
    pub hands_over: bool,
    /// Which program runs it: `"app"` for the desktop app, `"mcp"` for
    /// `pimble-mcp`, empty for anything else (and servers before 0.28.2).
    /// The app asks a same-version server it does not run to hand over, so
    /// the server stays in the program that lives as long as the person's
    /// session (docs/MCP_CONTRACT.md "Which server it talks to").
    #[serde(default)]
    pub host: String,
    /// The document formats the server reads and writes
    /// (docs/FORMAT_GATE_CONTRACT.md section 2). Absent from a server before
    /// the gate, which reads and writes 1: see [`ServerInfoResponse::formats`].
    #[serde(default, rename = "formats", skip_serializing_if = "Option::is_none")]
    pub announced_formats: Option<pimble_core::format::Formats>,
}

impl ServerInfoResponse {
    /// What the server reads and writes; `1/1` when it did not say.
    pub fn formats(&self) -> pimble_core::format::Formats {
        self.announced_formats.unwrap_or(pimble_core::format::Formats::UNANNOUNCED)
    }
}

/// Generic error response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub code: i32,
    pub message: String,
}
