//! Vault stores (docs/CRYPTO_CONTRACT.md): the encrypted store's log and
//! snapshot RPCs on the hosted side, its links' reports, and the refusal
//! of every plain RPC on a vault.

use base64::Engine;
use http::Extensions;
use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::{BlobId, NodeId, StoreId, StoreKind};
use pimble_rpc::{DeleteVaultStoreRequest, EmptyResponse, encrypted_store_error, snapshot_required_error, StoreChangedNotification, StoreChangeKind, to_rpc_error, VaultAppendRequest, VaultAppendResponse, VaultDocId, VaultDocInfo, VaultDocKeys, VaultEntry, VaultFetchRequest, VaultFetchResponse, VaultListDocsRequest, VaultListDocsResponse, VaultReport, VaultReportRequest, VaultReportsRequest, VaultReportsResponse, VaultSnapshotRequest};
use pimble_store::StoreError;
use tracing::{debug, info, warn};

use crate::principal::{
    Access, authorize, authorize_service_only, comment_only_error, no_grant_for_document_error, Principal,
    principal_of, scope_roots_of,
};

use super::reach::{Reach, require_doc_write, scope_set};
use super::{invalid_params, RpcHandler};

impl RpcHandler {
    pub(super) async fn reject_if_vault(&self, store_id: StoreId) -> Result<(), ErrorObjectOwned> {
        if self.store_manager.read().await.store_kind(store_id) == Some(StoreKind::Vault) {
            return Err(encrypted_store_error(format!(
                "store {} is encrypted; use the vault API", store_id
            )));
        }
        Ok(())
    }

    pub(super) async fn handle_vault_append(&self, ext: &Extensions, request: VaultAppendRequest) -> Result<VaultAppendResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        // A commenter's append to a discussion is judged per document below.
        authorize(&principal, request.store_id, Access::Comment)?;
        self.require_readable(ext, request.store_id).await?;
        debug!("Vault append to store {} doc {:?}", request.store_id, request.doc_id);

        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine;
        let blob = URL_SAFE_NO_PAD
            .decode(&request.blob)
            .map_err(|e| to_rpc_error(format!("invalid base64url blob: {}", e)))?;

        let mut manager = self.store_manager.write().await;
        let part = request.part.map(|p| pimble_store::PartMeta { index: p.index, count: p.count, group: p.group });
        if request.part.is_some_and(|p| !p.is_valid()) {
            return Err(invalid_params("A part's index must be below its count, and the count at least 1 and at most 4096."));
        }
        // A part before the last of a new document: nothing of it lands
        // yet, so the new document's keys and scopes wait for the last.
        let lands = match part {
            Some(part) => manager.vault_completes_group(request.store_id, &request.doc_id.as_str(), part).map_err(to_rpc_error)?,
            None => true,
        };

