//! What a pane shows of its board: presence, others' pointers, the camera,
//! presenting a frame to the surface, and the view's own settings (fit,
//! zoom, grid, dark mode, color by author).

use super::*;

/// Where pane `pane` is on its board, as its presence frame says it: `None`
/// when it shows no board.
pub(crate) fn presence_mine(store: AppStore, pane: PaneId) -> Option<pimble_rpc::BoardPresence> {
    if !untracked(|| store.pane(pane).show_board.get()) {
        return None;
    }
    with_session(pane, |s| {
        let pointer = s.over.then_some(s.pointer);
        let markup = s.markup.as_ref().map(|m| m.board_id.as_str());
        crate::presence::board::whereabouts(&s.view.view(), s.view.size(), pointer, &s.selected, markup)
    })
}

/// Draw everyone else's pointers and selections over pane `pane`'s board
/// with its camera as it is now.
pub(crate) fn draw_others(store: AppStore, pane: PaneId) {
    use crate::presence::board::{on_screen, rect_on_screen, sessions_on, OutlineView, Others, PointerView};
    let scale = scale_of(pane);
    let ui = store.pane(pane).board_ui;
    let shown = untracked(|| store.pane(pane).show_board.get());
    let held = with_session(pane, |s| (s.store_id, s.node_id, s.markup.as_ref().map(|m| m.board_id.clone()))).filter(|_| shown);
    let Some((store_id, node_id, markup)) = held else {
        ui.others.set_if_changed(Others::default());
        return;
    };
    let sessions = sessions_on(store, store_id, node_id, markup.as_deref());
    let others = with_session(pane, |s| {
        let (view, size) = (s.view.view(), s.view.size());
        let snapshot = s.snapshot();
        let mut others = Others::default();
        for (session, board, who, title) in sessions {
            for id in &board.selection {
                let Some(e) = snapshot.get(id) else { continue };
                let (x, y, w, h) = rect_on_screen(&view, scale, &e.hard_bounds());
                others.outlines.push(OutlineView { x, y, w, h, color: who.color.clone() });
            }
            if let Some((x, y)) = board.pointer.and_then(|p| on_screen(&view, size, scale, p)) {
                others.pointers.push(PointerView {
                    session,
                    key: who.key.clone(),
                    style: format!("left: {x:.1}px; top: {y:.1}px; color: {};", who.color),
                    tag_style: format!("background: {};", who.color),
                    name: who.name,
                    title,
                });
            }
        }
        others
    })
    .unwrap_or_default();
    ui.others.set_if_changed(others);
}

/// Remember where pane `pane`'s board node is looked at, on this device
/// (`views.rs`), once it shows at a camera of its own. A picture's markup
/// is not a node of its own and is not remembered.
pub(super) fn remember_camera(pane: PaneId, scale: f32) {
    let Some((store_id, node_id, camera)) = with_session(pane, |s| {
        (s.fitted && s.markup.is_none() && s.view.size().0 > 0).then(|| {
            let center = s.view.center();
            (s.store_id, s.node_id, crate::views::Camera::new(center.x, center.y, s.view.zoom() / scale))
        })
    })
    .flatten() else {
        return;
    };
    crate::views::set_camera(store_id, node_id, camera);
}

/// Remember the camera of every pane's board (the window is closing).
#[cfg(feature = "native")]
pub(crate) fn remember_all() {
    for pane in PaneId::ALL {
        remember_camera(pane, scale_of(pane));
    }
}

/// Hand pane `pane`'s surface its next frame, if anything changed: the
/// view at the surface's own physical size, fitted to the board the first
/// time there is one to fit.
pub(super) fn present(pane: PaneId) {
    let Some(surface) = surface_of(pane) else { return };
    let (width, height) = surface.layout_size();
    if width == 0 || height == 0 {
        return;
    }
    let scale = scale_of(pane);
    let writer = surface.writer();
    with_session(pane, |s| {
        s.view.resize(width, height);
        // A new scale: the same board zoom (as a percentage of CSS pixels)
        // at it, about the middle of the view.
        if s.fitted && s.presented_scale > 0.0 && (scale - s.presented_scale).abs() > 1e-4 {
            let center = s.view.center();
            let zoom = s.view.zoom() * scale / s.presented_scale;
            s.view.set_camera(center, zoom);
        }
        s.presented_scale = scale;
        if let Some(camera) = s.restore.take().filter(|_| !s.fitted) {
            // Where this device left it.
            s.view.set_camera(Point::new(camera.x, camera.y), camera.zoom * scale);
            s.fitted = true;
            s.view.settle(&picture_source());
        }
        if !s.fitted && s.view.snapshot().exists {
            match s.view.snapshot().visible_extent() {
                Some(extent) => {
                    s.view.fit(&extent, 24.0 * scale);
                    // Never larger than one board unit to a CSS pixel: a
                    // small picture opens at its own size.
                    if s.view.zoom() > scale {
                        s.view.set_camera(extent.center(), scale);
                    }
                }
                None => s.view.set_camera(Point::new(0.0, 0.0), scale),
            }
            s.fitted = true;
            // The first frame is at the fitted zoom, not a resample.
            s.view.settle(&picture_source());
        }
        // The grid in the canvas's units (docs/MEASURE_CONTRACT.md section
        // 6): its step follows the zoom.
        if s.view.grid().is_some() {
            let spacing = grid_spacing(s);
            s.view.set_grid(Some(spacing));
        }
        if let Some(frame) = s.view.frame(&picture_source()) {
            writer.submit_frame(frame, width, height);
        }
    });
    request_wanted_pictures();
}

