//! Pieces of the line: the axis's ticks, another calendar's axis, an item
//! (a point or a bar, its grips and label), and who has a node open.

use std::rc::Rc;

use pimble_plugin_sdk::pimble_ui::appearance::{display_color, row_background};
use pimble_plugin_sdk::pimble_ui::presence::{more_label, PersonChip};
use pimble_plugin_sdk::prelude::*;

use super::{Bands, Drag, Timeline, ALSO_H, OVERDRAW};
use crate::calendar::Calendar;
use crate::layout::{self, label_px, ticks, Grip, Item, View};

/// The axis's ticks (`false`) and the larger units over them (`true`) at the
/// view now, tracked.
pub(super) fn axis_ticks(cal: Signal<Rc<Calendar>>, view: Signal<View>, width: Signal<f64>) -> Vec<(bool, layout::Tick)> {
    let (t, ctx) = ticks(&cal.get(), view.get(), width.get() + OVERDRAW);
    t.into_iter().map(|t| (false, t)).chain(ctx.into_iter().map(|t| (true, t))).collect()
}

/// Another calendar's axis under the timeline's own: its larger units over
/// its ticks, at the same moments on the line, and its name at the right.
pub(super) fn also_axis(__scope: &mut RenderScope, cal: Rc<Calendar>, top: f64, view: Signal<View>, width: Signal<f64>) -> NodeHandle {
    let name = cal.name.clone();
    let shown = move || {
        let (t, ctx) = ticks(&cal, view.get(), width.get() + OVERDRAW);
        t.into_iter().map(|t| (false, t)).chain(ctx.into_iter().map(|t| (true, t))).collect::<Vec<_>>()
    };
    rsx! {
        div {
            class: "timeline__also-axis",
            style: format!("position: absolute; left: 0; right: 0; top: {top:.0}px; height: {ALSO_H}px; border-bottom: 1px solid var(--viewer-panel-border); overflow: hidden; background: var(--viewer-item);"),
            for tick in shown() {
                div {
                    key: format!("{} {} {}", tick.0, tick.1.at, tick.1.label),
                    class: {if tick.0 { "timeline__also-context" } else { "timeline__also-tick" }},
                    style: {
                        let (ctx, at) = (tick.0, tick.1.at);
                        move || {
                            let x = view.get().x(at).clamp(-1.0e6, 1.0e6);
                            if ctx {
                                format!("position: absolute; top: 2px; left: {:.1}px; font-size: 11px; font-weight: 600; white-space: nowrap; padding-left: 4px;", x.max(0.0))
                            } else {
                                format!("position: absolute; top: 20px; left: {x:.1}px; font-size: 11px; color: var(--rinch-color-dimmed); white-space: nowrap; padding-left: 4px; border-left: 1px solid var(--viewer-panel-border); height: 20px; box-sizing: border-box;")
                            }
                        }
                    },
                    {tick.1.label.clone()}
                }
            }
            span {
                class: "timeline__also-name",
                style: "position: absolute; right: 6px; top: 2px; font-size: 11px; font-style: italic; color: var(--rinch-color-dimmed); white-space: nowrap; background: var(--viewer-item); padding: 0 4px;",
                {name}
            }
        }
    }
}

