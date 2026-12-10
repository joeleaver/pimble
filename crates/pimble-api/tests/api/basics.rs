//! Naming, walks, the one write, a subscription made again, links followed
//! where nodes went, creation under mounts, and a reader's refusals.

use std::time::Duration;

use pimble_api::{recipes, Addr, ApiError, Change, Pimble};
use pimble_client::PimbleClient;
use pimble_core::{AuthMethod, Place};
use pimble_rpc::{AgentGrant, AgentRole};

use crate::common::{stack, counting, api, heard};

#[tokio::test]
async fn names_paths_and_ambiguity() {
    let s = stack().await;
    let (store, root) = s.service.create_store(s.dir.path().join("family.pimble"), "Family").await.unwrap();
    let home = s.service.create_node(store, Some(root), "folder", "Home").await.unwrap();
    let work = s.service.create_node(store, Some(root), "folder", "Work").await.unwrap();
    let home_budget = s.service.create_node(store, Some(home), "document", "Budget").await.unwrap();
    let work_budget = s.service.create_node(store, Some(work), "document", "Budget").await.unwrap();
    let (api, _) = api(&s).await;

    // From the store's name, a link, an id, and from anywhere.
    assert_eq!(api.resolve("Family/Home/Budget").await.unwrap(), Addr::new(store, home_budget));
    assert_eq!(api.resolve(&Addr::new(store, work_budget).link()).await.unwrap(), Addr::new(store, work_budget));
    assert_eq!(api.resolve(&work_budget.to_string()).await.unwrap(), Addr::new(store, work_budget));
    assert_eq!(api.resolve("Work/Budget").await.unwrap(), Addr::new(store, work_budget));
    assert_eq!(api.resolve("family/WORK/budget").await.unwrap(), Addr::new(store, work_budget));
    // A name that answers to several is listed, never guessed.
    match api.resolve("Budget").await {
        Err(ApiError::Ambiguous { candidates, sentence }) => {
            assert_eq!(candidates.len(), 2, "{sentence}");
            assert!(sentence.contains("Family/Home/Budget") && sentence.contains("Family/Work/Budget"), "{sentence}");
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(api.resolve("Family/Nowhere").await, Err(ApiError::NotFound { .. })));
    assert!(matches!(api.resolve("Nowhere/Budget").await, Err(ApiError::NotFound { .. })));

    assert_eq!(api.path(Addr::new(store, home_budget)).await, "Family/Home/Budget");
    assert_eq!(api.short_name(Addr::new(store, home_budget)).await, "Home/Budget");
    assert_eq!(api.ancestors(Addr::new(store, home_budget)).await.unwrap(), vec![Addr::new(store, home), Addr::new(store, root)]);
    let _ = { s }.server.stop().await;
}

#[tokio::test]
async fn walks_are_lookups_once_a_store_is_held() {
    let s = stack().await;
    let (store, root) = s.service.create_store(s.dir.path().join("work.pimble"), "Work").await.unwrap();
    let folder = s.service.create_node(store, Some(root), "folder", "Projects").await.unwrap();
    for i in 0..5 {
        s.service.create_node(store, Some(folder), "document", format!("Note {i}")).await.unwrap();
    }
    let (api, counts) = api(&s).await;
    let row = api.find_store("Work").await.unwrap();
    let first = api.walk(&row).await.unwrap();
    assert_eq!(first.len(), 7);
    assert!(first.iter().any(|w| w.path == "Work/Projects/Note 3"));
    let asked = counts.fetches();
    let again = api.walk(&row).await.unwrap();
    assert_eq!(again.len(), 7);
    assert_eq!(counts.fetches(), asked, "a second walk asks the server for nothing");

    // A node made elsewhere is heard of and held, and the next walk has it.
    let made = s.service.create_node(store, Some(folder), "document", "Made elsewhere").await.unwrap();
    heard(&api, made).await;
    let after = api.walk(&row).await.unwrap();
    assert!(after.iter().any(|w| w.addr.node == made && w.path == "Work/Projects/Made elsewhere"));
    assert_eq!(counts.fetches(), asked);
    let _ = { s }.server.stop().await;
}

#[tokio::test]
async fn the_one_write_and_documents_kept_current() {
    let s = stack().await;
    let (store, root) = s.service.create_store(s.dir.path().join("work.pimble"), "Work").await.unwrap();
    let (api, counts) = api(&s).await;

    // A recipe: the node and its first content in one create.
    let addr = api.create(Addr::new(store, root), Place::Last, recipes::document("Plans", Some("# Plans\n\nFirst")).unwrap()).await.unwrap();
    let node = api.node(addr).await.unwrap();
    assert_eq!(node.metadata.title, "Plans");
    assert_eq!(node.metadata.custom.get(pimble_core::custom_keys::EXPLICIT_TITLE), Some(&serde_json::json!(true)));
    assert_eq!(api.doc(addr).await.unwrap().markdown().unwrap().trim_end(), "# Plans\n\nFirst");

    let edited = api.edit(addr, |doc, _| doc.append_markdown("Second").map(drop)).await.unwrap();
    assert!(edited.changed && edited.caret.is_some());
    let server = s.service.get_node(store, addr.node).await.unwrap();
    assert!(pimble_crdt::NodeDoc::load(&server.content).unwrap().markdown().unwrap().contains("Second"));

    // An edit that changes nothing is not sent.
    let applies = counts.applies();
    let same = api.edit(addr, |_, _| Ok::<(), ApiError>(())).await.unwrap();
    assert!(!same.changed);
    assert_eq!(counts.applies(), applies);

    // Someone else's edit reaches what is held by the subscription alone.
    s.service.edit_node(store, addr.node, "elsewhere", |doc, _| doc.append_markdown("From elsewhere").map(drop)).await.unwrap();
    heard(&api, addr.node).await;
    let fetches = counts.fetches();
    assert!(api.doc(addr).await.unwrap().markdown().unwrap().contains("From elsewhere"));
    assert_eq!(counts.fetches(), fetches);

    // A closure's refusal sends nothing and says why.
    let refused = api.edit(addr, |doc, _| doc.replace_text("not in the note", "x").map(drop)).await;
    assert!(matches!(refused, Err(ApiError::Refused { .. })), "{refused:?}");
    assert_eq!(counts.applies(), applies);
    let _ = { s }.server.stop().await;
}

#[tokio::test]
async fn a_subscription_that_ends_is_made_again_and_catches_up() {
    let s = stack().await;
    let (store, root) = s.service.create_store(s.dir.path().join("work.pimble"), "Work").await.unwrap();
    let note = s.service.create_node(store, Some(root), "document", "Plans").await.unwrap();
    let (api, counts) = api(&s).await;
    let addr = Addr::new(store, note);
    api.node(addr).await.unwrap();
    api.listen();

    counts.cut();
    // Missed while nothing listened.
    s.service.edit_node(store, note, "elsewhere", |doc, _| doc.append_markdown("Missed").map(drop)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    // The next read finds the subscription gone, makes it again and
    // reconciles what it holds.
    assert!(api.doc(addr).await.unwrap().markdown().unwrap().contains("Missed"));
    let resynced = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match api.next_change().await {
                Some(Change::Resynced { store: st, .. }) => return st,
                Some(_) => continue,
                None => panic!("nothing is subscribed"),
            }
        }
    })
    .await
    .expect("the resync is said");
    assert_eq!(resynced, store);
    let _ = { s }.server.stop().await;
}

