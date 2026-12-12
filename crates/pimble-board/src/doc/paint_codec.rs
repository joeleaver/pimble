//! Paint operations between the model ([`crate::paint_ops`]) and yrs.

use super::*;

/// A paint operation as stored (see [`crate::paint_ops`]).
pub(crate) fn read_paint_op<T: ReadTxn>(txn: &T, id: &str, map: &MapRef) -> crate::paint_ops::RawPaintOp {
    use crate::paint_ops::{FillOp, MoveOp, PaintBody, PixelTransform, PixelsOp, Retouch, RetouchOp, Selection, StrokeOp};
    let kind = string_of(map.get(txn, KIND)).unwrap_or_default();
    let body = match kind.as_str() {
        "stroke" => {
            let (preset, settings, named) = read_brush(txn, map);
            let color = string_of(map.get(txn, paint_keys::COLOR))
                .as_deref()
                .and_then(Color::parse)
                .or(named.map(|p| p.color))
                .unwrap_or(Color::BLACK);
            let blend = crate::brush::StrokeBlend::parse(&string_of(map.get(txn, BLEND)).unwrap_or_default());
            let points = read_brush_points(txn, map);
            PaintBody::Stroke(Arc::new(StrokeOp { preset, settings, color, blend, points }))
        }
        "pixels" => {
            let rect = match map.get(txn, paint_keys::RECT) {
                Some(Out::Any(Any::Map(m))) => rect_of(&m),
                _ => None,
            };
            let blend = string_of(map.get(txn, BLEND)).as_deref().and_then(Blend::parse).filter(|b| *b != Blend::PassThrough).unwrap_or(Blend::Normal);
            // A malformed transform draws the picture where its rectangle
            // says (an older app does the same with any transform).
            let transform = match map.get(txn, paint_keys::TRANSFORM) {
                Some(Out::Any(Any::Array(items))) => {
                    let n: Vec<f32> = items.iter().filter_map(number).map(|v| v as f32).collect();
                    (n.len() == 6).then(|| PixelTransform::from_array([n[0], n[1], n[2], n[3], n[4], n[5]])).filter(|t| t.is_finite() && t.inverse().is_some())
                }
                _ => None,
            };
            match (string_of(map.get(txn, paint_keys::SRC)), rect) {
                (Some(src), Some(rect)) => PaintBody::Pixels(PixelsOp { src, rect, blend, transform }),
                _ => PaintBody::Other(kind.clone()),
            }
        }
        "fill" => {
            let seed = match map.get(txn, paint_keys::SEED) {
                Some(Out::Any(Any::Map(m))) => field(&m, "x").zip(field(&m, "y")).map(|(x, y)| Point::new(x, y)),
                _ => None,
            };
            let clip = match map.get(txn, paint_keys::CLIP) {
                Some(Out::Any(Any::Map(m))) => rect_of(&m),
                _ => None,
            };
            let color = string_of(map.get(txn, paint_keys::COLOR)).as_deref().and_then(Color::parse);
            match (seed, clip, color) {
                (Some(seed), Some(clip), Some(color)) => PaintBody::Fill(FillOp {
                    seed,
                    color,
                    tolerance: number_of(map.get(txn, paint_keys::TOLERANCE)).unwrap_or(0.0).clamp(0.0, 1.0),
                    clip,
                    contiguous: bool_of(map.get(txn, paint_keys::CONTIGUOUS)).unwrap_or(true),
                }),
                _ => PaintBody::Other(kind.clone()),
            }
        }
        "smudge" | "blur" => {
            let effect = Retouch::parse(&kind).unwrap_or(Retouch::Smudge);
            let (preset, settings, _) = read_brush(txn, map);
            let strength = number_of(map.get(txn, paint_keys::STRENGTH)).unwrap_or(crate::paint_ops::DEFAULT_STRENGTH).clamp(0.0, 1.0);
            let points = read_brush_points(txn, map);
            PaintBody::Retouch(Arc::new(RetouchOp { effect, preset, settings, strength, points }))
        }
        "move" => {
            let selection = match map.get(txn, paint_keys::SELECTION) {
                Some(Out::Any(Any::Map(m))) => match m.get("kind").and_then(any_str) {
                    Some("rect") => rect_of(&m).map(Selection::Rect),
                    Some("lasso") => match m.get("points") {
                        Some(Any::Array(items)) => {
                            let n: Vec<f32> = items.iter().filter_map(number).map(|v| v as f32).collect();
                            Some(Selection::Lasso(n.chunks_exact(2).map(|c| Point::new(c[0], c[1])).collect()))
                        }
                        _ => None,
                    },
                    _ => None,
                },
                _ => None,
            };
            let transform = match map.get(txn, paint_keys::TRANSFORM) {
                Some(Out::Any(Any::Array(items))) => {
                    let n: Vec<f32> = items.iter().filter_map(number).map(|v| v as f32).collect();
                    // A malformed transform puts nothing down rather than
                    // something somewhere unknown.
                    (n.len() == 6).then(|| PixelTransform::from_array([n[0], n[1], n[2], n[3], n[4], n[5]])).filter(|t| t.is_finite())
                }
                _ => None,
            };
            match selection {
                Some(selection) => PaintBody::Move(MoveOp { selection, transform }),
                None => PaintBody::Other(kind.clone()),
            }
        }
        _ => PaintBody::Other(kind.clone()),
    };
    crate::paint_ops::RawPaintOp {
        id: id.to_string(),
        layer: string_of(map.get(txn, LAYER)).unwrap_or_default(),
        order: string_of(map.get(txn, ORDER)).unwrap_or_default(),
        body,
        author: author_of(map.get(txn, AUTHOR)),
        created_at: string_of(map.get(txn, CREATED_AT)).unwrap_or_default(),
    }
}

