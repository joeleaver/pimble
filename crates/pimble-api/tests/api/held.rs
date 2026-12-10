//! What the API holds (docs/STRUCTURE_INDEX_CONTRACT.md section 6.2): entries
//! for everything it listed or walked, whole documents only for what a
//! caller read whole, at most `DOC_CACHE_CAPACITY` of them, and both brought
//! up to date when a subscription is made again.

use std::time::Duration;

use pimble_api::doc_cache::DOC_CACHE_CAPACITY;
use pimble_api::{Addr, Change};
use pimble_core::NodeId;

use crate::common::{api, heard, stack};

/// A walk and every name and list after it read entries only: no document
/// is decoded or kept for them.
#[tokio::test]
async fn hold_store_holds_entries_only() {
    let s = stack().await;
    let (store, root) = s.service.create_store(s.dir.path().join("work.pimble"), "Work").await.unwrap();
    let folder = s.service.create_node(store, Some(root), "folder", "Projects").await.unwrap();
    for i in 0..5 {
        s.service.create_node(store, Some(folder), "document", format!("Note {i}")).await.unwrap();
    }
    let (api, _) = api(&s).await;
    api.hold_store(store).await.unwrap();
    let row = api.find_store("Work").await.unwrap();
    assert_eq!(api.walk(&row).await.unwrap().len(), 7);
    assert_eq!(api.resolve("Work/Projects/Note 3").await.unwrap().store, store);
    assert_eq!(api.children(Addr::new(store, folder)).await.unwrap().len(), 5);
    let held = api.footprint(store);
    assert_eq!((held.entries, held.documents), (7, 0));
    let _ = { s }.server.stop().await;
}

/// A mount's children are held under the store they live in, the source:
/// the mounting store holds only its own nodes.
#[tokio::test]
async fn mount_entries_are_held_under_the_source() {
    let s = stack().await;
    let (home, home_root) = s.service.create_store(s.dir.path().join("home.pimble"), "Home").await.unwrap();
    let (lib, lib_root) = s.service.create_store(s.dir.path().join("lib.pimble"), "Library").await.unwrap();
    let shelf = s.service.create_node(lib, Some(lib_root), "folder", "Shelf").await.unwrap();
    let books: Vec<NodeId> = [s.service.create_node(lib, Some(shelf), "document", "One").await.unwrap(), s.service.create_node(lib, Some(shelf), "document", "Two").await.unwrap()].into();
    let (mount, _) = s.service.create_mount(home, home_root, lib, shelf, Some("Shelf here".into())).await.unwrap();
    let (api, _) = api(&s).await;

    let (at, listed) = api.listing(Addr::new(home, mount)).await.unwrap();
    assert_eq!(at, lib);
    assert_eq!(listed.iter().map(|e| e.id).collect::<Vec<_>>(), books);
    assert_eq!(listed.iter().map(|e| e.metadata.title.as_str()).collect::<Vec<_>>(), vec!["One", "Two"]);
    assert_eq!(api.footprint(home).entries, 1, "the mount alone");
    assert_eq!(api.footprint(lib).entries, 2, "the books, under their own store");
    // Read again, from what is held.
    let again = api.children(Addr::new(home, mount)).await.unwrap();
    assert!(again.iter().all(|(addr, _)| addr.store == lib));
    let _ = { s }.server.stop().await;
}

