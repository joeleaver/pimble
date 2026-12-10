//! Fetching a node whole into its store's document cache, merging what is
//! heard of it while the fetch is in flight (`crate::held::fetching`): a
//! change made after the server read the document and heard before the
//! document is cached would otherwise be dropped, and the cached copy
//! served stale.

use super::*;

/// A fetch of one document in flight. Ended with what it fetched, or, when
/// its future is dropped first, with nothing, so its kept updates go.
struct InFlight<'a> {
    held: &'a Mutex<Held>,
    addr: Addr,
    session: Option<u64>,
    ended: bool,
}

impl<'a> InFlight<'a> {
    fn begin(held: &'a Mutex<Held>, addr: Addr) -> Self {
        let session = {
            let mut held = held.lock().unwrap();
            let h = held.store_mut(addr.store);
            h.begin_fetch(addr.node);
            h.state.session()
        };
        InFlight { held, addr, session, ended: false }
    }

    /// The fetch ended with `doc`: what was heard meanwhile merged into it,
    /// cached when the store is still kept current, and the document
    /// answered as it is held.
    fn end(mut self, doc: Option<NodeDoc>) -> Result<Option<NodeDoc>, ApiError> {
        self.ended = true;
        let mut held = self.held.lock().unwrap();
        let Some(h) = held.held.get_mut(&self.addr.store) else { return Ok(doc) };
        h.fetched(self.addr.node, self.session, doc).map_err(ApiError::unreadable)
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if self.ended {
            return;
        }
        if let Ok(mut held) = self.held.lock() {
            if let Some(h) = held.held.get_mut(&self.addr.store) {
                // Nothing fetched: only the fetch's count and kept updates go.
                let _ = h.fetched(self.addr.node, self.session, None);
            }
        }
    }
}

impl Pimble {
    /// `addr`'s node, read whole from the backend, and its document as held
    /// after the read: cached in the store's [`crate::held::doc_cache::DocCache`]
    /// when the store is kept current, with every update heard while the
    /// read was in flight merged in.
    pub(super) async fn fetch_cached(&self, addr: Addr) -> Result<(Node, NodeDoc), ApiError> {
        let in_flight = InFlight::begin(&self.held, addr);
        let node = match self.backend.fetch_one(addr.store, addr.node).await {
            Ok(node) => node,
            Err(e) => {
                in_flight.end(None)?;
                return Err(e);
            }
        };
        let doc = match NodeDoc::load(&node.content) {
            Ok(doc) => doc,
            Err(e) => {
                in_flight.end(None)?;
                return Err(ApiError::unreadable(e));
            }
        };
        let doc = in_flight.end(Some(doc))?.expect("a fetched document is answered");
        Ok((node, doc))
    }
}
