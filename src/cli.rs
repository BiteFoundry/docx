//! Command-line interface: argument parsing and the text / `--json` printers.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use bitefoundry_docx::{
    CellVAlign, DiffKind, EditOutcome, FillOutcome, ParagraphAlign, RevisionKind, VertAlign,
};
use bitefoundry_runtime::sanitize_terminal_inline;
use clap::{Args, Parser, Subcommand};
use serde::{de::DeserializeOwned, Serialize};

use crate::{mcp, ops, serve, tui};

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
    /// Author name recorded on tracked changes (default: OS user name)
    #[arg(long)]
    pub author: Option<String>,
    /// Start the canvas in Hangul (2-beolsik) input mode
    #[arg(long)]
    pub ko: bool,
    #[command(subcommand)]
    pub command: Option<Command>,
}

fn parse_vert_align(raw: &str) -> Result<VertAlign> {
    serde_json::from_value(raw.into()).context("expected baseline, superscript or subscript")
}

/// A lowercase choice such as `center`, parsed the way MCP and HTTP parse it.
fn parse_choice<T: DeserializeOwned>(raw: &str) -> Result<T, serde_json::Error> {
    serde_json::from_value(raw.into())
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
    DelRow { row: usize },
    /// Add a column to the table
    AddCol {
        /// 1-based position of the new column (default: after the last column)
        #[arg(long)]
        at: Option<usize>,
    },
    /// Delete column C (1-based)
    DelCol { col: usize },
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
    /// Output document (default: save in place)
    #[arg(short, long, global = true)]
    pub output: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct StyleCellArgs {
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
    /// bullet, decimal or ganada to make it a list item; none to take it out of its list
    #[arg(long)]
    pub list: Option<String>,
    /// 0-based nesting level inside --list
    #[arg(long)]
    pub list_level: Option<u8>,
    /// Continue the list with this number id instead of starting a new one
    #[arg(long)]
    pub list_num_id: Option<i32>,
    #[arg(long)]
    pub strike: bool,
    /// Make the new text a link to this URL or #bookmark
    #[arg(long)]
    pub hyperlink: Option<String>,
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
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Subcommand)]
pub enum ImageAction {
    /// Insert an image file as an inline picture
    Insert {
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
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Open a document in the editor (WYSIWYG canvas on pixel terminals, text viewer otherwise)
    Open {
        file: PathBuf,
        /// Use the text viewer even when the terminal can draw the WYSIWYG canvas
        #[arg(long)]
        text_ui: bool,
        /// Author name recorded on tracked changes (default: OS user name)
        #[arg(long)]
        author: Option<String>,
        /// Start the canvas in Hangul (2-beolsik) input mode
        #[arg(long)]
        ko: bool,
    },
    /// Create a blank document and open it; without a file, open an untitled blank document
    New {
        file: Option<PathBuf>,
        /// Create the file without opening the editor
        #[arg(long)]
        no_open: bool,
        /// Use the text viewer even when the terminal can draw the WYSIWYG canvas
        #[arg(long)]
        text_ui: bool,
        /// Author name recorded on tracked changes (default: OS user name)
        #[arg(long)]
        author: Option<String>,
        /// Start the canvas in Hangul (2-beolsik) input mode
        #[arg(long)]
        ko: bool,
        /// Create the file and print the result as JSON without opening the editor
        #[arg(long)]
        json: bool,
    },
    /// Replace one paragraph's text and style, or without --text change only its alignment,
    /// spacing, indent and list: "/body/p[2]", "/body/tbl[1]/tr[1]/tc[2]/p[1]"
    Set {
        file: PathBuf,
        /// Paragraph to change
        target: String,
        /// New paragraph text; without it the existing text and its formatting are kept
        #[arg(long)]
        text: Option<String>,
        /// Font family name, e.g. "Batang"
        #[arg(long)]
        font: Option<String>,
        /// Font size in points
        #[arg(long)]
        size: Option<f32>,
        /// Text color as RRGGBB
        #[arg(long)]
        color: Option<String>,
        #[arg(long)]
        bold: bool,
        #[arg(long)]
        italic: bool,
        #[arg(long)]
        underline: bool,
        #[command(flatten)]
        paragraph: ParagraphArgs,
        /// Highlight color name: yellow, green, cyan, magenta, ...
        #[arg(long)]
        highlight: Option<String>,
        /// baseline, superscript or subscript
        #[arg(long, value_parser = parse_vert_align)]
        vert_align: Option<VertAlign>,
        /// Space before the paragraph in points
        #[arg(long)]
        space_before_pt: Option<f32>,
        /// Space after the paragraph in points
        #[arg(long)]
        space_after_pt: Option<f32>,
        /// Line spacing as a multiple of single spacing, e.g. 1.5
        #[arg(long)]
        line_spacing: Option<f32>,
        /// Left indent in points
        #[arg(long, allow_hyphen_values = true)]
        indent_left_pt: Option<f32>,
        /// Record the edit as a tracked change even when the paragraph has none yet
        #[arg(long)]
        track_changes: bool,
        /// Author name recorded on tracked changes (default: OS user name)
        #[arg(long)]
        author: Option<String>,
        /// Remove digital signatures instead of refusing to edit a signed document
        #[arg(long)]
        strip_signatures: bool,
        /// Output document (default: save in place)
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Insert a table ("insert"), style one cell ("style-cell"), or change the table at
    /// <TABLE_PATH> such as "/body/tbl[1]" ("add-row", "del-row", "add-col", "del-col", "merge",
    /// "split")
    Table {
        file: PathBuf,
        /// Table to change; not used by "insert" and "style-cell"
        table_path: Option<String>,
        #[command(subcommand)]
        action: TableAction,
        /// Author name recorded on tracked changes (default: OS user name)
        #[arg(long, global = true)]
        author: Option<String>,
        /// Remove digital signatures instead of refusing to edit a signed document
        #[arg(long, global = true)]
        strip_signatures: bool,
        /// Output document (default: save in place)
        #[arg(short, long, global = true)]
        output: Option<PathBuf>,
        #[arg(long, global = true)]
        json: bool,
    },
    /// Insert an image: docx image <FILE> insert <IMAGE>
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
    /// Count paragraphs, words, characters, Hangul characters and tables
    Stats {
        file: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Read the body or one element: "/body", "/body/p[2]", "/body/tbl[1]/tr[1]/tc[2]"
    Get {
        file: PathBuf,
        #[arg(default_value = ops::DEFAULT_TARGET)]
        path: String,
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
    /// List comments with their anchor paths ("list"), or "add", "reply", "resolve", "delete"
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
        #[arg(long)]
        json: bool,
    },
    /// Run the MCP server on stdio
    Mcp {
        /// Hide and refuse the write tools (docx_fill, docx_new, docx_set_paragraph,
        /// docx_table_edit, docx_image_insert, docx_compare, docx_revisions_review,
        /// docx_comments_edit)
        #[arg(long)]
        read_only: bool,
        /// Only allow document paths inside this directory
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Run the HTTP API (/api/outline, /api/stats, /api/get, /api/diff, /api/revisions,
    /// /api/comments, /api/fill, /api/new, /api/set, /api/table, /api/image, /api/compare,
    /// /api/revisions/review, /api/comments/edit, /mcp)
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
        matches!(
            self.command,
            Some(
                Command::Outline { json: true, .. }
                    | Command::Stats { json: true, .. }
                    | Command::Get { json: true, .. }
                    | Command::Diff(DiffArgs { json: true, .. })
                    | Command::Compare(CompareArgs { json: true, .. })
                    | Command::Revisions { json: true, .. }
                    | Command::Comments { json: true, .. }
                    | Command::Fill { json: true, .. }
                    | Command::New { json: true, .. }
                    | Command::Set { json: true, .. }
                    | Command::Table { json: true, .. }
                    | Command::Image { json: true, .. }
            )
        )
    }
}

pub async fn run(cli: Cli) -> Result<()> {
    let author = |name: Option<String>| name.unwrap_or_else(ops::default_author);
    let Some(command) = cli.command else {
        return tui::run_interactive(cli.file.as_deref(), cli.text_ui, author(cli.author), cli.ko);
    };
    match command {
        Command::Open {
            file,
            text_ui,
            author: name,
            ko,
        } => tui::run_interactive(Some(&file), text_ui, author(name), ko),
        Command::New {
            file,
            no_open,
            text_ui,
            author: name,
            ko,
            json,
        } => {
            if !(no_open || json) {
                if let Some(file) = file.as_deref().filter(|f| !f.exists()) {
                    ops::create_new(file)?;
                }
                return tui::run_interactive(file.as_deref(), text_ui, author(name), ko);
            }
            let Some(file) = file else {
                bail!("`docx new --no-open` and `docx new --json` need an output file");
            };
            let result = ops::create_new(&file)?;
            if json {
                return print_json(&result);
            }
            println!("created {}", clean(&result.output));
            Ok(())
        }
        Command::Set {
            file,
            target,
            text,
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
                    list,
                    list_level,
                    list_num_id,
                    strike,
                    hyperlink,
                },
            highlight,
            vert_align,
            space_before_pt,
            space_after_pt,
            line_spacing,
            indent_left_pt,
            track_changes,
            author,
            strip_signatures,
            output,
            json,
        } => {
            let params = ops::SetParagraphParams {
                target,
                text,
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
                list,
                list_level,
                list_num_id,
                highlight,
                vert_align,
                space_before_pt,
                space_after_pt,
                line_spacing,
                indent_left_pt,
                track_changes,
                author,
                strip_signatures,
            };
            let shown_target = clean(&params.target);
            let result = ops::set_paragraph(&file, output.as_deref(), params)?;
            if json {
                return print_json(&result);
            }
            print_edit(&shown_target, &result.output, &result.outcome);
            Ok(())
        }
        Command::Table {
            file,
            table_path,
            action,
            author,
            strip_signatures,
            output,
            json,
        } => {
            use ops::TableEditAction as A;
            let base = ops::TableEditParams {
                target: table_path,
                author,
                strip_signatures,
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
            };
            print_updated(&ops::table_edit(&file, output.as_deref(), params)?, json)
        }
        Command::Image {
            file,
            action:
                ImageAction::Insert {
                    image,
                    after,
                    width_mm,
                    alt,
                },
            author,
            strip_signatures,
            output,
            json,
        } => {
            let params = ops::InsertImageParams {
                after,
                width_mm,
                alt_name: alt,
                author,
                strip_signatures,
            };
            print_updated(
                &ops::insert_image(&file, &image, output.as_deref(), params)?,
                json,
            )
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
            ..
        } => {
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
            json,
        }) => {
            let result = ops::compare(&old, &new, &output, author, strip_signatures)?;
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
            json,
        } => {
            let vars = ops::load_vars_file(&data)?;
            let result = ops::fill(&template, &output, &vars)?;
            if json {
                return print_json(&result);
            }
            print_fill(&result.output, &result.outcome);
            Ok(())
        }
        Command::Mcp { read_only, root } => mcp::run(read_only, root.as_deref()).await,
        Command::Serve {
            host,
            port,
            read_only,
            root,
        } => serve::run(host, port, read_only, root.as_deref()).await,
    }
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
        println!(
            "#{}\t{}\t{}\t{}",
            clean(&c.id),
            opt(&c.author),
            c.anchor_path.as_deref().unwrap_or("-"),
            clean(&c.text)
        );
    }
    Ok(())
}

fn print_json<T: Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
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
