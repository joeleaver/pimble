//! The desktop's backend: a background thread with a tokio runtime that
//! owns the API (`pimble_api::Pimble` over the RPC backend) and the
//! connection to this computer's Pimble server.
//!
//! Rinch has its own event loop and doesn't use tokio directly. So:
//! 1. a background thread runs a tokio runtime;
//! 2. channels carry `BackendCommand`s in and `BackendEvent`s out;
//! 3. Rinch is signalled to process events when they arrive.
//!
//! The connection is the implementation's (docs/API_CONTRACT.md decision
//! 11): [`Local`] joins or starts the embedded server
//! (`pimble_server::local`), notices it going away and connects again, and
//! says so to the UI; the API asks it for a live client on every call and
//! makes every store subscription again once the stores are open there. The
//! command loop knows nothing of connections.

use std::sync::{Arc, Weak};
use std::thread;

use crossbeam_channel::Receiver;
use pimble_api::rpc::{Connector, RpcBackend};
use pimble_api::{ApiError, Pimble};
use pimble_client::PimbleClient;
use pimble_server::local::{ensure_connected, reconnect, save_owned, server_addr, shut_down};
use pimble_server::PimbleServer;
use tokio::runtime::Runtime;

use crate::commands::change_events;
use crate::protocol::{channels, BackendCommand, BackendEvent, BackendHandle, BackendSide, EventSender};

mod line;

impl BackendHandle {
    /// Spawn the backend thread and return a handle.
    ///
    /// The desktop implementation of the seam in [`crate::protocol`]: a
    /// background thread with its own tokio runtime, which connects to (or
    /// starts) the embedded server and then runs the command loop. The web app
    /// builds the same pair of channels around a `spawn_local` task instead.
    pub fn spawn(signal_ui: impl Fn() + Send + Sync + 'static) -> Self {
        let (handle, BackendSide { commands, events }) = channels();

        // Closed when the loop ends: what `finish` waits for.
        let (ended_tx, ended_rx) = crossbeam_channel::bounded::<()>(0);
        thread::spawn(move || {
            let rt = Runtime::new().expect("Failed to create tokio runtime");
            rt.block_on(backend_loop(commands, events, signal_ui));
            // Before the runtime goes, which waits for whatever still runs
            // on its blocking threads.
            drop(ended_tx);
        });
        *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) = Some((handle.cmd_tx.clone(), ended_rx));

        handle
    }
}

/// The running backend: where to send, and the end of its loop.
static RUNNING: std::sync::Mutex<Option<(crate::protocol::CommandSender, Receiver<()>)>> = std::sync::Mutex::new(None);

/// How long the process waits for its server to stop once its window is
/// gone, all of it: the commands still queued, the stop's first write, its
/// links, the connections' drain (5 s at most) and its last write. Longer
/// than a server takes when its files can be written; when one cannot, the
/// person was asked already, and what the last write would add is lost.
const FINISH_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The window is gone and the process is about to end: the backend does what
/// it was still sent, and the server this process owns stops and writes what
/// came in last (an agent's edit while the window closed). The person was
/// asked about anything that could not be saved before this
/// (`crate::leaving`), so a server that does not stop is not waited for long.
pub(crate) fn finish() {
    let Some((cmd_tx, ended)) = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    let until = std::time::Instant::now() + FINISH_WAIT;
    cmd_tx.send(BackendCommand::Stop);
    if matches!(ended.recv_deadline(until), Err(crossbeam_channel::RecvTimeoutError::Timeout)) {
        tracing::warn!("Pimble's server did not stop within {FINISH_WAIT:?}; quitting without it");
    }
}

/// The connection to this computer's Pimble server: joined when one runs,
/// started (and owned) when none does, and made again the moment it closes,
/// by the same rule (an app that borrowed another instance's server notices
/// that instance quitting without waiting for its next call). Every
/// connection made is said to the UI as `Connected`, every one lost as
/// `Disconnected`.
pub(crate) struct Local {
    inner: tokio::sync::Mutex<Inner>,
    event_tx: EventSender,
    signal_ui: Arc<dyn Fn() + Send + Sync>,
    client_id: String,
    /// Set when the app quits: a connection that closes then is not made
    /// again (that would start a server for an app that is leaving).
    closing: std::sync::atomic::AtomicBool,
    me: Weak<Local>,
}

struct Inner {
    client: Option<Arc<PimbleClient>>,
    /// The server this process started, when it did.
    owned: Option<PimbleServer>,
    /// Whether a connection was ever made: the first one may start a server
    /// with the saved store list, later ones join or start as `reconnect`
    /// does.
    ever: bool,
}

impl Local {
    fn new(event_tx: EventSender, signal_ui: Arc<dyn Fn() + Send + Sync>, client_id: String) -> Arc<Self> {
        Arc::new_cyclic(|me| Local {
            inner: tokio::sync::Mutex::new(Inner { client: None, owned: None, ever: false }),
            event_tx,
            signal_ui,
            client_id,
            closing: std::sync::atomic::AtomicBool::new(false),
            me: me.clone(),
        })
    }

