//! Canvases in text: marking up, inserting, pasting, converting, embeds and
//! what the loader asks for.

use super::*;
use crate::protocol::{BackendEvent, BackendHandle};
use crossbeam_channel::bounded;

const P: [PaneId; crate::panes::MAX_PANES] = PaneId::ALL;

/// The loader's answers ([`RENDERED`]) are one per process, since rinch
/// calls the loader from its own thread, while everything else these tests
/// touch is per thread. Run in parallel, one test's sweep judges the shared
/// answers against its own thread's notes and lets go of another test's
/// renders. Each test here holds this lock for its whole run.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|p| p.into_inner())
}

fn store_with_commands() -> (AppStore, crossbeam_channel::Receiver<BackendCommand>) {
    let store = AppStore::new();
    let (cmd_tx, cmd_rx) = bounded::<BackendCommand>(512);
    let (_event_tx, event_rx) = bounded::<BackendEvent>(1);
    store.backend.set(Some(BackendHandle { cmd_tx: cmd_tx.into(), event_rx }));
    crate::links::set_app_store(store);
    (store, cmd_rx)
}

/// A note holding one picture, open in pane `pane`.
fn note_with_picture(store: AppStore, pane: PaneId) -> (StoreId, NodeId, String) {
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    crate::editor::start_editing(store, pane, store_id, node_id, &[]);
    let src = BlobUrl::new(store_id, pimble_core::BlobId::new()).to_string();
    assert!(crate::editor::editor(pane).insert_image(&src, "shot"));
    (store_id, node_id, src)
}

fn atoms(pane: PaneId) -> Vec<(usize, Attrs)> {
    images(&crate::editor::editor(pane).doc())
}

fn broadcasts(sent: &[BackendCommand], node: NodeId) -> usize {
    sent.iter().filter(|c| matches!(c, BackendCommand::BroadcastChanges { node_id, .. } if *node_id == node)).count()
}

/// The toolbar's "Which toolbar" (docs/TOOLBAR_CONTRACT.md): a selection
/// that is exactly a picture or an embedded canvas node is a canvas; a
/// caret beside it, or text, is text.
#[test]
fn a_selection_of_exactly_a_canvas_is_a_canvas_item() {
    let _serial = serial();
    use crate::toolbar::Item;
    use rinch_editor_core::{Pos, Selection};
    let (store, _commands) = store_with_commands();
    let pane = P[3];
    let (_, _, src) = note_with_picture(store, pane);
    let (pos, _) = atoms(pane).remove(0);
    let h = crate::editor::editor(pane);
    h.set_selection(Selection::node_at(&h.doc(), Pos(pos)).expect("the picture is selectable"));
    match selected_item(store, pane) {
        Item::Canvas(p) => assert_eq!((p.pos, p.src.as_str(), p.board, p.embed), (pos, src.as_str(), None, None)),
        other => panic!("a picture is a canvas: {other:?}"),
    }
    h.set_selection(Selection::cursor(Pos(pos)));
    assert_eq!(selected_item(store, pane), Item::Text, "a caret before it");
    h.set_selection(Selection::cursor(Pos(pos + 1)));
    assert_eq!(selected_item(store, pane), Item::Text, "a caret after it");
    let url = BoardUrl::new(StoreId::new(), NodeId::new());
    assert!(h.insert_image(&url.to_string(), "board"));
    let (embed_pos, _) = atoms(pane).into_iter().find(|(_, a)| a.get_str("src") == Some(url.to_string().as_str())).unwrap();
    h.set_selection(Selection::node_at(&h.doc(), Pos(embed_pos)).expect("the embed is selectable"));
    match selected_item(store, pane) {
        Item::Canvas(p) => assert_eq!(p.embed, Some(url)),
        other => panic!("an embedded canvas node is a canvas: {other:?}"),
    }
}

