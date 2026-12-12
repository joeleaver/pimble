//! An element's or layer's meaning (note and fields), and an element's
//! style, a board's scale and gradients, between the model and yrs.

use super::*;

pub(super) fn read_note<T: ReadTxn>(txn: &T, map: &MapRef) -> Option<String> {
    match map.get(txn, NOTE) {
        Some(Out::YText(t)) => Some(t.get_string(txn)),
        other => string_of(other),
    }
    .filter(|n| !n.trim().is_empty())
}

pub(super) fn read_fields<T: ReadTxn>(txn: &T, map: &MapRef) -> Vec<(String, String)> {
    let mut fields: Vec<(String, String)> = map
        .iter(txn)
        .filter_map(|(key, value)| {
            let name = key.strip_prefix(FIELD_PREFIX)?;
            let value = match value {
                Out::Any(Any::String(s)) => s.to_string(),
                Out::Any(Any::Number(n)) => n.to_string(),
                Out::Any(Any::Bool(b)) => b.to_string(),
                _ => return None,
            };
            Some((name.to_string(), value))
        })
        .collect();
    fields.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()).then(a.0.cmp(&b.0)));
    fields
}

pub(super) fn write_note(txn: &mut TransactionMut, map: &MapRef, note: &str) {
    let text = match map.get(txn, NOTE) {
        Some(Out::YText(t)) => t,
        _ => map.insert(txn, NOTE, TextPrelim::new("")),
    };
    edit_text(txn, &text, note);
}

pub(super) fn write_field(txn: &mut TransactionMut, map: &MapRef, name: &str, value: Option<&str>) -> Result<()> {
    let name = name.trim();
    if name.is_empty() {
        return Err(BoardError::Invalid("a field needs a name".into()));
    }
    // The name it already has, in whatever case it was first given.
    let existing = map
        .keys(txn)
        .filter_map(|k| k.strip_prefix(FIELD_PREFIX).map(str::to_string))
        .find(|n| n.eq_ignore_ascii_case(name));
    let key = format!("{FIELD_PREFIX}{}", existing.as_deref().unwrap_or(name));
    match value {
        Some(v) => {
            map.insert(txn, key.as_str(), v.to_string());
        }
        None => {
            map.remove(txn, &key);
        }
    }
    Ok(())
}

pub(super) fn copy_meaning(txn: &mut TransactionMut, map: &MapRef, note: Option<&str>, fields: &[(String, String)]) {
    if let Some(note) = note {
        map.insert(txn, NOTE, TextPrelim::new(note.to_string()));
    }
    for (name, value) in fields {
        map.insert(txn, format!("{FIELD_PREFIX}{name}"), value.clone());
    }
}

pub(super) fn read_style<T: ReadTxn>(txn: &T, m: &MapRef) -> Style {
    let s = |k: &str| string_of(m.get(txn, k));
    Style {
        stroke: s("stroke").and_then(|v| Color::parse(&v)),
        fill: s("fill").and_then(|v| Color::parse(&v)),
        width: number_of(m.get(txn, "width")),
        opacity: number_of(m.get(txn, "opacity")),
        font_size: number_of(m.get(txn, "font_size")),
        align: s("align").and_then(|v| Align::parse(&v)),
        shadow: bool_of(m.get(txn, "shadow")),
        arrow_heads: s("arrow_heads").and_then(|v| ArrowHeads::parse(&v)),
        dash: s("dash").and_then(|v| Dash::parse(&v)),
        cap: s("cap").and_then(|v| Cap::parse(&v)),
        join: s("join").and_then(|v| Join::parse(&v)),
        miter: number_of(m.get(txn, "miter")),
        dash_pattern: s("dash_pattern").and_then(|v| parse_dash_pattern(&v)),
        radius: number_of(m.get(txn, "radius")),
        sides: number_of(m.get(txn, "sides")).filter(|v| *v >= 0.0).map(|v| v.round() as u32),
        points: number_of(m.get(txn, "points")).filter(|v| *v >= 0.0).map(|v| v.round() as u32),
        inner: number_of(m.get(txn, "inner")),
        fill_gradient: gradient_of(m.get(txn, "fill_gradient")),
        stroke_gradient: gradient_of(m.get(txn, "stroke_gradient")),
        font: s("font").and_then(|v| FontFamily::parse(&v)),
        bold: bool_of(m.get(txn, "bold")),
        italic: bool_of(m.get(txn, "italic")),
        halo_color: s("halo_color").and_then(|v| Color::parse(&v)),
        halo_width: number_of(m.get(txn, "halo_width")),
        tracking: number_of(m.get(txn, "tracking")),
        along: s("along"),
        along_offset: number_of(m.get(txn, "along_offset")),
        along_side: s("along_side").and_then(|v| AlongSide::parse(&v)),
        tint: s("tint").and_then(|v| Color::parse(&v)),
        feather: number_of(m.get(txn, "feather")),
        dims: bool_of(m.get(txn, "dims")),
        area: bool_of(m.get(txn, "area")),
        dim_offset: number_of(m.get(txn, "dim_offset")),
    }
}

