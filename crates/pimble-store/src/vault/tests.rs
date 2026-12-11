use super::*;
use pimble_host::disk::testfs as tfs;

/// A fetch of whole blobs only, as tuples.
fn flat(fetched: Fetched) -> (Option<(u64, Vec<u8>)>, Vec<(u64, Vec<u8>)>, u64) {
    (
        fetched.snapshot.map(|s| (s.seq, s.blobs.concat())),
        fetched.updates.into_iter().map(|e| (e.seq, e.blob)).collect(),
        fetched.head,
    )
}

fn part(index: u32, count: u32, group: Uuid) -> PartMeta {
    PartMeta { index, count, group }
}

/// An append in parts lands only with its last part, as consecutive
/// entries marked as one group, survives a reopen, and a fetch that
/// would start inside it starts at its first part.
#[tokio::test]
async fn an_append_in_parts_lands_whole_with_its_last_part() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.pimble");
    let group = Uuid::new_v4();
    {
        let mut store = VaultStore::create(&path, "V", None).await.unwrap();
        store.append("doc", b"before".to_vec()).await.unwrap();
        assert_eq!(store.append_part("doc", part(0, 3, group), b"p0".to_vec()).await.unwrap(), PartAppended::Held);
        assert!(!store.completes_group("doc", part(2, 3, group)), "part 1 has not come");
        assert_eq!(store.append_part("doc", part(1, 3, group), b"p1".to_vec()).await.unwrap(), PartAppended::Held);
        // Another client's append lands between the parts: the group still
        // goes in consecutively.
        assert_eq!(store.append("doc", b"between".to_vec()).await.unwrap(), 2);
        assert_eq!(flat(store.fetch("doc", 0).await.unwrap()).2, 2, "nothing of the group is in the log yet");
        assert!(store.completes_group("doc", part(2, 3, group)));
        let PartAppended::Landed(landed) = store.append_part("doc", part(2, 3, group), b"p2".to_vec()).await.unwrap() else { panic!("the last part lands the group") };
        assert_eq!(landed.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![3, 4, 5]);
    }
    let store = VaultStore::open(&path).await.unwrap();
    let fetched = store.fetch("doc", 0).await.unwrap();
    assert_eq!(fetched.head, 5);
    let parts: Vec<_> = fetched.updates.iter().filter_map(|e| e.part).collect();
    assert_eq!(parts, vec![part(0, 3, group), part(1, 3, group), part(2, 3, group)]);
    assert_eq!(fetched.updates[2].blob, b"p0");
    // Asked from inside the group: from its first part.
    let fetched = store.fetch("doc", 4).await.unwrap();
    assert_eq!(fetched.updates.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![3, 4, 5]);
    let (log, snapshot) = store.sizes("doc");
    assert!(log > 0 && snapshot == 0);
}

/// Parts out of order, or of a group never started, are refused; a part
/// 0 starts a group over.
#[tokio::test]
async fn parts_out_of_order_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = VaultStore::create(dir.path().join("v.pimble"), "V", None).await.unwrap();
    let group = Uuid::new_v4();
    assert!(matches!(store.append_part("doc", part(1, 2, group), b"x".to_vec()).await, Err(StoreError::InvalidOperation(_))));
    store.append_part("doc", part(0, 3, group), b"a".to_vec()).await.unwrap();
    assert!(matches!(store.append_part("doc", part(2, 3, group), b"c".to_vec()).await, Err(StoreError::InvalidOperation(_))));
    // Started over.
    store.append_part("doc", part(0, 2, group), b"a".to_vec()).await.unwrap();
    assert!(matches!(store.append_part("doc", part(1, 2, group), b"b".to_vec()).await.unwrap(), PartAppended::Landed(_)));
}

