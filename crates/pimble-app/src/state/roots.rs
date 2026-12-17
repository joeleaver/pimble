//! The roots a store's row shows (`Store::shown_roots`): a whole store's own,
//! or the shared folders of a share's replica, less the ones that ended and
//! the ones still on their way to this device
//! (docs/NODE_DOCUMENT_CONTRACT.md section 5).

use super::*;

/// What the backend says of a store's roots. What an answer does not carry
/// (`None`) stays as it is held.
#[derive(Debug, Default, Clone, Copy)]
pub struct StoreRoots<'a> {
    /// The store's own root (`Store::root_node_id`).
    pub own: Option<NodeId>,
    /// A share's replica's roots (`Store::roots`), the whole list.
    pub roots: Option<&'a [NodeId]>,
    /// The roots that have ended, every one of them.
    pub ended: &'a [NodeId],
    /// The roots that have not arrived, every one of them.
    pub awaited: Option<&'a [NodeId]>,
}

impl<'a> From<&'a Store> for StoreRoots<'a> {
    fn from(store: &'a Store) -> Self {
        StoreRoots { own: Some(store.root_node_id), roots: Some(&store.roots), ended: &store.ended_roots, awaited: Some(&store.awaited_roots) }
    }
}

/// What changed in the roots a store's row shows (`AppStore::set_store_roots`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RootsChange {
    /// Shown until now, and ended: the share is no longer this account's.
    /// These are the ones a notice is owed for.
    pub ended: Vec<NodeId>,
    /// Shown until now and no longer among the store's roots at all, with
    /// nothing said about why.
    pub gone: Vec<NodeId>,
    /// Not shown until now: another share of the store, or one granted again.
    pub arrived: Vec<NodeId>,
}

impl RootsChange {
    pub fn is_empty(&self) -> bool {
        self.ended.is_empty() && self.gone.is_empty() && self.arrived.is_empty()
    }
}

impl AppStore {
    /// The nodes of a store this device holds the subtree of: the store's own
    /// root for a whole store, the scope roots for a partial replica — one per
    /// share of that store (docs/NODE_DOCUMENT_CONTRACT.md section 5, "The
    /// recipient's replica"), less the ones that ended or have not arrived
    /// (`Store::shown_roots`). Untracked; empty for a store the app has not
    /// registered.
    pub fn shown_roots(&self, store_id: StoreId) -> Vec<NodeId> {
        untracked(|| {
            self.store_data.with(|map| {
                map.get(&store_id).map(|sig| sig.with(|s| s.shown_roots())).unwrap_or_default()
            })
        })
    }

    /// Whether a root of this store is still on its way to this device
    /// (`Store::awaits_roots`), untracked: its row has nothing to show for it
    /// yet, and nothing can be asked of it.
    pub fn awaits_roots(&self, store_id: StoreId) -> bool {
        self.get_store_signal(store_id).is_some_and(|sig| untracked(|| sig.with(|s| s.awaits_roots())))
    }

    /// Whether the store's row says its content is on its way: a root has
    /// not arrived and the link is working on it. With the link offline or
    /// done the badge says what there is to say. Untracked.
    pub fn roots_arriving(&self, store_id: StoreId) -> bool {
        self.awaits_roots(store_id)
            && untracked(|| self.sync_data.with(|map| map.get(&store_id).is_some_and(|sig| sig.with(|(_, state)| matches!(state, pimble_core::SyncState::Syncing)))))
    }

    /// Whether `root` is one of the store's roots and has not ended: shown,
    /// or still on its way. Untracked.
    pub fn holds_root(&self, store_id: StoreId, root: NodeId) -> bool {
        self.get_store_signal(store_id).is_some_and(|sig| untracked(|| sig.with(|s| s.held_roots().contains(&root) && !s.ended_roots.contains(&root))))
    }

    /// Whether a store is a share's replica whose every share has ended
    /// (`Store::every_share_ended`): its row shows no folder, says
    /// [`NO_LONGER_SHARED_WORDS`], and offers "Remove Replica..." and nothing
    /// that changes anything. Untracked.
    pub fn every_share_ended(&self, store_id: StoreId) -> bool {
        untracked(|| {
            self.store_data
                .with(|map| map.get(&store_id).map_or(false, |sig| sig.with(|s| s.every_share_ended())))
        })
    }

