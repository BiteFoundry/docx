//! Page-to-PNG rendering: the pages of a document as they print, painted by the print view of the
//! canvas at 96 dpi.

use std::{collections::BTreeSet, path::Path};

use anyhow::{bail, ensure, Result};
use bitefoundry_docx::DocxDocument;
use bitefoundry_media::encode_png_rgba_fast;
use cosmic_text::SwashCache;
use serde::Serialize;

use crate::canvas::layout::{shared_font_system, CanvasBlock, CanvasDoc, MarkupView};
use crate::canvas::paginate::paginate;
use crate::canvas::render::paint_page_rgba;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RenderedPageInfo {
    /// 1-based page number.
    pub page: usize,
    pub path: String,
    pub width_px: u32,
    pub height_px: u32,
    pub bytes_written: usize,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RenderPagesOutcome {
    pub out_dir: String,
    /// Pages of the document; `pages` lists the ones written by this call.
    pub total_pages: usize,
    pub pages: Vec<RenderedPageInfo>,
}

/// The 1-based pages that `spec` such as `"1,3-5"` names in a document of `total` pages, in
/// order and each once; every page without a spec.
pub fn page_selection(spec: Option<&str>, total: usize) -> Result<Vec<usize>> {
    let Some(spec) = spec else {
        return Ok((1..=total).collect());
    };
    let mut pages = BTreeSet::new();
    for part in spec.split(',') {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        let number = |raw: &str| raw.trim().parse::<usize>().ok();
        let (Some(first), Some(last)) = (number(first), number(last)) else {
            bail!("page selection {spec:?} is not a list of pages and ranges such as \"1,3-5\"");
        };
        if first > last {
            bail!("page range {first}-{last} runs backwards");
        }
        if let Some(page) = [first, last].into_iter().find(|p| *p == 0 || *p > total) {
            bail!("page {page} is out of range (document has {total} pages)");
        }
        pages.extend(first..=last);
    }
    Ok(pages.into_iter().collect())
}

// The canvas marks a paragraph that has comments; a printed page does not.
fn clear_table(t: &mut crate::canvas::table::TableBlock) {
    for cell in t.rows.iter_mut().flat_map(|row| &mut row.cells) {
        cell.paras.iter_mut().for_each(|p| p.comment_ids.clear());
        cell.nested_tables.iter_mut().for_each(clear_table);
    }
}

/// Writes the pages of `docx` that `pages` selects to `out_dir` as `page-001.png`,
/// `page-002.png`, ... named by page number, with tracked changes shown as `markup` says. A file
/// of that name that is already there is replaced.
pub fn render_pages(
    docx: &DocxDocument,
    out_dir: &Path,
    pages: Option<&str>,
    markup: MarkupView,
) -> Result<RenderPagesOutcome> {
    let (mut doc, _) = CanvasDoc::try_from_docx(shared_font_system(), docx, 600.0)?;
    doc.markup = markup;
    for block in &mut doc.blocks {
        match block {
            CanvasBlock::Paragraph(p) => p.comment_ids.clear(),
            CanvasBlock::Table(t) => clear_table(t),
        }
    }
    let layout = paginate(&mut doc.fonts, &doc.blocks, docx, markup);
    let total_pages = layout.pages.len();
    let selected = page_selection(pages, total_pages)?;
    let mut swash = SwashCache::new();
    let mut written = Vec::with_capacity(selected.len());
    for page in selected {
        let sheet = &layout.pages[page - 1];
        let (w, h) = (sheet.width_px, sheet.height_px);
        ensure!(
            w > 0
                && h > 0
                && w.checked_mul(h)
                    .and_then(|n| n.checked_mul(4))
                    .is_some_and(|n| n <= 128 * 1024 * 1024),
            "invalid PNG page {page} size {w}x{h} (128 MiB limit)"
        );
        let mark = sheet.watermark.as_ref();
        let (width_px, height_px, rgba) =
            paint_page_rgba(&layout, page - 1, &mut doc, &mut swash, mark);
        let png = encode_png_rgba_fast(&rgba, width_px, height_px)?;
        let path = out_dir.join(format!("page-{page:03}.png"));
        crate::ops::write_replacing(&path, &png)?;
        written.push(RenderedPageInfo {
            page,
            path: path.display().to_string(),
            width_px,
            height_px,
            bytes_written: png.len(),
        });
    }
    Ok(RenderPagesOutcome {
        out_dir: out_dir.display().to_string(),
        total_pages,
        pages: written,
    })
}

#[test]
fn nested_table_comments_leave_no_print_badges() {
    let doc = DocxDocument::create_blank().unwrap();
    let (mut canvas, _) = CanvasDoc::from_docx(shared_font_system(), &doc, 600.);
    canvas.insert_table(0, 1, 1);
    canvas.insert_table(0, 1, 1);
    let CanvasBlock::Table(mut inner) = canvas.blocks.remove(0) else {
        unreachable!()
    };
    inner.rows[0].cells[0].paras[0]
        .comment_ids
        .push("42".into());
    let CanvasBlock::Table(outer) = &mut canvas.blocks[0] else {
        unreachable!()
    };
    outer.rows[0].cells[0].nested_tables.push(inner);
    clear_table(outer);
    let nested = &outer.rows[0].cells[0].nested_tables[0];
    assert!(nested.rows[0].cells[0].paras[0].comment_ids.is_empty());
}
