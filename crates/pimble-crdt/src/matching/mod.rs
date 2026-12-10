//! A query metanode's match (docs/QUERY_METANODES_CONTRACT.md section 3):
//! its conditions and order, judged over one node's entry and, only when a
//! condition needs it, its document. Pure and wasm-safe, so the server
//! (`matchNodes`, docs/STRUCTURE_INDEX_CONTRACT.md section 8) and the client
//! judge with this one copy.
//!
//! Tag, no-tag, type and field conditions read the entry (its entered tags
//! and the text's tags, which the index derives); text and links-to
//! conditions read the document, and only for a node every cheaper
//! condition let through ([`Matcher::of`] orders them by cost).

use std::cmp::Ordering;

use chrono::NaiveDate;
use pimble_core::metanode::{parse_node_ref, tag_key, Condition, FieldOp, Order, Query};
use pimble_core::{node_types, typed, NodeId, StoreId};
use serde::{Deserialize, Serialize};

use crate::index::{Entry, HeldDoc};
use crate::node_doc::NodeFields;

mod walk;

pub use walk::{find_in_tree, judge_document, rank, Hit};

/// A value as a person typed it, read the way a sheet reads typing: a number
/// (`$1,200`), else a date (`Friday`, `2026-11-06`), else text (any case).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Value {
    Number(f64),
    Date(String),
    Text(String),
}

impl Value {
    pub fn read(text: &str, today: NaiveDate) -> Option<Value> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        if let Some(n) = typed::number(text) {
            return Some(Value::Number(n));
        }
        if let Some(d) = typed::date(text, today) {
            return Some(Value::Date(d.format("%Y-%m-%d").to_string()));
        }
        Some(Value::Text(text.to_lowercase()))
    }

    fn rank(&self) -> u8 {
        match self {
            Value::Number(_) => 0,
            Value::Date(_) => 1,
            Value::Text(_) => 2,
        }
    }

    /// Two values of one kind compared; `None` across kinds.
    fn compare(&self, other: &Value) -> Option<Ordering> {
        match (self, other) {
            (Value::Number(a), Value::Number(b)) => a.partial_cmp(b),
            (Value::Date(a), Value::Date(b)) => Some(a.cmp(b)),
            (Value::Text(a), Value::Text(b)) => Some(a.cmp(b)),
            _ => None,
        }
    }

    /// An order over every value: numbers, then dates, then text.
    fn total(&self, other: &Value) -> Ordering {
        self.compare(other).unwrap_or_else(|| self.rank().cmp(&other.rank()))
    }
}

/// One condition, read once for the whole walk.
#[derive(Debug)]
enum Prepared {
    Tag(String),
    NoTag(String),
    Type(String),
    Field { name: String, is: FieldOp, value: Option<Value> },
    Text(Vec<String>),
    LinksTo(Option<(StoreId, NodeId)>),
    /// A condition still being filled in ([`Condition::is_blank`]): it holds
    /// for nothing.
    Nothing,
}

impl Prepared {
    /// Cheap ones first: the document is read only for a node the entry let through.
    fn cost(&self) -> u8 {
        match self {
            Prepared::Nothing => 0,
            Prepared::Tag(_) | Prepared::NoTag(_) | Prepared::Type(_) | Prepared::Field { .. } => 0,
            Prepared::Text(_) => 1,
            Prepared::LinksTo(_) => 2,
        }
    }
}

/// A node's document, loaded the first time a condition asks for it and
/// not at all when none does.
struct Lazy<F, D> {
    load: Option<F>,
    doc: Option<D>,
}

impl<F: FnOnce() -> Option<D>, D: AsRef<HeldDoc>> Lazy<F, D> {
    fn get(&mut self) -> Option<&HeldDoc> {
        if let Some(load) = self.load.take() {
            self.doc = load();
        }
        self.doc.as_ref().map(AsRef::as_ref)
    }
}

/// A match's conditions, ready to judge nodes with.
#[derive(Debug)]
pub struct Matcher {
    conditions: Vec<Prepared>,
    today: NaiveDate,
}

