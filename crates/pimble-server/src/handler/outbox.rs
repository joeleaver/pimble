//! What one subscriber has still to be sent.
//!
//! Telling subscribers of a change puts it in each one's [`Outbox`] and waits
//! for nobody. The subscription's own method carries it from there to the
//! subscriber ([`Receiving::until_ended`]), in order, as fast as that
//! subscriber reads, so one that has stopped reading holds up itself alone.
//! What an outbox holds is bounded ([`OUTBOX_BYTES`]): a subscriber further
//! behind than that has its subscription ended with a sentence, rather than a
//! change left out that it would never know it missed. It subscribes again
//! and asks for what it lacks, as after a dropped connection.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use pimble_core::StoreId;
use pimble_rpc::dispatch::{SubscriptionMessage, SubscriptionResult, SubscriptionSink};
use tokio::sync::Notify;

/// What one outbox holds before its subscription is ended. A message larger
/// than this is still taken when nothing else waits. The same message in
/// several outboxes is one allocation.
const OUTBOX_BYTES: usize = 32 * 1024 * 1024;
/// What a message takes beyond its text.
const MESSAGE_OVERHEAD: usize = 64;

/// Why the server ended a subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ended {
    /// The store was closed.
    StoreClosed,
    /// The store's gate format rose above what the subscriber reads
    /// (docs/FORMAT_GATE_CONTRACT.md section 4): it is sent nothing from
    /// then on, only what waited already, and its next call on the store is refused with `-32012`.
    UpdateRequired { format: u32, reads: u32 },
    /// More waited for the subscriber than an outbox holds.
    FellBehind,
}

/// Why an outbox takes nothing more: the registry lets go of the subscriber.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Refused {
    /// The subscriber has gone, or its subscription was ended already.
    Gone,
    /// This message was more than the outbox holds, and ended it.
    FellBehind,
}

/// The registry's half of a subscription.
pub(super) struct Outbox(Arc<Shared>);

/// The half the subscription's method waits on. Dropping it (the method was
/// over, or its connection went) tells the registry the subscriber has gone.
pub(super) struct Receiving(Arc<Shared>);

struct Shared {
    held: Mutex<Held>,
    changed: Notify,
}

struct Held {
    waiting: VecDeque<SubscriptionMessage>,
    bytes: usize,
    limit: usize,
    ended: Option<Ended>,
    gone: bool,
}

/// What the method does next.
enum Next {
    Send(SubscriptionMessage),
    End(Ended),
}

pub(super) fn outbox() -> (Outbox, Receiving) {
    with_limit(OUTBOX_BYTES)
}

fn with_limit(limit: usize) -> (Outbox, Receiving) {
    let held = Held { waiting: VecDeque::new(), bytes: 0, limit, ended: None, gone: false };
    let shared = Arc::new(Shared { held: Mutex::new(held), changed: Notify::new() });
    (Outbox(Arc::clone(&shared)), Receiving(shared))
}

fn size_of(msg: &SubscriptionMessage) -> usize {
    MESSAGE_OVERHEAD + msg.as_raw().get().len()
}

impl Outbox {
    /// Whether the subscriber has gone.
    pub(super) fn is_gone(&self) -> bool {
        self.0.held.lock().unwrap().gone
    }

    /// Put `msg` after what waits already. Never waits.
    pub(super) fn push(&self, msg: &SubscriptionMessage) -> Result<(), Refused> {
        let mut held = self.0.held.lock().unwrap();
        if held.gone || held.ended.is_some() {
            return Err(Refused::Gone);
        }
        let size = size_of(msg);
        let taken = if !held.waiting.is_empty() && held.bytes + size > held.limit {
            // Let go at once: the method may not run before the subscriber
            // reads again, if it ever does.
            held.waiting.clear();
            held.bytes = 0;
            held.ended = Some(Ended::FellBehind);
            Err(Refused::FellBehind)
        } else {
            held.bytes += size;
            held.waiting.push_back(msg.clone());
            Ok(())
        };
        drop(held);
        self.0.changed.notify_one();
        taken
    }

    /// End the subscription for `why`, after what waits already: its method
    /// says so to the subscriber.
    pub(super) fn end(&self, why: Ended) {
        self.0.held.lock().unwrap().ended.get_or_insert(why);
        self.0.changed.notify_one();
    }
}

