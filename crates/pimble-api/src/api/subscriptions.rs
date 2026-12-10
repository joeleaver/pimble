//! How [`Pimble`] hears the stores it holds: the subscriptions it drains
//! before every read, the changes it keeps for a listener, and the
//! subscription made again (with a refresh of what was held) when one ends.
//!
//! A subscription's session begins at its acknowledgement
//! (docs/STRUCTURE_INDEX_FRESHNESS.md rule 1): every event of its stream is
//! tagged with that session, so a change of a stream that was replaced is
//! never taken, and an answer asked for before it is not either.

use super::*;
use crate::held::entries::{next_ask, Covered, Taken};
use pimble_rpc::MAX_GET_ENTRIES;

impl Pimble {
    // ── Changes ──────────────────────────────────────────────────────────

    /// Merge whatever the subscriptions have brought, without waiting.
    pub(crate) fn drain(&self) {
        let Some(mut subs) = self.subs.try_lock() else { return };
        for s in self.new_subs.lock().unwrap().drain(..) {
            subs.push(s);
        }
        while let Some(Some(event)) = subs.next().now_or_never() {
            self.process(event);
        }
    }

    /// Take one event into what is held, keeping the changes it makes for a
    /// listener. A store that has to be subscribed to again (rule 2) is, at
    /// its next read or by [`Pimble::next_change`].
    fn process(&self, event: Event) -> Option<StoreId> {
        match event {
            Event::Change(session, change) => {
                let store = change.store;
                let applied = self.held.lock().unwrap().apply(session, &change);
                if applied.taken {
                    let access_changed = matches!(change.kind, pimble_rpc::StoreChangeKind::AccessChanged);
                    self.keep(Change::Store(change));
                    if !applied.rejudged.is_empty() {
                        self.keep(Change::Rejudged { store, nodes: applied.rejudged });
                    }
                    if access_changed {
                        self.keep(Change::AccessChanged { store });
                    }
                }
                applied.resubscribe.then_some(store)
            }
            Event::Ended(store, session) => {
                self.held.lock().unwrap().lost(store, session);
                self.watched.lock().unwrap().contains(&store).then_some(store)
            }
        }
    }

    fn keep(&self, change: Change) {
        if self.listening.load(Ordering::Relaxed) {
            self.queue.lock().unwrap().push_back(change);
        }
    }

    /// Keep every change from now on for [`Pimble::next_change`], including
    /// the ones reads merge on their way (a client that never asks for
    /// changes keeps none).
    pub fn listen(&self) {
        self.listening.store(true, Ordering::Relaxed);
    }

    /// The next change to a held store, merged into what is held before it
    /// is answered (and listening from the first call, [`Pimble::listen`]).
    /// With nothing subscribed it waits for a subscription to be made. A
    /// subscription that ends is made again when its store is watched
    /// ([`Pimble::watch`]), and one that fell behind (another epoch) is made
    /// again at once; its store's held entries and documents are brought up
    /// to date before the next change is answered (`Change::Resynced`). One
    /// that cannot be made now (the connection is down, the store not open
    /// there yet) is made at the next [`Pimble::watch`] or
    /// [`Pimble::rewatch`].
    pub async fn next_change(&self) -> Option<Change> {
        self.listen();
        loop {
            if let Some(change) = self.queue.lock().unwrap().pop_front() {
                return Some(change);
            }
            let event = {
                let mut subs = self.subs.lock().await;
                let mut woken = self.woken.lock().await;
                loop {
                    for s in self.new_subs.lock().unwrap().drain(..) {
                        subs.push(s);
                    }
                    if subs.is_empty() {
                        woken.next().await?;
                        continue;
                    }
                    match futures::future::select(subs.next(), woken.next()).await {
                        futures::future::Either::Left((Some(event), _)) => break event,
                        // Every subscription ended at once; wait for the next.
                        futures::future::Either::Left((None, _)) => continue,
                        futures::future::Either::Right((Some(()), _)) => continue,
                        futures::future::Either::Right((None, _)) => return None,
                    }
                }
            };
            if let Some(store) = self.process(event) {
                let _ = self.ensure_live(store).await;
            }
        }
    }

    /// Hear `store`'s changes from now on, through [`Pimble::next_change`],
    /// and keep hearing them across a lost connection: a subscription that
    /// ends is made again. Answers why it could not be made now, if it
    /// could not (it is made again at the next [`Pimble::rewatch`]). A store
    /// whose backend holds its documents itself is not subscribed to here:
    /// its backend says what changed in it.
    pub async fn watch(&self, store: StoreId) -> Result<(), ApiError> {
        self.watched.lock().unwrap().insert(store);
        self.subscribe_now(store).await
    }

    /// Stop hearing `store` (it was closed): what is held of it goes too.
    pub fn forget(&self, store: StoreId) {
        self.watched.lock().unwrap().remove(&store);
        self.held.lock().unwrap().held.remove(&store);
        if let Some(stream) = self.streams.lock().unwrap().remove(&store) {
            stream.abort();
        }
    }

