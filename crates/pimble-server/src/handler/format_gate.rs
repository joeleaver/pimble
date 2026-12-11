//! The format gate on the server side (docs/FORMAT_GATE_CONTRACT.md
//! sections 3 and 4): which store a connection may work on, and the format
//! a connection writes in (a hosted vault store's rises to it with each
//! append, `handle_vault_append`). A plain
//! store's rises in the store itself, as it writes a document file
//! (`pimble_store::LocalStore::raise_format`).

use jsonrpsee::types::ErrorObjectOwned;
use http::Extensions;
use pimble_core::format::PeerFormat;
use pimble_core::StoreId;
use tracing::warn;

use super::RpcHandler;

impl RpcHandler {
    /// Beside `authorize`, at the top of every store-scoped RPC: a
    /// connection whose build reads less than `store_id`'s format is
    /// refused with `-32012 update_required`, before anything is read,
    /// merged or written. A call that never crossed the HTTP edge (made
    /// in-process, or over a browser worker's port, both this build)
    /// carries no `PeerFormat` and is this build's own.
    pub(super) async fn require_readable(&self, ext: &Extensions, store_id: StoreId) -> Result<(), ErrorObjectOwned> {
        let Some(peer) = ext.get::<PeerFormat>() else { return Ok(()) };
        let Some(format) = self.store_manager.read().await.store_format(store_id) else { return Ok(()) };
        if peer.formats.can_read(format) {
            return Ok(());
        }
        warn!(
            "Refusing a connection (reads {}, app {}) store {}: it holds format {}",
            peer.formats.reads,
            peer.app.as_deref().unwrap_or("unknown"),
            store_id,
            format
        );
        Err(pimble_rpc::update_required_error(store_id, format, peer.formats.reads))
    }

    /// The format a call's connection writes in: what it announced, or
    /// this build's for a call that never crossed the HTTP edge.
    pub(super) fn peer_writes(&self, ext: &Extensions) -> u32 {
        ext.get::<PeerFormat>().map_or(self.formats.writes, |peer| peer.formats.writes)
    }

    /// The highest document format written to open store `store_id`.
    pub(crate) async fn store_format(&self, store_id: StoreId) -> Option<u32> {
        self.store_manager.read().await.store_format(store_id)
    }
}
