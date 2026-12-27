//! Page-to-PNG rendering: the pages of a document as they print, painted by the print view of the
//! canvas: files at 96 dpi, previews and contact sheets at any resolution.

use std::{collections::BTreeSet, path::Path};

use anyhow::{bail, ensure, Result};
use bitefoundry_docx::DocxDocument;
use bitefoundry_media::contact_sheet::{
    encode_banded_png_rgba, encode_contact_sheet_streaming, ContactSheetLayout,
    ContactSheetOptions, GridCols, DEFAULT_BAND_BUDGET_BYTES,
};
use bitefoundry_media::encode_png_rgba_fast;
use cosmic_text::SwashCache;
use serde::Serialize;

use crate::canvas::layout::{CanvasBlock, CanvasDoc, MarkupView};
use crate::canvas::paginate::{paginate, PageLayout};
use crate::canvas::render::{page_px, paint_page_band, paint_page_rgba};
use crate::fonts::{font_system, missing_glyphs, MissingGlyphs};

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
    /// The text on those pages that no font has a glyph for.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<MissingGlyphs>,
}

/// The 1-based pages that `spec` such as `"1,3-5"` names in a document of `total` pages, in
/// order and each once; every page without a spec.
pub fn page_selection(spec: Option<&str>, total: usize) -> Result<Vec<usize>> {
    let pages: BTreeSet<usize> = page_list(spec, total)?.into_iter().collect();
    Ok(pages.into_iter().collect())
}

/// The same pages as `spec` lists them.
fn page_list(spec: Option<&str>, total: usize) -> Result<Vec<usize>> {
    let Some(spec) = spec else {
        return Ok((1..=total).collect());
    };
    let mut pages = Vec::new();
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
    Ok(pages)
}

// The canvas marks a paragraph that has comments; a printed page does not.
fn clear_table(t: &mut crate::canvas::table::TableBlock) {
    for cell in t.rows.iter_mut().flat_map(|row| &mut row.cells) {
        cell.paras.iter_mut().for_each(|p| p.comment_ids.clear());
        cell.nested_tables.iter_mut().for_each(clear_table);
    }
}

/// `docx` laid out as it prints with tracked changes shown as `markup` says.
pub(crate) fn printed(docx: &DocxDocument, markup: MarkupView) -> Result<(CanvasDoc, PageLayout)> {
    let (mut doc, _) = CanvasDoc::try_from_docx(font_system()?, docx, 600.0)?;
    doc.markup = markup;
    for block in &mut doc.blocks {
        match block {
            CanvasBlock::Paragraph(p) => p.comment_ids.clear(),
            CanvasBlock::Table(t) => clear_table(t),
        }
    }
    let layout = paginate(&mut doc.fonts, &doc.blocks, docx, markup);
    Ok((doc, layout))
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
    let (mut doc, layout) = printed(docx, markup)?;
    let total_pages = layout.pages.len();
    let selected = page_selection(pages, total_pages)?;
    let sheets = selected.iter().map(|page| &layout.pages[page - 1]);
    let warnings = missing_glyphs(&mut doc.fonts, &layout, &doc.blocks, sheets);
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
        warnings,
    })
}

/// How [`preview`] paints: the pages in the order `pages` lists them, at `dpi`, each as one
/// image or with `grid` side by side on one contact sheet.
#[derive(Debug, Clone, Default)]
pub struct PreviewOptions {
    pub pages: Option<String>,
    pub dpi: Option<u32>,
    pub grid: Option<GridCols>,
    pub markup: MarkupView,
}

