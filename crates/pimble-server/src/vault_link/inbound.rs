//! Remote -> local (live)

use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_remote_notification(
    handler: &RpcHandler,
    client: &PimbleClient,
    store_id: StoreId,
    key_id: Uuid,
    link_id: &str,
    notif: StoreChangedNotification,
    echoes: &Arc<EchoTracker>,
    progress: &mut Progress,
) -> anyhow::Result<()> {
    if let StoreChangeKind::VaultReported { doc_id, device, blob, account } = &notif.change_kind {
        if progress.reports_ok {
            let heard = HeardFrom { device, account: account.as_deref(), at: Utc::now() };
            answer_report(handler, client, store_id, key_id, link_id, doc_id, heard, blob, echoes, progress).await?;
        }
        return Ok(());
    }
    let StoreChangeKind::VaultAppended { doc_id, seq, part } = &notif.change_kind else {
        // A vault store only ever produces `VaultAppended`; anything else
        // reaching here would be a plain store's kinds, which can't happen
        // for a store this link's remote considers a vault twin.
        return Ok(());
    };

    // Identity first: every `vaultAppend` this link makes carries its own
    // `link_id` (see `push_update`), so an echo of it back through this same
    // subscription is recognized directly, the same way `apply_edit`'s
    // `client_id` already works. The seen-seq set is a second guard for
    // anything that reaches the server without a `client_id` (an older
    // caller, or the CLI/web client), not the primary mechanism — dropping
    // by `seq >= last_seq` instead would be wrong the moment a peer is also
    // appending concurrently, since this link's own seq is then not
    // reliably the highest.
    if !protocol::should_apply(notif.source_client_id.as_deref(), link_id) {
        debug!("Vault link for store {} doc {:?}: dropping our own echoed append by id (seq {})", store_id, doc_id, seq);
        progress.cursor(doc_id).mark(*seq);
        return Ok(());
    }
    if echoes.take_if_present(doc_id, *seq) {
        debug!("Vault link for store {} doc {:?}: dropping our own echoed append by seq (seq {})", store_id, doc_id, seq);
        progress.cursor(doc_id).mark(*seq);
        return Ok(());
    }

    let Some(blob) = &notif.update else {
        warn!("Vault link for store {} doc {:?}: VaultAppended with no blob; skipping", store_id, doc_id);
        return Ok(());
    };
    progress.keyring.remote_docs.insert(doc_id.as_str());

    // One part of an append sent in parts: held until its group is whole.
    let group = match part {
        Some(part) if progress.keyring.pulled.contains(&doc_id.as_str()) => match progress.parts.take(&doc_id.as_str(), *seq, *part, blob.clone()) {
            Some(group) => Some(group),
            None => return Ok(()),
        },
        _ => None,
    };

    // A document not read in this connection is one that entered this
    // account's scope since (created by another member, or moved into the
    // share): what came before this append never reached this replica, so
    // it is read from its cursor, which brings its wraps too.
    if !progress.keyring.pulled.contains(&doc_id.as_str()) {
        pull_doc(handler, client, store_id, doc_id, link_id, progress).await?;
        // Debounced like any live structural update: a create is two
        // documents' appends, and the parent's list is the next one.
        handler.schedule_repair(store_id);
        return Ok(());
    }

    let (mark, unit) = match &group {
        Some((mark, parts)) => (*mark, Unit::Parts { mark: *mark, parts: parts.iter().map(|(p, b)| (*p, b.as_str())).collect() }),
        None => (protocol::Mark::One(*seq), Unit::Whole { mark: protocol::Mark::One(*seq), blob: blob.as_str() }),
    };
    // The blob is of the format the remote stated as it sent it (its
    // store's, risen to the append's before announcing it); a group's last
    // part was announced last, so its notification's covers the group
    // (docs/FORMAT_GATE_CONTRACT.md section 3).
    let from = Writer { client_id: Some(link_id), format: progress.remote.format_of(notif.format) };
    match apply_unit_locally(handler, &mut progress.keyring, store_id, doc_id, &unit, from, Repair::Debounced).await? {
        Applying::Applied(update) => {
            progress.advance(doc_id, &update);
            mark.apply(progress.cursor(doc_id));
        }
        // A data key this link has not seen: the document was given one (or
        // a new one) since its wraps were fetched. Once per key.
        Applying::UnknownKey(key_id) if progress.keyring.unresolved.insert((doc_id.as_str(), key_id)) => {
            return pull_doc(handler, client, store_id, doc_id, link_id, progress).await;
        }
        Applying::UnknownKey(_) => progress.waiting.hold(doc_id, Side::Read, protocol::WAITING_FOR_KEY),
        Applying::Unreadable(reason) => progress.waiting.hold(doc_id, Side::Read, reason),
        Applying::Skipped => {}
    }
    progress.note_cursor(doc_id);
    Ok(())
}
