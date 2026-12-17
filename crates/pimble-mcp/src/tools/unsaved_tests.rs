//! The tools that change a store's tree while none of its files take a write
//! (another program holds them): the change is made, and the agent is told it
//! is on no file yet, in the same answer.

use std::sync::Arc;

use pimble_client::PimbleClient;
use pimble_core::PimbleUrl;
use pimble_host::disk::faulty::{Faulted, FaultyDisk};
use pimble_server::{PimbleServer, ServerConfig};
use rmcp::handler::server::wrapper::Parameters;
use serde::de::DeserializeOwned;
use serde_json::json;

use super::Pimble;
use crate::connection::Connection;

fn p<T: DeserializeOwned>(v: serde_json::Value) -> Parameters<T> {
    Parameters(serde_json::from_value(v).expect("params"))
}

#[tokio::test]
async fn an_agent_is_told_of_a_change_that_is_on_no_file_yet() {
    let dir = tempfile::tempdir().unwrap();
    let (disk, faults) = FaultyDisk::over(pimble_host::Disk::default());
    let mut server = PimbleServer::with_config(ServerConfig { disk, ..ServerConfig::in_dir(dir.path()) });
    server.start().await.expect("server starts");
    let url = format!("http://{}", server.addr());
    let service = PimbleClient::connect(&url).await.unwrap();
    let (store, root) = service.create_store(dir.path().join("w.pimble"), "Work").await.unwrap();
    let folder = service.create_node(store, Some(root), "document", "Folder").await.unwrap();
    let note = service.create_node(store, Some(root), "document", "Note").await.unwrap();
    let (folder, note) = (PimbleUrl::node(store, folder).to_string(), PimbleUrl::node(store, note).to_string());
    let pimble = Pimble::new(Arc::new(Connection::with_client(PimbleClient::connect(&url).await.unwrap())));
    let unsaved = |answer: &str| answer.contains("could not be saved to disk yet");

    faults.fail(Faulted::Rename, "/nodes/", usize::MAX);
    let created = pimble.create_node(p(json!({ "parent": folder, "title": "New" }))).await.unwrap();
    assert!(created.starts_with("Created") && unsaved(&created), "{created}");
    let moved = pimble.move_node(p(json!({ "node": note, "new_parent": folder }))).await.unwrap();
    assert!(moved.contains("Moved to") && unsaved(&moved), "{moved}");
    let deleted = pimble.delete_node(p(json!({ "node": note }))).await.unwrap();
    assert!(deleted.starts_with("Deleted") && unsaved(&deleted), "{deleted}");
    let back = pimble.undelete_node(p(json!({ "node": note }))).await.unwrap();
    assert!(back.starts_with("Put back") && unsaved(&back), "{back}");

    // Once the files take writes, nothing is said of them.
    faults.clear();
    assert!(service.save_store(store).await.unwrap().unsaved.is_empty());
    let deleted = pimble.delete_node(p(json!({ "node": note }))).await.unwrap();
    assert!(deleted.starts_with("Deleted") && !unsaved(&deleted), "{deleted}");
}
