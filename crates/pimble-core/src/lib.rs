//! Pimble Core - Core types and traits for the personal information manager
//!
//! This crate defines the fundamental data structures used throughout Pimble:
//! - `Node`: The basic unit of content
//! - `Store`: A container for a tree of nodes
//! - `Workspace`: User's view into one or more stores

pub mod blob;
pub mod diagnostics;
pub mod index_unit;
pub mod link;
pub mod node;
pub mod entry;
pub mod store;
pub mod workspace;
pub mod error;
pub mod format;
pub mod plan;
pub mod metanode;
pub mod mention;
pub mod watch;
pub mod internal;
pub mod typed;

pub use blob::*;
pub use index_unit::*;
pub use link::*;
pub use node::*;
pub use entry::*;
pub use store::*;
pub use workspace::*;
pub use error::*;
