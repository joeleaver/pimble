//! The plugin root (`data`): a plugin's JSON as nested yrs types, read whole,
//! set per key or edited at a path, and the conversions between JSON and yrs.


use pimble_core::IndexUnit;
use yrs::{Any, Array, Doc, GetString, In, Map, MapRef, Number, Out, ReadTxn, TextPrelim, Transact};

use crate::error::{CrdtError, Result};

use super::boards::{board_texts, text_boards, BOARD};
use super::NodeDoc;

impl NodeDoc {
    // ── The plugin root ──────────────────────────────────────────────────

    /// The `data` root as JSON (a plugin's read view). An empty object when
    /// nothing was ever written.
    pub fn data_json(&self) -> serde_json::Value {
        let txn = self.doc.transact();
        map_to_json(&txn, &self.data)
    }

    /// Set one top-level key of the `data` root from JSON: objects and arrays
    /// become nested yrs maps and arrays (co-editable field by field), strings
    /// become yrs text, scalars are values. The finer plugin API comes with
    /// the plugins; this is enough to round-trip.
    pub fn set_data(&mut self, key: &str, value: &serde_json::Value) -> Result<()> {
        self.edit(|d, txn| {
            d.put_data(txn, key, value);
            Ok(())
        })
        .map(|_| ())
    }

