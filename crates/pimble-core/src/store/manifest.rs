//! `manifest.json`: what a store folder says about itself.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::format::{self, Formats};
use crate::NodeId;

use super::{StoreId, StoreKind};

/// Store manifest - metadata stored in manifest.json
///
/// Version 4 is the current layout (docs/NODE_DOCUMENT_CONTRACT.md section 3):
/// `manifest.json` plus `nodes/{id}.yrs`, one yrs document per node holding
/// its content, its place in the tree and its metadata. Version 3 (the same
/// plus `store.yrs`, the tree as a document of its own) is migrated at open;
/// there is no migration path from anything earlier, so such a store must
/// be re-imported. Version 5 is version 4 holding documents of format 2 or
/// later (docs/FORMAT_GATE_CONTRACT.md section 3): the layout is the same,
/// and the number is what makes every build before the gate refuse to open
/// the folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoreManifest {
    /// Schema version. [`StoreManifest::CURRENT_VERSION`] once opened.
    pub version: u32,

    /// Store ID
    pub id: StoreId,

    /// Store name
    pub name: String,

    /// Root node ID. Meaningless for a `Vault` store (docs/CRYPTO_CONTRACT.md):
    /// a vault has no tree of its own on this server, but the field stays
    /// populated (a fresh id) so every manifest has the same shape.
    pub root_node_id: NodeId,

    /// When the store was created
    pub created_at: DateTime<Utc>,

    /// When the store was last modified
    pub modified_at: DateTime<Utc>,

    /// `Plain` (readable, indexed, CRDT tree + content) or `Vault`
    /// (encrypted blobs only, docs/CRYPTO_CONTRACT.md). Missing in older
    /// serializations: plain.
    #[serde(default)]
    pub kind: StoreKind,

    /// A partial replica's scope roots (docs/NODE_DOCUMENT_CONTRACT.md section
    /// 5): the shared nodes this replica holds, when it is a share's recipient
    /// and not a whole copy. Empty for a whole store.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope_roots: Vec<NodeId>,

    /// The scope roots this account no longer holds: it was removed from
    /// that share, or the share was stopped. A subset of `scope_roots`,
    /// which is never shrunk: it is what makes the replica partial, and a
    /// replica whose every share ended stays partial and read only. A whole
    /// replica (no scope roots) whose account holds the store no more lists
    /// its own `root_node_id` here, and nothing else. The documents stay on
    /// disk until the replica is removed. Missing in older serializations:
    /// none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ended_roots: Vec<NodeId>,

    /// The highest document format written to the store
    /// (docs/FORMAT_GATE_CONTRACT.md section 3), raised and never lowered.
    /// Missing in older serializations, and not written while it is 1: a
    /// store no newer build has written to reads as it always did.
    #[serde(default = "unannounced_format", skip_serializing_if = "is_unannounced_format")]
    pub format: u32,
}

fn unannounced_format() -> u32 {
    format::UNANNOUNCED
}

fn is_unannounced_format(format: &u32) -> bool {
    *format == format::UNANNOUNCED
}

/// Whether a build reads a manifest, and how ([`StoreManifest::readable_by`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readable {
    /// The current layout: open it as it is.
    Yes,
    /// The previous layout (version 3): open it and migrate.
    Migrate,
    /// Older than anything this build migrates: it must be re-imported.
    TooOld,
    /// Written by a newer Pimble than this build reads: update Pimble.
    TooNew,
}

impl StoreManifest {
    /// Current schema version: the node-document layout.
    pub const CURRENT_VERSION: u32 = 4;

    /// The previous layout's version, which an open migrates.
    pub const PREVIOUS_VERSION: u32 = 3;

    /// The version of a store holding documents of format 2 or later
    /// (docs/FORMAT_GATE_CONTRACT.md section 3).
    pub const GATED_VERSION: u32 = 5;

    /// The sentence for a manifest written by a newer Pimble than this one
    /// reads.
    pub const TOO_NEW: &'static str = "This store was written by a newer Pimble. Update Pimble to open it.";

    /// Whether a build of `formats` reads this manifest. Versions 3 and 4
    /// every build of the gate reads; version 5 only one that reads format 2;
    /// and never a store whose `format` is above what the build reads.
    pub fn readable_by(&self, formats: Formats) -> Readable {
        if !formats.can_read(self.format) {
            return Readable::TooNew;
        }
        match self.version {
            v if v < Self::PREVIOUS_VERSION => Readable::TooOld,
            Self::PREVIOUS_VERSION => Readable::Migrate,
            Self::CURRENT_VERSION => Readable::Yes,
            Self::GATED_VERSION if formats.can_read(format::FIRST_GATED_FORMAT) => Readable::Yes,
            _ => Readable::TooNew,
        }
    }

