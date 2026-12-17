//! Mail-merge batches: the records of a CSV or JSON data file, a safe output file name for each
//! record, and one merged document per record written to an output directory.

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Write as _,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use bitefoundry_docx::{DocxDocument, EditOptions, MergeOptions, MergeOutcome, OpcConfig};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ops::{self, same_file, shown};
use crate::pdf::{PdfExportOutcome, PdfExporter};

pub type Record = BTreeMap<String, String>;

/// How a batch is merged, as sent by `docx merge`, MCP and HTTP.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct MergeParams {
    /// Column whose value names each output file (default: `0001.docx`, `0002.docx`, ...).
    pub name_field: Option<String>,
    /// Timestamp every DATE field is set to, e.g. `2026-01-31T09:00:00Z`.
    pub eval_date_utc: Option<String>,
    /// Refuse the batch when a record lacks a value the template asks for.
    pub strict_missing: bool,
    pub force_unprotect: bool,
    pub strip_signatures: bool,
    /// Write a PDF beside each merged document.
    pub pdf: bool,
    /// Write the PDFs alone, without the merged documents.
    pub pdf_only: bool,
    /// How the PDFs print tracked changes: `none`, `simple`, `all` or `original`. Goes with `pdf`.
    pub markup: Option<String>,
}

impl Default for MergeParams {
    fn default() -> Self {
        Self {
            name_field: None,
            eval_date_utc: None,
            strict_missing: true,
            force_unprotect: false,
            strip_signatures: false,
            pdf: false,
            pdf_only: false,
            markup: None,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct MergeRecordResult {
    /// The merged document; absent with `pdf_only`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pdf: Option<PdfExportOutcome>,
    #[serde(flatten)]
    pub outcome: MergeOutcome,
}

#[derive(Debug, Serialize)]
pub struct MergeBatchResult {
    pub out_dir: String,
    pub outputs: Vec<MergeRecordResult>,
    pub total_placeholders: usize,
    pub total_mergefields: usize,
}

/// Reads the records of `path`: a JSON array of objects when it ends in `.json`, otherwise CSV
/// (RFC 4180, UTF-8 with or without a byte order mark) whose first row names the columns.
pub fn load_records(path: &Path) -> Result<Vec<Record>> {
    let raw = ops::read_bounded(path, ops::MAX_TEXT_BYTES)?;
    let raw = raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&raw);
    let is_json = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
    let records = if is_json {
        let value: Value = serde_json::from_slice(raw).context("not valid JSON")?;
        records_from_json(&value)
    } else {
        records_from_csv(raw)
    };
    records.with_context(|| shown(path))
}

fn records_from_csv(raw: &[u8]) -> Result<Vec<Record>> {
    let mut reader = csv::ReaderBuilder::new().has_headers(true).from_reader(raw);
    let headers = reader.headers().context("not valid UTF-8 CSV")?.clone();
    let mut seen = HashSet::new();
    for name in &headers {
        if name.is_empty() || !seen.insert(name) {
            bail!("CSV header {name:?} is empty or repeated");
        }
    }
    let mut records = Vec::new();
    for row in reader.records() {
        let row = row.context("not valid UTF-8 CSV")?;
        let pairs = headers.iter().zip(&row);
        records.push(pairs.map(|(k, v)| (k.to_string(), v.to_string())).collect());
    }
    if records.is_empty() {
        bail!("no records");
    }
    Ok(records)
}

/// Records given as `[{"key": "value", ...}, ...]`: strings as they are, numbers and booleans as
/// JSON writes them, null as an empty value.
pub fn records_from_json(value: &Value) -> Result<Vec<Record>> {
    let rows = match value {
        Value::Array(rows) if !rows.is_empty() => rows,
        _ => bail!("merge records must be a non-empty JSON array of objects"),
    };
    let record = |(i, row): (usize, &Value)| {
        let Value::Object(map) = row else {
            bail!("record {} is not a JSON object", i + 1);
        };
        map.iter()
            .map(|(key, v)| match v {
                Value::String(s) => Ok((key.clone(), s.clone())),
                Value::Number(_) | Value::Bool(_) => Ok((key.clone(), v.to_string())),
                Value::Null => Ok((key.clone(), String::new())),
                _ => bail!("record {}: value for {key:?} must be a string", i + 1),
            })
            .collect()
    };
    rows.iter().enumerate().map(record).collect()
}

/// The records of a call that gives either a data file or inline records: exactly one of them.
pub fn records_from(data: Option<&Path>, inline: Option<&Value>) -> Result<Vec<Record>> {
    match (data, inline) {
        (Some(path), None) => load_records(path),
        (None, Some(value)) => records_from_json(value),
        _ => bail!("pass exactly one of data_path and records"),
    }
}

const DEVICE_NAMES: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];

/// `raw` as a file name stem that stays in its directory on every platform; empty when nothing
/// of it is left.
fn safe_stem(raw: &str) -> String {
    let unsafe_char = |c: char| c.is_control() || r#"/\:*?"<>|"#.contains(c);
    let cleaned: String = raw
        .chars()
        .map(|c| if unsafe_char(c) { '_' } else { c })
        .collect();
    let stem = cleaned.trim_matches(|c: char| c == '.' || c.is_whitespace());
    let base = stem.split('.').next().unwrap_or_default().trim_end();
    let base = base.to_ascii_uppercase();
    let numbered = |prefix: &str| {
        let digit = base.strip_prefix(prefix).unwrap_or_default();
        matches!(digit.as_bytes(), [b'1'..=b'9'])
    };
    if DEVICE_NAMES.contains(&base.as_str()) || numbered("COM") || numbered("LPT") {
        return format!("_{stem}");
    }
    stem.to_string()
}

/// One output file name per record: `0001.<ext>`, `0002.<ext>`, ... or, with `name_field`, that
/// column's value made safe, with `_2`, `_3`, ... after a name an earlier record already has
/// (compared without case, as Windows and macOS do).
pub fn resolve_merge_output_names(
    records: &[Record],
    name_field: Option<&str>,
    ext: &str,
) -> Result<Vec<String>> {
    let mut taken = HashSet::new();
    let mut names = Vec::with_capacity(records.len());
    for (i, record) in records.iter().enumerate() {
        let number = format!("{:04}", i + 1);
        let stem = match name_field {
            Some(col) => {
                let value = record.get(col).with_context(|| {
                    format!("record {} has no {col:?} column to name its file", i + 1)
                })?;
                Some(safe_stem(value)).filter(|s| !s.is_empty())
            }
            None => None,
        };
        let stem = stem.unwrap_or(number);
        let mut name = format!("{stem}.{ext}");
        let mut n = 2;
        while !taken.insert(name.to_lowercase()) {
            name = format!("{stem}_{n}.{ext}");
            n += 1;
        }
        names.push(name);
    }
    Ok(names)
}

/// Merges `template` once per record into `out_dir` (created when missing); a `.dotx` or
/// `.dotm` template is first made a document, without macros. Every record is merged and every
/// output path checked, then every document is staged in `out_dir`, before the first file is
/// published, so a batch with a record that cannot be merged publishes nothing. Records are then
/// published in order, each document before its PDF (with `pdf`; `pdf_only` publishes the PDF
/// alone). A PDF that cannot be written stops the batch there: what was published before stays
/// and the records after it are not published. `data` is the file the records came from, which
/// no output may replace.
pub fn run_merge(
    template: &Path,
    data: Option<&Path>,
    records: &[Record],
    out_dir: &Path,
    params: &MergeParams,
) -> Result<MergeBatchResult> {
    merge_draft(
        &ops::open(template)?,
        template,
        data,
        records,
        out_dir,
        params,
    )
}
pub(crate) fn merge_draft(
    doc: &DocxDocument,
    template: &Path,
    data: Option<&Path>,
    records: &[Record],
    out_dir: &Path,
    params: &MergeParams,
) -> Result<MergeBatchResult> {
    if records.is_empty() {
        bail!("no records to merge");
    }
    let want_pdf = params.pdf || params.pdf_only;
    if params.markup.is_some() && !want_pdf {
        bail!("markup goes with pdf");
    }
    let markup = ops::markup_view(params.markup.as_deref())?;

    let opts = MergeOptions {
        strict_missing: params.strict_missing,
        eval_date_utc: params.eval_date_utc.clone(),
        edit: EditOptions {
            force_unprotect: params.force_unprotect,
            strip_signatures: params.strip_signatures,
            ..EditOptions::default()
        },
    };
    let has_ext = |want: &str| {
        template
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case(want))
    };
    let instantiated;
    let doc = if has_ext("dotx") || has_ext("dotm") {
        instantiated = doc.instantiate_template_in_memory(false, &opts.edit)?;
        &instantiated
    } else {
        doc
    };
    let ext = if has_ext("docm") { "docm" } else { "docx" };
    let names = resolve_merge_output_names(records, params.name_field.as_deref(), ext)?;
    // Names differ without case, so no two outputs, DOCX or PDF, are the same file.
    let mut targets: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(names.len());
    for (i, name) in names.iter().enumerate() {
        let dst = out_dir.join(name);
        if dst.parent() != Some(out_dir) || dst.file_name().is_none_or(|f| f != name.as_str()) {
            bail!(
                "record {}: output name {name:?} leaves the output directory",
                i + 1
            );
        }
        let pdf = dst.with_extension("pdf");
        let input = |p: &Path| same_file(p, template) || data.is_some_and(|d| same_file(p, d));
        if let Some(clash) = [&dst, &pdf].into_iter().find(|p| input(p)) {
            bail!(
                "record {}: output {} is the template or the data file",
                i + 1,
                shown(clash)
            );
        }
        doc.merge_record_validate(&records[i], &opts)
            .with_context(|| format!("record {}", i + 1))?;
        targets.push((dst, pdf));
    }