    /// Change one place inside the `data` root, named by `path` from a
    /// top-level key down through nested maps (by key) and arrays (by index):
    /// set a map's key or replace an array's item, insert an item into an
    /// array, or remove either. Everything else under `data` is left as it
    /// is, so two people changing different parts of a plugin's JSON (a
    /// calendar's month names, its eras) both keep what they wrote, where
    /// [`NodeDoc::set_data`] would put a whole new value in place. Answers
    /// whether anything changed (setting what is already there writes
    /// nothing); a path that names nothing, or an edit its place cannot take,
    /// is refused and nothing is written.
    pub fn edit_data(&mut self, path: &[DataStep<'_>], edit: DataEdit<'_>) -> Result<bool> {
        let (last, within) = path.split_last().ok_or_else(|| CrdtError::Refused("An edit of a plugin's data names no place.".into()))?;
        let (_, update) = self.edit(|d, txn| {
            let mut at = Out::YMap(d.data.clone());
            for step in within {
                at = match (&at, step) {
                    (Out::YMap(map), DataStep::Key(key)) => map.get(txn, key),
                    (Out::YArray(array), DataStep::Index(i)) => array.get(txn, *i),
                    _ => None,
                }
                .ok_or_else(|| CrdtError::Refused(format!("Nothing in this node's data is at {}.", describe_path(path))))?;
            }
            let wrong = || CrdtError::Refused(format!("{} is not a place that edit can change.", describe_path(path)));
            match (at, *last, edit) {
                (Out::YMap(map), DataStep::Key(key), DataEdit::Set(value)) => {
                    if map.get(txn, key).is_some_and(|now| same_json(&out_to_json(txn, now), value)) {
                        return Ok(());
                    }
                    map.insert(txn, key.to_string(), json_to_in(value));
                }
                (Out::YMap(map), DataStep::Key(key), DataEdit::Remove) => {
                    map.remove(txn, key);
                }
                (Out::YArray(array), DataStep::Index(i), DataEdit::Set(value)) if i < array.len(txn) => {
                    if array.get(txn, i).is_some_and(|now| same_json(&out_to_json(txn, now), value)) {
                        return Ok(());
                    }
                    array.remove(txn, i);
                    array.insert(txn, i, json_to_in(value));
                }
                (Out::YArray(array), DataStep::Index(i), DataEdit::Insert(value)) if i <= array.len(txn) => {
                    array.insert(txn, i, json_to_in(value));
                }
                (Out::YArray(array), DataStep::Index(i), DataEdit::Remove) if i < array.len(txn) => {
                    array.remove(txn, i);
                }
                _ => return Err(wrong()),
            }
            Ok(())
        })?;
        Ok(update.is_some())
    }

    /// The yrs document and its `data` root, for code that keeps a finer
    /// schema under `data` than JSON (a board, docs/IMAGE_MARKUP_CONTRACT.md
    /// section 3: `pimble_board::Board::of_node`). What it writes is an
    /// ordinary update of this document and travels through `applyEdit` like
    /// every other edit; it must not hold a transaction across calls here.
    pub fn ydoc(&self) -> &Doc {
        &self.doc
    }

    /// The `data` root (see [`NodeDoc::ydoc`]).
    pub fn data_root(&self) -> MapRef {
        self.data.clone()
    }

    /// The text written on this node's boards, for search
    /// (docs/IMAGE_MARKUP_CONTRACT.md section 1, "Search"): every board
    /// element with text (text elements, sticky notes, text inside shapes,
    /// callouts, connector labels, frame names), from the board node's own
    /// board (`data.board`) and from the boards of marked-up pictures in its
    /// text (`data["board:<id>"]`). One `Field` unit per element, named
    /// `board.<kind>`, its path `f:board/<element>` or
    /// `f:boards/<board>/<element>`. Only where text lives is known here;
    /// the schema itself is pimble-board's.
    pub fn board_units(&self) -> Vec<IndexUnit> {
        let txn = self.doc.transact();
        let mut units = Vec::new();
        if let Some(Out::YMap(board)) = self.data.get(&txn, BOARD) {
            board_texts(&txn, &board, "f:board", &mut units);
        }
        for (id, board) in text_boards(&txn, &self.data) {
            board_texts(&txn, &board, &format!("f:boards/{id}"), &mut units);
        }
        units
    }
}

// ── JSON in and out of the `data` root ──────────────────────────────────

/// A step into the `data` root ([`NodeDoc::edit_data`]): a map's key or an
/// array's index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataStep<'a> {
    Key(&'a str),
    Index(u32),
}

/// What [`NodeDoc::edit_data`] does at the place its path names.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DataEdit<'a> {
    /// Set a map's key, or replace an array's item, with this JSON.
    Set(&'a serde_json::Value),
    /// Insert this JSON into an array before the index named (its length:
    /// at the end).
    Insert(&'a serde_json::Value),
    /// Remove a map's key or an array's item.
    Remove,
}

/// A data path as a person reads it: `calendar.year[3].days`.
fn describe_path(path: &[DataStep<'_>]) -> String {
    let mut out = String::new();
    for step in path {
        match step {
            DataStep::Key(key) if out.is_empty() => out.push_str(key),
            DataStep::Key(key) => {
                out.push('.');
                out.push_str(key);
            }
            DataStep::Index(i) => out.push_str(&format!("[{i}]")),
        }
    }
    out
}

/// A JSON value as something to insert: objects and arrays as nested shared
/// types, strings as shared text, scalars as values.
pub(super) fn json_to_in(value: &serde_json::Value) -> In {
    use serde_json::Value;
    match value {
        Value::Null => In::Any(Any::Null),
        Value::Bool(b) => In::Any(Any::Bool(*b)),
        Value::Number(n) => In::Any(match (n.as_i64(), n.as_f64()) {
            (Some(i), _) => Any::Number(Number::Int(i)),
            (None, Some(f)) => Any::Number(Number::Float(f)),
            (None, None) => Any::Null,
        }),
        Value::String(s) => In::from(TextPrelim::new(s.clone())),
        Value::Array(items) => In::Array(items.iter().map(json_to_in).collect()),
        Value::Object(fields) => In::Map(fields.iter().map(|(k, v)| (k.as_str(), json_to_in(v))).collect()),
    }
}

/// A value read from one document as a value to write into another, its yrs
/// type kept (text without its formatting: `data` holds none).
pub(super) fn out_to_in<T: ReadTxn>(txn: &T, out: Out) -> In {
    match out {
        Out::Any(any) => In::Any(any),
        Out::YText(text) => In::from(TextPrelim::new(text.get_string(txn))),
        Out::YArray(array) => In::Array(array.iter(txn).map(|item| out_to_in(txn, item)).collect()),
        Out::YMap(map) => In::Map(map.iter(txn).map(|(key, value)| (key.to_string(), out_to_in(txn, value))).collect()),
        // XML types, subdocuments and links are never written here.
        _ => In::Any(Any::Null),
    }
}

fn map_to_json<T: ReadTxn>(txn: &T, map: &MapRef) -> serde_json::Value {
    serde_json::Value::Object(map.iter(txn).map(|(key, value)| (key.to_string(), out_to_json(txn, value))).collect())
}

fn out_to_json<T: ReadTxn>(txn: &T, out: Out) -> serde_json::Value {
    use serde_json::Value;
    match out {
        Out::Any(any) => any_to_json(&any),
        Out::YText(text) => Value::String(text.get_string(txn)),
        Out::YArray(array) => Value::Array(array.iter(txn).map(|item| out_to_json(txn, item)).collect()),
        Out::YMap(map) => map_to_json(txn, &map),
        // XML types, subdocuments and links are never written here.
        _ => Value::Null,
    }
}

fn any_to_json(any: &Any) -> serde_json::Value {
    use serde_json::Value;
    match any {
        Any::Null | Any::Undefined => Value::Null,
        Any::Bool(b) => Value::Bool(*b),
        Any::Number(Number::Int(i)) => Value::from(*i),
        Any::Number(Number::Float(f)) => number_to_json(*f),
        Any::String(s) => Value::String(s.to_string()),
        Any::Buffer(bytes) => Value::Array(bytes.iter().map(|b| Value::from(*b)).collect()),
        Any::Array(items) => Value::Array(items.iter().map(any_to_json).collect()),
        Any::Map(fields) => Value::Object(fields.iter().map(|(k, v)| (k.clone(), any_to_json(v))).collect()),
    }
}

/// 2^63: the first double past `i64::MAX` (and `-2^63` is `i64::MIN`).
const TWO_TO_THE_63: f64 = 9_223_372_036_854_775_808.0;

/// A stored double as JSON: a whole number an `i64` holds is that integer,
/// anything else a float (NaN and the infinities, which JSON cannot hold,
/// are null).
///
/// A whole double is never written for an integer by this version, but it
/// is read back for one. yrs 0.28 writes a `Number::Int` past the 32-bit
/// range as a double whenever a double holds it exactly (lib0's float tags),
/// so `5_000_000_000` saved and loaded again is `Number::Float`; and a
/// document written by yrs 0.27 holds every whole number as a double.
/// Without this a plugin's integer would read back as `5000000000.0` once
/// saved, or as `3.0` when an older device wrote it, and the plugin's
/// integer fields would refuse it. A whole double is exactly one integer, so
/// reading it as that integer takes nothing for something else.
fn number_to_json(f: f64) -> serde_json::Value {
    use serde_json::Value;
    match whole_integer(f) {
        Some(i) => Value::from(i),
        None => serde_json::Number::from_f64(f).map(Value::Number).unwrap_or(Value::Null),
    }
}

/// The integer `f` is, when it is a whole number an `i64` holds.
fn whole_integer(f: f64) -> Option<i64> {
    (f.fract() == 0.0 && (-TWO_TO_THE_63..TWO_TO_THE_63).contains(&f)).then_some(f as i64)
}

/// Whether `stored` (read back from the document) already says `wanted`.
/// Numbers compare by value: a whole float reads back as an integer
/// ([`number_to_json`]), and `2.0` set over `2` writes nothing. Two integers
/// compare exactly, so integers beyond what a double holds are never taken
/// for each other.
fn same_json(stored: &serde_json::Value, wanted: &serde_json::Value) -> bool {
    use serde_json::Value;
    match (stored, wanted) {
        (Value::Number(a), Value::Number(b)) => match (a.as_f64(), b.as_f64()) {
            (Some(x), Some(y)) if a.is_f64() && b.is_f64() => x == y,
            // A float and an integer: the same only when the float is a whole
            // number, exactly that integer (what it reads back as).
            (Some(f), _) if a.is_f64() => whole_integer(f).is_some_and(|i| b.as_i64() == Some(i)),
            (_, Some(f)) if b.is_f64() => whole_integer(f).is_some_and(|i| a.as_i64() == Some(i)),
            _ => a == b,
        },
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_json(a, b)),
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(key, a)| b.get(key).is_some_and(|b| same_json(a, b)))
        }
        _ => stored == wanted,
    }
}
