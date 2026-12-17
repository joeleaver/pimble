//! Local -> remote (live)

use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) async fn forward_local_change(
    handler: &RpcHandler,
    client: &PimbleClient,
    store_id: StoreId,
    key_id: Uuid,
    link_id: &str,
    change: LocalChange,
    echoes: &Arc<EchoTracker>,
    progress: &mut Progress,
) -> anyhow::Result<()> {
    let LocalChange::Store(notif) = change else {
        return Ok(());
    };
    // Our own applies (from `apply_blob_locally` above) carry this link's
    // own id; forwarding those back would just re-encrypt what we just
    // decrypted from the very same remote.
    let Some(doc_id) = changed_doc(store_id, link_id, &LocalChange::Store(notif.clone())) else {
        return Ok(());
    };
    // Held as a reader: the local server refuses a person's write, so what
    // arrives here is this replica's own upkeep (a repair). It stays here,
    // marked, and goes out if the role ever changes. A commenter's
    // discussions go out (docs/DISCUSSIONS_CONTRACT.md section 7).
    if !may_push(handler, store_id, &doc_id).await {
        progress.mark_dirty(&doc_id);
        return Ok(());
    }
    match notif.update {
        Some(update_b64) => {
            let plaintext = STANDARD.decode(update_b64)?;
            push_update(handler, client, store_id, doc_id, key_id, link_id, &plaintext, echoes, progress).await?;
        }
        None => {
            // No bytes to reuse (an older server's notification): push the
            // document's current whole state instead.
            push_full(handler, client, store_id, doc_id, key_id, link_id, echoes, progress).await?;
        }
    }
    Ok(())
}

/// Whether this replica sends changes to `doc_id` at all: held as an editor
/// or the owner, or as a commenter for a discussion. A reader's replica never
/// appends (the local server refuses a reader's writes; what changes here is
/// its own upkeep).
pub(super) async fn may_push(handler: &RpcHandler, store_id: StoreId, doc_id: &VaultDocId) -> bool {
    match doc_id {
        VaultDocId::Node(node_id) => crate::grant::may_push(handler, store_id, *node_id).await,
        _ => handler.store_manager_handle().read().await.store_access(store_id).allows_write(),
    }
}

/// Whether an append went out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Appended {
    Yes,
    /// The remote refused this document (see [`is_refusal`]), or this
    /// device holds no key it may write it under: left for a later connect.
    Refused,
}

/// How a blob of one document goes out.
pub(super) enum Seal {
    /// Under this key: the document's data key, or, for a document without
    /// one, the link's scope key as before data keys.
    With { key_id: Uuid, key: SymmetricKey },
    /// The remote has never seen the document: this device creates it, with
    /// a data key of its own making wrapped under every scope key it holds
    /// that covers the node (a create tried again: the same key).
    Create { dek_id: Uuid, dek: SymmetricKey, keys: VaultDocKeys, new: NewDocument },
    /// The document has a data key and no wrap this device can open; or it is
    /// new, and a share's recipient holds no key of the share it is in (one
    /// that ended, on a device that lost its keys since).
    Unreadable,
}

