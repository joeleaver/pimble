//! What share upkeep works through (crate::share)

use super::*;

/// The link's connection and keyring as the owner's share upkeep sees them
/// (module doc, "Share upkeep"): what the remote holds of a document's
/// keys, a document's data key, adding wraps, and giving a document from
/// before data keys one. Built for the length of one pass, inside the
/// link's own task, so nothing here races this device's appends.
pub(crate) struct LinkSession<'a> {
    pub(super) handler: &'a RpcHandler,
    pub(super) client: &'a PimbleClient,
    pub(super) store_id: StoreId,
    pub(super) link_key_id: Uuid,
    pub(super) progress: &'a mut Progress,
    /// Round trips made for keys so far: a pass that has a whole folder to
    /// wrap works in slices, so the link's own forwarding gets its turn.
    pub(super) calls: usize,
}

/// What the remote holds of one document's keys.
pub(crate) enum RemoteKeys {
    /// The remote has never seen the document: the link creates it when it
    /// pushes it, wrapped under every scope key that covers it (`seal_plan`).
    Absent,
    /// From before data keys: its blobs are under the store key itself.
    Keyless,
    Keys(VaultDocKeys),
}

/// What became of giving a document a data key.
pub(crate) enum Rekeyed {
    /// It has one now, and a snapshot under it stands for everything before.
    Done,
    /// Not yet: this device has not read the document's log to its head (a
    /// snapshot may only vouch for what it has applied), or the remote
    /// refused. Asked again by a later pass.
    Waiting,
    /// Someone else gave it one in the meantime: theirs stands.
    HasKeys(VaultDocKeys),
}