/// "Mark Up..." on a picture (contract section 2): opening the board
/// view writes nothing; the first mark sends the board, writes the
/// atom's `data-board` and the mark; the note's boards here follow, and
/// "Done" goes back to the text.
#[test]
fn the_first_mark_mints_the_board_and_names_it_on_the_picture() {
    let _serial = serial();
    let (store, commands) = store_with_commands();
    let (store_id, node_id, src) = note_with_picture(store, P[0]);
    let (pos, attrs) = atoms(P[0]).remove(0);
    assert_eq!(attrs.get_str(BOARD_ATTR), None);
    let _ = commands.try_iter().count();

    crate::boards::start_markup(store, P[0], store_id, node_id, &src, pos, None);
    assert!(store.pane(P[0]).markup.get());
    assert!(commands.try_iter().all(|c| !matches!(c, BackendCommand::BroadcastChanges { .. })), "opening writes nothing");
    assert!(HOSTS.with(|h| h.borrow()[&(store_id, node_id)].doc.data_json().as_object().is_none_or(|d| d.keys().all(|k| !k.starts_with(pimble_board::TEXT_BOARD_PREFIX)))));

    crate::boards::mark_for_test(store, P[0]);
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert_eq!(broadcasts(&sent, node_id), 3, "the board, the atom's attribute, the mark");
    let board = atoms(P[0])[0].1.get_str(BOARD_ATTR).map(str::to_string).expect("the picture names its board");
    let snapshot = board_snapshot(store_id, node_id, &board).expect("the note's board here");
    assert_eq!(snapshot.markup_count(), 1);
    assert_eq!(snapshot.elements.iter().filter(|e| e.raw.kind == Kind::Picture).count(), 1);

    // A second mark is only a mark.
    crate::boards::mark_for_test(store, P[0]);
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert_eq!(broadcasts(&sent, node_id), 1);

    crate::boards::end_markup(store, P[0]);
    assert!(!store.pane(P[0]).markup.get() && !store.pane(P[0]).show_board.get());
    assert!(untracked(|| store.pane(P[0]).active_edit.get()).is_some(), "the text is still open");

    // Marked up again: the same board, nothing made.
    crate::boards::start_markup(store, P[0], store_id, node_id, &src, pos, Some(board.clone()));
    crate::boards::mark_for_test(store, P[0]);
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert_eq!(broadcasts(&sent, node_id), 1);
    assert_eq!(board_snapshot(store_id, node_id, &board).unwrap().markup_count(), 3);
    crate::editor::stop_editing(store, P[0]);
    assert!(!store.pane(P[0]).markup.get());
}

/// The highlighter marks a picture in text (decision 3: it is the
/// brush's preset now): the first stroke mints the board as any mark
/// does, and paints into a multiply "Highlights" layer right above the
/// picture's.
#[test]
fn the_highlighter_marks_a_picture_in_text() {
    let _serial = serial();
    let (store, commands) = store_with_commands();
    let (store_id, node_id, src) = note_with_picture(store, P[0]);
    let (pos, _) = atoms(P[0]).remove(0);
    let _ = commands.try_iter().count();
    crate::boards::start_markup(store, P[0], store_id, node_id, &src, pos, None);
    crate::boards::highlight_for_test(store, P[0], pimble_board::Point::new(20.0, 20.0), pimble_board::Point::new(200.0, 40.0));
    let board = atoms(P[0])[0].1.get_str(BOARD_ATTR).map(str::to_string).expect("the picture names its board");
    let snapshot = board_snapshot(store_id, node_id, &board).expect("the note's board here");
    assert_eq!(snapshot.paint.len(), 1);
    let layer = snapshot.layer(&snapshot.paint[0].raw.layer).unwrap();
    assert_eq!(layer.name, pimble_board::doc::HIGHLIGHTS_LAYER_NAME);
    assert_eq!(layer.blend, pimble_board::Blend::Multiply);
    let picture = snapshot.elements.iter().find(|e| e.raw.kind == Kind::Picture).unwrap();
    let picture_at = snapshot.layers.iter().position(|l| l.id == picture.layer).unwrap();
    assert_eq!(snapshot.layers[picture_at + 1].id, layer.id, "right above the picture's layer");
    crate::boards::end_markup(store, P[0]);
    crate::editor::stop_editing(store, P[0]);
}

