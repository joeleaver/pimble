//! An import into a store that does not take everything.

use super::*;
use pimble_crdt::Block;

/// A store in memory that fails where it is told to.
#[derive(Default)]
struct Store {
    docs: Vec<(NodeId, Option<NodeId>, String, NodeDoc)>,
    /// Titles whose `CreateNode` fails.
    refuses: Vec<&'static str>,
    /// Titles made, but said to be on no file yet.
    does_not_save: Vec<&'static str>,
    /// Titles whose next `n` content writes fail.
    loses_text: Vec<(&'static str, usize)>,
    /// Titles deleted once they hold `n` notes: nothing more is made under
    /// them, as the server makes nothing under a deleted note.
    deleted_after: Vec<(&'static str, usize)>,
    takes_pictures: bool,
    creates: usize,
}

const DENIED: &str = "IO error: Access is denied. (os error 5)";

impl Store {
    fn title(&self, id: NodeId) -> String {
        self.docs.iter().find(|d| d.0 == id).unwrap().2.clone()
    }
    fn deleted(&self, id: NodeId) -> bool {
        let title = self.title(id);
        let held = self.docs.iter().filter(|d| d.1 == Some(id)).count();
        self.deleted_after.iter().any(|(t, n)| *t == title && held >= *n)
    }
    fn titles(&self) -> Vec<&str> {
        self.docs.iter().map(|d| d.2.as_str()).collect()
    }
}

impl Runner for Store {
    async fn run(&mut self, cmd: BackendCommand) -> Option<BackendEvent> {
        let denied = || Some(BackendEvent::Error { message: DENIED.into() });
        match cmd {
            BackendCommand::CreateNode { store_id, parent_id, title, .. } => {
                self.creates += 1;
                if self.refuses.iter().any(|t| *t == title) {
                    return denied();
                }
                if let Some(parent) = parent_id.filter(|p| self.docs.iter().any(|d| d.0 == *p) && self.deleted(*p)) {
                    return Some(BackendEvent::Error { message: format!("Node not found: {parent}") });
                }
                let mut doc = NodeDoc::new();
                doc.init(node_types::DOCUMENT, &title, parent_id, "2026-12-17T00:00:00Z").unwrap();
                let unsaved = self.does_not_save.iter().any(|t| *t == title).then(|| DENIED.to_string());
                let node_id = NodeId::new();
                self.docs.push((node_id, parent_id, title, doc));
                Some(BackendEvent::NodeCreated { store_id, parent_id, node_id, request: None, unsaved })
            }
            BackendCommand::GetNode { node_id, .. } | BackendCommand::ApplyUpdate { node_id, .. } if self.deleted(node_id) => {
                Some(BackendEvent::Error { message: format!("Node not found: {node_id}") })
            }
            BackendCommand::GetNode { store_id, node_id } => {
                let doc = &self.docs.iter().find(|d| d.0 == node_id).unwrap().3;
                let mut node = pimble_core::Node::document("");
                node.content = doc.save();
                Some(BackendEvent::NodeLoaded { store_id, node })
            }
            BackendCommand::ApplyUpdate { store_id, node_id, update } => {
                let title = self.title(node_id);
                if let Some((_, left)) = self.loses_text.iter_mut().find(|(t, left)| *t == title && *left > 0) {
                    *left -= 1;
                    return denied();
                }
                self.docs.iter_mut().find(|d| d.0 == node_id).unwrap().3.apply_update(&update).unwrap();
                Some(BackendEvent::NodeContentUpdated { store_id, node_id })
            }
            BackendCommand::StorePicture { store_id, .. } => {
                let blob = StoredBlob { url: pimble_core::BlobUrl { store: store_id, blob: pimble_core::BlobId::new() }, size: None, notice: None };
                Some(BackendEvent::BlobStored { request_id: 0, result: if self.takes_pictures { Ok(blob) } else { Err(DENIED.into()) } })
            }
            BackendCommand::SaveStore { store_id } => {
                let unsaved: Vec<NodeId> = self.docs.iter().filter(|d| self.does_not_save.iter().any(|t| *t == d.2)).map(|d| d.0).collect();
                let reason = (!unsaved.is_empty()).then(|| DENIED.to_string());
                Some(BackendEvent::StoreSaved { store_id, unsaved, reason })
            }
            BackendCommand::ResolveLink { url, hops } => {
                let (store_id, node_id) = (url.store, url.node);
                let known = self.docs.iter().any(|d| d.0 == node_id);
                let resolution = match () {
                    _ if known && self.deleted(node_id) => LinkResolution::Deleted { store_id, node_id },
                    _ if known => LinkResolution::Live { store_id, node_id },
                    _ => LinkResolution::Missing,
                };
                Some(BackendEvent::LinkResolved { url, hops, resolution })
            }
            other => panic!("{other:?}"),
        }
    }
}

fn note(title: &str, children: Vec<Imported>) -> Imported {
    let mut item = Imported::document(title, vec![Block::plain(title)]);
    item.children = children;
    item
}

async fn imported(store: &mut Store, tree: &Imported) -> (usize, LeftOut) {
    match write(store, StoreId::new(), Some(NodeId::new()), tree).await {
        BackendEvent::Imported { count, left_out, .. } => (count, left_out),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_whole_import_leaves_nothing_out() {
    let mut store = Store::default();
    let (count, left_out) = imported(&mut store, &note("Book", vec![note("One", vec![note("Scene", vec![])]), note("Two", vec![])])).await;
    assert_eq!((count, left_out.is_empty()), (4, true), "{left_out:?}");
}

/// A note that cannot be made costs itself and what is under it; its
/// siblings arrive, and the answer names what did not.
#[tokio::test]
async fn one_note_that_cannot_be_made_does_not_end_the_import() {
    let mut store = Store { refuses: vec!["One"], ..Default::default() };
    let (count, left_out) = imported(&mut store, &note("Book", vec![note("One", vec![note("Scene", vec![])]), note("Two", vec![note("Last", vec![])])])).await;
    assert_eq!(store.titles(), ["Book", "Two", "Last"]);
    assert_eq!(count, 3);
    assert_eq!(left_out.sentences(), "2 notes were left out: \"One\" and \"Scene\". The reason: IO error: Access is denied. (os error 5).");
}

/// A folder deleted while the import fills it: what was still to go in it
/// is left out and named, it does not count toward giving up, and the rest
/// of the import is made.
#[tokio::test]
async fn a_folder_deleted_meanwhile_leaves_out_only_what_goes_in_it() {
    let mut store = Store { deleted_after: vec![("Draft", 1)], ..Default::default() };
    let scenes = (0..5).map(|i| note(&format!("S{i}"), vec![])).collect();
    let tree = note("Book", vec![note("Draft", scenes), note("After", vec![note("Under", vec![])])]);
    let (count, left_out) = imported(&mut store, &tree).await;
    assert_eq!(store.titles(), ["Book", "Draft", "After", "Under", "S0"]);
    assert_eq!(count, 5);
    assert_eq!(left_out.notes, ["S1", "S2", "S3", "S4"]);
    assert_eq!(left_out.reason.as_deref(), Some("\"Draft\" was deleted while the import ran"));
}

/// A note deleted as soon as it is made, before its text is written: not
/// counted as text the store lost, and the notice names the deletion.
#[tokio::test]
async fn a_note_deleted_before_its_text_is_not_text_left_out() {
    let mut store = Store { deleted_after: vec![("Draft", 0)], ..Default::default() };
    let tree = note("Book", vec![note("Draft", vec![note("S0", vec![])]), note("After", vec![])]);
    let (count, left_out) = imported(&mut store, &tree).await;
    assert_eq!(store.titles(), ["Book", "Draft", "After"]);
    assert_eq!(count, 3);
    assert!(left_out.texts.is_empty(), "{:?}", left_out.texts);
    assert_eq!(left_out.notes, ["S0"]);
    assert_eq!(left_out.reason.as_deref(), Some("\"Draft\" was deleted while the import ran"));
}

/// Writing a note's text again is harmless, so it is tried twice; after that
/// the note stands with its title and what is under it still comes.
#[tokio::test]
async fn text_that_cannot_be_written_is_tried_again_and_then_counted() {
    let mut store = Store { loses_text: vec![("One", 1), ("Two", 2)], ..Default::default() };
    let (count, left_out) = imported(&mut store, &note("Book", vec![note("One", vec![]), note("Two", vec![note("Under", vec![])])])).await;
    assert_eq!(count, 4);
    assert_eq!(left_out.texts, ["Two"]);
    let text = |title: &str| store.docs.iter().find(|d| d.2 == title).unwrap().3.text().trim().to_string();
    assert_eq!((text("One").as_str(), text("Two").as_str(), text("Under").as_str()), ("One", "", "Under"));
}

#[tokio::test]
async fn pictures_that_cannot_be_stored_are_counted_and_their_note_arrives() {
    let mut item = note("Book", vec![]);
    item.pictures = vec![pimble_import::Picture { mime: "image/png", bytes: vec![1] }, pimble_import::Picture { mime: "image/png", bytes: vec![2] }];
    let mut store = Store::default();
    let (count, left_out) = imported(&mut store, &item).await;
    assert_eq!((count, left_out.pictures), (1, 2));
    assert!(left_out.sentences().starts_with("2 pictures were left out. The reason: IO error"), "{}", left_out.sentences());

    store.takes_pictures = true;
    assert!(imported(&mut store, &item).await.1.is_empty());
}

/// A folder that takes nothing: the rest is not tried for hours, and all of
/// it is counted.
#[tokio::test]
async fn a_folder_that_takes_nothing_ends_it_with_everything_counted() {
    let all = ["N0", "N1", "N2", "N3", "N4", "N5"];
    let tree = || note("Book", all.iter().map(|t| note(t, vec![])).collect());
    let mut store = Store { refuses: all.to_vec(), ..Default::default() };
    let (count, left_out) = imported(&mut store, &tree()).await;
    assert_eq!((count, store.creates, left_out.notes.len()), (1, 4, 6));

    // Made, but on no file: said to be so, and no more are made either.
    let mut store = Store { does_not_save: all.to_vec(), ..Default::default() };
    let (count, left_out) = imported(&mut store, &tree()).await;
    assert_eq!((count, left_out.unsaved, left_out.notes.len()), (4, 3, 3));
    assert!(left_out.reason.is_some());
    assert!(left_out.sentences().contains("3 notes are not saved to disk yet"), "{}", left_out.sentences());
}

#[tokio::test]
async fn an_import_whose_top_note_cannot_be_made_made_nothing() {
    let mut store = Store { refuses: vec!["Book"], ..Default::default() };
    let event = write(&mut store, StoreId::new(), None, &note("Book", vec![note("One", vec![])])).await;
    let BackendEvent::ImportFailed { message } = event else { panic!("{event:?}") };
    assert_eq!(message, format!("Nothing was imported: {DENIED}"));
    assert_eq!(store.creates, 1);
}
