//! The timeline viewer (docs/TIMELINE_CONTRACT.md wave 1): a metanode's
//! source on a horizontal line of time, each node by its own fields (`start`,
//! else `date`, and `end`): a point for one moment a day or finer, a bar for a
//! span. Wave 1 reads the Gregorian calendar (BC and AD, to the second),
//! defined as data like any calendar to come (`calendar`).
//!
//! It zooms (Ctrl+wheel, a pinch, + and -) from seconds to billions of years
//! around the pointer, pans (a sideways swipe, Shift+wheel, a drag of the
//! background, the arrow keys), fits what it shows, and jumps to now. A top
//! node with no moment of its own is a lane for the nodes under it. It opens
//! things as the kanban does (a click opens beside, which keeps the keyboard;
//! Ctrl+click in place; double-click or F2 renames) and looks like it
//! (`pimble_ui::viewer`). Where it is and how close is this device's own
//! (`Host::remember`). Nodes whose fields do not read as moments are listed
//! below the line, as typed, never guessed at.
//!
//! Wave 3: a drag moves a node's moments (its bar whole, or an end), each kept
//! to the precision it was typed with (`layout::drag`), Alt+arrows step the
//! chosen one, and a double-click on the line makes a node at that moment.
//!
//! Wave 2: a calendar node (the `calendar` viewer, `calendar_view`) holds a
//! calendar of one's own as its settings; a timeline's settings (the gear)
//! name the calendar it reads in and the fields it reads.

mod calendar;
mod calendar_view;
mod layout;
mod timeline;
mod tools;

use pimble_plugin_sdk::prelude::*;

use layout::{Fields, View};
use pimble_plugin_sdk::pimble_api::{Affected, Change};
use pimble_plugin_sdk::pimble_core::PimbleUrl;
use pimble_plugin_sdk::pimble_crdt::{DataEdit, DataStep};
use timeline::timeline_view;

/// The viewer's id, as a metanode names it in `metanode:viewer`.
pub const VIEWER: &str = "timeline";
/// A calendar node's viewer: the calendar is its settings (`data.calendar`,
/// docs/TIMELINE_CONTRACT.md section 3), made up in a form.
pub const CALENDAR_VIEWER: &str = "calendar";

fn describe() -> Manifest {
    manifest("timeline-viewer", "Timeline", env!("CARGO_PKG_VERSION"))
        .with(viewer(VIEWER, "Timeline", &[SourceShape::Any]))
        .with(viewer(CALENDAR_VIEWER, "Calendar", &[SourceShape::Any]))
        .with(recipe("new-timeline", "New Timeline", "Timeline", Some("timeline-event"), VIEWER, 2, &[]))
        .with(recipe("new-calendar", "New Calendar", "Calendar", Some("calendar"), CALENDAR_VIEWER, 1, &[]))
        .writes(StoreAsk::Chosen)
}

/// A timeline's own settings (its `data` under `timeline`, shared with
/// everyone who sees it): the calendar node it reads in, as a pimble: link
/// (none: the Gregorian calendar), and which fields it reads.
#[derive(Debug, Clone, PartialEq, Default)]
struct Settings {
    calendar: Option<Addr>,
    /// Other calendars shown under its own, lined up (docs/TIMELINE_CONTRACT.md
    /// wave 4): an axis each, and a field that does not read in its own
    /// calendar is read in them.
    also: Vec<CalRef>,
    fields: Fields,
}

/// A calendar a timeline names: the built-in Gregorian, or a calendar node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CalRef {
    Gregorian,
    Node(Addr),
}

impl CalRef {
    fn parse(text: &str) -> Option<CalRef> {
        if text.trim().eq_ignore_ascii_case("gregorian") {
            return Some(CalRef::Gregorian);
        }
        PimbleUrl::parse(text).map(|u| CalRef::Node(Addr::new(u.store, u.node)))
    }

    fn json(self) -> serde_json::Value {
        match self {
            CalRef::Gregorian => serde_json::Value::String("gregorian".into()),
            CalRef::Node(a) => serde_json::Value::String(PimbleUrl::node(a.store, a.node).to_string()),
        }
    }

    fn of(calendar: Option<Addr>) -> CalRef {
        calendar.map_or(CalRef::Gregorian, CalRef::Node)
    }
}

fn parse_settings(text: Option<&str>) -> Settings {
    let v = text.and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok()).unwrap_or_default();
    let named = |key: &str, default: &str| {
        v.get(key).and_then(|f| f.as_str()).map(str::trim).filter(|f| !f.is_empty()).unwrap_or(default).to_string()
    };
    let calendar = v.get("calendar").and_then(|c| c.as_str()).and_then(PimbleUrl::parse).map(|u| Addr::new(u.store, u.node));
    let mut also: Vec<CalRef> = Vec::new();
    for c in v.get("also").and_then(|a| a.as_array()).into_iter().flatten().filter_map(|c| c.as_str()).filter_map(CalRef::parse) {
        if c != CalRef::of(calendar) && !also.contains(&c) {
            also.push(c);
        }
    }
    Settings { calendar, also, fields: Fields { start: named("start", layout::START), date: named("date", layout::DATE), end: named("end", layout::END) } }
}

