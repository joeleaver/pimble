//! The freshness rules on a store's held entries
//! (docs/STRUCTURE_INDEX_FRESHNESS.md; contract section 9's rows for the
//! pure state). Each names the rule it pins.

use super::*;
use pimble_core::{Node, StoreId};

/// The epoch of the server's index in these tests; [`RESTARTED`] is the one
/// after a restart.
const EPOCH: u64 = 7;
const RESTARTED: u64 = 8;

fn at(seq: u64) -> EntryVersion {
    EntryVersion { epoch: EPOCH, seq }
}

/// The document part of a node, as a notification carries it.
fn part(id: NodeId, parent: Option<NodeId>, title: &str, version: EntryVersion, children: &[NodeId]) -> NodeEntry {
    let mut entry = Node::document(title).entry();
    entry.id = id;
    entry.parent_id = parent;
    entry.stored_children = children.to_vec();
    entry.version = version;
    entry.judged = None;
    entry
}

/// The same entry as an answer carries it, judged.
fn judged(mut entry: NodeEntry, access: StoreAccess, as_of: EntryVersion) -> NodeEntry {
    entry.judged = Some(Judgement { access, attachments: 0, as_of });
    entry
}

fn answer(as_of: EntryVersion, entries: Vec<NodeEntry>) -> Entries {
    Entries { store: StoreId::new(), epoch: as_of.epoch, as_of, entries }
}

fn heard(kind: StoreChangeKind, at: Option<EntryVersion>, entry: Option<NodeEntry>) -> StoreChange {
    StoreChange { store: StoreId::new(), kind, source: Some("elsewhere".into()), update: None, entry, at }
}

/// A live store held whole, every judgement as of 40: `root` lists
/// `mine` (edited) and `reading` (only read); `mine/note/child`.
struct Fixture {
    state: EntryState,
    session: u64,
    root: NodeId,
    mine: NodeId,
    reading: NodeId,
    note: NodeId,
    child: NodeId,
}

impl Fixture {
    fn new() -> Self {
        let [root, mine, reading, note, child] = [NodeId::new(), NodeId::new(), NodeId::new(), NodeId::new(), NodeId::new()];
        let mut state = EntryState::new();
        let session = next_ask();
        state.begin_session(session);
        let entries = vec![
            judged(part(root, None, "Work", at(1), &[mine, reading]), StoreAccess::Full, at(40)),
            judged(part(mine, Some(root), "Mine", at(2), &[note]), StoreAccess::Full, at(40)),
            judged(part(reading, Some(root), "Reading", at(3), &[]), StoreAccess::Read, at(40)),
            judged(part(note, Some(mine), "Note", at(10), &[child]), StoreAccess::Full, at(40)),
            judged(part(child, Some(note), "Child", at(11), &[]), StoreAccess::Full, at(40)),
        ];
        let taken = state.take_answer(next_ask(), &answer(at(40), entries), Covered::All);
        assert!(matches!(taken, Taken::Taken { .. }));
        state.complete = true;
        Fixture { state, session, root, mine, reading, note, child }
    }

    fn all(&self) -> [NodeId; 5] {
        [self.root, self.mine, self.reading, self.note, self.child]
    }

    fn access(&self, id: NodeId) -> StoreAccess {
        self.state.judgement(id).unwrap().access
    }

    fn title(&self, id: NodeId) -> &str {
        &self.state.entry(id).unwrap().metadata.title
    }

    fn hear(&mut self, change: StoreChange) -> Heard {
        self.state.hear(self.session, &change)
    }

    /// End the subscription and begin a new one.
    fn resubscribe(&mut self) {
        self.state.lost();
        self.session = next_ask();
        self.state.begin_session(self.session);
    }
}

