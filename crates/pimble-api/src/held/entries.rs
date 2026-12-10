//! What this client holds of a store's structure, as entries, and the rules
//! that keep it current (docs/STRUCTURE_INDEX_FRESHNESS.md, part of
//! docs/STRUCTURE_INDEX_CONTRACT.md section 6.2): each node's entry (its
//! document part, by [`NodeEntry::version`]) and what the server judged of
//! it (by [`Judgement::as_of`] and the session it came in), the session and
//! epoch of the store's subscription, and the floors that heard changes
//! raise. Pure and I/O-free: [`crate::Pimble`] asks and subscribes around
//! it and hands it what arrives, in whatever order it arrives.
//!
//! The rules are numbered as the freshness document numbers them.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use pimble_core::{custom_keys, EntryVersion, Judgement, NodeEntry, NodeId, StoreAccess};
use pimble_rpc::StoreChangeKind;

use crate::backend::{document_of, Entries, StoreChange};

/// The next value of the one process-wide counter that both a store's
/// session (taken at its subscription's ack) and every request's `asked_at`
/// (taken when it is sent) are drawn from. No two values are equal, so an
/// answer to a request sent before a session began is told apart from one
/// sent after, whichever store it turns out to come from (rule 1).
pub fn next_ask() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// A judgement as it is held: what the server judged, as of when, and the
/// session it was taken in (rules 4 and 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeldJudgement {
    pub access: StoreAccess,
    pub attachments: u32,
    pub as_of: EntryVersion,
    pub session: u64,
}

/// Which held ids an answer speaks for, so that one it does not answer is
/// no longer held (rule 7).
#[derive(Debug, Clone, Copy)]
pub enum Covered<'a> {
    /// A listing (`listEntries`, `matchNodes`): it says nothing of a node it
    /// does not name.
    Nothing,
    /// A `getEntries` of these ids. Without `include_deleted` it does not
    /// answer a tombstone, so a held tombstone it leaves out stays.
    Named { ids: &'a [NodeId], include_deleted: bool },
    /// `allEntries`: every node the principal may read, tombstones
    /// included.
    All,
}

/// What came of an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Taken {
    /// Not taken (rule 1): the store is not live, or its session began
    /// after the request was sent. The caller asks again in the current
    /// session and never hands this answer on.
    NotTaken,
    /// The answer is of another epoch than the session's (rule 2): the
    /// store is no longer live, and the caller subscribes again.
    Resubscribe,
    /// Taken. `changed`: the nodes whose held entry was replaced or added,
    /// or whose judged access or attachments changed. `removed`: held nodes
    /// the answer covered and did not answer, no longer held and marked
    /// absent (rule 7).
    Taken { changed: Vec<NodeId>, removed: Vec<NodeId> },
}

/// What came of a change heard on a store's subscription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Heard {
    /// Not from the store's current stream (rule 1), so not taken.
    Dropped,
    /// Of another epoch than the session's (rule 2): the store is no longer
    /// live, and the caller subscribes again.
    Resubscribe,
    /// Taken. `entry`: the node whose held entry the change replaced or
    /// added. `rejudged`: held nodes whose access was derived again with
    /// another access than they had, or for the first time (rule 6).
    Taken { entry: Option<NodeId>, rejudged: Vec<NodeId> },
}

/// A store's held entries and judgements, and the session, epoch and floors
/// that say which of them are current (docs/STRUCTURE_INDEX_FRESHNESS.md).
#[derive(Debug, Default)]
pub struct EntryState {
    /// Document parts, `judged` always `None`: a node's judgement is held
    /// apart, in `judged`, on its own clock.
    entries: HashMap<NodeId, NodeEntry>,
    judged: HashMap<NodeId, HeldJudgement>,
    /// The current session's floor per node (rule 6), beside `floor`.
    floors: HashMap<NodeId, u64>,
    /// The current session's store-wide floor (rule 6).
    floor: u64,
    /// The current subscription's session; `None` while not live.
    session: Option<u64>,
    /// The current session's epoch, once a message carried one (rule 2).
    epoch: Option<u64>,
    /// Ids asked for and not handed over (deleted, outside the principal's
    /// scope): not asked for again until a change names them.
    pub absent: HashSet<NodeId>,
    /// Every node the principal may read is held (`allEntries`): an entry
    /// heard of a node not held is then a new node's, and is taken.
    pub complete: bool,
}

