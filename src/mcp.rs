//! The six MCP tools shared by the stdio and HTTP transports. [`crate::mcp_catalog`] lists the
//! operations of `docx_inspect` and `docx_edit`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use bitefoundry_docx::MarkdownRevisionView;
use bitefoundry_mcp::{
    invalid_op_params_error, op_failed_error, run_stdio, Args, BoxFuture, McpError, McpHandler,
    McpServerConfig, McpToolDef, OpCatalog, OpMode, OpSpec, ToolAnnotations, ToolCallOutput,
    ToolCallResponse, DEFAULT_MAX_OUTPUT_CHARS,
};
use bitefoundry_media::contact_sheet::GridCols;
use bitefoundry_serve::studio_bridge::{fetch_selection, post_goto, trim_text_preview};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};

use crate::index::DocIndex;
use crate::mcp_catalog::{catalog, fields, STORY_OPS};
use crate::ops::{self, EditStep, PathScope, SanitizeParams};
use crate::render_png::{Preview, PreviewOptions};
use crate::studio_collab::APP;

pub const SERVER_NAME: &str = "docx";

/// Sent to clients at initialize, over stdio and HTTP alike.
pub const INSTRUCTIONS: &str = "Work on ISO/IEC 29500 (.docx / .docm) documents. Read text with \
     docx_get and everything else with docx_inspect; create with docx_new, change with docx_edit, \
     write PDF, PNG, Markdown or RTF files with docx_export. Call docx_help for the operations, and \
     docx_help(op) for the parameters and an example before the first use of one. Paths inside a \
     document are 1-based, such as /body/p[2]; read them again after an edit that adds or removes \
     blocks. A paragraph with a para_id keeps the path /body/p[@paraId=1A2B3C4D]. Send edits that \
     belong together in one docx_edit: they are saved once, or not at all.";

/// Cheap to clone: each tool call runs on the blocking pool with its own handle.
#[derive(Clone)]
pub struct DocxMcp {
    scope: PathScope,
    tools: Arc<[McpToolDef]>,
    catalog: Arc<OpCatalog>,
    max_output_chars: usize,
}

/// The names of the operations `keep` picks, each once and in catalog order.
fn op_names(catalog: &OpCatalog, keep: impl Fn(OpMode) -> bool) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();
    for spec in catalog.specs().iter().filter(|spec| keep(spec.mode)) {
        if !names.contains(&spec.op.as_str()) {
            names.push(&spec.op);
        }
    }
    names
}

