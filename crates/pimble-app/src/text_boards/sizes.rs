//! How large a canvas in text is made (docs/IMAGES_CONTRACT.md, "Showing"):
//! a picture as it came in is handed to rinch at the size it is shown, never
//! as its original bytes when those are larger (rinch decodes what it is
//! given at full size and keeps it: 50 MB for one phone photo), and a canvas
//! made narrower than the text had room for is made again when the text
//! grows wider (a wider pane, a move to a screen of another scale).

use super::*;

/// What a canvas in text was last made for, when the room in the text
/// limited it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Made {
    /// A picture as it came in, made this many screen pixels wide (it was
    /// wider).
    Preview(u32),
    /// A board drawn to fit text this many CSS pixels wide (it was wider).
    Drawn(f32),
}

thread_local! {
    /// By source: what each canvas shown was made for, when the text's
    /// width limited it.
    pub(super) static MADE_FOR: RefCell<HashMap<String, Made>> = RefCell::new(HashMap::new());
    /// The pending look at whether the text grew ([`text_resized`]).
    static RESIZE_TIMER: RefCell<Option<TimeoutHandle>> = const { RefCell::new(None) };
}

/// The widest, in screen pixels, a picture in text is shown at when the text
/// is `width` CSS pixels wide: at the screen's scale (the app's zoom with
/// it), and never fewer pixels than CSS pixels, so the picture is laid out
/// exactly as its original would be (an image's own size is its pixels).
pub(super) fn shown_px(width: f32) -> u32 {
    let scale = untracked(rinch::scale_factor) as f32;
    let scale = if scale.is_finite() { scale.max(1.0) } else { 1.0 };
    (width * scale).ceil().max(1.0) as u32
}

/// Whether `src`, shown as its picture as it came in, is shown as it should
/// be for text `px` screen pixels wide: made no narrower than that, or whole.
pub(super) fn preview_is_current(src: &str, px: u32) -> bool {
    let shown = rendered(|r| r.plain.contains(src) && r.images.contains_key(src));
    shown
        && MADE_FOR.with(|m| match m.borrow().get(src) {
            Some(Made::Preview(made)) => *made >= px,
            Some(Made::Drawn(_)) => false,
            None => true,
        })
}

/// Hand rinch `src`'s picture as it came in (`original`, its stored bytes)
/// made at most `px` screen pixels wide, off the UI thread on the desktop.
pub(super) fn show_preview(src: String, original: Arc<Vec<u8>>, px: u32) {
    let work = move || pimble_image::preview(&original, px).map(Arc::new).ok_or(original);
    let done = move |made: Result<Arc<Vec<u8>>, Arc<Vec<u8>>>| {
        let bytes = match made {
            Ok(preview) => {
                MADE_FOR.with(|m| m.borrow_mut().insert(src.clone(), Made::Preview(px)));
                preview
            }
            // No wider than shown (or nothing here reads it): as it is.
            Err(original) => {
                MADE_FOR.with(|m| m.borrow_mut().remove(&src));
                original
            }
        };
        deliver(src.clone(), bytes, true);
        finished(&src);
    };
    #[cfg(all(feature = "native", not(test)))]
    std::thread::spawn(move || {
        let made = work();
        run_on_main_thread(move || done(made));
    });
    #[cfg(any(not(feature = "native"), test))]
    done(work());
}

/// A board of `rect` (board units) was drawn into text `width` CSS pixels
/// wide at `scale` pixels per unit: remember whether the width limited it.
pub(super) fn drawn(src: &str, rect: &Rect, scale: f32, width: f32) {
    let limited = rect.w * scale + 0.5 < rect.w * TEXT_SCALE.min(MAX_TEXT_PX / rect.w.max(rect.h).max(1.0));
    MADE_FOR.with(|m| {
        let mut m = m.borrow_mut();
        if limited {
            m.insert(src.to_string(), Made::Drawn(width));
        } else {
            m.remove(src);
        }
    });
}

/// The scale a board of `rect` is drawn at in text `width` CSS pixels wide:
/// one CSS pixel per unit, smaller when the text or [`MAX_TEXT_PX`] is.
pub(super) fn fit_scale(rect: &Rect, width: f32) -> f32 {
    TEXT_SCALE.min(MAX_TEXT_PX / rect.w.max(rect.h).max(1.0)).min(width / rect.w.max(1.0))
}

/// Watch pane text's size, and the screen's scale: when either grows, what
/// was made narrower than it now could be is made again. Called where the
/// pane's text is built, so the watch lives as long as the pane.
pub(super) fn watch_text_size(bounds: Signal<rinch::core::ElementBounds>) {
    let _ = rinch::Effect::new(move || {
        let _ = bounds.get().width;
        let _ = rinch::scale_factor();
        untracked(text_resized);
    });
}

/// The text or the screen's scale changed: look again shortly (a drag of a
/// divider changes it on every frame).
fn text_resized() {
    if let Some(old) = RESIZE_TIMER.with(|t| t.borrow_mut().take()) {
        clear_timeout(old);
    }
    #[cfg(not(test))]
    {
        // Armed by no owner, so the effect running now does not take it.
        let handle = rinch::core::reactive::unowned(|| {
            set_timeout(300, || {
                RESIZE_TIMER.with(|t| t.borrow_mut().take());
                make_grown_again(text_width());
            })
        });
        RESIZE_TIMER.with(|t| *t.borrow_mut() = Some(handle));
    }
}

/// Draw again what text `width` CSS pixels wide has more room for than it
/// was made for.
pub(super) fn make_grown_again(width: f32) {
    let px = shown_px(width);
    let grown: HashSet<String> = MADE_FOR.with(|m| {
        m.borrow()
            .iter()
            .filter(|(_, made)| match made {
                Made::Preview(made) => px > *made,
                Made::Drawn(made) => width > *made + 0.5,
            })
            .map(|(src, _)| src.clone())
            .collect()
    });
    if !grown.is_empty() {
        schedule_shown(grown);
    }
}

/// Forget what the sources not in `shown` were made for.
pub(super) fn forget_unshown_sizes(shown: &HashSet<String>) {
    MADE_FOR.with(|m| m.borrow_mut().retain(|src, _| shown.contains(src)));
}