impl EntryState {
    pub fn new() -> Self {
        Self::default()
    }

    /// The store's subscription was acknowledged: `session` (from
    /// [`next_ask`], taken at the ack) is current and the store is live.
    /// Every judgement taken before is no longer current (rule 5), and the
    /// session adopts the epoch of its first message carrying one (rule 2).
    /// Floors belong to a session: the new one's are raised by what it
    /// hears.
    pub fn begin_session(&mut self, session: u64) {
        self.session = Some(session);
        self.epoch = None;
        self.floor = 0;
        self.floors.clear();
    }

    /// The store's subscription ended: nothing held is known to be current
    /// until a new session begins. What is held stays, to be refreshed.
    pub fn lost(&mut self) {
        self.session = None;
    }

    pub fn session(&self) -> Option<u64> {
        self.session
    }

    pub fn epoch(&self) -> Option<u64> {
        self.epoch
    }

    pub fn is_live(&self) -> bool {
        self.session.is_some()
    }

    /// The held document part of `id` (its `judged` is `None`: see
    /// [`EntryState::judgement`]).
    pub fn entry(&self, id: NodeId) -> Option<&NodeEntry> {
        self.entries.get(&id)
    }

    pub fn judgement(&self, id: NodeId) -> Option<&HeldJudgement> {
        self.judged.get(&id)
    }

    pub fn holds(&self, id: NodeId) -> bool {
        self.entries.contains_key(&id)
    }

    pub fn entries(&self) -> impl Iterator<Item = &NodeEntry> {
        self.entries.values()
    }

