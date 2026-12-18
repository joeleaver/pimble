//! The local server's own RPCs: agents and their keys (docs/MCP_CONTRACT.md),
//! `serverInfo`, handing over to a newer server, and links the app is asked
//! to open.

use std::time::Duration;

use http::Extensions;
use jsonrpsee::types::ErrorObjectOwned;
use pimble_rpc::dispatch::{PendingSubscriptionSink, SubscriptionMessage, SubscriptionResult};
use pimble_rpc::{AgentGrant, AgentInfo, AppLinkTakenRequest, CreateAgentRequest, CreateAgentResponse, EmptyResponse, ListAgentsResponse, OpenInAppRequest, OpenInAppResponse, RemoveAgentRequest, to_rpc_error, UpdateAgentRequest};
use tracing::{debug, info};

use crate::principal::{authorize_service_only, principal_of};

use super::{invalid_params, RpcHandler, stop_listener};

impl RpcHandler {
    pub(super) fn agents(&self) -> Result<&crate::agents::AgentRegistry, ErrorObjectOwned> {
        self.agents.as_deref().ok_or_else(|| pimble_rpc::forbidden_error("This server keeps no AI agents; they live on the Pimble app's own server."))
    }

    /// Grants as saved (`crate::agents::normalize`), refused when one names
    /// a store that is not open here or a node that is not in it.
    pub(super) async fn checked_grants(&self, grants: Vec<AgentGrant>) -> Result<Vec<AgentGrant>, ErrorObjectOwned> {
        let manager = self.store_manager.read().await;
        for g in &grants {
            if manager.get_store_info(g.store).is_err() {
                return Err(invalid_params(format!("No store {} is open here.", g.store)));
            }
            if let Some(node) = g.node {
                if manager.get_node_without_content(g.store, node).is_err() {
                    return Err(invalid_params(format!("No node {node} is in store {}.", g.store)));
                }
            }
        }
        Ok(crate::agents::normalize(grants, |s| manager.root_node_id(s).ok()))
    }

    pub(super) async fn handle_list_agents(&self, ext: &Extensions) -> Result<ListAgentsResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "listAgents")?;
        Ok(ListAgentsResponse { agents: self.agents()?.list() })
    }

    pub(super) async fn handle_create_agent(&self, ext: &Extensions, request: CreateAgentRequest) -> Result<CreateAgentResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "createAgent")?;
        let name = request.name.trim();
        if name.is_empty() {
            return Err(invalid_params("Name the agent: the app it is for, or what it does."));
        }
        let grants = self.checked_grants(request.grants).await?;
        let (agent, key) = self.agents()?.create(name, grants).await.map_err(to_rpc_error)?;
        Ok(CreateAgentResponse { agent, key })
    }

    pub(super) async fn handle_update_agent(&self, ext: &Extensions, request: UpdateAgentRequest) -> Result<AgentInfo, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "updateAgent")?;
        let name = request.name.as_deref().map(str::trim);
        if name.is_some_and(str::is_empty) {
            return Err(invalid_params("Name the agent: the app it is for, or what it does."));
        }
        let grants = match request.grants {
            Some(grants) => Some(self.checked_grants(grants).await?),
            None => None,
        };
        self.agents()?
            .update(&request.id, name, grants)
            .await
            .map_err(to_rpc_error)?
            .ok_or_else(|| invalid_params("There is no such agent."))
    }

    pub(super) async fn handle_remove_agent(&self, ext: &Extensions, request: RemoveAgentRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "removeAgent")?;
        if !self.agents()?.remove(&request.id).await.map_err(to_rpc_error)? {
            return Err(invalid_params("There is no such agent."));
        }
        Ok(EmptyResponse {})
    }

    pub(super) async fn handle_server_info(&self) -> Result<pimble_rpc::types::ServerInfoResponse, ErrorObjectOwned> {
        Ok(pimble_rpc::types::ServerInfoResponse {
            version: self.version.to_string(),
            hands_over: self.hands_over,
            host: crate::local::host_kind().to_string(),
            announced_formats: Some(self.formats),
        })
    }

    pub(super) async fn handle_hand_over(&self, ext: &Extensions) -> Result<EmptyResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "handOver")?;
        if !self.hands_over {
            return Err(pimble_rpc::forbidden_error("This server does not hand over; it is not this computer's own Pimble server."));
        }
        // A server that cannot write what it holds keeps it, and its port:
        // a newer one would open the files without those changes. The caller
        // tells its person, who can free the files or quit this one.
        let unsaved = self.store_manager.write().await.flush_all().await;
        if !unsaved.is_empty() {
            return Err(pimble_rpc::unsaved_changes_error(unsaved, "The Pimble that has it open keeps those changes while it runs."));
        }
        let Some(handle) = self.hand_over.lock().unwrap().take() else {
            return Ok(EmptyResponse {});
        };
        info!("A newer Pimble on this computer asked for the port: handing over");
        crate::local::handed_over();
        let handler = self.clone();
        // After the answer: everything written, links and the relay stopped,
        // as `PimbleServer::stop` does, then the port freed.
        self.runtime.spawn(async move {
            handler.runtime.sleep(std::time::Duration::from_millis(50)).await;
            // Every agent's sessions end first, as `stop` ends them, documents
            // and all: their clients start again on the newer server.
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(mcp) = handler.mcp.lock().unwrap().take() {
                mcp.close();
            }
            handler.stop_folder_watches();
            handler.stop_flush_retries();
            handler.stop_links().await;
            handler.relay().stop().await;
            // Every store closed and every index let go before the port is
            // free: the newer server opens the same stores the moment it can
            // bind (docs/STARTUP_CONTRACT.md "Hand-over releases everything").
            handler.release_all_stores().await;
            stop_listener(handle);
            info!("Pimble server stopped for a newer one");
        });
        Ok(EmptyResponse {})
    }

    pub(super) async fn handle_open_in_app(&self, ext: &Extensions, request: OpenInAppRequest) -> Result<OpenInAppResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "openInApp")?;
        let wait = Duration::from_millis(pimble_rpc::APP_LINK_CONFIRM_WAIT_MS);
        let delivered = self.app_links.hand(&self.runtime, request.url, request.activation_token, request.confirm, wait).await;
        info!("openInApp: {}", if delivered { "a window took it" } else if request.confirm { "no window took it" } else { "no window is listening" });
        Ok(OpenInAppResponse { delivered })
    }

    pub(super) async fn handle_app_link_taken(&self, ext: &Extensions, request: AppLinkTakenRequest) -> Result<EmptyResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "appLinkTaken")?;
        if !self.app_links.taken(request.ack) {
            debug!("appLinkTaken: nobody waits for link {} any more", request.ack);
        }
        Ok(EmptyResponse {})
    }

    pub(super) async fn handle_subscribe_app_links(&self, pending: PendingSubscriptionSink, ext: &Extensions) -> SubscriptionResult {
        if let Err(e) = authorize_service_only(&principal_of(ext), "subscribeAppLinks") {
            pending.reject(e).await;
            return Ok(());
        }
        let sink = pending.accept().await?;
        let mut rx = self.app_links.listen();
        self.runtime.spawn(async move {
            loop {
                tokio::select! {
                    link = rx.recv() => {
                        let Some(link) = link else { break };
                        let Ok(msg) = SubscriptionMessage::from_json(&link) else { break };
                        if sink.send(msg).await.is_err() {
                            break;
                        }
                    }
                    _ = sink.closed() => break,
                }
            }
            // Dropping `rx` closes the sender, which `openInApp` then skips.
        });
        Ok(())
    }
}
