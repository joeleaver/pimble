//! Pictures on boards: the decoded cache, its budget, fetching what boards
//! want through the blob cache, and decoding off the UI thread.

use super::*;

// ── Pictures on boards ──────────────────────────────────────────────────────

#[derive(Default)]
pub(super) struct Pictures {
    /// Decoded, by `src`.
    pub(super) decoded: HashMap<String, Arc<Picture>>,
    /// Their bytes as stored, by `src` (Save Original As..., SVG export).
    pub(super) raw: HashMap<String, Arc<Vec<u8>>>,
    /// Asked for by a render and not yet fetched.
    pub(super) wanted: HashSet<String>,
    /// Asked of the backend (or being decoded).
    pub(super) asked: HashSet<String>,
    /// Answered "not here": asked again by [`retry_missing_pictures`].
    pub(super) missing: HashSet<String>,
    /// When each decoded picture was last drawn from (ms).
    pub(super) used: HashMap<String, f64>,
    /// A trim is due ([`trim_pictures`]).
    pub(super) trim_armed: bool,
}

/// The decoded pictures boards keep (docs/DRAWING_CONTRACT.md "Large
/// canvases"): past this, those not drawn from for [`PICTURE_IDLE_MS`] go
/// (asked for again, from their bytes kept here, when a render needs them).
/// A county-sized layer flattened at full density is about 130 pictures of
/// 16 MB, which every one were held for good before.
pub(super) const PICTURE_BUDGET: usize = 512 << 20;
pub(super) const PICTURE_IDLE_MS: f64 = 4000.0;

/// A decoded picture's bytes: its pixels and its smaller levels.
pub(super) fn picture_bytes_held(picture: &Picture) -> usize {
    picture.width() as usize * picture.height() as usize * 4 * 4 / 3
}

/// Drop the decoded pictures not drawn from lately while the cache is past
/// its budget; checked again a moment later while anything is held that
/// may go then. Never one drawn from in the last few seconds, so a view
/// that needs more than the budget at once keeps what it shows.
pub(super) fn trim_pictures() {
    let now = crate::text_boards::now_ms();
    let again = PICTURES.with(|p| {
        let mut p = p.borrow_mut();
        p.trim_armed = false;
        let mut total: usize = p.decoded.values().map(|pic| picture_bytes_held(pic)).sum();
        if total <= PICTURE_BUDGET {
            return false;
        }
        let mut by_age: Vec<(f64, String)> = p.decoded.keys().map(|k| (p.used.get(k).copied().unwrap_or(0.0), k.clone())).collect();
        by_age.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut kept_recent = false;
        for (used, src) in by_age {
            if total <= PICTURE_BUDGET / 10 * 8 {
                break;
            }
            if now - used < PICTURE_IDLE_MS {
                kept_recent = true;
                break;
            }
            if let Some(pic) = p.decoded.remove(&src) {
                total = total.saturating_sub(picture_bytes_held(&pic));
            }
            p.used.remove(&src);
            p.asked.remove(&src);
        }
        tracing::debug!("board pictures: {} decoded, {} MB held after a trim", p.decoded.len(), total >> 20);
        kept_recent && total > PICTURE_BUDGET
    });
    if again {
        trim_pictures_soon();
    }
}

/// [`trim_pictures`] in a moment, once.
pub(super) fn trim_pictures_soon() {
    let arm = PICTURES.with(|p| !std::mem::replace(&mut p.borrow_mut().trim_armed, true));
    if arm {
        let _ = set_timeout(PICTURE_IDLE_MS as u32 + 500, trim_pictures);
    }
}

thread_local! {
    pub(super) static PICTURES: RefCell<Pictures> = RefCell::new(Pictures::default());
}

/// The renderer's pictures: the decoded ones, and a note of every one it
/// wanted and did not find.
pub(super) fn picture_source() -> impl Fn(&str) -> Option<Arc<Picture>> {
    |src: &str| {
        PICTURES.with(|p| {
            let mut p = p.borrow_mut();
            match p.decoded.get(src).cloned() {
                Some(picture) => {
                    p.used.insert(src.to_string(), crate::text_boards::now_ms());
                    Some(picture)
                }
                None => {
                    if !p.asked.contains(src) {
                        p.wanted.insert(src.to_string());
                    }
                    None
                }
            }
        })
    }
}

/// A picture this window made (a flattened layer), put in the cache under
/// the URL it was stored at, so it shows at once and is not fetched back.
pub(super) fn seed_picture(src: &str, picture: Arc<Picture>, bytes: Vec<u8>) {
    PICTURES.with(|p| {
        let mut p = p.borrow_mut();
        p.decoded.insert(src.to_string(), picture);
        p.used.insert(src.to_string(), crate::text_boards::now_ms());
        p.raw.insert(src.to_string(), Arc::new(bytes));
        p.wanted.remove(src);
    });
}

/// A picture's bytes as stored, when this window has them.
pub(super) fn picture_bytes(src: &str) -> Option<Vec<u8>> {
    if let Some(bytes) = PICTURES.with(|p| p.borrow().raw.get(src).cloned()) {
        return Some(bytes.as_ref().clone());
    }
    let url = BlobUrl::parse(src)?;
    crate::pictures::held_bytes(&url).map(|b| b.as_ref().clone())
}