    /// Make again every watched store's subscription that is not live (a new
    /// connection: the old one's subscriptions went with it).
    pub async fn rewatch(&self) {
        let watched: Vec<StoreId> = self.watched.lock().unwrap().iter().copied().collect();
        for store in watched {
            if let Err(e) = self.subscribe_now(store).await {
                tracing::debug!("store {store} could not be heard again yet: {e}");
            }
        }
    }

    /// Whether `store`'s backend holds its documents itself, so nothing of
    /// it is held here ([`crate::StoreCapabilities::local_documents`]).
    pub(crate) fn passes_through(&self, store: StoreId) -> bool {
        self.backend.capabilities(store).local_documents
    }

    /// Subscribe to `store` if what is held there is not kept current (the
    /// first read of it, or its subscription ended), and bring what is held
    /// up to date. A store that cannot be subscribed to is read afresh
    /// every time instead.
    pub(crate) async fn ensure_live(&self, store: StoreId) -> Result<(), ApiError> {
        if let Err(e) = self.subscribe_now(store).await {
            tracing::debug!("store {store} could not be subscribed to; reading it afresh: {e}");
        }
        Ok(())
    }

    /// [`Pimble::ensure_live`], answering why a subscription could not be
    /// made.
    async fn subscribe_now(&self, store: StoreId) -> Result<(), ApiError> {
        if self.passes_through(store) {
            return Ok(());
        }
        self.drain();
        if self.held.lock().unwrap().store_mut(store).live() {
            return Ok(());
        }
        if !self.subscribing.lock().unwrap().insert(store) {
            return Ok(());
        }
        let subscribed = self.backend.subscribe(store).await;
        let stream = match subscribed {
            Ok(stream) => stream,
            Err(e) => {
                self.subscribing.lock().unwrap().remove(&store);
                return Err(e);
            }
        };
        // The session begins at the acknowledgement: what was asked before
        // it is not taken, and the stream's events are tagged with it.
        let session = next_ask();
        let (stream, abort) = futures::stream::abortable(stream);
        let tagged: Events = Box::pin(
            stream.map(move |change| Event::Change(session, change)).chain(futures::stream::once(async move { Event::Ended(store, session) })),
        );
        if let Some(old) = self.streams.lock().unwrap().insert(store, abort) {
            // The stream of a session this one replaces says nothing more.
            old.abort();
        }
        let had = {
            let mut held = self.held.lock().unwrap();
            let h = held.store_mut(store);
            h.begin_session(session);
            !h.state.is_empty() || !h.docs.is_empty()
        };
        self.new_subs.lock().unwrap().push(tagged);
        let _ = self.wake.unbounded_send(());
        let refreshed = if had { self.refresh_store(store).await } else { Ok(()) };
        self.subscribing.lock().unwrap().remove(&store);
        refreshed
    }

    /// Bring what is held of `store` up to date after its session began:
    /// its entries asked again (all of them for a store held whole, else
    /// the ones held, tombstones included) and taken by the freshness
    /// rules, and its cached documents reconciled by their state vectors.
    /// `Change::Resynced` names what either changed.
    async fn refresh_store(&self, store: StoreId) -> Result<(), ApiError> {
        let (complete, ids, have) = {
            let mut held = self.held.lock().unwrap();
            let h = held.store_mut(store);
            (h.state.complete, h.state.ids(), h.docs.state_vectors())
        };
        let mut changed = std::collections::BTreeSet::new();
        if complete {
            let asked_at = next_ask();
            let answer = self.backend.all_entries(store).await?;
            changed.extend(self.take_refresh(store, asked_at, &answer, Covered::All));
        } else {
            for chunk in ids.chunks(MAX_GET_ENTRIES) {
                let asked_at = next_ask();
                let answer = self.backend.entries(store, chunk.to_vec(), true).await?;
                changed.extend(self.take_refresh(store, asked_at, &answer, Covered::Named { ids: chunk, include_deleted: true }));
            }
        }
        if !have.is_empty() {
            let (docs, _) = self.backend.sync(store, have, false).await?;
            let mut held = self.held.lock().unwrap();
            let h = held.store_mut(store);
            for d in docs {
                if h.merge_doc(d.node, &d.diff) {
                    changed.insert(d.node);
                }
            }
        }
        self.keep(Change::Resynced { store, changed: changed.into_iter().collect() });
        Ok(())
    }

    /// Take one answer of a refresh, answering what it changed or removed.
    /// One the rules do not take is left: the store's next session (rule
    /// 2) or its next read asks again.
    fn take_refresh(&self, store: StoreId, asked_at: u64, answer: &Entries, covered: Covered<'_>) -> Vec<NodeId> {
        let mut held = self.held.lock().unwrap();
        let h = held.store_mut(store);
        match h.take(asked_at, answer, covered) {
            Taken::Taken { mut changed, removed } => {
                for id in &removed {
                    h.docs.remove(*id);
                }
                changed.extend(removed);
                changed
            }
            Taken::NotTaken | Taken::Resubscribe => Vec::new(),
        }
    }
}
