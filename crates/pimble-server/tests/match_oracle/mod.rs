//! The client's query-metanode match as it was before the matcher moved to
//! the server (docs/STRUCTURE_INDEX_CONTRACT.md section 8, D5), kept as the
//! oracle `matchNodes` must agree with: every condition judged over a
//! node's whole document, the walk over `getChildren`'s whole documents,
//! then sort, dedup and limit. Written apart from `pimble_crdt::matching`
//! on purpose, so a change there cannot change what the server is held to.

use std::cmp::Ordering;
use std::collections::HashSet;

use chrono::NaiveDate;
use pimble_client::PimbleClient;
use pimble_core::internal::internal_kind;
use pimble_core::metanode::{parse_node_ref, tag_key, Condition, FieldOp, Order, Query};
use pimble_core::{node_types, NodeId, StoreId};
use pimble_crdt::{NodeDoc, NodeFields};
use pimble_sheet::input::parse_input;
use pimble_sheet::{ColumnType, Stored};

#[derive(Debug, Clone, PartialEq)]
enum Value {
    Number(f64),
    Date(String),
    Text(String),
}

impl Value {
    fn read(text: &str, today: NaiveDate) -> Option<Value> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let none = |_: &str| None;
        if let Some(Stored::Number(n)) = parse_input(&ColumnType::Number, text, today, &none) {
            return Some(Value::Number(n));
        }
        if let Some(Stored::Date(d)) = parse_input(&ColumnType::Date, text, today, &none) {
            return Some(Value::Date(d));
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

    fn compare(&self, other: &Value) -> Option<Ordering> {
        match (self, other) {
            (Value::Number(a), Value::Number(b)) => a.partial_cmp(b),
            (Value::Date(a), Value::Date(b)) => Some(a.cmp(b)),
            (Value::Text(a), Value::Text(b)) => Some(a.cmp(b)),
            _ => None,
        }
    }

    fn total(&self, other: &Value) -> Ordering {
        self.compare(other).unwrap_or_else(|| self.rank().cmp(&other.rank()))
    }
}

enum Prepared {
    Tag(String),
    NoTag(String),
    Type(String),
    Field { name: String, is: FieldOp, value: Option<Value> },
    Text(Vec<String>),
    LinksTo(Option<(StoreId, NodeId)>),
    Nothing,
}

pub struct Matcher {
    conditions: Vec<Prepared>,
    today: NaiveDate,
}

impl Matcher {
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
        Some(Matcher { conditions, today })
    }

    /// Every condition over the whole document: its stored fields, and its
    /// text for the #hashtags, the words and the links.
    fn matches(&self, doc: &NodeDoc, fields: &NodeFields) -> bool {
        let text_tags = doc.text_tags();
        let tagged = |tag: &str| fields.tags.iter().chain(&text_tags).any(|t| tag_key(t) == tag);
        let haystack = format!("{}\n{}", fields.title, doc.text()).to_lowercase();
        self.conditions.iter().all(|c| match c {
            Prepared::Nothing => false,
            Prepared::Tag(tag) => tagged(tag),
            Prepared::NoTag(tag) => !tagged(tag),
            Prepared::Type(t) => is_type(fields, t),
            Prepared::Field { name, is, value } => self.field_holds(fields, name, *is, value.as_ref()),
            Prepared::Text(words) => words.iter().all(|w| haystack.contains(w.as_str())),
            Prepared::LinksTo(target) => {
                let Some((store, node)) = target else { return false };
                doc.links().iter().any(|l| l.target.store == *store && l.target.node == *node)
            }
        })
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

    fn key(&self, order: &Order, fields: &NodeFields) -> Key {
        match order {
            Order::Title => Key::Value(Some(Value::Text(fields.title.trim().to_lowercase()))),
            Order::Modified => Key::Time(millis(&fields.modified_at)),
            Order::Created => Key::Time(millis(&fields.created_at)),
            Order::Field(name) => Key::Value(field_value(fields, &name.trim().to_lowercase()).and_then(|v| Value::read(v, self.today))),
        }
    }
}

fn field_value<'a>(fields: &'a NodeFields, name_lower: &str) -> Option<&'a str> {
    fields.fields.iter().find(|(n, _)| n.trim().to_lowercase() == name_lower).map(|(_, v)| v.as_str())
}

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

enum Key {
    Time(i64),
    Value(Option<Value>),
}

fn compare(a: (&Key, &str, NodeId), b: (&Key, &str, NodeId), descending: bool) -> Ordering {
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

/// What the client found for `query` in `places` (each a store and its
/// tops), as it found it walking whole documents: the live nodes below the
/// tops, a mount judged and not entered, an internal node passed over, none
/// of `skip`, in the match's order, each once, cut to the limit.
pub async fn find(
    client: &PimbleClient,
    places: &[(StoreId, Vec<NodeId>)],
    query: &Query,
    skip: &HashSet<(StoreId, NodeId)>,
    today: NaiveDate,
) -> Vec<(StoreId, NodeId)> {
    let Query::Match { order, descending, limit, .. } = query else { return Vec::new() };
    let Some(matcher) = Matcher::of(query, today) else { return Vec::new() };
    let mut hits: Vec<(StoreId, NodeId, Key, String)> = Vec::new();
    for (store, tops) in places {
        let mut stack: Vec<NodeId> = tops.clone();
        let mut seen = HashSet::new();
        while let Some(at) = stack.pop() {
            if !seen.insert(at) {
                continue;
            }
            let Ok((_, children)) = client.get_children(*store, at).await else { continue };
            for child in children {
                let Ok(doc) = NodeDoc::load(&child.content) else { continue };
                let Ok(fields) = doc.stored_fields() else { continue };
                if internal_kind(&fields.node_type).is_some() {
                    continue;
                }
                if child.node_type != node_types::MOUNT {
                    stack.push(child.id);
                }
                if !skip.contains(&(*store, child.id)) && fields.deleted_at.is_none() && matcher.matches(&doc, &fields) {
                    hits.push((*store, child.id, matcher.key(order, &fields), fields.title.trim().to_lowercase()));
                }
            }
        }
    }
    hits.sort_by(|a, b| compare((&a.2, &a.3, a.1), (&b.2, &b.3, b.1), *descending));
    hits.dedup_by_key(|h| (h.0, h.1));
    hits.truncate((*limit).clamp(1, pimble_core::metanode::MAX_LIMIT) as usize);
    hits.into_iter().map(|h| (h.0, h.1)).collect()
}