impl LinkSession<'_> {
    pub(crate) fn handler(&self) -> &RpcHandler {
        self.handler
    }

    pub(crate) fn client(&self) -> &PimbleClient {
        self.client
    }

    pub(crate) fn store_id(&self) -> StoreId {
        self.store_id
    }

    /// The scope key this link seals under when a document has no data key:
    /// on a whole replica, the store key.
    pub(crate) fn link_key_id(&self) -> Uuid {
        self.link_key_id
    }

    /// How many round trips this session has made for documents' keys.
    pub(crate) fn calls(&self) -> usize {
        self.calls
    }

    /// `node`'s keys on the remote: as the pull left them in the keyring,
    /// asked for when the keyring has none (a document that had none when
    /// it was pulled may have been given them since, by the member who
    /// created it or by another of the owner's devices).
    pub(crate) async fn remote_keys(&mut self, node: NodeId) -> anyhow::Result<RemoteKeys> {
        let doc_id = VaultDocId::Node(node);
        let doc = doc_id.as_str();
        if !self.progress.keyring.remote_docs.contains(&doc) {
            return Ok(RemoteKeys::Absent);
        }
        if let Some(keys) = self.progress.keyring.docs.wraps(node) {
            return Ok(RemoteKeys::Keys(keys.clone()));
        }
        self.calls += 1;
        match self.client.vault_fetch(self.store_id, doc_id.clone(), u64::MAX).await {
            Ok(fetch) => {
                self.progress.keyring.note_wraps(&doc_id, fetch.keys.clone());
                Ok(match fetch.keys {
                    Some(keys) => RemoteKeys::Keys(keys),
                    None if fetch.head == 0 => RemoteKeys::Absent,
                    None => RemoteKeys::Keyless,
                })
            }
            Err(e) if is_refusal(&e) => Ok(RemoteKeys::Absent),
            Err(e) => Err(anyhow::anyhow!("remote vaultFetch for {:?} failed: {}", doc_id, e)),
        }
    }

    /// `node`'s data key, when some scope key this device holds opens a wrap of it.
    pub(crate) async fn data_key(&mut self, node: NodeId, dek_id: Uuid) -> Option<SymmetricKey> {
        // Only ever the data key: a blob's fall back to a scope key held
        // under that id is for reading old blobs, not for wrapping.
        let scope = self.handler.keystore().store_keys(self.store_id).await;
        self.progress.keyring.docs.data_key(self.store_id, node, dek_id, &scope)
    }

    /// Add wraps of `node`'s data key (the remote merges them by scope
    /// key). `false` when the remote refused them.
    pub(crate) async fn add_wraps(&mut self, node: NodeId, keys: VaultDocKeys) -> anyhow::Result<bool> {
        let doc_id = VaultDocId::Node(node);
        self.calls += 1;
        match self.client.vault_set_doc_keys(self.store_id, doc_id.clone(), keys.clone()).await {
            Ok(()) => {}
            Err(e) if is_refusal(&e) => {
                debug!("Vault link for store {} doc {:?}: wraps refused ({})", self.store_id, doc_id, e);
                return Ok(false);
            }
            Err(e) => return Err(anyhow::anyhow!("remote vaultSetDocKeys for {:?} failed: {}", doc_id, e)),
        }
        // The keyring's copy follows the remote's merge.
        let mut merged = keys;
        if let Some(held) = self.progress.keyring.docs.wraps(node).filter(|held| held.dek_id == merged.dek_id) {
            for wrap in &held.wraps {
                if !merged.wraps.iter().any(|w| w.scope_key_id == wrap.scope_key_id) {
                    merged.wraps.push(wrap.clone());
                }
            }
        }
        self.progress.keyring.note_wraps(&doc_id, Some(merged));
        Ok(true)
    }

    /// Give `node`, a document from before data keys, a data key wrapped
    /// under `scope_key_ids`, and replace its log (blobs under the store
    /// key, which no recipient of a share holds) with a snapshot under the
    /// new key. Only when this device has applied the log to its head: the
    /// snapshot deletes what it covers. The keys go first and the snapshot
    /// second, because the other order could leave a snapshot nobody has
    /// the key of where the log used to be; in between, the document reads
    /// as it did to everyone who holds the store key.
    pub(crate) async fn give_data_key(&mut self, node: NodeId, scope_key_ids: &[Uuid]) -> anyhow::Result<Rekeyed> {
        let doc_id = VaultDocId::Node(node);
        let doc = doc_id.as_str();
        self.calls += 1;
        let fetch = match self.client.vault_fetch(self.store_id, doc_id.clone(), u64::MAX).await {
            Ok(fetch) => fetch,
            Err(e) if is_refusal(&e) => return Ok(Rekeyed::Waiting),
            Err(e) => return Err(anyhow::anyhow!("remote vaultFetch for {:?} failed: {}", doc_id, e)),
        };
        if let Some(keys) = fetch.keys {
            self.progress.keyring.note_wraps(&doc_id, Some(keys.clone()));
            return Ok(Rekeyed::HasKeys(keys));
        }
        if fetch.head == 0 || self.progress.cursor(&doc_id).applied_through() != fetch.head {
            return Ok(Rekeyed::Waiting);
        }

        let scope = self.handler.keystore().store_keys(self.store_id).await;
        let Some((dek_id, dek, keys)) = protocol::new_data_key(self.store_id, node, scope_key_ids, &scope) else {
            return Ok(Rekeyed::Waiting);
        };
        // Without the store key's wrap the owner's other devices could not
        // read what comes after.
        if !keys.wraps.iter().any(|w| w.scope_key_id == self.link_key_id) {
            return Ok(Rekeyed::Waiting);
        }

        self.progress.file.rekeying.insert(doc.clone());
        self.progress.unsaved = true;
        self.progress.save_if_unsaved().await;
        match self.client.vault_set_doc_keys(self.store_id, doc_id.clone(), keys.clone()).await {
            Ok(()) => {}
            Err(e) if is_refusal(&e) => {
                self.progress.file.rekeying.remove(&doc);
                self.progress.unsaved = true;
                return Ok(Rekeyed::Waiting);
            }
            Err(e) => return Err(anyhow::anyhow!("remote vaultSetDocKeys for {:?} failed: {}", doc_id, e)),
        }
        // Another device of the owner's may have done the same a moment
        // ago, and the remote keeps whichever keys came last: look before
        // sealing anything under ours.
        let after = self
            .client
            .vault_fetch(self.store_id, doc_id.clone(), u64::MAX)
            .await
            .map_err(|e| anyhow::anyhow!("remote vaultFetch for {:?} failed: {}", doc_id, e))?;
        match after.keys {
            Some(held) if held.dek_id == dek_id => {
                self.progress.keyring.docs.hold(node, dek_id, dek);
                self.progress.keyring.note_wraps(&doc_id, Some(held));
            }
            other => {
                self.progress.file.rekeying.remove(&doc);
                self.progress.unsaved = true;
                self.progress.keyring.note_wraps(&doc_id, other.clone());
                return Ok(match other {
                    Some(held) => Rekeyed::HasKeys(held),
                    None => Rekeyed::Waiting,
                });
            }
        }
        info!("Vault link for store {}: document {} has a data key now (it came under a share)", self.store_id, node);
        Ok(if self.finish_rekey(node).await? { Rekeyed::Done } else { Rekeyed::Waiting })
    }

    /// The documents whose snapshot under their new data key is still owed.
    pub(crate) fn rekeying(&self) -> Vec<NodeId> {
        self.progress.file.rekeying.iter().filter_map(|doc| match VaultDocId::parse(doc)? {
            VaultDocId::Node(id) => Some(id),
            VaultDocId::Tree | VaultDocId::Blob(_) => None,
        }).collect()
    }

    /// The second half of [`LinkSession::give_data_key`]: the snapshot.
    /// `false` while it cannot be made (the log has entries this device has
    /// not applied); the mark stays and a later pass asks again.
    pub(crate) async fn finish_rekey(&mut self, node: NodeId) -> anyhow::Result<bool> {
        let doc_id = VaultDocId::Node(node);
        let doc = doc_id.as_str();
        self.calls += 1;
        let fetch = match self.client.vault_fetch(self.store_id, doc_id.clone(), u64::MAX).await {
            Ok(fetch) => fetch,
            Err(e) if is_refusal(&e) => return Ok(false),
            Err(e) => return Err(anyhow::anyhow!("remote vaultFetch for {:?} failed: {}", doc_id, e)),
        };
        self.progress.keyring.note_wraps(&doc_id, fetch.keys.clone());
        if fetch.keys.is_none() {
            // The keys never landed (a crash between the mark and the
            // call): the document is as it was, and the pass starts over.
            self.progress.file.rekeying.remove(&doc);
            self.progress.unsaved = true;
            return Ok(false);
        }
        if self.progress.cursor(&doc_id).applied_through() != fetch.head {
            return Ok(false);
        }
        if !upload_snapshot(self.handler, self.client, self.store_id, doc_id.clone(), self.link_key_id, fetch.head, self.progress).await? {
            return Ok(false);
        }
        self.progress.note_snapshot(&doc_id, fetch.head);
        self.progress.file.rekeying.remove(&doc);
        self.progress.unsaved = true;
        self.progress.save_if_unsaved().await;
        Ok(true)
    }
}

