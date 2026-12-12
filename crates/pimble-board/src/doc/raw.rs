//! Reading a board as stored ([`RawBoard`], [`RawLayer`], [`RawElement`])
//! and writing stored elements and symbols back.

use super::*;

/// A layer as stored.
#[derive(Debug, Clone, PartialEq)]
pub struct RawLayer {
    pub id: String,
    pub name: String,
    pub order: String,
    pub visible: bool,
    pub locked: bool,
    pub opacity: f32,
    /// What it is for (see the module doc, "Meaning").
    pub note: Option<String>,
    /// Its named fields, by name.
    pub fields: Vec<(String, String)>,
    /// What it holds (docs/DRAWING_CONTRACT.md section 1); absent reads as
    /// vector.
    pub kind: LayerKind,
    /// Its blend mode as stored; `None` when absent or not one this version
    /// knows (the kind's default, [`LayerKind::default_blend`]).
    pub blend: Option<Blend>,
    /// The group it is in, as stored (`order` is then among that group's
    /// layers). [`crate::layer_tree::resolve`] reads what it means.
    pub parent: Option<String>,
    /// The element that clips it, as stored ([`crate::clip`] reads whether
    /// it is in effect).
    pub clip: Option<String>,
    /// Its blur radius, board units: everything it draws softened
    /// (docs/DRAWING_WAVE6_CONTRACT.md section 3); 0 when absent.
    pub blur: f32,
    /// Its feather radius, board units: its edge faded; 0 when absent.
    pub feather: f32,
}

/// An element as stored.
#[derive(Debug, Clone, PartialEq)]
pub struct RawElement {
    pub id: String,
    pub layer: String,
    pub order: String,
    pub parent: Option<String>,
    pub kind: Kind,
    pub geom: Geom,
    pub text: Option<String>,
    pub style: Style,
    pub transform: Transform,
    pub locked: bool,
    pub author: Option<Author>,
    pub created_at: String,
    pub edited_by: Option<Author>,
    pub edited_at: Option<String>,
    /// A stroke's points, chunks concatenated.
    pub points: Vec<[f32; 3]>,
    /// A scatter's symbol and placements (docs/DRAWING_WAVE6_CONTRACT.md
    /// section 2).
    pub scatter: Option<Arc<crate::scatter::RawScatter>>,
    /// What it means (see the module doc, "Meaning").
    pub note: Option<String>,
    /// Its named fields, by name.
    pub fields: Vec<(String, String)>,
}

/// The board as stored, before anything is derived.
#[derive(Debug, Clone, PartialEq)]
pub struct RawBoard {
    pub version: i64,
    pub page: Option<Page>,
    /// The canvas's scale (docs/MEASURE_CONTRACT.md); `None` without one.
    pub scale: Option<crate::measure::Scale>,
    pub markup_visible: bool,
    pub edited_by: Option<Author>,
    pub edited_at: Option<String>,
    pub layers: Vec<RawLayer>,
    pub elements: Vec<RawElement>,
    /// Paint operations, in no particular order (docs/DRAWING_CONTRACT.md
    /// section 3); read with the elements.
    pub paint: Vec<crate::paint_ops::RawPaintOp>,
    /// Symbol definitions (docs/DRAWING_WAVE6_CONTRACT.md section 2), by
    /// when they were made; always read (a scatter is drawn from them).
    pub symbols: Vec<crate::scatter::RawSymbol>,
}

/// The board's values; its elements too when `with_elements`.
pub(crate) fn read_board<T: ReadTxn>(txn: &T, board: &MapRef, with_elements: bool) -> RawBoard {
    let version = match board.get(txn, V) {
        Some(Out::Any(any)) => number(&any).map(|n| n as i64).unwrap_or(VERSION),
        _ => VERSION,
    };
    let page = match board.get(txn, PAGE) {
        Some(Out::Any(Any::Map(m))) => rect_of(&m).map(|rect| Page {
            rect,
            fill: m.get("fill").and_then(any_str).and_then(Color::parse),
        }),
        _ => None,
    };
    let scale = match board.get(txn, SCALE) {
        Some(Out::Any(Any::Map(m))) => scale_of(&m),
        _ => None,
    };
    let markup_visible = bool_of(board.get(txn, MARKUP_VISIBLE)).unwrap_or(true);
    let layers = match board.get(txn, LAYERS) {
        Some(Out::YMap(map)) => read_layers(txn, &map),
        _ => Vec::new(),
    };
    let mut elements = Vec::new();
    let mut paint = Vec::new();
    if with_elements {
        if let Some(Out::YMap(map)) = board.get(txn, ELEMENTS) {
            elements.reserve(map.len(txn) as usize);
            for (id, out) in map.iter(txn) {
                let Out::YMap(el) = out else { continue };
                elements.push(read_element(txn, id, &el));
            }
        }
        for (key, out) in board.iter(txn) {
            let (Some(id), Out::YMap(op)) = (key.strip_prefix(crate::paint_ops::PAINT_PREFIX), out) else { continue };
            paint.push(read_paint_op(txn, id, &op));
        }
    }
    RawBoard {
        version,
        page,
        scale,
        markup_visible,
        edited_by: author_of(board.get(txn, EDITED_BY)),
        edited_at: string_of(board.get(txn, EDITED_AT)),
        layers,
        elements,
        paint,
        symbols: read_symbols(txn, board),
    }
}

