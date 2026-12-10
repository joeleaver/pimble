//! How get_node shows a node's tables: in its text where their atoms are,
//! the sheet nodes its text embeds, and a sheet node's tables after its
//! content.

use std::collections::HashSet;

use pimble_api::book::sheets_of;
use pimble_api::{label, Addr};
use pimble_core::Node;
use pimble_crdt::markdown::{embed_attrs, Embed};
use pimble_crdt::NodeDoc;

use super::*;

impl Pimble {
    /// A text node's Markdown with each table its text shows rendered where its
    /// atom is (contract section 10), and the tables no atom shows, rendered
    /// after it under "Tables no longer in the text" (`None` when there are
    /// none).
    pub(in crate::tools) async fn tables_in_text(&self, addr: Addr, node: &Node, markdown: &str) -> (String, Option<String>) {
        // Sheet nodes the text embeds, rendered where they are.
        let markdown = self.embedded_sheet_nodes(markdown).await;
        let markdown = markdown.as_str();
        if sheets_of(node).tables.is_empty() {
            return (markdown.to_string(), None);
        }
        let Ok(mut book) = self.api.sheet_book(addr, &[]).await else { return (markdown.to_string(), None) };
        let Ok(doc) = NodeDoc::load(&node.content) else { return (markdown.to_string(), None) };
        let work = Work::new(Sheets::of_node(&doc), &mut book);
        let render = |id: &str| {
            ops::render_table(&work, id, &Filter { equals: Vec::new(), limit: NODE_ROWS, ..Default::default() })
                .unwrap_or_else(|e| format!("(a table could not be shown: {e})\n"))
        };
        let mut shown = HashSet::new();
        let mut out = String::new();
        for line in markdown.split_inclusive('\n') {
            match Embed::from_markdown_line(line).and_then(|e| match e {
                Embed::Table { id } => Some(id),
                Embed::Node { .. } => None,
            }) {
                Some(id) if work.snap().table(&id).is_some() => {
                    out.push_str(&render(&id));
                    shown.insert(id);
                }
                Some(_) => out.push_str("(a table that has not arrived, or was deleted)\n"),
                None => out.push_str(line),
            }
        }
        let lost: Vec<String> = work.snap().tables.iter().filter(|t| !shown.contains(&t.id)).map(|t| t.id.clone()).collect();
        let rest = (!lost.is_empty()).then(|| lost.iter().map(|id| render(id) + "\n").collect::<String>());
        (out, rest)
    }

    /// `markdown` with each embedded sheet node (an embed with `data-node`
    /// and `data-kind="sheet"`) replaced by its tables, under its title.
    async fn embedded_sheet_nodes(&self, markdown: &str) -> String {
        let mut out = String::new();
        for line in markdown.split_inclusive('\n') {
            let Some(url) = Embed::from_markdown_line(line).and_then(|e| e.node_of_kind(embed_attrs::KIND_SHEET).cloned()) else {
                out.push_str(line);
                continue;
            };
            let at = Addr { store: url.store, node: url.node };
            match self.api.node(at).await {
                Ok(n) => {
                    let rendered = match self.api.sheet_book(at, &[]).await {
                        Ok(mut book) => NodeDoc::load(&n.content)
                            .map(|doc| ops::render_all(&Work::new(Sheets::of_node(&doc), &mut book), NODE_ROWS))
                            .unwrap_or_default(),
                        Err(_) => String::new(),
                    };
                    out.push_str(&format!("(the sheet node {} is shown here, {})\n{rendered}", label(&n), at.link()));
                }
                Err(e) => out.push_str(&format!("(a sheet node shown here could not be read: {e})\n")),
            }
        }
        out
    }

    /// The tables of a node as get_node shows them, after its content.
    pub(in crate::tools) async fn tables_of_node(&self, addr: Addr, node: &Node) -> Option<String> {
        if sheets_of(node).tables.is_empty() {
            return None;
        }
        let out = self.sheet_read(addr, &[], |w| Ok(ops::render_all(w, NODE_ROWS))).await;
        Some(out.unwrap_or_else(|e| format!("(its tables could not be shown: {e})")))
    }
}
