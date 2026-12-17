//! Splitting a text node in two at the caret, and joining the node below into
//! one (docs/SPLIT_CONTRACT.md). Each is made of the API's ordinary writes (one
//! `createNode`, `applyEdit`s, moves, one delete), so every client sees them
//! as it sees any edit.

use pimble_core::{node_types, NodeId, PimbleUrl, Place};
use pimble_crdt::NodeDoc;

use crate::backend::{NodeInit, Unsaved};
use crate::{Addr, ApiError, Pimble};

/// What a split made: the new node, and the updates this client's own views
/// of each node take (the server relays a write to everyone but its sender).
#[derive(Debug, Clone)]
pub struct Split {
    pub new: Addr,
    pub kept_delta: Option<Vec<u8>>,
    /// Said of the new note.
    pub unsaved: Unsaved,
}

/// What a join did: the node joined in (now deleted, its links leading to
/// the node it joined), and the update for this client's own views.
#[derive(Debug, Clone)]
pub struct Joined {
    pub gone: Addr,
    pub delta: Option<Vec<u8>>,
    /// Said of the deletion, or of the children's moves.
    pub unsaved: Unsaved,
}

/// What splitting a note by its headings made: each section's new child, in
/// order, with its title, and the heading level it split at.
#[derive(Debug, Clone)]
pub struct SplitByHeadings {
    pub level: i64,
    pub children: Vec<(Addr, String)>,
    /// Said of the new notes.
    pub unsaved: Unsaved,
}

