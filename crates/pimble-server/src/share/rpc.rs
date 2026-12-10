//! The `cloudShare*` RPC bodies.

use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::{NodeId, ShareMarker, StoreId, StoreKind, SyncState};
use pimble_crypto::SymmetricKey;
use pimble_rpc::{encrypted_store_error, to_rpc_error, CloudShareInfoResponse, CloudShareInviteRequest, CloudShareNodeRequest, CloudShareRef, CloudShareRemoveMemberRequest, EmptyResponse, MemberRole, ShareInfo, ShareMember, ShareMemberStatus};
use pimble_store::StoreError;
use tokio::sync::oneshot;
use tracing::{info, warn};
use uuid::Uuid;

use crate::cloud::MemberView;
use crate::handler::RpcHandler;
use crate::keystore::SignedInAccount;
use crate::principal::read_only_error;

use super::{NOT_HOSTED_REFUSAL, ONLY_AN_OWNER_REFUSAL, NOT_YOURS_TO_CHANGE_REFUSAL, STOP_UNREACHABLE_REFUSAL, NOT_SIGNED_IN, PASS_WAIT, RETIRE_WAIT, STOP_BEFORE_DELETE_WAIT, share_context, marker_of, holds_whole_store, ShareCommand};
use super::sweep::{hand_key, share_key};

pub(super) fn member_row(member: &MemberView) -> Option<ShareMember> {
    let status = if !member.is_active() {
        ShareMemberStatus::Invited
    } else if !member.has_key {
        ShareMemberStatus::WaitingForKey
    } else {
        ShareMemberStatus::Active
    };
    // A role this build does not know is not shown as one it does.
    Some(ShareMember { email: member.email.clone(), role: MemberRole::parse(&member.role)?, status, name: member.name.clone().unwrap_or_default() })
}

impl RpcHandler {
    async fn signed_in(&self) -> Result<SignedInAccount, ErrorObjectOwned> {
        self.keystore().account().await.ok_or_else(|| to_rpc_error(NOT_SIGNED_IN))
    }

    /// The marker `node_id` carries; an error for a node that is not shared.
    async fn marker_on(&self, store_id: StoreId, node_id: NodeId) -> Result<ShareMarker, ErrorObjectOwned> {
        let manager = self.store_manager_handle();
        let manager = manager.read().await;
        let tree = manager.tree(store_id).map_err(to_rpc_error)?;
        tree.get_node_info(node_id).map_err(|_| to_rpc_error(StoreError::NodeNotFound(node_id)))?;
        marker_of(tree, node_id).ok_or_else(|| to_rpc_error(format!("node {} is not shared", node_id)))
    }

    /// Refuse, before anything is asked of Pimble Cloud, a change to a
    /// share from a device that holds the store as anything less than the
    /// whole of it, writable.
    async fn require_owners_device(&self, store_id: StoreId) -> Result<(), ErrorObjectOwned> {
        let manager = self.store_manager_handle();
        let manager = manager.read().await;
        if !manager.is_open(store_id) {
            return Err(to_rpc_error(StoreError::NotOpen(store_id)));
        }
        if !holds_whole_store(&manager, store_id) {
            return Err(to_rpc_error(NOT_YOURS_TO_CHANGE_REFUSAL));
        }
        Ok(())
    }

