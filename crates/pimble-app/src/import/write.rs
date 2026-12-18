//! Writing a parsed import into a store (docs/IMPORT_CONTRACT.md "How it is
//! built"): a node at a time, with the commands the app writes with everywhere
//! else, going on past what cannot be written and counting it ([`LeftOut`]).

use std::collections::HashSet;

use pimble_core::{custom_keys, node_types, LinkResolution, NodeId, StoreId};
use pimble_crdt::NodeDoc;
use pimble_import::{Files, Format, Imported};

use super::LeftOut;
use crate::protocol::{unquoted, variant_name, BackendCommand, BackendEvent, StoredBlob};

/// Whatever answers the app's commands: in the app, the commands' own answer
/// (`commands::importing`, the same on the desktop and in the browser), on
/// the task the import runs in beside the command line.
#[allow(async_fn_in_trait)]
pub trait Runner {
    async fn run(&mut self, cmd: BackendCommand) -> Option<BackendEvent>;
}

/// Answer an `Import`: parse, write, and say how it went.
pub async fn import<R: Runner>(
    runner: &mut R,
    store_id: StoreId,
    parent_id: Option<NodeId>,
    format: Format,
    name: &str,
    files: &Files,
) -> BackendEvent {
    let tree = match pimble_import::import(format, name, files) {
        Ok(tree) => tree,
        Err(e) => return BackendEvent::ImportFailed { message: e.to_string() },
    };
    write(runner, store_id, parent_id, &tree).await
}

/// How many times in a row a node may fail, or be made without reaching the
/// disk, before the rest is left out: the store's folder is not taking
/// writes, and each try may have waited a while for it.
const GIVES_UP_AFTER: usize = 3;

/// Make `tree` under `parent_id`, a node at a time, each one's children in
/// order. What cannot be made is left out, with everything under it, and the
/// rest goes on: one file another program holds must not cost the other
/// hundreds of notes. The answer says what was left out, and why.
pub async fn write<R: Runner>(runner: &mut R, store_id: StoreId, parent_id: Option<NodeId>, tree: &Imported) -> BackendEvent {
    let mut writer = Writer { runner, store_id, made: HashSet::new(), in_a_row: 0, left_out: LeftOut::default() };
    let top = match writer.one(parent_id, tree, true).await {
        Ok(id) => id,
        Err(NotMade::Failed(message)) => return BackendEvent::ImportFailed { message: format!("Nothing was imported: {message}") },
        Err(NotMade::ParentGone) => return BackendEvent::ImportFailed { message: "Nothing was imported: the note it was to go in was deleted.".into() },
    };
    let mut pending: Vec<(NodeId, &Imported)> = vec![(top, tree)];
    while let Some((id, node)) = pending.pop() {
        for (i, child) in node.children.iter().enumerate() {
            if writer.in_a_row >= GIVES_UP_AFTER {
                writer.left_out.note(child);
                continue;
            }
            match writer.one(Some(id), child, false).await {
                Ok(child_id) => pending.push((child_id, child)),
                Err(NotMade::Failed(message)) => {
                    writer.left_out.note(child);
                    writer.left_out.because(message);
                }
                // The person deleted the note these go in while the import
                // ran (or moved it to another store): what is left of it is
                // left out, and the rest of the import goes on.
                Err(NotMade::ParentGone) => {
                    for rest in &node.children[i..] {
                        writer.left_out.note(rest);
                    }
                    writer.left_out.because(format!("\"{}\" was deleted while the import ran", node.title));
                    break;
                }
            }
        }
    }
    writer.ask_what_is_saved().await;
    let Writer { made, left_out, .. } = writer;
    BackendEvent::Imported { store_id, parent_id, node_id: top, title: tree.title.clone(), count: made.len(), left_out }
}

/// Why a note was not made.
enum NotMade {
    /// The note it goes in is no longer there: the person deleted it, or
    /// moved it to another store, while the import ran. Not the store's
    /// trouble, so it does not count toward giving up.
    ParentGone,
    /// Anything else, said in a sentence.
    Failed(String),
}

struct Writer<'a, R> {
    runner: &'a mut R,
    store_id: StoreId,
    made: HashSet<NodeId>,
    /// Nodes in a row that failed or did not reach the disk.
    in_a_row: usize,
    left_out: LeftOut,
}

