
use super::*;

/// What a connect attempt ends with when the relay says the store's owner
/// is not there (docs/RELAY_CONTRACT.md: close code 4404, `owner offline`).
/// Not a failure to report: the link is `Offline` and tries again.
#[derive(Debug)]
pub(super) struct OwnerOffline;

impl std::fmt::Display for OwnerOffline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the relay answers `owner offline`")
    }
}

impl std::error::Error for OwnerOffline {}

/// Wait out a backoff, recording which documents change locally meanwhile.
pub(super) async fn note_local_changes_for(
    local: &mut LocalChanges,
    progress: &mut Progress,
    store_id: StoreId,
    link_id: &str,
    wait: Duration,
) {
    let mut deadline = progress.runtime.sleep(wait);
    loop {
        tokio::select! {
            _ = &mut deadline => break,
            change = local.recv() => match change {
                // On the disk at once, not at the end of the wait: a device
                // stopped in it (a browser tab closed, a crash) must still
                // know at its next start what changed here. Only a document
                // newly marked is a write. To a share's member it is the only
                // record of a create made while down (`full_reconcile` offers
                // an unseen document only when it is marked).
                Ok(change) => {
                    progress.note(store_id, link_id, &change);
                    progress.save_if_unsaved().await;
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    progress.mark_all_dirty();
                    progress.save_if_unsaved().await;
                }
                Err(broadcast::error::RecvError::Closed) => {
                    (&mut deadline).await;
                    break;
                }
            },
        }
    }
    progress.save_if_unsaved().await;
}

/// Where a connect attempt went, and with what: kept by the retry loop so
/// that a failure at a relayed endpoint can be asked about
/// (`crate::relay_probe::owner_is_offline`).
pub(super) struct Reached {
    pub(super) url: Url,
    pub(super) token: String,
    pub(super) via_relay: bool,
}

/// Mint a fresh JWT from the currently signed-in account and connect to the
/// store's twin with it as `Bearer`. Fails with what `crate::grant::mint`
/// fails with (no account signed in or an expired session, which wait for a
/// sign-in; the accounts service unavailable, retried with the longer
/// backoff of `crate::link_retry`), or a connection failure. A link to this
/// computer's own relay face mints too: the face verifies the account's
/// JWTs as the hosted server does (docs/RELAY_CONTRACT.md), which is what
/// carries the owner's grant to it.
///
/// Where the twin is (see [`LinkEndpoint`]): this process's relay face,
/// started here if it is not running, with the store's twin open on it; or
/// the endpoint the accounts service names for the store in the same answer
/// that carries the token, and failing that the one `sync.json` holds.
///
/// `ask_first`: the last attempt met `owner offline`. The relay is asked
/// whether that still holds before anything else is tried, so a store whose
/// owner stays away costs one short connection a try and the link never
/// leaves `Offline` for it; `on_the_way` runs once the answer is that the
/// owner is there.
pub(super) async fn connect(
    handler: &RpcHandler,
    store_id: StoreId,
    endpoint: &LinkEndpoint,
    reached: &mut Option<Reached>,
    ask_first: bool,
    on_the_way: impl std::future::Future<Output = ()>,
) -> anyhow::Result<PimbleClient> {
    if handler.link_faults().is_some_and(|faults| faults.is_offline()) {
        return Err(anyhow::anyhow!("this device has no network (a fault the test injected)"));
    }
    let (account, minted) = crate::grant::mint(handler).await?;
    let (url, token, via_relay) = match endpoint {
        LinkEndpoint::RelayFace => {
            let url = handler
                .relay()
                .prepare(handler, store_id, &account, &minted.token, false)
                .await
                .map_err(|e| anyhow::anyhow!("sharing from this computer is not up yet: {}", e))?;
            (url, minted.token.clone(), false)
        }
        LinkEndpoint::Remote(saved) => {
            let reach = minted.reach(store_id, Some(saved)).map_err(|e| anyhow::anyhow!(e))?;
            let via_relay = if reach.via_relay {
                note_endpoint(handler, store_id, &reach.url).await;
                true
            } else {
                // Not listed: the store is hosted, or this account holds
                // nothing of it any more. `sync.json` says which it was.
                let manager = handler.store_manager_handle();
                let manager = manager.read().await;
                manager.read_sync_config(store_id).await.ok().flatten().is_some_and(|config| config.via_relay)
            };
            (reach.url, reach.token, via_relay)
        }
    };
    if ask_first {
        if via_relay && crate::relay_probe::owner_is_offline(handler.http(), &url, &token).await {
            return Err(anyhow::Error::new(OwnerOffline));
        }
        on_the_way.await;
    }
    *reached = Some(Reached { url: url.clone(), token: token.clone(), via_relay });
    let auth = AuthMethod::Bearer { token };
    PimbleClient::connect_announcing(url.as_str(), &auth, Some(&handler.announced_format()))
        .await
        .map_err(|e| anyhow::anyhow!("{}", pimble_client::describe_connect_error(&url, &e)))
}