    /// Every held id, for the refresh that asks them again.
    pub fn ids(&self) -> Vec<NodeId> {
        self.entries.keys().copied().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether `id` is held with a judgement that is current (rule 5): taken
    /// in this session, as of at least the store's floor and the node's.
    pub fn fresh(&self, id: NodeId) -> bool {
        let Some(session) = self.session else { return false };
        let floor = self.floor.max(self.floors.get(&id).copied().unwrap_or(0));
        self.entries.contains_key(&id) && self.judged.get(&id).is_some_and(|j| j.session == session && j.as_of.seq >= floor)
    }

    /// The children of `id` as they are live: its stored list, each held
    /// child kept only if it names `id` as its parent and is neither deleted
    /// nor an attachment. A child not held is kept unless it was asked for
    /// and not handed over, so a count is right before it is read; on a
    /// `complete` store every node the principal may read is held, so one
    /// not held is not live for it and is left out (`Tree::get_children`).
    pub fn live_children(&self, id: NodeId) -> Vec<NodeId> {
        let Some(entry) = self.entries.get(&id) else { return Vec::new() };
        let live = |c: &NodeId| match self.entries.get(c) {
            Some(child) => child.parent_id == Some(id) && child.deleted_at.is_none() && child.attached_to.is_none(),
            None => !self.complete && !self.absent.contains(c),
        };
        entry.stored_children.iter().copied().filter(live).collect()
    }

    /// Take an answer to a request sent at `asked_at` (from [`next_ask`]),
    /// covering what `covered` says. Rule 1 decides whether it is taken,
    /// rule 2 its epoch, rule 3 each document part, rule 4 each judgement
    /// (a refused document part still offers its judgement), and rule 7
    /// what it covered and did not answer: the resubscribe's refresh is an
    /// answer taken here with [`Covered::All`] or [`Covered::Named`].
    pub fn take_answer(&mut self, asked_at: u64, answer: &Entries, covered: Covered<'_>) -> Taken {
        let Some(session) = self.session else { return Taken::NotTaken };
        if session >= asked_at {
            return Taken::NotTaken;
        }
        let one_epoch = answer
            .entries
            .iter()
            .all(|e| e.version.epoch == answer.epoch && e.judged.is_none_or(|j| j.as_of.epoch == answer.epoch));
        if answer.as_of.epoch != answer.epoch || !one_epoch || !self.adopt_epoch(answer.epoch) {
            self.lost();
            return Taken::Resubscribe;
        }
        let mut changed = Vec::new();
        let mut answered = HashSet::new();
        for incoming in &answer.entries {
            answered.insert(incoming.id);
            self.absent.remove(&incoming.id);
            let mut entry_changed = self.take_document_part(incoming);
            if let Some(judgement) = incoming.judged {
                entry_changed |= self.take_judgement(incoming.id, judgement, session);
            }
            if entry_changed {
                changed.push(incoming.id);
            }
        }
        let removed = self.remove_unanswered(&answered, answer.as_of, covered);
        Taken::Taken { changed, removed }
    }

    /// Take a change heard on the stream of session `stream_session`. Rule
    /// 1 drops another stream's, rule 2 resubscribes on another epoch, rule
    /// 3 takes its entry (for a node held, a node the change made, or any
    /// once the store is complete; never a judgement, rule 4), and rule 6
    /// raises the floors and derives a moved or new subtree's access from
    /// its parent. A node made elsewhere is announced with its whole entry,
    /// so it is held from that, as its parent's list names it.
    pub fn hear(&mut self, stream_session: u64, change: &StoreChange) -> Heard {
        if self.session != Some(stream_session) {
            return Heard::Dropped;
        }
        let epochs = change.at.map(|at| at.epoch).into_iter().chain(change.entry.as_ref().map(|e| e.version.epoch));
        for epoch in epochs {
            if !self.adopt_epoch(epoch) {
                self.lost();
                return Heard::Resubscribe;
            }
        }
        if let Some(at) = change.at {
            match &change.kind {
                StoreChangeKind::AccessChanged | StoreChangeKind::SharesEnded { .. } => self.floor = self.floor.max(at.seq),
                StoreChangeKind::AttachmentChanged { host_id, .. } => self.raise_floor(*host_id, at.seq),
                _ => {}
            }
        }
        if let Some(id) = document_of(&change.kind) {
            // Asked for before and not there; it may be now (put back, or
            // newly in scope).
            self.absent.remove(&id);
        }
        let mut entry = None;
        if let Some(incoming) = &change.entry {
            let made = matches!(change.kind, StoreChangeKind::NodeCreated { node_id, .. } if node_id == incoming.id);
            if self.complete || made || self.entries.contains_key(&incoming.id) {
                self.absent.remove(&incoming.id);
                if self.take_document_part(incoming) {
                    entry = Some(incoming.id);
                }
            }
        }
        let rejudged = match (&change.kind, change.at) {
            (StoreChangeKind::NodeMoved { node_id, .. }, Some(at)) => {
                let subtree = self.subtree(*node_id);
                let was_current: HashSet<NodeId> = subtree.iter().copied().filter(|n| self.fresh(*n)).collect();
                for n in &subtree {
                    self.raise_floor(*n, at.seq);
                }
                self.inherit(&subtree, at, &was_current, None)
            }
            (StoreChangeKind::NodeMoved { node_id, .. }, None) => {
                // A move with no point in the store's history to stamp a
                // judgement with: the subtree's judgements are asked again.
                for n in self.subtree(*node_id) {
                    self.judged.remove(&n);
                }
                Vec::new()
            }
            (StoreChangeKind::NodeCreated { node_id, .. }, Some(at)) => {
                let subtree = self.subtree(*node_id);
                let was_current: HashSet<NodeId> = subtree.iter().copied().filter(|n| self.fresh(*n)).collect();
                self.inherit(&subtree, at, &was_current, Some(*node_id))
            }
            _ => Vec::new(),
        };
        Heard::Taken { entry, rejudged }
    }

    /// Adopt `epoch` as the session's if it has none yet; whether the
    /// message is of the session's epoch (rule 2).
    fn adopt_epoch(&mut self, epoch: u64) -> bool {
        match self.epoch {
            None => {
                self.epoch = Some(epoch);
                true
            }
            Some(held) => held == epoch,
        }
    }

    fn raise_floor(&mut self, id: NodeId, seq: u64) {
        let floor = self.floors.entry(id).or_insert(0);
        *floor = (*floor).max(seq);
    }

    /// Rule 3: an incoming document part (of the session's epoch, checked
    /// by the caller) replaces the held one when that is of another epoch
    /// or the incoming `seq` is greater. Answers whether it was taken.
    fn take_document_part(&mut self, incoming: &NodeEntry) -> bool {
        let replace = match self.entries.get(&incoming.id) {
            None => true,
            Some(held) => Some(held.version.epoch) != self.epoch || incoming.version.seq > held.version.seq,
        };
        if replace {
            let mut part = incoming.clone();
            part.judged = None;
            self.entries.insert(incoming.id, part);
        }
        replace
    }

    /// Rule 4: an answer's judgement replaces the held one when that was
    /// taken in an earlier session, or the incoming `as_of.seq` is at least
    /// its. Answers whether what is judged (access, attachments) changed.
    fn take_judgement(&mut self, id: NodeId, judgement: Judgement, session: u64) -> bool {
        let held = self.judged.get(&id).copied();
        if held.is_some_and(|h| h.session == session && judgement.as_of.seq < h.as_of.seq) {
            return false;
        }
        self.judged.insert(id, HeldJudgement { access: judgement.access, attachments: judgement.attachments, as_of: judgement.as_of, session });
        held.is_none_or(|h| h.access != judgement.access || h.attachments != judgement.attachments)
    }

    /// Rule 7: what an answer read at `as_of` covered and did not answer is
    /// no longer held, and is marked absent, unless it was heard of on the
    /// stream after the answer was read (a held entry of the session's
    /// epoch whose `seq` is above the answer's).
    fn remove_unanswered(&mut self, answered: &HashSet<NodeId>, as_of: EntryVersion, covered: Covered<'_>) -> Vec<NodeId> {
        let candidates: Vec<NodeId> = match covered {
            Covered::Nothing => return Vec::new(),
            Covered::All => self.entries.keys().copied().collect(),
            Covered::Named { ids, include_deleted } => ids
                .iter()
                .copied()
                .filter(|id| include_deleted || self.entries.get(id).is_none_or(|held| held.deleted_at.is_none()))
                .collect(),
        };
        let mut removed = Vec::new();
        for id in candidates {
            if answered.contains(&id) {
                continue;
            }
            let Some(held) = self.entries.get(&id) else {
                self.absent.insert(id);
                continue;
            };
            if Some(held.version.epoch) == self.epoch && held.version.seq > as_of.seq {
                continue;
            }
            self.entries.remove(&id);
            self.judged.remove(&id);
            self.floors.remove(&id);
            self.absent.insert(id);
            removed.push(id);
        }
        removed
    }

    /// `id` and the held nodes under it, each after its parent: the
    /// children each held node lists that name it as their parent, deleted
    /// ones included, attachments left out (they are not in the tree).
    fn subtree(&self, id: NodeId) -> Vec<NodeId> {
        let mut order = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![id];
        while let Some(n) = stack.pop() {
            let Some(entry) = self.entries.get(&n) else { continue };
            if entry.attached_to.is_some() || !seen.insert(n) {
                continue;
            }
            order.push(n);
            let under = entry.stored_children.iter().copied();
            stack.extend(under.filter(|c| self.entries.get(c).is_some_and(|child| child.parent_id == Some(n))));
        }
        order
    }

    /// Derive again what this principal may do with the nodes of `subtree`
    /// (each after its parent) from where they now are, stamped `as_of =
    /// at` (rule 6; what `HeldStore::inherit` does over documents): a node
    /// takes its parent's access, which is how every holder judges it (a
    /// share's role reaches what is under its root; a replica's read-only
    /// roots make what is under them read-only). Only from a parent whose
    /// own judgement is current, and only for a node whose attachment count
    /// is known: its judgement was current before this change, or it is
    /// `created` and holds none (a new node has no attachments). A node
    /// already current (judged after the change) is left; a share's root
    /// keeps its own judgement; a node not derived keeps its floor and is
    /// asked. Answers the nodes whose access was derived with another
    /// access than they had, or for the first time.
    fn inherit(&mut self, subtree: &[NodeId], at: EntryVersion, was_current: &HashSet<NodeId>, created: Option<NodeId>) -> Vec<NodeId> {
        let Some(session) = self.session else { return Vec::new() };
        let mut changed = Vec::new();
        for &n in subtree {
            if self.fresh(n) {
                continue;
            }
            let Some(entry) = self.entries.get(&n) else { continue };
            if entry.metadata.custom.contains_key(custom_keys::SHARE) && self.judged.contains_key(&n) {
                continue;
            }
            let Some(parent) = entry.parent_id.filter(|p| self.fresh(*p)) else { continue };
            let parent_access = self.judged[&parent].access;
            let held = self.judged.get(&n).copied();
            let attachments = match held {
                Some(h) if was_current.contains(&n) => h.attachments,
                None if created == Some(n) => 0,
                _ => continue,
            };
            self.judged.insert(n, HeldJudgement { access: parent_access, attachments, as_of: at, session });
            if held.is_none_or(|h| h.access != parent_access) {
                changed.push(n);
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests;
