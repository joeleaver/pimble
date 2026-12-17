//! The sheet tools that make, name, draw, delete and move whole tables, and
//! the sheet nodes that hold them.

use pimble_api::book::{node_ref, sheets_of, SheetBook};
use pimble_api::recipes;
use pimble_core::node_types;
use pimble_crdt::markdown::embed_attrs;
use pimble_sheet::NodeRef;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::{tool, tool_router};

use super::params::*;
use super::*;
use crate::tools::told;

#[tool_router(router = tables_router, vis = "pub(super)")]
impl Pimble {
    /// Create a sheet node (a node made of tables) under `parent`, with its
    /// first table, columns and rows written in the edit that creates it.
    #[tool(name = "create_sheet")]
    pub(super) async fn create_sheet(&self, Parameters(p): Parameters<CreateSheetParams>) -> Result<String, String> {
        // A node made under a mount lives in the mount's source store.
        let parent = self.api.create_parent(self.resolve(&p.parent).await?).await?;
        let title = p.title.trim().to_string();
        if title.is_empty() {
            return Err("A title cannot be empty.".into());
        }
        let name = p.table.clone().unwrap_or_else(|| "Table1".into());
        // A stand-in for the node that does not exist yet: a sheet's own
        // tables carry no note token, so its formulas do not depend on it.
        let home = NodeRef { store: parent.store, node: pimble_core::NodeId::new() };
        let content = ops::new_sheet_content(&name, &p.columns, &p.rows, p.keep_as_typed, home, SheetBook::local_today())?;
        let (addr, unsaved) = self.api.create_telling(parent, pimble_core::Place::Last, recipes::sheet(&title, Some(content))?).await?;
        self.present(addr).await;
        Ok(told(format!("Created the sheet {}; get_table shows its table.", self.describe(addr).await), unsaved))
    }

    /// Create a table in a sheet node, with its columns and first rows, in
    /// one edit. Formula columns are checked first (read sheet_formula_guide).
    #[tool(name = "create_table")]
    pub(super) async fn create_table(&self, Parameters(p): Parameters<CreateTableParams>) -> Result<String, String> {
        let addr = self.resolve(&p.node).await?;
        let node = self.api.node(addr).await?;
        let shown = shown_of(&p.columns);
        let shown = as_strs(&shown);
        if node.node_type == node_types::SHEET {
            if p.after_text.is_some() {
                return Err("after_text places a table in a text node's text; a sheet node has no text (use after).".into());
            }
            return self
                .sheet_edit(addr, &shown, |w| {
                    let id = ops::create_table(w, &p.name, &p.columns, &p.rows, p.keep_as_typed, p.after.as_deref())?;
                    let out = ops::render_table(w, &id, &Filter { equals: Vec::new(), limit: 5, ..Default::default() })?;
                    Ok(format!("Created the table.\n{out}"))
                })
                .await;
        }
        if node.node_type == node_types::MOUNT || node.node_type == node_types::BOARD {
            return Err(format!("A table goes in a text node or a sheet node; this is a {} node.", type_name(&node)));
        }
        // A text node: the table, and its embed atom in the text, in one edit
        // (contract section 10).
        let mut book = self.api.sheet_book(addr, &shown).await?;
        let mut answer = String::new();
        let answer_ref = &mut answer;
        self.edit(addr, move |doc| {
            let id = {
                let mut work = Work::new(Sheets::of_node(doc), &mut book);
                let id = ops::create_table(&mut work, &p.name, &p.columns, &p.rows, p.keep_as_typed, p.after.as_deref())?;
                *answer_ref = ops::render_table(&work, &id, &Filter { equals: Vec::new(), limit: 5, ..Default::default() })?;
                id
            };
            let atom = embed_markdown(&id);
            match p.after_text.as_deref() {
                Some(quote) => doc.insert_markdown_after(quote, false, &atom),
                None => doc.append_markdown(&atom),
            }
            .map_err(|e| e.to_string())?;
            Ok(())
        })
        .await?;
        Ok(format!("Created the table in the text.\n{answer}"))
    }

    /// Draw a table rotated, its fields down the left and each record a
    /// column (for few records with many fields: comparing two trips, one
    /// person's details), or back to a record per row. Only the drawing
    /// turns: formulas, rows and get_table are unchanged. Use it rather than
    /// building a comparison out of SWITCH/INDEX formulas.
    #[tool(name = "rotate_table")]
    async fn rotate_table(&self, Parameters(p): Parameters<RotateTableParams>) -> Result<String, String> {
        let addr = self.resolve(&p.node).await?;
        self.sheet_edit(addr, &[], |w| ops::rotate_table(w, &p.table, p.rotated)).await
    }

    /// Rename a table; formulas that read it show the new name.
    #[tool(name = "rename_table")]
    async fn rename_table(&self, Parameters(p): Parameters<RenameTableParams>) -> Result<String, String> {
        let addr = self.resolve(&p.node).await?;
        self.sheet_edit(addr, &[], |w| ops::rename_table(w, &p.table, &p.new_name)).await
    }

