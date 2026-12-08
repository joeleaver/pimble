//! The Pimble Cloud account (docs/CRYPTO_CONTRACT.md): signing in and out,
//! the account's status and connection, hosting and relaying a store, the
//! hosted stores, the person's own synced state.

use http::Extensions;
use jsonrpsee::types::ErrorObjectOwned;
use pimble_core::{RelaySide, StoreId, StoreKind, SyncState};
use pimble_rpc::dispatch::{PendingSubscriptionSink, SubscriptionMessage, SubscriptionResult};
use pimble_rpc::{CloudAddHostedStoreRequest, CloudHostedStoreInfo, CloudHostStoreRequest, CloudHostStoreResponse, CloudListHostedStoresResponse, CloudPeopleRequest, CloudPersonalSyncRequest, CloudPersonalSyncResponse, CloudRelayStoreRequest, CloudRelayStoreResponse, CloudSetDisplayNameRequest, CloudSignInRequest, CloudStatusResponse, CloudStopRelayingRequest, EmptyResponse, OpenStoreResponse, StorePeople, to_rpc_error, WhoAmIResponse};
use tracing::info;
use uuid::Uuid;

use crate::principal::{authorize_service_only, Principal, principal_of};
use crate::vault_link::LinkEndpoint;

use super::account::sign_in_refusal;
use super::RpcHandler;

/// [`RpcHandler::cloud_connection`] from what it is made of: the tunnel, and
/// each other vault link's state with whether its owner is known to be off.
/// One that cannot reach Pimble Cloud makes the whole of it `Offline`, and
/// the sentence says what that stops.
pub(super) fn describe_cloud(host: &str, tunnel: &crate::relay_face::TunnelState, stores: &[(SyncState, bool)]) -> pimble_rpc::CloudConnection {
    use crate::relay_face::TunnelState;
    use pimble_rpc::{CloudConnection, CloudReach};
    let offline = stores.iter().filter(|(s, owner_off)| matches!(s, SyncState::Offline) && !owner_off).count();
    let connecting = stores.iter().filter(|(s, _)| matches!(s, SyncState::Syncing)).count();
    let synced = stores.len() - offline - connecting;
    let n = |k: usize| if k == 1 { "1 store".to_string() } else { format!("{k} stores") };

    let mut said = Vec::new();
    let mut reach = CloudReach::Idle;
    let worse = |r: CloudReach, reach: &mut CloudReach| {
        let rank = |r: CloudReach| match r {
            CloudReach::Idle => 0,
            CloudReach::Connected => 1,
            CloudReach::Connecting => 2,
            CloudReach::Offline => 3,
        };
        if rank(r) > rank(*reach) {
            *reach = r;
        }
    };
    match tunnel {
        TunnelState::Idle => {}
        TunnelState::Connecting => {
            worse(CloudReach::Connecting, &mut reach);
            said.push("Opening the way for the people you share with to reach this computer.".to_string());
        }
        TunnelState::Up { serving, asked } if serving < asked => {
            worse(CloudReach::Offline, &mut reach);
            said.push(format!("Pimble Cloud serves {serving} of the {asked} stores shared from this computer; the others are not recorded as shared from this account."));
        }
        TunnelState::Up { .. } => {
            worse(CloudReach::Connected, &mut reach);
            said.push("The people you share with can reach this computer.".to_string());
        }
        TunnelState::Down { reason } => {
            worse(CloudReach::Offline, &mut reach);
            said.push(format!("The people you share with cannot reach this computer until it can reach {host} ({reason})."));
        }
        TunnelState::Replaced => {
            worse(CloudReach::Offline, &mut reach);
            said.push("Another computer is sharing these stores now, so this one is not: only one can at a time.".to_string());
        }
    }
    if offline > 0 {
        worse(CloudReach::Offline, &mut reach);
        said.push(format!("{} cannot reach {host}: edits wait here and go when it is back.", n(offline)));
    }
    if connecting > 0 {
        worse(CloudReach::Connecting, &mut reach);
        said.push(format!("{} connecting.", n(connecting)));
    }
    if synced > 0 {
        worse(CloudReach::Connected, &mut reach);
        said.push(format!("{} in sync with {host}.", n(synced)));
    }
    let lead = match reach {
        CloudReach::Idle => format!("Signed in to {host}. Nothing here needs a connection to it right now."),
        CloudReach::Connected => format!("Connected to {host}."),
        CloudReach::Connecting => format!("Connecting to {host}."),
        CloudReach::Offline => format!("Not everything here can reach {host}."),
    };
    said.insert(0, lead);
    CloudConnection { reach, sentence: said.join(" "), session_expired: false }
}

