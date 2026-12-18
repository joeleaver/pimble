//! Closing a store whose changes are on no disk
//! (docs/DOCS_AT_REST_CONTRACT.md "When a file cannot be written"): the close
//! is refused with an answer a client can act on and the store goes on as it
//! was, until the files take the changes or the caller says to close anyway.

mod isolated;

use std::sync::Arc;
use std::time::Duration;

use jsonrpsee::types::ErrorObjectOwned;
use pimble_client::{ClientError, PimbleClient};
use pimble_core::{NodeId, StoreId};
use pimble_host::disk::faulty::{Faulted, Faults, FaultyDisk};
use pimble_host::Disk;
use pimble_rpc::{
    CloseStoreRequest, CreateNodeRequest, CreateStoreRequest, GetChildrenRequest, OpenStoreRequest, PimbleApiServer, SaveStoreRequest, UnsavedChangesData,
    UNSAVED_CHANGES_CODE,
};
use pimble_server::{service_extensions, PimbleServer, RpcHandler, ServerConfig, ServerError};
use pimble_store::StoreManager;
use tokio::sync::RwLock;

struct Open {
    handler: RpcHandler,
    faults: Faults,
    store_id: StoreId,
    root: NodeId,
    dir: tempfile::TempDir,
}

async fn open() -> Open {
    let dir = tempfile::tempdir().unwrap();
    let (disk, faults) = FaultyDisk::over(Disk::default());
    let handler = RpcHandler::in_dir(Arc::new(RwLock::new(StoreManager::new().on_disk(disk))), dir.path());
    let made = handler
        .create_store(&service_extensions(), CreateStoreRequest { kind: Default::default(), store_id: None, path: dir.path().join("t.pimble"), name: "T".into() })
        .await
        .unwrap();
    Open { handler, faults, store_id: made.store_id, root: made.root_node_id, dir }
}

impl Open {
    async fn note(&self) -> NodeId {
        let note = CreateNodeRequest {
            store_id: self.store_id,
            parent_id: Some(self.root),
            node_type: "document".into(),
            title: "Note".into(),
            content: None,
            custom: Default::default(),
            place: Default::default(),
        };
        self.handler.create_node(&service_extensions(), note).await.unwrap().node_id
    }

    async fn close(&self, force: bool) -> Result<(), ErrorObjectOwned> {
        self.handler.close_store(&service_extensions(), CloseStoreRequest { store_id: self.store_id, force }).await.map(|_| ())
    }

    async fn children(&self) -> Option<Vec<NodeId>> {
        let asked = GetChildrenRequest { store_id: self.store_id, node_id: self.root };
        let listed = self.handler.get_children(&service_extensions(), asked).await.ok()?;
        Some(listed.children.iter().map(|n| n.id).collect())
    }

    async fn reopen(&self) {
        self.handler.open_store(&service_extensions(), OpenStoreRequest { path: self.dir.path().join("t.pimble") }).await.unwrap();
    }
}

/// What a refused close says, as a client reads it.
fn refused(e: ErrorObjectOwned) -> pimble_core::UnsavedStore {
    assert_eq!(e.code(), UNSAVED_CHANGES_CODE, "{e:?}");
    assert!(e.message().contains("“T”") && e.message().ends_with("The store is still open."), "{}", e.message());
    let mut data: UnsavedChangesData = serde_json::from_str(e.data().unwrap().get()).unwrap();
    assert_eq!(data.stores.len(), 1);
    data.stores.remove(0)
}

#[tokio::test]
async fn a_close_is_refused_until_the_files_take_the_changes() {
    let t = open().await;
    t.handler.retry_flushes_after(Duration::from_secs(3600));
    t.faults.fail(Faulted::Rename, "/nodes/", usize::MAX);
    let note = t.note().await;

    let unsaved = refused(t.close(false).await.unwrap_err());
    assert_eq!(unsaved.store_id, t.store_id);
    assert!(unsaved.nodes.contains(&note), "{unsaved:?}");
    assert!(unsaved.reason.contains("Access is denied"), "{unsaved:?}");
    // Open as it was, the note in it, and it still takes changes.
    assert_eq!(t.children().await, Some(vec![note]));
    let second = t.note().await;
    refused(t.close(false).await.unwrap_err());

    t.faults.clear();
    t.close(false).await.unwrap();
    assert_eq!(t.children().await, None, "closed");
    t.reopen().await;
    let mut held = t.children().await.unwrap();
    held.sort();
    let mut made = vec![note, second];
    made.sort();
    assert_eq!(held, made, "nothing was lost");
}

/// Closing anyway loses the change: this computer's private copy of a
/// document is written after the store's own file, so a change the folder
/// refused is in neither. The dialog says it is lost because of this.
#[tokio::test]
async fn closing_anyway_closes_and_loses_what_was_not_saved() {
    let t = open().await;
    let kept = t.note().await;
    t.handler.save_store(&service_extensions(), SaveStoreRequest { store_id: t.store_id }).await.unwrap();
    t.faults.fail(Faulted::Rename, "/nodes/", usize::MAX);
    let lost = t.note().await;
    refused(t.close(false).await.unwrap_err());

    t.close(true).await.unwrap();
    assert_eq!(t.children().await, None, "closed");
    t.faults.clear();
    let mut copies = Vec::new();
    files_named(t.dir.path(), &lost.to_string(), &mut copies);
    assert!(copies.is_empty(), "no file anywhere holds it: {copies:?}");
    t.reopen().await;
    assert_eq!(t.children().await, Some(vec![kept]));
}

