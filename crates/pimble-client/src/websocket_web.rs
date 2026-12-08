//! The WebSocket to a Pimble server in a browser: the page's own
//! `WebSocket` through web-sys, carrying frames (`crate::frames`), as
//! `websocket.rs` does natively. It offers the `pimble.frames.1` subprotocol
//! (docs/IMAGES_CONTRACT.md, "The binary blob path"). A browser fails a
//! socket whose server took none of the offered subprotocols without saying
//! why, so a socket that does not open is tried once more without the offer;
//! a server that took it reads blob frames, and with any other pictures
//! travel as JSON.
//!
//! The `WebSocket` constructor takes a URL and subprotocols and nothing
//! else, so the credential is in the URL (`url_with_access_token`), which is
//! never logged or put in an error here.

use std::cell::RefCell;
use std::rc::Rc;

use js_sys::{ArrayBuffer, Uint8Array};
use pimble_rpc::{Frame, FRAMES_SUBPROTOCOL};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio::sync::oneshot;
use url::Url;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;
use web_sys::{BinaryType, Event, MessageEvent, WebSocket};

use crate::error::{ClientError, Result};
use crate::frames::{FrameStream, FrameTx};

/// An open socket: where frames go, what arrives, and whether the server
/// reads blob frames.
pub(crate) struct Opened {
    pub out: FrameTx,
    pub incoming: FrameStream,
    pub frames: bool,
}

/// Open the socket to `url` (which carries the credential, if any).
pub(crate) async fn open(url: &Url) -> Result<Opened> {
    match attempt(url, true).await {
        Ok(opened) => Ok(opened),
        Err(_) => attempt(url, false).await,
    }
}

/// What the socket's handlers share until it opens, and after.
struct Shared {
    /// Told once whether the socket opened.
    opened: Option<oneshot::Sender<bool>>,
    /// Where arriving frames go; dropped when the socket closes.
    frames: Option<UnboundedSender<Frame>>,
}

/// The socket's handlers, kept alive for as long as it is in use.
struct Handlers {
    _open: Closure<dyn FnMut(Event)>,
    _error: Closure<dyn FnMut(Event)>,
    _close: Closure<dyn FnMut(Event)>,
    _message: Closure<dyn FnMut(MessageEvent)>,
}

fn ended(shared: &Rc<RefCell<Shared>>) {
    let mut shared = shared.borrow_mut();
    if let Some(opened) = shared.opened.take() {
        let _ = opened.send(false);
    }
    shared.frames = None;
}

fn listen(socket: &WebSocket, shared: &Rc<RefCell<Shared>>) -> Handlers {
    let on_open = {
        let shared = Rc::clone(shared);
        Closure::<dyn FnMut(Event)>::new(move |_| {
            if let Some(opened) = shared.borrow_mut().opened.take() {
                let _ = opened.send(true);
            }
        })
    };
    let on_error = {
        let shared = Rc::clone(shared);
        Closure::<dyn FnMut(Event)>::new(move |_| ended(&shared))
    };
    let on_close = {
        let shared = Rc::clone(shared);
        Closure::<dyn FnMut(Event)>::new(move |_| ended(&shared))
    };
    let on_message = {
        let shared = Rc::clone(shared);
        Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
            let data = event.data();
            let frame = match data.as_string() {
                Some(text) => Frame::Text(text),
                None => match data.dyn_ref::<ArrayBuffer>() {
                    Some(buffer) => Frame::Binary(Uint8Array::new(buffer).to_vec()),
                    None => {
                        tracing::warn!("the Pimble server sent a message that is not a frame; skipped");
                        return;
                    }
                },
            };
            if let Some(frames) = &shared.borrow().frames {
                let _ = frames.send(frame);
            }
        })
    };
    socket.set_onopen(Some(on_open.as_ref().unchecked_ref()));
    socket.set_onerror(Some(on_error.as_ref().unchecked_ref()));
    socket.set_onclose(Some(on_close.as_ref().unchecked_ref()));
    socket.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    Handlers { _open: on_open, _error: on_error, _close: on_close, _message: on_message }
}

fn unlisten(socket: &WebSocket) {
    socket.set_onopen(None);
    socket.set_onerror(None);
    socket.set_onclose(None);
    socket.set_onmessage(None);
}

async fn attempt(url: &Url, offer: bool) -> Result<Opened> {
    let made = if offer { WebSocket::new_with_str(url.as_str(), FRAMES_SUBPROTOCOL) } else { WebSocket::new(url.as_str()) };
    // The constructor's error names the URL, which may carry the credential.
    let socket = made.map_err(|_| ClientError::Connection("the WebSocket address is not valid".to_string()))?;
    socket.set_binary_type(BinaryType::Arraybuffer);

    let (opened, is_open) = oneshot::channel();
    let (frames, arriving) = unbounded_channel();
    let shared = Rc::new(RefCell::new(Shared { opened: Some(opened), frames: Some(frames) }));
    let handlers = listen(&socket, &shared);
    if !is_open.await.unwrap_or(false) {
        unlisten(&socket);
        let _ = socket.close();
        return Err(ClientError::Connection("the WebSocket to the Pimble server could not be opened".to_string()));
    }
    let frames = offer && socket.protocol() == FRAMES_SUBPROTOCOL;

    let (out, mut outgoing) = unbounded_channel::<Frame>();
    wasm_bindgen_futures::spawn_local(async move {
        // The handlers live as long as frames can go out: until the client
        // is dropped.
        let _handlers = handlers;
        while let Some(frame) = outgoing.recv().await {
            let sent = match &frame {
                Frame::Text(text) => socket.send_with_str(text),
                Frame::Binary(bytes) => socket.send_with_u8_array(bytes),
            };
            if sent.is_err() {
                break;
            }
        }
        unlisten(&socket);
        let _ = socket.close();
    });
    let incoming = futures::stream::unfold(arriving, |mut arriving| async move { arriving.recv().await.map(|frame| (frame, arriving)) });
    Ok(Opened { out, incoming: Box::pin(incoming), frames })
}
