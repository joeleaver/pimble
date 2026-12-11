//! A member's connection to a relayed store (`GET /api/v1/relay/<store
//! id>`): checked as plain HTTP before the upgrade, then a virtual
//! connection over the store's tunnel (see the parent module).

use super::*;
#[derive(Deserialize)]
pub struct MemberQuery {
    /// The JWT, for a browser: a WebSocket there cannot set a header.
    #[serde(default)]
    access_token: Option<String>,
    /// The document formats a browser's build announces, for the same
    /// reason (docs/FORMAT_GATE_CONTRACT.md section 2).
    #[serde(default)]
    pimble_format: Option<String>,
}

/// The document formats the member announced, as it sent them: the
/// `X-Pimble-Format` header, else the `pimble_format` parameter. The relay
/// passes the value on and judges nothing of it; one that could not be a
/// format (a line break in it, or too long) is passed on as none, which the
/// owner's server reads as the oldest formats.
fn announced_format(headers: &HeaderMap, query: Option<String>) -> Option<String> {
    let value = match headers.get(pimble_core::format::HEADER) {
        Some(header) => header.to_str().ok()?.to_string(),
        None => query?,
    };
    (value.len() <= MAX_FORMAT_BYTES && !value.contains(['\n', '\r'])).then_some(value)
}

