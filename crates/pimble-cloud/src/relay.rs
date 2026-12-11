//! The relay (docs/RELAY_CONTRACT.md, "Accounts service"): how people reach
//! a store that is **not** hosted on Pimble Cloud. The owner's own machine
//! serves it; this module pipes WebSocket messages between that machine and
//! the members' devices, and keeps none of them.
//!
//! Two routes, both WebSockets:
//!
//! - `GET /api/v1/relay`, **the owner's tunnel**, authenticated with the
//!   account's session and never from a browser. Its first message is
//!   `{"serve": ["<store id>", ...]}`; the answer is `{"serving": [...]}`,
//!   the announced ids that are relay-tier stores this account owns. From
//!   then on "store S is behind this connection" — in [`Relay`]'s memory and
//!   nowhere else.
//! - `GET /api/v1/relay/<store id>`, **a member's connection**, authenticated
//!   with the account's JWT exactly as `/rpc` on a Pimble server is. It
//!   becomes a *virtual connection* over the store's tunnel.
//!
//! Tunnel framing (binary messages on the tunnel only):
//! `[conn: u32 BE][kind: u8][payload]`, kinds [`KIND_OPEN`] (relay to owner,
//! payload the member's JWT), [`KIND_TEXT`] (either way, one text message),
//! [`KIND_CLOSE`] (either way, empty). The owner's machine verifies the JWT
//! itself: the relay is a gate that keeps strangers off the tunnel, never the
//! authority on who somebody is or what they may do.
//!
//! What the relay holds is what is in flight: every queue here is a small
//! bounded channel, a reader that cannot hand its message on stops reading
//! (so TCP pushes back on the sender), and a peer that stays stuck is closed —
//! that one virtual connection, or the tunnel if it is the owner. Nothing
//! about a connection is written to the database, and the log lines name
//! store ids and counts only: never a token, an account or a payload.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::header::{AUTHORIZATION, ORIGIN};
use axum::http::request::Parts;
use axum::http::HeaderMap;
use axum::response::Response;
use futures::stream::{SplitSink, SplitStream};
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, MissedTickBehavior};

use pimble_core::StoreId;

use crate::error::{CloudError, CloudResult};
use crate::jwt::JwtRejection;
use crate::session::AuthedUser;
use crate::state::AppState;

mod member;
pub use member::{member_connection, MemberQuery};
mod tunnel;
pub use tunnel::{owner_tunnel, NotABrowser};

// ── The wire ─────────────────────────────────────────────────────────────

/// Relay to owner: a member connected. Payload: the member's JWT, UTF-8.
pub const KIND_OPEN: u8 = 1;
/// Either way: one text (JSON-RPC) message of that virtual connection.
pub const KIND_TEXT: u8 = 2;
/// Either way: that virtual connection is over. Payload empty.
pub const KIND_CLOSE: u8 = 3;
/// Relay to owner, in place of [`KIND_OPEN`] for a tunnel that announced
/// `"formats": true`: a member connected. Payload: the document formats the
/// member announced (its `X-Pimble-Format` header or `pimble_format` query
/// parameter, empty when it sent neither), a newline, its JWT
/// (docs/FORMAT_GATE_CONTRACT.md section 2). A tunnel from before the gate
/// is sent [`KIND_OPEN`], which it reads.
pub const KIND_OPEN_FORMAT: u8 = 4;
/// The longest format value passed on; a longer one is not a format.
const MAX_FORMAT_BYTES: usize = 256;
/// `[conn: u32 BE][kind: u8]`.
const FRAME_HEADER_BYTES: usize = 5;