/// A title as the text of a Markdown link.
fn link_text(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars() {
        if matches!(c, '[' | ']' | '\\' | '*' | '_' | '`') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The parent of a text node that can be split or joined, or why it cannot.
fn text_parent(doc: &NodeDoc) -> Result<NodeId, ApiError> {
    let fields = doc.fields()?;
    if fields.node_type != node_types::DOCUMENT {
        return Err(ApiError::refused("Only a text note can be split or joined."));
    }
    if fields.deleted_at.is_some() {
        return Err(ApiError::refused("That note was deleted."));
    }
    fields.parent_id.ok_or_else(|| ApiError::refused("A store's top node cannot be split or joined."))
}

impl Pimble {
    /// Split `addr` at `at` (a sticky index made at the editor's caret): the
    /// text from there on becomes a new text node right below it, titled
    /// `title` (the selection, when there was one) or named from its text.
    /// Its children stay where they are. The new node is made first, so a
    /// refusal there leaves the note as it was.
    pub async fn split_node(&self, addr: Addr, at: Vec<u8>, title: Option<String>) -> Result<Split, ApiError> {
        let before = self.doc(addr).await?;
        let parent = text_parent(&before)?;
        // What the new node holds, judged on a copy: a refusal writes nothing.
        let off = NodeDoc::load(&before.save()).map_err(ApiError::unreadable)?.split_off(&at)?;
        // A title given is the note's name, as one typed in the explorer is;
        // without one it is named from its text.
        let custom = match &title {
            Some(_) => vec![(pimble_core::custom_keys::EXPLICIT_TITLE.to_string(), serde_json::Value::Bool(true))],
            None => Vec::new(),
        };
        let init = NodeInit { node_type: node_types::DOCUMENT.to_string(), title: title.unwrap_or_default(), content: Some(off.rest.clone()), custom };
        let (new, unsaved) = self.create_telling(Addr { store: addr.store, node: parent }, Place::After(addr.node), init).await?;
        if !off.keys.is_empty() {
            let keys = off.keys.clone();
            self.edit(new, move |doc, _| -> Result<(), ApiError> {
                doc.copy_data_keys(&before, &keys);
                Ok(())
            })
            .await?;
        }
        let kept = self.edit(addr, move |doc, _| doc.split_off(&at).map(|_| ())).await?;
        Ok(Split { new, kept_delta: kept.delta, unsaved })
    }

    /// Split the text note `addr` by its headings of `level` (the highest
    /// level present when `None`): each such heading becomes a child of the
    /// note, last among its children and in order, titled with the heading's
    /// text and holding the section under it (as Markdown, with the canvases
    /// and sheets in it); the note keeps everything else, and with `links` a
    /// list of links to the new children where the first section was. Each
    /// child is judged on a copy first, so a section that cannot be written
    /// writes nothing anywhere. Made of the ordinary writes: a `createNode`
    /// and an `applyEdit` per child, one `applyEdit` of the note, which keeps
    /// its link.
    pub async fn split_by_headings(&self, addr: Addr, level: Option<i64>, links: bool) -> Result<SplitByHeadings, ApiError> {
        let doc = self.doc(addr).await?;
        let fields = doc.fields()?;
        if fields.node_type != node_types::DOCUMENT {
            return Err(ApiError::refused("Only a text note can be split by its headings."));
        }
        if fields.deleted_at.is_some() {
            return Err(ApiError::refused("That note was deleted."));
        }
        let split = doc.split_parts(level)?;
        // Judged on copies: what each child's content will be.
        for part in &split.parts {
            if part.markdown.trim().is_empty() {
                continue;
            }
            let mut copy = NodeDoc::new();
            copy.copy_data_keys(&doc, &part.keys);
            copy.write_markdown(&part.markdown).map_err(|e| {
                ApiError::refused(format!("The section \"{}\" cannot be moved into a note of its own: {}", part.title, ApiError::from(e).sentence()))
            })?;
        }
        let explicit = vec![(pimble_core::custom_keys::EXPLICIT_TITLE.to_string(), serde_json::Value::Bool(true))];
        let mut children = Vec::with_capacity(split.parts.len());
        let mut unsaved = None;
        for part in &split.parts {
            let title = if part.title.is_empty() { "Untitled".to_string() } else { part.title.clone() };
            let init = NodeInit { node_type: node_types::DOCUMENT.to_string(), title: title.clone(), content: None, custom: explicit.clone() };
            let (child, child_unsaved) = self.create_telling(addr, Place::Last, init).await?;
            unsaved = unsaved.or(child_unsaved);
            if !part.markdown.trim().is_empty() {
                let (from, keys, md) = (NodeDoc::load(&doc.save()).map_err(ApiError::unreadable)?, part.keys.clone(), part.markdown.clone());
                self.edit(child, move |new, _| {
                    new.copy_data_keys(&from, &keys);
                    new.write_markdown(&md).map(drop)
                })
                .await?;
            }
            children.push((child, title));
        }
        let list = links.then(|| children.iter().map(|(a, t)| format!("- [{}]({})\n", link_text(t), a.link())).collect::<String>());
        let level = split.level;
        self.edit(addr, move |doc, _| doc.cut_parts(level, list.as_deref()).map(drop)).await?;
        Ok(SplitByHeadings { level, children, unsaved })
    }

    /// Join the node right below `addr` (its next sibling) into it: that
    /// node's text goes after this one's, its children after this one's, and
    /// it is deleted (undoable; links to it lead here).
    pub async fn join_next(&self, addr: Addr) -> Result<Joined, ApiError> {
        let mine = self.doc(addr).await?;
        let parent = text_parent(&mine)?;
        let siblings = self.doc(Addr { store: addr.store, node: parent }).await?.children();
        let below = siblings
            .iter()
            .position(|id| *id == addr.node)
            .and_then(|i| siblings.get(i + 1).copied())
            .ok_or_else(|| ApiError::refused("There is no note below this one to join."))?;
        let below = Addr { store: addr.store, node: below };
        let theirs = self.doc(below).await?;
        text_parent(&theirs).map_err(|_| ApiError::refused("The node below is not a text note, so it cannot be joined."))?;
        let children = theirs.children();
        let edited = self
            .edit(addr, move |doc, _| doc.append_content_of(&theirs))
            .await?;
        let mut unsaved = None;
        for child in children {
            let moved = self.move_node(Addr { store: addr.store, node: child }, addr, Place::Last).await?;
            unsaved = unsaved.or(moved.unsaved);
        }
        let here = PimbleUrl::node(addr.store, addr.node);
        self.edit(below, move |doc, _| -> Result<(), ApiError> {
            doc.set_became(&here);
            Ok(())
        })
        .await?;
        let unsaved = self.delete(below).await?.or(unsaved);
        Ok(Joined { gone: below, delta: edited.delta, unsaved })
    }
}
