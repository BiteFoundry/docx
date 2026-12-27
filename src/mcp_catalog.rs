//! The operations of `docx_inspect` and `docx_edit`: schemas, help text and examples.

use bitefoundry_docx::ChartKind;
use bitefoundry_mcp::{OpCatalog, OpMode, OpSpec};
use serde_json::{json, Map, Value};

/// Body edits that also work inside a header, footer or note, where charts do not go.
pub(crate) const STORY_OPS: [&str; 14] = [
    "set_paragraph",
    "insert_paragraph",
    "delete_block",
    "replace",
    "format_span",
    "table",
    "insert_image",
    "insert_inline_image",
    "replace_image",
    "resize_image",
    "delete_image",
    "insert_field",
    "add_bookmark",
    "delete_bookmark",
];

/// The formatting of a run, without its text and shading.
const RUN: &str = "font size_pt color bold italic underline strike double_strike underline_style \
     letter_spacing_twips east_asia_font char_style hyperlink highlight vert_align caps small_caps";
/// What can be changed of a run while the rest of its formatting stays.
const RUN_PATCH: &str =
    "bold italic underline strikethrough font east_asia_font font_size_half_pt color highlight";
const LIST: &str = "align style list list_start list_level list_num_id";

fn typed(kind: &str, description: &str) -> Value {
    json!({ "type": kind, "description": description })
}

fn choice(values: &[&str]) -> Value {
    json!({ "type": "string", "enum": values })
}

fn list_of(items: Value, description: &str) -> Value {
    json!({ "type": "array", "items": items, "description": description })
}

/// An object of the space separated `names`, of which those ending in `!` are required. Each has
/// its schema from `own`, or else the one [`field`] gives the name in every operation.
pub(crate) fn fields(names: &str, own: Value) -> Value {
    let (mut properties, mut required) = (Map::new(), Vec::new());
    for name in names.split_whitespace() {
        let key = name.trim_end_matches('!');
        if key != name {
            required.push(key);
        }
        let schema = own.get(key).cloned().unwrap_or_else(|| field(key));
        properties.insert(key.to_owned(), schema);
    }
    let mut schema =
        json!({ "type": "object", "properties": properties, "additionalProperties": false });
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    schema
}

fn field(name: &str) -> Value {
    let border = || {
        fields(
            "style! size_eighths_pt color",
            json!({ "color": typed("string", "RRGGBB or auto") }),
        )
    };
    match name {
        "bold" | "italic" | "underline" | "strike" | "double_strike" | "caps" | "small_caps"
        | "keep_lines" | "clear_shading" | "clear_borders" | "clear_tabs" | "clear_v_align"
        | "clear_margins" | "clear_text_direction" | "clear_height" | "no_wrap" | "layout_fixed"
        | "first_row" | "last_row" | "first_column" | "last_column" | "no_h_band"
        | "no_v_band" | "enabled" | "semitransparent" | "enforced" | "formatting" | "strikethrough" => {
            json!({ "type": "boolean" })
        }
        "text" | "title" | "underline_style" | "east_asia_font" | "char_style" | "tbl_style"
        | "instruction" | "cached_result" | "display" | "z_order" | "offset_from" | "value"
        | "line_rule" => json!({ "type": "string" }),
        "letter_spacing_twips" | "indent_dxa" | "font_size_half_pt" | "count_by" | "start"
        | "distance_twips" | "space_pt" | "before_twips" | "after_twips" | "line" | "left_twips"
        | "right_twips" | "first_line_twips" | "hanging_twips" => json!({ "type": "integer" }),
        "list_start" | "drawing_index" | "size_eighths_pt" => {
            json!({ "type": "integer", "minimum": 0 })
        }
        "start_row" | "start_col" | "end_row" | "end_col" | "row" | "col" | "rows" | "cols"
        | "at" => json!({ "type": "integer", "minimum": 1 }),
        "path" => typed("string", "Document (.docx / .docm)"),
        "output_path" => typed("string", "Where to save; without it the document is edited in place"),
        "author" => typed("string", "Author of tracked changes and comments"),
        "strip_signatures" => typed("boolean", "Allow a digitally signed document and remove its signatures"),
        "force_unprotect" => typed("boolean", "Allow a protected document and remove its protection"),
        "allow_macro_loss" => typed("boolean", "Accept that a .dotm template loses its macros"),
        "target" => typed("string", "1-based path, e.g. /body/p[2], /body/tbl[1] or /body/tbl[1]/tr[1]/tc[2]/p[1]; /body/p[@paraId=1A2B3C4D] is the paragraph with that para_id wherever it is"),
        "after" => typed("string", "Block to insert after, e.g. /body/p[2] (default: start of the body)"),
        "font" => typed("string", "Font family name"),
        "size_pt" => typed("number", "Font size in points"),
        "color" => typed("string", "RRGGBB"),
        "hyperlink" => typed("string", "URL or #bookmark"),
        "highlight" => typed("string", "Color name, e.g. yellow"),
        "vert_align" => choice(&["baseline", "superscript", "subscript"]),
        "run_shading" => typed("string", "Fill behind the text as RRGGBB"),
        "runs" => list_of(
            fields(&format!("text! {RUN} shading"), Value::Null),
            "The text as runs, each with its own formatting, instead of text and the run properties",
        ),
        "shading" => typed("string", "Fill as RRGGBB"),
        "align" => choice(&["left", "center", "right", "justify"]),
        "style" => typed("string", "Id or name from list_styles, or a built-in such as Quote; for a border e.g. single"),
        "list" => choice(&[
            "bullet", "decimal", "ganada", "lower_letter", "upper_letter", "lower_roman",
            "upper_roman", "chosung", "korean_counting", "decimal_enclosed_circle",
        ]),
        "list_level" => json!({ "type": "integer", "minimum": 0, "maximum": 8 }),
        "list_num_id" => typed("integer", "Continue the list with this num_id. Items of one request that share a negative number make one new list"),
        "borders" => fields("top bottom left right between", json!({
            "top": border(), "bottom": border(), "left": border(), "right": border(), "between": border()
        })),
        "tabs" => list_of(
            fields("pos_twips! align! leader", json!({
                "pos_twips": typed("integer", "Distance from the text margin (567 = 1 cm)"),
                "align": choice(&["left", "center", "right", "decimal", "clear"]),
                "leader": choice(&["none", "dot", "hyphen", "underscore"])
            })),
            "Custom tab stops, replacing the paragraph's own",
        ),
        "spacing" => fields("before_twips after_twips line line_rule", Value::Null),
        "indent" => fields("left_twips right_twips first_line_twips hanging_twips", Value::Null),
        "keep_next" => typed("boolean", "Keep on the page of the paragraph after it"),
        "page_break_before" => typed("boolean", "Start on a new page"),
        "heading_level" => json!({ "type": "integer", "minimum": 1, "maximum": 9 }),
        "margins" | "cell_margins" => {
            let twips = json!({ "type": "integer" });
            fields("top bottom left right", json!({ "top": twips, "bottom": twips, "left": twips, "right": twips }))
        }
        "table_borders" => fields("top bottom left right inside_h inside_v", json!({
            "top": border(), "bottom": border(), "left": border(), "right": border(),
            "inside_h": border(), "inside_v": border()
        })),
        "page_borders" => fields("top bottom left right offset_from display z_order space_pt", json!({
            "top": border(), "bottom": border(), "left": border(), "right": border()
        })),
        "at_char" => json!({ "type": "integer", "minimum": 0, "description": "0-based character to insert before (default: paragraph end)" }),
        "image_path" => typed("string", "PNG, JPEG, GIF, BMP or WebP file"),
        "alt_name" => typed("string", "Alternative text (default: the file name)"),
        "width_mm" => typed("number", "Width in mm; width or height alone keeps the aspect ratio"),
        "height_mm" => typed("number", "Height in mm"),
        "section_index" => json!({ "type": "integer", "minimum": 0, "description": "0-based section (default: the last one)" }),
        "checked" => typed("boolean", "Value of a checkbox"),
        "dropdown" => typed("string", "Value or display text of a list item; a combo box also takes other text"),
        "date" => typed("string", "YYYY-MM-DD or YYYY-MM-DDTHH:MM:SSZ"),
        "display_text" => typed("string", "With date: text shown instead of the date"),
        "name" => typed("string", "Name"),
        "revisions" => json!({ "type": "string", "enum": ["accepted", "original", "marked"], "description": "Tracked changes: accepted (default), original, or marked as {++added++} and ~~deleted~~" }),
        "markup" => json!({ "type": "string", "enum": ["none", "simple", "all", "original"], "description": "Tracked changes in print: none (default) as accepted, simple a bar beside changed paragraphs, all marked, original before the changes" }),
        _ => unreachable!("no schema for {name}"),
    }
}