impl Matcher {
    /// `None` for a query that is not a match, or one with a condition this
    /// version does not know (it would find too much without it). `today` is
    /// the date the person sees, which a date typed as `Friday` is read from.
    pub fn of(query: &Query, today: NaiveDate) -> Option<Matcher> {
        let Query::Match { all, .. } = query else { return None };
        let mut conditions = Vec::new();
        for c in all {
            if c.is_blank() {
                conditions.push(Prepared::Nothing);
                continue;
            }
            conditions.push(match c {
                Condition::Tag { tag } => Prepared::Tag(tag_key(tag)),
                Condition::NoTag { no_tag } => Prepared::NoTag(tag_key(no_tag)),
                Condition::Type { node_type } => Prepared::Type(node_type.trim().to_lowercase()),
                Condition::Field { field, is, value } => Prepared::Field {
                    name: field.trim().to_lowercase(),
                    is: *is,
                    value: value.as_deref().and_then(|v| Value::read(v, today)),
                },
                Condition::Text { text } => Prepared::Text(text.split_whitespace().map(str::to_lowercase).collect()),
                Condition::LinksTo { links_to } => Prepared::LinksTo(parse_node_ref(links_to)),
                Condition::Later(_) => return None,
            });
        }
        conditions.sort_by_key(Prepared::cost);
        Some(Matcher { conditions, today })
    }

    /// Whether a condition reads the document (a text or links-to one).
    pub fn reads_documents(&self) -> bool {
        self.conditions.iter().any(|c| matches!(c, Prepared::Text(_) | Prepared::LinksTo(_)))
    }

    /// Whether every condition that reads no document holds for `fields`:
    /// a node for which this is false matches nothing, whatever its document
    /// says.
    pub fn may_match(&self, fields: &NodeFields) -> bool {
        self.conditions.iter().all(|condition| match condition {
            Prepared::Text(_) | Prepared::LinksTo(_) => true,
            other => self.holds_without_document(fields, other),
        })
    }

    /// Whether every condition holds for the node `entry` describes. `doc`
    /// reaches its document, and is called at most once, only when a text
    /// or links-to condition is reached; a document it cannot reach holds
    /// for neither. An entry whose document has no `node` root yet matches
    /// nothing.
    pub fn matches<D: AsRef<HeldDoc>>(&self, entry: &Entry, doc: impl FnOnce() -> Option<D>) -> bool {
        match entry.fields.as_ref() {
            Some(fields) => self.matches_fields(fields, doc),
            None => false,
        }
    }

    /// [`Matcher::matches`] over a node's fields as an entry holds them:
    /// `text_tags` filled from the text ([`crate::NodeDoc::fields`]), since a
    /// tag condition holds for a #hashtag in the text as for an entered tag
    /// (docs/HASHTAGS_CONTRACT.md).
    pub fn matches_fields<D: AsRef<HeldDoc>>(&self, fields: &NodeFields, doc: impl FnOnce() -> Option<D>) -> bool {
        let mut doc = Lazy { load: Some(doc), doc: None };
        let mut haystack: Option<String> = None;
        for condition in &self.conditions {
            let holds = match condition {
                Prepared::Text(words) => {
                    if haystack.is_none() {
                        haystack = doc.get().map(|d| format!("{}\n{}", fields.title, d.text()).to_lowercase());
                    }
                    haystack.as_deref().is_some_and(|text| words.iter().all(|w| text.contains(w.as_str())))
                }
                Prepared::LinksTo(target) => match (target, doc.get()) {
                    (Some((store, node)), Some(d)) => d.links().iter().any(|l| l.target.store == *store && l.target.node == *node),
                    _ => false,
                },
                other => self.holds_without_document(fields, other),
            };
            if !holds {
                return false;
            }
        }
        true
    }

    /// A condition that reads no document, judged on `fields`.
    fn holds_without_document(&self, fields: &NodeFields, condition: &Prepared) -> bool {
        match condition {
            Prepared::Nothing => false,
            Prepared::Tag(tag) => tagged(fields, tag),
            Prepared::NoTag(tag) => !tagged(fields, tag),
            Prepared::Type(t) => is_type(fields, t),
            Prepared::Field { name, is, value } => self.field_holds(fields, name, *is, value.as_ref()),
            Prepared::Text(_) | Prepared::LinksTo(_) => unreachable!("a condition that reads the document"),
        }
    }

