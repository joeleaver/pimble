//! The store's link: `sync.json` (what every computer opening the folder
//! shares) and this computer's part of it, and what of it the store keeps
//! in memory.

use std::collections::HashMap;
use std::path::Path;

use chrono::{DateTime, Utc};
use pimble_core::{EntryVersion, NodeId, RemoteEndpoint, StoreAccess};
use pimble_host::Disk;
use serde::{Deserialize, Serialize};

use super::{atomic_write, read_json, LocalStore};
use crate::error::Result;


/// Which kind of link `<store>/sync.json` describes (docs/CRYPTO_CONTRACT.md
/// "Pimble server, the desktop side"): `Sync` is the plain replica link
/// (`crate` re-exports nothing here — the running link is
/// `pimble_server::sync_link::SyncLink`); `Vault` links a `Plain` local
/// store to a hosted twin of kind `Vault` under the same id, kept in sync by
/// `pimble_server::vault_link::VaultLink` instead; `Relay`
/// (docs/RELAY_CONTRACT.md) is the same vault link whose twin is not hosted
/// anywhere: it lives on this machine, on this server's own relay face, and
/// members reach it through Pimble Cloud's relay. Missing in an older
/// `sync.json`: `Sync`, so an existing replica link still parses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SyncMode {
    #[default]
    Sync,
    Vault,
    Relay,
}

impl SyncMode {
    /// Whether the link is an encrypting vault link (`Vault` or `Relay`)
    /// rather than a plain sync link.
    pub fn is_vault_link(self) -> bool {
        matches!(self, SyncMode::Vault | SyncMode::Relay)
    }
}

/// A store's replica sync link (docs/SYNC_CONTRACT.md decision 7). Present
/// exactly when the store is linked to a remote twin.
///
/// Persisted in two places (docs/STORE_FOLDERS_CONTRACT.md rule 1, Joe
/// 2026-11-19): what every computer opening the store's folder shares (the
/// remote, the mode, the access) in the folder's `sync.json`, and what is one
/// computer's (`last_sync`, `last_seq`: `LocalStore::PER_COMPUTER_KEYS`) in
/// the `link` section of `sync-state.json` in that computer's state directory
/// (`crate::sync_state`; `link.json` before 2026-11-22). Callers read and write the
/// whole of it; `LocalStore::read_sync_config`/`write_sync_config` split it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncConfig {
    pub remote: RemoteEndpoint,
    /// When the link last reached `Synced` (docs/history/REMOTE_MOUNTS_CONTRACT.md
    /// decision 4), so a mount sourced from this store can report
    /// `Cached { last_sync }` after a restart with the remote down. Written
    /// by the sync link on category transitions; `None` until it first syncs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync: Option<DateTime<Utc>>,
    /// `Sync` (default, so an older `sync.json` still parses), `Vault`
    /// (docs/CRYPTO_CONTRACT.md) or `Relay` (docs/RELAY_CONTRACT.md). For
    /// `Relay`, `remote.url` is where members reach the store (Pimble
    /// Cloud's relay endpoint for it), kept for the record only: the link
    /// itself connects to this process's own relay face, whose port is new
    /// every run and is never written down.
    #[serde(default)]
    pub mode: SyncMode,
    /// A `Vault`-mode link whose remote is Pimble Cloud's relay endpoint for
    /// the store (docs/RELAY_CONTRACT.md): the store is served from its
    /// owner's computer, and the link is `Offline` whenever that computer
    /// is. Written when the replica is added and kept in step with what the
    /// accounts service's `/token` says at every connect. Missing in an
    /// older `sync.json`: hosted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub via_relay: bool,
    /// A `Sync`-mode link to a plain store hosted on Pimble Cloud
    /// (docs/ONE_CODEBASE_CONTRACT.md, "Built: wave 5, part 1"): its
    /// credential is the signed-in account's, a token minted from the
    /// account's session before every connect, and how the account holds
    /// the store (`access`, the roots only read) is read again from the
    /// accounts service at every connect. Never a credential itself: the
    /// session lives in the keystore. Missing in an older `sync.json`: the
    /// link's credential is the one saved for the remote's origin.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub via_account: bool,
    /// Per-document last-applied vault sequence number
    /// (`pimble_rpc::VaultDocId::as_str()` -> seq), meaningful only when
    /// `mode` is `Vault`: lets a restarted `VaultLink` resume `vaultFetch`
    /// from where it left off instead of re-fetching (and re-decrypting)
    /// the whole log. Always empty for `Sync` mode.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub last_seq: HashMap<String, u64>,
    /// The store key id a `Vault`-mode link encrypts outgoing blobs with
    /// (looked up in the keystore fresh on every connect, never cached here
    /// — only the id is persisted). `None` for `Sync` mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_key_id: Option<uuid::Uuid>,
    /// What this device may change in the store
    /// (docs/NODE_DOCUMENT_CONTRACT.md section 5): `Read` for a share's
    /// reader, whose local server refuses every write and whose vault link
    /// pushes nothing; `Full` otherwise. Missing in an older `sync.json`:
    /// full.
    #[serde(default)]
    pub access: StoreAccess,
    /// The owner's email when this store reached this device as someone
    /// else's share (`Store::shared_by`). `None` for one's own stores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_by: Option<String>,
    /// The scope roots of a partial replica this device holds as a reader,
    /// when it edits others (a role per shared root): the local server
    /// refuses a write under one of these exactly as the hosted server
    /// would. Empty when one answer covers the store (`access`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_only_roots: Vec<NodeId>,
    /// Among `read_only_roots`, the ones held as a commenter
    /// (docs/DISCUSSIONS_CONTRACT.md section 7): their discussions may be
    /// written here, nothing else.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comment_roots: Vec<NodeId>,
}