    /// Bring the roots a store's row shows in line with what the backend says
    /// now ([`StoreRoots`]). Answers what changed on the screen, so the caller
    /// can say so, drop what left and fetch what arrived; the store's signal
    /// is written only when something did.
    pub fn set_store_roots(&self, store_id: StoreId, said: StoreRoots<'_>) -> RootsChange {
        let Some(sig) = self.get_store_signal(store_id) else { return RootsChange::default() };
        let was = untracked(|| sig.with(|s| s.clone()));
        let own = said.own.unwrap_or(was.root_node_id);
        let roots = said.roots.unwrap_or(&was.roots);
        // Only a root of the store can have ended, or be on its way: one it
        // lists, or a whole store's own (`Store::held_roots`).
        let held = |said: &[NodeId]| -> Vec<NodeId> {
            said.iter().copied().filter(|root| if roots.is_empty() { *root == own } else { roots.contains(root) }).collect()
        };
        let ended = held(said.ended);
        let awaited = held(said.awaited.unwrap_or(&was.awaited_roots));
        let same = |a: &[NodeId], b: &[NodeId]| a.len() == b.len() && a.iter().all(|id| b.contains(id));
        if own == was.root_node_id && roots == was.roots.as_slice() && same(&ended, &was.ended_roots) && same(&awaited, &was.awaited_roots) {
            return RootsChange::default();
        }
        sig.update(|s| {
            s.root_node_id = own;
            s.roots = roots.to_vec();
            s.ended_roots = ended.clone();
            s.awaited_roots = awaited;
        });
        let was_shown = was.shown_roots();
        let now_shown = self.shown_roots(store_id);
        let left: Vec<NodeId> = was_shown.iter().copied().filter(|root| !now_shown.contains(root)).collect();
        RootsChange {
            ended: left.iter().copied().filter(|root| ended.contains(root)).collect(),
            gone: left.iter().copied().filter(|root| !ended.contains(root)).collect(),
            arrived: now_shown.into_iter().filter(|root| !was_shown.contains(root)).collect(),
        }
    }

    /// Record that the shares rooted at `roots` have ended, beside whatever
    /// had already: the live notification names only the ones that ended
    /// just now. Answers the ones this store was showing until this moment.
    pub fn end_shares(&self, store_id: StoreId, roots: &[NodeId]) -> RootsChange {
        let Some(sig) = self.get_store_signal(store_id) else { return RootsChange::default() };
        let mut ended = untracked(|| sig.with(|s| s.ended_roots.clone()));
        for root in roots {
            if !ended.contains(root) {
                ended.push(*root);
            }
        }
        self.set_store_roots(store_id, StoreRoots { ended: &ended, ..StoreRoots::default() })
    }

    /// Whether a store is a partial replica — this device holds some shared
    /// subtrees of it rather than the whole thing, so each of those roots is a
    /// row of its own under the store row. A whole store's `roots` is empty.
    pub fn is_partial_replica(&self, store_id: StoreId) -> bool {
        untracked(|| {
            self.store_data
                .with(|map| map.get(&store_id).map_or(false, |sig| sig.with(|s| !s.roots.is_empty())))
        })
    }

