//! State reports and comparing (docs/CONVERGENCE_CONTRACT.md, wave 1)

use super::*;

/// What this device holds of `node_id` now; `None` when it does not hold it.
pub(super) async fn report_of(handler: &RpcHandler, store_id: StoreId, node_id: NodeId) -> Option<protocol::Report> {
    let manager = handler.store_manager_handle();
    let manager = manager.read().await;
    let tree = manager.tree(store_id).ok()?;
    tree.entry(node_id).map(protocol::Report::of_entry)
}

/// The documents this replica holds that the remote holds too: the ones it
/// reports on and compares.
pub(super) async fn held_on_both(handler: &RpcHandler, store_id: StoreId, progress: &Progress) -> Vec<VaultDocId> {
    let manager = handler.store_manager_handle();
    let manager = manager.read().await;
    manager
        .doc_ids(store_id)
        .unwrap_or_default()
        .into_iter()
        .map(VaultDocId::Node)
        .filter(|doc_id| progress.keyring.remote_docs.contains(&doc_id.as_str()))
        .collect()
}

/// At connect, once the reconcile is done: read every device's reports of
/// the documents this replica holds and answer each that lacks something
/// held here, then report every document whose report the remote does not
/// already hold as it is. A remote from before reports answers
/// method-not-found, and the link goes on as it did before them.
pub(super) async fn compare_at_connect(
    handler: &RpcHandler,
    client: &PimbleClient,
    store_id: StoreId,
    key_id: Uuid,
    link_id: &str,
    echoes: &Arc<EchoTracker>,
    progress: &mut Progress,
) -> anyhow::Result<()> {
    progress.reported.clear();
    progress.report_due.clear();
    progress.heard.clear();
    progress.reports_ok = progress.reports_enabled;
    if !progress.reports_ok {
        return Ok(());
    }
    let held = held_on_both(handler, store_id, progress).await;
    for batch in held.chunks(protocol::REPORTS_BATCH) {
        let reports = match client.vault_reports(store_id, batch.to_vec()).await {
            Ok(reports) => reports,
            Err(e) if e.is_method_not_found() => {
                info!("Vault link for store {}: the remote takes no state reports (an older Pimble server); syncing without them", store_id);
                progress.reports_ok = false;
                return Ok(());
            }
            Err(e) => return Err(anyhow::anyhow!("remote vaultReports failed: {}", e)),
        };
        for report in reports {
            let heard = HeardFrom { device: &report.device, account: report.account.as_deref(), at: report.at };
            answer_report(handler, client, store_id, key_id, link_id, &report.doc_id, heard, &report.blob, echoes, progress).await?;
        }
    }
    send_reports(handler, client, store_id, key_id, held, progress).await?;
    progress.save_if_unsaved().await;
    Ok(())
}

