//! Full reconcile (link start)

use super::*;

/// Pull every node document the remote lists, repair the tree once they are
/// all in, then push, for every document this store holds, whatever the
/// remote lacks: the whole document when the remote has never seen it (the
/// seeding step `cloudHostStore` depends on), otherwise the diff since the
/// state the remote is known to hold, for a document that is ahead of it or
/// that changed while the link was down (see `Progress`).
pub(super) async fn full_reconcile(
    handler: &RpcHandler,
    client: &PimbleClient,
    store_id: StoreId,
    key_id: Uuid,
    link_id: &str,
    progress: &mut Progress,
    echoes: &Arc<EchoTracker>,
) -> anyhow::Result<()> {
    let listing = client.vault_list_docs_response(store_id).await.map_err(|e| anyhow::anyhow!("remote vaultListDocs failed: {}", e))?;
    // Which logs these are. A relayed store's twin that was deleted is built
    // again by its owner's link (docs/RELAY_CONTRACT.md), and its logs count
    // from 1 again: every number this device kept, and everything it
    // believed the remote held, was about logs that are gone.
    if let Some(epoch) = &listing.epoch {
        match &progress.file.epoch {
            Some(read) if read != epoch => {
                info!("Vault link for store {}: the remote's logs are not the ones this device read (its twin was built again); reading them from the start and offering every document again", store_id);
                progress.forget_remote_logs(store_id).await;
                progress.file.epoch = Some(epoch.clone());
            }
            Some(_) => {}
            None => {
                progress.file.epoch = Some(epoch.clone());
                progress.unsaved = true;
            }
        }
    }
    let remote_docs = listing.docs;
    progress.parts_ok = listing.parts;
    progress.parts.clear();

    // Where each document's log has been read to. A replica whose `last_seq`
    // predates gap-aware cursors reads everything once more from the start
    // (a merge repeated is nothing; an entry skipped is lost).
    let refetch_all = progress.file.cursor_version < CURSOR_VERSION;
    if refetch_all {
        info!("Vault link for store {}: reading every document's log once from the start", store_id);
    }
    progress.cursors.clear();
    let mut remote_heads: HashMap<VaultDocId, u64> = HashMap::new();
    for doc in remote_docs {
        if doc.doc_id == VaultDocId::Tree {
            // The layout before this one kept the tree in a document of its
            // own; a twin hosted then still lists it. Nothing reads it: the
            // migrated node documents carry the tree now.
            debug!("Vault link for store {}: skipping the retired tree document (head {})", store_id, doc.head);
            continue;
        }
        let applied_through = if refetch_all { 0 } else { progress.last_seq(&doc.doc_id) };
        progress.cursors.insert(doc.doc_id.as_str(), VaultCursor::starting_at(applied_through));
        progress.note_snapshot(&doc.doc_id, doc.snapshot_seq);
        progress.keyring.remote_docs.insert(doc.doc_id.as_str());
        if let Some(dek_id) = doc.dek_id {
            progress.keyring.note_listed(&doc.doc_id, dek_id);
        }
        progress.listed_heads.insert(doc.doc_id.as_str(), doc.head);
        remote_heads.insert(doc.doc_id, doc.head);
    }

    for doc_id in remote_heads.keys() {
        pull_doc(handler, client, store_id, doc_id, link_id, progress).await?;
    }
    // Every document is in before the tree is judged (see `Repair::Later`).
    handler.repair_store_tree(store_id).await;

    // Held as a reader: nothing is pushed, and nothing marked is forgotten
    // (a repair this replica made for itself goes out if the role changes).
    // Held as a commenter: the discussions only, the same way.
    let (doc_ids, access, partial, discussions): (Vec<VaultDocId>, StoreAccess, bool, HashSet<NodeId>) = {
        let manager = handler.store_manager_handle();
        let manager = manager.read().await;
        let mut ids = manager.doc_ids(store_id).unwrap_or_default();
        let partial = !manager.scope_roots(store_id).is_empty();
        if partial {
            // The remote takes a new document of a share's member under a
            // parent it already knows to be in the share: a note in a folder
            // as new as itself goes after the folder.
            if let Ok(tree) = manager.tree(store_id) {
                ids = parents_first(ids, |id| NewDocument::of(tree, id).parent_id);
            }
        }
        let discussions = ids.iter().copied().filter(|id| manager.is_discussion(store_id, *id)).collect();
        (ids.into_iter().map(VaultDocId::Node).collect(), manager.store_access(store_id), partial, discussions)
    };
    if !access.allows_comment() {
        if progress.file.cursor_version != CURSOR_VERSION {
            progress.file.cursor_version = CURSOR_VERSION;
            progress.unsaved = true;
        }
        progress.save_if_unsaved().await;
        return Ok(());
    }
    let mut refused = false;
    for doc_id in doc_ids {
        if !access.allows_write() && !matches!(&doc_id, VaultDocId::Node(id) if discussions.contains(id)) {
            if progress.is_dirty(&doc_id) {
                progress.mark_dirty(&doc_id);
                refused = true;
            }
            continue;
        }
        let unseen = remote_heads.get(&doc_id).copied().unwrap_or(0) == 0;
        // To a share's recipient "not listed" is also what a document its
        // owner moved out of the share looks like: held here, no longer
        // this account's. That one was on the remote once, and this device
        // has it on record from when it read or sent it. One with no record
        // was made here and never went out, whatever ended the process
        // before it could, and is offered: nothing has to be written down
        // when it is made.
        if partial && unseen && !progress.is_dirty(&doc_id) && progress.was_on_remote(&doc_id) {
            continue;
        }
        let known = if unseen { pimble_crdt::empty_state_vector() } else { progress.known(&doc_id) };
        // Whether anything is owed is judged before a diff is encoded
        // (docs/STRUCTURE_INDEX_CONTRACT.md wave 0): a state vector is a few
        // bytes, a diff from what the remote holds is the document's whole
        // history when it is new to it, and a reconnect between replicas in
        // step owes nothing of any document. The vector cannot see a
        // deletion (a delete moves no clock), which is what `dirty` is for:
        // every change made while no connection could carry it, and every
        // push that failed, marks its document, so a delete-only edit is
        // owed through the mark, never through the vector. The state reports
        // that follow the reconcile (`compare_at_connect`) compare delete
        // digests too, and heal what both missed.
        let state_vector = doc_state_vector(handler, store_id, &doc_id).await?;
        // An undecodable vector reads as "ahead": pushing too much is a
        // merge to nothing, pushing too little is a lost edit.
        let ahead = pimble_crdt::state_vector_exceeds(&state_vector, &known).unwrap_or(true);
        if !(unseen || ahead || progress.is_dirty(&doc_id)) {
            // Nothing of it is owed: nothing of it waits to be sent.
            progress.waiting.clear(&doc_id, Side::Send);
            continue;
        }
        refused |= !push_owed(handler, client, store_id, &doc_id, &known, key_id, link_id, progress, echoes).await?;
    }
    if refused {
        // `dirty_all` stood for every document; the refused ones are
        // marked one by one now, so it can go and they stay.
        if progress.file.dirty_all {
            progress.file.dirty_all = false;
            progress.unsaved = true;
        }
    } else {
        progress.clear_all_dirty();
    }
    if progress.file.cursor_version != CURSOR_VERSION {
        progress.file.cursor_version = CURSOR_VERSION;
        progress.unsaved = true;
    }
    progress.save_if_unsaved().await;

    Ok(())
}