/// The root keys every edit that can share a batch takes, which `docx_edit` itself describes.
fn batch_root() -> Value {
    let (string, boolean) = (json!({ "type": "string" }), json!({ "type": "boolean" }));
    let own = json!({
        "path": string, "output_path": string, "author": string,
        "track_changes": boolean, "strip_signatures": boolean, "force_unprotect": boolean
    });
    let names = "path! output_path track_changes author strip_signatures force_unprotect";
    fields(names, own)
}

/// An operation of `docx_inspect` on the document `path`.
fn read(op: &str, category: &str, summary: &str, params: Value, example: Value) -> OpSpec {
    let mut request = json!({ "op": op, "path": "report.docx" });
    if example != json!({}) {
        request["params"] = example;
    }
    let root = fields("path!", Value::Null);
    OpSpec::new(
        op,
        category,
        summary,
        OpMode::ReadOnly,
        root,
        params,
        request,
    )
}

/// An edit that can share a batch; `name` is `op` or `op/action`.
fn edit(name: &str, category: &str, summary: &str, params: Value, example: Value) -> OpSpec {
    let (op, action) = match name.split_once('/') {
        Some((op, action)) => (op, Some(action)),
        None => (name, None),
    };
    let mut item = json!({ "op": op });
    if let Some(action) = action {
        item["action"] = json!(action);
    }
    if example != json!({}) {
        item["params"] = example;
    }
    let request = json!({ "path": "report.docx", "ops": [item] });
    let spec = OpSpec::new(
        op,
        category,
        summary,
        OpMode::BatchEdit,
        batch_root(),
        params,
        request,
    );
    match action {
        Some(action) => spec.with_action(action),
        None => spec,
    }
}

const XPATH: &str = "Element paths with positions from 1 and attribute values, e.g. /w:document/w:body/w:p[2], //w:p[@w14:paraId='1A2B3C4D'] or (//a:blip)[1]";