    fn field_holds(&self, fields: &NodeFields, name: &str, is: FieldOp, value: Option<&Value>) -> bool {
        let have = field_value(fields, name).and_then(|v| Value::read(v, self.today));
        match is {
            FieldOp::Set => have.is_some(),
            FieldOp::Empty => have.is_none(),
            _ => {
                let (Some(have), Some(want)) = (have, value) else { return false };
                let Some(order) = have.compare(want) else { return false };
                match is {
                    FieldOp::Less => order == Ordering::Less,
                    FieldOp::AtMost => order != Ordering::Greater,
                    FieldOp::Equal => order == Ordering::Equal,
                    FieldOp::AtLeast => order != Ordering::Less,
                    FieldOp::More => order == Ordering::Greater,
                    FieldOp::Set | FieldOp::Empty => unreachable!(),
                }
            }
        }
    }

    /// What `order` sorts this node by.
    pub fn key(&self, order: &Order, fields: &NodeFields) -> Key {
        match order {
            Order::Title => Key::Value(Some(Value::Text(fields.title.trim().to_lowercase()))),
            Order::Modified => Key::Time(millis(&fields.modified_at)),
            Order::Created => Key::Time(millis(&fields.created_at)),
            Order::Field(name) => Key::Value(field_value(fields, &name.trim().to_lowercase()).and_then(|v| Value::read(v, self.today))),
        }
    }
}

/// Whether the node is tagged `tag` (a [`tag_key`]): an entered tag or a
/// #hashtag in its text.
fn tagged(fields: &NodeFields, tag: &str) -> bool {
    fields.tags.iter().chain(&fields.text_tags).any(|t| tag_key(t) == tag)
}

/// A node's field by name, any case.
fn field_value<'a>(fields: &'a NodeFields, name_lower: &str) -> Option<&'a str> {
    fields.fields.iter().find(|(n, _)| n.trim().to_lowercase() == name_lower).map(|(_, v)| v.as_str())
}

/// What a type condition names, as stored: a canvas is a `board` (and the
/// old `canvas` and `image` types), a kanban a metanode with that viewer.
fn is_type(fields: &NodeFields, wanted: &str) -> bool {
    match wanted {
        "canvas" => [node_types::BOARD, node_types::CANVAS, node_types::IMAGE].contains(&fields.node_type.as_str()),
        "kanban" => fields.metanode_viewer.as_deref().map(str::trim) == Some("kanban"),
        other => fields.node_type.eq_ignore_ascii_case(other),
    }
}

fn millis(raw: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(raw).map(|t| t.timestamp_millis()).unwrap_or(0)
}

/// What a found node is sorted by. It travels with each hit `matchNodes`
/// answers, so hits from several servers merge in exactly the order one
/// would have given them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Key {
    Time(i64),
    /// `None` (a field the node does not have) always sorts last.
    Value(Option<Value>),
}

/// `a` before `b` in a match's order: by key (reversed when `descending`,
/// except that a missing value stays last), then by title, then by id, so
/// the order is the same every time.
pub fn compare(a: (&Key, &str, NodeId), b: (&Key, &str, NodeId), descending: bool) -> Ordering {
    let flip = |o: Ordering| if descending { o.reverse() } else { o };
    let by_key = match (a.0, b.0) {
        (Key::Time(x), Key::Time(y)) => flip(x.cmp(y)),
        (Key::Value(Some(x)), Key::Value(Some(y))) => flip(x.total(y)),
        (Key::Value(Some(_)), Key::Value(None)) => Ordering::Less,
        (Key::Value(None), Key::Value(Some(_))) => Ordering::Greater,
        _ => Ordering::Equal,
    };
    by_key.then_with(|| a.1.cmp(b.1)).then_with(|| a.2.to_string().cmp(&b.2.to_string()))
}

#[cfg(test)]
mod tests;
