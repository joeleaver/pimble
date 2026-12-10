//! A document a [`Tree`] holds, as the tree hands it out
//! (docs/STRUCTURE_INDEX_CONTRACT.md section 3).
//!
//! The tree keeps an index entry beside every document it holds, so nothing
//! may write a held document without the tree knowing. `NodeDoc::edit` is
//! crate-private, but `NodeDoc::ydoc` and `NodeDoc::data_root` hand out the
//! yrs document itself, which a board, a sheet or a discussion clones and
//! writes through whenever it likes, past any guard. So a held document is
//! reached only as a [`HeldDoc`]: every public `NodeDoc` method but those two.
//! Writes go through a [`DocMut`], which refreshes the document's entry when
//! it is dropped. Plugin data reaches a held document the way `applyEdit`
//! sends it: built over a separate `NodeDoc` and merged with
//! [`Tree::apply_update`].
//!
//! ```compile_fail
//! # use pimble_core::NodeId;
//! let root = NodeId::new();
//! let tree = pimble_crdt::Tree::new(root, "Store", "2026-12-07T00:00:00Z").unwrap();
//! let _ = tree.doc(root).unwrap().ydoc();
//! ```
//!
//! ```compile_fail
//! # use pimble_core::NodeId;
//! let root = NodeId::new();
//! let tree = pimble_crdt::Tree::new(root, "Store", "2026-12-07T00:00:00Z").unwrap();
//! let _ = tree.doc(root).unwrap().data_root();
//! ```
//!
//! [`Tree`]: crate::Tree
//! [`Tree::apply_update`]: crate::Tree::apply_update

use std::ops::{Deref, DerefMut};

use pimble_core::metanode::{Metanode, Source};
use pimble_core::{Anchor, IndexUnit, NodeId, PimbleUrl};
use yrs::{ReadTxn, Transact};

use crate::blobs::BlobRef;
use crate::blocks::Block;
use crate::error::Result;
use crate::links::{LinkRef, Resolved, Spot};
use crate::markdown::{self, Echo, MarkdownEdit};
use crate::node_doc::{DataEdit, DataStep, NodeDoc, NodeFields, NodeUpdateEffect, Outline, SplitOff, SplitParts};

use super::StructureIndex;

/// A document a tree holds: a `NodeDoc` without its yrs handles.
#[repr(transparent)]
pub struct HeldDoc(NodeDoc);

/// A document's owner may read it as a held one: what takes either kind
/// (`impl AsRef<HeldDoc>`) reads through the forwarded reads alone.
impl AsRef<HeldDoc> for NodeDoc {
    fn as_ref(&self) -> &HeldDoc {
        HeldDoc::of(self)
    }
}

impl AsRef<HeldDoc> for HeldDoc {
    fn as_ref(&self) -> &HeldDoc {
        self
    }
}

impl HeldDoc {
    /// The tree's own document seen as a `HeldDoc`.
    pub(crate) fn of(doc: &NodeDoc) -> &HeldDoc {
        // SAFETY: `HeldDoc` is `repr(transparent)` over `NodeDoc`, so the two
        // have the same layout, and the reference keeps the borrow's lifetime.
        unsafe { &*(doc as *const NodeDoc as *const HeldDoc) }
    }

    /// [`HeldDoc::of`], borrowed to write.
    pub(crate) fn of_mut(doc: &mut NodeDoc) -> &mut HeldDoc {
        // SAFETY: as in `HeldDoc::of`; the borrow stays unique.
        unsafe { &mut *(doc as *mut NodeDoc as *mut HeldDoc) }
    }

    /// Whether yrs parked part of an update this document has not seen the
    /// start of (`ReadTxn::has_missing_updates`): the one read of the yrs
    /// document a holder needs.
    pub fn has_missing_updates(&self) -> bool {
        self.0.ydoc().transact().has_missing_updates()
    }

    /// A copy of the document, outside the tree: what a caller writes plugin
    /// data through before merging the update it answers with
    /// [`crate::Tree::apply_update`].
    pub fn to_doc(&self) -> Result<NodeDoc> {
        NodeDoc::load(&self.0.save())
    }

    /// [`NodeDoc::merged_as_saved`] of this document: a copy with `update`
    /// merged, as it reads once saved and loaded again.
    pub fn merged_as_saved(&self, update: &[u8]) -> Result<NodeDoc> {
        NodeDoc::merged_as_saved(Some(&self.0), update)
    }
}

