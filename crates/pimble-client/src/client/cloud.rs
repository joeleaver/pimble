//! The Pimble Cloud account, hosting and relaying stores, agents and
//! diagnostics.

use pimble_core::{NodeId, Store, StoreId};

use pimble_rpc::{
    AgentGrant, AgentInfo, CloudAddHostedStoreRequest, CloudHostStoreRequest, CloudHostedStoreInfo,
    CloudListHostedStoresResponse, CloudRelayStoreRequest, CloudSignInRequest, CloudStatusResponse,
    CloudStopRelayingRequest, CreateAgentRequest, CreateAgentResponse, DeleteVaultStoreRequest,
    DiagnosticsLog, PimbleApiClient, RemoveAgentRequest, SendDiagnosticsRequest,
    SetDiagnosticsRequest, UpdateAgentRequest,
};

use super::{rpc_error, PimbleClient};
use crate::error::Result;

impl PimbleClient {
    // ========================================================================
    // Cloud (Pimble Cloud account) Operations, docs/CRYPTO_CONTRACT.md
    // ========================================================================

    /// Sign in to a Pimble Cloud account.
    pub async fn cloud_sign_in(
        &self,
        url: impl Into<String>,
        email: impl Into<String>,
        password: impl Into<String>,
    ) -> Result<()> {
        self.client
            .cloud_sign_in(CloudSignInRequest {
                url: url.into(),
                email: email.into(),
                password: password.into(),
            })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// Forget the signed-in account.
    pub async fn cloud_sign_out(&self) -> Result<()> {
        self.client.cloud_sign_out().await.map_err(rpc_error)?;
        Ok(())
    }

    /// This device's AI agents (docs/AGENTS_CONTRACT.md), never their keys.
    pub async fn list_agents(&self) -> Result<Vec<AgentInfo>> {
        Ok(self.client.list_agents().await.map_err(rpc_error)?.agents)
    }

    /// A new agent; the answer carries its key, shown this once.
    pub async fn create_agent(
        &self,
        name: &str,
        grants: Vec<AgentGrant>,
    ) -> Result<CreateAgentResponse> {
        self.client
            .create_agent(CreateAgentRequest {
                name: name.to_string(),
                grants,
            })
            .await
            .map_err(rpc_error)
    }

    /// Rename an agent or replace its grants.
    pub async fn update_agent(
        &self,
        id: &str,
        name: Option<String>,
        grants: Option<Vec<AgentGrant>>,
    ) -> Result<AgentInfo> {
        self.client
            .update_agent(UpdateAgentRequest {
                id: id.to_string(),
                name,
                grants,
            })
            .await
            .map_err(rpc_error)
    }

    /// Remove an agent: its key stops working.
    pub async fn remove_agent(&self, id: &str) -> Result<()> {
        self.client
            .remove_agent(RemoveAgentRequest { id: id.to_string() })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// The server's version, and whether it hands over to a newer one.
    pub async fn server_info(&self) -> Result<pimble_rpc::types::ServerInfoResponse> {
        self.client.server_info().await.map_err(rpc_error)
    }

    /// Ask the server to write everything and stop, for a newer one.
    pub async fn hand_over(&self) -> Result<()> {
        self.client.hand_over().await.map(|_| ()).map_err(rpc_error)
    }

    /// Tell the server whether diagnostics are on, the install number this
    /// client keeps, and whether it noted a clear no server has confirmed;
    /// whether that clear has run.
    pub async fn set_diagnostics(
        &self,
        enabled: bool,
        install: Option<String>,
        clear_owed: bool,
    ) -> Result<bool> {
        self.client
            .set_diagnostics(SetDiagnosticsRequest {
                enabled,
                install,
                clear_owed,
            })
            .await
            .map(|answer| answer.cleared)
            .map_err(rpc_error)
    }

    /// Send a report with this client's `logs` beside the server's own: its
    /// code.
    pub async fn send_diagnostics(
        &self,
        note: String,
        stores: serde_json::Value,
        logs: Vec<DiagnosticsLog>,
    ) -> Result<String> {
        let response = self
            .client
            .send_diagnostics(SendDiagnosticsRequest { note, stores, logs })
            .await
            .map_err(rpc_error)?;
        Ok(response.report)
    }

    /// Whether an account is signed in, and as whom.
    pub async fn cloud_status(&self) -> Result<CloudStatusResponse> {
        self.client.cloud_status().await.map_err(rpc_error)
    }

    /// Host a local store's encrypted twin on Pimble Cloud.
    pub async fn cloud_host_store(&self, store_id: StoreId) -> Result<StoreId> {
        let response = self
            .client
            .cloud_host_store(CloudHostStoreRequest { store_id })
            .await
            .map_err(rpc_error)?;
        Ok(response.store_id)
    }

    /// Share a local store from this computer, with nothing uploaded
    /// (docs/RELAY_CONTRACT.md): its encrypted twin stays on this machine and
    /// Pimble Cloud's relay pipes members' connections to it.
    pub async fn cloud_relay_store(&self, store_id: StoreId) -> Result<StoreId> {
        let response = self
            .client
            .cloud_relay_store(CloudRelayStoreRequest { store_id })
            .await
            .map_err(rpc_error)?;
        Ok(response.store_id)
    }

    /// Stop sharing a store from this computer. Refused while it has shares.
    pub async fn cloud_stop_relaying(&self, store_id: StoreId) -> Result<()> {
        self.client
            .cloud_stop_relaying(CloudStopRelayingRequest { store_id })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// Every store the signed-in account has a grant on.
    pub async fn cloud_list_hosted_stores(&self) -> Result<Vec<CloudHostedStoreInfo>> {
        let response = self
            .client
            .cloud_list_hosted_stores()
            .await
            .map_err(rpc_error)?;
        Ok(response.stores)
    }

    /// [`PimbleClient::cloud_list_hosted_stores`] with the rest of the
    /// answer: which of the rows are relay-tier
    /// (`CloudListHostedStoresResponse::tier_of`).
    pub async fn cloud_list_hosted_stores_response(&self) -> Result<CloudListHostedStoresResponse> {
        self.client
            .cloud_list_hosted_stores()
            .await
            .map_err(rpc_error)
    }

    /// The shares the signed-in account takes part in and the names it
    /// goes by in each (docs/PRESENCE_CONTRACT.md section 3).
    pub async fn cloud_list_shares(&self) -> Result<pimble_rpc::CloudListSharesResponse> {
        self.client.cloud_list_shares().await.map_err(rpc_error)
    }

    /// The account's default name; empty clears it.
    pub async fn cloud_set_display_name(&self, name: &str) -> Result<()> {
        self.client
            .cloud_set_display_name(pimble_rpc::CloudSetDisplayNameRequest {
                name: name.to_string(),
            })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// The name the account goes by in one share; empty means the default.
    pub async fn cloud_set_share_name(
        &self,
        store_id: StoreId,
        root: Option<NodeId>,
        name: &str,
    ) -> Result<()> {
        self.client
            .cloud_set_share_name(pimble_rpc::CloudSetShareNameRequest {
                store_id,
                root,
                name: name.to_string(),
            })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }

    /// Who is who in a store's shares, as the server last learned it.
    pub async fn cloud_people(&self, store_id: StoreId) -> Result<pimble_rpc::StorePeople> {
        self.client
            .cloud_people(pimble_rpc::CloudPeopleRequest { store_id })
            .await
            .map_err(rpc_error)
    }

    /// Who can open a node: the members of the shares it is in.
    pub async fn who_can_open(
        &self,
        store_id: StoreId,
        node_id: NodeId,
    ) -> Result<pimble_rpc::WhoCanOpenResponse> {
        self.client
            .who_can_open(pimble_rpc::WhoCanOpenRequest { store_id, node_id })
            .await
            .map_err(rpc_error)
    }

    /// Add an already-hosted store as a local replica.
    pub async fn cloud_add_hosted_store(&self, store_id: StoreId) -> Result<Store> {
        let response = self
            .client
            .cloud_add_hosted_store(CloudAddHostedStoreRequest { store_id })
            .await
            .map_err(rpc_error)?;
        Ok(response.store)
    }

    /// Hosted side: close a vault store and delete its directory
    /// (docs/NODE_DOCUMENT_CONTRACT.md section 5). `Service`-only.
    pub async fn delete_vault_store(&self, store_id: StoreId) -> Result<()> {
        self.client
            .delete_vault_store(DeleteVaultStoreRequest { store_id })
            .await
            .map_err(rpc_error)?;
        Ok(())
    }
}