/// What opens a member's virtual connection on `tunnel`: [`KIND_OPEN_FORMAT`]
/// with the member's formats for a tunnel that reads it, [`KIND_OPEN`] with
/// the token alone for one from before the gate.
fn open_frame(tunnel: &Tunnel, conn: u32, format: Option<&str>, token: &str) -> Vec<u8> {
    if tunnel.formats.load(std::sync::atomic::Ordering::Relaxed) {
        let payload = format!("{}\n{}", format.unwrap_or(""), token);
        frame(conn, KIND_OPEN_FORMAT, payload.as_bytes())
    } else {
        frame(conn, KIND_OPEN, token.as_bytes())
    }
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers.get(AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ").map(str::trim).filter(|token| !token.is_empty())
}

/// A browser may connect from this service's own public origin and no other
/// (one origin serves the app, the API and the relay); anything that is not a
/// browser sends no `Origin` at all and is judged by its token alone.
fn origin_allowed(headers: &HeaderMap, public_url: &str) -> bool {
    match headers.get(ORIGIN) {
        None => true,
        Some(origin) => origin.to_str().is_ok_and(|origin| origin.eq_ignore_ascii_case(public_url.trim_end_matches('/'))),
    }
}

/// `GET /api/v1/relay/<store id>` — a member's connection. Everything that
/// can refuse it for who is asking happens before the upgrade, as plain HTTP
/// statuses; what can only be known afterwards (is the owner there, is there
/// room) is answered with a close code.
pub async fn member_connection(
    State(state): State<AppState>,
    Path(store_id): Path<String>,
    Query(query): Query<MemberQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, CloudError> {
    if !origin_allowed(&headers, &state.config.public_url) {
        return Err(CloudError::Forbidden("this origin may not use the relay".to_string()));
    }
    let store_id = StoreId::parse(store_id.trim()).map_err(|e| CloudError::BadRequest(format!("not a store id: {e}")))?.as_uuid().to_string();
    let format = announced_format(&headers, query.pimble_format);
    let token = bearer(&headers)
        .map(str::to_string)
        .or(query.access_token.filter(|token| !token.is_empty()))
        .ok_or_else(|| CloudError::Unauthorized("no Authorization: Bearer <token> header or access_token parameter".to_string()))?;
    let verified = state.signer.verify(&token).await.map_err(|rejection| match rejection {
        JwtRejection::KeysUnavailable(why) => CloudError::Internal(format!("verifying a relay token: {why}")),
        other => CloudError::Unauthorized(other.to_string()),
    })?;
    if !verified.names_store(&store_id) {
        return Err(CloudError::Forbidden("this token grants nothing on this store".to_string()));
    }
    // The token travels on to the owner's machine. Only one that is good for
    // this store and nothing else may (`VerifiedToken::names_only`).
    if !verified.names_only(&store_id) {
        return Err(CloudError::Forbidden(
            "the relay takes the token minted for this store alone (`stores[].token` in the answer of POST /api/v1/token), not the account's general one".to_string(),
        ));
    }

    let limits = state.relay.limits().clone();
    Ok(ws
        .max_message_size(limits.max_message_bytes)
        .max_frame_size(limits.max_message_bytes)
        .on_upgrade(move |socket| run_member(state, store_id, token, format, verified.exp, socket)))
}

async fn run_member(state: AppState, store_id: String, token: String, format: Option<String>, exp: i64, socket: WebSocket) {
    let limits = state.relay.limits().clone();
    let (sink, mut stream) = socket.split();

    let OpenedConn { tunnel, conn, texts, close } = match state.relay.open_conn(&store_id) {
        Ok(opened) => opened,
        Err(refused) => {
            let close = match refused {
                OpenRefused::OwnerOffline => Close::OWNER_OFFLINE,
                OpenRefused::TunnelFull => Close::new(CLOSE_OVER_LIMIT, "too many connections"),
            };
            refuse(sink, stream, close, &limits).await;
            return;
        }
    };
    tracing::debug!(store_id = %store_id, "relay: member connected");

    let writer = tokio::spawn(write_half(sink, texts, close.clone(), limits.clone()));
    let mut close_rx = close.subscribe();

    // Handing a frame to the tunnel waits for room on it (that wait is the
    // backpressure on this member) but never past this connection's end.
    let to_owner = |bytes: Vec<u8>| {
        let out = tunnel.out.clone();
        let mut close_rx = close.subscribe();
        async move {
            tokio::select! {
                biased;
                close = closed(&mut close_rx) => Err(close),
                sent = out.send(Message::Binary(bytes)) => sent.map_err(|_| Close::OWNER_OFFLINE),
            }
        }
    };

    let expires = tokio::time::sleep(Duration::from_secs(u64::try_from(exp - chrono::Utc::now().timestamp()).unwrap_or(0)));
    tokio::pin!(expires);

    // `open` first, carrying the token (and the member's formats, to a
    // tunnel that reads them): the owner's server is who decides what this
    // member may do, so it is shown what the relay was shown.
    let ended = match to_owner(open_frame(&tunnel, conn, format.as_deref(), &token)).await {
        Err(close) => close,
        Ok(()) => {
            drop(token);
            let mut idle_at = Instant::now() + limits.idle_timeout;
            loop {
                let incoming = tokio::select! {
                    biased;
                    _ = &mut expires => break Close::new(CLOSE_TOKEN_EXPIRED, "token expired"),
                    incoming = read_next(&mut stream, &mut close_rx, idle_at) => incoming,
                };
                match incoming {
                    Incoming::Closed(close) => break close,
                    Incoming::Gone { too_big: true } => break Close::new(CLOSE_TOO_BIG, "message too large"),
                    Incoming::Gone { too_big: false } => break Close::new(CLOSE_NORMAL, "bye"),
                    Incoming::Idle => break Close::new(CLOSE_GOING_AWAY, "no answer to pings"),
                    Incoming::Message(Message::Text(text)) if text.len() > limits.max_message_bytes => {
                        break Close::new(CLOSE_TOO_BIG, "message too large");
                    }
                    Incoming::Message(Message::Text(text)) => {
                        if let Err(close) = to_owner(frame(conn, KIND_TEXT, text.as_bytes())).await {
                            break close;
                        }
                    }
                    Incoming::Message(Message::Binary(_)) => break Close::new(CLOSE_UNSUPPORTED, "only text messages are relayed"),
                    Incoming::Message(_) => {}
                }
                idle_at = Instant::now() + limits.idle_timeout;
            }
        }
    };

    tunnel.remove_conn(conn);
    signal_close(&close, ended);
    // Whoever set the signal first is why this ended, and says whether the
    // owner already knows.
    let ended = (*close.borrow()).unwrap_or(ended);
    if ended.tell_owner {
        // Past the connection's own end, so not through `to_owner`; bounded
        // by the tunnel's writer, which gives up on a stuck owner by itself.
        let _ = tunnel.out.send(Message::Binary(frame(conn, KIND_CLOSE, &[]))).await;
    }
    tracing::debug!(store_id = %store_id, code = ended.code, "relay: member disconnected");
    let _ = writer.await;
    linger(&mut stream).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_members_format_comes_from_the_header_or_the_query() {
        let mut headers = HeaderMap::new();
        assert_eq!(announced_format(&headers, Some("reads=2; writes=1".into())).as_deref(), Some("reads=2; writes=1"));
        headers.insert(pimble_core::format::HEADER, "reads=3; writes=3".parse().unwrap());
        assert_eq!(announced_format(&headers, Some("reads=2; writes=1".into())).as_deref(), Some("reads=3; writes=3"));
        assert_eq!(announced_format(&HeaderMap::new(), None), None);
        assert_eq!(announced_format(&HeaderMap::new(), Some("reads=2\ntoken".into())), None, "a line break would end the format early");
    }
}
