//! A store whose files cannot always be written (another program holds one,
//! a sync folder, a full disk): a node that was made stands, is announced and
//! is said to be unsaved, as is every other change to the tree, and the server writes it as soon as it can.

mod isolated;

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use pimble_core::{NodeId, StoreId};
use pimble_crdt::NodeDoc;
use pimble_host::disk::faulty::{Faulted, Faults, FaultyDisk};
use pimble_host::Disk;
use pimble_rpc::{
    ApplyEditRequest, CloseStoreRequest, CreateAttachmentRequest, CreateMountRequest, CreateNodeRequest, CreateStoreRequest, DeleteNodeRequest,
    EditOperation, GetChildrenRequest, MoveNodeRequest, MoveNodesRequest, OpenStoreRequest, PimbleApiServer, SaveStoreRequest, StoreChangeKind,
    StoreChangedNotification, TransplantNodeRequest, UndeleteNodeRequest,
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

    let made = t.handler.create_node(&service_extensions(), t.create()).await.unwrap();
    let node_id = made.node_id;
    let unsaved = made.unsaved.unwrap();
    assert!(unsaved.contains("could not be saved to disk yet") && unsaved.contains("Access is denied"), "{unsaved}");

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

/// What a store's subscriber hears.
struct Heard(jsonrpsee::core::server::Subscription);

impl Heard {
    async fn of(handler: &RpcHandler, store_id: StoreId) -> Self {
        let mut module = handler.clone().into_rpc();
        module.extensions_mut().insert(pimble_server::Principal::Service);
        Heard(module.subscribe_unbounded("pimble_subscribeStoreChanges", (store_id,)).await.unwrap())
    }

    /// Wait for a change `is` says yes to.
    async fn until(&mut self, what: &str, is: impl Fn(&StoreChangeKind) -> bool) {
        let heard = async {
            loop {
                let (told, _) = self.0.next::<StoreChangedNotification>().await.unwrap().unwrap();
                if is(&told.change_kind) {
                    return;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(5), heard).await.unwrap_or_else(|_| panic!("{what} was not announced"));
    }
}

/// Every change to the tree, with no file taking a write: each is made once,
/// announced to the other windows, and answered as done and unsaved.
#[tokio::test]
async fn every_change_to_the_tree_is_announced_and_answered_though_no_file_takes_it() {
    let t = held().await;
    let service = service_extensions();
    let store_id = t.store_id;
    let other = CreateStoreRequest { kind: Default::default(), store_id: None, path: t.dir.path().join("o.pimble"), name: "O".into() };
    let other = t.handler.create_store(&service, other).await.unwrap();
    let mut notes = Vec::new();
    for _ in 0..4 {
        notes.push(t.handler.create_node(&service, t.create()).await.unwrap().node_id);
    }
    let [a, b, c, parent] = notes[..] else { unreachable!() };
    let mut heard = Heard::of(&t.handler, store_id).await;
    let mut heard_there = Heard::of(&t.handler, other.store_id).await;
    t.faults.fail(Faulted::Rename, "/nodes/", usize::MAX);

    let attach = CreateAttachmentRequest {
        store_id,
        host_id: a,
        node_type: "discussion".into(),
        title: "Talk".into(),
        content: None,
        custom: Default::default(),
    };
    let made = t.handler.create_attachment(&service, attach).await.unwrap();
    assert!(made.unsaved.is_some());
    heard.until("the attachment", |k| matches!(k, StoreChangeKind::AttachmentChanged { node_id, .. } if *node_id == made.node_id)).await;

    let mount = CreateMountRequest { store_id, parent_id: t.root, source_store_id: other.store_id, source_node_id: other.root_node_id, title: None };
    let made = t.handler.create_mount(&service, mount).await.unwrap();
    assert!(made.unsaved.is_some());
    heard.until("the mount", |k| matches!(k, StoreChangeKind::NodeCreated { node_id, .. } if *node_id == made.node_id)).await;

    let request = MoveNodeRequest { store_id, node_id: a, new_parent_id: parent, place: Default::default() };
    assert!(t.handler.move_node(&service, request).await.unwrap().unsaved.is_some());
    heard.until("the move", |k| matches!(k, StoreChangeKind::NodeMoved { node_id, .. } if *node_id == a)).await;

    // Both move: the first one's failed flush does not leave the second.
    let request = MoveNodesRequest { store_id, node_ids: vec![b, c], new_parent_id: parent, place: Default::default() };
    let moved = t.handler.move_nodes(&service, request).await.unwrap().moved;
    assert!(moved.len() == 2 && moved.iter().all(|m| m.unsaved.is_some()), "{moved:?}");
    for id in [b, c] {
        heard.until("a move of several", |k| matches!(k, StoreChangeKind::NodeMoved { node_id, .. } if *node_id == id)).await;
    }

    assert!(t.handler.delete_node(&service, DeleteNodeRequest { store_id, node_id: a }).await.unwrap().unsaved.is_some());
    heard.until("the deletion", |k| matches!(k, StoreChangeKind::NodeDeleted { node_id, .. } if *node_id == a)).await;
    assert!(t.handler.undelete_node(&service, UndeleteNodeRequest { store_id, node_id: a }).await.unwrap().unsaved.is_some());
    heard.until("the put back", |k| matches!(k, StoreChangeKind::NodeCreated { node_id, .. } if *node_id == a)).await;

    let request = TransplantNodeRequest {
        from_store_id: store_id,
        node_id: b,
        to_store_id: other.store_id,
        new_parent_id: other.root_node_id,
        place: Default::default(),
    };
    let landed = t.handler.transplant_node(&service, request).await.unwrap();
    assert!(landed.unsaved.is_some());
    heard.until("leaving the store", |k| matches!(k, StoreChangeKind::NodeDeleted { node_id, .. } if *node_id == b)).await;
    heard_there.until("landing in the other", |k| matches!(k, StoreChangeKind::NodeCreated { node_id, .. } if *node_id == landed.node_id)).await;

    // All of it is written as soon as the files take it.
    t.faults.clear();
    for id in [store_id, other.store_id] {
        let saved = t.handler.save_store(&service, SaveStoreRequest { store_id: id }).await.unwrap();
        assert!(saved.unsaved.is_empty(), "{saved:?}");
    }
    assert!(Disk::default().exists(t.dir.path().join("o.pimble/nodes").join(format!("{}.yrs", landed.node_id))).await);
}

/// Another note's file being held is no failure of this one.
#[tokio::test]
async fn a_node_that_was_saved_is_answered_though_another_could_not_be() {
    let t = held().await;
    let first = t.handler.create_node(&service_extensions(), t.create()).await.unwrap().node_id;
    // The root lists the new node, so its file is written too, and cannot be.
    t.faults.fail(Faulted::Rename, &t.root.to_string(), usize::MAX);
    let made = t.handler.create_node(&service_extensions(), t.create()).await.unwrap();
    assert_eq!(made.unsaved, None);
    let second = made.node_id;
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
    t.handler.close_store(&service, CloseStoreRequest { store_id: t.store_id, force: false }).await.unwrap();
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
    let mut heard = Heard::of(&t.handler, t.store_id).await;
    t.faults.fail(Faulted::Rename, "manifest.json", usize::MAX);
    let edit = ApplyEditRequest {
        store_id: t.store_id,
        node_id,
        client_id: "test".into(),
        operation: EditOperation::IncrementalChanges { changes: base64::engine::general_purpose::STANDARD.encode(&update) },
        format: None,
    };
    t.handler.apply_edit(&service, edit).await.unwrap();
    heard.until("the edit", |k| matches!(k, StoreChangeKind::ContentUpdated { node_id: n, .. } if *n == node_id)).await;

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