fn read_specs() -> Vec<OpSpec> {
    let none = || fields("", Value::Null);
    let list = |op: &str, summary: &str| read(op, "read", summary, none(), json!({}));
    let mut search = read(
        "search",
        "read",
        "Find documents in the local index by name and text; an empty query lists recent files. dir limits it to a directory. Build the index with the edit op index",
        fields("query! limit", json!({
            "query": { "type": "string" },
            "limit": { "type": "integer", "minimum": 0, "description": "Default 20" }
        })),
        json!({}),
    );
    search.root_requirements = fields(
        "dir",
        json!({ "dir": typed("string", "Directory to search in") }),
    );
    search.full_request_example = json!({ "op": "search", "dir": "contracts", "params": { "query": "termination", "limit": 10 } });
    let mut diff = read(
        "diff",
        "read",
        "Paragraphs and cells that differ between two documents; the edit op compare saves a redline",
        fields("old_path! new_path!", json!({
            "old_path": typed("string", "Original document"),
            "new_path": typed("string", "Revised document")
        })),
        json!({}),
    );
    diff.root_requirements = none();
    diff.full_request_example =
        json!({ "op": "diff", "params": { "old_path": "v1.docx", "new_path": "v2.docx" } });
    let mut pages = fields(
        "page pages dpi grid inline_image markup",
        json!({
            "page": { "type": "integer", "minimum": 1, "description": "One page; not with pages" },
            "pages": typed("string", "Pages in the order to show them, e.g. 3,1-2 (default: all); not with page"),
            "dpi": { "type": "integer", "minimum": 1, "description": "Resolution (default 150)" },
            "grid": { "anyOf": [{ "type": "string", "enum": ["auto"] }, { "type": "integer", "minimum": 1 }], "description": "One contact sheet with this many columns, always returned as an image" },
            "inline_image": typed("boolean", "Return the pages as PNG images; without it only their sizes")
        }),
    );
    pages["not"] = json!({ "required": ["page", "pages"] });
    let preview = read(
        "preview",
        "export",
        "See pages as they print, as PNG images in the reply; writes no file. page and pages exclude each other",
        pages,
        json!({ "pages": "1-4", "grid": 2 }),
    );
    vec![
        list("info", "Title, author, dates and other properties, whether changes are tracked, and floating anchors"),
        read(
            "outline",
            "read",
            "Headings with paths, counts, signature and protection; include_properties adds what info returns",
            fields("include_properties", json!({ "include_properties": { "type": "boolean" } })),
            json!({ "include_properties": true }),
        ),
        list("stats", "Paragraph, word, character, Hangul and table counts"),
        search,
        diff,
        list("list_revisions", "Tracked changes with id, kind, author, date, path and text"),
        list("list_comments", "Comments with id, text, author, resolved and anchor_path"),
        list("list_notes", "Footnotes and endnotes with kind, id, mark, text and path"),
        read(
            "list_styles",
            "read",
            "Paragraph styles with id, name and resolved formatting; detail adds character styles and document defaults",
            fields("detail", json!({ "detail": { "type": "boolean" } })),
            json!({ "detail": true }),
        ),
        list("list_fields", "Fields of every story with instruction and cached result, and the table of contents"),
        list("list_sdt", "Content controls with target (the selector of sdt_set), kind, value and lock"),
        list("list_textboxes", "Text boxes with target, anchor_path, texts and colors"),
        list("list_equations", "Equations with target and latex"),
        list("list_charts", "Charts with target, type, title, categories and series"),
        list("list_bookmarks", "Bookmarks with name and range"),
        list("get_watermark", "The text watermark, or null"),
        list("get_page_setup", "Paper, margins, numbering, columns, borders and headers of each section, and the page background"),
        read(
            "export_md",
            "export",
            "The body as Markdown text, writing no file; docx_export writes one",
            fields("revisions", Value::Null),
            json!({ "revisions": "marked" }),
        ),
        read("export_rtf", "export", "The document as RTF text, writing no file", none(), json!({})),
        preview,
        list("selection", "What is selected in the docx Studio that has the document open: ranges of target, para_id if the paragraph has one, start_char and end_char (0-based, end excluded) with text_preview. With dirty the Studio has unsaved edits, and paths are those on its screen"),
        read("audit", "read", "Quality checks: empty paragraphs in a row, unfilled placeholders, skipped heading levels, broken style bases, clipped pictures, empty or stale fields, missing alternative text and glyphs, charts not drawn, and how full the cover and last page are", none(), json!({})),
        list("validate", "Structural check, also of a file that does not open: valid, and errors with part, code and message"),
        read(
            "raw",
            "raw",
            "XML of a part, or of the elements xpath selects. next_offset is the offset to go on from when there is more",
            fields("part_path! xpath offset limit", json!({
                "part_path": typed("string", "Name in the package, e.g. word/document.xml, word/styles.xml or word/_rels/document.xml.rels"),
                "xpath": typed("string", XPATH),
                "offset": { "type": "integer", "minimum": 0, "description": "Characters to skip" },
                "limit": { "type": "integer", "minimum": 1, "description": "Characters to return (default: as many as fit)" }
            })),
            json!({ "part_path": "word/document.xml", "xpath": "/w:document/w:body/w:p[2]" }),
        ),
    ]
}

fn paragraph_specs() -> Vec<OpSpec> {
    let mut list = field("list");
    list["enum"]
        .as_array_mut()
        .expect("list kinds")
        .push(json!("none"));
    list["description"] = json!("Make it a list item; none takes it out of its list");
    let search = |own: Value| {
        let mut all = json!({
            "regex": typed("boolean", "find is a regular expression (default false)"),
            "case_sensitive": typed("boolean", "Default true"),
            "match_index": { "type": "integer", "minimum": 0, "description": "Only this match, from 0 (default: every match)" }
        });
        let own = own.as_object().expect("schemas").clone();
        all.as_object_mut().expect("schemas").extend(own);
        all
    };
    let points = |min: f64, max: f64| json!({ "type": "number", "minimum": min, "maximum": max });
    vec![
        edit(
            "set_paragraph",
            "content",
            "Replace the text of a paragraph (text or runs), or without either change only its style, spacing, borders, tabs or list",
            fields(
                &format!(
                    "target! text runs {RUN} run_shading {LIST} space_before_pt space_after_pt \
                     line_spacing indent_left_pt page_break_before keep_next keep_lines widow_control \
                     shading clear_shading border_box borders clear_borders tabs clear_tabs"
                ),
                json!({
                    "list": list,
                    "space_before_pt": points(0.0, 1584.0),
                    "space_after_pt": points(0.0, 1584.0),
                    "line_spacing": { "type": "number", "minimum": 0.5, "maximum": 10, "description": "Multiple of single spacing" },
                    "indent_left_pt": points(-720.0, 720.0),
                    "widow_control": typed("boolean", "Never leave one line alone on a page"),
                    "border_box": typed("string", "All four sides as STYLE[:EIGHTHS_OF_A_POINT[:RRGGBB]], e.g. single:6:1F4E79")
                }),
            ),
            json!({ "target": "/body/p[2]", "text": "Approved", "bold": true }),
        ),
        edit(
            "insert_paragraph",
            "content",
            "Insert a paragraph; its path is in created_paths, and in created_para_id_paths one that stays right when later ops move it, for set_paragraph to add spacing, borders or tabs",
            fields(&format!("after text runs {RUN} run_shading heading_level {LIST}"), Value::Null),
            json!({ "after": "/body/p[2]", "text": "Next steps", "heading_level": 2 }),
        ),
        edit(
            "delete_block",
            "content",
            "Remove a paragraph or a whole table",
            fields("target!", Value::Null),
            json!({ "target": "/body/p[3]" }),
        ),
        edit(
            "fill",
            "content",
            "Replace {{key}} placeholders; results lists each replacement and the keys that have no placeholder",
            fields("vars!", json!({
                "vars": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Value of each key" }
            })),
            json!({ "vars": { "name": "Kim" } }),
        ),
        edit(
            "replace",
            "content",
            "Replace text inside paragraphs, also across runs, keeping all other formatting, bookmarks and comments; refused where it would break a field or a locked content control",
            fields("find! replace! scope_path regex case_sensitive match_index", search(json!({
                "find": typed("string", "Text to look for within each paragraph"),
                "replace": typed("string", "New text; with regex $1 and ${name} are groups and $$ is $"),
                "scope_path": typed("string", "Paragraph, table or cell to look in (default: everywhere)")
            }))),
            json!({ "find": "30 days", "replace": "45 days", "scope_path": "/body/p[2]", "match_index": 0 }),
        ),
        edit(
            "format_span",
            "content",
            "Format some characters of a paragraph: the matches of find, or start_char to end_char (one or the other), which take the values of docx_inspect selection",
            fields("target! style! find regex case_sensitive match_index start_char end_char", search(json!({
                "style": fields(RUN_PATCH, Value::Null),
                "find": typed("string", "Text to format"),
                "start_char": { "type": "integer", "minimum": 0, "description": "0-based, in Unicode characters" },
                "end_char": { "type": "integer", "minimum": 1, "description": "The character after the last one" }
            }))),
            json!({ "target": "/body/p[2]", "find": "margin", "match_index": 1, "style": { "bold": true } }),
        ),
    ]
}