/// The part of [`SyncConfig`] the store keeps in memory.
#[derive(Debug, Clone, Default)]
pub(super) struct LinkAccess {
    pub(super) access: StoreAccess,
    pub(super) shared_by: Option<String>,
    pub(super) read_only_roots: Vec<NodeId>,
    pub(super) comment_roots: Vec<NodeId>,
}

impl LinkAccess {
    pub(super) fn of(config: &SyncConfig) -> Self {
        Self {
            access: config.access,
            shared_by: config.shared_by.clone(),
            read_only_roots: config.read_only_roots.clone(),
            comment_roots: config.comment_roots.clone(),
        }
    }

    /// Whether a judgement reads `self` and `other` alike: the access and
    /// the roots only read or commented on (docs/STRUCTURE_INDEX_CONTRACT.md
    /// section 2.1). Who shared the store is not judged.
    fn judged_alike(&self, other: &Self) -> bool {
        self.access == other.access && self.read_only_roots == other.read_only_roots && self.comment_roots == other.comment_roots
    }
}

impl LocalStore {
    /// Read the store's link: the folder's `sync.json` (what every computer
    /// opening the folder shares: the remote, the mode, the access) with this
    /// computer's own part (the `link` section of `sync-state.json` in the
    /// state directory: read positions, last sync) laid over it. Per-computer keys found in the
    /// folder's file are never this computer's once it has a state directory:
    /// an older Pimble on another computer wrote them
    /// (docs/STORE_FOLDERS_CONTRACT.md rule 1).
    pub async fn read_sync_config(&self) -> Result<Option<SyncConfig>> {
        let path = self.path.join(Self::SYNC_CONFIG_FILE);
        if !self.disk.exists(&path).await {
            return Ok(None);
        }
        let json = self.disk.read_to_string(&path).await?;
        let mut value: serde_json::Value = serde_json::from_str(&json)?;
        if let (Some(state_dir), serde_json::Value::Object(map)) = (&self.state_dir, &mut value) {
            for key in Self::PER_COMPUTER_KEYS {
                map.remove(key);
            }
            if let Some(serde_json::Value::Object(state)) = crate::sync_state::read_section(&self.disk, state_dir, crate::sync_state::LINK).await {
                for (key, v) in state {
                    if Self::PER_COMPUTER_KEYS.contains(&key.as_str()) {
                        map.insert(key, v);
                    }
                }
            }
        }
        Ok(Some(serde_json::from_value(value)?))
    }

    /// `sync.json` in `store_path` alone, for what the store keeps in memory
    /// at open (the access, which every computer shares).
    pub(super) async fn read_sync_config_at(disk: &Disk, store_path: &Path) -> Result<Option<SyncConfig>> {
        let path = store_path.join(Self::SYNC_CONFIG_FILE);
        if !disk.exists(&path).await {
            return Ok(None);
        }
        let json = disk.read_to_string(&path).await?;
        let config: SyncConfig = serde_json::from_str(&json)?;
        Ok(Some(config))
    }

    /// Write the store's link, replacing what was there: the shared part to
    /// the folder's `sync.json` only when it differs from what the file holds
    /// (a link records its read position on every append, and each of those
    /// rewriting a file in a synced folder would be a write for every other
    /// computer to merge), this computer's part to the `link` section of
    /// `sync-state.json` in the state directory. Without a state directory,
    /// the whole of it to `sync.json`.
    ///
    /// Answers the `seq` the write took when it changed what a judgement
    /// reads (the access, the roots only read or commented on), and `None`
    /// when it did not: a link's own bookkeeping (`last_sync`, `via_relay`,
    /// the URL) copies those unchanged and takes none
    /// (docs/STRUCTURE_INDEX_CONTRACT.md section 2.1).
    pub async fn write_sync_config(&mut self, config: &SyncConfig) -> Result<Option<EntryVersion>> {
        self.write_sync_files(config).await?;
        Ok(self.set_link_access(LinkAccess::of(config)))
    }

