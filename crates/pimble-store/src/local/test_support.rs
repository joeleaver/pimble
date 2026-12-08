//! Helpers the store's tests share.

use std::path::{Path, PathBuf};

use pimble_core::{Node, NodeId};
use pimble_crdt::NodeDoc;

pub(super) fn node_file(store_path: &Path, id: NodeId) -> PathBuf {
    store_path.join("nodes").join(format!("{}.yrs", id))
}

pub(super) fn text_of(node: &Node) -> String {
    NodeDoc::text_of(&node.content)
}