fn table_specs() -> Vec<OpSpec> {
    let table = |action: &str, summary: &str, names: &str, own: Value, example: Value| {
        edit(
            &format!("table/{action}"),
            "tables",
            summary,
            fields(names, own),
            example,
        )
    };
    let on = |mut example: Value| {
        example["target"] = json!("/body/tbl[1]");
        example
    };
    let at = |text: &str| json!({ "at": { "type": "integer", "minimum": 1, "description": text } });
    let mm = json!({ "type": "number" });
    let widths = json!({
        "width_mm": mm,
        "width_pct": typed("number", "Percent of the text width, instead of width_mm"),
        "col_widths_mm": list_of(mm.clone(), "Width of every column")
    });
    let mut props = widths.clone();
    props["align"] = json!({ "type": "string" });
    props["borders"] = field("table_borders");
    props["look"] = fields(
        "first_row last_row first_column last_column no_h_band no_v_band",
        Value::Null,
    );
    vec![
        table("insert_table", "Insert an empty table", "after rows! cols!", Value::Null, json!({ "after": "/body/p[1]", "rows": 3, "cols": 2 })),
        table("add_row", "Add a row", "target! at cells", json!({
            "at": at("Row number it gets (default: last)")["at"],
            "cells": list_of(json!({ "type": "string" }), "Text of its cells, left to right")
        }), on(json!({ "cells": ["Total", "12"] }))),
        table("delete_row", "Delete a row", "target! at!", at("Row to delete"), on(json!({ "at": 2 }))),
        table("add_col", "Add a column", "target! at", at("Column number it gets (default: last)"), on(json!({ "at": 2 }))),
        table("delete_col", "Delete a column", "target! at!", at("Column to delete"), on(json!({ "at": 2 }))),
        table(
            "style_cell",
            "Style the cell cell_path (or target)",
            "cell_path target shading clear_shading v_align clear_v_align border_color border_style \
             borders margins clear_margins text_direction clear_text_direction no_wrap",
            json!({
                "cell_path": typed("string", "e.g. /body/tbl[1]/tr[1]/tc[2]"),
                "v_align": choice(&["top", "center", "bottom"]),
                "border_color": typed("string", "Color of all four borders as RRGGBB or auto"),
                "border_style": typed("string", "Style of all four borders, e.g. single, dashed or none"),
                "borders": field("table_borders"),
                "text_direction": choice(&["lr_tb", "tb_rl", "bt_lr"])
            }),
            json!({ "cell_path": "/body/tbl[1]/tr[1]/tc[1]", "shading": "D9E2F3" }),
        ),
        table("merge", "Merge a region of cells", "target! start_row! start_col! end_row! end_col!", Value::Null, on(json!({ "start_row": 1, "start_col": 1, "end_row": 1, "end_col": 2 }))),
        table("split", "Split the merged cell at row and col", "target! row! col!", Value::Null, on(json!({ "row": 1, "col": 1 }))),
        table("set_widths", "Set the width of the table and its columns", "target! width_mm width_pct col_widths_mm", widths, on(json!({ "width_pct": 100 }))),
        table(
            "row_props",
            "Keep a row on one page, repeat it as a header or set its height",
            "target! row! cant_split repeat_header height clear_height",
            json!({
                "cant_split": { "type": "boolean" },
                "repeat_header": { "type": "boolean" },
                "height": fields("val_twips! rule", json!({ "val_twips": { "type": "integer" }, "rule": choice(&["auto", "at_least", "exact"]) }))
            }),
            on(json!({ "row": 1, "repeat_header": true })),
        ),
        table(
            "set_props",
            "Set style, borders, fill, alignment, cell margins and widths of a table",
            "target! tbl_style look borders shading clear_shading align indent_dxa cell_margins \
             layout_fixed width_mm width_pct col_widths_mm",
            props,
            on(json!({ "align": "center" })),
        ),
    ]
}