/// `ids`, each after the one `parent_of` names for it when that is among them.
/// Parents that go round in a circle are broken somewhere: every id comes
/// once.
fn parents_first(ids: Vec<NodeId>, parent_of: impl Fn(NodeId) -> Option<NodeId>) -> Vec<NodeId> {
    let held: HashSet<NodeId> = ids.iter().copied().collect();
    let mut placed = HashSet::with_capacity(ids.len());
    let mut ordered = Vec::with_capacity(ids.len());
    let mut upwards = Vec::new();
    for id in ids {
        let mut next = Some(id);
        while let Some(at) = next.filter(|at| held.contains(at) && placed.insert(*at)) {
            upwards.push(at);
            next = parent_of(at);
        }
        ordered.extend(upwards.drain(..).rev());
    }
    ordered
}

/// Send what `doc_id` has beyond `known`, the state the remote is known to
/// hold of it (empty for one it has never seen: the whole document). `false`
/// when it could not go and waits, marked, for a later connect; every other
/// document still goes.
#[allow(clippy::too_many_arguments)]
async fn push_owed(
    handler: &RpcHandler,
    client: &PimbleClient,
    store_id: StoreId,
    doc_id: &VaultDocId,
    known: &[u8],
    key_id: Uuid,
    link_id: &str,
    progress: &mut Progress,
    echoes: &Arc<EchoTracker>,
) -> anyhow::Result<bool> {
    // The vector and the diff are read together, under one lock: an edit
    // merged since the caller looked is in both or in neither.
    let (local_sv, diff) = match doc_diff(handler, store_id, doc_id, known).await {
        Ok(read) => read,
        // A document whose file is gone or broken here waits, marked, for
        // its file (docs/DOCS_AT_REST_CONTRACT.md section 5); the others
        // are sent.
        Err(e) if pimble_store::StoreError::is_unreadable_message(&e.to_string()) => {
            warn!("Vault link for store {} doc {:?}: not sent: {}", store_id, doc_id, e);
            progress.mark_dirty(doc_id);
            return Ok(false);
        }
        Err(e) => return Err(e),
    };
    if !progress.parts_ok && diff.len() > MAX_CATCH_UP_BLOB {
        warn!(
            "Vault link for store {} doc {:?}: a catch-up push of {} bytes is over what the remote takes in one blob, and it takes nothing in parts; the document waits",
            store_id, doc_id, diff.len()
        );
        progress.mark_dirty(doc_id);
        progress.waiting.hold(doc_id, Side::Send, protocol::TOO_LARGE_FOR_REMOTE);
        return Ok(false);
    }
    // A document's first blob is its whole integrated state: the diff from
    // an empty vector (`known` is empty for an unseen document). An update
    // parked here behind a gap is not in it: a parked update is not sent on
    // by the device that parked it (docs/CONVERGENCE_CONTRACT.md wave 2);
    // it came from a log, which still has it, and the device that holds
    // what it waits for sends both. `push_full` sends the same.
    match append_blob(handler, client, store_id, doc_id.clone(), key_id, link_id, &diff, echoes, progress).await? {
        Appended::Yes => {
            progress.set_known(doc_id, &local_sv);
            progress.clear_dirty(doc_id);
            Ok(true)
        }
        Appended::Refused => {
            progress.mark_dirty(doc_id);
            Ok(false)
        }
    }
}

