//! The settings strip under the toolbar: the calendar a timeline reads in,
//! the other calendars it shows, and the fields it reads.

use pimble_plugin_sdk::pimble_ui::viewer as look;
use pimble_plugin_sdk::prelude::*;

use super::Timeline;
use crate::calendar::Calendar;
use crate::CalRef;

/// The timeline's settings, shared with everyone who sees it: the calendar it
/// reads in (the Gregorian, or a calendar node of its store, or a new one),
/// and the fields it reads.
pub(super) fn settings_strip(__scope: &mut RenderScope, t: &Timeline) -> NodeHandle {
    let (settings, calendars) = (t.settings, t.calendars);
    let (tg, tc, tn, ti, ta, tal) = (t.clone(), t.clone(), t.clone(), t.clone(), t.clone(), t.clone());
    let chip = |chosen: bool| {
        format!(
            "padding: 2px 10px; border-radius: 12px; font-size: 12px; cursor: pointer; border: 1px solid {}; {}",
            if chosen { "var(--rinch-primary-color)" } else { "var(--viewer-item-border)" },
            if chosen { "background: var(--viewer-item);" } else { "" }
        )
    };
    rsx! {
        div {
            class: "timeline__settings",
            style: format!("display: flex; flex-direction: column; gap: 8px; padding: 10px 12px; {}", look::PANEL),
            div {
                style: "display: flex; align-items: center; gap: 6px; flex-wrap: wrap;",
                span { style: look::LINE_STYLE, "Calendar:" }
                span {
                    class: "timeline__calendar-choice",
                    style: {move || chip(settings.get().calendar.is_none())},
                    onclick: move || tg.set_calendar(None),
                    "Gregorian"
                }
                for (addr, name) in calendars.get() {
                    span {
                        key: format!("{addr:?}"),
                        class: "timeline__calendar-choice",
                        style: {move || chip(settings.get().calendar == Some(addr))},
                        onclick: { let t = tc.clone(); move || t.set_calendar(Some(addr)) },
                        {name.clone()}
                    }
                }
                span {
                    class: "timeline__new-calendar",
                    style: chip(false),
                    title: "A calendar of your own, beside this timeline, made up in its own view",
                    onclick: move || tn.new_calendar(Calendar::invented()),
                    "+ New calendar"
                }
                span {
                    class: "timeline__copy-gregorian",
                    style: chip(false),
                    title: "A copy of the Gregorian calendar to change",
                    onclick: move || {
                        let mut g = Calendar::gregorian();
                        g.name = "My calendar".into();
                        ti.new_calendar(g)
                    },
                    "+ Copy of the Gregorian"
                }
            }
            div {
                style: "display: flex; align-items: center; gap: 6px; flex-wrap: wrap;",
                span { style: look::LINE_STYLE, title: "Other calendars drawn under its own, lined up; a date that does not read in its own calendar is read in them.", "Also show:" }
                span {
                    class: "timeline__also-choice",
                    style: {move || if settings.get().calendar.is_none() { "display: none;".to_string() } else { chip(settings.get().also.contains(&CalRef::Gregorian)) }},
                    onclick: move || ta.toggle_also(CalRef::Gregorian),
                    "Gregorian"
                }
                for (addr, name) in calendars.get() {
                    span {
                        key: format!("also {addr:?}"),
                        class: "timeline__also-choice",
                        style: {move || if settings.get().calendar == Some(addr) { "display: none;".to_string() } else { chip(settings.get().also.contains(&CalRef::Node(addr))) }},
                        onclick: { let t = tal.clone(); move || t.toggle_also(CalRef::Node(addr)) },
                        {name.clone()}
                    }
                }
            }
            div {
                style: "display: flex; align-items: center; gap: 14px; flex-wrap: wrap;",
                span { style: look::LINE_STYLE, "Reads the fields" }
                {field_input(__scope, "start", "start", t.clone())}
                {field_input(__scope, "end", "end", t.clone())}
                {field_input(__scope, "date", "or one date", t.clone())}
            }
        }
    }
}

/// An input naming one of the fields the timeline reads.
fn field_input(__scope: &mut RenderScope, key: &'static str, label: &'static str, t: Timeline) -> NodeHandle {
    let settings = t.settings;

    rsx! {
        span {
            style: "display: inline-flex; align-items: center; gap: 4px; font-size: 12px;",
            span { style: look::LINE_STYLE, {label} }
            input {
                class: format!("timeline__field-name timeline__field-name--{key}"),
                style: "width: 90px; font: inherit; font-size: 12px; padding: 1px 4px;",
                value: {move || {
                    let f = settings.get().fields;
                    match key {
                        "start" => f.start,
                        "date" => f.date,
                        _ => f.end,
                    }
                }},
                onchange: move |v: String| t.set_field_name(key, v),
            }
        }
    }
}
