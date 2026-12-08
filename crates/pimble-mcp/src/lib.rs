//! Pimble's MCP tools (docs/MCP_CONTRACT.md) as a library: served over
//! Streamable HTTP at `/mcp` by whichever process runs the Pimble server
//! ([`http`]), and over stdio by the `pimble-mcp` binary, as a pipe to that
//! endpoint ([`bridge`]) or, for a server named by `PIMBLE_SERVER`, directly.

pub mod bridge;
pub mod connection;
pub mod http;
mod sheets;
pub mod tools;
