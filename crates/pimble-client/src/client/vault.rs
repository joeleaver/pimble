//! Vault (encrypted) stores, docs/CRYPTO_CONTRACT.md, and sharing on node
//! documents, docs/NODE_DOCUMENT_CONTRACT.md section 5.

use pimble_core::{BlobId, NodeId, StoreId};

use pimble_rpc::{
    AddScopeBlobsRequest, CloudShareInfoResponse, CloudShareInviteRequest, CloudShareNodeRequest,
    CloudShareRef, CloudShareRemoveMemberRequest, GetScopesRequest, MemberRole, PimbleApiClient,
    Scope, SetScopeRequest, VaultAppendRequest, VaultAppendResponse, VaultDocId, VaultDocInfo,
    VaultDocKeys, VaultFetchRequest, VaultFetchResponse, VaultListDocsRequest,
    VaultListDocsResponse, VaultReport, VaultReportRequest, VaultReportsRequest,
    VaultSetDocKeysRequest, VaultSnapshotRequest,
};

use super::{rpc_error, PimbleClient};
use crate::error::{ClientError, Result};

impl PimbleClient {
    // ========================================================================
    // Vault (encrypted store) Operations — docs/CRYPTO_CONTRACT.md
    // ========================================================================
    //
    // Thin pass-throughs by design: the server stores and relays opaque blobs,
    // and every byte of meaning is put there by `pimble-crypto` on the caller's
    // side. Nothing here encrypts, decrypts, or inspects a blob.

    /// Append an encrypted update to a vault document. Answers its sequence number.
    pub async fn vault_append(
        &self,
        store_id: StoreId,
        doc_id: VaultDocId,
        blob: String,
    ) -> Result<u64> {
        self.vault_append_from(store_id, doc_id, blob, None).await
    }

    /// Like [`PimbleClient::vault_append`], but attributes the append to
    /// `client_id`: it rides the `VaultAppended` notification's
    /// `source_client_id`, the same way `applyEdit`'s `client_id` does, so a
    /// caller (e.g. the desktop `VaultLink`, with `vault-link:<uuid>`) can
    /// drop its own echo by identity, keeping a seen-seq set as a second
    /// guard. A separate method rather than a new required parameter on
    /// `vault_append`, so every existing caller (the web vault client, the
    /// CLI, `VaultLink`) keeps compiling unchanged.
    pub async fn vault_append_from(
        &self,
        store_id: StoreId,
        doc_id: VaultDocId,
        blob: String,
        client_id: Option<String>,
    ) -> Result<u64> {
        self.vault_append_new(store_id, doc_id, blob, client_id, None)
            .await
    }

    /// [`PimbleClient::vault_append_from`] naming the new document's parent,
    /// which a member whose grant is scoped to a subtree must do for a
    /// document the store does not have yet (docs/NODE_DOCUMENT_CONTRACT.md
    /// section 5, "Scope sets").
    pub async fn vault_append_new(
        &self,
        store_id: StoreId,
        doc_id: VaultDocId,
        blob: String,
        client_id: Option<String>,
        parent_id: Option<NodeId>,
    ) -> Result<u64> {
        self.vault_append_with_keys(store_id, doc_id, blob, client_id, parent_id, None)
            .await
    }

    /// [`PimbleClient::vault_append_new`] carrying the new document's wrapped
    /// data key, which the server stores together with the first append
    /// (docs/NODE_DOCUMENT_CONTRACT.md section 5, "Keys"): the way a document
    /// is created, so that no blob is ever under a key the server lacks.
    pub async fn vault_append_with_keys(
        &self,
        store_id: StoreId,
        doc_id: VaultDocId,
        blob: String,
        client_id: Option<String>,
        parent_id: Option<NodeId>,
        keys: Option<VaultDocKeys>,
    ) -> Result<u64> {
        let response = self
            .client
            .vault_append(VaultAppendRequest {
                store_id,
                doc_id,
                blob,
                client_id,
                parent_id,
                keys,
                discussion: false,
                part: None,
                format: None,
            })
            .await
            .map_err(rpc_error)?;
        Ok(response.seq)
    }

    /// A new discussion's first append (docs/DISCUSSIONS_CONTRACT.md section
    /// 7): [`PimbleClient::vault_append_with_keys`] naming the node it is on,
    /// which is what lets a commenter create it.
    pub async fn vault_append_new_discussion(
        &self,
        store_id: StoreId,
        doc_id: VaultDocId,
        blob: String,
        client_id: Option<String>,
        host: NodeId,
        keys: Option<VaultDocKeys>,
    ) -> Result<u64> {
        let response = self
            .client
            .vault_append(VaultAppendRequest {
                store_id,
                doc_id,
                blob,
                client_id,
                parent_id: Some(host),
                keys,
                discussion: true,
                part: None,
                format: None,
            })
            .await
            .map_err(rpc_error)?;
        Ok(response.seq)
    }

