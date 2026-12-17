//! A store whose files cannot always be written (another program holds one,
//! a sync folder, a full disk): a node that was made stands, is announced and
//! is said to be unsaved, and the server writes it as soon as it can.

mod isolated;

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use pimble_core::{NodeId, StoreId};
use pimble_crdt::NodeDoc;
use pimble_host::disk::faulty::{Faulted, Faults, FaultyDisk};
use pimble_host::Disk;
use pimble_rpc::{
    ApplyEditRequest, CloseStoreRequest, CreateNodeRequest, CreateStoreRequest, EditOperation, GetChildrenRequest, NotSavedData, OpenStoreRequest,
    PimbleApiServer, SaveStoreRequest, StoreChangeKind, StoreChangedNotification, NOT_SAVED_CODE,
};
use pimble_server::{service_extensions, RpcHandler};
use pimble_store::StoreManager;
use tokio::sync::RwLock;

struct Held {
    handler: RpcHandler,
    faults: Faults,
    store_id: StoreId,
    root: NodeId,
    dir: tempfile::TempDir,
}

async fn held() -> Held {
    let dir = tempfile::tempdir().unwrap();
    let (disk, faults) = FaultyDisk::over(Disk::default());
    let handler = RpcHandler::in_dir(Arc::new(RwLock::new(StoreManager::new().on_disk(disk))), dir.path());
    let made = handler
        .create_store(&service_extensions(), CreateStoreRequest { kind: Default::default(), store_id: None, path: dir.path().join("t.pimble"), name: "T".into() })
        .await
        .unwrap();
    Held { handler, faults, store_id: made.store_id, root: made.root_node_id, dir }
}

impl Held {
    fn create(&self) -> CreateNodeRequest {
        CreateNodeRequest {
            store_id: self.store_id,
            parent_id: Some(self.root),
            node_type: "document".into(),
            title: "Note".into(),
            content: None,
            custom: Default::default(),
            place: Default::default(),
        }
    }

    /// Whether the note is in its file.
    async fn on_disk(&self, node_id: NodeId) -> bool {
        Disk::default().exists(self.dir.path().join("t.pimble/nodes").join(format!("{node_id}.yrs"))).await
    }
}

#[tokio::test]
async fn a_node_that_could_not_be_saved_stands_and_is_saved_later() {
    let t = held().await;
    t.handler.retry_flushes_after(Duration::from_millis(200));
    t.faults.fail(Faulted::Rename, "/nodes/", usize::MAX);

    let refused = t.handler.create_node(&service_extensions(), t.create()).await.unwrap_err();
    assert_eq!(refused.code(), NOT_SAVED_CODE);
    assert!(refused.message().contains("could not be saved to disk yet") && refused.message().contains("Access is denied"), "{refused}");
    let NotSavedData { node_id } = serde_json::from_str(refused.data().unwrap().get()).unwrap();

    // It is in the tree, one time, and asking says it is on no file.
    let listed = t.handler.get_children(&service_extensions(), GetChildrenRequest { store_id: t.store_id, node_id: t.root }).await.unwrap().children;
    assert_eq!(listed.iter().map(|n| n.id).collect::<Vec<_>>(), [node_id]);
    let saved = t.handler.save_store(&service_extensions(), SaveStoreRequest { store_id: t.store_id }).await.unwrap();
    assert!(saved.unsaved.contains(&node_id) && saved.reason.is_some(), "{saved:?}");
    assert!(!t.on_disk(node_id).await);

    // Nobody edits anything: the server's own retry writes it.
    t.faults.clear();
    let mut waited = 0;
    while !t.on_disk(node_id).await {
        waited += 1;
        assert!(waited < 100, "never written again");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let saved = t.handler.save_store(&service_extensions(), SaveStoreRequest { store_id: t.store_id }).await.unwrap();
    assert!(saved.unsaved.is_empty() && saved.reason.is_none(), "{saved:?}");
}

/// Another note's file being held is no failure of this one.
#[tokio::test]
async fn a_node_that_was_saved_is_answered_though_another_could_not_be() {
    let t = held().await;
    let first = t.handler.create_node(&service_extensions(), t.create()).await.unwrap().node_id;
    // The root lists the new node, so its file is written too, and cannot be.
    t.faults.fail(Faulted::Rename, &t.root.to_string(), usize::MAX);
    let second = t.handler.create_node(&service_extensions(), t.create()).await.unwrap().node_id;
    assert_ne!(first, second);
    assert!(t.on_disk(second).await);
    let saved = t.handler.save_store(&service_extensions(), SaveStoreRequest { store_id: t.store_id }).await.unwrap();
    assert_eq!(saved.unsaved, vec![t.root]);
}

/// A store of format 1 whose manifest another program holds: an edit that
/// makes it format 2 is taken and announced the first time it is sent, and
/// no document goes to disk ahead of the manifest.
#[tokio::test]
async fn an_edit_is_announced_though_the_manifest_cannot_be_written() {
    let t = held().await;
    let service = service_extensions();
    let node_id = t.handler.create_node(&service, t.create()).await.unwrap().node_id;
    t.handler.close_store(&service, CloseStoreRequest { store_id: t.store_id }).await.unwrap();
    let store = t.dir.path().join("t.pimble");
    let mut manifest: serde_json::Value = serde_json::from_slice(&std::fs::read(store.join("manifest.json")).unwrap()).unwrap();
    manifest["version"] = 4.into();
    manifest.as_object_mut().unwrap().remove("format");
    std::fs::write(store.join("manifest.json"), serde_json::to_vec(&manifest).unwrap()).unwrap();
    t.handler.open_store(&service, OpenStoreRequest { path: store.clone() }).await.unwrap();

    let file = store.join("nodes").join(format!("{node_id}.yrs"));
    let before = std::fs::read(&file).unwrap();
    let mut doc = NodeDoc::load(&before).unwrap();
    let update = doc.replace_plain_text("Typed").unwrap();
    let mut module = t.handler.clone().into_rpc();
    module.extensions_mut().insert(pimble_server::Principal::Service);
    let mut heard = module.subscribe_unbounded("pimble_subscribeStoreChanges", (t.store_id,)).await.unwrap();
    t.faults.fail(Faulted::Rename, "manifest.json", usize::MAX);
    let edit = ApplyEditRequest {
        store_id: t.store_id,
        node_id,
        client_id: "test".into(),
        operation: EditOperation::IncrementalChanges { changes: base64::engine::general_purpose::STANDARD.encode(&update) },
        format: None,
    };
    t.handler.apply_edit(&service, edit).await.unwrap();
    let (told, _) = tokio::time::timeout(Duration::from_secs(5), heard.next::<StoreChangedNotification>()).await.unwrap().unwrap().unwrap();
    assert!(matches!(told.change_kind, StoreChangeKind::ContentUpdated { node_id: n, .. } if n == node_id), "{told:?}");

    let saved = t.handler.save_store(&service, SaveStoreRequest { store_id: t.store_id }).await.unwrap();
    assert_eq!(saved.unsaved, vec![node_id]);
    assert_eq!(std::fs::read(&file).unwrap(), before, "ahead of a manifest that says format 1");
    t.faults.clear();
    let saved = t.handler.save_store(&service, SaveStoreRequest { store_id: t.store_id }).await.unwrap();
    assert!(saved.unsaved.is_empty(), "{saved:?}");
    assert_eq!(NodeDoc::text_of(&std::fs::read(&file).unwrap()).trim(), "Typed");
    let manifest: serde_json::Value = serde_json::from_slice(&std::fs::read(store.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["format"], 2);
}