    /// The share and everyone on it: the owner, whose whole-store grant no
    /// scope's listing names, then the scope's members and invitations as
    /// the accounts service reports them now. The owner is the signed-in
    /// account, or on a device that holds the store as someone else's
    /// (a recipient looking at the share they are in), whoever shared it.
    async fn share_answer(&self, account: &SignedInAccount, store_id: StoreId, node_id: NodeId, marker: &ShareMarker) -> Result<CloudShareInfoResponse, ErrorObjectOwned> {
        let listing = crate::cloud::list_members(self.http(), &account.url, &account.session, &store_id.to_string(), Some(&node_id)).await.map_err(to_rpc_error)?;
        let shared_by = self.store_manager_handle().read().await.get_store_info(store_id).ok().and_then(|store| store.shared_by);
        // The owner: this account when the store is not someone else's
        // share, with its email (an owner sees emails); whoever shared it
        // otherwise, by the name they go by here and nothing more.
        let owner_person = match &shared_by {
            None => listing.people.iter().find(|person| person.user_id == account.user_id),
            Some(_) => listing.people.iter().find(|person| person.role == "owner"),
        };
        let owner_id = owner_person.map(|person| person.user_id.clone());
        let owner = match &shared_by {
            None => ShareMember {
                email: account.email.clone(),
                role: MemberRole::Owner,
                status: ShareMemberStatus::Active,
                name: owner_person.map(|person| person.name.clone()).unwrap_or_default(),
            },
            Some(shared_by) => ShareMember {
                email: String::new(),
                role: MemberRole::Owner,
                status: ShareMemberStatus::Active,
                name: owner_person.map(|person| person.name.clone()).unwrap_or_else(|| shared_by.clone()),
            },
        };
        let owner_email = owner.email.clone();
        let mut members = vec![owner];
        members.extend(
            listing
                .members
                .iter()
                .filter(|member| match (&owner_id, &member.user_id) {
                    (Some(owner), Some(id)) => owner != id,
                    _ => owner_email.is_empty() || !member.email.eq_ignore_ascii_case(&owner_email),
                })
                .filter_map(member_row),
        );
        // Someone looking at a member who waits for the key should not have
        // to wait for the sweep's next tick as well.
        if members.iter().any(|member| member.status == ShareMemberStatus::WaitingForKey) {
            self.kick_share_sweep(store_id).await;
        }
        let state = self.shares().state_of(self, store_id, node_id).await;
        Ok(CloudShareInfoResponse { share: ShareInfo { store_id, node_id, name: marker.name.clone(), state }, members })
    }