fn tool_defs(catalog: &OpCatalog) -> Vec<McpToolDef> {
    let string = json!({ "type": "string" });
    let boolean = json!({ "type": "boolean" });
    let text = |description: &str| json!({ "type": "string", "description": description });
    let flag = |description: &str| json!({ "type": "boolean", "description": description });
    let params = json!({ "type": "object", "description": "See docx_help(op)" });
    let repeatable = |tool: McpToolDef| {
        tool.with_annotations(ToolAnnotations::read_only().with_idempotent(true))
    };
    let creates = ToolAnnotations::write().with_idempotent(false);
    let replaces = ToolAnnotations::destructive().with_idempotent(false);
    vec![
        repeatable(McpToolDef::read_only(
            "docx_help",
            "List the operations of docx_inspect and docx_edit, or with op (and action) return their parameters and a full example",
            fields("op action", json!({ "op": string, "action": string })),
        )),
        repeatable(McpToolDef::read_only(
            "docx_get",
            "Read the text of a document or of one element: runs, tracked changes and tables cell by cell as JSON, or compact Markdown with paths as annotated_md. For headings and their paths use docx_inspect outline",
            fields("path! target format include_table_format", json!({
                "path": string,
                "target": text("e.g. /body/p[2], /body/p[@paraId=1A2B3C4D], /body/tbl[1] or /body/tbl[1]/tr[1]/tc[2] (default: /body)"),
                "format": { "type": "string", "enum": ["json", "annotated_md"] },
                "include_table_format": boolean
            })),
        )),
        repeatable(McpToolDef::read_only(
            "docx_inspect",
            "Read anything about a document without writing: outline, properties, lists of revisions, comments, styles and objects, diff of two documents, search of the local index, page images (preview), quality checks (audit), structural check (validate), XML of a part (raw), inline Markdown or RTF, the selection in an open Studio. E.g. {\"op\":\"outline\",\"path\":\"a.docx\"}",
            fields("op! action path dir params", json!({
                "op": { "type": "string", "enum": op_names(catalog, |mode| mode == OpMode::ReadOnly) },
                "action": string,
                "path": text("Document; not for search and diff"),
                "dir": text("search: directory"),
                "params": params
            })),
        )),
        McpToolDef::write(
            "docx_new",
            "Create a document at output_path, which must not exist yet: blank, from a .dotx / .dotm template, or from Markdown (CommonMark with tables, footnotes, task lists and $math$)",
            fields("output_path! from_template markdown markdown_path strip_signatures force_unprotect allow_macro_loss", json!({
                "output_path": string,
                "from_template": text("Its protection is kept unless force_unprotect"),
                "markdown": text("Markdown text"),
                "markdown_path": text("Markdown file; images beside it are embedded"),
                "strip_signatures": boolean,
                "force_unprotect": boolean,
                "allow_macro_loss": { "type": "boolean", "description": "Needed for a .dotm template unless output_path is .docm" }
            })),
        )
        .with_annotations(creates),
        McpToolDef::destructive(
            "docx_edit",
            "Apply ops in order and save once, in place or to output_path; if one fails nothing is written and op_index names it. Paths refer to the document after the ops before. compare, sanitize, merge, index and goto go alone. E.g. {\"path\":\"a.docx\",\"ops\":[{\"op\":\"set_paragraph\",\"params\":{\"target\":\"/body/p[2]\",\"text\":\"Hi\"}},{\"op\":\"table\",\"action\":\"add_row\",\"params\":{\"target\":\"/body/tbl[1]\"}}]}",
            fields(
                "path dir output_path ops! track_changes author strip_signatures force_unprotect allow_macro_loss confirm",
                json!({
                    "path": text("Document; not for compare and index"),
                    "dir": text("index: directory"),
                    "output_path": string,
                    "ops": {
                        "type": "array",
                        "minItems": 1,
                        "items": fields("op! action params", json!({
                            "op": { "type": "string", "enum": op_names(catalog, |mode| mode != OpMode::ReadOnly) },
                            "action": string,
                            "params": params
                        }))
                    },
                    "track_changes": flag("Record text, paragraph, list and row edits as tracked changes; not with fill, fields, fields_update, toc_insert or toc_update"),
                    "author": text("Of tracked changes and comments"),
                    "strip_signatures": flag("Allow a signed document; its signatures go"),
                    "force_unprotect": flag("Allow a protected document; its protection goes"),
                    "allow_macro_loss": flag("merge: accept that a .dotm template loses its macros"),
                    "confirm": flag("sanitize: must be true if it removes anything")
                }),
            ),
        )
        .with_requires_confirm(false)
        .with_annotations(replaces.clone()),
        McpToolDef::destructive(
            "docx_export",
            "Write a document as pdf, md or rtf to the file output_path, or as png pages (page-001.png, ...) into the directory output_path, or with grid as one png contact sheet to the file output_path. Replaces existing files, never the document itself",
            fields("path! format! output_path! pages markup revisions grid inline_image", json!({
                "path": string,
                "format": { "type": "string", "enum": ["pdf", "png", "md", "rtf"] },
                "output_path": string,
                "pages": text("pdf / png: e.g. 1,3-5 (default: all)"),
                "markup": { "type": "string", "enum": ["none", "simple", "all", "original"], "description": "pdf / png: how tracked changes print (default none)" },
                "revisions": { "type": "string", "enum": ["accepted", "original", "marked"], "description": "md: tracked changes (default accepted)" },
                "grid": { "anyOf": [{ "type": "string", "enum": ["auto"] }, { "type": "integer", "minimum": 1 }], "description": "png: columns of the contact sheet" },
                "inline_image": flag("With grid: return the image too")
            })),
        )
        .with_requires_confirm(false)
        .with_annotations(replaces),
    ]
}