#[tokio::test]
async fn a_moved_link_is_followed_where_the_node_went() {
    let s = stack().await;
    let (a, a_root) = s.service.create_store(s.dir.path().join("a.pimble"), "A").await.unwrap();
    let (b, b_root) = s.service.create_store(s.dir.path().join("b.pimble"), "B").await.unwrap();
    let note = s.service.create_node(a, Some(a_root), "document", "Traveller").await.unwrap();
    let (api, _) = api(&s).await;
    let old = Addr::new(a, note);
    let moved = api.move_node(old, Addr::new(b, b_root), Place::Last).await.unwrap();
    assert!(moved.new_link && moved.addr.store == b);
    // The old link leads to where it went (`became`), not to a tombstone.
    assert_eq!(api.resolve(&old.link()).await.unwrap(), moved.addr);
    assert_eq!(api.path(moved.addr).await, "B/Traveller");
    let _ = { s }.server.stop().await;
}

#[tokio::test]
async fn whatever_is_made_under_a_mount_goes_to_its_source() {
    let s = stack().await;
    let (home, home_root) = s.service.create_store(s.dir.path().join("home.pimble"), "Home").await.unwrap();
    let (lib, lib_root) = s.service.create_store(s.dir.path().join("lib.pimble"), "Library").await.unwrap();
    let shelf = s.service.create_node(lib, Some(lib_root), "folder", "Shelf").await.unwrap();
    let (mount, _) = s.service.create_mount(home, home_root, lib, shelf, Some("Shelf here".into())).await.unwrap();
    let (api, _) = api(&s).await;
    let under = Addr::new(home, mount);

    let doc = api.create(under, Place::Last, recipes::document("Book", None).unwrap()).await.unwrap();
    assert_eq!(doc.store, lib);
    let topic = recipes::discussion("About the shelf", None, None).unwrap();
    let standalone = api.create(under, Place::Last, topic).await.unwrap();
    assert_eq!(standalone.store, lib);
    let listed: Vec<Addr> = api.children(under).await.unwrap().into_iter().map(|(a, _)| a).collect();
    assert_eq!(listed, vec![doc, standalone]);
    // And by path, through the mount.
    assert_eq!(api.resolve("Home/Shelf here/Book").await.unwrap(), doc);
    let node = api.node(standalone).await.unwrap();
    assert_eq!(node.metadata.custom.get(pimble_core::custom_keys::ICON), Some(&serde_json::json!(recipes::DISCUSSION_ICON)));
    let _ = { s }.server.stop().await;
}

#[tokio::test]
async fn a_reader_is_refused_before_anything_is_sent() {
    let s = stack().await;
    let (store, root) = s.service.create_store(s.dir.path().join("work.pimble"), "Work").await.unwrap();
    let note = s.service.create_node(store, Some(root), "document", "Plans").await.unwrap();
    let created = s.service.create_agent("Reader", vec![AgentGrant { store, node: None, role: AgentRole::Reader }]).await.unwrap();
    let agent = PimbleClient::connect_with_auth(&s.url, &AuthMethod::Bearer { token: created.key.clone() }).await.unwrap();
    let (backend, counts) = counting(agent);
    let api = Pimble::new(backend, format!("agent:{}", created.agent.id));
    let refused = api.edit(Addr::new(store, note), |doc, _| doc.append_markdown("No").map(drop)).await;
    assert_eq!(refused.unwrap_err(), ApiError::ReadOnly);
    assert_eq!(counts.applies(), 0);
    // Its identity is asked once and kept.
    let me = api.me().await.expect("an agent has an identity");
    assert_eq!(me.name, "Reader");
    let _ = { s }.server.stop().await;
}
