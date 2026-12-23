//! Read and write tools shared by the stdio and HTTP MCP transports.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use bitefoundry_docx::MarkdownRevisionView;
use bitefoundry_mcp::{
    run_stdio, Args, BoxFuture, McpError, McpHandler, McpServerConfig, McpToolDef, ToolCallOutput,
};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use crate::merge_cli::MergeParams;
use crate::ops::{
    self, BatchParams, ColumnsParams, CommentEditParams, DeleteBlockParams, DeleteImageParams,
    EquationEditParams, InsertImageParams, InsertParagraphParams, PageSetupParams, PathScope,
    ResizeImageParams, ReviewRevisionsParams, SanitizeParams, SdtInsertParams, SdtSetParams,
    SetParagraphParams, TableEditParams, TextboxSetParams, TocInsertParams, WatermarkParams,
};

pub const SERVER_NAME: &str = "docx";

/// Cheap to clone: each tool call runs on the blocking pool with its own handle.
#[derive(Clone)]
pub struct DocxMcp {
    scope: PathScope,
    tools: Arc<[McpToolDef]>,
}

/// Tools that can remove content or protection; clients are told so, without a confirm step.
const DESTRUCTIVE: [&str; 13] = [
    "docx_delete_block",
    "docx_chart_delete",
    "docx_sanitize",
    "docx_revisions_review",
    "docx_batch",
    "docx_table_edit",
    "docx_notes_edit",
    "docx_comments_edit",
    "docx_bookmark_edit",
    "docx_protection_set",
    "docx_header_footer",
    "docx_image_insert",
    "docx_sdt_set",
];

fn schema(properties: Value, required: &[&str]) -> Value {
    let mut schema = json!({
        "type": "object",
        "properties": properties,
        "additionalProperties": false
    });
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    schema
}

/// Removes `description` and `default` from a schema and the schemas inside it.
fn strip_descriptions(schema: &mut Value) {
    let Value::Object(map) = schema else { return };
    map.remove("description");
    map.remove("default");
    for (key, value) in map.iter_mut() {
        match value {
            Value::Object(props) if key == "properties" => {
                props.values_mut().for_each(strip_descriptions);
            }
            Value::Array(items) => items.iter_mut().for_each(strip_descriptions),
            _ => strip_descriptions(value),
        }
    }
}

/// `first` with the properties of `second` added.
fn merged(mut first: Value, second: Value) -> Value {
    if let (Value::Object(into), Value::Object(from)) = (&mut first, second) {
        into.extend(from);
    }
    first
}

fn authoring_tools(save: Value, runs: &Value) -> Vec<McpToolDef> {
    let string = json!({"type":"string"});
    let integer = json!({"type":"integer"});
    let boolean = json!({"type":"boolean"});
    let strings = json!({"type":"array","items":string});
    let spacing = schema(
        json!({"before_twips":integer,"after_twips":integer,"line":integer,"line_rule":string}),
        &[],
    );
    let indent = schema(
        json!({"left_twips":integer,"right_twips":integer,"first_line_twips":integer,"hanging_twips":integer}),
        &[],
    );
    let mut para = schema(
        json!({"align":string,"spacing":spacing,"indent":indent,"keep_next":boolean,"keep_lines":boolean,"page_break_before":boolean,"heading_level":integer}),
        &[],
    );
    para["description"] = json!("Paragraph style formatting (align, spacing, indent, keep_next, keep_lines, page_break_before, heading_level); omitted fields stay unchanged");
    let mut run = schema(runs["items"]["properties"].clone(), &[]);
    run["properties"].as_object_mut().unwrap().remove("text");
    run["description"] = json!("Full run formatting replacement (all run properties except text); mutually exclusive with run_patch");
    let desc_prop = |ty: &str, desc: &str| json!({"type": ty, "description": desc});
    let mut props = json!({
        "author": desc_prop("string", "Alias for creator (document author)"),
        "clear_author": desc_prop("boolean", "Remove creator/author"),
    });
    for (name, val_desc, clear_desc) in [
        ("title", "Document title", "Remove title"),
        (
            "creator",
            "Document author (same field as author)",
            "Remove creator",
        ),
        ("subject", "Document subject", "Remove subject"),
        (
            "description",
            "Document summary/comments",
            "Remove description",
        ),
        (
            "keywords",
            "Comma- or space-separated keywords",
            "Remove keywords",
        ),
        (
            "last_modified_by",
            "Last editor name",
            "Remove last_modified_by",
        ),
        ("category", "Document category", "Remove category"),
        (
            "content_status",
            "Workflow status (e.g. Draft, Final)",
            "Remove content_status",
        ),
        (
            "created",
            "Creation timestamp (ISO-8601 UTC, e.g. 2026-01-31T09:00:00Z)",
            "Remove created",
        ),
        (
            "modified",
            "Modified timestamp (ISO-8601 UTC, e.g. 2026-01-31T09:00:00Z)",
            "Remove modified",
        ),
        (
            "revision",
            "Revision counter string (e.g. \"2\")",
            "Remove revision",
        ),
    ] {
        props[name] = desc_prop("string", val_desc);
        props[format!("clear_{name}")] = desc_prop("boolean", clear_desc);
    }
    let series = schema(json!({"name":string,"values":strings}), &["values"]);
    let mut run_patch = schema(
        json!({"bold":boolean,"italic":boolean,"underline":boolean,"strikethrough":boolean,"font":string,"east_asia_font":string,"font_size_half_pt":integer,"color":string,"highlight":string}),
        &[],
    );
    run_patch["description"] = json!("Partial run formatting patch (merges named fields only); mutually exclusive with run_props");
    let write = |name: &str, description: &str, fields: Value, required: &[&str]| {
        McpToolDef::write(
            name,
            description,
            schema(merged(save.clone(), fields), required),
        )
    };
    vec![
        write(
            "docx_style_upsert",
            "Create or update a paragraph or character style by style_id in a .docx/.docm document, saving in place or to output_path. \
             Existing styles keep omitted properties; new styles default to paragraph unless is_character is true. \
             Pass run_props to replace run formatting or run_patch to merge named fields (not both). Returns {output, ...}. \
             Fails on protected or signed documents unless force_unprotect or strip_signatures is true. \
             Use docx_styles_list to inspect existing styles first, or docx_doc_defaults for document-wide defaults.",
            json!({
                "style_id": desc_prop("string", "Style identifier to create or update (e.g. Quote, CustomCode)"),
                "name": desc_prop("string", "Human-readable display name"),
                "is_character": desc_prop("boolean", "True for a character style; false (default) for a paragraph style"),
                "based_on": desc_prop("string", "Parent style_id to inherit formatting from"),
                "next": desc_prop("string", "Style_id applied to the following paragraph (paragraph styles only)"),
                "is_default": desc_prop("boolean", "Mark as the default style of its kind"),
                "quick_format": desc_prop("boolean", "Show in the Quick Styles gallery"),
                "para_props": para,
                "run_props": run,
                "run_patch": run_patch
            }),
            &["path","style_id"],
        ),
        write(
            "docx_doc_defaults",
            "Set document-wide defaults for runs (font, east_asia_font, font_size_half_pt, color) \
             and paragraphs (spacing, align). Save in place or to output_path. Use force_unprotect to remove \
             protection and strip_signatures to remove digital signatures when required.",
            json!({
                "font":string,
                "east_asia_font":string,
                "font_size_half_pt":integer,
                "color":string,
                "spacing":spacing,
                "align":string
            }),
            &["path"],
        ),
        write(
            "docx_properties_set",
            "Patch core OOXML metadata properties (title, creator/author, subject, description, keywords, category, content_status, \
             last_modified_by, created/modified ISO-8601 UTC timestamps, revision) of a .docx/.docm document and save in place or to output_path. \
             Omitted fields stay unchanged; creator and author target the same field; clear_* flags remove a field and take precedence over a value. \
             Returns {output, ...}. Fails on protected or signed documents unless force_unprotect or strip_signatures is true. \
             Use docx_outline with include_properties: true to read current properties, or docx_sanitize to strip all metadata.",
            props,
            &["path"],
        ),
        write(
            "docx_track_revisions_set",
            "Set enabled to true or false to turn tracking of future edits on or off in the saved document. \
             Existing revisions remain pending. Save in place or to output_path. Use force_unprotect to \
             remove protection and strip_signatures to remove digital signatures when required.",
            json!({"enabled":boolean}),
            &["path","enabled"],
        ),
        write(
            "docx_protection_set",
            "Set passwordless document protection or clear it with clear or kind none. Changing existing protection needs force_unprotect.",
            json!({
                "kind":{"type":"string","enum":["none","read_only","comments","tracked_changes","forms"]},
                "clear":boolean,
                "enforced":boolean,
                "formatting":boolean
            }),
            &["path"],
        ),
        write(
            "docx_bookmark_edit",
            "Add (action: \"add\") or delete (action: \"delete\") a named bookmark in a .docx/.docm document and save in place or to output_path. \
             For add, start_path is required (e.g. /body/p[2]); start_char and end_char are optional 0-based Unicode character offsets (defaulting to the paragraph bounds), and end_path defaults to start_path. \
             For delete, only name is needed. Returns {output, ...}. Fails on protected or signed documents unless force_unprotect or strip_signatures is true. \
             Use docx_bookmarks_list first to inspect existing bookmark names and ranges.",
            json!({
                "action":{"type":"string","enum":["add","delete"],"description":"Operation: add a bookmark or delete by name"},
                "name": desc_prop("string", "Bookmark name"),
                "start_path": desc_prop("string", "add: start paragraph path (e.g. /body/p[2])"),
                "start_char": desc_prop("integer", "add: 0-based Unicode char start offset (default: 0)"),
                "end_path": desc_prop("string", "add: end paragraph path (default: start_path)"),
                "end_char": desc_prop("integer", "add: 0-based Unicode char end offset (default: paragraph end)")
            }),
            &["path","action","name"],
        ),
        write(
            "docx_field_insert",
            "Insert a field in the paragraph at target. Supply the field code in instruction (e.g. PAGE), \
             optional display text in cached_result and an optional Unicode character offset in at_char. \
             Save in place or to output_path. Use force_unprotect to remove protection and strip_signatures \
             to remove digital signatures when required.",
            json!({"target":string,"instruction":string,"at_char":integer,"cached_result":string}),
            &["path","target","instruction"],
        ),
        write(
            "docx_fields_update",
            "Refresh cached display results of supported fields (DATE and plain REF bookmark references; locked or unsupported fields are skipped) \
             in a .docx/.docm document and save in place or to output_path. Returns {output, updated} with the refreshed field count. \
             Fails on protected or signed documents unless force_unprotect or strip_signatures is true. \
             Use docx_fields_list to inspect fields first, docx_field_insert to add one, or docx_toc_update to rebuild a table of contents.",
            json!({}),
            &["path"],
        ),
        write(
            "docx_chart_update",
            "Update one chart using the required target path from docx_charts_list (e.g. /body/p[2]/chart[1]). \
             Supply title, categories or series to refresh the chart cache. Only supply xlsx_path to replace \
             the embedded workbook. Save in place or to output_path.",
            json!({
                "target":string,
                "title":string,
                "categories":strings,
                "series":{"type":"array",
                "items":series},
                "xlsx_path":string
            }),
            &["path","target"],
        ),
        write(
            "docx_chart_delete",
            "Delete one chart using its target path from docx_charts_list. Use docx_delete_block to remove \
             an entire paragraph or table. Save in place or to output_path. Use force_unprotect to remove \
             protection and strip_signatures to remove digital signatures when required.",
            json!({"target":string}),
            &["path","target"],
        ),
    ]
}

