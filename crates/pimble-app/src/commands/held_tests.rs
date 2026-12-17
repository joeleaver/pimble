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

    let (window, crate::protocol::BackendSide { events: event_tx, .. }) = crate::protocol::channels();
    let events = window.event_rx;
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

/// A plugin is told its change was made, which is so; the person is told by
/// the app that no file holds it, since the plugin cannot.
#[tokio::test]
async fn a_plugins_change_on_no_file_yet_is_said_to_be_unsaved() {
    use pimble_core::Place;
    use pimble_plugin_host::abi::api::{ApiCall, ApiReply};
    use pimble_plugin_host::{Approval, Approved};

    let dir = tempfile::tempdir().unwrap();
    let (disk, faults) = FaultyDisk::over(pimble_host::Disk::default());
    let mut server = PimbleServer::with_config(ServerConfig { disk, ..ServerConfig::in_dir(dir.path()) });
    server.start().await.unwrap();
    let url = format!("http://{}", server.addr());
    let c = PimbleClient::connect(&url).await.unwrap();
    let (store, root) = c.create_store(dir.path().join("t.pimble"), "T").await.unwrap();
    let lane = c.create_node(store, Some(root), "document", "Lane").await.unwrap();
    let one = c.create_node(store, Some(root), "document", "One").await.unwrap();
    let two = c.create_node(store, Some(root), "document", "Two").await.unwrap();

    let (window, crate::protocol::BackendSide { events: event_tx, .. }) = crate::protocol::channels();
    let events = window.event_rx;
    let signal: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let api = Arc::new(Pimble::new(RpcBackend::over(PimbleClient::connect(&url).await.unwrap()), "test"));
    let calls = crate::plugin_calls::PluginCalls::default();
    // The plugin's answer, and what the window is told after it.
    let run = async |call: ApiCall| {
        let approval = Approval { stores: Approved::All, write: true };
        let cmd = BackendCommand::PluginCall { instance: 1, plugin_id: "kanban".into(), plugin_name: "Kanban".into(), approval, call_id: 1, call };
        assert!(calls.take(cmd, &api, &event_tx, &signal).is_none());
        // The call is over when it is in flight no more.
        while calls.in_flight() > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let mut told = events.try_iter();
        let Some(BackendEvent::PluginReply { reply, .. }) = told.next() else { panic!("no answer") };
        assert!(!matches!(reply, ApiReply::Error { .. }), "{reply:?}");
        let notices: Vec<String> = told.map(|e| if let BackendEvent::Notice { message } = e { message } else { panic!("{e:?}") }).collect();
        notices
    };
    let init = || pimble_api::recipes::document("New").into();
    let changes = || {
        [
            ApiCall::CreateNode { store, parent: lane, init: init(), place: Place::Last },
            ApiCall::CreateAttachment { store, host: lane, init: pimble_api::recipes::discussion("", None, None).unwrap().into() },
            ApiCall::CreateMount { store, parent: lane, source_store: store, source_node: two, title: None },
            ApiCall::MoveNode { store, node: one, parent: lane, place: Place::Last },
            ApiCall::MoveNodes { store, nodes: vec![one, two], parent: root, place: Place::Last },
            ApiCall::Delete { store, node: one },
            ApiCall::Undelete { store, node: one },
        ]
    };

    faults.fail(Faulted::Rename, "/nodes/", usize::MAX);
    for call in changes() {
        let which = format!("{call:?}");
        let notices = run(call).await;
        assert!(matches!(&notices[..], [one] if one.contains("could not be saved to disk yet")), "{which}: {notices:?}");
    }

    faults.clear();
    assert!(c.save_store(store).await.unwrap().unsaved.is_empty());
    for call in changes() {
        let which = format!("{call:?}");
        assert!(run(call).await.is_empty(), "{which}");
    }
}