    fn emit(&self, event: BackendEvent) {
        self.event_tx.send(event);
        (self.signal_ui)();
    }

    /// A live client: the one held, or a new connection when there is none or
    /// it closed.
    pub(crate) async fn client(&self) -> Result<Arc<PimbleClient>, String> {
        let mut inner = self.inner.lock().await;
        if let Some(client) = &inner.client {
            if client.is_connected() {
                return Ok(client.clone());
            }
            tracing::warn!("The connection to the server closed; connecting again");
            inner.client = None;
            self.emit(BackendEvent::Disconnected);
        }
        if self.closing.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("Pimble is quitting.".into());
        }
        let made = if inner.ever {
            reconnect(&mut inner.owned).await
        } else {
            ensure_connected().await.map(|(client, server)| {
                inner.owned = server;
                client
            })
        };
        let client = match made {
            Ok(client) => Arc::new(client),
            Err(e) => {
                tracing::error!("Connecting to the server failed: {e}");
                // An older server on the port that will not hand over
                // (`ConnectError::update_required`) says so in its sentence;
                // the banner for it is the app's update UI
                // (docs/FORMAT_GATE_CONTRACT.md section 5).
                let message = if inner.ever { format!("Reconnection failed: {e}") } else { format!("Failed to connect: {e}") };
                self.emit(BackendEvent::ConnectionFailed { message });
                return Err(e.sentence);
            }
        };
        inner.ever = true;
        inner.client = Some(client.clone());
        self.watch(client.clone());
        self.hear_cloud(client.clone());
        self.hear_links(client.clone());
        self.hear_notices(client.clone());
        self.emit(BackendEvent::Connected { server_addr: server_addr(), client_id: self.client_id.clone() });
        Ok(client)
    }

    /// Connect again the moment `client`'s WebSocket closes.
    fn watch(&self, client: Arc<PimbleClient>) {
        let me = self.me.clone();
        tokio::spawn(async move {
            client.on_disconnect().await;
            let Some(me) = me.upgrade() else { return };
            if !me.closing.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = me.client().await;
            }
        });
    }

    /// How this computer's connections to Pimble Cloud are doing, for the
    /// status bar, for as long as `client`'s connection lasts. A server from
    /// before 0.19.1 has no such subscription and the bar shows the account
    /// alone.
    fn hear_cloud(&self, client: Arc<PimbleClient>) {
        let me = self.me.clone();
        tokio::spawn(async move {
            let mut sub = match client.subscribe_cloud_connection().await {
                Ok(sub) => sub,
                Err(e) => {
                    tracing::debug!("No Pimble Cloud state from this server: {e}");
                    return;
                }
            };
            while let Some(Ok(connection)) = sub.next().await {
                let Some(me) = me.upgrade() else { return };
                me.emit(BackendEvent::CloudConnectionChanged { connection });
            }
        });
    }

    /// The notices this server receives for the signed-in account
    /// (docs/NOTIFICATIONS_CONTRACT.md section 4), for as long as `client`'s
    /// connection lasts. A server from before wave 1 has no such
    /// subscription, and nothing is heard.
    fn hear_notices(&self, client: Arc<PimbleClient>) {
        let me = self.me.clone();
        tokio::spawn(async move {
            let mut sub = match client.subscribe_notices().await {
                Ok(sub) => sub,
                Err(e) => {
                    tracing::debug!("No notices from this server: {e}");
                    return;
                }
            };
            while let Some(Ok(notice)) = sub.next().await {
                let Some(me) = me.upgrade() else { return };
                me.emit(BackendEvent::NoticeReceived { notice });
            }
        });
    }

    /// The `pimble:` links this computer is asked to open (`openInApp`), handed
    /// to this window for as long as `client`'s connection lasts. A server from
    /// before 0.20 has no such subscription, and a link then opens a window of
    /// its own.
    fn hear_links(&self, client: Arc<PimbleClient>) {
        let me = self.me.clone();
        tokio::spawn(async move {
            let mut sub = match client.subscribe_app_links().await {
                Ok(sub) => sub,
                Err(e) => {
                    tracing::debug!("No app links from this server: {e}");
                    return;
                }
            };
            let emit = |event| me.upgrade().map(|me| me.emit(event)).is_some();
            pass_links(&mut sub, crate::instance::is_quitting, emit).await;
        });
    }

    /// Write every store the server this process owns holds, and say which
    /// could not be. A server another process owns lives on and keeps trying.
    async fn save_all(&self) -> Vec<pimble_core::UnsavedStore> {
        save_owned(&self.inner.lock().await.owned).await
    }

    /// The app is quitting: stop the server this process owns, writing every
    /// document it holds.
    async fn shut_down(&self) {
        self.closing.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut inner = self.inner.lock().await;
        inner.client = None;
        shut_down(&mut inner.owned).await;
    }
}