/// A snapshot in parts replaces the held one only when its last part
/// arrives: one cut short leaves the whole one standing.
#[tokio::test]
async fn a_half_uploaded_snapshot_never_replaces_a_whole_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.pimble");
    let mut store = VaultStore::create(&path, "V", None).await.unwrap();
    for i in 0..6u8 {
        store.append("doc", vec![i]).await.unwrap();
    }
    store.snapshot("doc", 2, b"whole".to_vec()).await.unwrap();
    let group = Uuid::new_v4();
    assert!(!store.snapshot_part("doc", 5, part(0, 2, group), b"half".to_vec()).await.unwrap());
    let fetched = store.fetch("doc", 0).await.unwrap();
    assert_eq!(fetched.snapshot.as_ref().map(|s| s.seq), Some(2), "the whole one stands");
    assert_eq!(fetched.updates.len(), 4);
    // Beyond the head is refused at the first part.
    assert!(store.snapshot_part("doc", 9, part(0, 2, Uuid::new_v4()), b"x".to_vec()).await.is_err());
    // Finished: replaces it, drops the log it covers, survives a reopen.
    assert!(store.snapshot_part("doc", 5, part(1, 2, group), b"-and-half".to_vec()).await.unwrap());
    drop(store);
    let store = VaultStore::open(&path).await.unwrap();
    let fetched = store.fetch("doc", 0).await.unwrap();
    let snapshot = fetched.snapshot.unwrap();
    assert_eq!((snapshot.seq, snapshot.group), (5, Some(group)));
    assert_eq!(snapshot.blobs, vec![b"half".to_vec(), b"-and-half".to_vec()]);
    assert_eq!(fetched.updates.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![6]);
    assert_eq!(store.sizes("doc").1, 13);
    // A snapshot in parts not newer than the held one is taken and dropped.
    let mut store = store;
    let older = Uuid::new_v4();
    assert!(!store.snapshot_part("doc", 4, part(0, 2, older), b"o".to_vec()).await.unwrap());
    assert!(!store.snapshot_part("doc", 4, part(1, 2, older), b"o".to_vec()).await.unwrap());
    assert_eq!(store.fetch("doc", 0).await.unwrap().snapshot.unwrap().seq, 5);
}

/// A log whose tail is a group cut short loses that tail at open.
#[tokio::test]
async fn a_group_cut_short_by_a_crash_is_dropped_at_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.pimble");
    let group = Uuid::new_v4();
    {
        let mut store = VaultStore::create(&path, "V", None).await.unwrap();
        store.append("doc", b"one".to_vec()).await.unwrap();
    }
    let log_path = path.join("vault").join("doc").join("log");
    let mut bytes = tfs::read(&log_path).unwrap();
    bytes.extend_from_slice(&LogEntryMeta::record(2, Some(part(0, 2, group)), b"first half"));
    tfs::write(&log_path, &bytes).unwrap();
    let mut store = VaultStore::open(&path).await.unwrap();
    assert_eq!(flat(store.fetch("doc", 0).await.unwrap()), (None, vec![(1, b"one".to_vec())], 1));
    assert_eq!(store.append("doc", b"two".to_vec()).await.unwrap(), 2, "the number is handed out again");
}

/// Every limit applies per part: a group larger than one blob's limit
/// goes through in parts under it; the log limit stops a group at the
/// part that would overflow it.
#[tokio::test]
async fn limits_apply_per_part() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = VaultStore::create(dir.path().join("v.pimble"), "V", None).await.unwrap();
    // The limits are process-wide: these are the ones
    // `append_refuses_an_oversized_blob` sets, which every test here
    // satisfies.
    set_limits_for_tests(4 * 1024 * 1024, 64 * 1024 * 1024);
    let mib = 1024 * 1024;
    let group = Uuid::new_v4();
    store.append_part("doc", part(0, 2, group), vec![1u8; 3 * mib]).await.unwrap();
    let landed = store.append_part("doc", part(1, 2, group), vec![2u8; 3 * mib]).await.unwrap();
    assert!(matches!(landed, PartAppended::Landed(entries) if entries.len() == 2), "6 MiB in parts under a 4 MiB blob limit");
    assert!(matches!(store.append_part("doc", part(0, 2, Uuid::new_v4()), vec![0u8; 5 * mib]).await, Err(StoreError::VaultBlobTooLarge { .. })), "but no part over it");
    let big = Uuid::new_v4();
    let mut refused = None;
    for index in 0..30u32 {
        if let Err(e) = store.append_part("doc", part(index, 30, big), vec![3u8; 3 * mib]).await {
            refused = Some((index, e));
            break;
        }
    }
    let (index, e) = refused.expect("a 90 MiB group does not fit a 64 MiB log");
    assert!(matches!(e, StoreError::VaultSnapshotRequired));
    assert!(index > 10 && index < 30, "refused at the part that overflows, not before ({index})");
    assert!(!store.completes_group("doc", part(29, 30, big)), "and the group is let go");
    assert_eq!(store.fetch("doc", 0).await.unwrap().updates.len(), 2);
}

#[tokio::test]
async fn append_and_fetch_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = VaultStore::create(dir.path().join("v.pimble"), "V", None).await.unwrap();

    let seq1 = store.append("tree", b"one".to_vec()).await.unwrap();
    let seq2 = store.append("tree", b"two".to_vec()).await.unwrap();
    assert_eq!((seq1, seq2), (1, 2));

    let (snapshot, updates, head) = flat(store.fetch("tree", 0).await.unwrap());
    assert!(snapshot.is_none());
    assert_eq!(updates, vec![(1, b"one".to_vec()), (2, b"two".to_vec())]);
    assert_eq!(head, 2);

    let (_, updates, _) = flat(store.fetch("tree", 1).await.unwrap());
    assert_eq!(updates, vec![(2, b"two".to_vec())]);
}

