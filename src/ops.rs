//! The single read/write path shared by the CLI, TUI, MCP and HTTP interfaces.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt, fs,
    io::{ErrorKind, Read, Write as _},
    path::{Component, Path, PathBuf},
};

use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
/// What `sanitize` removes: the engine's options, as sent by `docx sanitize`, MCP and HTTP.
pub use bitefoundry_docx::SanitizeOptions as SanitizeParams;
use bitefoundry_docx::{
    AddPart, AddedPart, BodyBlock, BorderSpec, CellBorders, CellMargins, CellVAlign,
    ChartSeriesInput, ChartSummary, CleanMarkdownOptions, ColumnSpec, CommentItem, CompareOutcome,
    DocDefaults, DocDiff, DocEdit, DocOutline, DocStats, DocTarget, DocumentProtection,
    DocxDocument, EditOptions, EditOutcome, FieldItem, FillOutcome, FloatingWrap, GetContent,
    HeaderFooterAction, HeaderFooterKind, HeaderFooterSlot, InlineSegment, InsertChartSpec,
    LineNumbering, ListKind, ListSpec, MarkdownBuildOptions, MarkdownDoc, MarkdownRevisionView,
    MathEquation, NoteItem, NoteKind, PageBorders, PageNumberStyle, PageVerticalAlign,
    ParagraphAlign, ParagraphBorders, ParagraphIndent, ParagraphSpacing, PropChange,
    ProtectionKind, RawAction, RawSet, RawXml, RevisionItem, RowHeight, SanitizeOutcome,
    SdtControl, SdtInsertKind, SdtLock, SdtOption, SdtValue, SectionBreakType, SectionColumns,
    StoryTarget, StyleParaProps, StyleRunPatch, StyleSummary, StyledRunInput, TabStop, TableData,
    TableFormat, TableLook, TableWidth, TextDirection, TextboxItem, TocInfo, ValidationReport,
    VertAlign, WatermarkAction, WatermarkSpec, WrapSide,
};
use bitefoundry_opc::{
    parse_relationships, rels_path_for, resolve_rel_target, xml_attributes, Relationship,
};
use bitefoundry_runtime::{
    canonicalize_existing_ancestor,
    path_scope::{self, strip_trailing_separators},
    strip_verbatim_prefix,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    audit::{self, AuditReport},
    canvas::layout::MarkupView,
    field_refresh, md_import,
    merge_cli::{self, MergeBatchResult, MergeParams},
    pdf::{self, PdfExportOutcome},
    render_png::{self, Preview, PreviewOptions, RenderPagesOutcome},
    toc_update::{self, TocInsertResult, TocUpdateResult},
};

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
pub struct SanitizeResult {
    pub output: String,
    #[serde(flatten)]
    pub outcome: SanitizeOutcome,
}

/// `P` with the protection override, for the params that carry no `force_unprotect` of their own.
#[derive(Debug, Clone, Deserialize)]
pub struct Forced<P> {
    #[serde(flatten)]
    pub params: P,
    #[serde(default)]
    pub force_unprotect: bool,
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

/// Font size in points as the half-points a run stores.
fn half_pt(size_pt: f32) -> Result<u16> {
    if !(1.0..=1600.0).contains(&size_pt) {
        bail!("font size {size_pt} is outside 1..=1600 pt");
    }
    Ok((size_pt * 2.0).round() as u16)
}

/// One run of a paragraph's `runs`: its text and character formatting.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RunInput {
    pub text: String,
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub italic: bool,
    #[serde(default)]
    pub underline: bool,
    #[serde(default)]
    pub strike: bool,
    pub double_strike: Option<bool>,
    pub underline_style: Option<String>,
    pub letter_spacing_twips: Option<i32>,
    pub east_asia_font: Option<String>,
    pub char_style: Option<String>,
    #[serde(default)]
    pub font: Option<String>,
    #[serde(default)]
    pub size_pt: Option<f32>,
    /// `RRGGBB`
    #[serde(default)]
    pub color: Option<String>,
    /// Highlight color name, e.g. `yellow`
    #[serde(default)]
    pub highlight: Option<String>,
    #[serde(default)]
    pub vert_align: Option<VertAlign>,
    /// URL or `#bookmark` the run links to.
    #[serde(default)]
    pub hyperlink: Option<String>,
    /// Background fill of the run as `RRGGBB` (`run_shading` of the single-run fields).
    #[serde(default)]
    pub shading: Option<String>,
    #[serde(default)]
    pub caps: bool,
    #[serde(default)]
    pub small_caps: bool,
}

impl RunInput {
    pub fn into_styled(self) -> Result<StyledRunInput> {
        Ok(StyledRunInput {
            text: self.text,
            bold: self.bold,
            italic: self.italic,
            underline: self.underline,
            strike: self.strike,
            font: self.font,
            font_size_half_pt: self.size_pt.map(half_pt).transpose()?,
            color: self.color,
            highlight: self.highlight,
            vert_align: self.vert_align,
            hyperlink: self.hyperlink,
            shading: self.shading,
            caps: self.caps,
            small_caps: self.small_caps,
            double_strike: self.double_strike,
            underline_style: self.underline_style,
            letter_spacing_twips: self.letter_spacing_twips,
            east_asia_font: self.east_asia_font,
            char_style: self.char_style,
        })
    }
}

/// The runs of a paragraph: `text` as one run formatted like `style` (whose own text is not
/// used), or `runs` as they are; `None` when neither is given.
fn paragraph_runs(
    text: Option<String>,
    runs: Option<Vec<RunInput>>,
    style: RunInput,
) -> Result<Option<Vec<StyledRunInput>>> {
    let size = style.size_pt.map(half_pt).transpose()?;
    let styles_run = style.bold
        || style.caps
        || style.small_caps
        || style.italic
        || style.underline
        || style.strike
        || style.double_strike.is_some()
        || style.underline_style.is_some()
        || style.letter_spacing_twips.is_some()
        || style.east_asia_font.is_some()
        || style.char_style.is_some()
        || size.is_some()
        || style.vert_align.is_some()
        || [
            &style.font,
            &style.color,
            &style.highlight,
            &style.hyperlink,
            &style.shading,
        ]
        .iter()
        .any(|v| v.is_some());
    match (text, runs) {
        (Some(_), Some(_)) => bail!("pass text or runs, not both"),
        (None, Some(_)) if styles_run => bail!("with runs, put bold, font and color on each run"),
        (None, Some(runs)) => runs
            .into_iter()
            .map(RunInput::into_styled)
            .collect::<Result<_>>()
            .map(Some),
        (Some(text), None) => Ok(Some(vec![RunInput { text, ..style }.into_styled()?])),
        (None, None) if styles_run => bail!("font, color and other text formatting need text"),
        (None, None) => Ok(None),
    }
}

/// List kind (or `none` for no list) with its level and the list
/// it continues; the outer `None` when no list was asked for.
fn list_spec(
    list: Option<&str>,
    level: Option<u8>,
    num_id: Option<i32>,
    start_override: Option<u32>,
) -> Result<Option<Option<ListSpec>>> {
    Ok(match list {
        Some("none") => Some(None),
        Some(kind) => Some(Some(ListSpec {
            kind: serde_json::from_value::<ListKind>(kind.into()).context("invalid list kind")?,
            level: level.unwrap_or(0),
            start_override: start_override
                .map(i32::try_from)
                .transpose()
                .context("list_start must fit an engine counter")?,
            num_id,
        })),
        None if level.is_some() || num_id.is_some() || start_override.is_some() => {
            bail!("list_level and list_num_id need list, as does list_start")
        }
        None => None,
    })
}

/// One paragraph's replacement text, run style and paragraph properties, as sent by `docx set`,
/// MCP and HTTP.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetParagraphParams {
    /// `/body/p[N]` or `/body/tbl[T]/tr[R]/tc[C]/p[P]`
    pub target: String,
    /// New text as one styled run. Without it only the paragraph properties and list change, and
    /// the existing runs stay as they are.
    #[serde(default)]
    pub text: Option<String>,
    /// New text as several runs, each with its own formatting, instead of `text`.
    #[serde(default)]
    pub runs: Option<Vec<RunInput>>,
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
    pub double_strike: Option<bool>,
    pub underline_style: Option<String>,
    pub letter_spacing_twips: Option<i32>,
    pub east_asia_font: Option<String>,
    pub char_style: Option<String>,
    /// URL or `#bookmark` the new text links to.
    #[serde(default)]
    pub hyperlink: Option<String>,
    #[serde(default)]
    pub align: Option<ParagraphAlign>,
    #[serde(default)]
    pub page_break_before: Option<bool>,
    /// `w:keepNext`, `w:keepLines` and `w:widowControl`; `false` writes the element off.
    #[serde(default)]
    pub keep_next: Option<bool>,
    #[serde(default)]
    pub keep_lines: Option<bool>,
    #[serde(default)]
    pub widow_control: Option<bool>,
    /// List kind. Use `none` to remove list numbering.
    #[serde(default)]
    pub list: Option<String>,
    /// 0-based nesting level inside `list`.
    #[serde(default)]
    pub list_level: Option<u8>,
    /// Existing list (`num_id` of another list paragraph) to continue instead of starting a new one.
    #[serde(default)]
    pub list_num_id: Option<i32>,
    pub list_start: Option<u32>,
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
    /// Paragraph style: a style id or name of the document, or a built-in such as `Quote`.
    #[serde(default)]
    pub style: Option<String>,
    /// Paragraph fill as `RRGGBB`; `clear` removes it.
    #[serde(default)]
    pub shading: Option<String>,
    #[serde(default)]
    pub clear_shading: bool,
    /// The same border on all four sides as `STYLE[:EIGHTHS_OF_A_POINT[:RRGGBB]]`, e.g.
    /// `single:6:1F4E79`; `clear` removes the paragraph's borders.
    #[serde(default)]
    pub border_box: Option<String>,
    /// Borders side by side, instead of `border_box`.
    #[serde(default)]
    pub borders: Option<ParagraphBorders>,
    #[serde(default)]
    pub clear_borders: bool,
    /// The paragraph's custom tab stops, replacing the ones it has.
    #[serde(default)]
    pub tabs: Option<Vec<TabStop>>,
    #[serde(default)]
    pub clear_tabs: bool,
    /// Background fill of the new text as `RRGGBB`.
    #[serde(default)]
    pub run_shading: Option<String>,
    /// Show the new text in capitals / small capitals.
    #[serde(default)]
    pub caps: bool,
    #[serde(default)]
    pub small_caps: bool,
    /// Edit a protected document anyway and remove its protection from the output.
    #[serde(default)]
    pub force_unprotect: bool,
}

/// `STYLE[:SIZE[:COLOR]]` as that border on the four sides of a paragraph.
fn border_box(raw: &str) -> Result<ParagraphBorders> {
    let mut parts = raw.splitn(3, ':');
    let style = parts.next().filter(|s| !s.is_empty());
    let size = parts.next().map(str::parse::<u32>).transpose();
    let edge = Some(BorderSpec {
        style: style
            .context("border_box needs a style, e.g. single:6:1F4E79")?
            .to_string(),
        size_eighths_pt: size.context("border_box size is eighths of a point, e.g. 6")?,
        color: parts.next().map(str::to_string),
    });
    Ok(ParagraphBorders {
        top: edge.clone(),
        bottom: edge.clone(),
        left: edge.clone(),
        right: edge,
        between: None,
    })
}