/// The first broadcast of node `node` in `sent`, applied to an empty
/// document: what a peer gets first.
fn first_broadcast(sent: &[BackendCommand], node: NodeId) -> NodeDoc {
    let update = sent
        .iter()
        .find_map(|c| match c {
            BackendCommand::BroadcastChanges { node_id, update, .. } if *node_id == node => Some(update.clone()),
            _ => None,
        })
        .expect("a broadcast");
    let mut doc = NodeDoc::new();
    doc.apply_update(&update).unwrap();
    doc
}

/// A picture put into text is a canvas from the start
/// (docs/CANVAS_CONTRACT.md section 3): the canvas goes out first, with
/// the picture locked in a layer of its own and "Layer 1" above it; then
/// the atom, naming it. Nothing is drawn on it, so the text shows the
/// picture itself, and the first mark is only the mark.
#[test]
fn a_picture_put_into_text_is_a_canvas_from_the_start() {
    let _serial = serial();
    let (store, commands) = store_with_commands();
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    crate::editor::start_editing(store, P[2], store_id, node_id, &[]);
    let blob = BlobUrl::new(store_id, pimble_core::BlobId::new());
    let _ = commands.try_iter().count();

    assert!(insert_canvas(store, P[2], store_id, node_id, Some((&blob, 320, 200)), "sunset", None));
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert_eq!(broadcasts(&sent, node_id), 2, "the canvas, then the text");
    let (pos, attrs) = atoms(P[2]).remove(0);
    let board = attrs.get_str(BOARD_ATTR).expect("the picture names its canvas").to_string();
    assert_eq!(attrs.get_str("src"), Some(blob.to_string().as_str()));
    assert_eq!(attrs.get_str("alt"), Some("sunset"));
    assert!(Board::in_text(&first_broadcast(&sent, node_id), &board).exists(), "the canvas travels before the text names it");

    let snapshot = board_snapshot(store_id, node_id, &board).expect("the note's canvas here");
    let names: Vec<&str> = snapshot.layers.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["Picture", "Layer 1"]);
    assert!(snapshot.layers[0].locked && !snapshot.layers[1].locked);
    assert_eq!(snapshot.markup_count(), 0);
    assert!(shows_only_its_picture(&snapshot, &blob), "shown as the picture itself");

    crate::boards::start_markup(store, P[2], store_id, node_id, &blob.to_string(), pos, Some(board.clone()));
    crate::boards::mark_for_test(store, P[2]);
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert_eq!(broadcasts(&sent, node_id), 1, "the first mark is only the mark");
    let snapshot = board_snapshot(store_id, node_id, &board).unwrap();
    assert!(!shows_only_its_picture(&snapshot, &blob), "drawn on: the renderer takes over");
    crate::boards::end_markup(store, P[2]);
    crate::editor::stop_editing(store, P[2]);
}

/// Insert > "Canvas" (docs/CANVAS_CONTRACT.md, decision 4): an empty
/// canvas in the text, drawn as a space to draw in, marked up like any
/// picture.
#[test]
fn insert_canvas_puts_an_empty_canvas_in_the_text() {
    let _serial = serial();
    let (store, commands) = store_with_commands();
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    crate::editor::start_editing(store, P[3], store_id, node_id, &[]);
    store.focus_pane(P[3]);
    let _ = commands.try_iter().count();

    insert_board(store);
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert_eq!(broadcasts(&sent, node_id), 2);
    let (pos, attrs) = atoms(P[3]).remove(0);
    assert_eq!(attrs.get_str("src"), Some(IN_TEXT_SRC));
    let board = attrs.get_str(BOARD_ATTR).expect("it names its canvas").to_string();
    let snapshot = board_snapshot(store_id, node_id, &board).expect("an empty canvas here");
    assert_eq!(snapshot.layers.len(), 1);
    assert!(snapshot.elements.is_empty());
    assert!(matches!(prepare(&marked_src(IN_TEXT_SRC, &board)), Some(Job::Ready(_))), "a placeholder until something is drawn");

    crate::boards::start_markup(store, P[3], store_id, node_id, IN_TEXT_SRC, pos, Some(board.clone()));
    assert!(store.pane(P[3]).markup.get());
    crate::boards::mark_for_test(store, P[3]);
    assert_eq!(board_snapshot(store_id, node_id, &board).unwrap().markup_count(), 1);
    assert!(matches!(prepare(&marked_src(IN_TEXT_SRC, &board)), Some(Job::Draw { .. })));
    crate::boards::end_markup(store, P[3]);
    crate::editor::stop_editing(store, P[3]);
}

