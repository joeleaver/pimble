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