/// Rule 3: an answer read before a rename and delivered after the rename's
/// notification does not put the old title back.
#[test]
fn older_entry_never_replaces_newer() {
    let mut f = Fixture::new();
    let asked = next_ask();
    let renamed = part(f.note, Some(f.mine), "Renamed", at(45), &[f.child]);
    let heard_it = f.hear(heard(StoreChangeKind::MetadataUpdated { node_id: f.note }, Some(at(45)), Some(renamed)));
    assert_eq!(heard_it, Heard::Taken { entry: Some(f.note), rejudged: vec![] });
    let stale = judged(part(f.note, Some(f.mine), "Note", at(10), &[f.child]), StoreAccess::Full, at(44));
    assert!(matches!(f.state.take_answer(asked, &answer(at(44), vec![stale]), Covered::Nothing), Taken::Taken { .. }));
    assert_eq!(f.title(f.note), "Renamed");
    assert_eq!(f.state.entry(f.note).unwrap().version, at(45));
}

/// Rules 4 and 5: `AccessChanged` makes every judgement not current; the
/// `Rejudge` answer, with document parts of an equal `seq`, still brings
/// its judgements.
#[test]
fn rejudge_takes_access_with_an_equal_seq() {
    let mut f = Fixture::new();
    f.hear(heard(StoreChangeKind::AccessChanged, Some(at(41)), None));
    assert!(f.all().iter().all(|id| !f.state.fresh(*id)), "the store's floor is 41");
    let rejudge = judged(part(f.note, Some(f.mine), "Note", at(10), &[f.child]), StoreAccess::Read, at(41));
    let taken = f.state.take_answer(next_ask(), &answer(at(41), vec![rejudge]), Covered::Nothing);
    assert_eq!(taken, Taken::Taken { changed: vec![f.note], removed: vec![] });
    assert_eq!(f.access(f.note), StoreAccess::Read);
    assert!(f.state.fresh(f.note));
    assert!(!f.state.fresh(f.child), "not answered, still below the floor");
}

/// Rule 4: a late answer read at 40 never undoes the `Rejudge` read at 41,
/// whichever arrives first; taken before it, it is not current.
#[test]
fn late_answer_never_undoes_a_rejudge() {
    let late = |f: &Fixture| judged(part(f.note, Some(f.mine), "Note", at(10), &[f.child]), StoreAccess::Full, at(40));
    let rejudge = |f: &Fixture| judged(part(f.note, Some(f.mine), "Note", at(10), &[f.child]), StoreAccess::Read, at(41));

    // After the Rejudge.
    let mut f = Fixture::new();
    let late_asked = next_ask();
    f.hear(heard(StoreChangeKind::AccessChanged, Some(at(41)), None));
    f.state.take_answer(next_ask(), &answer(at(41), vec![rejudge(&f)]), Covered::Nothing);
    let taken = f.state.take_answer(late_asked, &answer(at(40), vec![late(&f)]), Covered::Nothing);
    assert_eq!(taken, Taken::Taken { changed: vec![], removed: vec![] });
    assert_eq!(f.access(f.note), StoreAccess::Read);
    assert!(f.state.fresh(f.note));

    // Before the Rejudge.
    let mut f = Fixture::new();
    let late_asked = next_ask();
    f.hear(heard(StoreChangeKind::AccessChanged, Some(at(41)), None));
    f.state.take_answer(late_asked, &answer(at(40), vec![late(&f)]), Covered::Nothing);
    assert_eq!(f.access(f.note), StoreAccess::Full);
    assert!(!f.state.fresh(f.note), "as of 40 after AccessChanged at 41");
    f.state.take_answer(next_ask(), &answer(at(41), vec![rejudge(&f)]), Covered::Nothing);
    assert_eq!(f.access(f.note), StoreAccess::Read);
    assert!(f.state.fresh(f.note));
}