/// A held document borrowed to write: derefs to [`HeldDoc`], and refreshes
/// the document's index entry when dropped (`Tree::doc_mut`).
pub struct DocMut<'a> {
    id: NodeId,
    doc: &'a mut NodeDoc,
    index: &'a mut StructureIndex,
}

impl<'a> DocMut<'a> {
    pub(crate) fn new(id: NodeId, doc: &'a mut NodeDoc, index: &'a mut StructureIndex) -> Self {
        Self { id, doc, index }
    }
}

impl Deref for DocMut<'_> {
    type Target = HeldDoc;

    fn deref(&self) -> &HeldDoc {
        HeldDoc::of(self.doc)
    }
}

impl DerefMut for DocMut<'_> {
    fn deref_mut(&mut self) -> &mut HeldDoc {
        HeldDoc::of_mut(self.doc)
    }
}

impl Drop for DocMut<'_> {
    fn drop(&mut self) {
        self.index.refresh(self.id, self.doc);
    }
}

/// Each method of `NodeDoc` forwarded to the one a `HeldDoc` wraps.
macro_rules! forward {
    (
        ref { $( fn $name:ident(&self $(, $arg:ident: $ty:ty)*) $(-> $ret:ty)?; )* }
        mut { $( fn $mname:ident(&mut self $(, $marg:ident: $mty:ty)*) $(-> $mret:ty)?; )* }
    ) => {
        impl HeldDoc {
            $(
                #[doc = concat!("[`NodeDoc::", stringify!($name), "`].")]
                pub fn $name(&self $(, $arg: $ty)*) $(-> $ret)? {
                    self.0.$name($($arg),*)
                }
            )*
            $(
                #[doc = concat!("[`NodeDoc::", stringify!($mname), "`].")]
                pub fn $mname(&mut self $(, $marg: $mty)*) $(-> $mret)? {
                    self.0.$mname($($marg),*)
                }
            )*
        }
    };
}