fn object_specs() -> Vec<OpSpec> {
    let strings = json!({ "type": "array", "items": { "type": "string" } });
    let sdt_value = "checked dropdown date display_text text";
    let equation = json!({
        "target": typed("string", "insert: paragraph; set / delete: target from list_equations, e.g. /body/p[2]/math[1]"),
        "latex": typed("string", r"Letters, operators, Greek, \frac, ^, _, \sqrt, \sum, \int, \prod, \left \right and matrix, pmatrix, bmatrix"),
        "display": typed("boolean", "On a line of its own")
    });
    let textbox = json!({
        "target": typed("string", "insert: anchor paragraph; set / delete: target from list_textboxes"),
        "paragraphs": list_of(json!({ "type": "string" }), "Text of each paragraph in the box"),
        "width_mm": { "type": "number" },
        "x_mm": typed("number", "Horizontal offset"),
        "y_mm": typed("number", "Vertical offset"),
        "wrap": choice(&["none", "top_and_bottom", "square", "tight", "through", "behind_text"]),
        "wrap_side": typed("string", "Default both_sides"),
        "fill_color": field("color"),
        "border_color": field("color")
    });
    vec![
        edit("insert_image", "objects", "Insert an image in a new paragraph", fields("image_path! after width_mm height_mm alt_name", Value::Null), json!({ "image_path": "logo.png", "after": "/body/p[1]", "width_mm": 60 })),
        edit("insert_inline_image", "objects", "Insert an image among the text of target", fields("image_path! target! at_char width_mm height_mm alt_name", Value::Null), json!({ "image_path": "icon.png", "target": "/body/p[1]", "at_char": 0 })),
        edit("replace_image", "objects", "Replace image drawing_index of target", fields("image_path! target! drawing_index alt_name", Value::Null), json!({ "image_path": "new.png", "target": "/body/p[2]" })),
        edit("resize_image", "objects", "Resize image drawing_index of target; inside edits pass both sizes", fields("target! drawing_index width_mm height_mm", Value::Null), json!({ "target": "/body/p[2]", "width_mm": 80 })),
        edit("delete_image", "objects", "Delete image drawing_index of target", fields("target! drawing_index", Value::Null), json!({ "target": "/body/p[2]" })),
        edit(
            "update_chart",
            "objects",
            "Update the cached title, categories or series of a chart; xlsx_path replaces its workbook",
            fields("target! title categories series xlsx_path", json!({
                "target": typed("string", "From list_charts, e.g. /body/p[2]/chart[1]"),
                "categories": strings,
                "series": list_of(fields("name values!", json!({ "values": strings })), "Values of each series"),
                "xlsx_path": typed("string", "Workbook to embed")
            })),
            json!({ "target": "/body/p[2]/chart[1]", "title": "Sales" }),
        ),
        edit(
            "chart/insert",
            "objects",
            "Add a chart in line at a character position of a paragraph (default: its end), its data in an embedded workbook",
            fields("target! position kind! title series! show_legend x_axis_title y_axis_title show_data_labels width_emu height_emu", json!({
                "position": { "type": "integer", "minimum": 0 },
                "kind": choice(&ChartKind::ALL.map(ChartKind::as_str)),
                "title": typed("string", "Chart title"),
                "series": list_of(fields("name! categories x_values values!", json!({
                    "categories": strings,
                    "x_values": { "type": "array", "items": { "type": "string" }, "description": "scatter: X of each value" },
                    "values": strings
                })), "Numbers as decimal text; an empty one leaves a gap"),
                "show_legend": typed("boolean", "Default false"),
                "x_axis_title": typed("string", "Of the category axis; not for pie"),
                "y_axis_title": typed("string", "Of the value axis; not for pie"),
                "show_data_labels": typed("boolean", "Show each value"),
                "width_emu": { "type": "integer", "minimum": 1, "description": "Default 5486400 (6 inches)" },
                "height_emu": { "type": "integer", "minimum": 1, "description": "Default 3200400 (3.5 inches)" }
            })),
            json!({ "target": "/body/p[2]", "kind": "column", "title": "Sales", "show_legend": true, "series": [{ "name": "2026", "categories": ["Q1", "Q2"], "values": ["10", "12.5"] }] }),
        ),
        edit("delete_chart", "objects", "Delete a chart", fields("target!", Value::Null), json!({ "target": "/body/p[2]/chart[1]" })),
        edit("textbox_set/insert", "objects", "Anchor a new text box at a paragraph", fields("target! width_mm! height_mm! paragraphs! x_mm y_mm wrap wrap_side fill_color border_color", textbox.clone()), json!({ "target": "/body/p[1]", "width_mm": 60, "height_mm": 20, "paragraphs": ["Note"] })),
        edit("textbox_set/set", "objects", "Replace the text of a text box", fields("target! paragraphs!", textbox.clone()), json!({ "target": "/body/p[2]/txbx[1]", "paragraphs": ["Note"] })),
        edit("textbox_set/delete", "objects", "Delete a text box", fields("target!", textbox), json!({ "target": "/body/p[2]/txbx[1]" })),
        edit("equation_edit/insert", "objects", "Add an equation at the end of a paragraph", fields("target! latex! display", equation.clone()), json!({ "target": "/body/p[2]", "latex": r"x = \frac{a}{b}" })),
        edit("equation_edit/set", "objects", "Replace an equation", fields("target! latex!", equation.clone()), json!({ "target": "/body/p[2]/math[1]", "latex": "x^2" })),
        edit("equation_edit/delete", "objects", "Delete an equation", fields("target!", equation), json!({ "target": "/body/p[2]/math[1]" })),
        edit("sdt_set/set", "controls", "Set a content control by its kind: checked, dropdown, date or text", fields(&format!("selector! {sdt_value}"), json!({ "selector": typed("string", "target from list_sdt, id:<id> or tag:<tag>") })), json!({ "selector": "tag:agreed", "checked": true })),
        edit("sdt_set/delete", "controls", "Delete a content control", fields("selector! keep_content", json!({
            "selector": typed("string", "target from list_sdt, id:<id> or tag:<tag>"),
            "keep_content": typed("boolean", "Leave what it holds in its place (default true)")
        })), json!({ "selector": "tag:agreed" })),
        edit(
            "sdt_insert",
            "controls",
            "Add a content control in a new paragraph (after) or in the paragraph in_paragraph; at most one of checked, dropdown, date and text is its first value",
            fields(&format!("kind! after in_paragraph at_char alias tag placeholder options date_format lock {sdt_value}"), json!({
                "kind": choice(&["checkbox", "dropdown", "combobox", "date", "plain_text", "rich_text"]),
                "in_paragraph": typed("string", "Paragraph to put it in, instead of after"),
                "alias": typed("string", "Title"),
                "tag": typed("string", "Tag to select it by"),
                "placeholder": typed("string", "Text shown while it has no value"),
                "options": list_of(fields("display_text! value!", json!({ "display_text": { "type": "string" } })), "Items of a dropdown or combobox"),
                "date_format": typed("string", "Default yyyy-MM-dd"),
                "lock": json!({ "type": "string", "enum": ["unlocked", "content", "sdt", "both"], "description": "What stays fixed: the content, the control (sdt) or both" })
            })),
            json!({ "kind": "checkbox", "after": "/body/p[1]", "tag": "agreed" }),
        ),
    ]
}

