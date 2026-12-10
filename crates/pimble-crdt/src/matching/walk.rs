//! Where a match looks and what it answers (docs/QUERY_METANODES_CONTRACT.md
//! section 3): the nodes below a store's tops, walked over the structure
//! index, then sorted, each once, and cut to the limit. The server's
//! `matchNodes` and a client holding a store's documents walk with this.

use std::collections::HashSet;

use pimble_core::internal::internal_kind;
use pimble_core::metanode::Order;
use pimble_core::{node_types, NodeId, StoreId};

use super::{compare, Key, Matcher};
use crate::index::{Entry, HeldDoc};
use crate::node_doc::NodeFields;
use crate::Tree;

/// One node a match found, with what it is sorted by.
#[derive(Debug, Clone)]
pub struct Hit {
    pub store: StoreId,
    pub node: NodeId,
    pub key: Key,
    /// Its title, trimmed and lowercased: the order's tie-break.
    pub title: String,
}

/// The live nodes below `tops` in `tree` (the documents of `store`) that
/// every condition of `matcher` holds for, each with its key for `order`.
/// A store's own nodes only: a mount is judged as a node and not entered,
/// and an internal node (a theme) and what is under it are passed over
/// (docs/THEMES_CONTRACT.md section 3.1a).
///
/// `reaches` says which nodes the asker may read: one it may not is neither
/// judged nor entered, and neither is a top it may not read. `skip` names
/// nodes that are entered but never found (the metanode, what is above it,
/// its own children).
///
/// A node whose judgement needs its text or links (a text or links-to
/// condition, the others holding) while its document is at rest is not
/// judged here: it goes into `at_rest`, for the caller to read and judge with
/// [`judge_document`] (docs/DOCS_AT_REST_CONTRACT.md section 6).
#[allow(clippy::too_many_arguments)]
pub fn find_in_tree(
    tree: &Tree,
    store: StoreId,
    tops: &[NodeId],
    matcher: &Matcher,
    order: &Order,
    reaches: &dyn Fn(NodeId) -> bool,
    skip: &dyn Fn(NodeId) -> bool,
    at_rest: &mut Vec<NodeId>,
) -> Vec<Hit> {
    let mut hits = Vec::new();
    let mut stack: Vec<NodeId> = tops.iter().copied().filter(|&top| reaches(top)).collect();
    let mut seen = HashSet::new();
    while let Some(at) = stack.pop() {
        if !seen.insert(at) {
            continue;
        }
        for id in tree.get_children(at).unwrap_or_default() {
            if !reaches(id) {
                continue;
            }
            let Some(entry) = tree.entry(id) else { continue };
            let Some(fields) = entry.fields.as_ref() else { continue };
            if internal_kind(&fields.node_type).is_some() {
                continue;
            }
            if fields.node_type != node_types::MOUNT {
                stack.push(id);
            }
            if skip(id) || fields.deleted_at.is_some() {
                continue;
            }
            match tree.resident(id) {
                None if matcher.reads_documents() => {
                    if matcher.may_match(fields) {
                        at_rest.push(id);
                    }
                }
                doc => {
                    if matcher.matches(entry, || doc) {
                        hits.push(hit(store, id, fields, matcher, order));
                    }
                }
            }
        }
    }
    hits
}

/// The hit `id` is when its document `doc` (read by the caller, for a node
/// [`find_in_tree`] left in `at_rest`) satisfies every condition of `matcher`.
pub fn judge_document(store: StoreId, id: NodeId, entry: &Entry, doc: &HeldDoc, matcher: &Matcher, order: &Order) -> Option<Hit> {
    let fields = entry.fields.as_ref()?;
    matcher.matches(entry, || Some(doc)).then(|| hit(store, id, fields, matcher, order))
}

fn hit(store: StoreId, id: NodeId, fields: &NodeFields, matcher: &Matcher, order: &Order) -> Hit {
    Hit { store, node: id, key: matcher.key(order, fields), title: fields.title.trim().to_lowercase() }
}

/// `hits` in the match's order, each node once, at most `limit` of them.
pub fn rank(hits: &mut Vec<Hit>, descending: bool, limit: usize) {
    hits.sort_by(|a, b| compare((&a.key, &a.title, a.node), (&b.key, &b.title, b.node), descending));
    hits.dedup_by_key(|h| (h.store, h.node));
    hits.truncate(limit);
}
