//! The controls' view: the markup toggle, the menu and the resize grips over
//! the picture under the pointer.

use super::*;

// ── The controls' view ──────────────────────────────────────────────────────

/// One of a picture's eight resize grips: its corners and the middles of its
/// sides. Every one keeps the picture's proportions (a picture keeps only a
/// width), so a side's grip sizes it as a corner's does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Grip {
    NW,
    N,
    NE,
    E,
    SE,
    S,
    SW,
    W,
}

impl Grip {
    pub(super) fn north(self) -> bool {
        matches!(self, Grip::NW | Grip::N | Grip::NE)
    }

    pub(super) fn west(self) -> bool {
        matches!(self, Grip::NW | Grip::W | Grip::SW)
    }

    pub(super) fn class(self) -> &'static str {
        match self {
            Grip::NW => "pimble-picture-overlay__resize pimble-picture-overlay__resize--nw",
            Grip::N => "pimble-picture-overlay__resize pimble-picture-overlay__resize--n",
            Grip::NE => "pimble-picture-overlay__resize pimble-picture-overlay__resize--ne",
            Grip::E => "pimble-picture-overlay__resize pimble-picture-overlay__resize--e",
            Grip::SE => "pimble-picture-overlay__resize pimble-picture-overlay__resize--se",
            Grip::S => "pimble-picture-overlay__resize pimble-picture-overlay__resize--s",
            Grip::SW => "pimble-picture-overlay__resize pimble-picture-overlay__resize--sw",
            Grip::W => "pimble-picture-overlay__resize pimble-picture-overlay__resize--w",
        }
    }

    /// The width a drag from `(fx, fy)` to `(px, py)` gives a picture `w` by
    /// `h`: a side's grip by its own axis, a corner's by whichever axis the
    /// pointer moved further along (the height's move scaled to a width).
    pub(super) fn width(self, (w, h): (f32, f32), (fx, fy): (f32, f32), (px, py): (f32, f32)) -> f32 {
        let dx = if self.west() { fx - px } else { px - fx };
        let dy = if self.north() { fy - py } else { py - fy };
        let dy_as_w = if h > 0.0 { dy * w / h } else { 0.0 };
        let dw = match self {
            Grip::E | Grip::W => dx,
            Grip::N | Grip::S => dy_as_w,
            _ if dx.abs() >= dy_as_w.abs() => dx,
            _ => dy_as_w,
        };
        w + dw
    }
}

/// One resize grip of pane `pane`'s picture controls.
pub(super) fn resize_grip(
    __scope: &mut RenderScope,
    store: AppStore,
    pane: PaneId,
    resizing: Signal<Option<(f32, Grip)>>,
    read_only: impl Fn() -> bool + Copy + 'static,
    grip: Grip,
) -> NodeHandle {
    let state = store.pane(pane);
    rsx! {
        div {
            class: grip.class(),
            title: "Drag to resize",
            style: {move || if read_only() { "display: none;" } else { "" }},
            onmouseenter: move || {
                OVER.with(|o| o.borrow_mut()[pane.index()] = true);
                cancel_hide(pane);
            },
            onmouseleave: move || {
                if untracked(|| resizing.get()).is_none() {
                    OVER.with(|o| o.borrow_mut()[pane.index()] = false);
                    hide_later(store, pane);
                }
            },
            onmousedown: move || {
                let Some(hover) = untracked(|| state.picture.get()) else { return };
                if untracked(read_only) || hover.rect.2 <= 0.0 {
                    return;
                }
                let click = rinch::core::get_click_context();
                let from = (click.mouse_x, click.mouse_y);
                let size = (hover.rect.2, hover.rect.3);
                let width = size.0;
                let widest = text_bounds(pane)
                    .map(|b| untracked(|| b.get().width))
                    .filter(|w| *w > 0.0)
                    .map_or(MAX_TEXT_PX, |w| (w - 64.0).max(MIN_PICTURE_PX))
                    .max(width);
                // The controls stay up through the drag, which leaves the
                // picture as soon as it narrows it.
                OVER.with(|o| o.borrow_mut()[pane.index()] = true);
                cancel_hide(pane);
                resizing.set(Some((width, grip)));
                let done = move || {
                    resizing.set(None);
                    OVER.with(|o| o.borrow_mut()[pane.index()] = false);
                    hide_later(store, pane);
                };
                let hover_end = hover.clone();
                rinch::core::Drag::absolute()
                    .on_move(move |px, py| resizing.set(Some((grip.width(size, from, (px, py)).clamp(MIN_PICTURE_PX, widest), grip))))
                    .on_end(move |_, _| {
                        if let Some((to, _)) = untracked(|| resizing.get()).filter(|(to, _)| (to - width).abs() >= 1.0) {
                            write_width(pane, &hover_end.src, hover_end.board.as_deref(), hover_end.pos, to.round() as i64);
                        }
                        done();
                    })
                    .on_cancel(move |_, _| done())
                    .start();
            },
        }
    }
}

