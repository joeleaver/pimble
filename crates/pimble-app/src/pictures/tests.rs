//! Pictures put into a note's text.

use super::*;
use crate::protocol::{BackendCommand, BackendEvent, BackendHandle};
use crossbeam_channel::bounded;

const P: [PaneId; crate::panes::MAX_PANES] = PaneId::ALL;

fn png_of(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let image = image::RgbaImage::from_raw(width, height, rgba.to_vec()).unwrap();
    let mut out = std::io::Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// A picture copied from a note goes on the clipboard as pixels only; a
/// paste of those very pixels back into a note is that picture again (its
/// html, canvas and all), and any other picture is a picture.
#[test]
fn a_picture_copied_from_a_note_pastes_back_as_itself() {
    let rgba: Vec<u8> = (0..2 * 3 * 4).map(|i| i as u8).collect();
    remember_copy(2, 3, &rgba, "<img src=\"x\" data-board=\"b1\">".to_string());
    assert_eq!(copied_html_for(&png_of(2, 3, &rgba)).as_deref(), Some("<img src=\"x\" data-board=\"b1\">"));
    let mut other = rgba.clone();
    other[5] ^= 1;
    assert_eq!(copied_html_for(&png_of(2, 3, &other)), None, "another picture of the same size");
    assert_eq!(copied_html_for(&png_of(3, 2, &rgba)), None, "the same bytes, another shape");
    assert_eq!(copied_html_for(b"not a picture"), None);
}

fn store_with_commands() -> (AppStore, crossbeam_channel::Receiver<BackendCommand>) {
    let store = AppStore::new();
    let (cmd_tx, cmd_rx) = bounded::<BackendCommand>(256);
    let (_event_tx, event_rx) = bounded::<BackendEvent>(1);
    store.backend.set(Some(BackendHandle { cmd_tx: cmd_tx.into(), event_rx }));
    (store, cmd_rx)
}

fn images(node: &Node, out: &mut Vec<(String, String)>) {
    if node.type_name() == "image" {
        let attr = |name| node.attrs().get_str(name).unwrap_or_default().to_string();
        out.push((attr("src"), attr("alt")));
    }
    for child in node.content().iter() {
        images(child, out);
    }
}

fn images_in(pane: PaneId) -> Vec<(String, String)> {
    let mut out = Vec::new();
    images(&crate::editor::editor(pane).doc(), &mut out);
    out
}

/// What pane `pane` says of pictures that were not added.
fn said(store: AppStore, pane: PaneId) -> String {
    store.pane(pane).not_added.get().map(|shown| shown.sentence()).unwrap_or_default()
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n-not-really-a-picture";

#[test]
fn a_name_becomes_alt_text_and_a_pasted_bitmap_has_none() {
    assert_eq!(alt_from_name(Some("holiday.jpg"), false), "holiday");
    assert_eq!(alt_from_name(Some("/home/a/two.words.png"), false), "two.words");
    assert_eq!(alt_from_name(Some("noextension"), false), "noextension");
    assert_eq!(alt_from_name(Some(".hidden"), false), ".hidden");
    assert_eq!(alt_from_name(None, true), "");
    assert_eq!(alt_from_name(Some("image.png"), true), "", "the browser's name for a clipboard bitmap");
    assert_eq!(alt_from_name(Some("image.png"), false), "image");
    assert_eq!(alt_from_name(Some("cat.png"), true), "cat", "a file copied in a file manager keeps its name");
}

/// The three ways in are one: a pasted picture is sent to be stored and
/// goes into the document, where it was aimed, when its URL comes back;
/// a refusal inserts nothing and is said; a read-only note takes none.
#[test]
fn a_picture_is_stored_first_and_inserted_when_its_url_comes_back() {
    let (store, commands) = store_with_commands();
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    crate::editor::start_editing(store, P[0], store_id, node_id, &[]);
    let handle = crate::editor::editor(P[0]);
    assert!(handle.insert_text("before after"));
    handle.set_selection(rinch_editor_core::Selection::cursor(rinch_editor_core::Pos(8)));
    let _ = commands.try_iter().count();

    use crate::rinch_editor::ImageInputSource;
    assert!(!handle.offer_image_input(ImageInputSource::Drop, PNG.to_vec(), "image/png", Some("cat.png".to_string())), "the answer is later");
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    let request_id = match sent.as_slice() {
        [BackendCommand::PutBlob { store_id: s, node_id: n, bytes, request_id }] => {
            assert_eq!((*s, *n, bytes.as_slice()), (store_id, node_id, PNG));
            *request_id
        }
        other => panic!("unexpected {other:?}"),
    };
    assert!(images_in(P[0]).is_empty(), "nothing enters the document until the picture is stored");

    // Typed meanwhile, before the place the picture was aimed at.
    handle.set_selection(rinch_editor_core::Selection::cursor(rinch_editor_core::Pos(1)));
    assert!(handle.insert_text("typed "));

    let url = BlobUrl::new(store_id, pimble_core::BlobId::new());
    stored(store, request_id, &Ok(StoredBlob { url, size: None, notice: Some("It was scaled.".to_string()) }));
    assert_eq!(images_in(P[0]), vec![(url.to_string(), "cat".to_string())]);
    let doc = handle.doc();
    let paragraph = doc.child(0);
    assert_eq!(paragraph.child(0).text(), Some("typed before "), "where it was aimed, not where the caret went");
    assert_eq!(paragraph.child(1).type_name(), "image");
    assert_eq!(store.notice.get(), "It was scaled.");
    assert!(
        commands.try_iter().any(|c| matches!(c, BackendCommand::BroadcastChanges { node_id: n, .. } if n == node_id)),
        "the insert is an ordinary edit and travels like typing"
    );

    // An answer nobody is waiting for does nothing.
    stored(store, request_id, &Ok(StoredBlob { url, size: None, notice: None }));
    assert_eq!(images_in(P[0]).len(), 1);

    // A refusal: its sentence, and nothing inserted.
    assert!(!handle.offer_image_input(ImageInputSource::Paste, b"<svg/>".to_vec(), "image/svg+xml", None));
    let request_id = commands.try_iter().find_map(|c| match c {
        BackendCommand::PutBlob { request_id, .. } => Some(request_id),
        _ => None,
    });
    stored(store, request_id.expect("asked"), &Err(pimble_image::FitError::NotAnImage.to_string()));
    assert_eq!(images_in(P[0]).len(), 1);
    assert_eq!(said(store, P[0]), format!("The picture was not added. {}", pimble_image::FitError::NotAnImage));

    // The note closed while a picture was on its way: stored, not added.
    assert!(!handle.offer_image_input(ImageInputSource::Paste, PNG.to_vec(), "image/png", None));
    let request_id = commands.try_iter().find_map(|c| match c {
        BackendCommand::PutBlob { request_id, .. } => Some(request_id),
        _ => None,
    });
    crate::editor::stop_editing(store, P[0]);
    stored(store, request_id.expect("asked"), &Ok(StoredBlob { url, size: None, notice: None }));
    assert_eq!(said(store, P[0]), format!("The picture was not added. {NOTE_CLOSED}"));

    // No note in the pane: the menu says so and asks for nothing.
    let _ = commands.try_iter().count();
    store.focus_pane(P[0]);
    insert_image(store);
    assert_eq!(said(store, P[0]), format!("The picture was not added. {NO_NOTE}"), "and what failed before is gone");
    assert!(commands.try_iter().all(|c| !matches!(c, BackendCommand::PutBlob { .. })));
}

/// A read-only editor is offered nothing by rinch, and `add_picture`
/// itself refuses a note this device may only read.
#[test]
fn a_read_only_note_takes_no_picture() {
    let (store, commands) = store_with_commands();
    // A second pane on screen, so what is said there stays there.
    let mut tiling = rinch::prelude::untracked(|| store.tiling.get());
    assert_eq!(tiling.split(P[0], crate::panes::Direction::Right), Some(P[1]));
    store.tiling.set(tiling);
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    crate::editor::start_editing(store, P[1], store_id, node_id, &[]);
    let handle = crate::editor::editor(P[1]);
    let _ = commands.try_iter().count();

    crate::editor::set_read_only(P[1], true);
    use crate::rinch_editor::ImageInputSource;
    assert!(!handle.offer_image_input(ImageInputSource::Paste, PNG.to_vec(), "image/png", None));
    assert!(commands.try_iter().all(|c| !matches!(c, BackendCommand::PutBlob { .. })), "a locked editor is offered nothing");
    crate::editor::set_read_only(P[1], false);

    // The server's word on the node, which is what the menu and
    // `add_picture` go by.
    let mut node = pimble_core::Node::new("document");
    node.id = node_id;
    node.access = pimble_core::StoreAccess::Read;
    store.upsert_node(store_id, &node);
    add_picture(store, P[1], PNG.to_vec(), String::new(), handle.anchor_selection());
    assert_eq!(said(store, P[1]), format!("The picture was not added. {}", pimble_core::StoreAccess::READ_ONLY_REFUSAL));
    store.focus_pane(P[1]);
    insert_image(store);
    assert!(commands.try_iter().all(|c| !matches!(c, BackendCommand::PutBlob { .. })));
    assert_eq!(said(store, P[1]), format!("The picture was not added. {}", pimble_core::StoreAccess::READ_ONLY_REFUSAL));
    assert!(images_in(P[1]).is_empty());
    crate::editor::stop_editing(store, P[1]);
}

/// Pasted HTML keeps a picture of an open store and loses every other
/// `<img>`; the words around them are pasted as ever.
#[test]
fn pasted_html_keeps_only_pictures_of_an_open_store() {
    let store = AppStore::new();
    crate::links::set_app_store(store);
    let open = pimble_core::Store::new_local("Notes", std::path::PathBuf::from("/nowhere/notes.pimble"));
    let ours = BlobUrl::new(open.id, pimble_core::BlobId::new());
    let elsewhere = BlobUrl::new(StoreId::new(), pimble_core::BlobId::new());
    store.store_data.update(|map| {
        map.insert(open.id, rinch::prelude::Signal::new(open));
    });

    let handle = crate::rinch_editor::create_editor();
    handle.add_plugin(std::rc::Rc::new(PicturesPlugin { pane: P[0] }));
    let html = format!(
        "<p>one <img src=\"data:image/png;base64,AAAA\" alt=\"inline\"> two</p>\
         <p><img src=\"https://example.com/a.png\"></p>\
         <p><img src=\"{elsewhere}\"><img src=\"{ours}\" alt=\"kept\"> three</p>"
    );
    assert!(handle.paste(&PasteContent::new(Some("one two three".to_string()), Some(html))));
    let mut found = Vec::new();
    images(&handle.doc(), &mut found);
    assert_eq!(found, vec![(ours.to_string(), "kept".to_string())]);
    let doc = handle.doc();
    let text: Vec<String> = (0..doc.child_count())
        .map(|i| {
            let block = doc.child(i);
            (0..block.child_count()).filter_map(|j| block.child(j).text().map(str::to_string)).collect::<String>()
        })
        .collect();
    assert_eq!(text, vec!["one  two".to_string(), " three".to_string()], "the block that held only a foreign picture is gone");

    // Only foreign pictures: nothing is pasted, and no `data:` URL slips
    // in through the default path.
    let handle = crate::rinch_editor::create_editor();
    handle.add_plugin(std::rc::Rc::new(PicturesPlugin { pane: P[0] }));
    handle.paste(&PasteContent::new(None, Some("<img src=\"data:image/png;base64,AAAA\">".to_string())));
    let mut found = Vec::new();
    images(&handle.doc(), &mut found);
    assert!(found.is_empty());

    // No pictures at all: not this plugin's paste.
    let handle = crate::rinch_editor::create_editor();
    handle.add_plugin(std::rc::Rc::new(PicturesPlugin { pane: P[0] }));
    assert!(handle.paste(&PasteContent::new(None, Some("<p>plain <b>words</b></p>".to_string()))));
    assert_eq!(handle.doc().child(0).child_count(), 2);
}
