//! Reading a node's tables as stored ([`SheetsSnap`], [`TableSnap`]).

use super::*;

pub(super) fn child_map<T: ReadTxn>(txn: &T, parent: &MapRef, key: &str) -> Option<MapRef> {
    match parent.get(txn, key) {
        Some(Out::YMap(m)) => Some(m),
        _ => None,
    }
}

/// The narrowest and widest a column may be set, in pixels.
pub const MIN_COLUMN_WIDTH: f64 = 40.0;
pub const MAX_COLUMN_WIDTH: f64 = 2000.0;

pub(super) fn clamp_width(w: f64) -> f64 {
    if w.is_finite() { w.round().clamp(MIN_COLUMN_WIDTH, MAX_COLUMN_WIDTH) } else { MIN_COLUMN_WIDTH }
}

/// A stored width, as written by [`SheetsTxn::set_column_width`]: anything
/// that is not a positive number reads as no width.
fn get_width<T: ReadTxn>(txn: &T, map: &MapRef, key: &str) -> Option<f64> {
    width_of(&map.get(txn, key)?)
}

fn width_of(v: &Out) -> Option<f64> {
    let w = pimble_crdt::out_f64(Some(v))?;
    (w.is_finite() && w > 0.0).then(|| clamp_width(w))
}

pub(super) fn get_string<T: ReadTxn>(txn: &T, map: &MapRef, key: &str) -> Option<String> {
    match map.get(txn, key) {
        Some(Out::Any(Any::String(s))) => Some(s.to_string()),
        _ => None,
    }
}

pub(super) fn read_sheets<T: ReadTxn>(txn: &T, root: &MapRef) -> SheetsSnap {
    let mut tables: Vec<TableSnap> = tables_of(txn, root).into_iter().map(|(id, t)| read_table(txn, &id, &t)).collect();
    tables.sort_by(|a, b| (&a.order, &a.id).cmp(&(&b.order, &b.id)));
    SheetsSnap { tables }
}

pub(super) fn read_table<T: ReadTxn>(txn: &T, id: &str, t: &MapRef) -> TableSnap {
    let mut columns: Vec<ColumnSnap> = child_map(txn, t, COLUMNS)
        .map(|m| {
            m.iter(txn)
                .filter_map(|(cid, v)| match v {
                    Out::YMap(c) => Some(ColumnSnap {
                        id: cid.to_string(),
                        name: get_string(txn, &c, NAME).unwrap_or_default(),
                        order: get_string(txn, &c, ORDER).unwrap_or_default(),
                        ty: read_type(txn, &c),
                        width: get_width(txn, &c, WIDTH),
                    }),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    columns.sort_by(|a, b| (&a.order, &a.id).cmp(&(&b.order, &b.id)));
    let known: HashSet<&str> = columns.iter().map(|c| c.id.as_str()).collect();

    let mut rows: Vec<RowSnap> = child_map(txn, t, ROWS)
        .map(|m| {
            m.iter(txn)
                .filter_map(|(rid, v)| match v {
                    Out::YMap(r) => {
                        let mut cells = BTreeMap::new();
                        if let Some(cm) = child_map(txn, &r, CELLS) {
                            for (cid, cv) in cm.iter(txn) {
                                // A cell of a column that is gone (deleted while
                                // someone typed in it) is not read.
                                if !known.contains(cid) {
                                    continue;
                                }
                                if let Out::Any(a) = cv {
                                    if let Some(s) = any_to_stored(&a) {
                                        cells.insert(cid.to_string(), s);
                                    }
                                }
                            }
                        }
                        Some(RowSnap { id: rid.to_string(), order: get_string(txn, &r, ORDER).unwrap_or_default(), cells })
                    }
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    rows.sort_by(|a, b| (&a.order, &a.id).cmp(&(&b.order, &b.id)));

    let headers = child_map(txn, t, HEADERS)
        .map(|m| {
            m.iter(txn)
                .filter_map(|(k, v)| match (ResultKey::from_stored(k), v) {
                    (Some(key), Out::Any(Any::String(s))) => Some((key, s.to_string())),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();

    let mut summary_rows: Vec<SummaryRowSnap> = t
        .iter(txn)
        .filter_map(|(k, v)| match (k.strip_prefix(SUMMARY_ROW_PREFIX), v) {
            (Some(sid), Out::YMap(m)) => {
                let cells = child_map(txn, &m, CELLS)
                    .map(|cm| {
                        cm.iter(txn)
                            .filter(|(cid, _)| known.contains(cid))
                            .filter_map(|(cid, cv)| match cv {
                                Out::Any(Any::String(s)) => SummaryCell::from_stored(&s).map(|c| (cid.to_string(), c)),
                                _ => None,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Some(SummaryRowSnap {
                    id: sid.to_string(),
                    name: get_string(txn, &m, NAME).unwrap_or_default(),
                    order: get_string(txn, &m, ORDER).unwrap_or_default(),
                    cells,
                })
            }
            _ => None,
        })
        .collect();
    summary_rows.sort_by(|a, b| (&a.order, &a.id).cmp(&(&b.order, &b.id)));

    TableSnap {
        id: id.to_string(),
        name: get_string(txn, t, NAME).unwrap_or_default(),
        order: get_string(txn, t, ORDER).unwrap_or_default(),
        source: get_string(txn, t, SOURCE),
        headers,
        group_by: get_string(txn, t, GROUP_BY).filter(|g| known.contains(g.as_str())),
        rotated: matches!(t.get(txn, ROTATED), Some(Out::Any(Any::Bool(true)))),
        result_widths: t
            .iter(txn)
            .filter_map(|(k, v)| Some((ResultKey::from_stored(k.strip_prefix(WIDTH_PREFIX)?)?, width_of(&v)?)))
            .collect(),
        columns,
        rows,
        summary_rows,
    }
}

/// A column's type; an unknown or missing `type` reads as text.
fn read_type<T: ReadTxn>(txn: &T, c: &MapRef) -> ColumnType {
    match get_string(txn, c, TYPE).as_deref() {
        Some("number") => ColumnType::Number,
        Some("money") => ColumnType::Money,
        Some("date") => ColumnType::Date,
        Some("hours") => ColumnType::Hours,
        Some("row_link") => ColumnType::RowLink { table: get_string(txn, c, TARGET).unwrap_or_default() },
        Some("node_link") => {
            let under = match c.get(txn, UNDER) {
                Some(Out::Any(a)) => any_to_node(&a),
                _ => None,
            };
            ColumnType::NodeLink { under }
        }
        Some("formula") => ColumnType::Formula {
            formula: get_string(txn, c, FORMULA).unwrap_or_default(),
            format: get_string(txn, c, FORMAT).map(|f| Format::parse(&f)).unwrap_or_default(),
        },
        _ => ColumnType::Text,
    }
}
