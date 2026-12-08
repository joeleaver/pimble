//! When a document's log is due a snapshot, and whose updates a client applies.

use crate::{VaultAppendResponse, VaultCursor};

// ── Snapshots ───────────────────────────────────────────────────────────────

/// Upload a snapshot of a document once its log has grown this many entries
/// past the last snapshot (docs/CRYPTO_CONTRACT.md): a reader then replays at
/// most about this many updates, whoever appended them.
pub const SNAPSHOT_EVERY: u64 = 200;

/// Whether this client's append numbered `appended` should be followed by a
/// snapshot stamped `appended`. `snapshot_seq` is the document's snapshot as
/// last known here (from `vaultListDocs`, a fetch, or this client's own
/// upload; 0 for none).
///
/// Due when the log has grown [`SNAPSHOT_EVERY`] entries past the last
/// snapshot, counting every client's appends: the log is shared, and so is
/// what a reader has to replay and what the remote's per-log limit counts.
///
/// And only when `cursor` has read *through* `appended`. A snapshot deletes
/// every log entry at or below its number, so it may only be stamped with a
/// number this client has applied everything up to
/// ([`VaultCursor::applied_through`]). Our own append being `appended` says
/// nothing about another client's `appended - 1`, which may still be on its
/// way here; until it lands the snapshot waits for a later append.
pub fn snapshot_due(appended: u64, snapshot_seq: u64, cursor: &VaultCursor) -> bool {
    snapshot_due_by(appended, snapshot_seq, cursor, None)
}

/// The least a log grows past its snapshot before its size alone makes a
/// snapshot due (docs/SYNC_LIMITS_CONTRACT.md, "Compaction by size").
pub const COMPACT_FLOOR: u64 = 1024 * 1024;

/// How large a document's log and its snapshot are on the remote, as its
/// `vaultAppend` answered (`log_bytes`, `snapshot_bytes`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LogSizes {
    pub log_bytes: u64,
    pub snapshot_bytes: u64,
}

impl LogSizes {
    /// What an append's answer says, when it says it: an older server does
    /// not, and the count rule applies alone.
    pub fn of(answer: &VaultAppendResponse) -> Option<Self> {
        Some(Self { log_bytes: answer.log_bytes?, snapshot_bytes: answer.snapshot_bytes.unwrap_or(0) })
    }

    /// The log has grown, since the last snapshot (a snapshot empties the log
    /// of what it covers), past twice that snapshot's size and past
    /// [`COMPACT_FLOOR`]: a few hundred large appends (paint batches) fill a
    /// log long before two hundred of them.
    pub fn compaction_due(&self) -> bool {
        self.log_bytes > (2 * self.snapshot_bytes).max(COMPACT_FLOOR)
    }
}

/// [`snapshot_due`] with the remote's sizes when it gave them: due by the
/// count rule or by size ([`LogSizes::compaction_due`]), and in either case
/// only when `cursor` has read through `appended` (the same `applied_through`
/// rule: a snapshot deletes every entry at or below its number).
pub fn snapshot_due_by(appended: u64, snapshot_seq: u64, cursor: &VaultCursor, sizes: Option<LogSizes>) -> bool {
    let by_count = appended.saturating_sub(snapshot_seq) >= SNAPSHOT_EVERY;
    let by_size = sizes.is_some_and(|sizes| sizes.compaction_due());
    (by_count || by_size) && cursor.applied_through() == appended
}

// ── Echoes ──────────────────────────────────────────────────────────────────

/// Whether an incoming `VaultAppended` should be applied by the client whose
/// id is `my_client_id` (the `client_id` it names on its own appends).
///
/// Authorship is the only thing that can decide this, and the notification
/// carries it: a blob this client sent comes back with its own id on it, and
/// everything else is somebody else's work. A sequence number cannot stand in
/// for authorship. Several clients append to one document and the server hands
/// out its numbers in arrival order, so one client's appends are interleaved
/// with another's, and "not newer than the last number I was given" throws away
/// exactly the updates that arrived while this client was typing.
///
/// When in doubt this applies. A yrs merge is idempotent, so a genuine echo
/// applied twice changes nothing, while a dropped update is gone for good.
pub fn should_apply(source_client_id: Option<&str>, my_client_id: &str) -> bool {
    match source_client_id {
        Some(source) => source != my_client_id,
        // Unattributed: an append made by something that did not name itself,
        // or by a server that does not stamp one. Applying is the safe
        // reading: a merge repeated is nothing, a merge missed is a lost
        // edit.
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snapshot_is_due_by_log_length_and_only_once_read_through() {
        let mut cursor = VaultCursor::starting_at(0);
        for seq in 1..SNAPSHOT_EVERY {
            cursor.mark(seq);
            assert!(!snapshot_due(seq, 0, &cursor));
        }
        // Our own append, with somebody else's just below it still on its way.
        cursor.mark(SNAPSHOT_EVERY + 1);
        assert!(!snapshot_due(SNAPSHOT_EVERY + 1, 0, &cursor));
        cursor.mark(SNAPSHOT_EVERY);
        assert!(snapshot_due(SNAPSHOT_EVERY + 1, 0, &cursor));
        // Counted from the last snapshot, whoever made it.
        assert!(!snapshot_due(SNAPSHOT_EVERY + 1, 2, &cursor));
    }

    #[test]
    fn a_client_skips_only_its_own_work() {
        assert!(!should_apply(Some("me"), "me"));
        assert!(should_apply(Some("someone-else"), "me"));
        assert!(should_apply(None, "me"));
    }

    #[test]
    fn a_snapshot_is_due_by_size_once_the_log_outgrows_twice_the_snapshot() {
        let mut cursor = VaultCursor::starting_at(0);
        cursor.mark(1);
        cursor.mark(2);
        let small = LogSizes { log_bytes: COMPACT_FLOOR, snapshot_bytes: 0 };
        assert!(!snapshot_due_by(2, 0, &cursor, Some(small)), "not past the floor");
        let big = LogSizes { log_bytes: COMPACT_FLOOR + 1, snapshot_bytes: 0 };
        assert!(snapshot_due_by(2, 0, &cursor, Some(big)), "past the floor, two appends");
        let under_twice = LogSizes { log_bytes: 6 * COMPACT_FLOOR, snapshot_bytes: 3 * COMPACT_FLOOR };
        assert!(!snapshot_due_by(2, 0, &cursor, Some(under_twice)));
        let over_twice = LogSizes { log_bytes: 6 * COMPACT_FLOOR + 1, snapshot_bytes: 3 * COMPACT_FLOOR };
        assert!(snapshot_due_by(2, 0, &cursor, Some(over_twice)));
        // The same `applied_through` rule as by count.
        cursor.mark(4);
        assert!(!snapshot_due_by(4, 0, &cursor, Some(big)), "3 is still on its way");
        // An older server gives no sizes: the count rule alone.
        assert!(!snapshot_due_by(2, 0, &cursor, None));
        assert_eq!(LogSizes::of(&VaultAppendResponse { seq: 1, first_seq: None, log_bytes: None, snapshot_bytes: None }), None);
    }
}
