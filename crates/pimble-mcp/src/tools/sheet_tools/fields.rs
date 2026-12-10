//! The sheet tools for a node's fields, its own named values.

use pimble_api::label;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::{tool, tool_router};

use super::params::*;
use super::*;

#[tool_router(router = fields_router, vis = "pub(super)")]
impl Pimble {
    /// A node's fields: its own named values (a project's rate, a person's
    /// phone), which formulas read as `'Note'!rate` and, through a
    /// link-to-a-node column, `[@project].rate`.
    #[tool(name = "get_fields")]
    pub(in crate::tools) async fn get_fields(&self, Parameters(p): Parameters<super::super::NodeParam>) -> Result<String, String> {
        let addr = self.resolve(&p.node).await?;
        let node = self.api.node(addr).await?;
        self.present(addr).await;
        if node.metadata.fields.is_empty() {
            return Ok(format!("{} has no fields.", label(&node)));
        }
        let lines: Vec<String> = node.metadata.fields.iter().map(|(n, v)| format!("- {n}: {v}")).collect();
        Ok(format!("Fields of {}:\n{}", label(&node), lines.join("\n")))
    }

    /// Set (or with null, remove) a node's fields; each field is its own
    /// co-edited value, so only the fields named are written.
    #[tool(name = "set_fields")]
    pub(in crate::tools) async fn set_fields(&self, Parameters(p): Parameters<SetFieldsParams>) -> Result<String, String> {
        let addr = self.resolve(&p.node).await?;
        if p.fields.keys().any(|n| n.trim().is_empty()) {
            return Err("A field needs a name.".into());
        }
        // A viewer showing the node may read these fields: its plugin checks
        // them first (docs/AGENT_GUIDES_CONTRACT.md section 8).
        let checked = self.field_checks(addr, &p.fields).await?;
        let now = chrono::Utc::now().to_rfc3339();
        let fields = p.fields.clone();
        self.edit(addr, move |doc| {
            for (name, value) in &fields {
                doc.set_field(name, value.as_deref(), &now).map_err(|e| e.to_string())?;
            }
            Ok(())
        })
        .await?;
        let node = self.api.node(addr).await?;
        let lines: Vec<String> = node.metadata.fields.iter().map(|(n, v)| format!("- {n}: {v}")).collect();
        let mut out = format!("Fields of {} now:\n{}", label(&node), if lines.is_empty() { "(none)".to_string() } else { lines.join("\n") });
        for said in checked {
            out.push_str(&format!("\n{said}"));
        }
        Ok(out)
    }
}
