//! Pictures on boards: the decoded cache, fetching what boards want through
//! the blob cache, and decoding off the UI thread, each picture at the detail
//! it is drawn at (docs/IMAGE_MARKUP_CONTRACT.md, "Pictures held at the size
//! drawn"). What is kept, and for how long, is [`super::picture_keep`].

use super::*;
use pimble_board::{reduction_for, PictureSource};

// ── Pictures on boards ──────────────────────────────────────────────────────

#[derive(Default)]
pub(super) struct Pictures {
    /// Decoded, by `src`, each at the detail last asked for
    /// ([`Picture::reduction`]).
    pub(super) decoded: HashMap<String, Arc<Picture>>,
    /// Their bytes as stored, by `src` (decoding at another detail, Save
    /// Original As..., SVG export), kept as long as the decoded picture.
    pub(super) raw: HashMap<String, Arc<Vec<u8>>>,
    /// Asked for by a render and not yet fetched: the reduction wanted (the
    /// finest asked).
    pub(super) wanted: HashMap<String, u32>,
    /// Asked of the backend or being decoded, at this reduction.
    pub(super) asked: HashMap<String, u32>,
    /// Answered "not here", with the reduction wanted: asked again by
    /// [`retry_missing_pictures`].
    pub(super) missing: HashMap<String, u32>,
    /// When each decoded picture was last drawn from (ms).
    pub(super) used: HashMap<String, f64>,
    /// When each was last drawn at a scale that needed all the detail it is
    /// held at (ms): past [`super::picture_keep::PICTURE_IDLE_MS`], a
    /// picture shown coarser now is held coarser.
    pub(super) fine_used: HashMap<String, f64>,
    /// What each canvas in text shown needs (`text_boards`' source, then
    /// the reduction each of its pictures may be held at).
    pub(super) text_needs: HashMap<String, HashMap<String, u32>>,
    /// A look at what is kept is due ([`super::picture_keep::trim_pictures`]).
    pub(super) trim_armed: bool,
}

thread_local! {
    pub(super) static PICTURES: RefCell<Pictures> = RefCell::new(Pictures::default());
}

/// The renderer's pictures: at the detail each draw needs
/// ([`PictureSource::picture_for`]), and at full detail where every pixel
/// counts ([`PictureSource::picture`]: paint layers, export, flattening).
/// What is not held at the detail asked for is fetched or decoded again, and
/// the view is drawn again when it comes.
pub(crate) struct BoardPictures;

impl PictureSource for BoardPictures {
    fn picture(&self, src: &str) -> Option<Arc<Picture>> {
        look(src, 1, false)
    }

    fn picture_for(&self, src: &str, scale: f32) -> Option<Arc<Picture>> {
        look(src, reduction_for(scale), true)
    }
}

/// The renderer's pictures ([`BoardPictures`]).
pub(super) fn picture_source() -> BoardPictures {
    BoardPictures
}

/// The picture `src` when a view holds it at full detail; asks for nothing
/// (an exact copy, [`super::full_pictures`], decodes its own otherwise).
pub(super) fn held_at_full(src: &str) -> Option<Arc<Picture>> {
    PICTURES.with(|p| p.borrow().decoded.get(src).filter(|picture| picture.reduction() == 1).cloned())
}

/// The picture `src` for a draw that needs it held at `need` or finer: the
/// one held when it is fine enough; else the finer one is asked for and,
/// when `coarser_meanwhile`, the one held is answered until it comes.
fn look(src: &str, need: u32, coarser_meanwhile: bool) -> Option<Arc<Picture>> {
    PICTURES.with(|p| {
        let mut p = p.borrow_mut();
        let now = crate::text_boards::now_ms();
        let held = p.decoded.get(src).cloned();
        if let Some(picture) = &held {
            p.used.insert(src.to_string(), now);
            if picture.reduction() <= need {
                if picture.reduction() == need {
                    p.fine_used.insert(src.to_string(), now);
                }
                return held;
            }
        }
        want(&mut p, src, need);
        held.filter(|_| coarser_meanwhile)
    })
}

/// Note that `src` is wanted at reduction `need`, unless it is on its way at
/// that detail or finer already.
fn want(p: &mut Pictures, src: &str, need: u32) {
    if p.asked.get(src).is_some_and(|asked| *asked <= need) {
        return;
    }
    let entry = p.wanted.entry(src.to_string()).or_insert(need);
    *entry = (*entry).min(need);
}