/// Send the documents that changed here while the link was busy
/// ([`LocalChanges::during`]), as many as are waiting now, each once and as
/// it is. Each is marked until it is out, so one the connection drops under
/// is the next reconcile's.
#[allow(clippy::too_many_arguments)]
pub(super) async fn send_changed(
    handler: &RpcHandler,
    client: &PimbleClient,
    store_id: StoreId,
    key_id: Uuid,
    link_id: &str,
    echoes: &Arc<EchoTracker>,
    progress: &mut Progress,
    local: &mut LocalChanges,
) -> anyhow::Result<()> {
    for _ in 0..local.waiting() {
        let Some(doc_id) = local.next_to_send() else { break };
        progress.mark_dirty(&doc_id);
        if !may_push(handler, store_id, &doc_id).await {
            continue;
        }
        let known = if progress.keyring.remote_docs.contains(&doc_id.as_str()) { progress.known(&doc_id) } else { pimble_crdt::empty_state_vector() };
        local.during(store_id, link_id, push_owed(handler, client, store_id, &doc_id, &known, key_id, link_id, progress, echoes)).await?;
    }
    Ok(())
}

/// Read `ids`' logs again from the start and apply them (a file written over
/// with an older copy, `ShareCommand::ReadAgain`), then repair the tree once.
/// A document the remote does not hold has nothing to give back. Asked while
/// the link was down, this runs once the next connection is up.
pub(super) async fn read_again(handler: &RpcHandler, client: &PimbleClient, store_id: StoreId, link_id: &str, ids: &[NodeId], progress: &mut Progress) -> anyhow::Result<()> {
    let mut pulled = false;
    for id in ids {
        let doc_id = VaultDocId::Node(*id);
        if !progress.keyring.remote_docs.contains(&doc_id.as_str()) {
            debug!("Vault link for store {}: node {} is not on the remote; nothing to read again", store_id, id);
            continue;
        }
        progress.read_again(&doc_id).await;
        pull_doc(handler, client, store_id, &doc_id, link_id, progress).await?;
        pulled = true;
    }
    if pulled {
        handler.repair_store_tree(store_id).await;
    }
    Ok(())
}