/// Seal and store this device's report of each of `docs` that the remote
/// holds and whose report it does not already hold as it is now, several at
/// a time. A document with no key this device may seal under is not
/// reported; one the remote will not take a report of is left; anything else
/// that fails is the connection's.
pub(super) async fn send_reports(handler: &RpcHandler, client: &PimbleClient, store_id: StoreId, key_id: Uuid, docs: Vec<VaultDocId>, progress: &mut Progress) -> anyhow::Result<()> {
    if !progress.reports_ok {
        return Ok(());
    }
    let mut sealed: Vec<(VaultDocId, Vec<u8>, String)> = Vec::new();
    for doc_id in docs {
        let VaultDocId::Node(node_id) = doc_id else { continue };
        let doc = doc_id.as_str();
        // Never a document the remote lacks: sealing one would make it a
        // data key, and a report is no way to create a document.
        if !progress.keyring.remote_docs.contains(&doc) {
            continue;
        }
        let Some(report) = report_of(handler, store_id, node_id).await else { continue };
        // What this device set aside of it, so a device holding the same
        // parked update sets it aside too (section 5).
        let report = report.with_aside(progress.convergence.aside_of(&doc));
        let plaintext = report.encode();
        if progress.reported.get(&doc) == Some(&plaintext) {
            continue;
        }
        let (seal_key_id, key) = match seal_plan(handler, client, store_id, &doc_id, key_id, progress).await {
            Ok(Seal::With { key_id, key }) => (key_id, key),
            Ok(_) => continue,
            Err(e) => {
                debug!("Vault link for store {} doc {:?}: not reported ({})", store_id, doc_id, e);
                continue;
            }
        };
        let blob = protocol::seal_report(store_id, node_id, seal_key_id, &key, &report);
        sealed.push((doc_id, plaintext, blob));
    }
    let device = progress.device.clone();
    for batch in sealed.chunks(protocol::REPORTS_IN_FLIGHT) {
        let sent = futures::future::join_all(batch.iter().map(|(doc_id, _, blob)| client.vault_report(store_id, doc_id.clone(), &device, blob.clone()))).await;
        for ((doc_id, plaintext, _), result) in batch.iter().zip(sent) {
            match result {
                Ok(()) => {
                    progress.reported.insert(doc_id.as_str(), plaintext.clone());
                }
                Err(e) if e.is_method_not_found() => {
                    info!("Vault link for store {}: the remote takes no state reports (an older Pimble server); syncing without them", store_id);
                    progress.reports_ok = false;
                    return Ok(());
                }
                Err(e @ pimble_client::ClientError::Server { .. }) => {
                    debug!("Vault link for store {} doc {:?}: the remote would not take its report ({})", store_id, doc_id, e);
                }
                Err(e) => return Err(anyhow::anyhow!("remote vaultReport for {:?} failed: {}", doc_id, e)),
            }
        }
    }
    Ok(())
}

/// Another device's report of `doc_id` (read at connect, or heard live):
/// when this device holds something it lacks, and has not answered that
/// same report already, append the diff from it
/// (`pimble_rpc::vault::Comparing`). A report that will not open here is
/// ignored, and so is this device's own (beyond noting what the remote holds
/// of it). A reader's replica answers nothing: it never appends.
#[allow(clippy::too_many_arguments)]
pub(super) async fn answer_report(
    handler: &RpcHandler,
    client: &PimbleClient,
    store_id: StoreId,
    key_id: Uuid,
    link_id: &str,
    doc_id: &VaultDocId,
    from_device: HeardFrom<'_>,
    blob: &str,
    echoes: &Arc<EchoTracker>,
    progress: &mut Progress,
) -> anyhow::Result<()> {
    let device = from_device.device;
    let VaultDocId::Node(node_id) = doc_id else { return Ok(()) };
    let doc = doc_id.as_str();
    let scope = handler.keystore().store_keys(store_id).await;
    let report = match progress.keyring.docs.open_report(store_id, *node_id, blob, &scope) {
        Ok(report) => report,
        Err(e) => {
            debug!("Vault link for store {} doc {:?}: device {}'s report does not open here ({}); ignoring it", store_id, doc_id, device, e);
            return Ok(());
        }
    };
    if device == progress.device {
        progress.reported.insert(doc, report.encode());
        return Ok(());
    }
    // Heard, whatever comes of it: what tells whether the document is in
    // step (section 4).
    progress
        .heard
        .entry(doc.clone())
        .or_default()
        .insert(device.to_string(), Heard { report: report.clone(), account: from_device.account.map(str::to_string), at: from_device.at });
    if !may_push(handler, store_id, doc_id).await {
        return Ok(());
    }
    // A test's fault: this device answers nobody for now, so another device
    // has only the log to read from (what a crash test checks).
    if handler.link_faults().is_some_and(|faults| faults.deaf_to_reports()) {
        return Ok(());
    }
    let Some(local) = report_of(handler, store_id, *node_id).await else { return Ok(()) };
    let Some(from) = progress.answered.owed(&progress.device, &doc, device, &local, &report) else { return Ok(()) };
    let (_, diff) = doc_diff(handler, store_id, doc_id, &from).await?;
    if !progress.parts_ok && diff.len() > MAX_CATCH_UP_BLOB {
        progress.mark_dirty(doc_id);
        progress.waiting.hold(doc_id, Side::Send, protocol::TOO_LARGE_FOR_REMOTE);
        return Ok(());
    }
    info!(
        "Vault link for store {} doc {:?}: device {} lacks part of what this device holds ({}); sending {} bytes",
        store_id,
        doc_id,
        device,
        pimble_crdt::describe_state_vector(&report.state_vector),
        diff.len()
    );
    match append_blob(handler, client, store_id, doc_id.clone(), key_id, link_id, &diff, echoes, progress).await? {
        Appended::Yes => {
            progress.advance(doc_id, &diff);
            progress.note_answered(&doc, device, &report);
        }
        Appended::Refused => progress.mark_dirty(doc_id),
    }
    Ok(())
}

