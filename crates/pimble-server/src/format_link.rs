//! The format gate on a link's side (docs/FORMAT_GATE_CONTRACT.md
//! sections 3 and 4), the same rule as the server's
//! (`handler::format_gate`): the format travels with the bytes.
//!
//! - **Sending.** Every send of document bytes to the remote goes through
//!   [`outbound_format`], after the bytes were read: the store's gate format
//!   then (`StoreManager::gate_format`) covers them, it is judged against
//!   what the remote reads, and it is stated on the send (`applyEdit`'s and
//!   `vaultAppend`'s and `vaultSnapshot`'s `format`), so the remote's store
//!   rises to it. A sync link's one send is `sync_link::reconcile::send_edit`;
//!   a vault link's are `vault_link::outbound::append_blob` and
//!   `upload_snapshot`. The same judgement runs once at connect
//!   ([`check_remote`]), so a link to a remote that cannot read the store
//!   neither reconciles nor subscribes.
//! - **Receiving.** What the remote sends states its store's format (a
//!   `storeChanged` notification, a `syncNodes` or `vaultFetch` answer);
//!   the bytes are taken to be of that, never below the remote's `writes`
//!   (`Formats::format_of`), and this store rises to it before merging
//!   them. Receiving is never refused here: a remote judges what it sends
//!   by what this side announced it reads.
//!
//! A link the gate stops (the remote reads less, or refuses this side with
//! `-32012`) stays stopped until the store's link is started again: the app
//! restarted, the store closed and opened, or its link set again
//! (`setStoreSync`). Retrying on its own would only be refused again until
//! somebody updates, and an older Pimble on the other side is not told when
//! that happens. Nothing is written, merged or dropped on either side, and
//! the link's state says whose Pimble must be updated.

use pimble_client::{ClientError, PimbleClient};
use pimble_core::format::Formats;
use pimble_core::{StoreId, UpdateBy};

use crate::handler::RpcHandler;

/// Why a link stopped: whose Pimble cannot read the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UpdateRequired(pub UpdateBy);

impl std::fmt::Display for UpdateRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.sentence())
    }
}

impl std::error::Error for UpdateRequired {}

/// What the remote reads and writes, from its `serverInfo`: `1/1` from a
/// server that does not say (one from before the gate, or one before
/// `serverInfo` itself).
pub(crate) async fn remote_formats(client: &PimbleClient) -> anyhow::Result<Formats> {
    match client.server_info().await {
        Ok(info) => Ok(info.formats()),
        Err(e) if e.is_method_not_found() => Ok(Formats::UNANNOUNCED),
        Err(e) => Err(anyhow::anyhow!("serverInfo failed: {e}")),
    }
}

/// The format to state on document bytes of store `store_id` about to be
/// sent to `remote`, read after the bytes were: the store's gate format
/// (everything a link sends is either encoded by this build, in its
/// `writes`, or an update relayed as it came, of at most the store's
/// format; `StoreManager::gate_format`). An error carrying
/// [`UpdateRequired`] (`Remote`) when the remote reads less: nothing is
/// sent, and the link stops.
pub(crate) async fn outbound_format(handler: &RpcHandler, store_id: StoreId, remote: Formats) -> anyhow::Result<u32> {
    let format = handler.gate_format(store_id).await.unwrap_or(handler.formats().writes);
    if remote.can_read(format) {
        return Ok(format);
    }
    tracing::warn!("Link for store {}: the remote reads format {} and what this side sends is in {}; sending nothing", store_id, remote.reads, format);
    Err(UpdateRequired(UpdateBy::Remote).into())
}

/// At connect: what the remote reads, once it is known that it can read
/// the store. The link reconciles and sends only after this.
pub(crate) async fn check_remote(handler: &RpcHandler, client: &PimbleClient, store_id: StoreId) -> anyhow::Result<Formats> {
    let remote = remote_formats(client).await?;
    outbound_format(handler, store_id, remote).await?;
    Ok(remote)
}

/// A call the remote answered with an error: an error carrying
/// [`UpdateRequired`] (`This`) when it was `-32012`, otherwise `context`
/// and the error, as the link reports any failed call.
pub(crate) fn refused(e: ClientError, context: impl std::fmt::Display) -> anyhow::Error {
    if e.is_update_required() {
        tracing::warn!("{context}: the remote holds changes from a newer Pimble ({e})");
        UpdateRequired(UpdateBy::This).into()
    } else {
        anyhow::anyhow!("{context}: {e}")
    }
}

/// Whose Pimble must be updated, when that is why a link's connection
/// ended.
pub(crate) fn update_required_in(e: &anyhow::Error) -> Option<UpdateBy> {
    e.chain().find_map(|cause| cause.downcast_ref::<UpdateRequired>()).map(|u| u.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_is_told_apart_from_any_other_failure() {
        let refused_here = refused(ClientError::Server { code: pimble_rpc::UPDATE_REQUIRED_CODE, message: "x".into() }, "vaultFetch");
        assert_eq!(update_required_in(&refused_here), Some(UpdateBy::This));
        let other = refused(ClientError::Server { code: -32004, message: "no".into() }, "vaultFetch");
        assert_eq!(update_required_in(&other), None);
        let wrapped = anyhow::Error::from(UpdateRequired(UpdateBy::Remote)).context("reconcile");
        assert_eq!(update_required_in(&wrapped), Some(UpdateBy::Remote));
    }
}