    pub(crate) async fn share_node(&self, request: CloudShareNodeRequest) -> Result<CloudShareInfoResponse, ErrorObjectOwned> {
        let (store_id, node_id) = (request.store_id, request.node_id);
        info!("Sharing node {} of store {}", node_id, store_id);

        match self.store_manager_handle().read().await.store_kind(store_id) {
            Some(StoreKind::Plain) => {}
            Some(StoreKind::Vault) => return Err(encrypted_store_error(format!("store {} is encrypted; use the vault API", store_id))),
            None => return Err(to_rpc_error(StoreError::NotOpen(store_id))),
        }
        // Before anything is asked of anyone: sharing never hosts, and a
        // store the person has not hosted stays entirely on this machine.
        if self.sync_mode_of(store_id).await != StoreKind::Vault {
            return Err(to_rpc_error(NOT_HOSTED_REFUSAL));
        }
        let account = self.signed_in().await?;
        let name = request.name.trim();
        if name.is_empty() {
            return Err(to_rpc_error("A share needs a name."));
        }
        {
            let manager = self.store_manager_handle();
            let manager = manager.read().await;
            if !manager.store_access(store_id).allows_write() {
                return Err(read_only_error());
            }
            if !manager.scope_roots(store_id).is_empty() {
                return Err(to_rpc_error(ONLY_AN_OWNER_REFUSAL));
            }
            let tree = manager.tree(store_id).map_err(to_rpc_error)?;
            let info = tree.get_node_info(node_id).map_err(|_| to_rpc_error(StoreError::NodeNotFound(node_id)))?;
            if info.node_type == pimble_core::node_types::MOUNT {
                return Err(to_rpc_error("A mount cannot be shared. Share the node it shows, in the store it lives in."));
            }
            if info.custom.contains_key(pimble_core::custom_keys::SHARE) {
                return Err(to_rpc_error("This node is shared already."));
            }
        }
        // An editor of the whole store holds it as this device does, and
        // would get as far as a marker nobody can publish a scope for.
        let rows = crate::cloud::list_stores(self.http(), &account.url, &account.session).await.map_err(to_rpc_error)?;
        if !crate::cloud::is_owner_of(&rows, store_id) {
            return Err(to_rpc_error(ONLY_AN_OWNER_REFUSAL));
        }

        // The share key, to the owner's own account first: it is how their
        // other devices come to hold it, and if Pimble Cloud cannot take it
        // nothing has been changed yet.
        let key = SymmetricKey::generate();
        let key_id = Uuid::new_v4();
        let envelope = pimble_crypto::wrap_key(&key, key_id, &account.keys.public_keys(), &account.keys, &share_context(store_id, node_id)).map_err(to_rpc_error)?;
        crate::cloud::put_store_key(self.http(), &account.url, &account.session, &store_id.to_string(), &account.user_id, key_id, &envelope, Some(&node_id))
            .await
            .map_err(to_rpc_error)?;
        self.keystore().add_store_key(store_id, key_id, &key).await.map_err(to_rpc_error)?;

        let marker = ShareMarker { v: ShareMarker::VERSION, key_id, url: account.url.clone(), name: name.to_string() };
        self.edit_node_metadata(store_id, node_id, |metadata| metadata.set_share(Some(&marker))).await?;

        // The wraps and the scope are the link's upkeep's, which the marker
        // has just made due; asked for now and waited for, so the answer
        // says where the share stands. With the link down it all happens at
        // the next connect, and the answer says `Offline`.
        if matches!(self.vault_link_state(store_id).await, Some(SyncState::Synced { .. })) {
            let (done, ran) = oneshot::channel();
            if self.share_command(store_id, ShareCommand::PassNow(Some(done))).await {
                let _ = self.runtime().timeout(PASS_WAIT, ran).await;
            }
        }
        crate::people::refresh_after_change(self, store_id).await;
        // The share is made; a listing that fails now must not say otherwise.
        match self.share_answer(&account, store_id, node_id, &marker).await {
            Ok(answer) => Ok(answer),
            Err(e) => {
                warn!("Share {} of store {}: made, but its members could not be listed: {}", node_id, store_id, e.message());
                let state = self.shares().state_of(self, store_id, node_id).await;
                Ok(CloudShareInfoResponse {
                    share: ShareInfo { store_id, node_id, name: marker.name.clone(), state },
                    members: vec![ShareMember { email: account.email.clone(), role: MemberRole::Owner, status: ShareMemberStatus::Active, name: String::new() }],
                })
            }
        }
    }

    pub(crate) async fn share_info(&self, request: CloudShareRef) -> Result<CloudShareInfoResponse, ErrorObjectOwned> {
        let account = self.signed_in().await?;
        let marker = self.marker_on(request.store_id, request.node_id).await?;
        self.share_answer(&account, request.store_id, request.node_id, &marker).await
    }