/// Rule 6: `AttachmentChanged` raises its host's floor alone; `NodeMoved`
/// raises the moved subtree's and derives it from the new parent, stamped
/// at the move; a node whose judgement was not current is not derived.
#[test]
fn heard_changes_raise_floors() {
    let mut f = Fixture::new();
    let attachment = NodeId::new();
    f.hear(heard(StoreChangeKind::AttachmentChanged { node_id: attachment, host_id: f.note, live: true }, Some(at(42)), None));
    assert!(!f.state.fresh(f.note));
    assert!([f.root, f.mine, f.reading, f.child].iter().all(|id| f.state.fresh(*id)));
    let mut counted = judged(part(f.note, Some(f.mine), "Note", at(10), &[f.child]), StoreAccess::Full, at(42));
    counted.judged.as_mut().unwrap().attachments = 1;
    f.state.take_answer(next_ask(), &answer(at(42), vec![counted]), Covered::Nothing);
    assert!(f.state.fresh(f.note));

    // Move Note (and Child under it) into Reading.
    let moved = part(f.note, Some(f.reading), "Note", at(43), &[f.child]);
    let kind = StoreChangeKind::NodeMoved { node_id: f.note, old_parent_id: f.mine, new_parent_id: f.reading };
    let heard_it = f.hear(heard(kind, Some(at(43)), Some(moved)));
    let Heard::Taken { entry, rejudged } = heard_it else { panic!("taken") };
    assert_eq!(entry, Some(f.note));
    assert_eq!(rejudged.into_iter().collect::<HashSet<_>>(), HashSet::from([f.note, f.child]));
    for id in [f.note, f.child] {
        let j = f.state.judgement(id).unwrap();
        assert_eq!((j.access, j.as_of), (StoreAccess::Read, at(43)));
        assert!(f.state.fresh(id));
    }
    assert_eq!(f.state.judgement(f.note).unwrap().attachments, 1, "the count is kept");

    // Child's count goes stale, then Child moves back under Mine: it
    // cannot be derived, so it stays below its floor and is asked.
    f.hear(heard(StoreChangeKind::AttachmentChanged { node_id: attachment, host_id: f.child, live: true }, Some(at(44)), None));
    let moved = part(f.child, Some(f.mine), "Child", at(45), &[]);
    let kind = StoreChangeKind::NodeMoved { node_id: f.child, old_parent_id: f.note, new_parent_id: f.mine };
    assert_eq!(f.hear(heard(kind, Some(at(45)), Some(moved))), Heard::Taken { entry: Some(f.child), rejudged: vec![] });
    assert!(!f.state.fresh(f.child));
    assert_eq!(f.access(f.child), StoreAccess::Read, "not derived");
}

/// Rule 6: `SharesEnded` raises the store-wide floor, so no judgement under
/// either scope root reads as current, nor does a late answer at 40.
#[test]
fn shares_ended_raises_the_store_floor() {
    let mut f = Fixture::new();
    let (a, b) = (f.mine, f.reading);
    let late_asked = next_ask();
    f.hear(heard(StoreChangeKind::SharesEnded { node_ids: vec![a] }, Some(at(41)), None));
    assert!([a, b, f.note, f.child].iter().all(|id| !f.state.fresh(*id)));
    let late = judged(part(b, Some(f.root), "Reading", at(3), &[]), StoreAccess::Full, at(40));
    f.state.take_answer(late_asked, &answer(at(40), vec![late]), Covered::Nothing);
    assert!(!f.state.fresh(b), "as of 40 after SharesEnded at 41");
}

/// Rule 1: an answer to a request sent while subscribing, before the ack,
/// is not taken, and the store is not live until the ack.
#[test]
fn answers_before_the_ack_are_not_taken() {
    let mut f = Fixture::new();
    f.state.lost();
    let asked = next_ask();
    assert!(!f.state.is_live());
    f.session = next_ask();
    f.state.begin_session(f.session);
    let renamed = judged(part(f.note, Some(f.mine), "Renamed", at(46), &[f.child]), StoreAccess::Full, at(46));
    assert_eq!(f.state.take_answer(asked, &answer(at(46), vec![renamed]), Covered::Nothing), Taken::NotTaken);
    assert_eq!(f.title(f.note), "Note");
}

