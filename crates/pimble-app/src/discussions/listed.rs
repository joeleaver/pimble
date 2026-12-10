//! A node's discussions and the unread ones, as the lists show them: the
//! host's panel, a board's pins and View > "Discussions...".

use super::*;

/// How many messages of discussion `(store_id, node_id)`, holding `snap`,
/// are unread.
pub(crate) fn unread_of(store_id: StoreId, node_id: NodeId, snap: &DiscussionSnapshot) -> usize {
    let me = author();
    crate::personal::with(|p| p.unread(&store_id.to_string(), &node_id.to_string(), snap, me.as_ref().map(|a| a.id.as_str())).len())
}

/// How many unread messages the discussions on node `(store_id, host)` hold,
/// of those this window knows of; tracked.
pub(crate) fn host_unread(store: AppStore, store_id: StoreId, host: NodeId) -> usize {
    store.read_version.get();
    host_discussions(store, store_id, host)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(id, listed)| listed.map(|l| unread_of(store_id, id, &l.snap)))
        .sum()
}

/// `ListAttachments` answered: the discussions' entries go in the rows,
/// their documents in the lists' copies, and their ids in the host's list.
pub(crate) fn attachments_listed(store: AppStore, store_id: StoreId, host: NodeId, nodes: Vec<Node>) {
    let ids: Vec<NodeId> = nodes.iter().filter(|n| n.node_type == node_types::DISCUSSION).map(|n| n.id).collect();
    for node in &nodes {
        take(store, store_id, node);
    }
    store.attachments.update(|map| {
        map.insert((store_id, host), ids);
    });
    crate::boards::pins_changed(store);
}

/// An attachment of `host` came, went or came back: its list is asked for
/// again where this window shows it, and the host's count.
pub(crate) fn attachment_changed(store: AppStore, store_id: StoreId, host: NodeId, node_id: NodeId, live: bool) {
    let listed = untracked(|| store.attachments.with(|map| map.contains_key(&(store_id, host))));
    if listed {
        store.send(BackendCommand::ListAttachments { store_id, node_id: host });
    }
    store.send(BackendCommand::GetNode { store_id, node_id: host });
    if !live {
        // A pane showing a deleted discussion shows nothing now.
        for pane in store.panes_discussing(store_id, node_id) {
            stop(store, pane);
            store.clear_pane(pane);
        }
    }
}

/// The discussions on node `(store_id, host)` this window knows of, tracked,
/// each as the lists hold it (`None` until its document is here).
pub(crate) fn host_discussions(store: AppStore, store_id: StoreId, host: NodeId) -> Option<Vec<(NodeId, Option<Listed>)>> {
    let ids = store.attachments.with(|map| map.get(&(store_id, host)).cloned())?;
    Some(ids.into_iter().map(|id| (id, listed(store, store_id, id))).collect())
}

/// A discussion pinned to a board: where (board coordinates) and what it is.
#[derive(Debug, Clone, PartialEq)]
pub struct BoardPin {
    pub node_id: NodeId,
    pub x: f32,
    pub y: f32,
    pub title: String,
    pub count: usize,
    pub unread: bool,
}

/// The discussions pinned to board node `(store_id, host)`'s own board, in
/// the order they were made, from what this window knows of its discussions.
pub(crate) fn board_pins(store: AppStore, store_id: StoreId, host: NodeId) -> Vec<BoardPin> {
    let ids = untracked(|| store.attachments.with(|map| map.get(&(store_id, host)).cloned())).unwrap_or_default();
    ids.into_iter()
        .filter_map(|id| {
            let held = untracked(|| listed(store, store_id, id))?;
            let count = held.snap.live_count();
            match held.snap.anchor.clone() {
                Some(pimble_discussion::Anchor::Board { board, x, y }) if board == pimble_board::BOARD_KEY => Some(BoardPin {
                    node_id: id,
                    x: x as f32,
                    y: y as f32,
                    title: row_of(store_id, id, Some(&held), 0.0).topic,
                    count,
                    unread: unread_of(store_id, id, &held.snap) > 0,
                }),
                _ => None,
            }
        })
        .collect()
}