/// Decide how `doc_id`'s next blob is sealed (module doc, "Keys").
pub(super) async fn seal_plan(handler: &RpcHandler, client: &PimbleClient, store_id: StoreId, doc_id: &VaultDocId, link_key_id: Uuid, progress: &mut Progress) -> anyhow::Result<Seal> {
    let doc = doc_id.as_str();
    let VaultDocId::Node(node_id) = doc_id else {
        return Err(anyhow::anyhow!("the tree document is retired; nothing is written to it"));
    };
    let node_id = *node_id;

    if progress.keyring.remote_docs.contains(&doc) {
        // Wraps are fetched with the document; one only listed so far, or
        // heard of through another device's append, is asked for now.
        if progress.keyring.docs.wants_wraps(node_id) {
            match client.vault_fetch(store_id, doc_id.clone(), u64::MAX).await {
                Ok(fetch) => progress.keyring.note_wraps(doc_id, fetch.keys),
                Err(e) if is_refusal(&e) => return Ok(Seal::Unreadable),
                Err(e) => return Err(anyhow::anyhow!("remote vaultFetch for {:?} failed: {}", doc_id, e)),
            }
        }
        // From before data keys: under the scope key, as it always was,
        // until its owner gives it a data key. A recipient never makes
        // keys for a document that exists.
        let scope = handler.keystore().store_keys(store_id).await;
        return match progress.keyring.docs.seal_key(store_id, node_id, Some(link_key_id), &scope) {
            SealKey::With(key_id, key) => Ok(Seal::With { key_id, key }),
            SealKey::Unreadable => Ok(Seal::Unreadable),
            SealKey::NoScopeKey => Err(anyhow::anyhow!("no local key held for store {} key id {}; cannot encrypt an outgoing update", store_id, link_key_id)),
        };
    }

    // A new document. The scope keys that cover it: the store key on a
    // whole replica (this device holds it: it is the owner's, or a member's
    // of the whole store), and the key of every share the node is under
    // that this device holds. On a share's recipient with no marker on the
    // way up (a share from before markers, or a root whose document has not
    // arrived), the key this replica was added with, which is its share's.
    let (partial, scope_key_ids, new) = {
        let manager = handler.store_manager_handle();
        let manager = manager.read().await;
        let partial = !manager.scope_roots(store_id).is_empty();
        let tree = manager.tree(store_id).map_err(|e| anyhow::anyhow!("store unavailable: {}", e))?;
        let store_key = (!partial).then_some(link_key_id);
        (partial, protocol::scope_key_ids(tree, node_id, store_key, [link_key_id]), NewDocument::of(tree, node_id))
    };
    let scope = handler.keystore().store_keys(store_id).await;
    let Some((dek_id, dek, keys)) = progress.keyring.docs.create_key(store_id, node_id, &scope_key_ids, &scope) else {
        // The document's own trouble, never the link's: the replica's other
        // shares go on. A whole replica without the store key can send
        // nothing at all.
        if partial {
            return Ok(Seal::Unreadable);
        }
        return Err(anyhow::anyhow!("no scope key held for store {}; cannot encrypt a new document", store_id));
    };
    Ok(Seal::Create { dek_id, dek, keys, new })
}