/// What a failed operation says to do next.
const RETRY: &str = "Nothing was written. Fix the op and send the whole request again; docx_inspect outline and docx_get show the current paths.";

impl DocxMcp {
    pub fn new(scope: PathScope) -> Self {
        let catalog = catalog();
        Self {
            scope,
            tools: tool_defs(&catalog).into(),
            catalog: Arc::new(catalog),
            max_output_chars: DEFAULT_MAX_OUTPUT_CHARS,
        }
    }

    /// The output limit of the server, which failures are kept within.
    pub fn with_max_output_chars(mut self, limit: usize) -> Self {
        self.max_output_chars = limit;
        self
    }

    /// `invalid` without its schema when that would take it past the output limit, where the
    /// server would cut the message along with it.
    fn fitted(&self, invalid: ToolCallOutput) -> ToolCallOutput {
        if invalid.text.chars().count() <= self.max_output_chars {
            return invalid;
        }
        let mut content = invalid.structured_content.unwrap_or_default();
        if let Some(error) = content["error"].as_object_mut() {
            error.remove("schema");
        }
        ToolCallOutput::text(content.to_string())
            .with_structured_content(content)
            .with_error(true)
    }

    /// The operations of `docx_inspect` and `docx_edit`.
    pub fn catalog(&self) -> &OpCatalog {
        &self.catalog
    }

    fn path(&self, raw: &str) -> Result<PathBuf, McpError> {
        self.scope.resolve(raw).map_err(refused)
    }

    fn write_path(&self, raw: &str) -> Result<PathBuf, McpError> {
        self.scope.resolve_write(raw).map_err(refused)
    }

    fn write_dir(&self, raw: &str) -> Result<PathBuf, McpError> {
        self.scope.resolve_write_dir(raw).map_err(refused)
    }

    fn optional_path(&self, args: &Args, key: &str) -> Result<Option<PathBuf>, McpError> {
        args.optional_str(key)?
            .map(|raw| self.path(&raw))
            .transpose()
    }
}

fn refused(err: ops::ResolveError) -> McpError {
    McpError::invalid_params(err.to_string())
}

fn op_error(err: anyhow::Error) -> McpError {
    McpError::invalid_params(ops::client_message(&err))
}

fn parsed<T: DeserializeOwned>(raw: Value) -> Result<T, McpError> {
    serde_json::from_value(raw).map_err(|e| McpError::invalid_params(e.to_string()))
}

fn reply<T: Serialize>(result: Result<T>) -> Result<ToolCallOutput, McpError> {
    ToolCallOutput::json_structured(&result.map_err(op_error)?)
}

/// The `grid` of a request: `"auto"` or a number of columns.
fn grid(raw: &Value) -> Result<GridCols> {
    match raw.as_u64() {
        Some(cols) if cols > 0 => Ok(GridCols::from_usize(usize::try_from(cols)?)?),
        _ if raw == "auto" => Ok(GridCols::parse_str("auto")?),
        _ => anyhow::bail!("grid must be \"auto\" or a whole number of columns from 1"),
    }
}

fn with_images(output: ToolCallOutput, images: Vec<Vec<u8>>) -> Result<ToolCallResponse, McpError> {
    Ok(images
        .iter()
        .fold(output.into(), |out: ToolCallResponse, png| {
            out.with_image("image/png", BASE64.encode(png))
        }))
}

