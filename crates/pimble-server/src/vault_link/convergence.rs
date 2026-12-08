//! What waits parked here, and what was set aside (section 5)

use super::*;

/// The `convergence` section of `sync-state.json` (`convergence.json` before
/// 2026-11-22) in the store's state directory
/// (`<data dir>/pimble/stores/<store id>/`, this computer's alone, never in the
/// store's folder nor in a document): when each parked update was first
/// seen waiting for what it waits for, which is what makes the 24 hours
/// survive a restart, and the record of what was set aside.
#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct ConvergenceFile {
    #[serde(default)]
    pub(super) parked: std::collections::BTreeMap<String, ParkedSince>,
    #[serde(default)]
    pub(super) set_aside: std::collections::BTreeMap<String, Vec<protocol::SetAsideRecord>>,
}

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct ParkedSince {
    /// What it waits for, base64 of the canonical vector.
    pub(super) missing: String,
    pub(super) since: DateTime<Utc>,
}

#[derive(Default)]
pub(super) struct Convergence {
    pub(super) file: ConvergenceFile,
    pub(super) unsaved: bool,
}

impl Convergence {
    /// From the record's `convergence` section (`convergence.json` before
    /// 2026-11-22), saved with the rest of the link's state
    /// ([`Progress::save_if_unsaved`]).
    pub(super) fn of(section: Option<&serde_json::Value>) -> Self {
        let file = match section {
            Some(value) => serde_json::from_value(value.clone()).unwrap_or_else(|e| {
                warn!("Vault link: unreadable {} section ({}); starting over", sync_state::CONVERGENCE, e);
                ConvergenceFile::default()
            }),
            None => ConvergenceFile::default(),
        };
        Self { file, unsaved: false }
    }

    /// `doc` waits for `missing` now: since when it has (now, if it waited
    /// for something else or nothing before).
    pub(super) fn waiting_since(&mut self, doc: &str, missing: &[u8], now: DateTime<Utc>) -> DateTime<Utc> {
        let encoded = STANDARD.encode(missing);
        match self.file.parked.get(doc) {
            Some(held) if held.missing == encoded => held.since,
            _ => {
                self.file.parked.insert(doc.to_string(), ParkedSince { missing: encoded, since: now });
                self.unsaved = true;
                now
            }
        }
    }

    /// `doc` waits for nothing now.
    pub(super) fn not_waiting(&mut self, doc: &str) {
        if self.file.parked.remove(doc).is_some() {
            self.unsaved = true;
        }
    }

    /// The 24 hours of `doc` start again (a device that reported holds what
    /// it waits for).
    pub(super) fn restart(&mut self, doc: &str, now: DateTime<Utc>) {
        if let Some(held) = self.file.parked.get_mut(doc) {
            held.since = now;
            self.unsaved = true;
        }
    }

    /// Whether an update of `doc` waiting for exactly `missing` was set
    /// aside here before.
    pub(super) fn set_aside_before(&self, doc: &str, missing: &[u8]) -> bool {
        self.file.set_aside.get(doc).is_some_and(|records| records.iter().any(|r| r.missing_bytes().as_deref() == Some(missing)))
    }

    pub(super) fn record_set_aside(&mut self, doc: &str, record: protocol::SetAsideRecord) {
        self.file.parked.remove(doc);
        let records = self.file.set_aside.entry(doc.to_string()).or_default();
        if !records.iter().any(|r| r.missing == record.missing) {
            records.push(record);
        }
        self.unsaved = true;
    }

    /// What this device set aside of `doc`, as its reports say it.
    pub(super) fn aside_of(&self, doc: &str) -> Vec<Vec<u8>> {
        self.file.set_aside.get(doc).map(|records| records.iter().filter_map(|r| r.missing_bytes()).collect()).unwrap_or_default()
    }

    /// The latest set-aside of `doc`, while its Properties still say it.
    pub(super) fn latest_set_aside(&self, doc: &str, now: DateTime<Utc>) -> Option<&protocol::SetAsideRecord> {
        self.file
            .set_aside
            .get(doc)
            .and_then(|records| records.iter().max_by_key(|r| r.at))
            .filter(|r| (now - r.at).num_days() < protocol::SET_ASIDE_SAID_FOR_DAYS)
    }

}

/// Who a report came from, and when the server stored it.
#[derive(Clone, Copy)]
pub(super) struct HeardFrom<'a> {
    pub(super) device: &'a str,
    pub(super) account: Option<&'a str>,
    pub(super) at: DateTime<Utc>,
}

/// Another device's report of a document, as heard.
pub(super) struct Heard {
    pub(super) report: protocol::Report,
    pub(super) account: Option<String>,
    pub(super) at: DateTime<Utc>,
}

/// A document that differs from what the other devices hold.
pub(super) struct Candidate {
    pub(super) since: DateTime<Utc>,
    pub(super) held: Duration,
    pub(super) reason: String,
    pub(super) kind: pimble_core::OutOfStepKind,
    pub(super) marked: bool,
}