/// A picture this window made (a flattened layer), put in the cache under
/// the URL it was stored at, so it shows at once and is not fetched back.
pub(super) fn seed_picture(src: &str, picture: Arc<Picture>, bytes: Vec<u8>) {
    PICTURES.with(|p| {
        let mut p = p.borrow_mut();
        let now = crate::text_boards::now_ms();
        p.decoded.insert(src.to_string(), picture);
        p.used.insert(src.to_string(), now);
        p.fine_used.insert(src.to_string(), now);
        p.raw.insert(src.to_string(), Arc::new(bytes));
        p.wanted.remove(src);
    });
    super::picture_keep::trim_pictures_soon();
}

/// A picture's bytes as stored, when this window has them.
pub(super) fn picture_bytes(src: &str) -> Option<Vec<u8>> {
    picture_bytes_shared(src).map(|bytes| bytes.as_ref().clone())
}

/// [`picture_bytes`], without copying them.
pub(super) fn picture_bytes_shared(src: &str) -> Option<Arc<Vec<u8>>> {
    if let Some(bytes) = PICTURES.with(|p| p.borrow().raw.get(src).cloned()) {
        return Some(bytes);
    }
    let url = BlobUrl::parse(src)?;
    crate::pictures::held_bytes(&url)
}

/// Fetch what the last frames wanted, through the one picture cache
/// (`pictures::want`: fetched once however many ask), and decode it at the
/// detail wanted.
pub(super) fn request_wanted_pictures() {
    let wanted: Vec<(String, u32, Option<Arc<Vec<u8>>>)> = PICTURES.with(|p| {
        let mut p = p.borrow_mut();
        let wanted: Vec<(String, u32)> = p.wanted.drain().collect();
        wanted
            .into_iter()
            .map(|(src, need)| {
                p.asked.insert(src.clone(), need);
                let raw = p.raw.get(&src).cloned();
                (src, need, raw)
            })
            .collect()
    });
    let mut any_missing = false;
    for (src, need, raw) in wanted {
        // Held already (at another detail): decoded again from its bytes.
        if let Some(bytes) = raw {
            decode(src, bytes, need);
            continue;
        }
        let Some(url) = BlobUrl::parse(&src) else { continue };
        match crate::pictures::want(&url, crate::pictures::Then::TakesTheAnswer) {
            crate::pictures::Want::Held(bytes) => decode(src, bytes, need),
            // `blob_loaded` takes it.
            crate::pictures::Want::Coming => {}
            // Not here when last asked: asked again with the others.
            crate::pictures::Want::Missing => {
                PICTURES.with(|p| {
                    let mut p = p.borrow_mut();
                    p.asked.remove(&src);
                    p.missing.insert(src, need);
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
        let missing: Vec<(String, u32)> = p.missing.drain().collect();
        let any = !missing.is_empty();
        for (src, need) in missing {
            want(&mut p, &src, need);
        }
        any
    });
    if any {
        request_wanted_pictures();
    }
}

/// The answer to a `GetBlob`: a board waiting for that picture gets it.
pub(crate) fn blob_loaded(url: &BlobUrl, result: &Result<Arc<Vec<u8>>, String>) {
    let src = url.to_string();
    let Some(need) = PICTURES.with(|p| p.borrow().asked.get(&src).copied()) else {
        return;
    };
    match result {
        Ok(bytes) => decode(src, bytes.clone(), need),
        // Not here (yet): asked again shortly (`pictures::ask_again_later`).
        Err(_) => {
            PICTURES.with(|p| {
                let mut p = p.borrow_mut();
                p.asked.remove(&src);
                p.missing.insert(src, need);
            });
            crate::pictures::ask_again_later();
        }
    }
}

/// Decode a picture's bytes held `need` times smaller, off the UI thread on
/// the desktop, and show it on every board that names it.
pub(super) fn decode(src: String, bytes: Arc<Vec<u8>>, need: u32) {
    PICTURES.with(|p| {
        p.borrow_mut().raw.insert(src.clone(), bytes.clone());
    });
    #[cfg(feature = "native")]
    std::thread::spawn(move || {
        let picture = Picture::decode_reduced(&bytes, need);
        run_on_main_thread(move || installed(src, need, picture.map(Arc::new).map_err(|e| e.to_string())));
    });
    #[cfg(not(feature = "native"))]
    {
        let _ = set_timeout(0, move || installed(src, need, Picture::decode_reduced(&bytes, need).map(Arc::new).map_err(|e| e.to_string())));
    }
}

/// A decode at reduction `need` ended: held, unless a finer one came first
/// (two decodes of one picture can be on their way while a view zooms).
pub(super) fn installed(src: String, need: u32, picture: Result<Arc<Picture>, String>) {
    match picture {
        Ok(picture) => {
            let kept = PICTURES.with(|p| {
                let mut p = p.borrow_mut();
                if p.asked.get(&src) == Some(&need) {
                    p.asked.remove(&src);
                }
                if p.decoded.get(&src).is_some_and(|held| held.reduction() <= picture.reduction()) {
                    return false;
                }
                let now = crate::text_boards::now_ms();
                p.decoded.insert(src.clone(), picture);
                p.used.insert(src.clone(), now);
                p.fine_used.insert(src.clone(), now);
                true
            });
            if !kept {
                return;
            }
            super::picture_keep::trim_pictures_soon();
            crate::text_boards::board_pictures_arrived();
        }
        Err(e) => {
            tracing::warn!("the picture {src} could not be decoded: {e}");
            // Its bytes are no use. It stays asked, so it is not decoded
            // again on every draw (it shows its placeholder).
            PICTURES.with(|p| p.borrow_mut().raw.remove(&src));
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

/// The decoded pictures `snapshot` names, at full detail, for drawing it
/// where every pixel counts (a paint layer's thumbnail, flattening), and
/// whether every one is here; the missing ones are fetched, and
/// `text_boards::board_pictures_arrived` hears when they are.
pub(crate) fn pictures_of(snapshot: &BoardSnapshot) -> (HashMap<String, Arc<Picture>>, bool) {
    let source = picture_source();
    let mut found = HashMap::new();
    let mut all = true;
    // Pictures, and the pictures paint layers' `pixels` operations draw.
    for src in snapshot.picture_srcs() {
        match source.picture(&src) {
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

/// The decoded pictures canvas in text `owner` (its `text_boards` source)
/// draws, with `snapshot` rendered at `scale` pixels per board unit: each
/// picture element's at the detail it is drawn at, paint layers' at full
/// detail, and whether every one is here at the detail it needs (one held
/// coarser meanwhile is answered, and the canvas is drawn again when the
/// finer one comes). What it needs is kept while `owner` is shown
/// ([`forget_text_needs`]).
pub(crate) fn pictures_for_text(owner: &str, snapshot: &BoardSnapshot, scale: f32) -> (HashMap<String, Arc<Picture>>, bool) {
    let needs = pimble_board::picture_needs(snapshot, scale, None).shown;
    let mut found = HashMap::new();
    let mut all = true;
    let painted: HashSet<&str> = snapshot
        .paint
        .iter()
        .filter_map(|op| match &op.raw.body {
            pimble_board::PaintBody::Pixels(p) => Some(p.src.as_str()),
            _ => None,
        })
        .collect();
    for src in snapshot.picture_srcs() {
        // A paint layer's picture is drawn into its tiles at full detail.
        let painted = painted.contains(src.as_str());
        let need = needs.get(&src).copied().unwrap_or(1);
        match look(&src, need, !painted) {
            Some(picture) => {
                all &= picture.reduction() <= need;
                found.insert(src, picture);
            }
            None => all = false,
        }
    }
    PICTURES.with(|p| p.borrow_mut().text_needs.insert(owner.to_string(), needs));
    if !all {
        request_wanted_pictures();
    }
    (found, all)
}

/// The canvases in text not in `shown` no longer keep their pictures.
pub(crate) fn forget_text_needs(shown: &HashSet<String>) {
    let any = PICTURES.with(|p| {
        let mut p = p.borrow_mut();
        let before = p.text_needs.len();
        p.text_needs.retain(|owner, _| shown.contains(owner));
        p.text_needs.len() != before
    });
    if any {
        super::picture_keep::trim_pictures_soon();
    }
}
