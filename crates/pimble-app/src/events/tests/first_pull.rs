//! A replica opened while its first pull is still running
//! (`Store::awaited_roots`): a row that says it is on its way, nothing asked
//! of what is not here, and the roots fetched as they arrive.

use std::time::Duration;

use rinch::core::timer::{fire_timeout, virtual_time};

use super::*;

/// A share's replica whose root is still on its way, as
/// `cloudAddHostedStore` answers it after its wait.
fn awaited_share() -> (pimble_core::Store, NodeId) {
    let root = NodeId::new();
    let mut opened = pimble_core::Store::new_local("Shared with you", "/tmp/first-pull.pimble".into());
    opened.sync_mode = pimble_core::StoreKind::Vault;
    opened.sync_state = SyncState::Syncing;
    opened.is_replica = true;
    opened.shared_by = Some("owner@example.com".into());
    opened.root_node_id = root;
    opened.roots = vec![root];
    opened.awaited_roots = vec![root];
    (opened, root)
}

fn link_state(store_id: StoreId, state: SyncState) -> BackendEvent {
    BackendEvent::RemoteStoreChange { store_id, change_kind: pimble_rpc::StoreChangeKind::SyncStateChanged { state }, source_client_id: None }
}

/// The store's sync answer while its link works, with what is on its way.
fn syncing(store_id: StoreId, awaited: Vec<NodeId>, own: NodeId) -> BackendEvent {
    let mut answer = sync_changed(store_id, pimble_core::StoreAccess::Full, Vec::new());
    if let BackendEvent::StoreSyncChanged { state, awaited_roots, root_node_id, .. } = &mut answer {
        *state = SyncState::Syncing;
        *awaited_roots = awaited;
        *root_node_id = Some(own);
    }
    answer
}

fn row(store: AppStore) -> rinch::prelude::TreeNodeData {
    untracked(|| store.build_tree_data_structural()).remove(0)
}

fn asks_node(c: &BackendCommand, node: NodeId) -> bool {
    asks_children(c, node) || matches!(c, BackendCommand::GetNode { node_id, .. } if *node_id == node)
}

/// The bug of 2026-12-17: the app asked for the root of a share that was
/// still arriving, and showed the refusal as a broken connection.
#[test]
fn a_share_still_arriving_is_a_row_that_fills_in_by_itself() {
    let (store, events, commands) = store_with_events();
    events.send(BackendEvent::Connected { server_addr: "127.0.0.1:1".into(), client_id: String::new() }).unwrap();
    let (opened, root) = awaited_share();
    let store_id = opened.id;
    events.send(BackendEvent::StoreOpened { store: opened }).unwrap();
    events.send(syncing(store_id, vec![root], root)).unwrap();
    pump(store);

    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert!(!sent.iter().any(|c| asks_node(c, root)), "nothing is asked of a root that is not here: {sent:?}");
    assert!(sent.iter().any(|c| matches!(c, BackendCommand::SubscribeStoreChanges { store_id: s } if *s == store_id)), "its arrival is listened for");
    assert!(row(store).children.is_empty() && row(store).label.contains("loading"), "{}", row(store).label);
    assert_eq!((store.connection_status.get(), store.notice.get()), ("Connected".to_string(), String::new()));

    // The link says where it is again as the root arrives, still syncing:
    // what it holds now is asked for.
    events.send(link_state(store_id, SyncState::Syncing)).unwrap();
    pump(store);
    assert!(commands.try_iter().any(|c| matches!(c, BackendCommand::GetStoreSync { store_id: s } if s == store_id)));
    events.send(syncing(store_id, Vec::new(), root)).unwrap();
    pump(store);
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert!(sent.iter().any(|c| asks_children(c, root)) && sent.iter().any(|c| matches!(c, BackendCommand::GetNode { node_id, .. } if *node_id == root)), "{sent:?}");
    assert_eq!(row(store).children.len(), 1, "the share's folder is a row");
    assert!(!row(store).label.contains("loading"));

    // From then on its link's coming and going asks nothing of the roots.
    events.send(link_state(store_id, SyncState::Syncing)).unwrap();
    events.send(syncing(store_id, Vec::new(), root)).unwrap();
    pump(store);
    assert!(commands.try_iter().all(|c| !asks_node(&c, root) && !matches!(c, BackendCommand::GetStoreSync { .. })));
}