fn reference_specs() -> Vec<OpSpec> {
    let heading = || json!({ "type": "integer", "minimum": 1, "maximum": 9 });
    let id = |from: &str| json!({ "id": typed("string", from) });
    let note = |id_text: &str| json!({ "kind": choice(&["footnote", "endnote"]), "id": typed("integer", id_text), "edits": story_edits("/footnote or /endnote") });
    let note_id = "From list_notes";
    let comment = |action: &str, summary: &str, names: &str, own: Value, example: Value| {
        edit(
            &format!("comments_edit/{action}"),
            "review",
            summary,
            fields(names, own),
            example,
        )
    };
    let review = |action: &str, summary: &str, names: &str, example: Value| {
        let params = fields(names, id("From list_revisions"));
        edit(
            &format!("revisions_review/{action}"),
            "review",
            summary,
            params,
            example,
        )
    };
    vec![
        edit("insert_field", "references", "Insert a field such as PAGE in target", fields("target! instruction! at_char cached_result", Value::Null), json!({ "target": "/body/p[1]", "instruction": "PAGE" })),
        edit("fields_update", "references", "Refresh the shown results of DATE and plain REF fields; results holds the count", fields("", Value::Null), json!({})),
        edit("fields/refresh", "references", "Write the page numbers of the laid-out document into PAGE, NUMPAGES, SECTIONPAGES, PAGEREF and SEQ, DATE and REF fields and the table of contents; put it after the edits that move text; results holds the counts", fields("", Value::Null), json!({})),
        edit("toc_insert", "references", "Add a table of contents with page numbers", fields("after min_level max_level use_hyperlinks", json!({ "min_level": heading(), "max_level": heading(), "use_hyperlinks": { "type": "boolean" } })), json!({ "after": "/body/p[1]", "max_level": 3 })),
        edit("toc_update", "references", "Rebuild the entries and page numbers of the table of contents; put it after the edits that move text", fields("", Value::Null), json!({})),
        edit("add_bookmark", "references", "Bookmark a range (default: the paragraph start_path)", fields("name! start_path! start_char end_path end_char", json!({
            "start_path": field("target"), "end_path": field("target"),
            "start_char": { "type": "integer", "minimum": 0 }, "end_char": { "type": "integer", "minimum": 0 }
        })), json!({ "name": "scope", "start_path": "/body/p[2]" })),
        edit("delete_bookmark", "references", "Delete a bookmark, keeping its text", fields("name!", Value::Null), json!({ "name": "scope" })),
        edit("notes_edit/add", "references", "Add a footnote or endnote", fields("target! kind at_char text!", note(note_id)), json!({ "target": "/body/p[2]", "text": "See annex." })),
        edit("notes_edit/edit", "references", "Replace the text of a note, or apply ordered edits to it", fields("id! kind text edits", note(note_id)), json!({ "id": 1, "text": "See annex B." })),
        edit("notes_edit/delete", "references", "Delete a note and its reference", fields("id! kind", note(note_id)), json!({ "id": 1 })),
        review("accept", "Accept one tracked change", "id!", json!({ "id": "3" })),
        review("reject", "Reject one tracked change", "id!", json!({ "id": "3" })),
        review("accept_all", "Accept every tracked change", "", json!({})),
        review("reject_all", "Reject every tracked change", "", json!({})),
        comment("add", "Comment on a paragraph or a character range", "target! text! start_char end_target end_char", json!({
            "start_char": { "type": "integer", "minimum": 0 }, "end_char": { "type": "integer", "minimum": 0 },
            "end_target": typed("string", "Paragraph the range ends in (default: target)")
        }), json!({ "target": "/body/p[2]", "text": "Please check" })),
        comment("reply", "Reply to a comment", "parent_id! text!", json!({ "parent_id": typed("string", "Comment id from list_comments") }), json!({ "parent_id": "0", "text": "Done" })),
        comment("edit", "Replace the text of a comment", "id! text!", id("From list_comments"), json!({ "id": "0", "text": "Please check again" })),
        comment("resolve", "Resolve a comment, or reopen it with resolved false", "id! resolved", json!({ "id": typed("string", "From list_comments"), "resolved": { "type": "boolean" } }), json!({ "id": "0" })),
        comment("delete", "Delete a comment and its replies", "id!", id("From list_comments"), json!({ "id": "0" })),
    ]
}

/// Ordered edits of a header, footer or note, whose items have the shape of `docx_edit` ops.
fn story_edits(paths: &str) -> Value {
    list_of(
        json!({
            "type": "object",
            "properties": {
                "op": choice(&STORY_OPS),
                "action": { "type": "string" },
                "params": { "type": "object" }
            },
            "required": ["op"],
            "additionalProperties": false
        }),
        &format!("Instead of text: ops with their own action and params, on {paths} paths"),
    )
}