        // A scoped member reaches its scope's documents, and may add one
        // under a parent it may write: the new id then joins every scope of
        // the member's that holds the parent, before the owner's devices
        // see it, so every other member's reads of it are in scope too
        // (docs/NODE_DOCUMENT_CONTRACT.md section 5, "Scope sets"). The
        // retired tree document is in no scope, and a document not in the
        // store whose request names no parent, or a parent outside the
        // scope, is refused like any other.
        let mut joins_scopes: Option<(Vec<NodeId>, NodeId, NodeId)> = None;
        // A new discussion, and the node it is on: joins the discussion set.
        let mut new_discussion: Option<(NodeId, NodeId)> = None;
        // A member's new picture, the node naming it, and their roots.
        let mut joins_blob_scopes: Option<(Vec<NodeId>, NodeId, BlobId)> = None;
        let scoped = Reach::of(&manager, &principal, request.store_id);
        let held = manager.vault_has_doc(request.store_id, &request.doc_id.as_str()).map_err(to_rpc_error)?;
        match (&scoped, &request.doc_id) {
            (Some(reach), VaultDocId::Node(node_id)) if reach.readable.contains(node_id) => {
                require_doc_write(&manager, &principal, &scoped, request.store_id, *node_id)?;
            }
            (Some(reach), VaultDocId::Node(node_id)) => match request.parent_id {
                Some(parent_id) if !held => {
                    // An editor's new document, or a commenter's new
                    // discussion, under a node of their scope.
                    let edits = authorize(&principal, request.store_id, Access::Write).is_ok() && reach.require(parent_id, Access::Write).is_ok();
                    if !edits {
                        if !(request.discussion && reach.commentable.contains(&parent_id)) {
                            reach.require(parent_id, Access::Write)?;
                            return Err(comment_only_error());
                        }
                    }
                    let roots = scope_roots_of(&principal, request.store_id, Access::Read).unwrap_or_default();
                    joins_scopes = Some((roots, parent_id, *node_id));
                    if request.discussion {
                        new_discussion = Some((*node_id, parent_id));
                    }
                }
                _ => return Err(no_grant_for_document_error()),
            },
            // A member's picture (docs/IMAGES_CONTRACT.md "Replication"):
            // written by an editor of the node that names it, which joins
            // it to every scope of theirs holding that node. A picture never
            // changes, so the only appends are its uploader's chunks: the
            // first creates it, and later ones are taken only while it is in
            // the member's scope (one already there that is not is refused
            // like any other document).
            (Some(reach), VaultDocId::Blob(blob)) => {
                let roots = scope_roots_of(&principal, request.store_id, Access::Read).unwrap_or_default();
                if held {
                    if !manager.vault_scope_blobs(request.store_id, &roots).contains(blob) {
                        return Err(no_grant_for_document_error());
                    }
                    authorize(&principal, request.store_id, Access::Write)?;
                } else {
                    let Some(node_id) = request.parent_id else { return Err(no_grant_for_document_error()) };
                    authorize(&principal, request.store_id, Access::Write)?;
                    reach.require(node_id, Access::Write)?;
                    joins_blob_scopes = Some((roots, node_id, *blob));
                }
            }
            (Some(_), _) => return Err(no_grant_for_document_error()),
            // The whole store: an editor writes anything; a commenter a
            // discussion, held or new.
            (None, VaultDocId::Node(node_id)) => {
                if held {
                    require_doc_write(&manager, &principal, &None, request.store_id, *node_id)?;
                } else if authorize(&principal, request.store_id, Access::Write).is_err() && !request.discussion {
                    return Err(comment_only_error());
                }
                if !held && request.discussion {
                    if let Some(parent_id) = request.parent_id {
                        new_discussion = Some((*node_id, parent_id));
                    }
                }
            }
            (None, _) => authorize(&principal, request.store_id, Access::Write)?,
        }

        // A document's first append carries its wrapped data key, stored
        // before the blob and under the same lock, so nobody can ever fetch a
        // blob whose key the server does not hold. For a document that has
        // blobs already, carried keys must name the key it is under (a retry
        // of a create whose answer was lost) and are otherwise ignored: such
        // a document's keys change only through `vaultSetDocKeys`, which
        // merges. Any other key would put a blob in the log that nobody but
        // its sender can open, and every reader's cursor would stop at it.
        if let Some(keys) = request.keys.as_ref().filter(|_| lands) {
            let doc = request.doc_id.as_str();
            if !manager.vault_has_blobs(request.store_id, &doc).map_err(to_rpc_error)? {
                let json = serde_json::to_string(keys).map_err(to_rpc_error)?;
                manager.vault_set_doc_keys(request.store_id, &doc, json).await.map_err(to_rpc_error)?;
            } else {
                let held = manager
                    .vault_doc_keys(request.store_id, &doc)
                    .map_err(to_rpc_error)?
                    .and_then(|record| serde_json::from_str::<VaultDocKeys>(&record.json).ok());
                if held.map(|held| held.dek_id) != Some(keys.dek_id) {
                    return Err(to_rpc_error(format!(
                        "document {:?} of store {} already exists under another key; fetch it before writing to it",
                        request.doc_id, request.store_id
                    )));
                }
            }
        }