/// The grid's spacing on pane `s`'s canvas, board units: in the canvas's
/// units with a scale (nice real steps 16 to 60 CSS pixels apart at this
/// zoom), [`GRID`] without one. What snapping lands on too.
pub(super) fn grid_spacing(s: &Session) -> f32 {
    match s.snapshot().measuring() {
        Some(scale) => {
            let css_zoom = s.view.zoom() / if s.presented_scale > 0.0 { s.presented_scale } else { 1.0 };
            pimble_board::measure::grid_step(scale, css_zoom)
        }
        None => GRID,
    }
}

/// The camera moved: the floating boxes follow, a frame is due.
pub(super) fn camera_moved(store: AppStore, pane: PaneId) {
    after_change(store, pane);
}

// ── The view's own settings ─────────────────────────────────────────────────

/// Fit pane `pane`'s board to what it shows.
pub(crate) fn fit(store: AppStore, pane: PaneId) {
    with_session(pane, |s| {
        s.fitted = false;
        s.restore = None;
    });
    after_change(store, pane);
}

/// Show pane `pane`'s board at one board unit to a CSS pixel.
pub(crate) fn actual_size(store: AppStore, pane: PaneId) {
    let scale = scale_of(pane);
    with_session(pane, |s| {
        let center = s.view.center();
        s.view.set_camera(center, scale);
        s.view.settle(&picture_source());
    });
    after_change(store, pane);
}

/// Show board rectangle `rect` in pane `pane` (a frame from the navigator).
pub(crate) fn show_rect(store: AppStore, pane: PaneId, rect: Rect) {
    let scale = scale_of(pane);
    with_session(pane, |s| {
        s.view.fit(&rect, 32.0 * scale);
        s.view.settle(&picture_source());
    });
    after_change(store, pane);
}

/// Show what board rectangle `viewport` covers in pane `pane`, as nearly as
/// its own shape allows (following someone, docs/PRESENCE_CONTRACT.md
/// section 7). Answers false when the pane has no board session yet.
pub(crate) fn take_viewport(store: AppStore, pane: PaneId, viewport: &pimble_rpc::BoardRect) -> bool {
    if viewport.w <= 0.0 || viewport.h <= 0.0 {
        return true;
    }
    let rect = Rect::new(viewport.x, viewport.y, viewport.w, viewport.h);
    let taken = with_session(pane, |s| {
        if s.view.size().0 == 0 {
            return false;
        }
        s.fitted = true;
        s.view.fit(&rect, 0.0);
        s.view.settle(&picture_source());
        true
    });
    if taken != Some(true) {
        return false;
    }
    after_change(store, pane);
    true
}

/// The floating markup control (contract section 5): show or hide every
/// mark on the board, for everyone.
pub(crate) fn toggle_markup(store: AppStore, pane: PaneId) {
    let Some(visible) = with_session(pane, |s| s.view.snapshot().markup_visible) else { return };
    new_undo_step(pane);
    local_edit(store, pane, |t| t.set_markup_visible(!visible));
}

/// The theme changed: every board's background follows.
pub(crate) fn set_dark_mode(dark: bool) {
    for pane in PaneId::ALL {
        if with_session(pane, |s| {
            s.view.set_background(background(dark));
            if s.options.dark != dark {
                s.options.dark = dark;
                let options = s.options.clone();
                s.view.set_options(options, &s.board);
            }
        })
        .is_some()
        {
            present(pane);
        }
    }
}

/// The grid shown or hidden (per viewer): every board follows.
pub(crate) fn set_grid(store: AppStore, shown: bool) {
    for pane in PaneId::ALL {
        if with_session(pane, |s| {
            let spacing = grid_spacing(s);
            s.view.set_grid(shown.then_some(spacing))
        })
        .is_some()
        {
            after_change(store, pane);
        }
    }
}

/// "Color by author" in pane `pane` (contract section 6): a way of looking
/// that hides nothing, this pane only.
pub(crate) fn set_color_by_author(store: AppStore, pane: PaneId, on: bool) {
    store.pane(pane).board_ui.by_author.set(on);
    let changed = with_session(pane, |s| {
        if s.options.color_by_author == on {
            return false;
        }
        s.options.color_by_author = on;
        let options = s.options.clone();
        s.view.set_options(options, &s.board);
        true
    });
    if changed == Some(true) {
        after_change(store, pane);
    }
}

/// Node cards' live titles and colors (contract section 4): the view is
/// re-read only when they changed.
pub(super) fn set_card_labels(store: AppStore, pane: PaneId, labels: HashMap<String, CardLabel>) {
    let changed = with_session(pane, |s| {
        if *s.options.card_labels == labels {
            return false;
        }
        s.options.card_labels = Arc::new(labels);
        let options = s.options.clone();
        s.view.set_options(options, &s.board);
        true
    });
    if changed == Some(true) {
        present(pane);
        let _ = store;
    }
}

/// Pane `pane`'s surface, made once and wired to its board.
pub(crate) fn surface(store: AppStore, pane: PaneId) -> RenderSurfaceHandle {
    if let Some(surface) = surface_of(pane) {
        return surface;
    }
    APP.with(|app| app.set(Some(store)));
    let surface = create_render_surface();
    surface.set_render_callback(move |_writer, _width, _height| present(pane));
    // Pointer events: which device (pen, its eraser, a finger) and how hard,
    // two-finger and Ctrl+wheel zoom as `Pinch`.
    surface.set_pointer_events(true);
    surface.set_event_handler(move |event| tools::on_event(store, pane, event));
    surface.set_key_handler(move |key| tools::claims_key(pane, key));
    SURFACES.with(|s| s.borrow_mut()[pane.index()] = Some(surface.clone()));
    surface
}