/// Encrypt `plaintext` and append it to `doc_id`'s vault log (in parts when
/// it is larger than a part and the remote takes them), recording the echo
/// and snapshotting when one is due (`pimble_rpc::vault::snapshot_due_by`).
/// Whatever the remote refuses holds back this document alone, with a
/// sentence ([`Waiting`]); anything else that fails is the connection's.
#[allow(clippy::too_many_arguments)]
pub(super) async fn append_blob(
    handler: &RpcHandler,
    client: &PimbleClient,
    store_id: StoreId,
    doc_id: VaultDocId,
    key_id: Uuid,
    link_id: &str,
    plaintext: &[u8],
    echoes: &Arc<EchoTracker>,
    progress: &mut Progress,
) -> anyhow::Result<Appended> {
    let doc = doc_id.as_str();
    let VaultDocId::Node(node_id) = doc_id else {
        return Err(anyhow::anyhow!("the tree document is retired; nothing is written to it"));
    };
    // The one place a vault link appends document bytes: the store's gate
    // format, read after the plaintext was (and before any key is made for
    // it), is judged against what the remote reads (stopping the link when
    // it reads less) and stated on every part, so the remote's store rises
    // to it (docs/FORMAT_GATE_CONTRACT.md sections 3 and 4).
    let format = crate::format_link::outbound_format(handler, store_id, progress.remote).await?;
    let (key_id, key, created) = match seal_plan(handler, client, store_id, &doc_id, key_id, progress).await? {
        Seal::With { key_id, key } => (key_id, key, None),
        Seal::Create { dek_id, dek, keys, new } => (dek_id, dek, Some((keys, new))),
        Seal::Unreadable => {
            warn!("Vault link for store {} doc {:?}: no key held here is one it can go out under; leaving it for later", store_id, doc_id);
            progress.waiting.hold(&doc_id, Side::Send, protocol::WAITING_FOR_KEY);
            return Ok(Appended::Refused);
        }
    };
    let sealed = protocol::seal_parts(store_id, node_id, key_id, &key, plaintext, progress.parts_ok);

    // A new document's first blob carries its wrapped data key, and the
    // remote stores the two together (`VaultAppendRequest::keys`): no blob
    // is ever there under a key the remote has no wrap of, whichever way
    // this call ends. Attributed to this link's own id so the notification
    // it produces is dropped by identity if it echoes back through this
    // link's own subscription; the seen-seq set below is kept as a second
    // guard for anything that reaches the server without a `client_id`. A
    // new document names its parent, which is what admits a scoped member's
    // create (and is ignored for anyone else's). Every part of a group
    // carries the same; the remote stores the keys when the last lands.
    let keys = created.as_ref().map(|(keys, _)| keys.clone());
    let new = created.as_ref().map(|(_, new)| *new).unwrap_or_default();
    let send = || async {
        let mut answer = None;
        for one in &sealed {
            let request = VaultAppendRequest {
                store_id,
                doc_id: doc_id.clone(),
                blob: one.blob.clone(),
                client_id: Some(link_id.to_string()),
                parent_id: new.discussion_host.or(new.parent_id),
                keys: keys.clone(),
                discussion: new.discussion_host.is_some(),
                part: one.part,
                format: Some(format),
            };
            answer = Some(client.vault_append_request(request).await?);
        }
        Ok::<_, pimble_client::ClientError>(answer.expect("a blob always seals to at least one"))
    };
    // A test's fault: the network is too slow for anything to go out.
    while handler.link_faults().is_some_and(|faults| faults.appends_held()) {
        handler.runtime().sleep(Duration::from_millis(50)).await;
    }
    let mut appended = send().await;
    // The remote lost the group half way (it restarted): once more, whole.
    if matches!(&appended, Err(e) if group_lost(e)) {
        appended = send().await;
    }
    // The remote's log for this document is full: snapshot what this device
    // has applied (a snapshot holds the whole document, this update
    // included), then send the update once more. Whatever happens, only this
    // document waits: the link stays up for every other one.
    if matches!(&appended, Err(e) if snapshot_required(e)) {
        let upto = progress.cursor(&doc_id).applied_through();
        warn!("Vault link for store {} doc {:?}: the remote's log is full; snapshotting through seq {} and sending again", store_id, doc_id, upto);
        let snapped = upto > 0 && upload_snapshot(handler, client, store_id, doc_id.clone(), key_id, upto, progress).await.unwrap_or_else(|e| {
            warn!("Vault link for store {} doc {:?}: the snapshot failed: {}", store_id, doc_id, e);
            false
        });
        if snapped {
            progress.note_snapshot(&doc_id, upto);
            appended = send().await;
        }
    }
    let answer = match appended {
        Ok(answer) => answer,
        Err(e) if is_refusal(&e) => {
            debug!("Vault link for store {} doc {:?}: append refused ({}); leaving the document for later", store_id, doc_id, e);
            progress.waiting.hold(&doc_id, Side::Send, refusal_reason(&e));
            return Ok(Appended::Refused);
        }
        Err(e) if snapshot_required(&e) => {
            warn!("Vault link for store {} doc {:?}: the remote's log is full and no snapshot could empty it ({}); the document waits, the rest keeps syncing", store_id, doc_id, e);
            progress.waiting.hold(&doc_id, Side::Send, "Its log on the server is full, and this device could not yet send the snapshot that empties it.");
            return Ok(Appended::Refused);
        }
        Err(e) if is_document_error(&e) => {
            warn!("Vault link for store {} doc {:?}: the remote would not take this update ({}); leaving the document for later, the rest keeps syncing", store_id, doc_id, e);
            progress.waiting.hold(&doc_id, Side::Send, refusal_reason(&e));
            return Ok(Appended::Refused);
        }
        Err(e) => return Err(crate::format_link::refused(e, format_args!("remote vaultAppend for {doc_id:?} failed"))),
    };
    // A test's fault: the remote stored it, and the answer never came back.
    if handler.link_faults().is_some_and(|faults| faults.take_lost_answer()) {
        return Err(anyhow::anyhow!("the connection dropped before the answer to an append of {:?} came (a fault the test injected)", doc_id));
    }
    let seq = answer.seq;
    let first = answer.first_seq.unwrap_or(seq);
    for one in first..=seq {
        echoes.remember(&doc_id, one);
    }
    progress.keyring.remote_docs.insert(doc.clone());
    progress.keyring.pulled.insert(doc.clone());
    if let Some((keys, _)) = &created {
        progress.keyring.docs.note_created(node_id, keys);
    }
    protocol::Mark::Span(first, seq).apply(progress.cursor(&doc_id));
    progress.note_cursor(&doc_id);
    progress.waiting.clear(&doc_id, Side::Send);
    let sizes = LogSizes::of(&answer);
    if let Some(sizes) = sizes {
        progress.sizes.insert(doc.clone(), sizes);
    }
    debug!("Vault link for store {} pushed doc {:?} update (seq {}, {} part(s))", store_id, doc_id, seq, sealed.len());

    // Stamped only with a number this device has read *through*
    // (`snapshot_due_by`): a snapshot deletes every log entry at or below it.
    let snapshot_seq = progress.snapshot_seq(&doc_id);
    let due_by_fault = handler
        .link_faults()
        .and_then(|faults| faults.snapshot_every())
        .is_some_and(|every| seq.saturating_sub(snapshot_seq) >= every && progress.cursor(&doc_id).applied_through() == seq);
    if (due_by_fault || protocol::snapshot_due_by(seq, snapshot_seq, progress.cursor(&doc_id), sizes))
        && upload_snapshot(handler, client, store_id, doc_id.clone(), key_id, seq, progress).await?
    {
        progress.note_snapshot(&doc_id, seq);
    }
    Ok(Appended::Yes)
}

