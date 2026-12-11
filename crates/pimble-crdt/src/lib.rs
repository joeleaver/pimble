//! Pimble CRDT - yrs documents for nodes and the tree over them
//!
//! This crate provides:
//! - The node document (`NodeDoc`): one yrs document per node holding its
//!   rich text, its place in the tree, its metadata and a plugin's JSON
//!   (docs/NODE_DOCUMENT_CONTRACT.md)
//! - The tree over node documents (`Tree`): the operations, validation and
//!   repair, each edit reported per document (`TreeEdit`); a node never leaves
//!   a share, so a move that would is a transplant (docs/MOVE_CONTRACT.md)
//! - The rules every holder of a store's documents applies alike (`rules`):
//!   notifications from a merge, scope repair, the documents' root, Recently
//!   Deleted, link hops, node assembly, move checks
//! - A query metanode's match (`matching`): its conditions judged over a
//!   node's entry, and the walk, order and limit, on the server and the client
//! - The previous layout, until wave 2 switches the workspace over: per-node
//!   content documents (`ContentDoc`) and the store document (`StoreDocument`)
//! - Shared error types

pub mod blobs;
pub mod blocks;
pub mod content_doc;
mod content_edits;
pub mod error;
pub mod hashtags;
pub mod index;
pub mod links;
pub mod markdown;
pub mod matching;
pub mod mentions;
pub mod node_doc;
pub mod numbers;
pub mod root_watch;
pub mod order;
pub mod rules;
pub mod store_document;
pub mod text_roles;
pub mod tree;
mod sync_util;

pub use blocks::{blocks_from_plain_text, Align, Block, Image, Inline, ListItem, Mark, Run, TableCell, TableRow};
pub use blobs::BlobRef;
pub use content_doc::*;
/// The identity a document's content edits are written as, between edits
/// ([`NodeDoc::take_editor`], [`NodeDoc::lend_editor`]).
pub use rinch_editor_collab::Parked;
pub use error::*;
pub use node_doc::{DataEdit, DataStep, NodeDoc, NodeFields, NodeUpdateEffect, Outline, SplitOff, SplitPart, SplitParts, READS_DIFFERENTLY_ONCE_SAVED, ROOT_CHILDREN, ROOT_DATA, ROOT_NODE};
pub use store_document::*;
pub use numbers::{any_f64, number_f64, out_f64};
pub use root_watch::RootWatch;
pub use links::{LinkRef, Resolved, Spot};
pub use rules::{derive_changes, move_order, DeletedEntry, LinkHop, LinkWalk, MoveRefused, NodeChange};
pub use tree::{Cutting, CuttingNode, Planted, Tree, TreeEdit, Woke};
pub use index::{entry_of_node, DataKinds, DocMut, Entry, EntryVersion, HeldDoc, StructureIndex};
pub use sync_util::{advance_state_vector, canonical_state_vector, continues_from, describe_state_vector, empty_state_vector, holds_any_of, state_vector_exceeds};
