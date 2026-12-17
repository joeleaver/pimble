//! A long queue of events is handled a share a turn ([`EVENTS_A_TURN`]), all
//! of it and in order, however often the backend asks meanwhile.

use rinch::testing::TestApp;

use super::super::{pump_backend_events, EVENTS_A_TURN, EVENT_PROCESSOR};
use super::*;
use crate::protocol::{channels, BackendSide};
use crate::state::ServerVersion;

#[test]
fn a_long_queue_is_handled_over_several_turns() {
    let store = AppStore::new();
    let (window, BackendSide { events, .. }) = channels();
    let queue = window.event_rx.clone();
    store.backend.set(Some(window));
    let mut app = TestApp::mount(|__scope: &mut RenderScope| rsx! { div {} });
    let tree_state = UseTreeReturn::new(UseTreeOptions::default());
    EVENT_PROCESSOR.set(Some(Box::new(move || process_backend_events(store, tree_state))));

    let last = EVENTS_A_TURN * 5 / 2;
    for n in 0..=last {
        assert!(events.send(BackendEvent::ServerInfo { version: Some(n.to_string()) }));
    }
    let shown = || store.server_version.get();

    // The backend asks once for every event, all before the window draws.
    for _ in 0..last {
        pump_backend_events();
    }
    assert_eq!(shown(), Some(ServerVersion::Known((EVENTS_A_TURN - 1).to_string())), "a turn's share, the first of them");
    assert_eq!(queue.len(), last + 1 - EVENTS_A_TURN);

    // Nobody asks again: the rest comes by itself.
    app.advance_time(std::time::Duration::from_millis(1));
    assert!(queue.is_empty());
    assert_eq!(shown(), Some(ServerVersion::Known(last.to_string())));

    // And the next event is heard at once.
    events.send(BackendEvent::ServerInfo { version: None });
    pump_backend_events();
    assert_eq!(shown(), Some(ServerVersion::Unknown));
    EVENT_PROCESSOR.set(None);
}
