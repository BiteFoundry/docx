//! Updating the existing table of contents: its entries are rebuilt from the headings and their
//! page numbers come from paginating the result, repeated until the numbers written are the
//! numbers the written document paginates to.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

use anyhow::{anyhow, bail, Context, Result};
use bitefoundry_docx::{
    BodyBlock, DocxDocument, EditOptions, HeadingItem, OpcConfig, TocEntryInput, TocInfo,
};
use cosmic_text::FontSystem;
use serde::Serialize;

use crate::{
    canvas::{
        layout::{CanvasDoc, MarkupView},
        paginate::{paginate, PageSliceKind},
    },
    ops::{self, shown},
};

/// Passes before giving up on page numbers that keep moving their own headings.
const MAX_PASSES: usize = 5;

#[derive(Debug, Serialize)]
pub struct TocUpdateResult {
    pub output: String,
    pub entries: usize,
    pub iterations: usize,
    pub converged: bool,
}

/// Bookmark names of every paragraph by its path, table cells included.
fn bookmarks<'a>(blocks: &'a [BodyBlock], into: &mut HashMap<&'a str, &'a [String]>) {
    for block in blocks {
        match block {
            BodyBlock::Paragraph(p) => {
                into.insert(&p.path, &p.bookmark_names);
            }
            BodyBlock::Table(t) => {
                let cells = t.rows.iter().flat_map(|row| &row.cells);
                cells.for_each(|cell| bookmarks(&cell.blocks, into));
            }
        }
    }
}

/// The headings a TOC with these levels lists, in document order.
fn listed<'a>(doc: &'a DocxDocument, toc: &TocInfo) -> Vec<&'a HeadingItem> {
    let wanted = |h: &&HeadingItem| {
        (toc.min_level..=toc.max_level).contains(&h.level) && !h.text.trim().is_empty()
    };
    doc.outline().headings.iter().filter(wanted).collect()
}

/// The page label each listed heading of `candidate` starts on.
fn page_labels(
    candidate: &DocxDocument,
    toc: &TocInfo,
    fonts: FontSystem,
) -> Result<(Vec<String>, FontSystem)> {
    let (mut canvas, _) = CanvasDoc::from_docx(fonts, candidate, 602.0);
    let layout = paginate(
        &mut canvas.fonts,
        &canvas.blocks,
        candidate,
        MarkupView::NoMarkup,
    );
    let mut labels = Vec::new();
    for heading in listed(candidate, toc) {
        // a heading in a table cell is on the page its table starts on
        let at = candidate.blocks().iter().position(|block| match block {
            BodyBlock::Paragraph(p) => p.path == heading.path,
            BodyBlock::Table(t) => heading.path.starts_with(&format!("{}/", t.path)),
        });
        let starts = |kind: &PageSliceKind| match kind {
            PageSliceKind::Paragraph {
                block_idx,
                is_first,
                ..
            } => Some(*block_idx) == at && *is_first,
            PageSliceKind::Table { block_idx, .. } => Some(*block_idx) == at,
        };
        let on = |sheet: &&crate::canvas::paginate::PageSheet| {
            sheet.slices.iter().any(|slice| starts(&slice.kind))
        };
        let sheet = layout
            .pages
            .iter()
            .find(on)
            .with_context(|| format!("heading {} is on no page", heading.path))?;
        let section = candidate.sections().get(sheet.section_index);
        labels.push(DocxDocument::format_page_number(
            sheet.display_page_num,
            section.and_then(|s| s.page_num_fmt.as_deref()),
        ));
    }
    Ok((labels, canvas.fonts))
}

/// Rewrites the entries of the table of contents of `src` and saves to `dst` (which may be
/// `src`) once the page numbers agree with the pages of the document that holds them. A document
/// without a TOC field, or one whose numbers do not settle, leaves `dst` untouched.
pub fn update_toc(src: &Path, dst: &Path, opts: &EditOptions) -> Result<TocUpdateResult> {
    let doc = ops::open(src)?;
    let toc = doc
        .inspect_toc()
        .ok_or_else(|| anyhow!("document has no existing TOC field to update"))?;
    let headings = listed(&doc, &toc);
    let mut by_path = HashMap::new();
    bookmarks(doc.blocks(), &mut by_path);
    let used: HashSet<&str> = by_path
        .values()
        .flat_map(|n| n.iter())
        .map(String::as_str)
        .collect();
    let mut fresh = 0;
    let names: Vec<String> = headings
        .iter()
        .map(|h| {
            let own = by_path.get(h.path.as_str()).copied().unwrap_or_default();
            if let Some(name) = own.iter().find(|n| n.starts_with("_Toc")).or(own.first()) {
                return name.clone();
            }
            loop {
                fresh += 1;
                let name = format!("_Toc_bf_{fresh}");
                if !used.contains(name.as_str()) {
                    return name;
                }
            }
        })
        .collect();

    let mut labels = vec!["1".to_string(); headings.len()];
    let mut fonts = FontSystem::new();
    for iteration in 1..=MAX_PASSES {
        let entries: Vec<TocEntryInput> = headings
            .iter()
            .zip(&names)
            .zip(&labels)
            .map(|((h, name), label)| TocEntryInput {
                level: h.level,
                text: h.text.clone(),
                bookmark: Some(name.clone()),
                page_label: label.clone(),
                heading_path: Some(h.path.clone()),
            })
            .collect();
        let (bytes, count) = doc.update_toc_bytes(&entries, opts)?;
        let candidate = DocxDocument::from_bytes(bytes.clone(), OpcConfig::default())?;
        let (next, kept) = page_labels(&candidate, &toc, fonts)?;
        fonts = kept;
        if next.len() != labels.len() {
            bail!(
                "the updated document lists {} headings, not {}",
                next.len(),
                labels.len()
            );
        }
        if next == labels {
            ops::write_replacing(dst, &bytes)?;
            return Ok(TocUpdateResult {
                output: shown(dst),
                entries: count,
                iterations: iteration,
                converged: true,
            });
        }
        labels = next;
    }
    bail!("TOC page numbers did not settle in {MAX_PASSES} passes; nothing written")
}