/// How often a connected link asks again what a notification it never got
/// would have told it ([`recheck`]).
pub(super) const RECHECK_EVERY: Duration = Duration::from_secs(60);
/// The same under a test's faults (`crate::faults`), so a run settles in seconds.
pub(super) const RECHECK_EVERY_UNDER_FAULTS: Duration = Duration::from_secs(2);

/// What a lost notification would have brought, asked for again (wave 3,
/// found by the fault test). A `VaultAppended` that never reached this link
/// leaves the document behind its log until the next append to it or the
/// next reconnect, and a `VaultReported` that never came leaves another
/// device's lack unanswered just as long; a connection can last all day.
/// So every [`RECHECK_EVERY`]: the remote's listing, and every document whose
/// head moved since it was last listed and that this device has not read
/// through is read from its cursor; then every device's reports again, each
/// answered as at a connect (what was answered once is not answered again,
/// so this sends nothing that has not changed).
#[allow(clippy::too_many_arguments)]
pub(super) async fn recheck(handler: &RpcHandler, client: &PimbleClient, store_id: StoreId, key_id: Uuid, link_id: &str, echoes: &Arc<EchoTracker>, progress: &mut Progress) -> anyhow::Result<()> {
    let listing = client.vault_list_docs_response(store_id).await.map_err(|e| anyhow::anyhow!("remote vaultListDocs failed: {}", e))?;
    if listing.epoch.is_some() && listing.epoch != progress.file.epoch {
        // The twin was built again: the next connect reads it from the start.
        return Err(anyhow::anyhow!("the remote's logs changed under this connection"));
    }
    let mut behind = false;
    for doc in listing.docs {
        if doc.doc_id == VaultDocId::Tree {
            continue;
        }
        let key = doc.doc_id.as_str();
        let moved = progress.listed_heads.insert(key.clone(), doc.head) != Some(doc.head);
        if moved && doc.head > progress.cursor(&doc.doc_id).applied_through() {
            info!("Vault link for store {} doc {:?}: the log holds entries this device never heard of (through {}); reading them", store_id, doc.doc_id, doc.head);
            pull_doc(handler, client, store_id, &doc.doc_id, link_id, progress).await?;
            behind = true;
        }
    }
    if behind {
        handler.schedule_repair(store_id);
    }
    if !progress.reports_ok {
        return Ok(());
    }
    let held = held_on_both(handler, store_id, progress).await;
    for batch in held.chunks(protocol::REPORTS_BATCH) {
        let reports = match client.vault_reports(store_id, batch.to_vec()).await {
            Ok(reports) => reports,
            Err(e) if e.is_method_not_found() => return Ok(()),
            Err(e) => return Err(anyhow::anyhow!("remote vaultReports failed: {}", e)),
        };
        for report in reports {
            let heard = HeardFrom { device: &report.device, account: report.account.as_deref(), at: report.at };
            answer_report(handler, client, store_id, key_id, link_id, &report.doc_id, heard, &report.blob, echoes, progress).await?;
        }
    }
    // And this device's own, where the remote's is not what it holds now (a
    // report that did not go through).
    send_reports(handler, client, store_id, key_id, held, progress).await?;
    progress.save_if_unsaved().await;
    Ok(())
}
