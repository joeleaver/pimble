//! Entries and a share's reach (docs/STRUCTURE_INDEX_CONTRACT.md sections 7
//! and 8): `listEntries`, `getEntries` and `allEntries` answer a scoped
//! member what `getChildren` and `getNodes` would, `matchNodes` finds only
//! in the share, and nothing outside it is answered.

use super::*;

#[tokio::test]
async fn entries_respect_reach() {
    let env = spawn_env().await;
    let path = env.h_stores_dir.join(format!("{}.pimble", Uuid::new_v4()));
    let (store_id, root) = env.h_admin.create_store_with(&path, "Allotment", StoreKind::Plain, None).await.unwrap();
    let shared = env.h_admin.create_node(store_id, Some(root), "folder", "Shared").await.unwrap();
    let inside = env.h_admin.create_node(store_id, Some(shared), "document", "Inside").await.unwrap();
    let gone = env.h_admin.create_node(store_id, Some(shared), "document", "Gone").await.unwrap();
    let outside = env.h_admin.create_node(store_id, Some(root), "document", "Outside").await.unwrap();
    env.h_admin.delete_node(store_id, gone).await.unwrap();

    // Bob reads the shared folder and nothing else of the store.
    let (token, url) = {
        let s = env.stub.inner.lock().unwrap();
        let mut claim = serde_json::Map::new();
        claim.insert(store_id.to_string(), serde_json::json!({ "roots": { (shared.to_string()): "reader" } }));
        (make_jwt(&s.signing_key, &s.kid, &s.issuer, "bob-user", BOB.0, &claim), s.h_rpc_url.clone())
    };
    let bob = PimbleClient::connect_with_auth(&url, &pimble_core::AuthMethod::Bearer { token }).await.expect("a scoped token connects");
    let ids = |entries: &[pimble_core::NodeEntry]| entries.iter().map(|e| e.id).collect::<Vec<_>>();
    let refused = |result: Result<pimble_rpc::EntriesResponse, pimble_client::ClientError>, what: &str| {
        let message = result.expect_err(what).to_string();
        assert!(message.contains("no grant"), "{what}: {message}");
    };

    // listEntries: the share's live children, each judged as Bob may use it.
    let listed = bob.list_entries(store_id, shared).await.unwrap();
    assert_eq!(ids(&listed.entries), vec![inside]);
    assert!(listed.entries.iter().all(|e| e.judged.as_ref().is_some_and(|j| j.access == StoreAccess::Read)));
    let (_, children) = bob.get_children(store_id, shared).await.unwrap();
    assert_eq!(children.iter().map(|n| n.id).collect::<Vec<_>>(), ids(&listed.entries), "what getChildren answers");
    refused(bob.list_entries(store_id, root).await, "the store root's children");
    refused(bob.list_entries(store_id, outside).await, "a node outside the share");

    // getEntries: what is named and in reach; a tombstone in the share only when asked.
    let named = bob.get_entries(store_id, vec![outside, inside, root, gone], false).await.unwrap();
    assert_eq!(ids(&named.entries), vec![inside]);
    let named = bob.get_entries(store_id, vec![outside, inside, root, gone], true).await.unwrap();
    assert_eq!(ids(&named.entries), vec![inside, gone]);

    // allEntries: the share, tombstones included, and nothing of the rest.
    let all = bob.all_entries(store_id).await.unwrap();
    let mut held = ids(&all.entries);
    held.sort();
    let mut expected = vec![shared, inside, gone];
    expected.sort();
    assert_eq!(held, expected);
    assert!(all.entries.iter().all(|e| e.judged.as_ref().is_some_and(|j| j.access == StoreAccess::Read)));

    // matchNodes: from the share's root, nothing outside it, and a store
    // Bob may not read is not looked in (nor refused: a match that looks
    // everywhere still finds what it may).
    let other_path = env.h_stores_dir.join(format!("{}.pimble", Uuid::new_v4()));
    let (other, other_root) = env.h_admin.create_store_with(&other_path, "Not Bob's", StoreKind::Plain, None).await.unwrap();
    let private = env.h_admin.create_node(other, Some(other_root), "document", "Private").await.unwrap();
    let documents = pimble_core::metanode::Source {
        query: pimble_core::metanode::Query::Match {
            within: None,
            all: vec![pimble_core::metanode::Condition::Type { node_type: "document".into() }],
            order: Default::default(),
            descending: false,
            limit: 50,
        },
        ..Default::default()
    };
    let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
    let match_in = |stores: Vec<pimble_rpc::MatchPlace>| pimble_rpc::MatchNodesRequest { stores, source: documents.clone(), skip: Vec::new(), today };
    let place = |store_id, under| pimble_rpc::MatchPlace { store_id, under };
    let found = |answer: &pimble_rpc::MatchNodesResponse| answer.hits.iter().map(|h| (h.store_id, h.entry.id)).collect::<Vec<_>>();
    let scanned = |answer: &pimble_rpc::MatchNodesResponse| answer.scanned.iter().map(|s| s.store_id).collect::<Vec<_>>();

    let bobs = bob.match_nodes(match_in(vec![place(store_id, None), place(other, None)])).await.unwrap();
    assert_eq!(found(&bobs), vec![(store_id, inside)], "the share's live documents, nothing outside it");
    assert_eq!(scanned(&bobs), vec![store_id], "a store Bob may not read is not looked in");
    assert!(bobs.hits.iter().all(|h| h.entry.judged.as_ref().is_some_and(|j| j.access == StoreAccess::Read)));
    let from_shared = bob.match_nodes(match_in(vec![place(store_id, Some(shared))])).await.unwrap();
    assert_eq!(found(&from_shared), vec![(store_id, inside)]);
    let from_root = bob.match_nodes(match_in(vec![place(store_id, Some(root))])).await.unwrap();
    assert_eq!(found(&from_root), Vec::new(), "under a node Bob may not read, nothing");
    let theirs = env.h_admin.match_nodes(match_in(vec![place(store_id, None), place(other, None)])).await.unwrap();
    let mut whole = found(&theirs);
    whole.sort();
    let mut expected = vec![(store_id, inside), (store_id, outside), (other, private)];
    expected.sort();
    assert_eq!(whole, expected, "the operator finds in the whole of both stores");
    assert_eq!(scanned(&theirs), vec![store_id, other]);

    // The operator reads the whole store, in full.
    let whole = env.h_admin.all_entries(store_id).await.unwrap();
    assert_eq!(whole.entries.len(), 5);
    assert!(whole.entries.iter().all(|e| e.judged.as_ref().is_some_and(|j| j.access == StoreAccess::Full)));
}
