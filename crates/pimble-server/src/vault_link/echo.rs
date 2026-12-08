//! Echo tracking (decision: docs/CRYPTO_CONTRACT.md "remembering its own
//! appended seqs to drop echoes") ─────────────────────────────────────────

use super::*;

/// Remembers `(doc_id, seq)` pairs this link itself just appended, so the
/// `VaultAppended` notification the hosted server echoes back through this
/// same link's own subscription is recognized and dropped rather than
/// re-applied.
pub(super) struct EchoTracker {
    pub(super) seqs: Mutex<HashMap<String, HashSet<u64>>>,
}

impl EchoTracker {
    pub(super) fn new() -> Self {
        Self { seqs: Mutex::new(HashMap::new()) }
    }

    pub(super) fn remember(&self, doc_id: &VaultDocId, seq: u64) {
        self.seqs.lock().unwrap().entry(doc_id.as_str()).or_default().insert(seq);
    }

    /// Removes and reports whether `(doc_id, seq)` was remembered.
    pub(super) fn take_if_present(&self, doc_id: &VaultDocId, seq: u64) -> bool {
        let mut seqs = self.seqs.lock().unwrap();
        match seqs.get_mut(&doc_id.as_str()) {
            Some(set) => set.remove(&seq),
            None => false,
        }
    }
}