#[tokio::test]
async fn snapshot_drops_old_entries_and_survives_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.pimble");
    let store_id;
    {
        let mut store = VaultStore::create(&path, "V", None).await.unwrap();
        store_id = store.id;
        store.append("tree", b"one".to_vec()).await.unwrap();
        store.append("tree", b"two".to_vec()).await.unwrap();
        store.append("tree", b"three".to_vec()).await.unwrap();
        store.snapshot("tree", 2, b"snap-of-one-two".to_vec()).await.unwrap();

        let (snapshot, updates, head) = flat(store.fetch("tree", 0).await.unwrap());
        assert_eq!(snapshot, Some((2, b"snap-of-one-two".to_vec())));
        assert_eq!(updates, vec![(3, b"three".to_vec())]);
        assert_eq!(head, 3);
    }

    let store = VaultStore::open(&path).await.unwrap();
    assert_eq!(store.id, store_id);
    let (snapshot, updates, head) = flat(store.fetch("tree", 0).await.unwrap());
    assert_eq!(snapshot, Some((2, b"snap-of-one-two".to_vec())));
    assert_eq!(updates, vec![(3, b"three".to_vec())]);
    assert_eq!(head, 3);
}

#[tokio::test]
async fn a_snapshot_not_newer_than_the_held_one_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = VaultStore::create(dir.path().join("v.pimble"), "V", None).await.unwrap();
    for i in 0..6u8 {
        store.append("doc", vec![i]).await.unwrap();
    }
    store.snapshot("doc", 4, b"newer".to_vec()).await.unwrap();
    // A slower device, whose state is older, arrives second.
    store.snapshot("doc", 2, b"older".to_vec()).await.unwrap();
    store.snapshot("doc", 4, b"same seq, other device".to_vec()).await.unwrap();

    let (snapshot, updates, head) = flat(store.fetch("doc", 0).await.unwrap());
    assert_eq!(snapshot, Some((4, b"newer".to_vec())));
    assert_eq!(updates.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(), vec![5, 6]);
    assert_eq!(head, 6);
}

#[tokio::test]
async fn snapshot_refuses_upto_seq_beyond_head() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = VaultStore::create(dir.path().join("v.pimble"), "V", None).await.unwrap();
    store.append("tree", b"one".to_vec()).await.unwrap();

    let err = store.snapshot("tree", 5, b"nope".to_vec()).await.unwrap_err();
    assert!(matches!(err, StoreError::InvalidOperation(_)));
}

#[tokio::test]
async fn append_refuses_an_oversized_blob() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = VaultStore::create(dir.path().join("v.pimble"), "V", None).await.unwrap();
    set_limits_for_tests(4 * 1024 * 1024, 64 * 1024 * 1024);
    let big = vec![0u8; 4 * 1024 * 1024 + 1];
    let err = store.append("tree", big).await.unwrap_err();
    assert!(matches!(err, StoreError::VaultBlobTooLarge { .. }));
}

#[tokio::test]
async fn a_truncated_trailing_log_record_is_dropped_at_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.pimble");
    {
        let mut store = VaultStore::create(&path, "V", None).await.unwrap();
        store.append("tree", b"one".to_vec()).await.unwrap();
    }

    // Simulate a crash mid-write: append a truncated record's header (a
    // seq/len with no, or partial, blob bytes) directly to the log file.
    let log_path = path.join("vault").join("tree").join("log");
    let mut bytes = tfs::read(&log_path).unwrap();
    bytes.extend_from_slice(&2u64.to_le_bytes());
    bytes.extend_from_slice(&100u32.to_le_bytes()); // claims 100 bytes of blob
    bytes.extend_from_slice(b"short"); // far fewer than declared
    tfs::write(&log_path, &bytes).unwrap();

    let store = VaultStore::open(&path).await.unwrap();
    let (_, updates, head) = flat(store.fetch("tree", 0).await.unwrap());
    assert_eq!(updates, vec![(1, b"one".to_vec())], "the truncated record must be dropped, not the good one before it");
    assert_eq!(head, 1);

    // And the log file on disk was rewritten without the truncated tail.
    let rewritten = tfs::read(&log_path).unwrap();
    assert!(rewritten.len() < bytes.len());
}

