//! The timeline viewer's state: what one shown timeline holds (its
//! calendars, settings, the line placed and the view of it), how it reads
//! the metanode's source and its calendars, and how its settings are written.
//! Moving about the line is `navigation`, what the person does on it
//! `actions`; `panel`, `settings_strip` and `draw` draw it.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use pimble_plugin_sdk::pimble_core::{custom_keys, PimbleUrl};
use pimble_plugin_sdk::prelude::*;

use crate::calendar::Calendar;
use crate::layout::{pack, place, Dragged, Grip, Item, Placed, View};
use crate::{set_setting, CalRef, Settings, CALENDAR_VIEWER, VIEWER};

mod actions;
mod draw;
mod navigation;
mod panel;
mod settings_strip;

pub(crate) use panel::timeline_view;

const AXIS_H: f64 = 46.0;
/// The axis of each other calendar shown, under the timeline's own.
const ALSO_H: f64 = 40.0;

/// How tall the axes are with `also` other calendars under the own one.
fn axes_h(also: usize) -> f64 {
    AXIS_H + ALSO_H * also as f64
}
const ROW_H: f64 = 30.0;
const LANE_HEAD_H: f64 = 24.0;
/// How far past the panel's right edge the line is drawn, so a pane made
/// wider shows ticks before the next gesture reads its width again.
const OVERDRAW: f64 = 2400.0;

/// Rows and lanes at the current zoom: each item's top in pixels, and each
/// lane's band.
#[derive(Debug, Clone, Default, PartialEq)]
struct Bands {
    top: HashMap<Addr, f64>,
    /// `(lane, its label, top, height)`; the items in no lane first, unnamed.
    lanes: Vec<(Option<Addr>, String, f64, f64)>,
    height: f64,
}

fn bands(placed: &Placed, view: View) -> Bands {
    let (rows, counts) = pack(&placed.items, view);
    let mut out = Bands::default();
    let mut y = 6.0;
    let mut order: Vec<(Option<Addr>, String)> = Vec::new();
    if counts.contains_key(&None) {
        order.push((None, String::new()));
    }
    order.extend(placed.lanes.iter().map(|l| (Some(l.addr), l.label.clone())));
    for (lane, label) in order {
        let head = if lane.is_some() { LANE_HEAD_H } else { 0.0 };
        let n = counts.get(&lane).copied().unwrap_or(0).max(1) as f64;
        let height = head + n * ROW_H + 6.0;
        for item in placed.items.iter().filter(|i| i.lane == lane) {
            out.top.insert(item.addr, y + head + rows.get(&item.addr).copied().unwrap_or(0) as f64 * ROW_H);
        }
        out.lanes.push((lane, label, y, height));
        y += height;
    }
    out.height = y + 6.0;
    out
}

/// A press on an item, and once the pointer has moved, where the drag
/// would leave it.
#[derive(Debug, Clone, PartialEq)]
struct Drag {
    item: Item,
    grip: Grip,
    x0: f32,
    /// Moved far enough to be a drag rather than a click.
    live: bool,
    result: Option<Result<Dragged, String>>,
    /// The click the press made, held until the release says it was not a
    /// drag (the desktop clicks on the press; Ctrl held: open in place).
    click: Option<bool>,
    /// Let go and written: drawn where it went until the change comes back.
    done: bool,
}

/// How far the pointer moves before a press is a drag.
const DRAG_PX: f32 = 3.0;