/// A stroke's (or smudge's, blur's) preset name and brush settings, read
/// over the named preset's, and that preset when this version has it.
fn read_brush<T: ReadTxn>(txn: &T, map: &MapRef) -> (String, crate::brush::BrushSettings, Option<&'static crate::brush::Preset>) {
    let preset = string_of(map.get(txn, paint_keys::PRESET)).unwrap_or_default();
    let named = crate::brush::preset(&preset);
    let base = named.map(|p| p.settings).unwrap_or_default();
    let brush = match map.get(txn, paint_keys::BRUSH) {
        Some(Out::Any(Any::Map(m))) => Some(m),
        _ => None,
    };
    let settings = crate::paint_ops::settings_from(base, |k| {
        let v = brush.as_ref()?.get(k)?;
        match v {
            Any::Array(items) => Some(items.iter().filter_map(number).map(|n| n as f32).collect()),
            other => number(other).map(|n| vec![n as f32]),
        }
    });
    (preset, settings, named)
}

fn read_brush_points<T: ReadTxn>(txn: &T, map: &MapRef) -> Vec<crate::brush::BrushPoint> {
    let mut points = Vec::new();
    if let Some(Out::YArray(array)) = map.get(txn, paint_keys::POINTS) {
        for chunk in array.iter(txn) {
            if let Out::Any(Any::Buffer(bytes)) = chunk {
                crate::paint_ops::unpack_brush_points(&bytes, &mut points);
            }
        }
    }
    points
}

fn write_brush(txn: &mut TransactionMut, map: &MapRef, preset: &str, settings: &crate::brush::BrushSettings, points: &[crate::brush::BrushPoint]) {
    use crate::paint_ops::{pack_brush_points, settings_fields, SettingValue};
    map.insert(txn, paint_keys::PRESET, preset.to_string());
    let mut brush = HashMap::new();
    for (k, v) in settings_fields(settings) {
        let any = match v {
            SettingValue::N(n) => Any::from(n as f64),
            SettingValue::Curve(c) => Any::Array(vec![Any::from(c.at0 as f64), Any::from(c.at1 as f64), Any::from(c.gamma as f64)].into()),
        };
        brush.insert(k.to_string(), any);
    }
    map.insert(txn, paint_keys::BRUSH, Any::Map(Arc::new(brush)));
    let array: ArrayRef = map.insert(txn, paint_keys::POINTS, ArrayPrelim::default());
    if !points.is_empty() {
        array.push_back(txn, Any::Buffer(pack_brush_points(points).into()));
    }
}