/// The layers of a board's `layers` map, in no particular order.
pub(crate) fn read_layers<T: ReadTxn>(txn: &T, map: &MapRef) -> Vec<RawLayer> {
    let mut layers = Vec::new();
    for (id, out) in map.iter(txn) {
        let Out::YMap(layer) = out else { continue };
        layers.push(RawLayer {
            id: id.to_string(),
            name: match layer.get(txn, NAME) {
                Some(Out::YText(t)) => t.get_string(txn),
                other => string_of(other).unwrap_or_default(),
            },
            order: string_of(layer.get(txn, ORDER)).unwrap_or_default(),
            visible: bool_of(layer.get(txn, VISIBLE)).unwrap_or(true),
            locked: bool_of(layer.get(txn, LOCKED)).unwrap_or(false),
            opacity: number_of(layer.get(txn, OPACITY)).unwrap_or(1.0).clamp(0.0, 1.0),
            note: read_note(txn, &layer),
            fields: read_fields(txn, &layer),
            kind: LayerKind::parse(&string_of(layer.get(txn, KIND)).unwrap_or_default()),
            blend: string_of(layer.get(txn, BLEND)).as_deref().and_then(Blend::parse),
            parent: string_of(layer.get(txn, PARENT)).filter(|p| !p.is_empty()),
            clip: string_of(layer.get(txn, LAYER_CLIP)).filter(|c| !c.is_empty()),
            blur: crate::soft::radius(number_of(layer.get(txn, LAYER_BLUR))),
            feather: crate::soft::radius(number_of(layer.get(txn, LAYER_FEATHER))),
        });
    }
    layers
}

pub(super) fn read_element<T: ReadTxn>(txn: &T, id: &str, el: &MapRef) -> RawElement {
    let kind = Kind::parse(&string_of(el.get(txn, KIND)).unwrap_or_default());
    let mut points = Vec::new();
    let mut scatter = None;
    let geom = match el.get(txn, GEOM) {
        _ if kind == Kind::Scatter => {
            let mut sc = crate::scatter::RawScatter { symbol: string_of(el.get(txn, SYMBOL)).unwrap_or_default(), ..Default::default() };
            if let Some(Out::YArray(array)) = el.get(txn, GEOM) {
                for chunk in array.iter(txn) {
                    if let Out::Any(Any::Buffer(bytes)) = chunk {
                        crate::scatter::unpack(&bytes, &mut sc.placements);
                        if sc.chunk_ends.last() != Some(&sc.placements.len()) {
                            sc.chunk_ends.push(sc.placements.len());
                        }
                    }
                }
            }
            scatter = Some(Arc::new(sc));
            Geom::Scatter
        }
        Some(Out::YArray(array)) => {
            for chunk in array.iter(txn) {
                if let Out::Any(Any::Buffer(bytes)) = chunk {
                    unpack_points(&bytes, &mut points);
                }
            }
            Geom::Stroke
        }
        Some(Out::Any(Any::Map(m))) => geom_of(&kind, &m),
        _ => {
            if kind.is_stroke() {
                Geom::Stroke
            } else if kind == Kind::Path {
                Geom::Path(Default::default())
            } else {
                Geom::None
            }
        }
    };
    let style = match el.get(txn, STYLE) {
        Some(Out::YMap(m)) => read_style(txn, &m),
        _ => Style::default(),
    };
    let transform = match el.get(txn, TRANSFORM) {
        Some(Out::Any(Any::Map(m))) => Transform {
            tx: field(&m, "tx").unwrap_or(0.0),
            ty: field(&m, "ty").unwrap_or(0.0),
            rot: field(&m, "rot").unwrap_or(0.0),
            sx: field(&m, "sx").unwrap_or(1.0),
            sy: field(&m, "sy").unwrap_or(1.0),
        },
        _ => Transform::IDENTITY,
    };
    RawElement {
        id: id.to_string(),
        layer: string_of(el.get(txn, LAYER)).unwrap_or_default(),
        order: string_of(el.get(txn, ORDER)).unwrap_or_default(),
        parent: string_of(el.get(txn, PARENT)),
        kind,
        geom,
        text: match el.get(txn, TEXT) {
            Some(Out::YText(t)) => Some(t.get_string(txn)),
            other => string_of(other),
        },
        style,
        transform,
        locked: bool_of(el.get(txn, LOCKED)).unwrap_or(false),
        author: author_of(el.get(txn, AUTHOR)),
        created_at: string_of(el.get(txn, CREATED_AT)).unwrap_or_default(),
        edited_by: author_of(el.get(txn, EDITED_BY)),
        edited_at: string_of(el.get(txn, EDITED_AT)),
        points,
        scatter,
        note: read_note(txn, el),
        fields: read_fields(txn, el),
    }
}


