//! Pictures in a note's text (docs/IMAGES_CONTRACT.md "Showing and inserting
//! images"): adding one, and showing the ones a document names.
//!
//! A picture in a document is rinch's `image` node whose `src` is a
//! `pimble-blob:` URL; its bytes live once, beside the store, and reach this
//! app through the server and nothing else. So there are two halves here:
//!
//! * **Adding.** A paste, a drop and Edit > Insert > "Canvas from Picture..." all end in
//!   [`add_picture`]: the bytes go to the backend (`PutBlob`: fitted under
//!   the size limit, then stored), and when the URL comes back
//!   ([`stored`]) the image is inserted where the picture was aimed, as an
//!   ordinary local edit. Nothing but that URL ever enters a document.
//! * **Showing** ([`showing`]). rinch asks its loader for every
//!   `pimble-blob:` source, and canvases in text and boards ask [`want`] for
//!   the pictures they draw. Both answer from one bounded cache, and a
//!   picture it does not hold is fetched once however many ask
//!   (`GetBlob`); when its bytes arrive ([`loaded`]) whoever waited is told.
//!   The same code serves the desktop and the browser: rinch-web wraps the
//!   bytes in an object URL itself.
//!
//! A picture that is not added, whichever way it came, says so in one place
//! ([`failures`]).
//!
//! [`PicturesPlugin`] is the rule for pasted HTML: an `<img>` that is not a
//! picture of an open store is left out, so no `data:` or remote address
//! enters a document by the back door.

mod failures;
mod showing;

pub(crate) use failures::{answered, forget, not_added, not_added_logged, put, render_not_added, when_unanswered, NO_ANSWER};
#[cfg(all(test, feature = "native"))]
pub(crate) use failures::tests::logged;
#[cfg(feature = "native")]
pub(crate) use failures::unreadable;
pub use failures::NotAdded;

pub(crate) use showing::{ask_again_later, held_bytes, loaded, opening, retry_missing, want, Then, Want};

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

use pimble_core::{BlobUrl, NodeId, StoreId};
use rinch_editor_core::{Fragment, Node, PasteContent, Plugin, PluginKey, Slice};

use crate::panes::PaneId;
use crate::protocol::StoredBlob;
use crate::rinch_editor::SelectionAnchor;
use crate::state::AppStore;

/// "Insert Image..." with no note in the focused pane.
const NO_NOTE: &str = "Open a note to add a picture to it.";

/// The picture was stored but its note had been closed meanwhile.
const NOTE_CLOSED: &str = "The note was closed before the picture was ready.";

/// The browser refused to make a file input.
#[cfg(not(feature = "native"))]
pub(crate) const NO_PICKER: &str = "The browser did not let Pimble ask for a file.";

/// The browser could not read a picked or dropped file.
#[cfg(not(feature = "native"))]
pub(crate) const UNREADABLE: &str = "The browser could not read the file.";

/// The picture was stored but the caret is where no picture can go.
const NO_PLACE: &str = "A picture cannot go where the caret is.";

/// What pasted HTML lost to [`PicturesPlugin`].
const PASTE_STRIPPED: &str = "Pictures from other places were left out of what you pasted. Save a picture and add it with Edit > Insert > Canvas from Picture.";

/// The file types "Insert Image..." offers, as extensions and as the
/// browser's `accept` list. The bytes decide in the end, not the name.
#[cfg(feature = "native")]
const EXTENSIONS: [&str; 6] = ["png", "jpg", "jpeg", "gif", "webp", "avif"];
#[cfg(not(feature = "native"))]
const ACCEPT: &str = "image/png,image/jpeg,image/gif,image/webp,image/avif";

// ── Adding ──────────────────────────────────────────────────────────────────

/// A picture on its way to the store, and where it goes when it is there.
struct Pending {
    pane: PaneId,
    store_id: StoreId,
    node_id: NodeId,
    anchor: SelectionAnchor,
    alt: String,
}

thread_local! {
    static PENDING: RefCell<HashMap<u64, Pending>> = RefCell::new(HashMap::new());
    static NEXT_REQUEST: Cell<u64> = const { Cell::new(1) };
}

// ── A picture copied from a note ────────────────────────────────────────────

/// The last picture copied from a note's text (`boards::copy_picked_from_text`):
/// its pixels' size and hash, and the html the editor would have copied.
struct Copied {
    width: u32,
    height: u32,
    hash: u64,
    html: String,
}