fn flag(args: &Args, key: &str) -> Result<bool, McpError> {
    Ok(args.optional_bool(key)?.unwrap_or(false))
}

/// Refuses to lose the macros of a `.dotm` template before anything is written.
fn keep_macros(template: &Path, keeps: bool, args: &Args) -> Result<()> {
    let has_macros = template
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("dotm"));
    if has_macros && !keeps && !flag(args, "allow_macro_loss")? {
        anyhow::bail!(
            "the macros of a .dotm template would be lost; pass allow_macro_loss: true to accept that"
        );
    }
    Ok(())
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
            let response = self.call_tool_response(name, raw).await;
            response.map(ToolCallResponse::into_output)
        })
    }

    fn call_tool_response<'a>(
        &'a self,
        name: &'a str,
        raw: Value,
    ) -> BoxFuture<'a, Result<ToolCallResponse, McpError>> {
        let (this, name) = (self.clone(), name.to_owned());
        Box::pin(async move {
            tokio::task::spawn_blocking(move || this.call(&name, raw))
                .await
                .map_err(|e| McpError::internal(e.to_string()))?
        })
    }
}

impl DocxMcp {
    /// One tool call, run to its end on the calling thread.
    fn call(&self, name: &str, raw: Value) -> Result<ToolCallResponse, McpError> {
        let args = Args::new(&raw)?;
        let tool = self
            .tools
            .iter()
            .find(|t| t.name == name)
            .ok_or_else(|| McpError::unknown_tool(name))?;
        let properties = tool.input_schema["properties"]
            .as_object()
            .expect("tool properties");
        args.reject_unknown(&properties.keys().map(String::as_str).collect::<Vec<_>>())?;
        let output = match name {
            "docx_help" => {
                let (op, action) = (args.optional_str("op")?, args.optional_str("action")?);
                Ok(self.catalog.help(op.as_deref(), action.as_deref()))
            }
            "docx_get" => self.get(&args),
            "docx_inspect" => match self.catalog.validate_inspect_request(&raw) {
                Ok(spec) if spec.op == "preview" => {
                    return self.preview(spec, &args, &raw["params"]);
                }
                Ok(spec) => self.inspect(spec, &args, &raw["params"]),
                Err(invalid) => Ok(self.fitted(invalid)),
            },
            "docx_new" => self.create(&args),
            "docx_edit" => match self.catalog.validate_edit_request(&raw) {
                Ok(specs) if specs[0].mode == OpMode::StandaloneEdit => {
                    self.edit_alone(specs[0], &args, &raw["ops"][0]["params"])
                }
                Ok(specs) => self.edit(&specs, &args, &raw),
                Err(invalid) => Ok(self.fitted(invalid)),
            },
            _ => match args.get("grid") {
                Some(cols) => return self.export_grid(&args, cols),
                None => self.export(&args),
            },
        };
        output.map(Into::into)
    }

    fn preview(&self, spec: &OpSpec, args: &Args, p: &Value) -> Result<ToolCallResponse, McpError> {
        let path = self.path(&args.required_str("path")?)?;
        let run = || -> Result<Preview> {
            let page = p["page"].as_u64().map(|page| page.to_string());
            let options = PreviewOptions {
                pages: page.or_else(|| p["pages"].as_str().map(str::to_owned)),
                dpi: p["dpi"].as_u64().map(u32::try_from).transpose()?,
                grid: p.get("grid").map(grid).transpose()?,
                markup: ops::markup_view(p["markup"].as_str())?,
            };
            let draw = options.grid.is_some() || p["inline_image"] == json!(true);
            ops::preview(&path, &options, draw)
        };
        match run() {
            Ok(preview) => with_images(ToolCallOutput::json_structured(&preview)?, preview.images),
            Err(err) => {
                let hint = "Check the paths and params of the request.";
                Ok(failed(None, spec, &err, hint).into())
            }
        }
    }

