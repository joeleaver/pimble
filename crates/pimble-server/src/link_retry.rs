//! How a link that lost its connection spaces its attempts to make another:
//! the vault link (`crate::vault_link`) and the plain link
//! (`crate::sync_link`), and the relay tunnel with the same constants.
//!
//! An ordinary failure (no network, the remote restarting, a refused
//! connection) doubles the wait from [`INITIAL_BACKOFF`] up to
//! [`MAX_BACKOFF`]. A link that connects with the signed-in account's token
//! cannot connect at all while Pimble Cloud's accounts service fails to mint
//! one ([`crate::grant::CloudUnavailable`]): nothing on this device can
//! change that, every desktop signed in is asking the same service, and the
//! service may be struggling already. Then the wait keeps doubling up to
//! [`MAX_BACKOFF_WHILE_CLOUD_FAILS`], and the failure is said once, not at
//! every attempt (2026-12-09: the accounts service answered 500 for an hour
//! and two relayed stores' links asked every 30 seconds, 240 warnings).
//! What only a sign-in can change is not retried at all: the links wait for
//! one (`crate::grant::waits_for_sign_in`).

use std::time::Duration;

pub(crate) const INITIAL_BACKOFF: Duration = Duration::from_secs(1);
pub(crate) const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// The longest wait between attempts while Pimble Cloud cannot mint a
/// token. A link is back at most this long after the service is.
pub(crate) const MAX_BACKOFF_WHILE_CLOUD_FAILS: Duration = Duration::from_secs(5 * 60);

/// The waits a link's attempts are spaced by (see the module docs).
/// `ServerConfig::link_retry` replaces the default; tests shorten it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkRetry {
    /// The wait after the first failure.
    pub first: Duration,
    /// The longest wait after an ordinary failure.
    pub most: Duration,
    /// The longest wait while Pimble Cloud cannot mint a token.
    pub most_while_cloud_fails: Duration,
}

impl Default for LinkRetry {
    fn default() -> Self {
        LinkRetry { first: INITIAL_BACKOFF, most: MAX_BACKOFF, most_while_cloud_fails: MAX_BACKOFF_WHILE_CLOUD_FAILS }
    }
}

/// What a link should do after a failed attempt.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Next {
    /// How long to wait before the next attempt.
    pub wait: Duration,
    /// Whether the failure is news, worth a warning: every failure is but
    /// Pimble Cloud failing again while it already was.
    pub news: bool,
}

/// One link's place in its waits.
#[derive(Debug)]
pub(crate) struct Backoff {
    retry: LinkRetry,
    next: Duration,
    /// The last attempt failed because Pimble Cloud could not mint a token.
    cloud_failing: bool,
}

impl Backoff {
    pub(crate) fn new(retry: LinkRetry) -> Self {
        Backoff { retry, next: retry.first, cloud_failing: false }
    }

    /// The link connected and synced: the next failure waits the shortest
    /// time again. Answers whether Pimble Cloud had been failing until now,
    /// so the link can say it answers again.
    pub(crate) fn connected(&mut self) -> bool {
        self.next = self.retry.first;
        std::mem::take(&mut self.cloud_failing)
    }

    /// An attempt failed with `e`.
    pub(crate) fn failed(&mut self, e: &anyhow::Error) -> Next {
        self.failed_because(e.is::<crate::grant::CloudUnavailable>())
    }

    fn failed_because(&mut self, cloud: bool) -> Next {
        let news = !(cloud && self.cloud_failing);
        if self.cloud_failing && !cloud {
            // Pimble Cloud answered; whatever failed now is a new story,
            // told from the shortest wait.
            self.next = self.retry.first;
        }
        self.cloud_failing = cloud;
        let wait = self.next;
        let most = if cloud { self.retry.most_while_cloud_fails } else { self.retry.most };
        self.next = (self.next * 2).min(most);
        Next { wait, news }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(waits: &[u64]) -> Vec<Duration> {
        waits.iter().map(|s| Duration::from_secs(*s)).collect()
    }

    #[test]
    fn ordinary_failures_double_up_to_half_a_minute() {
        let mut backoff = Backoff::new(LinkRetry::default());
        let waits: Vec<_> = (0..8).map(|_| backoff.failed_because(false)).collect();
        assert_eq!(waits.iter().map(|n| n.wait).collect::<Vec<_>>(), secs(&[1, 2, 4, 8, 16, 30, 30, 30]));
        assert!(waits.iter().all(|n| n.news), "every ordinary failure is said");
    }

    /// The loop of 2026-12-09: an accounts service answering 500 was asked
    /// every 30 seconds by each link, and each time was a warning.
    #[test]
    fn while_pimble_cloud_fails_the_waits_grow_to_minutes_and_it_is_said_once() {
        let mut backoff = Backoff::new(LinkRetry::default());
        let waits: Vec<_> = (0..12).map(|_| backoff.failed_because(true)).collect();
        assert_eq!(waits.iter().map(|n| n.wait).collect::<Vec<_>>(), secs(&[1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300, 300]));
        assert_eq!(waits.iter().filter(|n| n.news).count(), 1, "said at the first failure only");

        // Pimble Cloud answers again, and the connection then fails for
        // another reason: said, and from the shortest wait.
        assert_eq!(backoff.failed_because(false), Next { wait: Duration::from_secs(1), news: true });
        assert_eq!(backoff.failed_because(true), Next { wait: Duration::from_secs(2), news: true }, "a new outage is said again");
    }

    #[test]
    fn a_connection_starts_the_waits_over_and_says_whether_pimble_cloud_was_failing() {
        let mut backoff = Backoff::new(LinkRetry::default());
        for _ in 0..6 {
            backoff.failed_because(true);
        }
        assert!(backoff.connected(), "it was failing until this connection");
        assert!(!backoff.connected());
        assert_eq!(backoff.failed_because(true), Next { wait: Duration::from_secs(1), news: true });
    }
}
