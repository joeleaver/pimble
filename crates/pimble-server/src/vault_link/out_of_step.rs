//! Out of step, said (docs/CONVERGENCE_CONTRACT.md section 4)

use super::*;

/// Why `node_id` differs from what the other devices hold, when it does
/// (`pimble_rpc::vault::out_of_step_reason`, the browser's judgement too),
/// and which kind of reason it is.
/// What this device holds counts as unsent while the remote is not known to
/// hold it (`pushed_sv`) or a send of it was refused (marked).
#[allow(clippy::too_many_arguments)]
pub(super) fn reason_for(
    doc: &pimble_crdt::HeldDoc,
    heard: Option<&HashMap<String, Heard>>,
    progress: &Progress,
    doc_id: &VaultDocId,
    pushes: bool,
    names: &dyn Fn(Option<&str>) -> protocol::Whose,
    now: DateTime<Utc>,
) -> Option<(pimble_core::OutOfStepKind, String)> {
    let local = protocol::Report::of(doc);
    let doc_key = doc_id.as_str();
    let unsent = progress.is_dirty(doc_id) || pimble_crdt::state_vector_exceeds(&local.state_vector, &progress.known(doc_id)).unwrap_or(true);
    let heard = heard.into_iter().flatten().map(|(device, h)| (device.as_str(), &h.report, h.account.as_deref(), (now - h.at).num_days()));
    protocol::out_of_step_reason(&progress.device, &doc_key, &local, doc.missing().is_some(), heard, &progress.answered, unsent, pushes, names)
}

/// Judge every document again, `elapsed` after the last time, with the
/// link connected: a difference that has lasted `ServerConfig::out_of_step_after`
/// of connected time makes the document out of step (a warning in the log,
/// and the list `getStoreSync` carries), and one that closes clears it at
/// once (an info line). A document waiting parked is said with since when it
/// has waited (kept across restarts, in `sync-state.json`), and one whose
/// parked update was set aside says so for a month (section 5).
pub(super) async fn judge_steps(handler: &RpcHandler, store_id: StoreId, progress: &mut Progress, elapsed: Duration) {
    let after = handler.out_of_step_after();
    let now = Utc::now();
    let people = crate::people::cached(handler, store_id).await;
    let own_account = handler.keystore().account().await.map(|account| account.user_id);
    let names = |account: Option<&str>| protocol::whose(account, own_account.as_deref(), |id| people.name_of(id, None).map(str::to_string));
    let (reasons, parked) = {
        let manager = handler.store_manager_handle();
        let manager = manager.read().await;
        let Ok(tree) = manager.tree(store_id) else { return };
        let access = manager.store_access(store_id);
        let mut reasons: HashMap<NodeId, (pimble_core::OutOfStepKind, String)> = HashMap::new();
        // Every document held, tombstones too: what is set aside is judged
        // over all of them (`settle_parked`).
        let parked: HashMap<NodeId, Vec<u8>> = manager.doc_ids(store_id).unwrap_or_default().into_iter().filter_map(|id| tree.doc(id).and_then(|d| d.missing()).map(|m| (id, m))).collect();
        for node_id in tree.list_node_ids() {
            let Some(doc) = tree.doc(node_id) else { continue };
            let doc_id = VaultDocId::Node(node_id);
            let pushes = access.allows_write() || (access.allows_comment() && manager.is_discussion(store_id, node_id));
            if let Some(reason) = reason_for(doc, progress.heard.get(&doc_id.as_str()), progress, &doc_id, pushes, &names, now) {
                reasons.insert(node_id, reason);
            }
        }
        (reasons, parked)
    };
    // Since when each parked update has waited for what it waits for: the
    // 24 hours of section 5 count from here, across restarts.
    let gone: Vec<String> = progress.convergence.file.parked.keys().filter(|doc| NodeId::parse(doc).map_or(true, |id| !parked.contains_key(&id))).cloned().collect();
    for doc in gone {
        progress.convergence.not_waiting(&doc);
    }
    let mut waiting_since: HashMap<NodeId, DateTime<Utc>> = HashMap::new();
    for (node_id, missing) in &parked {
        waiting_since.insert(*node_id, progress.convergence.waiting_since(&VaultDocId::Node(*node_id).as_str(), missing, now));
    }

    progress.steps.retain(|node_id, candidate| {
        if reasons.contains_key(node_id) {
            return true;
        }
        if candidate.marked {
            info!("Vault link for store {} doc {}: in step again (it was out of step since {})", store_id, node_id, candidate.since.to_rfc3339());
        }
        false
    });
    for (node_id, (kind, reason)) in reasons {
        // A difference first seen now has lasted no time yet: the time since
        // the last judgment was before it was seen.
        let candidate = match progress.steps.entry(node_id) {
            std::collections::hash_map::Entry::Occupied(entry) => {
                let candidate = entry.into_mut();
                candidate.held += elapsed;
                candidate
            }
            std::collections::hash_map::Entry::Vacant(entry) => entry.insert(Candidate { since: now, held: Duration::ZERO, reason: reason.clone(), kind, marked: false }),
        };
        candidate.reason = reason;
        candidate.kind = kind;
        if candidate.held >= after && !candidate.marked {
            // Every kind is logged: diagnostics see what the note does not say.
            warn!("Vault link for store {} doc {}: out of step since {}: {}", store_id, node_id, candidate.since.to_rfc3339(), candidate.reason);
            candidate.marked = true;
        }
    }
    let mut list: std::collections::BTreeMap<String, pimble_core::OutOfStep> = std::collections::BTreeMap::new();
    for (node_id, candidate) in progress.steps.iter().filter(|(_, c)| c.marked) {
        let since = match candidate.kind {
            pimble_core::OutOfStepKind::Waiting => waiting_since.get(node_id).copied().unwrap_or(candidate.since),
            _ => candidate.since,
        };
        list.insert(node_id.to_string(), pimble_core::OutOfStep { node_id: *node_id, since, reason: candidate.reason.clone(), kind: candidate.kind });
    }
    // What was set aside, said quietly where nothing else is said of the note.
    for doc in progress.convergence.file.set_aside.keys() {
        let Ok(node_id) = NodeId::parse(doc) else { continue };
        if list.contains_key(doc) || parked.contains_key(&node_id) {
            continue;
        }
        if let Some(record) = progress.convergence.latest_set_aside(doc, now) {
            list.insert(doc.clone(), pimble_core::OutOfStep { node_id, since: record.at, reason: protocol::SET_ASIDE_REASON.to_string(), kind: pimble_core::OutOfStepKind::SetAside });
        }
    }
    progress.waiting.set_out_of_step_all(list);
}

