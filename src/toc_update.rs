//! Updating the existing table of contents: its entries are rebuilt from the headings and their
//! page numbers come from paginating the result, repeated until the numbers written are the
//! numbers the written document paginates to.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

use anyhow::{anyhow, bail, Context, Result};
use bitefoundry_docx::{
    BodyBlock, DocEdit, DocxDocument, EditOptions, HeadingItem, TocEntryInput, TocInfo,
};
use cosmic_text::FontSystem;
use serde::Serialize;

use crate::{
    canvas::{
        layout::{CanvasDoc, MarkupView},
        paginate::{paginate, PageLayout, PageSheet, PageSliceKind},
        table::strip_deleted_table_rows,
    },
    fonts::font_system,
    ops::{self, shown},
};

/// Passes before giving up on page numbers that keep moving their own headings.
pub(crate) const MAX_PASSES: usize = 5;

#[derive(Debug, Serialize)]
pub struct TocUpdateResult {
    pub output: String,
    pub entries: usize,
    pub iterations: usize,
    pub converged: bool,
}

#[derive(Debug, Serialize)]
pub struct TocInsertResult {
    pub output: String,
    /// Path of the paragraph that holds the new table of contents.
    pub created_path: String,
    pub entries: usize,
    pub iterations: usize,
    pub converged: bool,
    pub signature_stripped: bool,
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

/// `candidate` on its pages, as it prints.
pub(crate) fn lay_out(candidate: &DocxDocument, fonts: FontSystem) -> (CanvasDoc, PageLayout) {
    let (mut canvas, _) = CanvasDoc::from_docx(fonts, candidate, 602.0);
    strip_deleted_table_rows(&mut canvas.blocks);
    let layout = paginate(
        &mut canvas.fonts,
        &canvas.blocks,
        candidate,
        MarkupView::NoMarkup,
    );
    (canvas, layout)
}

/// Index of the page the paragraph at `path` starts on.
pub(crate) fn page_of(doc: &DocxDocument, layout: &PageLayout, path: &str) -> Option<usize> {
    // a paragraph in a table cell is on the page its table starts on
    let at = doc.blocks().iter().position(|block| match block {
        BodyBlock::Paragraph(p) => p.path == path,
        BodyBlock::Table(t) => path.starts_with(&format!("{}/", t.path)),
    })?;
    let starts = |kind: &PageSliceKind| match kind {
        PageSliceKind::Paragraph { is_first, .. } => kind.block_idx() == at && *is_first,
        PageSliceKind::Table { .. } => kind.block_idx() == at,
    };
    let pages = &layout.pages;
    let on = |sheet: &PageSheet| sheet.slices.iter().any(|slice| starts(&slice.kind));
    // A table that has lost every row to a pending deletion is on no page: a paragraph in it
    // takes the page of what follows the table.
    let after = |sheet: &PageSheet| sheet.slices.iter().any(|s| s.kind.block_idx() > at);
    let found = pages.iter().position(on);
    let found = found.or_else(|| pages.iter().position(after));
    found.or(pages.len().checked_sub(1))
}

/// The number page `index` shows, in the format of its section or in `own`.
pub(crate) fn page_label(
    doc: &DocxDocument,
    layout: &PageLayout,
    index: usize,
    own: Option<&str>,
) -> String {
    let sheet = &layout.pages[index];
    let section = doc.sections().get(sheet.section_index);
    let format = own.or_else(|| section.and_then(|s| s.page_num_fmt.as_deref()));
    DocxDocument::format_page_number(sheet.display_page_num, format)
}

/// The entries of a table of contents, except for their page numbers.
pub(crate) struct TocPlan {
    toc: TocInfo,
    entries: Vec<TocEntryInput>,
}

impl TocPlan {
    /// The plan for the table of contents of `doc`, if it has one.
    pub(crate) fn of(doc: &DocxDocument) -> Option<Self> {
        let toc = doc.inspect_toc()?;
        let mut by_path = HashMap::new();
        bookmarks(doc.blocks(), &mut by_path);
        let used: HashSet<&str> = by_path
            .values()
            .flat_map(|n| n.iter())
            .map(String::as_str)
            .collect();
        let mut fresh = 0;
        let mut name = |h: &HeadingItem| {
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
        };
        let entries = listed(doc, &toc).into_iter().map(|h| TocEntryInput {
            level: h.level,
            text: h.text.clone(),
            bookmark: Some(name(h)),
            page_label: "1".to_string(),
            heading_path: Some(h.path.clone()),
        });
        let entries = entries.collect();
        Some(Self { toc, entries })
    }