#[derive(Debug, Clone, Serialize)]
pub struct PreviewPage {
    pub page: usize,
    pub width_px: u32,
    pub height_px: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct PreviewSheet {
    pub cols: usize,
    pub rows: usize,
    pub width_px: u32,
    pub height_px: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct Preview {
    pub total_pages: usize,
    pub dpi: u32,
    pub pages: Vec<PreviewPage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grid: Option<PreviewSheet>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<MissingGlyphs>,
    /// PNG files: the contact sheet, or one for each page.
    #[serde(skip)]
    pub images: Vec<Vec<u8>>,
}

/// Resolution of a preview that names none.
pub const PREVIEW_DPI: u32 = 150;

/// The pages of `docx` as PNG images in memory; without `draw` only what they would be. A page
/// or a sheet of any size is painted and encoded a band of rows at a time.
pub fn preview(docx: &DocxDocument, options: &PreviewOptions, draw: bool) -> Result<Preview> {
    let dpi = options.dpi.unwrap_or(PREVIEW_DPI);
    ensure!(dpi > 0, "dpi must be 1 or more");
    let (mut doc, layout) = printed(docx, options.markup)?;
    let total_pages = layout.pages.len();
    let selected = page_list(options.pages.as_deref(), total_pages)?;
    let sheets = selected.iter().map(|page| &layout.pages[page - 1]);
    let pages: Vec<PreviewPage> = selected
        .iter()
        .zip(sheets.clone())
        .map(|(&page, sheet)| {
            let (width_px, height_px) = page_px(sheet, dpi);
            PreviewPage {
                page,
                width_px,
                height_px,
            }
        })
        .collect();
    let warnings = missing_glyphs(&mut doc.fonts, &layout, &doc.blocks, sheets);
    let mut swash = SwashCache::new();
    let mut band = |page: usize, y: u32, rows: u32| {
        paint_page_band(&layout, page - 1, &mut doc, &mut swash, dpi, (y, rows))
    };
    let mut images = Vec::new();
    let mut grid = None;
    if let Some(cols) = options.grid {
        let cell_w = pages.iter().map(|p| p.width_px).max().unwrap_or(0);
        let cell_h = pages.iter().map(|p| p.height_px).max().unwrap_or(0);
        let options = ContactSheetOptions::default();
        let sheet = ContactSheetLayout::new(pages.len(), cell_w, cell_h, cols, &options)?;
        grid = Some(PreviewSheet {
            cols: sheet.cols,
            rows: sheet.rows,
            width_px: sheet.sheet_w,
            height_px: sheet.sheet_h,
        });
        if draw {
            let labels: Vec<String> = pages.iter().map(|p| format!("Page {}", p.page)).collect();
            let budget = DEFAULT_BAND_BUDGET_BYTES;
            let png =
                encode_contact_sheet_streaming(&sheet, &labels, budget, |i, y, rows, out| {
                    let p = &pages[i];
                    // A smaller page lies in the middle of its cell.
                    let (left, top) = ((cell_w - p.width_px) / 2, (cell_h - p.height_px) / 2);
                    let (from, to) = (y.max(top), (y + rows).min(top + p.height_px));
                    if from >= to {
                        return Ok(());
                    }
                    let painted = band(p.page, from - top, to - from);
                    let (row, own, left) = (
                        cell_w as usize * 4,
                        p.width_px as usize * 4,
                        left as usize * 4,
                    );
                    let rows = out.chunks_exact_mut(row).skip((from - y) as usize);
                    for (dst, src) in rows.zip(painted.chunks_exact(own)) {
                        dst[left..left + own].copy_from_slice(src);
                    }
                    Ok(())
                })?;
            images.push(png);
        }
    } else if draw {
        for p in &pages {
            let budget = DEFAULT_BAND_BUDGET_BYTES;
            let png = encode_banded_png_rgba(p.width_px, p.height_px, budget, |y, rows, out| {
                out.copy_from_slice(&band(p.page, y, rows));
                Ok(())
            })?;
            images.push(png);
        }
    }
    Ok(Preview {
        total_pages,
        dpi,
        pages,
        grid,
        warnings,
        images,
    })
}

#[test]
fn nested_table_comments_leave_no_print_badges() {
    let doc = DocxDocument::create_blank().unwrap();
    let (mut canvas, _) = CanvasDoc::from_docx(font_system().unwrap(), &doc, 600.);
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
