//! Encoding helpers: ids, geometry and the small values written into yrs,
//! and the placement and transform arithmetic the writes share.

use super::*;

/// A random id for a layer or element: 64 random bits as hex. Ids only need
/// to be unique within one board.
pub fn new_id() -> String {
    let uuid = uuid::Uuid::new_v4();
    let bytes = uuid.as_bytes();
    // Skip the version and variant nibbles' bytes so every hex digit is random.
    let pick = [bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[7], bytes[9]];
    pick.iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) fn insert_layer(txn: &mut TransactionMut, layers: &MapRef, id: &str, name: &str, order_key: &str) {
    let layer: MapRef = layers.insert(txn, id.to_string(), MapPrelim::default());
    layer.insert(txn, NAME, TextPrelim::new(name.to_string()));
    layer.insert(txn, ORDER, order_key.to_string());
    layer.insert(txn, VISIBLE, true);
    layer.insert(txn, LOCKED, false);
    layer.insert(txn, OPACITY, 1.0f64);
}

/// Whether `geom` is the shape of geometry `kind` takes: a path takes a
/// path's, and only a path does; polygons and stars take a box.
pub(super) fn judge_geom(kind: &Kind, geom: &Geom) -> Result<()> {
    let ok = match (kind, geom) {
        (Kind::Path, g) => matches!(g, Geom::Path(_)),
        (_, Geom::Path(_)) => false,
        (Kind::Polygon | Kind::Star, g) => matches!(g, Geom::Rect(_)),
        (Kind::Dimension, g) => matches!(g, Geom::Segment { .. }),
        _ => true,
    };
    if ok {
        Ok(())
    } else {
        Err(BoardError::Invalid(format!("a {kind} does not take that geometry")))
    }
}

/// Which way [`BoardTxn::flip`] mirrors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FlipAxis {
    /// Left becomes right (about a vertical line).
    Horizontal,
    /// Top becomes bottom (about a horizontal line).
    Vertical,
}

pub(super) fn map_point(m: &Affine, p: Point) -> Point {
    let mut q = [tiny_skia::Point::from_xy(p.x, p.y)];
    m.map_points(&mut q);
    Point::new(q[0].x, q[0].y)
}

/// Degrees in (-180, 180].
pub(super) fn normalize_degrees(d: f32) -> f32 {
    let mut d = d % 360.0;
    if d <= -180.0 {
        d += 360.0;
    } else if d > 180.0 {
        d -= 360.0;
    }
    if d.abs() < 1e-4 {
        0.0
    } else {
        d
    }
}

/// `s` with its first letter in capitals (a sentence's start).
pub(super) fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// `t` adjusted so that an element whose pivot (the extent its rotation and
/// scale turn about) goes from `old` to `new` maps every point where it did
/// (Direct select writes it with a path's new geometry, so editing a point
/// of a turned or scaled path leaves the rest where it was).
pub fn repivot(t: &Transform, old: Rect, new: Rect) -> Transform {
    if t.is_identity() {
        return *t;
    }
    let (c, c2) = (old.center(), new.center());
    // t' = t + (c - c') + RS(c' - c), RS the rotation after the scale.
    let (dx, dy) = (c2.x - c.x, c2.y - c.y);
    let (sx, sy) = (dx * t.sx, dy * t.sy);
    let (sin, cos) = t.rot.to_radians().sin_cos();
    let (rx, ry) = (sx * cos - sy * sin, sx * sin + sy * cos);
    Transform { tx: t.tx - dx + rx, ty: t.ty - dy + ry, ..*t }
}

