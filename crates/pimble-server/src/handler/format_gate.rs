//! The format gate on the server side (docs/FORMAT_GATE_CONTRACT.md
//! sections 3 and 4): which store a connection may work on, and the format
//! of the bytes a connection sends.
//!
//! One rule, both ways: **the format travels with the bytes.** Every message
//! that carries a store's document bytes states the store's gate format
//! (`StoreManager::gate_format`) as it is sent, read after the bytes were:
//! a `storeChanged` notification, a `syncNodes` or `vaultFetch` answer, an
//! `applyEdit`, `vaultAppend` or `vaultSnapshot` a link sends. Formats only
//! rise, so the bytes are of at most what is stated. A receiver takes the
//! bytes to be of what was stated, never less than the sender's `writes`
//! (`Formats::format_of`), and its store rises to that before it merges,
//! stores or announces them. So a store's format is an upper bound for every
//! byte it holds, through any chain of servers.
//!
//! And one judge per direction, at the point of sending: the receiver's
//! `reads` against the stated format. Here: [`RpcHandler::stamp`] for an
//! answer (and, at the top of every store-scoped RPC, the same judgement
//! through [`RpcHandler::require_readable`]), the subscription registry for
//! a notification (a subscriber that no longer reads it is ended). On a
//! link: `crate::format_link::outbound_format`.
//!
//! A store's format rises before anything of the newer format is announced:
//! to the stated format when an update is merged or appended
//! (`apply_node_update_from`, `vaultAppend`, `vaultSnapshot`), and to this
//! build's `writes` when it writes a document file
//! (`pimble_store::LocalStore::raise_format`).

use jsonrpsee::types::ErrorObjectOwned;
use http::Extensions;
use pimble_core::format::{Formats, PeerFormat};
use pimble_core::StoreId;
use tracing::warn;

use super::RpcHandler;

/// Who sent an update a store merges (`apply_node_update_from`), and the
/// format it is in: what its sender stated, never below the sender's
/// `writes` (`Formats::format_of`). A client's own edit states nothing and
/// is in its connection's `writes`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Writer<'a> {
    /// The sender's client id, which the broadcast carries so the sender
    /// drops its own echo.
    pub(crate) client_id: Option<&'a str>,
    /// The format the update is written in.
    pub(crate) format: u32,
}

impl RpcHandler {
    /// The format to state on an answer carrying `store_id`'s bytes, judged
    /// against what the call's connection reads: `-32012 update_required`
    /// when it reads less. Called after the bytes were read, so the stated
    /// format covers them (formats only rise); and, through
    /// [`RpcHandler::require_readable`], at the top of every store-scoped
    /// RPC, before anything is read, merged or written. `None` for a store
    /// not open here. A call that never crossed the HTTP edge (made
    /// in-process, or over a browser worker's port, both this build)
    /// carries no `PeerFormat` and is not judged.
    pub(super) async fn stamp(&self, ext: &Extensions, store_id: StoreId) -> Result<Option<u32>, ErrorObjectOwned> {
        let format = self.gate_format(store_id).await;
        let (Some(peer), Some(format)) = (ext.get::<PeerFormat>(), format) else { return Ok(format) };
        if peer.formats.can_read(format) {
            return Ok(Some(format));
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

    /// Beside `authorize`, at the top of every store-scoped RPC: a
    /// connection whose build reads less than `store_id`'s gate format is
    /// refused (see [`RpcHandler::stamp`]).
    pub(super) async fn require_readable(&self, ext: &Extensions, store_id: StoreId) -> Result<(), ErrorObjectOwned> {
        self.stamp(ext, store_id).await.map(|_| ())
    }

    /// What a call's connection reads and writes: what it announced, or
    /// this build's for a call that never crossed the HTTP edge.
    pub(super) fn peer_formats(&self, ext: &Extensions) -> Formats {
        ext.get::<PeerFormat>().map_or(self.formats, |peer| peer.formats)
    }

    /// The highest format a call's connection reads.
    pub(super) fn peer_reads(&self, ext: &Extensions) -> u32 {
        self.peer_formats(ext).reads
    }

    /// Whether a call's connection reads open store `store_id` (see
    /// [`RpcHandler::require_readable`]); a store not open is not judged
    /// here. For calls over several stores (`matchNodes`, `search`), which
    /// leave out the stores a connection does not read rather than refuse.
    pub(super) async fn reads_store(&self, ext: &Extensions, store_id: StoreId) -> bool {
        let Some(peer) = ext.get::<PeerFormat>() else { return true };
        self.gate_format(store_id).await.is_none_or(|format| peer.formats.can_read(format))
    }

    /// The format of bytes a call's connection sent, which `stated` they
    /// are in (`Formats::format_of`): what a store merging or storing them
    /// rises to first.
    pub(super) fn sent_format(&self, ext: &Extensions, stated: Option<u32>) -> u32 {
        self.peer_formats(ext).format_of(stated)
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
