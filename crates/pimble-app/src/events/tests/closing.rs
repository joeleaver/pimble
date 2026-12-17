//! A store that does not close because its changes are on no disk, and the
//! dialog that asks (`crate::unsaved`).

use pimble_core::UnsavedStore;

use super::*;

fn opened(store: AppStore, name: &str) -> StoreId {
    let opened = pimble_core::Store::new_local(name, format!("/tmp/{name}.pimble").into());
    let id = opened.id;
    store.upsert_store(opened);
    id
}

fn refused(store_id: StoreId, name: &str) -> BackendEvent {
    let unsaved = UnsavedStore { store_id, name: name.into(), nodes: vec![NodeId::new()], reason: "its folder /x is no longer there".into() };
    BackendEvent::StoreNotClosed { store_id, unsaved: Some(unsaved), message: String::new() }
}

/// The close commands sent since: the store and whether it was forced.
fn closes(cmds: &crossbeam_channel::Receiver<BackendCommand>) -> Vec<(StoreId, bool)> {
    let sent = cmds.try_iter();
    sent.filter_map(|c| if let BackendCommand::CloseStore { store_id, force } = c { Some((store_id, force)) } else { None }).collect()
}

#[test]
fn a_store_that_is_not_saved_stays_and_the_person_is_asked() {
    let (store, events, cmds) = store_with_events();
    let (a, b) = (opened(store, "A"), opened(store, "B"));
    crate::unsaved::close(store, a);
    crate::unsaved::close(store, b);
    assert_eq!(closes(&cmds), [(a, false), (b, false)]);

    events.send(refused(a, "A")).unwrap();
    events.send(refused(b, "B")).unwrap();
    pump(store);
    assert_eq!(store.store_ids.get(), [a, b], "both rows stay");
    let asked = store.unsaved.get();
    assert!(asked.shown && !asked.trying && asked.stores.len() == 2);

    // Try again: A can be saved now, B still cannot.
    crate::unsaved::try_again(store);
    assert!(store.unsaved.get().trying);
    assert_eq!(closes(&cmds), [(a, false), (b, false)]);
    events.send(BackendEvent::StoreClosed { store_id: a }).unwrap();
    events.send(refused(b, "B")).unwrap();
    pump(store);
    assert_eq!(store.store_ids.get(), [b]);
    assert_eq!(store.unsaved.get().stores.iter().map(|s| s.store_id).collect::<Vec<_>>(), [b]);

    crate::unsaved::go_anyway(store);
    assert_eq!(closes(&cmds), [(b, true)]);
    events.send(BackendEvent::StoreClosed { store_id: b }).unwrap();
    pump(store);
    assert!(store.store_ids.get().is_empty());
    assert!(!store.unsaved.get().shown, "nothing is left to ask");
}

/// A close that failed for another reason asks nothing, and says what it was.
#[test]
fn another_failure_to_close_is_an_error() {
    let (store, events, _cmds) = store_with_events();
    let a = opened(store, "A");
    events.send(BackendEvent::StoreNotClosed { store_id: a, unsaved: None, message: "no such thing".into() }).unwrap();
    pump(store);
    assert!(!store.unsaved.get().shown);
    assert!(store.connection_status.get().contains("no such thing"));
}