/// One node on the line: a bar for a span, a dot for a moment, its name after.
pub(super) fn render_item(__scope: &mut RenderScope, t: &Timeline, item: Item, bands_now: Memo<Rc<Bands>>) -> NodeHandle {
    let addr = item.addr;
    let seen = t.host.seen();
    let (view, chosen, renaming, dragging) = (t.view, t.chosen, t.renaming, t.drag);
    let (tc, tf, tf2, tr, tp, ts, te) = (t.clone(), t.clone(), t.clone(), t.clone(), t.clone(), t.clone(), t.clone());
    let tpeople = t.clone();
    let grips = item.writable && item.end.is_some() && !item.rough;
    let soft = item.soft;
    let (start, end) = (item.start, item.end);
    let label = item.label.clone();
    let label_w = label_px(&label);
    let color = item.color.clone();
    let background = item.background.clone();
    let title = format!("{}: {}", item.label, item.when);
    rsx! {
        div {
            class: {if end.is_some() { "timeline__item timeline__item--span" } else { "timeline__item timeline__item--point" }},
            title: title,
            style: {move || {
                let v = view.get();
                let top = bands_now.get().top.get(&addr).copied().unwrap_or(0.0);
                // Where a drag would leave it, while it is dragged.
                let (start, end, lifted) = match dragging.get().filter(|d| d.item.addr == addr && d.live) {
                    Some(Drag { result: Some(Ok(went)), .. }) => (went.start, went.end.or(end), true),
                    Some(_) => (start, end, true),
                    None => (start, end, false),
                };
                let lift = if lifted { " box-shadow: 0 2px 8px rgba(0, 0, 0, 0.25); z-index: 2;" } else { "" };
                let x0 = v.x(start).clamp(-1.0e7, 1.0e7);
                let w = end.map_or(0.0, |e| (v.x(e).clamp(-1.0e7, 1.0e7) - x0).max(3.0));
                let is_chosen = chosen.get() == Some(addr);
                let ring = if is_chosen { " outline: 2px solid var(--rinch-primary-color); outline-offset: 1px;" } else { "" };
                let fill = background.as_deref().map(|b| row_background(b, seen.dark())).unwrap_or_else(|| "var(--viewer-item)".to_string());
                match end {
                    // Only roughly there: its ends fade.
                    Some(_) if soft => format!(
                        "position: absolute; top: {top:.0}px; left: {x0:.1}px; width: {w:.1}px; height: 22px; box-sizing: border-box; border-radius: 4px; border-top: 1px dashed var(--viewer-item-border); border-bottom: 1px dashed var(--viewer-item-border); background: linear-gradient(to right, transparent 0%, {fill} 30%, {fill} 70%, transparent 100%); cursor: pointer;{ring}{lift}"
                    ),
                    Some(_) => format!(
                        "position: absolute; top: {top:.0}px; left: {x0:.1}px; width: {w:.1}px; height: 22px; box-sizing: border-box; border-radius: 4px; border: 1px solid var(--viewer-item-border); border-left: 3px solid var(--rinch-primary-color); background: {fill}; cursor: pointer;{ring}{lift}"
                    ),
                    None => format!("position: absolute; top: {:.0}px; left: {:.1}px; height: 22px; width: {label_w:.0}px; cursor: pointer;{ring}{lift} border-radius: 4px;", top, x0 - 6.0),
                }
            }},
            onclick: move || tc.click_item(addr, rinch::core::get_modifier_state()),
            onmousedown: move || tp.press_item(addr, Grip::Move),
            // A bar's ends: dragged, they change its start or its end.
            if grips {
                div {
                    class: "timeline__grip timeline__grip--start",
                    title: "Drag to change when it starts",
                    style: {move || grip_style("left", view.get(), start, end)},
                    onmousedown: move || ts.press_item(addr, Grip::Start),
                }
                div {
                    class: "timeline__grip timeline__grip--end",
                    title: "Drag to change when it ends",
                    style: {move || grip_style("right", view.get(), start, end)},
                    onmousedown: move || te.press_item(addr, Grip::End),
                }
            }
            // Only roughly there: a band of the accent color fading at both ends.
            if soft {
                span {
                    class: "timeline__fade",
                    style: "position: absolute; left: 0; right: 0; top: 0; bottom: 0; border-radius: 4px; opacity: 0.45; background: linear-gradient(to right, transparent 0%, var(--rinch-primary-color) 30%, var(--rinch-primary-color) 70%, transparent 100%);",
                }
            }
            if end.is_none() {
                span {
                    class: "timeline__dot",
                    style: "position: absolute; left: 1px; top: 6px; width: 10px; height: 10px; border-radius: 5px; background: var(--rinch-primary-color);",
                }
            }
            if renaming.get() == Some(addr) {
                input {
                    class: "timeline__field",
                    style: format!("position: absolute; top: 0; left: {}px; width: 220px; height: 22px; box-sizing: border-box; font: inherit; font-size: 13px; padding: 1px 4px;", if end.is_some() { 4 } else { 16 }),
                    ref: tf.field,
                    value: {move || tf.draft.get()},
                    oninput: move |v: String| tf2.draft.set(v),
                    onkeydown: {
                        let t = tr.clone();
                        move |key: &KeyEventData| match key.key.as_str() {
                            "Enter" => { t.commit_rename(); true }
                            "Escape" => { t.cancel_rename(); true }
                            _ => false,
                        }
                    },
                }
            } else {
                span {
                    class: "timeline__label",
                    style: {
                        let color = color.clone();
                        move || format!(
                            "position: absolute; top: 0; height: 22px; display: inline-flex; align-items: center; left: {}px; font-size: 13px; white-space: nowrap;{}",
                            if end.is_some() { 6 } else { 16 },
                            color.as_deref().map(|c| format!(" color: {};", display_color(c, seen.dark()))).unwrap_or_default(),
                        )
                    },
                    {label.clone()}
                    {people(__scope, &tpeople, addr)}
                }
            }
        }
    }
}

/// Who else is on `addr`: the app's own chips, up to three and "+n"; a click
/// follows them.
fn people(__scope: &mut RenderScope, t: &Timeline, addr: Addr) -> NodeHandle {
    let (seen, follow) = (t.host.seen(), t.host.clone());
    rsx! {
        span {
            class: "pimble-pane__people",
            for person in seen.people_in(addr).into_iter().take(3) {
                PersonChip {
                    key: person.key.clone(),
                    person: person.clone(),
                    onfollow: { let f = follow.clone(); move |key: String| f.follow(&key) },
                }
            }
            span {
                class: "pimble-pane__more",
                style: {move || if seen.people_in(addr).len() > 3 { "" } else { "display: none;" }},
                {move || more_label(seen.people_in(addr).len().saturating_sub(3))}
            }
        }
    }
}

/// A bar's end grip: on its `side`, hidden while the bar is too narrow to
/// hold both grips and still leave room to move it.
fn grip_style(side: &str, v: View, start: i64, end: Option<i64>) -> String {
    let wide = end.is_some_and(|e| v.x(e) - v.x(start) >= 24.0);
    if wide {
        format!("position: absolute; {side}: -4px; top: 0; width: 9px; height: 22px; cursor: ew-resize; z-index: 1;")
    } else {
        "display: none;".to_string()
    }
}
