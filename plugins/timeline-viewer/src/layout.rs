//! A timeline as data: which nodes are on the line and where, the lanes they
//! fall in, the rows they are packed into so nothing overlaps, and the ticks
//! of the axis at a zoom. Nothing here draws or writes.

use std::collections::HashMap;

use pimble_plugin_sdk::pimble_core::{NodeEntry, StoreAccess};
use pimble_plugin_sdk::prelude::{Addr, ForestEntry};

use crate::calendar::{Calendar, Moment, Precision, Said};

mod axis;
mod drag;
mod rows;
mod zoom;

pub use axis::{ticks, Tick};
pub use drag::{drag, Dragged, Grip};
pub use rows::{label_px, pack};
pub use zoom::{precision_at, View, MAX_SCALE, MIN_SCALE};

/// The fields a timeline reads by default (docs/TIMELINE_CONTRACT.md
/// decision 5): its start, then `date` when it has no start, and its end.
pub const START: &str = "start";
pub const DATE: &str = "date";
pub const END: &str = "end";

/// Which fields a timeline reads: its own setting, `start`, `date` and `end`
/// unless it says otherwise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fields {
    pub start: String,
    pub date: String,
    pub end: String,
}

impl Default for Fields {
    fn default() -> Self {
        Fields { start: START.into(), date: DATE.into(), end: END.into() }
    }
}

/// A node on the line.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub addr: Addr,
    pub label: String,
    pub color: Option<String>,
    pub background: Option<String>,
    pub start: i64,
    /// Where its span ends; `None` for a point (one moment, a day or finer).
    pub end: Option<i64>,
    /// When it is, as its calendar writes it: what a hover says.
    pub when: String,
    /// The lane it is in: a top node that has no moment of its own.
    pub lane: Option<Addr>,
    pub writable: bool,
    /// The field its start was read from (or its one moment's), and the moment.
    pub from: Source,
    /// The field its end was read from, when it has two moments.
    pub to: Option<Source>,
    /// Which of the timeline's calendars it reads in (0: its own; more when
    /// it shows several, docs/TIMELINE_CONTRACT.md wave 4).
    pub cal: usize,
    /// Its ends are only roughly where they are drawn ("c. 1066", "early
    /// 1400s"): drawn fading.
    pub soft: bool,
    /// Its two moments are written in one field ("412-415 AF").
    pub joined: bool,
    /// A rough date ("early 1400s", "spring of 412") that no moment is
    /// written for, so a drag cannot write it.
    pub rough: bool,
}

/// A moment of an item and the field it was read from: what a drag rewrites.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub field: String,
    pub moment: Moment,
    /// Written "c." (about).
    pub about: bool,
}

/// A node whose fields do not read as moments here: listed beside the line,
/// as typed, never guessed at.
#[derive(Debug, Clone, PartialEq)]
pub struct Unread {
    pub addr: Addr,
    pub label: String,
    /// What is wrong, in a sentence.
    pub why: String,
}

/// A lane: a top node of the source grouping the nodes under it.
#[derive(Debug, Clone, PartialEq)]
pub struct Lane {
    pub addr: Addr,
    pub label: String,
}

/// What a forest puts on the line.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Placed {
    pub items: Vec<Item>,
    pub lanes: Vec<Lane>,
    pub unread: Vec<Unread>,
}

