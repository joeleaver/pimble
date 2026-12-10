//! Which decoded board pictures are kept (docs/IMAGE_MARKUP_CONTRACT.md,
//! "Pictures held at the size drawn"): what is on screen decides, not a
//! fixed budget.
//!
//! - A picture a shown view draws (a board in a pane, a canvas in text) is
//!   kept at the detail it is drawn at there; held finer than that (the view
//!   zoomed in, then out) it is held coarser again once no draw has needed
//!   the finer detail for [`PICTURE_IDLE_MS`].
//! - A picture a shown board names that no view draws on screen now (one
//!   scrolled off, one hidden) is a spare: held no finer than the off-screen
//!   size (`pimble_board::OFF_SCREEN_SIDE`), and spares are kept up to
//!   [`SPARE_BUDGET`], least recently drawn going first.
//! - A picture nothing shown names goes once it has not been drawn for
//!   [`PICTURE_IDLE_MS`]: closing a note lets go of its pictures.
//!
//! Before 2026-12-09 every picture was held at full detail until 512 MB of
//! them were, and closing a note let go of nothing.

use super::picture_cache::PICTURES;
use super::*;

/// How long a picture stays as it is after a draw needed it.
pub(super) const PICTURE_IDLE_MS: f64 = 4000.0;

/// The pictures kept that a shown board names and no view needs now.
pub(super) const SPARE_BUDGET: usize = 128 << 20;

/// What the views shown need.
#[derive(Debug, Default)]
pub(super) struct Shown {
    /// The pictures views draw, each at the coarsest reduction that keeps
    /// it sharp everywhere it is drawn.
    pub(super) needs: HashMap<String, u32>,
    /// The spares' detail: the reduction a picture only drawn off screen is
    /// held at, at most.
    pub(super) spares: HashMap<String, u32>,
    /// Every picture a shown board names.
    pub(super) named: HashSet<String>,
}

/// A picture held, as [`plan_keep`] sees it.
#[derive(Debug, Clone)]
pub(super) struct Held {
    pub(super) src: String,
    pub(super) reduction: u32,
    pub(super) bytes: usize,
    pub(super) used: f64,
    pub(super) fine_used: f64,
}

/// What becomes of a picture held.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Keep {
    /// Let go of (its bytes with it).
    Drop(String),
    /// Held at this coarser reduction from now on.
    Reduce(String, u32),
}

/// What becomes of the pictures `held` at `now`, given what is `shown`.
pub(super) fn plan_keep(held: &[Held], shown: &Shown, now: f64) -> Vec<Keep> {
    let mut out = Vec::new();
    let mut spares: Vec<Held> = Vec::new();
    for h in held {
        let idle = now - h.used >= PICTURE_IDLE_MS;
        match shown.needs.get(&h.src) {
            Some(&need) => {
                if h.reduction < need && now - h.fine_used >= PICTURE_IDLE_MS {
                    out.push(Keep::Reduce(h.src.clone(), need));
                }
            }
            None if shown.named.contains(&h.src) => {
                // Held finer than off screen needs: coarser once idle.
                match shown.spares.get(&h.src) {
                    Some(&at) if h.reduction < at && now - h.fine_used >= PICTURE_IDLE_MS => {
                        out.push(Keep::Reduce(h.src.clone(), at));
                        let ratio = (at / h.reduction) as usize;
                        spares.push(Held { bytes: h.bytes / (ratio * ratio).max(1), ..h.clone() });
                    }
                    _ => spares.push(h.clone()),
                }
            }
            None if idle => out.push(Keep::Drop(h.src.clone())),
            None => {}
        }
    }
    // Spares: the most recently drawn first, while they fit.
    spares.sort_by(|a, b| b.used.total_cmp(&a.used));
    let mut total = 0usize;
    for h in spares {
        if total + h.bytes > SPARE_BUDGET && now - h.used >= PICTURE_IDLE_MS {
            out.retain(|k| !matches!(k, Keep::Reduce(src, _) if *src == h.src));
            out.push(Keep::Drop(h.src));
        } else {
            total += h.bytes;
        }
    }
    out
}

/// What the views shown now need: every board in a pane (what it shows on
/// screen at its zoom, the rest at the off-screen size) and every canvas in
/// text shown.
fn shown_now() -> Shown {
    let mut shown = Shown::default();
    let merge = |needs: HashMap<String, u32>, into: &mut HashMap<String, u32>| {
        for (src, need) in needs {
            into.entry(src).and_modify(|n| *n = (*n).min(need)).or_insert(need);
        }
    };
    for pane in PaneId::ALL {
        let board = with_session(pane, |s| {
            let view = s.view.view();
            let (w, h) = s.view.size();
            let on_screen = view.board_rect(w, h);
            let snapshot = s.view.snapshot();
            (pimble_board::picture_needs(snapshot, view.scale, Some(&on_screen)), snapshot.picture_srcs())
        });
        if let Some((needs, named)) = board {
            merge(needs.shown, &mut shown.needs);
            merge(needs.off_screen, &mut shown.spares);
            shown.named.extend(named);
        }
    }
    let text: Vec<HashMap<String, u32>> = PICTURES.with(|p| p.borrow().text_needs.values().cloned().collect());
    for needs in text {
        shown.named.extend(needs.keys().cloned());
        merge(needs, &mut shown.needs);
    }
    shown
}