impl<R: Runner> Writer<'_, R> {
    /// One node: create it, then write its fields and content as one update
    /// of the document the server made. An error is a node that was not made;
    /// one made whose content could not be written stands with its title,
    /// and its children go under it. `top` is the import's top node.
    async fn one(&mut self, parent_id: Option<NodeId>, item: &Imported, top: bool) -> Result<NodeId, NotMade> {
        let create = BackendCommand::CreateNode { store_id: self.store_id, parent_id, title: item.title.clone(), init: None, place: Default::default() };
        let node_id = match self.runner.run(create).await {
            Some(BackendEvent::NodeCreated { node_id, unsaved, .. }) => {
                self.in_a_row = if unsaved.is_some() { self.in_a_row + 1 } else { 0 };
                // Giving up for it is a reason to tell, whatever the last
                // save then manages.
                if let (true, Some(sentence)) = (self.in_a_row >= GIVES_UP_AFTER, unsaved) {
                    self.left_out.because(sentence);
                }
                node_id
            }
            // Never asked twice: a create whose answer was lost may have
            // made the node.
            other => {
                if let Some(parent) = parent_id {
                    if self.gone(parent).await {
                        return Err(NotMade::ParentGone);
                    }
                }
                self.in_a_row += 1;
                return Err(NotMade::Failed(unexpected(other)));
            }
        };
        self.made.insert(node_id);
        let stored = self.pictures(node_id, item).await;
        if let Err(message) = self.fill(node_id, item, &stored, top).await {
            // Deleted by the person (or moved to another store) between being
            // made and being filled: theirs to do, not the store's trouble;
            // what goes in it is left out by its children's turn.
            if self.gone(node_id).await {
                return Ok(node_id);
            }
            tracing::warn!("The content of imported note {node_id:?} was left out: {}", unquoted(&message));
            self.left_out.texts.push(item.title.clone());
            self.left_out.because(message);
        }
        Ok(node_id)
    }

    /// Whether `node`, a note this import made, is no longer where it was
    /// made: deleted, or moved to another store. Asked of the server, the
    /// way a link is followed; an answer that does not say counts as there.
    async fn gone(&mut self, node: NodeId) -> bool {
        let url = pimble_core::PimbleUrl::node(self.store_id, node);
        match self.runner.run(BackendCommand::ResolveLink { url, hops: 0 }).await {
            Some(BackendEvent::LinkResolved { resolution: LinkResolution::Live { store_id, node_id }, .. }) => (store_id, node_id) != (self.store_id, node),
            Some(BackendEvent::LinkResolved { resolution: LinkResolution::Deleted { .. } | LinkResolution::Missing, .. }) => true,
            _ => false,
        }
    }

    /// Its pictures first, each a blob of the store (docs/IMAGES_CONTRACT.md
    /// wave 5); one that cannot be stored is left out and the rest goes on.
    async fn pictures(&mut self, node_id: NodeId, item: &Imported) -> Vec<Option<StoredBlob>> {
        let store_id = self.store_id;
        let mut stored = Vec::with_capacity(item.pictures.len());
        for picture in &item.pictures {
            // Once: the disk has waited out whoever held the file already.
            match self.runner.run(BackendCommand::StorePicture { store_id, node_id, bytes: picture.bytes.clone() }).await {
                Some(BackendEvent::BlobStored { result: Ok(blob), .. }) => stored.push(Some(blob)),
                other => {
                    let message = unexpected(other);
                    tracing::warn!("A picture in note {node_id:?} was left out: {}", unquoted(&message));
                    self.left_out.pictures += 1;
                    self.left_out.because(message);
                    stored.push(None);
                }
            }
        }
        stored
    }

    async fn fill(&mut self, node_id: NodeId, item: &Imported, stored: &[Option<StoredBlob>], top: bool) -> Result<(), String> {
        let store_id = self.store_id;
        let content = self
            .twice(|| BackendCommand::GetNode { store_id, node_id }, |event| match event {
                BackendEvent::NodeLoaded { node, .. } => Ok(node.content),
                other => Err(other),
            })
            .await?;
        let update = fill(&content, item, stored, top).map_err(|e| e.to_string())?;
        self.twice(|| BackendCommand::ApplyUpdate { store_id, node_id, update: update.clone() }, |event| match event {
            BackendEvent::NodeContentUpdated { .. } => Ok(()),
            other => Err(other),
        })
        .await
    }

    /// Run a command that may be run twice without harm, and again if it
    /// fails the first time.
    async fn twice<T>(&mut self, command: impl Fn() -> BackendCommand, take: impl Fn(BackendEvent) -> Result<T, BackendEvent>) -> Result<T, String> {
        let mut last = String::new();
        for _ in 0..2 {
            match self.runner.run(command()).await.map(&take) {
                Some(Ok(taken)) => return Ok(taken),
                Some(Err(other)) => last = unexpected(Some(other)),
                None => last = unexpected(None),
            }
        }
        Err(last)
    }

    /// Have the store written now, and count the import's notes no file holds
    /// yet: their text was taken into memory and written since, unheard.
    async fn ask_what_is_saved(&mut self) {
        let Some(BackendEvent::StoreSaved { unsaved, reason, .. }) = self.runner.run(BackendCommand::SaveStore { store_id: self.store_id }).await else {
            return;
        };
        self.left_out.unsaved = unsaved.iter().filter(|id| self.made.contains(id)).count();
        if self.left_out.unsaved > 0 {
            if let Some(reason) = reason {
                self.left_out.because(reason);
            }
        }
    }
}

