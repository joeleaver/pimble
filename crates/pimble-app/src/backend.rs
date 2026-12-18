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

use crossbeam_channel::{bounded, Receiver, Sender};
use pimble_api::rpc::{Connector, RpcBackend};
use pimble_api::{ApiError, Pimble};
use pimble_client::PimbleClient;
use pimble_server::local::{ensure_connected, reconnect, save_owned, server_addr, shut_down};
use pimble_server::PimbleServer;
use tokio::runtime::Runtime;

use crate::commands::{change_events, process_command, Context};
use crate::protocol::{BackendCommand, BackendEvent, BackendHandle};

impl BackendHandle {
    /// Spawn the backend thread and return a handle.
    ///
    /// The desktop implementation of the seam in [`crate::protocol`]: a
    /// background thread with its own tokio runtime, which connects to (or
    /// starts) the embedded server and then runs the command loop. The web app
    /// builds the same pair of channels around a `spawn_local` task instead.
    pub fn spawn(signal_ui: impl Fn() + Send + Sync + 'static) -> Self {
        let (cmd_tx, cmd_rx) = bounded::<BackendCommand>(100);
        let (event_tx, event_rx) = bounded::<BackendEvent>(1000);

        // Closed when the loop ends: what `finish` waits for.
        let (ended_tx, ended_rx) = bounded::<()>(0);
        thread::spawn(move || {
            let rt = Runtime::new().expect("Failed to create tokio runtime");
            rt.block_on(backend_loop(cmd_rx, event_tx, signal_ui));
            // Before the runtime goes, which waits for whatever still runs
            // on its blocking threads.
            drop(ended_tx);
        });
        *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) = Some((cmd_tx.clone(), ended_rx));

        Self { cmd_tx, event_rx }
    }
}

/// The running backend: where to send, and the end of its loop.
static RUNNING: std::sync::Mutex<Option<(Sender<BackendCommand>, Receiver<()>)>> = std::sync::Mutex::new(None);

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
    let _ = cmd_tx.send_deadline(BackendCommand::Stop, until);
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
    event_tx: Sender<BackendEvent>,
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
    fn new(event_tx: Sender<BackendEvent>, signal_ui: Arc<dyn Fn() + Send + Sync>, client_id: String) -> Arc<Self> {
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
        let _ = self.event_tx.try_send(event);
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

async fn backend_loop(cmd_rx: Receiver<BackendCommand>, event_tx: Sender<BackendEvent>, signal_ui: impl Fn() + Send + Sync + 'static) {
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
                    if let Err(e) = event_tx.try_send(event) {
                        tracing::warn!("A change was dropped, the event channel is full: {e}");
                    }
                }
                signal_ui();
            }
        });
    }

    let plugin_calls = crate::plugin_calls::PluginCalls::default();

    // Blocking on the channel is fine here: this runs on the thread that
    // owns the runtime, and every task (the listener, the watchdog, a
    // picture being stored) runs on the runtime's workers.
    while let Ok(cmd) = cmd_rx.recv() {
        // A plugin's calls run beside the command loop, each a task of its
        // own: a slow one (or a subscription, which lasts) must not hold up
        // the window's commands.
        let cmd = match plugin_calls.take(cmd, &api, &event_tx, &signal_ui) {
            Some(cmd) => cmd,
            None => continue,
        };
        if matches!(cmd, BackendCommand::Stop) {
            break;
        }
        // The app is being left (`crate::leaving`): asked of the server this
        // process owns, in its turn, so every edit sent before it is in, and
        // without the connection, which may be the trouble.
        if let BackendCommand::SaveAll { ask } = cmd {
            let unsaved = local.save_all().await;
            let _ = event_tx.try_send(BackendEvent::AllSaved { ask, unsaved });
            signal_ui();
            continue;
        }
        // What only the server's operator does goes over the connection
        // itself; asking for it here connects again first if it closed.
        let host = local.client().await.ok();
        // The saved stores open side by side, and the account is asked
        // beside them, never behind them (docs/STARTUP_CONTRACT.md): each a
        // task of its own, answered when it is done. Every other command
        // keeps its turn in the line.
        let name = crate::protocol::variant_name(&cmd);
        if matches!(cmd, BackendCommand::OpenStore { .. } | BackendCommand::CloudStatus | BackendCommand::LoadChildren { .. }) {
            let (api, event_tx, signal_ui, client_id) = (api.clone(), event_tx.clone(), signal_ui.clone(), client_id.clone());
            tokio::spawn(async move {
                let started = std::time::Instant::now();
                let ctx = Context { api: &api, host, event_tx: &event_tx, signal_ui: &signal_ui, client_id: &client_id };
                if let Some(event) = process_command(&ctx, cmd).await {
                    let _ = event_tx.try_send(event);
                    signal_ui();
                }
                said_if_slow(&name, started, None);
            });
            continue;
        }
        let started = std::time::Instant::now();
        let waiting = cmd_rx.len();
        let ctx = Context { api: &api, host, event_tx: &event_tx, signal_ui: &signal_ui, client_id: &client_id };
        // An import is many commands, each answered as the UI's own would be
        // (docs/IMPORT_CONTRACT.md).
        let event = match cmd {
            BackendCommand::Import { store_id, parent_id, format, name, files } => {
                let mut runner = Desktop { ctx: &ctx };
                Some(crate::import::import(&mut runner, store_id, parent_id, format, &name, &files).await)
            }
            BackendCommand::SendDiagnostics { note, stores } => {
                let result = tokio::task::spawn_blocking(move || pimble_server::diagnostics::send_report(&note, stores, Vec::new())).await.unwrap_or_else(|e| Err(e.to_string()));
                Some(BackendEvent::DiagnosticsSent { result })
            }
            cmd => process_command(&ctx, cmd).await,
        };
        if let Some(event) = event {
            let _ = event_tx.try_send(event);
            signal_ui();
        }
        said_if_slow(&name, started, Some(waiting));
    }

    // The window closed: only a server this process started is stopped.
    local.shut_down().await;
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

