//! Faults a test injects into this server's vault links
//! (docs/CONVERGENCE_CONTRACT.md, "Proving it"): the randomized fault test
//! drives three devices over a real hosted server and real links, and breaks
//! them between steps the ways real devices break. Nothing here is set
//! outside a test: `ServerConfig::link_faults` is `None`, and every hook is
//! then a branch not taken.
//!
//! Each fault is a counter or a switch the test sets and the link consumes:
//!
//! - [`LinkFaults::set_offline`]: this device's network is gone. A connected
//!   link drops its connection within a tick, and connects fail until it is
//!   back. Per device, unlike cutting the relay all devices share.
//! - [`LinkFaults::lose_answers`]: the next appends are stored by the remote
//!   and their answers lost on the way back: the link sees its connection
//!   fail after the remote took the append and before it recorded anything.
//! - [`LinkFaults::hold_appends`]: appends wait, the connection up, as behind
//!   a slow network: a process that ends meanwhile ends with changes heard
//!   and not sent.
//! - [`LinkFaults::drop_notifications`]: the next notifications from the
//!   remote are lost (an append's or a report's).
//! - [`LinkFaults::set_snapshot_every`]: a snapshot is due every few appends
//!   rather than every 200, so snapshots land while another device reads.
//! - [`LinkFaults::set_page_bytes`]: the link reads logs in pages this small,
//!   so a read spans many pages and a snapshot can land between two.
//! - [`LinkFaults::set_inbox_bytes`]: the link's inbox holds this little of
//!   what the remote says before it lets go and asks again
//!   (`crate::vault_link`, `Inbox`).
//! - [`LinkFaults::set_recheck_every`]: the link asks for what lost
//!   notifications said this often rather than every 2 s, so a test can tell
//!   what brought a document.
//! - [`LinkFaults::set_report_debounce`]: reports go this soon after a change
//!   rather than 5 s, so a test settles in seconds.
//! - [`LinkFaults::set_deaf_to_reports`]: the link answers no other device's
//!   report (it still hears and sends its own), so what another device lacks
//!   reaches it only through the log. The crash test turns it on for every
//!   other device while a device that crashed catches up: what it read before
//!   the crash must come back from the log alone
//!   (docs/ONE_CODEBASE_CONTRACT.md wave 0).
//!
//! And one thing a test reads rather than sets: [`LinkFaults::diffs_encoded`],
//! how many diffs the link encoded of each document, so a test can say a
//! reconnect between replicas in step encodes none
//! (docs/STRUCTURE_INDEX_CONTRACT.md wave 0).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use pimble_core::NodeId;

#[derive(Debug, Default)]
pub struct LinkFaults {
    offline: AtomicBool,
    lose_answers: AtomicU32,
    appends_held: AtomicBool,
    drop_notifications: AtomicU32,
    snapshot_every: AtomicU64,
    page_bytes: AtomicU64,
    inbox_bytes: AtomicU64,
    /// Times a link asked again because its inbox had let go.
    asked_again: AtomicU32,
    recheck_ms: AtomicU64,
    report_debounce_ms: AtomicU64,
    deaf_to_reports: AtomicBool,
    /// How many of each fault actually happened, for a test to say what it
    /// exercised.
    lost: AtomicU32,
    dropped: AtomicU32,
    /// Diffs the link encoded of each document from what the remote holds.
    diffs: Mutex<HashMap<NodeId, u32>>,
}

impl LinkFaults {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_offline(&self, offline: bool) {
        self.offline.store(offline, Ordering::SeqCst);
    }

    pub fn is_offline(&self) -> bool {
        self.offline.load(Ordering::SeqCst)
    }

    /// The next `n` appends' answers are lost.
    pub fn lose_answers(&self, n: u32) {
        self.lose_answers.fetch_add(n, Ordering::SeqCst);
    }

    /// Nothing is appended while `held`; the connection stays up.
    pub fn hold_appends(&self, held: bool) {
        self.appends_held.store(held, Ordering::SeqCst);
    }

    pub(crate) fn appends_held(&self) -> bool {
        self.appends_held.load(Ordering::SeqCst)
    }