fn files_named(dir: &std::path::Path, part: &str, found: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        if entry.path().is_dir() {
            files_named(&entry.path(), part, found);
        } else if entry.file_name().to_string_lossy().contains(part) && !entry.file_name().to_string_lossy().contains("tmp") {
            found.push(entry.path());
        }
    }
}

#[tokio::test]
async fn a_store_whose_folder_is_gone_closes_when_told_to() {
    let t = open().await;
    t.handler.retry_flushes_after(Duration::from_secs(3600));
    t.faults.fail(Faulted::Rename, "/nodes/", usize::MAX);
    t.note().await;
    let folder = t.dir.path().join("t.pimble");
    std::fs::remove_dir_all(&folder).unwrap();
    t.faults.clear();

    let unsaved = refused(t.close(false).await.unwrap_err());
    assert!(unsaved.reason.contains("is no longer there"), "{unsaved:?}");
    t.close(true).await.unwrap();
    assert_eq!(t.children().await, None, "closed");
    assert!(!folder.join("manifest.json").exists() && !folder.join("nodes").exists(), "closing brings no half of a store back");
}

/// Nothing to save is nothing to refuse, whatever the folder is like.
#[tokio::test]
async fn a_store_with_nothing_to_save_closes_though_no_file_takes_a_write() {
    let t = open().await;
    t.note().await;
    t.handler.save_store(&service_extensions(), SaveStoreRequest { store_id: t.store_id }).await.unwrap();
    t.faults.fail(Faulted::Rename, "", usize::MAX);
    t.close(false).await.unwrap();
}

/// The other ways a server lets its stores go: handing over to a newer one is
/// refused like a close, and a server that stops says what went with it.
#[tokio::test]
async fn a_server_with_unsaved_changes_does_not_hand_over_and_says_what_stopping_lost() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = PimbleServer::with_config(ServerConfig { addr: "127.0.0.1:0".parse().unwrap(), ..ServerConfig::in_dir(dir.path()) });
    let (disk, faults) = FaultyDisk::over(Disk::default());
    *server.store_manager().write().await = StoreManager::new().on_disk(disk);
    server.start().await.unwrap();
    let client = PimbleClient::connect(format!("http://{}", server.addr())).await.unwrap();
    let (store_id, root) = client.create_store(dir.path().join("t.pimble"), "T").await.unwrap();
    faults.fail(Faulted::Rename, "/nodes/", usize::MAX);
    client.create_node(store_id, Some(root), "document", "Note").await.unwrap();

    // The client reads both refusals as what they are.
    for (what, answer) in [("close", client.close_store(store_id).await), ("hand over", client.hand_over().await)] {
        match answer.unwrap_err() {
            ClientError::UnsavedChanges { stores, .. } => assert_eq!(stores[0].store_id, store_id, "{what}"),
            other => panic!("{what}: {other:?}"),
        }
    }
    assert!(client.get_node(store_id, root).await.is_ok(), "still serving");

    let addr = server.addr();
    match server.stop().await.unwrap_err() {
        ServerError::Unsaved(stores) => assert_eq!(stores.iter().map(|s| s.store_id).collect::<Vec<_>>(), [store_id]),
        other => panic!("{other:?}"),
    }
    std::net::TcpListener::bind(addr).expect("it stopped, and its port is free");
}

/// A call that comes in while the server stops is either made and written,
/// or not made and refused: never answered and then lost. (jsonrpsee drops a
/// call still waiting when its connection closes, so here it is refused.)
#[tokio::test]
async fn a_call_made_while_the_server_stops_is_written_or_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = PimbleServer::with_config(ServerConfig { addr: "127.0.0.1:0".parse().unwrap(), ..ServerConfig::in_dir(dir.path()) });
    server.start().await.unwrap();
    let client = PimbleClient::connect(format!("http://{}", server.addr())).await.unwrap();
    let path = dir.path().join("t.pimble");
    let (store_id, root) = client.create_store(&path, "T").await.unwrap();

    // The stores are held, so `stop` waits to write them, and the new note
    // waits behind it: the first write misses the note.
    let manager = server.store_manager();
    let held = manager.write().await;
    let stopping = tokio::spawn(async move { server.stop().await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let making = tokio::spawn(async move { client.create_node(store_id, Some(root), "document", "Late").await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    drop(held);

    stopping.await.unwrap().unwrap();
    let answer = making.await.unwrap();
    let held = manager.read().await.tree(store_id).unwrap().ids();
    let files = std::fs::read_dir(path.join("nodes")).unwrap().flatten().filter(|f| f.path().extension().is_some_and(|e| e == "yrs")).count();
    assert_eq!(files, held.len(), "every document the server holds is in its file");
    match answer {
        Ok(note) => assert!(held.contains(&note), "an answered note is held, and so written"),
        Err(_) => assert_eq!(held, vec![root], "a refused call made nothing"),
    }
    assert!(manager.read().await.unsaved_nodes(store_id).unwrap().is_empty());
}