/// The order key for `placement` among `siblings` (sorted bottom to top),
/// leaving out `moving` (the thing being placed, when it is already there).
pub(super) fn place(siblings: &[(String, String)], moving: Option<&str>, placement: &Placement) -> Result<String> {
    let rest: Vec<&(String, String)> = siblings.iter().filter(|(id, _)| Some(id.as_str()) != moving).collect();
    let key_at = |i: usize| rest.get(i).map(|(_, o)| o.as_str());
    Ok(match placement {
        Placement::Top => order::after(rest.last().map(|(_, o)| o.as_str())),
        Placement::Bottom => order::between(None, key_at(0)),
        Placement::Above(other) => {
            let i = rest.iter().position(|(id, _)| id == other).ok_or_else(|| BoardError::NoElement(other.clone()))?;
            order::between(key_at(i), key_at(i + 1))
        }
        Placement::Below(other) => {
            let i = rest.iter().position(|(id, _)| id == other).ok_or_else(|| BoardError::NoElement(other.clone()))?;
            order::between(if i == 0 { None } else { key_at(i - 1) }, key_at(i))
        }
    })
}

/// Edit `text` into `new` by the smallest middle replacement, in the
/// document's offset unit.
pub(super) fn edit_text(txn: &mut TransactionMut, text: &TextRef, new: &str) {
    let old = text.get_string(txn);
    if old == new {
        return;
    }
    let utf16 = matches!(txn.doc().offset_kind(), OffsetKind::Utf16);
    let len = |s: &str| if utf16 { s.encode_utf16().count() as u32 } else { s.len() as u32 };
    let prefix: usize = old.chars().zip(new.chars()).take_while(|(a, b)| a == b).map(|(c, _)| c.len_utf8()).sum();
    let old_rest = &old[prefix..];
    let new_rest = &new[prefix..];
    let suffix: usize =
        old_rest.chars().rev().zip(new_rest.chars().rev()).take_while(|(a, b)| a == b).map(|(c, _)| c.len_utf8()).sum();
    let removed = &old_rest[..old_rest.len() - suffix];
    let inserted = &new_rest[..new_rest.len() - suffix];
    let at = len(&old[..prefix]);
    if !removed.is_empty() {
        text.remove_range(txn, at, len(removed));
    }
    if !inserted.is_empty() {
        text.insert(txn, at, inserted);
    }
}