/// Fetch what the last frames wanted, through the one picture cache
/// (`pictures::want`: fetched once however many ask).
pub(super) fn request_wanted_pictures() {
    let wanted: Vec<String> = PICTURES.with(|p| {
        let mut p = p.borrow_mut();
        let wanted: Vec<String> = p.wanted.drain().collect();
        p.asked.extend(wanted.iter().cloned());
        wanted
    });
    let mut any_missing = false;
    for src in wanted {
        let Some(url) = BlobUrl::parse(&src) else { continue };
        match crate::pictures::want(&url, crate::pictures::Then::TakesTheAnswer) {
            crate::pictures::Want::Held(bytes) => decode(src, bytes),
            // `blob_loaded` takes it.
            crate::pictures::Want::Coming => {}
            // Not here when last asked: asked again with the others.
            crate::pictures::Want::Missing => {
                PICTURES.with(|p| {
                    let mut p = p.borrow_mut();
                    p.asked.remove(&src);
                    p.missing.insert(src);
                });
                any_missing = true;
            }
        }
    }
    if any_missing {
        crate::pictures::ask_again_later();
    }
}

/// Ask again for the pictures boards wanted that were not here: one that
/// arrives is decoded and drawn as if it had been there all along.
pub(crate) fn retry_missing_pictures() {
    let any = PICTURES.with(|p| {
        let mut p = p.borrow_mut();
        let missing: Vec<String> = p.missing.drain().collect();
        let any = !missing.is_empty();
        p.wanted.extend(missing);
        any
    });
    if any {
        request_wanted_pictures();
    }
}

/// The answer to a `GetBlob`: a board waiting for that picture gets it.
pub(crate) fn blob_loaded(url: &BlobUrl, result: &Result<Arc<Vec<u8>>, String>) {
    let src = url.to_string();
    if !PICTURES.with(|p| p.borrow().asked.contains(&src)) {
        return;
    }
    match result {
        Ok(bytes) => decode(src, bytes.clone()),
        // Not here (yet): asked again shortly (`pictures::ask_again_later`).
        Err(_) => {
            PICTURES.with(|p| {
                let mut p = p.borrow_mut();
                p.asked.remove(&src);
                p.missing.insert(src);
            });
            crate::pictures::ask_again_later();
        }
    }
}

/// Decode a picture's bytes, off the UI thread on the desktop, and show it on
/// every board that names it.
pub(super) fn decode(src: String, bytes: Arc<Vec<u8>>) {
    PICTURES.with(|p| {
        p.borrow_mut().raw.insert(src.clone(), bytes.clone());
    });
    #[cfg(feature = "native")]
    std::thread::spawn(move || {
        let picture = Picture::decode(&bytes);
        run_on_main_thread(move || installed(src, picture.map(Arc::new).map_err(|e| e.to_string())));
    });
    #[cfg(not(feature = "native"))]
    {
        let _ = set_timeout(0, move || installed(src, Picture::decode(&bytes).map(Arc::new).map_err(|e| e.to_string())));
    }
}

pub(super) fn installed(src: String, picture: Result<Arc<Picture>, String>) {
    match picture {
        Ok(picture) => {
            PICTURES.with(|p| {
                let mut p = p.borrow_mut();
                p.decoded.insert(src.clone(), picture);
                p.used.insert(src.clone(), crate::text_boards::now_ms());
            });
            trim_pictures_soon();
            crate::text_boards::board_pictures_arrived();
        }
        Err(e) => {
            tracing::warn!("the picture {src} could not be decoded: {e}");
            return;
        }
    }
    for pane in PaneId::ALL {
        let touched = with_session(pane, |s| {
            let mut rects: Vec<Rect> = s
                .view
                .snapshot()
                .elements
                .iter()
                .filter(|e| matches!(&e.raw.geom, Geom::Picture(g) if g.src == src))
                .map(|e| e.bounds)
                .collect();
            rects.extend(paint::pixels_bounds(s.view.snapshot(), &src));
            for rect in &rects {
                s.view.invalidate(*rect);
            }
            s.nav_generation += 1;
            !rects.is_empty()
        });
        if touched == Some(true) {
            present(pane);
            if let Some(store) = APP.with(Cell::get) {
                nav::changed(store, pane);
                paint::thumbs_due(store, pane);
            }
        }
    }
}


/// The decoded pictures `snapshot` names, for drawing it elsewhere (a
/// picture in text, an embed), and whether every one is here; the missing
/// ones are fetched, and `text_boards::board_pictures_arrived` hears when they are.
pub(crate) fn pictures_of(snapshot: &BoardSnapshot) -> (HashMap<String, Arc<Picture>>, bool) {
    let source = picture_source();
    let mut found = HashMap::new();
    let mut all = true;
    // Pictures, and the pictures paint layers' `pixels` operations draw.
    for src in snapshot.picture_srcs() {
        match source(&src) {
            Some(picture) => {
                found.insert(src, picture);
            }
            None => all = false,
        }
    }
    if !all {
        request_wanted_pictures();
    }
    (found, all)
}
