//! `matchNodes` (docs/STRUCTURE_INDEX_CONTRACT.md section 8, D5): a query
//! metanode's match evaluated on the server finds exactly what the client
//! found walking whole documents (`match_oracle`, the matcher as it was
//! before it moved), in the same order, for every kind of condition and
//! order. Who may match in which stores is in `tests/share/entries.rs`,
//! `entries_respect_reach`.

mod isolated;
mod match_oracle;

use std::collections::HashSet;

use base64::Engine;
use chrono::NaiveDate;
use isolated::TempServer;
use pimble_client::PimbleClient;
use pimble_core::metanode::{node_ref, Condition, FieldOp, Order, Query, Source};
use pimble_core::{node_types, NodeId, PimbleUrl, StoreId};
use pimble_crdt::NodeDoc;
use pimble_rpc::{EditOperation, MatchNodesRequest, MatchPlace};

/// The date the person sees: a field typed `tomorrow` is the 5th. Not the
/// server's own date, so a server that read its clock would find otherwise.
fn today() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, 4).unwrap()
}

/// Change `node`'s document as a client editing it would: an `applyEdit` of
/// what `change` did.
async fn edit(client: &PimbleClient, store: StoreId, node: NodeId, change: impl FnOnce(&mut NodeDoc)) {
    let mut doc = NodeDoc::load(&client.get_node(store, node).await.unwrap().content).unwrap();
    let before = doc.state_vector();
    change(&mut doc);
    let changes = base64::engine::general_purpose::STANDARD.encode(doc.diff_since(&before).unwrap());
    client.apply_edit(store, node, "fixture", EditOperation::IncrementalChanges { changes }).await.expect("the edit is taken");
}

/// A node under `parent`, modified at `minute` past ten, with `tags`,
/// `fields` and Markdown `text`.
#[allow(clippy::too_many_arguments)]
async fn node(
    client: &PimbleClient,
    store: StoreId,
    parent: NodeId,
    node_type: &str,
    title: &str,
    minute: u32,
    tags: &[&str],
    fields: &[(&str, &str)],
    text: &str,
) -> NodeId {
    let id = client.create_node(store, Some(parent), node_type, title).await.unwrap();
    let now = format!("2026-11-01T10:{minute:02}:00Z");
    let tags: Vec<String> = tags.iter().map(|t| t.to_string()).collect();
    let fields: Vec<(String, String)> = fields.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect();
    let text = text.to_string();
    edit(client, store, id, move |doc| {
        if !text.is_empty() {
            doc.replace_content_markdown(&text).unwrap();
        }
        for (name, value) in &fields {
            doc.set_field(name, Some(value), &now).unwrap();
        }
        doc.set_tags(&tags, &now).unwrap();
        doc.set_title(title, &now).unwrap();
    })
    .await;
    id
}

fn matching(all: Vec<Condition>, order: Order, descending: bool, limit: u32) -> Source {
    Source { query: Query::Match { within: None, all, order, descending, limit }, ..Default::default() }
}

fn tag(t: &str) -> Condition {
    Condition::Tag { tag: t.into() }
}

fn field(name: &str, is: FieldOp, value: Option<&str>) -> Condition {
    Condition::Field { field: name.into(), is, value: value.map(Into::into) }
}

