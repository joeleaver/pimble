//! What the remote says, read as it says it.
//!
//! The client buffers 1024 notifications of a subscription and closes it when
//! the next one finds the buffer full. A link is away from its subscription
//! for as long as a reconcile takes (minutes, the first time a large store is
//! uploaded), and every append and report it makes comes back on it, so
//! until 2026-12-17 a store of more than about 500 documents ended its own
//! first connection. An [`Inbox`] is a task that does nothing but read the
//! subscription, from the moment it is made until the connection is given up,
//! whatever the link is busy with.
//!
//! This link's own appends and reports are dropped as they are read: their
//! answers already said all there was to know (`append_blob` moves the cursor,
//! `send_reports` records the report). What other devices say waits its turn,
//! in order, up to [`INBOX_BYTES`]. Past that the inbox lets go of what it
//! holds and says so ([`Arrival::Behind`]), and the link asks the remote what
//! it missed (`recheck`), which is bounded by the documents that changed and
//! not by how often they did.

use super::*;

use std::collections::VecDeque;

use jsonrpsee::core::client::{Subscription, SubscriptionCloseReason};

/// What an inbox holds before it lets go. One notification larger than this
/// is still taken when nothing else waits.
const INBOX_BYTES: usize = 8 * 1024 * 1024;
/// What a notification takes beyond the bytes it carries.
const NOTIFICATION_OVERHEAD: usize = 512;

/// What the remote said next.
#[derive(Debug)]
pub(super) enum Arrival {
    Notification(Box<StoreChangedNotification>),
    /// More came than the inbox holds, and it was let go of: the link has to
    /// ask for it. Said before anything that arrived after it.
    Behind,
    /// The subscription is over, for the reason given.
    Ended(String),
}

pub(super) struct Inbox {
    shared: Arc<Shared>,
    reader: Task,
}

struct Shared {
    held: Mutex<Held>,
    arrived: Notify,
}

struct Held {
    waiting: VecDeque<(StoreChangedNotification, usize)>,
    bytes: usize,
    limit: usize,
    behind: bool,
    ended: Option<String>,
}

impl Inbox {
    /// Read `subscription` from now on, dropping what `link_id` appended and
    /// `device` reported.
    pub(super) fn reading(handler: &RpcHandler, mut subscription: Subscription<StoreChangedNotification>, link_id: &str, device: &str) -> Self {
        let limit = handler.link_faults().and_then(|faults| faults.inbox_bytes()).unwrap_or(INBOX_BYTES);
        let shared = Arc::new(Shared { held: Mutex::new(Held::new(limit)), arrived: Notify::new() });
        let (link_id, device) = (link_id.to_string(), device.to_string());
        let into = Arc::clone(&shared);
        let reader = handler.runtime().spawn(async move {
            let ended = loop {
                match subscription.next().await {
                    Some(Ok(notification)) if is_own(&notification, &link_id, &device) => {}
                    Some(Ok(notification)) => {
                        into.held.lock().unwrap().push(notification);
                        into.arrived.notify_one();
                    }
                    Some(Err(e)) => break format!("remote notification decode error: {e}"),
                    None => {
                        break match subscription.close_reason() {
                            Some(SubscriptionCloseReason::Lagged) => "remote subscription closed: more notifications came than this device could read".to_string(),
                            _ => "remote subscription closed".to_string(),
                        }
                    }
                }
            };
            into.held.lock().unwrap().ended = Some(ended);
            into.arrived.notify_one();
        });
        Self { shared, reader }
    }