    /// The next `n` notifications from the remote are lost.
    pub fn drop_notifications(&self, n: u32) {
        self.drop_notifications.fetch_add(n, Ordering::SeqCst);
    }

    /// A snapshot is due every `n` appends (0: the usual 200).
    pub fn set_snapshot_every(&self, n: u64) {
        self.snapshot_every.store(n, Ordering::SeqCst);
    }

    /// Logs are read in pages of at most `bytes` (0: the usual).
    pub fn set_page_bytes(&self, bytes: u64) {
        self.page_bytes.store(bytes, Ordering::SeqCst);
    }

    /// The inbox holds at most `bytes` of notifications (0: the usual).
    pub fn set_inbox_bytes(&self, bytes: u64) {
        self.inbox_bytes.store(bytes, Ordering::SeqCst);
    }

    /// How many times the link's inbox let go and the link asked the remote
    /// for what it had held.
    pub fn asked_again(&self) -> u32 {
        self.asked_again.load(Ordering::SeqCst)
    }

    pub(crate) fn note_asked_again(&self) {
        self.asked_again.fetch_add(1, Ordering::SeqCst);
    }

    /// The periodic recheck runs this often (zero: the 2 s of a link under
    /// faults).
    pub fn set_recheck_every(&self, every: Duration) {
        self.recheck_ms.store(every.as_millis() as u64, Ordering::SeqCst);
    }

    /// Reports go `after` a change (zero: the usual 5 s).
    pub fn set_report_debounce(&self, after: Duration) {
        self.report_debounce_ms.store(after.as_millis() as u64, Ordering::SeqCst);
    }

    /// Answer no other device's report while `deaf` (see the module doc).
    pub fn set_deaf_to_reports(&self, deaf: bool) {
        self.deaf_to_reports.store(deaf, Ordering::SeqCst);
    }

    pub(crate) fn deaf_to_reports(&self) -> bool {
        self.deaf_to_reports.load(Ordering::SeqCst)
    }

    /// How many answers were lost and notifications dropped so far.
    pub fn happened(&self) -> (u32, u32) {
        (self.lost.load(Ordering::SeqCst), self.dropped.load(Ordering::SeqCst))
    }

    /// How many diffs the link has encoded of each document so far (a
    /// document it never diffed is absent).
    pub fn diffs_encoded(&self) -> HashMap<NodeId, u32> {
        self.diffs.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    pub(crate) fn note_diff_encoded(&self, node_id: NodeId) {
        *self.diffs.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).entry(node_id).or_insert(0) += 1;
    }

    pub(crate) fn take_lost_answer(&self) -> bool {
        let took = take_one(&self.lose_answers);
        if took {
            self.lost.fetch_add(1, Ordering::SeqCst);
        }
        took
    }

    pub(crate) fn take_dropped_notification(&self) -> bool {
        let took = take_one(&self.drop_notifications);
        if took {
            self.dropped.fetch_add(1, Ordering::SeqCst);
        }
        took
    }

    pub(crate) fn snapshot_every(&self) -> Option<u64> {
        Some(self.snapshot_every.load(Ordering::SeqCst)).filter(|n| *n > 0)
    }

    pub(crate) fn page_bytes(&self) -> Option<u64> {
        Some(self.page_bytes.load(Ordering::SeqCst)).filter(|n| *n > 0)
    }

    pub(crate) fn inbox_bytes(&self) -> Option<usize> {
        Some(self.inbox_bytes.load(Ordering::SeqCst)).filter(|n| *n > 0).map(|n| n as usize)
    }

    pub(crate) fn recheck_every(&self) -> Option<Duration> {
        Some(self.recheck_ms.load(Ordering::SeqCst)).filter(|n| *n > 0).map(Duration::from_millis)
    }

    pub(crate) fn report_debounce(&self) -> Option<Duration> {
        Some(self.report_debounce_ms.load(Ordering::SeqCst)).filter(|n| *n > 0).map(Duration::from_millis)
    }
}

fn take_one(counter: &AtomicU32) -> bool {
    counter.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok()
}