/// A whole encrypted store's root is made up until the pull brings the real
/// one: the made-up one is never asked for, the real one is.
#[test]
fn a_whole_store_still_arriving_takes_the_root_it_learns() {
    let (store, events, commands) = store_with_events();
    let (mut opened, made_up) = awaited_share();
    opened.roots = Vec::new();
    opened.shared_by = None;
    let store_id = opened.id;
    events.send(BackendEvent::StoreOpened { store: opened }).unwrap();
    pump(store);
    assert_eq!(store.root_node_id(store_id), None, "nothing can be made under it or link to it");

    let real = NodeId::new();
    events.send(syncing(store_id, Vec::new(), real)).unwrap();
    pump(store);
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert!(!sent.iter().any(|c| asks_node(c, made_up)), "{sent:?}");
    assert!(sent.iter().any(|c| asks_children(c, real)), "{sent:?}");
    assert_eq!(store.root_node_id(store_id), Some(real));
}

/// A share whose root is on its way is here already: it is not added again.
/// And one whose link went down says so on its badge, with no spinner.
#[test]
fn an_awaited_root_is_held_and_a_link_that_is_down_spins_nothing() {
    let (store, events, _commands) = store_with_events();
    let (opened, root) = awaited_share();
    let store_id = opened.id;
    events.send(BackendEvent::StoreOpened { store: opened }).unwrap();
    events.send(syncing(store_id, vec![root], root)).unwrap();
    pump(store);
    assert!(store.holds_root(store_id, root));
    let spinning = row(store).label;
    events.send(link_state(store_id, SyncState::Offline)).unwrap();
    pump(store);
    assert!(!row(store).label.contains("loading"));
    assert_ne!(row(store).label, spinning, "the row re-renders");
}

/// Another share of a store already here that its link found by itself (the
/// app was not asked to add it): the sync answer is what names the root,
/// first on its way and then here.
#[test]
fn a_share_the_link_found_itself_is_shown_once_it_arrives() {
    let (store, events, commands) = store_with_events();
    let (mut opened, first) = awaited_share();
    opened.awaited_roots = Vec::new();
    let store_id = opened.id;
    let second = NodeId::new();
    let says = |awaited: Vec<NodeId>| {
        let mut answer = syncing(store_id, awaited, first);
        if let BackendEvent::StoreSyncChanged { roots, .. } = &mut answer {
            *roots = Some(vec![first, second]);
        }
        answer
    };
    events.send(BackendEvent::StoreOpened { store: opened }).unwrap();
    events.send(says(vec![second])).unwrap();
    pump(store);
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert!(!sent.iter().any(|c| asks_node(c, second)), "{sent:?}");
    assert_eq!(row(store).children.len(), 1);
    assert!(row(store).label.contains("loading"));

    events.send(says(Vec::new())).unwrap();
    pump(store);
    assert!(commands.try_iter().any(|c| asks_quietly(&c, second)));
    assert_eq!(row(store).children.len(), 2);
}

/// A folder this device remembers expanded opens by itself under a root that
/// arrives late: it is not asked for while it cannot be here, and a listing
/// that failed does not keep it from being asked for again.
#[test]
fn a_remembered_folder_opens_when_the_root_arrives() {
    let (store, events, commands) = store_with_events();
    let (opened, root) = awaited_share();
    let store_id = opened.id;
    let mut folder = Node::document("Packing");
    folder.parent_id = Some(root);
    store.expanded.update(|e| {
        e.insert((store_id, folder.id));
    });
    events.send(BackendEvent::StoreOpened { store: opened }).unwrap();
    pump(store);
    assert!(!commands.try_iter().any(|c| asks_children(&c, folder.id)) && !store.children_pending_any());

    // With another share here the store's remembered rows are asked for all
    // the same, and this one's listing is refused.
    store.children_asked(store_id, folder.id);
    events.send(BackendEvent::ChildrenNotLoaded { store_id, parent_id: folder.id }).unwrap();
    events.send(syncing(store_id, Vec::new(), root)).unwrap();
    events.send(BackendEvent::ChildrenLoaded { store_id, parent_id: root, children_store_id: store_id, children: vec![crate::state::row_entry(&folder)] }).unwrap();
    pump(store);
    assert!(commands.try_iter().any(|c| asks_quietly(&c, folder.id)), "the folder opens");
}

/// Longer than a waiting mount's timer (`AppStore::mount_source_shown`).
const MOUNT_ASK: Duration = Duration::from_millis(600);

/// This test's timers on a clock that moves only when told to.
struct VirtualClock(Duration);

impl VirtualClock {
    fn new() -> Self {
        virtual_time::install();
        Self(Duration::ZERO)
    }

    fn pass(&mut self, time: Duration) {
        self.0 += time;
        let armed_before = virtual_time::next_seq();
        while let Some(timer) = virtual_time::take_due(self.0, armed_before) {
            fire_timeout(timer);
        }
        virtual_time::advance_to(self.0);
    }
}

