//! Picture files picked, dropped or pasted: from paths and the clipboard on
//! the desktop, from file inputs, drops and pastes in the browser.

use super::*;
use crate::pictures::{forget, not_added};

/// Files dropped on a tree row or a board, or picked: each picture where
/// `dest` says, in order. Files that are not pictures are left out with a
/// sentence.
#[cfg(feature = "native")]
pub(crate) fn add_image_files(store: AppStore, dest: Dest, paths: Vec<std::path::PathBuf>) {
    let shown = dest.pane(store);
    forget(store, shown);
    let mut pictures = Vec::new();
    let mut svgs = Vec::new();
    let mut skipped = 0;
    for path in paths {
        let name = path.file_name().map(|n| n.to_string_lossy().to_string());
        match std::fs::read(&path) {
            // SVG dropped on a board is drawn in (docs/DRAWING_CONTRACT.md,
            // "SVG in").
            Ok(bytes) if matches!(dest, Dest::Board(..)) && svg_import::is_svg_file(name.as_deref(), &bytes) => svgs.push((name, bytes)),
            Ok(bytes) if pimble_core::ImageMime::sniff(&bytes).is_some() => {
                pictures.push((path.file_name().map(|n| n.to_string_lossy().to_string()), bytes));
            }
            Ok(_) => skipped += 1,
            Err(e) => crate::pictures::unreadable(store, shown, &e),
        }
    }
    not_added(store, shown, skipped, NOT_A_PICTURE);
    if let (Dest::Board(pane, at), false) = (dest, svgs.is_empty()) {
        svg_import::import_files(store, pane, at, svgs);
    }
    if !pictures.is_empty() {
        add_pictures(store, dest, pictures);
    }
}

/// A row's "Paste Picture" on the desktop (the picture on the clipboard becomes
/// an image node under the row), or Ctrl+V on a board (it goes on the board).
#[cfg(feature = "native")]
pub(crate) fn paste_image(store: AppStore, dest: Dest) {
    let shown = dest.pane(store);
    forget(store, shown);
    let image = match rinch::clipboard::paste_image() {
        Ok(image) => image,
        Err(_) => {
            not_added(store, shown, 1, "There is no picture on the clipboard.");
            return;
        }
    };
    let (w, h) = (image.width as u32, image.height as u32);
    let mut png = Vec::new();
    let encoded = ::image::ImageEncoder::write_image(
        ::image::codecs::png::PngEncoder::new(&mut png),
        &image.bytes,
        w,
        h,
        ::image::ExtendedColorType::Rgba8,
    );
    if encoded.is_err() {
        not_added(store, shown, 1, NOT_A_PICTURE);
        return;
    }
    add_pictures(store, dest, vec![(None, png)]);
}

/// The browser's picker for "New Canvas from Picture..." and the board's picture button: a
/// hidden file input taking several pictures, read in order.
#[cfg(not(feature = "native"))]
pub(super) fn pick_in_browser(store: AppStore, dest: Dest) {
    if open_picker(store, dest).is_none() {
        not_added(store, dest.pane(store), 1, crate::pictures::NO_PICKER);
    }
}

/// `None` when the page would not make or show the input.
#[cfg(not(feature = "native"))]
fn open_picker(store: AppStore, dest: Dest) -> Option<()> {
    use wasm_bindgen::JsCast;

    const INPUT_ID: &str = "pimble-image-node-input";
    let document = web_sys::window()?.document()?;
    if let Some(old) = document.get_element_by_id(INPUT_ID) {
        old.remove();
    }
    let input = document.create_element("input").ok()?.dyn_into::<web_sys::HtmlInputElement>().ok()?;
    input.set_id(INPUT_ID);
    input.set_type("file");
    input.set_multiple(true);
    input.set_accept("image/png,image/jpeg,image/gif,image/webp");
    input.set_hidden(true);
    document.body()?.append_child(&input).ok()?;
    let picked = input.clone();
    // Taken once: a browser may report the change twice, and a one-shot
    // closure called again throws.
    let taken = std::rc::Rc::new(Cell::new(false));
    let on_change = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
        if taken.replace(true) {
            return;
        }
        let files = picked.files();
        picked.remove();
        if let Some(files) = files {
            read_files(store, dest, files, false);
        }
    });
    input.add_event_listener_with_callback("change", on_change.as_ref().unchecked_ref()).ok()?;
    on_change.forget();
    input.click();
    Some(())
}

/// Read a browser `FileList` in order and put each picture where `dest`
/// says. `pasted`: a clipboard bitmap, which the browser names `image.png`;
/// an image node is called "Picture" instead.
#[cfg(not(feature = "native"))]
pub(super) fn read_files(store: AppStore, dest: Dest, files: web_sys::FileList, pasted: bool) {
    let mut files: Vec<web_sys::File> = (0..files.length()).filter_map(|i| files.get(i)).collect();
    // SVG put on a board is drawn in (docs/DRAWING_CONTRACT.md, "SVG in").
    if let Dest::Board(pane, at) = dest {
        let (svgs, rest): (Vec<_>, Vec<_>) = files.into_iter().partition(svg_import::is_svg_web_file);
        svg_import::read_files(store, pane, at, svgs);
        files = rest;
    }
    if files.is_empty() {
        return;
    }
    wasm_bindgen_futures::spawn_local(async move {
        let shown = dest.pane(store);
        forget(store, shown);
        let mut pictures = Vec::new();
        for file in files {
            let name = file.name();
            match wasm_bindgen_futures::JsFuture::from(file.array_buffer()).await {
                Ok(buffer) => {
                    let bytes = js_sys::Uint8Array::new(&buffer).to_vec();
                    if pimble_core::ImageMime::sniff(&bytes).is_some() {
                        pictures.push(((!pasted).then_some(name), bytes));
                    } else {
                        not_added(store, shown, 1, NOT_A_PICTURE);
                    }
                }
                Err(_) => not_added(store, shown, 1, crate::pictures::UNREADABLE),
            }
        }
        if !pictures.is_empty() {
            add_pictures(store, dest, pictures);
        }
    });
}

