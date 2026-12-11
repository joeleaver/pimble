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

    /// A connection whose build writes `writes` appends to vault store
    /// `store_id`: its format rises to that (the server trusts what the
    /// writer announced). Whether it rose.
    pub async fn vault_raise_format(&mut self, store_id: StoreId, writes: u32) -> Result<bool> {
        let store = self.vault_stores.get_mut(&store_id).ok_or(StoreError::NotOpen(store_id))?;
        store.raise_format(writes).await
    }
}