    /// `vaultAppend` as a whole request, answered in full: the sequence
    /// numbers, and the log's and the snapshot's sizes a client compacts by
    /// (docs/SYNC_LIMITS_CONTRACT.md). What a caller that sends parts uses.
    pub async fn vault_append_request(
        &self,
        request: VaultAppendRequest,
    ) -> Result<VaultAppendResponse> {
        self.client.vault_append(request).await.map_err(rpc_error)
    }

    /// `vaultSnapshot` as a whole request (one part of a snapshot sent in
    /// parts, or a whole one). `covers_prefix` is the caller's to set: see
    /// [`PimbleClient::vault_snapshot`].
    pub async fn vault_snapshot_request(&self, request: VaultSnapshotRequest) -> Result<()> {
        self.client
            .vault_snapshot(request)
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    // ── Sharing on node documents, docs/NODE_DOCUMENT_CONTRACT.md section 5 ──

    /// Set a document's wrapped data keys.
    pub async fn vault_set_doc_keys(
        &self,
        store_id: StoreId,
        doc_id: VaultDocId,
        keys: VaultDocKeys,
    ) -> Result<()> {
        self.client
            .vault_set_doc_keys(VaultSetDocKeysRequest {
                store_id,
                doc_id,
                keys,
            })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// Publish (or remove) a share's scope on the hosted server.
    pub async fn set_scope(&self, store_id: StoreId, scope: Scope, remove: bool) -> Result<()> {
        self.set_scope_with_discussions(store_id, scope, remove, Vec::new())
            .await
    }

    /// [`PimbleClient::set_scope`] with the scope's discussions and the nodes
    /// they are on (docs/DISCUSSIONS_CONTRACT.md section 7).
    pub async fn set_scope_with_discussions(
        &self,
        store_id: StoreId,
        scope: Scope,
        remove: bool,
        discussions: Vec<(NodeId, NodeId)>,
    ) -> Result<()> {
        self.client
            .set_scope(SetScopeRequest {
                store_id,
                scope,
                remove,
                discussions,
            })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// Add pictures to a share's scope (owner); a scope's pictures only grow.
    pub async fn add_scope_blobs(
        &self,
        store_id: StoreId,
        root: NodeId,
        blob_ids: Vec<BlobId>,
    ) -> Result<()> {
        self.client
            .add_scope_blobs(AddScopeBlobsRequest {
                store_id,
                root,
                blob_ids,
            })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// The store's published scopes.
    pub async fn get_scopes(&self, store_id: StoreId) -> Result<Vec<Scope>> {
        let response = self
            .client
            .get_scopes(GetScopesRequest { store_id })
            .await
            .map_err(rpc_error)?;
        Ok(response.scopes)
    }

    /// Share a node of a local store, named `name`. `Service`-only.
    pub async fn cloud_share_node(
        &self,
        store_id: StoreId,
        node_id: NodeId,
        name: &str,
    ) -> Result<CloudShareInfoResponse> {
        self.client
            .cloud_share_node(CloudShareNodeRequest {
                store_id,
                node_id,
                name: name.to_string(),
            })
            .await
            .map_err(rpc_error)
    }

    /// A shared node's share and its members.
    pub async fn cloud_share_info(
        &self,
        store_id: StoreId,
        node_id: NodeId,
    ) -> Result<CloudShareInfoResponse> {
        self.client
            .cloud_share_info(CloudShareRef { store_id, node_id })
            .await
            .map_err(rpc_error)
    }

    /// Invite an address to a share, or change the role it has.
    pub async fn cloud_share_invite(
        &self,
        store_id: StoreId,
        node_id: NodeId,
        email: &str,
        role: MemberRole,
    ) -> Result<CloudShareInfoResponse> {
        self.client
            .cloud_share_invite(CloudShareInviteRequest {
                store_id,
                node_id,
                email: email.to_string(),
                role,
            })
            .await
            .map_err(rpc_error)
    }

    /// Remove a member or a pending invitation from a share.
    pub async fn cloud_share_remove_member(
        &self,
        store_id: StoreId,
        node_id: NodeId,
        email: &str,
    ) -> Result<CloudShareInfoResponse> {
        self.client
            .cloud_share_remove_member(CloudShareRemoveMemberRequest {
                store_id,
                node_id,
                email: email.to_string(),
            })
            .await
            .map_err(rpc_error)
    }

    /// Stop sharing a node.
    pub async fn cloud_stop_sharing(&self, store_id: StoreId, node_id: NodeId) -> Result<()> {
        self.client
            .cloud_stop_sharing(CloudShareRef { store_id, node_id })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// Everything a vault document holds beyond `after_seq`: the snapshot (when
    /// its seq is greater) and the updates after it.
    pub async fn vault_fetch(
        &self,
        store_id: StoreId,
        doc_id: VaultDocId,
        after_seq: u64,
    ) -> Result<VaultFetchResponse> {
        // A page at a time (docs/SYNC_LIMITS_CONTRACT.md): a document of
        // several parts never comes as one answer larger than a relay
        // between here and its server takes. An older server answers all
        // of it at once and says nothing of `more`. Pages are found by
        // counting entries, so a snapshot stored between two of them shifts
        // the rest: then the whole is asked again (`snapshot_seq`).
        'again: for _ in 0..3 {
            let mut fetched = self
                .client
                .vault_fetch(VaultFetchRequest {
                    store_id,
                    doc_id: doc_id.clone(),
                    after_seq,
                    max_bytes: Some(self.vault_page_bytes),
                    skip: 0,
                })
                .await
                .map_err(rpc_error)?;
            let snapshot_seq = fetched.snapshot_seq;
            let mut skip = fetched.entry_count();
            while fetched.more {
                let page = self
                    .client
                    .vault_fetch(VaultFetchRequest {
                        store_id,
                        doc_id: doc_id.clone(),
                        after_seq,
                        max_bytes: Some(self.vault_page_bytes),
                        skip,
                    })
                    .await
                    .map_err(rpc_error)?;
                if page.snapshot_seq != snapshot_seq {
                    continue 'again;
                }
                let carried = page.entry_count();
                fetched.extend(page);
                if carried == 0 {
                    break;
                }
                skip += carried;
            }
            return Ok(fetched);
        }
        Err(ClientError::Server {
            code: -32603,
            message: format!(
                "the log of {doc_id:?} kept changing while it was read; reading it again later"
            ),
        })
    }

    /// Store a snapshot covering every update up to and including `upto_seq`.
    /// `upto_seq` must be a [`pimble_rpc::VaultCursor::applied_through`] value:
    /// the server deletes every log entry at or below it, so the blob has to
    /// reflect all of them. The request says so (`covers_prefix`).
    pub async fn vault_snapshot(
        &self,
        store_id: StoreId,
        doc_id: VaultDocId,
        upto_seq: u64,
        blob: String,
    ) -> Result<()> {
        self.client
            .vault_snapshot(VaultSnapshotRequest {
                store_id,
                doc_id,
                upto_seq,
                blob,
                covers_prefix: true,
                part: None,
                format: None,
            })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// Every document in a vault store, with its head and snapshot sequence.
    pub async fn vault_list_docs(&self, store_id: StoreId) -> Result<Vec<VaultDocInfo>> {
        let response = self
            .client
            .vault_list_docs(VaultListDocsRequest {
                store_id,
                blobs: false,
            })
            .await
            .map_err(rpc_error)?;
        Ok(response.docs)
    }

    /// [`PimbleClient::vault_list_docs`] with the rest of the answer: the
    /// `epoch` that says which log the sequence numbers belong to.
    pub async fn vault_list_docs_response(
        &self,
        store_id: StoreId,
    ) -> Result<VaultListDocsResponse> {
        self.client
            .vault_list_docs(VaultListDocsRequest {
                store_id,
                blobs: false,
            })
            .await
            .map_err(rpc_error)
    }

    /// Store this device's sealed state report of a vault document
    /// (docs/CONVERGENCE_CONTRACT.md section 1). A server from before reports
    /// answers method-not-found ([`ClientError::is_method_not_found`]).
    pub async fn vault_report(
        &self,
        store_id: StoreId,
        doc_id: VaultDocId,
        device: &str,
        blob: String,
    ) -> Result<()> {
        self.client
            .vault_report(VaultReportRequest {
                store_id,
                doc_id,
                device: device.to_string(),
                blob,
            })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// Every device's latest state report of these vault documents.
    pub async fn vault_reports(
        &self,
        store_id: StoreId,
        doc_ids: Vec<VaultDocId>,
    ) -> Result<Vec<VaultReport>> {
        Ok(self
            .client
            .vault_reports(VaultReportsRequest { store_id, doc_ids })
            .await
            .map_err(rpc_error)?
            .reports)
    }

    /// [`PimbleClient::vault_list_docs_response`] with pictures' documents
    /// listed too (`VaultDocId::Blob`), for a client that reads them.
    pub async fn vault_list_docs_with_blobs(
        &self,
        store_id: StoreId,
    ) -> Result<VaultListDocsResponse> {
        self.client
            .vault_list_docs(VaultListDocsRequest {
                store_id,
                blobs: true,
            })
            .await
            .map_err(rpc_error)
    }
}
