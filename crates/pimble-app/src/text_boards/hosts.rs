//! The documents this window holds for boards in text: each host note's, fed
//! every update the panes see, and each shown embed's board node; and letting
//! go of what is no longer shown.

use super::*;

// ── Host documents ──────────────────────────────────────────────────────────

/// A note open in some pane, as this window holds its document: what its
/// pictures' boards are read from.
pub(super) struct Host {
    pub(super) doc: NodeDoc,
    pub(super) panes: HashSet<PaneId>,
}

/// A board node embedded in text.
pub(super) enum EmbedState {
    /// `resolveLink` asked.
    Resolving,
    /// Live at this canonical pair; its document once it is here.
    Live { store_id: StoreId, node_id: NodeId, doc: Option<NodeDoc> },
    /// One of the placeholder sentences.
    Gone(&'static str),
}

pub(super) struct Embed {
    pub(super) state: EmbedState,
    /// The sources showing it (with or without a frame).
    pub(super) srcs: HashSet<String>,
}

thread_local! {
    pub(super) static HOSTS: RefCell<HashMap<(StoreId, NodeId), Host>> = RefCell::new(HashMap::new());
    /// By the pair the embed names (before any `became`).
    pub(super) static EMBEDS: RefCell<HashMap<(StoreId, NodeId), Embed>> = RefCell::new(HashMap::new());
    /// `resolveLink`s asked for embeds: the URL asked, and the embed it is for.
    pub(super) static RESOLVING: RefCell<HashMap<String, (StoreId, NodeId)>> = RefCell::new(HashMap::new());
    /// Sources to render again, and the pending timer.
    pub(super) static DIRTY: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    /// Sources showing a picture as it came in that is on its way, by the
    /// picture ([`blob_arrived`]).
    pub(super) static WAITING_BLOB: RefCell<HashMap<BlobUrl, HashSet<String>>> = RefCell::new(HashMap::new());
    /// Sources drawn without some of their board's pictures
    /// ([`board_pictures_arrived`]).
    pub(super) static WAITING_BOARD: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    /// Sources being drawn now (one render at a time per source), and when
    /// each last began.
    pub(super) static IN_FLIGHT: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    pub(super) static STARTED: RefCell<HashMap<String, f64>> = RefCell::new(HashMap::new());
    /// The wake for a source waiting out its gap: when it is due, and its timer.
    pub(super) static WAKE: RefCell<Option<(f64, TimeoutHandle)>> = const { RefCell::new(None) };
    /// The sweep of embeds no text shows any more.
    pub(super) static SWEEP_TIMER: RefCell<Option<TimeoutHandle>> = const { RefCell::new(None) };
    /// Placeholder pictures, by sentence.
    pub(super) static PLACEHOLDERS: RefCell<HashMap<&'static str, Arc<Vec<u8>>>> = RefCell::new(HashMap::new());
    /// "Convert to Node"s waiting for their node.
    pub(super) static CONVERTS: RefCell<HashMap<u64, Convert>> = RefCell::new(HashMap::new());
    pub(super) static NEXT_REQUEST: Cell<u64> = const { Cell::new(1 << 48) };
    /// The app, for callbacks rinch calls with nothing in hand.
    pub(super) static APP: Cell<Option<AppStore>> = const { Cell::new(None) };
    /// Per pane: the pointer is over the floating controls, the hide timer,
    /// the controls' menu is open, and the last release on a picture.
    pub(super) static OVER: RefCell<[bool; crate::panes::MAX_PANES]> = const { RefCell::new([false; crate::panes::MAX_PANES]) };
    pub(super) static HIDE: RefCell<[Option<TimeoutHandle>; crate::panes::MAX_PANES]> = const { RefCell::new([None, None, None, None]) };
    pub(super) static LAST_UP: RefCell<[(f64, usize); crate::panes::MAX_PANES]> = const { RefCell::new([(0.0, usize::MAX); crate::panes::MAX_PANES]) };
    /// Each pane's text area on screen.
    pub(super) static TEXT_BOUNDS: RefCell<[Option<Signal<rinch::core::ElementBounds>>; crate::panes::MAX_PANES]> = const { RefCell::new([None, None, None, None]) };
}

/// Where pane `pane`'s text is on screen (its scroller's box).
pub(crate) fn set_text_bounds(pane: PaneId, bounds: Signal<rinch::core::ElementBounds>) {
    TEXT_BOUNDS.with(|b| b.borrow_mut()[pane.index()] = Some(bounds));
    watch_text_size(bounds);
}

pub(crate) fn text_bounds(pane: PaneId) -> Option<Signal<rinch::core::ElementBounds>> {
    TEXT_BOUNDS.with(|b| b.borrow()[pane.index()])
}

/// The widest a board in text is drawn: the widest pane's text, less its
/// margins (a board's natural size is one CSS pixel per unit, capped by the
/// pane, contract section 2).
pub(super) fn text_width() -> f32 {
    let widest = PaneId::ALL
        .into_iter()
        .filter_map(text_bounds)
        .map(|b| untracked(|| b.get().width))
        .fold(0.0f32, f32::max);
    if widest > 0.0 {
        (widest - 64.0).max(160.0)
    } else {
        MAX_TEXT_PX
    }
}

pub(super) fn app() -> Option<AppStore> {
    APP.with(Cell::get)
}

/// A pane opened note `node_id`: hold its document (shared by every pane of
/// this window holding it), from `bytes` (the content the editor joined).
pub(crate) fn host_opened(store: AppStore, pane: PaneId, store_id: StoreId, node_id: NodeId, bytes: &[u8]) {
    APP.with(|a| a.set(Some(store)));
    install_image_source();
    HOSTS.with(|hosts| {
        let mut hosts = hosts.borrow_mut();
        for host in hosts.values_mut() {
            host.panes.remove(&pane);
        }
        hosts.retain(|_, host| !host.panes.is_empty());
        let host = hosts.entry((store_id, node_id)).or_insert_with(|| Host {
            doc: NodeDoc::load(bytes).unwrap_or_else(|_| NodeDoc::new()),
            panes: HashSet::new(),
        });
        host.panes.insert(pane);
    });
    schedule_marked(store_id, node_id);
    schedule_sweep(store, 500);
}

/// Pane `pane` let go of its note.
pub(crate) fn host_closed(store: AppStore, pane: PaneId) {
    HOSTS.with(|hosts| {
        let mut hosts = hosts.borrow_mut();
        for host in hosts.values_mut() {
            host.panes.remove(&pane);
        }
        hosts.retain(|_, host| !host.panes.is_empty());
    });
    store.pane(pane).picture.set(None);
    schedule_sweep(store, 500);
}

/// The bytes of a note's document as this window holds it.
pub(crate) fn host_bytes(store_id: StoreId, node_id: NodeId) -> Option<Vec<u8>> {
    HOSTS.with(|hosts| hosts.borrow().get(&(store_id, node_id)).map(|h| h.doc.save()))
}

/// The host that holds board `board`, and the board read whole.
pub(super) fn find_board(board: &str) -> Option<((StoreId, NodeId), pimble_board::RawBoard)> {
    HOSTS.with(|hosts| {
        hosts.borrow().iter().find_map(|(key, host)| Board::in_text(&host.doc, board).read().map(|raw| (*key, raw)))
    })
}

/// A board of `node`'s text as this window holds it.
pub(super) fn board_snapshot(store_id: StoreId, node_id: NodeId, board: &str) -> Option<BoardSnapshot> {
    HOSTS.with(|hosts| {
        let hosts = hosts.borrow();
        let host = hosts.get(&(store_id, node_id))?;
        let b = Board::in_text(&host.doc, board);
        b.exists().then(|| b.snapshot())
    })
}

/// An update of node `node_id` (a peer's, a reconcile's, an edit made in
/// this window): its document here, and whatever shows it, follow.
/// `made_here`: the update was made in this window, perhaps on the host's
/// own document (the markup toggle, a copied board), where applying it again
/// changes nothing: what shows it is drawn again all the same.
pub(super) fn applied(store_id: StoreId, node_id: NodeId, bytes: &[u8], made_here: bool) {
    let hosted = HOSTS.with(|hosts| {
        let mut hosts = hosts.borrow_mut();
        match hosts.get_mut(&(store_id, node_id)) {
            Some(host) => {
                match host.doc.apply_update(bytes) {
                    Ok(effect) => effect.data || made_here,
                    Err(e) => {
                        tracing::warn!("an update of note {node_id} did not apply to its boards: {e}");
                        false
                    }
                }
            }
            None => false,
        }
    });
    if hosted {
        schedule_marked(store_id, node_id);
        if let Some(store) = app() {
            refresh_hovers(store);
        }
    }
    let embeds = EMBEDS.with(|embeds| {
        let mut embeds = embeds.borrow_mut();
        let mut srcs = Vec::new();
        for embed in embeds.values_mut() {
            if let EmbedState::Live { store_id: s, node_id: n, doc } = &mut embed.state {
                if (*s, *n) == (store_id, node_id) {
                    let doc = doc.get_or_insert_with(NodeDoc::new);
                    if let Err(e) = doc.apply_update(bytes) {
                        tracing::warn!("an update of embedded board {node_id} did not apply: {e}");
                    }
                    srcs.extend(embed.srcs.iter().cloned());
                }
            }
        }
        srcs
    });
    if !embeds.is_empty() {
        schedule(embeds, false);
        if let Some(store) = app() {
            refresh_hovers(store);
        }
    }
}

/// A peer's update (`RemoteChanges`).
pub(crate) fn apply_remote(store_id: StoreId, node_id: NodeId, bytes: &[u8]) {
    applied(store_id, node_id, bytes, false);
}

/// The server's answer to a reconcile of the node (an editor's, a board
/// pane's, or an embed's own).
pub(crate) fn apply_reconcile(store_id: StoreId, node_id: NodeId, diff: &[u8]) {
    if !diff.is_empty() {
        applied(store_id, node_id, diff, false);
    }
}

/// An update this window made to a node's boards (a mark in the board view
/// over a pane, a board copied in, the markup toggle).
pub(crate) fn local_update(store_id: StoreId, node_id: NodeId, bytes: &[u8]) {
    applied(store_id, node_id, bytes, true);
}

// ── Embeds ──────────────────────────────────────────────────────────────────

/// Hold the board node `url` names while `src` shows it: resolve it (the
/// server judges the read and follows `became`), then subscribe and fetch.
pub(super) fn hold_embed(url: &BoardUrl, src: &str) {
    let key = (url.store, url.node);
    let fresh = EMBEDS.with(|embeds| {
        let mut embeds = embeds.borrow_mut();
        match embeds.get_mut(&key) {
            Some(embed) => {
                embed.srcs.insert(src.to_string());
                false
            }
            None => {
                embeds.insert(key, Embed { state: EmbedState::Resolving, srcs: HashSet::from([src.to_string()]) });
                true
            }
        }
    });
    if fresh {
        resolve(key, url.link(), 0);
    }
}

pub(super) fn resolve(key: (StoreId, NodeId), url: PimbleUrl, hops: usize) {
    let Some(store) = app() else { return };
    RESOLVING.with(|r| r.borrow_mut().insert(url.to_string(), key));
    store.send(BackendCommand::ResolveLink { url, hops });
}

/// A `resolveLink` answer: `true` when it was an embed's (and taken here).
pub(crate) fn link_resolved(store: AppStore, url: &PimbleUrl, hops: usize, resolution: &LinkResolution) -> bool {
    let Some(key) = RESOLVING.with(|r| r.borrow_mut().remove(&url.to_string())) else { return false };
    let state = match resolution {
        LinkResolution::Live { store_id, node_id } => EmbedState::Live { store_id: *store_id, node_id: *node_id, doc: None },
        LinkResolution::Deleted { .. } => EmbedState::Gone(DELETED),
        LinkResolution::NoAccess => EmbedState::Gone(NO_ACCESS),
        LinkResolution::StoreNotHere { store_id, node_id }
            if *store_id != url.store && hops < MAX_LINK_HOPS && store.get_store_signal(*store_id).is_some() =>
        {
            resolve(key, PimbleUrl::node(*store_id, *node_id), hops + 1);
            return true;
        }
        LinkResolution::StoreNotHere { .. } | LinkResolution::Missing => EmbedState::Gone(NOT_ARRIVED),
    };
    let live = match &state {
        EmbedState::Live { store_id, node_id, .. } => Some((*store_id, *node_id)),
        _ => None,
    };
    // Whether the node is held already (a pane, another embed) before this
    // embed counts as holding it.
    let held = live.is_some_and(|(s, n)| store.is_editing(s, n));
    let srcs = EMBEDS.with(|embeds| {
        let mut embeds = embeds.borrow_mut();
        let embed = embeds.get_mut(&key)?;
        embed.state = state;
        Some(embed.srcs.iter().cloned().collect::<Vec<_>>())
    });
    let Some(srcs) = srcs else {
        return true;
    };
    let _ = held;
    if let Some((store_id, node_id)) = live {
        crate::doc_session::ask(store, store_id, node_id, NodeDoc::new().state_vector());
    }
    schedule(srcs, true);
    true
}

/// Whether an embed in this window holds the node.
pub(crate) fn embed_holds(store_id: StoreId, node_id: NodeId) -> bool {
    EMBEDS.with(|embeds| {
        embeds.borrow().values().any(|e| matches!(&e.state, EmbedState::Live { store_id: s, node_id: n, .. } if (*s, *n) == (store_id, node_id)))
    })
}

/// The connection came back (or `only` was heard again after a gap): every
/// embed (of that store) reconciles.
pub(crate) fn reconnected(store: AppStore, only: Option<StoreId>) {
    let live: Vec<(StoreId, NodeId, Vec<u8>)> = EMBEDS.with(|embeds| {
        embeds
            .borrow()
            .values()
            .filter_map(|e| match &e.state {
                EmbedState::Live { store_id, node_id, doc } => {
                    Some((*store_id, *node_id, doc.as_ref().map(|d| d.state_vector()).unwrap_or_else(|| NodeDoc::new().state_vector())))
                }
                _ => None,
            })
            .collect()
    });
    let mut done = HashSet::new();
    for (store_id, node_id, state_vector) in live {
        if only.is_some_and(|o| o != store_id) || !done.insert((store_id, node_id)) {
            continue;
        }
        crate::doc_session::ask(store, store_id, node_id, state_vector);
    }
}

/// Every source of this loader the open notes show (embeds and canvases),
/// read from their editors, spelled as rinch asks for them.
pub(super) fn shown_sources(store: AppStore) -> HashSet<String> {
    let mut out = HashSet::new();
    for pane in PaneId::ALL {
        if untracked(|| store.pane(pane).active_edit.get()).is_none() {
            continue;
        }
        for (_, attrs) in images(&crate::editor::editor(pane).doc()) {
            if let Some(src) = loader_src(&attrs) {
                out.insert(src);
            }
        }
    }
    out
}

/// The source rinch asks this loader for, for an image with `attrs` (the
/// rule [`install_image_source`] gives rinch), when it is one of ours.
pub(super) fn loader_src(attrs: &Attrs) -> Option<String> {
    let src = attrs.get_str("src")?;
    let src = match attrs.get_str(BOARD_ATTR).filter(|b| !b.is_empty()) {
        Some(board) if is_canvas_src(src) => marked_src(src, board),
        _ => src.to_string(),
    };
    parse_source(&src).is_some().then_some(src)
}

pub(super) fn schedule_sweep(store: AppStore, ms: u32) {
    if let Some(old) = SWEEP_TIMER.with(|t| t.borrow_mut().take()) {
        clear_timeout(old);
    }
    // Tests sweep when they mean to: a sweep reads the editors, and this is
    // called from inside an editor's edit.
    #[cfg(test)]
    {
        let _ = (store, ms);
    }
    #[cfg(not(test))]
    {
        let handle = set_timeout(ms, move || {
            SWEEP_TIMER.with(|t| t.borrow_mut().take());
            sweep(store);
        });
        SWEEP_TIMER.with(|t| *t.borrow_mut() = Some(handle));
    }
}

/// A note's text changed: an embed may have come or gone.
pub(crate) fn text_changed(store: AppStore) {
    schedule_sweep(store, 1500);
}

/// Let go of every embed no open text shows (its subscription with it, when
/// nothing else holds the node), and hold every one that came back (an undo
/// brings an embed back that rinch remembers and never asks for again).
pub(super) fn sweep(store: AppStore) {
    let shown = shown_sources(store);
    EMBEDS.with(|embeds| embeds.borrow_mut().retain(|_, e| e.srcs.iter().any(|s| shown.contains(s))));
    if forget_unshown(&shown) {
        // A note was closed or left, or pictures were taken out of one:
        // rinch drops their decoded pixels now, where its own rules would
        // keep up to a budget of them for as long as nothing else loads
        // (docs/IMAGES_CONTRACT.md, "At the size shown").
        rinch::image::release_unused_images();
    }
    for src in shown {
        let held = match parse_source(&src) {
            Some(Source::Embed(url)) => EMBEDS.with(|e| e.borrow().get(&(url.store, url.node)).is_some_and(|e| e.srcs.contains(&src))),
            // A canvas let go of while no text showed it, and back (an
            // undo): rinch may show what it remembers and never ask, so it
            // is drawn again and kept current from here.
            Some(Source::Marked { .. } | Source::Bare(_)) => rendered(|r| r.asked.contains(&src) || r.images.contains_key(&src)),
            None => true,
        };
        if !held {
            wanted(&src);
        }
    }
}

/// Let go of every rendering, wait and pending draw of a source no open
/// text shows: what this loader keeps is bounded by what is on screen, not
/// by every note opened since the app started. rinch asking again (a note
/// opened again) draws it again. Answers whether a source this loader
/// answered or was asked for was let go of.
pub(super) fn forget_unshown(shown: &HashSet<String>) -> bool {
    let let_go = rendered(|r| {
        let before = r.images.len() + r.asked.len() + r.plain.len();
        r.images.retain(|src, _| shown.contains(src));
        r.asked.retain(|src| shown.contains(src));
        r.plain.retain(|src| shown.contains(src));
        r.images.len() + r.asked.len() + r.plain.len() != before
    });
    WAITING_BLOB.with(|w| {
        let mut w = w.borrow_mut();
        for srcs in w.values_mut() {
            srcs.retain(|src| shown.contains(src));
        }
        w.retain(|_, srcs| !srcs.is_empty());
    });
    WAITING_BOARD.with(|w| w.borrow_mut().retain(|src| shown.contains(src)));
    forget_unshown_sizes(shown);
    // The board pictures they drew are kept no longer for them.
    crate::boards::forget_text_needs(shown);
    DIRTY.with(|d| d.borrow_mut().retain(|src| shown.contains(src)));
    STARTED.with(|s| s.borrow_mut().retain(|src, _| shown.contains(src)));
    let_go
}
