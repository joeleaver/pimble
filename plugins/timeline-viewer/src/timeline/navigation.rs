//! Moving about the line: the view (fit, today, zoom, pan, the wheel), the
//! status line, choosing an item and taking the keyboard.

use pimble_plugin_sdk::prelude::*;
use rinch::core::WheelEvent;

use super::Timeline;
use crate::calendar::Calendar;
use crate::layout::View;
use crate::view_json;

impl Timeline {
    pub(super) fn say(&self, line: impl Into<String>) {
        self.status.set(line.into());
    }

    /// The panel's left edge and width now, kept in `width`.
    pub(super) fn measure(&self) -> (f64, f64) {
        let bounds = untracked(|| self.area.get()).and_then(|a| a.bounding_rect());
        let (x, w) = bounds.map_or((0.0, 0.0), |b| (f64::from(b.x), f64::from(b.width)));
        let w = if w > 10.0 { w } else { untracked(|| self.width.get()) };
        if (untracked(|| self.width.get()) - w).abs() > 0.5 {
            self.width.set(w);
        }
        (x, w)
    }

    pub(super) fn set_view(&self, view: View) {
        self.placed_view.set(true);
        if untracked(|| self.view.get()) == view {
            return;
        }
        self.view.set(view);
        // Remembered once the gestures pause.
        let n = untracked(|| self.remembering.get()) + 1;
        self.remembering.set(n);
        let t = self.clone();
        let _ = set_timeout(400, move || {
            if untracked(|| t.remembering.get()) == n {
                t.host.remember(view_json(untracked(|| t.view.get())));
            }
        });
    }

    /// Everything on the line across the panel; now when there is nothing.
    pub(super) fn fit(&self) {
        let (_, w) = self.measure();
        let placed = untracked(|| self.placed.get());
        let from = placed.items.iter().map(|i| i.start).min();
        let to = placed.items.iter().map(|i| i.end.unwrap_or(i.start)).max();
        let view = match (from, to) {
            (Some(a), Some(b)) => View::fit(a, b, w),
            _ => {
                let now = Calendar::now();
                View::fit(now - 15 * 86_400, now + 15 * 86_400, w)
            }
        };
        self.set_view(view);
    }

    pub(super) fn today(&self) {
        let (_, w) = self.measure();
        let v = untracked(|| self.view.get());
        self.set_view(View { start: Calendar::now().saturating_sub((w / 2.0 / v.scale) as i64), ..v });
    }

    /// Zoom by `factor` around `x` (the pointer), or around the chosen item
    /// when it is in view, or the middle.
    pub(super) fn zoom(&self, factor: f64, x: Option<f64>) {
        let (_, w) = self.measure();
        let v = untracked(|| self.view.get());
        let chosen_x = untracked(|| self.chosen.get())
            .and_then(|c| untracked(|| self.placed.with(|p| p.items.iter().find(|i| i.addr == c).map(|i| v.x(i.start)))))
            .filter(|x| (0.0..=w).contains(x));
        self.set_view(v.zoomed(factor, x.or(chosen_x).unwrap_or(w / 2.0)));
    }

    pub(super) fn pan_by(&self, dx: f64) {
        let v = untracked(|| self.view.get());
        self.set_view(v.panned(dx));
    }

    /// The wheel over the line: Ctrl (or a pinch) zooms around the pointer; a
    /// sideways swipe or Shift pans; a plain vertical wheel scrolls the rows.
    pub(super) fn wheel(&self, e: &WheelEvent) -> bool {
        let (left, _) = self.measure();
        if e.modifiers.ctrl || e.modifiers.meta {
            self.zoom((-f64::from(e.delta_y) * 0.0025).exp(), Some(f64::from(e.x) - left));
            return true;
        }
        let dx = if e.modifiers.shift { e.delta_y } else { e.delta_x };
        if dx.abs() > 0.0 && (e.modifiers.shift || e.delta_x.abs() >= e.delta_y.abs()) {
            self.pan_by(f64::from(dx));
            return true;
        }
        false
    }

    pub(super) fn choose(&self, chosen: Option<Addr>) {
        if untracked(|| self.chosen.get()) == chosen {
            return;
        }
        self.chosen.set(chosen);
        self.host.focus(chosen);
    }

    pub(super) fn take_keyboard(&self) {
        if let Some(root) = untracked(|| self.root.get()) {
            root.focus();
        }
    }
}