#[tokio::test]
async fn match_on_server_equals_match_on_documents() {
    let mut server = TempServer::isolated();
    server.start().await.expect("server starts");
    let client = PimbleClient::connect(format!("http://{}", server.addr())).await.expect("client connects");
    let dir = tempfile::tempdir().unwrap();
    let (home, home_root) = client.create_store(dir.path().join("home.pimble"), "Home").await.unwrap();
    let (work, work_root) = client.create_store(dir.path().join("work.pimble"), "Work").await.unwrap();

    // Work: a folder Home mounts, holding a node every tag query finds.
    let shelf = node(&client, work, work_root, "folder", "Shelf", 0, &[], &[], "").await;
    let elsewhere = node(&client, work, shelf, "document", "Elsewhere", 9, &["waiting"], &[("Due", "2026-11-01")], "The plumber, again.").await;

    // Home.
    let projects = node(&client, home, home_root, "folder", "Projects", 0, &[], &[], "").await;
    let gamma = node(&client, home, projects, "document", "Gamma", 3, &["done"], &[("Due", "Nov 10"), ("Status", "closed")], "Nothing to see.").await;
    let gamma_link = PimbleUrl { store: home, node: gamma, anchor: None }.to_string();
    let alpha = node(
        &client,
        home,
        projects,
        "document",
        "Alpha plan",
        5,
        &["Waiting"],
        &[("Due", "2026-11-06"), ("Status", "Open"), ("Cost", "$1,200")],
        "Call the PLUMBER about the #invoice.",
    )
    .await;
    let beta = node(
        &client,
        home,
        projects,
        "document",
        "beta notes",
        7,
        &[],
        &[("due", "tomorrow"), ("Cost", "300")],
        &format!("#waiting for parts, see [Gamma]({gamma_link})."),
    )
    .await;
    let board = node(&client, home, projects, node_types::BOARD, "Board", 2, &["waiting"], &[], "").await;
    let kanban = node(&client, home, projects, "document", "Kanban", 4, &["waiting"], &[("Cost", "500")], "").await;
    edit(&client, home, kanban, |doc| doc.set_metanode_viewer(Some("kanban"), "2026-11-01T10:04:00Z").unwrap()).await;
    let deleted = node(&client, home, projects, "document", "Deleted", 6, &["waiting"], &[], "plumber").await;
    client.delete_node(home, deleted).await.unwrap();
    let skipped = node(&client, home, projects, "document", "Skipped", 8, &["waiting"], &[], "plumber").await;
    let theme = node(&client, home, home_root, node_types::THEME, "Theme", 1, &["waiting"], &[], "").await;
    let (mount, _) = client.create_mount(home, home_root, work, shelf, Some("Mounted".into())).await.unwrap();

    let skip: HashSet<(StoreId, NodeId)> = HashSet::from([(home, skipped)]);
    let home_only = vec![MatchPlace { store_id: home, under: None }];
    let both = vec![MatchPlace { store_id: home, under: None }, MatchPlace { store_id: work, under: None }];
    let under_projects = vec![MatchPlace { store_id: home, under: Some(projects) }];
    let oracle_places = |places: &[MatchPlace]| -> Vec<(StoreId, Vec<NodeId>)> {
        places
            .iter()
            .map(|p| (p.store_id, vec![p.under.unwrap_or(if p.store_id == home { home_root } else { work_root })]))
            .collect()
    };

    let text = |t: &str| Condition::Text { text: t.into() };
    let cases: Vec<(&str, Vec<MatchPlace>, Source, Option<Vec<NodeId>>)> = vec![
        ("tags, entered and in the text, any case", home_only.clone(), matching(vec![tag("#WAITING")], Order::Title, false, 50), Some(vec![alpha, beta, board, kanban])),
        ("no tag, with a type", home_only.clone(), matching(vec![Condition::NoTag { no_tag: "waiting".into() }, Condition::Type { node_type: "document".into() }], Order::Title, false, 50), Some(vec![gamma])),
        ("a text tag alone", home_only.clone(), matching(vec![tag("invoice")], Order::Title, false, 50), Some(vec![alpha])),
        ("type canvas", home_only.clone(), matching(vec![Condition::Type { node_type: "canvas".into() }], Order::Title, false, 50), Some(vec![board])),
        ("type kanban", home_only.clone(), matching(vec![Condition::Type { node_type: "kanban".into() }], Order::Title, false, 50), Some(vec![kanban])),
        ("type folder", home_only.clone(), matching(vec![Condition::Type { node_type: "folder".into() }], Order::Title, false, 50), Some(vec![projects])),
        ("type mount: judged, not entered", home_only.clone(), matching(vec![Condition::Type { node_type: "mount".into() }], Order::Title, false, 50), Some(vec![mount])),
        ("dates, relative to the person's today", home_only.clone(), matching(vec![field("Due", FieldOp::Less, Some("2026-11-07"))], Order::Field("due".into()), false, 50), Some(vec![beta, alpha])),
        ("dates, at least", home_only.clone(), matching(vec![field("due", FieldOp::AtLeast, Some("11/6"))], Order::Field("Due".into()), true, 50), Some(vec![gamma, alpha])),
        ("numbers", home_only.clone(), matching(vec![field("Cost", FieldOp::AtLeast, Some("$500"))], Order::Field("cost".into()), true, 50), Some(vec![alpha, kanban])),
        ("numbers, at most and equal", home_only.clone(), matching(vec![field("cost", FieldOp::AtMost, Some("500")), field("Cost", FieldOp::More, Some("300"))], Order::Title, false, 50), Some(vec![kanban])),
        ("text values, any case", home_only.clone(), matching(vec![field("status", FieldOp::Equal, Some("OPEN"))], Order::Title, false, 50), Some(vec![alpha])),
        ("set", home_only.clone(), matching(vec![field("Status", FieldOp::Set, None)], Order::Title, false, 50), Some(vec![alpha, gamma])),
        ("empty, a missing value sorting last", home_only.clone(), matching(vec![field("Due", FieldOp::Empty, None), Condition::Type { node_type: "document".into() }], Order::Field("Cost".into()), false, 50), Some(vec![kanban])),
        ("sorted by a field some lack", home_only.clone(), matching(vec![tag("waiting")], Order::Field("Cost".into()), false, 50), Some(vec![beta, kanban, alpha, board])),
        ("text in the title and the text, every word", home_only.clone(), matching(vec![text("plumber INVOICE")], Order::Title, false, 50), Some(vec![alpha])),
        ("text in the title", home_only.clone(), matching(vec![text("notes")], Order::Title, false, 50), Some(vec![beta])),
        ("links to", home_only.clone(), matching(vec![Condition::LinksTo { links_to: node_ref(home, gamma) }], Order::Title, false, 50), Some(vec![beta])),
        ("links to, as a link", home_only.clone(), matching(vec![Condition::LinksTo { links_to: gamma_link.clone() }, tag("waiting")], Order::Title, false, 50), Some(vec![beta])),
        ("modified, newest first, limited", home_only.clone(), matching(vec![tag("waiting")], Order::Modified, true, 2), Some(vec![beta, alpha])),
        ("created", home_only.clone(), matching(vec![tag("waiting")], Order::Created, false, 50), None),
        ("under a node", under_projects.clone(), matching(vec![text("plumber")], Order::Title, false, 50), Some(vec![alpha])),
        ("two stores, merged in one order", both.clone(), matching(vec![tag("waiting")], Order::Field("Due".into()), false, 50), None),
        ("two stores, text", both.clone(), matching(vec![text("plumber")], Order::Title, true, 1), Some(vec![elsewhere])),
        ("a condition being filled in finds nothing", home_only.clone(), matching(vec![tag(""), tag("waiting")], Order::Title, false, 50), Some(vec![])),
        ("no conditions finds every live node", home_only.clone(), matching(vec![], Order::Title, false, 500), None),
    ];

    for (what, places, source, expected) in cases {
        let answer = client
            .match_nodes(MatchNodesRequest { stores: places.clone(), source: source.clone(), skip: skip.iter().copied().collect(), today: today() })
            .await
            .unwrap_or_else(|e| panic!("{what}: {e}"));
        let found: Vec<(StoreId, NodeId)> = answer.hits.iter().map(|h| (h.store_id, h.entry.id)).collect();
        let oracle = match_oracle::find(&client, &oracle_places(&places), &source.query, &skip, today()).await;
        assert_eq!(found, oracle, "{what}: the server and the documents disagree");
        if let Some(expected) = expected {
            assert_eq!(found.iter().map(|f| f.1).collect::<Vec<_>>(), expected, "{what}");
        }
        for hit in &answer.hits {
            assert!(hit.entry.judged.is_some(), "{what}: every hit is judged");
            assert!(![deleted, skipped, theme].contains(&hit.entry.id), "{what}: a deleted, skipped or internal node was found");
        }
        let scanned: Vec<StoreId> = answer.scanned.iter().map(|s| s.store_id).collect();
        let looked: Vec<StoreId> = places.iter().map(|p| p.store_id).collect();
        assert_eq!(scanned, looked, "{what}: the stores looked in");
    }

    // The case lists above are not vacuous where it matters: the whole of
    // Home is found with no conditions, and the mounted Elsewhere is not.
    let everything = client
        .match_nodes(MatchNodesRequest { stores: home_only, source: matching(vec![], Order::Title, false, 500), skip: Vec::new(), today: today() })
        .await
        .unwrap();
    let ids: HashSet<NodeId> = everything.hits.iter().map(|h| h.entry.id).collect();
    assert_eq!(ids, HashSet::from([projects, gamma, alpha, beta, board, kanban, skipped, mount]));

    // A query that is not a match looks nowhere.
    let children = client
        .match_nodes(MatchNodesRequest { stores: both, source: Source::default(), skip: Vec::new(), today: today() })
        .await
        .unwrap();
    assert!(children.hits.is_empty() && children.scanned.is_empty());
}