    /// The entries with the pages the headings of `candidate` start on.
    pub(crate) fn entries_on(
        &self,
        candidate: &DocxDocument,
        layout: &PageLayout,
    ) -> Result<Vec<TocEntryInput>> {
        let headings = listed(candidate, &self.toc);
        if headings.len() != self.entries.len() {
            bail!(
                "the updated document lists {} headings, not {}",
                headings.len(),
                self.entries.len()
            );
        }
        let labelled = self.entries.iter().zip(headings).map(|(entry, heading)| {
            let page = page_of(candidate, layout, &heading.path)
                .with_context(|| format!("heading {} is on no page", heading.path))?;
            Ok(TocEntryInput {
                page_label: page_label(candidate, layout, page, None),
                ..entry.clone()
            })
        });
        labelled.collect()
    }
}

/// `doc` with the entries of its table of contents rewritten, as `(bytes, entries, passes)`,
/// once the page numbers agree with the pages of the document that holds them. Fails on a
/// document without a TOC field and on numbers that do not settle.
pub fn converge_toc_bytes(
    doc: &DocxDocument,
    opts: &EditOptions,
) -> Result<(Vec<u8>, usize, usize)> {
    let plan =
        TocPlan::of(doc).ok_or_else(|| anyhow!("document has no existing TOC field to update"))?;
    let mut entries = plan.entries.clone();
    let mut fonts = font_system()?;
    for iteration in 1..=MAX_PASSES {
        let (candidate, count) = doc.update_toc_in_memory(&entries, opts)?;
        let (canvas, layout) = lay_out(&candidate, fonts);
        let next = plan.entries_on(&candidate, &layout)?;
        if next == entries {
            return Ok((candidate.to_zip_bytes()?, count, iteration));
        }
        (entries, fonts) = (next, canvas.fonts);
    }
    bail!("TOC page numbers did not settle in {MAX_PASSES} passes; nothing written")
}

/// Rewrites the entries of the table of contents of `src` and saves to `dst` (which may be
/// `src`). A document without a TOC field, or one whose numbers do not settle, leaves `dst`
/// untouched.
pub fn update_toc(src: &Path, dst: &Path, opts: &EditOptions) -> Result<TocUpdateResult> {
    let (bytes, entries, iterations) = converge_toc_bytes(&ops::open(src)?, opts)?;
    ops::write_replacing(dst, &bytes)?;
    Ok(TocUpdateResult {
        output: shown(dst),
        entries,
        iterations,
        converged: true,
    })
}

/// `doc` with the table of contents `edit` ([`DocEdit::InsertToc`]) adds, filled as [`update_toc`]
/// does, and the result to report, whose `output` is left empty.
pub(crate) fn inserted_toc_bytes(
    doc: &DocxDocument,
    edit: DocEdit,
    opts: &EditOptions,
) -> Result<(Vec<u8>, TocInsertResult)> {
    let (inserted, outcome) = doc.apply_edits_in_memory(&[edit], opts)?;
    let (bytes, entries, iterations) = converge_toc_bytes(&inserted, opts)?;
    let result = TocInsertResult {
        output: String::new(),
        created_path: outcome.created_paths.concat(),
        entries,
        iterations,
        converged: true,
        signature_stripped: outcome.signature_stripped,
    };
    Ok((bytes, result))
}

/// Adds a table of contents for heading levels `min_level` to `max_level` after the block at
/// `after_path` (`None`: at the start of the body), fills it as [`update_toc`] does and saves
/// to `dst` (which may be `src`). Any failure leaves `dst` untouched.
pub fn insert_toc(
    src: &Path,
    dst: &Path,
    after_path: Option<String>,
    min_level: u8,
    max_level: u8,
    use_hyperlinks: bool,
    opts: &EditOptions,
) -> Result<TocInsertResult> {
    let edit = DocEdit::InsertToc {
        after_path,
        min_level,
        max_level,
        use_hyperlinks,
    };
    let (bytes, mut result) = inserted_toc_bytes(&ops::open(src)?, edit, opts)?;
    ops::write_replacing(dst, &bytes)?;
    result.output = shown(dst);
    Ok(result)
}
