//! Entries over the wire (docs/STRUCTURE_INDEX_CONTRACT.md section 7):
//! `listEntries`, `getEntries` and `allEntries` answer nodes without their
//! documents, read from the server's structure index, and a store's
//! notification carries the node's new entry when its entry moved.
//! `getChildren` and `getNodes` answer whole documents as before.
//!
//! Who may read which entries (a scoped member's reach) is in
//! `tests/share/entries.rs`, `entries_respect_reach`.

mod isolated;

use std::time::Duration;

use base64::Engine;
use isolated::TempServer;
use pimble_client::PimbleClient;
use pimble_core::{Node, NodeEntry, NodeId, StoreAccess, StoreId};
use pimble_crdt::NodeDoc;
use pimble_rpc::{EditOperation, StoreChangedNotification};

/// Entries as JSON, to compare them whole.
fn wire(entries: &[NodeEntry]) -> serde_json::Value {
    serde_json::to_value(entries).unwrap()
}

async fn start_server() -> (TempServer, PimbleClient) {
    let mut server = TempServer::isolated();
    server.start().await.expect("server starts");
    let client = PimbleClient::connect(format!("http://{}", server.addr())).await.expect("client connects");
    (server, client)
}

/// A store in `dir` and its root.
async fn store_in(client: &PimbleClient, dir: &std::path::Path, name: &str) -> (StoreId, NodeId) {
    client.create_store(dir.join(format!("{name}.pimble")), name).await.expect("the store is created")
}

/// Replace `node`'s text with `text`, as `client_id` typing it would: an
/// edit of the node's own document, so only what differs travels.
async fn type_text(client: &PimbleClient, store_id: StoreId, node: NodeId, client_id: &str, text: &str) {
    let mut doc = NodeDoc::load(&client.get_node(store_id, node).await.unwrap().content).unwrap();
    let before = doc.state_vector();
    doc.replace_plain_text(text).unwrap();
    let changes = base64::engine::general_purpose::STANDARD.encode(doc.diff_since(&before).unwrap());
    client.apply_edit(store_id, node, client_id, EditOperation::IncrementalChanges { changes }).await.expect("the edit is taken");
}

/// The notifications from `client_id` about `node`, up to and including the
/// first one `last` accepts.
async fn heard_until(
    sub: &mut jsonrpsee::core::client::Subscription<StoreChangedNotification>,
    client_id: &str,
    last: impl Fn(&StoreChangedNotification) -> bool,
) -> Vec<StoreChangedNotification> {
    let mut heard = Vec::new();
    loop {
        let next = tokio::time::timeout(Duration::from_secs(10), sub.next()).await.expect("a notification arrives").expect("the subscription is open").unwrap();
        if next.source_client_id.as_deref() != Some(client_id) {
            continue;
        }
        let done = last(&next);
        heard.push(next);
        if done {
            return heard;
        }
    }
}

/// What an entry and a whole node of the same moment must agree on: the
/// whole node less its document.
fn assert_same_node(entry: &NodeEntry, node: &Node) {
    assert_eq!(entry.id, node.id);
    assert_eq!(entry.parent_id, node.parent_id, "{}", node.metadata.title);
    assert_eq!(entry.node_type, node.node_type, "{}", node.metadata.title);
    assert_eq!(serde_json::to_value(&entry.metadata).unwrap(), serde_json::to_value(&node.metadata).unwrap(), "{}", node.metadata.title);
    assert_eq!(entry.stored_children, node.children, "{}: no tombstones here, so the stored list is the live one", node.metadata.title);
    assert_eq!(entry.became, node.became);
    assert_eq!(entry.attached_to, node.attached_to);
    assert_eq!(entry.deleted_at, None);
    let judged = entry.judged.as_ref().expect("every entry in an answer is judged");
    assert_eq!((judged.access, judged.attachments), (node.access, node.attachments), "{}", node.metadata.title);
}