    /// `docx_export` of png pages side by side on one sheet, into the file `output_path`.
    fn export_grid(&self, args: &Args, cols: &Value) -> Result<ToolCallResponse, McpError> {
        let grid = Some(grid(cols).map_err(op_error)?);
        let path = self.path(&args.required_str("path")?)?;
        let raw = args.required_str("output_path")?;
        if args.required_str("format")? != "png" || args.optional_str("revisions")?.is_some() {
            return Err(McpError::invalid_params(
                "grid goes with format png, and not with revisions",
            ));
        }
        let options = PreviewOptions {
            pages: args.optional_str("pages")?,
            dpi: None,
            grid,
            markup: ops::markup_view(args.optional_str("markup")?.as_deref()).map_err(op_error)?,
        };
        let inline = flag(args, "inline_image")?;
        let output = self.write_path(&raw)?;
        let saved = ops::export_grid(&path, &output, &options).map_err(op_error)?;
        let images = if inline {
            saved.preview.images.clone()
        } else {
            Vec::new()
        };
        with_images(ToolCallOutput::json_structured(&saved)?, images)
    }

    fn get(&self, args: &Args) -> Result<ToolCallOutput, McpError> {
        let path = self.path(&args.required_str("path")?)?;
        let target = args.optional_str("target")?;
        let target = target.as_deref();
        match args.optional_str("format")?.as_deref() {
            None | Some("json") if flag(args, "include_table_format")? => {
                reply(ops::get_with_table_format(&path, target))
            }
            None | Some("json") => reply(ops::get(&path, target)),
            Some("annotated_md") => {
                let md = ops::get_annotated_markdown(&path, target).map_err(op_error)?;
                Ok(ToolCallOutput::text(md.clone())
                    .with_structured_content(json!({ "markdown": md })))
            }
            Some(other) => Err(McpError::invalid_params(format!(
                "format {other:?} is not json or annotated_md"
            ))),
        }
    }

    fn inspect(&self, spec: &OpSpec, args: &Args, p: &Value) -> Result<ToolCallOutput, McpError> {
        let path = match args.optional_str("path")? {
            Some(raw) => self.path(&raw)?,
            None => PathBuf::new(),
        };
        let detail = |key: &str| p[key].as_bool().unwrap_or(false);
        let text = |key: &str| p[key].as_str().unwrap_or_default();
        let run = || -> Result<Value> {
            Ok(match spec.op.as_str() {
                "info" => ops::properties(&path)?,
                "outline" => {
                    let mut outline = json!(ops::outline(&path)?);
                    if detail("include_properties") {
                        if let (Some(into), Value::Object(from)) =
                            (outline.as_object_mut(), ops::properties(&path)?)
                        {
                            into.extend(from);
                        }
                    }
                    outline
                }
                "stats" => json!(ops::stats(&path)?),
                "selection" => {
                    let mut selection = json!(fetch_selection(APP, &path)?);
                    trim_text_preview(&mut selection, self.max_output_chars);
                    selection
                }
                "search" => {
                    let limit = p["limit"].as_u64().map_or(Ok(20), usize::try_from)?;
                    let dir = args.as_map().get("dir").and_then(Value::as_str);
                    let hits =
                        crate::index::search_default(text("query"), &self.scope, dir, limit)?;
                    json!({ "hits": hits })
                }
                "diff" => {
                    let old = self.scope.resolve(text("old_path"))?;
                    json!(ops::diff(&old, &self.scope.resolve(text("new_path"))?)?)
                }
                "list_revisions" => json!({ "revisions": ops::revisions(&path)? }),
                "list_comments" => json!({ "comments": ops::comments(&path)? }),
                "list_notes" => json!({ "notes": ops::notes_list(&path)? }),
                "list_styles" if detail("detail") => json!(ops::styles_detail(&path)?),
                "list_styles" => json!({ "styles": ops::styles_list(&path)? }),
                "list_fields" => json!(ops::fields(&path)?),
                "list_sdt" => json!(ops::sdts(&path)?),
                "list_textboxes" => json!(ops::textboxes(&path)?),
                "list_equations" => json!(ops::equations(&path)?),
                "list_charts" => json!(ops::charts(&path)?),
                "list_bookmarks" => json!({ "bookmarks": ops::bookmarks(&path)? }),
                "get_watermark" => json!(ops::watermark(&path)?),
                "get_page_setup" => json!(ops::page_setup_get(&path)?),
                "export_md" => {
                    let view = match p.get("revisions") {
                        Some(view) => serde_json::from_value(view.clone())?,
                        None => MarkdownRevisionView::default(),
                    };
                    ops::export_md(&path, view, None)?.keyed("markdown")
                }
                "audit" => json!(ops::audit(&path)?),
                "raw" => {
                    let params = serde_json::from_value(p.clone())?;
                    json!(ops::raw(&path, &params, self.max_output_chars)?)
                }
                "validate" => json!(ops::validate(&path)?),
                "export_rtf" => ops::export_rtf(&path, None)?.keyed("rtf"),
                op => anyhow::bail!("{op} has no reader"),
            })
        };
        match run() {
            Ok(result) => ToolCallOutput::json_structured(&result),
            Err(err) => Ok(failed(
                None,
                spec,
                &err,
                "Check the paths and params of the request.",
            )),
        }
    }