/// The Pin tool pressed at board point `(x, y)` of board node `host`: a
/// discussion pinned there, opened beside the board once it is made.
pub(crate) fn start_pin(store: AppStore, from: PaneId, store_id: StoreId, host: NodeId, x: f32, y: f32) {
    if !store.node_access(store_id, host).allows_comment() {
        store.notice.set(pimble_core::StoreAccess::READ_ONLY_REFUSAL.to_string());
        return;
    }
    let request = next_request();
    OPEN_AFTER.with(|o| o.borrow_mut().insert(request, from));
    let mut init = init(request);
    let anchor = pimble_discussion::Anchor::Board { board: pimble_board::BOARD_KEY.to_string(), x: x as f64, y: y as f64 };
    init.content = pimble_discussion::new_content(Some(&anchor));
    store.send(BackendCommand::CreateAttachment { store_id, host_id: host, title: String::new(), init });
}

/// `ListDiscussions` answered: the discussions' entries go in the rows,
/// their documents in the lists' copies, and their ids in what View >
/// "Discussions..." lists.
pub(crate) fn discussions_listed(store: AppStore, store_id: StoreId, nodes: Vec<Node>) {
    let ids: Vec<(StoreId, NodeId)> = nodes.iter().map(|n| (store_id, n.id)).collect();
    for node in &nodes {
        take(store, store_id, node);
    }
    store.all_discussions.update(|all| {
        all.retain(|(s, _)| *s != store_id);
        all.extend(ids);
    });
}

/// View > "Discussions...": every discussion with unread messages in the
/// open stores, newest first.
pub(crate) fn open_unread(store: AppStore) {
    store.all_discussions.set(Vec::new());
    store.discussions_modal.set(true);
    let stores: Vec<StoreId> = untracked(|| store.store_data.with(|m| m.keys().copied().collect()));
    for store_id in stores {
        store.send(BackendCommand::ListDiscussions { store_id });
    }
}

/// What View > "Discussions..." shows: the discussions with unread messages,
/// newest message first; tracked.
pub(crate) fn unread_rows(store: AppStore) -> Vec<DiscussionRow> {
    store.read_version.get();
    let now = crate::boards::now_ms();
    let mut rows: Vec<(String, DiscussionRow)> = store
        .all_discussions
        .get()
        .into_iter()
        .filter_map(|(s, n)| {
            let held = listed(store, s, n)?;
            let row = row_of(s, n, Some(&held), now);
            if row.unread == 0 {
                return None;
            }
            let latest = held.snap.latest().map(|m| m.created.clone()).unwrap_or_default();
            Some((latest, row))
        })
        .collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0));
    rows.into_iter().map(|(_, r)| r).collect()
}

/// One line about a discussion for its host's list.
#[derive(Debug, Clone, PartialEq)]
pub struct DiscussionRow {
    pub store_id: StoreId,
    pub node_id: NodeId,
    pub topic: String,
    pub count: usize,
    /// "Alice: the latest message…", "No messages yet".
    pub latest: String,
    pub when: String,
    pub resolved: bool,
    pub unread: usize,
}

/// Discussion `(store_id, node_id)`'s line, from what the lists hold of it
/// (`None`: nothing yet).
pub(crate) fn row_of(store_id: StoreId, node_id: NodeId, held: Option<&Listed>, now_ms: f64) -> DiscussionRow {
    let empty = DiscussionSnapshot::default();
    let snap = held.map_or(&empty, |h| &h.snap);
    let topic = held.map(|h| h.title.trim().to_string()).unwrap_or_default();
    let latest = snap.latest();
    let first = snap.messages.iter().find(|m| m.deleted_at.is_none());
    let topic = if topic.is_empty() { first.map(|m| preview(&m.body, 48)).filter(|t| !t.is_empty()).unwrap_or_else(|| "Discussion".into()) } else { topic };
    DiscussionRow {
        store_id,
        node_id,
        topic,
        count: snap.live_count(),
        latest: match latest {
            Some(m) => match &m.author {
                Some(a) if !a.name.is_empty() => format!("{}: {}", a.name, preview(&m.body, 80)),
                _ => preview(&m.body, 80),
            },
            None => "No messages yet".to_string(),
        },
        when: latest.map(|m| ago(&m.created, now_ms)).unwrap_or_default(),
        resolved: snap.resolved.is_some(),
        unread: held.map(|h| unread_of(store_id, node_id, &h.snap)).unwrap_or(0),
    }
}