forward! {
    ref {
        fn save(&self) -> Vec<u8>;
        fn state_vector(&self) -> Vec<u8>;
        fn diff_since(&self, state_vector: &[u8]) -> Result<Vec<u8>>;
        fn missing(&self) -> Option<Vec<u8>>;
        fn delete_set_digest(&self) -> [u8; 32];
        fn waiting_digest(&self) -> Option<[u8; 32]>;
        fn diff_if_peer_lacks_it(&self, remote_sv: &[u8], remote_diff: &[u8]) -> Result<Option<Vec<u8>>>;
        fn attached_to(&self) -> Option<NodeId>;
        fn is_initialised(&self) -> bool;
        fn fields(&self) -> Result<NodeFields>;
        fn stored_fields(&self) -> Result<NodeFields>;
        fn text_tags(&self) -> Vec<String>;
        fn text_tag_counts(&self) -> Vec<(String, usize)>;
        fn metanode(&self) -> Option<Metanode>;
        fn node_fields(&self) -> Vec<(String, String)>;
        fn children(&self) -> Vec<NodeId>;
        fn data_json(&self) -> serde_json::Value;
        fn board_units(&self) -> Vec<IndexUnit>;
        fn text(&self) -> String;
        fn units(&self) -> Vec<IndexUnit>;
        fn links(&self) -> Vec<LinkRef>;
        fn mentions(&self) -> Vec<pimble_core::mention::Mention>;
        fn mentions_added_by(&self, update: &[u8], writer: Option<&str>) -> Result<Vec<pimble_core::mention::Mention>>;
        fn blob_refs(&self) -> Vec<BlobRef>;
        fn pictures(&self) -> Vec<pimble_core::BlobUrl>;
        fn anchor_at(&self, spot: Spot) -> Option<Anchor>;
        fn sticky_at_quote(&self, quote: &str) -> Result<Vec<u8>>;
        fn textblock_texts(&self) -> Vec<String>;
        fn sticky_after_change(&self, before: &[String]) -> Option<Vec<u8>>;
        fn resolve_anchor(&self, anchor: &Anchor) -> Option<Resolved>;
        fn blocks(&self) -> Result<Vec<Block>>;
        fn may_place(&self, update: &[u8]) -> Result<bool>;
        fn markdown(&self) -> Result<String>;
        fn preview_markdown(&self, edit: MarkdownEdit<'_>) -> Result<Vec<Echo>>;
        fn outline(&self) -> Result<Outline>;
        fn section_markdown(&self, name: &str) -> Result<(markdown::Heading, String)>;
        fn blocks_markdown(&self, from: usize, to: usize) -> Result<(String, usize)>;
        fn split_parts(&self, level: Option<i64>) -> Result<SplitParts>;
        fn held_canvases(&self) -> std::collections::HashSet<String>;
    }
    mut {
        fn apply_update(&mut self, update: &[u8]) -> Result<NodeUpdateEffect>;
        fn set_aside_parked(&mut self) -> Option<Vec<u8>>;
        fn init_attached(&mut self, node_type: &str, title: &str, host: NodeId, now: &str) -> Result<()>;
        fn init(&mut self, node_type: &str, title: &str, parent_id: Option<NodeId>, now: &str) -> Result<()>;
        fn remove_hashtag(&mut self, tag: &str) -> Result<usize>;
        fn set_all_tags(&mut self, wanted: &[String], now: &str) -> Result<()>;
        fn set_title(&mut self, title: &str, now: &str) -> Result<()>;
        fn set_node_type(&mut self, node_type: &str, now: &str) -> Result<()>;
        fn set_parent_id(&mut self, parent_id: Option<NodeId>, now: &str) -> Result<()>;
        fn set_tags(&mut self, tags: &[String], now: &str) -> Result<()>;
        fn set_custom(&mut self, key: &str, value: &serde_json::Value, now: &str) -> Result<()>;
        fn set_field(&mut self, name: &str, value: Option<&str>, now: &str) -> Result<()>;
        fn set_metanode_viewer(&mut self, viewer: Option<&str>, now: &str) -> Result<()>;
        fn set_metanode_source(&mut self, source: Option<&Source>, now: &str) -> Result<()>;
        fn remove_custom(&mut self, key: &str, now: &str) -> Result<bool>;
        fn set_timestamps(&mut self, created_at: &str, modified_at: &str) -> Result<()>;
        fn touch_modified(&mut self, now: &str) -> Result<()>;
        fn set_deleted(&mut self, at: Option<&str>) -> Result<()>;
        fn insert_child(&mut self, at: usize, id: NodeId) -> Result<()>;
        fn remove_child(&mut self, id: NodeId) -> Result<bool>;
        fn remove_child_at(&mut self, at: usize) -> Result<()>;
        fn set_data(&mut self, key: &str, value: &serde_json::Value) -> Result<()>;
        fn edit_data(&mut self, path: &[DataStep<'_>], edit: DataEdit<'_>) -> Result<bool>;
        fn replace_plain_text(&mut self, text: &str) -> Result<Vec<u8>>;
        fn append_blocks(&mut self, blocks: &[Block]) -> Result<Vec<u8>>;
        fn move_pictures(&mut self, from: pimble_core::StoreId, to: pimble_core::StoreId) -> Result<Option<Vec<u8>>>;
        fn adopt_canvas_urls(&mut self) -> Result<Option<Vec<u8>>>;
        fn write_markdown(&mut self, md: &str) -> Result<Vec<u8>>;
        fn append_markdown(&mut self, md: &str) -> Result<Vec<u8>>;
        fn edit_markdown(&mut self, edit: MarkdownEdit<'_>) -> Result<(Vec<u8>, Vec<Echo>)>;
        fn insert_markdown_after(&mut self, quote: &str, after_section: bool, md: &str) -> Result<Vec<u8>>;
        fn replace_section_markdown(&mut self, heading: &str, md: &str) -> Result<Vec<u8>>;
        fn replace_text(&mut self, quote: &str, text: &str) -> Result<Vec<u8>>;
        fn replace_block_markdown(&mut self, quote: &str, md: &str) -> Result<Vec<u8>>;
        fn remove_section(&mut self, heading: &str) -> Result<Vec<u8>>;
        fn cut_parts(&mut self, level: i64, links: Option<&str>) -> Result<Vec<u8>>;
        fn replace_content_markdown(&mut self, md: &str) -> Result<Vec<u8>>;
        fn remove_embeds(&mut self, attr: &str, value: &str) -> Result<Vec<u8>>;
        fn split_off(&mut self, sticky: &[u8]) -> Result<SplitOff>;
        fn append_content_of(&mut self, other: &NodeDoc) -> Result<()>;
        fn copy_data_keys(&mut self, from: &NodeDoc, keys: &[String]);
        fn set_became(&mut self, url: &PimbleUrl);
    }
}
