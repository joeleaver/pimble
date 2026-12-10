//! Bringing a document's or a picture's wraps up to what its shares want,
//! and taking a stopped share's scope off the hosted server.

use std::collections::HashSet;

use pimble_core::NodeId;
use pimble_rpc::{Scope, VaultDocKeys};
use tracing::debug;
use uuid::Uuid;

use crate::handler::plain_scope;
use crate::vault_link::{LinkSession, Rekeyed, RemoteKeys};

/// What became of bringing one document's wraps up to what is wanted.
pub(super) enum Settle {
    Done,
    /// Something is owed still; `wants_key` when what is missing is a share
    /// key this device does not hold (the sweep fetches it).
    NotYet { wants_key: bool },
}

/// Bring `doc`'s wraps up to the store key's and `share_keys`'. A document
/// the remote has never seen is the link's to create, wrapped under all of
/// them as it goes (`seal_plan`). `rekey` says whether a document from
/// before data keys is given one: it must be to come under a share, and
/// need not be for anything else.
pub(super) async fn settle(link: &mut LinkSession<'_>, doc: NodeId, share_keys: &[Uuid], rekey: bool) -> anyhow::Result<Settle> {
    let mut want: Vec<Uuid> = vec![link.link_key_id()];
    for key_id in share_keys {
        if !want.contains(key_id) {
            want.push(*key_id);
        }
    }
    let keys = match link.remote_keys(doc).await? {
        RemoteKeys::Absent => return Ok(Settle::Done),
        RemoteKeys::Keys(keys) => keys,
        RemoteKeys::Keyless if !rekey => return Ok(Settle::Done),
        RemoteKeys::Keyless => match link.give_data_key(doc, &want).await? {
            Rekeyed::Done => return Ok(Settle::Done),
            Rekeyed::Waiting => return Ok(Settle::NotYet { wants_key: false }),
            Rekeyed::HasKeys(keys) => keys,
        },
    };

    let missing: Vec<Uuid> = want.into_iter().filter(|id| !keys.wraps.iter().any(|wrap| wrap.scope_key_id == *id)).collect();
    if missing.is_empty() {
        return Ok(Settle::Done);
    }
    // Opened with whichever scope key this device holds among the wraps:
    // the store key for the owner's own documents, a share's for one a
    // member created.
    let Some(dek) = link.data_key(doc, keys.dek_id).await else {
        debug!("Store {} doc {}: no wrap of its data key opens here yet", link.store_id(), doc);
        return Ok(Settle::NotYet { wants_key: true });
    };
    let store_id = link.store_id();
    let aad = pimble_crypto::dek_aad(&store_id.to_string(), &pimble_rpc::VaultDocId::Node(doc).as_str());
    let keystore = link.handler().keystore();
    let mut wraps = Vec::new();
    let mut lacking = false;
    for scope_key_id in missing {
        match keystore.store_key(store_id, scope_key_id).await {
            Some(scope_key) => wraps.push(pimble_crypto::wrap_dek(&dek, &scope_key, scope_key_id, &aad)),
            None => lacking = true,
        }
    }
    if !wraps.is_empty() && !link.add_wraps(doc, VaultDocKeys { dek_id: keys.dek_id, wraps }).await? {
        return Ok(Settle::NotYet { wants_key: false });
    }
    Ok(if lacking { Settle::NotYet { wants_key: true } } else { Settle::Done })
}

/// Bring a picture's wraps up to `want` (the store key and its shares'
/// keys). `false` while it cannot be: the picture is not on the twin yet,
/// or no wrap opens here, or a wanted key is not held.
pub(super) async fn settle_picture(link: &mut LinkSession<'_>, blob: pimble_core::BlobId, want: &[Uuid]) -> anyhow::Result<bool> {
    let store_id = link.store_id();
    let doc = pimble_rpc::VaultDocId::Blob(blob);
    let fetched = match link.client().vault_fetch(store_id, doc.clone(), u64::MAX).await {
        Ok(fetched) => fetched,
        Err(e) if crate::vault_link::is_refusal(&e) => return Ok(false),
        Err(e) => return Err(anyhow::anyhow!("remote vaultFetch for picture {} failed: {}", blob, e)),
    };
    let Some(keys) = fetched.keys.filter(|_| fetched.head > 0) else { return Ok(false) };
    let missing: Vec<Uuid> = want.iter().copied().filter(|id| !keys.wraps.iter().any(|wrap| wrap.scope_key_id == *id)).collect();
    if missing.is_empty() {
        return Ok(true);
    }
    let keystore = link.handler().keystore();
    let scope = keystore.store_keys(store_id).await;
    let Some(dek) = pimble_rpc::vault::picture_key(store_id, blob, &keys, &scope) else {
        debug!("Store {} picture {}: no wrap of its data key opens here yet", store_id, blob);
        return Ok(false);
    };
    let mut wraps = Vec::new();
    let mut lacking = false;
    for scope_key_id in missing {
        match scope.get(&scope_key_id) {
            Some(scope_key) => wraps.push(pimble_rpc::vault::wrap_picture_key(store_id, blob, &dek, scope_key, scope_key_id)),
            None => lacking = true,
        }
    }
    if !wraps.is_empty() {
        link.client()
            .vault_set_doc_keys(store_id, doc, VaultDocKeys { dek_id: keys.dek_id, wraps })
            .await
            .map_err(|e| anyhow::anyhow!("remote vaultSetDocKeys for picture {} failed: {}", blob, e))?;
    }
    Ok(!lacking)
}

/// Take `root`'s scope off the hosted server. First, every document the
/// scope holds, by the server's own account of it (what members created
/// included) and by this device's tree, gets the store key's wrap if it
/// lacks it: once the share key is dropped, that wrap is the only way the
/// owner reads what a member made. Answers whether all of them have it.
pub(super) async fn retire(link: &mut LinkSession<'_>, root: NodeId) -> anyhow::Result<bool> {
    let store_id = link.store_id();
    let scopes = link.client().get_scopes(store_id).await.map_err(|e| anyhow::anyhow!("remote getScopes failed: {}", e))?;
    let mut docs: HashSet<NodeId> = scopes.into_iter().filter(|scope| scope.root == root).flat_map(|scope| scope.doc_ids).collect();
    docs.insert(root);
    {
        let manager = link.handler().store_manager_handle();
        let manager = manager.read().await;
        if let Ok(tree) = manager.tree(store_id) {
            docs.extend(plain_scope(tree, &[root]));
        }
    }
    let mut all_wrapped = true;
    for doc in docs {
        // `Absent` here is a document the server names and this link has
        // not heard of: nothing says it is wrapped.
        let settled = match link.remote_keys(doc).await? {
            RemoteKeys::Absent => false,
            _ => matches!(settle(link, doc, &[], false).await?, Settle::Done),
        };
        all_wrapped &= settled;
    }
    link.client()
        .set_scope(store_id, Scope { root, doc_ids: Vec::new() }, true)
        .await
        .map_err(|e| anyhow::anyhow!("remote setScope (remove) for {} failed: {}", root, e))?;
    Ok(all_wrapped)
}