/// A store's picture pasted with no canvas (copied from text written
/// before every picture was a canvas) gets a canvas of its own.
#[test]
fn a_pasted_bare_picture_gets_a_canvas() {
    let _serial = serial();
    let (store, commands) = store_with_commands();
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    crate::editor::start_editing(store, P[0], store_id, node_id, &[]);
    let mut open = pimble_core::Store::new_local("Notes", std::path::PathBuf::from("/nowhere/notes.pimble"));
    open.id = store_id;
    store.store_data.update(|map| {
        map.insert(store_id, Signal::new(open));
    });
    let blob = BlobUrl::new(store_id, pimble_core::BlobId::new());
    let png = pimble_board::RgbaImage { width: 4, height: 3, data: vec![255; 48] }.encode_png().unwrap();
    crate::pictures::loaded(blob, &Ok(Arc::new(png)));
    let _ = commands.try_iter().count();

    let html = format!("<p><img src=\"{blob}\" alt=\"old\"></p>");
    assert!(crate::editor::editor(P[0]).paste(&rinch_editor_core::PasteContent::new(None, Some(html))));
    let (_, attrs) = atoms(P[0]).remove(0);
    let board = attrs.get_str(BOARD_ATTR).expect("a canvas of its own").to_string();
    let snapshot = board_snapshot(store_id, node_id, &board).expect("made here");
    assert!(shows_only_its_picture(&snapshot, &blob));
    let picture = snapshot.elements.iter().find_map(|e| match &e.raw.geom {
        Geom::Picture(p) => Some((p.px_w, p.px_h)),
        _ => None,
    });
    assert_eq!(picture, Some((4, 3)));
    crate::editor::stop_editing(store, P[0]);
}

/// A marked-up picture pasted (contract section 2, "Copy and paste"):
/// it gets a board of its own, a copy, even in the same note.
#[test]
fn a_pasted_marked_up_picture_brings_a_copy_of_its_board() {
    let _serial = serial();
    let (store, commands) = store_with_commands();
    let (store_id, node_id, src) = note_with_picture(store, P[1]);
    let pos = atoms(P[1])[0].0;
    crate::boards::start_markup(store, P[1], store_id, node_id, &src, pos, None);
    crate::boards::mark_for_test(store, P[1]);
    crate::boards::end_markup(store, P[1]);
    let board = atoms(P[1])[0].1.get_str(BOARD_ATTR).unwrap().to_string();
    let _ = commands.try_iter().count();
    // Pictures of a store open here are pasted (any other is left out).
    let mut open = pimble_core::Store::new_local("Notes", std::path::PathBuf::from("/nowhere/notes.pimble"));
    open.id = store_id;
    store.store_data.update(|map| {
        map.insert(store_id, Signal::new(open));
    });

    let html = format!("<p><img src=\"{src}\" alt=\"shot\" data-board=\"{board}\"></p>");
    assert!(crate::editor::editor(P[1]).paste(&rinch_editor_core::PasteContent::new(None, Some(html))));
    let boards: Vec<String> = atoms(P[1]).iter().filter_map(|(_, a)| a.get_str(BOARD_ATTR).map(str::to_string)).collect();
    assert_eq!(boards.len(), 2, "{boards:?}");
    assert_ne!(boards[0], boards[1], "two pictures, two boards");
    for b in &boards {
        assert_eq!(board_snapshot(store_id, node_id, b).map(|s| s.markup_count()), Some(1), "{b}");
    }
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert!(broadcasts(&sent, node_id) >= 2, "the pasted text and the copied board both travel");

    // A board this window does not hold cannot come along: the picture
    // goes in as it came.
    let html = format!("<p><img src=\"{src}\" data-board=\"0123456789abcdef\"></p>");
    assert!(crate::editor::editor(P[1]).paste(&rinch_editor_core::PasteContent::new(None, Some(html))));
    assert_eq!(atoms(P[1]).len(), 3);
    assert_eq!(atoms(P[1]).iter().filter(|(_, a)| a.get_str(BOARD_ATTR).is_some()).count(), 2);
    crate::editor::stop_editing(store, P[1]);
}

