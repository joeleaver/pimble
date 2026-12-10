//! What an element is and who made it, shown on hover.

use super::*;

// ── Attribution ─────────────────────────────────────────────────────────────

/// What an element is called in its attribution (contract section 6).
pub(in crate::boards) fn kind_label(e: &pimble_board::Element) -> String {
    match &e.raw.kind {
        Kind::Picture => "Picture".to_string(),
        Kind::Pen => "Drawing".to_string(),
        Kind::Highlighter => "Highlight".to_string(),
        Kind::Line => "Line".to_string(),
        Kind::Arrow => "Arrow".to_string(),
        Kind::Rect => "Rectangle".to_string(),
        Kind::Ellipse => "Ellipse".to_string(),
        Kind::Diamond => "Diamond".to_string(),
        Kind::Text => "Text".to_string(),
        Kind::Sticky => "Sticky note".to_string(),
        Kind::Step => format!("Step {}", e.step_number.unwrap_or(0)),
        Kind::Callout => "Callout".to_string(),
        Kind::Connector => "Connector".to_string(),
        Kind::Frame => "Frame".to_string(),
        Kind::Group => "Group".to_string(),
        Kind::Card => "Node card".to_string(),
        Kind::Spotlight => "Spotlight".to_string(),
        Kind::Path => "Path".to_string(),
        Kind::Polygon => "Polygon".to_string(),
        Kind::Star => "Star".to_string(),
        Kind::Scatter => "Scatter".to_string(),
        Kind::Dimension => "Dimension".to_string(),
        Kind::Other(k) => k.clone(),
    }
}

/// "2 hours ago", from an RFC 3339 stamp.
fn ago(stamp: &str) -> String {
    let Ok(t) = chrono::DateTime::parse_from_rfc3339(stamp) else { return String::new() };
    let secs = (chrono::Utc::now() - t.with_timezone(&chrono::Utc)).num_seconds().max(0);
    let plural = |n: i64, unit: &str| if n == 1 { format!("1 {unit} ago") } else { format!("{n} {unit}s ago") };
    match secs {
        0..=44 => "just now".to_string(),
        45..=3599 => plural((secs + 30) / 60, "minute"),
        3600..=86_399 => plural(secs / 3600, "hour"),
        86_400..=2_591_999 => plural(secs / 86_400, "day"),
        _ => t.format("%Y-%m-%d").to_string(),
    }
}

/// "Arrow, by Sam, 2 hours ago (changed by Joe, 5 minutes ago)".
pub(super) fn attribution(e: &pimble_board::Element) -> String {
    attribution_named(e, |_, stamped| stamped.to_string())
}

/// [`attribution`], each person named by `named(id, stamped name)`: the
/// name they go by in the board's share now.
fn attribution_named(e: &pimble_board::Element, named: impl Fn(&str, &str) -> String) -> String {
    let by = match &e.raw.author {
        Some(a) => format!("by {}", named(&a.id, &a.name)),
        None => "before sign-in".to_string(),
    };
    let mut out = format!("{}, {by}, {}", kind_label(e), ago(&e.raw.created_at));
    if let (Some(who), Some(when)) = (&e.raw.edited_by, &e.raw.edited_at) {
        let same = e.raw.author.as_ref().is_some_and(|a| a.id == who.id);
        if *when != e.raw.created_at && !(same && ago(when) == ago(&e.raw.created_at)) {
            out.push_str(&format!(" (changed by {}, {})", named(&who.id, &who.name), ago(when)));
        }
    }
    out
}

/// The pointer rests over the board: on a board with two or more authors,
/// the element under it says who made it (contract section 6: attribution
/// shows only when it says something).
pub(super) fn hover_attribution(store: AppStore, pane: PaneId, px: f32, py: f32) {
    let scale = scale_of(pane);
    let ui = store.pane(pane).board_ui;
    let names = with_session(pane, |s| crate::shares::Names::of(store, s.store_id, s.node_id));
    let tip = with_session(pane, |s| {
        if s.snapshot().authors().len() < 2 || s.text.is_some() {
            return None;
        }
        let p = s.view.screen_to_board(px, py);
        let e = hit_at(s, p)?;
        let text = match &names {
            Some(names) => attribution_named(e, |id, stamped| names.named(id, stamped)),
            None => attribution(e),
        };
        Some((px / scale + 14.0, py / scale + 16.0, text))
    })
    .flatten();
    ui.tip.set_if_changed(tip);
}