impl Drop for VirtualClock {
    fn drop(&mut self) {
        virtual_time::uninstall();
    }
}

/// A mount left expanded whose source is still arriving is not asked for its
/// children, however often the list it is in is taken again: the state that
/// says it can be read asks.
#[test]
fn an_expanded_mount_waits_for_its_source() {
    use pimble_core::MountState;
    let mut clock = VirtualClock::new();
    let (store, events, commands) = store_with_events();
    let opened = pimble_core::Store::new_local("Home", "/tmp/home.pimble".into());
    let (store_id, root) = (opened.id, opened.root_node_id);
    store.upsert_store(opened);
    let (source_store, source_node) = (StoreId::new(), NodeId::new());
    let mount_ref = pimble_core::MountRef { source_store, source_node, source_path: None, source_remote: None };
    let mut mount = Node::document("Trips");
    mount.node_type = pimble_core::node_types::MOUNT.to_string();
    mount.parent_id = Some(root);
    store.expanded.update(|e| {
        e.insert((store_id, mount.id));
    });
    let listed = || BackendEvent::ChildrenLoaded { store_id, parent_id: root, children_store_id: store_id, children: vec![crate::state::row_entry(&mount)] };
    events.send(listed()).unwrap();
    pump(store);
    store.set_mount_state(store_id, mount.id, MountState::Connecting, mount_ref);
    events.send(listed()).unwrap();
    pump(store);
    assert!(!commands.try_iter().any(|c| asks_children(&c, mount.id)), "there is nothing to list yet");
    crate::events::row_expanded(store, store_id, mount.id);
    let pressed: Vec<BackendCommand> = commands.try_iter().collect();
    assert!(pressed.iter().any(|c| asks_mount_state(c, mount.id)), "opening its row tries the source again");
    assert!(!pressed.iter().any(|c| asks_children(c, mount.id)));

    // Its source arrives, and nothing says the mount's state changed.
    let mut source = Node::document("Trips");
    source.id = source_node;
    let arrives = || BackendEvent::Shown { view: pimble_api::View { store: source_store, nodes: vec![crate::state::row_entry(&source)], lists: Vec::new(), gone: Vec::new() } };
    events.send(arrives()).unwrap();
    pump(store);
    clock.pass(MOUNT_ASK);
    assert!(commands.try_iter().any(|c| asks_mount_state(&c, mount.id)), "its state is asked for when its source arrives");

    events
        .send(BackendEvent::RemoteStoreChange {
            store_id,
            change_kind: pimble_rpc::StoreChangeKind::MountStateChanged { node_id: mount.id, state: MountState::Live },
            source_client_id: None,
        })
        .unwrap();
    pump(store);
    assert!(commands.try_iter().any(|c| asks_quietly(&c, mount.id)), "and it opens once there is");

    // Refused after all (the source folder was not here): nothing is said,
    // and it is asked for again when that folder arrives.
    events.send(BackendEvent::ChildrenNotLoaded { store_id, parent_id: mount.id }).unwrap();
    events.send(arrives()).unwrap();
    pump(store);
    assert!(commands.try_iter().any(|c| asks_quietly(&c, mount.id)), "it opens when its source arrives");
}

/// A source whose nodes arrive by the hundred has its mount asked about once
/// for all that came before the timer, again for what comes after it, and
/// not at all once the mount can be read.
#[test]
fn a_burst_of_arrivals_asks_about_the_mount_once() {
    use pimble_core::MountState;
    let mut clock = VirtualClock::new();
    let (store, events, commands) = store_with_events();
    let (store_id, mount, source_store) = (StoreId::new(), NodeId::new(), StoreId::new());
    let source = Node::document("Trips");
    let mount_ref = pimble_core::MountRef { source_store, source_node: source.id, source_path: None, source_remote: None };
    store.set_mount_state(store_id, mount, MountState::Connecting, mount_ref.clone());
    let asks = || commands.try_iter().filter(|c| matches!(c, BackendCommand::GetMountState { node_id, pressed: false, .. } if *node_id == mount)).count();
    let burst = || {
        for _ in 0..40 {
            let view = pimble_api::View { store: source_store, nodes: vec![crate::state::row_entry(&source)], lists: Vec::new(), gone: Vec::new() };
            events.send(BackendEvent::Shown { view }).unwrap();
        }
        pump(store);
    };
    for _ in 0..2 {
        burst();
        assert_eq!(asks(), 0, "more may be on its way");
        clock.pass(MOUNT_ASK);
        assert_eq!(asks(), 1);
    }
    burst();
    store.set_mount_state(store_id, mount, MountState::Live, mount_ref);
    clock.pass(MOUNT_ASK);
    assert_eq!(asks(), 0);
}
