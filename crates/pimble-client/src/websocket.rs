//! The WebSocket to a Pimble server, natively: tokio-tungstenite, carrying
//! frames (`crate::frames`). The client offers the `pimble.frames.1`
//! subprotocol (docs/IMAGES_CONTRACT.md, "The binary blob path"); a server
//! that takes it reads blob frames, and pictures cross as bytes. A server
//! that does not (an older one, the relay, a proxy that drops the header)
//! answers without a subprotocol, and a proxy that rewrites it answers with
//! another; tungstenite refuses both, so the client connects once more
//! without offering it and sends pictures as JSON.
//!
//! This replaces jsonrpsee's own `ws-client`, which sends and receives text
//! only, and keeps what it did: the credential in a request header, a 10 s
//! connect timeout, a limit on a message above `MAX_MESSAGE_BYTES` (the
//! limit itself is the session's and the client's, `pimble_rpc::message_limit`), and a refused
//! handshake's status in the error ("status code: 401"), which
//! `describe_connect_error` reads.

use std::time::Duration;

use futures::{SinkExt, StreamExt};
use pimble_rpc::{Frame, FRAMES_SUBPROTOCOL};
use tokio::sync::mpsc::unbounded_channel;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::error::{Error as WsError, ProtocolError, SubProtocolError};
use tokio_tungstenite::tungstenite::http::header::SEC_WEBSOCKET_PROTOCOL;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use url::Url;

use crate::error::{ClientError, Result};
use crate::frames::{FrameStream, FrameTx};

/// jsonrpsee's `ws-client` default, which this transport replaced.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// An open socket: where frames go, what arrives, and whether the server
/// reads blob frames.
pub(crate) struct Opened {
    pub out: FrameTx,
    pub incoming: FrameStream,
    pub frames: bool,
}

/// Why one attempt failed.
enum Failed {
    /// The server took none of the offered subprotocols, or answered with
    /// one not offered.
    NoSubprotocol,
    Other(ClientError),
}

/// Open the socket to `url` with `headers` on the request (the credential).
pub(crate) async fn open(url: &Url, headers: &[(HeaderName, HeaderValue)]) -> Result<Opened> {
    match attempt(url, headers, true).await {
        Ok(opened) => Ok(opened),
        Err(Failed::NoSubprotocol) => match attempt(url, headers, false).await {
            Ok(opened) => Ok(opened),
            Err(Failed::NoSubprotocol) => unreachable!("nothing was offered"),
            Err(Failed::Other(e)) => Err(e),
        },
        Err(Failed::Other(e)) => Err(e),
    }
}

/// The socket reads up to the transport's limit, above any message a
/// server sends (at most `MAX_MESSAGE_BYTES`, the session's limit).
fn config() -> WebSocketConfig {
    let mut config = WebSocketConfig::default();
    config.max_message_size = Some(pimble_rpc::message_limit::TRANSPORT_MESSAGE_BYTES);
    config.max_frame_size = Some(pimble_rpc::message_limit::TRANSPORT_MESSAGE_BYTES);
    config
}

fn connection_error(e: WsError) -> Failed {
    match e {
        WsError::Protocol(ProtocolError::SecWebSocketSubProtocolError(SubProtocolError::NoSubProtocol | SubProtocolError::InvalidSubProtocol)) => {
            Failed::NoSubprotocol
        }
        // jsonrpsee's wording, which `describe_connect_error` and the app's
        // messages match on.
        WsError::Http(response) => Failed::Other(ClientError::Connection(format!("Connection rejected with status code: {}", response.status().as_u16()))),
        other => Failed::Other(ClientError::Connection(other.to_string())),
    }
}

async fn attempt(url: &Url, headers: &[(HeaderName, HeaderValue)], offer: bool) -> std::result::Result<Opened, Failed> {
    let mut request = url.as_str().into_client_request().map_err(connection_error)?;
    for (name, value) in headers {
        request.headers_mut().insert(name.clone(), value.clone());
    }
    if offer {
        request.headers_mut().insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(FRAMES_SUBPROTOCOL));
    }
    let connecting = tokio_tungstenite::connect_async_with_config(request, Some(config()), true);
    let (socket, response) = match tokio::time::timeout(CONNECT_TIMEOUT, connecting).await {
        Ok(connected) => connected.map_err(connection_error)?,
        Err(_) => return Err(Failed::Other(ClientError::Connection(format!("Connection timeout exceeded: {CONNECT_TIMEOUT:?}")))),
    };
    // tungstenite has checked that an answered subprotocol is one offered.
    let frames = offer && response.headers().get(SEC_WEBSOCKET_PROTOCOL).is_some_and(|value| value == FRAMES_SUBPROTOCOL);

    let (mut sink, stream) = socket.split();
    let (out, mut outgoing) = unbounded_channel::<Frame>();
    tokio::spawn(async move {
        while let Some(frame) = outgoing.recv().await {
            let message = match frame {
                Frame::Text(text) => Message::Text(text),
                Frame::Binary(bytes) => Message::Binary(bytes),
            };
            if sink.send(message).await.is_err() {
                return;
            }
        }
        let _ = sink.close().await;
    });
    let incoming = futures::stream::unfold(stream, |mut stream| async move {
        loop {
            match stream.next().await? {
                Ok(Message::Text(text)) => return Some((Frame::Text(text), stream)),
                Ok(Message::Binary(bytes)) => return Some((Frame::Binary(bytes), stream)),
                // tungstenite answers pings itself.
                Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => continue,
                Ok(Message::Close(_)) => return None,
                Err(e) => {
                    tracing::debug!("the WebSocket to the Pimble server ended: {e}");
                    return None;
                }
            }
        }
    });
    Ok(Opened { out, incoming: Box::pin(incoming), frames })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server that answers without the subprotocol, or (a proxy that
    /// rewrites it) with another, is connected to again without the offer,
    /// and pictures go as JSON; any other failure is the connection's.
    #[test]
    fn a_missing_or_different_subprotocol_falls_back_to_json() {
        let subprotocol = |e| WsError::Protocol(ProtocolError::SecWebSocketSubProtocolError(e));
        assert!(matches!(connection_error(subprotocol(SubProtocolError::NoSubProtocol)), Failed::NoSubprotocol));
        assert!(matches!(connection_error(subprotocol(SubProtocolError::InvalidSubProtocol)), Failed::NoSubprotocol));
        assert!(matches!(connection_error(WsError::ConnectionClosed), Failed::Other(_)));
    }
}