/// The accounts service names an endpoint of the store's own: `sync.json`
/// says so from now on (`Store::relay`, and where the next connect falls
/// back to). Best effort, like every other note the link keeps there.
/// Every judgement input is copied as it is, under the write lock it was
/// read under, so the write takes no `seq` of the structure index
/// (docs/STRUCTURE_INDEX_CONTRACT.md section 2.1).
pub(super) async fn note_endpoint(handler: &RpcHandler, store_id: StoreId, url: &Url) {
    let manager = handler.store_manager_handle();
    let mut manager = manager.write().await;
    let Ok(Some(mut config)) = manager.read_sync_config(store_id).await else { return };
    if config.via_relay && config.remote.url == *url {
        return;
    }
    info!("Vault link for store {}: it is served from its owner's computer, through {}", store_id, url);
    config.via_relay = true;
    config.remote.url = url.clone();
    let written = manager.write_sync_config(store_id, &config).await;
    drop(manager);
    match written {
        // Copied inputs change nothing, so this is `None`; should the file
        // have differed from what the store holds, the change is announced.
        Ok(at) => handler.notify_access_changed(store_id, at).await,
        Err(e) => warn!("Vault link for store {}: could not record where the store is reached: {}", store_id, e),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn connect_and_sync(
    handler: &RpcHandler,
    endpoint: &LinkEndpoint,
    key_id: Uuid,
    link_id: &str,
    link: &LinkState,
    local: &mut LocalChanges,
    progress: &mut Progress,
    reached_synced: &mut bool,
    reached: &mut Option<Reached>,
    owner_was_offline: bool,
    shares: &mut ShareSide,
) -> anyhow::Result<()> {
    let store_id = link.store_id;
    // `Syncing` says a connection is being made. While a relayed store's
    // owner is away none is: the link stays `Offline` until the relay says
    // otherwise, and does not flap at every try.
    if !owner_was_offline {
        set_state(handler, link, SyncState::Syncing).await;
    }

    let owner = refresh_grant(handler, store_id).await;
    let connected_as = crate::grant::grant_shape(handler, store_id).await;
    // Who is who in the store's shares, beside the connection rather than
    // in its way (docs/PRESENCE_CONTRACT.md section 3).
    spawn_people_refresh(handler, store_id);
    let mut client = connect(handler, store_id, endpoint, reached, owner_was_offline, set_state(handler, link, SyncState::Syncing)).await?;
    if let Some(bytes) = handler.link_faults().and_then(|faults| faults.page_bytes()) {
        client.set_vault_page_bytes(bytes);
    }
    let client = Arc::new(client);
    // What the last connection learned of the remote's documents and their
    // wraps is asked again; data keys already unwrapped stay.
    progress.keyring.forget_remote();

    // Subscribed before the reconcile, not after it: an append that lands
    // between the pull and the subscription would otherwise be seen by
    // neither. Anything the pull already applied arrives again here and
    // merges to nothing.
    //
    // Nothing is reconciled or sent to a remote that cannot read the store,
    // and a remote that refuses this side ends the link
    // (docs/FORMAT_GATE_CONTRACT.md section 4, `crate::format_link`).
    let remote_formats = crate::format_link::check_remote(handler, &client, store_id).await?;
    progress.remote = remote_formats;
    let subscribed = if progress.reports_enabled { client.subscribe_store_changes_with_reports(store_id).await } else { client.subscribe_store_changes(store_id).await };
    let remote_sub = subscribed.map_err(|e| crate::format_link::refused(e, format_args!("subscribe to {} storeChanged failed", endpoint)))?;

    // Read from here on by a task of its own, whatever this one is busy with.
    let inbox = Inbox::reading(handler, remote_sub, link_id, &progress.device);

    // Whatever changed locally while no connection was up is not pushed as
    // the deltas it arrived as (the link was not there to push them in
    // order); the documents are marked and the reconcile pushes what the
    // remote lacks of each.
    loop {
        match local.try_recv() {
            Ok(change) => progress.note(store_id, link_id, &change),
            Err(broadcast::error::TryRecvError::Lagged(_)) => progress.mark_all_dirty(),
            Err(_) => break,
        }
    }

    let echoes = Arc::new(EchoTracker::new());
    local.during(store_id, link_id, full_reconcile(handler, &client, store_id, key_id, link_id, progress, &echoes)).await?;
    send_changed(handler, &client, store_id, key_id, link_id, &echoes, progress, local).await?;

    let runtime = handler.runtime().clone();
    let mut save_tick = runtime.interval(PROGRESS_SAVE_EVERY);
    let grant_check_every = handler.grant_check_every();
    let mut grant_tick = runtime.interval_at(runtime.now() + grant_check_every, grant_check_every);
    let mut awaited_wait = AWAITED_POLL;
    let mut awaited_poll = runtime.sleep(awaited_wait);

    set_state(handler, link, SyncState::Synced { last_sync: Utc::now() }).await;
    *reached_synced = true;
    info!("Vault link for store {} connected to {}", store_id, endpoint);
    // Presence rides beside the edits, sealed under each document's data key
    // (docs/PRESENCE_CONTRACT.md sections 2 and 9), for as long as this
    // connection lives.
    let _presence = crate::presence_link::spawn(handler, Arc::clone(&client), store_id, link_id, true);
    // Pictures ride beside the documents that name them, each a document of
    // its own on the twin (docs/IMAGES_CONTRACT.md "Replication"), for as
    // long as this connection lives.
    let pictures = crate::pictures::spawn_copier(
        handler,
        store_id,
        crate::pictures::VaultRemote { handler: handler.clone(), client: Arc::clone(&client), store_id, link_key_id: key_id, link_id: link_id.to_string() },
    )
    .await;
    pictures.all();

    // The shares' upkeep at connect: a pass as soon as the loop below turns
    // (reconciled first, so the pass judges the converged tree), and the
    // key sweep beside it.
    shares.upkeep.connected(handler, store_id, owner);
    shares.sweep_kick.notify_one();

    // Shared from this computer: the twin now holds everything this store
    // does. Members are let in once the shares' upkeep has settled too (the
    // scopes published, every document wrapped under its shares' keys), so
    // that nobody connects to a twin that was built again a moment ago and
    // finds their share empty; or after a while regardless.
    let mut announce_by = matches!(endpoint, LinkEndpoint::RelayFace).then(|| runtime.now() + ANNOUNCE_WAIT);
    let mut announce_check = runtime.interval(ANNOUNCE_CHECK_EVERY);

    // What the other devices say they hold, answered, and then what this one
    // holds, said (docs/CONVERGENCE_CONTRACT.md sections 1-2).
    local.reporting_all();
    local.during(store_id, link_id, compare_at_connect(handler, &client, store_id, key_id, link_id, &echoes, progress)).await?;

    let steps_every = steps_every(handler.out_of_step_after());
    let mut steps_tick = runtime.interval_at(runtime.now() + steps_every, steps_every);
    let mut steps_last = runtime.now();
    // A test's faults (`crate::faults`): this device's network going away
    // is noticed within a tick.
    let faults_on = handler.link_faults().is_some();
    let mut fault_tick = runtime.interval(Duration::from_millis(100));
    // What a lost notification would have brought (wave 3, found by the
    // fault test): asked again every so often, never only at a reconnect.
    let recheck_every = handler.link_faults().map_or(RECHECK_EVERY, |faults| faults.recheck_every().unwrap_or(RECHECK_EVERY_UNDER_FAULTS));
    let mut recheck_tick = runtime.interval_at(runtime.now() + recheck_every, recheck_every);

    loop {
        // What changed here while the last turn was busy with something long.
        local.hand_over(store_id, &mut shares.upkeep, progress);
        let missed = local.take_missed();
        if missed > 0 {
            return Err(missed_local_changes(missed, progress).await);
        }
        send_changed(handler, &client, store_id, key_id, link_id, &echoes, progress, local).await?;
        flush_waiting(handler, link, progress).await;
        let next_report = progress.next_report_due();
        let cursor_save = progress.cursor_save_due;
        tokio::select! {
            // More changed while those were sent: round again, the other
            // branches getting their turns in between.
            () = std::future::ready(()), if local.has_more() => {}
            // Read positions, a moment after they moved, behind their
            // documents (`Progress::save_if_unsaved`).
            _ = runtime.sleep_until(cursor_save.unwrap_or_else(|| runtime.now())), if cursor_save.is_some() => {
                progress.save_if_unsaved().await;
            }
            _ = steps_tick.tick() => {
                let now = runtime.now();
                judge_steps(handler, store_id, progress, now - steps_last).await;
                steps_last = now;
                local.during(store_id, link_id, settle_parked(handler, &client, store_id, key_id, link_id, &echoes, progress)).await?;
            }
            _ = runtime.sleep_until(next_report.unwrap_or_else(|| runtime.now())), if next_report.is_some() => {
                let due = progress.take_due_reports();
                local.during(store_id, link_id, send_reports(handler, &client, store_id, key_id, due, progress)).await?;
            }
            _ = announce_check.tick(), if announce_by.is_some() => {
                let waited_out = announce_by.is_some_and(|by| runtime.now() >= by);
                if waited_out || crate::share::settled(handler, store_id).await {
                    handler.relay().ready(store_id).await;
                    announce_by = None;
                }
            }
            _ = recheck_tick.tick() => {
                local.during(store_id, link_id, recheck(handler, &client, store_id, key_id, link_id, &echoes, progress)).await?;
            }
            _ = fault_tick.tick(), if faults_on => {
                if handler.link_faults().is_some_and(|faults| faults.is_offline()) {
                    progress.save_if_unsaved().await;
                    return Err(anyhow::anyhow!("this device lost its network (a fault the test injected)"));
                }
            }
            arrival = inbox.next() => {
                match arrival {
                    Arrival::Notification(_) if handler.link_faults().is_some_and(|faults| faults.take_dropped_notification()) => {
                        debug!("Vault link for store {}: a notification from the remote was lost (a fault the test injected)", store_id);
                    }
                    Arrival::Notification(notif) => {
                        local.during(store_id, link_id, handle_remote_notification(handler, &client, store_id, key_id, link_id, *notif, &echoes, progress)).await?;
                        set_state(handler, link, SyncState::Synced { last_sync: Utc::now() }).await;
                    }
                    Arrival::Behind => {
                        info!("Vault link for store {}: more came from the remote than this link holds at once; asking what it missed", store_id);
                        local.during(store_id, link_id, recheck(handler, &client, store_id, key_id, link_id, &echoes, progress)).await?;
                        if let Some(faults) = handler.link_faults() {
                            faults.note_asked_again();
                        }
                    }
                    Arrival::Ended(reason) => return Err(anyhow::anyhow!(reason)),
                }
            }
            change = local.recv() => {
                match change {
                    Ok(local_change) => {
                        // Whoever made it, this link's own applies included:
                        // a member's create and another device's move change
                        // what is under a share as much as an edit made here.
                        shares.upkeep.note(store_id, &local_change);
                        progress.note_report_due(store_id, &local_change);
                        let doc = changed_doc(store_id, link_id, &local_change);
                        // A store risen above what the remote reads sends it
                        // nothing more (`append_blob`'s format gate), and
                        // the document is carried by the next link.
                        // More than one append's worth may change while one
                        // goes out (an import, a deleted subtree).
                        let forwarded = local.during(store_id, link_id, forward_local_change(handler, &client, store_id, key_id, link_id, local_change, &echoes, progress)).await;
                        if let Err(e) = forwarded {
                            // Taken off the channel and not delivered: the
                            // next reconcile has to carry it.
                            if let Some(doc) = doc {
                                progress.mark_dirty(&doc);
                            }
                            progress.save_if_unsaved().await;
                            return Err(e);
                        }
                        set_state(handler, link, SyncState::Synced { last_sync: Utc::now() }).await;
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        return Err(missed_local_changes(n, progress).await);
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        return Err(anyhow::anyhow!("local change broadcast closed"));
                    }
                }
            }
            _ = save_tick.tick() => {
                progress.save_if_unsaved().await;
            }
            // A role the owner changed, another share of the store, a
            // removal: what this connection may do was settled by the token
            // it was made with, so the answer is to connect again, which
            // reads the grant and mints a token from it.
            _ = grant_tick.tick() => {
                spawn_people_refresh(handler, store_id);
                let now = local.during(store_id, link_id, crate::grant::grant_shape(handler, store_id)).await;
                if now.is_some() && now != connected_as {
                    info!("Vault link for store {}: the account's grant on it has changed; connecting again", store_id);
                    progress.save_if_unsaved().await;
                    return Ok(());
                }
            }
            // Upkeep that fails is tried again, and never takes the link
            // down with it: the link is the path of this device's own
            // edits, and a connection that really is gone shows in the
            // branches above.
            _ = crate::share::until(&runtime, shares.upkeep.due()) => {
                let mut session = LinkSession { handler, client: &client, store_id, link_key_id: key_id, progress: &mut *progress, calls: 0 };
                if let Err(e) = local.during(store_id, link_id, shares.upkeep.run(&mut session, &shares.sweep_kick)).await {
                    warn!("Vault link for store {}: share upkeep failed ({}); trying again shortly", store_id, e);
                    shares.upkeep.retry_later();
                }
            }
            command = shares.next_command() => {
                if let ShareCommand::ReadAgain(ids) = command {
                    local.during(store_id, link_id, read_again(handler, &client, store_id, link_id, &ids, progress)).await?;
                    continue;
                }
                if let ShareCommand::Resend(ids) = command {
                    // Whole states as fresh appends: whatever part of them a
                    // device missed, it merges now.
                    for id in ids {
                        let doc_id = VaultDocId::Node(id);
                        if !progress.keyring.remote_docs.contains(&doc_id.as_str()) {
                            continue;
                        }
                        // Once per state: a document sent again whole and
                        // still as it was is in the log already, whole, for
                        // whoever lacks it. A loop that cannot settle (a gap
                        // nobody can fill) asked again every ten minutes and
                        // got the same bytes each time (wave 3).
                        let state = report_of(handler, store_id, id).await.map(|r| r.encode());
                        if state.is_some() && progress.resent.get(&doc_id.as_str()) == state.as_ref() {
                            debug!("Vault link for store {}: node {} was sent again whole as it is now already; not again", store_id, id);
                            continue;
                        }
                        match local.during(store_id, link_id, push_full(handler, &client, store_id, doc_id.clone(), key_id, link_id, &echoes, progress)).await {
                            Ok(()) => {
                                if let Some(state) = state {
                                    progress.resent.insert(doc_id.as_str(), state);
                                }
                            }
                            Err(e) => warn!("Vault link for store {}: sending node {} again failed: {}", store_id, id, e),
                        }
                    }
                    continue;
                }
                let mut session = LinkSession { handler, client: &client, store_id, link_key_id: key_id, progress: &mut *progress, calls: 0 };
                if let Err(e) = local.during(store_id, link_id, shares.upkeep.command(&mut session, command, &shares.sweep_kick)).await {
                    warn!("Vault link for store {}: share upkeep failed ({}); trying again shortly", store_id, e);
                    shares.upkeep.retry_later();
                }
            }
            _ = &mut awaited_poll => {
                // Quiet again the moment nothing is awaited; slower while
                // what is awaited stays away.
                let pulled = local.during(store_id, link_id, pull_pending(handler, &client, store_id, link_id, progress)).await?;
                awaited_wait = if pulled { AWAITED_POLL } else { (awaited_wait * 2).min(MAX_AWAITED_POLL) };
                awaited_poll.reset(runtime.now() + awaited_wait);
            }
        }
    }
}

/// `missed` changes made here went by unread: which documents they were of is
/// not known, so every one is offered at the next connect.
async fn missed_local_changes(missed: u64, progress: &mut Progress) -> anyhow::Error {
    progress.mark_all_dirty();
    progress.save_if_unsaved().await;
    anyhow::anyhow!("missed {} local notifications (broadcast lag); reconnecting to reconcile", missed)
}

/// Ask the accounts service again who is who in the store's shares
/// (`crate::people`); a name someone chose reaches this device within one
/// [`crate::grant::GRANT_CHECK_EVERY`].
pub(super) fn spawn_people_refresh(handler: &RpcHandler, store_id: StoreId) {
    drop(crate::people::refresh_in_background(handler, store_id));
}

/// Read again, from the accounts service, how the signed-in account holds
/// this store (`crate::grant::refresh`: `sync.json`, a partial replica's
/// scope roots, the roots among them that have ended), and bring the
/// keystore in line with it: a share's key handed over since the replica was
/// added. Best effort: the token the connect mints next is what the hosted
/// server judges, and a link with no account or no network fails there,
/// with its backoff.
///
/// Answers whether the account is an owner of the store, as far as the
/// rows say (`None`: they could not be read), which is what decides whether
/// this device keeps the store's shares up (`crate::share`).
pub(super) async fn refresh_grant(handler: &RpcHandler, store_id: StoreId) -> Option<bool> {
    let crate::grant::Held { owner, account } = crate::grant::refresh(handler, store_id, "Vault link").await?;
    let manager = handler.store_manager_handle();

    // The scope keys: a share's recipient's shares', or the store key and,
    // on a device that holds the whole store, the key of every share in it
    // (the nodes that carry a share's marker): the device that made a share
    // uploads an envelope of its key for the owner's own account too, which
    // is how their other devices come to read what a recipient creates.
    let (roots, shared_nodes) = {
        let manager = manager.read().await;
        let roots = manager.scope_roots(store_id);
        let shared_nodes: Vec<NodeId> = match manager.tree(store_id) {
            Ok(tree) if roots.is_empty() => tree
                .list_node_ids()
                .into_iter()
                .filter(|id| tree.get_node_info(*id).is_ok_and(|info| info.custom.contains_key(pimble_core::custom_keys::SHARE)))
                .collect(),
            _ => Vec::new(),
        };
        (roots, shared_nodes)
    };
    // `roots` empty is the store key's scope (`fetch_scope_keys`).
    let mut scopes = vec![roots];
    if !shared_nodes.is_empty() {
        scopes.push(shared_nodes);
    }
    for scope in scopes {
        if let Err(e) = fetch_scope_keys(handler, &account, store_id, &scope).await {
            debug!("Vault link for store {}: could not fetch scope keys: {}", store_id, e);
        }
    }
    Some(owner)
}

/// Fetch and unwrap the scope keys the signed-in account has been handed
/// for `store_id` (the store key when `roots` is empty, else each share's)
/// into the keystore. An envelope is believed when the account itself or
/// one of the store's owners, as the accounts service lists them, signed
/// it; one that does not verify is skipped. Answers the key a link of this
/// replica encrypts under when a document has no data key: the store key
/// last listed, or the first share's first key; `None` when no key has
/// reached the account (a share whose owner's devices have not been online
/// since the grant).
pub(crate) async fn fetch_scope_keys(
    handler: &RpcHandler,
    account: &crate::keystore::SignedInAccount,
    store_id: StoreId,
    roots: &[NodeId],
) -> anyhow::Result<Option<Uuid>> {
    let own_signer = account.keys.public_keys().signing;
    let scopes: Vec<Option<&NodeId>> = if roots.is_empty() { vec![None] } else { roots.iter().map(Some).collect() };
    let mut link_key: Option<Uuid> = None;
    for scope in scopes {
        let grants = crate::cloud::get_store_keys(handler.http(), &account.url, &account.session, &store_id.to_string(), scope).await?;
        for grant in &grants.envelopes {
            let Ok(key_id) = grant.key_id.parse::<Uuid>() else {
                warn!("Store {}: the cloud service returned a bad key id {:?}; skipping it", store_id, grant.key_id);
                continue;
            };
            let signer = grants.expected_signer(&grant.envelope, &own_signer);
            match pimble_crypto::unwrap_key(&grant.envelope, &account.keys, signer) {
                Ok(key) => {
                    handler.keystore().add_store_key(store_id, key_id, &key).await?;
                    // The store key: the last listed, as always. A share's:
                    // the first root's, which is the replica's first root.
                    if roots.is_empty() || link_key.is_none() {
                        link_key = Some(key_id);
                    }
                }
                Err(e) => warn!("Store {}: a key envelope for key {} did not verify ({}); skipping it", store_id, key_id, e),
            }
        }
    }
    Ok(link_key)
}