/// Rule 1: neither an answer to a request sent in an ended session nor an
/// event of its ended stream is taken.
#[test]
fn answers_from_before_a_resubscribe_are_not_taken() {
    let mut f = Fixture::new();
    let old_session = f.session;
    let asked = next_ask();
    f.resubscribe();
    let renamed = part(f.note, Some(f.mine), "Renamed", at(46), &[f.child]);
    let answered = judged(renamed.clone(), StoreAccess::Read, at(46));
    assert_eq!(f.state.take_answer(asked, &answer(at(46), vec![answered]), Covered::Nothing), Taken::NotTaken);
    let tail = heard(StoreChangeKind::MetadataUpdated { node_id: f.note }, Some(at(46)), Some(renamed));
    assert_eq!(f.state.hear(old_session, &tail), Heard::Dropped);
    assert_eq!(f.title(f.note), "Note");
    assert_eq!(f.access(f.note), StoreAccess::Full);
}

/// Rule 2: a notification of another epoch on a live stream is not compared
/// with what is held: the store is lost and subscribed again.
#[test]
fn another_epoch_in_a_session_resubscribes() {
    let mut f = Fixture::new();
    let other = EntryVersion { epoch: RESTARTED, seq: 99 };
    let renamed = part(f.note, Some(f.mine), "Renamed", other, &[f.child]);
    let heard_it = f.hear(heard(StoreChangeKind::MetadataUpdated { node_id: f.note }, Some(other), Some(renamed)));
    assert_eq!(heard_it, Heard::Resubscribe);
    assert!(!f.state.is_live());
    assert_eq!(f.title(f.note), "Note");
}

/// Rules 4 and 5: after a reconnect nothing is current until the refresh
/// answers, whose judgements replace every held one even when the counter
/// did not move (a grant changed on another server's token).
#[test]
fn resubscribe_judges_everything_again() {
    let mut f = Fixture::new();
    f.resubscribe();
    assert!(f.all().iter().all(|id| !f.state.fresh(*id)));
    let refresh: Vec<NodeEntry> = f
        .all()
        .iter()
        .map(|id| {
            let mut entry = f.state.entry(*id).unwrap().clone();
            entry.judged = Some(Judgement { access: StoreAccess::Read, attachments: 0, as_of: at(40) });
            entry
        })
        .collect();
    let taken = f.state.take_answer(next_ask(), &answer(at(40), refresh), Covered::All);
    let Taken::Taken { removed, .. } = taken else { panic!("taken") };
    assert!(removed.is_empty());
    assert!(f.all().iter().all(|id| f.state.fresh(*id) && f.access(*id) == StoreAccess::Read));
}

/// Rule 3 on a reconnect to the same server: the refresh's entry, of the
/// same epoch and a higher `seq`, replaces the held one.
#[test]
fn reconnect_takes_its_own_refresh() {
    let mut f = Fixture::new();
    f.resubscribe();
    let renamed = judged(part(f.note, Some(f.mine), "Renamed", at(48), &[f.child]), StoreAccess::Full, at(50));
    let names = [f.note];
    let taken = f.state.take_answer(next_ask(), &answer(at(50), vec![renamed]), Covered::Named { ids: &names, include_deleted: true });
    assert_eq!(taken, Taken::Taken { changed: vec![f.note], removed: vec![] });
    assert_eq!(f.title(f.note), "Renamed");
    assert_eq!(f.state.epoch(), Some(EPOCH));
}