pub(crate) fn pack_points(points: &[[f32; 3]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(points.len() * 12);
    for p in points {
        for v in p {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    out
}

pub(crate) fn unpack_points(bytes: &[u8], out: &mut Vec<[f32; 3]>) {
    for chunk in bytes.chunks_exact(12) {
        let f = |i: usize| f32::from_le_bytes([chunk[i], chunk[i + 1], chunk[i + 2], chunk[i + 3]]);
        out.push([f(0), f(4), f(8)]);
    }
}

pub(super) fn author_any(author: &Author) -> Any {
    let mut m = HashMap::new();
    m.insert("id".to_string(), Any::String(author.id.as_str().into()));
    m.insert("name".to_string(), Any::String(author.name.as_str().into()));
    Any::Map(Arc::new(m))
}

pub(super) fn author_of(out: Option<Out>) -> Option<Author> {
    match out {
        Some(Out::Any(Any::Map(m))) => {
            Some(Author { id: m.get("id").and_then(any_str)?.to_string(), name: m.get("name").and_then(any_str).unwrap_or("").to_string() })
        }
        _ => None,
    }
}

pub(super) fn transform_any(t: &Transform) -> Any {
    let mut m = HashMap::new();
    for (k, v) in [("tx", t.tx), ("ty", t.ty), ("rot", t.rot), ("sx", t.sx), ("sy", t.sy)] {
        m.insert(k.to_string(), Any::from(v as f64));
    }
    Any::Map(Arc::new(m))
}

pub(super) fn rect_fields(r: &Rect) -> HashMap<String, Any> {
    let mut m = HashMap::new();
    for (k, v) in [("x", r.x), ("y", r.y), ("w", r.w), ("h", r.h)] {
        m.insert(k.to_string(), Any::from(v as f64));
    }
    m
}

pub(super) fn point_fields(m: &mut HashMap<String, Any>, kx: &str, ky: &str, p: Point) {
    m.insert(kx.to_string(), Any::from(p.x as f64));
    m.insert(ky.to_string(), Any::from(p.y as f64));
}

fn end_any(end: &End) -> Any {
    let mut m = HashMap::new();
    match end {
        End::Element { id, side, last } => {
            m.insert("element".to_string(), Any::String(id.as_str().into()));
            if let Some(side) = side {
                m.insert("side".to_string(), Any::String(side.as_str().into()));
            }
            point_fields(&mut m, "x", "y", *last);
        }
        End::Point(p) => point_fields(&mut m, "x", "y", *p),
    }
    Any::Map(Arc::new(m))
}

fn end_of(any: Option<&Any>) -> End {
    let Some(Any::Map(m)) = any else { return End::Point(Point::default()) };
    let p = Point::new(field(m, "x").unwrap_or(0.0), field(m, "y").unwrap_or(0.0));
    match m.get("element").and_then(any_str) {
        Some(id) => End::Element { id: id.to_string(), side: m.get("side").and_then(any_str).and_then(Side::parse), last: p },
        None => End::Point(p),
    }
}

pub(super) fn geom_any(geom: &Geom) -> Any {
    let m = match geom {
        Geom::None | Geom::Stroke | Geom::Scatter => HashMap::new(),
        Geom::Rect(r) => rect_fields(r),
        Geom::Picture(p) => {
            let mut m = rect_fields(&p.rect);
            m.insert("src".into(), Any::String(p.src.as_str().into()));
            m.insert("px_w".into(), Any::from(p.px_w as i64));
            m.insert("px_h".into(), Any::from(p.px_h as i64));
            if let Some(crop) = &p.crop {
                m.insert("crop".into(), Any::Map(Arc::new(rect_fields(crop))));
            }
            m
        }
        Geom::Segment { a, b } => {
            let mut m = HashMap::new();
            point_fields(&mut m, "x1", "y1", *a);
            point_fields(&mut m, "x2", "y2", *b);
            m
        }
        Geom::Anchor(p) => {
            let mut m = HashMap::new();
            point_fields(&mut m, "x", "y", *p);
            m
        }
        Geom::Callout { rect, tip } => {
            let mut m = rect_fields(rect);
            point_fields(&mut m, "tip_x", "tip_y", *tip);
            m
        }
        Geom::Connector { from, to } => {
            let mut m = HashMap::new();
            m.insert("from".into(), end_any(from));
            m.insert("to".into(), end_any(to));
            m
        }
        Geom::Card { rect, link } => {
            let mut m = rect_fields(rect);
            m.insert("link".into(), Any::String(link.as_str().into()));
            m
        }
        Geom::Path(p) => path_fields(p),
    };
    Any::Map(Arc::new(m))
}

/// A path's geometry value (see [`crate::path`]): `mode` as a number.
fn path_fields(p: &crate::path::PathGeom) -> HashMap<String, Any> {
    let subpaths: Vec<Any> = p
        .subpaths
        .iter()
        .map(|sp| {
            let mut nums = Vec::with_capacity(sp.anchors.len() * 7);
            for a in &sp.anchors {
                for v in [a.p.x, a.p.y, a.h_in.x, a.h_in.y, a.h_out.x, a.h_out.y] {
                    nums.push(Any::from(v as f64));
                }
                nums.push(Any::from(a.mode.code() as f64));
            }
            let mut m = HashMap::new();
            m.insert("closed".to_string(), Any::Bool(sp.closed));
            m.insert("anchors".to_string(), Any::Array(nums.into()));
            Any::Map(Arc::new(m))
        })
        .collect();
    let mut m = HashMap::new();
    m.insert("subpaths".to_string(), Any::Array(subpaths.into()));
    m.insert("rule".to_string(), Any::String(p.rule.as_str().into()));
    m
}

/// A path's geometry read back; what is not a finite anchor is skipped.
fn path_of(m: &HashMap<String, Any>) -> crate::path::PathGeom {
    use crate::path::{Anchor, AnchorMode, PathGeom, PathRule, Subpath};
    let rule = m.get("rule").and_then(any_str).and_then(PathRule::parse).unwrap_or_default();
    let mut subpaths = Vec::new();
    if let Some(Any::Array(list)) = m.get("subpaths") {
        for sp in list.iter() {
            let Any::Map(sm) = sp else { continue };
            let closed = matches!(sm.get("closed"), Some(Any::Bool(true)));
            let mut anchors = Vec::new();
            if let Some(Any::Array(nums)) = sm.get("anchors") {
                for chunk in nums.chunks_exact(7) {
                    let v: Vec<f32> = chunk[..6].iter().map(|a| number(a).unwrap_or(f64::NAN) as f32).collect();
                    if v.iter().any(|x| !x.is_finite()) {
                        continue;
                    }
                    let mode = match &chunk[6] {
                        Any::String(s) => AnchorMode::parse(s).unwrap_or_default(),
                        other => AnchorMode::from_code(number(other).unwrap_or(0.0)),
                    };
                    anchors.push(Anchor::new(Point::new(v[0], v[1]), Point::new(v[2], v[3]), Point::new(v[4], v[5]), mode));
                }
            }
            if !anchors.is_empty() {
                subpaths.push(Subpath::new(anchors, closed));
            }
        }
    }
    PathGeom::new(subpaths, rule)
}

pub(super) fn geom_of(kind: &Kind, m: &HashMap<String, Any>) -> Geom {
    let rect = || rect_of(m).unwrap_or_default();
    let pt = |kx: &str, ky: &str| Point::new(field(m, kx).unwrap_or(0.0), field(m, ky).unwrap_or(0.0));
    match kind {
        Kind::Picture => Geom::Picture(PictureGeom {
            rect: rect(),
            src: m.get("src").and_then(any_str).unwrap_or("").to_string(),
            px_w: field(m, "px_w").unwrap_or(0.0).max(0.0) as u32,
            px_h: field(m, "px_h").unwrap_or(0.0).max(0.0) as u32,
            crop: match m.get("crop") {
                Some(Any::Map(c)) => rect_of(c),
                _ => None,
            },
        }),
        Kind::Line | Kind::Arrow | Kind::Dimension => Geom::Segment { a: pt("x1", "y1"), b: pt("x2", "y2") },
        Kind::Step => Geom::Anchor(pt("x", "y")),
        Kind::Callout => Geom::Callout { rect: rect(), tip: pt("tip_x", "tip_y") },
        Kind::Connector => Geom::Connector { from: end_of(m.get("from")), to: end_of(m.get("to")) },
        Kind::Card => Geom::Card { rect: rect(), link: m.get("link").and_then(any_str).unwrap_or("").to_string() },
        Kind::Group => Geom::None,
        Kind::Pen | Kind::Highlighter => Geom::Stroke,
        Kind::Scatter => Geom::Scatter,
        Kind::Path => Geom::Path(path_of(m)),
        _ => match rect_of(m) {
            Some(r) => Geom::Rect(r),
            None => Geom::None,
        },
    }
}

pub(super) fn rect_of(m: &HashMap<String, Any>) -> Option<Rect> {
    Some(Rect::new(field(m, "x")?, field(m, "y")?, field(m, "w").unwrap_or(0.0), field(m, "h").unwrap_or(0.0)))
}

pub(super) fn field(m: &HashMap<String, Any>, key: &str) -> Option<f32> {
    m.get(key).and_then(number).map(|v| v as f32).filter(|v| v.is_finite())
}

pub(super) fn number(any: &Any) -> Option<f64> {
    pimble_crdt::any_f64(any)
}

pub(super) fn any_str(any: &Any) -> Option<&str> {
    match any {
        Any::String(s) => Some(s),
        _ => None,
    }
}

pub(super) fn string_of(out: Option<Out>) -> Option<String> {
    match out {
        Some(Out::Any(Any::String(s))) => Some(s.to_string()),
        _ => None,
    }
}

pub(super) fn bool_of(out: Option<Out>) -> Option<bool> {
    match out {
        Some(Out::Any(Any::Bool(b))) => Some(b),
        _ => None,
    }
}

pub(super) fn number_of(out: Option<Out>) -> Option<f32> {
    match out {
        Some(Out::Any(any)) => number(&any).map(|v| v as f32).filter(|v| v.is_finite()),
        _ => None,
    }
}