    /// What the remote said next; waits while it has said nothing. Nothing is
    /// lost when the wait is given up (`select!`).
    pub(super) async fn next(&self) -> Arrival {
        loop {
            if let Some(arrival) = self.shared.held.lock().unwrap().take() {
                return arrival;
            }
            self.shared.arrived.notified().await;
        }
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl Held {
    fn new(limit: usize) -> Self {
        Self { waiting: VecDeque::new(), bytes: 0, limit, behind: false, ended: None }
    }

    fn push(&mut self, notification: StoreChangedNotification) {
        let size = size_of(&notification);
        if !self.waiting.is_empty() && self.bytes + size > self.limit {
            self.waiting.clear();
            self.bytes = 0;
            self.behind = true;
            // The link asks for this one with the rest.
            return;
        }
        self.bytes += size;
        self.waiting.push_back((notification, size));
    }

    fn take(&mut self) -> Option<Arrival> {
        if std::mem::take(&mut self.behind) {
            return Some(Arrival::Behind);
        }
        if let Some((notification, size)) = self.waiting.pop_front() {
            self.bytes -= size;
            return Some(Arrival::Notification(Box::new(notification)));
        }
        self.ended.clone().map(Arrival::Ended)
    }
}

/// Whether a notification is this link's own append, or this device's own
/// report, come back.
fn is_own(notification: &StoreChangedNotification, link_id: &str, device: &str) -> bool {
    match &notification.change_kind {
        StoreChangeKind::VaultAppended { .. } => !protocol::should_apply(notification.source_client_id.as_deref(), link_id),
        StoreChangeKind::VaultReported { device: from, .. } => from == device,
        _ => false,
    }
}

fn size_of(notification: &StoreChangedNotification) -> usize {
    let blob = match &notification.change_kind {
        StoreChangeKind::VaultReported { blob, .. } => blob.len(),
        _ => 0,
    };
    NOTIFICATION_OVERHEAD + blob + notification.update.as_ref().map_or(0, String::len)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn appended(seq: u64, from: &str, bytes: usize) -> StoreChangedNotification {
        StoreChangedNotification {
            store_id: StoreId::new(),
            change_kind: StoreChangeKind::VaultAppended { doc_id: VaultDocId::Node(NodeId::new()), seq, part: None },
            source_client_id: Some(from.to_string()),
            update: Some("x".repeat(bytes)),
            entry: None,
            at: None,
            format: None,
        }
    }

    fn seq_of(arrival: Option<Arrival>) -> u64 {
        match arrival {
            Some(Arrival::Notification(notification)) => match notification.change_kind {
                StoreChangeKind::VaultAppended { seq, .. } => seq,
                other => panic!("not an append: {other:?}"),
            },
            other => panic!("not a notification: {other:?}"),
        }
    }

    #[test]
    fn what_arrived_is_taken_in_order_and_before_the_end() {
        let mut held = Held::new(usize::MAX);
        for seq in 1..=3 {
            held.push(appended(seq, "other", 10));
        }
        held.ended = Some("closed".into());
        for seq in 1..=3 {
            assert_eq!(seq_of(held.take()), seq);
        }
        assert!(matches!(held.take(), Some(Arrival::Ended(reason)) if reason == "closed"));
        assert_eq!(held.bytes, 0, "nothing held, nothing counted");
    }

    #[test]
    fn past_its_bytes_it_lets_go_and_says_so_first() {
        let mut held = Held::new(3 * (NOTIFICATION_OVERHEAD + 100));
        for seq in 1..=4 {
            held.push(appended(seq, "other", 100));
        }
        assert_eq!(held.bytes, 0, "what it held is let go");
        held.push(appended(5, "other", 100));
        assert!(matches!(held.take(), Some(Arrival::Behind)), "the link hears it is behind before anything later");
        assert_eq!(seq_of(held.take()), 5);
        assert!(held.take().is_none());
    }

    #[test]
    fn one_notification_over_the_limit_is_taken_alone() {
        let mut held = Held::new(100);
        held.push(appended(1, "other", 5000));
        assert_eq!(seq_of(held.take()), 1);
    }

    #[test]
    fn only_this_links_appends_and_this_devices_reports_are_its_own() {
        assert!(is_own(&appended(1, "me", 0), "me", "my device"));
        assert!(!is_own(&appended(1, "other", 0), "me", "my device"));
        let report = |device: &str| StoreChangedNotification {
            change_kind: StoreChangeKind::VaultReported { doc_id: VaultDocId::Node(NodeId::new()), device: device.into(), blob: String::new(), account: None },
            source_client_id: None,
            ..appended(1, "other", 0)
        };
        assert!(is_own(&report("my device"), "me", "my device"));
        assert!(!is_own(&report("another"), "me", "my device"));
    }
}