thread_local! {
    static COPIED: RefCell<Option<Copied>> = const { RefCell::new(None) };
}

fn pixels_hash(data: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    data.hash(&mut hasher);
    hasher.finish()
}

/// Remember the picture just put on the clipboard from a note: its RGBA
/// pixels, and `html`, the picture as the note's text holds it.
pub(crate) fn remember_copy(width: u32, height: u32, rgba: &[u8], html: String) {
    let copied = Copied { width, height, hash: pixels_hash(rgba), html };
    COPIED.with(|c| *c.borrow_mut() = Some(copied));
}

/// The html of the picture last copied from a note, when the pasted `bytes`
/// are that very picture: the clipboard holds only its pixels (so that any
/// program can take it), and a paste back into a note should bring the
/// canvas with its markup rather than a flattened copy of it.
fn copied_html_for(bytes: &[u8]) -> Option<String> {
    let (width, height, hash, html) = COPIED.with(|c| c.borrow().as_ref().map(|c| (c.width, c.height, c.hash, c.html.clone())))?;
    let pasted = image::load_from_memory(bytes).ok()?.to_rgba8();
    (pasted.width() == width && pasted.height() == height && pixels_hash(pasted.as_raw()) == hash).then_some(html)
}

/// The `alt` a picture goes in with: its file's name without the extension,
/// and nothing for a pasted bitmap, which has no name (the browser calls
/// every one of those `image.png`).
fn alt_from_name(name: Option<&str>, pasted: bool) -> String {
    let Some(name) = name else { return String::new() };
    if pasted && name.eq_ignore_ascii_case("image.png") {
        return String::new();
    }
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.to_string(),
        _ => name.to_string(),
    }
}

/// Add a picture to the note in pane `pane`, at `anchor`: the one way in,
/// whichever of the three ways the person chose. Answers at once; the image
/// appears when its bytes are stored ([`stored`]). A document this device
/// may only read takes none, and says so.
pub(crate) fn add_picture(store: AppStore, pane: PaneId, bytes: Vec<u8>, alt: String, anchor: SelectionAnchor) {
    let Some(active) = takes_pictures(store, pane) else { return };
    let request_id = NEXT_REQUEST.with(|next| next.replace(next.get() + 1));
    PENDING.with(|pending| {
        pending
            .borrow_mut()
            .insert(request_id, Pending { pane, store_id: active.store_id, node_id: active.node_id, anchor, alt })
    });
    put(store, active.store_id, active.node_id, bytes, request_id);
}

/// The note in pane `pane` when it takes pictures; why it does not is said.
fn takes_pictures(store: AppStore, pane: PaneId) -> Option<crate::state::ActiveEdit> {
    let Some(active) = rinch::prelude::untracked(|| store.pane(pane).active_edit.get()) else {
        not_added(store, pane, 1, NO_NOTE);
        return None;
    };
    let access = store.node_access(active.store_id, active.node_id);
    if !access.allows_write() {
        not_added(store, pane, 1, access.refusal());
        return None;
    }
    Some(active)
}

/// The answer to `PutBlob`: insert the image where it was aimed, and say what
/// there is to say (the picture was scaled down; it was refused).
pub(crate) fn stored(store: AppStore, request_id: u64, result: &Result<StoredBlob, String>) {
    let Some(pending) = PENDING.with(|pending| pending.borrow_mut().remove(&request_id)) else { return };
    let blob = match result {
        Ok(blob) => blob,
        Err(message) => {
            not_added(store, pending.pane, 1, message);
            return;
        }
    };
    let holds = rinch::prelude::untracked(|| store.pane(pending.pane).active_edit.get())
        .is_some_and(|edit| (edit.store_id, edit.node_id) == (pending.store_id, pending.node_id));
    if !holds {
        not_added(store, pending.pane, 1, NOTE_CLOSED);
        return;
    }
    // The anchor names the place the picture was aimed at however much was
    // typed meanwhile. It is lost when a peer's change re-projected the
    // document while the picture was on its way; the caret is then the best
    // place there is.
    let at = pending.anchor.selection();
    let inserted = match blob.size {
        // A canvas from the start, the picture locked in its own layer
        // (docs/CANVAS_CONTRACT.md section 3).
        Some((w, h)) => crate::text_boards::insert_canvas(store, pending.pane, pending.store_id, pending.node_id, Some((&blob.url, w, h)), &pending.alt, at),
        // A picture whose size could not be read: a bare picture, which
        // becomes a canvas at its first mark, as one from before canvases.
        None => {
            let handle = crate::editor::editor(pending.pane);
            let src = blob.url.to_string();
            handle.insert_image_at(&pending.anchor, &src, &pending.alt) || handle.insert_image(&src, &pending.alt)
        }
    };
    if !inserted {
        not_added(store, pending.pane, 1, NO_PLACE);
    } else if let Some(notice) = &blob.notice {
        crate::events::show_notice(store, notice.clone());
    }
}