    /// The node a store row draws itself from: its root, whose icon, colour
    /// and share marker the row shows as its own. A partial replica has none —
    /// the row stands for someone else's store, whose root this device does
    /// not hold, and each shared root is its own row with its own icon and
    /// badge (docs/NODE_DOCUMENT_CONTRACT.md section 5). Nor has a replica
    /// whose root is still on its way.
    pub fn store_row_node(&self, store_id: StoreId) -> Option<NodeId> {
        untracked(|| {
            self.store_data.with(|map| {
                map.get(&store_id)
                    .and_then(|sig| sig.with(|s| (s.roots.is_empty() && !s.awaited_roots.contains(&s.root_node_id)).then_some(s.root_node_id)))
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::test_fixtures::a_replica_of_two_shares;

    /// What says only which roots have ended.
    fn ended(roots: &[NodeId]) -> StoreRoots<'_> {
        StoreRoots { ended: roots, ..StoreRoots::default() }
    }

    /// An ended share's root is no row, and the store row's data says which
    /// have ended: the last one to end leaves the row with no child to
    /// change, and its menu and words snapshot that every share has ended.
    #[test]
    fn an_ended_root_is_not_a_row_and_the_store_rows_data_says_so() {
        let (app, store_id, [recipes, trips], _) = a_replica_of_two_shares();
        let before = untracked(|| app.build_tree_data_structural());
        assert_eq!(before[0].children.len(), 2);

        let change = app.end_shares(store_id, &[trips]);
        assert_eq!(change, RootsChange { ended: vec![trips], ..Default::default() });
        assert_eq!(app.shown_roots(store_id), vec![recipes]);
        assert!(!app.every_share_ended(store_id));
        assert!(app.is_partial_replica(store_id), "still a share's replica");
        let one_left = untracked(|| app.build_tree_data_structural());
        assert_eq!(one_left[0].children.iter().map(|row| row.value.clone()).collect::<Vec<_>>(), vec![format!("node_{store_id}_{recipes}")]);
        assert_ne!(before[0].label, one_left[0].label);
        assert!(app.end_shares(store_id, &[trips]).is_empty(), "told twice, nothing changes");

        let change = app.end_shares(store_id, &[recipes]);
        assert_eq!(change.ended, vec![recipes]);
        assert!(app.every_share_ended(store_id));
        assert!(app.shown_roots(store_id).is_empty(), "never the fallback to the store's root: that is the folder that ended");
        let none_left = untracked(|| app.build_tree_data_structural());
        assert_eq!(none_left.len(), 1, "the store row stays: the files do");
        assert!(none_left[0].children.is_empty());
        assert_ne!(one_left[0].label, none_left[0].label, "the row never re-renders with its ended menu");

        // Granted again: the whole set as the server has it now.
        let change = app.set_store_roots(store_id, ended(&[trips]));
        assert_eq!(change, RootsChange { arrived: vec![recipes], ..Default::default() });
        assert_eq!(app.shown_roots(store_id), vec![recipes]);
        assert!(app.set_store_roots(store_id, ended(&[trips])).is_empty());

        // A listing whose roots no longer name one at all (the browser,
        // which holds no replica): it left, and nothing says it ended.
        let change = app.set_store_roots(store_id, StoreRoots { roots: Some(&[trips]), ..StoreRoots::default() });
        assert_eq!(change, RootsChange { gone: vec![recipes], arrived: vec![trips], ..Default::default() });
    }

    /// A whole replica the account holds no more ends at its own root, as a
    /// share's replica does at its last share: no child under its row, the
    /// row's data changes, and holding it again brings the root back.
    #[test]
    fn a_whole_replica_whose_root_ended_shows_no_children() {
        let app = AppStore::new();
        let mut store = Store::new_local("Notes", "/tmp/notes.pimble".into());
        store.is_replica = true;
        let (store_id, root) = (store.id, store.root_node_id);
        app.upsert_store(store);
        let mut note = Node::document("Kept");
        note.parent_id = Some(root);
        app.set_children(store_id, root, vec![(store_id, note.id)]);
        app.upsert_node(store_id, &note);
        let before = untracked(|| app.build_tree_data_structural());
        assert_eq!(before[0].children.len(), 1);

        let change = app.set_store_roots(store_id, ended(&[root, NodeId::new()]));
        assert_eq!(change, RootsChange { ended: vec![root], ..Default::default() }, "only its own root can end");
        assert!(app.every_share_ended(store_id) && app.shown_roots(store_id).is_empty());
        let after = untracked(|| app.build_tree_data_structural());
        assert!(after[0].children.is_empty(), "the row stays, with nothing under it");
        assert_ne!(before[0].label, after[0].label, "the row re-renders with its ended menu");

        let change = app.set_store_roots(store_id, ended(&[]));
        assert_eq!(change, RootsChange { arrived: vec![root], ..Default::default() });
    }

    /// A whole encrypted replica opened before its first pull has a made-up
    /// root: no row, nothing to address. Its real root arriving is one that
    /// arrived, and nothing has left.
    #[test]
    fn a_root_on_its_way_is_not_shown_until_it_arrives() {
        let app = AppStore::new();
        let mut store = Store::new_local("Notes", "/tmp/notes.pimble".into());
        store.is_replica = true;
        store.awaited_roots = vec![store.root_node_id];
        let store_id = store.id;
        app.upsert_store(store);
        app.set_sync(store_id, None, pimble_core::SyncState::Syncing);
        assert!(app.shown_roots(store_id).is_empty() && app.awaits_roots(store_id) && app.roots_arriving(store_id));
        assert_eq!((app.root_node_id(store_id), app.store_row_node(store_id)), (None, None));
        assert!(!app.every_share_ended(store_id));
        let waiting = untracked(|| app.build_tree_data_structural());
        assert!(waiting[0].children.is_empty() && waiting[0].label.contains("loading"), "{}", waiting[0].label);
        // The link gave up for now: no spinner that never ends.
        app.set_sync(store_id, None, pimble_core::SyncState::Offline);
        assert!(!untracked(|| app.build_tree_data_structural())[0].label.contains("loading"));

        let real = NodeId::new();
        let change = app.set_store_roots(store_id, StoreRoots { own: Some(real), awaited: Some(&[]), ..StoreRoots::default() });
        assert_eq!(change, RootsChange { arrived: vec![real], ..Default::default() });
        assert_eq!((app.root_node_id(store_id), app.shown_roots(store_id)), (Some(real), vec![real]));
        assert_ne!(untracked(|| app.build_tree_data_structural())[0].label, waiting[0].label, "the row re-renders");
    }

    /// Of two shares, one still on its way: the other is shown as ever, and
    /// the awaited one is held, so it is not offered again.
    #[test]
    fn a_second_share_on_its_way_leaves_the_first_as_it_is() {
        let (app, store_id, [recipes, trips], _) = a_replica_of_two_shares();
        let change = app.set_store_roots(store_id, StoreRoots { awaited: Some(&[trips]), ..StoreRoots::default() });
        assert_eq!(change.gone, vec![trips]);
        assert_eq!(app.shown_roots(store_id), vec![recipes]);
        assert!(app.holds_root(store_id, trips) && !app.holds_root(store_id, NodeId::new()));
        assert_eq!(untracked(|| app.build_tree_data_structural())[0].children.len(), 1);
        let change = app.set_store_roots(store_id, StoreRoots { awaited: Some(&[]), ..StoreRoots::default() });
        assert_eq!(change, RootsChange { arrived: vec![trips], ..Default::default() });
    }
}