fn field(node: &NodeEntry, name: &str) -> Option<String> {
    node.metadata.fields.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// "the Gregorian calendar", "the Gregorian calendar or the Kepler calendar".
fn called_all(cals: &[&Calendar]) -> String {
    let names: Vec<String> = cals.iter().map(|c| c.called()).collect();
    match names.len() {
        0 | 1 => names.into_iter().next().unwrap_or_default(),
        n => format!("{} or {}", names[..n - 1].join(", "), names[n - 1]),
    }
}

/// Where an item drawn from moments `from` (and `to`) starts and ends, each
/// `(moment, about)`: a point for one exact moment a day or finer, the span
/// of one given only to a month or a year, wider and soft for an "about".
/// `None` when it would end before it starts.
pub fn extent(cal: &Calendar, from: (Moment, bool), to: Option<(Moment, bool)>) -> Option<(i64, Option<i64>)> {
    let start = if from.1 { cal.about_span(from.0).0 } else { from.0.at };
    let end = match to {
        Some((e, about)) => {
            if cal.end_of(e) <= from.0.at {
                return None;
            }
            Some(if about { cal.about_span(e).1 } else { cal.end_of(e) })
        }
        None if from.1 => Some(cal.about_span(from.0).1),
        None => (from.0.precision <= Precision::Month).then(|| cal.end_of(from.0)),
    };
    Some((start, end))
}

/// When an item is, as `cal` writes it.
fn when_of(cal: &Calendar, from: &Source, to: Option<&Source>, joined: bool) -> String {
    match to {
        Some(t) if joined => format!("{}{}", if from.about { "c. " } else { "" }, cal.write_between(from.moment, t.moment)),
        Some(t) => format!("{} to {}", cal.write_about(from.moment, from.about), cal.write_about(t.moment, t.about)),
        None => cal.write_about(from.moment, from.about),
    }
}

/// What an item's fields say, put together in one calendar: `Err` with a
/// sentence when they cannot be.
struct Parts {
    from: Source,
    to: Option<Source>,
    start: i64,
    end: Option<i64>,
    when: String,
    soft: bool,
    joined: bool,
    rough: bool,
}

fn parts(cal: &Calendar, start: Option<(&str, &str, Said)>, end: Option<(&str, &str, Said)>) -> Result<Parts, String> {
    let too_much = |which: &str, text: &str| format!("Its {which} \u{201c}{text}\u{201d} is a span of its own, so it cannot have another field saying where it starts or ends.");
    let one = |field: &str, said: Said, text: &str| -> Result<Parts, String> {
        match said {
            Said::At { moment, about } => {
                let from = Source { field: field.to_string(), moment, about };
                let (start, end) = extent(cal, (moment, about), None).ok_or("It ends before it starts.")?;
                Ok(Parts { when: when_of(cal, &from, None, false), from, to: None, start, end, soft: about, joined: false, rough: false })
            }
            Said::Between { from: f, to: t, about } => {
                let from = Source { field: field.to_string(), moment: f, about };
                let to = Source { field: field.to_string(), moment: t, about };
                let (start, end) = extent(cal, (f, about), Some((t, about))).ok_or("It ends before it starts.")?;
                Ok(Parts { when: when_of(cal, &from, Some(&to), true), from, to: Some(to), start, end, soft: about, joined: true, rough: false })
            }
            Said::Rough { from, to, soft } => Ok(Parts {
                from: Source { field: field.to_string(), moment: Moment { at: from, precision: Precision::Year }, about: false },
                to: None,
                start: from,
                end: Some(to),
                when: text.to_string(),
                soft,
                joined: false,
                rough: true,
            }),
        }
    };
    match (start, end) {
        (Some((f, text, said)), None) | (None, Some((f, text, said))) => one(f, said, text),
        (Some((sf, st, s)), Some((ef, et, e))) => {
            let (Said::At { moment: sm, about: sa }, Said::At { moment: em, about: ea }) = (&s, &e) else {
                return Err(if matches!(s, Said::At { .. }) { too_much("end", et) } else { too_much("start", st) });
            };
            let from = Source { field: sf.to_string(), moment: *sm, about: *sa };
            let to = Source { field: ef.to_string(), moment: *em, about: *ea };
            let (start, end) = extent(cal, (*sm, *sa), Some((*em, *ea))).ok_or("It ends before it starts.")?;
            Ok(Parts { when: when_of(cal, &from, Some(&to), false), from, to: Some(to), start, end, soft: *sa || *ea, joined: false, rough: false })
        }
        (None, None) => Err(String::new()),
    }
}

/// The nodes of a forest on the line, read from `fields` in the first of
/// `cals` (the timeline's own calendar, then any others it shows) that reads
/// them, in the forest's order.
pub fn place(cals: &[&Calendar], fields: &Fields, entries: &[ForestEntry], label: impl Fn(&NodeEntry) -> String) -> Placed {
    // Whether a node has a moment field at all.
    let dated = |node: &NodeEntry| [&fields.start, &fields.date, &fields.end].iter().any(|f| field(node, f).is_some());
    let by_addr: HashMap<Addr, &ForestEntry> = entries.iter().map(|e| (e.addr, e)).collect();
    // A top with no moment of its own whose subtree has one is a lane.
    fn top_in(by_addr: &HashMap<Addr, &ForestEntry>, e: &ForestEntry) -> Addr {
        let mut at = e;
        while let Some(p) = at.parent.and_then(|p| by_addr.get(&p).copied()) {
            at = p;
        }
        at.addr
    }
    let top_of = |e: &ForestEntry| top_in(&by_addr, e);
    let mut lanes: Vec<Lane> = Vec::new();
    for e in entries.iter().filter(|e| e.parent.is_none() && !e.found && !dated(&e.node)) {
        let has_dated = entries.iter().any(|d| d.addr != e.addr && dated(&d.node) && top_of(d) == e.addr);
        if has_dated {
            lanes.push(Lane { addr: e.addr, label: label(&e.node) });
        }
    }
    let Some(main) = cals.first() else { return Placed::default() };
    let mut placed = Placed { lanes, ..Placed::default() };
    for e in entries {
        if !dated(&e.node) {
            continue;
        }
        let name = label(&e.node);
        let unread = |why: String| Unread { addr: e.addr, label: name.clone(), why };
        let start_field = if field(&e.node, &fields.start).is_some() { &fields.start } else { &fields.date };
        let start_text = field(&e.node, start_field);
        let end_text = field(&e.node, &fields.end);
        // The first calendar that reads every field there is.
        let found = cals.iter().enumerate().find_map(|(ci, cal)| {
            let s = match &start_text {
                Some(t) => Some((start_field.as_str(), t.as_str(), cal.read_said(t)?)),
                None => None,
            };
            let en = match &end_text {
                Some(t) => Some((fields.end.as_str(), t.as_str(), cal.read_said(t)?)),
                None => None,
            };
            Some((ci, s, en))
        });
        let Some((ci, s, en)) = found else {
            let bad = match (&start_text, &end_text) {
                (Some(t), _) if cals.iter().all(|c| c.read_said(t).is_none()) => ("start", t.clone()),
                (_, Some(t)) => ("end", t.clone()),
                (Some(t), None) => ("start", t.clone()),
                (None, None) => continue,
            };
            placed.unread.push(unread(format!("Its {} \u{201c}{}\u{201d} is not a date in {}.", bad.0, bad.1, called_all(cals))));
            continue;
        };
        let cal = cals[ci];
        let p = match parts(cal, s, en) {
            Ok(p) => p,
            Err(why) if why.is_empty() => continue,
            Err(why) => {
                placed.unread.push(unread(why));
                continue;
            }
        };
        // Read in another calendar: where that is in the timeline's own.
        let when = if ci == 0 {
            p.when
        } else {
            format!("{}, which is {} in {}", p.when, main.write(Moment { at: p.start, precision: p.from.moment.precision.max(Precision::Day) }), main.called())
        };
        let top = top_of(e);
        let lane = placed.lanes.iter().any(|l| l.addr == top).then_some(top);
        placed.items.push(Item {
            addr: e.addr,
            label: name,
            color: e.node.metadata.color().map(str::to_string),
            background: e.node.metadata.background().map(str::to_string),
            start: p.start,
            end: p.end,
            when,
            lane,
            writable: e.node.access_or(StoreAccess::Read).allows_write(),
            from: p.from,
            to: p.to,
            cal: ci,
            soft: p.soft,
            joined: p.joined,
            rough: p.rough,
        });
    }
    placed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g() -> Calendar {
        Calendar::gregorian()
    }

    fn labels(t: &[Tick]) -> Vec<String> {
        t.iter().map(|t| t.label.clone()).collect()
    }

    #[test]
    fn the_axis_steps_from_seconds_to_ages_as_it_zooms_out() {
        let c = g();
        let at = c.read("Oct 14 1066 09:00").unwrap().at;
        // A minute across 1000 px: ticks every 15 seconds (5 would be closer than TICK_PX).
        let (t, ctx) = ticks(&c, View { start: at, scale: 1000.0 / 60.0 }, 1000.0);
        assert!(labels(&t).contains(&"09:00:15".to_string()), "{:?}", labels(&t));
        assert_eq!(ctx.first().map(|c| c.label.as_str()), Some("Oct 14, 1066"));
        // A month across 1000 px: weeks, on Mondays (the line's day 0, 1 January
        // AD 1, is a Monday); a week across 1000 px: days.
        let (t, ctx) = ticks(&c, View { start: c.read("Oct 1 1066").unwrap().at, scale: 1000.0 / (31.0 * 86_400.0) }, 1000.0);
        assert_eq!(labels(&t), ["Oct 1", "Oct 8", "Oct 15", "Oct 22", "Oct 29"]);
        let (days, _) = ticks(&c, View { start: c.read("Oct 10 1066").unwrap().at, scale: 1000.0 / (7.0 * 86_400.0) }, 1000.0);
        assert!(labels(&days).contains(&"Oct 14".to_string()), "{:?}", labels(&days));
        assert_eq!(ctx.first().map(|c| c.label.as_str()), Some("Oct 1066"));
        // Ten years: months or years.
        let (t, _) = ticks(&c, View { start: c.read("1060").unwrap().at, scale: 1000.0 / (10.0 * 365.25 * 86_400.0) }, 1000.0);
        assert!(labels(&t).iter().any(|l| l == "1066" || l == "Jan"), "{:?}", labels(&t));
        // Across BC and AD, by centuries: round numbers in each era, no year 0.
        let (t, _) = ticks(&c, View { start: c.read("500 BC").unwrap().at, scale: 1000.0 / (1000.0 * 365.25 * 86_400.0) }, 1000.0);
        let l = labels(&t);
        assert!(l.contains(&"200 BC".to_string()) && l.contains(&"200".to_string()), "{l:?}");
        assert!(!l.iter().any(|x| x == "0" || x == "0 BC"), "{l:?}");
        assert!(l.contains(&"1".to_string()), "AD 1 is marked: {l:?}");
        // Deep time: millions of years, and the ticks are still few.
        let (t, _) = ticks(&c, View { start: -c.read("2026").unwrap().at * 1000, scale: 1000.0 / (5.0e6 * 365.25 * 86_400.0) }, 1000.0);
        assert!(!t.is_empty() && t.len() < 30, "{}", t.len());
    }

    #[test]
    fn zooming_keeps_the_moment_under_the_pointer_in_place() {
        let v = View { start: 1_000_000, scale: 0.01 };
        let under = v.at(300.0);
        let z = v.zoomed(2.0, 300.0);
        assert!((z.at(300.0) - under).abs() <= 1, "{} vs {under}", z.at(300.0));
        assert!((z.scale - 0.02).abs() < 1e-12);
        let fit = View::fit(0, 86_400 * 10, 1000.0);
        assert!(fit.x(0) > 0.0 && fit.x(86_400 * 10) < 1000.0);
    }

    #[test]
    fn rows_are_packed_so_nothing_overlaps() {
        use pimble_plugin_sdk::pimble_core::{NodeId, StoreId};
        let store = StoreId::new();
        let item = |start: i64, end: Option<i64>, label: &str| Item {
            addr: Addr::new(store, NodeId::new()),
            label: label.into(),
            color: None,
            background: None,
            start,
            end,
            when: String::new(),
            lane: None,
            writable: true,
            from: Source { field: START.into(), moment: Moment { at: start, precision: Precision::Second }, about: false },
            to: None,
            cal: 0,
            soft: false,
            joined: false,
            rough: false,
        };
        let view = View { start: 0, scale: 1.0 };
        let items = vec![item(0, Some(500), "a"), item(100, Some(200), "b"), item(600, None, "c"), item(150, None, "d")];
        let (rows, counts) = pack(&items, view);
        assert_eq!(rows[&items[0].addr], 0);
        assert_eq!(rows[&items[1].addr], 1, "b overlaps a");
        assert_eq!(rows[&items[2].addr], 0, "c starts after a ends");
        assert_eq!(rows[&items[3].addr], 2, "d's label overlaps b's");
        assert_eq!(counts[&None], 3);
    }

    /// The one item `fields` put on the line.
    fn placed(fields: &[(&str, &str)]) -> Item {
        use pimble_plugin_sdk::pimble_core::{Node, NodeId, StoreId};
        let mut node = Node::new("document");
        node.metadata.fields = fields.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let entry = ForestEntry { addr: Addr::new(StoreId::new(), NodeId::new()), node: node.entry(), parent: None, children: vec![], child_count: 0, depth: 1, found: false };
        let p = place(&[&g()], &Fields::default(), &[entry], |n| n.metadata.title.clone());
        assert!(p.unread.is_empty(), "{:?}", p.unread);
        p.items.into_iter().next().unwrap()
    }

    #[test]
    fn a_drag_moves_moments_by_their_own_units_and_writes_them_as_typed() {
        let c = g();
        let day = 86_400;
        // A span of days moved by a day and a half lands two days later (the
        // nearest day), keeps its length, and writes both fields.
        let plan = placed(&[("start", "Oct 1 2026"), ("end", "Oct 20 2026")]);
        let d = drag(&c, &Fields::default(), &plan, Grip::Move, day * 3 / 2 + 3600 * 2).unwrap();
        assert_eq!(d.writes, [("start".to_string(), "Oct 3, 2026".to_string()), ("end".to_string(), "Oct 22, 2026".to_string())]);
        assert_eq!(d.end.unwrap() - d.start, plan.end.unwrap() - plan.start);
        // Its end edge moves only the end; dragged before the start it refuses.
        let d = drag(&c, &Fields::default(), &plan, Grip::End, -day * 4).unwrap();
        assert_eq!(d.writes, [("start".to_string(), "Oct 1, 2026".to_string()), ("end".to_string(), "Oct 16, 2026".to_string())]);
        assert_eq!(drag(&c, &Fields::default(), &plan, Grip::End, -day * 40).unwrap_err(), "It would end before it starts.");
        // A point in time moves to the minute when it was typed to the minute.
        let call = placed(&[("date", "Nov 3 2026 14:30")]);
        let d = drag(&c, &Fields::default(), &call, Grip::Move, 95).unwrap();
        assert_eq!(d.writes, [("date".to_string(), "Nov 3, 2026 14:32".to_string())]);
        assert_eq!(d.end, None);
        // A year moves by years, across BC and AD with no year 0.
        let reign = placed(&[("date", "2 BC")]);
        let d = drag(&c, &Fields::default(), &reign, Grip::Move, 365 * day * 2 + 3 * day).unwrap();
        assert_eq!(d.writes, [("date".to_string(), "1".to_string())]);
        // An end of a one-moment span (a month) splits it into a start and an end.
        let month = placed(&[("date", "Oct 1066")]);
        let d = drag(&c, &Fields::default(), &month, Grip::End, 31 * day * 2).unwrap();
        assert_eq!(d.writes, [("date".to_string(), "Oct 1066".to_string()), ("end".to_string(), "Dec 1066".to_string())]);
        assert_eq!(d.end, Some(c.read("Jan 1067").unwrap().at));
    }

    #[test]
    fn rounding_lands_on_the_nearest_start_of_a_unit() {
        let c = g();
        let at = c.read("Oct 14 1066 13:00").unwrap().at;
        assert_eq!(c.round(at, Precision::Day), c.read("Oct 15 1066").unwrap().at);
        assert_eq!(c.round(at, Precision::Month), c.read("Oct 1066").unwrap().at);
        assert_eq!(c.round(at, Precision::Year), c.read("1067").unwrap().at);
        assert_eq!(c.round(at + 29, Precision::Minute), at);
        assert_eq!(c.floor(at + 59, Precision::Minute), at);
    }

    #[test]
    fn rough_and_about_dates_are_drawn_soft_and_drag_as_written() {
        let c = g();
        let year = 365 * 86_400;
        // "c." stays when it moves.
        let about = placed(&[("date", "c. 1066")]);
        assert!(about.soft && !about.rough && about.end.is_some());
        let d = drag(&c, &Fields::default(), &about, Grip::Move, year * 4 + 86_400).unwrap();
        assert_eq!(d.writes, [("date".to_string(), "c. 1070".to_string())]);
        // Two moments in one field are written back into it.
        let war = placed(&[("date", "1939-1945")]);
        assert!(war.joined && !war.soft);
        assert_eq!(war.when, "1939\u{2013}1945");
        let d = drag(&c, &Fields::default(), &war, Grip::End, year).unwrap();
        assert_eq!(d.writes, [("date".to_string(), "1939\u{2013}1946".to_string())]);
        // A rough date is drawn, not dragged.
        let rough = placed(&[("date", "early 1400s")]);
        assert!(rough.rough && rough.soft);
        assert_eq!(drag(&c, &Fields::default(), &rough, Grip::Move, year).unwrap_err(), "\u{201c}early 1400s\u{201d} is a rough date: change it in its field to move it.");
    }

    #[test]
    fn a_date_that_does_not_read_in_the_timelines_calendar_reads_in_another_it_shows() {
        use pimble_plugin_sdk::pimble_core::{Node, NodeId, StoreId};
        let colony: Calendar = serde_json::from_value(serde_json::json!({
            "name": "Kepler", "day": { "hours": 26, "minutes": 60, "seconds": 60 },
            "year": [{ "month": "Day", "days": 412 }], "epoch": 63_000_000_000_i64,
            "eras": [{ "name": "After Founding", "short": "AF", "from": 0, "counts": "up" }]
        }))
        .unwrap();
        let entry = |date: &str| {
            let mut node = Node::new("document");
            node.metadata.title = date.into();
            node.metadata.fields = vec![("date".into(), date.into())];
            ForestEntry { addr: Addr::new(StoreId::new(), NodeId::new()), node: node.entry(), parent: None, children: vec![], child_count: 0, depth: 1, found: false }
        };
        let entries = [entry("Oct 14 1066"), entry("Day 214, 3088 AF"), entry("Stardate 41153")];
        let p = place(&[&g(), &colony], &Fields::default(), &entries, |n| n.metadata.title.clone());
        assert_eq!(p.items.iter().map(|i| i.cal).collect::<Vec<_>>(), [0, 1]);
        assert!(p.items[1].when.starts_with("Day 214, 3088 AF, which is "), "{}", p.items[1].when);
        assert!(p.items[1].when.ends_with("in the Gregorian calendar"), "{}", p.items[1].when);
        assert_eq!(p.unread[0].why, "Its start \u{201c}Stardate 41153\u{201d} is not a date in the Gregorian calendar or the Kepler calendar.");
    }
}