impl Receiving {
    async fn next(&self) -> Next {
        loop {
            {
                let mut held = self.0.held.lock().unwrap();
                if let Some(msg) = held.waiting.pop_front() {
                    held.bytes -= size_of(&msg);
                    return Next::Send(msg);
                }
                if let Some(why) = held.ended {
                    return Next::End(why);
                }
            }
            self.0.changed.notified().await;
        }
    }

    /// Send the subscriber what it is to be told, until it goes
    /// (unsubscribed, or its connection closed: nothing more to say) or the
    /// subscription to `store_id` is ended. An ended one ends with an error,
    /// the transport's one way to tell a subscriber its stream has ended (a
    /// last notification carrying it, over jsonrpsee and the worker's session
    /// alike), so no subscription spans two opens of a store, and none sees
    /// two epochs of its structure index (docs/STRUCTURE_INDEX_CONTRACT.md
    /// sections 6.1 and 7).
    pub(super) async fn until_ended(self, sink: SubscriptionSink, store_id: StoreId) -> SubscriptionResult {
        loop {
            let next = tokio::select! {
                next = self.next() => next,
                () = sink.closed() => return Ok(()),
            };
            match next {
                Next::Send(msg) => {
                    if sink.send(msg).await.is_err() {
                        return Ok(());
                    }
                }
                Next::End(Ended::StoreClosed) => return Err(format!("store {store_id} was closed").into()),
                // The refusal's sentence (docs/FORMAT_GATE_CONTRACT.md section 4).
                Next::End(Ended::UpdateRequired { format, reads }) => {
                    return Err(format!("{} (store {store_id} holds format {format}; this connection reads {reads})", pimble_rpc::UPDATE_REQUIRED_MESSAGE).into())
                }
                Next::End(Ended::FellBehind) => {
                    return Err(format!("this subscription to store {store_id} fell behind what changed there; subscribe again and ask for what changed").into())
                }
            }
        }
    }
}

impl Drop for Receiving {
    fn drop(&mut self) {
        let mut held = self.0.held.lock().unwrap();
        held.gone = true;
        held.waiting = VecDeque::new();
        held.bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(n: usize) -> SubscriptionMessage {
        SubscriptionMessage::from_json(&n).unwrap()
    }

    async fn sent(receiving: &Receiving) -> Option<String> {
        match receiving.next().await {
            Next::Send(msg) => Some(msg.as_raw().get().to_string()),
            Next::End(_) => None,
        }
    }

    #[tokio::test]
    async fn what_waits_is_sent_in_order_and_before_the_end() {
        let (outbox, receiving) = outbox();
        for n in 1..=3 {
            outbox.push(&message(n)).unwrap();
        }
        outbox.end(Ended::StoreClosed);
        assert_eq!(outbox.push(&message(4)), Err(Refused::Gone), "nothing after the end");
        for n in 1..=3 {
            assert_eq!(sent(&receiving).await, Some(n.to_string()));
        }
        assert!(matches!(receiving.next().await, Next::End(Ended::StoreClosed)));
    }

    #[tokio::test]
    async fn one_message_too_many_lets_go_of_everything_and_ends_it() {
        let (outbox, receiving) = with_limit(2 * size_of(&message(1)));
        outbox.push(&message(1)).unwrap();
        outbox.push(&message(2)).unwrap();
        assert_eq!(outbox.push(&message(3)), Err(Refused::FellBehind));
        assert_eq!(outbox.0.held.lock().unwrap().bytes, 0);
        assert!(matches!(receiving.next().await, Next::End(Ended::FellBehind)));
    }

    #[tokio::test]
    async fn a_message_over_the_limit_is_taken_alone() {
        let (outbox, receiving) = with_limit(1);
        outbox.push(&message(1)).unwrap();
        assert_eq!(sent(&receiving).await, Some("1".into()));
        outbox.push(&message(2)).unwrap();
        assert_eq!(sent(&receiving).await, Some("2".into()));
    }

    #[test]
    fn a_subscriber_that_went_is_told_nothing() {
        let (outbox, receiving) = outbox();
        outbox.push(&message(1)).unwrap();
        drop(receiving);
        assert!(outbox.is_gone());
        assert_eq!(outbox.push(&message(2)), Err(Refused::Gone));
    }
}
