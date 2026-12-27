//! Command-line interface: argument parsing and the text / `--json` printers.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use bitefoundry_docx::{
    CellVAlign, ChartKind, DiffKind, EditOutcome, FieldKind, FillOutcome, HeaderFooterKind,
    HeaderFooterSlot, InsertChartSpec, MarkdownRevisionView, NoteKind, PageNumberStyle,
    ParagraphAlign, RevisionKind, SdtKind, SdtOption, TabAlign, TabLeader, TabStop, VertAlign,
};
use bitefoundry_media::ImageProtocolPreference;
use bitefoundry_runtime::sanitize_terminal_inline;
use clap::{Args, Parser, Subcommand};
use serde::{de::DeserializeOwned, Serialize};

use crate::{
    fonts::MissingGlyphs, mcp, merge_cli::MergeParams, ops, serve,
    tui::run_interactive_with_protocol as open_editor,
};

const PROTOCOLS: &str = "auto|kitty|sixel|iterm2|halfblock";

#[derive(Debug, Parser)]
#[command(
    name = "docx",
    version,
    about = "ISO/IEC 29500 (.docx/.docm) terminal document workspace & AI agent toolkit: CLI, TUI, HTTP API and MCP",
    args_conflicts_with_subcommands = true
)]
pub struct Cli {
    /// Document to open in the editor; without one, a blank untitled document opens
    pub file: Option<PathBuf>,
    /// Use the text viewer even when the terminal can draw the WYSIWYG canvas
    #[arg(long)]
    pub text_ui: bool,
    /// Canvas image protocol; auto uses DOCX_IMAGE_PROTOCOL when set, else detects the terminal
    #[arg(long, default_value_t, value_name = PROTOCOLS)]
    pub protocol: ImageProtocolPreference,
    /// Author name recorded on tracked changes (default: OS user name)
    #[arg(long)]
    pub author: Option<String>,
    /// Start the canvas in Hangul (2-beolsik) input mode
    #[arg(long)]
    pub ko: bool,
    /// Do not let local agents read the selection or move the cursor of this editor
    #[arg(long)]
    pub no_bridge: bool,
    /// Directory of font files to draw text with besides the installed fonts (default:
    /// BITEFOUNDRY_FONT_DIR)
    #[arg(long, global = true, value_name = "DIR")]
    pub font_dir: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// `args` with a `--font-dir` written before the subcommand moved behind it, where the parser
/// takes the options that commands share.
pub fn startup_args(args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    let mut args: Vec<OsString> = args.into_iter().collect();
    let taken = match args.get(1).and_then(|arg| arg.to_str()) {
        Some("--font-dir") if args.len() > 3 => 2,
        Some(arg) if arg.starts_with("--font-dir=") => 1,
        _ => return args,
    };
    let end = args.iter().position(|arg| arg == "--");
    let end = end.unwrap_or(args.len());
    args[1..end].rotate_left(taken);
    args
}

fn parse_vert_align(raw: &str) -> Result<VertAlign> {
    serde_json::from_value(raw.into()).context("expected baseline, superscript or subscript")
}

/// A lowercase choice such as `center`, parsed the way MCP and HTTP parse it.
fn parse_choice<T: DeserializeOwned>(raw: &str) -> Result<T, serde_json::Error> {
    serde_json::from_value(raw.into())
}

/// JSON given as an argument: `-` reads stdin, `@path` reads that file, anything else is the JSON
/// itself. A byte order mark, as Windows PowerShell writes one, is dropped.
pub(crate) fn json_arg(raw: &str) -> Result<String> {
    let text = match raw.strip_prefix('@') {
        _ if raw == "-" => std::io::read_to_string(std::io::stdin()).context("cannot read stdin"),
        Some(path) => ops::read_text(Path::new(path)),
        None => Ok(raw.to_string()),
    }?;
    Ok(text.trim_start_matches('\u{feff}').to_string())
}

/// `--runs`: a JSON array such as `[{"text":"Total: "},{"text":"42","bold":true}]`.
fn parse_runs(raw: &str) -> Result<Vec<ops::RunInput>> {
    serde_json::from_str(&json_arg(raw)?).context("--runs is a JSON array of runs")
}

/// `plain-center` or `page-of-total`.
fn parse_page_numbers(raw: &str) -> Result<PageNumberStyle, serde_json::Error> {
    parse_choice(&raw.replace('-', "_"))
}

/// `POS_MM:ALIGN[:LEADER]`, e.g. `80:right:dot`.
fn parse_tab(raw: &str) -> Result<TabStop> {
    let mut parts = raw.splitn(3, ':');
    let pos = parts.next().unwrap_or_default();
    let mm: f32 = pos
        .parse()
        .with_context(|| format!("tab position {pos:?} is not a number of millimetres"))?;
    let twips = (mm * 1440.0 / 25.4).round();
    if !mm.is_finite() || mm < 0.0 || twips >= i32::MAX as f32 {
        bail!("invalid tab position {pos:?}");
    }
    let align = parts.next().context("expected POS_MM:ALIGN[:LEADER]")?;
    let leader = parts.next().map(parse_choice::<TabLeader>).transpose();
    Ok(TabStop {
        pos_twips: twips as i32,
        align: parse_choice::<TabAlign>(align)
            .context("tab alignment is left, center, right, decimal or clear")?,
        leader: leader
            .context("tab leader is none, dot, hyphen or underscore")?
            .unwrap_or_default(),
    })
}

#[derive(Debug, Args)]
pub struct MailMergeArgs {
    pub template: PathBuf,
    /// Records: a CSV file with a header row, or a .json file holding an array of objects
    #[arg(long)]
    pub data: PathBuf,
    /// Directory the merged documents go to (created when missing)
    #[arg(long)]
    pub out_dir: PathBuf,
    /// Name each document after this column instead of 0001.docx, 0002.docx, ...
    #[arg(long)]
    pub name_field: Option<String>,
    /// Timestamp every DATE field is set to, e.g. 2026-01-31T09:00:00Z
    #[arg(long)]
    pub date: Option<String>,
    /// Merge records that lack a value the template asks for, leaving that field empty
    #[arg(long)]
    pub allow_missing: bool,
    /// Merge a protected template anyway and remove its protection from the outputs
    #[arg(long)]
    pub force_unprotect: bool,
    /// Remove digital signatures instead of refusing a signed template
    #[arg(long)]
    pub strip_signatures: bool,
    /// Also write each merged document as a PDF beside it
    #[arg(long)]
    pub pdf: bool,
    /// Write only the PDFs, without the merged documents
    #[arg(long)]
    pub pdf_only: bool,
    /// With --pdf or --pdf-only, tracked changes in the PDFs: none prints as if every change was accepted, simple adds a bar beside each changed paragraph, all marks insertions and deletions, original shows pre-edit text
    #[arg(long, value_parser = ["none", "simple", "all", "original"])]
    pub markup: Option<String>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct TocUpdateArgs {
    pub file: PathBuf,
    /// Save a copy here instead of in place
    #[arg(short, long)]
    pub output: Option<PathBuf>,
    /// Update a protected document anyway and remove its protection from the output
    #[arg(long)]
    pub force_unprotect: bool,
    /// Remove digital signatures instead of refusing a signed document
    #[arg(long)]
    pub strip_signatures: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct TocInsertArgs {
    pub file: PathBuf,
    /// Block the table of contents goes after, such as "/body/p[1]" (default: the start of the body)
    #[arg(long)]
    pub after: Option<String>,
    /// First heading level listed
    #[arg(long, default_value_t = 1)]
    pub min_level: u8,
    /// Last heading level listed
    #[arg(long, default_value_t = 3)]
    pub max_level: u8,
    /// Entries that do not link to their headings
    #[arg(long)]
    pub no_hyperlinks: bool,
    #[command(flatten)]
    pub save: EditSaveArgs,
}

#[derive(Debug, Subcommand)]
pub enum TocAction {
    /// Rebuild the entries and page numbers of the existing table of contents
    Update(TocUpdateArgs),
    /// Add a table of contents, with the page number each heading is on
    Insert(TocInsertArgs),
}

// Where `toc insert`, `watermark`, `sdt`, `columns`, `textbox` and `equation` save their edit.
// A plain comment: a doc comment here would become the help text of every command that flattens it.
#[derive(Debug, Args)]
pub struct EditSaveArgs {
    /// Output document (default: save in place)
    #[arg(short, long)]
    pub output: Option<PathBuf>,
    /// Edit a protected document anyway and remove its protection from the output
    #[arg(long)]
    pub force_unprotect: bool,
    /// Remove digital signatures instead of refusing to edit a signed document
    #[arg(long)]
    pub strip_signatures: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct WatermarkSetArgs {
    pub text: String,
    /// Font of the watermark (default: Malgun Gothic for Korean text, Calibri otherwise)
    #[arg(long)]
    pub font: Option<String>,
    /// Color as RRGGBB (default: C0C0C0)
    #[arg(long)]
    pub color: Option<String>,
    /// Lay the text level instead of across the page
    #[arg(long)]
    pub horizontal: bool,
    /// Solid instead of semitransparent
    #[arg(long)]
    pub opaque: bool,
    /// 0-based section (default: every section)
    #[arg(long)]
    pub section: Option<usize>,
    #[command(flatten)]
    pub save: EditSaveArgs,
}

#[derive(Debug, Args)]
pub struct WatermarkClearArgs {
    /// 0-based section (default: every section)
    #[arg(long)]
    pub section: Option<usize>,
    #[command(flatten)]
    pub save: EditSaveArgs,
}

#[derive(Debug, Subcommand)]
pub enum WatermarkAction {
    /// Print the text watermark
    Get {
        #[arg(long)]
        json: bool,
    },
    /// Put a text watermark behind the pages, replacing the one there
    Set(WatermarkSetArgs),
    /// Remove the text watermark
    Clear(WatermarkClearArgs),
}

#[derive(Debug, Args)]
pub struct WatermarkArgs {
    pub file: PathBuf,
    #[command(subcommand)]
    pub action: WatermarkAction,
}

#[derive(Debug, Args)]
#[group(id = "sdt_value", required = true, multiple = false)]
pub struct SdtSetArgs {
    /// The control's path such as "/body/sdt[1]", "id:<w:id>" or "tag:<w:tag>"
    pub selector: String,
    /// Check or uncheck a checkbox: true or false
    #[arg(long, group = "sdt_value", action = clap::ArgAction::Set)]
    pub checked: Option<bool>,
    /// Pick an item of a drop-down list or combo box, by its value or display text
    #[arg(long, group = "sdt_value")]
    pub dropdown: Option<String>,
    /// Date of a date picker: YYYY-MM-DD
    #[arg(long, group = "sdt_value")]
    pub date: Option<String>,
    /// Text the date picker shows instead of the date in its own format
    #[arg(long, requires = "date")]
    pub display: Option<String>,
    /// Text of a plain or rich text control
    #[arg(long, group = "sdt_value")]
    pub text: Option<String>,
    #[command(flatten)]
    pub save: EditSaveArgs,
}

#[derive(Debug, Args)]
pub struct SdtInsertArgs {
    /// checkbox, dropdown, combobox, date, plain-text or rich-text
    #[arg(long)]
    pub kind: String,
    /// Put the control in a new paragraph after this block (default: at the start of the body)
    #[arg(long, conflicts_with = "in_paragraph")]
    pub after: Option<String>,
    /// Put the control among the text of this paragraph, such as "/body/p[2]"
    #[arg(long = "in", value_name = "PARA_PATH")]
    pub in_paragraph: Option<String>,
    /// With --in: the character the control goes before (default: the end of the paragraph)
    #[arg(long, requires = "in_paragraph")]
    pub at_char: Option<usize>,
    /// Title of the control
    #[arg(long)]
    pub alias: Option<String>,
    /// Tag to find the control by: "tag:<TAG>"
    #[arg(long)]
    pub tag: Option<String>,
    /// Text shown while the control has no value
    #[arg(long)]
    pub placeholder: Option<String>,
    /// Item of a dropdown or combobox, DISPLAY or DISPLAY=VALUE; repeat for more
    #[arg(long = "option", value_name = "DISPLAY[=VALUE]")]
    pub options: Vec<String>,
    /// How a date control shows its date (default: yyyy-MM-dd)
    #[arg(long)]
    pub date_format: Option<String>,
    /// What stays fixed: the content, the control itself (sdt) or both
    #[arg(long, value_parser = ["unlocked", "content", "sdt", "both"])]
    pub lock: Option<String>,
    /// First value of a checkbox: true or false
    #[arg(long, action = clap::ArgAction::Set)]
    pub checked: Option<bool>,
    /// First value of a dropdown or combobox: an item's value or display text
    #[arg(long)]
    pub dropdown: Option<String>,
    /// First value of a date control: YYYY-MM-DD
    #[arg(long)]
    pub date: Option<String>,
    /// With --date: text shown instead of the date in the control's own format
    #[arg(long, requires = "date")]
    pub display_text: Option<String>,
    /// First value of a plain or rich text control
    #[arg(long)]
    pub text: Option<String>,
    #[command(flatten)]
    pub save: EditSaveArgs,
}

#[derive(Debug, Subcommand)]
pub enum SdtAction {
    /// List the content controls with their path, kind and text
    List {
        #[arg(long)]
        json: bool,
    },
    /// Set the value of one content control
    Set(SdtSetArgs),
    /// Add a content control, in a paragraph of its own or among the text of one
    Insert(Box<SdtInsertArgs>),
}

#[derive(Debug, Args)]
pub struct ColumnsArgs {
    pub file: PathBuf,
    /// Number of text columns, 1 to 12
    #[arg(long)]
    pub num: u16,
    /// 0-based section (default: the final one)
    #[arg(long)]
    pub section: Option<usize>,
    /// Gap between the columns (default: 12.7 mm)
    #[arg(long)]
    pub space_mm: Option<f32>,
    /// Draw a line between the columns
    #[arg(long)]
    pub sep: bool,
    /// Width of each column, for columns of unequal width: --widths-mm 50,100
    #[arg(long, value_delimiter = ',')]
    pub widths_mm: Vec<f32>,
    #[command(flatten)]
    pub save: EditSaveArgs,
}

#[derive(Debug, Args)]
pub struct TextboxSetArgs {
    /// Target from "textbox list", e.g. /body/p[2]/txbx[1]
    pub target: String,
    /// Text of one paragraph of the text box; repeat for more paragraphs
    #[arg(long = "text", required = true)]
    pub text: Vec<String>,
    #[command(flatten)]
    pub save: EditSaveArgs,
}

#[derive(Debug, Subcommand)]
pub enum TextboxAction {
    /// List the text boxes with their target, branches, text and colors
    List {
        #[arg(long)]
        json: bool,
    },
    /// Replace the text of one text box, in its DrawingML and its VML copy alike
    Set(TextboxSetArgs),
    /// Remove one text box
    Delete {
        /// Target from "textbox list"
        target: String,
        #[command(flatten)]
        save: EditSaveArgs,
    },
    /// Add a text box anchored to a paragraph, with its size and place in millimetres
    Insert {
        #[command(flatten)]
        content: TextboxSetArgs,
        #[arg(long)]
        width_mm: f64,
        #[arg(long)]
        height_mm: f64,
        #[arg(long, allow_hyphen_values = true)]
        x_mm: Option<f64>,
        #[arg(long, allow_hyphen_values = true)]
        y_mm: Option<f64>,
        #[arg(long)]
        wrap: Option<String>,
        #[arg(long, value_parser = parse_choice::<bitefoundry_docx::WrapSide>)]
        wrap_side: Option<bitefoundry_docx::WrapSide>,
        #[arg(long)]
        fill_color: Option<String>,
        #[arg(long)]
        border_color: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct TextboxArgs {
    pub file: PathBuf,
    #[command(subcommand)]
    pub action: TextboxAction,
}

#[derive(Debug, Args)]
pub struct EquationInsertArgs {
    /// Path of the paragraph that takes the equation, e.g. /body/p[2]
    pub target: String,
    /// The equation in LaTeX, e.g. "x = \\frac{a + b}{c}"
    #[arg(long, allow_hyphen_values = true)]
    pub latex: String,
    /// Set the equation on a line of its own
    #[arg(long)]
    pub display: bool,
    #[command(flatten)]
    pub save: EditSaveArgs,
}

#[derive(Debug, Args)]
pub struct EquationSetArgs {
    /// Target from "equation list", e.g. /body/p[2]/math[1]
    pub target: String,
    /// The new equation in LaTeX
    #[arg(long, allow_hyphen_values = true)]
    pub latex: String,
    #[command(flatten)]
    pub save: EditSaveArgs,
}

#[derive(Debug, Subcommand)]
pub enum EquationAction {
    /// List the equations with their target, whether each is a display equation, and LaTeX
    List {
        #[arg(long)]
        json: bool,
    },
    /// Add an equation at the end of a paragraph
    Insert(EquationInsertArgs),
    /// Replace one equation
    Set(EquationSetArgs),
    /// Remove one equation
    Delete {
        /// Target from "equation list", e.g. /body/p[2]/math[1]
        target: String,
        #[command(flatten)]
        save: EditSaveArgs,
    },
}

#[derive(Debug, Args)]
pub struct EquationArgs {
    pub file: PathBuf,
    #[command(subcommand)]
    pub action: EquationAction,
}

#[derive(Debug, Args)]
pub struct SdtArgs {
    pub file: PathBuf,
    #[command(subcommand)]
    pub action: SdtAction,
}

#[derive(Debug, Args)]
pub struct ExportArgs {
    pub file: PathBuf,
    /// PDF to write (must differ from the document)
    #[arg(short, long)]
    pub output: PathBuf,
    /// Tracked changes: none prints as if every change was accepted, simple adds a bar beside each changed paragraph, all marks insertions and deletions, original shows pre-edit text
    #[arg(long, value_parser = ["none", "simple", "all", "original"], default_value = "none")]
    pub markup: String,
    /// Pages to export, 1-based, such as "1,3-5" (default: every page)
    #[arg(long)]
    pub pages: Option<String>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct RenderArgs {
    pub file: PathBuf,
    /// Directory the PNGs go to, created when missing: page-001.png, page-002.png, ...
    #[arg(long)]
    pub out_dir: PathBuf,
    /// Pages to render, 1-based, such as "1,3-5" (default: every page)
    #[arg(long)]
    pub pages: Option<String>,
    /// Tracked changes: none prints as if every change was accepted, simple adds a bar beside each changed paragraph, all marks insertions and deletions, original shows pre-edit text
    #[arg(long, value_parser = ["none", "simple", "all", "original"], default_value = "none")]
    pub markup: String,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ImportMdArgs {
    /// UTF-8 Markdown file (CommonMark with GFM tables, footnotes and strikethrough)
    pub file: PathBuf,
    /// Document to create; a file that is already there is replaced
    #[arg(short, long)]
    pub output: PathBuf,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ExportMdArgs {
    pub file: PathBuf,
    /// Tracked changes to show: accepted, original, or marked ({++inserted++} and ~~deleted~~)
    #[arg(long, value_parser = parse_choice::<MarkdownRevisionView>, default_value = "accepted")]
    pub revisions: MarkdownRevisionView,
    /// Markdown file to write (default: print the Markdown)
    #[arg(short, long)]
    pub output: Option<PathBuf>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ExportRtfArgs {
    pub file: PathBuf,
    /// RTF file to write (default: print the RTF)
    #[arg(short, long)]
    pub output: Option<PathBuf>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct PageSetupArgs {
    pub file: Option<PathBuf>,
    #[command(subcommand)]
    pub action: Option<PageAction>,
    #[arg(long)]
    pub after: Option<String>,
    #[arg(long, value_parser = parse_choice::<bitefoundry_docx::SectionBreakType>)]
    pub break_type: Option<bitefoundry_docx::SectionBreakType>,
    #[arg(long,conflicts_with_all=["after","break_type"])]
    pub delete_section_break: bool,
    #[arg(long, value_parser = parse_json::<bitefoundry_docx::PageBorders>)]
    pub page_borders: Option<bitefoundry_docx::PageBorders>,
    #[arg(long)]
    pub clear_page_borders: bool,
    #[arg(long)]
    pub page_background: Option<String>,
    #[arg(long)]
    pub clear_page_background: bool,
    #[arg(long, value_parser = parse_choice::<bitefoundry_docx::PageVerticalAlign>)]
    pub vertical_align: Option<bitefoundry_docx::PageVerticalAlign>,
    #[arg(long)]
    pub clear_vertical_align: bool,
    #[arg(long, value_parser = parse_json::<bitefoundry_docx::LineNumbering>)]
    pub line_numbering: Option<bitefoundry_docx::LineNumbering>,
    #[arg(long)]
    pub clear_line_numbering: bool,
    /// 0-based section (default: the last one)
    #[arg(long)]
    pub section: Option<usize>,
    /// a4, letter, a5 or legal
    #[arg(long)]
    pub paper: Option<String>,
    #[arg(long)]
    pub landscape: bool,
    #[arg(long, conflicts_with = "landscape")]
    pub portrait: bool,
    #[arg(long, allow_hyphen_values = true)]
    pub margin_top_mm: Option<f32>,
    #[arg(long, allow_hyphen_values = true)]
    pub margin_bottom_mm: Option<f32>,
    #[arg(long)]
    pub margin_left_mm: Option<f32>,
    #[arg(long)]
    pub margin_right_mm: Option<f32>,
    /// Distance of the header from the top edge of the paper
    #[arg(long)]
    pub margin_header_mm: Option<f32>,
    /// Distance of the footer from the bottom edge of the paper
    #[arg(long)]
    pub margin_footer_mm: Option<f32>,
    #[arg(long)]
    pub margin_gutter_mm: Option<f32>,
    /// Give the first page of the section its own header and footer
    #[arg(long)]
    pub different_first_page: Option<bool>,
    /// Number of the section's first page
    #[arg(long)]
    pub page_num_start: Option<u32>,
    #[arg(long, conflicts_with = "page_num_start")]
    pub clear_page_num_start: bool,
    /// decimal, lowerRoman, upperRoman, lowerLetter or upperLetter
    #[arg(long)]
    pub page_num_fmt: Option<String>,
    /// Remove digital signatures instead of refusing to edit a signed document
    #[arg(long)]
    pub strip_signatures: bool,
    /// Edit a protected document anyway and remove its protection from the output
    #[arg(long)]
    pub force_unprotect: bool,
    /// Output document (default: save in place)
    #[arg(short, long)]
    pub output: Option<PathBuf>,
    #[arg(long, global = true)]
    pub json: bool,
}

/// `docx header` and `docx footer`: one of --text / --page-numbers, --clear and --inherit.
#[derive(Debug, Args)]
pub struct HeaderFooterArgs {
    /// Ordered story edits (JSON array or @FILE)
    #[arg(long)]
    pub edits: Option<String>,
    pub file: PathBuf,
    /// 0-based section (default: the last one)
    #[arg(long)]
    pub section: Option<usize>,
    /// default, first or even
    #[arg(long, value_parser = parse_choice::<HeaderFooterSlot>, default_value = "default")]
    pub slot: HeaderFooterSlot,
    #[arg(long)]
    pub text: Option<String>,
    /// left, center, right or justify
    #[arg(long, value_parser = parse_choice::<ParagraphAlign>)]
    pub align: Option<ParagraphAlign>,
    /// plain-center for a centred page number, page-of-total for "Page 1 of 2"
    #[arg(long, value_parser = parse_page_numbers)]
    pub page_numbers: Option<PageNumberStyle>,
    /// Leave it blank
    #[arg(long)]
    pub clear: bool,
    /// Show what the section before shows
    #[arg(long)]
    pub inherit: bool,
    /// Remove digital signatures instead of refusing to edit a signed document
    #[arg(long)]
    pub strip_signatures: bool,
    /// Edit a protected document anyway and remove its protection from the output
    #[arg(long)]
    pub force_unprotect: bool,
    /// Output document (default: save in place)
    #[arg(short, long)]
    pub output: Option<PathBuf>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Subcommand)]
pub enum NotesAction {
    /// List footnotes and endnotes
    List,
    /// Add a note referred to from a paragraph such as "/body/p[2]"
    Add {
        target: String,
        text: String,
        /// 0-based character the reference goes before (default: paragraph end)
        #[arg(long)]
        at_char: Option<usize>,
    },
    /// Replace the text of the note with the id shown by "list"
    Edit {
        id: i32,
        #[arg(required_unless_present = "edits")]
        text: Option<String>,
        #[arg(long, conflicts_with = "text")]
        edits: Option<String>,
    },
    /// Delete a note and its reference
    Delete { id: i32 },
}

#[derive(Debug, Subcommand)]
pub enum RevisionsAction {
    /// List tracked changes
    List,
    /// Accept one tracked change by the id shown by "list"
    Accept { id: String },
    /// Reject one tracked change by the id shown by "list"
    Reject { id: String },
    /// Accept every tracked change
    AcceptAll,
    /// Reject every tracked change
    RejectAll,
}

#[derive(Debug, Subcommand)]
pub enum CommentsAction {
    Edit {
        id: String,
        #[arg(long)]
        text: String,
    },
    /// List comments
    List,
    /// Comment on a paragraph, or on part of it with --start-char / --end-char
    Add(CommentAddArgs),
    /// Reply to a comment
    Reply {
        parent_id: String,
        #[arg(long)]
        text: String,
    },
    /// Mark a comment resolved
    Resolve {
        id: String,
        /// Mark it unresolved again
        #[arg(long)]
        reopen: bool,
    },
    /// Delete a comment and its replies
    Delete { id: String },
}

/// `--cells '["A","B"]'`: the text of a new row's cells.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cells(pub Vec<String>);

fn parse_cells(raw: &str) -> Result<Cells> {
    Ok(Cells(serde_json::from_str(raw).context(
        "expected a JSON array of strings, e.g. '[\"A\",\"B\"]'",
    )?))
}

#[derive(Debug, Subcommand)]
pub enum TableAction {
    /// Insert an empty table
    Insert {
        /// Block to insert after, e.g. "/body/p[2]" (default: start of the body)
        #[arg(long)]
        after: Option<String>,
        #[arg(long)]
        rows: usize,
        #[arg(long)]
        cols: usize,
    },
    /// Add a row to the table
    AddRow {
        /// 1-based position of the new row (default: after the last row)
        #[arg(long)]
        at: Option<usize>,
        /// Cell texts as a JSON array, e.g. '["A","B"]'
        #[arg(long, value_parser = parse_cells, default_value = "[]", hide_default_value = true)]
        cells: Cells,
    },
    /// Delete row R (1-based)
    DelRow {
        row: usize,
    },
    /// Add a column to the table
    AddCol {
        /// 1-based position of the new column (default: after the last column)
        #[arg(long)]
        at: Option<usize>,
    },
    /// Delete column C (1-based)
    DelCol {
        col: usize,
    },
    /// Shade, align or border one cell such as "/body/tbl[1]/tr[1]/tc[2]"
    StyleCell(StyleCellArgs),
    /// Merge the cells from (start-row, start-col) to (end-row, end-col), 1-based
    Merge(MergeArgs),
    /// Split the merged cell that covers (row, col) back into single cells
    Split {
        #[arg(long)]
        row: usize,
        #[arg(long)]
        col: usize,
    },
    /// Set the table's width and, with --col-widths-mm, fixed column widths
    SetWidths(TableSetWidthsArgs),
    /// Keep a row on one page or repeat it as a header on every page
    RowProps(TableRowPropsArgs),
    SetProps(Box<TablePropsArgs>),
}

#[derive(Debug, Args)]
pub struct TablePropsArgs {
    #[command(flatten)]
    widths: TableSetWidthsArgs,
    #[arg(long, value_parser = parse_choice::<ParagraphAlign>)]
    align: Option<ParagraphAlign>,
    #[arg(long, allow_hyphen_values = true)]
    indent_dxa: Option<i32>,
    #[arg(long, value_parser = parse_json::<bitefoundry_docx::TableLook>)]
    look: Option<bitefoundry_docx::TableLook>,
    #[arg(long)]
    tbl_style: Option<String>,
    #[arg(long, value_parser = parse_json::<bitefoundry_docx::CellMargins>)]
    cell_margins: Option<bitefoundry_docx::CellMargins>,
    #[arg(long, value_parser = parse_json::<Box<bitefoundry_docx::CellBorders>>)]
    borders: Option<Box<bitefoundry_docx::CellBorders>>,
    #[arg(long)]
    layout_fixed: Option<bool>,
    #[arg(long)]
    shading: Option<String>,
    #[arg(long)]
    clear_shading: bool,
}

#[derive(Debug, Args)]
pub struct TableSetWidthsArgs {
    /// Table width in millimetres
    #[arg(long)]
    pub width_mm: Option<f64>,
    /// Table width in percent of the text width
    #[arg(long)]
    pub width_pct: Option<f64>,
    /// One width in millimetres per column, e.g. 40,60,60
    #[arg(long, value_delimiter = ',', value_name = "W1,W2,...")]
    pub col_widths_mm: Option<Vec<f64>>,
}

#[derive(Debug, Args)]
pub struct TableRowPropsArgs {
    /// JSON row height with val_twips and rule (auto, at_least, exact)
    #[arg(long, value_parser = parse_json::<bitefoundry_docx::RowHeight>)]
    pub height: Option<bitefoundry_docx::RowHeight>,
    #[arg(long)]
    pub clear_height: bool,
    /// Row to change (1-based)
    #[arg(long)]
    pub row: usize,
    /// The row never splits between pages (bare flag means true)
    #[arg(long, num_args = 0..=1, default_missing_value = "true", value_name = "BOOL")]
    pub cant_split: Option<bool>,
    /// The row repeats as a header on every page (bare flag means true)
    #[arg(long, num_args = 0..=1, default_missing_value = "true", value_name = "BOOL")]
    pub repeat_header: Option<bool>,
}

// The v0.3.0 arguments live in their own `Args` structs: clap builds every argument written
// inline in an enum inside one function, and in a debug build that function's stack frame grew
// past the 1 MB main-thread stack of Windows.
#[derive(Debug, Args)]
pub struct CommentAddArgs {
    /// Paragraph to comment on, e.g. "/body/p[2]"
    pub target: String,
    #[arg(long)]
    pub text: String,
    /// 0-based character where the commented range starts (default: paragraph start)
    #[arg(long)]
    pub start_char: Option<usize>,
    /// Paragraph where the commented range ends (default: the same paragraph)
    #[arg(long)]
    pub end_target: Option<String>,
    /// Character the commented range ends before (default: paragraph end)
    #[arg(long)]
    pub end_char: Option<usize>,
}

/// Where and as whom `revisions` and `comments` save their edits.
#[derive(Debug, Args)]
pub struct SaveArgs {
    /// Author name recorded on the edit (default: OS user name)
    #[arg(long, global = true)]
    pub author: Option<String>,
    /// Remove digital signatures instead of refusing to edit a signed document
    #[arg(long, global = true)]
    pub strip_signatures: bool,
    /// Edit a protected document anyway and remove its protection from the output
    #[arg(long, global = true)]
    pub force_unprotect: bool,
    /// Output document (default: save in place)
    #[arg(short, long, global = true)]
    pub output: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct StyleCellArgs {
    #[arg(long, value_parser = parse_json::<bitefoundry_docx::CellMargins>)]
    pub margins: Option<bitefoundry_docx::CellMargins>,
    #[arg(long)]
    pub clear_margins: bool,
    #[arg(long, value_parser = parse_choice::<bitefoundry_docx::TextDirection>)]
    pub text_direction: Option<bitefoundry_docx::TextDirection>,
    #[arg(long)]
    pub clear_text_direction: bool,
    #[arg(long)]
    pub no_wrap: Option<bool>,
    pub cell_path: String,
    /// Fill color as RRGGBB
    #[arg(long)]
    pub shading: Option<String>,
    #[arg(long, conflicts_with = "shading")]
    pub clear_shading: bool,
    /// top, center or bottom
    #[arg(long, value_parser = parse_choice::<CellVAlign>)]
    pub valign: Option<CellVAlign>,
    #[arg(long, conflicts_with = "valign")]
    pub clear_valign: bool,
    /// Color of the four borders as RRGGBB or "auto"
    #[arg(long)]
    pub border_color: Option<String>,
    /// Style of the four borders: single, double, dashed, dotted, none, ...
    #[arg(long)]
    pub border_style: Option<String>,
}

#[derive(Debug, Args)]
pub struct MergeArgs {
    #[arg(long)]
    pub start_row: usize,
    #[arg(long)]
    pub start_col: usize,
    #[arg(long)]
    pub end_row: usize,
    #[arg(long)]
    pub end_col: usize,
}

/// `docx set` paragraph properties and list membership.
#[derive(Debug, Args)]
pub struct ParagraphArgs {
    /// left, center, right or justify
    #[arg(long, value_parser = parse_choice::<ParagraphAlign>)]
    pub align: Option<ParagraphAlign>,
    /// Start the paragraph on a new page ("--page-break-before false" removes the break)
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    pub page_break_before: Option<bool>,
    /// Keep the paragraph on the page of the one after it ("--keep-next false" turns it off)
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    pub keep_next: Option<bool>,
    /// Keep all lines of the paragraph on one page
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    pub keep_lines: Option<bool>,
    /// Never leave one line of the paragraph alone on a page ("--widow-control false" allows it)
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    pub widow_control: Option<bool>,
    /// List kind, or none to remove numbering.
    /// Kinds: bullet, decimal, ganada, lower_letter, upper_letter, lower_roman,
    /// upper_roman, chosung, korean_counting, decimal_enclosed_circle
    #[arg(long)]
    pub list: Option<String>,
    /// 0-based nesting level inside --list
    #[arg(long)]
    pub list_level: Option<u8>,
    /// Continue the list with this number id instead of starting a new one
    #[arg(long)]
    pub list_num_id: Option<i32>,
    /// Restart numbering at this value, including zero
    #[arg(long)]
    pub list_start: Option<u32>,
    #[command(flatten)]
    pub run: RunArgs,
    #[arg(long)]
    pub strike: bool,
    /// Make the new text a link to this URL or #bookmark
    #[arg(long)]
    pub hyperlink: Option<String>,
}

/// `docx set` paragraph style, fill, borders and tab stops, and the display case of new text.
#[derive(Debug, Args)]
pub struct LookArgs {
    /// Paragraph style: a style id or name from "docx styles", or a built-in such as Quote
    #[arg(long)]
    pub style: Option<String>,
    /// Paragraph fill as RRGGBB; "clear" removes it
    #[arg(long)]
    pub shading: Option<String>,
    /// Border on all four sides as STYLE[:EIGHTHS_OF_A_POINT[:RRGGBB]], e.g. single:6:1F4E79;
    /// "clear" removes the borders
    #[arg(long)]
    pub border_box: Option<String>,
    /// Tab stop as POS_MM:ALIGN[:LEADER], e.g. 80:right:dot; repeat for more stops. ALIGN is
    /// left, center, right, decimal or clear; LEADER is none, dot, hyphen or underscore
    #[arg(long, value_parser = parse_tab)]
    pub tab: Vec<TabStop>,
    /// Remove the paragraph's own tab stops
    #[arg(long, conflicts_with = "tab")]
    pub clear_tabs: bool,
    /// Background fill of the new text as RRGGBB
    #[arg(long)]
    pub run_shading: Option<String>,
    /// Show the new text in capitals
    #[arg(long)]
    pub caps: bool,
    /// Show the new text in small capitals
    #[arg(long, conflicts_with = "caps")]
    pub small_caps: bool,
}

#[derive(Debug, Args)]
pub struct NewArgs {
    pub file: Option<PathBuf>,
    /// Template (.dotx / .dotm) to make the document from; a .docm output keeps its macros
    #[arg(long)]
    pub from: Option<PathBuf>,
    /// Create the file without opening the editor
    #[arg(long)]
    pub no_open: bool,
    /// Use the text viewer even when the terminal can draw the WYSIWYG canvas
    #[arg(long)]
    pub text_ui: bool,
    /// Canvas image protocol; auto uses DOCX_IMAGE_PROTOCOL when set, else detects the terminal
    #[arg(long, default_value_t, value_name = PROTOCOLS)]
    pub protocol: ImageProtocolPreference,
    /// Author name recorded on tracked changes (default: OS user name)
    #[arg(long)]
    pub author: Option<String>,
    /// Start the canvas in Hangul (2-beolsik) input mode
    #[arg(long)]
    pub ko: bool,
    /// Do not let local agents read the selection or move the cursor of this editor
    #[arg(long)]
    pub no_bridge: bool,
    /// --from: remove digital signatures instead of refusing a signed template
    #[arg(long, requires = "from")]
    pub strip_signatures: bool,
    /// --from: leave the template's document protection out of the new document
    #[arg(long, requires = "from")]
    pub force_unprotect: bool,
    /// Create the file and print the result as JSON without opening the editor
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct SanitizeArgs {
    pub file: PathBuf,
    /// Sanitized copy to write (must differ from the document)
    #[arg(short, long)]
    pub output: PathBuf,
    /// Keep the document properties (author, company, custom properties)
    #[arg(long)]
    pub keep_properties: bool,
    /// Remove the package thumbnail too
    #[arg(long)]
    pub remove_thumbnail: bool,
    /// Keep the revision save ids (rsid)
    #[arg(long)]
    pub keep_rsids: bool,
    /// Keep hidden text
    #[arg(long)]
    pub keep_hidden: bool,
    /// Remove web-hidden text too; it is printed, so this changes the printed document
    #[arg(long)]
    pub remove_web_hidden: bool,
    #[arg(long)]
    pub keep_comments: bool,
    /// Keep tracked changes instead of accepting them
    #[arg(long)]
    pub keep_revisions: bool,
    /// Sanitize a protected document anyway and remove its protection from the copy
    #[arg(long)]
    pub force_unprotect: bool,
    /// Remove digital signatures instead of refusing a signed document
    #[arg(long)]
    pub strip_signatures: bool,
    /// Remove custom XML data parts; content controls bound to them keep their text
    #[arg(long)]
    pub remove_custom_xml: bool,
    /// Remove printer settings
    #[arg(long)]
    pub remove_printer_settings: bool,
    /// Remove the glossary document (building blocks, AutoText)
    #[arg(long)]
    pub remove_glossary: bool,
    /// Remove ActiveX controls
    #[arg(long)]
    pub remove_active_x: bool,
    /// Remove the link to the attached template
    #[arg(long)]
    pub remove_attached_template: bool,
    /// Remove the document properties inside embedded Office files
    #[arg(long)]
    pub remove_embedded_properties: bool,
    /// Empty the shown results of fields such as AUTHOR, TITLE and DOCPROPERTY
    #[arg(long)]
    pub clear_property_field_caches: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct DiffArgs {
    pub old: PathBuf,
    pub new: PathBuf,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct CompareArgs {
    pub old: PathBuf,
    pub new: PathBuf,
    /// Redline document to write (must differ from both inputs)
    #[arg(short, long)]
    pub output: PathBuf,
    /// Author name recorded on the tracked changes (default: OS user name)
    #[arg(long)]
    pub author: Option<String>,
    /// Remove digital signatures instead of refusing a signed document
    #[arg(long)]
    pub strip_signatures: bool,
    /// Edit a protected document anyway and remove its protection from the output
    #[arg(long)]
    pub force_unprotect: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct SetArgs {
    pub file: PathBuf,
    /// Paragraph to change
    pub target: String,
    /// New paragraph text; without it the existing text and its formatting are kept
    #[arg(long)]
    pub text: Option<String>,
    /// New text as runs with their own formatting, instead of --text: a JSON array such as
    /// '[{"text":"Total: "},{"text":"42","bold":true,"color":"C00000"}]', "-" to read it from
    /// stdin, or "@FILE"
    #[arg(long, value_name = "JSON|-|@FILE")]
    pub runs: Option<String>,
    /// Font family name, e.g. "Batang"
    #[arg(long)]
    pub font: Option<String>,
    /// Font size in points
    #[arg(long)]
    pub size: Option<f32>,
    /// Text color as RRGGBB
    #[arg(long)]
    pub color: Option<String>,
    #[arg(long)]
    pub bold: bool,
    #[arg(long)]
    pub italic: bool,
    #[arg(long)]
    pub underline: bool,
    #[command(flatten)]
    pub paragraph: ParagraphArgs,
    #[command(flatten)]
    pub look: LookArgs,
    /// Highlight color name: yellow, green, cyan, magenta, ...
    #[arg(long)]
    pub highlight: Option<String>,
    /// baseline, superscript or subscript
    #[arg(long, value_parser = parse_vert_align)]
    pub vert_align: Option<VertAlign>,
    /// Space before the paragraph in points
    #[arg(long)]
    pub space_before_pt: Option<f32>,
    /// Space after the paragraph in points
    #[arg(long)]
    pub space_after_pt: Option<f32>,
    /// Line spacing as a multiple of single spacing, e.g. 1.5
    #[arg(long)]
    pub line_spacing: Option<f32>,
    /// Left indent in points
    #[arg(long, allow_hyphen_values = true)]
    pub indent_left_pt: Option<f32>,
    /// Record the edit as tracked changes: text insertions and deletions from --text or --runs,
    /// paragraph style, properties and list (pPrChange) and run formatting (rPrChange)
    #[arg(long)]
    pub track_changes: bool,
    /// Author name recorded on tracked changes (default: OS user name)
    #[arg(long)]
    pub author: Option<String>,
    /// Remove digital signatures instead of refusing to edit a signed document
    #[arg(long)]
    pub strip_signatures: bool,
    /// Edit a protected document anyway and remove its protection from the output
    #[arg(long)]
    pub force_unprotect: bool,
    /// Output document (default: save in place)
    #[arg(short, long)]
    pub output: Option<PathBuf>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct InsertArgs {
    pub file: PathBuf,
    /// Block to insert after, e.g. "/body/p[2]" (default: start of the body)
    #[arg(long)]
    pub after: Option<String>,
    /// Paragraph text; without --text and --runs the paragraph is empty
    #[arg(long)]
    pub text: Option<String>,
    /// Text as runs with their own formatting, instead of --text: a JSON array such as
    /// '[{"text":"Total: "},{"text":"42","bold":true,"color":"C00000"}]', "-" to read it from
    /// stdin, or "@FILE"
    #[arg(long, value_name = "JSON|-|@FILE")]
    pub runs: Option<String>,
    /// Make it a heading of this level
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=9))]
    pub heading: Option<u8>,
    /// Paragraph style: a style id or name from "docx styles", or a built-in such as Quote
    #[arg(long)]
    pub style: Option<String>,
    /// left, center, right or justify
    #[arg(long, value_parser = parse_choice::<ParagraphAlign>)]
    pub align: Option<ParagraphAlign>,
    /// List kind, e.g. lower_roman, chosung or decimal_enclosed_circle
    #[arg(long)]
    pub list: Option<String>,
    /// 0-based nesting level inside --list
    #[arg(long)]
    pub list_level: Option<u8>,
    /// Continue the list with this number id instead of starting a new one
    #[arg(long)]
    pub list_num_id: Option<i32>,
    /// Restart numbering at this value, including zero
    #[arg(long)]
    pub list_start: Option<u32>,
    #[command(flatten)]
    pub run: RunArgs,
    /// Record the insertion as a tracked change
    #[arg(long)]
    pub track_changes: bool,
    #[command(flatten)]
    pub save: SaveArgs,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct DeleteArgs {
    pub file: PathBuf,
    /// Paragraph or whole table to remove: "/body/p[2]", "/body/tbl[1]/tr[1]/tc[2]/p[1]",
    /// "/body/tbl[1]"
    pub target: String,
    /// Record the removal as a tracked change: a paragraph's text is marked deleted, and every
    /// row of a table is marked deleted (trPr/del) until the change is accepted
    #[arg(long)]
    pub track_changes: bool,
    #[command(flatten)]
    pub save: SaveArgs,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct BatchArgs {
    pub file: PathBuf,
    /// The edits in order: a JSON array such as
    /// '[{"op":"insert_paragraph","after":"/body/p[1]","text":"New"},{"op":"delete_block","target":"/body/p[3]"}]',
    /// "-" to read it from stdin, or "@FILE". op is set_paragraph, insert_paragraph, delete_block
    /// or table, with the fields "docx set", "insert", "delete" and "table" take over MCP and
    /// HTTP; a path is that of the document as the edits before it left it
    #[arg(long, value_name = "JSON|-|@FILE")]
    pub ops: String,
    /// Track paragraph text and formatting (pPrChange / rPrChange), paragraph insertions and
    /// deletions, table delete_row and whole-table deletion (trPr/del). Other table actions
    /// (delete_col, add_row, merge, style_cell, ...) apply directly. Deleted paragraphs, rows
    /// and tables stay in the XML until accepted, so later ops address them at the same paths:
    /// two "delete_row" ops with "at": 2 mark row 2 once
    #[arg(long)]
    pub track_changes: bool,
    #[command(flatten)]
    pub save: SaveArgs,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct TableArgs {
    pub file: PathBuf,
    /// Table to change; not used by "insert" and "style-cell"
    pub table_path: Option<String>,
    #[command(subcommand)]
    pub action: TableAction,
    /// del-row: mark the row deleted as a tracked change (trPr/del) instead of removing it. No
    /// other table action is tracked; they are refused with this flag
    #[arg(long, global = true)]
    pub track_changes: bool,
    /// Author name recorded on tracked changes (default: OS user name)
    #[arg(long, global = true)]
    pub author: Option<String>,
    /// Remove digital signatures instead of refusing to edit a signed document
    #[arg(long, global = true)]
    pub strip_signatures: bool,
    /// Edit a protected document anyway and remove its protection from the output
    #[arg(long, global = true)]
    pub force_unprotect: bool,
    /// Output document (default: save in place)
    #[arg(short, long, global = true)]
    pub output: Option<PathBuf>,
    #[arg(long, global = true)]
    pub json: bool,
}

#[derive(Debug, Subcommand)]
pub enum ImageAction {
    /// Insert an image file as an inline picture
    Insert {
        #[arg(value_parser = parse_file, value_name = "IMAGE_PATH")]
        image: PathBuf,
        /// Block to insert after, e.g. "/body/p[2]" (default: start of the body)
        #[arg(long)]
        after: Option<String>,
        /// Displayed width in millimetres; the height keeps the aspect ratio
        #[arg(long)]
        width_mm: Option<f64>,
        /// Alternative text (default: the image file name)
        #[arg(long)]
        alt: Option<String>,
    },
    /// Insert an inline image at a Unicode character offset
    Inline {
        target: String,
        #[arg(value_parser = parse_file, value_name = "IMAGE_PATH")]
        image: PathBuf,
        #[arg(long)]
        at_char: Option<usize>,
        #[arg(long)]
        width_mm: Option<f64>,
        #[arg(long)]
        height_mm: Option<f64>,
        #[arg(long)]
        alt: Option<String>,
    },
    /// Replace the image at the zero-based drawing index
    Replace {
        target: String,
        #[arg(value_parser = parse_file, value_name = "IMAGE_PATH")]
        image: PathBuf,
        #[arg(long, default_value_t = 0)]
        index: usize,
        #[arg(long)]
        alt: Option<String>,
    },
    /// Resize the image in paragraph <TARGET>; with one of --width-mm and --height-mm the other
    /// keeps the aspect ratio
    Resize {
        target: String,
        /// 0-based image in the paragraph
        #[arg(long, default_value_t = 0)]
        index: usize,
        #[arg(long)]
        width_mm: Option<f32>,
        #[arg(long)]
        height_mm: Option<f32>,
    },
    /// Delete the image in paragraph <TARGET>
    Delete {
        target: String,
        /// 0-based image in the paragraph
        #[arg(long, default_value_t = 0)]
        index: usize,
    },
}

fn parse_file(raw: &str) -> Result<PathBuf, ops::ResolveError> {
    ops::PathScope::default().resolve(raw)
}

fn parse_json<T: DeserializeOwned>(raw: &str) -> Result<T> {
    Ok(serde_json::from_str(&json_arg(raw)?)?)
}

#[derive(Debug, Args)]
pub struct WriteArgs {
    #[arg(value_parser = parse_file)]
    file: PathBuf,
    #[arg(short, long, value_parser = parse_file)]
    output: Option<PathBuf>,
    #[arg(long)]
    force_unprotect: bool,
    #[arg(long)]
    strip_signatures: bool,
}

impl WriteArgs {
    fn apply<P>(
        &self,
        params: P,
        json: bool,
        edit: impl FnOnce(&Path, Option<&Path>, ops::Write<P>) -> Result<ops::EditResult>,
    ) -> Result<()> {
        let result = edit(&self.file, self.output.as_deref(), self.write(params))?;
        print_updated(&result, json)
    }
    fn write<P>(&self, params: P) -> ops::Write<P> {
        ops::Write {
            params,
            force_unprotect: self.force_unprotect,
            strip_signatures: self.strip_signatures,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum StylesAction {
    List {
        #[arg(value_parser = parse_file)]
        file: PathBuf,
        #[arg(long)]
        detail: bool,
    },
    Upsert(Box<StyleArgs>),
    Defaults(Box<DefaultsArgs>),
}

#[derive(Debug, Args)]
pub struct StyleArgs {
    #[command(flatten)]
    save: WriteArgs,
    #[arg(long)]
    style_id: String,
    #[arg(long)]
    name: Option<String>,
    #[arg(long, alias = "character")]
    is_character: bool,
    #[arg(long)]
    based_on: Option<String>,
    #[arg(long)]
    next: Option<String>,
    #[arg(long)]
    is_default: Option<bool>,
    #[arg(long)]
    quick_format: Option<bool>,
    /// JSON paragraph properties, or @FILE
    #[arg(long, value_parser = parse_json::<bitefoundry_docx::StyleParaProps>)]
    para_props: Option<bitefoundry_docx::StyleParaProps>,
    /// JSON run formatting, or @FILE
    #[arg(long, value_parser = parse_json::<serde_json::Value>)]
    run_props: Option<serde_json::Value>,
    /// JSON run properties to change, keeping the others, or @FILE
    #[arg(long, conflicts_with = "run_props", value_parser = parse_json::<bitefoundry_docx::StyleRunPatch>)]
    run_patch: Option<bitefoundry_docx::StyleRunPatch>,
}

#[derive(Debug, Args)]
pub struct DefaultsArgs {
    #[command(flatten)]
    save: WriteArgs,
    #[arg(long)]
    font: Option<String>,
    #[arg(long)]
    east_asia_font: Option<String>,
    #[arg(long)]
    font_size_half_pt: Option<u16>,
    #[arg(long)]
    color: Option<String>,
    #[arg(long, value_parser = parse_json::<bitefoundry_docx::ParagraphSpacing>)]
    spacing: Option<bitefoundry_docx::ParagraphSpacing>,
    #[arg(long, value_parser = parse_choice::<ParagraphAlign>)]
    align: Option<ParagraphAlign>,
}

#[derive(Debug, Subcommand)]
pub enum FieldsAction {
    List {
        #[arg(value_parser = parse_file)]
        file: PathBuf,
    },
    Insert {
        #[command(flatten)]
        save: WriteArgs,
        #[arg(long)]
        target: String,
        #[arg(long)]
        instruction: String,
        #[arg(long)]
        at_char: Option<usize>,
        #[arg(long)]
        cached_result: Option<String>,
    },
    Update(WriteArgs),
}

#[derive(Debug, Subcommand)]
pub enum ChartsAction {
    List {
        #[arg(value_parser = parse_file)]
        file: PathBuf,
    },
    /// Add a 2D chart in line in a paragraph, with its data in an embedded workbook
    Insert(Box<ChartInsertArgs>),
    Update {
        #[command(flatten)]
        save: WriteArgs,
        #[arg(long)]
        target: String,
        #[arg(long)]
        title: Option<String>,
        /// JSON array of category names
        #[arg(long)]
        categories: Option<String>,
        /// JSON array of {name, values} objects
        #[arg(long)]
        series: Option<String>,
        #[arg(long = "xlsx-file", alias = "xlsx-path")]
        xlsx_path: Option<String>,
    },
    Delete {
        #[command(flatten)]
        save: WriteArgs,
        #[arg(long)]
        target: String,
    },
}

#[derive(Debug, Args)]
pub struct ChartInsertArgs {
    #[command(flatten)]
    save: WriteArgs,
    /// Paragraph of the body or of a table cell, e.g. /body/p[2]
    #[arg(long)]
    target: String,
    /// Character position in the paragraph (default: its end)
    #[arg(long)]
    position: Option<usize>,
    /// bar, column, line, area, pie or scatter
    #[arg(long, value_parser = parse_choice::<ChartKind>)]
    kind: ChartKind,
    #[arg(long)]
    title: Option<String>,
    /// JSON array of {name, categories, x_values, values} objects, the numbers as strings
    #[arg(long)]
    series: String,
    /// Show the legend
    #[arg(long)]
    legend: bool,
    #[arg(long)]
    x_axis_title: Option<String>,
    #[arg(long)]
    y_axis_title: Option<String>,
    /// Show each point's value next to it
    #[arg(long)]
    data_labels: bool,
    #[arg(long)]
    width_emu: Option<u64>,
    #[arg(long)]
    height_emu: Option<u64>,
}

#[derive(Debug, Subcommand)]
pub enum BookmarksAction {
    List {
        #[arg(value_parser = parse_file)]
        file: PathBuf,
    },
    Add {
        #[command(flatten)]
        save: WriteArgs,
        #[arg(long)]
        name: String,
        #[arg(long)]
        start_path: String,
        #[arg(long)]
        start_char: Option<usize>,
        #[arg(long)]
        end_path: Option<String>,
        #[arg(long)]
        end_char: Option<usize>,
    },
    Delete {
        #[command(flatten)]
        save: WriteArgs,
        #[arg(long)]
        name: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum PropertiesAction {
    Get {
        #[arg(value_parser = parse_file)]
        file: PathBuf,
    },
    Set(Box<PropertiesArgs>),
}

#[derive(Debug, Args)]
pub struct PropertiesArgs {
    #[command(flatten)]
    save: WriteArgs,
    #[arg(long)]
    title: Option<String>,
    #[arg(long, conflicts_with = "title")]
    clear_title: bool,
    #[arg(long, alias = "author")]
    creator: Option<String>,
    #[arg(long, alias = "clear-author", conflicts_with = "creator")]
    clear_creator: bool,
    #[arg(long)]
    subject: Option<String>,
    #[arg(long, conflicts_with = "subject")]
    clear_subject: bool,
    #[arg(long)]
    description: Option<String>,
    #[arg(long, conflicts_with = "description")]
    clear_description: bool,
    #[arg(long)]
    keywords: Option<String>,
    #[arg(long, conflicts_with = "keywords")]
    clear_keywords: bool,
    #[arg(long)]
    last_modified_by: Option<String>,
    #[arg(long, conflicts_with = "last_modified_by")]
    clear_last_modified_by: bool,
    #[arg(long)]
    category: Option<String>,
    #[arg(long, conflicts_with = "category")]
    clear_category: bool,
    #[arg(long)]
    content_status: Option<String>,
    #[arg(long, conflicts_with = "content_status")]
    clear_content_status: bool,
    #[arg(long)]
    created: Option<String>,
    #[arg(long, conflicts_with = "created")]
    clear_created: bool,
    #[arg(long)]
    modified: Option<String>,
    #[arg(long, conflicts_with = "modified")]
    clear_modified: bool,
    #[arg(long)]
    revision: Option<String>,
    #[arg(long, conflicts_with = "revision")]
    clear_revision: bool,
}

#[derive(Debug, Subcommand)]
pub enum ProtectionAction {
    Set {
        #[command(flatten)]
        save: WriteArgs,
        #[arg(long, value_parser = parse_choice::<bitefoundry_docx::ProtectionKind>)]
        kind: Option<bitefoundry_docx::ProtectionKind>,
        #[arg(long, conflicts_with = "kind")]
        clear: bool,
        #[arg(long,default_value="true",action=clap::ArgAction::Set)]
        enforced: bool,
        #[arg(long)]
        formatting: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum TrackAction {
    Set {
        #[command(flatten)]
        save: WriteArgs,
        #[arg(long,action=clap::ArgAction::Set,required=true)]
        enabled: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum PageAction {
    Get {
        #[arg(value_parser = parse_file)]
        file: PathBuf,
    },
}

#[derive(Debug, Args)]
pub struct RunArgs {
    #[arg(long,num_args=0..=1,default_missing_value="true")]
    double_strike: Option<bool>,
    #[arg(long)]
    underline_style: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    letter_spacing_twips: Option<i32>,
    #[arg(long)]
    east_asia_font: Option<String>,
    #[arg(long)]
    char_style: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum AuthoringCommand {
    /// List or upsert styles, or change document defaults
    #[command(args_conflicts_with_subcommands = true)]
    Styles {
        #[arg(value_parser = parse_file)]
        file: Option<PathBuf>,
        #[command(subcommand)]
        action: Option<StylesAction>,
        #[arg(long, global = true)]
        json: bool,
    },
    /// List fields and the table of contents, insert a field or refresh cached results
    #[command(args_conflicts_with_subcommands = true)]
    Fields {
        #[arg(value_parser = parse_file)]
        file: Option<PathBuf>,
        #[command(subcommand)]
        action: Option<FieldsAction>,
        #[arg(long, global = true)]
        json: bool,
    },
    /// List, update or delete charts
    #[command(args_conflicts_with_subcommands = true)]
    Charts {
        #[arg(value_parser = parse_file)]
        file: Option<PathBuf>,
        #[command(subcommand)]
        action: Option<ChartsAction>,
        #[arg(long, global = true)]
        json: bool,
    },
    /// Read document properties, tracking, protection and drawing anchors
    Info {
        #[arg(value_parser = parse_file)]
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// List, add or delete named document ranges
    Bookmarks {
        #[command(subcommand)]
        action: BookmarksAction,
        #[arg(long, global = true)]
        json: bool,
    },
    /// Read or change core properties
    Properties {
        #[command(subcommand)]
        action: PropertiesAction,
        #[arg(long, global = true)]
        json: bool,
    },
    /// Set or clear document protection
    Protection {
        #[command(subcommand)]
        action: ProtectionAction,
        #[arg(long, global = true)]
        json: bool,
    },
    /// Enable or disable tracking in the saved file
    TrackRevisions {
        #[command(subcommand)]
        action: TrackAction,
        #[arg(long, global = true)]
        json: bool,
    },
}

#[derive(Debug, Args)]
pub struct SearchArgs {
    query: String,
    #[arg(long)]
    dir: Option<String>,
    #[arg(long, default_value_t = 20)]
    limit: usize,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
pub struct NotesArgs {
    file: PathBuf,
    #[command(subcommand)]
    action: NotesAction,
    /// footnote or endnote
    #[arg(long, global = true, value_parser = parse_choice::<NoteKind>, default_value = "footnote")]
    kind: NoteKind,
    #[command(flatten)]
    save: SaveArgs,
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Debug, Args)]
pub struct IndexArgs {
    /// Directory to index, or to clear with --clear
    #[arg(default_value = ".")]
    dir: PathBuf,
    /// Index no deeper than this many directory levels below DIR
    #[arg(long)]
    depth: Option<usize>,
    /// Print how many documents and directories the index holds
    #[arg(long, conflicts_with = "clear")]
    status: bool,
    /// Remove the documents below DIR from the index
    #[arg(long)]
    clear: bool,
    /// With --clear, empty the whole index
    #[arg(long, requires = "clear")]
    all: bool,
    /// Print the result as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Index documents below a directory, or inspect or clear the local index
    Index(Box<IndexArgs>),
    /// Search indexed files by name, directory or document text
    Search(Box<SearchArgs>),
    /// Open a document in the editor (WYSIWYG canvas on pixel terminals, text viewer otherwise)
    Open {
        file: PathBuf,
        /// Use the text viewer even when the terminal can draw the WYSIWYG canvas
        #[arg(long)]
        text_ui: bool,
        /// Canvas image protocol; auto uses DOCX_IMAGE_PROTOCOL when set, else detects the terminal
        #[arg(long, default_value_t, value_name = PROTOCOLS)]
        protocol: ImageProtocolPreference,
        /// Author name recorded on tracked changes (default: OS user name)
        #[arg(long)]
        author: Option<String>,
        /// Start the canvas in Hangul (2-beolsik) input mode
        #[arg(long)]
        ko: bool,
        /// Do not let local agents read the selection or move the cursor of this editor
        #[arg(long)]
        no_bridge: bool,
    },
    /// Create a blank document, or one made from a template with --from, and open it; without a
    /// file, open an untitled blank document
    New(Box<NewArgs>),
    /// Replace one paragraph's text and style, or without --text change only its style, alignment,
    /// spacing, indent, fill, borders, tab stops and list: "/body/p[2]",
    /// "/body/tbl[1]/tr[1]/tc[2]/p[1]"
    Set(Box<SetArgs>),
    /// Insert a paragraph after --after (default: at the start of the body) and print its path;
    /// spacing, indent, fill, borders and tab stops go on with "docx set"
    Insert(Box<InsertArgs>),
    /// Remove one paragraph or one whole table: "/body/p[2]", "/body/tbl[1]"
    Delete(Box<DeleteArgs>),
    /// Apply several set / insert / delete / table edits and save once: all of them or none
    Batch(Box<BatchArgs>),
    /// Insert a table ("insert"), style one cell ("style-cell"), or change the table at
    /// <TABLE_PATH> such as "/body/tbl[1]" ("add-row", "del-row", "add-col", "del-col", "merge",
    /// "split", "set-widths", "row-props")
    Table(Box<TableArgs>),
    /// Insert an image: docx image <FILE> insert <IMAGE>; resize one: docx image <FILE> resize
    /// <TARGET>
    Image {
        file: PathBuf,
        #[command(subcommand)]
        action: ImageAction,
        /// Author name recorded on tracked changes (default: OS user name)
        #[arg(long, global = true)]
        author: Option<String>,
        /// Remove digital signatures instead of refusing to edit a signed document
        #[arg(long, global = true)]
        strip_signatures: bool,
        /// Edit a protected document anyway and remove its protection from the output
        #[arg(long, global = true)]
        force_unprotect: bool,
        /// Output document (default: save in place)
        #[arg(short, long, global = true)]
        output: Option<PathBuf>,
        #[arg(long, global = true)]
        json: bool,
    },
    /// Show headings and paragraph, table, revision and comment counts
    Outline {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Save a copy without properties, comments, hidden text and revision ids, with every tracked
    /// change accepted: docx sanitize <FILE> -o <OUT>
    Sanitize(Box<SanitizeArgs>),
    /// Count paragraphs, words, characters, Hangul characters and tables
    Stats {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Read the body or one element: "/body", "/body/p[2]", "/body/tbl[1]/tr[1]/tc[2]"
    Get {
        file: PathBuf,
        #[arg(default_value = ops::DEFAULT_TARGET, value_name="TARGET")]
        path: String,
        /// Include a map of body table formats keyed by path
        #[arg(long,conflicts_with_all=["text","annotated_md"])]
        include_table_format: bool,
        /// Print visible text (default)
        #[arg(long, conflicts_with = "json")]
        text: bool,
        /// Print paragraphs, runs, tables and redlines as JSON
        #[arg(long)]
        json: bool,
        /// Print Markdown annotated with target paths, tracked changes and comments
        #[arg(long, alias = "md", conflicts_with_all = ["json", "text"])]
        annotated_md: bool,
    },
    /// List the paragraphs and table cells that differ between two documents
    Diff(DiffArgs),
    /// Save <NEW> with its differences from <OLD> as tracked changes
    Compare(CompareArgs),
    /// List tracked changes ("list"), or accept / reject them ("accept", "reject", "accept-all",
    /// "reject-all")
    Revisions {
        file: PathBuf,
        #[command(subcommand)]
        action: RevisionsAction,
        #[command(flatten)]
        save: SaveArgs,
        #[arg(long, global = true)]
        json: bool,
    },
    /// List comments with their anchor paths ("list"), or "add", "edit", "reply", "resolve", "delete"
    Comments {
        file: PathBuf,
        #[command(subcommand)]
        action: CommentsAction,
        #[command(flatten)]
        save: SaveArgs,
        #[arg(long, global = true)]
        json: bool,
    },
    /// Replace {{key}} placeholders from a JSON file and save a new document
    Fill {
        template: PathBuf,
        /// JSON object of placeholder values, e.g. {"회사명": "바이트파운드리"}
        #[arg(long)]
        data: PathBuf,
        /// Output document (must differ from the template)
        #[arg(short, long)]
        output: PathBuf,
        /// Fill a protected document anyway and remove its protection from the output
        #[arg(long)]
        force_unprotect: bool,
        /// Remove digital signatures instead of refusing a signed document
        #[arg(long)]
        strip_signatures: bool,
        #[arg(long)]
        json: bool,
    },
    /// Mail merge: one document per CSV or JSON record, substituting {{key}} placeholders and
    /// Word MERGEFIELD fields across body, tables, headers and footers; --pdf also writes each
    /// as a PDF, --pdf-only the PDFs alone
    Merge(Box<MailMergeArgs>),
    /// Write the page numbers of the laid-out document into its fields and table of contents
    Refresh(TocUpdateArgs),
    /// Check a document before it goes out: placeholders, headings, styles, pictures, fields, fonts
    Audit {
        #[arg(value_parser = parse_file)]
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Table of contents: docx toc update <FILE> | insert <FILE> [--after <TARGET>]
    Toc {
        #[command(subcommand)]
        action: TocAction,
    },
    /// Text watermark behind the pages: docx watermark <FILE> get | set <TEXT> | clear
    Watermark(Box<WatermarkArgs>),
    /// Content controls (checkbox, drop-down list, date picker, text): docx sdt <FILE> list | set
    /// <SELECTOR> | insert --kind <KIND>
    Sdt(Box<SdtArgs>),
    /// Text columns of a section: docx columns <FILE> --num <N>
    Columns(Box<ColumnsArgs>),
    /// List, insert, edit or delete floating text boxes
    Textbox(Box<TextboxArgs>),
    /// List, insert, edit or delete equations
    Equation(Box<EquationArgs>),
    /// Export the document as a PDF: docx export <FILE> -o <OUT.pdf> [--markup none|simple|all|original]
    #[command(alias = "export-pdf")]
    Export(Box<ExportArgs>),
    /// Render pages as PNG images at 96 dpi: docx render <FILE> --out-dir <DIR> [--pages 1,3-5]
    Render(Box<RenderArgs>),
    /// Create a document from a Markdown file: docx import-md <FILE> -o <OUT>
    ImportMd(ImportMdArgs),
    /// Print the document as clean GitHub-flavored Markdown, or write it with -o
    ExportMd(ExportMdArgs),
    /// Print the document as RTF, or write it with -o
    ExportRtf(ExportRtfArgs),
    #[command(flatten)]
    Authoring(Box<AuthoringCommand>),
    /// Read or change paper, margins, section breaks and decorations
    PageSetup(Box<PageSetupArgs>),
    /// Set, clear or inherit a section's header
    Header(Box<HeaderFooterArgs>),
    /// Set, clear or inherit a section's footer
    Footer(Box<HeaderFooterArgs>),
    /// List footnotes and endnotes ("list"), or "add", "edit", "delete" one
    Notes(Box<NotesArgs>),
    /// Run the MCP server on stdio
    Mcp {
        /// Hide and refuse all document and export writes
        #[arg(long)]
        read_only: bool,
        /// Only allow document paths inside this directory
        #[arg(long)]
        root: Option<PathBuf>,
        /// Truncate oversized MCP tool responses cleanly at this character limit
        #[arg(long)]
        max_output_chars: Option<usize>,
    },
    /// Run the document API under /api and the MCP transport at /mcp
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Refuse every POST /api route and the write tools
        #[arg(long)]
        read_only: bool,
        /// Only allow document paths inside this directory
        #[arg(long)]
        root: Option<PathBuf>,
    },
}

impl Cli {
    /// True when errors should be printed as a JSON envelope on stdout.
    pub fn wants_json(&self) -> bool {
        match &self.command {
            Some(
                Command::Outline { json: true, .. }
                | Command::Audit { json: true, .. }
                | Command::Refresh(TocUpdateArgs { json: true, .. })
                | Command::Stats { json: true, .. }
                | Command::Get { json: true, .. }
                | Command::Diff(DiffArgs { json: true, .. })
                | Command::Compare(CompareArgs { json: true, .. })
                | Command::Revisions { json: true, .. }
                | Command::Comments { json: true, .. }
                | Command::Fill { json: true, .. }
                | Command::Image { json: true, .. },
            ) => true,
            Some(Command::Authoring(a)) => match a.as_ref() {
                AuthoringCommand::Bookmarks { json, .. }
                | AuthoringCommand::Properties { json, .. }
                | AuthoringCommand::Protection { json, .. }
                | AuthoringCommand::TrackRevisions { json, .. }
                | AuthoringCommand::Info { json, .. }
                | AuthoringCommand::Fields { json, .. }
                | AuthoringCommand::Charts { json, .. }
                | AuthoringCommand::Styles { json, .. } => *json,
            },
            Some(Command::Search(args)) => args.json,
            Some(Command::Notes(args)) => args.json,
            Some(Command::Index(args)) => args.json,
            Some(Command::Set(args)) => args.json,
            Some(Command::Insert(args)) => args.json,
            Some(Command::Delete(args)) => args.json,
            Some(Command::Batch(args)) => args.json,
            Some(Command::New(args)) => args.json,
            Some(Command::Sanitize(args)) => args.json,
            Some(Command::Table(args)) => args.json,
            Some(Command::Export(args)) => args.json,
            Some(Command::Render(args)) => args.json,
            Some(Command::Merge(args)) => args.json,
            Some(Command::Toc { action }) => match action {
                TocAction::Update(args) => args.json,
                TocAction::Insert(args) => args.save.json,
            },
            Some(Command::Watermark(args)) => match &args.action {
                WatermarkAction::Get { json } => *json,
                WatermarkAction::Set(a) => a.save.json,
                WatermarkAction::Clear(a) => a.save.json,
            },
            Some(Command::Sdt(args)) => match &args.action {
                SdtAction::List { json } => *json,
                SdtAction::Set(a) => a.save.json,
                SdtAction::Insert(a) => a.save.json,
            },
            Some(Command::Columns(args)) => args.save.json,
            Some(Command::Textbox(args)) => match &args.action {
                TextboxAction::List { json } => *json,
                TextboxAction::Set(a) => a.save.json,
                TextboxAction::Insert { content, .. } => content.save.json,
                TextboxAction::Delete { save, .. } => save.json,
            },
            Some(Command::Equation(args)) => match &args.action {
                EquationAction::List { json } => *json,
                EquationAction::Insert(a) => a.save.json,
                EquationAction::Set(a) => a.save.json,
                EquationAction::Delete { save, .. } => save.json,
            },
            Some(Command::ImportMd(args)) => args.json,
            Some(Command::ExportMd(args)) => args.json,
            Some(Command::ExportRtf(args)) => args.json,
            Some(Command::PageSetup(args)) => args.json,
            Some(Command::Header(args) | Command::Footer(args)) => args.json,
            _ => false,
        }
    }
}

pub async fn run(cli: Cli) -> Result<()> {
    crate::fonts::set_font_dir(cli.font_dir)?;
    let author = |name: Option<String>| name.unwrap_or_else(ops::default_author);
    let Some(command) = cli.command else {
        let file = cli.file.as_deref();
        let (author, bridge) = (author(cli.author), !cli.no_bridge);
        return open_editor(file, cli.text_ui, author, cli.ko, cli.protocol, bridge);
    };
    match command {
        Command::Index(a) => {
            let IndexArgs {
                dir,
                depth,
                status,
                clear,
                all,
                json,
            } = *a;
            let index = crate::index::DocIndex::open_default()?;
            if status {
                let stats = index.status()?;
                if json {
                    return print_json(&stats);
                }
                println!(
                    "{} documents, {} indexed directories",
                    stats.doc_count, stats.root_count
                );
            } else if clear {
                let removed = index.clear((!all).then_some(dir.as_path()))?;
                if json {
                    return print_json(&serde_json::json!({"removed":removed}));
                }
                println!("Removed {removed} documents");
            } else {
                let stats = index.scan_root(&dir, depth)?;
                if json {
                    return print_json(&stats);
                }
                println!(
                    "{} indexed, {} unchanged, {} removed",
                    stats.indexed, stats.unchanged, stats.removed
                );
            }
            Ok(())
        }
        Command::Search(a) => {
            let SearchArgs {
                query,
                dir,
                limit,
                json,
            } = *a;
            let hits = match crate::index::search_default(
                &query,
                &ops::PathScope::default(),
                dir.as_deref(),
                limit,
            ) {
                Ok(hits) => hits,
                Err(err) if bitefoundry_sqlite::is_corruption_error(&err) => {
                    let saved = bitefoundry_sqlite::quarantine_corrupt_db(
                        &crate::index::default_db_path(),
                    )?;
                    eprintln!("Corrupt index moved to {}", ops::shown(&saved));
                    Vec::new()
                }
                Err(err) => return Err(err),
            };
            if json {
                return print_json(&hits);
            }
            for hit in hits {
                println!("{}\t{}", clean(&ops::shown(&hit.path)), clean(&hit.snippet));
            }
            Ok(())
        }
        Command::Open {
            file,
            text_ui,
            protocol,
            author: name,
            ko,
            no_bridge,
        } => open_editor(Some(&file), text_ui, author(name), ko, protocol, !no_bridge),
        Command::New(args) => {
            let NewArgs {
                file,
                from,
                no_open,
                text_ui,
                protocol,
                author: name,
                ko,
                no_bridge,
                strip_signatures,
                force_unprotect,
                json,
            } = *args;
            let create = |file: &Path| match &from {
                Some(template) => {
                    ops::create_from_template(template, file, strip_signatures, force_unprotect)
                }
                None => ops::create_new(file),
            };
            if !(no_open || json) {
                match file.as_deref() {
                    // A template never replaces a file, so with --from an existing one is refused.
                    Some(file) if from.is_some() || !file.exists() => {
                        create(file)?;
                    }
                    None if from.is_some() => bail!("`docx new --from` needs an output file"),
                    _ => {}
                }
                let (file, author) = (file.as_deref(), author(name));
                return open_editor(file, text_ui, author, ko, protocol, !no_bridge);
            }
            let Some(file) = file else {
                bail!("`docx new --no-open` and `docx new --json` need an output file");
            };
            let result = create(&file)?;
            if json {
                return print_json(&result);
            }
            println!("created {}", clean(&result.output));
            Ok(())
        }
        Command::Set(args) => {
            let SetArgs {
                file,
                target,
                text,
                runs,
                font,
                size,
                color,
                bold,
                italic,
                underline,
                paragraph:
                    ParagraphArgs {
                        align,
                        page_break_before,
                        keep_next,
                        keep_lines,
                        widow_control,
                        list,
                        list_level,
                        list_num_id,
                        list_start,
                        run,
                        strike,
                        hyperlink,
                    },
                look,
                highlight,
                vert_align,
                space_before_pt,
                space_after_pt,
                line_spacing,
                indent_left_pt,
                track_changes,
                author,
                strip_signatures,
                force_unprotect,
                output,
                json,
            } = *args;
            let params = ops::SetParagraphParams {
                target,
                text,
                runs: runs.as_deref().map(parse_runs).transpose()?,
                font,
                size_pt: size,
                color,
                bold,
                italic,
                underline,
                strike,
                hyperlink,
                align,
                page_break_before,
                keep_next,
                keep_lines,
                widow_control,
                list,
                list_level,
                list_num_id,
                list_start,
                double_strike: run.double_strike,
                underline_style: run.underline_style,
                letter_spacing_twips: run.letter_spacing_twips,
                east_asia_font: run.east_asia_font,
                char_style: run.char_style,
                highlight,
                vert_align,
                space_before_pt,
                space_after_pt,
                line_spacing,
                indent_left_pt,
                track_changes,
                author,
                strip_signatures,
                style: look.style,
                shading: look.shading,
                border_box: look.border_box,
                tabs: (!look.tab.is_empty()).then_some(look.tab),
                clear_tabs: look.clear_tabs,
                run_shading: look.run_shading,
                caps: look.caps,
                small_caps: look.small_caps,
                force_unprotect,
                ..ops::SetParagraphParams::default()
            };
            let shown_target = clean(&params.target);
            let result = ops::set_paragraph(&file, output.as_deref(), params)?;
            if json {
                return print_json(&result);
            }
            print_edit(&shown_target, &result.output, &result.outcome);
            Ok(())
        }
        Command::Insert(args) => {
            let a = *args;
            let params = ops::InsertParagraphParams {
                after: a.after,
                text: a.text,
                runs: a.runs.as_deref().map(parse_runs).transpose()?,
                heading_level: a.heading,
                align: a.align,
                style: a.style,
                list: a.list,
                list_level: a.list_level,
                list_num_id: a.list_num_id,
                list_start: a.list_start,
                double_strike: a.run.double_strike,
                underline_style: a.run.underline_style,
                letter_spacing_twips: a.run.letter_spacing_twips,
                east_asia_font: a.run.east_asia_font,
                char_style: a.run.char_style,
                track_changes: a.track_changes,
                author: a.save.author,
                strip_signatures: a.save.strip_signatures,
                force_unprotect: a.save.force_unprotect,
                ..ops::InsertParagraphParams::default()
            };
            let result = ops::insert_paragraph(&a.file, a.save.output.as_deref(), params)?;
            print_updated(&result, a.json)
        }
        Command::Delete(args) => {
            let a = *args;
            let params = ops::DeleteBlockParams {
                target: a.target,
                track_changes: a.track_changes,
                author: a.save.author,
                strip_signatures: a.save.strip_signatures,
                force_unprotect: a.save.force_unprotect,
            };
            let result = ops::delete_block(&a.file, a.save.output.as_deref(), params)?;
            print_updated(&result, a.json)
        }
        Command::Batch(args) => {
            let a = *args;
            let params = ops::BatchParams {
                ops: serde_json::from_str(&json_arg(&a.ops)?)
                    .context("--ops is a JSON array of edits")?,
                track_changes: a.track_changes,
                author: a.save.author,
                strip_signatures: a.save.strip_signatures,
                force_unprotect: a.save.force_unprotect,
            };
            let result = ops::batch(&a.file, a.save.output.as_deref(), params)?;
            print_updated(&result, a.json)
        }
        Command::Table(args) => {
            let TableArgs {
                file,
                table_path,
                action,
                track_changes,
                author,
                strip_signatures,
                force_unprotect,
                output,
                json,
            } = *args;
            use ops::TableEditAction as A;
            let base = ops::TableEditParams {
                target: table_path,
                track_changes,
                author,
                strip_signatures,
                force_unprotect,
                ..ops::TableEditParams::default()
            };
            let on = |action| ops::TableEditParams {
                action,
                ..base.clone()
            };
            let params = match action {
                TableAction::Insert { after, rows, cols } => {
                    if let Some(extra) = &base.target {
                        bail!("`docx table <file> insert` takes no table path (got {extra})");
                    }
                    ops::TableEditParams {
                        after,
                        rows: Some(rows),
                        cols: Some(cols),
                        ..on(A::InsertTable)
                    }
                }
                TableAction::AddRow { at, cells } => ops::TableEditParams {
                    at,
                    cells: cells.0,
                    ..on(A::AddRow)
                },
                TableAction::DelRow { row } => ops::TableEditParams {
                    at: Some(row),
                    ..on(A::DeleteRow)
                },
                TableAction::AddCol { at } => ops::TableEditParams {
                    at,
                    ..on(A::AddCol)
                },
                TableAction::DelCol { col } => ops::TableEditParams {
                    at: Some(col),
                    ..on(A::DeleteCol)
                },
                TableAction::StyleCell(cell) => ops::TableEditParams {
                    cell_path: Some(cell.cell_path),
                    margins: cell.margins,
                    clear_margins: cell.clear_margins,
                    text_direction: cell.text_direction,
                    clear_text_direction: cell.clear_text_direction,
                    no_wrap: cell.no_wrap,
                    shading: cell.shading,
                    clear_shading: cell.clear_shading,
                    v_align: cell.valign,
                    clear_v_align: cell.clear_valign,
                    border_color: cell.border_color,
                    border_style: cell.border_style,
                    ..on(A::StyleCell)
                },
                TableAction::Merge(m) => ops::TableEditParams {
                    start_row: Some(m.start_row),
                    start_col: Some(m.start_col),
                    end_row: Some(m.end_row),
                    end_col: Some(m.end_col),
                    ..on(A::Merge)
                },
                TableAction::Split { row, col } => ops::TableEditParams {
                    row: Some(row),
                    col: Some(col),
                    ..on(A::Split)
                },
                TableAction::SetWidths(w) => ops::TableEditParams {
                    width_mm: w.width_mm,
                    width_pct: w.width_pct,
                    col_widths_mm: w.col_widths_mm,
                    ..on(A::SetWidths)
                },
                TableAction::SetProps(p) => {
                    let TablePropsArgs {
                        widths,
                        align,
                        indent_dxa,
                        look,
                        tbl_style,
                        cell_margins,
                        borders,
                        layout_fixed,
                        shading,
                        clear_shading,
                    } = *p;
                    ops::TableEditParams {
                        align,
                        indent_dxa,
                        look,
                        tbl_style,
                        cell_margins,
                        borders,
                        layout_fixed,
                        shading,
                        clear_shading,
                        width_mm: widths.width_mm,
                        width_pct: widths.width_pct,
                        col_widths_mm: widths.col_widths_mm,
                        ..on(A::SetProps)
                    }
                }
                TableAction::RowProps(p) => ops::TableEditParams {
                    height: p.height,
                    clear_height: p.clear_height,
                    row: Some(p.row),
                    cant_split: p.cant_split,
                    repeat_header: p.repeat_header,
                    ..on(A::RowProps)
                },
            };
            print_updated(&ops::table_edit(&file, output.as_deref(), params)?, json)
        }
        Command::Image {
            file,
            action,
            author,
            strip_signatures,
            force_unprotect,
            output,
            json,
        } => {
            let output = output.as_deref();
            let result = match action {
                ImageAction::Insert {
                    image,
                    after,
                    width_mm,
                    alt,
                } => {
                    let params = ops::InsertImageParams {
                        after,
                        width_mm,
                        alt_name: alt,
                        author,
                        strip_signatures,
                        force_unprotect,
                        ..Default::default()
                    };
                    ops::insert_image(&file, &image, output, params)?
                }
                ImageAction::Inline {
                    target,
                    image,
                    at_char,
                    width_mm,
                    height_mm,
                    alt,
                } => ops::insert_image(
                    &file,
                    &image,
                    output,
                    ops::InsertImageParams {
                        action: ops::ImageAction::Inline,
                        target: Some(target),
                        at_char,
                        width_mm,
                        height_mm,
                        alt_name: alt,
                        author,
                        strip_signatures,
                        force_unprotect,
                        ..Default::default()
                    },
                )?,
                ImageAction::Replace {
                    target,
                    image,
                    index,
                    alt,
                } => ops::insert_image(
                    &file,
                    &image,
                    output,
                    ops::InsertImageParams {
                        action: ops::ImageAction::Replace,
                        target: Some(target),
                        drawing_index: index,
                        alt_name: alt,
                        author,
                        strip_signatures,
                        force_unprotect,
                        ..Default::default()
                    },
                )?,
                ImageAction::Resize {
                    target,
                    index,
                    width_mm,
                    height_mm,
                } => {
                    let params = ops::ResizeImageParams {
                        target,
                        drawing_index: index,
                        width_mm,
                        height_mm,
                        author,
                        strip_signatures,
                        force_unprotect,
                    };
                    ops::resize_image(&file, output, params)?
                }
                ImageAction::Delete { target, index } => {
                    let params = ops::DeleteImageParams {
                        target,
                        drawing_index: index,
                        author,
                        strip_signatures,
                        force_unprotect,
                    };
                    ops::delete_image(&file, output, params)?
                }
            };
            print_updated(&result, json)
        }
        Command::Export(args) => {
            let markup = ops::markup_view(Some(&args.markup))?;
            let pages = args.pages.as_deref();
            let result = ops::export_pdf_as(&args.file, &args.output, markup, pages)?;
            if args.json {
                return print_json(&result);
            }
            println!(
                "Exported {} ({} page(s), {} bytes)",
                clean(&result.output),
                result.pages,
                result.bytes_written
            );
            print_warnings(&result.warnings);
            Ok(())
        }
        Command::Render(args) => {
            let markup = ops::markup_view(Some(&args.markup))?;
            let pages = args.pages.as_deref();
            let result = ops::render_pages(&args.file, &args.out_dir, pages, markup)?;
            if args.json {
                return print_json(&result);
            }
            println!(
                "Rendered {} of {} page(s) into {}",
                result.pages.len(),
                result.total_pages,
                clean(&result.out_dir)
            );
            print_warnings(&result.warnings);
            Ok(())
        }
        Command::ImportMd(args) => {
            let result = ops::import_md(&args.file, &args.output)?;
            if args.json {
                return print_json(&result);
            }
            println!("Imported Markdown: {}", clean(&result.output));
            Ok(())
        }
        Command::ExportMd(args) => {
            let result = ops::export_md(&args.file, args.revisions, args.output.as_deref())?;
            print_export("Markdown", &result, args.json)
        }
        Command::ExportRtf(args) => {
            let result = ops::export_rtf(&args.file, args.output.as_deref())?;
            print_export("RTF", &result, args.json)
        }
        Command::PageSetup(args) => {
            let a = *args;
            if let Some(PageAction::Get { file }) = a.action {
                return print_json(&ops::page_setup_get(&file)?);
            }
            let file = a.file.context("page-setup needs a file or get")?;
            let params = ops::PageSetupParams {
                after: a.after,
                break_type: a.break_type,
                delete_section_break: a.delete_section_break,
                page_borders: a.page_borders,
                clear_page_borders: a.clear_page_borders,
                page_background: a.page_background,
                clear_page_background: a.clear_page_background,
                vertical_align: a.vertical_align,
                clear_vertical_align: a.clear_vertical_align,
                line_numbering: a.line_numbering,
                clear_line_numbering: a.clear_line_numbering,
                section_index: a.section,
                paper: a.paper,
                landscape: match (a.landscape, a.portrait) {
                    (true, _) => Some(true),
                    (_, true) => Some(false),
                    _ => None,
                },
                margin_top_mm: a.margin_top_mm,
                margin_bottom_mm: a.margin_bottom_mm,
                margin_left_mm: a.margin_left_mm,
                margin_right_mm: a.margin_right_mm,
                margin_header_mm: a.margin_header_mm,
                margin_footer_mm: a.margin_footer_mm,
                margin_gutter_mm: a.margin_gutter_mm,
                different_first_page: a.different_first_page,
                page_num_start: a.page_num_start,
                clear_page_num_start: a.clear_page_num_start,
                page_num_fmt: a.page_num_fmt,
                strip_signatures: a.strip_signatures,
                force_unprotect: a.force_unprotect,
                ..ops::PageSetupParams::default()
            };
            print_updated(
                &ops::page_setup(&file, a.output.as_deref(), params)?,
                a.json,
            )
        }
        Command::Header(args) => header_footer(HeaderFooterKind::Header, *args),
        Command::Footer(args) => header_footer(HeaderFooterKind::Footer, *args),
        Command::Notes(a) => {
            let NotesArgs {
                file,
                action,
                kind,
                save,
                json,
            } = *a;
            let (action, target, at_char, id, text, edits) = match action {
                NotesAction::List => {
                    let notes = ops::notes_list(&file)?;
                    if json {
                        return print_json(&notes);
                    }
                    for n in &notes {
                        let kind = match n.kind {
                            NoteKind::Footnote => "footnote",
                            NoteKind::Endnote => "endnote",
                        };
                        let anchor = n.anchor_path.as_deref().unwrap_or("-");
                        println!("#{}\t{kind}\t{anchor}\t{}", n.id, clean(&n.text));
                    }
                    return Ok(());
                }
                NotesAction::Add {
                    target,
                    text,
                    at_char,
                } => ("add", Some(target), at_char, None, Some(text), None),
                NotesAction::Edit { id, text, edits } => (
                    "edit",
                    None,
                    None,
                    Some(id),
                    text,
                    edits.as_deref().map(parse_json).transpose()?,
                ),
                NotesAction::Delete { id } => ("delete", None, None, Some(id), None, None),
            };
            let params = ops::NoteEditParams {
                edits,
                action: action.to_string(),
                kind,
                target,
                at_char,
                id,
                text,
                author: save.author,
                strip_signatures: save.strip_signatures,
            };
            let (output, force) = (save.output.as_deref(), save.force_unprotect);
            print_updated(&ops::notes_edit_with(&file, output, params, force)?, json)
        }
        Command::Outline { file, json } => {
            let outline = ops::outline(&file)?;
            if json {
                return print_json(&outline);
            }
            for h in &outline.headings {
                let indent = "  ".repeat(usize::from(h.level.saturating_sub(1)));
                println!("{indent}{}\t{}", clean(&h.text), h.path);
            }
            println!(
                "paragraphs {} · tables {} · revisions {} · comments {} · digitally signed: {}",
                outline.paragraph_count,
                outline.table_count,
                outline.revision_count,
                outline.comment_count,
                if outline.digitally_signed {
                    "yes"
                } else {
                    "no"
                }
            );
            if let Some(protection) = &outline.protection {
                println!("protection: {}", ops::protection_label(protection));
            }
            Ok(())
        }
        Command::Authoring(a) => authoring(*a),
        Command::Sanitize(args) => {
            let a = *args;
            let params = ops::SanitizeParams {
                remove_properties: !a.keep_properties,
                remove_thumbnail: a.remove_thumbnail,
                remove_rsids: !a.keep_rsids,
                remove_hidden_text: !a.keep_hidden,
                remove_web_hidden: a.remove_web_hidden,
                remove_comments: !a.keep_comments,
                accept_revisions: !a.keep_revisions,
                force_unprotect: a.force_unprotect,
                strip_signatures: a.strip_signatures,
                remove_custom_xml: a.remove_custom_xml,
                remove_printer_settings: a.remove_printer_settings,
                remove_glossary: a.remove_glossary,
                remove_active_x: a.remove_active_x,
                remove_attached_template: a.remove_attached_template,
                remove_embedded_properties: a.remove_embedded_properties,
                clear_property_field_caches: a.clear_property_field_caches,
            };
            let result = ops::sanitize(&a.file, &a.output, params)?;
            if a.json {
                return print_json(&result);
            }
            let o = &result.outcome;
            println!(
                "sanitized: {} part(s) removed, {} comment(s) removed, {} tracked change(s) accepted, {} hidden run(s) removed  (saved {})",
                o.removed_parts.len(),
                o.removed_comments,
                o.accepted_revisions,
                o.removed_hidden_runs,
                clean(&result.output)
            );
            Ok(())
        }
        Command::Stats { file, json } => {
            let stats = ops::stats(&file)?;
            if json {
                return print_json(&stats);
            }
            println!(
                "paragraphs {} · words {} · characters {} ({} without spaces) · Hangul {} · tables {}",
                stats.paragraphs,
                stats.words,
                stats.chars_with_spaces,
                stats.chars_without_spaces,
                stats.hangul_chars,
                stats.tables
            );
            Ok(())
        }
        Command::Get {
            file,
            path,
            json,
            annotated_md,
            include_table_format,
            ..
        } => {
            if include_table_format {
                return print_json(&ops::get_with_table_format(&file, Some(&path))?);
            }
            if annotated_md {
                println!("{}", ops::get_annotated_markdown(&file, Some(&path))?);
                return Ok(());
            }
            let content = ops::get(&file, Some(&path))?;
            if json {
                return print_json(&content);
            }
            for line in ops::content_lines(&content) {
                println!("{}", clean(&line));
            }
            Ok(())
        }
        Command::Diff(DiffArgs { old, new, json }) => {
            let diff = ops::diff(&old, &new)?;
            if json {
                return print_json(&diff);
            }
            for e in &diff.entries {
                let path = e.new_path.as_ref().or(e.old_path.as_ref());
                let path = path.map_or("-", String::as_str);
                let (old, new) = (opt(&e.old_text), opt(&e.new_text));
                match e.kind {
                    DiffKind::Deleted => println!("- {path}: {old}"),
                    DiffKind::Inserted => println!("+ {path}: {new}"),
                    DiffKind::Modified => println!("~ {path}: {old} → {new}"),
                }
            }
            Ok(())
        }
        Command::Compare(CompareArgs {
            old,
            new,
            output,
            author,
            strip_signatures,
            force_unprotect,
            json,
        }) => {
            let result = ops::compare(
                &old,
                &new,
                &output,
                author,
                strip_signatures,
                force_unprotect,
            )?;
            if json {
                return print_json(&result);
            }
            let o = &result.outcome;
            println!(
                "compared: {} insertion(s), {} deletion(s), {} modified paragraph(s)  (saved {})",
                o.insertions,
                o.deletions,
                o.modified_paragraphs,
                clean(&result.output)
            );
            if !o.skipped_table_paths.is_empty() {
                println!(
                    "changed tables saved without tracked changes: {}",
                    o.skipped_table_paths.join(", ")
                );
            }
            Ok(())
        }
        Command::Revisions {
            file,
            action,
            save,
            json,
        } => {
            use ops::RevisionAction as A;
            let (action, id) = match action {
                RevisionsAction::List => return print_revisions(&file, json),
                RevisionsAction::Accept { id } => (A::Accept, Some(id)),
                RevisionsAction::Reject { id } => (A::Reject, Some(id)),
                RevisionsAction::AcceptAll => (A::AcceptAll, None),
                RevisionsAction::RejectAll => (A::RejectAll, None),
            };
            let params = ops::ReviewRevisionsParams {
                action,
                id,
                author: save.author,
                strip_signatures: save.strip_signatures,
                force_unprotect: save.force_unprotect,
            };
            print_updated(
                &ops::review_revisions(&file, save.output.as_deref(), params)?,
                json,
            )
        }
        Command::Comments {
            file,
            action,
            save,
            json,
        } => {
            use ops::CommentAction as A;
            let base = ops::CommentEditParams {
                action: A::Delete,
                target: None,
                text: None,
                start_char: None,
                end_target: None,
                end_char: None,
                parent_id: None,
                id: None,
                resolved: None,
                author: save.author,
                strip_signatures: save.strip_signatures,
                force_unprotect: save.force_unprotect,
            };
            let params = match action {
                CommentsAction::List => return print_comments(&file, json),
                CommentsAction::Add(add) => ops::CommentEditParams {
                    action: A::Add,
                    target: Some(add.target),
                    text: Some(add.text),
                    start_char: add.start_char,
                    end_target: add.end_target,
                    end_char: add.end_char,
                    ..base
                },
                CommentsAction::Edit { id, text } => ops::CommentEditParams {
                    action: A::Edit,
                    id: Some(id),
                    text: Some(text),
                    ..base
                },
                CommentsAction::Reply { parent_id, text } => ops::CommentEditParams {
                    action: A::Reply,
                    parent_id: Some(parent_id),
                    text: Some(text),
                    ..base
                },
                CommentsAction::Resolve { id, reopen } => ops::CommentEditParams {
                    action: A::Resolve,
                    id: Some(id),
                    resolved: Some(!reopen),
                    ..base
                },
                CommentsAction::Delete { id } => ops::CommentEditParams {
                    id: Some(id),
                    ..base
                },
            };
            print_updated(
                &ops::edit_comments(&file, save.output.as_deref(), params)?,
                json,
            )
        }
        Command::Fill {
            template,
            data,
            output,
            force_unprotect,
            strip_signatures,
            json,
        } => {
            let vars = ops::load_vars_file(&data)?;
            let (force, strip) = (force_unprotect, strip_signatures);
            let result = ops::fill_with_options(&template, &output, &vars, force, strip)?;
            if json {
                return print_json(&result);
            }
            print_fill(&result.output, &result.outcome);
            Ok(())
        }
        Command::Merge(args) => {
            let params = MergeParams {
                name_field: args.name_field,
                eval_date_utc: args.date,
                strict_missing: !args.allow_missing,
                force_unprotect: args.force_unprotect,
                strip_signatures: args.strip_signatures,
                pdf: args.pdf,
                pdf_only: args.pdf_only,
                markup: args.markup,
            };
            let result = ops::merge(
                &args.template,
                Some(&args.data),
                None,
                &args.out_dir,
                &params,
            )?;
            if args.json {
                return print_json(&result);
            }
            for record in &result.outputs {
                let pdf = record.pdf.as_ref().map(|pdf| &pdf.output);
                for path in record.output.iter().chain(pdf) {
                    println!("{}", clean(path));
                }
            }
            let (count, dir) = (result.outputs.len(), clean(&result.out_dir));
            println!("Merged {count} documents into {dir}");
            Ok(())
        }
        Command::Refresh(args) => {
            let write = ops::Write {
                params: ops::RefreshParams {},
                strip_signatures: args.strip_signatures,
                force_unprotect: args.force_unprotect,
            };
            let result = ops::fields_refresh(&args.file, args.output.as_deref(), write)?;
            if args.json {
                return print_json(&result);
            }
            let (output, passes) = (&result["output"], &result["iterations"]);
            let output = clean(output.as_str().unwrap_or_default());
            println!(
                "Refreshed {output}: {} fields in {passes} passes",
                result["updated"]
            );
            Ok(())
        }
        Command::Audit { file, json } => {
            let report = ops::audit(&file)?;
            if json {
                return print_json(&report);
            }
            report.to_string().lines().for_each(|line| {
                println!(
                    "{}",
                    line.split('\t').map(clean).collect::<Vec<_>>().join("\t")
                );
            });
            Ok(())
        }
        Command::Toc {
            action: TocAction::Update(args),
        } => {
            let (force, strip) = (args.force_unprotect, args.strip_signatures);
            let result = ops::toc_update(&args.file, args.output.as_deref(), force, strip)?;
            if args.json {
                return print_json(&result);
            }
            let (entries, passes) = (result.entries, result.iterations);
            let output = clean(&result.output);
            println!("Updated TOC of {output}: {entries} entries in {passes} passes");
            Ok(())
        }
        Command::Toc {
            action: TocAction::Insert(args),
        } => {
            let params = ops::TocInsertParams {
                after: args.after,
                min_level: args.min_level,
                max_level: args.max_level,
                use_hyperlinks: !args.no_hyperlinks,
                strip_signatures: args.save.strip_signatures,
                force_unprotect: args.save.force_unprotect,
            };
            let result = ops::toc_insert(&args.file, args.save.output.as_deref(), params)?;
            if args.save.json {
                return print_json(&result);
            }
            let (at, entries) = (&result.created_path, result.entries);
            let output = clean(&result.output);
            println!("Inserted TOC at {at} of {output}: {entries} entries");
            Ok(())
        }
        Command::Watermark(args) => watermark(*args),
        Command::Sdt(args) => sdt(*args),
        Command::Columns(args) => columns(*args),
        Command::Textbox(args) => textbox(*args),
        Command::Equation(args) => equation(*args),
        Command::Mcp {
            read_only,
            root,
            max_output_chars,
        } => mcp::run(read_only, root.as_deref(), max_output_chars).await,
        Command::Serve {
            host,
            port,
            read_only,
            root,
        } => serve::run(host, port, read_only, root.as_deref()).await,
    }
}

fn authoring(command: AuthoringCommand) -> Result<()> {
    match command {
        AuthoringCommand::Info { file, .. }
        | AuthoringCommand::Properties {
            action: PropertiesAction::Get { file },
            ..
        } => print_json(&ops::properties(&file)?),
        AuthoringCommand::Properties {
            action: PropertiesAction::Set(a),
            json,
        } => a.save.apply(
            ops::PropertiesParams {
                title: a.title,
                clear_title: a.clear_title,
                creator: a.creator,
                clear_creator: a.clear_creator,
                subject: a.subject,
                clear_subject: a.clear_subject,
                description: a.description,
                clear_description: a.clear_description,
                keywords: a.keywords,
                clear_keywords: a.clear_keywords,
                last_modified_by: a.last_modified_by,
                clear_last_modified_by: a.clear_last_modified_by,
                category: a.category,
                clear_category: a.clear_category,
                content_status: a.content_status,
                clear_content_status: a.clear_content_status,
                created: a.created,
                clear_created: a.clear_created,
                modified: a.modified,
                clear_modified: a.clear_modified,
                revision: a.revision,
                clear_revision: a.clear_revision,
            },
            json,
            ops::properties_set,
        ),
        AuthoringCommand::TrackRevisions {
            action: TrackAction::Set { save, enabled },
            json,
        } => save.apply(ops::TrackParams { enabled }, json, ops::track_revisions_set),
        AuthoringCommand::Protection {
            action:
                ProtectionAction::Set {
                    save,
                    kind,
                    clear,
                    enforced,
                    formatting,
                },
            json,
        } => save.apply(
            ops::ProtectionParams {
                kind,
                clear,
                enforced,
                formatting,
            },
            json,
            ops::protection_set,
        ),
        AuthoringCommand::Bookmarks { action, json } => match action {
            BookmarksAction::List { file } => print_json(&ops::bookmarks(&file)?),
            BookmarksAction::Add {
                save,
                name,
                start_path,
                start_char,
                end_path,
                end_char,
            } => save.apply(
                ops::BookmarkParams {
                    action: "add".into(),
                    name,
                    start_path: Some(start_path),
                    start_char,
                    end_path,
                    end_char,
                },
                json,
                ops::bookmark_edit,
            ),
            BookmarksAction::Delete { save, name } => save.apply(
                ops::BookmarkParams {
                    action: "delete".into(),
                    name,
                    start_path: None,
                    start_char: None,
                    end_path: None,
                    end_char: None,
                },
                json,
                ops::bookmark_edit,
            ),
        },
        AuthoringCommand::Styles { file, action, json } => {
            let file = match action {
                None => file.context("styles needs a file or subcommand")?,
                Some(StylesAction::List {
                    file,
                    detail: false,
                }) => file,
                Some(StylesAction::List { file, detail: true }) => {
                    return print_json(&ops::styles_detail(&file)?)
                }
                Some(StylesAction::Upsert(a)) => {
                    return a.save.apply(
                        ops::StyleParams {
                            style_id: a.style_id,
                            name: a.name,
                            is_character: a.is_character,
                            based_on: a.based_on,
                            next: a.next,
                            is_default: a.is_default,
                            quick_format: a.quick_format,
                            para_props: a.para_props.map(Box::new),
                            run_props: a.run_props,
                            run_patch: a.run_patch.map(Box::new),
                        },
                        json,
                        ops::style_upsert,
                    )
                }
                Some(StylesAction::Defaults(a)) => {
                    return a.save.apply(
                        bitefoundry_docx::DocDefaults {
                            font: a.font,
                            east_asia_font: a.east_asia_font,
                            font_size_half_pt: a.font_size_half_pt,
                            color: a.color,
                            spacing: a.spacing,
                            align: a.align,
                        },
                        json,
                        ops::doc_defaults,
                    )
                }
            };
            let styles = ops::styles_list(&file)?;
            if json {
                return print_json(&styles);
            }
            for s in &styles {
                let heading = s.heading_level.map(|level| format!("h{level}"));
                let size = s
                    .font_size_half_pt
                    .map(|h| format!("{}pt", f32::from(h) / 2.0));
                let marks = [
                    (s.bold, "bold"),
                    (s.italic, "italic"),
                    (s.is_default, "default"),
                ];
                let marks: Vec<&str> = marks.iter().filter(|m| m.0).map(|m| m.1).collect();
                println!(
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    clean(&s.id),
                    clean(&s.name),
                    opt(&heading),
                    opt(&s.font),
                    opt(&size),
                    opt(&s.color),
                    marks.join(" ")
                );
            }
            Ok(())
        }

        AuthoringCommand::Charts { file, action, json } => {
            let file = match action {
                None => file.context("charts needs a file or subcommand")?,
                Some(ChartsAction::List { file }) => file,
                Some(ChartsAction::Insert(args)) => {
                    let params = ops::ChartInsertParams {
                        target: args.target,
                        position: args.position,
                        spec: InsertChartSpec {
                            kind: args.kind,
                            title: args.title,
                            series: parse_json(&args.series)?,
                            show_legend: args.legend,
                            x_axis_title: args.x_axis_title,
                            y_axis_title: args.y_axis_title,
                            show_data_labels: args.data_labels,
                            width_emu: args.width_emu,
                            height_emu: args.height_emu,
                        },
                    };
                    return args.save.apply(params, json, ops::chart_insert);
                }
                Some(ChartsAction::Update {
                    save,
                    target,
                    title,
                    categories,
                    series,
                    xlsx_path,
                }) => {
                    return save.apply(
                        ops::ChartParams {
                            target,
                            title,
                            categories: categories.as_deref().map(parse_json).transpose()?,
                            series: series.as_deref().map(parse_json).transpose()?,
                            xlsx_path,
                        },
                        json,
                        |path, output, p| {
                            ops::chart_update(path, output, p, &ops::PathScope::default())
                        },
                    )
                }
                Some(ChartsAction::Delete { save, target }) => {
                    return save.apply(ops::TargetParams { target }, json, ops::chart_delete)
                }
            };
            let result = ops::charts(&file)?;
            if json {
                return print_json(&result);
            }
            for c in &result.charts {
                let (title, n) = (opt(&c.title), c.series.len());
                let preview = c.series.first().map_or_else(String::new, |s| {
                    format!("{}: {}", opt(&s.name), clean(&s.values.join(", ")))
                });
                let kind = clean(&c.chart_type);
                println!("{}\t{kind}\t{title}\t{n}\t{preview}", clean(&c.target));
            }
            Ok(())
        }
        AuthoringCommand::Fields { file, action, json } => {
            let file = match action {
                None => file.context("fields needs a file or subcommand")?,
                Some(FieldsAction::List { file }) => file,
                Some(FieldsAction::Insert {
                    save,
                    target,
                    instruction,
                    at_char,
                    cached_result,
                }) => {
                    return save.apply(
                        ops::FieldParams {
                            target,
                            instruction,
                            at_char,
                            cached_result,
                        },
                        json,
                        ops::field_insert,
                    )
                }
                Some(FieldsAction::Update(save)) => {
                    return print_json(&ops::fields_update(
                        &save.file,
                        save.output.as_deref(),
                        save.write(ops::RefreshParams {}),
                    )?)
                }
            };
            let result = ops::fields(&file)?;
            if json {
                return print_json(&result);
            }
            for f in &result.fields {
                let (kind, text) = (field_kind(&f.kind), clean(&f.cached_result));
                println!("{}\t{}\t{kind}\t{text}", clean(&f.story), f.start_path);
            }
            if let Some(toc) = &result.toc {
                let (min, max) = (toc.min_level, toc.max_level);
                let entries = toc.existing_entries;
                println!("toc: levels {min}-{max}, {entries} entries");
            }
            Ok(())
        }
    }
}

fn watermark(args: WatermarkArgs) -> Result<()> {
    let (params, save) = match args.action {
        WatermarkAction::Get { json } => {
            let result = ops::watermark(&args.file)?;
            if json {
                return print_json(&result);
            }
            match &result.watermark {
                Some(w) => {
                    let lay = if w.diagonal { "diagonal" } else { "horizontal" };
                    let fill = if w.semitransparent {
                        "semitransparent"
                    } else {
                        "opaque"
                    };
                    let color = w.color.as_deref().unwrap_or("C0C0C0");
                    println!("{}\t{lay}\t{fill}\t{}", clean(&w.text), clean(color));
                }
                None => println!("no watermark"),
            }
            return Ok(());
        }
        WatermarkAction::Set(a) => (
            ops::WatermarkParams {
                text: Some(a.text),
                font: a.font,
                color: a.color,
                diagonal: Some(!a.horizontal),
                semitransparent: Some(!a.opaque),
                section_index: a.section,
                ..Default::default()
            },
            a.save,
        ),
        WatermarkAction::Clear(a) => (
            ops::WatermarkParams {
                clear: true,
                section_index: a.section,
                ..Default::default()
            },
            a.save,
        ),
    };
    let params = ops::WatermarkParams {
        strip_signatures: save.strip_signatures,
        force_unprotect: save.force_unprotect,
        ..params
    };
    let result = ops::set_watermark(&args.file, save.output.as_deref(), params)?;
    print_updated(&result, save.json)
}

fn columns(args: ColumnsArgs) -> Result<()> {
    let twips = |mm: f32| -> Result<u32> {
        let value = (mm * 1440.0 / 25.4).round();
        if !mm.is_finite() || mm < 0.0 || value >= u32::MAX as f32 {
            bail!("{mm} mm is not a length")
        }
        Ok(value as u32)
    };
    let widths = args.widths_mm.iter().map(|&mm| twips(mm));
    let widths = widths.collect::<Result<Vec<u32>>>()?;
    let params = ops::ColumnsParams {
        num: args.num,
        section_index: args.section,
        space_twips: args.space_mm.map(twips).transpose()?,
        sep: args.sep,
        widths_twips: Some(widths).filter(|w| !w.is_empty()),
        strip_signatures: args.save.strip_signatures,
        force_unprotect: args.save.force_unprotect,
    };
    let result = ops::set_columns(&args.file, args.save.output.as_deref(), params)?;
    print_updated(&result, args.save.json)
}

fn textbox(args: TextboxArgs) -> Result<()> {
    let (mut params, save) = match args.action {
        TextboxAction::List { json } => {
            let result = ops::textboxes(&args.file)?;
            if json {
                return print_json(&result);
            }
            for b in &result.textboxes {
                let branches = match (b.has_choice, b.has_fallback) {
                    (true, true) => "drawingml+vml",
                    (true, false) => "drawingml",
                    _ => "vml",
                };
                let text = b.paragraphs.join(" / ");
                println!("{}\t{branches}\t{}", clean(&b.target), clean(&text));
            }
            return Ok(());
        }
        TextboxAction::Set(a) => (
            ops::TextboxSetParams {
                target: a.target,
                paragraphs: Some(a.text),
                ..Default::default()
            },
            a.save,
        ),
        TextboxAction::Delete { target, save } => (
            ops::TextboxSetParams {
                target,
                action: Some("delete".into()),
                ..Default::default()
            },
            save,
        ),
        TextboxAction::Insert {
            content,
            width_mm,
            height_mm,
            x_mm,
            y_mm,
            wrap,
            wrap_side,
            fill_color,
            border_color,
        } => (
            ops::TextboxSetParams {
                target: content.target,
                paragraphs: Some(content.text),
                action: Some("insert".into()),
                width_mm: Some(width_mm),
                height_mm: Some(height_mm),
                x_mm,
                y_mm,
                wrap,
                wrap_side,
                fill_color,
                border_color,
                ..Default::default()
            },
            content.save,
        ),
    };
    params.strip_signatures = save.strip_signatures;
    params.force_unprotect = save.force_unprotect;
    let result = ops::set_textbox(&args.file, save.output.as_deref(), params)?;
    print_updated(&result, save.json)
}

fn equation(args: EquationArgs) -> Result<()> {
    let (action, target, latex, display, save) = match args.action {
        EquationAction::List { json } => {
            let result = ops::equations(&args.file)?;
            if json {
                return print_json(&result);
            }
            for e in &result.equations {
                let kind = if e.display { "display" } else { "inline" };
                println!("{}\t{kind}\t{}", clean(&e.target), clean(&e.latex));
            }
            return Ok(());
        }
        EquationAction::Insert(a) => (
            ops::EquationAction::Insert,
            a.target,
            Some(a.latex),
            a.display,
            a.save,
        ),
        EquationAction::Set(a) => (
            ops::EquationAction::Set,
            a.target,
            Some(a.latex),
            false,
            a.save,
        ),
        EquationAction::Delete { target, save } => {
            (ops::EquationAction::Delete, target, None, false, save)
        }
    };
    let params = ops::EquationEditParams {
        action,
        target,
        latex,
        display,
        strip_signatures: save.strip_signatures,
        force_unprotect: save.force_unprotect,
    };
    let result = ops::edit_equation(&args.file, save.output.as_deref(), params)?;
    print_updated(&result, save.json)
}

fn sdt(args: SdtArgs) -> Result<()> {
    let a = match args.action {
        SdtAction::List { json } => {
            let result = ops::sdts(&args.file)?;
            if json {
                return print_json(&result);
            }
            for c in &result.sdts {
                let kind = match &c.kind {
                    SdtKind::Checkbox { .. } => "checkbox",
                    SdtKind::Dropdown { .. } => "dropdown",
                    SdtKind::Date { .. } => "date",
                    SdtKind::PlainText => "text",
                    SdtKind::RichText => "rich_text",
                    SdtKind::Other(name) => name,
                };
                let name = c.tag.as_ref().or(c.alias.as_ref());
                println!(
                    "{}\t{}\t{}\t{}",
                    c.target,
                    clean(kind),
                    name.map_or_else(|| "-".to_string(), |n| clean(n)),
                    clean(&c.text)
                );
            }
            return Ok(());
        }
        SdtAction::Insert(a) => {
            let option = |raw: &String| {
                let (display, value) = raw.split_once('=').unwrap_or((raw, raw));
                SdtOption {
                    display_text: display.to_string(),
                    value: value.to_string(),
                }
            };
            let params = ops::SdtInsertParams {
                kind: a.kind,
                after: a.after,
                in_paragraph: a.in_paragraph,
                at_char: a.at_char,
                alias: a.alias,
                tag: a.tag,
                placeholder: a.placeholder,
                options: a.options.iter().map(option).collect(),
                date_format: a.date_format,
                lock: a.lock,
                checked: a.checked,
                dropdown: a.dropdown,
                date: a.date,
                display_text: a.display_text,
                text: a.text,
                strip_signatures: a.save.strip_signatures,
                force_unprotect: a.save.force_unprotect,
            };
            let result = ops::sdt_insert(&args.file, a.save.output.as_deref(), params)?;
            return print_updated(&result, a.save.json);
        }
        SdtAction::Set(a) => a,
    };
    let params = ops::SdtSetParams {
        selector: a.selector,
        checked: a.checked,
        dropdown: a.dropdown,
        date: a.date,
        display_text: a.display,
        text: a.text,
        strip_signatures: a.save.strip_signatures,
        force_unprotect: a.save.force_unprotect,
        ..Default::default()
    };
    let result = ops::set_sdt(&args.file, a.save.output.as_deref(), params)?;
    print_updated(&result, a.save.json)
}

fn header_footer(kind: HeaderFooterKind, a: HeaderFooterArgs) -> Result<()> {
    let params = ops::HeaderFooterParams {
        section_index: a.section,
        edits: a.edits.as_deref().map(parse_json).transpose()?,
        kind,
        slot: a.slot,
        text: a.text,
        align: a.align,
        page_numbers: a.page_numbers,
        clear: a.clear,
        inherit: a.inherit,
        author: None,
        strip_signatures: a.strip_signatures,
    };
    let (output, force) = (a.output.as_deref(), a.force_unprotect);
    print_updated(
        &ops::header_footer_with(&a.file, output, params, force)?,
        a.json,
    )
}

fn print_revisions(file: &Path, json: bool) -> Result<()> {
    let revisions = ops::revisions(file)?;
    if json {
        return print_json(&revisions);
    }
    for r in &revisions {
        let (sign, text) = match r.kind {
            RevisionKind::Insert => ("+", clean(&r.text)),
            RevisionKind::Delete => ("-", clean(&r.text)),
            RevisionKind::ParagraphMarkDelete => ("-", "¶".to_string()),
            RevisionKind::ParagraphMarkInsert => ("+", "¶".to_string()),
            RevisionKind::MoveFrom => ("<-", clean(&r.text)),
            RevisionKind::MoveTo => ("->", clean(&r.text)),
            RevisionKind::RunPropsChange => ("~", clean(&r.text)),
            RevisionKind::ParagraphPropsChange => ("¶~", clean(&r.text)),
            RevisionKind::TableRowInsert => ("tr+", clean(&r.text)),
            RevisionKind::TableRowDelete => ("tr-", clean(&r.text)),
            RevisionKind::TablePropsChange => ("tbl~", clean(&r.text)),
            RevisionKind::TableGridChange => ("grid~", clean(&r.text)),
            RevisionKind::TablePropsExChange => ("row-tbl~", clean(&r.text)),
            RevisionKind::TableRowPropsChange => ("tr~", clean(&r.text)),
            RevisionKind::TableCellPropsChange => ("tc~", clean(&r.text)),
            RevisionKind::SectionPropsChange => ("sect~", clean(&r.text)),
        };
        println!(
            "#{}\t{sign}\t{}\t{}\t{}\t{text}",
            clean(&r.id),
            opt(&r.author),
            opt(&r.date),
            r.path
        );
    }
    Ok(())
}

fn print_comments(file: &Path, json: bool) -> Result<()> {
    let comments = ops::comments(file)?;
    if json {
        return print_json(&comments);
    }
    for c in &comments {
        let mut line = format!(
            "#{}\t{}\t{}\t{}",
            clean(&c.id),
            opt(&c.author),
            c.anchor_path.as_deref().unwrap_or("-"),
            clean(&c.text)
        );
        if c.resolved {
            line.push_str("\tresolved");
        }
        if let Some(parent) = &c.parent_id {
            line.push_str(&format!("\treply-to:#{}", clean(parent)));
        }
        if let Some(quoted) = &c.quoted_text {
            let flat = clean(quoted)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let mut snippet: String = flat.chars().take(40).collect();
            if flat.chars().count() > 40 {
                snippet = flat.chars().take(39).chain(['…']).collect();
            }
            line.push_str(&format!("\tquote:\"{snippet}\""));
        }
        println!("{line}");
    }
    Ok(())
}

/// The warnings of a rendering, beside the plain-text report on stdout.
fn print_warnings(warnings: &[MissingGlyphs]) {
    for w in warnings {
        eprintln!("warning: {}; {}", clean(&w.to_string()), clean(&w.hint));
    }
}

fn print_json<T: Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// The exported text itself, `Exported RTF: out.rtf` when it went to a file, or the whole result
/// with `--json`.
fn print_export(what: &str, result: &ops::ExportTextResult, json: bool) -> Result<()> {
    if json {
        return print_json(result);
    }
    match (&result.content, &result.output) {
        (Some(content), _) => print!("{content}"),
        (None, Some(output)) => println!("Exported {what}: {}", clean(output)),
        (None, None) => {}
    }
    Ok(())
}

/// The field keyword, e.g. PAGE or MERGEFIELD.
fn field_kind(kind: &FieldKind) -> String {
    match kind {
        FieldKind::Page => "PAGE",
        FieldKind::NumPages => "NUMPAGES",
        FieldKind::SectionPages => "SECTIONPAGES",
        FieldKind::Date { .. } => "DATE",
        FieldKind::Ref { .. } => "REF",
        FieldKind::PageRef { .. } => "PAGEREF",
        FieldKind::Toc { .. } => "TOC",
        FieldKind::MergeField { .. } => "MERGEFIELD",
        FieldKind::Other(keyword) => return clean(keyword),
    }
    .to_string()
}

fn clean(text: &str) -> String {
    sanitize_terminal_inline(text).into_owned()
}

fn opt(value: &Option<String>) -> String {
    value.as_deref().map_or_else(|| "-".to_string(), clean)
}

/// `Updated out.docx (/body/tbl[2])`, or the whole result with `--json`.
fn print_updated(result: &ops::EditResult, json: bool) -> Result<()> {
    if json {
        return print_json(result);
    }
    let created = result.outcome.created_paths.join(", ");
    if created.is_empty() {
        println!("Updated {}", clean(&result.output));
    } else {
        println!("Updated {} ({created})", clean(&result.output));
    }
    print_edit_notes(&result.outcome);
    Ok(())
}

fn print_edit(target: &str, output: &str, outcome: &EditOutcome) {
    println!("set {target}  (saved {})", clean(output));
    print_edit_notes(outcome);
}

fn print_edit_notes(outcome: &EditOutcome) {
    if outcome.tracked_revisions_added > 0 {
        println!("tracked changes added: {}", outcome.tracked_revisions_added);
    }
    if outcome.signature_stripped {
        println!("digital signature removed");
    }
    if outcome.skipped_revisions > 0 {
        println!(
            "tracked changes of an unsupported kind left as they are: {}",
            outcome.skipped_revisions
        );
    }
}

fn print_fill(output: &str, outcome: &FillOutcome) {
    println!(
        "filled {} placeholder(s)  (saved {})",
        outcome.replacements.len(),
        clean(output)
    );
    for change in &outcome.replacements {
        println!("  {}\t{}", change.path, clean(&change.token));
    }
    if !outcome.unmatched_keys.is_empty() {
        let keys: Vec<String> = outcome.unmatched_keys.iter().map(|k| clean(k)).collect();
        println!("unmatched keys: {}", keys.join(", "));
    }
}