#[derive(Clone)]
struct Timeline {
    api: Arc<Pimble>,
    host: Host,
    metanode: Addr,
    /// The calendar it reads and writes in: the one its settings name, or
    /// the Gregorian.
    cal: Signal<Rc<Calendar>>,
    /// The other calendars it shows, in the order its settings name them,
    /// each with what is wrong with it when it cannot be shown.
    also: Signal<Vec<Rc<Calendar>>>,
    settings: Signal<Settings>,
    /// Why the calendar named is not the one in use, when it is not.
    cal_note: Signal<Option<String>>,
    /// The settings strip is open, and the calendars of the store it offers.
    settings_open: Signal<bool>,
    calendars: Signal<Vec<(Addr, String)>>,
    placed: Signal<Placed>,
    loaded: Signal<bool>,
    view: Signal<View>,
    /// Whether the view came from somewhere (remembered, a gesture): until
    /// it has, the first read fits it to what is on the line.
    placed_view: Signal<bool>,
    /// The panel's width, read at each gesture.
    width: Signal<f64>,
    chosen: Signal<Option<Addr>>,
    renaming: Signal<Option<Addr>>,
    draft: Signal<String>,
    status: Signal<String>,
    root: Signal<Option<NodeHandle>>,
    area: Signal<Option<NodeHandle>>,
    field: Signal<Option<NodeHandle>>,
    /// A drag of the background: where it was pressed and the view then.
    pan: Signal<Option<(f32, View)>>,
    /// The background was dragged since it was pressed: its click is no click.
    panned: Signal<bool>,
    /// A drag of an item (docs/TIMELINE_CONTRACT.md wave 3).
    drag: Signal<Option<Drag>>,
    /// The item a drag just let go of, and when: the click that ends the
    /// drag opens nothing.
    dropped: Signal<Option<(Addr, std::time::Instant)>>,
    /// Bumped by every change of view, so remembering it waits for a pause.
    remembering: Signal<u64>,
}

impl Timeline {
    async fn read(&self) -> Option<Forest> {
        match self.api.metanode_source(self.metanode).await {
            Ok(forest) => {
                let (cals, fields) = untracked(|| (self.cals(), self.settings.get().fields));
                let refs: Vec<&Calendar> = cals.iter().map(|c| c.as_ref()).collect();
                let placed = place(&refs, &fields, &forest.entries, entry_label);
                if let Some(c) = untracked(|| self.chosen.get()) {
                    if untracked(|| self.renaming.get()) != Some(c) && !placed.items.iter().any(|i| i.addr == c) {
                        self.choose(None);
                    }
                }
                if untracked(|| self.placed.get()) != placed {
                    self.placed.set(placed);
                }
                if untracked(|| self.drag.get()).is_some_and(|d| d.done) {
                    self.drag.set(None);
                }
                self.loaded.set(true);
                if !untracked(|| self.placed_view.get()) {
                    let t = self.clone();
                    let _ = set_timeout(0, move || t.fit());
                }
                Some(forest)
            }
            Err(e) => {
                self.say(e.sentence());
                None
            }
        }
    }

    /// Every calendar it reads in: its own first, then the others it shows.
    fn cals(&self) -> Vec<Rc<Calendar>> {
        let mut out = vec![self.cal.get()];
        out.extend(self.also.get());
        out
    }

    /// The calendar `item` reads in.
    fn cal_of(&self, item: &Item) -> Rc<Calendar> {
        untracked(|| self.cals()).get(item.cal).cloned().unwrap_or_else(|| untracked(|| self.cal.get()))
    }

    /// The calendar `named` names, or why it cannot be used.
    async fn calendar_named(&self, named: CalRef) -> Result<Calendar, String> {
        let CalRef::Node(addr) = named else { return Ok(Calendar::gregorian()) };
        match self.api.doc(addr).await {
            Ok(doc) => {
                let title = doc.fields().map(|f| f.title).unwrap_or_default();
                match doc.data_json().get(CALENDAR_VIEWER).map(Calendar::from_json) {
                    Some(Ok(cal)) => Ok(cal),
                    Some(Err(why)) => Err(format!("\u{201c}{title}\u{201d} can't be used yet: {why}")),
                    None => Err(format!("\u{201c}{title}\u{201d} is not a calendar yet.")),
                }
            }
            Err(e) => Err(format!("A calendar this timeline names can't be read: {}", e.sentence())),
        }
    }

    /// Read the calendars the settings name (none: the Gregorian), then the
    /// line again in them.
    async fn load_calendar(&self) {
        let settings = untracked(|| self.settings.get());
        let (cal, mut note) = match self.calendar_named(CalRef::of(settings.calendar)).await {
            Ok(cal) => (cal, None),
            Err(why) => (Calendar::gregorian(), Some(format!("{why} Showing the Gregorian calendar meanwhile."))),
        };
        let mut also: Vec<Rc<Calendar>> = Vec::new();
        for named in settings.also {
            match self.calendar_named(named).await {
                Ok(c) => also.push(Rc::new(c)),
                Err(why) => {
                    note.get_or_insert_with(String::new);
                    if let Some(n) = note.as_mut() {
                        if !n.is_empty() {
                            n.push(' ');
                        }
                        n.push_str(&format!("{why} It is not shown."));
                    }
                }
            }
        }
        if *untracked(|| self.cal.get()) != cal {
            self.cal.set(Rc::new(cal));
        }
        if untracked(|| self.also.get()) != also {
            self.also.set(also);
        }
        if untracked(|| self.cal_note.get()) != note {
            self.cal_note.set(note);
        }
    }

