//! What changes here, heard while the link is busy.
//!
//! A link hears every local change on the server's in-process broadcast, which
//! keeps the last 1024: a receiver further behind than that is told only that
//! it missed some, and a link that missed some has to offer every document
//! again. Its own applies are on the broadcast too, so a reconcile that pulled
//! more than 1024 documents (a second device reading a large store for the
//! first time) did that to itself. [`LocalChanges::during`] reads the
//! broadcast while the link does something long.
//!
//! What it hears is kept as documents, not as the changes: each is sent once,
//! whole as far as the remote lacks it, however often it changed meanwhile
//! (`send_changed`), so what is kept is bounded by the store.

use super::*;

use std::collections::VecDeque;
use std::future::Future;

pub(super) struct LocalChanges {
    rx: broadcast::Receiver<LocalChange>,
    closed: bool,
    /// The documents that changed here during something long and are still to
    /// be sent, in the order they first changed.
    to_send: VecDeque<VaultDocId>,
    /// The same, to look one up.
    queued: HashSet<VaultDocId>,
    /// Every document that changed meanwhile, this link's own applies
    /// included: their reports are due.
    changed: HashSet<NodeId>,
    /// The last change to a document among them, for the shares' upkeep.
    last: Option<LocalChange>,
    /// Changes the broadcast let go of before they were read.
    missed: u64,
}

impl LocalChanges {
    pub(super) fn new(rx: broadcast::Receiver<LocalChange>) -> Self {
        Self { rx, closed: false, to_send: VecDeque::new(), queued: HashSet::new(), changed: HashSet::new(), last: None, missed: 0 }
    }

    /// The next change, as the broadcast gives it.
    pub(super) async fn recv(&mut self) -> Result<LocalChange, broadcast::error::RecvError> {
        self.rx.recv().await
    }

    pub(super) fn try_recv(&mut self) -> Result<LocalChange, broadcast::error::TryRecvError> {
        self.rx.try_recv()
    }

    /// Do `work`, keeping up with what changes here meanwhile.
    pub(super) async fn during<T>(&mut self, store_id: StoreId, link_id: &str, work: impl Future<Output = T>) -> T {
        let mut work = std::pin::pin!(work);
        loop {
            tokio::select! {
                // The changes first: work that is always ready would
                // otherwise leave them unread.
                biased;
                change = self.rx.recv(), if !self.closed => match change {
                    Ok(change) => self.keep(store_id, link_id, change),
                    Err(broadcast::error::RecvError::Lagged(missed)) => self.missed += missed,
                    Err(broadcast::error::RecvError::Closed) => self.closed = true,
                },
                done = &mut work => return done,
            }
        }
    }

    fn keep(&mut self, store_id: StoreId, link_id: &str, change: LocalChange) {
        let LocalChange::Store(notification) = &change else { return };
        if notification.store_id != store_id {
            return;
        }
        let Some(node_id) = document_of(&notification.change_kind) else { return };
        self.changed.insert(node_id);
        if let Some(doc_id) = changed_doc(store_id, link_id, &change) {
            if self.queued.insert(doc_id.clone()) {
                self.to_send.push_back(doc_id);
            }
        }
        self.last = Some(change);
    }

    /// How many documents are to be sent now.
    pub(super) fn waiting(&self) -> usize {
        self.to_send.len()
    }

    /// Whether anything heard meanwhile is still to be sent, told or owned up
    /// to.
    pub(super) fn has_more(&self) -> bool {
        self.missed > 0 || self.last.is_some() || !self.to_send.is_empty()
    }

    pub(super) fn next_to_send(&mut self) -> Option<VaultDocId> {
        let doc_id = self.to_send.pop_front()?;
        self.queued.remove(&doc_id);
        Some(doc_id)
    }

    /// Every document is about to be reported as it is: what changed so far
    /// needs no report of its own.
    pub(super) fn reporting_all(&mut self) {
        self.changed.clear();
    }

