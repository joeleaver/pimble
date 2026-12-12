//! Cells and node references between the model and yrs values.

use super::*;

pub(super) fn node_to_any(n: &NodeRef) -> Any {
    Any::Array(Arc::from(vec![Any::String(n.store.0.to_string().into()), Any::String(n.node.0.to_string().into())]))
}

pub(super) fn any_to_node(a: &Any) -> Option<NodeRef> {
    let Any::Array(items) = a else { return None };
    match &items[..] {
        [Any::String(s), Any::String(n)] => Some(NodeRef {
            store: StoreId(uuid::Uuid::parse_str(s).ok()?),
            node: NodeId(uuid::Uuid::parse_str(n).ok()?),
        }),
        _ => None,
    }
}

fn tagged(key: &str, value: Any) -> Any {
    let mut m = HashMap::new();
    m.insert(key.to_string(), value);
    Any::Map(Arc::new(m))
}

pub(super) fn stored_to_any(v: &Stored) -> Any {
    match v {
        Stored::Number(n) => Any::from(*n),
        Stored::Text(s) => Any::String(s.as_str().into()),
        Stored::Date(d) => tagged(DATE, Any::String(d.as_str().into())),
        Stored::Row(id) => tagged(ROW, Any::String(id.as_str().into())),
        Stored::Node(n) => tagged(NODE, node_to_any(n)),
        Stored::Unparsed(t) => tagged(TYPED, Any::String(t.as_str().into())),
    }
}

/// A cell, when it is shaped like one.
pub(super) fn any_to_stored(a: &Any) -> Option<Stored> {
    match a {
        Any::Number(n) => Some(Stored::Number(pimble_crdt::number_f64(*n))),
        Any::String(s) => Some(Stored::Text(s.to_string())),
        Any::Map(m) => {
            if let Some(Any::String(s)) = m.get(DATE) {
                Some(Stored::Date(s.to_string()))
            } else if let Some(Any::String(s)) = m.get(ROW) {
                Some(Stored::Row(s.to_string()))
            } else if let Some(n) = m.get(NODE) {
                any_to_node(n).map(Stored::Node)
            } else if let Some(Any::String(s)) = m.get(TYPED) {
                Some(Stored::Unparsed(s.to_string()))
            } else {
                None
            }
        }
        _ => None,
    }
}