/// `matchNodes` looks in at most `MAX_MATCH_STORES` places: one more is
/// refused with a sentence that says how many it takes, and exactly that
/// many is matched.
#[tokio::test]
async fn match_nodes_takes_a_bounded_list_of_places() {
    let mut server = TempServer::isolated();
    server.start().await.expect("server starts");
    let client = PimbleClient::connect(format!("http://{}", server.addr())).await.expect("client connects");
    let dir = tempfile::tempdir().unwrap();
    let (store, root) = client.create_store(dir.path().join("home.pimble"), "Home").await.unwrap();
    let found = node(&client, store, root, node_types::DOCUMENT, "Found", 1, &["waiting"], &[], "").await;
    let source = matching(vec![tag("waiting")], Order::Title, false, 50);
    let mut places: Vec<MatchPlace> = (1..pimble_rpc::MAX_MATCH_STORES).map(|_| MatchPlace { store_id: StoreId::new(), under: None }).collect();
    places.push(MatchPlace { store_id: store, under: None });
    let ask = |stores: Vec<MatchPlace>| MatchNodesRequest { stores, source: source.clone(), skip: Vec::new(), today: today() };

    let answer = client.match_nodes(ask(places.clone())).await.expect("as many as it takes");
    assert_eq!(answer.hits.iter().map(|h| h.entry.id).collect::<Vec<_>>(), vec![found]);

    places.push(MatchPlace { store_id: store, under: None });
    let refused = client.match_nodes(ask(places)).await.expect_err("one more is refused").to_string();
    let want = format!("matchNodes takes at most {} places per request, got {}", pimble_rpc::MAX_MATCH_STORES, pimble_rpc::MAX_MATCH_STORES + 1);
    assert!(refused.contains(&want), "{refused}");
}
