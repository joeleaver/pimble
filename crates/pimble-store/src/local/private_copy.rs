//! This computer's private copy of each document it writes
//! (docs/DOCS_AT_REST_CONTRACT.md section 5, "The private copy"). A document
//! at rest has no copy in memory, so a tool that writes an older file over
//! its file in the folder would otherwise take with it whatever only this
//! computer held. Every write of `nodes/<id>.yrs` also writes the same bytes
//! to `<state dir>/docs/<id>.yrs`, outside the folder, where no sync tool
//! reaches; a document read from its file (woken, peeked) merges that copy
//! in. The copy is never the store's truth: open reads the folder alone, and
//! a copy of a document the store does not hold is never read.

use std::path::PathBuf;

use pimble_core::NodeId;
use pimble_crdt::NodeDoc;
use tracing::warn;

use super::{atomic_write, LocalStore};

impl LocalStore {
    /// The directory, inside this computer's state directory for the store,
    /// that holds the private copies. `None` for a store opened without a
    /// state root (a bare store: the importer, a test), which keeps none.
    pub fn private_copies_dir(&self) -> Option<PathBuf> {
        self.state_dir.as_ref().map(|dir| dir.join(Self::PRIVATE_COPIES_DIR))
    }

    fn private_copy_path(&self, id: NodeId) -> Option<PathBuf> {
        self.private_copies_dir().map(|dir| dir.join(format!("{id}.yrs")))
    }

    /// Write `bytes`, just written to `id`'s file in the folder, as its
    /// private copy, atomically. A copy that cannot be written is logged and
    /// left as it was: the folder holds the document, and a missing or older
    /// copy only protects less until the next write succeeds.
    pub(super) async fn write_private_copy(&self, id: NodeId, bytes: &[u8]) {
        let Some(path) = self.private_copy_path(id) else { return };
        let mut written = atomic_write(&self.disk, &path, bytes).await;
        if matches!(&written, Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
            // The first copy of the store, or a state directory cleared while
            // the store was open: make the directory and write again.
            if let Some(dir) = path.parent() {
                written = match self.disk.create_dir_all(dir).await {
                    Ok(()) => atomic_write(&self.disk, &path, bytes).await,
                    Err(e) => Err(e),
                };
            }
        }
        if let Err(e) = written {
            warn!("Store {}: could not write this computer's copy of document {id} to {}: {e}", self.id, path.display());
        }
    }

    /// `id`'s private copy, `None` when there is none (a fresh computer, a
    /// cleared data directory, a bare store) or it cannot be read, which is
    /// logged: the folder's file alone is then the document, as it was
    /// before copies existed.
    pub(super) async fn read_private_copy(&self, id: NodeId) -> Option<Vec<u8>> {
        let path = self.private_copy_path(id)?;
        match self.disk.read(&path).await {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                warn!("Store {}: could not read this computer's copy of document {id} ({e}); the folder's file alone is the document", self.id);
                None
            }
        }
    }

    /// Merge `copy`, `id`'s private copy, into `doc`, decoded from `file`
    /// (its file in the folder). Whether the copy held anything the file
    /// lacks: the document then holds more than its file, which the caller
    /// writes back when it holds the document. A copy whose bytes are the
    /// file's (the usual case: the file is what this computer last wrote) is
    /// not decoded at all; one that does not load is logged and left out.
    pub(super) fn merge_private_copy(&self, id: NodeId, doc: &mut NodeDoc, file: &[u8], copy: Option<&[u8]>) -> bool {
        let Some(copy) = copy else { return false };
        if copy == file {
            return false;
        }
        match doc.apply_update(copy) {
            // What the merged document saves differs from the file's: the
            // copy added structs, deletes, or something that waits for what
            // has not arrived (which `save` carries just the same).
            Ok(effect) => effect.stored,
            Err(e) => {
                warn!("Store {}: this computer's copy of document {id} does not load ({e}); the folder's file alone is the document", self.id);
                false
            }
        }
    }
}