#[tokio::test]
async fn list_entries_ship_no_documents() {
    let (_server, client) = start_server().await;
    let dir = tempfile::tempdir().unwrap();
    let (store_id, root) = store_in(&client, dir.path(), "Big").await;
    let folder = client.create_node(store_id, Some(root), "folder", "Folder").await.unwrap();
    let big = client.create_node(store_id, Some(folder), "document", "Big note").await.unwrap();
    let small = client.create_node(store_id, Some(folder), "document", "Small note").await.unwrap();
    let inner = client.create_node(store_id, Some(folder), "folder", "Inner").await.unwrap();
    client.create_node(store_id, Some(inner), "document", "Deeper").await.unwrap();
    let paragraph = "All work and no play makes the note a big one. ".repeat(20);
    let text = std::iter::repeat_n(paragraph.as_str(), 1_100).collect::<Vec<_>>().join("\n");
    assert!(text.len() > 1_000_000);
    type_text(&client, store_id, big, "seed", &text).await;
    type_text(&client, store_id, small, "seed", "a line").await;
    // A discussion on the small note: counted for it alone.
    client.create_attachment(store_id, small, "discussion", "Topic", None, Default::default()).await.unwrap();

    let answer = client.list_entries(store_id, folder).await.unwrap();
    let wire = serde_json::to_vec(&answer).unwrap().len();
    assert!(wire < 4 * 1024, "the folder's entries are {wire} bytes on the wire");
    assert_eq!(answer.store_id, store_id);
    assert_eq!(answer.epoch, answer.as_of.epoch);

    let (children_store, children) = client.get_children(store_id, folder).await.unwrap();
    assert_eq!(children_store, store_id);
    assert!(children.iter().find(|n| n.id == big).unwrap().content.len() > 1_000_000, "getChildren carries the documents");
    assert_eq!(answer.entries.iter().map(|e| e.id).collect::<Vec<_>>(), vec![big, small, inner], "the live list, in stored order");
    for (entry, node) in answer.entries.iter().zip(&children) {
        assert_same_node(entry, node);
        assert!(entry.version.epoch == answer.as_of.epoch && entry.version.seq > 0 && entry.version.seq <= answer.as_of.seq, "{}: stamped, and not after the answer", node.metadata.title);
        assert_eq!(entry.judged.as_ref().unwrap().as_of, answer.as_of);
    }
    assert!(answer.entries[0].first_line.starts_with("All work and no play"), "{}", answer.entries[0].first_line);
    assert!(answer.entries[0].first_line.len() < 200, "the first line is cut short");
    assert_eq!(answer.entries[1].first_line, "a line");
    let counted: Vec<u32> = answer.entries.iter().map(|e| e.judged.as_ref().unwrap().attachments).collect();
    assert_eq!(counted, vec![0, 1, 0], "each entry's own attachments");

    // The same entries by id, and nothing named that is not a node.
    let named = client.get_entries(store_id, vec![small, NodeId::new(), big], false).await.unwrap();
    assert_eq!(named.entries.iter().map(|e| e.id).collect::<Vec<_>>(), vec![small, big]);
    assert_eq!(named.entries[0].judged.as_ref().unwrap().attachments, 1);
    assert!(serde_json::to_vec(&named).unwrap().len() < 4 * 1024);
}

/// `getEntries` names at most `MAX_GET_ENTRIES` nodes: one more is refused
/// with a sentence that says how many it takes, and exactly that many is
/// answered.
#[tokio::test]
async fn get_entries_takes_a_bounded_list() {
    let (_server, client) = start_server().await;
    let dir = tempfile::tempdir().unwrap();
    let (store_id, root) = store_in(&client, dir.path(), "Bounded").await;
    let mut ids: Vec<NodeId> = (1..pimble_rpc::MAX_GET_ENTRIES).map(|_| NodeId::new()).collect();
    ids.push(root);
    let answer = client.get_entries(store_id, ids.clone(), false).await.expect("as many as it takes");
    assert_eq!(answer.entries.iter().map(|e| e.id).collect::<Vec<_>>(), vec![root]);

    ids.push(NodeId::new());
    let refused = client.get_entries(store_id, ids, false).await.expect_err("one more is refused").to_string();
    let want = format!("getEntries takes at most {} nodes per request, got {}", pimble_rpc::MAX_GET_ENTRIES, pimble_rpc::MAX_GET_ENTRIES + 1);
    assert!(refused.contains(&want), "{refused}");
}

