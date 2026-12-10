//! What a person types into a cell, parsed by the column's type (docs/SHEETS_CONTRACT.md
//! section 3), and the text shown when a cell is edited again.
//!
//! Typed text that does not parse as its column's type is kept as typed
//! ([`Stored::Unparsed`]) and shows `#VALUE!` until it is fixed.

use chrono::NaiveDate;
use pimble_core::typed;

use crate::model::{ColumnType, Stored};

/// Parse what was typed into a cell of a column of type `ty`.
///
/// `None` is a blank cell (nothing but whitespace was typed). `today` is the
/// caller's idea of today, so parsing is pure. `link` resolves the trimmed
/// text of a link column to the row or node it names (the caller knows the
/// choices); `None` from it makes the cell [`Stored::Unparsed`].
///
/// A formula column takes no typed input: this answers `None` for it, and
/// the caller handles text that starts with `=` (it turns the column into
/// that formula) before it gets here.
pub fn parse_input(ty: &ColumnType, text: &str, today: NaiveDate, link: &dyn Fn(&str) -> Option<Stored>) -> Option<Stored> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let unparsed = || Stored::Unparsed(text.to_string());
    match ty {
        ColumnType::Text => Some(Stored::Text(text.to_string())),
        ColumnType::Number | ColumnType::Money => Some(typed::number(text).map(Stored::Number).unwrap_or_else(unparsed)),
        ColumnType::Hours => Some(parse_hours(text).map(Stored::Number).unwrap_or_else(unparsed)),
        ColumnType::Date => Some(typed::date(text, today).map(|d| Stored::Date(d.format("%Y-%m-%d").to_string())).unwrap_or_else(unparsed)),
        ColumnType::RowLink { .. } | ColumnType::NodeLink { .. } => Some(link(text).unwrap_or_else(unparsed)),
        ColumnType::Formula { .. } => None,
    }
}

/// Leading ASCII digits and the rest.
fn split_digits(s: &str) -> (&str, &str) {
    let end = s.bytes().position(|b| !b.is_ascii_digit()).unwrap_or(s.len());
    s.split_at(end)
}

/// A decimal number (`1.5`, `.5`, `2`) that fills `s` exactly.
fn decimal(s: &str) -> Option<f64> {
    let (int, rest) = split_digits(s);
    let frac = match rest.strip_prefix('.') {
        Some(f) => {
            let (d, tail) = split_digits(f);
            if d.is_empty() || !tail.is_empty() {
                return None;
            }
            Some(d)
        }
        None if rest.is_empty() && !int.is_empty() => None,
        None => return None,
    };
    if int.is_empty() && frac.is_none() {
        return None;
    }
    format!("{}{}", if int.is_empty() { "0" } else { int }, frac.map(|f| format!(".{f}")).unwrap_or_default()).parse().ok()
}

/// `1:30`, `1.5`, `1.5h`, `90m`, `1h30`, `1h 30m`, as hours; a leading `-`
/// makes it negative (what [`hours_text`] writes for a negative amount).
fn parse_hours(text: &str) -> Option<f64> {
    let lower = text.to_lowercase();
    let t: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
    let (neg, t) = match t.strip_prefix('-').or_else(|| t.strip_prefix('\u{2212}')) {
        Some(r) => (true, r.to_string()),
        None => (false, t),
    };
    let minutes_ok = |m: &str| m.len() <= 2 && m.parse::<u32>().is_ok_and(|m| m < 60);
    let v = (|| {
        if let Some((h, m)) = t.split_once(':') {
            if !h.is_empty() && h.bytes().all(|b| b.is_ascii_digit()) && !m.is_empty() && m.bytes().all(|b| b.is_ascii_digit()) && minutes_ok(m) {
                return Some(h.parse::<f64>().ok()? + m.parse::<f64>().ok()? / 60.0);
            }
            return None;
        }
        if let Some(d) = decimal(t.strip_suffix('h').unwrap_or(&t)) {
            return Some(d);
        }
        if let Some(m) = t.strip_suffix('m') {
            if !m.is_empty() && m.bytes().all(|b| b.is_ascii_digit()) {
                return Some(m.parse::<f64>().ok()? / 60.0);
            }
        }
        // `1h30`, `1h30m`.
        let (h, rest) = split_digits(&t);
        let rest = rest.strip_prefix('h')?;
        let m = rest.strip_suffix('m').unwrap_or(rest);
        if h.is_empty() || m.is_empty() || !m.bytes().all(|b| b.is_ascii_digit()) || !minutes_ok(m) {
            return None;
        }
        Some(h.parse::<f64>().ok()? + m.parse::<f64>().ok()? / 60.0)
    })()?;
    Some(if neg { -v } else { v })
}

/// The text shown when a stored cell is edited again, so that typing it back
/// gives the same cell: numbers plain with up to ten decimals and no
/// grouping, dates ISO, hours as [`hours_text`], links through `label`, and
/// unparsed text as typed.
pub fn edit_text(stored: &Stored, ty: &ColumnType, label: &dyn Fn(&Stored) -> String) -> String {
    match stored {
        Stored::Text(s) | Stored::Unparsed(s) | Stored::Date(s) => s.clone(),
        Stored::Row(_) | Stored::Node(_) => label(stored),
        Stored::Number(n) => match ty {
            ColumnType::Hours => hours_text(*n),
            _ => plain_number(*n),
        },
    }
}

/// A number without grouping or exponent, to at most ten decimals.
fn plain_number(n: f64) -> String {
    if !n.is_finite() {
        return String::new();
    }
    let s = format!("{n:.10}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" || s.is_empty() {
        "0".to_string()
    } else {
        s.to_string()
    }
}

/// Hours as a person says them: `2h 30m`, `45m`, `3h`; negative with a
/// leading `-`. Rounded to the minute.
pub fn hours_text(hours: f64) -> String {
    if !hours.is_finite() {
        return String::new();
    }
    let total = (hours.abs() * 60.0).round() as u64;
    let (h, m) = (total / 60, total % 60);
    let body = match (h, m) {
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h {m}m"),
    };
    if hours < 0.0 && total > 0 {
        format!("-{body}")
    } else {
        body
    }
}