/// "Convert to Node": an image node under the note with the
/// picture's markup, and the picture replaced by an embed of it.
#[test]
fn converting_a_picture_makes_an_image_node_and_embeds_it() {
    let _serial = serial();
    let (store, commands) = store_with_commands();
    let (store_id, node_id, src) = note_with_picture(store, P[2]);
    let pos = atoms(P[2])[0].0;
    crate::boards::start_markup(store, P[2], store_id, node_id, &src, pos, None);
    crate::boards::mark_for_test(store, P[2]);
    crate::boards::end_markup(store, P[2]);
    let board = atoms(P[2])[0].1.get_str(BOARD_ATTR).unwrap().to_string();
    let _ = commands.try_iter().count();

    let hover = PictureHover {
        pos,
        src: src.clone(),
        alt: "shot".into(),
        board: Some(board),
        embed: None,
        rect: (0.0, 0.0, 100.0, 80.0),
        marks: Some((1, true)),
    };
    convert(store, P[2], &hover);
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    let (request, content) = sent
        .iter()
        .find_map(|c| match c {
            BackendCommand::CreateNode { store_id: s, parent_id: Some(p), title, init: Some(init), .. } if (*s, *p) == (store_id, node_id) => {
                assert_eq!(title, "shot");
                assert_eq!(init.node_type, pimble_core::node_types::BOARD);
                Some((init.request.expect("a request"), init.content.clone()))
            }
            _ => None,
        })
        .expect("an image node is made under the note");
    let mut made = NodeDoc::new();
    made.apply_update(&content).unwrap();
    let snapshot = Board::of_node(&made).snapshot();
    assert_eq!(snapshot.markup_count(), 1, "with a copy of the picture's markup");
    assert!(snapshot.elements.iter().any(|e| matches!(&e.raw.geom, Geom::Picture(g) if g.src == src)), "the same blob");

    let new_node = NodeId::new();
    node_created(store, request, store_id, new_node);
    let (_, attrs) = atoms(P[2]).remove(0);
    assert_eq!(attrs.get_str("src"), Some(BoardUrl::new(store_id, new_node).to_string().as_str()));
    assert_eq!(attrs.get_str(BOARD_ATTR), None);
    assert_eq!(attrs.get_str("alt"), Some("shot"));
    // An edit of the text like any other: undo takes the embed back.
    let embed = BoardUrl::new(store_id, new_node).to_string();
    assert!(crate::editor::editor(P[2]).command("undo"));
    assert!(atoms(P[2]).iter().all(|(_, a)| a.get_str("src") != Some(embed.as_str())));
    crate::editor::stop_editing(store, P[2]);
}

/// An embedded board (contract section 2, "Showing"): resolved through
/// the server, held (subscribed, fetched) while shown, drawn when its
/// document arrives, and let go of when no text shows it.
#[test]
fn an_embed_holds_its_board_while_it_is_shown() {
    let _serial = serial();
    let (store, commands) = store_with_commands();
    let (store_id, note) = (StoreId::new(), NodeId::new());
    crate::editor::start_editing(store, P[3], store_id, note, &[]);
    let board_node = NodeId::new();
    let url = BoardUrl::new(store_id, board_node);
    assert!(crate::editor::editor(P[3]).insert_image(&url.to_string(), "Plan"));
    let _ = commands.try_iter().count();

    let src = url.to_string();
    wanted(&src);
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert!(sent.iter().any(|c| matches!(c, BackendCommand::ResolveLink { url: u, .. } if *u == url.link())));
    assert!(link_resolved(store, &url.link(), 0, &LinkResolution::Live { store_id, node_id: board_node }));
    assert!(embed_holds(store_id, board_node) && store.is_editing(store_id, board_node));
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert!(sent.iter().any(|c| matches!(c, BackendCommand::ReconcileNodeContent { node_id, .. } if *node_id == board_node)));

    // Its document arrives: drawn.
    let mut doc = NodeDoc::new();
    doc.init(pimble_core::node_types::BOARD, "Plan", None, "2026-10-10T10:00:00.000Z").unwrap();
    doc.apply_update(&crate::boards::new_board(None).unwrap()).unwrap();
    let b = Board::of_node(&doc);
    b.add_element(Stamp::new(None, "2026-10-10T10:00:01.000Z"), NewElement::new(Kind::Rect, Geom::Rect(Rect::new(0.0, 0.0, 40.0, 30.0)))).unwrap();
    apply_reconcile(store_id, board_node, &doc.save());
    let png = rendered(|r| r.images.get(&src).cloned()).expect("drawn");
    assert!(png.starts_with(b"\x89PNG"));

    // A board nobody may read: one sentence, never its pixels.
    let hidden = BoardUrl::new(store_id, NodeId::new());
    wanted(&hidden.to_string());
    assert!(link_resolved(store, &hidden.link(), 0, &LinkResolution::NoAccess));
    assert_eq!(rendered(|r| r.images.get(&hidden.to_string()).cloned()), Some(placeholder(NO_ACCESS)));

    // Gone from the text: let go of.
    let _ = commands.try_iter().count();
    let at = atoms(P[3])[0].0;
    assert!(crate::editor::editor(P[3]).update(move |state| {
        let mut tr = state.tr();
        tr.delete(at, at + 1).ok()?;
        Some(tr)
    }));
    sweep(store);
    assert!(!embed_holds(store_id, board_node));
    assert!(!store.is_editing(store_id, board_node));
    crate::editor::stop_editing(store, P[3]);
}