    pub(crate) async fn share_invite(&self, request: CloudShareInviteRequest) -> Result<CloudShareInfoResponse, ErrorObjectOwned> {
        let (store_id, node_id) = (request.store_id, request.node_id);
        if request.role == MemberRole::Owner {
            return Err(to_rpc_error("A share's members are editors, commenters or readers; owner is a role on the whole store."));
        }
        self.require_owners_device(store_id).await?;
        let account = self.signed_in().await?;
        let marker = self.marker_on(store_id, node_id).await?;
        let email = request.email.trim();
        if email.eq_ignore_ascii_case(&account.email) {
            return Err(to_rpc_error("This is your own store; there is nothing to invite yourself to."));
        }
        info!("Inviting {} to share {} of store {} as {}", email, node_id, store_id, request.role.as_str());

        let put = crate::cloud::put_member(self.http(), &account.url, &account.session, &store_id.to_string(), email, request.role.as_str(), Some(&node_id), Some(&marker.name)).await;
        // Whether or not an answer came back, who is in the share may have changed.
        crate::people::refresh_after_change(self, store_id).await;
        let member = put.map_err(to_rpc_error)?;
        // An address that has an account already gets the key at once. One
        // that does not is the sweep's, the moment the account appears.
        if member.is_active() && !member.has_key {
            if let (Some(user_id), Some(public_keys)) = (&member.user_id, &member.public_keys) {
                match share_key(self, &account, store_id, node_id, &marker).await {
                    Some(key) => {
                        if let Err(e) = hand_key(self.http(), &account, store_id, node_id, &marker, &key, user_id, public_keys).await {
                            warn!("Share {} of store {}: could not hand the key to {} yet ({}); the sweep tries again", node_id, store_id, member.email, e);
                        }
                    }
                    None => warn!("Share {} of store {}: this device does not hold its key; {} waits for a device that does", node_id, store_id, member.email),
                }
            }
        }
        self.kick_share_sweep(store_id).await;
        self.share_answer(&account, store_id, node_id, &marker).await
    }

    pub(crate) async fn share_remove_member(&self, request: CloudShareRemoveMemberRequest) -> Result<CloudShareInfoResponse, ErrorObjectOwned> {
        let (store_id, node_id) = (request.store_id, request.node_id);
        self.require_owners_device(store_id).await?;
        let account = self.signed_in().await?;
        let marker = self.marker_on(store_id, node_id).await?;
        let email = request.email.trim();
        info!("Removing {} from share {} of store {}", email, node_id, store_id);

        let store = store_id.to_string();
        let listing = crate::cloud::list_members(self.http(), &account.url, &account.session, &store, Some(&node_id)).await.map_err(to_rpc_error)?;
        let member = listing
            .members
            .iter()
            .find(|member| member.email.eq_ignore_ascii_case(email))
            .ok_or_else(|| to_rpc_error(format!("{} is not a member of this share and has no invitation to it", email)))?;
        let removed = match &member.user_id {
            Some(user_id) => crate::cloud::delete_member(self.http(), &account.url, &account.session, &store, user_id, Some(&node_id)).await,
            None => crate::cloud::delete_invitation(self.http(), &account.url, &account.session, &store, &member.email, Some(&node_id)).await,
        };
        crate::people::refresh_after_change(self, store_id).await;
        removed.map_err(to_rpc_error)?;
        self.share_answer(&account, store_id, node_id, &marker).await
    }

    pub(crate) async fn stop_sharing(&self, request: CloudShareRef) -> Result<EmptyResponse, ErrorObjectOwned> {
        info!("Stopping share {} of store {}", request.node_id, request.store_id);
        let mut asked = false;
        let stopped = self.stop_share(request.store_id, request.node_id, &mut asked).await;
        if asked {
            crate::people::refresh_after_change(self, request.store_id).await;
        }
        stopped.map_err(to_rpc_error)?;
        Ok(EmptyResponse {})
    }

