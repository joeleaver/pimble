//! The part of the line shown (`View`): converting between moments and
//! pixels, zooming and panning within the scales a timeline allows, and
//! how finely a moment made at a zoom is given.

use crate::calendar::{Calendar, Precision};

/// How closely a moment made by a double-click on the line is given at
/// `scale` (pixels a second): to the minute when a day is wide, to the day
/// when a day is a few pixels, else to the month or the year.
pub fn precision_at(cal: &Calendar, scale: f64) -> Precision {
    let day = cal.seconds_in_day() as f64 * scale;
    if day >= 600.0 {
        Precision::Minute
    } else if day >= 6.0 {
        Precision::Day
    } else if day * 30.0 >= 24.0 {
        Precision::Month
    } else {
        Precision::Year
    }
}

/// What part of the line shows: the moment at the left edge and how many
/// pixels a second is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub start: i64,
    pub scale: f64,
}

/// The closest and farthest a timeline zooms: a second across 2000 px, and
/// 30 billion years across 1000.
pub const MAX_SCALE: f64 = 2000.0;
pub const MIN_SCALE: f64 = 1000.0 / (30.0e9 * 365.25 * 86_400.0);

impl View {
    /// Where `at` is, in pixels from the left edge.
    pub fn x(&self, at: i64) -> f64 {
        (at as i128 - self.start as i128) as f64 * self.scale
    }

    /// The moment at `x` pixels from the left edge.
    pub fn at(&self, x: f64) -> i64 {
        self.start.saturating_add((x / self.scale) as i64)
    }

    /// The view zoomed by `factor` around `x` pixels from the left edge.
    pub fn zoomed(&self, factor: f64, x: f64) -> View {
        let scale = (self.scale * factor).clamp(MIN_SCALE, MAX_SCALE);
        let pinned = self.at(x);
        View { start: pinned.saturating_sub((x / scale) as i64), scale }
    }

    /// The view moved by `dx` pixels (positive: later).
    pub fn panned(&self, dx: f64) -> View {
        View { start: self.start.saturating_add((dx / self.scale) as i64), ..*self }
    }

    /// A view showing `from..to` across `width` pixels: a margin on the
    /// left, and room on the right for the labels after the last moment.
    pub fn fit(from: i64, to: i64, width: f64) -> View {
        let (left, right) = (40.0, 220.0_f64.min(width * 0.4));
        let usable = (width - left - right).max(60.0);
        let span = (to as i128 - from as i128).max(3600) as f64;
        let scale = (usable / span).clamp(MIN_SCALE, MAX_SCALE);
        View { start: (from as i128 - (left / scale) as i128) as i64, scale }
    }
}
