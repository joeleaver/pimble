//! The format gate on a link's side (docs/FORMAT_GATE_CONTRACT.md section
//! 4): a sync, vault or relay link reads what its remote reads before it
//! reconciles, sends nothing to a remote that cannot read what it would
//! send (the store's gate format, `StoreManager::gate_format`), and
//! stops, rather than retrying, when the remote refuses this side
//! (`-32012`). Either way nothing is written, merged or dropped on either
//! side, and the link's state says whose Pimble must be updated.
//!
//! A link stopped this way stays stopped until the store's link is started
//! again: the app restarted, the store closed and opened, or its link set
//! again (`setStoreSync`). Retrying on its own would only be refused again
//! until somebody updates, and an older Pimble on the other side is not
//! told when that happens.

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

/// Whether `remote` can read what this link would send it of store
/// `store_id`: an error carrying [`UpdateRequired`] (`Remote`) when the
/// store's gate format is above what the remote reads. Everything a link
/// sends is either encoded by this build (a diff, a state, a blob it
/// encrypts: this build's `writes`) or an update relayed as it came (at
/// most the store's format), so a remote that reads less than this build
/// writes is sent nothing, whatever the store's own format
/// (`StoreManager::gate_format`). Receiving from an older remote is never
/// judged here: what it sends is of a format this build reads.
pub(crate) async fn require_remote_reads(handler: &RpcHandler, store_id: StoreId, remote: Formats) -> anyhow::Result<()> {
    let format = handler.gate_format(store_id).await.unwrap_or(handler.formats().writes);
    if remote.can_read(format) {
        return Ok(());
    }
    tracing::warn!("Link for store {}: the remote reads format {} and what this side sends is in {}; sending nothing", store_id, remote.reads, format);
    Err(UpdateRequired(UpdateBy::Remote).into())
}

/// At connect: what the remote reads, once it is known that it can read
/// the store. The link reconciles and sends only after this.
pub(crate) async fn check_remote(handler: &RpcHandler, client: &PimbleClient, store_id: StoreId) -> anyhow::Result<Formats> {
    let remote = remote_formats(client).await?;
    require_remote_reads(handler, store_id, remote).await?;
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