/// Section 5, what cannot be had: every parked update that has waited
/// `ServerConfig::set_aside_after` (24 hours) with every device that reported
/// the document lacking what it waits for, or that another device's report
/// says it set aside, or that this device set aside before and has parked
/// again (read again from a log or snapshot that still carried it), is
/// dropped from the document. The log says what was set aside, the record
/// (`sync-state.json`'s `convergence`) feeds the note's Properties, this device reports
/// again at once (saying what it set aside), and a snapshot through what it
/// has read takes the entry that carried it out of the log, so no fresh
/// reader parks it again. Only with reports working: without them nobody can
/// say who holds what.
#[allow(clippy::too_many_arguments)]
pub(super) async fn settle_parked(handler: &RpcHandler, client: &PimbleClient, store_id: StoreId, key_id: Uuid, link_id: &str, echoes: &Arc<EchoTracker>, progress: &mut Progress) -> anyhow::Result<()> {
    let now = Utc::now();
    let after = chrono::Duration::from_std(handler.set_aside_after()).unwrap_or_else(|_| chrono::Duration::seconds(protocol::SET_ASIDE_AFTER_SECS));
    let parked: Vec<(NodeId, Vec<u8>)> = {
        let manager = handler.store_manager_handle();
        let manager = manager.read().await;
        let Ok(tree) = manager.tree(store_id) else { return Ok(()) };
        manager.doc_ids(store_id).unwrap_or_default().into_iter().filter_map(|id| tree.doc(id).and_then(|d| d.missing()).map(|m| (id, m))).collect()
    };
    for (node_id, missing) in parked {
        let doc_id = VaultDocId::Node(node_id);
        let doc = doc_id.as_str();
        let why = if progress.convergence.set_aside_before(&doc, &missing) {
            "set aside here before"
        } else {
            if !progress.reports_ok {
                continue;
            }
            let since = progress.convergence.waiting_since(&doc, &missing, now);
            let heard = progress.heard.get(&doc).into_iter().flatten().map(|(_, h)| (&h.report, (now - h.at).num_days()));
            match protocol::set_aside_due(&missing, since, now, after, heard) {
                protocol::SetAsideDue::Held => {
                    progress.convergence.restart(&doc, now);
                    continue;
                }
                protocol::SetAsideDue::Wait => continue,
                protocol::SetAsideDue::Waited => "it waited the whole time",
                protocol::SetAsideDue::SetAsideElsewhere => "another device set it aside",
            }
        };
        let since = progress.convergence.file.parked.get(&doc).map(|p| p.since);
        let dropped = {
            let manager = handler.store_manager_handle();
            let mut manager = manager.write().await;
            let dropped = manager.tree_mut(store_id).ok().and_then(|tree| tree.doc_mut(node_id)).and_then(|mut d| d.set_aside_parked());
            if dropped.is_some() {
                let _ = manager.mark_dirty(store_id, node_id);
            }
            dropped
        };
        let Some(dropped) = dropped else { continue };
        handler.schedule_content_flush(store_id);
        let whose = "another device";
        if why == "set aside here before" {
            info!("Vault link for store {} doc {}: set aside again an update this device set aside before, waiting for {} ({}'s changes)", store_id, node_id, pimble_crdt::describe_state_vector(&dropped), whose);
        } else {
            warn!(
                "Vault link for store {} doc {}: set aside an update from {} that waited since {} for changes no device that reported holds ({}): {}",
                store_id,
                node_id,
                whose,
                since.map(|s| s.to_rfc3339()).unwrap_or_else(|| "now".into()),
                pimble_crdt::describe_state_vector(&dropped),
                why
            );
            progress.convergence.record_set_aside(&doc, protocol::SetAsideRecord::new(&dropped, now));
        }
        progress.convergence.not_waiting(&doc);
        if progress.reports_ok {
            progress.report_due.insert(doc.clone(), progress.runtime.now());
        }
        if let Err(e) = snapshot_after_set_aside(handler, client, store_id, key_id, link_id, &doc_id, echoes, progress).await {
            warn!("Vault link for store {} doc {}: the snapshot after setting aside failed ({}); the log still carries what was set aside", store_id, node_id, e);
        }
    }
    progress.save_if_unsaved().await;
    Ok(())
}