/// Rules 3 and 7 across a restart: the new epoch's lower `seq` still
/// replaces, and a held node the new server does not answer goes, however
/// high its old `seq`.
#[test]
fn restart_replaces_every_entry() {
    let mut f = Fixture::new();
    let renamed_at_50 = part(f.note, Some(f.mine), "Note", at(50), &[f.child]);
    f.hear(heard(StoreChangeKind::MetadataUpdated { node_id: f.note }, Some(at(50)), Some(renamed_at_50)));
    let child_at_60 = part(f.child, Some(f.note), "Child", at(60), &[]);
    f.hear(heard(StoreChangeKind::MetadataUpdated { node_id: f.child }, Some(at(60)), Some(child_at_60)));
    f.resubscribe();
    let new = |seq| EntryVersion { epoch: RESTARTED, seq };
    let refresh = vec![
        judged(part(f.root, None, "Work", new(1), &[f.mine, f.reading]), StoreAccess::Full, new(3)),
        judged(part(f.mine, Some(f.root), "Mine", new(1), &[f.note]), StoreAccess::Full, new(3)),
        judged(part(f.reading, Some(f.root), "Reading", new(1), &[]), StoreAccess::Read, new(3)),
        judged(part(f.note, Some(f.mine), "Renamed", new(3), &[]), StoreAccess::Full, new(3)),
    ];
    let taken = f.state.take_answer(next_ask(), &answer(new(3), refresh), Covered::All);
    let Taken::Taken { removed, .. } = taken else { panic!("taken") };
    assert_eq!(removed, vec![f.child]);
    assert_eq!(f.title(f.note), "Renamed");
    // Judged as of 3 in the new session, below the old session's 40: it
    // replaces that judgement all the same, and is current.
    assert_eq!(f.state.judgement(f.note).unwrap().as_of, new(3));
    assert!(f.state.fresh(f.note));
    assert!(!f.state.holds(f.child) && f.state.absent.contains(&f.child));
    assert!(f.state.live_children(f.note).is_empty());
}

/// Rule 7: a node made after the refresh was read, heard before its answer
/// arrives, stays; a node the answer does not name and that was not heard
/// of since goes.
#[test]
fn refresh_keeps_nodes_heard_after_it_was_read() {
    let mut f = Fixture::new();
    f.resubscribe();
    let asked = next_ask();
    let made = NodeId::new();
    let kind = StoreChangeKind::NodeCreated { node_id: made, parent_id: f.mine };
    f.hear(heard(kind, Some(at(61)), Some(part(made, Some(f.mine), "New", at(61), &[]))));
    assert!(f.state.holds(made), "a complete store takes a new node's entry");
    let refresh: Vec<NodeEntry> = [f.root, f.mine, f.reading, f.note]
        .iter()
        .map(|id| {
            let mut entry = f.state.entry(*id).unwrap().clone();
            entry.judged = Some(Judgement { access: StoreAccess::Full, attachments: 0, as_of: at(60) });
            entry
        })
        .collect();
    let Taken::Taken { removed, .. } = f.state.take_answer(asked, &answer(at(60), refresh), Covered::All) else { panic!("taken") };
    assert_eq!(removed, vec![f.child]);
    assert!(f.state.holds(made));
    assert!(!f.state.holds(f.child));
}

/// Rule 7 with tombstones: `allEntries` answers them, so a held tombstone
/// it answers stays; a `getEntries` without `include_deleted` does not
/// answer them, so one it leaves out stays too.
#[test]
fn all_entries_keeps_tombstones() {
    let mut f = Fixture::new();
    let mut gone = part(f.child, Some(f.note), "Child", at(41), &[]);
    gone.deleted_at = Some(chrono::Utc::now());
    let kind = StoreChangeKind::NodeDeleted { node_id: f.child, parent_id: f.note };
    f.hear(heard(kind, Some(at(41)), Some(gone.clone())));
    f.resubscribe();
    let names = [f.child];
    let taken = f.state.take_answer(next_ask(), &answer(at(42), vec![]), Covered::Named { ids: &names, include_deleted: false });
    assert_eq!(taken, Taken::Taken { changed: vec![], removed: vec![] });
    let refresh: Vec<NodeEntry> = f
        .all()
        .iter()
        .map(|id| {
            let mut entry = f.state.entry(*id).unwrap().clone();
            entry.judged = Some(Judgement { access: StoreAccess::Full, attachments: 0, as_of: at(42) });
            entry
        })
        .collect();
    let Taken::Taken { removed, .. } = f.state.take_answer(next_ask(), &answer(at(42), refresh), Covered::All) else { panic!("taken") };
    assert!(removed.is_empty());
    assert!(f.state.entry(f.child).unwrap().deleted_at.is_some());
    assert!(!f.state.absent.contains(&f.child));
    assert!(f.state.live_children(f.note).is_empty(), "a tombstone is not a live child");
}

