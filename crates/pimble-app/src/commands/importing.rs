//! File > Import, beside the command line (docs/IMPORT_CONTRACT.md).
//!
//! An import is hundreds of commands in a row, and a large project takes
//! minutes. Until 2026-12-17 it held the line for all of them, so whatever
//! the person typed meanwhile waited behind it on no server, and was lost if
//! Pimble quit first. Now it is a task of its own, on the desktop and in the
//! browser alike, and every other command keeps its turn.
//!
//! Its own commands still run one after another, in order (a node is made
//! before its content is written and before its children are made), and each
//! is the same command the window writes with, so what the person does to
//! the import's notes while it runs merges as any two edits do: a rename or
//! a move of a note already made stands, and its children still go under it
//! wherever it is. Once a note the import is filling is deleted (or moved to
//! another store), what was still to go in it is left out and named in the
//! notice, and the rest of the import goes on.

use std::sync::Arc;

use pimble_api::Pimble;
use pimble_client::PimbleClient;
use pimble_core::{NodeId, StoreId};
use pimble_import::{Files, Format};

use super::{answer, spawn_task, Context};
use crate::protocol::{BackendCommand, BackendEvent, EventSender};

/// Start the import of `files` under `parent_id` in `store_id`, answered with
/// `Imported` or `ImportFailed` once it ends.
pub(super) fn start(ctx: &Context<'_>, store_id: StoreId, parent_id: Option<NodeId>, format: Format, name: String, files: Files) {
    let owned = Owned {
        api: ctx.api.clone(),
        host: ctx.host.clone(),
        event_tx: ctx.event_tx.clone(),
        signal_ui: ctx.signal_ui.clone(),
        client_id: ctx.client_id.to_string(),
    };
    spawn_task(async move {
        let ctx = Context { api: &owned.api, host: owned.host.clone(), event_tx: &owned.event_tx, signal_ui: &owned.signal_ui, client_id: &owned.client_id };
        let started = chrono::Utc::now();
        let event = crate::import::import(&mut Runner { ctx: &ctx }, store_id, parent_id, format, &name, &files).await;
        // Off the line, so `said_if_slow` does not see it: how long it ran is
        // logged here, on both platforms.
        let took = (chrono::Utc::now() - started).num_milliseconds();
        tracing::info!("Import of {name} ended after {took} ms: {}", crate::protocol::variant_name(&event));
        ctx.emit(event);
    });
}

/// A [`Context`]'s parts, held by the task.
struct Owned {
    api: Arc<Pimble>,
    host: Option<Arc<PimbleClient>>,
    event_tx: EventSender,
    signal_ui: Arc<dyn Fn() + Send + Sync>,
    client_id: String,
}

/// The import's commands, answered as the window's own are.
struct Runner<'a, 'b> {
    ctx: &'a Context<'b>,
}

impl crate::import::Runner for Runner<'_, '_> {
    async fn run(&mut self, cmd: BackendCommand) -> Option<BackendEvent> {
        answer(self.ctx, cmd).await
    }
}