    /// Delete a table with its columns and rows (in a text node, its place
    /// in the text goes too).
    #[tool(name = "delete_table")]
    async fn delete_table(&self, Parameters(p): Parameters<TableParams>) -> Result<String, String> {
        let addr = self.resolve(&p.node).await?;
        let mut book = self.api.sheet_book(addr, &[]).await?;
        let mut answer = String::new();
        let answer_ref = &mut answer;
        self.edit(addr, move |doc| {
            let id = {
                let mut work = Work::new(Sheets::of_node(doc), &mut book);
                let id = find_table(work.snap(), &p.table)?.id.clone();
                *answer_ref = ops::delete_table(&mut work, &p.table)?;
                id
            };
            // Nothing in the text names it: fine.
            let _ = doc.remove_embeds(embed_attrs::SHEET, &id);
            Ok(())
        })
        .await?;
        Ok(answer)
    }

    /// Move a table: within its node (after another table, or in a text node
    /// to another place in the text), or into another node, a sheet node or
    /// a text node's text (Convert to Sheet Node, and back). Its rows, columns
    /// and ids go with it; formulas on both sides that read it, or that it
    /// reads, are rewritten to name the other note, so they compute as before.
    /// A table a link column ties to another table of its note cannot leave
    /// it (a link reaches its own note's rows only).
    #[tool(name = "move_table")]
    async fn move_table(&self, Parameters(p): Parameters<MoveTableParams>) -> Result<String, String> {
        let from = self.resolve(&p.node).await?;
        let from_node = self.api.node(from).await?;
        let snap = sheets_of(&from_node);
        let table = find_table(&snap, &p.table)?.clone();
        let to = match &p.to {
            Some(to) => self.resolve(to).await?,
            None => from,
        };
        let to_node = if to == from { from_node.clone() } else { self.api.node(to).await? };
        let to_text = to_node.node_type != node_types::SHEET;
        if to_node.node_type == node_types::MOUNT || to_node.node_type == node_types::BOARD {
            return Err(format!("A table goes in a text node or a sheet node; that is a {} node.", type_name(&to_node)));
        }
        if p.after_text.is_some() && !to_text {
            return Err("after_text places a table in a text node's text; a sheet node has no text (use after).".into());
        }
        let after = p.after.clone();
        if to == from {
            let (id, quote) = (table.id.clone(), p.after_text.clone());
            self.edit(from, move |doc| {
                if let Some(a) = &after {
                    let target = find_table(&Sheets::of_node(doc).read(), a)?.id.clone();
                    let edited = Sheets::of_node(doc).edit(|t| t.move_table(&id, pimble_sheet::doc::Placement::After(target)));
                    edited.result.map_err(|e| e.to_string())?;
                }
                if let Some(quote) = quote.as_deref() {
                    let _ = doc.remove_embeds(embed_attrs::SHEET, &id);
                    doc.insert_markdown_after(quote, false, &embed_markdown(&id)).map_err(|e| e.to_string())?;
                }
                Ok(())
            })
            .await?;
            return Ok(format!("Moved {} within its node.", table.name));
        }
        if pimble_sheet::ops::tied(&snap, &table) {
            return Err(pimble_sheet::ops::tied_sentence(&table.name));
        }
        let (from_ref, to_ref) = (node_ref(from), node_ref(to));
        let moved = table.map_formulas(|f| pimble_sheet::formula::rehome::moved_out(f, &table.id, &from_ref, Some(&to_ref)));
        // Its new node first: if the second edit fails, the table is in both,
        // never in neither.
        let (id, quote) = (table.id.clone(), p.after_text.clone());
        self.edit(to, move |doc| {
            let sheets = Sheets::of_node(doc);
            let target = match &after {
                Some(a) => Some(find_table(&sheets.read(), a)?.id.clone()),
                None => None,
            };
            // This note's tables that read it in its old note now read it here.
            let here: Vec<pimble_sheet::TableSnap> = sheets.read().tables;
            let edited = sheets.edit(|t| {
                for before in &here {
                    let after = before.map_formulas(|f| pimble_sheet::formula::rehome::arrived(f, &moved.id, &from_ref));
                    pimble_sheet::ops::write_formulas(t, before, &after)?;
                }
                t.copy_table(&moved)?;
                if let Some(target) = target {
                    t.move_table(&moved.id, pimble_sheet::doc::Placement::After(target))?;
                }
                Ok(())
            });
            edited.result.map_err(|e| e.to_string())?;
            if to_text {
                let atom = embed_markdown(&id);
                match quote.as_deref() {
                    Some(q) => doc.insert_markdown_after(q, false, &atom),
                    None => doc.append_markdown(&atom),
                }
                .map_err(|e| e.to_string())?;
            }
            Ok(())
        })
        .await?;
        let id = table.id.clone();
        let rest: Vec<pimble_sheet::TableSnap> = snap.tables.iter().filter(|t| t.id != id).cloned().collect();
        let left = self
            .edit(from, move |doc| {
                let edited = Sheets::of_node(doc).edit(|t| {
                    t.delete_table(&id)?;
                    for before in &rest {
                        let after = before.map_formulas(|f| pimble_sheet::formula::rehome::left_behind(f, &id, &to_ref));
                        pimble_sheet::ops::write_formulas(t, before, &after)?;
                    }
                    Ok(())
                });
                edited.result.map_err(|e| e.to_string())?;
                let _ = doc.remove_embeds(embed_attrs::SHEET, &id);
                Ok(())
            })
            .await;
        match left {
            Ok(()) => Ok(format!("Moved {} to {}.", table.name, to.link())),
            Err(e) => Err(format!("{} was copied to {} but could not be taken out of its old node ({e}); it is in both now.", table.name, to.link())),
        }
    }
}
