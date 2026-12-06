//! Command-line interface: argument parsing and the text / `--json` printers.

use std::path::PathBuf;

use anyhow::{bail, Result};
use bitefoundry_docx::{FillOutcome, RevisionKind};
use bitefoundry_runtime::sanitize_terminal_inline;
use clap::{Parser, Subcommand, ValueEnum};
use serde::Serialize;

use crate::{mcp, ops, serve, tui};

#[derive(Debug, Parser)]
#[command(
    name = "docx",
    version,
    about = "ISO/IEC 29500 (.docx/.docm) terminal document workspace & AI agent toolkit: CLI, TUI, HTTP API and MCP",
    args_conflicts_with_subcommands = true,
    arg_required_else_help = true
)]
pub struct Cli {
    /// Document to open in the interactive viewer
    pub file: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// The only action of `revisions` and `comments` in v0.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ListAction {
    List,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Open a document in the interactive viewer
    Open { file: PathBuf },
    /// Show headings and paragraph, table, revision and comment counts
    Outline {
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
        /// Hide and refuse docx_fill
        #[arg(long)]
        read_only: bool,
        /// Only allow document paths inside this directory
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Run the HTTP API (/api/outline, /api/get, /api/revisions, /api/comments, /api/fill, /mcp)
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Refuse /api/fill and the docx_fill tool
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
                    | Command::Get { json: true, .. }
                    | Command::Revisions { json: true, .. }
                    | Command::Comments { json: true, .. }
                    | Command::Fill { json: true, .. }
            )
        )
    }
}

pub async fn run(cli: Cli) -> Result<()> {
    match (cli.command, cli.file) {
        (Some(Command::Open { file }), _) | (None, Some(file)) => tui::run(&file),
        (None, None) => bail!("missing <FILE>; run `docx --help`"),
        (Some(Command::Outline { file, json }), _) => {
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
        (
            Some(Command::Get {
                file, path, json, ..
            }),
            _,
        ) => {
            let content = ops::get(&file, Some(&path))?;
            if json {
                return print_json(&content);
            }
            for line in ops::content_lines(&content) {
                println!("{}", clean(&line));
            }
            Ok(())
        }
        (Some(Command::Revisions { file, json, .. }), _) => {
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
        (Some(Command::Comments { file, json, .. }), _) => {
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
        (
            Some(Command::Fill {
                template,
                data,
                output,
                json,
            }),
            _,
        ) => {
            let vars = ops::load_vars_file(&data)?;
            let result = ops::fill(&template, &output, &vars)?;
            if json {
                return print_json(&result);
            }
            print_fill(&result.output, &result.outcome);
            Ok(())
        }
        (Some(Command::Mcp { read_only, root }), _) => mcp::run(read_only, root.as_deref()).await,
        (
            Some(Command::Serve {
                host,
                port,
                read_only,
                root,
            }),
            _,
        ) => serve::run(host, port, read_only, root.as_deref()).await,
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