/// The picture under the pointer as the toolbar's exports name a selected one.
pub(super) fn picked_of(pane: PaneId, hover: &PictureHover) -> crate::toolbar::Picked {
    crate::toolbar::Picked { pane, pos: hover.pos, src: hover.src.clone(), board: hover.board.clone(), embed: hover.embed.clone() }
}

/// The picture menu's Copy Picture: the picture is selected and copied as
/// Ctrl+C copies a selected one (the picture itself on the clipboard).
pub(super) fn copy_hovered(store: AppStore, pane: PaneId, hover: &PictureHover) {
    let handle = crate::editor::editor(pane);
    let html = rinch_editor_core::Selection::node_at(&handle.doc(), rinch_editor_core::Pos(hover.pos)).and_then(|selection| {
        handle.set_selection(selection);
        handle.selection_clipboard().map(|(html, _)| html)
    });
    crate::boards::copy_picked_from_text(store, &picked_of(pane, hover), html);
}

/// The picture menu's Save Picture As...: a PNG of what it shows.
pub(super) fn save_hovered(store: AppStore, pane: PaneId, hover: &PictureHover) {
    crate::boards::save_picked_png(store, &picked_of(pane, hover));
}

/// Pane `pane`'s floating controls over the picture under the pointer:
/// rendered once per pane slot, positioned over the picture.
pub(crate) fn render_controls(__scope: &mut RenderScope, store: AppStore, pane: PaneId) -> NodeHandle {
    APP.with(|a| a.set(Some(store)));
    let state = store.pane(pane);
    let menu_open = Signal::new(false);
    // The width a grip's drag would give the picture, and the grip, while
    // one is under way.
    let resizing: Signal<Option<(f32, Grip)>> = Signal::new(None);
    let read_only = move || {
        state
            .active_edit
            .get()
            .is_some_and(|held| !store.node_access_tracked(held.store_id, held.node_id).allows_write())
    };
    let is_picture = move || state.picture.get().is_some_and(|h| h.is_picture());
    let is_embed = move || state.picture.get().is_some_and(|h| h.embed.is_some());
    let with_hover = move |f: fn(AppStore, PaneId, &PictureHover)| {
        move || {
            menu_open.set(false);
            OVER.with(|o| o.borrow_mut()[pane.index()] = false);
            if let Some(hover) = untracked(|| state.picture.get()) {
                f(store, pane, &hover);
            }
        }
    };
    rsx! {
        div {
            class: {move || if resizing.get().is_some() { "pimble-picture-overlay pimble-picture-overlay--resizing" } else { "pimble-picture-overlay" }},
            style: {move || match state.picture.get() {
                // A grip's drag shows the size the picture will take,
                // keeping its proportions and the side across from the grip
                // in place; it takes it on release.
                Some(PictureHover { rect: (x, y, w, h), .. }) if resizing.get().is_some() && w > 0.0 => {
                    let (nw, grip) = resizing.get().unwrap_or((w, Grip::SE));
                    let nh = h * nw / w;
                    let left = if grip.west() { x + w - nw } else { x };
                    let top = if grip.north() { y + h - nh } else { y };
                    format!("left: {left:.1}px; top: {top:.1}px; width: {nw:.1}px; height: {nh:.1}px;")
                }
                Some(PictureHover { rect: (x, y, w, h), .. }) if !state.markup.get() => {
                    // Inside the text's box: a tall picture scrolled half
                    // out of view keeps its controls in sight.
                    let (top, bottom) = match text_bounds(pane).map(|b| b.get()) {
                        Some(b) if b.height > 0.0 => (y.max(b.y), (y + h).min(b.y + b.height)),
                        _ => (y, y + h),
                    };
                    if bottom - top < 24.0 {
                        "display: none;".to_string()
                    } else {
                        format!("left: {x:.1}px; top: {top:.1}px; width: {w:.1}px; height: {:.1}px;", bottom - top)
                    }
                }
                _ => "display: none;".to_string(),
            }},
            {resize_grip(__scope, store, pane, resizing, read_only, Grip::NW)}
            {resize_grip(__scope, store, pane, resizing, read_only, Grip::N)}
            {resize_grip(__scope, store, pane, resizing, read_only, Grip::NE)}
            {resize_grip(__scope, store, pane, resizing, read_only, Grip::E)}
            {resize_grip(__scope, store, pane, resizing, read_only, Grip::SE)}
            {resize_grip(__scope, store, pane, resizing, read_only, Grip::S)}
            {resize_grip(__scope, store, pane, resizing, read_only, Grip::SW)}
            {resize_grip(__scope, store, pane, resizing, read_only, Grip::W)}
            div {
                class: "pimble-picture-controls",
                onmouseenter: move || {
                    OVER.with(|o| o.borrow_mut()[pane.index()] = true);
                    cancel_hide(pane);
                },
                onmouseleave: move || {
                    OVER.with(|o| o.borrow_mut()[pane.index()] = false);
                    if !untracked(|| menu_open.get()) {
                        hide_later(store, pane);
                    }
                },
                div {
                    class: {move || match state.picture.get().and_then(|h| h.marks) {
                        Some((_, false)) => "pimble-board__markup pimble-board__markup--hidden pimble-picture-controls__eye",
                        _ => "pimble-board__markup pimble-board__markup--shown pimble-picture-controls__eye",
                    }},
                    style: {move || match state.picture.get().and_then(|h| h.marks) {
                        // A picture without markup has no eye; hidden markup keeps it.
                        Some((count, visible)) if count > 0 || !visible => "",
                        _ => "display: none;",
                    }},
                    title: {move || if read_only() { "You can read this, not change it." } else { "Show or hide the markup, for everyone" }},
                    onclick: move || {
                        if !untracked(read_only) {
                            toggle(store, pane);
                        }
                    },
                    span {
                        class: "pimble-board__markup-icon",
                        if state.picture.get().and_then(|h| h.marks).is_none_or(|(_, visible)| visible) {
                            IconGlyph { name: TablerIcon::Eye.name().to_string() }
                        } else {
                            IconGlyph { name: TablerIcon::EyeOff.name().to_string() }
                        }
                    }
                    span {
                        {move || match state.picture.get().and_then(|h| h.marks) {
                            Some((count, true)) => format!("Markup · {count}"),
                            Some((_, false)) => "Markup hidden".to_string(),
                            None => String::new(),
                        }}
                    }
                }
                DropdownMenu {
                    opened_fn: move || menu_open.get(),
                    on_close: move || {
                        menu_open.set(false);
                        if !OVER.with(|o| o.borrow()[pane.index()]) {
                            hide_later(store, pane);
                        }
                    },
                    DropdownMenuTarget {
                        div {
                            class: "pimble-board__markup pimble-board__markup--shown pimble-picture-controls__menu",
                            title: "Picture menu",
                            onclick: move || menu_open.update(|v| *v = !*v),
                            span {
                                class: "pimble-board__markup-icon",
                                IconGlyph { name: TablerIcon::DotsVertical.name().to_string() }
                            }
                        }
                    }
                    DropdownMenuDropdown {
                        DropdownMenuItem {
                            left_section: TablerIcon::Pencil,
                            disabled: {move || is_picture() && read_only()},
                            onclick: with_hover(mark_up),
                            "Mark Up..."
                        }
                        DropdownMenuItem {
                            left_section: TablerIcon::ClipboardCopy,
                            onclick: with_hover(copy_hovered),
                            "Copy Picture"
                        }
                        DropdownMenuItem {
                            left_section: TablerIcon::Download,
                            onclick: with_hover(save_hovered),
                            "Save Picture As..."
                        }
                        DropdownMenuItem {
                            left_section: TablerIcon::Photo,
                            disabled: {move || !is_picture() || read_only()},
                            onclick: with_hover(convert),
                            "Convert to Node"
                        }
                        DropdownMenuItem {
                            left_section: TablerIcon::ExternalLink,
                            disabled: {move || !is_embed()},
                            onclick: with_hover(|store, pane, hover| {
                                if let Some(url) = &hover.embed {
                                    open_embed(store, pane, url, false);
                                }
                            }),
                            "Open Canvas"
                        }
                        DropdownMenuItem {
                            left_section: TablerIcon::LayoutColumns,
                            disabled: {move || !is_embed() || !store.tiling.with(|tiling| tiling.can_split())},
                            onclick: with_hover(|store, pane, hover| {
                                if let Some(url) = &hover.embed {
                                    open_embed(store, pane, url, true);
                                }
                            }),
                            "Open Canvas in Split View"
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod grip_tests {
    use super::Grip;

    #[test]
    fn every_grip_grows_the_picture_away_from_the_side_across_from_it() {
        let size = (200.0, 100.0);
        let from = (0.0, 0.0);
        // Outward is right for the east grips, left for the west ones, down
        // for the south ones and up for the north ones.
        assert_eq!(Grip::E.width(size, from, (30.0, 0.0)), 230.0);
        assert_eq!(Grip::W.width(size, from, (-30.0, 0.0)), 230.0);
        assert_eq!(Grip::W.width(size, from, (30.0, 0.0)), 170.0, "inward narrows it");
        // A side's height move is scaled to a width: 10px of a 100px-high
        // picture is a tenth, 20px of its 200px width.
        assert_eq!(Grip::S.width(size, from, (500.0, 10.0)), 220.0, "the side's own axis only");
        assert_eq!(Grip::N.width(size, from, (0.0, -10.0)), 220.0);
        // A corner follows whichever axis moved further.
        assert_eq!(Grip::SE.width(size, from, (5.0, 10.0)), 220.0);
        assert_eq!(Grip::NW.width(size, from, (-40.0, -10.0)), 240.0);
        assert_eq!(Grip::SW.width(size, from, (-5.0, 10.0)), 220.0);
    }
}