/// The stored scale (see the module doc): `None` when it names no unit this
/// version knows or no positive `per_unit`.
pub(super) fn scale_of(m: &HashMap<String, Any>) -> Option<crate::measure::Scale> {
    let unit = crate::measure::Unit::parse(m.get("unit").and_then(any_str)?)?;
    let per_unit = m.get("per_unit").and_then(number)?;
    let label = m.get("label").and_then(any_str).map(str::to_string);
    let precision = m.get("precision").and_then(number).filter(|p| p.is_finite() && *p >= 0.0).map(|p| p.round().min(64.0) as u8);
    let off = matches!(m.get("off"), Some(Any::Bool(true)));
    let scale = crate::measure::Scale { unit, per_unit, label, precision, off };
    scale.is_valid().then_some(scale)
}

pub(super) fn scale_any(s: &crate::measure::Scale) -> Any {
    let mut m: HashMap<String, Any> = HashMap::new();
    m.insert("unit".into(), Any::from(s.unit.as_str()));
    m.insert("per_unit".into(), Any::from(s.per_unit));
    if let Some(l) = &s.label {
        m.insert("label".into(), Any::from(l.as_str()));
    }
    if let Some(p) = s.precision {
        m.insert("precision".into(), Any::from(p as f64));
    }
    if s.off {
        m.insert("off".into(), Any::Bool(true));
    }
    Any::Map(Arc::new(m))
}

/// A gradient as stored: `{ type: "linear" | "radial", x1, y1, x2, y2,
/// stops: [{ offset, color }] }`, one value written whole. `None` when it
/// is not one (a kind this version does not know, no stops).
fn gradient_of(out: Option<Out>) -> Option<Gradient> {
    let Some(Out::Any(Any::Map(m))) = out else { return None };
    let kind = GradientKind::parse(m.get("type").and_then(any_str)?)?;
    let stops = match m.get("stops") {
        Some(Any::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Any::Map(s) => Some(GradientStop::new(field(s, "offset")?, Color::parse(s.get("color").and_then(any_str)?)?)),
                _ => None,
            })
            .collect::<Vec<_>>(),
        _ => return None,
    };
    if stops.is_empty() {
        return None;
    }
    Some(Gradient {
        kind,
        from: Point::new(field(&m, "x1").unwrap_or(0.0), field(&m, "y1").unwrap_or(0.0)),
        to: Point::new(field(&m, "x2").unwrap_or(1.0), field(&m, "y2").unwrap_or(0.0)),
        stops,
    })
}

pub(super) fn gradient_any(g: &Gradient) -> Any {
    let mut m: HashMap<String, Any> = HashMap::new();
    m.insert("type".into(), Any::from(g.kind.as_str()));
    for (k, v) in [("x1", g.from.x), ("y1", g.from.y), ("x2", g.to.x), ("y2", g.to.y)] {
        m.insert(k.into(), Any::from(v as f64));
    }
    let stops: Vec<Any> = g
        .stops
        .iter()
        .map(|s| {
            let mut sm: HashMap<String, Any> = HashMap::new();
            sm.insert("offset".into(), Any::from(s.offset as f64));
            sm.insert("color".into(), Any::from(s.color.to_hex()));
            Any::from(sm)
        })
        .collect();
    m.insert("stops".into(), Any::from(stops));
    Any::from(m)
}