thread_local! {
    /// The panes a drop of files is being taken in.
    static DROPPING: RefCell<HashSet<PaneId>> = RefCell::new(HashSet::new());
}

/// How far apart the files of one drop may be: they reach a note one by one,
/// as each is read.
const ONE_DROP_MS: u32 = 1_000;

/// A file of a drop on pane `pane`'s text. The first clears what failed
/// before; what is said of one file of a drop outlasts the next.
fn drop_begins(store: AppStore, pane: PaneId) {
    if !DROPPING.with(|d| d.borrow_mut().insert(pane)) {
        return;
    }
    let _ = rinch::prelude::set_timeout(ONE_DROP_MS, move || {
        DROPPING.with(|d| d.borrow_mut().remove(&pane));
    });
    forget(store, pane);
}

/// Take pictures pasted into or dropped on pane `pane`'s editor
/// (`EditorHandle::on_image_input`). With this registered rinch never makes
/// a `data:` URL: the answer is always "later", and [`stored`] inserts.
pub(crate) fn take_image_input(store: AppStore, pane: PaneId) {
    use crate::rinch_editor::ImageInputSource;
    crate::editor::editor(pane).on_image_input(move |input| {
        if input.source == ImageInputSource::Drop {
            drop_begins(store, pane);
        } else {
            forget(store, pane);
            if let Some(html) = copied_html_for(&input.bytes) {
                if !crate::editor::editor(pane).paste(&PasteContent::new(None, Some(html))) {
                    not_added(store, pane, 1, NO_PLACE);
                }
                return None;
            }
        }
        let alt = alt_from_name(input.name.as_deref(), input.source == ImageInputSource::Paste);
        add_picture(store, pane, input.bytes, alt, input.anchor);
        None
    });
}

/// Edit > Insert > "Canvas from Picture...": pick a picture and add it at the focused pane's
/// caret. A native menu item cannot be greyed out reactively, so a pane with
/// no note, or a note this device may only read, answers with a sentence.
pub fn insert_image(store: AppStore) {
    let pane = store.focused();
    forget(store, pane);
    if takes_pictures(store, pane).is_none() {
        return;
    }
    // Taken before the dialog opens: the caret is the person's choice of
    // place, and a dialog may take the focus away.
    let anchor = crate::editor::editor(pane).anchor_selection();
    pick(store, pane, anchor);
}

/// The desktop's picker: rinch's file dialog, then the file's bytes.
#[cfg(feature = "native")]
fn pick(store: AppStore, pane: PaneId, anchor: SelectionAnchor) {
    // Driving the app over rinch's debug port (scripts/perf/README.md)
    // cannot work a native file dialog, paste from the clipboard or drop a
    // file. This names a file to take instead, and how it should arrive:
    // "paste" and "drop" hand it to the editor exactly as rinch does a
    // pasted or dropped picture. Never set in ordinary use.
    if let Ok(path) = std::env::var("PIMBLE_DEBUG_PICTURE") {
        let path = std::path::PathBuf::from(path);
        let name = path.file_name().map(|n| n.to_string_lossy().to_string());
        let Some(bytes) = read_picture(store, pane, &path) else { return };
        let source = match std::env::var("PIMBLE_DEBUG_PICTURE_AS").as_deref() {
            Ok("paste") => Some(crate::rinch_editor::ImageInputSource::Paste),
            Ok("drop") => Some(crate::rinch_editor::ImageInputSource::Drop),
            _ => None,
        };
        match source {
            Some(source) => {
                let mime = pimble_core::ImageMime::sniff(&bytes).map(|m| m.as_str()).unwrap_or("application/octet-stream");
                let name = name.filter(|_| source == crate::rinch_editor::ImageInputSource::Drop);
                crate::editor::editor(pane).offer_image_input(source, bytes, mime, name);
            }
            None => add_picture(store, pane, bytes, alt_from_name(name.as_deref(), false), anchor),
        }
        return;
    }
    let Some(path) = rinch::dialogs::open_file().set_title("Insert Canvas from Picture").add_filter("Pictures", &EXTENSIONS).pick_file() else {
        return;
    };
    let name = path.file_name().map(|n| n.to_string_lossy().to_string());
    let Some(bytes) = read_picture(store, pane, &path) else { return };
    add_picture(store, pane, bytes, alt_from_name(name.as_deref(), false), anchor);
}