    /// Tell the shares' upkeep and the reports what changed meanwhile, as the
    /// live loop does for a change it reads itself.
    pub(super) fn hand_over(&mut self, store_id: StoreId, upkeep: &mut Upkeep, progress: &mut Progress) {
        if let Some(last) = self.last.take() {
            upkeep.note(store_id, &last);
        }
        for node_id in self.changed.drain() {
            progress.report_is_due(node_id);
        }
    }

    /// How many changes were missed, once.
    pub(super) fn take_missed(&mut self) -> u64 {
        std::mem::take(&mut self.missed)
    }

    /// The connection is gone: what was to be sent is for the next one's
    /// reconcile. Written down at once: the wait for that connection can be
    /// long, and a new document of a share's member whose mark was lost with
    /// the process is never offered again.
    pub(super) async fn leave_to_reconcile(&mut self, progress: &mut Progress) {
        while let Some(doc_id) = self.next_to_send() {
            progress.mark_dirty(&doc_id);
        }
        if self.take_missed() > 0 {
            progress.mark_all_dirty();
        }
        self.changed.clear();
        self.last = None;
        progress.save_if_unsaved().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(store_id: StoreId, node_id: NodeId, from: &str) -> LocalChange {
        LocalChange::Store(StoreChangedNotification {
            store_id,
            change_kind: StoreChangeKind::ContentUpdated { node_id },
            source_client_id: Some(from.to_string()),
            update: None,
            entry: None,
            at: None,
            format: None,
        })
    }

    /// Work that makes far more changes than the broadcast keeps, as a first
    /// pull does, misses none of them.
    #[tokio::test]
    async fn nothing_is_missed_during_work_that_makes_many_changes() {
        let (tx, rx) = broadcast::channel(1024);
        let mut local = LocalChanges::new(rx);
        let store_id = StoreId::new();
        let (first, second) = (NodeId::new(), NodeId::new());
        let done = local
            .during(store_id, "me", async {
                for n in 0..5000 {
                    let (node, from) = match n {
                        100 | 4000 => (first, "a person"),
                        2000 => (second, "a person"),
                        _ => (NodeId::new(), "me"),
                    };
                    tx.send(change(store_id, node, from)).unwrap();
                    tx.send(change(StoreId::new(), NodeId::new(), "a person")).unwrap();
                    tokio::task::yield_now().await;
                }
                "done"
            })
            .await;
        assert_eq!(done, "done");
        assert_eq!(local.missed, 0);
        // The last change of all may still be on the broadcast.
        assert!(local.changed.len() >= 4998, "every document changed here is to be reported: {}", local.changed.len());
        assert_eq!(local.waiting(), 2, "only what others changed is to be sent, each once");
        assert_eq!(local.next_to_send(), Some(VaultDocId::Node(first)));
        assert_eq!(local.next_to_send(), Some(VaultDocId::Node(second)));
    }

    /// The connection ended before what changed meanwhile was sent: it is
    /// marked on the disk before the wait for the next one begins, so a
    /// process that ends during that wait still offers it afterwards.
    #[tokio::test]
    async fn what_was_not_sent_is_marked_on_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(tokio::sync::RwLock::new(pimble_store::StoreManager::with_state_root(dir.path().join("state"))));
        let handler = RpcHandler::in_dir(Arc::clone(&manager), dir.path());
        let store_id = manager.write().await.create_local_store(dir.path().join("a.pimble"), "Notes").await.unwrap();

        let (tx, rx) = broadcast::channel(16);
        let mut local = LocalChanges::new(rx);
        let made = NodeId::new();
        local
            .during(store_id, "me", async {
                tx.send(change(store_id, made, "a person")).unwrap();
                tokio::task::yield_now().await;
            })
            .await;
        let mut progress = Progress::load(&handler, store_id).await;
        assert!(!progress.is_dirty(&VaultDocId::Node(made)));
        local.leave_to_reconcile(&mut progress).await;
        drop(progress);

        let again = Progress::load(&handler, store_id).await;
        assert!(again.is_dirty(&VaultDocId::Node(made)), "the mark outlives the process");
        assert!(!again.is_dirty(&VaultDocId::Node(NodeId::new())), "and only what changed is marked");
    }
}
