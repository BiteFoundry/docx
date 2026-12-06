//! Command-line interface: argument parsing and the text / `--json` printers.

use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use bitefoundry_docx::{EditOutcome, FillOutcome, RevisionKind, VertAlign};
use bitefoundry_runtime::sanitize_terminal_inline;
use clap::{Parser, Subcommand, ValueEnum};
use serde::Serialize;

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

/// The only action of `revisions` and `comments` in v0.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ListAction {
    List,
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
    /// Replace one paragraph's text and style: "/body/p[2]", "/body/tbl[1]/tr[1]/tc[2]/p[1]"
    Set {
        file: PathBuf,
        /// Paragraph to replace
        target: String,
        /// New paragraph text
        #[arg(long)]
        text: String,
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
    /// Insert a table ("insert"), or change the table at <TABLE_PATH> such as "/body/tbl[1]"
    /// ("add-row", "del-row", "add-col", "del-col")
    Table {
        file: PathBuf,
        /// Table to change; not used by "insert"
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
    },
    /// List tracked changes (insertions and deletions)
    Revisions {
        file: PathBuf,
        action: ListAction,
        #[arg(long)]
        json: bool,
    },
    /// List comments with their anchor paths
    Comments {
        file: PathBuf,
        action: ListAction,
        #[arg(long)]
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
        /// docx_table_edit, docx_image_insert)
        #[arg(long)]
        read_only: bool,
        /// Only allow document paths inside this directory
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Run the HTTP API (/api/outline, /api/stats, /api/get, /api/revisions, /api/comments, /api/fill,
    /// /api/new, /api/set, /api/table, /api/image, /mcp)
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Refuse /api/fill, /api/new, /api/set, /api/table, /api/image and the write tools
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
            let (action, after, rows, cols, at, cells) = match action {
                TableAction::Insert { after, rows, cols } => {
                    if let Some(extra) = table_path {
                        bail!("`docx table <file> insert` takes no table path (got {extra})");
                    }
                    (A::InsertTable, after, Some(rows), Some(cols), None, vec![])
                }
                TableAction::AddRow { at, cells } => (A::AddRow, None, None, None, at, cells.0),
                TableAction::DelRow { row } => (A::DeleteRow, None, None, None, Some(row), vec![]),
                TableAction::AddCol { at } => (A::AddCol, None, None, None, at, vec![]),
                TableAction::DelCol { col } => (A::DeleteCol, None, None, None, Some(col), vec![]),
            };
            let params = ops::TableEditParams {
                action,
                target: table_path,
                after,
                rows,
                cols,
                at,
                cells,
                author,
                strip_signatures,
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
            file, path, json, ..
        } => {
            let content = ops::get(&file, Some(&path))?;
            if json {
                return print_json(&content);
            }
            for line in ops::content_lines(&content) {
                println!("{}", clean(&line));
            }
            Ok(())
        }
        Command::Revisions { file, json, .. } => {
            let revisions = ops::revisions(&file)?;
            if json {
                return print_json(&revisions);
            }
            for r in &revisions {
                let (sign, text) = match r.kind {
                    RevisionKind::Insert => ("+", clean(&r.text)),
                    RevisionKind::Delete => ("-", clean(&r.text)),
                    RevisionKind::ParagraphMarkDelete => ("-", "¶".to_string()),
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
        Command::Comments { file, json, .. } => {
            let comments = ops::comments(&file)?;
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
