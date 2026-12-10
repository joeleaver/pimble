//! What the person does on the line: dragging an item's moments, clicks on
//! an item or the background (opening, making a node), renaming, deleting,
//! and the timeline's keys.

use pimble_plugin_sdk::pimble_core::custom_keys;
use pimble_plugin_sdk::prelude::*;

use super::{axes_h, bands, Drag, Timeline, DRAG_PX};
use crate::calendar::Moment;
use crate::layout::{drag, precision_at, Grip, Item, View};

impl Timeline {
    /// A press on an item (`Grip::Move`) or an end of its bar: a drag once
    /// the pointer moves.
    pub(super) fn press_item(&self, addr: Addr, grip: Grip) {
        self.take_keyboard();
        let Some(item) = untracked(|| self.placed.with(|p| p.items.iter().find(|i| i.addr == addr).cloned())) else { return };
        if !item.writable {
            return;
        }
        self.choose(Some(addr));
        let c = rinch::core::get_click_context();
        self.drag.set(Some(Drag { item, grip, x0: c.mouse_x, live: false, result: None, click: None, done: false }));
    }

    /// The pointer moved over the line: a drag of an item, or of the background.
    pub(super) fn pointer_moved(&self) {
        let c = rinch::core::get_click_context();
        if let Some(d) = untracked(|| self.drag.get()).filter(|d| !d.done) {
            let dx = c.mouse_x - d.x0;
            if !d.live && dx.abs() < DRAG_PX {
                return;
            }
            let v = untracked(|| self.view.get());
            let (cal, fields) = (self.cal_of(&d.item), untracked(|| self.settings.get().fields));
            let result = drag(&cal, &fields, &d.item, d.grip, (f64::from(dx) / v.scale) as i64);
            let next = Drag { live: true, result: Some(result), ..d };
            if untracked(|| self.drag.get()).as_ref() != Some(&next) {
                self.drag.set(Some(next));
            }
            return;
        }
        let Some((x0, v0)) = untracked(|| self.pan.get()) else { return };
        if (c.mouse_x - x0).abs() >= DRAG_PX {
            self.panned.set(true);
        }
        self.set_view(v0.panned(f64::from(x0 - c.mouse_x)));
    }

    /// The pointer let go: a drag of an item writes where it went.
    pub(super) fn released(&self) {
        self.pan.set(None);
        let Some(d) = untracked(|| self.drag.get()).filter(|d| !d.done) else { return };
        if !d.live {
            self.drag.set(None);
            if let Some(in_place) = d.click {
                self.open_clicked(d.item.addr, in_place);
            }
            return;
        }
        self.dropped.set(Some((d.item.addr, std::time::Instant::now())));
        match d.result.clone() {
            Some(Ok(went)) if went.start != d.item.start || went.end != d.item.end => {
                self.drag.set(Some(Drag { done: true, ..d.clone() }));
                self.write_moments(d.item.addr, went.writes);
            }
            _ => self.drag.set(None),
        }
    }

    /// The pointer left the line: a drag in progress goes back.
    pub(super) fn left(&self) {
        self.pan.set(None);
        if untracked(|| self.drag.get()).is_some_and(|d| !d.done) {
            self.drag.set(None);
        }
    }

    /// One edit of `addr`'s moment fields, each `(field, as written)`.
    pub(super) fn write_moments(&self, addr: Addr, writes: Vec<(String, String)>) {
        let t = self.clone();
        spawn_local(async move {
            let edited = t
                .api
                .edit(addr, move |doc, now| -> Result<(), ApiError> {
                    for (field, value) in &writes {
                        doc.set_field(field, Some(value), now)?;
                    }
                    Ok(())
                })
                .await;
            if let Err(e) = edited {
                t.drag.set(None);
                t.say(e.sentence());
            }
        });
    }

    /// Alt+Left and Alt+Right: the chosen node a step of its own unit (a
    /// day, a year) earlier or later.
    pub(super) fn nudge(&self, addr: Addr, later: bool) {
        let Some(item) = untracked(|| self.placed.with(|p| p.items.iter().find(|i| i.addr == addr).cloned())) else { return };
        let (cal, fields) = (self.cal_of(&item), untracked(|| self.settings.get().fields));
        let m = item.from.moment;
        let step = cal.end_of(m) - m.at;
        match drag(&cal, &fields, &item, Grip::Move, if later { step } else { -step }) {
            Ok(went) => {
                self.say(went.when.clone());
                self.write_moments(addr, went.writes);
            }
            Err(e) => self.say(e),
        }
    }