/// Fetch and apply everything `doc_id` has beyond what this device has read
/// without a gap. Only what was applied moves the cursor: a blob that would not
/// decrypt stays in front of it, to be asked for again. No repair here: the
/// caller repairs once every document is pulled.
pub(super) async fn pull_doc(handler: &RpcHandler, client: &PimbleClient, store_id: StoreId, doc_id: &VaultDocId, link_id: &str, progress: &mut Progress) -> anyhow::Result<()> {
    let after_seq = progress.cursor(doc_id).applied_through();
    let fetch = match client.vault_fetch(store_id, doc_id.clone(), after_seq).await {
        Ok(fetch) => fetch,
        // Listed a moment ago and out of the scope now (its owner moved it
        // out of the share): not this replica's to read any more.
        Err(e) if is_refusal(&e) => {
            debug!("Vault link for store {} doc {:?}: fetch refused ({}); leaving it", store_id, doc_id, e);
            return Ok(());
        }
        Err(e) => return Err(crate::format_link::refused(e, format_args!("remote vaultFetch for {doc_id:?} failed"))),
    };
    progress.keyring.remote_docs.insert(doc_id.as_str());
    progress.keyring.pulled.insert(doc_id.as_str());
    progress.keyring.note_wraps(doc_id, fetch.keys.clone());
    // Its blobs are of the format the remote stated once it read them
    // (docs/FORMAT_GATE_CONTRACT.md section 3).
    let from = Writer { client_id: Some(link_id), format: progress.remote.format_of(fetch.format) };
    // Read from the cursor: every group comes whole, so what was held of one
    // from the live path is not needed.
    progress.parts.forget(&doc_id.as_str());

    let mut wants_a_key = false;
    let mut incomplete = false;
    let mut unread: Option<String> = None;
    for unit in protocol::fetched_units(&fetch) {
        incomplete |= matches!(unit, Unit::Incomplete);
        if let Some(seq) = unit.mark().and_then(|mark| mark.snapshot()) {
            progress.note_snapshot(doc_id, seq);
        }
        match apply_unit_locally(handler, &mut progress.keyring, store_id, doc_id, &unit, from, Repair::Later).await? {
            Applying::Applied(update) => {
                progress.advance(doc_id, &update);
                if let Some(mark) = unit.mark() {
                    mark.apply(progress.cursor(doc_id));
                }
            }
            Applying::UnknownKey(_) => {
                wants_a_key = true;
                unread.get_or_insert_with(|| protocol::WAITING_FOR_KEY.to_string());
            }
            Applying::Unreadable(reason) => {
                unread.get_or_insert(reason);
            }
            Applying::Skipped => {}
        }
    }
    // A key that may come, or parts of a large change that did not all come
    // in this read (another device stored a snapshot while it was paged, or
    // the rest is still being appended): read again shortly, a few times,
    // rather than at the next connect. Before 2026-11-19 an incomplete one
    // waited for a reconnect, however long the connection lasted.
    if wants_a_key || incomplete {
        progress.keyring.unread.entry(doc_id.as_str()).or_insert(UNREAD_RETRIES);
    } else {
        progress.keyring.unread.remove(&doc_id.as_str());
    }
    match unread {
        Some(reason) => progress.waiting.hold(doc_id, Side::Read, reason),
        None => progress.waiting.clear(doc_id, Side::Read),
    }
    progress.note_cursor(doc_id);
    Ok(())
}

/// What became of one blob.
pub(super) enum Applying {
    /// Decrypted and merged: the update, for the caller to record that the
    /// remote holds it.
    Applied(Vec<u8>),
    /// No key this device can find opens it (its header's key id).
    UnknownKey(Uuid),
    /// It will not open or apply here, for the reason given (malformed,
    /// undecryptable under the key its header names, made by a newer Pimble,
    /// parts that are not all here, an update that would not merge): logged,
    /// never fatal to the link, and the document waits with that reason.
    Unreadable(String),
    /// The retired tree document's: nothing reads it.
    Skipped,
}

/// Whether the remote asked for a snapshot before more appends.
pub(super) fn snapshot_required(error: &pimble_client::ClientError) -> bool {
    matches!(error, pimble_client::ClientError::Server { code, .. } if *code == SNAPSHOT_REQUIRED)
}

/// Whether the remote refused this document's blob for its size: the
/// document waits, the link stays.
pub(super) fn is_document_error(error: &pimble_client::ClientError) -> bool {
    matches!(error, pimble_client::ClientError::Server { message, .. } if message.contains("per-blob limit") || message.contains("send the group again"))
}