/// The update that gives a freshly created node's document `item`'s type,
/// appearance, tags and blocks. Its title came with `CreateNode`, and is
/// marked as chosen so the tree never retitles it from its first words. The
/// import's `top` node also names the Document theme.
fn fill(document: &[u8], item: &Imported, stored: &[Option<StoredBlob>], top: bool) -> pimble_crdt::Result<Vec<u8>> {
    let mut doc = NodeDoc::load(document)?;
    let before = doc.state_vector();
    let now = chrono::Utc::now().to_rfc3339();
    if item.node_type != node_types::DOCUMENT {
        doc.set_node_type(item.node_type, &now)?;
    }
    doc.set_custom(custom_keys::EXPLICIT_TITLE, &serde_json::json!(true), &now)?;
    // What is imported is writing (a Scrivener project, a Word or RTF
    // document): the whole import reads as Document, paragraphs with a gap
    // between them, from its top node, which everything under it looks up
    // (docs/THEMES_CONTRACT.md section 4).
    if top {
        doc.set_custom(custom_keys::THEME, &serde_json::json!(pimble_themes::DOCUMENT), &now)?;
    }
    if let Some(icon) = &item.icon {
        doc.set_custom(custom_keys::ICON, &serde_json::json!(icon), &now)?;
    }
    if let Some(color) = &item.color {
        doc.set_custom(custom_keys::COLOR, &serde_json::json!(color), &now)?;
    }
    if let Some(background) = &item.background {
        doc.set_custom(custom_keys::BACKGROUND, &serde_json::json!(background), &now)?;
    }
    if !item.tags.is_empty() {
        doc.set_tags(&item.tags, &now)?;
    }
    if item.has_content() {
        // Each stored picture is a canvas in the text, as any picture put in
        // text is (docs/CANVAS_CONTRACT.md): the canvas made in `data`, the
        // image naming it. One not stored is left out.
        let mut canvases: Vec<(String, &StoredBlob)> = Vec::new();
        let blocks = with_pictures(&item.blocks, &mut |index| {
            let blob = stored.get(index)?.as_ref()?;
            let id = pimble_board::doc::new_id();
            let src = format!("{}{}{}", blob.url, pimble_crdt::markdown::CANVAS_FRAGMENT, id);
            canvases.push((id, blob));
            Some(src)
        });
        doc.append_blocks(&blocks)?;
        for (id, blob) in &canvases {
            let (px_w, px_h) = blob.size.unwrap_or((800, 600));
            let src = blob.url.to_string();
            let board = pimble_board::Board::in_text(&doc, id);
            board
                .edit(pimble_board::Stamp::new(None, &now), |t| t.start_canvas(Some(pimble_board::StartingPicture { src: &src, px_w, px_h })))
                .into_result()
                .map_err(|e| pimble_crdt::CrdtError::Serialization(e.to_string()))?;
        }
        if !canvases.is_empty() {
            doc.adopt_canvas_urls()?;
        }
    }
    doc.diff_since(&before)
}

