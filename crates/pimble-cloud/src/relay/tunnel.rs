//! The owner's tunnel: `GET /api/v1/relay`, the stores it serves, and the
//! frames it sends for its members (the wire is in `super`).

use super::*;


/// Refuses any request that carries an `Origin`: the tunnel is for a Pimble
/// server, and a browser (which always sends one on a WebSocket, and would
/// bring the session cookie along by itself) has no business opening it.
/// An extractor so that it runs before the session is even looked at.
pub struct NotABrowser;

#[async_trait::async_trait]
impl<S: Send + Sync> FromRequestParts<S> for NotABrowser {
    type Rejection = CloudError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        if parts.headers.contains_key(ORIGIN) {
            return Err(CloudError::Forbidden("the relay tunnel is not opened from a browser".to_string()));
        }
        Ok(NotABrowser)
    }
}

/// `GET /api/v1/relay` — the owner's tunnel.
pub async fn owner_tunnel(_not_a_browser: NotABrowser, State(state): State<AppState>, authed: AuthedUser, ws: WebSocketUpgrade) -> Response {
    let limits = state.relay.limits().clone();
    // Twice the member limit: one oversized message for one member must end
    // that virtual connection, not trip the socket's own limit and take the
    // tunnel (and everybody on it) down with it.
    ws.max_message_size(limits.max_message_bytes * 2 + FRAME_HEADER_BYTES)
        .max_frame_size(limits.max_message_bytes * 2 + FRAME_HEADER_BYTES)
        .on_upgrade(move |socket| run_tunnel(state, authed.user.rid, socket))
}

#[derive(Deserialize)]
struct Serve {
    serve: Vec<String>,
    /// The tunnel reads [`KIND_OPEN_FORMAT`] (docs/FORMAT_GATE_CONTRACT.md
    /// section 2). Absent from a tunnel from before the gate.
    #[serde(default)]
    formats: bool,
}

/// Of the announced ids, the ones this account may serve: relay-tier, live,
/// and owned by it (whole-store `owner`, the only kind of owner there is).
/// Anything else — a hosted store, somebody else's, an id that is not one —
/// is left out without a word more than its absence from `serving`.
async fn servable(state: &AppState, user_rid: u64, announced: &[String]) -> CloudResult<Vec<String>> {
    let mut serving = Vec::new();
    for raw in announced.iter().take(MAX_ANNOUNCED_STORES) {
        let Ok(store_id) = StoreId::parse(raw.trim()) else { continue };
        let store_id = store_id.as_uuid().to_string();
        if serving.contains(&store_id) {
            continue;
        }
        let Some(store) = state.db.find_hosted_store(&store_id).await? else { continue };
        if store.deleted || !store.is_relayed() {
            continue;
        }
        if state.db.find_grant(user_rid, store.rid, "").await?.is_some_and(|grant| grant.role == "owner") {
            serving.push(store_id);
        }
    }
    Ok(serving)
}