fn layout_specs() -> Vec<OpSpec> {
    let flag = |text: &str| typed("boolean", text);
    let mm = |text: &str| json!({ "type": "number", "minimum": 0, "description": text });
    let mut page = json!({
        "paper": choice(&["a4", "letter", "a5", "legal"]),
        "landscape": flag("false for portrait"),
        "margin_top_mm": typed("number", "Negative fixes the distance of the header"),
        "margin_bottom_mm": typed("number", "Negative fixes the distance of the footer"),
        "margin_left_mm": mm("Left margin"),
        "margin_right_mm": mm("Right margin"),
        "margin_header_mm": mm("Header to the top edge of the paper"),
        "margin_footer_mm": mm("Footer to the bottom edge of the paper"),
        "margin_gutter_mm": mm("Binding gutter"),
        "different_first_page": flag("Own header and footer on the first page"),
        "page_num_start": { "type": "integer", "minimum": 0 },
        "clear_page_num_start": flag("Continue the numbering of the section before"),
        "page_num_fmt": typed("string", "decimal, lowerRoman, upperRoman, lowerLetter or upperLetter"),
        "clear_page_num_fmt": flag("Back to the default format")
    });
    for (name, schema) in [
        (
            "after",
            typed("string", "Insert a section break after this block"),
        ),
        (
            "break_type",
            choice(&[
                "next_page",
                "next_column",
                "continuous",
                "odd_page",
                "even_page",
            ]),
        ),
        (
            "delete_section_break",
            flag("Remove the break of section_index"),
        ),
        ("clear_page_borders", flag("Remove the page borders")),
        ("page_background", field("color")),
        ("clear_page_background", flag("Remove the page background")),
        (
            "vertical_align",
            typed("string", "top, center, both or bottom"),
        ),
        ("clear_vertical_align", flag("Back to the default")),
        (
            "line_numbering",
            fields(
                "count_by start distance_twips restart",
                json!({ "restart": typed("string", "new_page, new_section or continuous") }),
            ),
        ),
        ("clear_line_numbering", flag("Remove the line numbers")),
    ] {
        page[name] = schema;
    }
    vec![
        edit(
            "page_setup",
            "layout",
            "Change paper, margins, page numbering, borders, background or line numbers of a section, or insert or delete a section break",
            fields(
                "section_index paper landscape margin_top_mm margin_bottom_mm margin_left_mm margin_right_mm \
                 margin_header_mm margin_footer_mm margin_gutter_mm different_first_page page_num_start \
                 clear_page_num_start page_num_fmt clear_page_num_fmt after break_type delete_section_break \
                 page_borders clear_page_borders page_background clear_page_background vertical_align \
                 clear_vertical_align line_numbering clear_line_numbering",
                page,
            ),
            json!({ "paper": "a4", "landscape": true }),
        ),
        edit(
            "header_footer",
            "layout",
            "Set a header or footer to text and / or page numbers, clear it, let it inherit the section before, or apply ordered edits to it",
            fields("kind! section_index slot text align page_numbers clear inherit edits", json!({
                "kind": choice(&["header", "footer"]),
                "slot": choice(&["default", "first", "even"]),
                "page_numbers": choice(&["plain_center", "page_of_total"]),
                "clear": flag("Empty it"),
                "inherit": flag("Use that of the section before"),
                "edits": story_edits("/hdr or /ftr")
            })),
            json!({ "kind": "footer", "page_numbers": "page_of_total" }),
        ),
        edit(
            "columns_set",
            "layout",
            "Set the text columns of a section; num 1 is a single column",
            fields("num! section_index space_twips sep widths_twips", json!({
                "num": { "type": "integer", "minimum": 1, "maximum": 12 },
                "space_twips": { "type": "integer", "minimum": 0, "description": "Gap (default 720)" },
                "sep": flag("Line between the columns"),
                "widths_twips": list_of(json!({ "type": "integer", "minimum": 1 }), "Width of each column, when unequal")
            })),
            json!({ "num": 2 }),
        ),
        edit(
            "watermark_set",
            "layout",
            "Set the text watermark (text) or remove it (clear)",
            fields("text clear font color diagonal semitransparent section_index", json!({
                "clear": flag("Remove it"),
                "diagonal": flag("Default true"),
                "section_index": { "type": "integer", "minimum": 0, "description": "0-based section (default: every section)" }
            })),
            json!({ "text": "CONFIDENTIAL" }),
        ),
    ]
}

fn document_specs() -> Vec<OpSpec> {
    let string = json!({ "type": "string" });
    let (mut names, mut props) = (String::new(), json!({}));
    for (name, text) in [
        ("title", "Title"),
        ("author", "Same as creator"),
        ("creator", "Author of the document"),
        ("subject", "Subject"),
        ("description", "Summary"),
        ("keywords", "Keywords"),
        ("last_modified_by", "Last editor"),
        ("category", "Category"),
        ("content_status", "e.g. Draft or Final"),
        ("created", "UTC time, e.g. 2026-01-31T09:00:00Z"),
        ("modified", "UTC time"),
        ("revision", "Revision counter, e.g. 2"),
    ] {
        names += &format!("{name} clear_{name} ");
        props[name] = typed("string", text);
        props[format!("clear_{name}")] = json!({ "type": "boolean" });
    }
    vec![
        edit(
            "style_upsert",
            "document",
            "Create or update a style; run_props replaces its run formatting and run_patch changes only the named fields (not both)",
            fields("style_id! name is_character based_on next is_default quick_format para_props run_props run_patch", json!({
                "style_id": typed("string", "e.g. Quote"),
                "is_character": typed("boolean", "Character style instead of a paragraph style"),
                "based_on": typed("string", "style_id to inherit from"),
                "next": typed("string", "style_id of the paragraph after"),
                "is_default": { "type": "boolean" },
                "quick_format": typed("boolean", "Show in the style gallery"),
                "para_props": fields("align spacing indent keep_next keep_lines page_break_before heading_level", json!({ "align": string, "heading_level": { "type": "integer" } })),
                "run_props": fields(&format!("{RUN} shading"), Value::Null),
                "run_patch": fields(RUN_PATCH, Value::Null)
            })),
            json!({ "style_id": "Quote", "run_patch": { "italic": true } }),
        ),
        edit(
            "doc_defaults",
            "document",
            "Set the default font, size, color, spacing and alignment of the document",
            fields("font east_asia_font font_size_half_pt color spacing align", json!({ "align": string })),
            json!({ "font": "Calibri", "font_size_half_pt": 22 }),
        ),
        edit("properties_set", "document", "Set document properties; clear_* removes one and wins over a value", fields(&names, props), json!({ "title": "Annual report", "creator": "Kim" })),
        edit("track_revisions_set", "document", "Turn tracking of future edits in the saved document on or off", fields("enabled!", Value::Null), json!({ "enabled": true })),
        edit(
            "protection_set",
            "document",
            "Protect the document without a password, or clear its protection; replacing one needs force_unprotect",
            fields("kind clear enforced formatting", json!({
                "kind": choice(&["none", "read_only", "comments", "tracked_changes", "forms"]),
                "clear": { "type": "boolean" }
            })),
            json!({ "kind": "read_only" }),
        ),
    ]
}

/// Edits of the package below the document model.
fn raw_specs() -> Vec<OpSpec> {
    let part = |text: &str| typed("string", text);
    let mut specs = vec![
        edit(
            "add_part",
            "raw",
            "Add a part and the relationship of parent_part to it, whose rel_id is in added_parts; a later raw_set writes it with attr_value_from_op",
            fields("parent_part! part_path! content_type! rel_type! bytes_base64!", json!({
                "parent_part": part("Part that refers to it, e.g. word/document.xml; empty for the package"),
                "part_path": part("Name in the package, e.g. word/media/logo.png"),
                "content_type": part("e.g. image/png"),
                "rel_type": part("Relationship type URI"),
                "bytes_base64": part("Content as base64")
            })),
            Value::Null,
        ),
        edit(
            "raw_set",
            "raw",
            "Change the one element xpath selects in the XML of a part. set_attr takes attr_name and either attr_value or attr_value_from_op, the actions that insert take xml_fragment",
            fields("part_path! xpath! action! xml_fragment attr_name attr_value attr_value_from_op", json!({
                "part_path": part("Name in the package, e.g. word/document.xml"),
                "xpath": part(XPATH),
                "action": choice(&["append", "prepend", "insert_before", "insert_after", "replace", "remove", "set_attr"]),
                "xml_fragment": part("One or more elements"),
                "attr_name": part("e.g. r:embed"),
                "attr_value": { "type": "string" },
                "attr_value_from_op": { "type": "integer", "minimum": 0, "description": "0-based index in ops of the add_part whose rel_id is the value" }
            })),
            Value::Null,
        ),
    ];
    // A picture of the document shown from a new file.
    let request = json!({ "path": "report.docx", "ops": [
        { "op": "add_part", "params": {
            "parent_part": "word/document.xml",
            "part_path": "word/media/logo.png",
            "content_type": "image/png",
            "rel_type": "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image",
            "bytes_base64": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
        } },
        { "op": "raw_set", "params": {
            "part_path": "word/document.xml",
            "xpath": "(//a:blip)[1]",
            "action": "set_attr",
            "attr_name": "r:embed",
            "attr_value_from_op": 0
        } }
    ] });
    for spec in &mut specs {
        spec.full_request_example = request.clone();
    }
    specs
}

