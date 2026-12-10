//! The key sweep: handing each share's key to every active member who
//! has none.

use std::sync::Arc;

use pimble_core::{NodeId, ShareMarker, StoreId};
use pimble_crypto::SymmetricKey;
use tokio::sync::Notify;
use tracing::{debug, info, warn};

use crate::handler::RpcHandler;
use crate::keystore::SignedInAccount;

use super::{share_context, markers_in, holds_whole_store, same_service, ShareCommand};

/// A store's key sweep, for as long as its vault link lives: at the link's
/// every connect and after an invite (`kick`), and every
/// [`Shares::sweep_every`](super::Shares::sweep_every) besides, because a
/// member invited before they had an account appears without telling
/// anyone.
pub(crate) async fn run_sweeper(handler: RpcHandler, store_id: StoreId, kick: Arc<Notify>) {
    let every = handler.shares().sweep_every;
    let runtime = handler.runtime().clone();
    loop {
        tokio::select! {
            _ = kick.notified() => {}
            _ = runtime.sleep(every) => {}
        }
        sweep(&handler, store_id).await;
    }
}

/// Hand the share key to every active member of each of `store_id`'s shares
/// who has none. Best effort throughout: what fails is tried again by the
/// next sweep.
async fn sweep(handler: &RpcHandler, store_id: StoreId) {
    if handler.shares().known_not_owner(store_id) {
        return;
    }
    let markers = {
        let manager = handler.store_manager_handle();
        let manager = manager.read().await;
        if !holds_whole_store(&manager, store_id) {
            return;
        }
        match manager.tree(store_id) {
            Ok(tree) => markers_in(tree),
            Err(_) => return,
        }
    };
    if markers.is_empty() {
        return;
    }
    let Some(account) = handler.keystore().account().await else { return };

    let mut fetched_a_key = false;
    for (root, marker) in markers {
        if !same_service(&marker, &account) {
            debug!("Share {} of store {} lives on {}, not the signed-in {}; leaving it", root, store_id, marker.url, account.url);
            continue;
        }
        let held = handler.keystore().store_key(store_id, marker.key_id).await.is_some();
        let Some(key) = share_key(handler, &account, store_id, root, &marker).await else {
            debug!("Share {} of store {}: its key has not reached this device yet", root, store_id);
            continue;
        };
        fetched_a_key |= !held;

        let listing = match crate::cloud::list_members(handler.http(), &account.url, &account.session, &store_id.to_string(), Some(&root)).await {
            Ok(listing) => listing,
            Err(e) => {
                debug!("Share {} of store {}: could not list its members: {}", root, store_id, e);
                continue;
            }
        };
        let mut pending = false;
        for member in listing.members.iter().filter(|member| member.is_active() && !member.has_key) {
            // An owner is given every active member's public keys; without
            // them the key is not this account's to hand over.
            let (Some(user_id), Some(public_keys)) = (&member.user_id, &member.public_keys) else { continue };
            match hand_key(handler.http(), &account, store_id, root, &marker, &key, user_id, public_keys).await {
                Ok(()) => info!("Share {} of store {}: handed the key to {}", root, store_id, member.email),
                Err(e) => {
                    warn!("Share {} of store {}: could not hand the key to {}: {}", root, store_id, member.email, e);
                    pending = true;
                }
            }
        }
        handler.shares().set_keys_pending(handler, store_id, root, pending).await;
    }
    // A share key that arrived lets the link's upkeep wrap what it could not.
    if fetched_a_key {
        handler.share_command(store_id, ShareCommand::PassNow(None)).await;
    }
}

/// The share's key: from the keystore, or, on a device the marker reached
/// through replication, from the owner's own envelope of it.
pub(super) async fn share_key(handler: &RpcHandler, account: &SignedInAccount, store_id: StoreId, root: NodeId, marker: &ShareMarker) -> Option<SymmetricKey> {
    if let Some(key) = handler.keystore().store_key(store_id, marker.key_id).await {
        return Some(key);
    }
    if let Err(e) = crate::vault_link::fetch_scope_keys(handler, account, store_id, &[root]).await {
        debug!("Share {} of store {}: could not fetch its key: {}", root, store_id, e);
    }
    handler.keystore().store_key(store_id, marker.key_id).await
}

/// Wrap the share key to one member and upload the envelope.
pub(super) async fn hand_key(
    http: &dyn pimble_host::http::Http,
    account: &SignedInAccount,
    store_id: StoreId,
    root: NodeId,
    marker: &ShareMarker,
    key: &SymmetricKey,
    user_id: &str,
    public_keys: &pimble_crypto::AccountPublicKeys,
) -> anyhow::Result<()> {
    let envelope = pimble_crypto::wrap_key(key, marker.key_id, public_keys, &account.keys, &share_context(store_id, root))?;
    crate::cloud::put_store_key(http, &account.url, &account.session, &store_id.to_string(), user_id, marker.key_id, &envelope, Some(&root)).await?;
    Ok(())
}
