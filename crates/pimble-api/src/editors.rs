//! The identity each node's content edits are written as, kept between edits.
//!
//! [`Pimble::edit`](crate::Pimble::edit) edits a fresh copy of a node's document
//! each time, so the identity its content edits are written as
//! ([`pimble_crdt::Parked`], see `pimble_crdt::content_edits`) would end with the
//! copy, and every edit would be a new yrs client: one more item boundary in the
//! document for ever, per edit. It is kept here instead, per node, apart from the
//! held documents: lent to the next copy that is edited, taken back once that
//! copy's edit is in the held document. Each entry is a client id and a clock.
//!
//! Lending takes the entry out, so two edits of one node at once never write as
//! one client: the second finds none and writes as a new one. An identity kept
//! after an edit whose delta did not arrive is refused by the next resume (the
//! held document lacks what it wrote), and that edit writes as a new client.
//! The one exception is a lost edit that only deleted: deletes do not move a
//! client's clock, so the resume goes ahead without it. That is still safe, as
//! no insertion of that client is missing, and the deletion stays lost as it
//! would with a fresh client.

use std::collections::HashMap;
use std::sync::Mutex;

use pimble_crdt::{NodeDoc, Parked};

use crate::Addr;

/// The parked identity of each node edited through this API.
#[derive(Default)]
pub(crate) struct Editors(Mutex<HashMap<Addr, Parked>>);

impl Editors {
    /// Give `doc`, a fresh copy of `addr`'s document about to be edited, the
    /// identity the node's last edit was written as.
    pub fn lend(&self, addr: Addr, doc: &mut NodeDoc) {
        if let Some(parked) = self.0.lock().unwrap().remove(&addr) {
            doc.lend_editor(parked);
        }
    }

    /// Keep `editor`, taken from the copy of `addr`'s document just edited
    /// ([`NodeDoc::take_editor`]), for the node's next edit.
    pub fn keep(&self, addr: Addr, editor: Option<Parked>) {
        if let Some(parked) = editor {
            self.0.lock().unwrap().insert(addr, parked);
        }
    }

    /// How many nodes have an identity kept.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}

#[cfg(test)]
mod tests {
    use pimble_core::{NodeId, StoreId};
    use pimble_crdt::Block;

    use super::*;

    #[test]
    fn an_identity_is_lent_to_one_copy_at_a_time() {
        let editors = Editors::default();
        let addr = Addr::new(StoreId::new(), NodeId::new());
        let mut made = NodeDoc::from_blocks(&[Block::plain("First")]).unwrap();
        editors.keep(addr, made.take_editor());
        assert_eq!(editors.len(), 1);

        // Two copies edited at once: the first holds the identity, the second
        // gets none and writes as a new client.
        let bytes = made.save();
        let mut first = NodeDoc::load(&bytes).unwrap();
        let mut second = NodeDoc::load(&bytes).unwrap();
        editors.lend(addr, &mut first);
        editors.lend(addr, &mut second);
        assert_eq!(editors.len(), 0);
        assert!(first.take_editor().is_some());
        assert!(second.take_editor().is_none());

        // Nothing to keep keeps nothing.
        editors.keep(addr, None);
        assert_eq!(editors.len(), 0);
    }
}