/// `comments only`, `read-only (not enforced)`, ...: the protection as `docx outline` and the
/// text viewer show it.
pub fn protection_label(protection: &DocumentProtection) -> String {
    let kind = match protection.kind {
        ProtectionKind::None if protection.formatting => "formatting restricted",
        ProtectionKind::None => "no editing restriction",
        ProtectionKind::ReadOnly => "read-only",
        ProtectionKind::Comments => "comments only",
        ProtectionKind::TrackedChanges => "tracked changes only",
        ProtectionKind::Forms => "form fields only",
    };
    match protection.enforced {
        true => kind.to_string(),
        false => format!("{kind} (not enforced)"),
    }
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
pub(crate) fn shown(path: &Path) -> String {
    strip_verbatim_prefix(&path.display().to_string()).into_owned()
}

pub fn open(path: &Path) -> Result<DocxDocument> {
    open_with_config(path, bitefoundry_docx::OpcConfig::default())
}

pub(crate) fn open_with_config(
    path: &Path,
    config: bitefoundry_docx::OpcConfig,
) -> Result<DocxDocument> {
    DocxDocument::open_with_config(path, config)
        .with_context(|| format!("cannot open {}", shown(path)))
}

pub fn outline(path: &Path) -> Result<DocOutline> {
    Ok(open(path)?.outline().clone())
}

/// What `target` (default: the body) names in `doc`; `/body/p[@paraId=1A2B3C4D]` names the
/// paragraph with that id.
fn target_in(doc: &DocxDocument, target: Option<&str>) -> Result<DocTarget> {
    let path = doc.resolve_para_id(target.unwrap_or(DEFAULT_TARGET))?;
    Ok(DocTarget::parse(&path)?)
}

/// What kind of element an edit's target `raw` names, and its path for the engine. A
/// `p[@paraId=...]` step stays as it is: the engine looks for the paragraph when it comes to the
/// edit, after those before it.
fn edit_target(raw: &str) -> Result<(DocTarget, String)> {
    let raw = raw.trim();
    let by_id = raw.split_once("/p[@");
    if let Some((parent, (_, rest))) = by_id.and_then(|(p, step)| Some((p, step.split_once(']')?)))
    {
        let kind = DocTarget::parse(&format!("{parent}/p[1]{rest}"));
        return Ok((kind.or_else(|_| DocTarget::parse(raw))?, raw.to_string()));
    }
    let target = DocTarget::parse(raw)?;
    let path = target.to_path_string();
    Ok((target, path))
}

/// Reads one semantic target (`/body`, `/body/p[2]`, `/body/tbl[1]/tr[1]/tc[2]`, ...).
pub fn get(path: &Path, target: Option<&str>) -> Result<GetContent> {
    let doc = open(path)?;
    Ok(doc.get(&target_in(&doc, target)?)?)
}

/// Which XML `docx_inspect` raw returns.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawParams {
    pub part_path: String,
    #[serde(default)]
    pub xpath: Option<String>,
    /// Characters to skip and to return.
    #[serde(default)]
    pub offset: Option<usize>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// The XML of a part or of the elements `xpath` selects, cut so that its JSON has at most
/// `max_chars` characters; `next_offset` is where to go on, always past `offset`.
pub fn raw(path: &Path, params: &RawParams, max_chars: usize) -> Result<RawXml> {
    ensure!(params.limit != Some(0), "limit must be at least 1");
    let (offset, xpath) = (params.offset, params.xpath.as_deref());
    let mut raw = open(path)?.raw_xml(&params.part_path, xpath, offset, params.limit)?;
    let fits = |raw: &RawXml| json!(raw).to_string().chars().count() <= max_chars;
    if fits(&raw) {
        return Ok(raw);
    }
    let whole = std::mem::take(&mut raw.xml);
    let mut cut = |(chars, end): (usize, usize)| {
        raw.xml = whole[..end].to_owned();
        raw.next_offset = Some(offset.unwrap_or(0) + chars);
        raw.clone()
    };
    // no character takes less than one of the JSON
    let ends = whole.char_indices().map(|(at, c)| at + c.len_utf8());
    let ends: Vec<_> = (1..).zip(ends).take(max_chars).collect();
    match ends.partition_point(|end| fits(&cut(*end))) {
        0 => bail!(
            "an output limit of {max_chars} characters has no room for raw XML; \
             raise --max-output-chars"
        ),
        chars => Ok(cut(ends[chars - 1])),
    }
}

/// Structural check of the file as it is, so that one that does not open is reported on too.
pub fn validate(path: &Path) -> Result<ValidationReport> {
    let limit = bitefoundry_docx::OpcConfig::default().max_compressed_bytes;
    Ok(bitefoundry_docx::validate(&read_bounded(path, limit)?))
}

/// Direct formats are keyed by physical body paths, including nested tables.
pub fn load_body_table_formats(doc: &DocxDocument) -> Result<HashMap<String, TableFormat>> {
    Ok(doc.all_table_formats()?)
}

pub fn get_with_table_format(path: &Path, target: Option<&str>) -> Result<Value> {
    let doc = open(path)?;
    let mut content = serde_json::to_value(doc.get(&target_in(&doc, target)?)?)?;
    content["table_formats"] = serde_json::to_value(load_body_table_formats(&doc)?)?;
    Ok(content)
}

pub fn update_fields_draft_bytes(
    doc: &DocxDocument,
    opts: &EditOptions,
) -> Result<(Vec<u8>, usize)> {
    Ok(doc.update_fields_bytes(opts)?)
}

pub(crate) fn update_fields_draft_in_memory(
    doc: &DocxDocument,
    opts: &EditOptions,
) -> Result<(DocxDocument, usize)> {
    Ok(doc.update_fields_in_memory(opts)?)
}

pub fn page_setup_get(path: &Path) -> Result<Value> {
    let doc = open(path)?;
    Ok(json!({"sections":doc.sections(),"page_background":doc.page_background()}))
}

pub fn bookmarks(path: &Path) -> Result<Vec<bitefoundry_docx::BookmarkItem>> {
    Ok(open(path)?.bookmarks().to_vec())
}

pub fn properties(path: &Path) -> Result<Value> {
    let doc = open(path)?;
    Ok(
        json!({"core_properties":doc.core_properties(),"track_revisions":doc.track_revisions(),"protection":doc.protection(),"floating_anchors":doc.floating_anchors()}),
    )
}

pub fn styles_detail(path: &Path) -> Result<Value> {
    let doc = open(path)?;
    Ok(
        json!({"styles":doc.styles(),"char_styles":doc.char_styles(),"doc_defaults":doc.doc_defaults()}),
    )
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

/// Paragraph styles of the document with their resolved look.
pub fn styles_list(path: &Path) -> Result<Vec<StyleSummary>> {
    Ok(open(path)?.styles().to_vec())
}

/// `get` as compact Markdown annotated with target paths, tracked changes and comments.
pub fn get_annotated_markdown(path: &Path, target: Option<&str>) -> Result<String> {
    let doc = open(path)?;
    Ok(doc.to_annotated_markdown(&target_in(&doc, target)?)?)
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
    force_unprotect: bool,
) -> Result<CompareResult> {
    let opts = EditOptions {
        author: author.unwrap_or_else(default_author),
        strip_signatures,
        force_unprotect,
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
    /// Edit a protected document anyway and remove its protection from the output.
    #[serde(default)]
    pub force_unprotect: bool,
}

/// The edit of a tracked-change review.
fn revision_edit(params: ReviewRevisionsParams) -> Result<DocEdit> {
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
    Ok(edit)
}

/// Accepts or rejects one tracked change, or all of them, and saves to `output` (default: in
/// place).
pub fn review_revisions(
    path: &Path,
    output: Option<&Path>,
    mut params: ReviewRevisionsParams,
) -> Result<EditResult> {
    let author = params.author.take();
    let (strip, force) = (params.strip_signatures, params.force_unprotect);
    let edits = vec![revision_edit(params)?];
    save_edit(path, output, edits, author, strip, force, false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommentAction {
    Add,
    Reply,
    Edit,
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
    /// Edit a protected document anyway and remove its protection from the output.
    #[serde(default)]
    pub force_unprotect: bool,
}

/// The edit of a comment change.
fn comment_edit(params: CommentEditParams) -> Result<DocEdit> {
    let edit = match params.action {
        CommentAction::Add => DocEdit::AddComment {
            start_path: need(after_path(params.target.as_deref())?, "target")?,
            start_char: params.start_char,
            end_path: after_path(params.end_target.as_deref())?,
            end_char: params.end_char,
            text: need(params.text, "text")?,
        },
        CommentAction::Edit => DocEdit::EditComment {
            id: need(params.id, "id")?,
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
    Ok(edit)
}

/// Adds, replies to, resolves or deletes one comment and saves to `output` (default: in place).
pub fn edit_comments(
    path: &Path,
    output: Option<&Path>,
    mut params: CommentEditParams,
) -> Result<EditResult> {
    let author = params.author.take();
    let (strip, force) = (params.strip_signatures, params.force_unprotect);
    let edits = vec![comment_edit(params)?];
    save_edit(path, output, edits, author, strip, force, false)
}

/// Replaces `{{key}}` placeholders and writes the result to `output`. The engine refuses an
/// `output` that is the template itself and writes nothing when any token cannot be filled.
pub fn fill(path: &Path, output: &Path, vars: &BTreeMap<String, String>) -> Result<FillResult> {
    fill_with_options(path, output, vars, false, false)
}

/// [`fill`] that, with `force_unprotect`, fills a protected document anyway and removes its
/// protection from the output, and with `strip_signatures` fills a signed one without them.
pub fn fill_with_options(
    path: &Path,
    output: &Path,
    vars: &BTreeMap<String, String>,
    force_unprotect: bool,
    strip_signatures: bool,
) -> Result<FillResult> {
    let opts = EditOptions {
        force_unprotect,
        strip_signatures,
        ..EditOptions::default()
    };
    let outcome = open(path)?.fill_save_with_options(output, vars, &opts)?;
    Ok(FillResult {
        output: shown(output),
        outcome,
    })
}

/// Writes a blank document to `output`. An existing file is never replaced.
pub fn create_new(output: &Path) -> Result<NewResult> {
    let (bytes, _) =
        DocxDocument::create_blank()?.apply_edits_bytes(&[], &EditOptions::default())?;
    write_new(output, &bytes)?;
    Ok(NewResult {
        output: shown(output),
    })
}

/// Writes `bytes` to a file that must not exist yet; a failed write leaves no file behind.
pub(crate) fn write_new(output: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .with_context(|| format!("cannot create {}", shown(output)))?;
    if let Err(err) = file.write_all(bytes) {
        drop(file);
        let _ = fs::remove_file(output);
        return Err(err).with_context(|| format!("cannot write {}", shown(output)));
    }
    Ok(())
}

/// Writes a new document made from the template (`.dotx` / `.dotm`) to `output`, which must not
/// exist yet. A `.docm` output keeps the template's macros; any other loses them.
pub fn create_from_template(
    template: &Path,
    output: &Path,
    strip_signatures: bool,
    force_unprotect: bool,
) -> Result<NewResult> {
    let opts = EditOptions {
        strip_signatures,
        force_unprotect,
        ..EditOptions::default()
    };
    open(template)?.instantiate_template_save(output, &opts)?;
    Ok(NewResult {
        output: shown(output),
    })
}

/// Writes a copy without properties, comments, hidden text and revision save ids and with every
/// tracked change accepted, as `params` asks, to `output`. The engine refuses an `output` that
/// is the document itself.
pub fn sanitize(path: &Path, output: &Path, params: SanitizeParams) -> Result<SanitizeResult> {
    let outcome = open(path)?.sanitize_save(output, &params)?;
    Ok(SanitizeResult {
        output: shown(output),
        outcome,
    })
}

/// Replaces one paragraph's text with a single styled run or with `runs`, or with neither changes
/// only its paragraph properties and list membership, and saves to `output` (default: in place).
/// Paragraphs that already carry tracked changes, and every paragraph with `track_changes`,
/// record the edit as a tracked change.
pub fn set_paragraph(
    path: &Path,
    output: Option<&Path>,
    mut params: SetParagraphParams,
) -> Result<EditResult> {
    let author = params.author.take();
    let (strip, force, track) = (
        params.strip_signatures,
        params.force_unprotect,
        params.track_changes,
    );
    save_edit(
        path,
        output,
        set_paragraph_edits(params)?,
        author,
        strip,
        force,
        track,
    )
}

/// The edits of one `set`; the save options of `params` are not used.
pub(crate) fn set_paragraph_edits(params: SetParagraphParams) -> Result<Vec<DocEdit>> {
    let (target, path_string) = edit_target(&params.target)?;
    if !matches!(
        target,
        DocTarget::Paragraph(_)
            | DocTarget::CellParagraph { .. }
            | DocTarget::Story {
                target: StoryTarget::Paragraph(_) | StoryTarget::CellParagraph { .. },
                ..
            }
    ) {
        bail!(
            "{} is not a paragraph; use /body/p[N] or /body/tbl[T]/tr[R]/tc[C]/p[P]",
            params.target
        );
    }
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
    let cleared = |value: &Option<String>, flag: bool| flag || value.as_deref() == Some("clear");
    let clear_shading = cleared(&params.shading, params.clear_shading);
    let shading = prop_change(params.shading, clear_shading);
    let borders = match (params.borders, params.border_box) {
        (_, raw) if cleared(&raw, params.clear_borders) => PropChange::Clear,
        (Some(_), Some(_)) => bail!("pass borders or border_box, not both"),
        (Some(sides), None) => PropChange::Set(Box::new(sides)),
        (None, Some(raw)) => PropChange::Set(Box::new(border_box(&raw)?)),
        (None, None) => PropChange::Keep,
    };
    let tabs = prop_change(params.tabs, params.clear_tabs);
    let mut props = (params.align, spacing, indent, params.page_break_before);
    let style = RunInput {
        text: String::new(),
        bold: params.bold,
        italic: params.italic,
        underline: params.underline,
        strike: params.strike,
        double_strike: params.double_strike,
        underline_style: params.underline_style,
        letter_spacing_twips: params.letter_spacing_twips,
        east_asia_font: params.east_asia_font,
        char_style: params.char_style,
        font: params.font,
        size_pt: params.size_pt,
        color: params.color,
        highlight: params.highlight,
        vert_align: params.vert_align,
        hyperlink: params.hyperlink,
        shading: params.run_shading,
        caps: params.caps,
        small_caps: params.small_caps,
    };
    let mut edits = Vec::new();
    if let Some(runs) = paragraph_runs(params.text, params.runs, style)? {
        let (align, spacing, indent, page_break_before) = std::mem::take(&mut props);
        edits.push(DocEdit::SetParagraph {
            path: path_string.clone(),
            edit_hyperlinks: runs.iter().any(|r| r.hyperlink.is_some()),
            runs,
            align,
            spacing,
            indent,
            page_break_before,
            preserve_base_style: false,
        })
    }
    // What `SetParagraph` did not take: everything without text, the box properties with it.
    let (align, spacing, indent, page_break_before) = props;
    let keeps_box = tabs.is_keep() && borders.is_keep() && shading.is_keep();
    let (keep_next, keep_lines, widow_control) =
        (params.keep_next, params.keep_lines, params.widow_control);
    if !keeps_box
        || keep_next.or(keep_lines).or(widow_control).is_some()
        || align.is_some()
        || spacing.is_some()
        || indent.is_some()
        || page_break_before.is_some()
    {
        edits.push(DocEdit::SetParagraphProps {
            path: path_string.clone(),
            align,
            spacing,
            indent,
            page_break_before,
            keep_next,
            keep_lines,
            widow_control,
            tabs,
            borders,
            shading,
        })
    }
    if let Some(style_id) = params.style {
        edits.push(DocEdit::SetParagraphStyle {
            path: path_string.clone(),
            style_id,
        });
    }
    if let Some(list) = list_spec(
        params.list.as_deref(),
        params.list_level,
        params.list_num_id,
        params.list_start,
    )? {
        edits.push(DocEdit::SetParagraphList {
            path: path_string,
            list,
        });
    }
    if edits.is_empty() {
        bail!("nothing to set: pass text, runs, a style, a paragraph property or list");
    }
    Ok(edits)
}

/// One new paragraph, as sent by `docx insert`, MCP and HTTP.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InsertParagraphParams {
    /// Block the paragraph goes after; without it the paragraph starts the body.
    #[serde(default)]
    pub after: Option<String>,
    /// Text as one run with the formatting below; without `text` and `runs` the paragraph is empty.
    #[serde(default)]
    pub text: Option<String>,
    /// Text as several runs, each with its own formatting, instead of `text`.
    #[serde(default)]
    pub runs: Option<Vec<RunInput>>,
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
    pub double_strike: Option<bool>,
    pub underline_style: Option<String>,
    pub letter_spacing_twips: Option<i32>,
    pub east_asia_font: Option<String>,
    pub char_style: Option<String>,
    #[serde(default)]
    pub hyperlink: Option<String>,
    #[serde(default)]
    pub highlight: Option<String>,
    #[serde(default)]
    pub vert_align: Option<VertAlign>,
    #[serde(default)]
    pub run_shading: Option<String>,
    #[serde(default)]
    pub caps: bool,
    #[serde(default)]
    pub small_caps: bool,
    /// 1..=9 makes the paragraph a heading of that level.
    #[serde(default)]
    pub heading_level: Option<u8>,
    #[serde(default)]
    pub align: Option<ParagraphAlign>,
    /// Paragraph style: a style id or name of the document, or a built-in such as `Quote`.
    #[serde(default)]
    pub style: Option<String>,
    /// Optional list kind.
    #[serde(default)]
    pub list: Option<String>,
    #[serde(default)]
    pub list_level: Option<u8>,
    #[serde(default)]
    pub list_num_id: Option<i32>,
    pub list_start: Option<u32>,
    /// Record the insertion as a tracked change.
    #[serde(default)]
    pub track_changes: bool,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub strip_signatures: bool,
    #[serde(default)]
    pub force_unprotect: bool,
}

/// The one edit of an `insert`; the save options of `params` are not used.
pub(crate) fn insert_paragraph_edits(params: InsertParagraphParams) -> Result<Vec<DocEdit>> {
    if params.heading_level.is_some_and(|n| !(1..=9).contains(&n)) {
        bail!("heading level is 1..=9");
    }
    let style = RunInput {
        text: String::new(),
        bold: params.bold,
        italic: params.italic,
        underline: params.underline,
        strike: params.strike,
        double_strike: params.double_strike,
        underline_style: params.underline_style,
        letter_spacing_twips: params.letter_spacing_twips,
        east_asia_font: params.east_asia_font,
        char_style: params.char_style,
        font: params.font,
        size_pt: params.size_pt,
        color: params.color,
        highlight: params.highlight,
        vert_align: params.vert_align,
        hyperlink: params.hyperlink,
        shading: params.run_shading,
        caps: params.caps,
        small_caps: params.small_caps,
    };
    let list = list_spec(
        params.list.as_deref(),
        params.list_level,
        params.list_num_id,
        params.list_start,
    )?;
    Ok(vec![DocEdit::InsertParagraphAfter {
        after_path: after_path(params.after.as_deref())?,
        runs: paragraph_runs(params.text, params.runs, style)?.unwrap_or_default(),
        heading_level: params.heading_level,
        align: params.align,
        style_id: params.style,
        list: list.flatten(),
    }])
}

/// Inserts one paragraph after `after` (default: at the start of the body) and saves to `output`
/// (default: in place). The result's `created_paths` holds the new paragraph's path.
pub fn insert_paragraph(
    path: &Path,
    output: Option<&Path>,
    mut params: InsertParagraphParams,
) -> Result<EditResult> {
    let author = params.author.take();
    let (strip, force, track) = (
        params.strip_signatures,
        params.force_unprotect,
        params.track_changes,
    );
    save_edit(
        path,
        output,
        insert_paragraph_edits(params)?,
        author,
        strip,
        force,
        track,
    )
}

/// One paragraph or whole table to remove, as sent by `docx delete`, MCP and HTTP.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct DeleteBlockParams {
    /// `/body/p[N]`, `/body/tbl[T]/tr[R]/tc[C]/p[P]` or `/body/tbl[T]`
    pub target: String,
    /// Record the removal as a tracked change: a paragraph's text is marked deleted, and every
    /// row of a table is marked deleted (`w:trPr/w:del`) until the change is accepted.
    #[serde(default)]
    pub track_changes: bool,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub strip_signatures: bool,
    #[serde(default)]
    pub force_unprotect: bool,
}

/// The edit that removes the paragraph or table at `target`.
pub(crate) fn delete_edit(target: &str) -> Result<DocEdit> {
    let (parsed, path) = edit_target(target)?;
    Ok(match parsed {
        DocTarget::Paragraph(_) | DocTarget::CellParagraph { .. } | DocTarget::Story {target: StoryTarget::Paragraph(_) | StoryTarget::CellParagraph {..}, ..} => {
            DocEdit::DeleteParagraph { path }
        }
        DocTarget::Table { .. } | DocTarget::Story {target: StoryTarget::Table {..}, ..} => DocEdit::DeleteTable { path },
        _ => bail!(
            "{target} is not a paragraph or a table; rows and columns go with docx table del-row / del-col"
        ),
    })
}

/// Removes one paragraph or whole table and saves to `output` (default: in place).
pub fn delete_block(
    path: &Path,
    output: Option<&Path>,
    params: DeleteBlockParams,
) -> Result<EditResult> {
    save_edit(
        path,
        output,
        vec![delete_edit(&params.target)?],
        params.author,
        params.strip_signatures,
        params.force_unprotect,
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
    SetWidths,
    SetProps,
    RowProps,
}

/// One table edit, as sent by `docx table`, MCP and HTTP. Row and column numbers are 1-based.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TableEditParams {
    pub action: TableEditAction,
    pub align: Option<ParagraphAlign>,
    pub indent_dxa: Option<i32>,
    pub look: Option<TableLook>,
    pub tbl_style: Option<String>,
    pub cell_margins: Option<CellMargins>,
    pub layout_fixed: Option<bool>,
    pub borders: Option<Box<CellBorders>>,
    pub margins: Option<CellMargins>,
    pub text_direction: Option<TextDirection>,
    pub no_wrap: Option<bool>,
    pub height: Option<RowHeight>,
    #[serde(default)]
    pub clear_height: bool,
    #[serde(default)]
    pub clear_margins: bool,
    #[serde(default)]
    pub clear_text_direction: bool,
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
    /// `split`: a row and column inside the merged cell to split. `row_props`: the row to change.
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
    /// `set_widths`: the table's width in millimetres, or in percent of the text width.
    #[serde(default)]
    pub width_mm: Option<f64>,
    #[serde(default)]
    pub width_pct: Option<f64>,
    /// `set_widths`: a fixed width in millimetres for every column, left to right.
    #[serde(default)]
    pub col_widths_mm: Option<Vec<f64>>,
    /// `row_props`: whether the row stays on one page, and whether it repeats as a header.
    #[serde(default)]
    pub cant_split: Option<bool>,
    #[serde(default)]
    pub repeat_header: Option<bool>,
    /// `delete_row`: mark the row deleted (`w:trPr/w:del`) as a tracked change instead of
    /// removing it. No other action is tracked.
    #[serde(default)]
    pub track_changes: bool,
    /// Author recorded on tracked changes; defaults to [`default_author`].
    #[serde(default)]
    pub author: Option<String>,
    /// Remove digital signatures instead of refusing to edit a signed document.
    #[serde(default)]
    pub strip_signatures: bool,
    /// Edit a protected document anyway and remove its protection from the output.
    #[serde(default)]
    pub force_unprotect: bool,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageAction {
    #[default]
    Insert,
    Inline,
    Replace,
}

/// One image insertion, as sent by `docx image`, MCP and HTTP.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct InsertImageParams {
    pub target: Option<String>,
    pub at_char: Option<usize>,
    #[serde(default)]
    pub drawing_index: usize,
    pub height_mm: Option<f64>,
    #[serde(default)]
    pub action: ImageAction,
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
    /// Edit a protected document anyway and remove its protection from the output.
    #[serde(default)]
    pub force_unprotect: bool,
}

fn after_path(after: Option<&str>) -> Result<Option<String>> {
    Ok(match after {
        Some(raw) => Some(edit_target(raw)?.1),
        None => None,
    })
}

fn save_edit(
    path: &Path,
    output: Option<&Path>,
    edits: Vec<DocEdit>,
    author: Option<String>,
    strip_signatures: bool,
    force_unprotect: bool,
    track_all_changes: bool,
) -> Result<EditResult> {
    let opts = EditOptions {
        author: author.unwrap_or_else(default_author),
        timestamp_utc: None,
        strip_signatures,
        force_unprotect,
        track_all_changes,
    };
    let output = output.unwrap_or(path);
    save_document(&open(path)?, output, &edits, &opts)
}

fn save_document(
    doc: &DocxDocument,
    output: &Path,
    edits: &[DocEdit],
    opts: &EditOptions,
) -> Result<EditResult> {
    let outcome = doc.apply_edits_save(output, edits, opts)?;
    Ok(EditResult {
        output: shown(output),
        outcome,
    })
}

/// Save flags are separate from document metadata (in particular its creator).
#[derive(Debug, Deserialize)]
pub struct Write<P> {
    #[serde(flatten)]
    pub params: P,
    #[serde(default)]
    pub force_unprotect: bool,
    #[serde(default)]
    pub strip_signatures: bool,
}

impl<P> Write<P> {
    fn options(&self) -> EditOptions {
        EditOptions {
            author: default_author(),
            strip_signatures: self.strip_signatures,
            force_unprotect: self.force_unprotect,
            ..Default::default()
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct StyleParams {
    pub style_id: String,
    pub name: Option<String>,
    #[serde(default)]
    pub is_character: bool,
    pub based_on: Option<String>,
    pub next: Option<String>,
    pub is_default: Option<bool>,
    pub quick_format: Option<bool>,
    pub para_props: Option<Box<StyleParaProps>>,
    pub run_props: Option<Value>,
    /// Changes only the run properties it names, keeping the others; not with `run_props`.
    pub run_patch: Option<Box<StyleRunPatch>>,
}

fn style_edits(p: StyleParams) -> Result<Vec<DocEdit>> {
    ensure!(
        p.run_props.is_none() || p.run_patch.is_none(),
        "pass run_props or run_patch, not both"
    );
    let run_props = p
        .run_props
        .map(|mut raw| -> Result<_> {
            if let Some(props) = raw.as_object_mut() {
                props.entry("text").or_insert(json!(""));
            }
            Ok(Box::new(
                serde_json::from_value::<RunInput>(raw)?.into_styled()?,
            ))
        })
        .transpose()?;
    let mut edits = vec![DocEdit::UpsertStyle {
        style_id: p.style_id.clone(),
        name: p.name,
        is_character: p.is_character,
        based_on: p.based_on,
        next: p.next,
        is_default: p.is_default,
        quick_format: p.quick_format,
        para_props: p.para_props,
        run_props,
    }];
    if let Some(props) = p.run_patch {
        edits.push(DocEdit::PatchStyleRun {
            style_id: p.style_id,
            is_character: p.is_character,
            props,
        });
    }
    Ok(edits)
}

pub fn style_upsert(
    path: &Path,
    output: Option<&Path>,
    write: Write<StyleParams>,
) -> Result<EditResult> {
    let (strip, force) = (write.strip_signatures, write.force_unprotect);
    save_edit(
        path,
        output,
        style_edits(write.params)?,
        None,
        strip,
        force,
        false,
    )
}

fn doc_defaults_edit(p: DocDefaults) -> DocEdit {
    DocEdit::SetDocDefaults {
        font: p.font,
        east_asia_font: p.east_asia_font,
        font_size_half_pt: p.font_size_half_pt,
        color: p.color,
        spacing: p.spacing,
        align: p.align,
    }
}

pub fn doc_defaults(
    path: &Path,
    output: Option<&Path>,
    write: Write<DocDefaults>,
) -> Result<EditResult> {
    let (strip, force) = (write.strip_signatures, write.force_unprotect);
    let edit = doc_defaults_edit(write.params);
    save_edit(path, output, vec![edit], None, strip, force, false)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct PropertiesParams {
    pub title: Option<String>,
    pub clear_title: bool,
    #[serde(alias = "author")]
    pub creator: Option<String>,
    #[serde(alias = "clear_author")]
    pub clear_creator: bool,
    pub subject: Option<String>,
    pub clear_subject: bool,
    pub description: Option<String>,
    pub clear_description: bool,
    pub keywords: Option<String>,
    pub clear_keywords: bool,
    pub last_modified_by: Option<String>,
    pub clear_last_modified_by: bool,
    pub category: Option<String>,
    pub clear_category: bool,
    pub content_status: Option<String>,
    pub clear_content_status: bool,
    pub created: Option<String>,
    pub clear_created: bool,
    pub modified: Option<String>,
    pub clear_modified: bool,
    pub revision: Option<String>,
    pub clear_revision: bool,
}

/// The core properties of `doc` with the changes of `p`.
fn properties_edit(doc: &DocxDocument, p: PropertiesParams) -> DocEdit {
    let mut props = doc.core_properties();
    for (field, value, clear) in [
        (&mut props.title, p.title, p.clear_title),
        (&mut props.creator, p.creator, p.clear_creator),
        (&mut props.subject, p.subject, p.clear_subject),
        (&mut props.description, p.description, p.clear_description),
        (&mut props.keywords, p.keywords, p.clear_keywords),
        (
            &mut props.last_modified_by,
            p.last_modified_by,
            p.clear_last_modified_by,
        ),
        (&mut props.category, p.category, p.clear_category),
        (
            &mut props.content_status,
            p.content_status,
            p.clear_content_status,
        ),
        (&mut props.created, p.created, p.clear_created),
        (&mut props.modified, p.modified, p.clear_modified),
        (&mut props.revision, p.revision, p.clear_revision),
    ] {
        if clear {
            *field = None;
        } else if value.is_some() {
            *field = value;
        }
    }
    DocEdit::SetCoreProperties(props)
}

pub fn properties_set(
    path: &Path,
    output: Option<&Path>,
    write: Write<PropertiesParams>,
) -> Result<EditResult> {
    let doc = open(path)?;
    let opts = write.options();
    let edit = properties_edit(&doc, write.params);
    save_document(&doc, output.unwrap_or(path), &[edit], &opts)
}

#[derive(Debug, Deserialize)]
pub struct ProtectionParams {
    pub kind: Option<ProtectionKind>,
    #[serde(default)]
    pub clear: bool,
    #[serde(default = "yes")]
    pub enforced: bool,
    #[serde(default)]
    pub formatting: bool,
}

/// The edit that replaces the protection of `doc`, which needs `force_unprotect` when it has any.
fn protection_edit(
    doc: &DocxDocument,
    p: ProtectionParams,
    force_unprotect: bool,
) -> Result<DocEdit> {
    let protection = match (p.kind, p.clear) {
        (Some(ProtectionKind::None), _) | (None, true) => None,
        (Some(kind), false) => Some(DocumentProtection {
            kind,
            enforced: p.enforced,
            formatting: p.formatting,
        }),
        _ => bail!("specify a protection kind or clear"),
    };
    // Password hashes aren't exposed by DocumentProtection. Require explicit
    // consent even for a disabled restriction that could still have a hash.
    if doc.protection().is_some() && !force_unprotect {
        bail!("replacing existing document protection requires force_unprotect");
    }
    Ok(DocEdit::SetDocumentProtection { protection })
}

pub fn protection_set(
    path: &Path,
    output: Option<&Path>,
    write: Write<ProtectionParams>,
) -> Result<EditResult> {
    let opts = write.options();
    let doc = open(path)?;
    let edit = protection_edit(&doc, write.params, write.force_unprotect)?;
    save_document(&doc, output.unwrap_or(path), &[edit], &opts)
}

#[derive(Debug, Deserialize)]
pub struct TrackParams {
    pub enabled: bool,
}

pub fn track_revisions_set(
    path: &Path,
    output: Option<&Path>,
    write: Write<TrackParams>,
) -> Result<EditResult> {
    save_edit(
        path,
        output,
        vec![DocEdit::SetTrackRevisions {
            enabled: write.params.enabled,
        }],
        None,
        write.strip_signatures,
        write.force_unprotect,
        false,
    )
}

#[derive(Debug, Deserialize)]
pub struct BookmarkParams {
    pub action: String,
    pub name: String,
    pub start_path: Option<String>,
    pub start_char: Option<usize>,
    pub end_path: Option<String>,
    pub end_char: Option<usize>,
}

pub fn bookmark_edit(
    path: &Path,
    output: Option<&Path>,
    write: Write<BookmarkParams>,
) -> Result<EditResult> {
    let p = write.params;
    let edit = match p.action.as_str() {
        "add" => DocEdit::AddBookmark {
            name: p.name,
            start_path: need(p.start_path, "start_path")?,
            start_char: p.start_char,
            end_path: p.end_path,
            end_char: p.end_char,
        },
        "delete" => DocEdit::DeleteBookmark { name: p.name },
        _ => bail!("bookmark action must be add or delete"),
    };
    save_edit(
        path,
        output,
        vec![edit],
        None,
        write.strip_signatures,
        write.force_unprotect,
        false,
    )
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldParams {
    pub target: String,
    pub instruction: String,
    pub at_char: Option<usize>,
    pub cached_result: Option<String>,
}

impl FieldParams {
    fn edit(self) -> DocEdit {
        DocEdit::InsertField {
            path: self.target,
            at_char: self.at_char,
            instruction: self.instruction,
            cached_result: self.cached_result,
        }
    }
}

pub fn field_insert(
    path: &Path,
    output: Option<&Path>,
    write: Write<FieldParams>,
) -> Result<EditResult> {
    save_edit(
        path,
        output,
        vec![write.params.edit()],
        None,
        write.strip_signatures,
        write.force_unprotect,
        false,
    )
}

#[derive(Debug, Default, Deserialize)]
pub struct RefreshParams {}

pub fn fields_update(
    path: &Path,
    output: Option<&Path>,
    write: Write<RefreshParams>,
) -> Result<Value> {
    let output = output.unwrap_or(path);
    let count = open(path)?.update_fields_save(output, &write.options())?;
    Ok(json!({"output":shown(output),"updated":count}))
}

/// Writes the numbers of the laid-out pages into the fields of `path` and saves to `output`
/// (default: in place), once and only when they settle; see [`field_refresh::refreshed`].
pub fn fields_refresh(
    path: &Path,
    output: Option<&Path>,
    write: Write<RefreshParams>,
) -> Result<Value> {
    let output = output.unwrap_or(path);
    let (doc, outcome) = field_refresh::refreshed(&open(path)?, &write.options())?;
    write_replacing(output, &doc.to_zip_bytes()?)?;
    let mut result = json!(outcome);
    result["output"] = json!(shown(output));
    Ok(result)
}

/// The quality checks of [`audit::audit`] on the document at `path`.
pub fn audit(path: &Path) -> Result<AuditReport> {
    audit::audit(&open(path)?)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChartParams {
    pub target: String,
    pub title: Option<String>,
    pub categories: Option<Vec<String>>,
    pub series: Option<Vec<ChartSeriesInput>>,
    pub xlsx_path: Option<String>,
}

impl ChartParams {
    fn edit(self, scope: &PathScope) -> Result<DocEdit> {
        let embedded_xlsx_bytes = self
            .xlsx_path
            .map(|raw| -> Result<_> {
                let file = scope.resolve(&raw)?;
                read_bounded(&file, MAX_BINARY_BYTES)
            })
            .transpose()?;
        Ok(DocEdit::UpdateChart {
            target: self.target,
            title: self.title,
            categories: self.categories,
            series: self.series,
            embedded_xlsx_bytes,
        })
    }
}

pub fn chart_update(
    path: &Path,
    output: Option<&Path>,
    write: Write<ChartParams>,
    scope: &PathScope,
) -> Result<EditResult> {
    save_edit(
        path,
        output,
        vec![write.params.edit(scope)?],
        None,
        write.strip_signatures,
        write.force_unprotect,
        false,
    )
}

#[derive(Debug, Deserialize)]
pub struct ChartInsertParams {
    pub target: String,
    pub position: Option<usize>,
    #[serde(flatten)]
    pub spec: InsertChartSpec,
}

impl ChartInsertParams {
    fn edit(self) -> DocEdit {
        DocEdit::InsertChart {
            target: self.target,
            position: self.position,
            spec: self.spec,
        }
    }
}

pub fn chart_insert(
    path: &Path,
    output: Option<&Path>,
    write: Write<ChartInsertParams>,
) -> Result<EditResult> {
    save_edit(
        path,
        output,
        vec![write.params.edit()],
        None,
        write.strip_signatures,
        write.force_unprotect,
        false,
    )
}

#[derive(Debug, Deserialize)]
pub struct TargetParams {
    pub target: String,
}

pub fn chart_delete(
    path: &Path,
    output: Option<&Path>,
    write: Write<TargetParams>,
) -> Result<EditResult> {
    save_edit(
        path,
        output,
        vec![DocEdit::DeleteChart {
            target: write.params.target,
        }],
        None,
        write.strip_signatures,
        write.force_unprotect,
        false,
    )
}

/// Inserts a table, adds / deletes one row or column, styles one cell, or merges / splits cells
/// of an existing table, and saves to `output` (default: in place).
pub fn table_edit(
    path: &Path,
    output: Option<&Path>,
    mut params: TableEditParams,
) -> Result<EditResult> {
    let author = params.author.take();
    let (strip, force, track) = (
        params.strip_signatures,
        params.force_unprotect,
        params.track_changes,
    );
    if track && !matches!(params.action, TableEditAction::DeleteRow) {
        bail!("tracked changes on table edits currently support delete_row only");
    }
    let edits = table_edit_edits(params)?;
    save_edit(path, output, edits, author, strip, force, track)
}

pub(crate) const MAX_CREATE_TABLE_COLS: usize = 63;
pub(crate) const MAX_CREATE_TABLE_CELLS: usize = 50_000;

/// The edits of a `table` action; the save options of `params` are not used.
pub(crate) fn table_edit_edits(params: TableEditParams) -> Result<Vec<DocEdit>> {
    let table_path = || -> Result<String> {
        let Some(raw) = params.target.as_deref() else {
            bail!("this table action needs a target table such as /body/tbl[1]");
        };
        let target = DocTarget::parse(raw)?;
        if !matches!(
            target,
            DocTarget::Table { .. }
                | DocTarget::Story {
                    target: StoryTarget::Table { .. },
                    ..
                }
        ) {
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
        TableEditAction::InsertTable => {
            let rows = count(params.rows, "rows")?;
            let cols = count(params.cols, "cols")?;
            ensure!(
                cols <= MAX_CREATE_TABLE_COLS && rows <= MAX_CREATE_TABLE_CELLS / cols,
                "table exceeds {} columns or {} cells",
                MAX_CREATE_TABLE_COLS,
                MAX_CREATE_TABLE_CELLS
            );
            DocEdit::InsertTable {
                after_path: after_path(params.after.as_deref())?,
                rows,
                cols,
            }
        }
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
                margins: Some(prop_change(params.margins, params.clear_margins)),
                text_direction: Some(prop_change(
                    params.text_direction,
                    params.clear_text_direction,
                )),
                no_wrap: params.no_wrap,
                cell_path: need(after_path(cell)?, "cell_path")?,
                shading: prop_change(params.shading, params.clear_shading),
                v_align: prop_change(params.v_align, params.clear_v_align),
                borders: params.borders.or_else(|| {
                    edge.map(|edge| {
                        Box::new(CellBorders {
                            top: Some(edge.clone()),
                            bottom: Some(edge.clone()),
                            left: Some(edge.clone()),
                            right: Some(edge),
                            ..CellBorders::default()
                        })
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
        TableEditAction::SetWidths | TableEditAction::SetProps => {
            let table_path = table_path()?;
            let mut edits = Vec::new();
            if params.action == TableEditAction::SetWidths
                || params.width_mm.is_some()
                || params.width_pct.is_some()
                || params.col_widths_mm.is_some()
            {
                let dxa = |mm: f64| -> Result<u32> {
                    let value = (mm * 1440.0 / 25.4).round();
                    ensure!(
                        mm.is_finite() && (1.0..=f64::from(u32::MAX)).contains(&value),
                        "invalid table width {mm} mm"
                    );
                    Ok(value as u32)
                };
                let width = match (params.width_mm, params.width_pct) {
                    (Some(_), Some(_)) => bail!("pass width_mm or width_pct, not both"),
                    (Some(mm), None) if mm > 0.0 => Some(TableWidth::Dxa(dxa(mm)?)),
                    (None, Some(pct)) if (0.01..=100.0).contains(&pct) => {
                        Some(TableWidth::Pct((pct * 50.0).round() as u32))
                    }
                    (Some(mm), None) => bail!("width_mm must be above 0, got {mm}"),
                    (None, Some(pct)) => {
                        bail!("width_pct must be above 0 and at most 100, got {pct}")
                    }
                    (None, None) => None,
                };

                edits.push(DocEdit::SetTableLayout {
                    table_path: table_path.clone(),
                    width,
                    col_widths_dxa: params
                        .col_widths_mm
                        .map(|cols| cols.into_iter().map(dxa).collect::<Result<_>>())
                        .transpose()?,
                });
            }
            if params.action == TableEditAction::SetProps {
                edits.push(DocEdit::SetTableProps {
                    table_path,
                    tbl_style: params.tbl_style.map(PropChange::Set),
                    tbl_look: params.look,
                    borders: params.borders.map(PropChange::Set),
                    shading: Some(prop_change(params.shading, params.clear_shading)),
                    align: params.align.map(PropChange::Set),
                    indent_dxa: params.indent_dxa.map(PropChange::Set),
                    cell_margins: params.cell_margins.map(PropChange::Set),
                    layout_fixed: params.layout_fixed,
                });
            }
            return Ok(edits);
        }
        TableEditAction::RowProps => DocEdit::SetTableRowProps {
            table_path: table_path()?,
            row: need(params.row, "row")?,
            cant_split: params.cant_split,
            tbl_header: params.repeat_header,
            height: Some(prop_change(params.height, params.clear_height)),
        },
    };
    Ok(vec![edit])
}

/// One step of a `batch`: `op` names it and the other fields are those of its own command.
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum BatchOp {
    SetParagraph(Box<SetParagraphParams>),
    InsertParagraph(Box<InsertParagraphParams>),
    DeleteBlock {
        target: String,
    },
    Replace {
        scope_path: Option<String>,
        find: String,
        replace: String,
        #[serde(default)]
        regex: bool,
        #[serde(default = "yes")]
        case_sensitive: bool,
        match_index: Option<usize>,
    },
    FormatSpan {
        target: String,
        style: StyleRunPatch,
        find: Option<String>,
        #[serde(default)]
        regex: bool,
        #[serde(default = "yes")]
        case_sensitive: bool,
        match_index: Option<usize>,
        start_char: Option<usize>,
        end_char: Option<usize>,
    },
    Table(Box<TableEditParams>),
    InsertImage(BatchImage),
    InsertInlineImage(BatchImage),
    ReplaceImage(BatchImage),
    DeleteImage {
        target: String,
        #[serde(default)]
        drawing_index: usize,
    },
    ResizeImage {
        target: String,
        #[serde(default)]
        drawing_index: usize,
        width_mm: f64,
        height_mm: f64,
    },
    InsertField(FieldParams),
    UpdateChart(ChartParams),
    DeleteChart {
        target: String,
    },
    AddBookmark {
        name: String,
        start_path: String,
        start_char: Option<usize>,
        end_path: Option<String>,
        end_char: Option<usize>,
    },
    DeleteBookmark {
        name: String,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchImage {
    image_path: String,
    target: Option<String>,
    after: Option<String>,
    at_char: Option<usize>,
    #[serde(default)]
    drawing_index: usize,
    width_mm: Option<f64>,
    height_mm: Option<f64>,
    alt_name: Option<String>,
}

impl BatchImage {
    fn edit(self, scope: &PathScope, action: ImageAction) -> Result<DocEdit> {
        let file = scope.resolve_embed(&self.image_path)?;
        image_edit(
            &file,
            InsertImageParams {
                action,
                target: self.target,
                after: self.after,
                at_char: self.at_char,
                drawing_index: self.drawing_index,
                width_mm: self.width_mm,
                height_mm: self.height_mm,
                alt_name: self.alt_name,
                ..Default::default()
            },
        )
    }
}

/// Several edits saved together, as sent by `docx batch`, MCP and HTTP.
#[derive(Debug, Deserialize)]
pub struct BatchParams {
    /// Ordered edits. Paths refer to the document after all preceding steps.
    pub ops: Vec<Value>,
    /// Track paragraph text and formatting, paragraph insertion and deletion, `add_row`,
    /// `delete_row` and whole-table deletion; other table actions apply directly. Deleted paragraphs, rows and
    /// tables stay in the XML until accepted, so later steps address them at the same paths.
    #[serde(default)]
    pub track_changes: bool,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub strip_signatures: bool,
    #[serde(default)]
    pub force_unprotect: bool,
}

fn batch_op_edits(op: BatchOp, scope: &PathScope) -> Result<Vec<DocEdit>> {
    Ok(vec![match op {
        BatchOp::SetParagraph(params) => return set_paragraph_edits(*params),
        BatchOp::InsertParagraph(params) => return insert_paragraph_edits(*params),
        BatchOp::Table(params) => return table_edit_edits(*params),
        BatchOp::DeleteBlock { target } => delete_edit(&target)?,
        BatchOp::Replace {
            scope_path,
            find,
            replace,
            regex,
            case_sensitive,
            match_index,
        } => DocEdit::ReplaceText {
            scope_path,
            find,
            replace,
            regex,
            case_sensitive,
            match_index,
        },
        BatchOp::FormatSpan {
            target,
            style,
            find,
            regex,
            case_sensitive,
            match_index,
            start_char,
            end_char,
        } => DocEdit::FormatSpan {
            target,
            style,
            find,
            regex,
            case_sensitive,
            match_index,
            start_char,
            end_char,
        },
        BatchOp::InsertImage(p) => p.edit(scope, ImageAction::Insert)?,
        BatchOp::InsertInlineImage(p) => p.edit(scope, ImageAction::Inline)?,
        BatchOp::ReplaceImage(p) => p.edit(scope, ImageAction::Replace)?,
        BatchOp::DeleteImage {
            target,
            drawing_index,
        } => DocEdit::DeleteImage {
            path: target,
            drawing_index,
        },
        BatchOp::ResizeImage {
            target,
            drawing_index,
            width_mm,
            height_mm,
        } => DocEdit::ResizeImage {
            path: target,
            drawing_index,
            width_emu: mm_emu(width_mm)?,
            height_emu: mm_emu(height_mm)?,
        },
        BatchOp::InsertField(p) => p.edit(),
        BatchOp::UpdateChart(p) => p.edit(scope)?,
        BatchOp::DeleteChart { target } => DocEdit::DeleteChart { target },
        BatchOp::AddBookmark {
            name,
            start_path,
            start_char,
            end_path,
            end_char,
        } => DocEdit::AddBookmark {
            name,
            start_path,
            start_char,
            end_path,
            end_char,
        },
        BatchOp::DeleteBookmark { name } => DocEdit::DeleteBookmark { name },
    }])
}

fn ordered_edits(scope: &PathScope, ops: Vec<Value>) -> Result<Vec<DocEdit>> {
    const BATCH_LEVEL: [&str; 6] = [
        "track_changes",
        "author",
        "strip_signatures",
        "force_unprotect",
        "path",
        "output_path",
    ];
    let mut edits = Vec::new();
    for (i, raw) in ops.into_iter().enumerate() {
        if let Some(key) = BATCH_LEVEL.iter().find(|k| raw.get(**k).is_some()) {
            bail!("ops[{i}]: {key} is set once for the whole batch, beside ops");
        }
        let op: BatchOp = serde_json::from_value(raw).with_context(|| format!("ops[{i}]"))?;
        edits.extend(batch_op_edits(op, scope).with_context(|| format!("ops[{i}]"))?);
    }
    Ok(edits)
}

/// Apply the ordered edits once, after all attachments have resolved.
pub fn batch(path: &Path, output: Option<&Path>, params: BatchParams) -> Result<EditResult> {
    batch_scoped(path, output, params, &PathScope::default())
}

pub fn batch_scoped(
    path: &Path,
    output: Option<&Path>,
    params: BatchParams,
    scope: &PathScope,
) -> Result<EditResult> {
    let edits = ordered_edits(scope, params.ops)?;
    save_edit(
        path,
        output,
        edits,
        params.author,
        params.strip_signatures,
        params.force_unprotect,
        params.track_changes,
    )
}

/// One op of [`edit_steps`]: its name, and its parameters with the `action` among them.
#[derive(Debug)]
pub struct EditStep {
    pub op: String,
    pub params: Value,
}

/// Save options shared by every step of one [`edit_steps`] request.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct StepOptions {
    /// Author of tracked changes and comments; defaults to [`default_author`].
    pub author: Option<String>,
    pub track_changes: bool,
    pub strip_signatures: bool,
    pub force_unprotect: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct StepsResult {
    pub output: String,
    #[serde(flatten)]
    pub outcome: EditOutcome,
    /// What the steps that report more than the counts above say, each with its `op_index`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub results: Vec<Value>,
}

/// Why [`edit_steps`] wrote nothing: `index` is the 0-based step that failed, or `None` when
/// the document could not be opened or saved.
#[derive(Debug)]
pub struct StepError {
    pub index: Option<usize>,
    pub error: anyhow::Error,
}

/// Calls `f` with the list of every edit that puts a paragraph into one, in the order the engine
/// applies them.
fn each_list(edits: &mut [DocEdit], f: &mut dyn FnMut(&mut ListSpec)) {
    for edit in edits {
        match edit {
            DocEdit::EditHeaderFooter { edits, .. } | DocEdit::EditNoteStory { edits, .. } => {
                each_list(edits, f);
            }
            DocEdit::SetParagraphList { list, .. } | DocEdit::InsertParagraphAfter { list, .. } => {
                list.iter_mut().for_each(&mut *f)
            }
            _ => {}
        }
    }
}

/// The `num_id` the engine gives the next new list of `doc`, read from a copy that has one more.
fn next_list_id(doc: &DocxDocument) -> Result<i32> {
    let probe = DocEdit::InsertParagraphAfter {
        after_path: None,
        runs: Vec::new(),
        heading_level: None,
        align: None,
        style_id: None,
        list: Some(ListSpec::default()),
    };
    let opts = EditOptions {
        strip_signatures: true,
        force_unprotect: true,
        ..EditOptions::default()
    };
    let (copy, done) = doc.apply_edits_in_memory(&[probe], &opts)?;
    let path = done.created_paths.first().context("no list paragraph")?;
    match copy.get(&DocTarget::parse(path)?)? {
        GetContent::Paragraph(p) => Ok(p.list.context("no list on a list paragraph")?.num_id),
        _ => bail!("{path} is not a paragraph"),
    }
}

/// The params of `add_part`.
#[derive(Debug, Deserialize)]
struct AddPartParams {
    parent_part: String,
    part_path: String,
    content_type: String,
    rel_type: String,
    bytes_base64: String,
}

impl AddPartParams {
    fn edit(self) -> Result<DocEdit> {
        let bytes = BASE64.decode(self.bytes_base64.trim());
        Ok(DocEdit::AddPart(AddPart {
            parent_part: self.parent_part,
            part_path: self.part_path,
            content_type: self.content_type,
            rel_type: self.rel_type,
            bytes: bytes.context("bytes_base64 is not valid base64")?,
        }))
    }
}

/// A part an `add_part` step of an engine batch before this one added.
struct EarlierPart {
    /// Index of the step.
    index: usize,
    added: AddedPart,
    /// The type of its relationship.
    kind: String,
}

impl EarlierPart {
    /// Whether the relationship still leads to the part, however its target is spelled.
    fn is_live(&self, doc: &DocxDocument) -> bool {
        let (added, rels) = (&self.added, rels_of(doc, &self.added.parent_part));
        let mut named = rels.iter().filter(|rel| rel.id == added.rel_id);
        let leads = |rel: &Relationship| {
            !rel.is_external()
                && rel.rel_type == self.kind
                && resolve_rel_target(&added.parent_part, &rel.target)
                    .is_ok_and(|part| part.eq_ignore_ascii_case(&added.part_path))
        };
        named.next().is_some_and(leads)
            && named.next().is_none()
            && doc.read_part_bytes(&added.part_path).is_ok()
    }
}

fn rels_of(doc: &DocxDocument, part: &str) -> Vec<Relationship> {
    let rels = rels_path_for(part);
    let bytes = doc.read_part_bytes(&rels).unwrap_or_default();
    parse_relationships(&rels, &bytes).unwrap_or_default()
}

/// The parts whose paragraphs have addresses, each with its root element: the main part and those
/// of the headers, footers and notes.
fn story_parts(doc: &DocxDocument) -> BTreeMap<String, &'static str> {
    let main = doc.main_part();
    let mut parts = BTreeMap::from([(main.to_owned(), BODY_ROOT)]);
    for rel in rels_of(doc, main).iter().filter(|rel| !rel.is_external()) {
        let root = match rel.rel_type.rsplit('/').next() {
            Some("header") => "w:hdr",
            Some("footer") => "w:ftr",
            Some("footnotes") => "w:footnotes",
            Some("endnotes") => "w:endnotes",
            _ => continue,
        };
        parts.extend(resolve_rel_target(main, &rel.target).map(|part| (part, root)));
    }
    parts
}

const BODY_ROOT: &str = "w:document";

/// The `w14:paraId` of every paragraph and table row of `part`, however its XML spells them.
fn part_para_ids(doc: &DocxDocument, part: &str) -> BTreeSet<String> {
    let xml = doc.read_part_bytes(part).unwrap_or_default();
    let read = |element: &str| xml_attributes(part, &xml, element, &["w14:paraId"]);
    let (Ok(paragraphs), Ok(rows)) = (read("//w:p"), read("//w:tr")) else {
        // the engine also edits XML this refuses, such as with a prefix that is not declared
        return para_ids(&String::from_utf8_lossy(&xml)).collect();
    };
    let ids = paragraphs.into_iter().chain(rows).flatten().flatten();
    let ids = ids.filter(|id| id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit()));
    ids.map(|id| id.to_ascii_uppercase())
        .filter(|id| ("00000001"..="7FFFFFFF").contains(&id.as_str()))
        .collect()
}

/// Every `paraId=` in `text`, such as a path.
fn para_ids(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split("paraId=").skip(1).filter_map(|rest| {
        let id = rest.trim_start_matches(['"', '\'']).get(..8)?;
        let hex = id.bytes().all(|b| b.is_ascii_hexdigit());
        hex.then(|| id.to_ascii_uppercase())
    })
}

/// `doc` with `edits` of our own, which are neither tracked nor held back by its protection. The
/// engine only makes them by lifting that, so the settings are put back after.
fn with_marks(doc: &DocxDocument, edits: &[DocEdit], opts: &EditOptions) -> Result<DocxDocument> {
    let opts = EditOptions {
        force_unprotect: true,
        track_all_changes: false,
        ..opts.clone()
    };
    let (next, _) = doc.apply_edits_in_memory(edits, &opts)?;
    let rels = rels_of(doc, doc.main_part());
    let settings = rels.iter().find(|r| r.rel_type.ends_with("/settings"));
    let Some(settings) = settings.filter(|_| doc.protection().is_some()) else {
        return Ok(next);
    };
    let part = resolve_rel_target(doc.main_part(), &settings.target)?;
    let mut restore = RawSet::new(&part, "/w:settings", RawAction::Replace);
    let was = doc.raw_xml(&part, Some(&restore.xpath), None, None)?;
    restore.xml_fragment = Some(was.xml);
    let (next, _) = next.apply_edits_in_memory(&[DocEdit::RawSet(restore)], &opts)?;
    Ok(next)
}

/// Consecutive steps the engine takes as one batch.
#[derive(Default)]
struct StepRun {
    edits: Vec<DocEdit>,
    /// Each step's index with the number of edits up to and including its own.
    ends: Vec<(usize, usize)>,
    /// The real list behind each negative `num_id` of the request, which the engine itself
    /// forgets after a batch.
    lists: HashMap<i32, i32>,
    /// Added by the batches before and not deleted since.
    parts: Vec<EarlierPart>,
    /// Every `paraId` the request has seen in the body, and in headers, footers and notes.
    para_ids: [BTreeSet<String>; 2],
}

impl StepRun {
    fn push(&mut self, index: usize, edits: Vec<DocEdit>) {
        self.edits.extend(edits);
        self.ends.push((index, self.edits.len()));
    }

    /// Has the engine, which knows only the ids of its batch, not give out those of paragraphs
    /// deleted before it: marks after the text hold them until [`Self::unmark`]. Tells whether
    /// there are any.
    fn mark(&mut self, doc: &mut DocxDocument, opts: &EditOptions, stories: bool) -> Result<bool> {
        let (before, mut marks) = (self.para_ids.clone(), Vec::new());
        for (part, root) in story_parts(doc) {
            let story = usize::from(root != BODY_ROOT);
            let here = part_para_ids(doc, &part);
            let gone = before[story].difference(&here);
            let gone: String = gone
                .map(|id| format!("<gone:p paraId=\"{id}\"/>"))
                .collect();
            self.para_ids[story].extend(here);
            if !gone.is_empty() && (story == 0 || stories) {
                let mut mark = RawSet::new(&part, &format!("/{root}"), RawAction::Append);
                let ids = format!("<gone:ids xmlns:gone=\"urn:gone\">{gone}</gone:ids>");
                mark.xml_fragment = Some(ids);
                marks.push(DocEdit::RawSet(mark));
            }
        }
        if !marks.is_empty() {
            *doc = with_marks(doc, &marks, opts)?;
        }
        Ok(!marks.is_empty())
    }

    /// Takes the marks out again, also of a header the batch copied.
    fn unmark(doc: &mut DocxDocument, opts: &EditOptions) -> Result<()> {
        const MARK: &str = "//gone:ids";
        let mut parts = story_parts(doc);
        parts.retain(|part, _| {
            let found = doc.raw_xml(part, Some(MARK), None, None);
            found.is_ok_and(|found| found.matches > 0)
        });
        let cut = |part: &String| DocEdit::RawSet(RawSet::new(part, MARK, RawAction::Remove));
        *doc = with_marks(doc, &parts.keys().map(cut).collect::<Vec<_>>(), opts)?;
        Ok(())
    }

    /// Replaces the negative `num_id`s in `edits` by those of the lists they stand for.
    fn share_lists(
        &mut self,
        doc: &DocxDocument,
        edits: &mut [DocEdit],
        ends: &[(usize, usize)],
    ) -> Result<(), StepError> {
        let first = ends.iter().find(|&&(_, end)| {
            let mut found = false;
            each_list(&mut edits[..end], &mut |list| {
                found |= list.num_id.is_some_and(|id| id < 0);
            });
            found
        });
        let Some(&(index, _)) = first else {
            return Ok(());
        };
        let mut next = next_list_id(doc).map_err(|error| StepError {
            index: Some(index),
            error,
        })?;
        each_list(edits, &mut |list| {
            let group = list.num_id.filter(|id| *id < 0);
            if let Some(group) = group {
                list.num_id = self.lists.get(&group).copied();
            }
            // The engine makes a list for these, each numbered after the one before; a restart
            // continues as the new list.
            if list.num_id.is_none_or(|id| id == 0) || list.start_override.is_some() {
                self.lists.extend(group.map(|group| (group, next)));
                next += 1;
            }
        });
        Ok(())
    }

    /// The edit of a `raw_set` step. Its `attr_value_from_op` counts the steps of the request,
    /// the engine's the edits of its batch; what a batch before added is written as a plain value.
    fn raw_set(&self, params: Value) -> Result<DocEdit> {
        let mut op: RawSet = serde_json::from_value(params)?;
        let Some(from) = op.attr_value_from_op else {
            return Ok(DocEdit::RawSet(op));
        };
        let here = self.ends.iter().find(|(index, _)| *index == from);
        let here = here.map(|(_, end)| end - 1);
        if let Some(at) = here.filter(|at| matches!(self.edits[*at], DocEdit::AddPart(_))) {
            op.attr_value_from_op = Some(at);
            return Ok(DocEdit::RawSet(op));
        }
        let earlier = self.parts.iter().find(|part| part.index == from);
        let Some(EarlierPart { added, .. }) = earlier else {
            bail!("attr_value_from_op {from} is not an earlier add_part whose part is still there");
        };
        ensure!(
            op.part_path
                .trim_start_matches('/')
                .eq_ignore_ascii_case(&added.parent_part),
            "attr_value_from_op {from} has a relationship of {:?}, not of {:?}",
            added.parent_part,
            op.part_path
        );
        ensure!(
            op.attr_value.is_none(),
            "pass attr_value or attr_value_from_op, not both"
        );
        (op.attr_value, op.attr_value_from_op) = (Some(added.rel_id.clone()), None);
        Ok(DocEdit::RawSet(op))
    }

    /// `error` of the edit `at`, with the step `attr_value_from_op` names and not its edit.
    fn by_step(
        error: anyhow::Error,
        at: usize,
        edits: &[DocEdit],
        ends: &[(usize, usize)],
    ) -> anyhow::Error {
        let DocEdit::RawSet(RawSet {
            attr_value_from_op: Some(from),
            ..
        }) = &edits[at]
        else {
            return error;
        };
        let step = ends.iter().find(|(_, end)| end - 1 == *from);
        let step = step.map_or(*from, |(index, _)| *index);
        let engine = format!("edit {at} (0-based): attr_value_from_op {from}");
        anyhow!(format!("{error:#}").replace(&engine, &format!("attr_value_from_op {step}")))
    }

    /// Applies the steps to `doc` in memory and adds what they did to `total`.
    fn apply(
        &mut self,
        doc: &mut DocxDocument,
        opts: &EditOptions,
        total: &mut EditOutcome,
    ) -> Result<(), StepError> {
        let mut edits = std::mem::take(&mut self.edits);
        let ends = std::mem::take(&mut self.ends);
        // a step that replaced the document whole may have come between
        self.parts.retain(|part| part.is_live(doc));
        if ends.is_empty() {
            return Ok(());
        }
        let unnamed = |error| StepError { index: None, error };
        self.share_lists(doc, &mut edits, &ends)?;
        let in_story = |edit: &DocEdit| {
            matches!(
                edit,
                DocEdit::EditHeaderFooter { .. } | DocEdit::EditNoteStory { .. }
            )
        };
        let stories = edits.iter().any(in_story);
        let marked = self.mark(doc, opts, stories).map_err(unnamed)?;
        // what the batch adds and deletes itself is in the document neither before nor after
        for (at, edit) in edits.iter().enumerate() {
            let DocEdit::RawSet(op) = edit else { continue };
            let mut texts = [&op.attr_name, &op.xml_fragment].into_iter().flatten();
            if !texts.any(|text| text.contains("paraId")) {
                continue;
            }
            // a step that fails is reported below
            if let Ok((made, _)) = doc.apply_edits_in_memory(&edits[..=at], opts) {
                for (part, root) in story_parts(&made) {
                    let story = usize::from(root != BODY_ROOT);
                    self.para_ids[story].extend(part_para_ids(&made, &part));
                }
            }
        }
        let Err(whole) = doc.apply_edits_in_memory(&edits, opts).map(|(next, done)| {
            *doc = next;
            total.applied += done.applied;
            total.tracked_revisions_added += done.tracked_revisions_added;
            total.skipped_revisions += done.skipped_revisions;
            total.created_paths.extend(done.created_paths);
            for path in &done.created_para_id_paths {
                self.para_ids[usize::from(!path.starts_with("/body/"))].extend(para_ids(path));
            }
            total
                .created_para_id_paths
                .extend(done.created_para_id_paths);
            self.parts.retain(|part| part.is_live(doc));
            // of two steps that add the same part, the one before was deleted
            let mut live = done.added_parts;
            for &(index, end) in ends.iter().rev() {
                let DocEdit::AddPart(op) = &edits[end - 1] else {
                    continue;
                };
                let path = op.part_path.trim_start_matches('/');
                if let Some(at) = live.iter().position(|added| added.part_path == path) {
                    let added = live.swap_remove(at);
                    let kind = op.rel_type.clone();
                    self.parts.push(EarlierPart { index, added, kind });
                }
            }
        }) else {
            return match marked {
                true => Self::unmark(doc, opts).map_err(unnamed),
                false => Ok(()),
            };
        };
        // The engine does not name the edit it refused. Every prefix that reaches it fails too.
        let upto = |end: usize| doc.apply_edits_in_memory(&edits[..end], opts);
        let failed = ends.partition_point(|&(_, end)| upto(end).is_ok());
        let (index, end) = ends[failed.min(ends.len() - 1)];
        Err(StepError {
            index: Some(index),
            error: Self::by_step(
                upto(end).err().unwrap_or(whole).into(),
                end - 1,
                &edits,
                &ends,
            ),
        })
    }
}

/// The edits of one step on `doc`, which only some of the ops look at.
fn step_edits(
    doc: &DocxDocument,
    step: &EditStep,
    scope: &PathScope,
    force_unprotect: bool,
) -> Result<Vec<DocEdit>> {
    fn from<T: serde::de::DeserializeOwned>(params: Value) -> Result<T> {
        Ok(serde_json::from_value(params)?)
    }
    let mut p = step.params.clone();
    Ok(vec![match step.op.as_str() {
        "add_part" => from::<AddPartParams>(p)?.edit()?,
        "page_setup" => return page_setup_edits(from(p)?),
        "style_upsert" => return style_edits(from(p)?),
        "columns_set" => columns_edit(from(p)?)?,
        "chart" => from::<ChartInsertParams>(p)?.edit(),
        "comments_edit" => comment_edit(from(p)?)?,
        "doc_defaults" => doc_defaults_edit(from(p)?),
        "equation_edit" => equation_edit(from(p)?)?,
        "header_footer" => header_footer_edit(from(p)?, scope)?,
        "notes_edit" => note_edit(from(p)?, scope)?,
        "properties_set" => properties_edit(doc, from(p)?),
        "protection_set" => protection_edit(doc, from(p)?, force_unprotect)?,
        "resize_image" => resize_edit(doc, from(p)?)?,
        "revisions_review" => revision_edit(from(p)?)?,
        "sdt_insert" => sdt_insert_edit(from(p)?)?,
        "sdt_set" => sdt_set_edit(from(p)?)?,
        "textbox_set" => textbox_edit(from(p)?)?,
        "track_revisions_set" => DocEdit::SetTrackRevisions {
            enabled: from::<TrackParams>(p)?.enabled,
        },
        "watermark_set" => watermark_edit(from(p)?)?,
        op => {
            p["op"] = json!(op);
            return batch_op_edits(from(p)?, scope);
        }
    }])
}

/// The steps [`step_rewrite`] takes, none of which can record what it changes.
const REWRITES: [&str; 5] = [
    "fill",
    "fields",
    "fields_update",
    "toc_update",
    "toc_insert",
];

/// The steps that rewrite the document by other means than edits, with what each reports.
fn step_rewrite(
    doc: &DocxDocument,
    step: &EditStep,
    opts: &EditOptions,
) -> Result<Option<(DocxDocument, Value)>> {
    let reopen = |bytes| DocxDocument::from_bytes(bytes, bitefoundry_docx::OpcConfig::default());
    Ok(Some(match step.op.as_str() {
        "fill" => {
            let vars = vars_from_json(&step.params["vars"])?;
            let (bytes, outcome) = doc.fill_bytes_with_options(&vars, opts)?;
            (reopen(bytes)?, serde_json::to_value(outcome)?)
        }
        "fields_update" => {
            let (next, updated) = doc.update_fields_in_memory(opts)?;
            (next, json!({ "updated": updated }))
        }
        "fields" => {
            let (doc, outcome) = field_refresh::refreshed(doc, opts)?;
            (doc, json!(outcome))
        }
        "toc_update" => {
            let (bytes, entries, iterations) = toc_update::converge_toc_bytes(doc, opts)?;
            let result = json!({ "entries": entries, "iterations": iterations, "converged": true });
            (reopen(bytes)?, result)
        }
        "toc_insert" => {
            let p: TocInsertParams = serde_json::from_value(step.params.clone())?;
            let edit = DocEdit::InsertToc {
                after_path: after_path(p.after.as_deref())?,
                min_level: p.min_level,
                max_level: p.max_level,
                use_hyperlinks: p.use_hyperlinks,
            };
            let (bytes, result) = toc_update::inserted_toc_bytes(doc, edit, opts)?;
            let result = json!({
                "created_path": result.created_path,
                "entries": result.entries,
                "iterations": result.iterations,
                "converged": result.converged,
            });
            (reopen(bytes)?, result)
        }
        _ => return Ok(None),
    }))
}

/// Applies `steps` in order in memory and saves the result once to `output` (default: in place),
/// or writes nothing when any step fails. Paths refer to the document after the steps before.
/// `force_unprotect` lifts the protection the file came with, not one a step sets.
pub fn edit_steps(
    path: &Path,
    output: Option<&Path>,
    steps: &[EditStep],
    options: StepOptions,
    scope: &PathScope,
) -> Result<StepsResult, StepError> {
    let whole = |error| StepError { index: None, error };
    let rewrites = |step: &EditStep| REWRITES.contains(&step.op.as_str());
    if let (Some(index), true) = (steps.iter().position(rewrites), options.track_changes) {
        return Err(StepError {
            index: Some(index),
            error: anyhow::anyhow!(
                "{} cannot be recorded as tracked changes; send it in a request without track_changes",
                steps[index].op
            ),
        });
    }
    if let ([step], true) = (steps, options.track_changes) {
        let action = step.params["action"].as_str().unwrap_or_default();
        if step.op == "table" && !matches!(action, "add_row" | "delete_row") {
            return Err(StepError {
                index: Some(0),
                error: anyhow::anyhow!(
                    "tracked changes on table edits currently support add_row and delete_row only"
                ),
            });
        }
    }
    let mut doc = open(path).map_err(whole)?;
    let signed = doc.outline().digitally_signed;
    let mut opts = EditOptions {
        author: options.author.unwrap_or_else(default_author),
        timestamp_utc: None,
        strip_signatures: options.strip_signatures,
        force_unprotect: options.force_unprotect,
        track_all_changes: options.track_changes,
    };
    let (mut total, mut results) = (EditOutcome::default(), Vec::new());
    let mut run = StepRun::default();
    for (index, step) in steps.iter().enumerate() {
        let at = |error| StepError {
            index: Some(index),
            error,
        };
        // These read the document or replace it whole, so the steps before must be in it. An added
        // part of a batch before is looked for after every step, as one could delete it and the
        // next give its name and id to another.
        let sets_protection = step.op == "protection_set";
        if sets_protection
            || !run.parts.is_empty()
            || rewrites(step)
            || matches!(step.op.as_str(), "properties_set" | "resize_image")
        {
            run.apply(&mut doc, &opts, &mut total)?;
        }
        let marked = rewrites(step) && run.mark(&mut doc, &opts, false).map_err(at)?;
        if let Some((next, mut result)) = step_rewrite(&doc, step, &opts).map_err(at)? {
            doc = next;
            if marked {
                StepRun::unmark(&mut doc, &opts).map_err(at)?;
            }
            total.applied += 1;
            let created = result["created_path"].as_str().map(str::to_owned);
            total.created_paths.extend(created);
            result["op_index"] = json!(index);
            result["op"] = json!(step.op);
            results.push(result);
            continue;
        }
        let edits = match step.op.as_str() {
            "raw_set" => run.raw_set(step.params.clone()).map(|edit| vec![edit]),
            _ => step_edits(&doc, step, scope, opts.force_unprotect),
        };
        match edits {
            Ok(edits) => run.push(index, edits),
            Err(error) => {
                // A step before this one that fails is the first failure.
                run.apply(&mut doc, &opts, &mut total)?;
                return Err(at(error));
            }
        }
        if sets_protection {
            run.apply(&mut doc, &opts, &mut total)?;
            opts.force_unprotect = false;
        }
    }
    run.apply(&mut doc, &opts, &mut total)?;
    run.parts.sort_by_key(|part| part.index);
    total.added_parts = run.parts.into_iter().map(|part| part.added).collect();
    let save = EditOptions {
        strip_signatures: options.strip_signatures,
        ..EditOptions::default()
    };
    let output = output.unwrap_or(path);
    doc.apply_edits_save(output, &[], &save)
        .map_err(|e| whole(e.into()))?;
    total.signature_stripped = signed && !doc.outline().digitally_signed;
    Ok(StepsResult {
        output: shown(output),
        outcome: total,
        results,
    })
}

/// Inserts the image file at `image_path` as an inline picture and saves to `output` (default:
/// in place).
pub fn insert_image(
    path: &Path,
    image_path: &Path,
    output: Option<&Path>,
    mut params: InsertImageParams,
) -> Result<EditResult> {
    let (author, strip, force) = (
        params.author.take(),
        params.strip_signatures,
        params.force_unprotect,
    );
    let edit = image_edit(image_path, params)?;
    save_edit(path, output, vec![edit], author, strip, force, false)
}

/// One image deletion, as sent by `docx image delete`, MCP and HTTP.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct DeleteImageParams {
    /// Paragraph that holds the image.
    pub target: String,
    /// 0-based image in that paragraph.
    #[serde(default)]
    pub drawing_index: usize,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub strip_signatures: bool,
    #[serde(default)]
    pub force_unprotect: bool,
}

/// Deletes image `drawing_index` of the paragraph `target` and saves to `output` (default: in
/// place).
pub fn delete_image(
    path: &Path,
    output: Option<&Path>,
    params: DeleteImageParams,
) -> Result<EditResult> {
    let edit = DocEdit::DeleteImage {
        path: params.target,
        drawing_index: params.drawing_index,
    };
    let (author, strip, force) = (
        params.author,
        params.strip_signatures,
        params.force_unprotect,
    );
    save_edit(path, output, vec![edit], author, strip, force, false)
}

fn mm_emu(mm: f64) -> Result<u64> {
    let emu = (mm * 36_000.).round();
    ensure!(
        mm.is_finite() && (1.0..u64::MAX as f64).contains(&emu),
        "invalid size {mm} mm"
    );
    Ok(emu as u64)
}

fn image_edit(image_path: &Path, params: InsertImageParams) -> Result<DocEdit> {
    let width_emu = match params.width_mm {
        Some(mm) if mm.is_finite() && mm > 0.0 && mm <= 500.0 => Some(mm_emu(mm)?),
        Some(mm) => bail!("image width {mm} mm is outside 0..=500 mm"),
        None => None,
    };
    let height_emu = params.height_mm.map(mm_emu).transpose()?;
    let image_bytes = read_bounded(image_path, MAX_BINARY_BYTES)?;

    let extension = image_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_lowercase();
    let alt_name = params.alt_name;
    Ok(match params.action {
        ImageAction::Replace => DocEdit::ReplaceImage {
            path: need(params.target, "target")?,
            drawing_index: params.drawing_index,
            image_bytes,
            extension,
            alt_name,
        },
        ImageAction::Inline => DocEdit::InsertInlineImage {
            path: need(params.target, "target")?,
            at_char: params.at_char,
            image_bytes,
            extension,
            width_emu,
            height_emu,
            alt_name,
        },
        ImageAction::Insert => DocEdit::InsertImage {
            after_path: after_path(params.after.as_deref())?,
            image_bytes,
            extension,
            width_emu,
            height_emu,
            alt_name: alt_name.or_else(|| image_path.file_name()?.to_str().map(str::to_owned)),
        },
    })
}

/// Writes the document at `path` as a PDF to `output`. A signed document exports like any
/// other: it is only read.
pub fn export_pdf(path: &Path, output: &Path) -> Result<PdfExportOutcome> {
    export_pdf_as(path, output, MarkupView::NoMarkup, None)
}

/// [`export_pdf`] with tracked changes printed as `markup` says, of only the 1-based `pages`
/// such as `1,3-5` when given.
pub fn export_pdf_as(
    path: &Path,
    output: &Path,
    markup: MarkupView,
    pages: Option<&str>,
) -> Result<PdfExportOutcome> {
    let docx = open(path)?;
    let mut outcome = pdf::export_pdf_range_as(&docx, Some(path), output, markup, pages)?;
    outcome.output = shown(output);
    Ok(outcome)
}

/// How `docx export` and `docx render` print tracked changes, as the CLI, MCP and HTTP name it:
/// `none` (also when unset) as if every change was accepted, `simple` with a bar beside each
/// changed paragraph, `all` with the insertions and deletions marked too.
pub fn markup_view(raw: Option<&str>) -> Result<MarkupView> {
    match raw {
        None | Some("none") => Ok(MarkupView::NoMarkup),
        Some("simple") => Ok(MarkupView::Simple),
        Some("all") => Ok(MarkupView::All),
        Some("original") => Ok(MarkupView::Original),
        Some(other) => {
            bail!("markup {other:?} is not none, simple or all. Use original for pre-edit text")
        }
    }
}

/// Writes the pages of the document at `path` that `pages` selects (`"1,3-5"`; all without it)
/// to `out_dir` as `page-001.png`, ...; see [`render_png::render_pages`].
pub fn render_pages(
    path: &Path,
    out_dir: &Path,
    pages: Option<&str>,
    markup: MarkupView,
) -> Result<RenderPagesOutcome> {
    let mut outcome = render_png::render_pages(&open(path)?, out_dir, pages, markup)?;
    outcome.out_dir = shown(out_dir);
    for page in &mut outcome.pages {
        page.path = shown(Path::new(&page.path));
    }
    Ok(outcome)
}

/// The pages of the document at `path` as images in memory; see [`render_png::preview`].
pub fn preview(path: &Path, options: &PreviewOptions, draw: bool) -> Result<Preview> {
    render_png::preview(&open(path)?, options, draw)
}

#[derive(Debug, Serialize)]
pub struct GridExport {
    pub output: String,
    pub bytes_written: usize,
    #[serde(flatten)]
    pub preview: Preview,
}

/// Writes the pages that `options` name side by side to the PNG file `output`.
pub fn export_grid(path: &Path, output: &Path, options: &PreviewOptions) -> Result<GridExport> {
    if same_file(path, output) {
        bail!("output {} is the document itself", shown(output));
    }
    let preview = preview(path, options, true)?;
    let png = preview.images.first().context("no pages to draw")?;
    write_replacing(output, png)?;
    Ok(GridExport {
        output: shown(output),
        bytes_written: png.len(),
        preview,
    })
}

#[derive(Debug, Serialize)]
pub struct ImportMdResult {
    pub output: String,
}

/// An export as text: `content` when it was returned, `output` when it was written to a file.
#[derive(Debug, Serialize)]
pub struct ExportTextResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    pub bytes: usize,
}

impl ExportTextResult {
    /// `{ "<key>": content, "bytes": n }`, as MCP and HTTP return an export that is not a file.
    pub fn keyed(&self, key: &str) -> Value {
        json!({ key: self.content, "bytes": self.bytes })
    }
}

pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    canonicalize_existing_ancestor(a) == canonicalize_existing_ancestor(b)
}

// Only the system alias is trusted. Keep every user-selected component for no-follow.
fn output_path(path: &Path) -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    for prefix in ["/var", "/tmp", "/etc"] {
        if let Ok(rest) = path.strip_prefix(prefix) {
            if !rest.as_os_str().is_empty() {
                return Ok(fs::canonicalize(prefix)?.join(rest));
            }
        }
    }
    Ok(path.to_owned())
}

/// Callers must control the parent directories throughout replacement.
pub(crate) fn write_replacing(dst: &Path, data: &[u8]) -> Result<()> {
    bitefoundry_runtime::util::write_atomic_no_follow(&output_path(dst)?, data)
        .with_context(|| format!("cannot write {}", shown(dst)))
}

/// Writes the UTF-8 Markdown file `md_path` as a new document to `dst_docx`.
pub fn import_md(md_path: &Path, dst_docx: &Path) -> Result<ImportMdResult> {
    if same_file(md_path, dst_docx) {
        bail!("output {} is the Markdown file itself", shown(dst_docx));
    }
    let markdown = read_text(md_path)?;
    import_markdown(&markdown, Some(md_dir(md_path)), dst_docx)
}

/// Writes Markdown text (GFM tables, footnotes, strikethrough) as a new document to `dst_docx`.
/// An image stays a link to its file: no file is read.
pub fn import_md_str(markdown: &str, dst_docx: &Path) -> Result<ImportMdResult> {
    import_markdown(markdown, None, dst_docx)
}

/// With `base_dir`, an image at a relative path inside it is read into the document.
fn import_markdown(
    markdown: &str,
    base_dir: Option<&Path>,
    dst_docx: &Path,
) -> Result<ImportMdResult> {
    let doc = markdown_tree(markdown, base_dir);
    DocxDocument::from_markdown_doc_save(&doc, dst_docx)?;
    Ok(ImportMdResult {
        output: shown(dst_docx),
    })
}

fn markdown_tree(markdown: &str, base_dir: Option<&Path>) -> MarkdownDoc {
    let markdown = markdown.strip_prefix('\u{feff}').unwrap_or(markdown);
    let image = |url: &str| base_dir.and_then(|dir| md_image(dir, url));
    md_import::parse_markdown_with(markdown, &image)
}

/// The directory relative images of the Markdown file `md_path` are read from.
fn md_dir(md_path: &Path) -> &Path {
    match md_path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    }
}

/// Writes Markdown text, whose relative images are read from the directory of `md_path` when
/// given, as a document to `output`, which must not exist yet. A table that ends the text also
/// ends the document, without the empty paragraph [`import_md`] adds.
pub fn create_from_markdown(
    markdown: &str,
    md_path: Option<&Path>,
    output: &Path,
) -> Result<NewResult> {
    let options = MarkdownBuildOptions {
        omit_trailing_empty_para_after_table: true,
    };
    let tree = markdown_tree(markdown, md_path.map(md_dir));
    let bytes = DocxDocument::from_markdown_doc_bytes_with_options(&tree, &options)?;
    write_new(output, &bytes)?;
    Ok(NewResult {
        output: shown(output),
    })
}

/// The picture at the relative `url` inside `dir` with its extension, or `None` for a URL that
/// is absolute, remote or leaves `dir`, a linked or missing file, or another format.
fn md_image(dir: &Path, url: &str) -> Option<(Vec<u8>, String)> {
    let raw = Path::new(url);
    let relative = raw
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    if !relative || url.starts_with("//") || url.contains("://") {
        return None;
    }
    path_scope::check_unlinked(&dir.join(raw), Some(dir)).ok()?;
    let path = path_scope::PathScope::new(dir, true)
        .ok()?
        .resolve(raw, true)
        .ok()?;
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let picture = matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp"
    );
    picture.then_some(())?;
    Some((read_bounded(&path, MAX_BINARY_BYTES).ok()?, ext))
}

/// [`import_md`] or [`import_md_str`], as MCP and HTTP send them: exactly one of the two.
pub fn import_md_from(
    md_path: Option<&Path>,
    markdown: Option<&str>,
    dst_docx: &Path,
) -> Result<ImportMdResult> {
    match (md_path, markdown) {
        (Some(path), None) => import_md(path, dst_docx),
        (None, Some(text)) => import_md_str(text, dst_docx),
        _ => bail!("pass exactly one of markdown_path and markdown"),
    }
}

/// The document as clean GFM, returned, or written to `output`, which must not be the document.
pub fn export_md(
    src_docx: &Path,
    revisions: MarkdownRevisionView,
    output: Option<&Path>,
) -> Result<ExportTextResult> {
    let markdown = open(src_docx)?.to_clean_markdown(&CleanMarkdownOptions {
        revisions,
        ..Default::default()
    });
    let bytes = markdown.len();
    let Some(dst) = output else {
        return Ok(ExportTextResult {
            content: Some(markdown),
            output: None,
            bytes,
        });
    };
    if same_file(src_docx, dst) {
        bail!("output {} is the document itself", shown(dst));
    }
    write_replacing(dst, markdown.as_bytes())?;
    Ok(ExportTextResult {
        content: None,
        output: Some(shown(dst)),
        bytes,
    })
}

/// The document as RTF, returned, or written to `output`, which must not be the document.
pub fn export_rtf(src_docx: &Path, output: Option<&Path>) -> Result<ExportTextResult> {
    let rtf = open(src_docx)?.to_rtf()?;
    let bytes = rtf.len();
    let Some(dst) = output else {
        return Ok(ExportTextResult {
            content: Some(rtf),
            output: None,
            bytes,
        });
    };
    if same_file(src_docx, dst) {
        bail!("output {} is the document itself", shown(dst));
    }
    write_replacing(dst, rtf.as_bytes())?;
    Ok(ExportTextResult {
        content: None,
        output: Some(shown(dst)),
        bytes,
    })
}

/// Paper, margins and page numbering of one section, as sent by `docx page-setup`, MCP and HTTP.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PageSetupParams {
    pub after: Option<String>,
    pub break_type: Option<SectionBreakType>,
    pub delete_section_break: bool,
    pub page_borders: Option<PageBorders>,
    pub clear_page_borders: bool,
    pub page_background: Option<String>,
    pub clear_page_background: bool,
    pub vertical_align: Option<PageVerticalAlign>,
    pub clear_vertical_align: bool,
    pub line_numbering: Option<LineNumbering>,
    pub clear_line_numbering: bool,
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
    /// Edit a protected document anyway and remove its protection from the output.
    pub force_unprotect: bool,
}

/// Millimetres as twips. Only the top and bottom margin may be negative.
fn mm_twips(mm: Option<f32>, name: &str, signed: bool) -> Result<Option<i32>> {
    match mm {
        Some(v) if v.is_finite() && (signed || v >= 0.0) => {
            let value = (f64::from(v) * 1440.0 / 25.4).round();
            ensure!(
                (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&value),
                "{name} margin out of range"
            );
            Ok(Some(value as i32))
        }
        Some(v) => bail!("{name} margin {v} mm is not a length"),
        None => Ok(None),
    }
}

/// The edits of a page setup change.
fn page_setup_edits(params: PageSetupParams) -> Result<Vec<DocEdit>> {
    let mut edits = Vec::new();
    if params.delete_section_break {
        edits.push(DocEdit::DeleteSectionBreak {
            section_index: need(params.section_index, "section_index")?,
        });
    } else if params.after.is_some() || params.break_type.is_some() {
        edits.push(DocEdit::InsertSectionBreak {
            after_path: need(params.after, "after")?,
            break_type: params.break_type.unwrap_or_default(),
        });
    }
    if params.page_borders.is_some()
        || params.clear_page_borders
        || params.page_background.is_some()
        || params.clear_page_background
        || params.vertical_align.is_some()
        || params.clear_vertical_align
        || params.line_numbering.is_some()
        || params.clear_line_numbering
    {
        edits.push(DocEdit::SetPageDecorations {
            section_index: params.section_index,
            page_borders: prop_change(params.page_borders, params.clear_page_borders),
            page_background: prop_change(params.page_background, params.clear_page_background),
            vertical_align: prop_change(params.vertical_align, params.clear_vertical_align),
            line_numbering: prop_change(params.line_numbering, params.clear_line_numbering),
        });
    }
    if edits.is_empty()
        || params.paper.is_some()
        || params.landscape.is_some()
        || params.different_first_page.is_some()
        || params.page_num_start.is_some()
        || params.clear_page_num_start
        || params.page_num_fmt.is_some()
        || params.clear_page_num_fmt
        || [
            params.margin_top_mm,
            params.margin_bottom_mm,
            params.margin_left_mm,
            params.margin_right_mm,
            params.margin_header_mm,
            params.margin_footer_mm,
            params.margin_gutter_mm,
        ]
        .iter()
        .any(Option::is_some)
    {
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
        let unsigned =
            |mm, name| Ok::<_, anyhow::Error>(mm_twips(mm, name, false)?.map(|v| v as u32));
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
        edits.push(edit);
    }
    Ok(edits)
}

/// Changes the paper, margins or page numbering of one section and saves to `output` (default:
/// in place).
pub fn page_setup(
    path: &Path,
    output: Option<&Path>,
    mut params: PageSetupParams,
) -> Result<EditResult> {
    let author = params.author.take();
    let (strip, force) = (params.strip_signatures, params.force_unprotect);
    let edits = page_setup_edits(params)?;
    save_edit(path, output, edits, author, strip, force, false)
}

/// One header or footer change, as sent by `docx header`, `docx footer`, MCP and HTTP: exactly
/// one of `text` / `page_numbers`, `clear`, `inherit` or ordered `edits`.
#[derive(Debug, Clone, Deserialize)]
pub struct HeaderFooterParams {
    pub edits: Option<Vec<Value>>,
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
    header_footer_with(path, output, params, false)
}

/// [`header_footer`] that, with `force_unprotect`, edits a protected document anyway and removes
/// its protection from the output.
pub fn header_footer_with(
    path: &Path,
    output: Option<&Path>,
    params: HeaderFooterParams,
    force_unprotect: bool,
) -> Result<EditResult> {
    header_footer_scoped(
        path,
        output,
        Forced {
            params,
            force_unprotect,
        },
        &PathScope::default(),
    )
}

/// The edit of a header or footer change; `scope` resolves the images of its ordered edits.
fn header_footer_edit(params: HeaderFooterParams, scope: &PathScope) -> Result<DocEdit> {
    let sets = params.text.is_some() || params.page_numbers.is_some();
    let edit = if let Some(ops) = params.edits {
        if sets || params.clear || params.inherit || params.align.is_some() {
            bail!("edits replaces text, page_numbers, clear or inherit");
        }
        DocEdit::EditHeaderFooter {
            section_index: params.section_index,
            kind: params.kind,
            slot: params.slot,
            edits: ordered_edits(scope, ops)?,
        }
    } else {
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
        DocEdit::SetHeaderFooter {
            section_index: params.section_index,
            kind: params.kind,
            slot: params.slot,
            action,
        }
    };
    Ok(edit)
}

pub fn header_footer_scoped(
    path: &Path,
    output: Option<&Path>,
    forced: Forced<HeaderFooterParams>,
    scope: &PathScope,
) -> Result<EditResult> {
    let Forced {
        mut params,
        force_unprotect,
    } = forced;
    let (author, strip) = (params.author.take(), params.strip_signatures);
    let edit = header_footer_edit(params, scope)?;
    save_edit(
        path,
        output,
        vec![edit],
        author,
        strip,
        force_unprotect,
        false,
    )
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
    pub edits: Option<Vec<Value>>,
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
    notes_edit_with(path, output, params, false)
}

/// [`notes_edit`] that, with `force_unprotect`, edits a protected document anyway and removes its
/// protection from the output.
pub fn notes_edit_with(
    path: &Path,
    output: Option<&Path>,
    params: NoteEditParams,
    force_unprotect: bool,
) -> Result<EditResult> {
    notes_edit_scoped(
        path,
        output,
        Forced {
            params,
            force_unprotect,
        },
        &PathScope::default(),
    )
}

/// The edit of a note change; `scope` resolves the images of its ordered edits.
fn note_edit(params: NoteEditParams, scope: &PathScope) -> Result<DocEdit> {
    let kind = params.kind;
    let edit = if let Some(ops) = params.edits {
        if params.text.is_some() || params.action != "edit" {
            bail!("edits requires edit without text");
        }
        DocEdit::EditNoteStory {
            kind,
            id: need(params.id, "id")?,
            edits: ordered_edits(scope, ops)?,
        }
    } else {
        match params.action.as_str() {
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
        }
    };
    Ok(edit)
}

pub fn notes_edit_scoped(
    path: &Path,
    output: Option<&Path>,
    forced: Forced<NoteEditParams>,
    scope: &PathScope,
) -> Result<EditResult> {
    let Forced {
        mut params,
        force_unprotect,
    } = forced;
    let (author, strip) = (params.author.take(), params.strip_signatures);
    let edit = note_edit(params, scope)?;
    save_edit(
        path,
        output,
        vec![edit],
        author,
        strip,
        force_unprotect,
        false,
    )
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
    /// Edit a protected document anyway and remove its protection from the output.
    #[serde(default)]
    pub force_unprotect: bool,
}

/// The edit that resizes an image of `doc`, whose size a side that is not given follows.
fn resize_edit(doc: &DocxDocument, params: ResizeImageParams) -> Result<DocEdit> {
    let target = target_in(doc, Some(&params.target))?;
    // The side that was not given follows the image's present aspect ratio: `new * other / of`.
    let keep_ratio = |new: u64, width_given: bool| -> Result<u64> {
        let GetContent::Paragraph(p) = doc.get(&target)? else {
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
        ensure!(scaled > 0, "scaled image size rounds to zero");
        u64::try_from(scaled).context("scaled image size out of range")
    };
    let (width, height) = match (
        params.width_mm.map(f64::from).map(mm_emu).transpose()?,
        params.height_mm.map(f64::from).map(mm_emu).transpose()?,
    ) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, keep_ratio(w, true)?),
        (None, Some(h)) => (keep_ratio(h, false)?, h),
        (None, None) => bail!("pass width_mm, height_mm or both"),
    };
    Ok(DocEdit::ResizeImage {
        path: target.to_path_string(),
        drawing_index: params.drawing_index,
        width_emu: width,
        height_emu: height,
    })
}

/// Resizes one inline image and saves to `output` (default: in place).
pub fn resize_image(
    path: &Path,
    output: Option<&Path>,
    params: ResizeImageParams,
) -> Result<EditResult> {
    let opts = EditOptions {
        author: params.author.clone().unwrap_or_else(default_author),
        strip_signatures: params.strip_signatures,
        force_unprotect: params.force_unprotect,
        ..EditOptions::default()
    };
    let doc = open(path)?;
    let edit = resize_edit(&doc, params)?;
    save_document(&doc, output.unwrap_or(path), &[edit], &opts)
}

/// The fields of every story and the table of contents, when the document has one.
#[derive(Debug, Serialize)]
pub struct FieldsResult {
    pub fields: Vec<FieldItem>,
    pub toc: Option<TocInfo>,
}

pub fn fields(path: &Path) -> Result<FieldsResult> {
    let doc = open(path)?;
    Ok(FieldsResult {
        fields: doc.fields().to_vec(),
        toc: doc.inspect_toc(),
    })
}

/// Mail merge: one document per record in `out_dir`, the records read from the file `data` or
/// given as `records` (exactly one of the two). See [`merge_cli::run_merge`].
pub fn merge(
    template: &Path,
    data: Option<&Path>,
    records: Option<&Value>,
    out_dir: &Path,
    params: &MergeParams,
) -> Result<MergeBatchResult> {
    let records = merge_cli::records_from(data, records)?;
    merge_cli::run_merge(template, data, &records, out_dir, params)
}

/// Rebuilds the entries and page numbers of the existing table of contents and saves to
/// `output` (default: in place). See [`toc_update::update_toc`].
pub fn toc_update(
    path: &Path,
    output: Option<&Path>,
    force_unprotect: bool,
    strip_signatures: bool,
) -> Result<TocUpdateResult> {
    let opts = EditOptions {
        force_unprotect,
        strip_signatures,
        ..EditOptions::default()
    };
    toc_update::update_toc(path, output.unwrap_or(path), &opts)
}

fn toc_min() -> u8 {
    1
}

fn toc_max() -> u8 {
    3
}

fn yes() -> bool {
    true
}

/// A new table of contents, as sent by `docx toc insert`, MCP and HTTP.
#[derive(Debug, Clone, Deserialize)]
pub struct TocInsertParams {
    /// Block the table of contents goes after; at the start of the body without one.
    #[serde(default)]
    pub after: Option<String>,
    /// Heading levels listed, 1 to 9.
    #[serde(default = "toc_min")]
    pub min_level: u8,
    #[serde(default = "toc_max")]
    pub max_level: u8,
    /// Whether each entry links to its heading.
    #[serde(default = "yes")]
    pub use_hyperlinks: bool,
    #[serde(default)]
    pub strip_signatures: bool,
    #[serde(default)]
    pub force_unprotect: bool,
}

/// Adds a table of contents with its entries and page numbers and saves to `output` (default:
/// in place). See [`toc_update::insert_toc`].
pub fn toc_insert(
    path: &Path,
    output: Option<&Path>,
    params: TocInsertParams,
) -> Result<TocInsertResult> {
    let opts = EditOptions {
        force_unprotect: params.force_unprotect,
        strip_signatures: params.strip_signatures,
        ..EditOptions::default()
    };
    toc_update::insert_toc(
        path,
        output.unwrap_or(path),
        after_path(params.after.as_deref())?,
        params.min_level,
        params.max_level,
        params.use_hyperlinks,
        &opts,
    )
}

/// The text watermark of the document, or `null` without one.
#[derive(Debug, Serialize)]
pub struct WatermarkResult {
    pub watermark: Option<WatermarkSpec>,
}

pub fn watermark(path: &Path) -> Result<WatermarkResult> {
    Ok(WatermarkResult {
        watermark: open(path)?.watermark().cloned(),
    })
}

/// Sets the text watermark (`text`) or removes it (`clear`): exactly one of the two.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct WatermarkParams {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub clear: bool,
    #[serde(default)]
    pub font: Option<String>,
    /// `RRGGBB`, with or without a leading `#`.
    #[serde(default)]
    pub color: Option<String>,
    /// `false` lays the text level instead of across the page.
    #[serde(default)]
    pub diagonal: Option<bool>,
    #[serde(default)]
    pub semitransparent: Option<bool>,
    /// 0-based section; every section when absent.
    #[serde(default)]
    pub section_index: Option<usize>,
    #[serde(default)]
    pub strip_signatures: bool,
    #[serde(default)]
    pub force_unprotect: bool,
}

/// `RRGGBB` in capitals from `RRGGBB` or `#RRGGBB`.
pub fn hex_rgb(raw: &str) -> Result<String> {
    let hex = raw.trim().trim_start_matches('#');
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("color {raw:?} is not RRGGBB");
    }
    Ok(hex.to_ascii_uppercase())
}

/// The edit that sets or clears the watermark.
fn watermark_edit(params: WatermarkParams) -> Result<DocEdit> {
    let action = match (params.text, params.clear) {
        (Some(_), true) => bail!("pass text or clear, not both"),
        (None, false) => bail!("pass text to set the watermark, or clear to remove it"),
        (None, true) => WatermarkAction::Clear,
        (Some(text), false) if text.trim().is_empty() => bail!("watermark text is empty"),
        (Some(text), false) => WatermarkAction::Set(WatermarkSpec {
            text,
            font: params.font,
            color: params.color.as_deref().map(hex_rgb).transpose()?,
            diagonal: params.diagonal.unwrap_or(true),
            semitransparent: params.semitransparent.unwrap_or(true),
        }),
    };
    let edit = DocEdit::SetWatermark {
        section_index: params.section_index,
        action,
    };
    Ok(edit)
}

/// Sets or clears the text watermark and saves to `output` (default: in place).
pub fn set_watermark(
    path: &Path,
    output: Option<&Path>,
    params: WatermarkParams,
) -> Result<EditResult> {
    let (strip, force) = (params.strip_signatures, params.force_unprotect);
    let edit = watermark_edit(params)?;
    save_edit(path, output, vec![edit], None, strip, force, false)
}

/// The text columns of a section: `num` columns `space_twips` apart (default 720), of equal
/// width unless `widths_twips` gives the width of each.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ColumnsParams {
    pub num: u16,
    /// 0-based section; the final one when absent.
    #[serde(default)]
    pub section_index: Option<usize>,
    #[serde(default)]
    pub space_twips: Option<u32>,
    /// Draw a line between the columns.
    #[serde(default)]
    pub sep: bool,
    #[serde(default)]
    pub widths_twips: Option<Vec<u32>>,
    #[serde(default)]
    pub strip_signatures: bool,
    #[serde(default)]
    pub force_unprotect: bool,
}

/// The edit that sets the columns of a section.
fn columns_edit(params: ColumnsParams) -> Result<DocEdit> {
    let widths = params.widths_twips.unwrap_or_default();
    let space = params.space_twips.unwrap_or(720);
    if !widths.is_empty() && widths.len() != usize::from(params.num) {
        let (listed, num) = (widths.len(), params.num);
        bail!("{listed} widths are listed for {num} columns");
    }
    let col = |(i, &width_twips): (usize, &u32)| ColumnSpec {
        width_twips,
        space_twips: if i + 1 < widths.len() { space } else { 0 },
    };
    let edit = DocEdit::SetSectionColumns {
        section_index: params.section_index,
        columns: SectionColumns {
            num: params.num,
            equal_width: widths.is_empty(),
            space_twips: space,
            sep: params.sep,
            cols: widths.iter().enumerate().map(col).collect(),
        },
    };
    Ok(edit)
}

/// Sets the text columns of a section and saves to `output` (default: in place).
pub fn set_columns(
    path: &Path,
    output: Option<&Path>,
    params: ColumnsParams,
) -> Result<EditResult> {
    let (strip, force) = (params.strip_signatures, params.force_unprotect);
    let edit = columns_edit(params)?;
    save_edit(path, output, vec![edit], None, strip, force, false)
}

/// The text boxes of the main part, in document order.
#[derive(Debug, Serialize)]
pub struct TextboxListResult {
    pub textboxes: Vec<TextboxItem>,
}

pub fn textboxes(path: &Path) -> Result<TextboxListResult> {
    Ok(TextboxListResult {
        textboxes: open(path)?.textboxes().to_vec(),
    })
}

/// Insert, set or delete a text box. Insertion targets the anchor paragraph.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TextboxSetParams {
    pub target: String,
    pub action: Option<String>,
    pub paragraphs: Option<Vec<String>>,
    pub width_mm: Option<f64>,
    pub height_mm: Option<f64>,
    pub x_mm: Option<f64>,
    pub y_mm: Option<f64>,
    pub wrap: Option<String>,
    pub wrap_side: Option<WrapSide>,
    pub fill_color: Option<String>,
    pub border_color: Option<String>,
    #[serde(default)]
    pub strip_signatures: bool,
    #[serde(default)]
    pub force_unprotect: bool,
}

/// The edit of a text box change.
fn textbox_edit(params: TextboxSetParams) -> Result<DocEdit> {
    let target = params.target;
    let edit = match params.action.as_deref().unwrap_or("set") {
        "delete" => DocEdit::DeleteTextbox { target },
        "set" => DocEdit::SetTextboxText {
            target,
            paragraphs: need(params.paragraphs, "paragraphs")?,
        },
        "insert" => {
            let side = params.wrap_side.unwrap_or_default();
            let wrap = match params.wrap.as_deref().unwrap_or("square") {
                "square" => FloatingWrap::Square { side },
                "tight" => FloatingWrap::Tight { side },
                "through" => FloatingWrap::Through { side },
                "behind_text" => FloatingWrap::BehindText,
                "none" => FloatingWrap::None,
                "top_and_bottom" => FloatingWrap::TopAndBottom,
                other => bail!("unknown wrap {other:?}"),
            };
            let offset = |mm: Option<f64>| -> Result<i64> {
                let value = (mm.unwrap_or_default() * 36_000.).round();
                ensure!(
                    (i64::MIN as f64..i64::MAX as f64).contains(&value),
                    "invalid textbox offset"
                );
                Ok(value as i64)
            };
            DocEdit::InsertTextbox {
                path: target,
                paragraphs: need(params.paragraphs, "paragraphs")?,
                width_emu: mm_emu(need(params.width_mm, "width_mm")?)?,
                height_emu: mm_emu(need(params.height_mm, "height_mm")?)?,
                x_emu: offset(params.x_mm)?,
                y_emu: offset(params.y_mm)?,
                wrap,
                fill_color: params.fill_color,
                border_color: params.border_color,
            }
        }
        other => bail!("unknown textbox action {other:?}"),
    };
    Ok(edit)
}

/// Edits one text box in each branch it is written in, and saves to `output`
/// (default: in place).
pub fn set_textbox(
    path: &Path,
    output: Option<&Path>,
    params: TextboxSetParams,
) -> Result<EditResult> {
    let (strip, force) = (params.strip_signatures, params.force_unprotect);
    let edit = textbox_edit(params)?;
    save_edit(path, output, vec![edit], None, strip, force, false)
}

/// The equations of the body and its tables, in document order.
#[derive(Debug, Serialize)]
pub struct EquationsResult {
    pub equations: Vec<MathEquation>,
}

pub fn equations(path: &Path) -> Result<EquationsResult> {
    Ok(EquationsResult {
        equations: open(path)?.equations().to_vec(),
    })
}

/// The charts of the body and its tables, in document order.
#[derive(Debug, Serialize)]
pub struct ChartsResult {
    pub charts: Vec<ChartSummary>,
}

pub fn charts(path: &Path) -> Result<ChartsResult> {
    Ok(ChartsResult {
        charts: open(path)?.charts().to_vec(),
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EquationAction {
    /// Adds an equation at the end of the paragraph at `target`.
    #[default]
    Insert,
    /// Replaces the equation at `target`.
    Set,
    Delete,
}

/// An equation edit: `latex` added to the paragraph at `target` (`/body/p[2]`), with `display`
/// on a line of its own, or put in place of the equation at `target` (`/body/p[2]/math[1]`).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct EquationEditParams {
    pub action: EquationAction,
    pub target: String,
    pub latex: Option<String>,
    #[serde(default)]
    pub display: bool,
    #[serde(default)]
    pub strip_signatures: bool,
    #[serde(default)]
    pub force_unprotect: bool,
}

/// The edit of an equation change.
fn equation_edit(params: EquationEditParams) -> Result<DocEdit> {
    let (target, latex) = (params.target, params.latex);
    let edit = match (params.action, params.display) {
        (EquationAction::Insert, display) => DocEdit::InsertEquation {
            path: target,
            latex: need(latex, "latex")?,
            display,
        },
        (EquationAction::Set, false) => DocEdit::SetEquation {
            target,
            latex: need(latex, "latex")?,
        },
        (EquationAction::Delete, _) => DocEdit::DeleteEquation { target },
        (EquationAction::Set, true) => {
            bail!("display is for insert: set keeps the equation where it is")
        }
    };
    Ok(edit)
}

/// Inserts, replaces or deletes one equation and saves to `output` (default: in place).
pub fn edit_equation(
    path: &Path,
    output: Option<&Path>,
    params: EquationEditParams,
) -> Result<EditResult> {
    let (strip, force) = (params.strip_signatures, params.force_unprotect);
    let edit = equation_edit(params)?;
    save_edit(path, output, vec![edit], None, strip, force, false)
}

/// The content controls of the main part, in document order.
#[derive(Debug, Serialize)]
pub struct SdtListResult {
    pub sdts: Vec<SdtControl>,
}

pub fn sdts(path: &Path) -> Result<SdtListResult> {
    Ok(SdtListResult {
        sdts: open(path)?.sdts().to_vec(),
    })
}

/// The new value of one content control: exactly one of `checked`, `dropdown`, `date` and
/// `text`, by the kind of the control.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SdtSetParams {
    /// The control's path (`/body/sdt[1]`), `id:<w:id>` or `tag:<w:tag>`.
    pub selector: String,
    /// `set` (default) writes the value; `delete` removes the control.
    #[serde(default)]
    pub action: SdtSetAction,
    /// With `delete`: keep what the control holds in its place (default: true).
    #[serde(default)]
    pub keep_content: Option<bool>,
    #[serde(default)]
    pub checked: Option<bool>,
    #[serde(default)]
    pub dropdown: Option<String>,
    /// `YYYY-MM-DD` or `YYYY-MM-DDTHH:MM:SSZ`.
    #[serde(default)]
    pub date: Option<String>,
    /// Text a date control shows instead of the date in its own format.
    #[serde(default)]
    pub display_text: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub strip_signatures: bool,
    #[serde(default)]
    pub force_unprotect: bool,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SdtSetAction {
    #[default]
    Set,
    Delete,
}

/// The value the value fields of `sdt set` and `sdt insert` name, or `None` without any.
fn sdt_value(
    checked: Option<bool>,
    dropdown: Option<String>,
    date: Option<String>,
    display_text: Option<String>,
    text: Option<String>,
) -> Result<Option<SdtValue>> {
    if display_text.is_some() && date.is_none() {
        bail!("display_text goes with date");
    }
    Ok(Some(match (checked, dropdown, date, text) {
        (None, None, None, None) => return Ok(None),
        (Some(checked), None, None, None) => SdtValue::Checkbox(checked),
        (None, Some(item), None, None) => SdtValue::Dropdown(item),
        (None, None, Some(full_date), None) => SdtValue::Date {
            full_date,
            display_text,
        },
        (None, None, None, Some(text)) => SdtValue::Text(text),
        _ => bail!("pass only one of checked, dropdown, date and text"),
    }))
}

/// The edit that sets or deletes a content control.
fn sdt_set_edit(params: SdtSetParams) -> Result<DocEdit> {
    let (date, shown_as) = (params.date, params.display_text);
    let value = sdt_value(params.checked, params.dropdown, date, shown_as, params.text)?;
    let selector = params.selector;
    let edit = match (params.action, value) {
        (SdtSetAction::Set, Some(value)) => DocEdit::SetSdtValue { selector, value },
        (SdtSetAction::Set, None) => bail!("pass exactly one of checked, dropdown, date and text"),
        (SdtSetAction::Delete, None) => DocEdit::DeleteSdt {
            selector,
            keep_content: params.keep_content.unwrap_or(true),
        },
        (SdtSetAction::Delete, Some(_)) => bail!("delete takes no value"),
    };
    Ok(edit)
}

/// Sets the value of one content control, or deletes it, and saves to `output` (default: in
/// place).
pub fn set_sdt(path: &Path, output: Option<&Path>, params: SdtSetParams) -> Result<EditResult> {
    let (strip, force) = (params.strip_signatures, params.force_unprotect);
    let edit = sdt_set_edit(params)?;
    save_edit(path, output, vec![edit], None, strip, force, false)
}

/// A new content control, as sent by `docx sdt insert`, MCP and HTTP. It goes in a paragraph
/// of its own after the block at `after` (default: at the start of the body), or among the
/// text of the paragraph at `in_paragraph`, before character `at_char` (default: at its end).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SdtInsertParams {
    /// `checkbox`, `dropdown`, `combobox`, `date`, `plain_text` or `rich_text`.
    pub kind: String,
    #[serde(default)]
    pub after: Option<String>,
    #[serde(default)]
    pub in_paragraph: Option<String>,
    #[serde(default)]
    pub at_char: Option<usize>,
    #[serde(default)]
    pub alias: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    /// Text the control shows while it has no value.
    #[serde(default)]
    pub placeholder: Option<String>,
    /// Items of a `dropdown` or `combobox`.
    #[serde(default)]
    pub options: Vec<SdtOption>,
    /// How a `date` control shows its date (default: `yyyy-MM-dd`).
    #[serde(default)]
    pub date_format: Option<String>,
    /// `unlocked` (the default), `content`, `sdt` or `both`.
    #[serde(default)]
    pub lock: Option<String>,
    /// The first value, as in [`SdtSetParams`]; without one the control shows its placeholder.
    #[serde(default)]
    pub checked: Option<bool>,
    #[serde(default)]
    pub dropdown: Option<String>,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub display_text: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub strip_signatures: bool,
    #[serde(default)]
    pub force_unprotect: bool,
}

/// The edit that adds a content control.
fn sdt_insert_edit(params: SdtInsertParams) -> Result<DocEdit> {
    let (options, format) = (params.options, params.date_format);
    let list = |combo_box| SdtInsertKind::Dropdown { options, combo_box };
    let kind = match params.kind.replace('-', "_").as_str() {
        "checkbox" => SdtInsertKind::Checkbox,
        "dropdown" => list(false),
        "combobox" => list(true),
        "date" => SdtInsertKind::Date { format },
        "plain_text" => SdtInsertKind::PlainText,
        "rich_text" => SdtInsertKind::RichText,
        other => {
            bail!(
                "kind {other:?} is not checkbox, dropdown, combobox, date, plain_text or rich_text"
            )
        }
    };
    let lock = match params.lock.as_deref() {
        None | Some("unlocked") => SdtLock::Unlocked,
        Some("content") => SdtLock::ContentLocked,
        Some("sdt") => SdtLock::SdtLocked,
        Some("both") => SdtLock::SdtContentLocked,
        Some(other) => bail!("lock {other:?} is not unlocked, content, sdt or both"),
    };
    let (date, shown_as) = (params.date, params.display_text);
    let edit = DocEdit::InsertSdt {
        after_path: after_path(params.after.as_deref())?,
        in_paragraph: after_path(params.in_paragraph.as_deref())?,
        at_char: params.at_char,
        kind,
        alias: params.alias,
        tag: params.tag,
        placeholder: params.placeholder,
        lock,
        value: sdt_value(params.checked, params.dropdown, date, shown_as, params.text)?,
    };
    Ok(edit)
}

/// Adds one content control and saves to `output` (default: in place). The result's
/// `created_paths` holds the control's path, the selector `sdt set` takes.
pub fn sdt_insert(
    path: &Path,
    output: Option<&Path>,
    params: SdtInsertParams,
) -> Result<EditResult> {
    let (strip, force) = (params.strip_signatures, params.force_unprotect);
    let edit = sdt_insert_edit(params)?;
    save_edit(path, output, vec![edit], None, strip, force, false)
}

const MAX_BINARY_BYTES: u64 = 64 * 1024 * 1024;
pub(crate) const MAX_TEXT_BYTES: u64 = 16 * 1024 * 1024;

pub(crate) fn read_bounded(path: &Path, max: u64) -> Result<Vec<u8>> {
    let read = || -> Result<_> {
        ensure!(fs::metadata(path)?.is_file(), "expected a regular file");
        let file = fs::File::open(path)?;
        let meta = file.metadata()?;
        ensure!(meta.is_file(), "expected a regular file");
        ensure!(meta.len() <= max, "file exceeds {max} bytes");
        let mut bytes = Vec::new();
        file.take(max + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= max, "file exceeds {max} bytes");
        Ok(bytes)
    };
    read().with_context(|| format!("cannot read {}", shown(path)))
}

pub(crate) fn read_text(path: &Path) -> Result<String> {
    String::from_utf8(read_bounded(path, MAX_TEXT_BYTES)?)
        .with_context(|| format!("cannot read {} as UTF-8", shown(path)))
}

/// Reads `--data`: a UTF-8 JSON object whose values are all strings.
pub fn load_vars_file(data_path: &Path) -> Result<BTreeMap<String, String>> {
    let raw = read_text(data_path)?;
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
    for row in table.rows.iter().filter(|row| !row.deleted) {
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

/// Why a client path was refused. The message names the path only as the client sent it,
/// never the canonical path behind it.
#[derive(Debug)]
pub enum ResolveError {
    /// The path resolves outside `--root`.
    OutsideRoot(String),
    /// A component of an output or embedded file is a symlink or reparse point.
    Linked(String),
    /// A component of an output exists but is not a directory, or the file is not a regular one.
    InvalidInput(String),
    /// A component could not be inspected.
    Io(String, ErrorKind),
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutsideRoot(raw) => write!(f, "path {raw:?} is outside --root"),
            Self::Linked(raw) => write!(f, "refusing linked path {raw:?}"),
            Self::InvalidInput(raw) => write!(f, "refusing invalid output {raw:?}"),
            Self::Io(raw, kind) => write!(f, "cannot inspect {raw:?}: {kind}"),
        }
    }
}

impl std::error::Error for ResolveError {}

/// What a client of the server is told about `err`: a refused path alone, without the context
/// or canonical path the chain would add.
pub fn client_message(err: &anyhow::Error) -> String {
    match err.downcast_ref::<ResolveError>() {
        Some(refused) => refused.to_string(),
        None => format!("{err:#}"),
    }
}

/// Optional `--root` containment for paths received over MCP and HTTP.
#[derive(Debug, Clone, Default)]
pub struct PathScope {
    inner: path_scope::PathScope,
}

impl PathScope {
    /// The canonical root configured for this caller.
    pub fn root(&self) -> Option<&Path> {
        self.inner.root()
    }

    pub fn new(root: Option<&Path>) -> Result<Self> {
        let inner = match root {
            Some(r) => path_scope::PathScope::new(r, false)
                .with_context(|| format!("--root {} is not accessible", r.display()))?,
            None => path_scope::PathScope::unrestricted(),
        };
        Ok(Self { inner })
    }

    /// An output file: no component below the root may be a link, and an existing one must be a
    /// regular file.
    pub fn resolve_write(&self, raw: &str) -> Result<PathBuf, ResolveError> {
        self.write_path(raw, false)
    }

    pub(crate) fn resolve_write_dir(&self, raw: &str) -> Result<PathBuf, ResolveError> {
        self.write_path(raw, true)
    }

    /// A file read into a document, such as a picture: under `--root`, refused through links as
    /// an output is. Without a root any file can be read anyway.
    pub(crate) fn resolve_embed(&self, raw: &str) -> Result<PathBuf, ResolveError> {
        match self.root() {
            Some(_) => self.write_path(raw, false),
            None => self.resolve(raw),
        }
    }

    fn write_path(&self, raw: &str, directory: bool) -> Result<PathBuf, ResolveError> {
        let resolved = self.resolve(raw)?;
        // Inspect the request joined to the root as supplied, before canonicalization can hide
        // an in-root link; the root itself is the stop, not a component to inspect.
        let requested = output_path(Path::new(raw))
            .map_err(|_| ResolveError::Io(raw.into(), ErrorKind::Other))?;
        let stop = self.inner.raw_root();
        let candidate =
            strip_trailing_separators(&stop.map_or(requested.clone(), |r| r.join(&requested)));
        path_scope::check_unlinked(&candidate, stop).map_err(|e| scope_error(raw, e))?;
        let parts = candidate
            .ancestors()
            .take_while(|p| !p.as_os_str().is_empty() && Some(*p) != stop);
        for part in parts {
            let meta = match fs::symlink_metadata(part) {
                Ok(meta) => meta,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) if e.kind() == ErrorKind::NotADirectory => {
                    return Err(ResolveError::InvalidInput(raw.into()));
                }
                Err(e) => return Err(ResolveError::Io(raw.into(), e.kind())),
            };
            let valid = if directory || part != candidate {
                meta.is_dir()
            } else {
                meta.is_file()
            };
            if !valid {
                return Err(ResolveError::InvalidInput(raw.into()));
            }
        }
        Ok(resolved)
    }

    /// Without `--root` the path is used as given. With `--root`, relative paths start at the
    /// root and the resolved path (in-root links followed) must stay inside it. Each existing
    /// component is placed before the next is looked at, so nothing behind a link out of the
    /// root is ever inspected.
    pub fn resolve(&self, raw: &str) -> Result<PathBuf, ResolveError> {
        let Some(root) = self.root() else {
            return Ok(PathBuf::from(raw));
        };
        let joined = root.join(raw);
        for part in joined.ancestors().collect::<Vec<_>>().into_iter().rev() {
            match fs::canonicalize(part) {
                Ok(real) if real.starts_with(root) || root.starts_with(&real) => {}
                Ok(_) => return Err(ResolveError::OutsideRoot(raw.into())),
                Err(_) => break,
            }
        }
        self.inner
            .resolve(Path::new(raw), false)
            .map_err(|e| scope_error(raw, e))
    }
}

fn scope_error(raw: &str, err: path_scope::ScopeError) -> ResolveError {
    use path_scope::ScopeError as E;
    match err {
        E::LinkedPath(_) => ResolveError::Linked(raw.into()),
        E::Io { source, .. } if source.kind() == ErrorKind::NotADirectory => {
            ResolveError::InvalidInput(raw.into())
        }
        E::Io { source, .. } => ResolveError::Io(raw.into(), source.kind()),
        E::OutsideRoot | E::ParentTraversal | E::NotADirectory(_) => {
            ResolveError::OutsideRoot(raw.into())
        }
    }
}

pub fn unsigned_copy_path(path: &Path) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let ext = path.extension().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!("{stem}-unsigned.{ext}"))
}

#[derive(Clone, Debug, PartialEq)]
pub struct DraftOutput {
    pub command: crate::canvas::chrome_contract::RibbonCommand,
    pub output: String,
    pub input: Option<String>,
    pub pages: Option<String>,
    pub markup: MarkupView,
}
impl DraftOutput {
    pub fn write(
        &self,
        doc: &DocxDocument,
        source: Option<&Path>,
        scope: &PathScope,
    ) -> Result<String> {
        use crate::canvas::chrome_contract::RibbonCommand::*;
        let dst = if self.command == Merge {
            scope.resolve_write_dir(self.output.trim())?
        } else {
            scope.resolve_write(self.output.trim())?
        };
        if source.is_some_and(|p| same_file(p, &dst)) {
            bail!("Choose a different path from the open document")
        }
        if dst.exists() && self.command != Merge {
            bail!("{} already exists. Choose a new path", shown(&dst))
        }
        let input = || scope.resolve(self.input.as_deref().unwrap_or_default().trim());
        let opts = EditOptions {
            strip_signatures: true,
            ..Default::default()
        };
        match self.command {
            SaveCopy => {
                doc.apply_edits_save(&dst, &[], &opts)?;
            }
            ExportMarkdown => {
                write_replacing(&dst, doc.to_clean_markdown(&Default::default()).as_bytes())?
            }
            ExportRtf => write_replacing(&dst, doc.to_rtf()?.as_bytes())?,
            ExportPdf => {
                let pdf = crate::pdf::export_pdf_range_as(
                    doc,
                    source,
                    &dst,
                    self.markup,
                    self.pages.as_deref(),
                )?;
                return Ok(format!(
                    "Exported PDF: {} ({} pages)",
                    pdf.output, pdf.pages
                ));
            }
            Sanitize => {
                doc.sanitize_save(
                    &dst,
                    &SanitizeParams {
                        strip_signatures: true,
                        ..Default::default()
                    },
                )?;
            }
            Fill => {
                let data = input()?;
                doc.fill_save_with_options(&dst, &load_vars_file(&data)?, &opts)?;
            }
            Merge => {
                let data = input()?;
                let records = merge_cli::load_records(&data)?;
                merge_cli::merge_draft(
                    doc,
                    source.unwrap_or(Path::new("Untitled.docx")),
                    Some(&data),
                    &records,
                    &dst,
                    &MergeParams {
                        strip_signatures: true,
                        ..Default::default()
                    },
                )?;
            }
            ImportMarkdown => {
                import_md(&input()?, &dst)?;
            }
            NewFromTemplate => {
                create_from_template(&input()?, &dst, true, false)?;
            }
            _ => bail!("Choose an output format"),
        }
        Ok(format!("Saved {}", shown(&dst)))
    }
}

pub fn save_unsigned(doc: &DocxDocument, path: &Path) -> Result<String> {
    DraftOutput {
        command: crate::canvas::chrome_contract::RibbonCommand::SaveCopy,
        output: unsigned_copy_path(path).to_string_lossy().into(),
        input: None,
        pages: None,
        markup: MarkupView::NoMarkup,
    }
    .write(doc, Some(path), &PathScope::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_error_maps_not_a_directory_to_invalid_input() {
        let err = path_scope::ScopeError::Io {
            path: PathBuf::from("/tmp/secret/real.docx/x"),
            source: std::io::Error::from(ErrorKind::NotADirectory),
        };
        assert!(matches!(
            scope_error("real.docx/x", err),
            ResolveError::InvalidInput(ref raw) if raw == "real.docx/x"
        ));
    }
}