/// A subscription that ended is made again at the next read, and the
/// documents held whole are reconciled with what changed meanwhile.
#[tokio::test]
async fn resubscribe_reconciles_cached_documents() {
    let s = stack().await;
    let (store, root) = s.service.create_store(s.dir.path().join("work.pimble"), "Work").await.unwrap();
    let note = s.service.create_node(store, Some(root), "document", "Note").await.unwrap();
    let client = pimble_client::PimbleClient::connect(&s.url).await.unwrap();
    let (backend, counts) = crate::common::counting(client);
    let api = pimble_api::Pimble::new(backend, "test:held");
    let addr = Addr::new(store, note);
    api.edit(addr, |doc, _| doc.append_markdown("Mine").map(drop)).await.unwrap();
    assert_eq!(api.footprint(store).documents, 1);
    api.listen();

    // The connection goes; someone writes while nothing is heard.
    counts.cut();
    s.service.edit_node(store, note, "elsewhere", |doc, _| doc.append_markdown("Written meanwhile").map(drop)).await.unwrap();
    s.service.edit_node(store, note, "elsewhere", |doc, at| doc.set_title("Renamed meanwhile", at)).await.unwrap();

    let read = api.doc(addr).await.unwrap().markdown().unwrap();
    assert!(read.contains("Mine") && read.contains("Written meanwhile"), "{read}");
    assert_eq!(api.node(addr).await.unwrap().metadata.title, "Renamed meanwhile");
    let resynced = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(Change::Resynced { store: s, changed }) = api.next_change().await {
                if s == store {
                    return changed;
                }
            }
        }
    })
    .await
    .expect("the refresh is said");
    assert!(resynced.contains(&note));

    // The new subscription is heard.
    s.service.edit_node(store, note, "elsewhere", |doc, _| doc.append_markdown("After").map(drop)).await.unwrap();
    heard(&api, note).await;
    assert!(api.doc(addr).await.unwrap().markdown().unwrap().contains("After"));
    let _ = { s }.server.stop().await;
}

/// An edit in a store not kept current here (its subscription ended and
/// cannot be made again) starts from the server's copy, never from a copy
/// cached before the subscription ended: the edit sees what was written
/// meanwhile.
#[tokio::test]
async fn an_edit_without_a_subscription_starts_from_the_servers_copy() {
    let s = stack().await;
    let (store, root) = s.service.create_store(s.dir.path().join("work.pimble"), "Work").await.unwrap();
    let note = s.service.create_node(store, Some(root), "document", "Note").await.unwrap();
    let client = pimble_client::PimbleClient::connect(&s.url).await.unwrap();
    let (backend, counts) = crate::common::counting(client);
    let api = pimble_api::Pimble::new(backend, "test:held");
    let addr = Addr::new(store, note);
    api.edit(addr, |doc, _| doc.append_markdown("Mine").map(drop)).await.unwrap();
    assert_eq!(api.footprint(store).documents, 1, "cached");
    api.listen();

    // The connection goes and no subscription can be made again; someone
    // writes meanwhile.
    counts.refuse_subscriptions(true);
    counts.cut();
    s.service.edit_node(store, note, "elsewhere", |doc, _| doc.append_markdown("Written meanwhile").map(drop)).await.unwrap();

    let saw = api
        .edit(addr, |doc, _| {
            let seen = doc.markdown()?.contains("Written meanwhile");
            doc.append_markdown("Mine again")?;
            Ok::<_, pimble_crdt::CrdtError>(seen)
        })
        .await
        .unwrap();
    assert!(saw.value, "the edit started from the server's copy");
    let on_server = s.service.get_node(store, note).await.unwrap();
    let text = pimble_crdt::NodeDoc::load(&on_server.content).unwrap().markdown().unwrap();
    assert_eq!(text.matches("Mine again").count(), 1, "{text}");
    assert!(text.contains("Written meanwhile"), "{text}");
    let _ = { s }.server.stop().await;
}