    // Staged copies are removed when dropped: on an error here, and for those not published.
    fs::create_dir_all(out_dir).with_context(|| format!("cannot create {}", shown(out_dir)))?;
    let mut staged = Vec::with_capacity(targets.len());
    for (i, record) in records.iter().enumerate() {
        let ctx = || format!("record {}", i + 1);
        let (bytes, outcome) = doc.merge_record_bytes(record, &opts).with_context(ctx)?;
        let mut file = tempfile::NamedTempFile::new_in(out_dir).with_context(ctx)?;
        file.write_all(&bytes).with_context(ctx)?;
        file.as_file().sync_all().with_context(ctx)?;
        staged.push((file, outcome));
    }

    let mut result = MergeBatchResult {
        out_dir: shown(out_dir),
        outputs: Vec::with_capacity(targets.len()),
        total_placeholders: 0,
        total_mergefields: 0,
    };
    let mut exporter = want_pdf.then(PdfExporter::new);
    for (i, ((dst, pdf_path), (file, outcome))) in targets.iter().zip(staged).enumerate() {
        let ctx = || format!("record {}", i + 1);
        let merged_path = if params.pdf_only {
            file.path().to_path_buf()
        } else {
            file.persist(dst)
                .map_err(|e| e.error)
                .with_context(|| format!("cannot write {}", shown(dst)))?;
            dst.clone()
        };
        let mut pdf = None;
        if let Some(exporter) = exporter.as_mut() {
            let bytes = fs::read(&merged_path).with_context(ctx)?;
            let merged = DocxDocument::from_bytes(bytes, OpcConfig::default()).with_context(ctx)?;
            let mut written = exporter
                .export(&merged, pdf_path, markup)
                .with_context(ctx)?;
            written.output = shown(pdf_path);
            pdf = Some(written);
        }
        result.total_placeholders += outcome.placeholder_replacements;
        result.total_mergefields += outcome.mergefield_replacements;
        result.outputs.push(MergeRecordResult {
            output: (!params.pdf_only).then(|| shown(dst)),
            pdf,
            outcome,
        });
    }
    Ok(result)
}