impl RpcHandler {
    /// Something Pimble Cloud's state is made of may have changed.
    pub(crate) fn cloud_changed(&self) {
        self.cloud_changes.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// How this computer's connections to Pimble Cloud are doing, all of them
    /// together (`CloudConnection`); `None` while signed out. The tunnel is
    /// what lets people reach what is shared from here; every other vault
    /// link (a hosted store, or a share someone gave this account) is one
    /// connection to Pimble Cloud. A relayed store's own link is to its twin
    /// on this computer and is not one, and a member's link whose owner is
    /// off reaches Pimble Cloud fine.
    pub(crate) async fn cloud_connection(&self) -> Option<pimble_rpc::CloudConnection> {
        let account = self.keystore.account().await?;
        let host = url::Url::parse(&account.url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_else(|| account.url.clone());
        let links: Vec<(StoreId, SyncState, bool)> = self.vault_links.read().await.iter().map(|(id, h)| (*id, h.state(), h.owner_offline())).collect();
        let mut stores = Vec::new();
        for (id, state, owner_offline) in links {
            if self.link_kind_of(id).await.1 != RelaySide::Owner {
                stores.push((state, owner_offline));
            }
        }
        if self.keystore.session_expired() {
            // Said first and alone: nothing else works until a sign-in.
            return Some(pimble_rpc::CloudConnection {
                reach: pimble_rpc::CloudReach::Offline,
                sentence: format!("Your sign-in to {host} expired. Sign in again (Account) to sync your hosted and shared stores; until then edits wait here, and the people you share with cannot reach this computer."),
                session_expired: true,
            });
        }
        Some(describe_cloud(&host, &self.relay.tunnel_state(), &stores))
    }

    pub(super) async fn handle_cloud_sign_in(&self, ext: &Extensions, request: CloudSignInRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "cloudSignIn")?;
        info!("Signing in to Pimble Cloud at {} as {}", request.url, request.email);

        let kdf_params = crate::cloud::kdf(self.http(), &request.url, &request.email).await.map_err(to_rpc_error)?;
        let password_keys = pimble_crypto::derive_password_keys(&request.password, &kdf_params).map_err(to_rpc_error)?;
        let auth_key = pimble_crypto::encode_auth_key(&password_keys.auth_key);

        let login = crate::cloud::login(self.http(), &request.url, &request.email, &auth_key).await.map_err(sign_in_refusal)?;
        let me_keys = crate::cloud::me_keys(self.http(), &request.url, &login.session).await.map_err(to_rpc_error)?;
        let account_keys = pimble_crypto::unwrap_account_keys(&me_keys.account_key_blob, &password_keys.kek).map_err(to_rpc_error)?;

        // Another account replaces the one signed in: the pushes this browser
        // took for the old one stop first (wave 2).
        if self.keystore.account().await.is_some_and(|a| a.user_id != login.user.id) {
            self.notices.signing_out(self).await;
        }
        self.keystore
            .sign_in(request.url.clone(), login.user.email.clone(), login.user.id.clone(), login.session.clone(), &account_keys)
            .await
            .map_err(to_rpc_error)?;
        // A tunnel to the relay is opened with the account's session.
        self.relay.account_changed(self).await;
        self.cloud_changed();
        // The notice key, the inbox and the outbox are the account's.
        self.notices.restart(self);

        Ok(EmptyResponse {})
    }

    pub(super) async fn handle_cloud_sign_out(&self, ext: &Extensions) -> Result<EmptyResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "cloudSignOut")?;
        info!("Signing out of Pimble Cloud");
        self.notices.signing_out(self).await;
        self.keystore.sign_out().await.map_err(to_rpc_error)?;
        // Nothing is served to anyone on a session that was given up.
        self.relay.account_changed(self).await;
        self.cloud_changed();
        self.notices.restart(self);
        Ok(EmptyResponse {})
    }

    pub(super) async fn handle_cloud_status(&self, ext: &Extensions) -> Result<CloudStatusResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "cloudStatus")?;
        match self.keystore.account().await {
            Some(account) => Ok(CloudStatusResponse {
                signed_in: true,
                email: Some(account.email),
                user_id: Some(account.user_id),
                url: Some(account.url),
                connection: self.cloud_connection().await,
            }),
            None => Ok(CloudStatusResponse { signed_in: false, email: None, user_id: None, url: None, connection: None }),
        }
    }

    pub(super) async fn handle_subscribe_cloud_connection(&self, pending: PendingSubscriptionSink, ext: &Extensions) -> SubscriptionResult {
        if let Err(e) = authorize_service_only(&principal_of(ext), "subscribeCloudConnection") {
            pending.reject(e).await;
            return Ok(());
        }
        let sink = pending.accept().await?;
        let handler = self.clone();
        let mut changes = self.cloud_changes.subscribe();
        let mut tunnel = self.relay.watch_tunnel();
        self.runtime.spawn(async move {
            // The first at once, then each that differs from the last sent.
            let mut sent: Option<Option<pimble_rpc::CloudConnection>> = None;
            loop {
                let now = handler.cloud_connection().await;
                if sent.as_ref() != Some(&now) {
                    let Ok(msg) = SubscriptionMessage::from_json(&now) else { break };
                    if sink.send(msg).await.is_err() {
                        break;
                    }
                    sent = Some(now);
                }
                tokio::select! {
                    changed = changes.changed() => if changed.is_err() { break },
                    changed = tunnel.changed() => if changed.is_err() { break },
                    _ = sink.closed() => break,
                }
            }
        });
        Ok(())
    }

    pub(super) async fn handle_cloud_host_store(&self, ext: &Extensions, request: CloudHostStoreRequest) -> Result<CloudHostStoreResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "cloudHostStore")?;
        let store_id = request.store_id;
        info!("Hosting store {} on Pimble Cloud", store_id);

        // Shared from this computer: its record on the accounts service says
        // `relay`, and its link is to the twin on this machine. One or the
        // other, and the person says which.
        if self.link_kind_of(store_id).await.1 == RelaySide::Owner {
            return Err(to_rpc_error(crate::relay_face::RELAYED_LINK_REFUSAL));
        }

        let account = self.keystore.account().await.ok_or_else(|| to_rpc_error("no Pimble Cloud account is signed in"))?;

        let name = {
            let manager = self.store_manager.read().await;
            manager.get_store_info(store_id).map_err(to_rpc_error)?.name
        };

        let store_view = crate::cloud::create_store(self.http(), &account.url, &account.session, &name, "vault", Some(&store_id.to_string()))
            .await
            .map_err(to_rpc_error)?;
        if store_view.store_id != store_id.to_string() {
            return Err(to_rpc_error(format!(
                "cloud service created store {} instead of the requested {}",
                store_view.store_id, store_id
            )));
        }

        let key = pimble_crypto::SymmetricKey::generate();
        let key_id = Uuid::new_v4();
        let recipient = account.keys.public_keys();
        let envelope = pimble_crypto::wrap_key(&key, key_id, &recipient, &account.keys, &format!("store:{}", store_id)).map_err(to_rpc_error)?;
        crate::cloud::put_store_key(self.http(), &account.url, &account.session, &store_id.to_string(), &account.user_id, key_id, &envelope, None)
            .await
            .map_err(to_rpc_error)?;
        self.keystore.add_store_key(store_id, key_id, &key).await.map_err(to_rpc_error)?;

        let rpc_url = self.link_hosted_store(store_id, &account, key_id, &crate::cloud::HeldAs::owner()).await?;
        self.ensure_vault_link_started(store_id, LinkEndpoint::Remote(rpc_url), key_id).await;

        Ok(CloudHostStoreResponse { store_id })
    }

    pub(super) async fn handle_cloud_relay_store(&self, ext: &Extensions, request: CloudRelayStoreRequest) -> Result<CloudRelayStoreResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "cloudRelayStore")?;
        self.relay_store(request.store_id).await?;
        Ok(CloudRelayStoreResponse { store_id: request.store_id })
    }

    pub(super) async fn handle_cloud_stop_relaying(&self, ext: &Extensions, request: CloudStopRelayingRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "cloudStopRelaying")?;
        self.stop_relaying(request.store_id).await?;
        Ok(EmptyResponse {})
    }

    pub(super) async fn handle_cloud_list_hosted_stores(&self, ext: &Extensions) -> Result<CloudListHostedStoresResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "cloudListHostedStores")?;
        let account = self.keystore.account().await.ok_or_else(|| to_rpc_error("no Pimble Cloud account is signed in"))?;
        let stores = crate::cloud::list_stores(self.http(), &account.url, &account.session).await.map_err(to_rpc_error)?;
        // One id however many rows name the store (a row per grant).
        let mut relayed: Vec<String> = stores.iter().filter(|s| s.is_relayed()).map(|s| s.store_id.clone()).collect();
        relayed.sort();
        relayed.dedup();
        Ok(CloudListHostedStoresResponse {
            relayed,
            stores: stores
                .into_iter()
                .map(|s| CloudHostedStoreInfo {
                    root: s.scope_root(),
                    store_id: s.store_id,
                    name: s.name,
                    role: s.role,
                    kind: s.kind,
                    created_at: s.created_at,
                    shared_by: s.shared_by,
                })
                .collect(),
        })
    }

    pub(super) async fn handle_cloud_set_display_name(&self, ext: &Extensions, request: CloudSetDisplayNameRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "cloudSetDisplayName")?;
        let account = self.keystore.account().await.ok_or_else(|| to_rpc_error("no Pimble Cloud account is signed in"))?;
        crate::cloud::put_display_name(self.http(), &account.url, &account.session, request.name.trim()).await.map_err(to_rpc_error)?;
        // Every store this name may show in.
        let open: Vec<StoreId> = self.store_manager.read().await.list_stores();
        for store_id in open {
            // Only an encrypted link reaches Pimble Cloud.
            if self.link_kind_of(store_id).await.0 == StoreKind::Vault {
                crate::people::refresh(self, store_id).await;
            }
        }
        Ok(EmptyResponse {})
    }

    pub(super) async fn handle_cloud_people(&self, ext: &Extensions, request: CloudPeopleRequest) -> Result<StorePeople, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "cloudPeople")?;
        // Asked again now where it can be (a refresh that changes it tells
        // the subscribers too), what was kept where it cannot.
        Ok(crate::people::refresh(self, request.store_id).await)
    }

    pub(super) async fn handle_cloud_add_hosted_store(&self, ext: &Extensions, request: CloudAddHostedStoreRequest) -> Result<OpenStoreResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "cloudAddHostedStore")?;
        self.add_hosted_store(request.store_id).await
    }

    pub(super) async fn handle_cloud_personal_sync(&self, ext: &Extensions, request: CloudPersonalSyncRequest) -> Result<CloudPersonalSyncResponse, ErrorObjectOwned> {
        use base64::Engine;
        authorize_service_only(&principal_of(ext), "cloudPersonalSync")?;
        let b64 = base64::engine::general_purpose::STANDARD;
        let local = b64.decode(&request.state).map_err(|e| to_rpc_error(format!("the personal document is not base64: {e}")))?;
        let account = self.keystore.account().await.ok_or_else(|| to_rpc_error("no Pimble Cloud account is signed in"))?;
        if !request.enabled {
            crate::cloud::delete_personal(self.http(), &account.url, &account.session).await.map_err(to_rpc_error)?;
            return Ok(CloudPersonalSyncResponse { state: request.state, off: true });
        }
        let key = pimble_crypto::personal_key(&account.keys);
        let aad = pimble_crypto::personal_aad(&account.user_id);
        // Fetch, merge, write; again when another device wrote in between.
        for _ in 0..4 {
            let remote = crate::cloud::get_personal(self.http(), &account.url, &account.session).await.map_err(to_rpc_error)?;
            // An empty copy: another device of theirs turned it off.
            if remote.as_ref().is_some_and(|b| b.blob.is_empty()) && !request.turn_on {
                return Ok(CloudPersonalSyncResponse { state: request.state, off: true });
            }
            let (version, remote_plain) = match &remote {
                Some(body) if body.blob.is_empty() => (body.version, Vec::new()),
                Some(body) => {
                    let sealed = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&body.blob).map_err(to_rpc_error)?;
                    (body.version, pimble_crypto::Blob::decrypt(&key, &aad, &sealed).map_err(|e| to_rpc_error(format!("the personal document could not be opened: {e}")))?)
                }
                None => (0, Vec::new()),
            };
            let merged = pimble_discussion::Personal::load(&remote_plain);
            let before = merged.save();
            merged.merge(&local);
            let after = merged.save();
            if remote.as_ref().is_some_and(|b| !b.blob.is_empty()) && after == before {
                return Ok(CloudPersonalSyncResponse { state: b64.encode(after), off: false });
            }
            let sealed = pimble_crypto::Blob::encrypt(&key, uuid::Uuid::nil(), &aad, &after);
            let blob = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sealed);
            if crate::cloud::put_personal(self.http(), &account.url, &account.session, version, &blob).await.map_err(to_rpc_error)?.is_some() {
                return Ok(CloudPersonalSyncResponse { state: b64.encode(after), off: false });
            }
        }
        Err(to_rpc_error("the personal document kept changing on another device; try again"))
    }

    pub(super) async fn handle_who_am_i(&self, ext: &Extensions) -> Result<WhoAmIResponse, ErrorObjectOwned> {
        Ok(match principal_of(ext) {
            Principal::Service => WhoAmIResponse { sub: None, name: String::new() },
            Principal::User { sub, email, .. } => WhoAmIResponse { sub: Some(sub), name: email },
        })
    }
}