    /// The files of [`LocalStore::write_sync_config`].
    async fn write_sync_files(&self, config: &SyncConfig) -> Result<()> {
        let folder_path = self.path.join(Self::SYNC_CONFIG_FILE);
        let Some(state_dir) = &self.state_dir else {
            let json = serde_json::to_string_pretty(config)?;
            atomic_write(&self.disk, &folder_path, json).await?;
            return Ok(());
        };
        let mut shared = serde_json::to_value(config)?;
        let mut state = serde_json::Map::new();
        if let serde_json::Value::Object(map) = &mut shared {
            for key in Self::PER_COMPUTER_KEYS {
                if let Some(v) = map.remove(key) {
                    state.insert(key.to_string(), v);
                }
            }
        }
        let on_disk = read_json(&self.disk, &folder_path).await.map(|mut v| {
            if let serde_json::Value::Object(map) = &mut v {
                for key in Self::PER_COMPUTER_KEYS {
                    map.remove(key);
                }
            }
            v
        });
        if on_disk.as_ref() != Some(&shared) {
            atomic_write(&self.disk, &folder_path, serde_json::to_string_pretty(&shared)?).await?;
        }
        let state = (!state.is_empty()).then_some(serde_json::Value::Object(state));
        if state.is_some() || crate::sync_state::exists(&self.disk, state_dir).await {
            crate::sync_state::set_section(&self.disk, state_dir, crate::sync_state::LINK, state).await?;
        }
        Ok(())
    }

    /// Hold `next` as what `sync.json` says, taking a `seq` when a judgement
    /// reads it otherwise than what was held.
    fn set_link_access(&mut self, next: LinkAccess) -> Option<EntryVersion> {
        let changed = !self.link_access.judged_alike(&next);
        self.link_access = next;
        changed.then(|| self.tree.judgement_changed())
    }

    /// Delete the store's link (unlinking it): the folder's `sync.json`, for
    /// every computer that opens the folder (Joe, 2026-11-19: they are one
    /// store with one remote), and this computer's part. An unlinked store
    /// is judged as `Full` with no roots, so this takes a `seq` when the
    /// link said otherwise (see [`LocalStore::write_sync_config`]).
    pub async fn clear_sync_config(&mut self) -> Result<Option<EntryVersion>> {
        let path = self.path.join(Self::SYNC_CONFIG_FILE);
        if self.disk.exists(&path).await {
            self.disk.remove_file(&path).await?;
        }
        if let Some(state_dir) = &self.state_dir {
            if crate::sync_state::exists(&self.disk, state_dir).await {
                crate::sync_state::set_section(&self.disk, state_dir, crate::sync_state::LINK, None).await?;
            }
        }
        Ok(self.set_link_access(LinkAccess::default()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `sync.json` across the relay tier (docs/RELAY_CONTRACT.md): a file
    /// from before it reads as it always did, a hosted link writes nothing
    /// new, and the two relayed shapes come back as written.
    #[test]
    fn sync_json_reads_old_files_and_the_relay_modes() {
        let old_plain: SyncConfig = serde_json::from_str(r#"{ "remote": { "url": "ws://10.0.0.2:7462/", "auth": { "method": "none" } } }"#).unwrap();
        assert_eq!(old_plain.mode, SyncMode::Sync);
        assert!(!old_plain.via_relay);
        assert!(!old_plain.mode.is_vault_link());

        let old_vault: SyncConfig = serde_json::from_str(
            r#"{ "remote": { "url": "wss://pimble.app/rpc", "auth": { "method": "none" } }, "mode": "vault", "vault_key_id": "7f0c1d8e-3a52-4b57-9a59-1f6a3b1f6c11" }"#,
        )
        .unwrap();
        assert_eq!(old_vault.mode, SyncMode::Vault);
        assert!(!old_vault.via_relay);
        assert!(!serde_json::to_string(&old_vault).unwrap().contains("via_relay"), "a hosted link's file gains nothing");

        let mut owner = old_vault.clone();
        owner.mode = SyncMode::Relay;
        let json = serde_json::to_string(&owner).unwrap();
        assert!(json.contains(r#""mode":"relay""#), "{json}");
        let back: SyncConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.mode, SyncMode::Relay);
        assert!(back.mode.is_vault_link());

        let mut member = old_vault;
        member.via_relay = true;
        let back: SyncConfig = serde_json::from_str(&serde_json::to_string(&member).unwrap()).unwrap();
        assert_eq!((back.mode, back.via_relay), (SyncMode::Vault, true));
    }
}