        let full = |e: pimble_store::StoreError| match e {
            pimble_store::StoreError::VaultSnapshotRequired => snapshot_required_error(format!(
                "store {} document {:?}: log is at its size limit; upload a snapshot before appending more",
                request.store_id, request.doc_id
            )),
            other => to_rpc_error(other),
        };
        // What is appended is in the writer's format: the store's rises to
        // it before the entry is stored (docs/FORMAT_GATE_CONTRACT.md
        // section 3).
        if lands {
            manager.raise_format(request.store_id, self.sent_format(ext, request.format)).await.map_err(to_rpc_error)?;
        }
        let doc = request.doc_id.as_str();
        // Each entry that landed, with the part it is.
        let landed: Vec<(u64, Option<pimble_store::PartMeta>, Option<Vec<u8>>)> = match part {
            None => {
                let seq = manager.vault_append(request.store_id, &doc, blob).await.map_err(full)?;
                vec![(seq, None, None)]
            }
            Some(part) => match manager.vault_append_part(request.store_id, &doc, part, blob).await.map_err(full)? {
                pimble_store::PartAppended::Held => {
                    let (log_bytes, snapshot_bytes) = manager.vault_sizes(request.store_id, &doc).map_err(to_rpc_error)?;
                    return Ok(VaultAppendResponse { seq: 0, first_seq: None, log_bytes: Some(log_bytes), snapshot_bytes: Some(snapshot_bytes) });
                }
                pimble_store::PartAppended::Landed(entries) => entries.into_iter().map(|e| (e.seq, e.part, Some(e.blob))).collect(),
            },
        };
        let seq = landed.last().map(|(seq, _, _)| *seq).unwrap_or(0);
        let first_seq = part.and(landed.first().map(|(seq, _, _)| *seq));
        let (log_bytes, snapshot_bytes) = manager.vault_sizes(request.store_id, &doc).map_err(to_rpc_error)?;
        let answer = VaultAppendResponse { seq, first_seq, log_bytes: Some(log_bytes), snapshot_bytes: Some(snapshot_bytes) };
        if let Some((roots, parent_id, node_id)) = joins_scopes {
            manager.vault_extend_scopes(request.store_id, &roots, parent_id, node_id).await.map_err(to_rpc_error)?;
        }
        if let Some(discussion) = new_discussion {
            manager.vault_add_discussions(request.store_id, vec![discussion]).await.map_err(to_rpc_error)?;
        }
        if let Some((roots, node_id, blob)) = joins_blob_scopes {
            manager.vault_extend_scope_blobs(request.store_id, &roots, node_id, blob).await.map_err(to_rpc_error)?;
        }
        drop(manager);
        if let VaultDocId::Node(node_id) = request.doc_id {
            self.note_write(&principal, request.store_id, node_id).await;
        }

        // A picture is never announced: nobody holds one open, every reader
        // fetches it when a document names it, and a client from before
        // pictures replicated could not read the notification.
        if matches!(request.doc_id, VaultDocId::Blob(_)) {
            return Ok(answer);
        }

        // The blob rides the notification verbatim (still base64url) so a
        // live subscriber never re-fetches; `source_client_id` carries the
        // caller's id (the same way `applyEdit`'s `client_id` propagates),
        // so a client can drop its own echo by identity, not only by seq.
        // A group's parts are announced one by one, in order, each naming
        // its part: a reader applies the group once it has them all.
        for (seq, part, bytes) in landed {
            let kind = StoreChangeKind::VaultAppended {
                doc_id: request.doc_id.clone(),
                seq,
                part: part.map(|p| pimble_rpc::VaultPart { index: p.index, count: p.count, group: p.group }),
            };
            let delivery = self.delivery_for(request.store_id, &kind).await;
            let notification = StoreChangedNotification {
                store_id: request.store_id,
                change_kind: kind,
                source_client_id: request.client_id.clone(),
                update: Some(match bytes {
                    Some(bytes) => URL_SAFE_NO_PAD.encode(bytes),
                    None => request.blob.clone(),
                }),
                // A vault store has no index here: nothing it holds is read.
                entry: None,
                at: None,
                // The store's format as it is sent, risen to the append's
                // above (docs/FORMAT_GATE_CONTRACT.md section 3).
                format: delivery.format,
            };
            self.subscriptions.write().await.notify_store_change(&notification, &delivery).await;
        }