/// A canvas in text showing its picture alone asks for the picture once
/// however often it is drawn, is drawn again when that picture comes and
/// not when another does, needs no fetch to be drawn again after, and is
/// let go of once no open text shows it (2026-12-07: every arrival drew
/// every canvas ever shown again, each asking for its picture anew).
#[test]
fn a_canvas_asks_for_its_picture_once_and_is_let_go_of_when_unshown() {
    let _serial = serial();
    let (store, commands) = store_with_commands();
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    crate::editor::start_editing(store, P[0], store_id, node_id, &[]);
    let fetches = |commands: &crossbeam_channel::Receiver<BackendCommand>, url: BlobUrl| {
        commands.try_iter().filter(|c| matches!(c, BackendCommand::GetBlob { url: u } if *u == url)).count()
    };
    let _ = commands.try_iter().count();

    let (blob, other) = (BlobUrl::new(store_id, pimble_core::BlobId::new()), BlobUrl::new(store_id, pimble_core::BlobId::new()));
    let (src, other_src) = (marked_src(&blob.to_string(), "c1"), marked_src(&other.to_string(), "c2"));
    for _ in 0..50 {
        wanted(&src);
        wanted(&other_src);
    }
    let sent: Vec<BackendCommand> = commands.try_iter().collect();
    assert_eq!(sent.iter().filter(|c| matches!(c, BackendCommand::GetBlob { url } if *url == blob)).count(), 1);
    assert_eq!(sent.iter().filter(|c| matches!(c, BackendCommand::GetBlob { url } if *url == other)).count(), 1);

    let png = Arc::new(pimble_board::RgbaImage { width: 2, height: 2, data: vec![255; 16] }.encode_png().unwrap());
    let drawn = |src: &str| DRAWN.with(|d| d.borrow().get(src).copied().unwrap_or(0));
    let other_drawn = drawn(&other_src);
    crate::pictures::loaded(blob, &Ok(png.clone()));
    blob_arrived(&blob);
    assert_eq!(drawn(&other_src), other_drawn, "a canvas whose picture did not come is not drawn again");
    assert_eq!(rendered(|r| r.images.get(&src).cloned()), Some(png.clone()), "drawn when its picture came");
    assert!(rendered(|r| r.plain.contains(&src)));
    assert!(WAITING_BLOB.with(|w| w.borrow().get(&other).is_some_and(|s| s.contains(&other_src))), "the other still waits");
    assert_eq!(fetches(&commands, other), 0, "and is not asked for again");

    // Drawn again (an edit of the note, another pane): no fetch.
    for _ in 0..10 {
        schedule([src.clone(), other_src.clone()], true);
    }
    assert_eq!(fetches(&commands, blob), 0);
    assert_eq!(fetches(&commands, other), 0);

    // No open text shows either: both let go of, and a render that ends
    // after that keeps nothing.
    crate::editor::stop_editing(store, P[0]);
    sweep(store);
    assert!(rendered(|r| r.images.is_empty() && r.asked.is_empty() && r.plain.is_empty()));
    assert!(WAITING_BLOB.with(|w| w.borrow().is_empty()));
    deliver(other_src.clone(), png, true);
    assert!(rendered(|r| r.images.is_empty()));
}

