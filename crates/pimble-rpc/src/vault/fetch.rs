//! Reading a fetch: what each entry vouches for, and parts applied only
//! once their group is whole (docs/SYNC_LIMITS_CONTRACT.md).

use std::collections::HashMap;

use uuid::Uuid;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use pimble_core::{NodeId, StoreId};
use pimble_crypto::{Blob, KeyId, SymmetricKey, blob_part_aad};

use super::seal;
use crate::{VaultCursor, VaultDocId, VaultFetchResponse, VaultPart};

// ── Reading a fetch ─────────────────────────────────────────────────────────

/// What applying a fetched entry says about the log: a snapshot stands for
/// everything up to its number, an update for its own number only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Through(u64),
    One(u64),
    /// The consecutive entries of one append sent in parts, first to last:
    /// applied together, so marked together.
    Span(u64, u64),
}

impl Mark {
    /// Called only once the entry has been applied; an entry that would not
    /// decrypt or merge is never marked, so the cursor stops in front of it.
    pub fn apply(self, cursor: &mut VaultCursor) {
        match self {
            Mark::Through(seq) => cursor.mark_through(seq),
            Mark::One(seq) => cursor.mark(seq),
            Mark::Span(first, last) => {
                for seq in first..=last {
                    cursor.mark(seq);
                }
            }
        }
    }

    /// The snapshot number this entry is, when it is a snapshot.
    pub fn snapshot(self) -> Option<u64> {
        match self {
            Mark::Through(seq) => Some(seq),
            Mark::One(_) | Mark::Span(..) => None,
        }
    }
}

// ── Parts (docs/SYNC_LIMITS_CONTRACT.md, "Snapshots and appends in parts") ───

/// The most plaintext one blob carries. A snapshot or an append larger than
/// this goes as parts of at most this much each, every part a blob of its
/// own: no vault limit on one blob is ever what stops a document syncing.
pub const PART_BYTES: usize = 8 * 1024 * 1024;

/// One blob ready to go: whole, or one part of a group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealed {
    pub blob: String,
    pub part: Option<VaultPart>,
}

/// Encrypt `plaintext` of `node_id` under `key` as the wire carries it: one
/// whole blob when it fits in [`PART_BYTES`] or `in_parts` is false (the
/// remote does not take parts, `VaultListDocsResponse::parts`), and
/// otherwise parts of one new group, each sealed with associated data naming
/// it ([`pimble_crypto::blob_part_aad`]).
pub fn seal_parts(store_id: StoreId, node_id: NodeId, key_id: KeyId, key: &SymmetricKey, plaintext: &[u8], in_parts: bool) -> Vec<Sealed> {
    if !in_parts || plaintext.len() <= PART_BYTES {
        return vec![Sealed { blob: seal(store_id, node_id, key_id, key, plaintext), part: None }];
    }
    let group = Uuid::new_v4();
    let chunks: Vec<&[u8]> = plaintext.chunks(PART_BYTES).collect();
    let count = chunks.len() as u32;
    let doc = VaultDocId::Node(node_id).as_str();
    chunks
        .into_iter()
        .enumerate()
        .map(|(index, chunk)| {
            let part = VaultPart { index: index as u32, count, group };
            let aad = blob_part_aad(&store_id.to_string(), &doc, part.index, part.count, &group.to_string());
            Sealed { blob: URL_SAFE_NO_PAD.encode(Blob::encrypt(key, key_id, &aad, chunk)), part: Some(part) }
        })
        .collect()
}

/// What a fetched document's log is to a reader, in the order it applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unit<'a> {
    /// A whole blob.
    Whole { mark: Mark, blob: &'a str },
    /// Every part of one group, in order: applied as one.
    Parts { mark: Mark, parts: Vec<(VaultPart, &'a str)> },
    /// Parts of a group that is not all here (or not in order): nothing of it
    /// is applied, and the cursor stops in front of it.
    Incomplete,
}

/// Every part of one group, in order and consecutive, from `entries`; `None`
/// when they are not exactly that.
fn whole_group<'a>(entries: &[&'a crate::VaultEntry]) -> Option<Vec<(VaultPart, &'a str)>> {
    let first = entries.first()?.part?;
    if !first.is_valid() || entries.len() != first.count as usize {
        return None;
    }
    let mut out = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let part = entry.part?;
        if part.group != first.group || part.count != first.count || part.index as usize != index {
            return None;
        }
        out.push((part, entry.blob.as_str()));
    }
    Some(out)
}