pub(super) fn write_style(txn: &mut TransactionMut, m: &MapRef, style: &Style) {
    if let Some(c) = style.stroke {
        m.insert(txn, "stroke", c.to_hex());
    }
    if let Some(c) = style.fill {
        m.insert(txn, "fill", c.to_hex());
    }
    if let Some(v) = style.width {
        m.insert(txn, "width", v as f64);
    }
    if let Some(v) = style.opacity {
        m.insert(txn, "opacity", v as f64);
    }
    if let Some(v) = style.font_size {
        m.insert(txn, "font_size", v as f64);
    }
    if let Some(v) = style.align {
        m.insert(txn, "align", v.as_str());
    }
    if let Some(v) = style.shadow {
        m.insert(txn, "shadow", v);
    }
    if let Some(v) = style.arrow_heads {
        m.insert(txn, "arrow_heads", v.as_str());
    }
    if let Some(v) = style.dash {
        m.insert(txn, "dash", v.as_str());
    }
    if let Some(v) = style.cap {
        m.insert(txn, "cap", v.as_str());
    }
    if let Some(v) = style.join {
        m.insert(txn, "join", v.as_str());
    }
    if let Some(v) = style.miter {
        m.insert(txn, "miter", v as f64);
    }
    if let Some(v) = &style.dash_pattern {
        m.insert(txn, "dash_pattern", dash_pattern_text(v));
    }
    if let Some(v) = style.radius {
        m.insert(txn, "radius", v as f64);
    }
    if let Some(v) = style.sides {
        m.insert(txn, "sides", v as f64);
    }
    if let Some(v) = style.points {
        m.insert(txn, "points", v as f64);
    }
    if let Some(v) = style.inner {
        m.insert(txn, "inner", v as f64);
    }
    if let Some(g) = &style.fill_gradient {
        m.insert(txn, "fill_gradient", gradient_any(g));
        // The solid fallback an older app draws, unless a fill is given.
        if style.fill.is_none() {
            m.insert(txn, "fill", g.fallback().to_hex());
        }
    }
    if let Some(g) = &style.stroke_gradient {
        m.insert(txn, "stroke_gradient", gradient_any(g));
        if style.stroke.is_none() {
            m.insert(txn, "stroke", g.fallback().to_hex());
        }
    }
    // Map lettering (docs/DRAWING_WAVE6_CONTRACT.md section 4).
    if let Some(v) = style.font {
        m.insert(txn, "font", v.as_str());
    }
    if let Some(v) = style.bold {
        m.insert(txn, "bold", v);
    }
    if let Some(v) = style.italic {
        m.insert(txn, "italic", v);
    }
    if let Some(c) = style.halo_color {
        m.insert(txn, "halo_color", c.to_hex());
    }
    if let Some(v) = style.halo_width {
        m.insert(txn, "halo_width", v as f64);
    }
    if let Some(v) = style.tracking {
        m.insert(txn, "tracking", v as f64);
    }
    if let Some(v) = &style.along {
        m.insert(txn, "along", v.clone());
    }
    if let Some(v) = style.along_offset {
        m.insert(txn, "along_offset", v as f64);
    }
    if let Some(v) = style.along_side {
        m.insert(txn, "along_side", v.as_str());
    }
    if let Some(c) = style.tint {
        m.insert(txn, "tint", c.to_hex());
    }
    // Soft edges (docs/DRAWING_WAVE6_CONTRACT.md section 3).
    if let Some(v) = style.feather {
        m.insert(txn, "feather", v as f64);
    }
    // Measurements (docs/MEASURE_CONTRACT.md section 5).
    if let Some(v) = style.dims {
        m.insert(txn, "dims", v);
    }
    if let Some(v) = style.area {
        m.insert(txn, "area", v);
    }
    if let Some(v) = style.dim_offset {
        m.insert(txn, "dim_offset", v as f64);
    }
}