/// Whether the remote lost track of a group being sent in parts (it
/// restarted, or a part came out of order): the group is sent again whole.
pub(super) fn group_lost(error: &pimble_client::ClientError) -> bool {
    matches!(error, pimble_client::ClientError::Server { message, .. } if message.contains("send the group again"))
}

/// The sentence a document waits with when the remote would not take it.
pub(super) fn refusal_reason(error: &pimble_client::ClientError) -> String {
    let message = match error {
        pimble_client::ClientError::Server { message, .. } => message.clone(),
        other => other.to_string(),
    };
    if message.contains("per-blob limit") {
        return protocol::TOO_LARGE_FOR_REMOTE.to_string();
    }
    if let Some(refusal) = StoreAccess::refusal_in(&message) {
        return refusal.to_string();
    }
    format!("The server would not take a change to it: {message}")
}

/// Whether the remote refused a call for this one document (it is out of
/// the account's scope now, or under a root the account only reads) as
/// opposed to failing: the document is left for later and the link stays up.
pub(crate) fn is_refusal(error: &pimble_client::ClientError) -> bool {
    let message = error.to_string();
    message.contains(crate::principal::NO_GRANT_FOR_DOCUMENT)
        || StoreAccess::refusal_in(&message).is_some()
        // The remote holds the document but cannot read its file
        // (docs/DOCS_AT_REST_CONTRACT.md section 5): that document waits for
        // a later connect, the link goes on.
        || pimble_store::StoreError::is_unreadable_message(&message)
}

/// Decrypt one unit of a document's log (a whole blob, or every part of a
/// group) and apply it locally through the handler's own
/// `apply_node_update_from`. A unit that will not open (a malformed blob, an
/// unknown key id, a decryption failure, parts made by a newer Pimble or not
/// all here) is logged and reported, never fatal to the link
/// (docs/CRYPTO_CONTRACT.md: "a blob with an unknown key id is logged and
/// skipped"); so is a blob of the retired tree document.
pub(super) async fn apply_unit_locally(
    handler: &RpcHandler,
    keyring: &mut Keyring,
    store_id: StoreId,
    doc_id: &VaultDocId,
    unit: &Unit<'_>,
    from: Writer<'_>,
    repair: Repair,
) -> anyhow::Result<Applying> {
    let VaultDocId::Node(node_id) = doc_id else {
        debug!("Vault link for store {}: skipping a blob of the retired tree document", store_id);
        return Ok(Applying::Skipped);
    };

    let scope = handler.keystore().store_keys(store_id).await;
    let plaintext = match keyring.docs.open_unit(store_id, *node_id, unit, &scope) {
        Ok(bytes) => bytes,
        Err(Unopened::NoKey(key_id)) => {
            warn!("Vault link for store {} doc {:?}: no key held for key id {}; skipping this blob", store_id, doc_id, key_id);
            return Ok(Applying::UnknownKey(key_id));
        }
        Err(e) => {
            warn!("Vault link for store {} doc {:?}: {}; skipping this blob", store_id, doc_id, e);
            return Ok(Applying::Unreadable(e.reason()));
        }
    };

    if let Err(e) = handler.apply_node_update_from(store_id, *node_id, &plaintext, from, repair, Placement::Relayed).await {
        // One document's update that will not merge holds back that
        // document, never the link.
        warn!("Vault link for store {} doc {:?}: the update would not apply: {}", store_id, doc_id, e.message());
        return Ok(Applying::Unreadable(format!("A change to it would not apply here ({}).", e.message())));
    }
    Ok(Applying::Applied(plaintext))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_document_comes_after_its_parent_and_every_one_comes_once() {
        let [root, folder, note, other, outside, round, about] = std::array::from_fn(|_| NodeId::new());
        let parents = HashMap::from([(folder, root), (note, folder), (other, outside), (round, about), (about, round)]);
        let ids = vec![note, round, other, about, folder, root];
        let ordered = parents_first(ids.clone(), |id| parents.get(&id).copied());
        let at = |id: NodeId| ordered.iter().position(|o| *o == id).unwrap();
        assert!(at(root) < at(folder) && at(folder) < at(note), "{ordered:?}");
        assert_eq!(ordered.len(), ids.len());
        assert_eq!(ordered.iter().collect::<HashSet<_>>(), ids.iter().collect(), "a parent not held is not added");
    }
}
