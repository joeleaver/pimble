//! The desktop's command line: every command the window sends, answered in
//! its turn, except what runs beside it (docs/STARTUP_CONTRACT.md).

use std::sync::Arc;

use crossbeam_channel::Receiver;
use pimble_api::Pimble;
use pimble_client::PimbleClient;

use crate::commands::{process_command, Context};
use crate::protocol::{BackendCommand, BackendEvent, EventSender};

/// This computer's server, as the line needs it: [`super::Local`] in the
/// app, a test's own server in tests.
#[allow(async_fn_in_trait)]
pub(super) trait Host {
    /// A live client, for what only the server's operator does, or `None`
    /// while none can be had.
    async fn host(&self) -> Option<Arc<PimbleClient>>;
    /// Write every store the server this process owns holds, and say which
    /// could not be (`BackendCommand::SaveAll`).
    async fn save_all(&self) -> Vec<pimble_core::UnsavedStore>;
}

impl Host for super::Local {
    async fn host(&self) -> Option<Arc<PimbleClient>> {
        self.client().await.ok()
    }
    async fn save_all(&self) -> Vec<pimble_core::UnsavedStore> {
        super::Local::save_all(self).await
    }
}

/// Answer the window's commands until it is gone (`cmd_rx` closed and
/// drained) or `Stop` comes (`super::finish`); the caller then stops the
/// server this process owns.
pub(super) async fn line(
    cmd_rx: &Receiver<BackendCommand>,
    local: &impl Host,
    api: &Arc<Pimble>,
    event_tx: &EventSender,
    signal_ui: &Arc<dyn Fn() + Send + Sync>,
    client_id: &str,
) {
    let plugin_calls = crate::plugin_calls::PluginCalls::default();

    // Blocking on the channel is fine here: this runs on the thread that
    // owns the runtime, and every task (the listener, the watchdog, a
    // picture being stored) runs on the runtime's workers.
    while let Ok(cmd) = cmd_rx.recv() {
        // A plugin's calls run beside the command loop, each a task of its
        // own: a slow one (or a subscription, which lasts) must not hold up
        // the window's commands.
        let cmd = match plugin_calls.take(cmd, api, event_tx, signal_ui) {
            Some(cmd) => cmd,
            None => continue,
        };
        if matches!(cmd, BackendCommand::Stop) {
            break;
        }
        // The app is being left (`crate::leaving`): asked of the server this
        // process owns, in its turn, so every edit sent before it is in, and
        // without the connection, which may be the trouble. An import runs
        // beside the line, so this is answered after what was typed, not
        // after the import.
        if let BackendCommand::SaveAll { ask } = cmd {
            let unsaved = local.save_all().await;
            event_tx.send(BackendEvent::AllSaved { ask, unsaved });
            signal_ui();
            continue;
        }
        // What only the server's operator does goes over the connection
        // itself; asking for it here connects again first if it closed.
        let host = local.host().await;
        // The saved stores open side by side, and the account is asked
        // beside them, never behind them (docs/STARTUP_CONTRACT.md): each a
        // task of its own, answered when it is done. An import starts one of
        // its own too (`commands::importing`), so what is typed meanwhile is
        // not held behind it. Every other command keeps its turn in the line.
        let name = crate::protocol::variant_name(&cmd);
        if matches!(cmd, BackendCommand::OpenStore { .. } | BackendCommand::CloudStatus | BackendCommand::LoadChildren { .. }) {
            let (api, event_tx, signal_ui, client_id) = (api.clone(), event_tx.clone(), signal_ui.clone(), client_id.to_string());
            tokio::spawn(async move {
                let started = std::time::Instant::now();
                let ctx = Context { api: &api, host, event_tx: &event_tx, signal_ui: &signal_ui, client_id: &client_id };
                if let Some(event) = process_command(&ctx, cmd).await {
                    event_tx.send(event);
                    signal_ui();
                }
                said_if_slow(&name, started, None);
            });
            continue;
        }
        let started = std::time::Instant::now();
        let waiting = cmd_rx.len();
        let ctx = Context { api, host, event_tx, signal_ui, client_id };
        let event = match cmd {
            BackendCommand::SendDiagnostics { note, stores } => {
                let result = tokio::task::spawn_blocking(move || pimble_server::diagnostics::send_report(&note, stores, Vec::new())).await.unwrap_or_else(|e| Err(e.to_string()));
                Some(BackendEvent::DiagnosticsSent { result })
            }
            cmd => process_command(&ctx, cmd).await,
        };
        if let Some(event) = event {
            event_tx.send(event);
            signal_ui();
        }
        said_if_slow(&name, started, Some(waiting));
    }
}

/// A command that took a while says so in the log, with how many waited
/// behind it (docs/STARTUP_CONTRACT.md: what a slow start was spent on is in
/// the log, for diagnostics too).
fn said_if_slow(name: &str, started: std::time::Instant, waiting: Option<usize>) {
    let took = started.elapsed();
    if took >= SLOW_COMMAND {
        match waiting {
            Some(n) => tracing::info!("command {name} took {} ms ({n} waiting behind it)", took.as_millis()),
            None => tracing::info!("command {name} took {} ms (beside the line)", took.as_millis()),
        }
    }
}

/// What counts as a slow command.
const SLOW_COMMAND: std::time::Duration = std::time::Duration::from_millis(100);
