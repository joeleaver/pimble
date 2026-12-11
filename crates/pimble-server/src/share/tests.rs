use super::*;
use super::rpc::member_row;
use super::status::{Reach, Status};
use super::upkeep::grown_scope;
use crate::cloud::MemberView;
use crate::handler::LocalChange;
use pimble_rpc::{MemberRole, ShareMemberStatus, StoreChangeKind, StoreChangedNotification};
use std::collections::HashSet;
use std::time::Duration;
use pimble_core::{NodeId, StoreId, SyncState};
use pimble_host::Runtime;

fn member(status: &str, has_key: bool, role: &str) -> MemberView {
    MemberView { user_id: None, email: "m@example.com".into(), name: None, role: role.into(), status: status.into(), has_key, public_keys: None }
}

#[test]
fn a_grown_scope_never_drops_a_document_the_remote_already_published() {
    let a = NodeId::new();
    let b = NodeId::new();
    let c = NodeId::new();

    // The remote holds a document (`c`, a tombstone a tampered client
    // also unlisted, or one another owner device published) that this
    // device's own tree does not currently reach.
    let remote: HashSet<NodeId> = [a, b, c].into_iter().collect();
    let computed: HashSet<NodeId> = [a, b].into_iter().collect();
    assert_eq!(grown_scope(&remote, &computed), remote, "the union keeps what the remote already has");

    // The reverse: this device sees a document the remote has not
    // heard of yet (a fresh create); the union grows to include it.
    let remote: HashSet<NodeId> = [a].into_iter().collect();
    let computed: HashSet<NodeId> = [a, b].into_iter().collect();
    assert_eq!(grown_scope(&remote, &computed), computed, "the union grows to include a new document");

    // Neither side ever shrinks what the other already had.
    let remote: HashSet<NodeId> = [a, c].into_iter().collect();
    let computed: HashSet<NodeId> = [a, b].into_iter().collect();
    assert_eq!(grown_scope(&remote, &computed), [a, b, c].into_iter().collect(), "the union is never smaller than either side");
}

#[test]
fn a_member_is_invited_waiting_for_the_key_or_active() {
    assert_eq!(member_row(&member("invited", false, "editor")).unwrap().status, ShareMemberStatus::Invited);
    assert_eq!(member_row(&member("active", false, "reader")).unwrap().status, ShareMemberStatus::WaitingForKey);
    let active = member_row(&member("active", true, "reader")).unwrap();
    assert_eq!((active.status, active.role), (ShareMemberStatus::Active, MemberRole::Reader));
    assert!(member_row(&member("active", true, "contributor")).is_none(), "a role this build does not know is not shown as one it does");
}

#[test]
fn a_shares_state_is_the_links_then_the_scopes_then_the_keys() {
    let mut status = Status::default();
    assert!(matches!(status.state(), SyncState::Offline));
    status.reach = Reach::Pending;
    assert!(matches!(status.state(), SyncState::Syncing));
    status.reach = Reach::Settled;
    assert!(matches!(status.state(), SyncState::Synced { .. }));
    status.keys_pending = true;
    assert!(matches!(status.state(), SyncState::Syncing), "a member still without the key");
    status.reach = Reach::Offline;
    assert!(matches!(status.state(), SyncState::Offline));
}

fn change(store_id: StoreId, kind: StoreChangeKind) -> LocalChange {
    LocalChange::Store(StoreChangedNotification { store_id, change_kind: kind, source_client_id: Some("vault-link:x".into()), update: None, entry: None, at: None, format: None })
}

#[tokio::test]
async fn a_tree_change_makes_a_pass_due_a_second_after_the_last_one_and_no_later_than_five() {
    let store_id = StoreId::new();
    let node_id = NodeId::new();
    let runtime = Runtime::default();
    let mut upkeep = Upkeep::new(runtime.clone());
    assert!(upkeep.due().is_none());

    // Who is who is not the shares' business, nor is another store's tree
    // this one's. (Text is: a picture put in it may be under a share.)
    let start = runtime.now();
    upkeep.note_at(start, store_id, &change(store_id, StoreChangeKind::PeopleChanged));
    upkeep.note_at(start, StoreId::new(), &change(store_id, StoreChangeKind::MetadataUpdated { node_id }));
    assert!(upkeep.due().is_none());

    // Whoever made it: a link's own apply (a member's create) counts.
    upkeep.note_at(start, store_id, &change(store_id, StoreChangeKind::NodeCreated { node_id, parent_id: node_id }));
    assert_eq!(upkeep.due(), Some(start + UPKEEP_DEBOUNCE));

    // A run of changes puts it off, up to a point.
    for i in 1..=10 {
        upkeep.note_at(start + Duration::from_millis(800) * i, store_id, &change(store_id, StoreChangeKind::TreeStructure { node_ids: vec![node_id] }));
        assert!(upkeep.due() <= Some(start + UPKEEP_MAX_WAIT));
    }
    assert_eq!(upkeep.due(), Some(start + UPKEEP_MAX_WAIT));
}