/// Whether `change` touched the document of `addr` (a calendar node).
fn names(change: &Change, addr: Addr) -> bool {
    let (store, affected) = match change {
        Change::Store(c) => (c.store, Affected::of(&c.kind)),
        Change::Resynced { store, changed } => (*store, Affected::documents(changed.clone())),
        // Who may do what changed, not what a calendar says.
        Change::Rejudged { .. } | Change::AccessChanged { .. } => return false,
    };
    store == addr.store && (affected.nodes.contains(&addr.node) || affected.gone.contains(&addr.node))
}

/// Write one of a metanode's viewer settings (`data[viewer][key]`), or take
/// it away (`None`), leaving the rest as they are.
async fn set_setting(api: &Pimble, metanode: Addr, viewer: &'static str, key: &'static str, value: Option<serde_json::Value>) -> Result<(), ApiError> {
    api.edit(metanode, move |doc, _now| -> Result<(), ApiError> {
        if !doc.data_json().get(viewer).is_some_and(|v| v.is_object()) {
            doc.set_data(viewer, &serde_json::json!({}))?;
        }
        let edit = match &value {
            Some(v) => DataEdit::Set(v),
            None => DataEdit::Remove,
        };
        doc.edit_data(&[DataStep::Key(viewer), DataStep::Key(key)], edit)?;
        Ok(())
    })
    .await
    .map(|_| ())
}

/// Where the person was on the line, remembered on this device.
fn parse_view(text: &str) -> Option<View> {
    let v = serde_json::from_str::<serde_json::Value>(text).ok()?;
    let start = v.get("start")?.as_i64()?;
    let scale = v.get("scale")?.as_f64()?;
    (scale.is_finite() && scale > 0.0).then_some(View { start, scale: scale.clamp(layout::MIN_SCALE, layout::MAX_SCALE) })
}

fn view_json(v: View) -> String {
    serde_json::json!({ "start": v.start, "scale": v.scale }).to_string()
}

/// The plugin's viewers: a timeline, or a calendar being made up.
pub fn view(__scope: &mut RenderScope, mount: Mount) -> NodeHandle {
    if mount.viewer == CALENDAR_VIEWER {
        return calendar_view::view(__scope, mount);
    }
    timeline_view(__scope, mount)
}

pimble_plugin_sdk::plugin!(describe: describe, view: view, guide: include_bytes!("../guide.json"), tools: tools::tools);

#[cfg(test)]
mod tests {
    /// What it tells agents (docs/AGENT_GUIDES_CONTRACT.md) reads, names
    /// every viewer the manifest provides, and nothing else.
    #[test]
    fn the_guide_reads_and_names_its_viewers() {
        let guide = pimble_plugin_sdk::abi::guide::Guide::parse(include_bytes!("../guide.json")).unwrap();
        let mut guided: Vec<&str> = guide.viewers.iter().map(|v| v.viewer.as_str()).collect();
        let manifest = super::describe();
        let mut provided: Vec<&str> = manifest.viewers().map(|v| v.id.as_str()).collect();
        guided.sort();
        provided.sort();
        assert_eq!(guided, provided);
    }

    /// The calendar's schema takes every calendar the plugin itself writes,
    /// and its example is a calendar the plugin reads.
    #[test]
    fn the_calendar_schema_fits_the_calendars_the_code_writes() {
        use pimble_plugin_sdk::abi::guide::{check, Guide};
        let guide = Guide::parse(include_bytes!("../guide.json")).unwrap();
        let settings = guide.viewer(super::CALENDAR_VIEWER).unwrap().settings.as_ref().unwrap();
        for cal in [crate::calendar::Calendar::gregorian(), crate::calendar::Calendar::invented()] {
            let written = serde_json::to_value(&cal).unwrap();
            check(&settings.schema, &written).unwrap_or_else(|e| panic!("{}: {e}", cal.name));
        }
        let example: crate::calendar::Calendar = serde_json::from_value(settings.example.clone().unwrap()).unwrap();
        assert_eq!(example.name, "Reckoning of the Founding");
        // The timeline's example names a calendar the way its settings do.
        let timeline = guide.viewer(super::VIEWER).unwrap().settings.as_ref().unwrap();
        let s = super::parse_settings(Some(&timeline.example.clone().unwrap().to_string()));
        assert!(s.calendar.is_some());
    }

    use super::*;

    #[test]
    fn it_provides_the_timeline_viewer_and_new_timeline() {
        let m = describe();
        assert_eq!(m.viewers().next().map(|v| v.id.as_str()), Some(VIEWER));
        assert_eq!(m.recipes().next().map(|r| r.label.as_str()), Some("New Timeline"));
        assert!(m.asks.write);
    }

    #[test]
    fn the_view_is_remembered_as_json_and_read_back() {
        let v = View { start: -1_234_567, scale: 0.5 };
        assert_eq!(parse_view(&view_json(v)), Some(v));
        assert_eq!(parse_view("nope"), None);
    }
}