        Ok(answer)
    }

    pub(super) async fn handle_vault_fetch(&self, ext: &Extensions, request: VaultFetchRequest) -> Result<VaultFetchResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Read)?;
        self.require_readable(ext, request.store_id).await?;
        debug!("Vault fetch from store {} doc {:?} after {}", request.store_id, request.doc_id, request.after_seq);

        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine;

        let manager = self.store_manager.read().await;
        self.require_vault_doc_in_scope(&manager, &principal, request.store_id, &request.doc_id, Access::Read)?;
        let fetched = manager
            .vault_fetch(request.store_id, &request.doc_id.as_str(), request.after_seq)
            .await
            .map_err(to_rpc_error)?;
        let keys = manager
            .vault_doc_keys(request.store_id, &request.doc_id.as_str())
            .map_err(to_rpc_error)?
            .and_then(|record| serde_json::from_str::<VaultDocKeys>(&record.json).ok());

        let as_part = |p: pimble_store::PartMeta| pimble_rpc::VaultPart { index: p.index, count: p.count, group: p.group };
        // A snapshot in parts: its first part where a whole one goes, so an
        // older reader meets a blob it cannot decrypt and applies nothing of
        // it, and the rest beside it.
        let snapshot_seq = fetched.snapshot.as_ref().map(|s| s.seq).unwrap_or(0);
        let mut snapshot_entries: Vec<VaultEntry> = fetched
            .snapshot
            .as_ref()
            .map(|snapshot| {
                snapshot
                    .parts()
                    .into_iter()
                    .map(|(part, blob)| VaultEntry { seq: snapshot.seq, blob: URL_SAFE_NO_PAD.encode(blob), part: part.map(as_part) })
                    .collect()
            })
            .unwrap_or_default();
        let mut updates: Vec<VaultEntry> = fetched
            .updates
            .into_iter()
            .map(|entry| VaultEntry { seq: entry.seq, blob: URL_SAFE_NO_PAD.encode(entry.blob), part: entry.part.map(as_part) })
            .collect();
        // Paged (docs/SYNC_LIMITS_CONTRACT.md): the answer's entries in order,
        // the snapshot's first, from `skip`, until `max_bytes` is reached (at
        // least one), so no answer outgrows a relay's message size.
        let mut more = false;
        if request.max_bytes.is_some() || request.skip > 0 {
            let budget = request.max_bytes.unwrap_or(u64::MAX);
            let snapshot_count = snapshot_entries.len();
            let mut all: Vec<VaultEntry> = snapshot_entries.drain(..).chain(updates.drain(..)).collect();
            let skip = (request.skip as usize).min(all.len());
            let mut page = all.split_off(skip);
            let mut taken = 0usize;
            let mut bytes = 0u64;
            for entry in &page {
                if taken > 0 && bytes + entry.blob.len() as u64 > budget {
                    break;
                }
                bytes += entry.blob.len() as u64;
                taken += 1;
            }
            more = taken < page.len();
            page.truncate(taken);
            let snapshot_left = snapshot_count.saturating_sub(skip);
            let rest = page.split_off(snapshot_left.min(page.len()));
            snapshot_entries = page;
            updates = rest;
        }
        let snapshot = (!snapshot_entries.is_empty()).then(|| snapshot_entries.remove(0));
        let head = fetched.head;
        drop(manager);
        // Judged and stated after the entries were read: they are of at most
        // the store's format now (docs/FORMAT_GATE_CONTRACT.md section 4).
        let format = self.stamp(ext, request.store_id).await?;
        Ok(VaultFetchResponse { snapshot, snapshot_parts: snapshot_entries, updates, head, keys, more, snapshot_seq, format })
    }

    pub(super) async fn handle_vault_snapshot(&self, ext: &Extensions, request: VaultSnapshotRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Write)?;
        self.require_readable(ext, request.store_id).await?;
        info!("Vault snapshot for store {} doc {:?} upto {}", request.store_id, request.doc_id, request.upto_seq);
        if !request.covers_prefix {
            // A client from before 2026-09-17 stamps a snapshot with its own
            // latest append's number, whatever it had applied below it, and
            // storing one deletes the log entries it may lack. Acknowledged
            // (that client treats a refusal as an error worth surfacing) and
            // not stored; the log keeps everything.
            warn!(
                "Ignoring a vault snapshot for store {} doc {:?}: the sender does not vouch that it covers every entry up to {}",
                request.store_id, request.doc_id, request.upto_seq
            );
            return Ok(EmptyResponse {});
        }

        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine;
        let blob = URL_SAFE_NO_PAD
            .decode(&request.blob)
            .map_err(|e| to_rpc_error(format!("invalid base64url blob: {}", e)))?;

        let mut manager = self.store_manager.write().await;
        self.require_vault_doc_in_scope(&manager, &principal, request.store_id, &request.doc_id, Access::Write)?;
        if request.part.as_ref().is_some_and(|part| !part.is_valid()) {
            return Err(invalid_params("A part's index must be below its count, and the count at least 1 and at most 4096."));
        }
        // A snapshot is the writer's encoding of the whole document, in its
        // format: the store rises to it before it is stored, as with an
        // append (docs/FORMAT_GATE_CONTRACT.md section 3).
        manager.raise_format(request.store_id, self.sent_format(ext, request.format)).await.map_err(to_rpc_error)?;
        match request.part {
            None => manager
                .vault_snapshot(request.store_id, &request.doc_id.as_str(), request.upto_seq, blob)
                .await
                .map_err(to_rpc_error)?,
            Some(part) => {
                let part = pimble_store::PartMeta { index: part.index, count: part.count, group: part.group };
                manager
                    .vault_snapshot_part(request.store_id, &request.doc_id.as_str(), request.upto_seq, part, blob)
                    .await
                    .map_err(to_rpc_error)?;
            }
        }

        Ok(EmptyResponse {})
    }

    pub(super) async fn handle_vault_list_docs(&self, ext: &Extensions, request: VaultListDocsRequest) -> Result<VaultListDocsResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Read)?;
        self.require_readable(ext, request.store_id).await?;
        debug!("Vault list docs for store {}", request.store_id);

        let manager = self.store_manager.read().await;
        let docs = manager.vault_list_docs(request.store_id).map_err(to_rpc_error)?;
        let epoch = manager.vault_epoch(request.store_id).ok();
        // A scoped member is listed its scope and nothing else: the list is
        // how a recipient's replica learns which documents exist at all.
        let roots = scope_roots_of(&principal, request.store_id, Access::Read);
        let scope = roots.as_ref().map(|roots| scope_set(&manager, request.store_id, roots));
        let pictures = roots.as_ref().map(|roots| manager.vault_scope_blobs(request.store_id, roots));

        Ok(VaultListDocsResponse {
            docs: docs
                .into_iter()
                .filter_map(|doc| {
                    let doc_id = VaultDocId::parse(&doc.doc_id)?;
                    if matches!(doc_id, VaultDocId::Blob(_)) && !request.blobs {
                        return None;
                    }
                    if let (Some(scope), Some(pictures)) = (&scope, &pictures) {
                        match &doc_id {
                            VaultDocId::Node(id) if scope.contains(id) => {}
                            VaultDocId::Blob(blob) if pictures.contains(blob) => {}
                            _ => return None,
                        }
                    }
                    Some(VaultDocInfo { doc_id, head: doc.head, snapshot_seq: doc.snapshot_seq, dek_id: doc.dek_id })
                })
                .collect(),
            epoch,
            // This server takes snapshots and appends in parts
            // (docs/SYNC_LIMITS_CONTRACT.md).
            parts: true,
        })
    }

    pub(super) async fn handle_vault_report(&self, ext: &Extensions, request: VaultReportRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        // A reader reports: what a device lacks reaches it only if it says so.
        authorize(&principal, request.store_id, Access::Read)?;
        self.require_readable(ext, request.store_id).await?;
        if !matches!(request.doc_id, VaultDocId::Node(_)) {
            return Err(invalid_params("Only a node's document is reported on."));
        }
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let blob = pimble_rpc::vault::decode_blob(&request.blob).map_err(invalid_params)?;
        // Who sent it, as this server knows the caller: what lets the other
        // devices name the person whose device it is (section 4).
        let account = match &principal {
            Principal::User { sub, .. } => Some(sub.clone()),
            Principal::Service => None,
        };
        {
            let mut manager = self.store_manager.write().await;
            self.require_vault_doc_in_scope(&manager, &principal, request.store_id, &request.doc_id, Access::Read)?;
            manager
                .vault_set_report(request.store_id, &request.doc_id.as_str(), &request.device, blob.clone(), chrono::Utc::now(), account.clone())
                .await
                .map_err(|e| match e {
                    StoreError::InvalidOperation(message) => invalid_params(message),
                    other => to_rpc_error(other),
                })?;
        }
        debug!("Vault report of store {} doc {:?} from device {}", request.store_id, request.doc_id, request.device);
        let kind = StoreChangeKind::VaultReported { doc_id: request.doc_id.clone(), device: request.device.clone(), blob: URL_SAFE_NO_PAD.encode(&blob), account };
        let delivery = self.delivery_for(request.store_id, &kind).await;
        let notification = StoreChangedNotification { store_id: request.store_id, change_kind: kind, source_client_id: None, update: None, entry: None, at: None, format: None };
        self.subscriptions.write().await.notify_store_change(&notification, &delivery).await;
        Ok(EmptyResponse {})
    }

    pub(super) async fn handle_vault_reports(&self, ext: &Extensions, request: VaultReportsRequest) -> Result<VaultReportsResponse, ErrorObjectOwned> {
        let principal = principal_of(ext);
        authorize(&principal, request.store_id, Access::Read)?;
        self.require_readable(ext, request.store_id).await?;
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let manager = self.store_manager.read().await;
        // Asked of a plain store, or one not open: the same refusal a fetch gets.
        manager.vault_list_docs(request.store_id).map_err(to_rpc_error)?;
        // A share's member is answered for their scope and nothing else; a
        // document outside it is left out, without saying whether it exists.
        let reach = Reach::of(&manager, &principal, request.store_id);
        let mut reports = Vec::new();
        for doc_id in request.doc_ids {
            let VaultDocId::Node(node_id) = doc_id else { continue };
            if reach.as_ref().is_some_and(|reach| !reach.readable.contains(&node_id)) {
                continue;
            }
            for stored in manager.vault_reports(request.store_id, &doc_id.as_str()).map_err(to_rpc_error)? {
                reports.push(VaultReport { doc_id: doc_id.clone(), device: stored.device, blob: URL_SAFE_NO_PAD.encode(stored.blob), at: stored.at, account: stored.account });
            }
        }
        Ok(VaultReportsResponse { reports })
    }

    /// Hosted side (docs/NODE_DOCUMENT_CONTRACT.md section 5): the accounts
    /// service deleting a hosted store reaches the ciphertext through this.
    /// The store is named by id and must be a vault open here; the
    /// directory removed is that open store's own, never a path a caller
    /// gives.
    pub(super) async fn handle_delete_vault_store(&self, ext: &Extensions, request: DeleteVaultStoreRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "deleteVaultStore")?;
        let store_id = request.store_id;
        info!("Deleting vault store {}", store_id);

        self.store_manager.write().await.delete_vault_store(store_id).await.map_err(to_rpc_error)?;
        // Its subscribers hold sinks to a store that is gone.
        self.subscriptions.write().await.remove_store(store_id);

        Ok(EmptyResponse {})
    }
}