/// A change heard while a document is being fetched whole, made after the
/// server read it, is merged into the copy that is cached: the next read
/// has it, without anything else syncing the document.
#[tokio::test]
async fn a_change_heard_during_a_fetch_reaches_the_cached_document() {
    let s = stack().await;
    let (store, root) = s.service.create_store(s.dir.path().join("work.pimble"), "Work").await.unwrap();
    let note = s.service.create_node(store, Some(root), "document", "Note").await.unwrap();
    s.service.edit_node(store, note, "elsewhere", |doc, _| doc.append_markdown("First").map(drop)).await.unwrap();
    let client = pimble_client::PimbleClient::connect(&s.url).await.unwrap();
    let (backend, counts) = crate::common::counting(client);
    let api = pimble_api::Pimble::new(backend, "test:held");
    let addr = Addr::new(store, note);
    api.hold_store(store).await.unwrap();
    api.listen();

    let (fetched, go) = counts.hold_next_fetch();
    let read = api.doc(addr);
    let meanwhile = async {
        fetched.await.expect("the fetch is answered");
        // Written after the server answered the fetch, and heard before the
        // fetched copy is cached.
        s.service.edit_node(store, note, "elsewhere", |doc, _| doc.append_markdown("Written during the fetch").map(drop)).await.unwrap();
        heard(&api, note).await;
        go.send(()).unwrap();
    };
    let (first, ()) = futures::join!(read, meanwhile);
    assert!(first.unwrap().markdown().unwrap().contains("Written during the fetch"), "the read that fetched has it");
    assert_eq!(api.footprint(store).documents, 1);
    let fetches = counts.fetches();
    let again = api.doc(addr).await.unwrap().markdown().unwrap();
    assert!(again.contains("First") && again.contains("Written during the fetch"), "{again}");
    assert_eq!(counts.fetches(), fetches, "read from the cache");
    let _ = { s }.server.stop().await;
}

/// A store held whole keeps its tombstones across a resubscribe: the
/// refresh is `allEntries`, which answers them, and they are not live
/// children.
#[tokio::test]
async fn all_entries_keeps_tombstones() {
    let s = stack().await;
    let (store, root) = s.service.create_store(s.dir.path().join("work.pimble"), "Work").await.unwrap();
    let gone = s.service.create_node(store, Some(root), "document", "Gone").await.unwrap();
    let kept = s.service.create_node(store, Some(root), "document", "Kept").await.unwrap();
    let client = pimble_client::PimbleClient::connect(&s.url).await.unwrap();
    let (backend, counts) = crate::common::counting(client);
    let api = pimble_api::Pimble::new(backend, "test:held");
    api.hold_store(store).await.unwrap();
    assert_eq!(api.footprint(store).entries, 3);

    s.service.delete_node(store, gone).await.unwrap();
    heard(&api, gone).await;
    assert_eq!(api.footprint(store).entries, 3, "the tombstone is held");
    assert_eq!(api.live_children(Addr::new(store, root)), vec![kept]);

    counts.cut();
    api.hold_store(store).await.unwrap();
    assert_eq!(api.footprint(store).entries, 3, "and kept by the refresh");
    assert_eq!(api.live_children(Addr::new(store, root)), vec![kept]);
    let listed: Vec<NodeId> = api.children(Addr::new(store, root)).await.unwrap().into_iter().map(|(a, _)| a.node).collect();
    assert_eq!(listed, vec![kept]);
    let _ = { s }.server.stop().await;
}

/// However many documents are read whole, at most `DOC_CACHE_CAPACITY` stay
/// decoded; their entries all stay.
#[tokio::test]
async fn reading_many_documents_keeps_the_cache_bounded() {
    let s = stack().await;
    let (store, root) = s.service.create_store(s.dir.path().join("work.pimble"), "Work").await.unwrap();
    let many = DOC_CACHE_CAPACITY + 6;
    for i in 0..many {
        s.service.create_node(store, Some(root), "document", format!("Note {i}")).await.unwrap();
    }
    let (api, _) = api(&s).await;
    let row = api.find_store("Work").await.unwrap();
    let walked = api.walk(&row).await.unwrap();
    assert_eq!(walked.len(), many + 1);
    for w in &walked {
        api.doc(w.addr).await.unwrap();
        assert!(api.footprint(store).documents <= DOC_CACHE_CAPACITY);
    }
    let held = api.footprint(store);
    assert_eq!((held.entries, held.documents), (many + 1, DOC_CACHE_CAPACITY));
    let _ = { s }.server.stop().await;
}