    /// Stop the share rooted at `node_id`: its members and invitations off
    /// the accounts service, its scope off the hosted server, its marker
    /// off the node, its key out of the keystore. The documents stay
    /// exactly where they are: nothing is deleted on Pimble Cloud, and the
    /// store is still hosted, because the person hosted it.
    ///
    /// Both ends have to be reachable before anything is changed. Each step
    /// after that leaves a share that can be stopped again: members first
    /// (nobody is minted the root any more), then the scope (a token minted
    /// before that lives an hour; without the scope it reaches nothing),
    /// then the marker. `asked` is set once Pimble Cloud has been asked to
    /// change anything, which is when who is in the share is worth asking
    /// again.
    async fn stop_share(&self, store_id: StoreId, node_id: NodeId, asked: &mut bool) -> Result<(), String> {
        self.require_owners_device(store_id).await.map_err(|e| e.message().to_string())?;
        let account = self.keystore().account().await.ok_or_else(|| NOT_SIGNED_IN.to_string())?;
        let marker = self.marker_on(store_id, node_id).await.map_err(|e| e.message().to_string())?;
        if !matches!(self.vault_link_state(store_id).await, Some(SyncState::Synced { .. })) {
            return Err(STOP_UNREACHABLE_REFUSAL.to_string());
        }
        let store = store_id.to_string();
        let listing = crate::cloud::list_members(self.http(), &account.url, &account.session, &store, Some(&node_id))
            .await
            .map_err(|e| format!("{STOP_UNREACHABLE_REFUSAL} ({e})"))?;

        *asked = true;
        // The owner's own grant is on the whole store and no scope's
        // listing names it; were one to, it is not a share's to remove.
        for member in listing.members.iter().filter(|member| member.user_id.as_deref() != Some(account.user_id.as_str())) {
            match &member.user_id {
                Some(user_id) => crate::cloud::delete_member(self.http(), &account.url, &account.session, &store, user_id, Some(&node_id)).await,
                None => crate::cloud::delete_invitation(self.http(), &account.url, &account.session, &store, &member.email, Some(&node_id)).await,
            }
            .map_err(|e| format!("{} could not be removed from the share ({}). The share is still in place; stop it again to finish.", member.email, e))?;
        }

        let (done, retired) = oneshot::channel();
        if !self.share_command(store_id, ShareCommand::Retire { root: node_id, done }).await {
            return Err(STOP_UNREACHABLE_REFUSAL.to_string());
        }
        let all_wrapped = match self.runtime().timeout(RETIRE_WAIT, retired).await {
            Ok(Ok(Ok(all_wrapped))) => all_wrapped,
            Ok(Ok(Err(e))) => return Err(format!("The share's members were removed, but its scope could not be taken off Pimble Cloud ({e}). Stop sharing again to finish.")),
            _ => return Err("The share's members were removed, but Pimble Cloud did not answer about its scope. Stop sharing again to finish.".to_string()),
        };

        self.edit_node_metadata(store_id, node_id, |metadata| metadata.set_share(None)).await.map_err(|e| e.message().to_string())?;
        if all_wrapped {
            if let Err(e) = self.keystore().remove_store_key(store_id, marker.key_id).await {
                warn!("Share {} of store {}: could not drop its key from the keystore: {}", node_id, store_id, e);
            }
        } else {
            // Something a member made is wrapped under the share key alone
            // (it arrived as the share was stopped): the key is what reads it.
            info!("Share {} of store {}: keeping its key, a document of it is not wrapped under the store key", node_id, store_id);
        }
        self.shares().forget(store_id, node_id);
        info!("Stopped share {} (\"{}\") of store {}", node_id, marker.name, store_id);
        Ok(())
    }

    /// `deleteNode`'s hook: stop the shares rooted in the subtree first,
    /// best effort. Signed out, offline, or slow, the deletion goes ahead,
    /// and the log says which share's grants were left on the account.
    pub(crate) async fn stop_shares_before_delete(&self, store_id: StoreId, deleting: NodeId, roots: Vec<NodeId>) {
        let mut asked = false;
        for root in roots {
            let name = self.marker_on(store_id, root).await.map(|marker| marker.name).unwrap_or_default();
            let stopped = match self.runtime().timeout(STOP_BEFORE_DELETE_WAIT, self.stop_share(store_id, root, &mut asked)).await {
                Ok(result) => result,
                Err(_) => Err("Pimble Cloud did not answer in time".to_string()),
            };
            if let Err(e) = stopped {
                warn!(
                    "Deleting node {} of store {}: the share \"{}\" rooted at {} could not be stopped first ({}); its members' grants are left on the account",
                    deleting, store_id, name, root, e
                );
            }
        }
        // Whoever was removed is not named any longer. Not waited for: the
        // deletion goes ahead.
        if asked {
            drop(crate::people::refresh_in_background(self, store_id));
        }
    }
}