#[cfg(feature = "native")]
fn read_picture(store: AppStore, pane: PaneId, path: &std::path::Path) -> Option<Vec<u8>> {
    std::fs::read(path).inspect_err(|e| unreadable(store, pane, e)).ok()
}

/// How much of a dropped file is read to tell whether it is a picture: the
/// longest signature `ImageMime::sniff` reads is an AVIF's `ftyp` box.
#[cfg(feature = "native")]
const SNIFFED: usize = 4096;

/// Files dropped on pane `pane`'s text that its editor left alone: those that
/// are no picture, every one when the note takes none, and the pictures rinch
/// does not take itself (an AVIF, a very large one, a drop beside the text),
/// which go in at the caret.
#[cfg(feature = "native")]
pub(crate) fn add_dropped_files(store: AppStore, pane: PaneId, paths: Vec<std::path::PathBuf>) {
    drop_begins(store, pane);
    for path in paths {
        // Its first bytes say whether it is a picture: a film or an archive
        // dropped here is never read whole.
        let mut head = Vec::with_capacity(SNIFFED);
        let opened = std::fs::File::open(&path).and_then(|file| std::io::Read::read_to_end(&mut std::io::Read::take(file, SNIFFED as u64), &mut head));
        if let Err(error) = opened {
            unreadable(store, pane, &error);
            continue;
        }
        if pimble_core::ImageMime::sniff(&head).is_none() {
            not_added(store, pane, 1, crate::boards::NOT_A_PICTURE);
            continue;
        }
        let Some(bytes) = read_picture(store, pane, &path) else { continue };
        let name = path.file_name().map(|n| n.to_string_lossy().to_string());
        let anchor = crate::editor::editor(pane).anchor_selection();
        add_picture(store, pane, bytes, alt_from_name(name.as_deref(), false), anchor);
    }
}

/// The browser's picker: a hidden file input, clicked for the person. One at
/// a time; an input left behind by a cancelled dialog is replaced.
#[cfg(not(feature = "native"))]
fn pick(store: AppStore, pane: PaneId, anchor: SelectionAnchor) {
    if open_picker(store, pane, anchor).is_none() {
        not_added(store, pane, 1, NO_PICKER);
    }
}

/// `None` when the page would not make or show the input.
#[cfg(not(feature = "native"))]
fn open_picker(store: AppStore, pane: PaneId, anchor: SelectionAnchor) -> Option<()> {
    use wasm_bindgen::JsCast;

    const INPUT_ID: &str = "pimble-picture-input";
    let document = web_sys::window()?.document()?;
    if let Some(old) = document.get_element_by_id(INPUT_ID) {
        old.remove();
    }
    let input = document.create_element("input").ok()?.dyn_into::<web_sys::HtmlInputElement>().ok()?;
    input.set_id(INPUT_ID);
    input.set_type("file");
    input.set_accept(ACCEPT);
    input.set_hidden(true);
    document.body()?.append_child(&input).ok()?;
    let picked = input.clone();
    let on_change = wasm_bindgen::closure::Closure::once_into_js(move |_: web_sys::Event| {
        let file = picked.files().and_then(|files| files.get(0));
        picked.remove();
        let Some(file) = file else { return };
        wasm_bindgen_futures::spawn_local(async move {
            let name = file.name();
            match wasm_bindgen_futures::JsFuture::from(file.array_buffer()).await {
                Ok(buffer) => {
                    let bytes = js_sys::Uint8Array::new(&buffer).to_vec();
                    add_picture(store, pane, bytes, alt_from_name(Some(&name), false), anchor);
                }
                Err(_) => not_added(store, pane, 1, UNREADABLE),
            }
        });
    });
    input.add_event_listener_with_callback("change", on_change.unchecked_ref()).ok()?;
    input.click();
    Some(())
}