/// A `vaultFetch` answer as what applies: the snapshot first (whole, or every
/// one of its parts), then every update, the parts of an append sent in
/// parts together as one unit.
pub fn fetched_units(fetched: &VaultFetchResponse) -> Vec<Unit<'_>> {
    let mut out = Vec::new();
    if let Some(snapshot) = &fetched.snapshot {
        let mark = Mark::Through(snapshot.seq);
        if snapshot.part.is_none() && fetched.snapshot_parts.is_empty() {
            out.push(Unit::Whole { mark, blob: snapshot.blob.as_str() });
        } else {
            let all: Vec<&crate::VaultEntry> = std::iter::once(snapshot).chain(fetched.snapshot_parts.iter()).collect();
            out.push(match whole_group(&all) {
                Some(parts) => Unit::Parts { mark, parts },
                None => Unit::Incomplete,
            });
        }
    }
    let mut i = 0;
    let updates = &fetched.updates;
    while i < updates.len() {
        let entry = &updates[i];
        let Some(part) = entry.part else {
            out.push(Unit::Whole { mark: Mark::One(entry.seq), blob: entry.blob.as_str() });
            i += 1;
            continue;
        };
        // The run of this group's entries.
        let mut j = i;
        while j < updates.len() && updates[j].part.is_some_and(|p| p.group == part.group) {
            j += 1;
        }
        let run: Vec<&crate::VaultEntry> = updates[i..j].iter().collect();
        let consecutive = run.windows(2).all(|w| w[1].seq == w[0].seq + 1);
        out.push(match whole_group(&run).filter(|_| consecutive) {
            Some(parts) => Unit::Parts { mark: Mark::Span(run[0].seq, run[run.len() - 1].seq), parts },
            None => Unit::Incomplete,
        });
        i = j;
    }
    out
}

/// The parts of appends sent in parts, as they arrive one notification at a
/// time, kept until every part of a group is here.
#[derive(Debug, Default)]
pub struct PartBuffer {
    groups: HashMap<(String, Uuid), Vec<Option<(u64, String)>>>,
}

impl PartBuffer {
    /// Take one part of `doc`. When it completes its group: what the group
    /// vouches for and its parts in order. A part whose numbers make no sense
    /// is dropped (the document is read again by its next fetch).
    pub fn take(&mut self, doc: &str, seq: u64, part: VaultPart, blob: String) -> Option<(Mark, Vec<(VaultPart, String)>)> {
        if !part.is_valid() {
            return None;
        }
        let slots = self.groups.entry((doc.to_string(), part.group)).or_insert_with(|| vec![None; part.count as usize]);
        if slots.len() != part.count as usize {
            self.groups.remove(&(doc.to_string(), part.group));
            return None;
        }
        slots[part.index as usize] = Some((seq, blob));
        if slots.iter().any(Option::is_none) {
            return None;
        }
        let slots = self.groups.remove(&(doc.to_string(), part.group))?;
        let seqs: Vec<u64> = slots.iter().flatten().map(|(seq, _)| *seq).collect();
        let (first, last) = (*seqs.iter().min()?, *seqs.iter().max()?);
        if last - first + 1 != seqs.len() as u64 {
            return None;
        }
        let parts = slots.into_iter().flatten().enumerate().map(|(index, (_, blob))| (VaultPart { index: index as u32, ..part }, blob)).collect();
        Some((Mark::Span(first, last), parts))
    }

    /// Whether some group of `doc` is still waiting for a part.
    pub fn holds(&self, doc: &str) -> bool {
        self.groups.keys().any(|(d, _)| d == doc)
    }

    /// Forget the parts held of one document (it is being read again from
    /// its cursor, which brings every group whole).
    pub fn forget(&mut self, doc: &str) {
        self.groups.retain(|(d, _), _| d != doc);
    }

    /// Forget every part held (a connection ended: what it was in the middle
    /// of is read again by the next fetch).
    pub fn clear(&mut self) {
        self.groups.clear();
    }
}

/// A `vaultFetch` answer's blobs in the order they apply: the snapshot first,
/// then every update, each blob alone. For a picture's document, whose
/// chunks are never sent in parts; a node document is read with
/// [`fetched_units`].
pub fn fetched_entries(fetched: &VaultFetchResponse) -> Vec<(Mark, &str)> {
    let mut out = Vec::with_capacity(fetched.updates.len() + 1);
    if let Some(entry) = &fetched.snapshot {
        out.push((Mark::Through(entry.seq), entry.blob.as_str()));
    }
    for entry in &fetched.updates {
        out.push((Mark::One(entry.seq), entry.blob.as_str()));
    }
    out
}