/// Look at what is kept (see the module's comment), and again a moment
/// later while anything is held.
pub(super) fn trim_pictures() {
    let now = crate::text_boards::now_ms();
    let shown = shown_now();
    let plan = PICTURES.with(|p| {
        let mut p = p.borrow_mut();
        p.trim_armed = false;
        let held: Vec<Held> = p
            .decoded
            .iter()
            .map(|(src, picture)| Held {
                src: src.clone(),
                reduction: picture.reduction(),
                bytes: picture.bytes_held(),
                used: p.used.get(src).copied().unwrap_or(0.0),
                fine_used: p.fine_used.get(src).copied().unwrap_or(0.0),
            })
            .collect();
        plan_keep(&held, &shown, now)
    });
    for keep in plan {
        match keep {
            Keep::Drop(src) => PICTURES.with(|p| {
                let mut p = p.borrow_mut();
                p.decoded.remove(&src);
                p.raw.remove(&src);
                p.used.remove(&src);
                p.fine_used.remove(&src);
            }),
            Keep::Reduce(src, need) => reduce(src, need),
        }
    }
    let (count, bytes) = PICTURES.with(|p| {
        let p = p.borrow();
        (p.decoded.len(), p.decoded.values().map(|pic| pic.bytes_held()).sum::<usize>())
    });
    tracing::debug!("board pictures: {count} decoded, {} MB held", bytes >> 20);
    if count > 0 {
        trim_pictures_soon();
    }
}

/// Hold `src` at reduction `need` from the pixels held, off the UI thread on
/// the desktop; unless it changed meanwhile (a finer decode came).
fn reduce(src: String, need: u32) {
    let Some(picture) = PICTURES.with(|p| p.borrow().decoded.get(&src).cloned()) else { return };
    let work = move || picture.reduced(need).map(|smaller| (picture, Arc::new(smaller)));
    let install = move |done: Option<(Arc<Picture>, Arc<Picture>)>| {
        let Some((was, smaller)) = done else { return };
        PICTURES.with(|p| {
            let mut p = p.borrow_mut();
            if p.decoded.get(&src).is_some_and(|held| Arc::ptr_eq(held, &was)) {
                p.decoded.insert(src, smaller);
            }
        });
    };
    #[cfg(all(feature = "native", not(test)))]
    std::thread::spawn(move || {
        let done = work();
        run_on_main_thread(move || install(done));
    });
    #[cfg(any(not(feature = "native"), test))]
    install(work());
}