/// Append one local update as it arrived, and record that the remote holds it.
#[allow(clippy::too_many_arguments)]
pub(super) async fn push_update(
    handler: &RpcHandler,
    client: &PimbleClient,
    store_id: StoreId,
    doc_id: VaultDocId,
    key_id: Uuid,
    link_id: &str,
    plaintext: &[u8],
    echoes: &Arc<EchoTracker>,
    progress: &mut Progress,
) -> anyhow::Result<()> {
    // The first blob of a document the remote has never seen has to be the
    // whole document: the update in hand is the last of however many made
    // it (a create is several transactions), and the ones before it were
    // never anyone's to push.
    if !progress.keyring.remote_docs.contains(&doc_id.as_str()) {
        return push_full(handler, client, store_id, doc_id, key_id, link_id, echoes, progress).await;
    }
    match append_blob(handler, client, store_id, doc_id.clone(), key_id, link_id, plaintext, echoes, progress).await? {
        Appended::Yes => {
            // Only a real gap is caught up: the update started past what the
            // remote is known to hold, or the document is marked. The local
            // document running ahead of this link's queue (edits made since,
            // not forwarded yet) is no gap; their own appends follow.
            let gap = !pimble_crdt::continues_from(&progress.known(&doc_id), plaintext).unwrap_or(true);
            progress.advance(&doc_id, plaintext);
            if gap || progress.is_dirty(&doc_id) {
                catch_up(handler, client, store_id, doc_id, key_id, link_id, echoes, progress).await?;
            }
        }
        Appended::Refused => progress.mark_dirty(&doc_id),
    }
    Ok(())
}