impl Unit<'_> {
    /// What applying this unit vouches for; `None` for one that cannot apply.
    pub fn mark(&self) -> Option<Mark> {
        match self {
            Unit::Whole { mark, .. } | Unit::Parts { mark, .. } => Some(*mark),
            Unit::Incomplete => None,
        }
    }

    /// The key id the unit's (first) blob names, when nothing here yields
    /// it (see [`DocKeys::key_wanted`]).
    pub fn first_blob(&self) -> Option<&str> {
        match self {
            Unit::Whole { blob, .. } => Some(blob),
            Unit::Parts { parts, .. } => parts.first().map(|(_, b)| *b),
            Unit::Incomplete => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VaultEntry;
    use crate::vault::{DocKeys, Unopened};
    use crate::vault::test_support::parts_fixture;

    #[test]
    fn a_fetch_applies_snapshot_first_and_marks_what_each_entry_vouches_for() {
        let fetched = VaultFetchResponse {
            snapshot: Some(VaultEntry { seq: 5, blob: "s".into(), part: None }),
            snapshot_parts: Vec::new(),
            updates: vec![VaultEntry { seq: 7, blob: "u".into(), part: None }],
            head: 7,
            snapshot_seq: 0,
            keys: None,
            more: false,
            format: None,
        };
        let entries = fetched_entries(&fetched);
        assert_eq!(entries, vec![(Mark::Through(5), "s"), (Mark::One(7), "u")]);
        let mut cursor = VaultCursor::default();
        for (mark, _) in entries {
            mark.apply(&mut cursor);
        }
        assert_eq!(cursor.applied_through(), 5, "6 has not arrived");
    }


    #[test]
    fn a_large_blob_goes_in_parts_and_opens_only_whole() {
        let (store_id, node_id, key_id, scope, key, plain) = parts_fixture(PART_BYTES * 2 + 5);
        assert_eq!(seal_parts(store_id, node_id, key_id, &key, &plain[..10], true).len(), 1, "small: whole");
        assert_eq!(seal_parts(store_id, node_id, key_id, &key, &plain, false).len(), 1, "no parts at a remote that takes none");
        let sealed = seal_parts(store_id, node_id, key_id, &key, &plain, true);
        assert_eq!(sealed.len(), 3);
        let fetched = VaultFetchResponse {
            snapshot: None,
            snapshot_parts: Vec::new(),
            updates: sealed.iter().enumerate().map(|(i, s)| VaultEntry { seq: i as u64 + 4, blob: s.blob.clone(), part: s.part }).collect(),
            head: 6,
            snapshot_seq: 0,
            keys: None,
            more: false,
            format: None,
        };
        let units = fetched_units(&fetched);
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].mark(), Some(Mark::Span(4, 6)));
        let mut keys = DocKeys::default();
        assert_eq!(keys.open_unit(store_id, node_id, &units[0], &scope).unwrap(), plain);
        // A reader that knows nothing of parts (the whole-blob associated
        // data) opens no part of it: it never applies a fragment.
        for s in &sealed {
            assert!(matches!(keys.open(store_id, node_id, &s.blob, &scope), Err(Unopened::Failed(_))));
        }
        // A part is not another index of its group, nor another group's.
        let p0 = sealed[0].part.unwrap();
        assert!(keys.open_part(store_id, node_id, &sealed[0].blob, VaultPart { index: 1, ..p0 }, &scope).is_err());
        assert!(keys.open_part(store_id, node_id, &sealed[0].blob, VaultPart { group: Uuid::new_v4(), ..p0 }, &scope).is_err());
        // Missing a part: incomplete, nothing applies.
        let mut short = fetched.clone();
        short.updates.remove(1);
        assert_eq!(fetched_units(&short), vec![Unit::Incomplete]);
    }

    #[test]
    fn a_snapshot_in_parts_reads_as_one_unit() {
        let (store_id, node_id, key_id, scope, key, plain) = parts_fixture(PART_BYTES + 1);
        let sealed = seal_parts(store_id, node_id, key_id, &key, &plain, true);
        let entries: Vec<VaultEntry> = sealed.iter().map(|s| VaultEntry { seq: 9, blob: s.blob.clone(), part: s.part }).collect();
        let fetched = VaultFetchResponse {
            snapshot: Some(entries[0].clone()),
            snapshot_parts: entries[1..].to_vec(),
            updates: vec![VaultEntry::whole(10, seal(store_id, node_id, key_id, &key, b"after"))],
            head: 10,
            snapshot_seq: 0,
            keys: None,
            more: false,
            format: None,
        };
        let units = fetched_units(&fetched);
        assert_eq!(units.len(), 2);
        assert_eq!(units[0].mark(), Some(Mark::Through(9)));
        let mut keys = DocKeys::default();
        assert_eq!(keys.open_unit(store_id, node_id, &units[0], &scope).unwrap(), plain);
        assert_eq!(keys.open_unit(store_id, node_id, &units[1], &scope).unwrap(), b"after");
        let mut cursor = VaultCursor::default();
        for unit in &units {
            unit.mark().unwrap().apply(&mut cursor);
        }
        assert_eq!(cursor.applied_through(), 10);
    }

    #[test]
    fn live_parts_wait_for_their_group() {
        let (store_id, node_id, key_id, scope, key, plain) = parts_fixture(PART_BYTES * 2 + 1);
        let sealed = seal_parts(store_id, node_id, key_id, &key, &plain, true);
        let mut buffer = PartBuffer::default();
        let doc = node_id.to_string();
        assert!(buffer.take(&doc, 7, sealed[0].part.unwrap(), sealed[0].blob.clone()).is_none());
        assert!(buffer.holds(&doc));
        assert!(buffer.take(&doc, 8, sealed[1].part.unwrap(), sealed[1].blob.clone()).is_none());
        let (mark, parts) = buffer.take(&doc, 9, sealed[2].part.unwrap(), sealed[2].blob.clone()).unwrap();
        assert_eq!(mark, Mark::Span(7, 9));
        assert!(!buffer.holds(&doc));
        let mut keys = DocKeys::default();
        assert_eq!(keys.open_parts(store_id, node_id, parts.iter().map(|(p, b)| (*p, b.as_str())), &scope).unwrap(), plain);
    }
}