#[test]
fn sources_are_told_apart() {
    let _serial = serial();
    let blob = BlobUrl::new(StoreId::new(), pimble_core::BlobId::new());
    let marked = marked_src(&blob.to_string(), "a1b2");
    assert!(marked.ends_with("#canvas=a1b2"));
    assert_eq!(parse_source(&marked), Some(Source::Marked { blob: Some(blob), board: "a1b2".into() }));
    assert!(is_marked_src(&marked));
    let before = format!("{blob}#board=a1b2");
    assert_eq!(parse_source(&before), Some(Source::Marked { blob: Some(blob), board: "a1b2".into() }), "the fragment of before canvases is still read");
    assert!(is_marked_src(&before));
    let empty = marked_src(IN_TEXT_SRC, "c3");
    assert_eq!(parse_source(&empty), Some(Source::Marked { blob: None, board: "c3".into() }));
    assert_eq!(parse_source(IN_TEXT_SRC), None);
    let embed = BoardUrl::new(StoreId::new(), NodeId::new());
    assert_eq!(parse_source(&embed.to_string()), Some(Source::Embed(embed)));
    assert_eq!(parse_source(&blob.to_string()), Some(Source::Bare(blob)), "a picture put in before canvases");
    assert!(!is_marked_src(&blob.to_string()));
    assert_eq!(parse_source(&format!("{blob}#board=<x>")), None);
}

/// A picture with no canvas (put in before every picture was one) is shown
/// as a canvas with nothing drawn on it is: "nothing yet" until its bytes
/// come, then a preview no wider than the text, never its stored bytes
/// (rinch would decode and keep them at full size).
#[test]
fn a_bare_picture_is_shown_as_a_preview_never_its_original() {
    let _serial = serial();
    let (store, _commands) = store_with_commands();
    let (store_id, node_id) = (StoreId::new(), NodeId::new());
    crate::editor::start_editing(store, P[0], store_id, node_id, &[]);
    let blob = BlobUrl::new(store_id, pimble_core::BlobId::new());
    let src = blob.to_string();
    match load(&src) {
        rinch::image::ImageLoadResult::Loaded(bytes) => assert_eq!(bytes, nothing_yet(), "nothing yet, never the original"),
        _ => panic!("the loader answers with bytes"),
    }
    wanted(&src);

    let px = shown_px(text_width());
    let wide = px + 900;
    let original =
        Arc::new(pimble_board::RgbaImage { width: wide, height: 8, data: vec![200; (wide * 8 * 4) as usize] }.encode_png().unwrap());
    crate::pictures::loaded(blob, &Ok(original.clone()));
    blob_arrived(&blob);
    let shown = rendered(|r| r.images.get(&src).cloned()).expect("shown once its picture came");
    assert_ne!(shown, original);
    let shown = ::image::load_from_memory(&shown).unwrap();
    assert_eq!(shown.width(), px, "made as wide as the text, in screen pixels");
    match load(&src) {
        rinch::image::ImageLoadResult::Loaded(bytes) => assert_ne!(bytes, *original),
        _ => panic!("the loader answers with bytes"),
    }
    // Made for this width: the same width again redoes nothing.
    make_grown_again(text_width());
    assert_eq!(MADE_FOR.with(|m| m.borrow().get(&src).copied()), Some(Made::Preview(px)));
    // A narrower one asked for later (text that was narrower then) is made
    // again when the text has more room.
    MADE_FOR.with(|m| m.borrow_mut().insert(src.clone(), Made::Preview(px / 2)));
    make_grown_again(text_width());
    assert_eq!(MADE_FOR.with(|m| m.borrow().get(&src).copied()), Some(Made::Preview(px)), "made at the full width again");
    crate::editor::stop_editing(store, P[0]);
}