/// `process_command`, as `crate::import` asks it.
struct Desktop<'a, 'b> {
    ctx: &'a Context<'b>,
}

impl crate::import::Runner for Desktop<'_, '_> {
    async fn run(&mut self, cmd: BackendCommand) -> Option<BackendEvent> {
        process_command(self.ctx, cmd).await
    }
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
mod import_tests {
    use super::*;
    use pimble_import::{Files, Format};
    use pimble_server::{PimbleServer, ServerConfig};

    /// File > Import end to end on the desktop's own path: a real server, the
    /// runner over `process_command`, an RTF file and a Scrivener project
    /// written under a node of an open store.
    #[tokio::test]
    async fn imports_land_under_the_chosen_node() {
        let dir = tempfile::tempdir().unwrap();
        let mut server = PimbleServer::with_config(ServerConfig {
            ..ServerConfig::in_dir(dir.path())
        });
        server.start().await.unwrap();
        let c = std::sync::Arc::new(PimbleClient::connect(format!("http://{}", server.addr())).await.unwrap());
        let (store_id, root) = c.create_store(dir.path().join("t.pimble"), "T").await.unwrap();
        let parent = c.create_node(store_id, Some(root), "document", "Inbox").await.unwrap();

        let (event_tx, _event_rx) = crossbeam_channel::unbounded();
        let signal: std::sync::Arc<dyn Fn() + Send + Sync> = std::sync::Arc::new(|| {});
        let api = Arc::new(Pimble::new(RpcBackend::over(PimbleClient::connect(format!("http://{}", server.addr())).await.unwrap()), "test"));
        let ctx = Context { api: &api, host: Some(c.clone()), event_tx: &event_tx, signal_ui: &signal, client_id: "test" };
        let mut runner = Desktop { ctx: &ctx };

        let rtf = Files::from([("Letter.rtf".to_string(), br"{\rtf1\ansi Dear {\b Sam},\par}".to_vec())]);
        let event = crate::import::import(&mut runner, store_id, Some(parent), Format::Rtf, "Letter.rtf", &rtf).await;
        let BackendEvent::Imported { node_id, count: 1, .. } = event else { panic!("{event:?}") };
        let letter = c.get_node(store_id, node_id).await.unwrap();
        assert_eq!(letter.metadata.title, "Letter");
        assert_eq!(letter.parent_id, Some(parent));
        assert_eq!(pimble_crdt::NodeDoc::text_of(&letter.content).trim(), "Dear Sam,");

        let scrivx = r#"<ScrivenerProject><Binder>
            <BinderItem UUID="A" Type="DraftFolder"><Title>Draft</Title>
              <MetaData><LabelID>1</LabelID></MetaData>
              <Children>
                <BinderItem UUID="B" Type="Text"><Title>One</Title></BinderItem>
                <BinderItem UUID="C" Type="Text"><Title>Two</Title></BinderItem>
              </Children>
            </BinderItem>
          </Binder>
          <LabelSettings><Labels><Label ID="1" Color="1 0 0">Hot</Label></Labels></LabelSettings>
        </ScrivenerProject>"#;
        let scriv = Files::from([
            ("Novel.scrivx".to_string(), scrivx.as_bytes().to_vec()),
            ("Files/Data/B/content.rtf".to_string(), br"{\rtf1\ansi First.\par}".to_vec()),
        ]);
        let event = crate::import::import(&mut runner, store_id, Some(parent), Format::Scrivener, "Novel.scriv", &scriv).await;
        let BackendEvent::Imported { node_id: novel, count: 4, title, .. } = event else { panic!("{event:?}") };
        assert_eq!(title, "Novel");

        let (_, under_parent) = c.get_children(store_id, parent).await.unwrap();
        assert_eq!(under_parent.iter().map(|n| n.metadata.title.as_str()).collect::<Vec<_>>(), ["Letter", "Novel"]);
        let (_, binder) = c.get_children(store_id, novel).await.unwrap();
        let draft = &binder[0];
        assert_eq!(draft.node_type, "folder");
        assert_eq!(draft.metadata.color(), Some("#ff0000"));
        assert_eq!(draft.metadata.tags, ["Hot"]);
        let (_, chapters) = c.get_children(store_id, draft.id).await.unwrap();
        assert_eq!(chapters.iter().map(|n| n.metadata.title.as_str()).collect::<Vec<_>>(), ["One", "Two"]);
        let one = c.get_node(store_id, chapters[0].id).await.unwrap();
        assert_eq!(pimble_crdt::NodeDoc::text_of(&one.content).trim(), "First.");

        // A picture in the RTF becomes a canvas in the text holding it, its
        // bytes a blob of the store (docs/IMAGES_CONTRACT.md wave 5).
        let mut png = Vec::new();
        ::image::RgbImage::from_pixel(40, 30, ::image::Rgb([200, 120, 40]))
            .write_to(&mut std::io::Cursor::new(&mut png), ::image::ImageFormat::Png)
            .unwrap();
        let hex: String = png.iter().map(|b| format!("{b:02x}")).collect();
        let rtf = format!(r"{{\rtf1\ansi Before {{\*\shppict{{\pict\pngblip {hex}}}}} after\par}}");
        let pictured = Files::from([("Pictured.rtf".to_string(), rtf.into_bytes())]);
        let event = crate::import::import(&mut runner, store_id, Some(parent), Format::Rtf, "Pictured.rtf", &pictured).await;
        let BackendEvent::Imported { node_id: pictured, .. } = event else { panic!("{event:?}") };
        let node = c.get_node(store_id, pictured).await.unwrap();
        let doc = pimble_crdt::NodeDoc::load(&node.content).unwrap();
        let named = doc.pictures();
        assert_eq!(named.len(), 1, "one picture, named by the atom and its canvas");
        assert_eq!(named[0].store, store_id);
        assert_eq!(c.get_blob(store_id, named[0].blob).await.unwrap(), ("image/png".to_string(), png));
        assert_eq!(doc.held_canvases().len(), 1, "a canvas in the text");
        let md = doc.markdown().unwrap();
        assert!(md.contains(&format!("{}#canvas=", named[0])) && md.contains("Before") && md.contains("after"), "{md}");

        // Something that is not what it says is refused before anything is made.
        let bad = Files::from([("x.rtf".to_string(), b"hello".to_vec())]);
        let event = crate::import::import(&mut runner, store_id, Some(parent), Format::Rtf, "x.rtf", &bad).await;
        assert!(matches!(event, BackendEvent::ImportFailed { .. }), "{event:?}");
        assert_eq!(c.get_children(store_id, parent).await.unwrap().1.len(), 3);
    }
    /// A store folder that stops taking writes part way: what was made
    /// stands and is said to be unsaved, the rest is named as left out, and
    /// the store is written once the folder takes it.
    #[tokio::test]
    async fn an_import_says_what_a_held_folder_left_out() {
        use pimble_host::disk::faulty::{Faulted, FaultyDisk};

        let dir = tempfile::tempdir().unwrap();
        let (disk, faults) = FaultyDisk::over(pimble_host::Disk::default());
        let mut server = PimbleServer::with_config(ServerConfig { disk, ..ServerConfig::in_dir(dir.path()) });
        server.start().await.unwrap();
        let c = Arc::new(PimbleClient::connect(format!("http://{}", server.addr())).await.unwrap());
        let (store_id, root) = c.create_store(dir.path().join("t.pimble"), "T").await.unwrap();
        let (event_tx, _event_rx) = crossbeam_channel::unbounded();
        let signal: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let api = Arc::new(Pimble::new(RpcBackend::over(PimbleClient::connect(format!("http://{}", server.addr())).await.unwrap()), "test"));
        let ctx = Context { api: &api, host: Some(c.clone()), event_tx: &event_tx, signal_ui: &signal, client_id: "test" };
        let mut runner = Desktop { ctx: &ctx };

        let scrivx = r#"<ScrivenerProject><Binder>
            <BinderItem UUID="A" Type="Text"><Title>One</Title></BinderItem>
            <BinderItem UUID="B" Type="Text"><Title>Two</Title></BinderItem>
            <BinderItem UUID="C" Type="Text"><Title>Three</Title></BinderItem>
        </Binder></ScrivenerProject>"#;
        let files = Files::from([
            ("Novel.scrivx".to_string(), scrivx.as_bytes().to_vec()),
            ("Files/Data/A/content.rtf".to_string(), br"{\rtf1\ansi First.\par}".to_vec()),
        ]);
        faults.fail(Faulted::Rename, "/nodes/", usize::MAX);
        let event = crate::import::import(&mut runner, store_id, Some(root), Format::Scrivener, "Novel.scriv", &files).await;
        let BackendEvent::Imported { node_id: novel, count, left_out, .. } = event else { panic!("{event:?}") };
        assert_eq!((count, left_out.unsaved), (3, 3), "{left_out:?}");
        assert_eq!((left_out.notes.as_slice(), left_out.texts.len()), (&["Three".to_string()][..], 0));
        assert!(left_out.reason.as_ref().is_some_and(|r| r.contains("Access is denied")), "{left_out:?}");
        let (_, chapters) = c.get_children(store_id, novel).await.unwrap();
        assert_eq!(chapters.iter().map(|n| n.metadata.title.as_str()).collect::<Vec<_>>(), ["One", "Two"], "each made once");

        faults.clear();
        assert!(c.save_store(store_id).await.unwrap().unsaved.is_empty());
        let one = std::fs::read(dir.path().join("t.pimble/nodes").join(format!("{}.yrs", chapters[0].id))).unwrap();
        assert_eq!(pimble_crdt::NodeDoc::text_of(&one).trim(), "First.");
    }
}