/// Element `e` written whole into `elements` under its own id (a copy of a
/// board, a symbol's members).
pub(super) fn write_raw_element(txn: &mut TransactionMut, elements: &MapRef, e: &RawElement) {
    let map: MapRef = elements.insert(txn, e.id.clone(), MapPrelim::default());
    if !e.layer.is_empty() {
        map.insert(txn, LAYER, e.layer.clone());
    }
    map.insert(txn, ORDER, e.order.clone());
    if let Some(parent) = &e.parent {
        map.insert(txn, PARENT, parent.clone());
    }
    map.insert(txn, KIND, e.kind.as_str().to_string());
    match &e.geom {
        Geom::Stroke => {
            let array: ArrayRef = map.insert(txn, GEOM, ArrayPrelim::default());
            if !e.points.is_empty() {
                array.push_back(txn, Any::Buffer(pack_points(&e.points).into()));
            }
        }
        Geom::Scatter => {
            let array: ArrayRef = map.insert(txn, GEOM, ArrayPrelim::default());
            if let Some(sc) = &e.scatter {
                map.insert(txn, SYMBOL, sc.symbol.clone());
                for range in sc.chunks() {
                    array.push_back(txn, Any::Buffer(crate::scatter::pack(&sc.placements[range]).into()));
                }
            }
        }
        geom => {
            map.insert(txn, GEOM, geom_any(geom));
        }
    }
    if let Some(text) = &e.text {
        map.insert(txn, TEXT, TextPrelim::new(text.clone()));
    }
    let style: MapRef = map.insert(txn, STYLE, MapPrelim::default());
    write_style(txn, &style, &e.style);
    if !e.transform.is_identity() {
        map.insert(txn, TRANSFORM, transform_any(&e.transform));
    }
    map.insert(txn, LOCKED, e.locked);
    if let Some(author) = &e.author {
        map.insert(txn, AUTHOR, author_any(author));
    }
    map.insert(txn, CREATED_AT, e.created_at.clone());
    if let Some(by) = &e.edited_by {
        map.insert(txn, EDITED_BY, author_any(by));
    }
    if let Some(at) = &e.edited_at {
        map.insert(txn, EDITED_AT, at.clone());
    }
    copy_meaning(txn, &map, e.note.as_deref(), &e.fields);
}

/// Symbol `sym` written whole into `board` under its own key.
pub(super) fn write_raw_symbol(txn: &mut TransactionMut, board: &MapRef, sym: &crate::scatter::RawSymbol) {
    let map: MapRef = board.insert(txn, crate::scatter::symbol_key(&sym.id), MapPrelim::default());
    map.insert(txn, NAME, sym.name.clone());
    map.insert(txn, CREATED_AT, sym.created_at.clone());
    if let Some(author) = &sym.author {
        map.insert(txn, AUTHOR, author_any(author));
    }
    let elements: MapRef = map.insert(txn, ELEMENTS, MapPrelim::default());
    for e in &sym.elements {
        write_raw_element(txn, &elements, e);
    }
}

/// The symbols of a board map, in no particular order.
pub(crate) fn read_symbols<T: ReadTxn>(txn: &T, board: &MapRef) -> Vec<crate::scatter::RawSymbol> {
    let mut out = Vec::new();
    for (key, value) in board.iter(txn) {
        let (Some(id), Out::YMap(map)) = (key.strip_prefix(crate::scatter::SYMBOL_PREFIX), value) else { continue };
        let mut elements = Vec::new();
        if let Some(Out::YMap(els)) = map.get(txn, ELEMENTS) {
            for (eid, out) in els.iter(txn) {
                if let Out::YMap(el) = out {
                    elements.push(read_element(txn, eid, &el));
                }
            }
        }
        out.push(crate::scatter::RawSymbol {
            id: id.to_string(),
            name: string_of(map.get(txn, NAME)).unwrap_or_default(),
            created_at: string_of(map.get(txn, CREATED_AT)).unwrap_or_default(),
            author: author_of(map.get(txn, AUTHOR)),
            elements,
        });
    }
    out.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
    out
}
