//! MCP tools (`docx_outline`, `docx_stats`, `docx_get`, `docx_revisions_list`, `docx_comments_list`,
//! `docx_fill`, `docx_new`, `docx_set_paragraph`, `docx_table_edit`, `docx_image_insert`) over stdio and HTTP `/mcp`.

use std::path::{Path, PathBuf};

use anyhow::Result;
use bitefoundry_mcp::{
    run_stdio, Args, BoxFuture, McpError, McpHandler, McpServerConfig, McpToolDef, ToolCallOutput,
};
use serde_json::{json, Value};

use crate::ops::{self, InsertImageParams, PathScope, SetParagraphParams, TableEditParams};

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
        let output_path =
            json!({ "type": "string", "description": "Save a copy here instead of in place" });
        let author = json!({ "type": "string", "description": "Tracked-change author (default: OS user name)" });
        let strip_signatures = json!({
            "type": "boolean",
            "default": false,
            "description": "Remove digital signatures instead of refusing a signed document"
        });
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
            McpToolDef::read_only(
                "docx_stats",
                "Counts: paragraphs, words, characters with and without spaces, Hangul characters and tables",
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
            McpToolDef::write(
                "docx_new",
                "Create a blank A4 document at output_path. Fails if a file already exists there",
                schema(
                    json!({
                        "output_path": { "type": "string", "description": "Where to create the .docx" }
                    }),
                    &["output_path"],
                ),
            ),
            McpToolDef::write(
                "docx_set_paragraph",
                "Replace one paragraph's text with a single styled run and save in place, or to output_path when given. A paragraph that already has tracked changes, or any paragraph when track_changes is true, records the edit as a tracked change by author. Fails without writing on a digitally signed document unless strip_signatures is true",
                schema(
                    json!({
                        "path": path,
                        "target": {
                            "type": "string",
                            "description": "\"/body/p[2]\" or \"/body/tbl[1]/tr[1]/tc[2]/p[1]\" (1-based)"
                        },
                        "text": { "type": "string", "description": "New paragraph text" },
                        "output_path": { "type": "string", "description": "Save a copy here instead of in place" },
                        "font": { "type": "string", "description": "Font family name, e.g. \"Batang\"" },
                        "size_pt": { "type": "number", "description": "Font size in points" },
                        "color": { "type": "string", "description": "Text color as RRGGBB" },
                        "bold": { "type": "boolean", "default": false },
                        "italic": { "type": "boolean", "default": false },
                        "underline": { "type": "boolean", "default": false },
                        "highlight": { "type": "string", "description": "Highlight color name, e.g. yellow, green, cyan, magenta" },
                        "vert_align": { "type": "string", "enum": ["baseline", "superscript", "subscript"] },
                        "space_before_pt": { "type": "number", "minimum": 0, "maximum": 1584, "description": "Space before the paragraph in points" },
                        "space_after_pt": { "type": "number", "minimum": 0, "maximum": 1584, "description": "Space after the paragraph in points" },
                        "line_spacing": { "type": "number", "minimum": 0.5, "maximum": 10, "description": "Line spacing as a multiple of single spacing, e.g. 1.5" },
                        "indent_left_pt": { "type": "number", "minimum": -720, "maximum": 720, "description": "Left indent in points" },
                        "track_changes": { "type": "boolean", "default": false, "description": "Record the edit as a tracked change even when the paragraph has no tracked changes yet" },
                        "author": { "type": "string", "description": "Tracked-change author (default: OS user name)" },
                        "strip_signatures": {
                            "type": "boolean",
                            "default": false,
                            "description": "Remove digital signatures instead of refusing a signed document"
                        }
                    }),
                    &["path", "target", "text"],
                ),
            ),
            McpToolDef::write(
                "docx_table_edit",
                "Insert a table, or add / delete one row or column of an existing table, and save in place, or to output_path when given. Row and column numbers are 1-based. Returns the paths it created. Fails without writing on a table with merged cells, or on a digitally signed document unless strip_signatures is true",
                schema(
                    json!({
                        "path": path,
                        "action": {
                            "type": "string",
                            "enum": ["insert_table", "add_row", "delete_row", "add_col", "delete_col"]
                        },
                        "target": {
                            "type": "string",
                            "description": "Table to change, e.g. \"/body/tbl[1]\"; required for every action except insert_table"
                        },
                        "after": {
                            "type": "string",
                            "description": "insert_table: block to insert after, e.g. \"/body/p[2]\" (default: start of the body)"
                        },
                        "rows": { "type": "integer", "minimum": 1, "description": "insert_table: number of rows" },
                        "cols": { "type": "integer", "minimum": 1, "description": "insert_table: number of columns" },
                        "at": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "add_row / add_col: position of the new row or column (default: at the end). delete_row / delete_col: the row or column to remove (required)"
                        },
                        "cells": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "add_row: text of the new row's cells, left to right"
                        },
                        "author": author,
                        "strip_signatures": strip_signatures,
                        "output_path": output_path
                    }),
                    &["path", "action"],
                ),
            ),
            McpToolDef::write(
                "docx_image_insert",
                "Insert an image file (PNG, JPEG, ...) as an inline picture and save in place, or to output_path when given. Returns the path it created. Fails without writing on a digitally signed document unless strip_signatures is true",
                schema(
                    json!({
                        "path": path,
                        "image_path": { "type": "string", "description": "Image file to insert" },
                        "after": {
                            "type": "string",
                            "description": "Block to insert after, e.g. \"/body/p[2]\" (default: start of the body)"
                        },
                        "width_mm": {
                            "type": "number",
                            "description": "Displayed width in millimetres, up to 500; the height keeps the aspect ratio"
                        },
                        "alt_name": { "type": "string", "description": "Alternative text (default: the image file name)" },
                        "author": author,
                        "strip_signatures": strip_signatures,
                        "output_path": output_path
                    }),
                    &["path", "image_path"],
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

    fn output(&self, args: &Args) -> Result<Option<PathBuf>, McpError> {
        match args.optional_str("output_path")? {
            Some(raw) => Ok(Some(self.path(&raw)?)),
            None => Ok(None),
        }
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
                "docx_outline" | "docx_stats" | "docx_revisions_list" | "docx_comments_list" => {
                    args.reject_unknown(&["path"])?;
                    let path = self.path(&args.required_str("path")?)?;
                    match name {
                        "docx_outline" => {
                            ToolCallOutput::json_structured(&ops::outline(&path).map_err(op_error)?)
                        }
                        "docx_stats" => {
                            ToolCallOutput::json_structured(&ops::stats(&path).map_err(op_error)?)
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
                "docx_new" => {
                    args.reject_unknown(&["output_path"])?;
                    let output = self.path(&args.required_str("output_path")?)?;
                    ToolCallOutput::json_structured(&ops::create_new(&output).map_err(op_error)?)
                }
                "docx_set_paragraph" => {
                    args.reject_unknown(&[
                        "path",
                        "target",
                        "text",
                        "output_path",
                        "font",
                        "size_pt",
                        "color",
                        "bold",
                        "italic",
                        "underline",
                        "highlight",
                        "vert_align",
                        "space_before_pt",
                        "space_after_pt",
                        "line_spacing",
                        "indent_left_pt",
                        "track_changes",
                        "author",
                        "strip_signatures",
                    ])?;
                    let path = self.path(&args.required_str("path")?)?;
                    let output = match args.optional_str("output_path")? {
                        Some(raw) => Some(self.path(&raw)?),
                        None => None,
                    };
                    let params: SetParagraphParams = serde_json::from_value(raw.clone())
                        .map_err(|e| McpError::invalid_params(e.to_string()))?;
                    ToolCallOutput::json_structured(
                        &ops::set_paragraph(&path, output.as_deref(), params).map_err(op_error)?,
                    )
                }
                "docx_table_edit" => {
                    args.reject_unknown(&[
                        "path",
                        "action",
                        "target",
                        "after",
                        "rows",
                        "cols",
                        "at",
                        "cells",
                        "author",
                        "strip_signatures",
                        "output_path",
                    ])?;
                    let path = self.path(&args.required_str("path")?)?;
                    let output = self.output(&args)?;
                    let params: TableEditParams = serde_json::from_value(raw.clone())
                        .map_err(|e| McpError::invalid_params(e.to_string()))?;
                    ToolCallOutput::json_structured(
                        &ops::table_edit(&path, output.as_deref(), params).map_err(op_error)?,
                    )
                }
                "docx_image_insert" => {
                    args.reject_unknown(&[
                        "path",
                        "image_path",
                        "after",
                        "width_mm",
                        "alt_name",
                        "author",
                        "strip_signatures",
                        "output_path",
                    ])?;
                    let path = self.path(&args.required_str("path")?)?;
                    let image = self.path(&args.required_str("image_path")?)?;
                    let output = self.output(&args)?;
                    let params: InsertImageParams = serde_json::from_value(raw.clone())
                        .map_err(|e| McpError::invalid_params(e.to_string()))?;
                    ToolCallOutput::json_structured(
                        &ops::insert_image(&path, &image, output.as_deref(), params)
                            .map_err(op_error)?,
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