    /// A click on the line's background; the second of a double-click makes a
    /// node at that moment, in the lane clicked, named in place.
    pub(super) fn click_background(&self) {
        if untracked(|| self.panned.get()) {
            self.panned.set(false);
            return;
        }
        if !clicked_again(self.metanode) {
            return;
        }
        let c = rinch::core::get_click_context();
        let (left, top) = untracked(|| self.area.get()).and_then(|a| a.bounding_rect()).map_or((0.0, 0.0), |b| (b.x, b.y));
        let v = untracked(|| self.view.get());
        let (cal, fields) = untracked(|| (self.cal.get(), self.settings.get().fields));
        let precision = precision_at(&cal, v.scale);
        let at = cal.floor(v.at(f64::from(c.mouse_x - left)), precision);
        let y = f64::from(c.mouse_y - top) - axes_h(untracked(|| self.also.with(Vec::len)));
        if y < 0.0 {
            return;
        }
        let bands = untracked(|| self.placed.with(|p| bands(p, v)));
        let lane = bands.lanes.iter().find(|(_, _, top, h)| y >= *top && y < top + h).and_then(|(lane, ..)| *lane);
        let field = (fields.date.clone(), cal.write(Moment { at, precision }));
        let t = self.clone();
        spawn_local(async move {
            let init = match pimble_api::recipes::document("", None) {
                Ok(init) => init,
                Err(e) => return t.say(e.sentence()),
            };
            let made = match t.api.create(lane.unwrap_or(t.metanode), Place::Last, init).await {
                Ok(made) => made,
                Err(e) => return t.say(e.sentence()),
            };
            let (name, value) = field;
            let dated = t.api.edit(made, move |doc, now| -> Result<(), ApiError> { doc.set_field(&name, Some(&value), now)?; Ok(()) }).await;
            if let Err(e) = dated {
                return t.say(e.sentence());
            }
            t.say("");
            t.choose(Some(made));
            t.start_rename(made, String::new());
        });
    }

    /// A click on an item: open beside, Ctrl in place, a second click renames.
    pub(super) fn click_item(&self, addr: Addr, modifiers: rinch::core::ModifierState) {
        // The click that ends a drag opens nothing, whether it comes before
        // the release is heard (the desktop) or after.
        if untracked(|| self.drag.get()).is_some_and(|d| d.item.addr == addr && d.live) {
            return;
        }
        if untracked(|| self.dropped.get()).is_some_and(|(a, at)| a == addr && at.elapsed() < std::time::Duration::from_millis(400)) {
            self.dropped.set(None);
            return;
        }
        let in_place = modifiers.ctrl || modifiers.meta;
        // Pressed and not yet let go: what the click does waits for the release.
        if let Some(d) = untracked(|| self.drag.get()).filter(|d| d.item.addr == addr && !d.done) {
            self.drag.set(Some(Drag { click: Some(in_place), ..d }));
            return;
        }
        self.open_clicked(addr, in_place);
    }

    /// What a click on an item does once it is known not to be a drag.
    pub(super) fn open_clicked(&self, addr: Addr, in_place: bool) {
        let again = clicked_again(addr);
        self.choose(Some(addr));
        if untracked(|| self.renaming.get()) == Some(addr) {
            return;
        }
        let Some(item) = untracked(|| self.placed.with(|p| p.items.iter().find(|i| i.addr == addr).cloned())) else { return };
        if again {
            if item.writable {
                self.start_rename(addr, item.label.clone());
            }
            return;
        }
        if in_place {
            self.host.open(addr);
        } else {
            self.host.open_beside(addr);
        }
        self.take_keyboard();
    }

    pub(super) fn start_rename(&self, addr: Addr, now: String) {
        self.draft.set(now);
        self.renaming.set(Some(addr));
    }