/// Derive each tagged step from its tool, excluding the document and save options.
/// Stories (`story`) take the body's steps but those of charts, which only the body holds.
fn ordered_steps(tools: &[McpToolDef], story: bool) -> Value {
    let mut fields = json!({});
    let mut names = Vec::new();
    for (op, tool) in [
        ("set_paragraph", "docx_set_paragraph"),
        ("insert_paragraph", "docx_insert_paragraph"),
        ("delete_block", "docx_delete_block"),
        ("table", "docx_table_edit"),
        ("insert_image", "docx_image_insert"),
        ("insert_inline_image", "docx_image_insert"),
        ("replace_image", "docx_image_insert"),
        ("resize_image", "docx_image_insert"),
        ("delete_image", "docx_image_insert"),
        ("insert_field", "docx_field_insert"),
        ("update_chart", "docx_chart_update"),
        ("delete_chart", "docx_chart_delete"),
        ("add_bookmark", "docx_bookmark_edit"),
        ("delete_bookmark", "docx_bookmark_edit"),
    ] {
        if story && matches!(op, "update_chart" | "delete_chart") {
            continue;
        }
        let def = tools.iter().find(|t| t.name == tool).expect("batch tool");
        let mut props = def.input_schema["properties"].clone();
        props.as_object_mut().unwrap().retain(|key, _| {
            let key = key.as_str();
            if matches!(
                key,
                "path"
                    | "output_path"
                    | "author"
                    | "force_unprotect"
                    | "strip_signatures"
                    | "track_changes"
            ) {
                return false;
            }
            match op {
                "insert_image" => matches!(
                    key,
                    "image_path" | "after" | "width_mm" | "height_mm" | "alt_name"
                ),
                "insert_inline_image" => matches!(
                    key,
                    "image_path" | "target" | "at_char" | "width_mm" | "height_mm" | "alt_name"
                ),
                "replace_image" => {
                    matches!(key, "image_path" | "target" | "drawing_index" | "alt_name")
                }
                "resize_image" => {
                    matches!(key, "target" | "drawing_index" | "width_mm" | "height_mm")
                }
                "delete_image" => matches!(key, "target" | "drawing_index"),
                "add_bookmark" => key != "action",
                "delete_bookmark" => key == "name",
                _ => true,
            }
        });
        for key in props.as_object().unwrap().keys() {
            fields[key] = if key == "runs" {
                props[key].clone()
            } else {
                json!({})
            };
        }
        names.push(op);
    }
    strip_descriptions(&mut fields["runs"]);
    fields["op"] = json!({"type":"string","enum":names});
    let item = schema(fields, &["op"]);
    json!({"type":"array","description":"In order: op + matching tool fields.","items":item})
}