/// After a live append: when the remote is known to lack something of the
/// document all the same (an earlier change refused or never forwarded, an
/// update merged here that started past a gap), send it now rather than at
/// the next connect. A connection can last all day, and every edit made on
/// top of the gap waits, unseen, on every other device until the gap is
/// filled (2026-11-19: twelve structs of a shared note, and everything typed
/// after them).
#[allow(clippy::too_many_arguments)]
pub(super) async fn catch_up(
    handler: &RpcHandler,
    client: &PimbleClient,
    store_id: StoreId,
    doc_id: VaultDocId,
    key_id: Uuid,
    link_id: &str,
    echoes: &Arc<EchoTracker>,
    progress: &mut Progress,
) -> anyhow::Result<()> {
    let VaultDocId::Node(node_id) = &doc_id else { return Ok(()) };
    let known = progress.known(&doc_id);
    let local_sv = {
        let manager = handler.store_manager_handle();
        let manager = manager.read().await;
        match manager.node_state_vector(store_id, *node_id) {
            Ok(sv) => sv,
            Err(_) => return Ok(()),
        }
    };
    let ahead = pimble_crdt::state_vector_exceeds(&local_sv, &known).unwrap_or(false);
    if !ahead && !progress.is_dirty(&doc_id) {
        return Ok(());
    }
    // The same gap as last time, from the same place: what was sent then is
    // in the log, and sending it again changes nothing for anyone (wave 3: a
    // gap nobody can fill made a device send the same catch-up again).
    if progress.caught_up.get(&doc_id.as_str()) == Some(&(known.clone(), local_sv.clone())) && !progress.is_dirty(&doc_id) {
        debug!("Vault link for store {} doc {:?}: this catch-up was sent already; not again", store_id, doc_id);
        return Ok(());
    }
    let (local_sv, diff) = doc_diff(handler, store_id, &doc_id, &known).await?;
    if !progress.parts_ok && diff.len() > MAX_CATCH_UP_BLOB {
        progress.mark_dirty(&doc_id);
        return Ok(());
    }
    info!("Vault link for store {} doc {:?}: the remote lacks part of it after a live append; sending {} bytes to fill the gap", store_id, doc_id, diff.len());
    match append_blob(handler, client, store_id, doc_id.clone(), key_id, link_id, &diff, echoes, progress).await? {
        Appended::Yes => {
            progress.caught_up.insert(doc_id.as_str(), (known, local_sv.clone()));
            progress.set_known(&doc_id, &local_sv);
            progress.clear_dirty(&doc_id);
        }
        Appended::Refused => progress.mark_dirty(&doc_id),
    }
    Ok(())
}

/// Push a document's current whole state as a fresh append (the fallback for a
/// change with no update bytes to reuse, a document the remote has never seen,
/// and a repair loop's `Resend`): everything it holds integrated, the diff from
/// an empty vector, as the reconcile's first blob is. Never `save()`: that
/// carries an update parked here behind a gap, which the device that parked it
/// does not send on (docs/CONVERGENCE_CONTRACT.md wave 2; until 2026-11-22 this
/// path sent it and the reconcile's did not). A snapshot is the one place a
/// parked update rides (`full_doc_state`): it replaces the log entries that
/// carried it.
#[allow(clippy::too_many_arguments)]
pub(super) async fn push_full(
    handler: &RpcHandler,
    client: &PimbleClient,
    store_id: StoreId,
    doc_id: VaultDocId,
    key_id: Uuid,
    link_id: &str,
    echoes: &Arc<EchoTracker>,
    progress: &mut Progress,
) -> anyhow::Result<()> {
    let (local_sv, state) = doc_diff(handler, store_id, &doc_id, &pimble_crdt::empty_state_vector()).await?;
    match append_blob(handler, client, store_id, doc_id.clone(), key_id, link_id, &state, echoes, progress).await? {
        Appended::Yes => {
            progress.set_known(&doc_id, &local_sv);
            progress.clear_dirty(&doc_id);
        }
        Appended::Refused => progress.mark_dirty(&doc_id),
    }
    Ok(())
}

/// `doc_id`'s state vector and everything it has beyond `known`, read under
/// one lock so the vector describes exactly what the diff carries.
pub(super) async fn doc_diff(handler: &RpcHandler, store_id: StoreId, doc_id: &VaultDocId, known: &[u8]) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    let VaultDocId::Node(node_id) = doc_id else {
        return Err(anyhow::anyhow!("the tree document is retired; nothing to read of it"));
    };
    if let Some(faults) = handler.link_faults() {
        faults.note_diff_encoded(*node_id);
    }
    let manager = handler.store_manager_handle();
    let manager = manager.read().await;
    let state_vector = manager
        .node_state_vector(store_id, *node_id)
        .map_err(|e| anyhow::anyhow!("node document unavailable: {}", e))?;
    let diff = manager
        .node_diff_since(store_id, *node_id, known)
        .await
        .map_err(|e| anyhow::anyhow!("node document diff failed: {}", e))?;
    Ok((state_vector, diff))
}

