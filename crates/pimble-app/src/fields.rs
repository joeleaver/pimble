//! A node's own fields (docs/SHEETS_CONTRACT.md section 8, decision 1): named
//! values on the node (a project's rate, a person's phone), which formulas
//! read as `'Note'!rate` and `[@project].rate`. Shown and edited in the
//! Properties panel (`crate::properties`, docs/PROPERTIES_CONTRACT.md), their
//! one home since the band under the pane's title went.
//!
//! Each field is one key of the node's `node` root (`pimble_crdt::FIELD_PREFIX`),
//! written by the backend on the node's document as the API holds it
//! (`BackendCommand::SetField`), so a write replaces the value it finds
//! there; this window's views of the node take the update it answers with,
//! and its row takes the field at once.

use pimble_core::{NodeId, StoreId};
use rinch::prelude::*;

use crate::protocol::BackendCommand;
use crate::state::AppStore;

/// The fields of node `node`, as this window has them, tracked.
fn fields_of(store: AppStore, node: Option<(StoreId, NodeId)>) -> Vec<(String, String)> {
    let Some((s, n)) = node else { return Vec::new() };
    store.get_node_signal(s, n).map(|sig| sig.with(|node| node.metadata.fields.clone())).unwrap_or_default()
}

/// Set field `name` of node `(store_id, node_id)` to `value` (`None` removes
/// it): refused with the sentence on a node this device may only read.
pub(crate) fn write(store: AppStore, store_id: StoreId, node_id: NodeId, name: &str, value: Option<&str>) {
    if !store.node_access(store_id, node_id).allows_write() {
        crate::events::show_notice(store, store.node_access(store_id, node_id).refusal().to_string());
        return;
    }
    let name = name.trim();
    if name.is_empty() {
        return;
    }
    // The same field in another case is that field.
    let existing = untracked(|| fields_of(store, Some((store_id, node_id))));
    let name = existing.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(n, _)| n.clone()).unwrap_or_else(|| name.to_string());
    store.send(BackendCommand::SetField { store_id, node_id, name: name.clone(), value: value.map(str::to_string) });
    // The row shows it at once (what the panel and formulas read); the
    // backend's answer brings the node as the write left it.
    if let Some(sig) = store.get_node_signal(store_id, node_id) {
        sig.update(|node| {
            node.metadata.fields.retain(|(n, _)| *n != name);
            if let Some(v) = value {
                node.metadata.fields.push((name.clone(), v.to_string()));
                node.metadata.fields.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{BackendEvent, BackendHandle};
    use crossbeam_channel::bounded;

    /// A field written from this window: asked of the backend under the name
    /// the node has it by (in whatever case it was typed), and shown on the
    /// row at once.
    #[test]
    fn a_field_write_is_the_backends_and_shows_at_once() {
        let store = AppStore::new();
        let (cmd_tx, commands) = bounded::<BackendCommand>(64);
        let (_event_tx, event_rx) = bounded::<BackendEvent>(1);
        store.backend.set(Some(BackendHandle { cmd_tx: cmd_tx.into(), event_rx }));
        let store_id = StoreId::new();
        let mut node = pimble_core::Node::document("Packing");
        node.metadata.fields = vec![("Rate".to_string(), "25".to_string())];
        let node_id = node.id;
        store.upsert_node(store_id, &node);

        write(store, store_id, node_id, " rate ", Some("30"));
        let sent: Vec<BackendCommand> = commands.try_iter().collect();
        assert!(
            matches!(sent.as_slice(), [BackendCommand::SetField { node_id: n, name, value: Some(v), .. }] if *n == node_id && name == "Rate" && v == "30"),
            "{sent:?}"
        );
        assert_eq!(untracked(|| fields_of(store, Some((store_id, node_id)))), vec![("Rate".to_string(), "30".to_string())]);

        write(store, store_id, node_id, "Rate", None);
        assert!(untracked(|| fields_of(store, Some((store_id, node_id)))).is_empty());
    }
}