/// The API's way to a live client: [`Local`], which connects again when the
/// last connection closed.
struct LocalConnector(Arc<Local>);

#[async_trait::async_trait]
impl Connector for LocalConnector {
    async fn client(&self) -> Result<Arc<PimbleClient>, ApiError> {
        self.0.client().await.map_err(|e| ApiError::Offline { sentence: format!("Pimble's server could not be reached: {e}") })
    }

    /// A call refused because the store holds changes from a newer Pimble
    /// (docs/FORMAT_GATE_CONTRACT.md section 5): the window says so over the
    /// store's panes and offers Update.
    fn update_required(&self, store: pimble_core::StoreId) {
        self.0.emit(BackendEvent::UpdateRequired { store_id: store });
    }
}

async fn backend_loop(cmd_rx: Receiver<BackendCommand>, event_tx: EventSender, signal_ui: impl Fn() + Send + Sync + 'static) {
    let signal_ui: Arc<dyn Fn() + Send + Sync> = Arc::new(signal_ui);

    let client_id = uuid::Uuid::new_v4().to_string();
    tracing::info!("Backend client ID: {}", client_id);

    let local = Local::new(event_tx.clone(), signal_ui.clone(), client_id.clone());
    let api = Arc::new(Pimble::with_presence_ttl(RpcBackend::new(LocalConnector(local.clone())), client_id.clone(), pimble_rpc::PRESENCE_TTL_MS));

    // The first connection, said to the UI either way.
    let _ = local.client().await;

    // Every change the API hears, after it merged it into what it holds.
    {
        let (api, event_tx, signal_ui, client_id) = (api.clone(), event_tx.clone(), signal_ui.clone(), client_id.clone());
        tokio::spawn(async move {
            let mut last = None;
            while let Some(change) = api.next_change().await {
                for event in change_events(&api, change, &client_id, &mut last).await {
                    event_tx.send(event);
                }
                signal_ui();
            }
        });
    }

    line::line(&cmd_rx, &*local, &api, &event_tx, &signal_ui, &client_id).await;

    // The window closed: only a server this process started is stopped.
    local.shut_down().await;
}

/// Pass the links `links` hands on as `BackendEvent::AppLink` (`emit`, false
/// once the window is gone) until they end. Quitting (`quitting`), it stops
/// at once: the subscription is dropped, so the server hands the next link
/// to a window that stays, and this one is not acted on
/// (`crate::app_links::handed` says why).
async fn pass_links<S, E>(links: &mut S, quitting: impl Fn() -> bool, mut emit: impl FnMut(BackendEvent) -> bool)
where
    S: futures::Stream<Item = Result<pimble_rpc::HandedLink, E>> + Unpin,
{
    use futures::StreamExt;
    while let Some(Ok(link)) = links.next().await {
        if quitting() {
            return;
        }
        if !emit(BackendEvent::AppLink { url: link.url, activation_token: link.activation_token, ack: link.ack }) {
            return;
        }
    }
}

#[cfg(test)]
mod link_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn link(ack: u64) -> Result<pimble_rpc::HandedLink, std::convert::Infallible> {
        Ok(pimble_rpc::HandedLink { url: "pimble:settings".into(), activation_token: None, ack: Some(ack) })
    }

    fn ack_of(event: &BackendEvent) -> Option<u64> {
        match event {
            BackendEvent::AppLink { ack, .. } => *ack,
            _ => None,
        }
    }

    /// Once the window is quitting, the next link is not passed on and the
    /// links stop being heard (the subscription is dropped, so the server
    /// hands the rest to a window that stays).
    #[tokio::test]
    async fn a_quitting_window_stops_hearing_links() {
        let quitting = AtomicBool::new(false);
        let mut links = futures::stream::iter(vec![link(1), link(2), link(3)]);
        let mut passed = Vec::new();
        pass_links(&mut links, || quitting.load(Ordering::SeqCst), |event| {
            passed.push(ack_of(&event));
            // Quitting begins once the first link is passed on.
            quitting.store(true, Ordering::SeqCst);
            true
        })
        .await;
        assert_eq!(passed, vec![Some(1)]);
        let rest: Vec<_> = futures::StreamExt::collect::<Vec<_>>(links).await.into_iter().map(|l| l.unwrap().ack).collect();
        assert_eq!(rest, vec![Some(3)], "stopped at the link it heard while quitting");
    }

    /// A window gone stops hearing links too.
    #[tokio::test]
    async fn a_window_gone_stops_hearing_links() {
        let mut links = futures::stream::iter(vec![link(1), link(2)]);
        let mut passed = 0;
        pass_links(&mut links, || false, |_| {
            passed += 1;
            false
        })
        .await;
        assert_eq!(passed, 1);
    }
}

#[cfg(test)]
mod import_tests;