impl DocxMcp {
    pub fn new(scope: PathScope) -> Self {
        let path = json!({ "type": "string", "description": "Input file" });
        let output_path = json!({ "type": "string", "description": "Save copy here" });
        let author = json!({ "type": "string", "description": "Tracked-change author" });
        let markup = json!({ "type": "string", "enum": ["none", "simple", "all", "original"], "default": "none", "description": "Tracked changes: none prints as if every change was accepted, simple adds a bar beside each changed paragraph, all marks insertions and deletions, original shows pre-edit text" });
        let strip_signatures = json!({
            "type": "boolean",
            "default": false,
            "description": "Strip digital signatures"
        });
        let force_unprotect = json!({
            "type": "boolean",
            "default": false,
            "description": "Remove document protection"
        });
        let border_shape = "Per side: {style, size_eighths_pt, color}";
        let border = json!({
            "type": "object",
            "properties": {
                "style": { "type": "string" },
                "size_eighths_pt": { "type": "integer", "minimum": 0 },
                "color": { "type": "string" }
            },
            "required": ["style"],
            "additionalProperties": false
        });
        let path_only = || schema(json!({ "path": path }), &["path"]);
        let revisions = json!({ "type": "string", "enum": ["accepted", "original", "marked"], "default": "accepted", "description": "Tracked changes: accepted shows insertions and leaves deletions out, original the reverse, marked shows insertions as {++text++} and deletions as ~~text~~" });
        let runs = json!({
            "type": "array",
            "description": "The text as runs, each with its own formatting, instead of text and the single-run properties (font, size_pt, color, bold, ...)",
            "items": {
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "bold": { "type": "boolean", "default": false },
                    "italic": { "type": "boolean", "default": false },
                    "underline": { "type": "boolean", "default": false },
                    "strike": { "type": "boolean", "default": false },
                    "double_strike":{"type":"boolean"},"underline_style":{"type":"string"},"letter_spacing_twips":{"type":"integer"},"east_asia_font":{"type":"string"},"char_style":{"type":"string"},
                    "font": { "type": "string", "description": "Font family name" },
                    "size_pt": { "type": "number", "description": "Font size in points" },
                    "color": { "type": "string", "description": "Text color as RRGGBB" },
                    "highlight": { "type": "string", "description": "Highlight color name, e.g. yellow" },
                    "vert_align": { "type": "string", "enum": ["baseline", "superscript", "subscript"] },
                    "hyperlink": { "type": "string", "description": "URL or #bookmark the run links to" },
                    "shading": { "type": "string", "description": "Background fill of this run as RRGGBB (the run_shading of a single-run text); not the paragraph fill" },
                    "caps": { "type": "boolean", "default": false },
                    "small_caps": { "type": "boolean", "default": false }
                },
                "required": ["text"],
                "additionalProperties": false
            }
        });
        // The look properties of docx_set_paragraph, apart from the rest: one `json!` object with
        // all of them is past the macro recursion limit.
        let set_look = json!({
            "style": { "type": "string", "description": "Paragraph style: an id or name from docx_styles_list, or a built-in such as Quote" },
            "shading": { "type": "string", "description": "Paragraph fill as RRGGBB; clear removes it" },
            "clear_shading": { "type": "boolean", "default": false },
            "border_box": { "type": "string", "description": "The same border on all four sides as STYLE[:EIGHTHS_OF_A_POINT[:RRGGBB]], e.g. single:6:1F4E79; clear removes the borders" },
            "borders": {
                "type": "object",
                "properties": { "top": border, "bottom": border, "left": border, "right": border, "between": border },
                "additionalProperties": false,
                "description": border_shape
            },
            "clear_borders": { "type": "boolean", "default": false },
            "tabs": {
                "type": "array",
                "description": "Custom tab stops, replacing the paragraph's own",
                "items": {
                    "type": "object",
                    "properties": {
                        "pos_twips": { "type": "integer", "description": "Distance from the text margin in twips (567 = 1 cm)" },
                        "align": { "type": "string", "enum": ["left", "center", "right", "decimal", "clear"] },
                        "leader": { "type": "string", "enum": ["none", "dot", "hyphen", "underscore"], "default": "none" }
                    },
                    "required": ["pos_twips", "align"],
                    "additionalProperties": false
                }
            },
            "clear_tabs": { "type": "boolean", "default": false },
            "keep_next": { "type": "boolean", "description": "Keep the paragraph on the page of the one after it" },
            "keep_lines": { "type": "boolean", "description": "Keep all lines of the paragraph on one page" },
            "widow_control": { "type": "boolean", "description": "Never leave one line of the paragraph alone on a page; false allows it" },
            "run_shading": { "type": "string", "description": "Background fill of the new text as RRGGBB" },
            "caps": { "type": "boolean", "default": false, "description": "Show the new text in capitals" },
            "small_caps": { "type": "boolean", "default": false, "description": "Show the new text in small capitals" },
            "force_unprotect": force_unprotect,
            "runs": runs
        });
        let string = json!({"type":"string"});
        let integer = json!({"type":"integer"});
        let boolean = json!({"type":"boolean"});
        let margins = schema(
            json!({"top":integer,"bottom":integer,"left":integer,"right":integer}),
            &[],
        );
        let look = schema(
            json!({"first_row":boolean,"last_row":boolean,"first_column":boolean,"last_column":boolean,"no_h_band":boolean,"no_v_band":boolean}),
            &[],
        );
        let height = schema(
            json!({"val_twips":integer,"rule":{"type":"string","enum":["auto","at_least","exact"]}}),
            &["val_twips"],
        );
        let mut borders = schema(
            json!({"top":border,"bottom":border,"left":border,"right":border,"inside_h":border,"inside_v":border}),
            &[],
        );
        borders["description"] = json!(border_shape);
        let table_props = json!({
            "align":string,
            "indent_dxa":integer,
            "look":look,
            "tbl_style":string,
            "cell_margins":margins,
            "layout_fixed":boolean,
            "borders":borders,
            "margins":margins,
            "clear_margins":boolean,
            "text_direction":{"type":"string","enum":["lr_tb","tb_rl","bt_lr"]},
            "clear_text_direction":boolean,
            "no_wrap":boolean,
            "height":height,
            "clear_height":boolean
        });
        let mut page_borders = schema(
            json!({"top":border,"bottom":border,"left":border,"right":border,"offset_from":string,"display":string,"z_order":string,"space_pt":integer}),
            &[],
        );
        page_borders["description"] = json!(border_shape);
        let mut line_numbering = schema(
            json!({"count_by":integer,"start":integer,"distance_twips":integer,"restart":string}),
            &[],
        );
        line_numbering["description"] = json!("Section line numbering (count_by, start, distance_twips, restart: new_page|new_section|continuous)");
        let decorations = json!({
            "after":{"type":"string","description":"Insert a section break after this block path (e.g. /body/p[2])"},
            "break_type":{"type":"string","enum":["next_page","next_column","continuous","odd_page","even_page"],"description":"Kind of section break to insert with after"},
            "delete_section_break":{"type":"boolean","description":"Remove the section break at section_index (requires section_index)"},
            "page_borders":page_borders,
            "clear_page_borders":{"type":"boolean","description":"Remove section page borders"},
            "page_background":{"type":"string","description":"Page background color as RRGGBB"},
            "clear_page_background":{"type":"boolean","description":"Remove page background fill"},
            "vertical_align":{"type":"string","description":"Page vertical alignment: top, center, both or bottom"},
            "clear_vertical_align":{"type":"boolean","description":"Reset vertical alignment to default"},
            "line_numbering":line_numbering,
            "clear_line_numbering":{"type":"boolean","description":"Remove section line numbering"}
        });
        let mut tools = vec![
            McpToolDef::read_only(
                "docx_outline",
                "Find headings and their paths before reading paragraphs with docx_get. Returns paragraph, table, \
                 revision and comment counts, signature status and any protection settings (kind, enforced, formatting). \
                 Set include_properties for metadata, track_revisions and floating anchors.",
                schema(json!({"path":path,"include_properties":boolean}),&["path"]),
            ),
            McpToolDef::read_only(
                "docx_get",
                "Read the whole body or one element by target path. JSON includes visible text, styled runs, \
                 inline insertions and deletions, and tables cell by cell. Set format to annotated_md for compact \
                 Markdown with paths, tracked changes and comments. Use docx_outline for headings or docx_stats for counts.",
                schema(
                    json!({
                        "path": path,
                        "target": {
                            "type": "string",
                            "default": ops::DEFAULT_TARGET,
                            "description": "\"/body\", \"/body/p[2]\", \"/body/tbl[1]\", \"/body/tbl[1]/tr[1]/tc[2]\" or \"/body/tbl[1]/tr[1]/tc[2]/p[1]\" (1-based)"
                        },
                        "include_table_format":boolean,
                        "format": { "type": "string", "enum": ["json", "annotated_md"], "default": "json" }
                    }),
                    &["path"],
                ),
            ),
            McpToolDef::read_only(
                "docx_revisions_list",
                "List tracked changes to inspect pending edits before review. Each revision includes its id, kind \
                 (insert, delete or paragraph_mark_delete), author, date, paragraph path and text. \
                 Use docx_revisions_review to accept or reject changes by id or all at once.",
                path_only(),
            ),
            McpToolDef::read_only(
                "docx_comments_list",
                "List document comments to locate feedback and identify the paragraph each comment refers to. \
                 Returns id, text, resolved status and available details such as author, date, initials and anchor_path. \
                 In docx_comments_edit, pass the id as parent_id to reply or as id to resolve or delete.",
                path_only(),
            ),
            McpToolDef::read_only(
                "docx_stats",
                "Measure document length without returning the body text. Returns counts of paragraphs, \
                 words, characters with and without spaces, Hangul characters and tables. Use docx_outline for heading paths.",
                path_only(),
            ),
            McpToolDef::read_only(
                "docx_diff",
                "Compare old_path to new_path without writing a file. Returns inserted, deleted and modified \
                 paragraphs and table cells with paths and text. Use docx_compare to save a redline with tracked changes.",
                schema(
                    json!({
                        "old_path": { "type": "string", "description": "Original document" },
                        "new_path": { "type": "string", "description": "Revised document" }
                    }),
                    &["old_path", "new_path"],
                ),
            ),
            McpToolDef::read_only(
                "docx_notes_list",
                "List all footnotes and endnotes in a .docx/.docm document, returning {notes} with each note's kind, id, display mark, text and referring body paragraph path (empty when none exist). Use before docx_notes_edit to look up note ids; use docx_notes_edit to add, edit or delete notes.",
                path_only(),
            ),
            McpToolDef::read_only(
                "docx_styles_list",
                "Paragraph styles: id (the value docx_set_paragraph style takes), name, heading level, resolved font, size, color, bold, italic, alignment and which one is the default. detail adds character styles and document defaults.",
                schema(json!({"path":path,"detail":boolean}),&["path"]),
            ),
            McpToolDef::read_only(
                "docx_export_md",
                "Convert the body to clean Markdown without target paths. Returns the text inline in markdown \
                 with its size in bytes and writes no file to disk. Supports headings, lists, quotes, code blocks, \
                 pipe tables, links and footnotes.",
                schema(json!({ "path": path, "revisions": revisions }), &["path"]),
            ),
            McpToolDef::read_only(
                "docx_export_rtf",
                "Convert the document to RTF with Unicode escapes for Korean text. Returns the text inline in rtf \
                 with its size in bytes and writes no file to disk.",
                path_only(),
            ),
            McpToolDef::read_only(
                "docx_fields_list",
                "List all fields across the body, headers and footers of a .docx/.docm document, returning {fields, toc} with each field's story part, paragraph path, kind (page, date, ref, merge_field, toc, etc.), instruction and cached result, plus toc metadata (switches, heading levels and entry count, or null if absent). Use before docx_fields_update, docx_field_insert or docx_toc_update.",
                path_only(),
            ),
            McpToolDef::read_only(
                "docx_sdt_list",
                "List all body content controls (SDTs) in a .docx/.docm document in document order, returning {sdts} with each control's target selector (for docx_sdt_set), id, tag, alias, kind (checkbox, dropdown, date, plain_text, rich_text) with kind-specific values, shown text, lock, data_bound and section_index (excludes headers/footers; empty when none exist). Use before docx_sdt_set to get selectors, or docx_sdt_insert to add new controls.",
                path_only(),
            ),
            McpToolDef::read_only(
                "docx_watermark_get",
                "Read the text watermark configured behind pages of a .docx/.docm document. Returns {watermark: {text, font, color, diagonal, semitransparent}} or {watermark: null} when absent. Use docx_watermark_set to add, replace or clear a watermark.",
                path_only(),
            ),
            McpToolDef::read_only(
                "docx_textboxes_list",
                "List all body text boxes in a .docx/.docm document in document order, returning {textboxes} with each box's target path (for docx_textbox_set), anchor_path, has_choice (DrawingML), has_fallback (VML), active_branch, paragraph texts, fill_color and border_color (DrawingML+VML fallback counts as one item; empty when none exist). Use before docx_textbox_set to look up targets for set or delete.",
                path_only(),
            ),
            McpToolDef::read_only(
                "docx_equations_list",
                "List all math equations in the body and tables of a .docx/.docm document in document order, returning {equations} with target path (for docx_equation_edit), para_path, index, display flag, latex and parsed nodes tree (empty when none exist). Use before docx_equation_edit to get targets for set or delete.",
                path_only(),
            ),
            McpToolDef::read_only(
                "docx_charts_list",
                "List all charts in the body and tables of a .docx/.docm document in document order from each chart's cached data, returning {charts} with target path, para_path, chart_type (multi-type joined with +), title, width_emu, height_emu, categories and series (empty when none exist). Use before docx_chart_update or docx_chart_delete to get the required target path.",
                path_only(),
            ),
            McpToolDef::read_only(
                "docx_search",
                "Find documents in the existing local index by query. An empty query lists recent files. \
                 Use dir to narrow the search and limit to cap results. Pass a hit's path to docx_get to read the document.",
                schema(json!({
                    "query": { "type": "string" },
                    "dir": { "type": "string", "description": "Restrict to this directory and its descendants" },
                    "limit": { "type": "integer", "minimum": 0, "default": 20 }
                }), &["query"]),
            ),
            McpToolDef::read_only(
                "docx_bookmarks_list",
                "List all named bookmarks in a .docx/.docm document in document order, returning {bookmarks} with each bookmark's name and range (empty when none exist). Use before docx_bookmark_edit to inspect existing names or before linking to #bookmark in docx_set_paragraph.",
                path_only(),
            ),
            McpToolDef::read_only(
                "docx_page_setup_get",
                "Read every section's page setup (paper size in twips, orientation, margins, headers/footers, page numbering, columns, borders, vertical alignment, line numbering) and page_background from a .docx/.docm document, returning {sections, page_background}. Use before docx_page_setup or docx_columns_set to inspect section indices and current layout; use docx_page_setup to modify them.",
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
                        },
                        "force_unprotect": force_unprotect,
                        "strip_signatures": strip_signatures
                    }),
                    &["path", "output_path", "vars"],
                ),
            ),
            McpToolDef::write(
                "docx_new",
                "Create a blank A4 document at output_path, or with from_template a document made from that .dotx / .dotm template (a .docm output_path keeps its macros, any other loses them). Fails if a file already exists there",
                schema(
                    json!({
                        "output_path": { "type": "string", "description": "Where to create the .docx" },
                        "from_template": { "type": "string", "description": "Template (.dotx / .dotm) to make the document from" },
                        "strip_signatures": strip_signatures,
                        "force_unprotect": { "type": "boolean", "default": false, "description": "Leave the template's document protection out of the new document" }
                    }),
                    &["output_path"],
                ),
            ),
            McpToolDef::write(
                "docx_set_paragraph",
                "Replace one paragraph's text with text (one styled run) or runs. Omit both to keep the existing runs when changing paragraph style, properties or list. If the paragraph already has tracked changes or track_changes is true, text insertions and deletions are recorded under author. With track_changes, paragraph style, properties and list (pPrChange) and run formatting (rPrChange) are recorded too; without it they apply directly. Saves in place or to output_path. Fails without writing on a digitally signed document unless strip_signatures is true",
                schema(
                    merged(json!({
                        "path": path,
                        "target": {
                            "type": "string",
                            "description": "\"/body/p[2]\" or \"/body/tbl[1]/tr[1]/tc[2]/p[1]\" (1-based)"
                        },
                        "text": { "type": "string", "description": "New paragraph text; without it the existing text and its formatting are kept" },
                        "output_path": output_path,
                        "font": { "type": "string", "description": "Font family name, e.g. \"Batang\"" },
                        "size_pt": { "type": "number", "description": "Font size in points" },
                        "color": { "type": "string", "description": "Text color as RRGGBB" },
                        "bold": { "type": "boolean", "default": false },
                        "italic": { "type": "boolean", "default": false },
                        "underline": { "type": "boolean", "default": false },
                        "strike": { "type": "boolean", "default": false },
                        "double_strike":{"type":"boolean"},"underline_style":{"type":"string"},"letter_spacing_twips":{"type":"integer"},"east_asia_font":{"type":"string"},"char_style":{"type":"string"},
                        "hyperlink": { "type": "string", "description": "Make the new text a link to this URL or #bookmark" },
                        "align": { "type": "string", "enum": ["left", "center", "right", "justify"] },
                        "page_break_before": { "type": "boolean", "description": "Start the paragraph on a new page; false removes the break" },
                        "list": { "type": "string", "enum": ["bullet", "decimal", "ganada", "lower_letter","upper_letter","lower_roman","upper_roman","chosung","korean_counting","decimal_enclosed_circle", "none"], "description": "Make the paragraph a list item; none takes it out of its list" },
                        "list_start":{"type":"integer","minimum":0},
                        "list_level": { "type": "integer", "minimum": 0, "maximum": 8, "description": "0-based nesting level inside list" },
                        "list_num_id": { "type": "integer", "description": "Continue the list with this num_id instead of starting a new one" },
                        "highlight": { "type": "string", "description": "Highlight color name, e.g. yellow, green, cyan, magenta" },
                        "vert_align": { "type": "string", "enum": ["baseline", "superscript", "subscript"] },
                        "space_before_pt": { "type": "number", "minimum": 0, "maximum": 1584, "description": "Space before the paragraph in points" },
                        "space_after_pt": { "type": "number", "minimum": 0, "maximum": 1584, "description": "Space after the paragraph in points" },
                        "line_spacing": { "type": "number", "minimum": 0.5, "maximum": 10, "description": "Line spacing as a multiple of single spacing, e.g. 1.5" },
                        "indent_left_pt": { "type": "number", "minimum": -720, "maximum": 720, "description": "Left indent in points" },
                        "track_changes": { "type": "boolean", "default": false, "description": "Track text insertions and deletions from text or runs, paragraph style, properties and list (pPrChange) and run formatting (rPrChange). Paragraphs with existing tracked changes track text automatically" },
                        "author": author,
                        "strip_signatures": strip_signatures
                    }), set_look),
                    &["path", "target"],
                ),
            ),
            McpToolDef::write(
                "docx_table_edit",
                "Insert a table, add / delete one row or column, style one cell, merge / split cells, set the width of an existing table and its columns, or set whether a row stays on one page or repeats as a header, and save in place, or to output_path when given. Row and column numbers are 1-based. Returns the paths it created. set_props accepts table formatting and widths together. delete_row with track_changes marks the row deleted as a tracked change instead of removing it; no other action is tracked. Column edits support merged tables. Every action fails on a digitally signed document unless strip_signatures is true",
                schema(
                    merged(json!({
                        "path": path,
                        "action": {
                            "type": "string",
                            "enum": ["insert_table", "add_row", "delete_row", "add_col", "delete_col", "style_cell", "merge", "split", "set_widths", "row_props","set_props"]
                        },
                        "target": {
                            "type": "string",
                            "description": "Table to change, e.g. \"/body/tbl[1]\"; required for every action except insert_table and style_cell"
                        },
                        "cell_path": { "type": "string", "description": "style_cell: cell to style, e.g. \"/body/tbl[1]/tr[1]/tc[2]\"" },
                        "shading": { "type": "string", "description": "style_cell: fill color as RRGGBB" },
                        "clear_shading": { "type": "boolean", "default": false },
                        "v_align": { "type": "string", "enum": ["top", "center", "bottom"] },
                        "clear_v_align": { "type": "boolean", "default": false },
                        "border_color": { "type": "string", "description": "style_cell: color of the four borders as RRGGBB or auto" },
                        "border_style": { "type": "string", "description": "style_cell: style of the four borders, e.g. single, double, dashed, dotted, none" },
                        "start_row": { "type": "integer", "minimum": 1, "description": "merge: first row of the region" },
                        "start_col": { "type": "integer", "minimum": 1, "description": "merge: first column of the region" },
                        "end_row": { "type": "integer", "minimum": 1, "description": "merge: last row of the region" },
                        "end_col": { "type": "integer", "minimum": 1, "description": "merge: last column of the region" },
                        "row": { "type": "integer", "minimum": 1, "description": "split: a row inside the merged cell. row_props: the row to change" },
                        "col": { "type": "integer", "minimum": 1, "description": "split: a column inside the merged cell" },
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
                        "width_mm": { "type": "number", "description": "set_widths: table width in millimetres; not together with width_pct" },
                        "width_pct": { "type": "number", "description": "set_widths: table width in percent of the text width, above 0 and at most 100" },
                        "col_widths_mm": {
                            "type": "array",
                            "items": { "type": "number" },
                            "description": "set_widths: a fixed width in millimetres for every column, left to right"
                        },
                        "cant_split": { "type": "boolean", "description": "row_props: the row never splits between pages" },
                        "repeat_header": { "type": "boolean", "description": "row_props: the row repeats as a header on every page" },
                        "track_changes": { "type": "boolean", "default": false, "description": "delete_row: mark the row deleted as a tracked change (trPr/del) by author instead of removing it. Any other action fails with it" },
                        "author": author,
                        "strip_signatures": strip_signatures,
                        "force_unprotect": force_unprotect,
                        "output_path": output_path
                    }),table_props),
                    &["path", "action"],
                ),
            ),
            McpToolDef::write(
                "docx_image_insert",
                "Insert a PNG, JPEG, GIF, BMP or WebP after a block (insert) or at at_char inside target (inline). replace, resize and delete use the zero-based drawing_index in target. Save in place or to output_path. Fails without writing on a digitally signed document unless strip_signatures is true",
                schema(
                    json!({
                        "path": path,
                        "action": { "type": "string", "enum": ["insert", "resize", "inline", "replace", "delete"], "default": "insert" },
                        "at_char":integer,
                        "image_path": { "type": "string", "description": "Image file for insert, inline or replace" },
                        "target": { "type": "string", "description": "inline / replace / resize / delete: paragraph that holds the image, e.g. \"/body/p[2]\" (required)" },
                        "drawing_index": { "type": "integer", "minimum": 0, "default": 0, "description": "replace / resize / delete: 0-based image in target" },
                        "height_mm": { "type": "number", "description": "resize: new height in millimetres; with only width_mm or height_mm the other keeps the aspect ratio" },
                        "after": {
                            "type": "string",
                            "description": "Block to insert after, e.g. \"/body/p[2]\" (default: start of the body)"
                        },
                        "width_mm": {
                            "type": "number",
                            "description": "Displayed width in millimetres (insert: up to 500); the height keeps the aspect ratio"
                        },
                        "alt_name": { "type": "string", "description": "Alternative text (default: the image file name)" },
                        "author": author,
                        "strip_signatures": strip_signatures,
                        "force_unprotect": force_unprotect,
                        "output_path": output_path
                    }),
                    &["path"],
                ),
            ),
            McpToolDef::write(
                "docx_page_setup",
                "Configure one section's paper, orientation, margins, first-page header/footer, page numbering, page borders, background, vertical alignment or line numbering, or insert (after + break_type) or delete (delete_section_break + section_index) a section break in a .docx/.docm document. \
                 Saves in place or to output_path; only supplied properties change (clear_* flags reset individual settings). Returns {output, ...}. \
                 Fails on protected or signed documents unless force_unprotect or strip_signatures is true. \
                 Use docx_page_setup_get to inspect section indices first, or docx_columns_set for multi-column layouts.",
                schema(
                    merged(json!({
                        "path": path,
                        "section_index": { "type": "integer", "minimum": 0, "description": "0-based section (default: the last one)" },
                        "paper": { "type": "string", "enum": ["a4", "letter", "a5", "legal"], "description": "Standard paper size" },
                        "landscape": { "type": "boolean", "description": "True for landscape, false for portrait" },
                        "margin_top_mm": { "type": "number", "description": "Top margin in mm (negative fixes header distance)" },
                        "margin_bottom_mm": { "type": "number", "description": "Bottom margin in mm (negative fixes footer distance)" },
                        "margin_left_mm": { "type": "number", "minimum": 0, "description": "Left margin in mm" },
                        "margin_right_mm": { "type": "number", "minimum": 0, "description": "Right margin in mm" },
                        "margin_header_mm": { "type": "number", "minimum": 0, "description": "Distance of the header from the top edge of the paper" },
                        "margin_footer_mm": { "type": "number", "minimum": 0, "description": "Distance of the footer from the bottom edge of the paper" },
                        "margin_gutter_mm": { "type": "number", "minimum": 0, "description": "Binding gutter margin in mm" },
                        "different_first_page": { "type": "boolean", "description": "Give the first page of the section its own header and footer" },
                        "page_num_start": { "type": "integer", "minimum": 0, "description": "Number of the section's first page" },
                        "clear_page_num_start": { "type": "boolean", "default": false, "description": "Continue numbering from previous section" },
                        "page_num_fmt": { "type": "string", "description": "decimal, lowerRoman, upperRoman, lowerLetter or upperLetter" },
                        "clear_page_num_fmt": { "type": "boolean", "default": false, "description": "Reset page number format to default" },
                        "strip_signatures": strip_signatures,
                        "force_unprotect": force_unprotect,
                        "output_path": output_path
                    }),decorations),
                    &["path"],
                ),
            ),
            McpToolDef::write(
                "docx_header_footer",
                "Set one header or footer of a section to text and / or page numbers, clear it, or make it inherit the section before, and save in place, or to output_path when given. Pass text / page_numbers, clear, inherit, or ordered edits using /hdr or /ftr paths",
                schema(
                    json!({
                        "path": path,
                        "section_index": { "type": "integer", "minimum": 0, "description": "0-based section (default: the last one)" },
                        "kind": { "type": "string", "enum": ["header", "footer"] },
                        "slot": { "type": "string", "enum": ["default", "first", "even"], "default": "default" },
                        "text": { "type": "string" },
                        "align": { "type": "string", "enum": ["left", "center", "right", "justify"] },
                        "page_numbers": { "type": "string", "enum": ["plain_center", "page_of_total"], "description": "A centred page number, or \"Page 1 of 2\"" },
                        "clear": { "type": "boolean", "default": false },
                        "inherit": { "type": "boolean", "default": false },
                        "strip_signatures": strip_signatures,
                        "force_unprotect": force_unprotect,
                        "output_path": output_path
                    }),
                    &["path", "kind"],
                ),
            ),
            McpToolDef::write(
                "docx_notes_edit",
                "Add a footnote or endnote referred to from a paragraph, edit text or apply ordered edits at /footnote or /endnote paths, or delete one with its reference, and save in place, or to output_path when given",
                schema(
                    json!({
                        "path": path,
                        "action": { "type": "string", "enum": ["add", "edit", "delete"] },
                        "kind": { "type": "string", "enum": ["footnote", "endnote"], "default": "footnote" },
                        "target": { "type": "string", "description": "add: paragraph the note is referred to from, e.g. \"/body/p[2]\"" },
                        "at_char": { "type": "integer", "minimum": 0, "description": "add: 0-based character the reference goes before (default: paragraph end)" },
                        "id": { "type": "integer", "description": "edit / delete: note id from docx_notes_list" },
                        "text": { "type": "string", "description": "add / edit: note text" },
                        "strip_signatures": strip_signatures,
                        "force_unprotect": force_unprotect,
                        "output_path": output_path
                    }),
                    &["path", "action"],
                ),
            ),
            McpToolDef::write(
                "docx_export_pdf",
                "Write the document as a searchable PDF to output_path, which must differ from path: its pages, headers, footers, tables, images, notes and links as printed. Returns the page count and bytes written. A digitally signed document exports too",
                schema(
                    json!({
                        "path": path,
                        "output_path": { "type": "string", "description": "Where to write the PDF" },
                        "markup": markup,
                        "pages": { "type": "string", "description": "1-based pages to export such as \"1,3-5\" (default: every page)" }
                    }),
                    &["path", "output_path"],
                ),
            ),
            McpToolDef::write(
                "docx_compare",
                "Save new_path to output_path with its differences from old_path as tracked changes by author. output_path must differ from both inputs. Changed tables are saved without tracked changes and listed in skipped_table_paths",
                schema(
                    json!({
                        "old_path": { "type": "string", "description": "Original document" },
                        "new_path": { "type": "string", "description": "Revised document" },
                        "output_path": { "type": "string", "description": "Where to save the redline document" },
                        "author": author,
                        "strip_signatures": strip_signatures,
                        "force_unprotect": force_unprotect
                    }),
                    &["old_path", "new_path", "output_path"],
                ),
            ),
            McpToolDef::write(
                "docx_revisions_review",
                "Accept or reject one tracked change by id (from docx_revisions_list), or all of them, and save in place, or to output_path when given. skipped_revisions counts tracked changes of a kind that was left as it is",
                schema(
                    json!({
                        "path": path,
                        "action": { "type": "string", "enum": ["accept", "reject", "accept_all", "reject_all"] },
                        "id": { "type": "string", "description": "Tracked change to accept or reject" },
                        "strip_signatures": strip_signatures,
                        "force_unprotect": force_unprotect,
                        "output_path": output_path
                    }),
                    &["path", "action"],
                ),
            ),
            McpToolDef::write(
                "docx_comments_edit",
                "Add a comment on a paragraph or character range, reply to a comment, resolve or reopen one, or delete it with its replies. Saves in place or to output_path",
                schema(
                    json!({
                        "path": path,
                        "action": { "type": "string", "enum": ["add", "reply", "edit", "resolve", "delete"] },
                        "target": { "type": "string", "description": "add: paragraph to comment on, e.g. \"/body/p[2]\"" },
                        "text": { "type": "string", "description": "add / reply: comment text" },
                        "start_char": { "type": "integer", "minimum": 0, "description": "add: 0-based character where the commented range starts (default: paragraph start)" },
                        "end_target": { "type": "string", "description": "add: paragraph where the commented range ends (default: target)" },
                        "end_char": { "type": "integer", "minimum": 0, "description": "add: character the commented range ends before (default: paragraph end)" },
                        "parent_id": { "type": "string", "description": "reply: comment to reply to" },
                        "id": { "type": "string", "description": "resolve / delete: comment to change" },
                        "resolved": { "type": "boolean", "default": true, "description": "resolve: false reopens the comment" },
                        "author": author,
                        "strip_signatures": strip_signatures,
                        "force_unprotect": force_unprotect,
                        "output_path": output_path
                    }),
                    &["path", "action"],
                ),
            ),
            McpToolDef::write(
                "docx_sanitize",
                "Save a copy to output_path, which must differ from path, without document properties, comments, hidden text and revision save ids and with every tracked change accepted. Returns what was removed. Fails without writing on a digitally signed document unless strip_signatures is true, on a protected one unless force_unprotect is true, and on a tracked change it cannot accept",
                schema(
                    json!({
                        "path": path,
                        "output_path": { "type": "string", "description": "Where to save the sanitized copy" },
                        "remove_properties": { "type": "boolean", "default": true, "description": "Core, extended and custom document properties" },
                        "remove_thumbnail": { "type": "boolean", "default": false },
                        "remove_rsids": { "type": "boolean", "default": true, "description": "Revision save ids" },
                        "remove_hidden_text": { "type": "boolean", "default": true },
                        "remove_web_hidden": { "type": "boolean", "default": false, "description": "Web-hidden text is printed, so removing it changes the printed document" },
                        "remove_comments": { "type": "boolean", "default": true },
                        "accept_revisions": { "type": "boolean", "default": true },
                        "force_unprotect": { "type": "boolean", "default": false, "description": "Sanitize a protected document anyway and remove its protection from the copy" },
                        "strip_signatures": strip_signatures,
                        "remove_custom_xml": { "type": "boolean", "default": false, "description": "Custom XML data parts; content controls bound to them keep their text" },
                        "remove_printer_settings": { "type": "boolean", "default": false },
                        "remove_glossary": { "type": "boolean", "default": false, "description": "The glossary document: building blocks and AutoText" },
                        "remove_active_x": { "type": "boolean", "default": false, "description": "ActiveX controls" },
                        "remove_attached_template": { "type": "boolean", "default": false, "description": "The link to the attached template" },
                        "remove_embedded_properties": { "type": "boolean", "default": false, "description": "Document properties inside embedded Office files" },
                        "clear_property_field_caches": { "type": "boolean", "default": false, "description": "Empty the shown results of fields such as AUTHOR, TITLE and DOCPROPERTY" }
                    }),
                    &["path", "output_path"],
                ),
            ),
            McpToolDef::write(
                "docx_import_md",
                "Create a document at output_path from Markdown (CommonMark with GFM tables, footnotes, strikethrough and task lists, $math$, ^superscript^ and ~subscript~), given as the file markdown_path or as the text markdown: exactly one of the two. With markdown_path, PNG, JPEG, GIF, BMP and WebP images at relative paths inside its folder are embedded; other images stay links. Replaces a file that is already there",
                schema(
                    json!({
                        "output_path": { "type": "string", "description": "Where to create the .docx" },
                        "markdown_path": { "type": "string", "description": "UTF-8 Markdown file to read" },
                        "markdown": { "type": "string", "description": "Markdown text" }
                    }),
                    &["output_path"],
                ),
            ),
            McpToolDef::write(
                "docx_export_md_file",
                "Write the body as clean Markdown to disk at output_path, which must differ from path. \
                 Returns the output path and byte count. Use docx_export_md for inline text.",
                schema(
                    json!({
                        "path": path,
                        "output_path": { "type": "string", "description": "Where to write the Markdown" },
                        "revisions": revisions
                    }),
                    &["path", "output_path"],
                ),
            ),
            McpToolDef::write(
                "docx_export_rtf_file",
                "Write the document as RTF to disk at output_path, which must differ from path. \
                 Returns the output path and byte count. Use docx_export_rtf for inline text.",
                schema(
                    json!({
                        "path": path,
                        "output_path": { "type": "string", "description": "Where to write the RTF" }
                    }),
                    &["path", "output_path"],
                ),
            ),
            McpToolDef::write(
                "docx_merge",
                "Mail merge: write one document per record into out_dir (created when missing), replacing {{key}} placeholders and MERGEFIELD results in the body, tables, headers and footers. Records come from data_path (CSV with a header row, or a .json array of objects) or from records: exactly one of the two. Files are named 0001.docx, 0002.docx, ... or after name_field, made safe as a file name. pdf also writes each merged document as a PDF of the same name beside it; pdf_only writes the PDFs alone. Writes nothing when any record cannot be merged; when a PDF cannot be written the batch stops at that record and the files of the records before it stay",
                schema(
                    json!({
                        "path": { "type": "string", "description": "Template document (.docx or .docm)" },
                        "data_path": { "type": "string", "description": "CSV or .json file of records" },
                        "records": {
                            "type": "array",
                            "items": { "type": "object", "additionalProperties": { "type": ["string", "number", "boolean", "null"] } },
                            "description": "Records given inline, e.g. [{\"name\": \"Kim\"}]"
                        },
                        "out_dir": { "type": "string", "description": "Directory the merged documents go to" },
                        "name_field": { "type": "string", "description": "Column whose value names each document" },
                        "eval_date_utc": { "type": "string", "description": "Timestamp every DATE field is set to, e.g. 2026-01-31T09:00:00Z" },
                        "strict_missing": { "type": "boolean", "default": true, "description": "Refuse the batch when a record lacks a value the template asks for; false leaves that field empty" },
                        "pdf": { "type": "boolean", "default": false, "description": "Also write each merged document as a PDF beside it" },
                        "pdf_only": { "type": "boolean", "default": false, "description": "Write only the PDFs, without the merged documents" },
                        "markup": { "type": "string", "enum": ["none", "simple", "all", "original"], "description": "Only with pdf or pdf_only: tracked changes in the PDFs, none (when absent) as if every change was accepted, simple with a bar beside each changed paragraph, all with insertions and deletions marked, original with pre-edit text" },
                        "force_unprotect": force_unprotect,
                        "strip_signatures": strip_signatures
                    }),
                    &["path", "out_dir"],
                ),
            ),
            McpToolDef::write(
                "docx_toc_update",
                "Rebuild the existing table of contents from the headings its switches list, with the page number each heading is on once the new entries are in place, and save in place, or to output_path when given. Keeps the field's switches and a content control around it. Fails without writing on a document with no table of contents",
                schema(
                    json!({
                        "path": path,
                        "output_path": output_path,
                        "force_unprotect": force_unprotect,
                        "strip_signatures": strip_signatures
                    }),
                    &["path"],
                ),
            ),
            McpToolDef::write(
                "docx_sdt_set",
                "Set the value of one content control, or delete it with action delete, and save in place, or to output_path when given. set takes exactly one of checked (checkbox), dropdown (list item), date (date picker) and text (plain or rich text), by the kind of the control; a control bound to custom XML has its store updated too. Allowed on a document protected for forms. Fails without writing on a control locked against the change",
                schema(
                    json!({
                        "path": path,
                        "selector": { "type": "string", "description": "target from docx_sdt_list such as \"/body/sdt[1]\", \"id:<w:id>\" or \"tag:<w:tag>\"" },
                        "action": { "type": "string", "enum": ["set", "delete"], "default": "set" },
                        "keep_content": { "type": "boolean", "default": true, "description": "delete: keep what the control holds in its place" },
                        "checked": { "type": "boolean", "description": "Check or uncheck a checkbox" },
                        "dropdown": { "type": "string", "description": "Value or display text of a list item; a combo box also takes other text" },
                        "date": { "type": "string", "description": "YYYY-MM-DD or YYYY-MM-DDTHH:MM:SSZ" },
                        "display_text": { "type": "string", "description": "With date: text shown instead of the date in the control's own format" },
                        "text": { "type": "string", "description": "Text of a plain or rich text control" },
                        "output_path": output_path,
                        "force_unprotect": force_unprotect,
                        "strip_signatures": strip_signatures
                    }),
                    &["path", "selector"],
                ),
            ),
            McpToolDef::write(
                "docx_watermark_set",
                "Put a text watermark behind the pages (text), replacing the one there, or remove it (clear: true), and save in place, or to output_path when given. Exactly one of text and clear. Other content of the headers is kept as it is",
                schema(
                    json!({
                        "path": path,
                        "text": { "type": "string", "description": "Watermark text, e.g. CONFIDENTIAL" },
                        "clear": { "type": "boolean", "default": false, "description": "Remove the watermark" },
                        "font": { "type": "string", "description": "Default: Malgun Gothic for Korean text, Calibri otherwise" },
                        "color": { "type": "string", "description": "RRGGBB (default C0C0C0)" },
                        "diagonal": { "type": "boolean", "default": true, "description": "false lays the text level" },
                        "semitransparent": { "type": "boolean", "default": true },
                        "section_index": { "type": "integer", "minimum": 0, "description": "0-based section; every section when absent" },
                        "output_path": output_path,
                        "force_unprotect": force_unprotect,
                        "strip_signatures": strip_signatures
                    }),
                    &["path"],
                ),
            ),
            McpToolDef::write(
                "docx_columns_set",
                "Set the text columns of a section and save in place, or to output_path when given: num columns of equal width space_twips apart, or of the widths in widths_twips. num: 1 goes back to a single column",
                schema(
                    json!({
                        "path": path,
                        "num": { "type": "integer", "minimum": 1, "maximum": 12 },
                        "section_index": { "type": "integer", "minimum": 0, "description": "0-based section; the final one when absent" },
                        "space_twips": { "type": "integer", "minimum": 0, "default": 720, "description": "Gap between the columns in twentieths of a point" },
                        "sep": { "type": "boolean", "default": false, "description": "Draw a line between the columns" },
                        "widths_twips": { "type": "array", "items": { "type": "integer", "minimum": 1 }, "description": "Width of each of the num columns, for columns of unequal width" },
                        "output_path": output_path,
                        "force_unprotect": force_unprotect,
                        "strip_signatures": strip_signatures
                    }),
                    &["path", "num"],
                ),
            ),
            McpToolDef::write(
                "docx_textbox_set",
                "Insert, replace text in, or delete a floating text box in a .docx/.docm document and save in place or to output_path. \
                 action \"set\" (default) replaces text in both DrawingML and VML using a target from docx_textboxes_list, keeping the shape and first-paragraph formatting. \
                 action \"insert\" anchors a new box at the paragraph in target (requires width_mm, height_mm, paragraphs; optional x_mm, y_mm, wrap, wrap_side, fill_color, border_color). \
                 action \"delete\" removes the box at target. Returns {output, ...}. \
                 Fails on protected or signed documents unless force_unprotect or strip_signatures is true. \
                 Use docx_textboxes_list first to find existing text box targets.",
                schema(
                    json!({
                        "path": path,
                        "target": { "type": "string", "description": "set/delete: box path from docx_textboxes_list (e.g. /body/p[2]/txbx[1]); insert: anchor paragraph path (e.g. /body/p[2])" },
                        "action":{"type":"string","enum":["insert","set","delete"],"description":"Operation: insert, set (default), or delete"},
                        "width_mm":{"type":"number","description":"insert: box width in mm (required for insert)"},
                        "height_mm":{"type":"number","description":"insert: box height in mm (required for insert)"},
                        "x_mm":{"type":"number","description":"insert: horizontal offset in mm (default: 0)"},
                        "y_mm":{"type":"number","description":"insert: vertical offset in mm (default: 0)"},
                        "wrap":{"type":"string","enum":["none","top_and_bottom","square","tight","through","behind_text"],"description":"insert: text wrap mode (default: square)"},
                        "wrap_side":{"type":"string","description":"insert: wrap side for square/tight/through (default: both_sides)"},
                        "fill_color":{"type":"string","description":"insert: fill color as RRGGBB"},
                        "border_color":{"type":"string","description":"insert: border color as RRGGBB"},
                        "paragraphs": { "type": "array", "items": { "type": "string" }, "description": "insert/set: text of each paragraph in the box" },
                        "output_path": output_path,
                        "force_unprotect": force_unprotect,
                        "strip_signatures": strip_signatures
                    }),
                    &["path", "target"],
                ),
            ),
            McpToolDef::write(
                "docx_equation_edit",
                "Delete an equation (action: delete, target only). Add an equation at the end of a paragraph (action: insert, target: the paragraph path) or replace one (action: set, target: the equation's target from docx_equations_list), and save in place, or to output_path when given. latex takes letters, digits, operators, Greek letters and common symbols, \\frac, ^, _, \\sqrt, \\sum, \\int and \\prod with limits, \\left ... \\right and the matrix, pmatrix and bmatrix environments",
                schema(
                    json!({
                        "path": path,
                        "action": { "type": "string", "enum": ["insert", "set","delete"] },
                        "target": { "type": "string", "description": "insert: paragraph path such as \"/body/p[2]\"; set: equation target such as \"/body/p[2]/math[1]\"" },
                        "latex": { "type": "string", "description": "The equation, e.g. \"x = \\\\frac{a + b}{c}\"" },
                        "display": { "type": "boolean", "default": false, "description": "insert only: set the equation on a line of its own" },
                        "output_path": output_path,
                        "force_unprotect": force_unprotect,
                        "strip_signatures": strip_signatures
                    }),
                    &["path", "action", "target"],
                ),
            ),
            McpToolDef::write(
                "docx_render_pages",
                "Write pages of the document as PNG images at 96 dpi into out_dir (created when missing), named page-001.png, page-002.png, ... by page number: each page as it prints, with its watermark, header, footer, tables, images, equations and notes. Returns total_pages and, for each page written, its path, pixel size and bytes",
                schema(
                    json!({
                        "path": path,
                        "out_dir": { "type": "string", "description": "Directory the PNGs go to" },
                        "pages": { "type": "string", "description": "Pages to render, 1-based, such as \"1,3-5\" (default: every page)" },
                        "markup": markup
                    }),
                    &["path", "out_dir"],
                ),
            ),
            McpToolDef::write(
                "docx_insert_paragraph",
                "Insert one paragraph after the block at after (default: at the start of the body) and save in place, or to output_path when given. Its text is text as one run with the single-run properties, or runs; without both the paragraph is empty. Returns the new paragraph's path in created_paths; spacing, indent, fill, borders and tab stops go on with docx_set_paragraph on that path. With track_changes the insertion is recorded as a tracked change by author",
                schema(
                    json!({
                        "path": path,
                        "after": { "type": "string", "description": "Block to insert after, e.g. \"/body/p[2]\", \"/body/tbl[1]\" or \"/body/tbl[1]/tr[1]/tc[2]/p[1]\"" },
                        "text": { "type": "string" },
                        "runs": runs,
                        "font": { "type": "string", "description": "Font family name" },
                        "size_pt": { "type": "number", "description": "Font size in points" },
                        "color": { "type": "string", "description": "Text color as RRGGBB" },
                        "bold": { "type": "boolean", "default": false },
                        "italic": { "type": "boolean", "default": false },
                        "underline": { "type": "boolean", "default": false },
                        "strike": { "type": "boolean", "default": false },
                        "double_strike":{"type":"boolean"},"underline_style":{"type":"string"},"letter_spacing_twips":{"type":"integer"},"east_asia_font":{"type":"string"},"char_style":{"type":"string"},
                        "hyperlink": { "type": "string", "description": "Make the text a link to this URL or #bookmark" },
                        "highlight": { "type": "string", "description": "Highlight color name, e.g. yellow" },
                        "vert_align": { "type": "string", "enum": ["baseline", "superscript", "subscript"] },
                        "run_shading": { "type": "string", "description": "Background fill of the text as RRGGBB" },
                        "caps": { "type": "boolean", "default": false },
                        "small_caps": { "type": "boolean", "default": false },
                        "heading_level": { "type": "integer", "minimum": 1, "maximum": 9, "description": "Make it a heading of this level" },
                        "align": { "type": "string", "enum": ["left", "center", "right", "justify"] },
                        "style": { "type": "string", "description": "Paragraph style: an id or name from docx_styles_list, or a built-in such as Quote" },
                        "list": { "type": "string", "enum": ["bullet", "decimal", "ganada", "lower_letter","upper_letter","lower_roman","upper_roman","chosung","korean_counting","decimal_enclosed_circle"], "description": "Make the paragraph a list item" },
                        "list_start":{"type":"integer","minimum":0},
                        "list_level": { "type": "integer", "minimum": 0, "maximum": 8, "description": "0-based nesting level inside list" },
                        "list_num_id": { "type": "integer", "description": "Continue the list with this num_id instead of starting a new one" },
                        "track_changes": { "type": "boolean", "default": false },
                        "author": author,
                        "strip_signatures": strip_signatures,
                        "force_unprotect": force_unprotect,
                        "output_path": output_path
                    }),
                    &["path"],
                ),
            ),
            McpToolDef::write(
                "docx_delete_block",
                "Remove one paragraph or one whole table and save in place, or to output_path when given. With track_changes the removal is recorded as a tracked change by author: a paragraph's text is marked deleted, and every row of a table is marked deleted (trPr/del) until the change is accepted. Rows and columns go with docx_table_edit",
                schema(
                    json!({
                        "path": path,
                        "target": { "type": "string", "description": "\"/body/p[2]\", \"/body/tbl[1]/tr[1]/tc[2]/p[1]\" or \"/body/tbl[1]\"" },
                        "track_changes": { "type": "boolean", "default": false },
                        "author": author,
                        "strip_signatures": strip_signatures,
                        "force_unprotect": force_unprotect,
                        "output_path": output_path
                    }),
                    &["path", "target"],
                ),
            ),
            McpToolDef::write(
                "docx_batch",
                "Apply several edits in order and save once, in place or to output_path. If one fails, the error identifies \
                 ops[i] and nothing is saved. For a single edit, use the corresponding tool directly. Each item in ops \
                 takes an op name and that edit's arguments. For example, set_paragraph takes docx_set_paragraph arguments, \
                 insert_paragraph takes docx_insert_paragraph arguments, delete_block takes target and table takes \
                 docx_table_edit arguments. Use insert_inline_image or replace_image with image_path and target, or \
                 update_chart with optional xlsx_path. Set path, output_path, track_changes, author, strip_signatures \
                 and force_unprotect once at the top level. Each op uses paths as they exist after earlier edits. \
                 created_paths lists new blocks in order. With track_changes, deleted paragraphs, rows and tables keep \
                 their paths until accepted, so two delete_row ops with at set to 2 mark row 2 once.",
                schema(
                    json!({
                        "path": path,
                        "ops": {"type":"array"},
                        "track_changes": { "type": "boolean", "default": false, "description": "Track paragraph text and formatting (pPrChange / rPrChange), paragraph insertions and deletions, table add_row (w:ins), delete_row and whole-table deletion (trPr/del) by author. Other table actions (delete_col, merge, style_cell, ...) apply directly" },
                        "author": author,
                        "strip_signatures": strip_signatures,
                        "force_unprotect": force_unprotect,
                        "output_path": output_path
                    }),
                    &["path", "ops"],
                ),
            ),
            McpToolDef::write(
                "docx_toc_insert",
                "Add a table of contents after the block at after (default: at the start of the body) and save in place, or to output_path when given. It lists the headings of min_level to max_level with the page number each one is on once the table itself is in place; created_path is its paragraph. Fails without writing on a document that already has one: docx_toc_update rebuilds that",
                schema(
                    json!({
                        "path": path,
                        "after": { "type": "string", "description": "Block the table of contents goes after, e.g. \"/body/p[1]\"" },
                        "min_level": { "type": "integer", "minimum": 1, "maximum": 9, "default": 1 },
                        "max_level": { "type": "integer", "minimum": 1, "maximum": 9, "default": 3 },
                        "use_hyperlinks": { "type": "boolean", "default": true, "description": "Each entry links to its heading" },
                        "output_path": output_path,
                        "force_unprotect": force_unprotect,
                        "strip_signatures": strip_signatures
                    }),
                    &["path"],
                ),
            ),
            McpToolDef::write(
                "docx_sdt_insert",
                "Add one content control and save in place, or to output_path when given: in a new paragraph after the block at after (default: at the start of the body), or among the text of the paragraph in_paragraph, before character at_char (default: at its end). Returns the control's path in created_paths, the selector docx_sdt_set takes. At most one of checked, dropdown, date and text gives its first value, as in docx_sdt_set; without one it shows placeholder",
                schema(
                    json!({
                        "path": path,
                        "kind": { "type": "string", "enum": ["checkbox", "dropdown", "combobox", "date", "plain_text", "rich_text"] },
                        "after": { "type": "string", "description": "Block the control's new paragraph goes after, e.g. \"/body/p[1]\"; not with in_paragraph" },
                        "in_paragraph": { "type": "string", "description": "Paragraph the control goes in, e.g. \"/body/p[2]\"" },
                        "at_char": { "type": "integer", "minimum": 0, "description": "With in_paragraph: the character the control goes before" },
                        "alias": { "type": "string", "description": "Title of the control" },
                        "tag": { "type": "string", "description": "Tag to select the control by: \"tag:<w:tag>\"" },
                        "placeholder": { "type": "string", "description": "Text shown while the control has no value" },
                        "options": {
                            "type": "array",
                            "description": "Items of a dropdown or combobox",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "display_text": { "type": "string" },
                                    "value": { "type": "string" }
                                },
                                "required": ["display_text", "value"],
                                "additionalProperties": false
                            }
                        },
                        "date_format": { "type": "string", "description": "How a date control shows its date (default yyyy-MM-dd)" },
                        "lock": { "type": "string", "enum": ["unlocked", "content", "sdt", "both"], "default": "unlocked", "description": "What stays fixed: the content, the control itself (sdt) or both" },
                        "checked": { "type": "boolean", "description": "First value of a checkbox" },
                        "dropdown": { "type": "string", "description": "First value of a dropdown or combobox: an item's value or display text" },
                        "date": { "type": "string", "description": "First value of a date control: YYYY-MM-DD or YYYY-MM-DDTHH:MM:SSZ" },
                        "display_text": { "type": "string", "description": "With date: text shown instead of the date in the control's own format" },
                        "text": { "type": "string", "description": "First value of a plain or rich text control" },
                        "output_path": output_path,
                        "force_unprotect": force_unprotect,
                        "strip_signatures": strip_signatures
                    }),
                    &["path", "kind"],
                ),
            ),
        ];
        tools.extend(authoring_tools(json!({"path":path,"output_path":output_path,"force_unprotect":force_unprotect,"strip_signatures":strip_signatures}),&runs));
        let (body, story) = (ordered_steps(&tools, false), ordered_steps(&tools, true));
        for tool in &mut tools {
            let (key, steps) = match tool.name.as_str() {
                "docx_batch" => ("ops", &body),
                "docx_header_footer" | "docx_notes_edit" => ("edits", &story),
                _ => continue,
            };
            tool.input_schema["properties"][key] = steps.clone();
        }
        let tools = tools.into_iter().map(|tool| {
            if !DESTRUCTIVE.contains(&tool.name.as_str()) {
                return tool;
            }
            McpToolDef::destructive(tool.name, tool.description, tool.input_schema)
                .with_requires_confirm(false)
        });
        Self {
            scope,
            tools: tools.collect(),
        }
    }

    fn path(&self, raw: &str) -> Result<PathBuf, McpError> {
        self.scope.resolve(raw).map_err(refused)
    }

    fn write_path(&self, raw: &str) -> Result<PathBuf, McpError> {
        self.scope.resolve_write(raw).map_err(refused)
    }

    fn output(&self, args: &Args) -> Result<Option<PathBuf>, McpError> {
        match args.optional_str("output_path")? {
            Some(raw) => Ok(Some(self.write_path(&raw)?)),
            None => {
                self.write_path(&args.required_str("path")?)?;
                Ok(None)
            }
        }
    }
}