    /// Record that a document of format `writes` was written to the store:
    /// `format` rises to it (never falls), and the first time it reaches 2
    /// the version becomes 5. Whether anything changed, so the caller knows
    /// to write the manifest.
    pub fn raise_format(&mut self, writes: u32) -> bool {
        if writes <= self.format {
            return false;
        }
        self.format = writes;
        if writes >= format::FIRST_GATED_FORMAT {
            self.version = self.version.max(Self::GATED_VERSION);
        }
        true
    }

    /// The higher of two manifests' formats and versions, kept in `self`:
    /// what every path that writes a manifest over another does, so neither
    /// is ever lowered.
    pub fn keep_highest_format(&mut self, other: &StoreManifest) {
        self.format = self.format.max(other.format);
        self.version = self.version.max(other.version);
    }

    /// Create a new `Plain` manifest. See [`StoreManifest::new_with_kind`]
    /// for a `Vault` one.
    pub fn new(name: impl Into<String>, root_node_id: NodeId) -> Self {
        Self::new_with_kind(name, root_node_id, StoreKind::Plain)
    }

    /// Create a new manifest of a given [`StoreKind`] (docs/CRYPTO_CONTRACT.md
    /// "Pimble server, a store of kind `vault`").
    pub fn new_with_kind(name: impl Into<String>, root_node_id: NodeId, kind: StoreKind) -> Self {
        let now = Utc::now();
        Self {
            version: Self::CURRENT_VERSION,
            id: StoreId::new(),
            name: name.into(),
            root_node_id,
            created_at: now,
            modified_at: now,
            kind,
            scope_roots: Vec::new(),
            ended_roots: Vec::new(),
            format: format::UNANNOUNCED,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manifest_from_before_ended_roots_reads_as_none() {
        let manifest = StoreManifest::new("Trips", NodeId::new());
        let mut json = serde_json::to_value(&manifest).unwrap();
        assert!(json.get("ended_roots").is_none(), "skipped when empty: {json}");
        json.as_object_mut().unwrap().insert("scope_roots".into(), serde_json::json!([manifest.root_node_id]));
        let old: StoreManifest = serde_json::from_value(json).unwrap();
        assert_eq!(old.scope_roots, vec![manifest.root_node_id]);
        assert!(old.ended_roots.is_empty());
    }

    #[test]
    fn a_manifest_without_a_format_is_format_one_and_writes_none() {
        let manifest = StoreManifest::new("Trips", NodeId::new());
        let json = serde_json::to_value(&manifest).unwrap();
        assert!(json.get("format").is_none(), "format 1 is not written: {json}");
        let back: StoreManifest = serde_json::from_value(json).unwrap();
        assert_eq!(back.format, 1);
    }

    #[test]
    fn raising_the_format_to_two_makes_version_five_and_never_lowers() {
        let mut manifest = StoreManifest::new("Trips", NodeId::new());
        assert!(!manifest.raise_format(1), "format 1 changes nothing");
        assert_eq!((manifest.format, manifest.version), (1, 4));
        assert!(manifest.raise_format(2));
        assert_eq!((manifest.format, manifest.version), (2, StoreManifest::GATED_VERSION));
        assert!(!manifest.raise_format(1), "never lowered");
        assert_eq!((manifest.format, manifest.version), (2, 5));
        let json = serde_json::to_value(&manifest).unwrap();
        assert_eq!(json["format"], 2);

        let mut older = StoreManifest::new("Trips", NodeId::new());
        older.keep_highest_format(&manifest);
        assert_eq!((older.format, older.version), (2, 5));
        manifest.keep_highest_format(&StoreManifest::new("Trips", NodeId::new()));
        assert_eq!((manifest.format, manifest.version), (2, 5));
    }

    #[test]
    fn version_five_is_read_only_by_a_build_that_reads_format_two() {
        let reads_one = Formats { reads: 1, writes: 1 };
        let reads_two = Formats { reads: 2, writes: 2 };
        let mut manifest = StoreManifest::new("Trips", NodeId::new());
        assert_eq!(manifest.readable_by(reads_one), Readable::Yes);
        manifest.version = 3;
        assert_eq!(manifest.readable_by(reads_one), Readable::Migrate);
        manifest.version = 2;
        assert_eq!(manifest.readable_by(reads_two), Readable::TooOld);
        manifest.version = 4;
        manifest.raise_format(2);
        assert_eq!(manifest.readable_by(reads_one), Readable::TooNew);
        assert_eq!(manifest.readable_by(reads_two), Readable::Yes);
        manifest.raise_format(3);
        assert_eq!(manifest.readable_by(reads_two), Readable::TooNew, "a format above what it reads");
        let mut later = StoreManifest::new("Trips", NodeId::new());
        later.version = 6;
        assert_eq!(later.readable_by(Formats::THIS_BUILD), Readable::TooNew);
    }
}