/// `live_children`: the stored list less held children that name another
/// parent, are deleted or are attachments, and less ids known absent;
/// ids not held are kept while the store is not held whole, and left out
/// once it is (every node the principal may read is held then).
#[test]
fn live_children_reads_the_held_entries() {
    let mut f = Fixture::new();
    let [elsewhere, deleted, attached, unheld, absent, live] = [(); 6].map(|_| NodeId::new());
    let list = [elsewhere, deleted, attached, unheld, absent, live];
    let mut entries = vec![judged(part(f.reading, Some(f.root), "Reading", at(4), &list), StoreAccess::Read, at(40))];
    entries.push(judged(part(elsewhere, Some(f.mine), "Elsewhere", at(5), &[]), StoreAccess::Full, at(40)));
    let mut d = part(deleted, Some(f.reading), "Deleted", at(5), &[]);
    d.deleted_at = Some(chrono::Utc::now());
    entries.push(judged(d, StoreAccess::Read, at(40)));
    let mut a = part(attached, Some(f.reading), "Attached", at(5), &[]);
    a.attached_to = Some(f.reading);
    entries.push(judged(a, StoreAccess::Read, at(40)));
    entries.push(judged(part(live, Some(f.reading), "Live", at(5), &[]), StoreAccess::Read, at(40)));
    f.state.take_answer(next_ask(), &answer(at(40), entries), Covered::Nothing);
    f.state.absent.insert(absent);
    assert_eq!(f.state.live_children(f.reading), vec![live]);
    f.state.complete = false;
    assert_eq!(f.state.live_children(f.reading), vec![unheld, live]);
}

/// A node made elsewhere is held from the change that announces it, on a
/// store not held whole too: the change carries its whole entry. A change
/// to a node not held carries an entry that is not taken.
#[test]
fn a_node_made_elsewhere_is_held_from_its_announcement() {
    let mut f = Fixture::new();
    f.state.complete = false;
    let made = NodeId::new();
    let kind = StoreChangeKind::NodeCreated { node_id: made, parent_id: f.reading };
    f.hear(heard(kind, Some(at(41)), Some(part(made, Some(f.reading), "New", at(41), &[]))));
    assert_eq!(f.title(made), "New");
    let other = NodeId::new();
    let kind = StoreChangeKind::MetadataUpdated { node_id: other };
    f.hear(heard(kind, Some(at(42)), Some(part(other, Some(f.reading), "Renamed", at(42), &[]))));
    assert!(!f.state.holds(other));
}

/// Rule 6 for a node made elsewhere: judged as its parent is, as of the
/// change, with no attachments; a share's root keeps its own judgement.
#[test]
fn a_node_made_elsewhere_is_judged_as_its_parent() {
    let mut f = Fixture::new();
    let made = NodeId::new();
    let kind = StoreChangeKind::NodeCreated { node_id: made, parent_id: f.reading };
    let heard_it = f.hear(heard(kind, Some(at(41)), Some(part(made, Some(f.reading), "New", at(41), &[]))));
    assert_eq!(heard_it, Heard::Taken { entry: Some(made), rejudged: vec![made] });
    let j = *f.state.judgement(made).unwrap();
    assert_eq!((j.access, j.attachments, j.as_of), (StoreAccess::Read, 0, at(41)));
    assert!(f.state.fresh(made));

    // A share's root moved under Reading keeps its own judgement, and is
    // asked.
    let mut root_of_share = part(f.note, Some(f.reading), "Note", at(42), &[f.child]);
    root_of_share.metadata.custom.insert(custom_keys::SHARE.into(), serde_json::json!({}));
    let kind = StoreChangeKind::NodeMoved { node_id: f.note, old_parent_id: f.mine, new_parent_id: f.reading };
    f.hear(heard(kind, Some(at(42)), Some(root_of_share)));
    assert_eq!(f.access(f.note), StoreAccess::Full);
    assert!(!f.state.fresh(f.note) && !f.state.fresh(f.child), "nothing derived under a parent not current");
}
