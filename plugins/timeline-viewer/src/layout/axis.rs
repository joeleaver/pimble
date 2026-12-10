//! The axis at a zoom: the steps a calendar's axis takes, and its ticks
//! with the larger units over them.

use super::View;
use crate::calendar::{Calendar, Date};

/// A step of the axis.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Unit {
    Seconds(i64),
    Days(i64),
    Months(i64),
    Years(i64),
}

/// A tick of the axis: where, and what it says.
#[derive(Debug, Clone, PartialEq)]
pub struct Tick {
    pub at: i64,
    pub label: String,
}

/// The closest two ticks are drawn.
pub const TICK_PX: f64 = 84.0;
const MAX_TICKS: usize = 400;

/// The steps a calendar's axis may take, smallest first, each with roughly
/// how many seconds it is.
fn units(cal: &Calendar) -> Vec<(Unit, f64)> {
    let (sm, sh, sd) = (cal.day.seconds_in_minute(), cal.day.seconds_in_hour(), cal.seconds_in_day());
    let mut out: Vec<(Unit, f64)> = Vec::new();
    for s in [1, 5, 15, 30] {
        out.push((Unit::Seconds(s), s as f64));
    }
    for m in [1, 5, 15, 30] {
        out.push((Unit::Seconds(m * sm), (m * sm) as f64));
    }
    for h in [1, 3, 6, 12] {
        if h < i64::from(cal.day.hours) {
            out.push((Unit::Seconds(h * sh), (h * sh) as f64));
        }
    }
    for d in [1, 2, 7, 14] {
        out.push((Unit::Days(d), (d * sd) as f64));
    }
    let year = (0..400).map(|y| cal.year_days(y)).sum::<i64>() as f64 / 400.0 * sd as f64;
    let months = cal.year.iter().enumerate().filter(|(i, _)| cal.is_month(*i)).count().max(1);
    if months > 1 {
        for m in [1, 3, 6] {
            if (m as usize) < months {
                out.push((Unit::Months(m), year / months as f64 * m as f64));
            }
        }
    }
    let mut n: i64 = 1;
    while n <= 10_000_000_000 {
        for k in [1, 2, 5] {
            out.push((Unit::Years(n * k), year * (n * k) as f64));
        }
        n *= 10;
    }
    out
}

/// The axis at `view` across `width` pixels: its ticks, and above them the
/// larger units they fall in (the month and year over days, the day over
/// hours), each at its start, the first one pinned to the left edge.
pub fn ticks(cal: &Calendar, view: View, width: f64) -> (Vec<Tick>, Vec<Tick>) {
    let (from, to) = (view.start, view.at(width));
    let unit = units(cal).into_iter().find(|(_, secs)| secs * view.scale >= TICK_PX).map(|(u, _)| u).unwrap_or(Unit::Years(10_000_000_000));
    let sd = cal.seconds_in_day();
    let mut ticks: Vec<Tick> = Vec::new();
    let mut context: Vec<Tick> = Vec::new();
    let push = |v: &mut Vec<Tick>, at: i64, label: String| {
        if at >= from - sd && at <= to && v.len() < MAX_TICKS {
            v.push(Tick { at, label });
        }
    };
    let first = cal.date_of(from);
    match unit {
        Unit::Seconds(step) => {
            let mut day = cal.moment_of(Date { second: 0, ..first });
            let with_seconds = step < cal.day.seconds_in_minute();
            while day <= to && ticks.len() < MAX_TICKS {
                let date = cal.date_of(day);
                push(&mut context, day.max(from), cal.day_label(date));
                // From the last step before the view, not from midnight.
                let mut s = ((from - day).max(0) / step - 1).max(0) * step;
                while s < sd && day + s <= to {
                    push(&mut ticks, day + s, cal.time_label(s, with_seconds));
                    s += step;
                }
                day += sd;
            }
        }
        Unit::Days(step) => {
            let first_day = (from - cal.epoch).div_euclid(sd);
            let mut d = first_day - first_day.rem_euclid(step);
            let mut month_seen: Option<(i64, usize)> = None;
            while cal.epoch + d * sd <= to && ticks.len() < MAX_TICKS {
                let at = cal.epoch + d * sd;
                let date = cal.date_of(at);
                if month_seen != Some((date.year, date.entry)) {
                    month_seen = Some((date.year, date.entry));
                    let start = cal.moment_of(Date { day: 1, second: 0, ..date });
                    push(&mut context, start.max(from), format!("{} {}", cal.entry_label(date.entry), cal.year_label(date.year)));
                }
                let label = if cal.is_month(date.entry) { format!("{} {}", cal.entry_label(date.entry), date.day) } else { cal.entry_label(date.entry) };
                push(&mut ticks, at, label);
                d += step;
            }
        }
        Unit::Months(step) => {
            let mut year = first.year;
            while cal.year_start(year) <= to && ticks.len() < MAX_TICKS {
                push(&mut context, cal.year_start(year).max(from), cal.year_label(year));
                let mut ordinal = 0;
                for entry in 0..cal.year.len() {
                    if !cal.is_month(entry) {
                        continue;
                    }
                    if ordinal % step == 0 {
                        push(&mut ticks, cal.moment_of(Date { year, entry, day: 1, second: 0 }), cal.entry_label(entry));
                    }
                    ordinal += 1;
                }
                year += 1;
            }
        }
        Unit::Years(step) => {
            let (y_from, y_to) = (first.year, cal.date_of(to).year);
            for era in &cal.eras {
                let lo = era.from.map_or(y_from, |f| f.max(y_from));
                let hi = era.to.map_or(y_to, |t| t.min(y_to));
                if lo > hi {
                    continue;
                }
                // The year an era would number 0, so ticks fall on round numbers in it.
                let zero = match era.counts {
                    crate::calendar::Counts::Up => era.from.unwrap_or(0) - 1,
                    crate::calendar::Counts::Down => era.to.unwrap_or(0) + 1,
                };
                // An era's first year is marked too (AD 1 after the BC
                // centuries), when it falls between round numbers.
                if let (crate::calendar::Counts::Up, Some(f)) = (era.counts, era.from) {
                    if step > 1 && f >= lo && f <= hi && (f - zero).rem_euclid(step) != 0 {
                        push(&mut ticks, cal.year_start(f), cal.year_label(f));
                    }
                }
                let mut y = lo + (zero - lo).rem_euclid(step);
                while y <= hi && ticks.len() < MAX_TICKS {
                    push(&mut ticks, cal.year_start(y), cal.year_label(y));
                    y += step;
                }
            }
            ticks.sort_by_key(|t| t.at);
        }
    }
    (ticks, context)
}
