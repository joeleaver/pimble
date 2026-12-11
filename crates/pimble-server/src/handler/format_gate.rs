//! The format gate on the server side (docs/FORMAT_GATE_CONTRACT.md
//! sections 3 and 4): which store a connection may work on, and the format
//! a connection writes in.
//!
//! The number a connection is judged against is the store's *gate format*
//! (`StoreManager::gate_format`): what every byte this server could send
//! about the store may be in. A vault store's is its format (its bytes are
//! its writers' ciphertext); a plain store's is the higher of its format and
//! this build's `writes` (what this build encodes is in its own format).
//! The same number decides a request (`require_readable`), every
//! subscription's delivery (a subscriber that no longer reads it is ended,
//! `subscriptions.rs`), and what a link may send its remote
//! (`crate::format_link`).
//!
//! A store's format rises before anything of the newer format is announced:
//! to the writer's format when an update is merged or appended
//! (`apply_node_update_from`, `vaultAppend`, `vaultSnapshot`), and to this
//! build's `writes` when it writes a document file
//! (`pimble_store::LocalStore::raise_format`).

use jsonrpsee::types::ErrorObjectOwned;
use http::Extensions;
use pimble_core::format::PeerFormat;
use pimble_core::StoreId;
use tracing::warn;

use super::RpcHandler;

/// Who sent an update a store merges (`apply_node_update_from`), and the
/// format it is written in: a client's `applyEdit`, its connection's
/// `writes`; a link's, its remote's `writes`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Writer<'a> {
    /// The sender's client id, which the broadcast carries so the sender
    /// drops its own echo.
    pub(crate) client_id: Option<&'a str>,
    /// The format the update is written in.
    pub(crate) format: u32,
}

impl RpcHandler {
    /// Beside `authorize`, at the top of every store-scoped RPC: a
    /// connection whose build reads less than `store_id`'s format is
    /// refused with `-32012 update_required`, before anything is read,
    /// merged or written. A call that never crossed the HTTP edge (made
    /// in-process, or over a browser worker's port, both this build)
    /// carries no `PeerFormat` and is this build's own.
    pub(super) async fn require_readable(&self, ext: &Extensions, store_id: StoreId) -> Result<(), ErrorObjectOwned> {
        let Some(peer) = ext.get::<PeerFormat>() else { return Ok(()) };
        let Some(format) = self.gate_format(store_id).await else { return Ok(()) };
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

    /// The highest format a call's connection reads: what it announced, or
    /// this build's for a call that never crossed the HTTP edge.
    pub(super) fn peer_reads(&self, ext: &Extensions) -> u32 {
        ext.get::<PeerFormat>().map_or(self.formats.reads, |peer| peer.formats.reads)
    }

    /// Whether a call's connection reads open store `store_id` (see
    /// [`RpcHandler::require_readable`]); a store not open is not judged
    /// here. For calls over several stores (`matchNodes`, `search`), which
    /// leave out the stores a connection does not read rather than refuse.
    pub(super) async fn reads_store(&self, ext: &Extensions, store_id: StoreId) -> bool {
        let Some(peer) = ext.get::<PeerFormat>() else { return true };
        self.gate_format(store_id).await.is_none_or(|format| peer.formats.can_read(format))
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

    /// What a peer must read to be sent anything of open store `store_id`
    /// (`StoreManager::gate_format`, the module's doc).
    pub(crate) async fn gate_format(&self, store_id: StoreId) -> Option<u32> {
        self.store_manager.read().await.gate_format(store_id)
    }
}
