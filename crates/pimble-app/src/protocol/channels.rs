//! The two queues between the UI and its backend, commands one way and events
//! the other: one pair ([`channels`]), the same on the desktop and in the
//! browser.
//!
//! **Neither queue refuses anything because it is long.** They carry typed
//! edits, remote updates and the answers the UI waits for, and nothing says
//! one of those again. Until 2026-12-17 they held 100 commands and 1000 events
//! and dropped what came next, so an edit typed behind a burst of reads never
//! reached the server, and everything typed after it in that note waited
//! there, unseen, for the part that was missing.
//!
//! Neither end waits for the other either. The UI thread must never block, and
//! a backend that waited for the UI would hold up the edits behind it. So a
//! queue grows for as long as its reader is behind: by what the person does
//! meanwhile, or by what a sync brings before the window next draws (which the
//! API's own queue of changes, `Pimble::next_change`, held before it anyway).
//! The window takes a long one a share a turn (`events::pump_backend_events`).
//!
//! What may be dropped is the short list in [`BackendCommand::comes_again`]
//! and [`BackendEvent::comes_again`]: what its sender sends again unasked. It
//! is dropped only while the queue is already long, so that presence and
//! pictures never add to a backlog.

use crossbeam_channel::{unbounded, Receiver, Sender, TrySendError};

use super::{BackendCommand, BackendEvent, BackendHandle};

/// How many commands wait before one that comes again is dropped.
const LONG_COMMANDS: usize = 100;
/// How many events wait before one that comes again is dropped. Each may be a
/// whole picture, which is what this bound is for (docs/IMAGES_CONTRACT.md
/// "Showing").
const LONG_EVENTS: usize = 1000;

impl BackendCommand {
    /// Whether whoever sends this sends it again by itself, so that one lost
    /// is only late: where this window is (the next heartbeat says it), and a
    /// picture's bytes (the retry pass of `pictures::showing` asks again). A
    /// goodbye is said once, so it is not one of them.
    fn comes_again(&self) -> bool {
        matches!(self, BackendCommand::PublishPresence { left: false, .. } | BackendCommand::GetBlob { .. })
    }
}

impl BackendEvent {
    /// Whether this arrives again by itself: where another window is (its next
    /// heartbeat), and a picture's bytes (asked for again when no answer came).
    /// An agent has no heartbeat, only a frame per call that holds for less
    /// than a window's, so that one is kept.
    fn comes_again(&self) -> bool {
        match self {
            BackendEvent::PresenceFrame { frame } => !frame.left && frame.ttl_ms >= pimble_rpc::PRESENCE_TTL_MS,
            BackendEvent::BlobLoaded { .. } => true,
            _ => false,
        }
    }
}

/// The UI's way to send commands. Never blocks.
#[derive(Clone)]
pub struct CommandSender(Sender<BackendCommand>);

impl CommandSender {
    /// Send `cmd`; whether it went. Only one that comes again may not, or any
    /// once the backend is gone.
    pub fn send(&self, cmd: BackendCommand) -> bool {
        if cmd.comes_again() && self.0.len() >= LONG_COMMANDS {
            tracing::debug!("{} commands wait: one that comes again was dropped", self.0.len());
            return false;
        }
        sent("command", self.0.try_send(cmd))
    }
}

/// The backend's way to send events. Never blocks, so it may be called from
/// any task.
#[derive(Clone)]
pub struct EventSender(Sender<BackendEvent>);

impl EventSender {
    /// Send `event`; whether it went, as [`CommandSender::send`] says it.
    pub fn send(&self, event: BackendEvent) -> bool {
        if event.comes_again() && self.0.len() >= LONG_EVENTS {
            tracing::debug!("{} events wait: one that comes again was dropped", self.0.len());
            return false;
        }
        sent("event", self.0.try_send(event))
    }
}