/// What a connection's first pass could not finish, asked for again on a
/// timer. Answers whether anything new was read.
///
/// - A document left unread for want of its key (see `Keyring::unread`).
/// - A share's recipient holds a list that names a child it does not hold:
///   a document another member created whose append was sent before it was
///   in the scope, or one its owner moved into the share (the scope is
///   published a moment after the tree edit, docs/NODE_DOCUMENT_CONTRACT.md
///   section 5: "a fetch that fails and is retried on the next set
///   publish"). Nothing announces a publish, so the remote is asked what it
///   lists now, and whatever is new is read. A whole replica awaits
///   nothing: what its lists name and it does not hold is missing, and
///   repair's to settle.
pub(super) async fn pull_pending(handler: &RpcHandler, client: &PimbleClient, store_id: StoreId, link_id: &str, progress: &mut Progress) -> anyhow::Result<bool> {
    let mut pulled = false;

    let unread: Vec<String> = progress.keyring.unread.iter().filter(|(_, left)| **left > 0).map(|(doc, _)| doc.clone()).collect();
    for doc in unread {
        if let Some(left) = progress.keyring.unread.get_mut(&doc) {
            *left -= 1;
        }
        let Some(doc_id) = VaultDocId::parse(&doc) else { continue };
        pull_doc(handler, client, store_id, &doc_id, link_id, progress).await?;
        pulled |= !progress.keyring.unread.contains_key(&doc);
    }

    let awaited = {
        let manager = handler.store_manager_handle();
        let manager = manager.read().await;
        manager.awaited_docs(store_id)
    };
    if !awaited.is_empty() {
        let listed = client.vault_list_docs(store_id).await.map_err(|e| anyhow::anyhow!("remote vaultListDocs failed: {}", e))?;
        for doc in listed {
            if doc.doc_id == VaultDocId::Tree || progress.keyring.pulled.contains(&doc.doc_id.as_str()) {
                continue;
            }
            progress.keyring.remote_docs.insert(doc.doc_id.as_str());
            if let Some(dek_id) = doc.dek_id {
                progress.keyring.note_listed(&doc.doc_id, dek_id);
            }
            progress.note_snapshot(&doc.doc_id, doc.snapshot_seq);
            pull_doc(handler, client, store_id, &doc.doc_id, link_id, progress).await?;
            pulled = true;
        }
    }
    if pulled {
        handler.repair_store_tree(store_id).await;
    }
    Ok(pulled)
}