// ── Pasted HTML ─────────────────────────────────────────────────────────────

/// The paste rule for pictures: pasted HTML keeps an `<img>` only when its
/// `src` is a `pimble-blob:` URL of a store that is open here. Anything
/// else (a `data:` URL, a web address, a file path) is left out and the rest
/// of the paste goes in as it would have. Fetching a remote picture into a
/// blob is not done.
pub(crate) struct PicturesPlugin {
    /// The pane whose editor it is in: a pasted marked-up picture's board is
    /// copied into that pane's note.
    pub pane: PaneId,
}

impl Plugin for PicturesPlugin {
    fn key(&self) -> PluginKey {
        PluginKey("pimble.pictures")
    }

    fn handle_paste(&self, state: &rinch_editor_core::state::EditorState, paste: &PasteContent) -> Option<rinch_editor_core::state::Transaction> {
        let html = paste.html.as_deref()?;
        if !html.to_ascii_lowercase().contains("<img") {
            return None;
        }
        let slice = rinch_editor_core::serialize::html::slice_from_html(state.schema(), html).ok()?;
        let stripped = strip_foreign_images(&slice, &|src| {
            // A board node embedded in text is a picture of the board
            // wherever it is kept (a store not here shows a placeholder).
            pimble_core::BoardUrl::parse(src).is_some()
                || src == crate::text_boards::IN_TEXT_SRC
                || BlobUrl::parse(src).is_some_and(|url| crate::links::with_app_store(|store| store.get_store_signal(url.store).is_some()).unwrap_or(false))
        });
        let removed = stripped.is_some();
        let base = stripped.unwrap_or(slice);
        // A marked-up picture brings its board, under a fresh id
        // (docs/IMAGE_MARKUP_CONTRACT.md section 2, "Copy and paste").
        let rebound = crate::text_boards::rebind_pasted_boards(state.schema(), &base, self.pane);
        if !removed && rebound.is_none() {
            return None;
        }
        let kept = rebound.unwrap_or(base);
        if removed {
            crate::links::later(|store| crate::events::show_notice(store, PASTE_STRIPPED.to_string()));
        }
        // In code a paste is its text, and the default does that.
        let in_code = state.doc.resolve(state.selection.from()).is_ok_and(|pos| pos.parent().node_type().spec().code);
        if in_code && paste.text.is_some() {
            return None;
        }
        let mut tr = state.tr();
        if kept.content.child_count() > 0 && tr.replace_selection(kept).is_err() {
            // Nowhere to put what is left (a selection of table cells):
            // nothing is pasted rather than the pictures let through.
            return Some(state.tr());
        }
        Some(tr)
    }
}

/// `slice` without the images `keep` does not vouch for, or `None` when it
/// holds none of those (the paste is then nobody's business here). A block
/// at the top of the slice that held nothing but such pictures goes with
/// them, unless it is an open edge of the slice.
fn strip_foreign_images(slice: &Slice, keep: &dyn Fn(&str) -> bool) -> Option<Slice> {
    fn strip(node: &Node, keep: &dyn Fn(&str) -> bool, removed: &mut bool) -> Option<Node> {
        if node.type_name() == "image" {
            if keep(node.attrs().get_str("src").unwrap_or_default()) {
                return Some(node.clone());
            }
            *removed = true;
            return None;
        }
        if node.is_text() || node.child_count() == 0 {
            return Some(node.clone());
        }
        let children: Vec<Node> = node.content().iter().filter_map(|child| strip(child, keep, removed)).collect();
        Some(node.copy_with_content(Fragment::from_children(children)))
    }

    let mut removed = false;
    let count = slice.content.child_count();
    let mut top = Vec::with_capacity(count);
    for (i, child) in slice.content.iter().enumerate() {
        let Some(stripped) = strip(child, keep, &mut removed) else { continue };
        let open_edge = (i == 0 && slice.open_start > 0) || (i + 1 == count && slice.open_end > 0);
        let emptied = child.is_textblock() && child.child_count() > 0 && stripped.child_count() == 0;
        if emptied && !open_edge {
            continue;
        }
        top.push(stripped);
    }
    removed.then(|| Slice::new(Fragment::from_children(top), slice.open_start, slice.open_end))
}

#[cfg(all(test, feature = "native"))]
mod tests;