fn sent<T>(what: &str, result: Result<(), TrySendError<T>>) -> bool {
    match &result {
        Ok(()) => {}
        // The window, or its backend, is gone: the app is quitting.
        Err(TrySendError::Disconnected(_)) => tracing::debug!("a {what} was sent to no one"),
        // Never in the app, whose queues are unbounded.
        Err(TrySendError::Full(_)) => tracing::error!("a {what} was lost on a full queue"),
    }
    result.is_ok()
}

/// The backend's ends of the two queues.
pub struct BackendSide {
    pub commands: Receiver<BackendCommand>,
    pub events: EventSender,
}

/// A new pair of queues: the UI's ends, and the backend's.
pub fn channels() -> (BackendHandle, BackendSide) {
    let (commands_in, commands) = unbounded();
    let (events, event_rx) = unbounded();
    (BackendHandle { cmd_tx: CommandSender(commands_in), event_rx }, BackendSide { commands, events: EventSender(events) })
}

/// A test that plays the backend over a queue of its own.
#[cfg(test)]
impl From<Sender<BackendCommand>> for CommandSender {
    fn from(commands: Sender<BackendCommand>) -> Self {
        Self(commands)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pimble_core::{BlobId, BlobUrl, NodeId, StoreId};

    fn presence(left: bool) -> BackendCommand {
        BackendCommand::PublishPresence { store_id: StoreId::new(), node_id: NodeId::new(), session: "0".into(), focused: true, left, text: None, board: None }
    }

    fn frame(left: bool, ttl_ms: u64) -> BackendEvent {
        let frame = pimble_rpc::PresenceFrame {
            store_id: StoreId::new(),
            doc_id: NodeId::new(),
            session: "peer:0".into(),
            seq: 1,
            who: None,
            left,
            body: String::new(),
            sealed: false,
            ttl_ms,
        };
        BackendEvent::PresenceFrame { frame }
    }

    fn url() -> BlobUrl {
        BlobUrl::new(StoreId::new(), BlobId::new())
    }

    /// Behind a long queue only what comes again is dropped, and the sender is
    /// told; with room it goes like anything else.
    #[test]
    fn only_what_comes_again_is_dropped_and_only_behind_a_long_queue() {
        let (ui, backend) = channels();
        assert!(ui.send(presence(false)));
        assert!(ui.send(BackendCommand::GetBlob { url: url() }));
        while backend.commands.len() < LONG_COMMANDS {
            assert!(ui.send(BackendCommand::ListStores));
        }
        assert!(!ui.send(presence(false)));
        assert!(!ui.send(BackendCommand::GetBlob { url: url() }));
        assert!(ui.send(presence(true)), "a goodbye is said once");
        assert!(ui.send(BackendCommand::ListStores));
        assert_eq!(backend.commands.len(), LONG_COMMANDS + 2);
        backend.commands.try_iter().count();
        assert!(ui.send(presence(false)), "the backlog is gone");

        let blob = || BackendEvent::BlobLoaded { url: url(), result: Err("not here".into()) };
        use pimble_api::presence::AGENT_TTL_MS;
        use pimble_rpc::PRESENCE_TTL_MS;
        assert!(backend.events.send(frame(false, PRESENCE_TTL_MS)));
        assert!(backend.events.send(blob()));
        while ui.event_rx.len() < LONG_EVENTS {
            assert!(backend.events.send(BackendEvent::Disconnected));
        }
        assert!(!backend.events.send(frame(false, PRESENCE_TTL_MS)));
        assert!(!backend.events.send(blob()));
        assert!(backend.events.send(frame(true, PRESENCE_TTL_MS)));
        assert!(backend.events.send(frame(false, AGENT_TTL_MS)), "an agent says where it is once");
        assert!(backend.events.send(BackendEvent::Disconnected));
        assert_eq!(ui.event_rx.len(), LONG_EVENTS + 3);
    }

    /// With the other end gone nothing is sent, and nothing panics or waits.
    #[test]
    fn sending_to_no_one_says_so() {
        let (ui, backend) = channels();
        drop(backend.commands);
        assert!(!ui.send(BackendCommand::ListStores));
        drop(ui);
        assert!(!backend.events.send(BackendEvent::Disconnected));
    }
}