/// The edits that are the only item of their request.
fn standalone_specs() -> Vec<OpSpec> {
    let alone = |op: &str, summary: &str, root: Value, params: Value, example: Value| {
        OpSpec::new(
            op,
            "files",
            summary,
            OpMode::StandaloneEdit,
            root,
            params,
            example,
        )
    };
    let flag = |text: &str| typed("boolean", text);
    let copy = typed("string", "New file, not one of the inputs");
    let record = json!({ "type": "object", "additionalProperties": { "anyOf": [
        { "type": "string" }, { "type": "number" }, { "type": "boolean" }, { "type": "null" }
    ] } });
    vec![
        alone(
            "compare",
            "Save new_path to output_path with its differences from old_path as tracked changes by author; skipped_table_paths lists changed tables saved without them",
            fields("output_path! author strip_signatures force_unprotect", json!({ "output_path": copy })),
            fields("old_path! new_path!", json!({ "old_path": typed("string", "Original document"), "new_path": typed("string", "Revised document") })),
            json!({ "output_path": "redline.docx", "ops": [{ "op": "compare", "params": { "old_path": "v1.docx", "new_path": "v2.docx" } }] }),
        ),
        alone(
            "sanitize",
            "Save a copy without properties, comments, hidden text and revision save ids and with tracked changes accepted. It needs confirm: true, as the copy cannot be turned back, unless params turn off everything it removes and accept_revisions",
            fields("path! output_path! confirm strip_signatures force_unprotect", json!({ "output_path": copy, "confirm": flag("Must be true if anything is removed or accepted, as by default") })),
            fields(
                "remove_properties remove_thumbnail remove_rsids remove_hidden_text remove_web_hidden remove_comments \
                 accept_revisions remove_custom_xml remove_printer_settings remove_glossary remove_active_x \
                 remove_attached_template remove_embedded_properties clear_property_field_caches",
                json!({
                    "remove_properties": flag("Default true"),
                    "remove_thumbnail": flag("Default false"),
                    "remove_rsids": flag("Revision save ids (default true)"),
                    "remove_hidden_text": flag("Default true"),
                    "remove_web_hidden": flag("Changes the printed document (default false)"),
                    "remove_comments": flag("Default true"),
                    "accept_revisions": flag("Default true"),
                    "remove_custom_xml": flag("Content controls bound to it keep their text (default false)"),
                    "remove_printer_settings": flag("Default false"),
                    "remove_glossary": flag("Building blocks and AutoText (default false)"),
                    "remove_active_x": flag("Default false"),
                    "remove_attached_template": flag("Default false"),
                    "remove_embedded_properties": flag("Properties inside embedded files (default false)"),
                    "clear_property_field_caches": flag("Shown results of AUTHOR, TITLE and like fields (default false)")
                }),
            ),
            json!({ "path": "report.docx", "output_path": "clean.docx", "confirm": true, "ops": [{ "op": "sanitize" }] }),
        ),
        alone(
            "merge",
            "Mail merge: write one document per record of data_path or records (one of the two) into out_dir, filling {{key}} placeholders and merge fields. A .dotm template needs allow_macro_loss",
            fields("path! strip_signatures force_unprotect allow_macro_loss", Value::Null),
            fields("out_dir! data_path records name_field eval_date_utc strict_missing pdf pdf_only markup", json!({
                "out_dir": typed("string", "Directory of the results, created when missing"),
                "data_path": typed("string", "CSV with a header row, or a .json array of objects"),
                "records": list_of(record, "Records given inline"),
                "name_field": typed("string", "Column that names each document (default: 0001, 0002, ...)"),
                "eval_date_utc": typed("string", "Time every DATE field is set to, e.g. 2026-01-31T09:00:00Z"),
                "strict_missing": flag("Refuse a record that lacks a value (default true)"),
                "pdf": flag("Also write each document as a PDF"),
                "pdf_only": flag("Write only the PDFs")
            })),
            json!({ "path": "letter.docx", "ops": [{ "op": "merge", "params": { "out_dir": "letters", "records": [{ "name": "Kim" }] } }] }),
        ),
        alone(
            "index",
            "Add the documents under dir to the local index that search reads",
            fields("dir!", json!({ "dir": typed("string", "Directory to index") })),
            fields("depth", json!({ "depth": { "type": "integer", "minimum": 1, "description": "Levels to scan; 1 is the files of dir alone (default: all)" } })),
            json!({ "dir": "contracts", "ops": [{ "op": "index" }] }),
        ),
        alone(
            "goto",
            "Move the cursor of the docx Studio that has the document open to target. Writes nothing; refused while the user has unsaved edits or is in the middle of an action",
            fields("path!", Value::Null),
            fields("target!", Value::Null),
            json!({ "path": "report.docx", "ops": [{ "op": "goto", "params": { "target": "/body/p[2]" } }] }),
        ),
    ]
}

/// Every operation of `docx_inspect` and `docx_edit`.
pub fn catalog() -> OpCatalog {
    let specs = [
        read_specs(),
        paragraph_specs(),
        table_specs(),
        object_specs(),
        reference_specs(),
        layout_specs(),
        document_specs(),
        raw_specs(),
        standalone_specs(),
    ];
    OpCatalog::new("docx", specs.concat())
}