    fn create(&self, args: &Args) -> Result<ToolCallOutput, McpError> {
        let output = self.write_path(&args.required_str("output_path")?)?;
        let template = self.optional_path(args, "from_template")?;
        let source = self.optional_path(args, "markdown_path")?;
        // as it is: `optional_str` would trim the indent of a leading code block
        let markdown = match args.get("markdown") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => Some(text.as_str()),
            Some(_) => return Err(McpError::invalid_params("'markdown' must be a string")),
        };
        reply(match (template, markdown, source) {
            (None, None, None) => ops::create_new(&output),
            (Some(template), None, None) => {
                let docm = output
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("docm"));
                keep_macros(&template, docm, args).map_err(op_error)?;
                let (strip, force) = (
                    flag(args, "strip_signatures")?,
                    flag(args, "force_unprotect")?,
                );
                ops::create_from_template(&template, &output, strip, force)
            }
            (None, Some(text), None) => ops::create_from_markdown(text, None, &output),
            (None, None, Some(file)) => ops::read_text(&file)
                .and_then(|text| ops::create_from_markdown(&text, Some(&file), &output)),
            _ => {
                return Err(McpError::invalid_params(
                    "pass at most one of from_template, markdown and markdown_path",
                ))
            }
        })
    }

    fn export(&self, args: &Args) -> Result<ToolCallOutput, McpError> {
        let path = self.path(&args.required_str("path")?)?;
        let raw = args.required_str("output_path")?;
        let format = args.required_str("format")?;
        let printed = matches!(format.as_str(), "pdf" | "png");
        for (key, fits) in [
            ("pages", printed),
            ("markup", printed),
            ("inline_image", false),
            ("revisions", format == "md"),
        ] {
            if !fits && args.get(key).is_some_and(|v| !v.is_null()) {
                let what = match key {
                    "inline_image" => "goes with grid".to_string(),
                    _ => format!("does not go with format {format}"),
                };
                return Err(McpError::invalid_params(format!("{key} {what}")));
            }
        }
        let pages = args.optional_str("pages")?;
        let markup = ops::markup_view(args.optional_str("markup")?.as_deref()).map_err(op_error)?;
        match format.as_str() {
            "pdf" => reply(ops::export_pdf_as(
                &path,
                &self.write_path(&raw)?,
                markup,
                pages.as_deref(),
            )),
            "png" => reply(ops::render_pages(
                &path,
                &self.write_dir(&raw)?,
                pages.as_deref(),
                markup,
            )),
            "md" => {
                let view = match args.optional_str("revisions")? {
                    Some(view) => parsed(json!(view))?,
                    None => MarkdownRevisionView::default(),
                };
                reply(ops::export_md(&path, view, Some(&self.write_path(&raw)?)))
            }
            "rtf" => reply(ops::export_rtf(&path, Some(&self.write_path(&raw)?))),
            other => Err(McpError::invalid_params(format!(
                "format {other:?} is not pdf, png, md or rtf"
            ))),
        }
    }

    /// Ops that share one document: applied in memory, then saved once.
    fn edit(
        &self,
        specs: &[&OpSpec],
        args: &Args,
        raw: &Value,
    ) -> Result<ToolCallOutput, McpError> {
        let raw_path = args.required_str("path")?;
        let path = self.path(&raw_path)?;
        let output = match args.optional_str("output_path")? {
            Some(raw) => Some(self.write_path(&raw)?),
            None => self.write_path(&raw_path).map(|_| None)?,
        };
        let mut steps = Vec::with_capacity(specs.len());
        for (index, spec) in specs.iter().enumerate() {
            let item = &raw["ops"][index];
            let mut params = match flat_params(item) {
                Value::Object(params) => params,
                _ => Default::default(),
            };
            if let Some(Value::Array(edits)) = params.get_mut("edits") {
                for (i, edit) in edits.iter_mut().enumerate() {
                    match self.story_edit(raw, edit) {
                        Ok(flat) => *edit = flat,
                        Err(message) => return Ok(invalid_op_params_error(
                            Some(index),
                            &spec.op,
                            spec.action.as_deref(),
                            format!("edits[{i}]: {message}"),
                            "Give edits items the op, action and params that docx_edit ops take.",
                            None,
                        )),
                    }
                }
            }
            steps.push(EditStep {
                op: spec.op.clone(),
                params: Value::Object(params),
            });
        }
        let options = parsed(raw.clone())?;
        match ops::edit_steps(&path, output.as_deref(), &steps, options, &self.scope) {
            Ok(result) => ToolCallOutput::json_structured(&result),
            Err(err) => {
                let spec = specs[err.index.unwrap_or(0)];
                Ok(failed(err.index, spec, &err.error, RETRY))
            }
        }
    }

    /// One item of the `edits` of a header, footer or note, in the flat form the document layer
    /// takes: `{op, action?, ...params}`.
    fn story_edit(&self, root: &Value, item: &Value) -> Result<Value, String> {
        let op = item["op"].as_str().unwrap_or_default();
        let action = item["action"].as_str();
        let known = STORY_OPS.contains(&op);
        let specs = self.catalog.find(op, action);
        let Some(spec) = specs
            .iter()
            .find(|s| known && s.action.as_deref() == action)
        else {
            return Err(format!("no op {op:?} with action {action:?} to use here"));
        };
        let none = json!({});
        let params = item.get("params").unwrap_or(&none);
        self.catalog.validate_op_request(spec, root, params)?;
        let mut flat = flat_params(item);
        flat["op"] = json!(op);
        Ok(flat)
    }

    /// The operations that read or write more than one document.
    fn edit_alone(
        &self,
        spec: &OpSpec,
        args: &Args,
        p: &Value,
    ) -> Result<ToolCallOutput, McpError> {
        if spec.op == "sanitize" && sanitize_removes(p)? && !flag(args, "confirm")? {
            return Ok(invalid_op_params_error(
                Some(0),
                &spec.op,
                None,
                "this copy loses content for good; pass confirm: true beside ops to accept that",
                "Set confirm: true, or every remove_* option that is on by default and accept_revisions to false.",
                None,
            ));
        }
        match self.run_alone(spec, args, p) {
            Ok(result) => ToolCallOutput::json_structured(&result),
            Err(err) => Ok(failed(
                Some(0),
                spec,
                &err,
                "Fix the request and send it again.",
            )),
        }
    }

    fn run_alone(&self, spec: &OpSpec, args: &Args, p: &Value) -> Result<Value> {
        let resolve = |raw: &str| self.scope.resolve(raw);
        let output = match args.optional_str("output_path")? {
            Some(raw) => self.scope.resolve_write(&raw)?,
            None => PathBuf::new(),
        };
        let path = match args.optional_str("path")? {
            Some(raw) => resolve(&raw)?,
            None => PathBuf::new(),
        };
        let (strip, force) = (
            flag(args, "strip_signatures")?,
            flag(args, "force_unprotect")?,
        );
        let mut params = if p.is_null() { json!({}) } else { p.clone() };
        params["strip_signatures"] = json!(strip);
        params["force_unprotect"] = json!(force);
        let named = |key: &str| p[key].as_str().unwrap_or_default();
        Ok(match spec.op.as_str() {
            "compare" => {
                let (old, new) = (resolve(named("old_path"))?, resolve(named("new_path"))?);
                let author = args.optional_str("author")?;
                json!(ops::compare(&old, &new, &output, author, strip, force)?)
            }
            "sanitize" => {
                let params = serde_json::from_value(params)?;
                json!(ops::sanitize(&path, &output, params)?)
            }
            "goto" => post_goto(APP, &path, p)?,
            "merge" => {
                let out_dir = self.scope.resolve_write_dir(named("out_dir"))?;
                let data = p["data_path"].as_str().map(resolve).transpose()?;
                keep_macros(&path, false, args)?;
                let (records, params) = (p.get("records"), serde_json::from_value(params)?);
                json!(ops::merge(
                    &path,
                    data.as_deref(),
                    records,
                    &out_dir,
                    &params
                )?)
            }
            _ => {
                let dir = resolve(&args.required_str("dir")?)?;
                let depth = p["depth"].as_u64().and_then(|n| usize::try_from(n).ok());
                json!(DocIndex::open_default()?.scan_root(&dir, depth)?)
            }
        })
    }
}

