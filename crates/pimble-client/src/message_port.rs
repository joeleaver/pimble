//! A connection to the Pimble server in a browser's worker over a
//! `MessagePort` (docs/ONE_CODEBASE_CONTRACT.md seam A, section 4): the same
//! frames as every other transport and the same `PimbleClient`. JSON-RPC
//! text is one string per message; a blob frame, the bytes of a picture
//! (docs/IMAGES_CONTRACT.md, "The binary blob path"), is one `ArrayBuffer`,
//! transferred rather than copied. The worker's side reads its end of the
//! channel with [`PortFrames`] too and hands it to
//! `pimble_rpc::dispatch::session::serve_with` (crates/pimble-worker).
//!
//! The worker on the other end may be another version: the leader tab's,
//! loaded before this page was (an older worker skips an `ArrayBuffer` it
//! cannot read, and a picture's call would go unanswered). So the client
//! asks before its first picture ([`PeerFrames::Ask`],
//! `pimble_rpc::BLOB_FRAMES_METHOD`), and keeps to the JSON calls when the
//! worker does not say it reads frames.
//!
//! A `MessagePort` says nothing when the other side goes: a worker that has
//! stopped leaves this client's calls unanswered. So whoever notices (the
//! page's hub, when the leader tab's lock passes or its worker is replaced;
//! `web/hub.js`) posts `null` on the port: [`PortFrames`] ends there, and a
//! client over it is disconnected, as one whose WebSocket closed.

use js_sys::{Array, ArrayBuffer, Uint8Array};
use pimble_rpc::Frame;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};
use url::Url;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{MessageEvent, MessagePort};

use crate::frames::{client_over, PeerFrames};
use crate::PimbleClient;

/// What [`PimbleClient::url`] answers for a connection over a port.
pub const MESSAGE_PORT_URL: &str = "pimble-message-port://worker/";

/// The port failed, or its other side stopped listening.
#[derive(Debug, thiserror::Error)]
#[error("the Pimble server's message port: {0}")]
pub struct PortError(String);

/// The frame a message's data is: a string is text, an `ArrayBuffer` a blob
/// frame. `None` for anything else.
pub fn frame_of(data: &JsValue) -> Option<Frame> {
    if let Some(text) = data.as_string() {
        return Some(Frame::Text(text));
    }
    data.dyn_ref::<ArrayBuffer>().map(|buffer| Frame::Binary(Uint8Array::new(buffer).to_vec()))
}

/// The frames arriving on a `MessagePort`, in order. Listening starts when
/// this is made (`onmessage`, which also starts the port) and stops when it
/// is dropped. `null` says the other side has gone: nothing arrives after
/// it. Any other message that is neither a string nor an `ArrayBuffer` is
/// not a frame: it is skipped and logged.
pub struct PortFrames {
    port: MessagePort,
    rx: UnboundedReceiver<Frame>,
    // Kept alive for as long as the port is read.
    _listener: Closure<dyn FnMut(MessageEvent)>,
}

impl PortFrames {
    pub fn listen(port: &MessagePort) -> Self {
        let (tx, rx) = unbounded_channel();
        let mut tx = Some(tx);
        let listener = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
            let data = event.data();
            match frame_of(&data) {
                Some(frame) => {
                    if let Some(tx) = &tx {
                        let _ = tx.send(frame);
                    }
                }
                None if data.is_null() => {
                    // The other side has gone: the channel ends.
                    tx = None;
                }
                None => tracing::warn!("a message that is not a frame arrived on the Pimble server's port; skipped"),
            }
        });
        port.set_onmessage(Some(listener.as_ref().unchecked_ref()));
        Self { port: port.clone(), rx, _listener: listener }
    }

    /// The next frame; `None` once nothing can arrive any more.
    pub async fn next(&mut self) -> Option<Frame> {
        self.rx.recv().await
    }

    /// As a stream, for `session::serve_with`.
    pub fn into_stream(self) -> impl futures::Stream<Item = Frame> + Unpin {
        Box::pin(futures::stream::unfold(self, |mut port| async move { port.next().await.map(|frame| (frame, port)) }))
    }
}

impl Drop for PortFrames {
    fn drop(&mut self) {
        self.port.set_onmessage(None);
    }
}

/// Say on `port` that this side has gone (see [`PortFrames`]).
pub fn post_gone(port: &MessagePort) {
    let _ = port.post_message(&JsValue::NULL);
}

/// Send one frame on `port`: text as a string, a blob frame as an
/// `ArrayBuffer` handed over with the message (transferred, so the browser
/// does not copy it again).
pub fn post_frame(port: &MessagePort, frame: &Frame) -> Result<(), PortError> {
    let posted = match frame {
        Frame::Text(text) => port.post_message(&JsValue::from_str(text)),
        Frame::Binary(bytes) => {
            let buffer = Uint8Array::from(bytes.as_slice()).buffer();
            port.post_message_with_transferable(&buffer, &Array::of1(&buffer))
        }
    };
    posted.map_err(|e| PortError(e.as_string().unwrap_or_else(|| format!("{e:?}"))))
}

impl PimbleClient {
    /// A client of the server listening on the other end of `port` (one end
    /// of a `MessageChannel`, the other handed to the worker). Runs on
    /// `spawn_local`. Once the client is dropped the port says so to the
    /// other side and closes.
    pub fn over_message_port(port: MessagePort) -> Self {
        let incoming = PortFrames::listen(&port).into_stream();
        let (out, mut outgoing) = unbounded_channel::<Frame>();
        wasm_bindgen_futures::spawn_local(async move {
            while let Some(frame) = outgoing.recv().await {
                if let Err(e) = post_frame(&port, &frame) {
                    tracing::warn!("{e}");
                    break;
                }
            }
            post_gone(&port);
            port.close();
        });
        // The worker serves the port with `Limits::LOCAL`: no limit on a
        // message.
        client_over(out, Box::pin(incoming), Url::parse(MESSAGE_PORT_URL).expect("a valid URL"), PeerFrames::Ask, None)
    }
}
