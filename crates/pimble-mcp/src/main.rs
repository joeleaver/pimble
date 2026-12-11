//! `pimble-mcp`: Pimble's MCP over stdio (docs/MCP_CONTRACT.md).
//!
//! With an agent's key it is a pipe to the `/mcp` endpoint of the Pimble
//! server on this computer, joining that server or starting it (and serving
//! every agent's HTTP sessions from this process while it runs it). Without a
//! key, or with `PIMBLE_SERVER` naming another server, it serves the tools
//! itself over a connection to that server.
//!
//! stdout carries the protocol and nothing else: every log line goes to stderr.

// A GUI client that launches this on Windows shows no console window; the
// pipes it hands over still carry the protocol.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::sync::Arc;

use pimble_mcp::{bridge, connection, http, tools};
use rmcp::ServiceExt;

fn main() {
    // Before the runtime's threads exist: glibc ignores an arena limit set
    // after a second thread has allocated (`pimble_server::memory`).
    pimble_server::memory::tune_allocator();
    // Plugins with tools are compiled by a child process of this program
    // (it ends inside this call), not in this one.
    pimble_plugin_host::wasmtime_engine::compile_out_of_process();
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("start the tokio runtime");
    runtime.block_on(run());
}

async fn run() {
    pimble_server::local::set_host_kind("mcp");
    pimble_server::diagnostics::start("mcp");
    {
        use tracing_subscriber::prelude::*;
        let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
        tracing_subscriber::registry()
            .with(tracing_subscriber::fmt::layer().with_ansi(false).with_writer(pimble_server::logs::LogWriter::default()).with_filter(filter))
            .with(pimble_server::diagnostics::Layer.with_filter(tracing_subscriber::filter::LevelFilter::INFO))
            .init();
    }

    // Large canvases are decoded and copied per call; hand freed room back.
    pimble_server::memory::spawn_memory_trimmer(std::time::Duration::from_secs(5));

    match connection::agent_key().filter(|_| std::env::var_os("PIMBLE_SERVER").is_none()) {
        Some(key) => {
            // A server this process starts serves every agent's `/mcp`.
            pimble_server::local::set_mcp_endpoint(http::endpoint());
            bridge::run(key).await;
        }
        None => serve_directly().await,
    }
    pimble_server::diagnostics::quit();
}

/// The tools served from this process over its own connection: to the server
/// `PIMBLE_SERVER` names, or, with no agent key, answering every call with
/// how to set one up.
async fn serve_directly() {
    let conn = Arc::new(connection::Connection::new());
    // Connect at once, so the first tool call does not wait.
    if let Err(e) = conn.client().await {
        tracing::warn!("{e}");
    }
    let served = tools::Pimble::new(conn.clone()).serve(rmcp::transport::stdio()).await;
    match served {
        Ok(service) => {
            if let Err(e) = service.waiting().await {
                tracing::error!("the MCP session ended with an error: {e}");
            }
        }
        Err(e) => tracing::error!("the MCP session could not start: {e}"),
    }
    conn.shut_down().await;
}
