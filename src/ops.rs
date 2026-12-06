//! The single read/write path shared by the CLI, TUI, MCP and HTTP interfaces.

use std::{
    collections::BTreeMap,
    fmt, fs,
    path::{Component, Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use bitefoundry_docx::{
    BodyBlock, CommentItem, DocOutline, DocTarget, DocxDocument, FillOutcome, GetContent,
    RevisionItem, TableData,
};
use bitefoundry_runtime::{canonicalize_existing_ancestor, strip_verbatim_prefix};
use serde::Serialize;
use serde_json::Value;

/// Target read by `get` when none is given.
pub const DEFAULT_TARGET: &str = "/body";

#[derive(Debug, Serialize)]
pub struct FillResult {
    pub output: String,
    #[serde(flatten)]
    pub outcome: FillOutcome,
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
