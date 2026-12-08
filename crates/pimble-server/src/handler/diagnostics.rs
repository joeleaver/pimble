//! `setDiagnostics` and `sendDiagnostics` (docs/ONE_CODEBASE_CONTRACT.md,
//! "Built: wave 5, part 2"): the person's diagnostics choice and Help >
//! "Send Diagnostics...", answered by whichever server the app runs on. On
//! the desktop they are `crate::diagnostics`' saved settings and report; in a
//! browser's worker, the worker's recorder (`crate::diagnostics::worker`),
//! which sends through the accounts service as the signed-in account.

use std::time::Duration;

use http::Extensions;
use jsonrpsee::types::ErrorObjectOwned;
use pimble_rpc::{to_rpc_error, SendDiagnosticsRequest, SendDiagnosticsResponse, SetDiagnosticsRequest};

use super::RpcHandler;
use crate::principal::{authorize_service_only, principal_of};

impl RpcHandler {
    /// On or off. On the desktop the saved choice (keeping whether the notice
    /// was shown): off deletes what waits at once, on starts recording the
    /// next time a program starts. In a worker, from now on, after any clear
    /// the page says is owed. Whether every owed clear has run: on the
    /// desktop an off deletes at once and no client keeps a note, so it has
    /// whenever this answers at all (an off that could not delete what
    /// waits, or an on that could not delete what an off left, is an error).
    pub(super) async fn diagnostics_set(&self, request: SetDiagnosticsRequest) -> Result<bool, ErrorObjectOwned> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = (request.install, request.clear_owed);
            let settings = crate::diagnostics::Settings { enabled: request.enabled, ..crate::diagnostics::settings() };
            self.runtime().run_heavy(move || crate::diagnostics::save_settings(&settings)).await.map_err(to_rpc_error)?.map_err(to_rpc_error)?;
            Ok(true)
        }
        #[cfg(target_arch = "wasm32")]
        {
            Ok(crate::diagnostics::configure(self, request.enabled, request.install, request.clear_owed).await)
        }
    }

    /// One report: the client's logs, this server's, the note and the stores;
    /// the report's code, or a sentence saying why it was not sent.
    pub(super) async fn diagnostics_send(&self, request: SendDiagnosticsRequest) -> Result<SendDiagnosticsResponse, ErrorObjectOwned> {
        let logs: Vec<(String, String)> = request.logs.into_iter().map(|log| (log.name, log.text)).collect();
        #[cfg(not(target_arch = "wasm32"))]
        let report = {
            let SendDiagnosticsRequest { note, stores, .. } = request;
            self.runtime().run_heavy(move || crate::diagnostics::send_report(&note, stores, logs)).await.map_err(to_rpc_error)?
        };
        #[cfg(target_arch = "wasm32")]
        let report = crate::diagnostics::send_report(self, &request.note, request.stores, logs).await;
        report.map(|report| SendDiagnosticsResponse { report }).map_err(to_rpc_error)
    }

    /// A diagnostics `stores` record (docs/DIAGNOSTICS_CONTRACT.md section 2)
    /// a moment after stores open or close, once they have settled: each
    /// open store's id, name, place on disk, kind, role, sync state, size,
    /// waiting documents and shared roots. Nothing when diagnostics are off.
    pub(crate) fn record_stores_soon(&self) {
        if crate::diagnostics::ids().is_none() {
            return;
        }
        let handler = self.clone();
        self.runtime.spawn(async move {
            handler.runtime.sleep(Duration::from_secs(3)).await;
            let ids = handler.store_manager.read().await.list_stores();
            let mut stores = Vec::new();
            for store_id in ids {
                let (info, access, docs, roots) = {
                    let manager = handler.store_manager.read().await;
                    let Ok(info) = manager.get_store_info(store_id) else { continue };
                    (info, manager.store_access(store_id), manager.doc_ids(store_id).map(|d| d.len()).unwrap_or(0), manager.scope_roots(store_id))
                };
                let path = match &info.location {
                    pimble_core::StoreLocation::Local { path } => path.to_string_lossy().into_owned(),
                    other => format!("{other:?}"),
                };
                let sync = handler.sync_state_of(store_id).await;
                let waiting = handler.waiting_of(store_id).await.len();
                stores.push(serde_json::json!({
                    "id": store_id.to_string(),
                    "name": info.name,
                    "path": path,
                    "kind": format!("{:?}", info.kind),
                    "sync_mode": format!("{:?}", info.sync_mode),
                    "replica": info.is_replica,
                    "access": format!("{access:?}"),
                    "sync": format!("{sync:?}"),
                    "documents": docs,
                    "waiting": waiting,
                    "scope_roots": roots.iter().map(|r| r.to_string()).collect::<Vec<_>>(),
                }));
            }
            crate::diagnostics::record("stores", serde_json::json!({ "stores": stores }));
        });
    }

    pub(super) async fn handle_set_diagnostics(&self, ext: &Extensions, request: pimble_rpc::SetDiagnosticsRequest) -> Result<pimble_rpc::SetDiagnosticsResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "setDiagnostics")?;
        let cleared = self.diagnostics_set(request).await?;
        Ok(pimble_rpc::SetDiagnosticsResponse { cleared })
    }

    pub(super) async fn handle_send_diagnostics(&self, ext: &Extensions, request: pimble_rpc::SendDiagnosticsRequest) -> Result<pimble_rpc::SendDiagnosticsResponse, ErrorObjectOwned> {
        authorize_service_only(&principal_of(ext), "sendDiagnostics")?;
        self.diagnostics_send(request).await
    }
}