#[cfg(test)]
mod cloud_connection_tests {
    use super::describe_cloud;
    use crate::relay_face::TunnelState;
    use pimble_core::SyncState;
    use pimble_rpc::CloudReach;

    fn synced() -> SyncState {
        serde_json::from_str(r#"{"state":"synced","last_sync":"2026-11-06T00:00:00Z"}"#).unwrap()
    }

    #[test]
    fn nothing_that_needs_a_connection_is_idle() {
        let c = describe_cloud("pimble.app", &TunnelState::Idle, &[]);
        assert_eq!(c.reach, CloudReach::Idle);
        assert!(c.sentence.contains("Nothing here needs"), "{}", c.sentence);
    }

    #[test]
    fn the_worst_part_is_the_whole() {
        let up = TunnelState::Up { serving: 1, asked: 1 };
        assert_eq!(describe_cloud("pimble.app", &up, &[(synced(), false)]).reach, CloudReach::Connected);
        assert_eq!(describe_cloud("pimble.app", &up, &[(SyncState::Syncing, false)]).reach, CloudReach::Connecting);
        let down = TunnelState::Down { reason: "connecting to wss://pimble.app/api/v1/relay failed".into() };
        let c = describe_cloud("pimble.app", &down, &[(synced(), false)]);
        assert_eq!(c.reach, CloudReach::Offline);
        assert!(c.sentence.contains("cannot reach this computer"), "{}", c.sentence);
        assert_eq!(describe_cloud("pimble.app", &TunnelState::Replaced, &[]).reach, CloudReach::Offline);
        assert_eq!(describe_cloud("pimble.app", &TunnelState::Up { serving: 0, asked: 1 }, &[]).reach, CloudReach::Offline);
    }

    #[test]
    fn a_share_whose_owner_is_off_still_reaches_pimble_cloud() {
        let c = describe_cloud("pimble.app", &TunnelState::Idle, &[(SyncState::Offline, true)]);
        assert_eq!(c.reach, CloudReach::Connected);
        let c = describe_cloud("pimble.app", &TunnelState::Idle, &[(SyncState::Offline, false), (synced(), false)]);
        assert_eq!(c.reach, CloudReach::Offline);
        assert!(c.sentence.contains("1 store cannot reach pimble.app") && c.sentence.contains("1 store in sync"), "{}", c.sentence);
    }
}
