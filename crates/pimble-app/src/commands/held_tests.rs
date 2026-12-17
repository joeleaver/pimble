//! The commands that change a store's tree while none of its files take a
//! write (another program holds them): what was made is shown and made once,
//! and the person is told it is not saved yet.

use std::sync::Arc;

use pimble_api::rpc::RpcBackend;
use pimble_api::Pimble;
use pimble_client::PimbleClient;
use pimble_host::disk::faulty::{Faulted, FaultyDisk};
use pimble_server::{PimbleServer, ServerConfig};

use super::{process_command, Context};
use crate::protocol::{BackendCommand, BackendEvent, NodeInit};

#[tokio::test]
async fn an_attachment_on_no_file_yet_is_put_in_once_and_said_to_be_unsaved() {
    let dir = tempfile::tempdir().unwrap();
    let (disk, faults) = FaultyDisk::over(pimble_host::Disk::default());
    let mut server = PimbleServer::with_config(ServerConfig { disk, ..ServerConfig::in_dir(dir.path()) });
    server.start().await.unwrap();
    let url = format!("http://{}", server.addr());
    let c = Arc::new(PimbleClient::connect(&url).await.unwrap());
    let (store_id, root) = c.create_store(dir.path().join("t.pimble"), "T").await.unwrap();
    let host_id = c.create_node(store_id, Some(root), "document", "Note").await.unwrap();

    let (event_tx, events) = crossbeam_channel::unbounded();
    let signal: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let api = Arc::new(Pimble::new(RpcBackend::over(PimbleClient::connect(&url).await.unwrap()), "test"));
    let ctx = Context { api: &api, host: Some(c.clone()), event_tx: &event_tx, signal_ui: &signal, client_id: "test" };
    // Every event of a command in the order the window takes them.
    let run = async |cmd: BackendCommand| {
        let last = process_command(&ctx, cmd).await;
        events.try_iter().chain(last).collect::<Vec<_>>()
    };
    let says_unsaved = |event: Option<&BackendEvent>| matches!(event, Some(BackendEvent::Notice { message }) if message.contains("could not be saved to disk yet"));

    faults.fail(Faulted::Rename, "/nodes/", usize::MAX);
    let recipe = pimble_api::recipes::discussion("", None, None).unwrap();
    let (title, init) = NodeInit::of(recipe, Some(7));
    let told = run(BackendCommand::CreateAttachment { store_id, host_id, title, init }).await;
    let Some(BackendEvent::AttachmentCreated { node_id, request: Some(7), .. }) = told.first() else { panic!("{told:?}") };
    assert!(says_unsaved(told.last()), "{told:?}");
    let made = api.attachments(pimble_api::Addr::new(store_id, host_id)).await.unwrap();
    assert_eq!(made.iter().map(|n| n.id).collect::<Vec<_>>(), [*node_id]);

    // A deletion is done in the window too, then said to be unsaved.
    let told = run(BackendCommand::DeleteNode { store_id, node_id: host_id }).await;
    assert!(told.iter().any(|e| matches!(e, BackendEvent::NodeDeleted { node_id, .. } if *node_id == host_id)), "{told:?}");
    assert!(says_unsaved(told.last()), "{told:?}");

    faults.clear();
    assert!(c.save_store(store_id).await.unwrap().unsaved.is_empty());
}
