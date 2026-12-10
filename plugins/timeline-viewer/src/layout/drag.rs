//! Dragging an item on the line: what a drag holds, and the moments it
//! leaves, each written to the precision it was typed with.

use super::{extent, when_of, Fields, Item, Source};
use crate::calendar::{Calendar, Moment};

/// What part of an item a drag holds: all of it, or an end of its span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grip {
    Move,
    Start,
    End,
}

/// An item as a drag leaves it: where it is drawn while dragging, and the
/// fields written when it is let go.
#[derive(Debug, Clone, PartialEq)]
pub struct Dragged {
    pub start: i64,
    pub end: Option<i64>,
    pub when: String,
    /// `(field, value)`, in the calendar's writing, each to the precision it
    /// was typed with.
    pub writes: Vec<(String, String)>,
}

/// `item` with what `grip` holds moved by `dt` seconds (docs/TIMELINE_CONTRACT.md
/// wave 3), in `cal`, the calendar it reads in. Every moment keeps its
/// precision and lands on the start of its unit nearest where it was
/// dragged: a year moves by years, a day by days; "c." stays, and two
/// moments in one field are written back into it. Moving a span moves both
/// ends by what its start moved, so it keeps its length. An end of a
/// one-moment span (a month, a year) splits it into a start and an `end`,
/// each the unit it was. A point has no ends to drag. `Err` with a sentence
/// when it would end before it starts, or for a rough date.
pub fn drag(cal: &Calendar, fields: &Fields, item: &Item, grip: Grip, dt: i64) -> Result<Dragged, String> {
    if item.rough {
        return Err(format!("\u{201c}{}\u{201d} is a rough date: change it in its field to move it.", item.when));
    }
    let shift = |m: Moment, dt: i64| Moment { at: cal.round(m.at.saturating_add(dt), m.precision), precision: m.precision };
    // A one-moment span's ends: its moment, a start and an end.
    let (from, to) = match (&item.to, grip) {
        (None, Grip::Start | Grip::End) if item.end.is_some() => {
            let start_field = if item.from.field == fields.end { fields.start.clone() } else { item.from.field.clone() };
            (Source { field: start_field, ..item.from.clone() }, Some(Source { field: fields.end.clone(), ..item.from.clone() }))
        }
        _ => (item.from.clone(), item.to.clone()),
    };
    let (f, t) = match grip {
        Grip::Move => {
            let f = shift(from.moment, dt);
            let moved = f.at - from.moment.at;
            (f, to.as_ref().map(|t| shift(t.moment, moved)))
        }
        Grip::Start if to.is_some() => (shift(from.moment, dt), to.as_ref().map(|t| t.moment)),
        Grip::End if to.is_some() => (from.moment, to.as_ref().map(|t| shift(t.moment, dt))),
        Grip::Start | Grip::End => (from.moment, None),
    };
    let from = Source { moment: f, ..from };
    let to = to.zip(t).map(|(to, t)| Source { moment: t, ..to });
    let (start, end) = extent(cal, (from.moment, from.about), to.as_ref().map(|t| (t.moment, t.about))).ok_or_else(|| "It would end before it starts.".to_string())?;
    let when = when_of(cal, &from, to.as_ref(), item.joined);
    let writes = match &to {
        Some(_) if item.joined => vec![(from.field.clone(), when.clone())],
        Some(to) => vec![(from.field.clone(), cal.write_about(from.moment, from.about)), (to.field.clone(), cal.write_about(to.moment, to.about))],
        None => vec![(from.field.clone(), cal.write_about(from.moment, from.about))],
    };
    Ok(Dragged { start, end, when, writes })
}