#[tokio::test]
async fn create_with_a_chosen_id_uses_it() {
    let dir = tempfile::tempdir().unwrap();
    let id = StoreId::new();
    let store = VaultStore::create(dir.path().join("v.pimble"), "V", Some(id)).await.unwrap();
    assert_eq!(store.id, id);
    assert_eq!(store.manifest().id, id);
}

/// The discussion set (docs/DISCUSSIONS_CONTRACT.md section 7) only grows
/// and survives a reopen.
#[tokio::test]
async fn the_discussion_set_grows_and_persists() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("d.pimble");
    let (d, host, other_host) = (NodeId::new(), NodeId::new(), NodeId::new());
    {
        let mut store = VaultStore::create(&path, "D", None).await.unwrap();
        assert!(!store.is_discussion(d));
        assert!(store.add_discussions([(d, host)]).await.unwrap());
        assert!(!store.add_discussions([(d, other_host)]).await.unwrap(), "a host never changes");
        assert!(store.is_discussion(d));
    }
    let store = VaultStore::open(&path).await.unwrap();
    assert!(store.is_discussion(d));
}

/// Scope sets (docs/NODE_DOCUMENT_CONTRACT.md section 5) survive a reopen,
/// a root is in its own scope whether listed or not, and a scoped member's
/// create joins exactly the scopes whose set holds the parent.
#[tokio::test]
async fn scopes_persist_and_extend_where_the_parent_is() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.pimble");
    let (r1, r2, a, b, c) = (NodeId::new(), NodeId::new(), NodeId::new(), NodeId::new(), NodeId::new());
    {
        let mut store = VaultStore::create(&path, "V", None).await.unwrap();
        store.set_scope(r1, [a]).await.unwrap();
        store.set_scope(r2, [b]).await.unwrap();
        assert_eq!(store.scope_union(&[r1]), [r1, a].into_iter().collect());
        assert_eq!(store.scope_union(&[r1, r2]), [r1, r2, a, b].into_iter().collect());
        assert_eq!(store.scope_union(&[NodeId::new()]).len(), 1, "an unpublished root reaches only itself");

        // `c` created under `a`: joins r1's scope, not r2's.
        assert!(store.extend_scopes(&[r1, r2], a, c).await.unwrap());
        assert!(store.scope_union(&[r1]).contains(&c));
        assert!(!store.scope_union(&[r2]).contains(&c));
        // A parent in no scope of the member's changes nothing.
        assert!(!store.extend_scopes(&[r2], a, NodeId::new()).await.unwrap());
    }
    let mut store = VaultStore::open(&path).await.unwrap();
    assert_eq!(store.scope_union(&[r1, r2]), [r1, r2, a, b, c].into_iter().collect());
    store.remove_scope(r2).await.unwrap();
    assert_eq!(store.scopes().len(), 1);
    let store = VaultStore::open(&path).await.unwrap();
    assert_eq!(store.scopes().len(), 1);
}

/// A member's create outlives a publish from an owner's device that has
/// not seen the new document yet, and is the owner's to remove once a
/// publish has named it; a root nobody has published for still takes
/// its members' creates.
#[tokio::test]
async fn a_members_create_stays_in_scope_until_a_publish_has_named_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.pimble");
    let (root, a, created, unpublished_root, under_it) = (NodeId::new(), NodeId::new(), NodeId::new(), NodeId::new(), NodeId::new());
    let mut store = VaultStore::create(&path, "V", None).await.unwrap();
    store.set_scope(root, [a]).await.unwrap();
    assert!(store.extend_scopes(&[root], a, created).await.unwrap());

    // A stale publish (the owner's device has not pulled `created`).
    store.set_scope(root, [a]).await.unwrap();
    assert!(store.scope_union(&[root]).contains(&created), "not dropped by a publish that never knew it");
    let store = VaultStore::open(&path).await.unwrap();
    assert!(store.scope_union(&[root]).contains(&created), "and it survives a restart");
    let listed: HashSet<NodeId> = store.scopes().into_iter().find(|(r, _)| *r == root).unwrap().1.into_iter().collect();
    assert_eq!(listed, [a, created].into_iter().collect());

    // A publish that names it confirms it; the next one without it is
    // the owner moving it out.
    let mut store = store;
    store.set_scope(root, [a, created]).await.unwrap();
    store.set_scope(root, [a]).await.unwrap();
    assert!(!store.scope_union(&[root]).contains(&created));

    assert!(store.extend_scopes(&[unpublished_root], unpublished_root, under_it).await.unwrap());
    assert_eq!(store.scope_union(&[unpublished_root]), [unpublished_root, under_it].into_iter().collect());
    store.remove_scope(unpublished_root).await.unwrap();
    assert_eq!(store.scope_union(&[unpublished_root]).len(), 1);
}

