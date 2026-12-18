//! Writing stores to disk, and closing them: a store whose changes could
//! not be written stays open, unless whoever closes it says to close it
//! anyway (docs/DOCS_AT_REST_CONTRACT.md "When a file cannot be written").

use std::io::ErrorKind;

use pimble_core::{NodeId, StoreId, UnsavedStore};
use tracing::{debug, info, warn};

use super::StoreManager;
use crate::error::{Result, StoreError};
use crate::local::LocalStore;

impl StoreManager {
    /// Flush a store to disk. What could not be written stays in memory, and
    /// the answer is [`StoreError::Unsaved`].
    pub async fn flush(&mut self, store_id: StoreId) -> Result<()> {
        let saved = save(self.local_mut(store_id)?).await;
        self.trim();
        saved.map_err(StoreError::Unsaved)
    }

    /// Flush every store to disk, each one tried: the ones with changes that
    /// could not be written.
    pub async fn flush_all(&mut self) -> Vec<UnsavedStore> {
        let mut unsaved = Vec::new();
        for store in self.local_stores.values_mut() {
            unsaved.extend(save(store).await.err().map(|u| *u));
        }
        unsaved.sort_by(|a, b| a.name.cmp(&b.name).then(a.store_id.cmp(&b.store_id)));
        self.trim();
        unsaved
    }

    /// Whether `store_id` is open and keeps documents of its own to write; a
    /// vault store writes everything as it comes.
    pub fn is_plain(&self, store_id: StoreId) -> bool {
        self.local_stores.contains_key(&store_id)
    }

    /// Put documents `ids` of local store `store_id` on the disk now
    /// (`LocalStore::flush_nodes_durably`).
    pub async fn flush_nodes_durably(&mut self, store_id: StoreId, ids: &[NodeId]) -> Result<()> {
        self.local_mut(store_id)?.flush_nodes_durably(ids).await?;
        self.trim();
        Ok(())
    }

    /// The documents of `store_id` no file holds the latest edits of yet
    /// (`LocalStore::unsaved_nodes`).
    pub fn unsaved_nodes(&self, store_id: StoreId) -> Result<Vec<NodeId>> {
        Ok(self.local(store_id)?.unsaved_nodes())
    }

    /// Close a store, `Plain` or `Vault`. A plain store is written first;
    /// when it cannot be, it stays open with every change it holds and the
    /// answer is [`StoreError::Unsaved`].
    pub async fn close_store(&mut self, store_id: StoreId) -> Result<()> {
        // A vault store has nothing in memory to write: every append and
        // snapshot wrote to disk as it came.
        if self.is_plain(store_id) {
            self.flush(store_id).await?;
        }
        self.forget_store(store_id);
        Ok(())
    }

    /// Close a store whatever its folder says, dropping the changes that
    /// could not be written, which are the answer.
    pub async fn close_store_anyway(&mut self, store_id: StoreId) -> Option<UnsavedStore> {
        let dropped = match self.local_stores.get_mut(&store_id) {
            Some(store) => save(store).await.err().map(|u| *u),
            None => None,
        };
        if let Some(dropped) = &dropped {
            warn!("Store {} is closed without its last changes to {} nodes: {}", store_id, dropped.nodes.len(), dropped.reason);
        }
        self.forget_store(store_id);
        dropped
    }

    fn forget_store(&mut self, store_id: StoreId) {
        if self.local_stores.remove(&store_id).is_some() || self.vault_stores.remove(&store_id).is_some() {
            info!("Closed store {}", store_id);
        }
        self.newly_opened.retain(|id| *id != store_id);
    }
}

/// Flush `store`, or say what could not be written and why.
async fn save(store: &mut LocalStore) -> std::result::Result<(), Box<UnsavedStore>> {
    let Err(e) = store.flush().await else { return Ok(()) };
    debug!("Store {}: {}", store.id, e);
    // Not the folder itself: an index still being written can bring an empty
    // one back.
    let folder_gone = !store.disk().exists(&store.path.join("manifest.json")).await && !store.disk().exists(&store.path.join("nodes")).await;
    Err(Box::new(UnsavedStore {
        store_id: store.id,
        name: store.manifest().name.clone(),
        nodes: store.unsaved_nodes(),
        reason: why(&e, folder_gone.then(|| store.path.display().to_string())),
    }))
}

/// Why a write failed, in plain words (`UnsavedStore::reason`).
fn why(e: &StoreError, gone: Option<String>) -> String {
    if let Some(folder) = gone {
        return format!("its folder {folder} is no longer there");
    }
    let StoreError::Io(io) = e else { return e.to_string() };
    let said = io.to_string();
    let said = said.split(" (os error ").next().unwrap_or(&said).trim_end_matches('.');
    // 32 and 33 are Windows' sharing and lock violations.
    let held = cfg!(windows) && matches!(io.raw_os_error(), Some(32 | 33));
    match io.kind() {
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => format!("there is no room left for it ({said})"),
        ErrorKind::ReadOnlyFilesystem => format!("its disk can only be read ({said})"),
        ErrorKind::PermissionDenied => format!("another program is using its files, or its folder may not be written to ({said})"),
        _ if held => format!("another program is using its files ({said})"),
        _ => format!("its folder could not be written to ({said})"),
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

    #[test]
    fn a_failure_is_said_in_plain_words() {
        let io = |kind| StoreError::Io(io::Error::from(kind));
        assert_eq!(why(&io(ErrorKind::PermissionDenied), Some("/s/T.pimble".into())), "its folder /s/T.pimble is no longer there");
        assert!(why(&io(ErrorKind::StorageFull), None).starts_with("there is no room left"));
        assert!(why(&io(ErrorKind::PermissionDenied), None).starts_with("another program is using its files, or"));
        assert!(why(&io(ErrorKind::TimedOut), None).starts_with("its folder could not be written to"));
    }

    #[cfg(unix)]
    #[test]
    fn the_systems_number_for_a_failure_is_left_out() {
        let e = StoreError::Io(io::Error::from_raw_os_error(13));
        assert_eq!(why(&e, None), "another program is using its files, or its folder may not be written to (Permission denied)");
    }
}