async fn run_tunnel(state: AppState, user_rid: u64, socket: WebSocket) {
    let limits = state.relay.limits().clone();
    let (sink, mut stream) = socket.split();

    let Some((tunnel, out_rx)) = state.relay.register_tunnel(user_rid) else {
        tracing::info!("relay: tunnel refused, the account has as many as it may");
        refuse(sink, stream, Close::new(CLOSE_OVER_LIMIT, "too many tunnels"), &limits).await;
        return;
    };

    let writer = tokio::spawn(write_half(sink, out_rx, tunnel.close.clone(), limits.clone()));
    let mut close_rx = tunnel.close.subscribe();

    let mut announced = false;
    let mut idle_at = Instant::now() + limits.announce_timeout;
    let close = loop {
        match read_next(&mut stream, &mut close_rx, idle_at).await {
            Incoming::Closed(close) => break close,
            Incoming::Gone { .. } => break Close::new(CLOSE_NORMAL, "bye"),
            Incoming::Idle if announced => break Close::new(CLOSE_GOING_AWAY, "no answer to pings"),
            Incoming::Idle => break Close::new(CLOSE_BAD_ANNOUNCE, "expected {\"serve\": [...]}"),
            Incoming::Message(Message::Text(text)) => {
                // `serve`, the first time or again: each one is the whole set
                // this tunnel serves from now on.
                let Ok(serve) = serde_json::from_str::<Serve>(&text) else {
                    break Close::new(CLOSE_BAD_ANNOUNCE, "expected {\"serve\": [...]}");
                };
                let serving = match servable(&state, user_rid, &serve.serve).await {
                    Ok(serving) => serving,
                    Err(e) => {
                        tracing::warn!(error = %e, "relay: could not check an announce against the database");
                        break Close::new(CLOSE_INTERNAL, "try again");
                    }
                };
                tunnel.formats.store(serve.formats, std::sync::atomic::Ordering::Relaxed);
                state.relay.announce(&tunnel, serving.iter().cloned().collect());
                announced = true;
                tracing::info!(stores = ?serving, announced = serve.serve.len(), "relay: tunnel serving");
                if tunnel.out.send(Message::Text(json!({ "serving": serving }).to_string())).await.is_err() {
                    break Close::new(CLOSE_GOING_AWAY, "connection lost");
                }
            }
            Incoming::Message(Message::Binary(_)) if !announced => break Close::new(CLOSE_BAD_ANNOUNCE, "expected {\"serve\": [...]}"),
            Incoming::Message(Message::Binary(bytes)) => {
                if bytes.len() < FRAME_HEADER_BYTES {
                    break Close::new(CLOSE_PROTOCOL, "a frame is [conn u32][kind u8][payload]");
                }
                let conn = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                let kind = bytes[4];
                let mut payload = bytes;
                payload.drain(..FRAME_HEADER_BYTES);
                from_owner(&tunnel, conn, kind, payload, &limits).await;
            }
            // Pings are answered by the socket itself; a pong, like anything
            // else that arrives, is the peer being alive.
            Incoming::Message(_) => {}
        }
        // Counted from here rather than from the read, so time spent handing
        // a message on (which is time spent not listening) is never held
        // against the peer. Before the announce the deadline stands.
        if announced {
            idle_at = Instant::now() + limits.idle_timeout;
        }
    };

    state.relay.remove_tunnel(&tunnel);
    signal_close(&tunnel.close, close);
    let _ = writer.await;
    linger(&mut stream).await;
}

/// One frame from the owner, for virtual connection `conn`. A connection the
/// relay no longer has is not an error: its `close` and the owner's last
/// frames for it simply crossed.
async fn from_owner(tunnel: &Tunnel, conn: u32, kind: u8, payload: Vec<u8>, limits: &RelayLimits) {
    let Some((texts, close)) = tunnel.conn(conn) else { return };
    let ended = match kind {
        KIND_TEXT if payload.len() > limits.max_message_bytes => Some(Close::new(CLOSE_TOO_BIG, "message too large")),
        KIND_TEXT => match String::from_utf8(payload) {
            // Waiting here is the backpressure on the owner: nothing more is
            // read from the tunnel until this member has room. It is bounded,
            // so one member who stops reading costs the others a pause, not
            // the tunnel.
            Ok(text) => match texts.send_timeout(Message::Text(text), limits.stall_timeout).await {
                Ok(()) => None,
                Err(mpsc::error::SendTimeoutError::Timeout(_)) => Some(Close::new(CLOSE_TOO_SLOW, "not reading")),
                Err(mpsc::error::SendTimeoutError::Closed(_)) => None, // already closing
            },
            Err(_) => Some(Close::new(CLOSE_INVALID_DATA, "text must be UTF-8")),
        },
        KIND_CLOSE => Some(Close::from_owner_side(CLOSE_NORMAL, "closed by the owner")),
        _ => Some(Close::new(CLOSE_PROTOCOL, "unknown frame kind")),
    };
    if let Some(ended) = ended {
        // Forgotten here and now, so nothing later in the tunnel reaches it;
        // the member's own task does the rest (its socket, and telling the
        // owner when the owner is not who ended it).
        tunnel.remove_conn(conn);
        signal_close(&close, ended);
    }
}