    /// The calendars of every store open here (the timeline's own store
    /// first, the others named after their store): what its settings offer.
    async fn find_calendars(&self) {
        let Ok(stores) = self.api.stores().await else { return };
        let mut found: Vec<(bool, Addr, String)> = Vec::new();
        for store in stores {
            let here = store.id == self.metanode.store;
            let Ok(all) = self.api.walk(&store).await else { continue };
            for w in all.into_iter().filter(|w| w.entry.metadata.metanode.as_ref().is_some_and(|m| m.viewer == CALENDAR_VIEWER)) {
                let name = entry_label(&w.entry);
                found.push((!here, w.addr, if here { name } else { format!("{name} ({})", store.name) }));
            }
        }
        found.sort_by(|a, b| (a.0, a.2.to_lowercase()).cmp(&(b.0, b.2.to_lowercase())));
        self.calendars.set(found.into_iter().map(|(_, a, n)| (a, n)).collect());
    }

    /// Show `named` under the timeline's own calendar too, or stop showing it.
    fn toggle_also(&self, named: CalRef) {
        let mut also = untracked(|| self.settings.get().also);
        match also.iter().position(|c| *c == named) {
            Some(i) => {
                also.remove(i);
            }
            None => also.push(named),
        }
        let value = (!also.is_empty()).then(|| serde_json::Value::Array(also.into_iter().map(CalRef::json).collect()));
        let t = self.clone();
        spawn_local(async move {
            if let Err(e) = set_setting(&t.api, t.metanode, VIEWER, "also", value).await {
                t.say(e.sentence());
            }
        });
    }

    fn set_calendar(&self, calendar: Option<Addr>) {
        let value = calendar.map(|a| serde_json::Value::String(PimbleUrl::node(a.store, a.node).to_string()));
        let t = self.clone();
        spawn_local(async move {
            if let Err(e) = set_setting(&t.api, t.metanode, VIEWER, "calendar", value).await {
                t.say(e.sentence());
            }
        });
    }

    fn set_field_name(&self, key: &'static str, name: String) {
        let name = name.trim().to_string();
        let t = self.clone();
        spawn_local(async move {
            let value = (!name.is_empty()).then(|| serde_json::Value::String(name));
            if let Err(e) = set_setting(&t.api, t.metanode, VIEWER, key, value).await {
                t.say(e.sentence());
            }
        });
    }

    /// A new calendar beside the timeline, started from `template`, and
    /// the timeline set to read in it; it opens beside to be made up.
    fn new_calendar(&self, template: Calendar) {
        let t = self.clone();
        spawn_local(async move {
            let made = async {
                let parent = match t.api.node(t.metanode).await?.parent_id {
                    Some(p) => Addr::new(t.metanode.store, p),
                    None => t.metanode,
                };
                let place = if parent == t.metanode { Place::Last } else { Place::After(t.metanode.node) };
                let init = pimble_api::recipes::document(&template.name, None)?;
                let made = t.api.create(parent, place, init).await?;
                let json = serde_json::to_value(&template).unwrap_or_default();
                t.api
                    .edit(made, move |doc, now| -> Result<(), ApiError> {
                        doc.set_title(&template.name, now)?;
                        doc.set_custom(custom_keys::EXPLICIT_TITLE, &serde_json::Value::Bool(true), now)?;
                        doc.set_custom(custom_keys::ICON, &serde_json::Value::String("calendar".into()), now)?;
                        doc.set_metanode_viewer(Some(CALENDAR_VIEWER), now)?;
                        doc.set_data(CALENDAR_VIEWER, &json)?;
                        Ok(())
                    })
                    .await?;
                Ok::<Addr, ApiError>(made)
            }
            .await;
            match made {
                Ok(made) => {
                    t.set_calendar(Some(made));
                    t.host.open_beside(made);
                    t.find_calendars().await;
                }
                Err(e) => t.say(e.sentence()),
            }
        });
    }
}
