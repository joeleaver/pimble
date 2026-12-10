//! The timeline viewer's panel: its toolbar, the axes, the line with its
//! lanes and items, what does not read as a moment, and the status line.

use std::rc::Rc;

use pimble_plugin_sdk::pimble_ui::appearance::IconGlyph;
use pimble_plugin_sdk::pimble_ui::viewer as look;
use pimble_plugin_sdk::prelude::*;
use rinch::core::WheelEvent;

use super::draw::{also_axis, axis_ticks, render_item};
use super::settings_strip::settings_strip;
use super::{axes_h, bands, Bands, Timeline, ALSO_H, AXIS_H, OVERDRAW};
use crate::calendar::Calendar;
use crate::layout::{Placed, View};
use crate::{names, parse_settings, parse_view, CalRef};

const ROOT_STYLE: &str = "display: flex; flex-direction: column; gap: 8px; padding: 12px 16px; height: 100%; box-sizing: border-box; outline: none; overflow-y: auto;";
const ICON: &str = "display: inline-flex; width: 14px; height: 14px;";

/// The timeline viewer.
pub(crate) fn timeline_view(__scope: &mut RenderScope, mount: Mount) -> NodeHandle {
    let Some(metanode) = mount.metanode() else {
        return rsx! { div { style: look::LINE_STYLE, "This viewer was shown without a metanode." } };
    };
    let remembered = mount.remembered().and_then(|r| parse_view(&r));
    let props = mount.props;
    let t = Timeline {
        api: mount.api.clone(),
        host: mount.host.clone(),
        metanode,
        cal: Signal::new(Rc::new(Calendar::gregorian())),
        also: Signal::new(Vec::new()),
        settings: Signal::new(parse_settings(untracked(|| props.get()).settings.as_deref())),
        cal_note: Signal::new(None),
        settings_open: Signal::new(false),
        calendars: Signal::new(Vec::new()),
        placed: Signal::new(Placed::default()),
        loaded: Signal::new(false),
        view: Signal::new(remembered.unwrap_or(View { start: Calendar::now() - 15 * 86_400, scale: 1000.0 / (30.0 * 86_400.0) })),
        placed_view: Signal::new(remembered.is_some()),
        width: Signal::new(1000.0),
        chosen: Signal::new(None),
        renaming: Signal::new(None),
        draft: Signal::new(String::new()),
        status: Signal::new(String::new()),
        root: Signal::new(None),
        area: Signal::new(None),
        field: Signal::new(None),
        pan: Signal::new(None),
        panned: Signal::new(false),
        drag: Signal::new(None),
        dropped: Signal::new(None),
        remembering: Signal::new(0),
    };

    {
        let t = t.clone();
        spawn_local(async move {
            t.load_calendar().await;
            let mut forest = t.read().await;
            while let Some(change) = t.api.next_change().await {
                // The calendar it reads in changed (or went): the line is
                // read again in it.
                let calendar = untracked(|| {
                    let s = t.settings.get();
                    s.calendar.into_iter().chain(s.also.iter().filter_map(|c| match c {
                        CalRef::Node(a) => Some(*a),
                        CalRef::Gregorian => None,
                    })).any(|c| names(&change, c))
                });
                if calendar {
                    t.load_calendar().await;
                }
                if calendar || forest.as_ref().map_or(true, |f| f.touched_by(&change)) {
                    forest = t.read().await.or(forest);
                }
            }
        });
    }

    // New settings (another calendar, other fields): read again.
    {
        let t = t.clone();
        __scope.create_effect(move || {
            let next = parse_settings(props.get().settings.as_deref());
            let before = untracked(|| t.settings.get());
            if next == before {
                return;
            }
            t.settings.set(next.clone());
            let t = t.clone();
            spawn_local(async move {
                if next.calendar != before.calendar || next.also != before.also {
                    t.load_calendar().await;
                }
                if next.calendar != before.calendar {
                    // Another calendar: what was in view is shown again whole.
                    t.placed_view.set(false);
                }
                t.read().await;
            });
        });
    }

    {
        let (field, renaming) = (t.field, t.renaming);
        __scope.create_effect(move || {
            if renaming.get().is_none() {
                return;
            }
            if let Some(field) = field.get() {
                let _ = set_timeout(0, move || field.focus());
            }
        });
    }

    // Following someone (docs/PRESENCE_CONTRACT.md section 7): the pane shows
    // this timeline because they are here; bring what they are on into view.
    {
        let t = t.clone();
        __scope.create_effect(move || {
            let Some(leader) = t.host.following() else { return };
            let items: Vec<Addr> = t.placed.with(|p| p.items.iter().map(|i| i.addr).collect());
            if let Some(on) = items.into_iter().find(|a| t.host.people_in(*a).iter().any(|p| p.key == leader)) {
                let t = t.clone();
                let _ = set_timeout(0, move || t.show(on));
            }
        });
    }

    let bands_now: Memo<Rc<Bands>> = {
        let (placed, view) = (t.placed, t.view);
        Memo::new(move || Rc::new(placed.with(|p| bands(p, view.get()))))
    };
    let seen = t.host.seen();
    let (tk, tw, tdown, tmove, tup, tleave) = (t.clone(), t.clone(), t.clone(), t.clone(), t.clone(), t.clone());
    let (tzo, tzi, tfit, tnow) = (t.clone(), t.clone(), t.clone(), t.clone());
    let (ti, tu) = (t.clone(), t.clone());
    let (status, loaded, placed, view, width, root, area, dragging) = (t.status, t.loaded, t.placed, t.view, t.width, t.root, t.area, t.drag);
    let also = t.also;
    let tclick = t.clone();
    let (cal, cal2) = (t.cal, t.cal);
    let (tset, tsettings) = (t.clone(), t.clone());
    let (settings_open, cal_note) = (t.settings_open, t.cal_note);
    rsx! {
        div {
            class: "timeline",
            style: {move || format!("{ROOT_STYLE}{}", look::surfaces(seen.dark()))},
            tabindex: "0",
            ref: root,
            onkeydown: move |key: &KeyEventData| tk.key(key),
            div {
                class: "timeline__bar",
                style: "display: flex; align-items: center; gap: 2px;",
                span { class: "timeline__status", style: format!("{} flex: 1;", look::LINE_STYLE), {move || match dragging.get().filter(|d| d.live && !d.done).and_then(|d| d.result) {
                    Some(Ok(went)) => went.when,
                    Some(Err(why)) => why,
                    None => status.get(),
                }} }
                span { class: "timeline__zoom-out", style: look::ICON_BUTTON, title: "Zoom out (-)", onclick: move || tzo.zoom(1.0 / 1.6, None), span { style: ICON, IconGlyph { name: "zoom-out".to_string() } } }
                span { class: "timeline__zoom-in", style: look::ICON_BUTTON, title: "Zoom in (+)", onclick: move || tzi.zoom(1.6, None), span { style: ICON, IconGlyph { name: "zoom-in".to_string() } } }
                span { class: "timeline__fit", style: look::ICON_BUTTON, title: "Show everything (0)", onclick: move || tfit.fit(), span { style: ICON, IconGlyph { name: "arrows-horizontal".to_string() } } }
                span { class: "timeline__today", style: look::ICON_BUTTON, title: "Go to now (T)", onclick: move || tnow.today(), span { style: ICON, IconGlyph { name: "calendar-event".to_string() } } }
                span {
                    class: "timeline__settings-button",
                    style: look::ICON_BUTTON,
                    title: "Calendar and fields",
                    onclick: move || {
                        let open = !untracked(|| tset.settings_open.get());
                        tset.settings_open.set(open);
                        if open {
                            let t = tset.clone();
                            spawn_local(async move { t.find_calendars().await });
                        }
                    },
                    span { style: ICON, IconGlyph { name: "settings".to_string() } }
                }
            }
            if let Some(note) = cal_note.get() {
                div { class: "timeline__calendar-note", style: format!("{} color: var(--rinch-color-orange-6);", look::LINE_STYLE), {note} }
            }
            if settings_open.get() {
                {settings_strip(__scope, &tsettings)}
            }
            div {
                class: "timeline__panel",
                // As tall as its rows (the pane scrolls past a tall one).
                style: {move || format!("position: relative; flex-shrink: 0; height: {:.0}px; overflow: hidden; cursor: grab; {}", (axes_h(also.with(Vec::len)) + bands_now.get().height).max(160.0), look::PANEL)},
                ref: area,
                onwheel: move |e: &WheelEvent| tw.wheel(e),
                onmousedown: move || {
                    let c = rinch::core::get_click_context();
                    tdown.pan.set(Some((c.mouse_x, untracked(|| tdown.view.get()))));
                    tdown.panned.set(false);
                    tdown.take_keyboard();
                },
                onmousemove: move || tmove.pointer_moved(),
                onmouseup: move || tup.released(),
                onmouseleave: move || tleave.left(),
                onclick: move || tclick.click_background(),
                // The axis: the larger units on top, the ticks below.
                div {
                    class: "timeline__axis",
                    style: format!("position: absolute; left: 0; right: 0; top: 0; height: {AXIS_H}px; border-bottom: 1px solid var(--viewer-panel-border); overflow: hidden;"),
                    for tick in axis_ticks(cal, view, width) {
                        div {
                            key: format!("{} {} {}", tick.0, tick.1.at, tick.1.label),
                            class: {if tick.0 { "timeline__context" } else { "timeline__tick" }},
                            style: {
                                let (ctx, at) = (tick.0, tick.1.at);
                                move || {
                                    let x = view.get().x(at).clamp(-1.0e6, 1.0e6);
                                    if ctx {
                                        format!("position: absolute; top: 4px; left: {:.1}px; font-size: 12px; font-weight: 600; white-space: nowrap; padding-left: 4px;", x.max(0.0))
                                    } else {
                                        format!("position: absolute; top: 24px; left: {x:.1}px; font-size: 11px; color: var(--rinch-color-dimmed); white-space: nowrap; padding-left: 4px; border-left: 1px solid var(--viewer-panel-border); height: 22px; box-sizing: border-box;")
                                    }
                                }
                            },
                            {tick.1.label.clone()}
                        }
                    }
                }
                // The other calendars shown, lined up under it.
                for (i, other) in also.get().into_iter().enumerate() {
                    div {
                        key: format!("{i} {}", other.name),
                        {also_axis(__scope, other.clone(), AXIS_H + i as f64 * ALSO_H, view, width)}
                    }
                }
                // The rows, scrolled up and down under the axes.
                div {
                    class: "timeline__body",
                    style: {move || format!("position: absolute; left: 0; right: 0; top: {}px; bottom: 0; overflow: hidden;", axes_h(also.with(Vec::len)))},
                    div {
                        class: "timeline__content",
                        style: {move || format!("position: relative; height: {:.0}px; min-height: 100%;", bands_now.get().height)},
                        // A line down from every tick.
                        for (_, tick) in axis_ticks(cal2, view, width).into_iter().filter(|(ctx, _)| !ctx) {
                            div {
                                key: format!("{} {}", tick.at, tick.label),
                                class: "timeline__grid",
                                style: { let at = tick.at; move || format!("position: absolute; top: 0; bottom: 0; width: 1px; left: {:.1}px; background: var(--viewer-panel-border); opacity: 0.5;", view.get().x(at).clamp(-1.0e6, 1.0e6)) },
                            }
                        }
                        // Now.
                        div {
                            class: "timeline__now",
                            title: "Now",
                            style: {move || {
                                let x = view.get().x(Calendar::now());
                                if (-10.0..=width.get() + OVERDRAW).contains(&x) {
                                    format!("position: absolute; top: 0; bottom: 0; width: 2px; left: {x:.1}px; background: var(--rinch-color-red-6); opacity: 0.6;")
                                } else {
                                    "display: none;".to_string()
                                }
                            }},
                        }
                        // The lanes' bands and names.
                        for (lane, label, top, height) in bands_now.get().lanes.clone() {
                            div {
                                key: format!("{lane:?} {label} {top} {height}"),
                                class: "timeline__lane",
                                style: format!("position: absolute; left: 0; right: 0; top: {top:.0}px; height: {height:.0}px; {}", if lane.is_some() { "border-top: 1px solid var(--viewer-panel-border);" } else { "" }),
                                if lane.is_some() {
                                    span {
                                        style: "position: absolute; left: 8px; top: 4px; font-size: 12px; font-weight: 600; color: var(--rinch-color-dimmed);",
                                        {label.clone()}
                                    }
                                }
                            }
                        }
                        for item in placed.with(|p| p.items.clone()) {
                            div {
                                key: format!("{item:?}"),
                                {render_item(__scope, &ti, item.clone(), bands_now)}
                            }
                        }
                    }
                }
            }
            if loaded.get() && placed.with(|p| p.items.is_empty() && p.unread.is_empty()) {
                div { style: look::LINE_STYLE, "Nothing here has a start, end or date field yet. Give a node a start field (View > Properties) to put it on the line." }
            }
            // What does not read as a moment, as typed.
            if placed.with(|p| !p.unread.is_empty()) {
                div {
                    class: "timeline__unread",
                    style: "display: flex; flex-direction: column; gap: 2px;",
                    div { style: look::LINE_STYLE, "Not on the line:" }
                    for u in placed.with(|p| p.unread.clone()) {
                        div {
                            key: format!("{u:?}"),
                            class: "timeline__unread-row",
                            style: "font-size: 12px; cursor: pointer;",
                            onclick: { let (t, a) = (tu.clone(), u.addr); move || t.host.open_beside(a) },
                            span { style: "font-weight: 600;", {u.label.clone()} }
                            span { style: look::LINE_STYLE, {format!(" \u{2014} {}", u.why)} }
                        }
                    }
                }
            }
        }
    }
}