/// The browser's way in for a drop of image files on a tree row or a board,
/// and a paste with a tree row or a board focused: page-level listeners,
/// installed once, that find the row by its `data-pimble-row` attribute
/// (dropped) or the tree's selected row (pasted while no editor or field has
/// the keyboard), and the board by its canvas's `data-pimble-board` (dropped)
/// or its surface having the keyboard (pasted).
#[cfg(not(feature = "native"))]
pub(crate) fn install_browser_handlers(store: AppStore) {
    use wasm_bindgen::JsCast;

    thread_local! {
        static INSTALLED: Cell<bool> = const { Cell::new(false) };
    }
    if INSTALLED.with(|i| i.replace(true)) {
        return;
    }
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };

    fn row_of(target: Option<web_sys::EventTarget>) -> Option<String> {
        let element = target?.dyn_into::<web_sys::Element>().ok()?;
        element.closest("[data-pimble-row]").ok()??.get_attribute("data-pimble-row")
    }
    /// The board pane a drop is over and where, physical pixels over its
    /// surface.
    fn board_of(event: &web_sys::DragEvent) -> Option<(PaneId, (f32, f32))> {
        let element = event.target()?.dyn_into::<web_sys::Element>().ok()?;
        let canvas = element.closest("[data-pimble-board]").ok()??;
        let pane = PaneId::from_index(canvas.get_attribute("data-pimble-board")?.parse().ok()?)?;
        let rect = canvas.get_bounding_client_rect();
        let scale = scale_of(pane);
        let x = (event.client_x() as f64 - rect.left()) as f32 * scale;
        let y = (event.client_y() as f64 - rect.top()) as f32 * scale;
        Some((pane, (x, y)))
    }
    fn carries_files(event: &web_sys::DragEvent) -> bool {
        event.data_transfer().is_some_and(|dt| dt.types().iter().any(|t| t.as_string().as_deref() == Some("Files")))
    }

    let over = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::DragEvent)>::new(move |event: web_sys::DragEvent| {
        if carries_files(&event) && (row_of(event.target()).is_some() || board_of(&event).is_some()) {
            event.prevent_default();
        }
    });
    let _ = document.add_event_listener_with_callback("dragover", over.as_ref().unchecked_ref());
    over.forget();

    let drop = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::DragEvent)>::new(move |event: web_sys::DragEvent| {
        if !carries_files(&event) {
            return;
        }
        let dest = if let Some((pane, at)) = board_of(&event) {
            Dest::Board(pane, Some(at))
        } else {
            let Some(row) = row_of(event.target()) else { return };
            let Some((store_id, parent_id)) = crate::tree_view::create_parent_of_row(store, &row) else { return };
            Dest::Under(store_id, parent_id)
        };
        event.prevent_default();
        let Some(files) = event.data_transfer().and_then(|dt| dt.files()) else { return };
        read_files(store, dest, files, false);
    });
    let _ = document.add_event_listener_with_callback("drop", drop.as_ref().unchecked_ref());
    drop.forget();

    let paste = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::ClipboardEvent)>::new(move |event: web_sys::ClipboardEvent| {
        if event.default_prevented() {
            return;
        }
        // A board with the keyboard (and no text being typed on it) takes
        // the picture.
        if let Some(pane) = keyboard_board() {
            // SVG markup pasted as text is drawn in.
            if let Some(text) = event.clipboard_data().and_then(|dt| dt.get_data("text/plain").ok()).filter(|t| svg_import::is_svg_markup(t)) {
                event.prevent_default();
                svg_import::import_text(store, pane, &text, None);
                return;
            }
            let Some(files) = event.clipboard_data().and_then(|dt| dt.files()) else { return };
            if files.length() == 0 {
                return;
            }
            event.prevent_default();
            read_files(store, Dest::Board(pane, None), files, true);
            return;
        }
        // Otherwise only when nothing that takes text has the keyboard.
        let focused = web_sys::window().and_then(|w| w.document()).and_then(|d| d.active_element());
        if focused.is_some_and(|el| {
            let tag = el.tag_name().to_ascii_lowercase();
            tag == "input" || tag == "textarea" || el.closest("[data-pm-editor]").ok().flatten().is_some() || el.closest("[contenteditable]").ok().flatten().is_some()
        }) {
            return;
        }
        if untracked(|| store.pane(store.focused()).show_editor.get()) {
            return;
        }
        let Some(files) = event.clipboard_data().and_then(|dt| dt.files()) else { return };
        if files.length() == 0 {
            return;
        }
        let Some(row) = untracked(|| store.selected_id.get()) else { return };
        let Some((store_id, parent_id)) = crate::tree_view::create_parent_of_row(store, &row) else { return };
        event.prevent_default();
        read_files(store, Dest::Under(store_id, parent_id), files, true);
    });
    let _ = document.add_event_listener_with_callback("paste", paste.as_ref().unchecked_ref());
    paste.forget();
}

/// The board pane whose surface has the keyboard, unless text is being typed
/// on it.
#[cfg(not(feature = "native"))]
pub(super) fn keyboard_board() -> Option<PaneId> {
    let focused = rinch::render_surface::focused_surface_id()?;
    PaneId::ALL.into_iter().find(|&pane| {
        surface_of(pane).is_some_and(|s| s.id() == focused) && with_session(pane, |s| s.text.is_none()).unwrap_or(false)
    })
}
