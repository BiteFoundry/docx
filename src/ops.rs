//! The single read/write path shared by the CLI, TUI, MCP and HTTP interfaces.

use std::{
    collections::BTreeMap,
    fmt, fs,
    path::{Component, Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use bitefoundry_docx::{
    BodyBlock, BorderSpec, CellBorders, CellVAlign, CommentItem, CompareOutcome, DocDiff, DocEdit,
    DocOutline, DocStats, DocTarget, DocxDocument, EditOptions, EditOutcome, FillOutcome,
    GetContent, HeaderFooterAction, HeaderFooterKind, HeaderFooterSlot, InlineSegment, ListKind,
    ListSpec, NoteItem, NoteKind, PageNumberStyle, ParagraphAlign, ParagraphIndent,
    ParagraphSpacing, PropChange, RevisionItem, StyledRunInput, TableData, VertAlign,
};
use bitefoundry_runtime::{canonicalize_existing_ancestor, strip_verbatim_prefix};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::pdf::{self, PdfExportOutcome};

/// Target read by `get` when none is given.
pub const DEFAULT_TARGET: &str = "/body";

#[derive(Debug, Serialize)]
pub struct FillResult {
    pub output: String,
    #[serde(flatten)]
    pub outcome: FillOutcome,
}

#[derive(Debug, Serialize)]
pub struct NewResult {
    pub output: String,
}

#[derive(Debug, Serialize)]
pub struct EditResult {
    pub output: String,
    #[serde(flatten)]
    pub outcome: EditOutcome,
}

#[derive(Debug, Serialize)]
pub struct CompareResult {
    pub output: String,
    #[serde(flatten)]
    pub outcome: CompareOutcome,
}

/// One paragraph's replacement text, run style and paragraph properties, as sent by `docx set`,
/// MCP and HTTP.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SetParagraphParams {
    /// `/body/p[N]` or `/body/tbl[T]/tr[R]/tc[C]/p[P]`
    pub target: String,
    /// New text as one styled run. Without it only the paragraph properties and list change, and
    /// the existing runs stay as they are.
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub font: Option<String>,
    #[serde(default)]
    pub size_pt: Option<f32>,
    /// `RRGGBB`
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub italic: bool,
    #[serde(default)]
    pub underline: bool,
    #[serde(default)]
    pub strike: bool,
    /// URL or `#bookmark` the new text links to.
    #[serde(default)]
    pub hyperlink: Option<String>,
    #[serde(default)]
    pub align: Option<ParagraphAlign>,
    #[serde(default)]
    pub page_break_before: Option<bool>,
    /// `bullet`, `decimal` or `ganada` puts the paragraph in a list; `none` takes it out.
    #[serde(default)]
    pub list: Option<String>,
    /// 0-based nesting level inside `list`.
    #[serde(default)]
    pub list_level: Option<u8>,
    /// Existing list (`num_id` of another list paragraph) to continue instead of starting a new one.
    #[serde(default)]
    pub list_num_id: Option<i32>,
    /// Highlight color name, e.g. `yellow`, `green`, `cyan`, `magenta`
    #[serde(default)]
    pub highlight: Option<String>,
    #[serde(default)]
    pub vert_align: Option<VertAlign>,
    #[serde(default)]
    pub space_before_pt: Option<f32>,
    #[serde(default)]
    pub space_after_pt: Option<f32>,
    /// Line spacing as a multiple of single spacing, e.g. `1.5`
    #[serde(default)]
    pub line_spacing: Option<f32>,
    #[serde(default)]
    pub indent_left_pt: Option<f32>,
    /// Record the edit as a tracked change even when the paragraph has none yet.
    #[serde(default)]
    pub track_changes: bool,
    /// Author recorded on tracked changes; defaults to [`default_author`].
    #[serde(default)]
    pub author: Option<String>,
    /// Remove digital signatures instead of refusing to edit a signed document.
    #[serde(default)]
    pub strip_signatures: bool,
}

/// `value * scale`, rounded, when `value` is inside `min..=max`.
fn scaled(value: Option<f32>, name: &str, min: f32, max: f32, scale: f32) -> Result<Option<f32>> {
    match value {
        Some(v) if (min..=max).contains(&v) => Ok(Some((v * scale).round())),
        Some(v) => bail!("{name} {v} is outside {min}..={max}"),
        None => Ok(None),
    }
}

/// OS login name used as the tracked-change author when none is given.
pub fn default_author() -> String {
    ["USERNAME", "USER"]
        .iter()
        .find_map(|key| std::env::var(key).ok().filter(|name| !name.is_empty()))
        .unwrap_or_else(|| "user".to_string())
}

/// Path as shown to users, without the Windows `\\?\` prefix that `--root` resolution adds.
fn shown(path: &Path) -> String {
    strip_verbatim_prefix(&path.display().to_string()).into_owned()
}

pub fn open(path: &Path) -> Result<DocxDocument> {
    DocxDocument::open(path).with_context(|| format!("cannot open {}", shown(path)))
}

pub fn outline(path: &Path) -> Result<DocOutline> {
    Ok(open(path)?.outline().clone())
}

/// Reads one semantic target (`/body`, `/body/p[2]`, `/body/tbl[1]/tr[1]/tc[2]`, ...).
pub fn get(path: &Path, target: Option<&str>) -> Result<GetContent> {
    let doc = open(path)?;
    let target = DocTarget::parse(target.unwrap_or(DEFAULT_TARGET))?;
    Ok(doc.get(&target)?)
}

/// Paragraph, word, character, Hangul and table counts.
pub fn stats(path: &Path) -> Result<DocStats> {
    Ok(open(path)?.stats())
}

pub fn revisions(path: &Path) -> Result<Vec<RevisionItem>> {
    Ok(open(path)?.revisions().to_vec())
}

pub fn comments(path: &Path) -> Result<Vec<CommentItem>> {
    Ok(open(path)?.comments().to_vec())
}

/// `get` as compact Markdown annotated with target paths, tracked changes and comments.
pub fn get_annotated_markdown(path: &Path, target: Option<&str>) -> Result<String> {
    let target = DocTarget::parse(target.unwrap_or(DEFAULT_TARGET))?;
    Ok(open(path)?.to_annotated_markdown(&target)?)
}

/// Paragraphs and table cells inserted, deleted or modified from `old_path` to `new_path`.
pub fn diff(old_path: &Path, new_path: &Path) -> Result<DocDiff> {
    Ok(open(old_path)?.diff(&open(new_path)?))
}

/// Writes `new_path` to `output` with its differences from `old_path` as tracked changes. The
/// engine refuses an `output` that is either input.
pub fn compare(
    old_path: &Path,
    new_path: &Path,
    output: &Path,
    author: Option<String>,
    strip_signatures: bool,
) -> Result<CompareResult> {
    let opts = EditOptions {
        author: author.unwrap_or_else(default_author),
        strip_signatures,
        ..EditOptions::default()
    };
    let outcome = open(old_path)?.compare_save(&open(new_path)?, output, &opts)?;
    Ok(CompareResult {
        output: shown(output),
        outcome,
    })
}

/// `clear` removes the property, a value sets it, neither leaves it as it is.
fn prop_change<T>(value: Option<T>, clear: bool) -> PropChange<T> {
    match value {
        _ if clear => PropChange::Clear,
        Some(v) => PropChange::Set(v),
        None => PropChange::Keep,
    }
}

/// `value`, or an error naming the field this action cannot work without.
fn need<T>(value: Option<T>, name: &str) -> Result<T> {
    value.with_context(|| format!("this action needs {name}"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevisionAction {
    Accept,
    Reject,
    AcceptAll,
    RejectAll,
}

/// One tracked-change review, as sent by `docx revisions`, MCP and HTTP.
#[derive(Debug, Clone, Deserialize)]
pub struct ReviewRevisionsParams {
    pub action: RevisionAction,
    /// Revision to `accept` or `reject`, as listed by `revisions list`.
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    /// Remove digital signatures instead of refusing to edit a signed document.
    #[serde(default)]
    pub strip_signatures: bool,
}

/// Accepts or rejects one tracked change, or all of them, and saves to `output` (default: in
/// place).
pub fn review_revisions(
    path: &Path,
    output: Option<&Path>,
    params: ReviewRevisionsParams,
) -> Result<EditResult> {
    let edit = match params.action {
        RevisionAction::Accept => DocEdit::AcceptRevision {
            id: need(params.id, "id")?,
        },
        RevisionAction::Reject => DocEdit::RejectRevision {
            id: need(params.id, "id")?,
        },
        RevisionAction::AcceptAll => DocEdit::AcceptAllRevisions,
        RevisionAction::RejectAll => DocEdit::RejectAllRevisions,
    };
    save_edit(
        path,
        output,
        vec![edit],
        params.author,
        params.strip_signatures,
        false,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommentAction {
    Add,
    Reply,
    Resolve,
    Delete,
}

/// One comment edit, as sent by `docx comments`, MCP and HTTP.
#[derive(Debug, Clone, Deserialize)]
pub struct CommentEditParams {
    pub action: CommentAction,
    /// `add`: paragraph the comment starts in.
    #[serde(default)]
    pub target: Option<String>,
    /// `add` / `reply`: comment text.
    #[serde(default)]
    pub text: Option<String>,
    /// `add`: 0-based character where the commented range starts (default: paragraph start).
    #[serde(default)]
    pub start_char: Option<usize>,
    /// `add`: paragraph the commented range ends in (default: `target`).
    #[serde(default)]
    pub end_target: Option<String>,
    /// `add`: character the commented range ends before (default: paragraph end).
    #[serde(default)]
    pub end_char: Option<usize>,
    /// `reply`: comment to reply to.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// `resolve` / `delete`: comment to change.
    #[serde(default)]
    pub id: Option<String>,
    /// `resolve`: `false` reopens the comment (default: `true`).
    #[serde(default)]
    pub resolved: Option<bool>,
    /// Comment author; defaults to [`default_author`].
    #[serde(default)]
    pub author: Option<String>,
    /// Remove digital signatures instead of refusing to edit a signed document.
    #[serde(default)]
    pub strip_signatures: bool,
}

/// Adds, replies to, resolves or deletes one comment and saves to `output` (default: in place).
pub fn edit_comments(
    path: &Path,
    output: Option<&Path>,
    params: CommentEditParams,
) -> Result<EditResult> {
    let edit = match params.action {
        CommentAction::Add => DocEdit::AddComment {
            start_path: need(after_path(params.target.as_deref())?, "target")?,
            start_char: params.start_char,
            end_path: after_path(params.end_target.as_deref())?,
            end_char: params.end_char,
            text: need(params.text, "text")?,
        },
        CommentAction::Reply => DocEdit::ReplyComment {
            parent_id: need(params.parent_id, "parent_id")?,
            text: need(params.text, "text")?,
        },
        CommentAction::Resolve => DocEdit::ResolveComment {
            id: need(params.id, "id")?,
            resolved: params.resolved.unwrap_or(true),
        },
        CommentAction::Delete => DocEdit::DeleteComment {
            id: need(params.id, "id")?,
        },
    };
    save_edit(
        path,
        output,
        vec![edit],
        params.author,
        params.strip_signatures,
        false,
    )
}

/// Replaces `{{key}}` placeholders and writes the result to `output`. The engine refuses an
/// `output` that is the template itself and writes nothing when any token cannot be filled.
pub fn fill(path: &Path, output: &Path, vars: &BTreeMap<String, String>) -> Result<FillResult> {
    let outcome = open(path)?.fill_save(output, vars)?;
    Ok(FillResult {
        output: shown(output),
        outcome,
    })
}

/// Writes a blank document to `output`. An existing file is never replaced.
pub fn create_new(output: &Path) -> Result<NewResult> {
    if output.exists() {
        bail!("{} already exists", shown(output));
    }
    DocxDocument::create_blank()?.apply_edits_save(output, &[], &EditOptions::default())?;
    Ok(NewResult {
        output: shown(output),
    })
}

/// Replaces one paragraph's text with a single styled run, or with no `text` changes only its
/// paragraph properties and list membership, and saves to `output` (default: in place).
/// Paragraphs that already carry tracked changes, and every paragraph with `track_changes`,
/// record the edit as a tracked change.
pub fn set_paragraph(
    path: &Path,
    output: Option<&Path>,
    params: SetParagraphParams,
) -> Result<EditResult> {
    let target = DocTarget::parse(&params.target)?;
    if !matches!(
        target,
        DocTarget::Paragraph(_) | DocTarget::CellParagraph { .. }
    ) {
        bail!(
            "{} is not a paragraph; use /body/p[N] or /body/tbl[T]/tr[R]/tc[C]/p[P]",
            params.target
        );
    }
    let font_size_half_pt = match params.size_pt {
        Some(pt) if (1.0..=1600.0).contains(&pt) => Some((pt * 2.0).round() as u16),
        Some(pt) => bail!("font size {pt} is outside 1..=1600 pt"),
        None => None,
    };
    let twips = |value, name, min, max| scaled(value, name, min, max, 20.0);
    let before = twips(params.space_before_pt, "space before (pt)", 0.0, 1584.0)?;
    let after = twips(params.space_after_pt, "space after (pt)", 0.0, 1584.0)?;
    let line = scaled(params.line_spacing, "line spacing", 0.5, 10.0, 240.0)?;
    let left = twips(params.indent_left_pt, "left indent (pt)", -720.0, 720.0)?;
    let spacing =
        (before.is_some() || after.is_some() || line.is_some()).then(|| ParagraphSpacing {
            before_twips: before.map(|v| v as u32),
            after_twips: after.map(|v| v as u32),
            line: line.map(|v| v as u32),
            line_rule: line.map(|_| "auto".to_string()),
        });
    let indent = left.map(|v| ParagraphIndent {
        left_twips: Some(v as i32),
        ..ParagraphIndent::default()
    });
    let path_string = target.to_path_string();
    let (align, page_break_before) = (params.align, params.page_break_before);
    let styles_run = params.bold
        || params.italic
        || params.underline
        || params.strike
        || font_size_half_pt.is_some()
        || params.vert_align.is_some()
        || [
            &params.font,
            &params.color,
            &params.highlight,
            &params.hyperlink,
        ]
        .iter()
        .any(|v| v.is_some());
    let mut edits = Vec::new();
    match params.text {
        Some(text) => edits.push(DocEdit::SetParagraph {
            path: path_string.clone(),
            edit_hyperlinks: params.hyperlink.is_some(),
            runs: vec![StyledRunInput {
                text,
                bold: params.bold,
                italic: params.italic,
                underline: params.underline,
                strike: params.strike,
                font: params.font,
                font_size_half_pt,
                color: params.color,
                highlight: params.highlight,
                vert_align: params.vert_align,
                hyperlink: params.hyperlink,
            }],
            align,
            spacing,
            indent,
            page_break_before,
            preserve_base_style: false,
        }),
        None if styles_run => bail!("font, color and other text formatting need text"),
        None if align.is_some()
            || spacing.is_some()
            || indent.is_some()
            || page_break_before.is_some() =>
        {
            edits.push(DocEdit::SetParagraphProps {
                path: path_string.clone(),
                align,
                spacing,
                indent,
                page_break_before,
            })
        }
        None => {}
    }
    let list = match params.list.as_deref() {
        Some("none") => Some(None),
        Some(kind) => Some(Some(ListSpec {
            kind: serde_json::from_value::<ListKind>(kind.into())
                .context("list must be bullet, decimal, ganada or none")?,
            level: params.list_level.unwrap_or(0),
            num_id: params.list_num_id,
        })),
        None if params.list_level.is_some() || params.list_num_id.is_some() => {
            bail!("list_level and list_num_id need list")
        }
        None => None,
    };
    if let Some(list) = list {
        edits.push(DocEdit::SetParagraphList {
            path: path_string,
            list,
        });
    }
    if edits.is_empty() {
        bail!("nothing to set: pass text, a paragraph property or list");
    }
    save_edit(
        path,
        output,
        edits,
        params.author,
        params.strip_signatures,
        params.track_changes,
    )
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableEditAction {
    #[default]
    InsertTable,
    AddRow,
    DeleteRow,
    AddCol,
    DeleteCol,
    StyleCell,
    Merge,
    Split,
}

/// One table edit, as sent by `docx table`, MCP and HTTP. Row and column numbers are 1-based.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TableEditParams {
    pub action: TableEditAction,
    /// `/body/tbl[T]` to change; every action except `insert_table` needs it (`style_cell`
    /// takes the cell here when `cell_path` is not given).
    #[serde(default)]
    pub target: Option<String>,
    /// `style_cell`: `/body/tbl[T]/tr[R]/tc[C]` to style.
    #[serde(default)]
    pub cell_path: Option<String>,
    /// `style_cell`: fill color as `RRGGBB`.
    #[serde(default)]
    pub shading: Option<String>,
    #[serde(default)]
    pub clear_shading: bool,
    #[serde(default)]
    pub v_align: Option<CellVAlign>,
    #[serde(default)]
    pub clear_v_align: bool,
    /// `style_cell`: color (`RRGGBB` or `auto`) of the cell's four borders.
    #[serde(default)]
    pub border_color: Option<String>,
    /// `style_cell`: style of the cell's four borders, e.g. `single`, `double`, `dashed`, `none`.
    #[serde(default)]
    pub border_style: Option<String>,
    /// `merge`: first and last row and column of the region to merge.
    #[serde(default)]
    pub start_row: Option<usize>,
    #[serde(default)]
    pub start_col: Option<usize>,
    #[serde(default)]
    pub end_row: Option<usize>,
    #[serde(default)]
    pub end_col: Option<usize>,
    /// `split`: a row and column inside the merged cell to split.
    #[serde(default)]
    pub row: Option<usize>,
    #[serde(default)]
    pub col: Option<usize>,
    /// `insert_table`: block to insert after; the table goes to the start of the body without it.
    #[serde(default)]
    pub after: Option<String>,
    #[serde(default)]
    pub rows: Option<usize>,
    #[serde(default)]
    pub cols: Option<usize>,
    /// Where `add_row` / `add_col` insert (default: at the end); the row or column that
    /// `delete_row` / `delete_col` remove.
    #[serde(default)]
    pub at: Option<usize>,
    /// `add_row`: text of the new row's cells, left to right.
    #[serde(default)]
    pub cells: Vec<String>,
    /// Author recorded on tracked changes; defaults to [`default_author`].
    #[serde(default)]
    pub author: Option<String>,
    /// Remove digital signatures instead of refusing to edit a signed document.
    #[serde(default)]
    pub strip_signatures: bool,
}

/// One image insertion, as sent by `docx image`, MCP and HTTP.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct InsertImageParams {
    /// Block to insert after; the image goes to the start of the body without it.
    #[serde(default)]
    pub after: Option<String>,
    /// Displayed width; the height follows the image's aspect ratio.
    #[serde(default)]
    pub width_mm: Option<f64>,
    /// Name stored as the picture's alternative text; defaults to the image file name.
    #[serde(default)]
    pub alt_name: Option<String>,
    /// Author recorded on tracked changes; defaults to [`default_author`].
    #[serde(default)]
    pub author: Option<String>,
    /// Remove digital signatures instead of refusing to edit a signed document.
    #[serde(default)]
    pub strip_signatures: bool,
}

fn after_path(after: Option<&str>) -> Result<Option<String>> {
    Ok(match after {
        Some(raw) => Some(DocTarget::parse(raw)?.to_path_string()),
        None => None,
    })
}

fn save_edit(
    path: &Path,
    output: Option<&Path>,
    edits: Vec<DocEdit>,
    author: Option<String>,
    strip_signatures: bool,
    track_all_changes: bool,
) -> Result<EditResult> {
    let opts = EditOptions {
        author: author.unwrap_or_else(default_author),
        timestamp_utc: None,
        strip_signatures,
        track_all_changes,
    };
    let output = output.unwrap_or(path);
    let outcome = open(path)?.apply_edits_save(output, &edits, &opts)?;
    Ok(EditResult {
        output: shown(output),
        outcome,
    })
}

/// Inserts a table, adds / deletes one row or column, styles one cell, or merges / splits cells
/// of an existing table, and saves to `output` (default: in place).
pub fn table_edit(
    path: &Path,
    output: Option<&Path>,
    params: TableEditParams,
) -> Result<EditResult> {
    let table_path = || -> Result<String> {
        let Some(raw) = params.target.as_deref() else {
            bail!("this table action needs a target table such as /body/tbl[1]");
        };
        let target = DocTarget::parse(raw)?;
        if !matches!(target, DocTarget::Table { .. }) {
            bail!("{raw} is not a table; use /body/tbl[T]");
        }
        Ok(target.to_path_string())
    };
    let count = |value: Option<usize>, name: &str| match value {
        Some(n) if n >= 1 => Ok(n),
        Some(_) => bail!("{name} must be 1 or more"),
        None => bail!("this table action needs {name}"),
    };
    let position = match params.at {
        Some(0) => bail!("row and column numbers start at 1"),
        at => at,
    };
    let edit = match params.action {
        TableEditAction::InsertTable => DocEdit::InsertTable {
            after_path: after_path(params.after.as_deref())?,
            rows: count(params.rows, "rows")?,
            cols: count(params.cols, "cols")?,
        },
        TableEditAction::AddRow => DocEdit::TableAddRow {
            table_path: table_path()?,
            at_row: position,
            cells: params.cells,
        },
        TableEditAction::DeleteRow => DocEdit::TableDeleteRow {
            table_path: table_path()?,
            row: count(position, "the row number")?,
        },
        TableEditAction::AddCol => DocEdit::TableAddCol {
            table_path: table_path()?,
            at_col: position,
        },
        TableEditAction::DeleteCol => DocEdit::TableDeleteCol {
            table_path: table_path()?,
            col: count(position, "the column number")?,
        },
        TableEditAction::StyleCell => {
            let cell = params.cell_path.as_deref().or(params.target.as_deref());
            let edge =
                (params.border_color.is_some() || params.border_style.is_some()).then(|| {
                    BorderSpec {
                        style: params.border_style.unwrap_or_else(|| "single".to_string()),
                        size_eighths_pt: Some(4),
                        color: params.border_color,
                    }
                });
            DocEdit::TableStyleCell {
                cell_path: need(after_path(cell)?, "cell_path")?,
                shading: prop_change(params.shading, params.clear_shading),
                v_align: prop_change(params.v_align, params.clear_v_align),
                borders: edge.map(|edge| {
                    Box::new(CellBorders {
                        top: Some(edge.clone()),
                        bottom: Some(edge.clone()),
                        left: Some(edge.clone()),
                        right: Some(edge),
                        ..CellBorders::default()
                    })
                }),
            }
        }
        TableEditAction::Merge => DocEdit::TableMergeCells {
            table_path: table_path()?,
            start_row: need(params.start_row, "start_row")?,
            start_col: need(params.start_col, "start_col")?,
            end_row: need(params.end_row, "end_row")?,
            end_col: need(params.end_col, "end_col")?,
        },
        TableEditAction::Split => DocEdit::TableSplitCell {
            table_path: table_path()?,
            row: need(params.row, "row")?,
            col: need(params.col, "col")?,
        },
    };
    save_edit(
        path,
        output,
        vec![edit],
        params.author,
        params.strip_signatures,
        false,
    )
}

/// Inserts the image file at `image_path` as an inline picture and saves to `output` (default:
/// in place).
pub fn insert_image(
    path: &Path,
    image_path: &Path,
    output: Option<&Path>,
    params: InsertImageParams,
) -> Result<EditResult> {
    let after_path = after_path(params.after.as_deref())?;
    let width_emu = match params.width_mm {
        Some(mm) if mm.is_finite() && mm > 0.0 && mm <= 500.0 => {
            Some((mm * 36_000.0).round() as u64)
        }
        Some(mm) => bail!("image width {mm} mm is outside 0..=500 mm"),
        None => None,
    };
    let image_bytes =
        fs::read(image_path).with_context(|| format!("cannot read {}", shown(image_path)))?;
    let extension = image_path.extension().and_then(|e| e.to_str());
    let file_name = image_path.file_name().and_then(|n| n.to_str());
    let edit = DocEdit::InsertImage {
        after_path,
        image_bytes,
        extension: extension.unwrap_or_default().to_lowercase(),
        width_emu,
        height_emu: None,
        alt_name: params.alt_name.or(file_name.map(str::to_string)),
    };
    save_edit(
        path,
        output,
        vec![edit],
        params.author,
        params.strip_signatures,
        false,
    )
}

/// Writes the document at `path` as a PDF to `output`. A signed document exports like any
/// other: it is only read.
pub fn export_pdf(path: &Path, output: &Path) -> Result<PdfExportOutcome> {
    let mut outcome = pdf::export_docx_to_pdf(&open(path)?, Some(path), output)?;
    outcome.output = shown(output);
    Ok(outcome)
}

/// Paper, margins and page numbering of one section, as sent by `docx page-setup`, MCP and HTTP.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PageSetupParams {
    /// 0-based section; the last one without it.
    pub section_index: Option<usize>,
    /// `a4`, `letter`, `a5` or `legal`
    pub paper: Option<String>,
    pub landscape: Option<bool>,
    pub margin_top_mm: Option<f32>,
    pub margin_bottom_mm: Option<f32>,
    pub margin_left_mm: Option<f32>,
    pub margin_right_mm: Option<f32>,
    pub margin_header_mm: Option<f32>,
    pub margin_footer_mm: Option<f32>,
    pub margin_gutter_mm: Option<f32>,
    pub different_first_page: Option<bool>,
    pub page_num_start: Option<u32>,
    pub clear_page_num_start: bool,
    /// `decimal`, `lowerRoman`, `upperRoman`, `lowerLetter` or `upperLetter`
    pub page_num_fmt: Option<String>,
    pub clear_page_num_fmt: bool,
    pub author: Option<String>,
    /// Remove digital signatures instead of refusing to edit a signed document.
    pub strip_signatures: bool,
}

/// Millimetres as twips. Only the top and bottom margin may be negative.
fn mm_twips(mm: Option<f32>, name: &str, signed: bool) -> Result<Option<i32>> {
    match mm {
        Some(v) if v.is_finite() && (signed || v >= 0.0) => {
            Ok(Some((v * 1440.0 / 25.4).round() as i32))
        }
        Some(v) => bail!("{name} margin {v} mm is not a length"),
        None => Ok(None),
    }
}

/// Changes the paper, margins or page numbering of one section and saves to `output` (default:
/// in place).
pub fn page_setup(
    path: &Path,
    output: Option<&Path>,
    params: PageSetupParams,
) -> Result<EditResult> {
    let portrait = match params.paper.as_deref() {
        Some("a4") => Some((11906, 16838)),
        Some("letter") => Some((12240, 15840)),
        Some("a5") => Some((8391, 11906)),
        Some("legal") => Some((12240, 20160)),
        Some(other) => bail!("paper {other:?} is not a4, letter, a5 or legal"),
        None => None,
    };
    // A named paper comes upright; the engine turns the paper it finds in the file itself.
    let turned = params.landscape == Some(true);
    let size = portrait.map(|(w, h)| if turned { (h, w) } else { (w, h) });
    let unsigned = |mm, name| Ok::<_, anyhow::Error>(mm_twips(mm, name, false)?.map(|v| v as u32));
    let edit = DocEdit::SetPageSetup {
        section_index: params.section_index,
        width_twips: size.map(|s| s.0),
        height_twips: size.map(|s| s.1),
        landscape: params.landscape,
        margin_top_twips: mm_twips(params.margin_top_mm, "top", true)?,
        margin_bottom_twips: mm_twips(params.margin_bottom_mm, "bottom", true)?,
        margin_left_twips: unsigned(params.margin_left_mm, "left")?,
        margin_right_twips: unsigned(params.margin_right_mm, "right")?,
        margin_header_twips: unsigned(params.margin_header_mm, "header")?,
        margin_footer_twips: unsigned(params.margin_footer_mm, "footer")?,
        margin_gutter_twips: unsigned(params.margin_gutter_mm, "gutter")?,
        different_first_page: params.different_first_page,
        page_num_start: prop_change(params.page_num_start, params.clear_page_num_start),
        page_num_fmt: prop_change(params.page_num_fmt, params.clear_page_num_fmt),
    };
    let (author, strip) = (params.author, params.strip_signatures);
    save_edit(path, output, vec![edit], author, strip, false)
}

/// One header or footer change, as sent by `docx header`, `docx footer`, MCP and HTTP: exactly
/// one of `text` / `page_numbers`, `clear` and `inherit`.
#[derive(Debug, Clone, Deserialize)]
pub struct HeaderFooterParams {
    /// 0-based section; the last one without it.
    #[serde(default)]
    pub section_index: Option<usize>,
    pub kind: HeaderFooterKind,
    #[serde(default)]
    pub slot: HeaderFooterSlot,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub align: Option<ParagraphAlign>,
    #[serde(default)]
    pub page_numbers: Option<PageNumberStyle>,
    /// Leave the slot blank.
    #[serde(default)]
    pub clear: bool,
    /// Show what the section before shows.
    #[serde(default)]
    pub inherit: bool,
    #[serde(default)]
    pub author: Option<String>,
    /// Remove digital signatures instead of refusing to edit a signed document.
    #[serde(default)]
    pub strip_signatures: bool,
}

/// Sets, clears or un-sets one header or footer of a section and saves to `output` (default: in
/// place).
pub fn header_footer(
    path: &Path,
    output: Option<&Path>,
    params: HeaderFooterParams,
) -> Result<EditResult> {
    let sets = params.text.is_some() || params.page_numbers.is_some();
    let action = match (sets, params.clear, params.inherit) {
        (true, false, false) => HeaderFooterAction::Set {
            text_runs: Vec::from_iter(params.text.map(|text| StyledRunInput {
                text,
                ..StyledRunInput::default()
            })),
            align: params.align,
            page_numbers: params.page_numbers,
        },
        (false, true, false) => HeaderFooterAction::Clear,
        (false, false, true) => HeaderFooterAction::Inherit,
        _ => bail!("pass exactly one of text / page_numbers, clear and inherit"),
    };
    let edit = DocEdit::SetHeaderFooter {
        section_index: params.section_index,
        kind: params.kind,
        slot: params.slot,
        action,
    };
    let (author, strip) = (params.author, params.strip_signatures);
    save_edit(path, output, vec![edit], author, strip, false)
}

/// Footnotes and endnotes with their marks, text and the paragraph each is referred to from.
pub fn notes_list(path: &Path) -> Result<Vec<NoteItem>> {
    Ok(open(path)?.notes().to_vec())
}

fn footnote() -> NoteKind {
    NoteKind::Footnote
}

/// One footnote or endnote edit, as sent by `docx notes`, MCP and HTTP.
#[derive(Debug, Clone, Deserialize)]
pub struct NoteEditParams {
    /// `add`, `edit` or `delete`
    pub action: String,
    #[serde(default = "footnote")]
    pub kind: NoteKind,
    /// `add`: paragraph the note is referred to from.
    #[serde(default)]
    pub target: Option<String>,
    /// `add`: 0-based character the reference goes before (default: paragraph end).
    #[serde(default)]
    pub at_char: Option<usize>,
    /// `edit` / `delete`: note to change, as listed by `notes list`.
    #[serde(default)]
    pub id: Option<i32>,
    /// `add` / `edit`: note text.
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    /// Remove digital signatures instead of refusing to edit a signed document.
    #[serde(default)]
    pub strip_signatures: bool,
}

/// Adds, rewrites or deletes one footnote or endnote and saves to `output` (default: in place).
pub fn notes_edit(
    path: &Path,
    output: Option<&Path>,
    params: NoteEditParams,
) -> Result<EditResult> {
    let kind = params.kind;
    let edit = match params.action.as_str() {
        "add" => DocEdit::AddNote {
            kind,
            path: need(after_path(params.target.as_deref())?, "target")?,
            at_char: params.at_char,
            text: need(params.text, "text")?,
        },
        "edit" => DocEdit::EditNote {
            kind,
            id: need(params.id, "id")?,
            text: need(params.text, "text")?,
        },
        "delete" => DocEdit::DeleteNote {
            kind,
            id: need(params.id, "id")?,
        },
        other => bail!("action {other:?} is not add, edit or delete"),
    };
    let (author, strip) = (params.author, params.strip_signatures);
    save_edit(path, output, vec![edit], author, strip, false)
}

/// One image resize, as sent by `docx image resize`, MCP and HTTP.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ResizeImageParams {
    /// Paragraph that holds the image.
    pub target: String,
    /// 0-based image in that paragraph.
    #[serde(default)]
    pub drawing_index: usize,
    /// New width and height; with only one of them the other keeps the aspect ratio.
    #[serde(default)]
    pub width_mm: Option<f32>,
    #[serde(default)]
    pub height_mm: Option<f32>,
    #[serde(default)]
    pub author: Option<String>,
    /// Remove digital signatures instead of refusing to edit a signed document.
    #[serde(default)]
    pub strip_signatures: bool,
}

/// Resizes one inline image and saves to `output` (default: in place).
pub fn resize_image(
    path: &Path,
    output: Option<&Path>,
    params: ResizeImageParams,
) -> Result<EditResult> {
    let target = DocTarget::parse(&params.target)?;
    let emu = |mm: Option<f32>, name: &str| match mm {
        Some(v) if v.is_finite() && v > 0.0 => Ok(Some((f64::from(v) * 36_000.0).round() as u64)),
        Some(v) => bail!("image {name} {v} mm must be more than 0"),
        None => Ok(None),
    };
    // The side that was not given follows the image's present aspect ratio: `new * other / of`.
    let keep_ratio = |new: u64, width_given: bool| -> Result<u64> {
        let GetContent::Paragraph(p) = open(path)?.get(&target)? else {
            bail!("{} is not a paragraph", params.target);
        };
        let size = p.segments.iter().find_map(|seg| match seg {
            InlineSegment::Image {
                drawing_index,
                width_emu,
                height_emu,
                ..
            } if *drawing_index == params.drawing_index => Some((*width_emu, *height_emu)),
            _ => None,
        });
        let (w, h) = size
            .with_context(|| format!("{} has no image {}", params.target, params.drawing_index))?;
        let (of, other) = if width_given { (w, h) } else { (h, w) };
        let scaled = (u128::from(new) * u128::from(other)).checked_div(u128::from(of));
        let scaled = scaled.context("the image has no size to keep the aspect ratio of")?;
        Ok(u64::try_from(scaled).unwrap_or(u64::MAX))
    };
    let (width, height) = match (
        emu(params.width_mm, "width")?,
        emu(params.height_mm, "height")?,
    ) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, keep_ratio(w, true)?),
        (None, Some(h)) => (keep_ratio(h, false)?, h),
        (None, None) => bail!("pass width_mm, height_mm or both"),
    };
    let edit = DocEdit::ResizeImage {
        path: target.to_path_string(),
        drawing_index: params.drawing_index,
        width_emu: width,
        height_emu: height,
    };
    let (author, strip) = (params.author, params.strip_signatures);
    save_edit(path, output, vec![edit], author, strip, false)
}

/// Reads `--data`: a UTF-8 JSON object whose values are all strings.
pub fn load_vars_file(data_path: &Path) -> Result<BTreeMap<String, String>> {
    let raw = fs::read_to_string(data_path)
        .with_context(|| format!("cannot read {}", shown(data_path)))?;
    let value: Value = serde_json::from_str(&raw)
        .with_context(|| format!("{} is not valid JSON", shown(data_path)))?;
    vars_from_json(&value).with_context(|| shown(data_path))
}

/// Converts `{"key": "value", ...}` (MCP / HTTP / `--data`) into fill variables.
pub fn vars_from_json(value: &Value) -> Result<BTreeMap<String, String>> {
    let Value::Object(map) = value else {
        bail!("fill variables must be a JSON object of strings, got {value}");
    };
    map.iter()
        .map(|(key, v)| match v {
            Value::String(s) => Ok((key.clone(), s.clone())),
            other => bail!("value for {key:?} must be a string, got {other}"),
        })
        .collect()
}

/// Plain-text rendering of `get`: one line per paragraph, one ` | `-joined line per table row.
pub fn content_lines(content: &GetContent) -> Vec<String> {
    let mut lines = Vec::new();
    match content {
        GetContent::Body { blocks } => push_blocks(blocks, &mut lines),
        GetContent::Paragraph(p) => lines.push(p.text.clone()),
        GetContent::Table(t) => push_table(t, &mut lines),
        GetContent::Cell(c) => push_blocks(&c.blocks, &mut lines),
    }
    lines
}

fn push_blocks(blocks: &[BodyBlock], lines: &mut Vec<String>) {
    for block in blocks {
        match block {
            BodyBlock::Paragraph(p) => lines.push(p.text.clone()),
            BodyBlock::Table(t) => push_table(t, lines),
        }
    }
}

fn push_table(table: &TableData, lines: &mut Vec<String>) {
    for row in &table.rows {
        let cells: Vec<String> = row
            .cells
            .iter()
            .map(|cell| {
                let mut inner = Vec::new();
                push_blocks(&cell.blocks, &mut inner);
                inner.join(" ")
            })
            .collect();
        lines.push(cells.join(" | "));
    }
}

/// A client path that resolves outside `--root`.
#[derive(Debug)]
pub struct OutsideRoot(pub String);

impl fmt::Display for OutsideRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "path {:?} is outside --root", self.0)
    }
}

impl std::error::Error for OutsideRoot {}

/// Optional `--root` containment for paths received over MCP and HTTP.
#[derive(Debug, Clone, Default)]
pub struct PathScope {
    root: Option<PathBuf>,
}

impl PathScope {
    pub fn new(root: Option<&Path>) -> Result<Self> {
        let root = root
            .map(|r| {
                fs::canonicalize(r)
                    .with_context(|| format!("--root {} is not accessible", r.display()))
            })
            .transpose()?;
        Ok(Self { root })
    }

    /// Without `--root` the path is used as given. With `--root`, relative paths start at the
    /// root and the resolved path (symlinks followed) must stay inside it.
    pub fn resolve(&self, raw: &str) -> Result<PathBuf, OutsideRoot> {
        let Some(root) = &self.root else {
            return Ok(PathBuf::from(raw));
        };
        let resolved = canonicalize_existing_ancestor(&root.join(raw));
        let escapes = resolved
            .components()
            .any(|c| matches!(c, Component::ParentDir));
        if escapes || !resolved.starts_with(root) {
            return Err(OutsideRoot(raw.to_string()));
        }
        Ok(resolved)
    }
}