#[tokio::test]
async fn get_children_still_answers_whole_documents() {
    let (_server, client) = start_server().await;
    let dir = tempfile::tempdir().unwrap();
    let (store_id, root) = store_in(&client, dir.path(), "Whole").await;
    let note = client.create_node(store_id, Some(root), "document", "Note").await.unwrap();
    type_text(&client, store_id, note, "seed", "the words in the document").await;

    let (_, children) = client.get_children(store_id, root).await.unwrap();
    assert_eq!(children.len(), 1);
    assert_eq!(NodeDoc::text_of(&children[0].content), "the words in the document");
    let nodes = client.get_nodes(store_id, vec![note]).await.unwrap();
    assert_eq!(NodeDoc::text_of(&nodes[0].content), "the words in the document");
    let wire = serde_json::to_value(&children[0]).unwrap();
    assert!(wire.get("content").is_some_and(|c| c.as_str().is_some_and(|s| !s.is_empty())), "{wire}");
    assert!(wire.get("first_line").is_none() && wire.get("version").is_none(), "a whole node is not an entry: {wire}");
}

#[tokio::test]
async fn list_entries_through_a_mount() {
    let (_server, client) = start_server().await;
    let dir = tempfile::tempdir().unwrap();
    let (source, source_root) = store_in(&client, dir.path(), "Source").await;
    let shared = client.create_node(source, Some(source_root), "folder", "Shared").await.unwrap();
    let a = client.create_node(source, Some(shared), "document", "A").await.unwrap();
    let b = client.create_node(source, Some(shared), "document", "B").await.unwrap();
    let (mounting, mounting_root) = store_in(&client, dir.path(), "Mounting").await;
    let (mount, _) = client.create_mount(mounting, mounting_root, source, shared, None).await.unwrap();

    let through = client.list_entries(mounting, mount).await.unwrap();
    assert_eq!(through.store_id, source, "the entries live in the source store");
    assert_eq!(through.entries.iter().map(|e| e.id).collect::<Vec<_>>(), vec![a, b]);
    let (children_store, children) = client.get_children(mounting, mount).await.unwrap();
    assert_eq!(children_store, source);
    for (entry, node) in through.entries.iter().zip(&children) {
        assert_same_node(entry, node);
    }
    let direct = client.list_entries(source, shared).await.unwrap();
    assert_eq!(wire(&direct.entries), wire(&through.entries), "the same entries as asking the source");
    assert_eq!(direct.as_of.epoch, through.as_of.epoch);

    // The mount node itself is an entry of the mounting store.
    let mounting_children = client.list_entries(mounting, mounting_root).await.unwrap();
    assert_eq!(mounting_children.store_id, mounting);
    assert_eq!(mounting_children.entries.iter().map(|e| (e.id, e.node_type.as_str())).collect::<Vec<_>>(), vec![(mount, "mount")]);
}

