//! The document format of each open store (docs/FORMAT_GATE_CONTRACT.md
//! section 3) and the formats of the build the manager runs in.

use pimble_core::format::Formats;
use pimble_core::StoreId;

use super::StoreManager;
use crate::error::{Result, StoreError};

impl StoreManager {
    /// The same manager for a build that reads and writes `formats`
    /// (`Formats::THIS_BUILD` unless a test runs another build), before any
    /// store is open: stores open by it, and rise to its `writes`.
    pub fn with_formats(mut self, formats: Formats) -> Self {
        self.formats = formats;
        self
    }

    /// What this manager's build reads and writes.
    pub fn formats(&self) -> Formats {
        self.formats
    }

    /// The highest document format written to open store `store_id`,
    /// plain or vault; `None` when it is not open.
    pub fn store_format(&self, store_id: StoreId) -> Option<u32> {
        match self.local_stores.get(&store_id) {
            Some(store) => Some(store.format()),
            None => self.vault_stores.get(&store_id).map(|store| store.manifest().format),
        }
    }

    /// What a peer must read to be sent anything of open store `store_id`
    /// (docs/FORMAT_GATE_CONTRACT.md section 4); `None` when it is not
    /// open. A vault store's bytes are its writers' own ciphertext, relayed
    /// unchanged, so it is the store's format. A plain store's bytes are
    /// either re-encoded by this build (a document, a diff, a state, the
    /// update of an edit made here: this build's `writes`) or a writer's
    /// update relayed as it came (at most the store's format), so it is the
    /// higher of the two.
    pub fn gate_format(&self, store_id: StoreId) -> Option<u32> {
        match self.local_stores.get(&store_id) {
            Some(store) => Some(store.format().max(self.formats.writes)),
            None => self.vault_stores.get(&store_id).map(|store| store.manifest().format),
        }
    }

    /// An update written in format `format` (by a connection that announced
    /// it, or brought by a link from a remote that writes it) was merged
    /// into or appended to open store `store_id`: its format rises to that,
    /// before the update is announced to anyone. Whether it rose.
    pub async fn raise_format(&mut self, store_id: StoreId, format: u32) -> Result<bool> {
        if let Some(store) = self.local_stores.get_mut(&store_id) {
            return store.raise_format(format).await;
        }
        self.vault_raise_format(store_id, format).await
    }

    /// A connection whose build writes `writes` appends to vault store
    /// `store_id`: its format rises to that (the server trusts what the
    /// writer announced). Whether it rose.
    pub async fn vault_raise_format(&mut self, store_id: StoreId, writes: u32) -> Result<bool> {
        let store = self.vault_stores.get_mut(&store_id).ok_or(StoreError::NotOpen(store_id))?;
        store.raise_format(writes).await
    }
}