/// A selection as stored.
fn selection_any(s: &crate::paint_ops::Selection) -> Any {
    use crate::paint_ops::Selection;
    let mut m = HashMap::new();
    match s {
        Selection::Rect(r) => {
            m = rect_fields(&r.normalized());
            m.insert("kind".to_string(), Any::String("rect".into()));
        }
        Selection::Lasso(points) => {
            m.insert("kind".to_string(), Any::String("lasso".into()));
            let n: Vec<Any> = points.iter().flat_map(|p| [Any::from(p.x as f64), Any::from(p.y as f64)]).collect();
            m.insert("points".to_string(), Any::Array(n.into()));
        }
    }
    Any::Map(Arc::new(m))
}

pub(super) fn pixel_transform_any(t: &crate::paint_ops::PixelTransform) -> Any {
    Any::Array(t.to_array().iter().map(|v| Any::from(*v as f64)).collect::<Vec<_>>().into())
}

/// Write a paint operation's own keys into its (new) map.
pub(super) fn write_paint_op(txn: &mut TransactionMut, map: &MapRef, op: &crate::paint_ops::RawPaintOp) {
    use crate::paint_ops::PaintBody;
    map.insert(txn, LAYER, op.layer.clone());
    map.insert(txn, ORDER, op.order.clone());
    map.insert(txn, KIND, op.kind().to_string());
    match &op.body {
        PaintBody::Stroke(s) => {
            map.insert(txn, paint_keys::COLOR, s.color.to_hex());
            map.insert(txn, BLEND, s.blend.as_str());
            write_brush(txn, map, &s.preset, &s.settings, &s.points);
        }
        PaintBody::Pixels(p) => {
            map.insert(txn, paint_keys::SRC, p.src.clone());
            map.insert(txn, paint_keys::RECT, Any::Map(Arc::new(rect_fields(&p.rect))));
            if p.blend != Blend::Normal {
                map.insert(txn, BLEND, p.blend.as_str());
            }
            if let Some(t) = p.transform.filter(|t| !t.is_identity()) {
                map.insert(txn, paint_keys::TRANSFORM, pixel_transform_any(&t));
            }
        }
        PaintBody::Fill(f) => {
            let mut seed = HashMap::new();
            point_fields(&mut seed, "x", "y", f.seed);
            map.insert(txn, paint_keys::SEED, Any::Map(Arc::new(seed)));
            map.insert(txn, paint_keys::COLOR, f.color.to_hex());
            map.insert(txn, paint_keys::TOLERANCE, Any::from(f.tolerance as f64));
            map.insert(txn, paint_keys::CLIP, Any::Map(Arc::new(rect_fields(&f.clip.normalized()))));
            if !f.contiguous {
                map.insert(txn, paint_keys::CONTIGUOUS, false);
            }
        }
        PaintBody::Retouch(r) => {
            map.insert(txn, paint_keys::STRENGTH, Any::from(r.strength as f64));
            write_brush(txn, map, &r.preset, &r.settings, &r.points);
        }
        PaintBody::Move(m) => {
            map.insert(txn, paint_keys::SELECTION, selection_any(&m.selection));
            if let Some(t) = &m.transform {
                map.insert(txn, paint_keys::TRANSFORM, pixel_transform_any(t));
            }
        }
        PaintBody::Other(_) => {}
    }
    if let Some(author) = &op.author {
        map.insert(txn, AUTHOR, author_any(author));
    }
    map.insert(txn, CREATED_AT, op.created_at.clone());
}

/// The keys of a paint operation's map besides the element keys it shares
/// (`layer`, `order`, `kind`, `blend`, `author`, `created_at`).
pub(crate) mod paint_keys {
    pub const PRESET: &str = "preset";
    pub const COLOR: &str = "color";
    pub const BRUSH: &str = "brush";
    pub const POINTS: &str = "points";
    pub const SRC: &str = "src";
    pub const RECT: &str = "rect";
    pub const SEED: &str = "seed";
    pub const TOLERANCE: &str = "tolerance";
    pub const CLIP: &str = "clip";
    pub const CONTIGUOUS: &str = "contiguous";
    pub const STRENGTH: &str = "strength";
    pub const SELECTION: &str = "selection";
    pub const TRANSFORM: &str = "transform";
}