/// A document's keys record is kept as the text it arrived as, listed by
/// its `dek_id`, and can precede the document's first blob.
#[tokio::test]
async fn doc_keys_round_trip_and_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.pimble");
    let dek_id = Uuid::new_v4();
    let json = format!(r#"{{"dek_id":"{dek_id}","wraps":[]}}"#);
    {
        let mut store = VaultStore::create(&path, "V", None).await.unwrap();
        assert!(matches!(store.set_doc_keys("doc", "{}".into()).await, Err(StoreError::InvalidOperation(_))));
        store.set_doc_keys("doc", json.clone()).await.unwrap();
        assert!(store.has_doc("doc"));
        assert_eq!(store.doc_keys("doc").unwrap().json, json);
        let (_, _, head) = flat(store.fetch("doc", 0).await.unwrap());
        assert_eq!(head, 0, "keys are not a log entry");
    }
    let store = VaultStore::open(&path).await.unwrap();
    let listed = store.list_docs();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].dek_id, Some(dek_id));
    assert_eq!(store.doc_keys("doc").unwrap().dek_id, dek_id);
    assert!(store.doc_keys("other").is_none());
}

/// A device's report is kept per document and overwritten by its next;
/// it survives a reopen; a document with no log takes none; a report over
/// the limit is refused; past the most devices, the oldest report goes.
#[tokio::test]
async fn state_reports_are_one_slot_per_device_beside_the_log() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.pimble");
    let at = |secs: i64| DateTime::<Utc>::from_timestamp(1_800_000_000 + secs, 0).unwrap();
    {
        let mut store = VaultStore::create(&path, "V", None).await.unwrap();
        assert!(store.set_report("doc", "dev-a", b"r".to_vec(), at(0), None).await.is_err(), "no log, no report");
        assert!(!store.has_doc("doc"), "a refused report brings no document into being");
        store.append("doc", b"blob".to_vec()).await.unwrap();
        store.set_report("doc", "dev-a", b"first".to_vec(), at(1), Some("acct-a".into())).await.unwrap();
        store.set_report("doc", "dev-b", b"bee".to_vec(), at(2), Some("acct-b".into())).await.unwrap();
        store.set_report("doc", "dev-a", b"second".to_vec(), at(3), None).await.unwrap();
        assert!(store.set_report("doc", "dev-c", vec![0u8; MAX_REPORT_BYTES + 1], at(4), None).await.is_err(), "over the limit");
        assert!(store.set_report("doc", "", b"x".to_vec(), at(4), None).await.is_err(), "a device id is required");
    }
    let mut store = VaultStore::open(&path).await.unwrap();
    let mut reports = store.reports("doc");
    reports.sort_by(|a, b| a.device.cmp(&b.device));
    assert_eq!(reports.iter().map(|r| (r.device.as_str(), r.blob.as_slice(), r.at)).collect::<Vec<_>>(), vec![("dev-a", &b"second"[..], at(3)), ("dev-b", &b"bee"[..], at(2))]);
    assert_eq!(reports[1].account.as_deref(), Some("acct-b"), "the sender's account is kept with its report");
    assert_eq!(store.list_docs().len(), 1);

    for i in 0..MAX_REPORTS_PER_DOC as i64 {
        store.set_report("doc", &format!("dev-{i:02}"), b"x".to_vec(), at(10 + i), None).await.unwrap();
    }
    let devices: HashSet<String> = store.reports("doc").into_iter().map(|r| r.device).collect();
    assert_eq!(devices.len(), MAX_REPORTS_PER_DOC);
    assert!(!devices.contains("dev-b") && !devices.contains("dev-a"), "the oldest reports went first");
    assert!(devices.contains("dev-00"));
}

/// docs/FORMAT_GATE_CONTRACT.md section 3: an append by a newer writer
/// raises the hosted manifest's format, on disk, and nothing lowers it.
#[tokio::test]
async fn raising_the_format_is_written_and_never_lowered() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v.pimble");
    let mut store = VaultStore::create(&path, "V", None).await.unwrap();
    assert!(!store.raise_format(1).await.unwrap());
    assert!(store.raise_format(2).await.unwrap());
    assert!(!store.raise_format(1).await.unwrap());
    drop(store);
    let store = VaultStore::open(&path).await.unwrap();
    assert_eq!((store.manifest().format, store.manifest().version), (2, StoreManifest::GATED_VERSION));
}
