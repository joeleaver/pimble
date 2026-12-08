//! Pimble Client - Client library for connecting to Pimble servers
//!
//! This crate provides:
//! - JSON-RPC client for communicating with servers
//! - High-level API for store and node operations
//! - Connection management

pub mod client;
pub mod error;
mod frames;
pub mod in_process;
#[cfg(target_arch = "wasm32")]
pub mod message_port;
#[cfg(not(target_arch = "wasm32"))]
mod websocket;
#[cfg(target_arch = "wasm32")]
mod websocket_web;

pub use client::*;
pub use error::*;
pub use frames::ConnectionGone;