/// [`trim_pictures`] in a moment, once.
pub(super) fn trim_pictures_soon() {
    let arm = PICTURES.with(|p| !std::mem::replace(&mut p.borrow_mut().trim_armed, true));
    if arm {
        #[cfg(not(test))]
        let _ = set_timeout(PICTURE_IDLE_MS as u32 + 500, trim_pictures);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(src: &str, reduction: u32, mb: usize, used: f64, fine_used: f64) -> Held {
        Held { src: src.into(), reduction, bytes: mb << 20, used, fine_used }
    }

    fn shown(needs: &[(&str, u32)], named: &[&str]) -> Shown {
        Shown {
            needs: needs.iter().map(|(s, n)| (s.to_string(), *n)).collect(),
            spares: HashMap::new(),
            named: named.iter().map(|s| s.to_string()).chain(needs.iter().map(|(s, _)| s.to_string())).collect(),
        }
    }

    #[test]
    fn a_picture_nothing_shows_goes_once_idle_and_not_before() {
        let held = [held("a", 1, 40, 10_000.0, 10_000.0)];
        assert!(plan_keep(&held, &Shown::default(), 12_000.0).is_empty());
        assert_eq!(plan_keep(&held, &Shown::default(), 14_000.0), vec![Keep::Drop("a".into())]);
    }

    #[test]
    fn a_picture_shown_is_kept_however_long_ago_it_was_drawn() {
        let held = [held("a", 4, 4, 0.0, 0.0)];
        assert!(plan_keep(&held, &shown(&[("a", 4)], &[]), 1e9).is_empty());
    }

    #[test]
    fn a_picture_held_finer_than_shown_is_held_coarser_once_the_fine_detail_is_idle() {
        // Zoomed in (full detail drawn at 10 s), then out: shown at 1/8 now.
        let pics = [held("a", 1, 48, 20_000.0, 10_000.0)];
        let s = shown(&[("a", 8)], &[]);
        assert!(plan_keep(&pics, &s, 13_000.0).is_empty());
        assert_eq!(plan_keep(&pics, &s, 14_500.0), vec![Keep::Reduce("a".into(), 8)]);
        // Still drawn at full detail: kept as it is.
        assert!(plan_keep(&pics, &shown(&[("a", 1)], &[]), 1e9).is_empty());
    }

    #[test]
    fn spares_a_shown_board_names_are_kept_within_their_budget_most_recent_first() {
        let pics = [held("old", 1, 100, 1_000.0, 0.0), held("new", 1, 100, 5_000.0, 0.0), held("recent", 1, 100, 99_000.0, 0.0)];
        let s = shown(&[], &["old", "new", "recent"]);
        // `recent` (drawn a moment ago) is never let go of; `new` fits with
        // it in the budget only if the two are under 128 MB: they are not.
        let plan = plan_keep(&pics, &s, 100_000.0);
        assert_eq!(plan, vec![Keep::Drop("new".into()), Keep::Drop("old".into())]);
        let small = [held("a", 1, 50, 1_000.0, 0.0), held("b", 1, 50, 2_000.0, 0.0)];
        assert!(plan_keep(&small, &shown(&[], &["a", "b"]), 100_000.0).is_empty());
    }

    /// A picture scrolled off screen is held at the off-screen size once its
    /// fine detail is idle, and counted at that size against the spares'
    /// budget; past the budget, the least recently drawn go.
    #[test]
    fn spares_are_held_at_the_off_screen_size_within_a_budget() {
        let mut s = shown(&[], &["a", "b"]);
        s.spares.insert("a".into(), 4);
        s.spares.insert("b".into(), 4);
        // Both drawn at full detail 10 s ago, 48 MB each: 3 MB at a quarter.
        let pics = [held("a", 1, 48, 10_000.0, 10_000.0), held("b", 1, 48, 10_000.0, 10_000.0)];
        let mut plan = plan_keep(&pics, &s, 20_000.0);
        plan.sort_by(|x, y| format!("{x:?}").cmp(&format!("{y:?}")));
        assert_eq!(plan, vec![Keep::Reduce("a".into(), 4), Keep::Reduce("b".into(), 4)]);

        // Already at that size: kept, however long ago they were drawn.
        let pics = [held("a", 4, 3, 0.0, 0.0), held("b", 4, 3, 0.0, 0.0)];
        assert!(plan_keep(&pics, &s, 1e9).is_empty());

        // Over budget: the one drawn longest ago goes, and is not reduced first.
        let big = SPARE_BUDGET >> 20;
        let pics = [held("a", 1, big, 5_000.0, 5_000.0), held("b", 1, big * 8, 1_000.0, 1_000.0)];
        let mut s = shown(&[], &["a", "b"]);
        s.spares.insert("b".into(), 1);
        assert_eq!(plan_keep(&pics, &s, 60_000.0), vec![Keep::Drop("b".into())]);

        // What goes is not counted: a smaller one drawn longer ago still fits.
        let pics = [held("a", 1, big / 2, 5_000.0, 5_000.0), held("b", 1, big, 3_000.0, 3_000.0), held("c", 1, 8, 1_000.0, 1_000.0)];
        let s = shown(&[], &["a", "b", "c"]);
        assert_eq!(plan_keep(&pics, &s, 60_000.0), vec![Keep::Drop("b".into())]);
    }

    /// The pass itself: a canvas in text that draws a picture at a quarter
    /// keeps it, held at a quarter once its full detail is idle; once no
    /// text shows it, it goes when idle.
    #[test]
    fn the_pass_holds_what_text_shows_at_its_size_and_lets_go_of_the_rest() {
        let picture = Arc::new(Picture::from_rgba(64, 32, vec![200; 64 * 32 * 4]).unwrap());
        super::super::seed_picture("pimble-blob:a", picture, Vec::new());
        let long_ago = crate::text_boards::now_ms() - 10.0 * PICTURE_IDLE_MS;
        PICTURES.with(|p| {
            let mut p = p.borrow_mut();
            p.text_needs.insert("owner".into(), HashMap::from([("pimble-blob:a".to_string(), 4)]));
            p.fine_used.insert("pimble-blob:a".into(), long_ago);
        });
        trim_pictures();
        let held = PICTURES.with(|p| p.borrow().decoded.get("pimble-blob:a").map(|pic| (pic.reduction(), pic.width())));
        assert_eq!(held, Some((4, 64)), "held at a quarter, at its own size");

        super::super::forget_text_needs(&HashSet::new());
        trim_pictures();
        assert!(PICTURES.with(|p| p.borrow().decoded.contains_key("pimble-blob:a")), "drawn just now: not yet");
        PICTURES.with(|p| p.borrow_mut().used.insert("pimble-blob:a".into(), long_ago));
        trim_pictures();
        assert!(PICTURES.with(|p| p.borrow().decoded.is_empty() && p.borrow().raw.is_empty()), "let go of, bytes and all");
    }
}