fn refused(err: ops::ResolveError) -> McpError {
    McpError::invalid_params(err.to_string())
}

fn op_error(err: anyhow::Error) -> McpError {
    McpError::invalid_params(ops::client_message(&err))
}

fn params<T: DeserializeOwned>(raw: &Value) -> Result<T, McpError> {
    serde_json::from_value(raw.clone()).map_err(|e| McpError::invalid_params(e.to_string()))
}

fn edit_params<T: DeserializeOwned>(raw: &Value) -> Result<T, McpError> {
    let mut fields = raw.clone();
    if let Some(object) = fields.as_object_mut() {
        object.remove("path");
        object.remove("output_path");
    }
    serde_json::from_value(fields).map_err(|e| McpError::invalid_params(e.to_string()))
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
    fn call(&self, name: &str, raw: Value) -> Result<ToolCallOutput, McpError> {
        let args = Args::new(&raw)?;
        // Use the same keys for discovery and execution on both transports.
        let tool = self
            .tools
            .iter()
            .find(|t| t.name == name)
            .ok_or_else(|| McpError::unknown_tool(name))?;
        let properties = tool.input_schema["properties"]
            .as_object()
            .expect("tool properties");
        args.reject_unknown(&properties.keys().map(String::as_str).collect::<Vec<_>>())?;
        match name {
            "docx_search" => {
                let query = raw["query"]
                    .as_str()
                    .ok_or_else(|| McpError::invalid_params("query must be a string"))?;
                let hits = crate::index::search_default(
                    query,
                    &self.scope,
                    args.optional_str("dir")?.as_deref(),
                    args.optional_usize("limit")?.unwrap_or(20),
                )
                .map_err(op_error)?;
                ToolCallOutput::json_structured(&json!({"hits":hits}))
            }
            "docx_bookmarks_list" | "docx_page_setup_get" => {
                let path = self.path(&args.required_str("path")?)?;
                if name == "docx_bookmarks_list" {
                    let bookmarks = ops::bookmarks(&path).map_err(op_error)?;
                    ToolCallOutput::json_structured(&json!({"bookmarks":bookmarks}))
                } else {
                    ToolCallOutput::json_structured(&ops::page_setup_get(&path).map_err(op_error)?)
                }
            }
            "docx_style_upsert"
            | "docx_doc_defaults"
            | "docx_properties_set"
            | "docx_track_revisions_set"
            | "docx_protection_set"
            | "docx_bookmark_edit"
            | "docx_field_insert"
            | "docx_fields_update"
            | "docx_chart_update"
            | "docx_chart_delete" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.output(&args)?;
                let out = output.as_deref();
                match name {
                    "docx_style_upsert" => ToolCallOutput::json_structured(
                        &ops::style_upsert(&path, out, edit_params(&raw)?).map_err(op_error)?,
                    ),
                    "docx_doc_defaults" => ToolCallOutput::json_structured(
                        &ops::doc_defaults(&path, out, edit_params(&raw)?).map_err(op_error)?,
                    ),
                    "docx_properties_set" => ToolCallOutput::json_structured(
                        &ops::properties_set(&path, out, edit_params(&raw)?).map_err(op_error)?,
                    ),
                    "docx_track_revisions_set" => ToolCallOutput::json_structured(
                        &ops::track_revisions_set(&path, out, edit_params(&raw)?)
                            .map_err(op_error)?,
                    ),
                    "docx_protection_set" => ToolCallOutput::json_structured(
                        &ops::protection_set(&path, out, edit_params(&raw)?).map_err(op_error)?,
                    ),
                    "docx_bookmark_edit" => ToolCallOutput::json_structured(
                        &ops::bookmark_edit(&path, out, edit_params(&raw)?).map_err(op_error)?,
                    ),
                    "docx_field_insert" => ToolCallOutput::json_structured(
                        &ops::field_insert(&path, out, edit_params(&raw)?).map_err(op_error)?,
                    ),
                    "docx_fields_update" => ToolCallOutput::json_structured(
                        &ops::fields_update(&path, out, edit_params(&raw)?).map_err(op_error)?,
                    ),
                    "docx_chart_update" => ToolCallOutput::json_structured(
                        &ops::chart_update(&path, out, edit_params(&raw)?, &self.scope)
                            .map_err(op_error)?,
                    ),
                    "docx_chart_delete" => ToolCallOutput::json_structured(
                        &ops::chart_delete(&path, out, edit_params(&raw)?).map_err(op_error)?,
                    ),
                    _ => unreachable!(),
                }
            }
            "docx_outline"
            | "docx_stats"
            | "docx_revisions_list"
            | "docx_comments_list"
            | "docx_notes_list"
            | "docx_styles_list" => {
                let path = self.path(&args.required_str("path")?)?;
                match name {
                    "docx_outline"
                        if args.optional_bool("include_properties")?.unwrap_or(false) =>
                    {
                        let outline = ops::outline(&path).map_err(op_error)?;
                        let props = ops::properties(&path).map_err(op_error)?;
                        ToolCallOutput::json_structured(&merged(json!(outline), props))
                    }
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
                    "docx_notes_list" => {
                        let notes = ops::notes_list(&path).map_err(op_error)?;
                        ToolCallOutput::json_structured(&json!({ "notes": notes }))
                    }
                    "docx_styles_list" if args.optional_bool("detail")?.unwrap_or(false) => {
                        ToolCallOutput::json_structured(
                            &ops::styles_detail(&path).map_err(op_error)?,
                        )
                    }
                    "docx_styles_list" => {
                        let styles = ops::styles_list(&path).map_err(op_error)?;
                        ToolCallOutput::json_structured(&json!({ "styles": styles }))
                    }
                    _ => {
                        let comments = ops::comments(&path).map_err(op_error)?;
                        ToolCallOutput::json_structured(&json!({ "comments": comments }))
                    }
                }
            }
            "docx_get" => {
                let path = self.path(&args.required_str("path")?)?;
                let target = args.optional_str("target")?;
                let target = target.as_deref();
                match args.optional_str("format")?.as_deref() {
                    None | Some("json")
                        if args.optional_bool("include_table_format")?.unwrap_or(false) =>
                    {
                        ToolCallOutput::json_structured(
                            &ops::get_with_table_format(&path, target).map_err(op_error)?,
                        )
                    }
                    None | Some("json") => {
                        ToolCallOutput::json_structured(&ops::get(&path, target).map_err(op_error)?)
                    }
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
            "docx_diff" => {
                let old = self.path(&args.required_str("old_path")?)?;
                let new = self.path(&args.required_str("new_path")?)?;
                ToolCallOutput::json_structured(&ops::diff(&old, &new).map_err(op_error)?)
            }
            "docx_compare" => {
                let old = self.path(&args.required_str("old_path")?)?;
                let new = self.path(&args.required_str("new_path")?)?;
                let output = self.write_path(&args.required_str("output_path")?)?;
                let author = args.optional_str("author")?;
                let strip = args.optional_bool("strip_signatures")?.unwrap_or(false);
                let force = args.optional_bool("force_unprotect")?.unwrap_or(false);
                ToolCallOutput::json_structured(
                    &ops::compare(&old, &new, &output, author, strip, force).map_err(op_error)?,
                )
            }
            "docx_revisions_review" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.output(&args)?;
                let params: ReviewRevisionsParams = serde_json::from_value(raw.clone())
                    .map_err(|e| McpError::invalid_params(e.to_string()))?;
                ToolCallOutput::json_structured(
                    &ops::review_revisions(&path, output.as_deref(), params).map_err(op_error)?,
                )
            }
            "docx_comments_edit" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.output(&args)?;
                let params: CommentEditParams = serde_json::from_value(raw.clone())
                    .map_err(|e| McpError::invalid_params(e.to_string()))?;
                ToolCallOutput::json_structured(
                    &ops::edit_comments(&path, output.as_deref(), params).map_err(op_error)?,
                )
            }
            "docx_fill" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.write_path(&args.required_str("output_path")?)?;
                let vars = args
                    .get("vars")
                    .ok_or_else(|| McpError::invalid_params("missing required argument: 'vars'"))?;
                let vars = ops::vars_from_json(vars).map_err(op_error)?;
                let force = args.optional_bool("force_unprotect")?.unwrap_or(false);
                let strip = args.optional_bool("strip_signatures")?.unwrap_or(false);
                ToolCallOutput::json_structured(
                    &ops::fill_with_options(&path, &output, &vars, force, strip)
                        .map_err(op_error)?,
                )
            }
            "docx_new" => {
                let output = self.write_path(&args.required_str("output_path")?)?;
                let result = match args.optional_str("from_template")? {
                    Some(template) => ops::create_from_template(
                        &self.path(&template)?,
                        &output,
                        args.optional_bool("strip_signatures")?.unwrap_or(false),
                        args.optional_bool("force_unprotect")?.unwrap_or(false),
                    ),
                    None => ops::create_new(&output),
                };
                ToolCallOutput::json_structured(&result.map_err(op_error)?)
            }
            "docx_set_paragraph" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.output(&args)?;
                let params: SetParagraphParams = edit_params(&raw)?;
                ToolCallOutput::json_structured(
                    &ops::set_paragraph(&path, output.as_deref(), params).map_err(op_error)?,
                )
            }
            "docx_insert_paragraph" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.output(&args)?;
                let params: InsertParagraphParams = edit_params(&raw)?;
                ToolCallOutput::json_structured(
                    &ops::insert_paragraph(&path, output.as_deref(), params).map_err(op_error)?,
                )
            }
            "docx_delete_block" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.output(&args)?;
                let params: DeleteBlockParams = params(&raw)?;
                ToolCallOutput::json_structured(
                    &ops::delete_block(&path, output.as_deref(), params).map_err(op_error)?,
                )
            }
            "docx_batch" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.output(&args)?;
                let params: BatchParams = params(&raw)?;
                ToolCallOutput::json_structured(
                    &ops::batch_scoped(&path, output.as_deref(), params, &self.scope)
                        .map_err(op_error)?,
                )
            }
            "docx_toc_insert" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.output(&args)?;
                let params: TocInsertParams = params(&raw)?;
                ToolCallOutput::json_structured(
                    &ops::toc_insert(&path, output.as_deref(), params).map_err(op_error)?,
                )
            }
            "docx_sdt_insert" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.output(&args)?;
                let params: SdtInsertParams = params(&raw)?;
                ToolCallOutput::json_structured(
                    &ops::sdt_insert(&path, output.as_deref(), params).map_err(op_error)?,
                )
            }
            "docx_table_edit" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.output(&args)?;
                let params: TableEditParams = edit_params(&raw)?;
                ToolCallOutput::json_structured(
                    &ops::table_edit(&path, output.as_deref(), params).map_err(op_error)?,
                )
            }
            "docx_image_insert" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.output(&args)?;
                let output = output.as_deref();
                let result = match args.optional_str("action")?.as_deref() {
                    Some("resize") => {
                        ops::resize_image(&path, output, params::<ResizeImageParams>(&raw)?)
                    }
                    Some("delete") => {
                        ops::delete_image(&path, output, params::<DeleteImageParams>(&raw)?)
                    }
                    None | Some("insert" | "inline" | "replace") => {
                        let image = self
                            .scope
                            .resolve_embed(&args.required_str("image_path")?)
                            .map_err(refused)?;
                        let params = params::<InsertImageParams>(&raw)?;
                        ops::insert_image(&path, &image, output, params)
                    }
                    Some(other) => Err(anyhow::anyhow!(
                        "action {other:?} is not insert, inline, replace, resize or delete"
                    )),
                };
                ToolCallOutput::json_structured(&result.map_err(op_error)?)
            }
            "docx_page_setup" | "docx_header_footer" | "docx_notes_edit" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.output(&args)?;
                let output = output.as_deref();
                let result = match name {
                    "docx_page_setup" => {
                        ops::page_setup(&path, output, params::<PageSetupParams>(&raw)?)
                    }
                    "docx_header_footer" => {
                        ops::header_footer_scoped(&path, output, params(&raw)?, &self.scope)
                    }
                    _ => ops::notes_edit_scoped(&path, output, params(&raw)?, &self.scope),
                };
                ToolCallOutput::json_structured(&result.map_err(op_error)?)
            }
            "docx_export_pdf" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.write_path(&args.required_str("output_path")?)?;
                let markup = args.optional_str("markup")?;
                let markup = ops::markup_view(markup.as_deref()).map_err(op_error)?;
                let pages = args.optional_str("pages")?;
                ToolCallOutput::json_structured(
                    &ops::export_pdf_as(&path, &output, markup, pages.as_deref())
                        .map_err(op_error)?,
                )
            }
            "docx_render_pages" => {
                let path = self.path(&args.required_str("path")?)?;
                let out_dir = self
                    .scope
                    .resolve_write_dir(&args.required_str("out_dir")?)
                    .map_err(refused)?;
                let pages = args.optional_str("pages")?;
                let markup = args.optional_str("markup")?;
                let markup = ops::markup_view(markup.as_deref()).map_err(op_error)?;
                ToolCallOutput::json_structured(
                    &ops::render_pages(&path, &out_dir, pages.as_deref(), markup)
                        .map_err(op_error)?,
                )
            }
            "docx_sanitize" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.write_path(&args.required_str("output_path")?)?;
                let params = params::<SanitizeParams>(&raw)?;
                ToolCallOutput::json_structured(
                    &ops::sanitize(&path, &output, params).map_err(op_error)?,
                )
            }
            "docx_export_md"
            | "docx_export_md_file"
            | "docx_export_rtf"
            | "docx_export_rtf_file" => {
                let (md, to_file) = (name.contains("_md"), name.ends_with("_file"));

                let path = self.path(&args.required_str("path")?)?;
                let output = match to_file {
                    true => Some(self.write_path(&args.required_str("output_path")?)?),
                    false => None,
                };
                let output = output.as_deref();
                let result = match args.get("revisions") {
                    _ if !md => ops::export_rtf(&path, output),
                    Some(view) => ops::export_md(&path, params(view)?, output),
                    None => ops::export_md(&path, MarkdownRevisionView::default(), output),
                }
                .map_err(op_error)?;
                match (to_file, md) {
                    (true, _) => ToolCallOutput::json_structured(&result),
                    (false, true) => ToolCallOutput::json_structured(&result.keyed("markdown")),
                    (false, false) => ToolCallOutput::json_structured(&result.keyed("rtf")),
                }
            }
            "docx_fields_list" => {
                let path = self.path(&args.required_str("path")?)?;
                ToolCallOutput::json_structured(&ops::fields(&path).map_err(op_error)?)
            }
            "docx_sdt_list"
            | "docx_watermark_get"
            | "docx_textboxes_list"
            | "docx_equations_list"
            | "docx_charts_list" => {
                let path = self.path(&args.required_str("path")?)?;
                match name {
                    "docx_textboxes_list" => {
                        ToolCallOutput::json_structured(&ops::textboxes(&path).map_err(op_error)?)
                    }
                    "docx_equations_list" => {
                        ToolCallOutput::json_structured(&ops::equations(&path).map_err(op_error)?)
                    }
                    "docx_charts_list" => {
                        ToolCallOutput::json_structured(&ops::charts(&path).map_err(op_error)?)
                    }
                    "docx_sdt_list" => {
                        ToolCallOutput::json_structured(&ops::sdts(&path).map_err(op_error)?)
                    }
                    _ => ToolCallOutput::json_structured(&ops::watermark(&path).map_err(op_error)?),
                }
            }
            "docx_sdt_set" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.output(&args)?;
                let set = params::<SdtSetParams>(&raw)?;
                ToolCallOutput::json_structured(
                    &ops::set_sdt(&path, output.as_deref(), set).map_err(op_error)?,
                )
            }
            "docx_columns_set" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.output(&args)?;
                let set = params::<ColumnsParams>(&raw)?;
                ToolCallOutput::json_structured(
                    &ops::set_columns(&path, output.as_deref(), set).map_err(op_error)?,
                )
            }
            "docx_textbox_set" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.output(&args)?;
                let set = params::<TextboxSetParams>(&raw)?;
                ToolCallOutput::json_structured(
                    &ops::set_textbox(&path, output.as_deref(), set).map_err(op_error)?,
                )
            }
            "docx_equation_edit" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.output(&args)?;
                let set = params::<EquationEditParams>(&raw)?;
                ToolCallOutput::json_structured(
                    &ops::edit_equation(&path, output.as_deref(), set).map_err(op_error)?,
                )
            }
            "docx_watermark_set" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.output(&args)?;
                let set = params::<WatermarkParams>(&raw)?;
                ToolCallOutput::json_structured(
                    &ops::set_watermark(&path, output.as_deref(), set).map_err(op_error)?,
                )
            }
            "docx_merge" => {
                let path = self.path(&args.required_str("path")?)?;
                let out_dir = self
                    .scope
                    .resolve_write_dir(&args.required_str("out_dir")?)
                    .map_err(refused)?;
                let data = match args.optional_str("data_path")? {
                    Some(raw) => Some(self.path(&raw)?),
                    None => None,
                };
                let merge = params::<MergeParams>(&raw)?;
                let records = args.get("records").filter(|v| !v.is_null());
                ToolCallOutput::json_structured(
                    &ops::merge(&path, data.as_deref(), records, &out_dir, &merge)
                        .map_err(op_error)?,
                )
            }
            "docx_toc_update" => {
                let path = self.path(&args.required_str("path")?)?;
                let output = self.output(&args)?;
                let force = args.optional_bool("force_unprotect")?.unwrap_or(false);
                let strip = args.optional_bool("strip_signatures")?.unwrap_or(false);
                ToolCallOutput::json_structured(
                    &ops::toc_update(&path, output.as_deref(), force, strip).map_err(op_error)?,
                )
            }
            "docx_import_md" => {
                let output = self.write_path(&args.required_str("output_path")?)?;
                let source = match args.optional_str("markdown_path")? {
                    Some(raw) => Some(self.path(&raw)?),
                    None => None,
                };
                // as it is: `optional_str` would trim the indent of a leading code block
                let markdown = match args.get("markdown") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(text)) => Some(text.as_str()),
                    Some(_) => return Err(McpError::invalid_params("'markdown' must be a string")),
                };
                ToolCallOutput::json_structured(
                    &ops::import_md_from(source.as_deref(), markdown, &output).map_err(op_error)?,
                )
            }
            other => Err(McpError::unknown_tool(other)),
        }
    }
}

pub fn config(read_only: bool) -> McpServerConfig {
    config_with(read_only, None)
}

pub fn config_with(read_only: bool, max_output_chars: Option<usize>) -> McpServerConfig {
    let cfg =
        McpServerConfig::new(SERVER_NAME, env!("CARGO_PKG_VERSION")).with_read_only(read_only);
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
    let handler = DocxMcp::new(PathScope::new(root)?);
    Ok(run_stdio(config_with(read_only, max_output_chars), handler).await?)
}
