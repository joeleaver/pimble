//! The tools against a real server on a scratch store, called as an LLM
//! calls them.

use std::sync::Arc;

use pimble_client::PimbleClient;
use pimble_server::{PimbleServer, ServerConfig};
use rmcp::handler::server::wrapper::Parameters;
use serde::de::DeserializeOwned;
use serde_json::json;

use super::super::Pimble;
use crate::connection::Connection;

fn p<T: DeserializeOwned>(v: serde_json::Value) -> Parameters<T> {
    Parameters(serde_json::from_value(v).expect("params"))
}

async fn start() -> (PimbleServer, Pimble, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut server = PimbleServer::with_config(ServerConfig {
        ..ServerConfig::in_dir(dir.path())
    });
    server.start().await.expect("server starts");
    let client = PimbleClient::connect(format!("http://{}", server.addr())).await.expect("client connects");
    client.create_store(dir.path().join("trips.pimble"), "Trips").await.expect("store");
    let pimble = Pimble::new(Arc::new(Connection::with_client(client)));
    (server, pimble, dir)
}

/// rows_pointing_here lists, per table, the rows whose node-link column
/// chooses the node, with totals; the walk is the API's
/// (`Pimble::rows_pointing_here`), which the app's Properties panel reads
/// too. A link cell is not a text link: "Links here" leaves it out.
#[tokio::test]
async fn rows_pointing_here_lists_the_rows_that_choose_a_node() {
    let (mut server, pimble, _dir) = start().await;
    for title in ["Alice", "Bob"] {
        pimble.create_node(p(json!({ "parent": "Trips", "title": title }))).await.unwrap();
    }
    let alice = pimble.api.resolve("Trips/Alice").await.unwrap();
    let bob = pimble.api.resolve("Trips/Bob").await.unwrap();
    let (a, b) = (alice.link(), bob.link());
    pimble
        .create_sheet(p(json!({
            "parent": "Trips", "title": "Ledger", "table": "Costs",
            "columns": [ { "name": "what", "type": "text" }, { "name": "who", "type": "node_link", "under": "" }, { "name": "amount", "type": "money" } ],
            "rows": [ { "what": "Fuel", "who": a, "amount": 10 }, { "what": "Food", "who": b, "amount": 20 }, { "what": "Tolls", "who": a, "amount": 5 } ],
        })))
        .await
        .unwrap();
    let out = pimble.rows_pointing_here(p(json!({ "node": "Trips/Alice" }))).await.unwrap();
    println!("{out}");
    assert!(out.starts_with("in the sheet node Trips/Ledger (pimble:"), "{out}");
    assert!(out.contains("Fuel") && out.contains("Tolls") && !out.contains("Food"), "{out}");
    let ledger = pimble.api.resolve("Trips/Ledger").await.unwrap();
    let groups = pimble.api.rows_pointing_here(alice).await.unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!((groups[0].at, groups[0].table_name.as_str()), (ledger, "Costs"));
    assert_eq!(groups[0].rows.iter().map(|(_, label)| label.as_str()).collect::<Vec<_>>(), vec!["Fuel", "Tolls"]);
    // A text link from Bob's note shows in "Links here" once indexed; the
    // Ledger's link cell never does.
    pimble.append(p(json!({ "node": "Trips/Bob", "markdown": format!("Owes [Alice]({a})") }))).await.unwrap();
    let mut linking = Vec::new();
    for _ in 0..50 {
        linking = pimble.api.backlinks(alice).await.unwrap().into_iter().map(|l| l.addr).collect::<Vec<_>>();
        if !linking.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert_eq!(linking, vec![bob], "a table's link cell is not a text link");
    let none = pimble.rows_pointing_here(p(json!({ "node": "Trips" }))).await.unwrap();
    assert_eq!(none, "No table links to that node.");
    let _ = server.stop().await;
}

/// The Spreadsheet session's repro: a summary whose grouping reads a
/// formula column that reads, through a link, a date computed from the
/// note's own field. get_table computed it; list_tables said "its formula
/// fails" because it computed with this node's tables alone.
#[tokio::test]
async fn list_tables_computes_as_get_table_does() {
    let (mut server, pimble, _dir) = start().await;
    pimble.create_node(p(json!({ "parent": "Trips", "title": "Trip" }))).await.unwrap();
    pimble.set_fields(p(json!({ "node": "Trips/Trip", "fields": { "trip_start": "2026-10-01" } }))).await.unwrap();
    pimble
        .create_table(p(json!({
            "node": "Trips/Trip", "name": "Itinerary",
            "columns": [
                { "name": "stop", "type": "text" },
                { "name": "day", "type": "number" },
                { "name": "date", "formula": "='Trip'!trip_start+[@day]-1" },
            ],
            "rows": [ { "stop": "Moab", "day": 1 }, { "stop": "Zion", "day": 2 } ],
        })))
        .await
        .unwrap();
    pimble
        .create_table(p(json!({
            "node": "Trips/Trip", "name": "Expenses",
            "columns": [
                { "name": "at", "type": "link", "target": "Itinerary" },
                { "name": "amount", "type": "money" },
                { "name": "date", "formula": "=[@at].date" },
            ],
            "rows": [ { "at": "Moab", "amount": 10 }, { "at": "Zion", "amount": 20 }, { "at": "Moab", "amount": 5 } ],
        })))
        .await
        .unwrap();
    pimble
        .set_summary(p(json!({
            "node": "Trips/Trip", "table": "Spend_by_Stop",
            "formula": "=GROUPBY(HSTACK(Expenses[date],Expenses[at]),Expenses[amount],SUM)",
        })))
        .await
        .unwrap();

    let table = pimble.get_table(p(json!({ "node": "Trips/Trip", "table": "Spend_by_Stop" }))).await.unwrap();
    assert!(!table.contains("fails"), "{table}");
    assert!(table.contains("Moab") && table.contains("15"), "{table}");
    let listed = pimble.list_tables(p(json!({ "node": "Trips/Trip" }))).await.unwrap();
    assert!(!listed.contains("fails"), "{listed}");
    assert!(listed.contains("Spend_by_Stop"), "{listed}");
    let by_store = pimble.list_tables(p(json!({ "store": "Trips" }))).await.unwrap();
    assert!(!by_store.contains("fails"), "{by_store}");
    let _ = server.stop().await;
}

/// The other repro: reshaping a summary keeps its own columns on the
/// result columns they read (contract section 4, result column keys).
#[tokio::test]
async fn set_summary_reshape_keeps_own_columns() {
    let (mut server, pimble, _dir) = start().await;
    pimble.create_node(p(json!({ "parent": "Trips", "title": "Trip" }))).await.unwrap();
    pimble
        .create_table(p(json!({
            "node": "Trips/Trip", "name": "Itinerary",
            "columns": [ { "name": "stop", "type": "text" }, { "name": "day total", "type": "number" } ],
            "rows": [ { "stop": "Moab", "day total": 100 }, { "stop": "Zion", "day total": 200 } ],
        })))
        .await
        .unwrap();
    pimble
        .create_table(p(json!({
            "node": "Trips/Trip", "name": "Expenses",
            "columns": [
                { "name": "at", "type": "link", "target": "Itinerary" },
                { "name": "date", "type": "date" },
                { "name": "amount", "type": "money" },
            ],
            "rows": [
                { "at": "Moab", "date": "2026-10-01", "amount": 10 },
                { "at": "Zion", "date": "2026-10-02", "amount": 20 },
            ],
        })))
        .await
        .unwrap();
    pimble
        .set_summary(p(json!({
            "node": "Trips/Trip", "table": "Spend",
            "formula": "=GROUPBY(Expenses[at],Expenses[amount],SUM)",
            "column_names": ["stop", "extras"],
        })))
        .await
        .unwrap();
    pimble
        .add_column(p(json!({ "node": "Trips/Trip", "table": "Spend", "name": "budget", "formula": "=[@stop].[day total]" })))
        .await
        .unwrap();
    let reshaped = pimble
        .set_summary(p(json!({
            "node": "Trips/Trip", "table": "Spend",
            "formula": "=GROUPBY(HSTACK(Expenses[date],Expenses[at]),Expenses[amount],SUM)",
            "column_names": ["date", "stop", "extras"],
        })))
        .await
        .unwrap();
    assert!(!reshaped.contains("#VALUE!"), "{reshaped}");
    let table = pimble.get_table(p(json!({ "node": "Trips/Trip", "table": "Spend" }))).await.unwrap();
    assert!(table.contains("=[@stop].[day total]"), "{table}");
    assert!(!table.contains("#VALUE!") && !table.contains("#REF!"), "{table}");
    assert!(table.contains("200"), "{table}");
    let _ = server.stop().await;
}