/// `doc_id`'s state vector alone: what deciding whether a diff is owed costs.
pub(super) async fn doc_state_vector(handler: &RpcHandler, store_id: StoreId, doc_id: &VaultDocId) -> anyhow::Result<Vec<u8>> {
    let VaultDocId::Node(node_id) = doc_id else {
        return Err(anyhow::anyhow!("the tree document is retired; nothing to read of it"));
    };
    let manager = handler.store_manager_handle();
    let manager = manager.read().await;
    manager.node_state_vector(store_id, *node_id).map_err(|e| anyhow::anyhow!("node document unavailable: {}", e))
}

/// `doc_id`'s state vector and its whole state (`NodeDoc::save`: a yrs
/// update encoding the document from an empty state vector, pending updates
/// included, which a diff from an empty vector leaves out), under one lock.
pub(super) async fn full_doc_state(handler: &RpcHandler, store_id: StoreId, doc_id: &VaultDocId) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    let VaultDocId::Node(node_id) = doc_id else {
        return Err(anyhow::anyhow!("the tree document is retired; nothing to read of it"));
    };
    let manager = handler.store_manager_handle();
    let manager = manager.read().await;
    let doc = manager
        .peek(store_id, *node_id)
        .await
        .map_err(|e| anyhow::anyhow!("store unavailable: {}", e))?
        .ok_or_else(|| anyhow::anyhow!("node document {} unavailable", node_id))?;
    Ok((doc.state_vector(), doc.save()))
}

/// Answers whether the snapshot was stored.
pub(super) async fn upload_snapshot(handler: &RpcHandler, client: &PimbleClient, store_id: StoreId, doc_id: VaultDocId, key_id: Uuid, upto_seq: u64, progress: &mut Progress) -> anyhow::Result<bool> {
    // Under the key the document's blobs go out under (it exists by now, so
    // never a create). Can't snapshot without it; the log still has
    // everything.
    let Seal::With { key_id, key } = seal_plan(handler, client, store_id, &doc_id, key_id, progress).await? else {
        return Ok(false);
    };
    let VaultDocId::Node(node_id) = doc_id else { return Ok(false) };
    let plaintext = match full_doc_state(handler, store_id, &doc_id).await {
        Ok((_, plaintext)) => plaintext,
        // Its file is gone or broken here: no snapshot, and the log keeps
        // everything (docs/DOCS_AT_REST_CONTRACT.md section 5).
        Err(e) if pimble_store::StoreError::is_unreadable_message(&e.to_string()) => {
            warn!("Vault link for store {} doc {:?}: no snapshot: {}", store_id, doc_id, e);
            return Ok(false);
        }
        Err(e) => return Err(e),
    };
    // In parts when it is larger than a part and the remote takes them: the
    // remote replaces the snapshot it holds only when the last part lands.
    let sealed = protocol::seal_parts(store_id, node_id, key_id, &key, &plaintext, progress.parts_ok);
    // Judged and stated as an append's are (`append_blob`).
    let format = crate::format_link::outbound_format(handler, store_id, progress.remote).await?;
    for one in &sealed {
        let request = VaultSnapshotRequest { store_id, doc_id: doc_id.clone(), upto_seq, blob: one.blob.clone(), covers_prefix: true, part: one.part, format: Some(format) };
        match client.vault_snapshot_request(request).await {
            Ok(()) => {}
            Err(e) if is_refusal(&e) || is_document_error(&e) => {
                debug!("Vault link for store {} doc {:?}: snapshot refused ({}); the log keeps everything", store_id, doc_id, e);
                return Ok(false);
            }
            Err(e) => return Err(crate::format_link::refused(e, format_args!("remote vaultSnapshot for {doc_id:?} failed"))),
        }
    }
    debug!("Vault link for store {} uploaded a snapshot for doc {:?} up to seq {} ({} part(s))", store_id, doc_id, upto_seq, sealed.len());
    Ok(true)
}