/// Take what was set aside out of the log: a snapshot of the document as it
/// is now, through every entry this device has read (`applied_through`: the
/// entry that carried the set-aside update is one of them, dealt with). When
/// nothing newer than the snapshot held is there to stamp, a change that
/// changes nothing (the diff from this document's own vector: no structs,
/// its delete set) is appended first, so the new snapshot replaces the old
/// one that may carry it. Only on a device that writes the document.
#[allow(clippy::too_many_arguments)]
pub(super) async fn snapshot_after_set_aside(handler: &RpcHandler, client: &PimbleClient, store_id: StoreId, key_id: Uuid, link_id: &str, doc_id: &VaultDocId, echoes: &Arc<EchoTracker>, progress: &mut Progress) -> anyhow::Result<()> {
    if !progress.keyring.remote_docs.contains(&doc_id.as_str()) || !may_push(handler, store_id, doc_id).await {
        return Ok(());
    }
    if progress.cursor(doc_id).applied_through() <= progress.snapshot_seq(doc_id) {
        let VaultDocId::Node(node_id) = doc_id else { return Ok(()) };
        let own = {
            let manager = handler.store_manager_handle();
            let manager = manager.read().await;
            manager.node_state_vector(store_id, *node_id).map_err(|e| anyhow::anyhow!("{}", e))?
        };
        let (_, nothing_new) = doc_diff(handler, store_id, doc_id, &own).await?;
        if append_blob(handler, client, store_id, doc_id.clone(), key_id, link_id, &nothing_new, echoes, progress).await? != Appended::Yes {
            return Ok(());
        }
    }
    let upto = progress.cursor(doc_id).applied_through();
    if upto > progress.snapshot_seq(doc_id) && upload_snapshot(handler, client, store_id, doc_id.clone(), key_id, upto, progress).await? {
        progress.note_snapshot(doc_id, upto);
        info!("Vault link for store {} doc {:?}: a snapshot through seq {} takes what was set aside out of the log", store_id, doc_id, upto);
    }
    Ok(())
}

/// How often a connected link judges whether its documents are in step: a
/// fifth of the window, between a tenth of a second and half a minute.
pub(super) fn steps_every(after: Duration) -> Duration {
    (after / 5).clamp(Duration::from_millis(100), Duration::from_secs(30))
}
