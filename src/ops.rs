//! The single read/write path shared by the CLI, TUI, MCP and HTTP interfaces.

use std::{
    collections::BTreeMap,
    fmt, fs,
    path::{Component, Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use bitefoundry_docx::{
    BodyBlock, CommentItem, DocEdit, DocOutline, DocStats, DocTarget, DocxDocument, EditOptions,
    EditOutcome, FillOutcome, GetContent, ParagraphIndent, ParagraphSpacing, RevisionItem,
    StyledRunInput, TableData, VertAlign,
};
use bitefoundry_runtime::{canonicalize_existing_ancestor, strip_verbatim_prefix};
use serde::{Deserialize, Serialize};
use serde_json::Value;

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

/// One paragraph's replacement text and run style, as sent by `docx set`, MCP and HTTP.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SetParagraphParams {
    /// `/body/p[N]` or `/body/tbl[T]/tr[R]/tc[C]/p[P]`
    pub target: String,
    pub text: String,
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

/// Replaces one paragraph's text with a single styled run and saves to `output` (default: in
/// place). Paragraphs that already carry tracked changes, and every paragraph with
/// `track_changes`, record the edit as a tracked change.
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
    let edit = DocEdit::SetParagraph {
        path: target.to_path_string(),
        runs: vec![StyledRunInput {
            text: params.text,
            bold: params.bold,
            italic: params.italic,
            underline: params.underline,
            strike: false,
            font: params.font,
            font_size_half_pt,
            color: params.color,
            highlight: params.highlight,
            vert_align: params.vert_align,
        }],
        align: None,
        spacing,
        indent,
        preserve_base_style: false,
    };
    save_edit(
        path,
        output,
        edit,
        params.author,
        params.strip_signatures,
        params.track_changes,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableEditAction {
    InsertTable,
    AddRow,
    DeleteRow,
    AddCol,
    DeleteCol,
}

/// One table edit, as sent by `docx table`, MCP and HTTP. Row and column numbers are 1-based.
#[derive(Debug, Clone, Deserialize)]
pub struct TableEditParams {
    pub action: TableEditAction,
    /// `/body/tbl[T]` to change; every action except `insert_table` needs it.
    #[serde(default)]
    pub target: Option<String>,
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
    edit: DocEdit,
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
    let outcome = open(path)?.apply_edits_save(output, &[edit], &opts)?;
    Ok(EditResult {
        output: shown(output),
        outcome,
    })
}

/// Inserts a table, or adds / deletes one row or column of an existing table, and saves to
/// `output` (default: in place).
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
    };
    save_edit(
        path,
        output,
        edit,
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
        edit,
        params.author,
        params.strip_signatures,
        false,
    )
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
