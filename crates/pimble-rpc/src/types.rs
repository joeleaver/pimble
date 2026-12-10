//! Common RPC types, one module per area of the API. Every type is
//! re-exported here, so `pimble_rpc::types::X` (and `pimble_rpc::X`) names
//! it wherever it lives.

mod agents;
mod blobs;
mod cloud;
mod common;
mod edits;
mod entries;
mod match_nodes;
mod mounts;
mod nodes;
mod notifications;
mod people;
mod presence;
mod replica_sync;
mod search;
mod sharing;
mod stores;
mod vault;

pub use agents::*;
pub use blobs::*;
pub use cloud::*;
pub use common::*;
pub use edits::*;
pub use entries::*;
pub use match_nodes::*;
pub use mounts::*;
pub use nodes::*;
pub use notifications::*;
pub use people::*;
pub use presence::*;
pub use replica_sync::*;
pub use search::*;
pub use sharing::*;
pub use stores::*;
pub use vault::*;