/// Whether `sanitize` with the params `p` removes or accepts anything, as it does by default.
fn sanitize_removes(p: &Value) -> Result<bool, McpError> {
    let options: SanitizeParams = match p {
        Value::Null => SanitizeParams::default(),
        p => parsed(p.clone())?,
    };
    // Every option is a removal, off when false; the two save options are not among `params`.
    let options = json!(options);
    Ok(options
        .as_object()
        .is_some_and(|options| options.values().any(|on| on == &json!(true))))
}

/// The `params` of an op item with its `action` among them.
fn flat_params(item: &Value) -> Value {
    let mut params = item.get("params").cloned().unwrap_or_else(|| json!({}));
    if let Some(action) = item["action"].as_str() {
        params["action"] = json!(action);
    }
    params
}

fn failed(index: Option<usize>, spec: &OpSpec, err: &anyhow::Error, hint: &str) -> ToolCallOutput {
    let message = ops::client_message(err);
    op_failed_error(index, &spec.op, spec.action.as_deref(), message, hint, None)
}

pub fn config(read_only: bool) -> McpServerConfig {
    config_with(read_only, None)
}

pub fn config_with(read_only: bool, max_output_chars: Option<usize>) -> McpServerConfig {
    let cfg = McpServerConfig::new(SERVER_NAME, env!("CARGO_PKG_VERSION"))
        .with_read_only(read_only)
        .with_instructions(INSTRUCTIONS);
    match max_output_chars {
        Some(limit) => cfg.with_max_output_chars(limit),
        None => cfg,
    }
}

pub async fn run(
    read_only: bool,
    root: Option<&Path>,
    max_output_chars: Option<usize>,
) -> Result<()> {
    let config = config_with(read_only, max_output_chars);
    let handler =
        DocxMcp::new(PathScope::new(root)?).with_max_output_chars(config.max_output_chars);
    Ok(run_stdio(config, handler).await?)
}
