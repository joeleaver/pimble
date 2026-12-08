//! A connection to a server in the same process (docs/ONE_CODEBASE_CONTRACT.md
//! seam A): frames over a pair of channels to
//! `pimble_rpc::dispatch::session::serve`, with no socket. The client is the
//! same `PimbleClient` a WebSocket gives, so everything built on it works
//! over either; `message_port.rs` is the same with a browser `MessagePort`
//! where the channels are. The session reads blob frames, so pictures cross
//! as bytes, never as base64 (docs/IMAGES_CONTRACT.md).

use pimble_rpc::dispatch::session::ClientEnd;
use url::Url;

use crate::frames::{client_over, PeerFrames};
use crate::PimbleClient;

/// What [`PimbleClient::url`] answers for an in-process connection.
pub const IN_PROCESS_URL: &str = "pimble-in-process://local/";

impl PimbleClient {
    /// A client of the server on the other end of `end` (made with
    /// `pimble_rpc::dispatch::session::channel`, the other end served by
    /// `session::serve`). Natively it needs a tokio runtime, as every
    /// `PimbleClient` does; in a browser it runs on `spawn_local`.
    pub fn in_process(end: ClientEnd) -> Self {
        let ClientEnd { to_server, from_server } = end;
        let incoming = futures::stream::unfold(from_server, |mut rx| async move { rx.recv().await.map(|frame| (frame, rx)) });
        client_over(to_server, Box::pin(incoming), Url::parse(IN_PROCESS_URL).expect("a valid URL"), PeerFrames::Read)
    }

    /// A client over the same channels to a session that may be of another
    /// version: a bridge that hands frames on to a server elsewhere, as a
    /// worker's `MessagePort` does (`over_message_port` is this with a
    /// port). Before its first picture it asks whether the session reads
    /// blob frames (`pimble_rpc::BLOB_FRAMES_METHOD`) and keeps to the JSON
    /// calls if it does not say so.
    pub fn over_bridge(end: ClientEnd) -> Self {
        let ClientEnd { to_server, from_server } = end;
        let incoming = futures::stream::unfold(from_server, |mut rx| async move { rx.recv().await.map(|frame| (frame, rx)) });
        client_over(to_server, Box::pin(incoming), Url::parse(IN_PROCESS_URL).expect("a valid URL"), PeerFrames::Ask)
    }
}