/// A member's connection when no tunnel serves the store (docs/
/// RELAY_CONTRACT.md) — and when the tunnel that did goes away under it. A
/// member's link reads this as "offline, try again later", not as an error.
pub const CLOSE_OWNER_OFFLINE: u16 = 4404;
const REASON_OWNER_OFFLINE: &str = "owner offline";
/// A member's connection, at the moment its token's `exp` passes.
pub const CLOSE_TOKEN_EXPIRED: u16 = 4401;
/// Over a limit: a 65th member connection on one tunnel, a 17th tunnel for one
/// account. A refusal, not a queue.
pub const CLOSE_OVER_LIMIT: u16 = 4429;
/// A tunnel whose every store has been taken over by a later tunnel (the
/// owner's server restarted and the old socket had not died yet).
pub const CLOSE_REPLACED: u16 = 4409;
/// A tunnel that did not open with a readable `{"serve": [...]}`.
pub const CLOSE_BAD_ANNOUNCE: u16 = 4400;
/// A member's connection that stopped taking what the owner sent it.
pub const CLOSE_TOO_SLOW: u16 = 4408;
/// RFC 6455's own codes, where one says it already.
const CLOSE_NORMAL: u16 = 1000;
const CLOSE_GOING_AWAY: u16 = 1001;
const CLOSE_PROTOCOL: u16 = 1002;
const CLOSE_UNSUPPORTED: u16 = 1003;
const CLOSE_INVALID_DATA: u16 = 1007;
const CLOSE_TOO_BIG: u16 = 1009;
const CLOSE_INTERNAL: u16 = 1011;

/// Frames queued for one tunnel's socket, from all of its members together.
/// Small on purpose: past it a member's reader waits, which is the
/// backpressure the contract asks for.
const TUNNEL_QUEUE: usize = 8;
/// Text messages queued for one member's socket.
const MEMBER_QUEUE: usize = 2;
/// How many store ids one `serve` may announce. Each costs two database
/// reads, so the list is bounded like everything else a caller sends.
const MAX_ANNOUNCED_STORES: usize = 256;

/// The relay's numbers. Every default is docs/RELAY_CONTRACT.md's (or, where
/// the contract names none, stated here), and none is an environment
/// variable: like [`crate::config::Config::max_members_per_store`] they are
/// fields only so a test can reach a limit without sixty-four sockets or a
/// ninety-second wait.
#[derive(Debug, Clone)]
pub struct RelayLimits {
    /// "64 member connections per tunnel".
    pub max_connections_per_tunnel: usize,
    /// "16 tunnels per account".
    pub max_tunnels_per_account: usize,
    /// "a message over 16 MiB closes the virtual connection": above the 10 MiB
    /// a Pimble server accepts or sends, so the relay is never the stricter of the two.
    pub max_message_bytes: usize,
    /// "pings every tunnel and every member connection every 30 s".
    pub ping_interval: Duration,
    /// "closes one that has not answered in 90 s".
    pub idle_timeout: Duration,
    /// How long a new tunnel has to say what it serves. Not in the contract;
    /// an authenticated socket that says nothing is not worth holding.
    pub announce_timeout: Duration,
    /// How long a peer may refuse to take a message before it is given up
    /// on: a socket write that does not complete, or a member whose queue
    /// stays full while the owner has more for it. Not in the contract,
    /// which says only that a slow side applies backpressure; this is what
    /// keeps one stuck member from holding up a whole tunnel for ever. It is
    /// also the longest one message may take to leave, so it is not small: a
    /// largest-allowed message in thirty seconds is a little over 2 Mbit/s.
    pub stall_timeout: Duration,
}

impl Default for RelayLimits {
    fn default() -> Self {
        Self {
            max_connections_per_tunnel: 64,
            max_tunnels_per_account: 16,
            max_message_bytes: 16 * 1024 * 1024,
            ping_interval: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(90),
            announce_timeout: Duration::from_secs(10),
            stall_timeout: Duration::from_secs(30),
        }
    }
}

/// Why a socket is being closed, and whether the owner still has to be told
/// that the virtual connection is over (it does not when it said so itself,
/// or when its tunnel is what went away).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Close {
    code: u16,
    reason: &'static str,
    tell_owner: bool,
}

impl Close {
    const fn new(code: u16, reason: &'static str) -> Self {
        Self { code, reason, tell_owner: true }
    }

    const fn from_owner_side(code: u16, reason: &'static str) -> Self {
        Self { code, reason, tell_owner: false }
    }

