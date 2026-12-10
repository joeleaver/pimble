//! Numbers and dates as a person types them: a sheet's cell
//! (docs/SHEETS_CONTRACT.md section 3) and a query metanode's field
//! condition (docs/QUERY_METANODES_CONTRACT.md section 3) read typing the
//! same way, through these.

use chrono::{Datelike, Duration, NaiveDate};

/// `1234.5`, `1,234.5`, `$1,234.50`, `-3`, `.5`. Strict: anything else is not
/// a number. Commas must group by three.
pub fn number(text: &str) -> Option<f64> {
    let t: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let mut rest = t.as_str();
    let mut negative = false;
    if let Some(r) = rest.strip_prefix('-').or_else(|| rest.strip_prefix('\u{2212}')) {
        negative = true;
        rest = r;
    }
    rest = rest.strip_prefix('$').unwrap_or(rest);
    if !negative {
        // `$-3` as well as `-$3`.
        if let Some(r) = rest.strip_prefix('-') {
            negative = true;
            rest = r;
        }
    }
    let (int, frac) = match rest.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (rest, None),
    };
    if let Some(f) = frac {
        if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
    }
    if int.contains(',') {
        let mut groups = int.split(',');
        let first = groups.next()?;
        if first.is_empty() || first.len() > 3 || !first.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        for g in groups {
            if g.len() != 3 || !g.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
        }
    } else if !int.bytes().all(|b| b.is_ascii_digit()) || (int.is_empty() && frac.is_none()) {
        return None;
    }
    let clean: String = format!("{}{}{}", if int.is_empty() { "0" } else { "" }, int.replace(',', ""), frac.map(|f| format!(".{f}")).unwrap_or_default());
    let v: f64 = clean.parse().ok()?;
    v.is_finite().then_some(if negative { -v } else { v })
}

fn month_of(word: &str) -> Option<u32> {
    let w = word.to_lowercase();
    const NAMES: [&str; 12] =
        ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];
    if w.len() < 3 {
        return None;
    }
    let i = NAMES.iter().position(|n| n.starts_with(&w) && (w.len() == 3 || n.len() >= w.len()))?;
    // "Sept" is common; any prefix of three or more letters is taken.
    Some(i as u32 + 1)
}

/// A day number, with an ordinal suffix allowed (`14th`).
fn day_of(word: &str) -> Option<u32> {
    let lower = word.to_lowercase();
    let w = ["st", "nd", "rd", "th"].iter().find_map(|s| lower.strip_suffix(s)).unwrap_or(&lower);
    if w.is_empty() || w.len() > 2 || !w.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    w.parse().ok()
}

fn year_of(word: &str) -> Option<i32> {
    if word.len() == 4 && word.bytes().all(|b| b.is_ascii_digit()) {
        word.parse().ok()
    } else {
        None
    }
}

/// `today`, `yesterday`, `tomorrow`, `2026-10-14`, `10/14`, `10/14/26`,
/// `10/14/2026`, `Oct 14`, `October 14`, `Oct 14 2026`, `14 Oct 2026`.
/// A date without a year is in `today`'s year.
pub fn date(text: &str, today: NaiveDate) -> Option<NaiveDate> {
    let t = text.trim().to_lowercase();
    match t.as_str() {
        "today" => return Some(today),
        "yesterday" => return today.checked_sub_signed(Duration::days(1)),
        "tomorrow" => return today.checked_add_signed(Duration::days(1)),
        _ => {}
    }
    let num = |s: &str| -> Option<u32> {
        (!s.is_empty() && s.len() <= 2 && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok()).flatten()
    };
    if t.contains('-') {
        let parts: Vec<&str> = t.split('-').collect();
        if let [y, m, d] = parts[..] {
            return NaiveDate::from_ymd_opt(year_of(y)?, num(m)?, num(d)?);
        }
        return None;
    }
    if t.contains('/') {
        let parts: Vec<&str> = t.split('/').collect();
        let (m, d, y) = match parts[..] {
            [m, d] => (m, d, None),
            [m, d, y] => (m, d, Some(y)),
            _ => return None,
        };
        let year = match y {
            None => today.year(),
            Some(y) if y.len() == 2 && y.bytes().all(|b| b.is_ascii_digit()) => 2000 + y.parse::<i32>().ok()?,
            Some(y) => year_of(y)?,
        };
        return NaiveDate::from_ymd_opt(year, num(m)?, num(d)?);
    }
    let words: Vec<&str> = t.split(|c: char| c.is_whitespace() || c == ',').filter(|w| !w.is_empty()).collect();
    let (month, day, year) = match words[..] {
        [a, b] => match month_of(a) {
            Some(m) => (m, day_of(b)?, None),
            None => (month_of(b)?, day_of(a)?, None),
        },
        [a, b, c] => match month_of(a) {
            Some(m) => (m, day_of(b)?, Some(year_of(c)?)),
            None => (month_of(b)?, day_of(a)?, Some(year_of(c)?)),
        },
        _ => return None,
    };
    NaiveDate::from_ymd_opt(year.unwrap_or(today.year()), month, day)
}
