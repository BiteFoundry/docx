//! MCP tools (`docx_outline`, `docx_get`, `docx_revisions_list`, `docx_comments_list`,
//! `docx_fill`) over stdio and HTTP `/mcp`.

use std::path::{Path, PathBuf};

use anyhow::Result;
use bitefoundry_mcp::{
    run_stdio, Args, BoxFuture, McpError, McpHandler, McpServerConfig, McpToolDef, ToolCallOutput,
};
use serde_json::{json, Value};

use crate::ops::{self, PathScope};

pub const SERVER_NAME: &str = "docx";

pub struct DocxMcp {
    scope: PathScope,
    tools: Vec<McpToolDef>,
}

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false
    })
}

impl DocxMcp {
    pub fn new(scope: PathScope) -> Self {
        let path = json!({ "type": "string", "description": "Path to a .docx or .docm document" });
        let path_only = || schema(json!({ "path": path }), &["path"]);
        let tools = vec![
            McpToolDef::read_only(
                "docx_outline",
                "Document summary: headings with paths, paragraph/table/revision/comment counts and digital-signature flag",
                path_only(),
            ),
            McpToolDef::read_only(
                "docx_get",
                "Read the body or one element. Returns paragraphs with visible text, styled runs and inline insertions/deletions, and tables cell by cell",
                schema(
                    json!({
                        "path": path,
                        "target": {
                            "type": "string",
                            "default": ops::DEFAULT_TARGET,
                            "description": "\"/body\", \"/body/p[2]\", \"/body/tbl[1]\", \"/body/tbl[1]/tr[1]/tc[2]\" or \"/body/tbl[1]/tr[1]/tc[2]/p[1]\" (1-based)"
                        }
                    }),
                    &["path"],
                ),
            ),
            McpToolDef::read_only(
                "docx_revisions_list",
                "Tracked changes: id, kind (insert/delete/paragraph_mark_delete), author, date, paragraph path and text",
                path_only(),
            ),
            McpToolDef::read_only(
                "docx_comments_list",
                "Comments: id, author, date, initials, text and the anchored paragraph path",
                path_only(),
            ),
            McpToolDef::write(
                "docx_fill",
                "Replace {{key}} placeholders (including ones split across runs) and save to output_path, which must differ from path. Fails without writing if a placeholder crosses a tracked change, field, hyperlink or similar boundary. Returns each replacement's path and keys with no placeholder",
                schema(
                    json!({
                        "path": path,
                        "output_path": { "type": "string", "description": "Where to save the filled document" },
                        "vars": {
                            "type": "object",
                            "additionalProperties": { "type": "string" },
                            "description": "Placeholder values, e.g. {\"회사명\": \"바이트파운드리\"}"
                        }
                    }),
                    &["path", "output_path", "vars"],
                ),
            ),
        ];
        Self { scope, tools }
    }

    fn path(&self, raw: &str) -> Result<PathBuf, McpError> {
        self.scope
            .resolve(raw)
            .map_err(|e| McpError::invalid_params(e.to_string()))
    }
}

fn op_error(err: anyhow::Error) -> McpError {
    McpError::invalid_params(format!("{err:#}"))
}

impl McpHandler for DocxMcp {
    fn tools(&self) -> &[McpToolDef] {
        &self.tools
    }

    fn call_tool<'a>(
        &'a self,
        name: &'a str,
        raw: Value,
    ) -> BoxFuture<'a, Result<ToolCallOutput, McpError>> {
        Box::pin(async move {
            let args = Args::new(&raw)?;
            match name {
                "docx_outline" | "docx_revisions_list" | "docx_comments_list" => {
                    args.reject_unknown(&["path"])?;
                    let path = self.path(&args.required_str("path")?)?;
                    match name {
                        "docx_outline" => {
                            ToolCallOutput::json_structured(&ops::outline(&path).map_err(op_error)?)
                        }
                        "docx_revisions_list" => {
                            let revisions = ops::revisions(&path).map_err(op_error)?;
                            ToolCallOutput::json_structured(&json!({ "revisions": revisions }))
                        }
                        _ => {
                            let comments = ops::comments(&path).map_err(op_error)?;
                            ToolCallOutput::json_structured(&json!({ "comments": comments }))
                        }
                    }
                }
                "docx_get" => {
                    args.reject_unknown(&["path", "target"])?;
                    let path = self.path(&args.required_str("path")?)?;
                    let target = args.optional_str("target")?;
                    ToolCallOutput::json_structured(
                        &ops::get(&path, target.as_deref()).map_err(op_error)?,
                    )
                }
                "docx_fill" => {
                    args.reject_unknown(&["path", "output_path", "vars"])?;
                    let path = self.path(&args.required_str("path")?)?;
                    let output = self.path(&args.required_str("output_path")?)?;
                    let vars = args.get("vars").ok_or_else(|| {
                        McpError::invalid_params("missing required argument: 'vars'")
                    })?;
                    let vars = ops::vars_from_json(vars).map_err(op_error)?;
                    ToolCallOutput::json_structured(
                        &ops::fill(&path, &output, &vars).map_err(op_error)?,
                    )
                }
                other => Err(McpError::unknown_tool(other)),
            }
        })
    }
}

pub fn config(read_only: bool) -> McpServerConfig {
    McpServerConfig::new(SERVER_NAME, env!("CARGO_PKG_VERSION")).with_read_only(read_only)
}

pub async fn run(read_only: bool, root: Option<&Path>) -> Result<()> {
    let handler = DocxMcp::new(PathScope::new(root)?);
    Ok(run_stdio(config(read_only), handler).await?)
}