#[tokio::test]
async fn notification_carries_the_new_entry() {
    let (_server, client) = start_server().await;
    let dir = tempfile::tempdir().unwrap();
    let (store_id, root) = store_in(&client, dir.path(), "Heard").await;
    let note = client.create_node(store_id, Some(root), "document", "Note").await.unwrap();
    type_text(&client, store_id, note, "seed", "The first line\nand more").await;
    let mut sub = client.subscribe_store_changes(store_id).await.unwrap();
    let held = |sub_entry: &NodeEntry| sub_entry.id == note;

    // A rename moves the entry: the notification carries it, at its version.
    client.edit_node(store_id, note, "renamer", |doc, now| doc.set_title("Renamed", now)).await.unwrap();
    let heard = heard_until(&mut sub, "renamer", |n| n.entry.is_some()).await;
    let entry = heard.last().unwrap().entry.as_ref().unwrap();
    assert!(held(entry));
    assert_eq!(entry.metadata.title, "Renamed");
    assert_eq!(heard.last().unwrap().at, Some(entry.version));
    assert!(entry.judged.is_none(), "a notification's entry is not judged");
    let answered = client.get_entries(store_id, vec![note], false).await.unwrap();
    assert!(answered.entries[0].version.seq >= entry.version.seq);
    assert_eq!(answered.entries[0].metadata.title, "Renamed");

    // A typed hashtag moves it too: the tag is part of the entry.
    type_text(&client, store_id, note, "typist", "The first line\nand more #garden").await;
    let heard = heard_until(&mut sub, "typist", |_| true).await;
    let tagged = &heard[0];
    let entry = tagged.entry.as_ref().expect("a typed hashtag carries the entry");
    assert!(held(entry));
    assert!(entry.metadata.tags.iter().any(|t| t == "garden"), "{:?}", entry.metadata.tags);
    assert_eq!(tagged.at, Some(entry.version));

    // A plain keystroke after the first line changes nothing an entry holds.
    type_text(&client, store_id, note, "typist", "The first line\nand more #garden!").await;
    let heard = heard_until(&mut sub, "typist", |_| true).await;
    assert!(matches!(heard[0].change_kind, pimble_rpc::StoreChangeKind::ContentUpdated { node_id } if node_id == note), "{:?}", heard[0].change_kind);
    assert!(heard[0].update.is_some(), "the keystroke itself still travels");
    assert!(heard[0].entry.is_none() && heard[0].at.is_none(), "a keystroke carries no entry: {:?}", heard[0].entry);
}

#[tokio::test]
async fn all_entries_keeps_tombstones() {
    let (_server, client) = start_server().await;
    let dir = tempfile::tempdir().unwrap();
    let (store_id, root) = store_in(&client, dir.path(), "Graves").await;
    let kept = client.create_node(store_id, Some(root), "document", "Kept").await.unwrap();
    let folder = client.create_node(store_id, Some(root), "folder", "Gone").await.unwrap();
    let inside = client.create_node(store_id, Some(folder), "document", "Gone with it").await.unwrap();
    client.delete_node(store_id, folder).await.unwrap();

    let all = client.all_entries(store_id).await.unwrap();
    let by_id = |id: NodeId| all.entries.iter().find(|e| e.id == id);
    for id in [root, kept, folder, inside] {
        assert!(by_id(id).is_some(), "every document of the store is an entry");
    }
    assert_eq!(all.entries.len(), 4);
    assert!(by_id(folder).unwrap().deleted_at.is_some() && by_id(inside).unwrap().deleted_at.is_some(), "tombstones say so");
    assert!(by_id(kept).unwrap().deleted_at.is_none());
    assert!(all.entries.iter().all(|e| e.judged.as_ref().is_some_and(|j| j.access == StoreAccess::Full && j.as_of == all.as_of)));

    // The live list leaves them out; asking by id gives them only when asked.
    let listed = client.list_entries(store_id, root).await.unwrap();
    assert_eq!(listed.entries.iter().map(|e| e.id).collect::<Vec<_>>(), vec![kept]);
    let named = client.get_entries(store_id, vec![kept, folder, inside], false).await.unwrap();
    assert_eq!(named.entries.iter().map(|e| e.id).collect::<Vec<_>>(), vec![kept]);
    let named = client.get_entries(store_id, vec![kept, folder, inside], true).await.unwrap();
    assert_eq!(named.entries.iter().map(|e| e.id).collect::<Vec<_>>(), vec![kept, folder, inside]);
}
