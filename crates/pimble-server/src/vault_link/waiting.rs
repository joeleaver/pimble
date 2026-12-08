//! What waits (docs/SYNC_LIMITS_CONTRACT.md, "Saying what waits")

use super::*;

/// Which way a document is held back: what this device has not sent, or what
/// it has not been able to read. Cleared separately: a send that goes through
/// says nothing about a blob that would not open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum Side {
    Send,
    Read,
}

/// The documents a link is holding back, each with a sentence that says why;
/// shared between the link's task and its handle. Nothing is held back
/// silently: every per-document hold the link makes is recorded here, and
/// cleared when the document goes.
#[derive(Clone, Default)]
pub(crate) struct Waiting(Arc<Mutex<WaitingInner>>);

#[derive(Default)]
pub(super) struct WaitingInner {
    pub(super) docs: std::collections::BTreeMap<(String, Side), String>,
    /// The documents out of step on this device (docs/CONVERGENCE_CONTRACT.md
    /// section 4), kept here beside what waits because both are said the
    /// same way: in `getStoreSync`, and announced as the link's state again
    /// when they change.
    pub(super) out_of_step: std::collections::BTreeMap<String, pimble_core::OutOfStep>,
    pub(super) changed: bool,
}

impl Waiting {
    pub(super) fn hold(&self, doc_id: &VaultDocId, side: Side, reason: impl Into<String>) {
        if !matches!(doc_id, VaultDocId::Node(_)) {
            return;
        }
        let reason = reason.into();
        let mut inner = self.0.lock().unwrap();
        if inner.docs.get(&(doc_id.as_str(), side)) != Some(&reason) {
            inner.docs.insert((doc_id.as_str(), side), reason);
            inner.changed = true;
        }
    }

    pub(super) fn clear(&self, doc_id: &VaultDocId, side: Side) {
        let mut inner = self.0.lock().unwrap();
        if inner.docs.remove(&(doc_id.as_str(), side)).is_some() {
            inner.changed = true;
        }
    }

    /// One entry per document, the reason it cannot be sent first.
    pub(super) fn list(&self) -> Vec<WaitingDoc> {
        let inner = self.0.lock().unwrap();
        let mut out: Vec<WaitingDoc> = Vec::new();
        for ((doc, _), reason) in &inner.docs {
            let Ok(node_id) = NodeId::parse(doc) else { continue };
            if !out.iter().any(|w| w.node_id == node_id) {
                out.push(WaitingDoc { node_id, reason: reason.clone() });
            }
        }
        out
    }

    pub(super) fn take_changed(&self) -> bool {
        std::mem::take(&mut self.0.lock().unwrap().changed)
    }

    /// The documents out of step now, all of them: a list that differs from
    /// the one held is announced.
    pub(super) fn set_out_of_step_all(&self, entries: std::collections::BTreeMap<String, pimble_core::OutOfStep>) {
        let mut inner = self.0.lock().unwrap();
        if inner.out_of_step != entries {
            inner.out_of_step = entries;
            inner.changed = true;
        }
    }

    /// The list, each "could not send" with its step: `step` when the link
    /// knows one for the whole store (signed out, offline), else what the
    /// document's own send is held back by.
    pub(super) fn out_of_step_list(&self, step: Option<&str>) -> Vec<pimble_core::OutOfStep> {
        let inner = self.0.lock().unwrap();
        inner
            .out_of_step
            .values()
            .cloned()
            .map(|mut entry| {
                if entry.kind == pimble_core::OutOfStepKind::Unsent {
                    let held = inner.docs.get(&(VaultDocId::Node(entry.node_id).as_str(), Side::Send)).map(String::as_str);
                    entry.reason = protocol::with_step(&entry.reason, step.or(held));
                }
                entry
            })
            .collect()
    }
}

/// When what waits has changed, say so as the link's state again: whoever
/// hears it asks `getStoreSync`, which carries the list.
pub(super) async fn flush_waiting(handler: &RpcHandler, link: &LinkState, progress: &Progress) {
    if progress.waiting.take_changed() {
        let state = link.state_tx.borrow().clone();
        debug!("Vault link for store {}: {} document(s) waiting", link.store_id, progress.waiting.list().len());
        handler.notify_sync_state_changed(link.store_id, state).await;
    }
}