/// `blocks` with every imported picture's `src` (`pimble-import:<n>`) given by
/// `src_of(n)`, and those it answers `None` for left out.
fn with_pictures(blocks: &[pimble_crdt::Block], src_of: &mut dyn FnMut(usize) -> Option<String>) -> Vec<pimble_crdt::Block> {
    use pimble_crdt::{Block, Inline, ListItem, TableCell, TableRow};
    let inlines = |runs: &[Inline], src_of: &mut dyn FnMut(usize) -> Option<String>| -> Vec<Inline> {
        runs.iter()
            .filter_map(|inline| match inline {
                Inline::Image(image) => match pimble_import::picture_index(&image.src) {
                    Some(index) => src_of(index).map(|src| Inline::Image(pimble_crdt::Image { src, ..image.clone() })),
                    None => Some(inline.clone()),
                },
                other => Some(other.clone()),
            })
            .collect()
    };
    blocks
        .iter()
        .map(|block| match block {
            Block::Paragraph { runs, align, indent } => Block::Paragraph { runs: inlines(runs, src_of), align: *align, indent: *indent },
            Block::Heading { level, runs } => Block::Heading { level: *level, runs: inlines(runs, src_of) },
            Block::BulletList { items } => Block::BulletList { items: items.iter().map(|i| ListItem { blocks: with_pictures(&i.blocks, src_of) }).collect() },
            Block::OrderedList { start, items } => {
                Block::OrderedList { start: *start, items: items.iter().map(|i| ListItem { blocks: with_pictures(&i.blocks, src_of) }).collect() }
            }
            Block::Blockquote { blocks } => Block::Blockquote { blocks: with_pictures(blocks, src_of) },
            Block::Table { rows } => Block::Table {
                rows: rows
                    .iter()
                    .map(|row| TableRow { cells: row.cells.iter().map(|cell| TableCell { blocks: with_pictures(&cell.blocks, src_of), ..cell.clone() }).collect(), ..row.clone() })
                    .collect(),
            },
            other => other.clone(),
        })
        .collect()
}

fn unexpected(answer: Option<BackendEvent>) -> String {
    match answer {
        Some(BackendEvent::Error { message }) | Some(BackendEvent::NodeNotLoaded { message, .. }) => message,
        Some(BackendEvent::BlobStored { result: Err(message), .. }) => message,
        // Its name alone: an answer carries what the person wrote.
        Some(other) => format!("the backend answered {}", variant_name(&other)),
        None => "the backend did not answer".to_string(),
    }
}

#[cfg(test)]
#[path = "write_tests.rs"]
mod write_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use pimble_crdt::Block;

    #[test]
    fn a_node_is_filled_in_one_update() {
        let mut created = NodeDoc::new();
        created.init(node_types::DOCUMENT, "Chapter", None, "2026-10-09T00:00:00Z").unwrap();
        let mut item = Imported::document("Chapter", vec![Block::plain("It was a dark night.")]);
        item.node_type = node_types::FOLDER;
        item.color = Some("#ff0080".into());
        item.background = Some("#b0d7ff".into());
        item.icon = Some("star".into());
        item.tags = vec!["Draft".into()];

        let delta = fill(&created.save(), &item, &[], true).unwrap();
        created.apply_update(&delta).unwrap();

        let fields = created.fields().unwrap();
        assert_eq!(fields.node_type, node_types::FOLDER);
        assert_eq!(fields.tags, vec!["Draft".to_string()]);
        assert_eq!(fields.custom.get(custom_keys::COLOR), Some(&serde_json::json!("#ff0080")));
        assert_eq!(fields.custom.get(custom_keys::ICON), Some(&serde_json::json!("star")));
        assert_eq!(fields.custom.get(custom_keys::BACKGROUND), Some(&serde_json::json!("#b0d7ff")));
        assert_eq!(fields.custom.get(custom_keys::EXPLICIT_TITLE), Some(&serde_json::json!(true)));
        assert_eq!(fields.custom.get(custom_keys::THEME), Some(&serde_json::json!(pimble_themes::DOCUMENT)));
        assert_eq!(fields.custom.get(custom_keys::PARAGRAPHS), None, "no new writes of paragraphs");
        assert_eq!(created.text().trim(), "It was a dark night.");
    }

    /// Only the top node names the theme: the notes under it look it up.
    #[test]
    fn only_the_imports_top_node_names_a_theme() {
        let mut created = NodeDoc::new();
        created.init(node_types::DOCUMENT, "Scene", None, "2026-10-09T00:00:00Z").unwrap();
        let item = Imported::document("Scene", vec![Block::plain("Rain.")]);
        let delta = fill(&created.save(), &item, &[], false).unwrap();
        created.apply_update(&delta).unwrap();
        let fields = created.fields().unwrap();
        assert_eq!(fields.custom.get(custom_keys::THEME), None);
        assert_eq!(fields.custom.get(custom_keys::PARAGRAPHS), None);
    }
}