    pub(super) fn commit_rename(&self) {
        let Some(addr) = untracked(|| self.renaming.get()) else { return };
        let title = untracked(|| self.draft.get()).trim().to_string();
        self.renaming.set(None);
        self.take_keyboard();
        if title.is_empty() {
            return;
        }
        let t = self.clone();
        spawn_local(async move {
            let edited = t
                .api
                .edit(addr, move |doc, now| -> Result<(), ApiError> {
                    doc.set_title(&title, now)?;
                    doc.set_custom(custom_keys::EXPLICIT_TITLE, &serde_json::Value::Bool(true), now)?;
                    Ok(())
                })
                .await;
            if let Err(e) = edited {
                t.say(e.sentence());
            }
        });
    }

    pub(super) fn cancel_rename(&self) {
        self.renaming.set(None);
        self.take_keyboard();
    }

    pub(super) fn delete(&self, addr: Addr) {
        let t = self.clone();
        let label = untracked(|| self.placed.with(|p| p.items.iter().find(|i| i.addr == addr).map(|i| i.label.clone()))).unwrap_or_default();
        spawn_local(async move {
            if let Err(e) = t.api.can_delete(&[addr]).await {
                return t.say(e.sentence());
            }
            match t.api.delete(addr).await {
                Ok(()) => {
                    t.choose(None);
                    t.say(format!("Deleted \u{201c}{label}\u{201d}. View > Recently Deleted puts it back."));
                }
                Err(e) => t.say(e.sentence()),
            }
        });
    }

    /// Bring `addr` into view when it is off the panel.
    pub(super) fn show(&self, addr: Addr) {
        let Some(item) = untracked(|| self.placed.with(|p| p.items.iter().find(|i| i.addr == addr).cloned())) else { return };
        let (_, w) = self.measure();
        let v = untracked(|| self.view.get());
        let x = v.x(item.start);
        if x < 20.0 || x > w - 60.0 {
            self.set_view(View { start: item.start.saturating_sub((w / 3.0 / v.scale) as i64), ..v });
        }
    }

    /// The timeline's keys. Answers whether it took the key.
    pub(super) fn key(&self, key: &KeyEventData) -> bool {
        if untracked(|| self.renaming.get()).is_some() {
            return false;
        }
        let (_, w) = self.measure();
        let chosen = untracked(|| self.chosen.get());
        let mut order: Vec<Item> = untracked(|| self.placed.with(|p| p.items.clone()));
        order.sort_by_key(|i| i.start);
        let at = chosen.and_then(|c| order.iter().position(|i| i.addr == c));
        let writable = at.is_some_and(|i| order[i].writable);
        match key.key.as_str() {
            "ArrowLeft" | "ArrowRight" if key.alt => {
                let Some(c) = chosen.filter(|_| writable) else { return false };
                self.nudge(c, key.key == "ArrowRight");
            }
            "ArrowLeft" => self.pan_by(-w / if key.shift { 1.5 } else { 6.0 }),
            "ArrowRight" => self.pan_by(w / if key.shift { 1.5 } else { 6.0 }),
            "+" | "=" => self.zoom(1.6, None),
            "-" | "_" => self.zoom(1.0 / 1.6, None),
            "0" => self.fit(),
            "t" | "T" => self.today(),
            "ArrowDown" | "ArrowUp" => {
                let next = match (at, key.key.as_str()) {
                    (None, _) => order.first(),
                    (Some(i), "ArrowDown") => order.get(i + 1).or(order.get(i)),
                    (Some(i), _) => order.get(i.saturating_sub(1)),
                };
                if let Some(next) = next.map(|i| i.addr) {
                    self.choose(Some(next));
                    self.show(next);
                }
            }
            "Enter" => {
                let Some(c) = chosen else { return false };
                if key.ctrl || key.meta {
                    self.host.open(c);
                } else {
                    self.host.open_beside(c);
                }
            }
            "F2" if writable => {
                if let Some(i) = at {
                    self.start_rename(order[i].addr, order[i].label.clone());
                }
            }
            "Delete" if writable => {
                if let Some(c) = chosen {
                    self.delete(c);
                }
            }
            "Escape" if chosen.is_some() => self.choose(None),
            _ => return false,
        }
        true
    }
}
