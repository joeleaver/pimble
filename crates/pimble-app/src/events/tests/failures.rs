//! A request that failed and a connection that failed are two things: the
//! first is a passing notice, only the second changes the connection state.

use super::*;
use crate::state::ConnectionState;

fn connect(events: &crossbeam_channel::Sender<BackendEvent>) {
    events.send(BackendEvent::Connected { server_addr: "127.0.0.1:1".into(), client_id: String::new() }).unwrap();
}

/// Whatever a request answers, and whether or not it names itself
/// (`NodeNotLoaded`), the connection stays what it was and no id is shown.
#[test]
fn a_failed_request_is_a_notice_and_the_connection_stays() {
    let (store, events, _commands) = store_with_events();
    connect(&events);
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    for failed in [
        BackendEvent::NodeNotLoaded { store_id, node_id, message: format!("Node not found: {node_id}") },
        BackendEvent::Error { message: format!("Node not found: {node_id}") },
        BackendEvent::Error { message: format!("Store not found: {store_id}") },
        BackendEvent::Error { message: "Pimble's server is not connected; try again.".into() },
    ] {
        store.notice.set(String::new());
        events.send(failed).unwrap();
        pump(store);
        assert!(matches!(store.connection.get(), ConnectionState::Connected));
        assert_eq!(store.connection_status.get(), "Connected");
        let notice = store.notice.get();
        assert!(!notice.is_empty() && !notice.contains(&node_id.to_string()) && !notice.contains(&store_id.to_string()), "{notice:?}");
    }
}

/// A connection that failed stands in the status bar until there is one, and
/// a request failing meanwhile does not take its place.
#[test]
fn a_failed_connection_shows_until_the_next_one() {
    let (store, events, _commands) = store_with_events();
    let why = "Error: Failed to connect: nobody answered";
    events.send(BackendEvent::ConnectionFailed { message: "Failed to connect: nobody answered".into() }).unwrap();
    events.send(BackendEvent::Error { message: "Pimble's server is not connected; try again.".into() }).unwrap();
    pump(store);
    assert!(matches!(store.connection.get(), ConnectionState::Error(_)));
    assert_eq!(store.connection_status.get(), why);
    connect(&events);
    pump(store);
    assert_eq!(store.connection_status.get(), "Connected");
}

/// A node that was not made is said as an error when no picture waited for
/// it: a request nobody knows is never swallowed.
#[test]
fn a_node_that_was_not_made_is_an_error_when_no_picture_waits() {
    let (store, events, _commands) = store_with_events();
    events.send(BackendEvent::Failed { asked: Asked::CreateNode(7), message: "No room for it.".to_string() }).unwrap();
    pump(store);
    assert_eq!(store.notice.get(), "No room for it.");
    assert!(store.pane(store.focused()).not_added.get().is_none());
}

/// "New Canvas from Picture...": the picture is stored, then its canvas is not
/// made. That is said over the pane, and the backend's warning
/// (`commands::process_command`) is the only line it leaves in the log.
#[test]
fn a_canvas_that_was_not_made_is_said_and_not_logged_again() {
    let (store, events, commands) = store_with_events();
    let (store_id, parent) = (StoreId::new(), NodeId::new());
    let png = {
        let mut out = std::io::Cursor::new(Vec::new());
        ::image::RgbaImage::from_pixel(2, 2, ::image::Rgba([1, 2, 3, 255])).write_to(&mut out, ::image::ImageFormat::Png).unwrap();
        out.into_inner()
    };
    crate::boards::add_image_nodes(store, store_id, parent, vec![(None, png)]);
    let request_id = commands
        .try_iter()
        .find_map(|c| match c {
            BackendCommand::PutBlob { request_id, .. } => Some(request_id),
            _ => None,
        })
        .expect("the picture is stored first");
    let url = pimble_core::BlobUrl::new(store_id, pimble_core::BlobId::new());
    events.send(BackendEvent::BlobStored { request_id, result: Ok(crate::protocol::StoredBlob { url, size: Some((2, 2)), notice: None }) }).unwrap();
    pump(store);
    let request = commands
        .try_iter()
        .find_map(|c| match c {
            BackendCommand::CreateNode { init: Some(init), .. } => init.request,
            _ => None,
        })
        .expect("then its canvas");
    events.send(BackendEvent::Failed { asked: Asked::CreateNode(request), message: "No room for it.".to_string() }).unwrap();
    let log = crate::pictures::logged(|| pump(store));
    assert_eq!(log, "", "the backend warned of it already");
    let said = store.pane(store.focused()).not_added.get().map(|shown| shown.sentence());
    assert_eq!(said.as_deref(), Some("The picture was not added. No room for it."));
    assert_eq!(store.notice.get(), "", "said once, over the pane");
}