    /// The tunnel went away under a member: there is no owner to tell.
    const OWNER_OFFLINE: Close = Close::from_owner_side(CLOSE_OWNER_OFFLINE, REASON_OWNER_OFFLINE);

    /// The store stopped being behind a tunnel that is itself still there
    /// (withdrawn, taken over by a later tunnel, its record deleted). To the
    /// member it is the same thing, `owner offline`; but the owner's end still
    /// holds its side of the virtual connection and has to be told to let go.
    const STORE_WITHDRAWN: Close = Close::new(CLOSE_OWNER_OFFLINE, REASON_OWNER_OFFLINE);

    fn frame(self) -> Message {
        Message::Close(Some(CloseFrame { code: self.code, reason: self.reason.into() }))
    }
}

/// A close signal both halves of a socket watch, set at most once: the first
/// reason wins, since whatever comes after is a consequence of it.
type CloseSignal = Arc<watch::Sender<Option<Close>>>;

fn close_signal() -> CloseSignal {
    Arc::new(watch::channel(None).0)
}

fn signal_close(signal: &watch::Sender<Option<Close>>, close: Close) {
    signal.send_if_modified(|current| {
        if current.is_some() {
            return false;
        }
        *current = Some(close);
        true
    });
}

/// Waits until `signal` is set. The value is copied out before returning, so
/// no `watch::Ref` (a lock guard, not `Send`) is ever held across an await.
async fn closed(signal: &mut watch::Receiver<Option<Close>>) -> Close {
    match signal.wait_for(Option::is_some).await {
        Ok(close) => (*close).unwrap_or(Close::OWNER_OFFLINE),
        // Every sender is gone: whatever this socket belonged to is too.
        Err(_) => Close::OWNER_OFFLINE,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nothing here panics while holding a lock, and if something ever did,
    // the maps are still maps: carry on rather than poison every connection.
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn frame(conn: u32, kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(FRAME_HEADER_BYTES + payload.len());
    out.extend_from_slice(&conn.to_be_bytes());
    out.push(kind);
    out.extend_from_slice(payload);
    out
}

// ── The registry ─────────────────────────────────────────────────────────

/// One owner's tunnel: the queue to its socket, and the virtual connections
/// running over it.
struct Tunnel {
    id: u64,
    user_rid: u64,
    /// To the tunnel's socket: `[conn][kind][payload]` frames as binary
    /// messages, and the `{"serving": [...]}` answers, the only text a tunnel
    /// is ever sent.
    out: mpsc::Sender<Message>,
    close: CloseSignal,
    conns: Mutex<Conns>,
    /// Whether its last `serve` said `"formats": true`: members are opened
    /// on it with [`KIND_OPEN_FORMAT`] then, and [`KIND_OPEN`] otherwise.
    formats: std::sync::atomic::AtomicBool,
}

struct Conns {
    /// The next id to try. Counts up and never goes back, so a frame still in
    /// flight for a connection that has ended cannot land on a new one.
    next: u32,
    open: HashMap<u32, Conn>,
}

/// The relay's end of one member's connection.
struct Conn {
    store_id: String,
    /// To the member's socket: text messages from the owner.
    texts: mpsc::Sender<Message>,
    close: CloseSignal,
}

impl Tunnel {
    /// Signals every connection `doomed` picks, and forgets them.
    fn close_conns(&self, close: Close, mut doomed: impl FnMut(&Conn) -> bool) -> usize {
        let mut conns = lock(&self.conns);
        let ids: Vec<u32> = conns.open.iter().filter(|(_, conn)| doomed(conn)).map(|(id, _)| *id).collect();
        for id in &ids {
            if let Some(conn) = conns.open.remove(id) {
                signal_close(&conn.close, close);
            }
        }
        ids.len()
    }

    fn remove_conn(&self, conn: u32) {
        lock(&self.conns).open.remove(&conn);
    }

    fn conn(&self, conn: u32) -> Option<(mpsc::Sender<Message>, CloseSignal)> {
        lock(&self.conns).open.get(&conn).map(|c| (c.texts.clone(), c.close.clone()))
    }
}

struct TunnelEntry {
    tunnel: Arc<Tunnel>,
    stores: HashSet<String>,
}

#[derive(Default)]
struct Registry {
    next_tunnel_id: u64,
    tunnels: HashMap<u64, TunnelEntry>,
    /// Store id (canonical hyphenated form) to the tunnel it is behind.
    by_store: HashMap<String, u64>,
}

/// What the relay holds right now. All of it is gone the moment the sockets
/// are: this is the whole of the relay's state, and none of it is a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RelayCounts {
    pub tunnels: usize,
    pub stores: usize,
    pub connections: usize,
}

/// Why a member's connection could not be put on a tunnel.
enum OpenRefused {
    OwnerOffline,
    TunnelFull,
}

/// A member's connection as the registry hands it over.
struct OpenedConn {
    tunnel: Arc<Tunnel>,
    conn: u32,
    texts: mpsc::Receiver<Message>,
    close: CloseSignal,
}

/// The in-memory registry: store id to tunnel, tunnel to virtual connections.
/// Lock order is always the registry, then a tunnel's connections; neither is
/// ever held across an await. Joining a tunnel and tearing one down both
/// happen under the registry's lock, so a member can never be added to a
/// tunnel after the sweep that closed its connections.
pub struct Relay {
    limits: RelayLimits,
    registry: Mutex<Registry>,
}

impl Relay {
    pub fn new(limits: RelayLimits) -> Self {
        Self { limits, registry: Mutex::new(Registry::default()) }
    }

    pub fn limits(&self) -> &RelayLimits {
        &self.limits
    }

    pub fn counts(&self) -> RelayCounts {
        let registry = lock(&self.registry);
        RelayCounts {
            tunnels: registry.tunnels.len(),
            stores: registry.by_store.len(),
            connections: registry.tunnels.values().map(|entry| lock(&entry.tunnel.conns).open.len()).sum(),
        }
    }

    /// A new tunnel for `user_rid`, serving nothing yet — or `None` when the
    /// account already has as many as it may.
    fn register_tunnel(&self, user_rid: u64) -> Option<(Arc<Tunnel>, mpsc::Receiver<Message>)> {
        let mut registry = lock(&self.registry);
        let held = registry.tunnels.values().filter(|entry| entry.tunnel.user_rid == user_rid).count();
        if held >= self.limits.max_tunnels_per_account {
            return None;
        }
        registry.next_tunnel_id += 1;
        let (out, out_rx) = mpsc::channel(TUNNEL_QUEUE);
        let tunnel = Arc::new(Tunnel {
            id: registry.next_tunnel_id,
            user_rid,
            out,
            close: close_signal(),
            conns: Mutex::new(Conns { next: 1, open: HashMap::new() }),
            formats: std::sync::atomic::AtomicBool::new(false),
        });
        registry.tunnels.insert(tunnel.id, TunnelEntry { tunnel: tunnel.clone(), stores: HashSet::new() });
        Some((tunnel, out_rx))
    }

    /// `tunnel` now serves exactly `stores`. A store another tunnel was
    /// serving moves here ("a later tunnel for the same store replaces the
    /// earlier one") and that tunnel's members of it are closed; a tunnel left
    /// serving nothing by that is closed too — it is the socket the owner's
    /// restarted server left behind. A store this tunnel served and no longer
    /// announces is withdrawn.
    fn announce(&self, tunnel: &Arc<Tunnel>, stores: HashSet<String>) {
        let mut guard = lock(&self.registry);
        let registry = &mut *guard;
        let Some(previous) = registry.tunnels.get(&tunnel.id).map(|entry| entry.stores.clone()) else {
            return; // torn down while the announce was being checked
        };

        for withdrawn in previous.difference(&stores) {
            if registry.by_store.get(withdrawn) == Some(&tunnel.id) {
                registry.by_store.remove(withdrawn);
            }
            tunnel.close_conns(Close::STORE_WITHDRAWN, |conn| &conn.store_id == withdrawn);
        }
        for store_id in &stores {
            let Some(earlier_id) = registry.by_store.insert(store_id.clone(), tunnel.id).filter(|id| *id != tunnel.id) else {
                continue;
            };
            let Some(earlier) = registry.tunnels.get_mut(&earlier_id) else { continue };
            earlier.stores.remove(store_id);
            // A tunnel left serving nothing is closed, and its members go with
            // it: there is no owner end to tell about them then. The tunnel's
            // signal is set first, so its writer sends the close frame and
            // nothing a member's task might queue for it in the meantime.
            let members_close = if earlier.stores.is_empty() {
                signal_close(&earlier.tunnel.close, Close::new(CLOSE_REPLACED, "replaced by a later tunnel"));
                Close::OWNER_OFFLINE
            } else {
                Close::STORE_WITHDRAWN
            };
            let closed = earlier.tunnel.close_conns(members_close, |conn| &conn.store_id == store_id);
            tracing::info!(store_id = %store_id, members_closed = closed, "relay: a later tunnel took over the store");
        }
        if let Some(entry) = registry.tunnels.get_mut(&tunnel.id) {
            entry.stores = stores;
        }
    }

    /// The tunnel is gone: its stores are behind nothing, and every member
    /// connection through it is closed.
    fn remove_tunnel(&self, tunnel: &Tunnel) {
        let mut guard = lock(&self.registry);
        let registry = &mut *guard;
        let Some(entry) = registry.tunnels.remove(&tunnel.id) else { return };
        for store_id in &entry.stores {
            if registry.by_store.get(store_id) == Some(&tunnel.id) {
                registry.by_store.remove(store_id);
            }
        }
        let closed = tunnel.close_conns(Close::OWNER_OFFLINE, |_| true);
        tracing::info!(stores = entry.stores.len(), members_closed = closed, tunnels = registry.tunnels.len(), "relay: tunnel closed");
    }

    /// The store's record is gone (`DELETE /stores/{id}`): stop piping to it
    /// now, not when its members' tokens run out. The tunnel itself stays, for
    /// whatever else it serves.
    pub fn withdraw_store(&self, store_id: &str) {
        let mut guard = lock(&self.registry);
        let registry = &mut *guard;
        let Some(tunnel_id) = registry.by_store.remove(store_id) else { return };
        let Some(entry) = registry.tunnels.get_mut(&tunnel_id) else { return };
        entry.stores.remove(store_id);
        let closed = entry.tunnel.close_conns(Close::STORE_WITHDRAWN, |conn| conn.store_id == store_id);
        tracing::info!(store_id = %store_id, members_closed = closed, "relay: store withdrawn");
    }

    /// A virtual connection to whichever tunnel serves `store_id`.
    fn open_conn(&self, store_id: &str) -> Result<OpenedConn, OpenRefused> {
        let registry = lock(&self.registry);
        let tunnel = registry
            .by_store
            .get(store_id)
            .and_then(|id| registry.tunnels.get(id))
            .map(|entry| entry.tunnel.clone())
            .ok_or(OpenRefused::OwnerOffline)?;
        let mut conns = lock(&tunnel.conns);
        if conns.open.len() >= self.limits.max_connections_per_tunnel {
            return Err(OpenRefused::TunnelFull);
        }
        let mut conn = conns.next;
        while conns.open.contains_key(&conn) {
            conn = conn.wrapping_add(1);
        }
        conns.next = conn.wrapping_add(1);
        let (texts, texts_rx) = mpsc::channel(MEMBER_QUEUE);
        let close = close_signal();
        conns.open.insert(conn, Conn { store_id: store_id.to_string(), texts, close: close.clone() });
        drop(conns);
        Ok(OpenedConn { tunnel, conn, texts: texts_rx, close })
    }
}

// ── Sockets ──────────────────────────────────────────────────────────────

/// The write half of a socket, as a task of its own so that reading never
/// waits on writing (a reader stuck behind its own writer is how two relayed
/// peers deadlock each other). Sends what `queue` yields, pings on the
/// interval, and ends on the close signal by sending the close frame. A write
/// that does not complete within `stall_timeout` sets the signal itself: the
/// peer has stopped reading, and the reader half must hear of it.
async fn write_half(mut sink: SplitSink<WebSocket, Message>, mut queue: mpsc::Receiver<Message>, close: CloseSignal, limits: RelayLimits) {
    let mut close_rx = close.subscribe();
    let mut ping = tokio::time::interval_at(Instant::now() + limits.ping_interval, limits.ping_interval);
    ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut drained = false;
    loop {
        let message = tokio::select! {
            biased;
            close = closed(&mut close_rx) => {
                // An orderly end (the owner closed the connection) comes
                // after whatever the owner said before it: the last answer is
                // delivered, then the close. Any other end is abrupt by
                // nature and what is queued goes with it.
                if close.code == CLOSE_NORMAL {
                    while let Ok(message) = queue.try_recv() {
                        if !matches!(tokio::time::timeout(limits.stall_timeout, sink.send(message)).await, Ok(Ok(()))) {
                            break;
                        }
                    }
                }
                // Best effort and bounded: a peer that is not reading never
                // gets to hold this task open.
                let _ = tokio::time::timeout(limits.stall_timeout, sink.send(close.frame())).await;
                return;
            }
            queued = queue.recv(), if !drained => match queued {
                Some(message) => message,
                // Every sender is gone; the close signal is on its way.
                None => {
                    drained = true;
                    continue;
                }
            },
            _ = ping.tick() => Message::Ping(Vec::new()),
        };
        match tokio::time::timeout(limits.stall_timeout, sink.send(message)).await {
            Ok(Ok(())) => {}
            // The socket is broken or the peer is not taking anything. Either
            // way this end is over; the close frame above is then a formality
            // that fails fast or times out.
            Ok(Err(_)) => signal_close(&close, Close::new(CLOSE_GOING_AWAY, "connection lost")),
            Err(_) => signal_close(&close, Close::new(CLOSE_TOO_SLOW, "not reading")),
        }
    }
}

/// What a socket's reader saw next.
enum Incoming {
    Message(Message),
    /// The peer closed, vanished, or broke the protocol. `too_big` when what
    /// it broke was the message size limit.
    Gone { too_big: bool },
    /// Nothing at all for `idle_timeout`, pings included.
    Idle,
    /// The close signal was set by somebody else.
    Closed(Close),
}

async fn read_next(stream: &mut SplitStream<WebSocket>, close_rx: &mut watch::Receiver<Option<Close>>, idle_at: Instant) -> Incoming {
    tokio::select! {
        biased;
        close = closed(close_rx) => Incoming::Closed(close),
        next = stream.next() => match next {
            Some(Ok(Message::Close(_))) | None => Incoming::Gone { too_big: false },
            Some(Ok(message)) => Incoming::Message(message),
            // axum hands the size limit's breach over as an opaque error;
            // its text is all there is to tell it by.
            Some(Err(e)) => Incoming::Gone { too_big: e.to_string().to_ascii_lowercase().contains("too long") },
        },
        _ = tokio::time::sleep_until(idle_at) => Incoming::Idle,
    }
}

/// How long a socket that has been sent its close frame is still read from.
const LINGER: Duration = Duration::from_secs(2);

/// After the close frame, keep reading (and discarding) until the peer has
/// closed too, briefly. Dropping a socket that still has unread bytes makes
/// the kernel reset the connection, and a reset can overtake the close frame
/// on its way to the peer — who would then see a broken connection where it
/// should have seen `owner offline`, and report an error instead of waiting.
async fn linger(stream: &mut SplitStream<WebSocket>) {
    let _ = tokio::time::timeout(LINGER, async {
        while let Some(Ok(message)) = stream.next().await {
            if matches!(message, Message::Close(_)) {
                break;
            }
        }
    })
    .await;
}

/// Refuse a socket that never became anything: say why, and let go of it.
async fn refuse(mut sink: SplitSink<WebSocket, Message>, mut stream: SplitStream<WebSocket>, close: Close, limits: &RelayLimits) {
    if let Ok(Ok(())) = tokio::time::timeout(limits.stall_timeout, sink.send(close.frame())).await {
        linger(&mut stream).await;
    }
}
