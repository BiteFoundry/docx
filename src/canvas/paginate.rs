//! Physical pagination: the document laid out on the printed pages of its sections, at each
//! section's own content width. The result does not depend on the terminal, the sidebar or the
//! zoom, and the continuous canvas layout is left as it is.

use std::collections::HashMap;
use std::ops::Range;

use bitefoundry_docx::numbering::format_counter;
use bitefoundry_docx::{
    BodyBlock, CellFootprint, ChartSummary, DocxDocument, FieldKind, FloatingAnchor, FloatingWrap,
    HeaderFooterKind, HeaderFooterRef, HeaderFooterSlot, InlineSegment, LineNumberRestart,
    NoteKind, PageBorderDisplay, PageBorderOffset, PageBorderZOrder, PageFieldKind,
    PageVerticalAlign, ParagraphAlign, ParagraphData, SectionBreakType, SectionSetup,
    StyledRunInput, TableData, VertAlign, WatermarkSpec, WrapSide,
};
use cosmic_text::{Buffer, Edit, FontSystem};

use super::chart_render::ChartFigure;
use super::image::{CachedImagePayload, ImageItem, EMU_PER_PX, IMAGE_GAP};
use super::layout::{
    active_grid_pitch, behind, border_px, bounded_twips, card_paras, chart_sources, cursor_at,
    cursor_rect, hit_point, line_bytes, line_offset, lines_or_twips_px, normalize_runs, offset_of,
    para_boundary_gap_px, parse_hex_color, runs_from_segments, twips_to_px, BlockId, BoxJoin,
    BoxPaint, CanvasBlock, Focus, InlineAnchorKind, MarkupView, ObjectSources, OffsetMap,
    ParaBlock, ParaFlow, StyleLook, VisualLineMetric, WebObject, WebSource, MAX_PAGE_PX, MAX_TWIPS,
};
pub use super::layout::{ObjectKind, RenderedObjectHit};
use super::math_layout::{layout_equation, MathBox};
use super::table::{CellChild, TableBlock, TableCellBlock, TableRowBlock};

/// Vertical gap between two sheets in the stacked page view.
pub const PAGE_GAP_PX: i32 = 24;
/// Room between the footnote separator rule and the first footnote below it.
pub const FOOTNOTE_RULE_GAP_PX: i32 = 14;
pub const CELL_PAD_X_PX: i32 = super::table::CELL_PAD_X;
pub const CELL_PAD_Y_PX: i32 = super::table::CELL_PAD_Y;
pub const CELL_PARA_GAP_PX: i32 = super::table::CELL_PARA_GAP;
/// Room between the edge of a floating text box and its text.
pub const FLOAT_PAD_PX: i32 = 6;
/// Room above and below an equation.
pub const EQUATION_PAD_PX: i32 = 4;
/// Fill of the summary card of a chart.
pub const CHART_FILL_RGB: [u8; 3] = [0xF3, 0xF4, 0xF6];
/// How many series a chart card lists, and how many categories or values of one.
const CHART_MAX_SERIES: usize = 6;
const CHART_MAX_VALUES: usize = 8;
/// Narrowest strip beside a floating drawing that text still flows in.
const MIN_WRAP_W_PX: i32 = 48;

/// One paragraph inside a header, footer, footnote, or endnote with dynamic fields expanded.
pub struct ResolvedStoryPara {
    pub align: ParagraphAlign,
    pub runs: Vec<StyledRunInput>,
    pub buffer: Buffer,
    pub(crate) visual_lines: Vec<VisualLineMetric>,
    pub y_offset_px: i32,
    pub height_px: i32,
    /// The inline images of a header or footer paragraph, each `rect` inside the paragraph.
    pub images: Vec<ImageItem>,
}

/// Resolved header or footer story positioned inside a physical page sheet.
pub struct PageHeaderFooter {
    pub kind: HeaderFooterKind,
    pub slot: HeaderFooterSlot,
    /// `(x, y, w, h)` in logical 96 dpi px relative to sheet top-left.
    pub rect_px: (i32, i32, i32, i32),
    /// The paragraphs and tables of the story, top to bottom.
    pub blocks: Vec<StoryBlock>,
}

impl PageHeaderFooter {
    /// The paragraphs of the story outside its tables, top to bottom.
    pub fn paragraphs(&self) -> impl Iterator<Item = &ResolvedStoryPara> {
        self.blocks.iter().filter_map(|block| match block {
            StoryBlock::Paragraph(para) => Some(para),
            StoryBlock::Table { .. } => None,
        })
    }
}

/// One paragraph or table of a header or footer, `y_offset_px` below the top of the story.
#[allow(clippy::large_enum_variant)] // A page has a handful of these.
pub enum StoryBlock {
    Paragraph(ResolvedStoryPara),
    Table {
        y_offset_px: i32,
        shaped: PaginatedTable,
        /// The cells as read from the story, page fields expanded: what the table painters
        /// take the shading, borders and images from.
        source: TableBlock,
    },
}

/// Footnote slice placed at the bottom of a page, or endnote slice placed after the last body
/// block of the document.
pub struct PageFootnote {
    pub kind: NoteKind,
    pub id: i32,
    pub display_mark: String,
    /// The note began on an earlier page.
    pub continued: bool,
    /// `(x, y, w, h)` in logical 96 dpi px relative to sheet top-left.
    pub rect_px: (i32, i32, i32, i32),
    pub paragraphs: Vec<ResolvedStoryPara>,
}

/// One row (or vertical clip of a tall row) inside a paginated table slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableRowSlice {
    pub row_idx: usize,
    pub clip_y_start: i32,
    pub clip_y_end: i32,
    pub slice_y_offset: i32,
    /// `(col_idx, master_row_idx)` of the cells whose vertical merge started on an earlier page:
    /// the master cell's index in its row, and that row.
    pub continued_vmerges: Vec<(usize, usize)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageSliceKind {
    Paragraph {
        block_idx: usize,
        /// Visual layout-run line range `line_start..line_end` in `PaginatedPara::buffer`.
        line_start: usize,
        line_end: usize,
        /// Image indices `image_start..image_end` placed in this slice.
        image_start: usize,
        image_end: usize,
        /// Y offset inside `PaginatedPara` corresponding to the start of this slice.
        src_y_px: i32,
        /// True for the first slice of this paragraph (carries list marker & bookmark anchor).
        is_first: bool,
    },
    Table {
        block_idx: usize,
        /// Leading `tblHeader` row indices repeated on continuation pages (empty on the first
        /// page of the table).
        repeated_header_rows: Vec<usize>,
        /// Body rows placed in this slice.
        rows: Vec<TableRowSlice>,
    },
}

impl PageSliceKind {
    pub(crate) fn block_idx(&self) -> usize {
        match self {
            Self::Paragraph { block_idx, .. } | Self::Table { block_idx, .. } => *block_idx,
        }
    }
}

/// A piece of one block on a page; the rectangle is in logical 96 dpi px relative to the
/// sheet's top-left. For a paragraph it starts where the text does, right of the indent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageSlice {
    pub kind: PageSliceKind,
    pub x_px: i32,
    pub y_px: i32,
    pub w_px: i32,
    pub h_px: i32,
}

/// Physically shaped paragraph at its section's content width.
pub struct PaginatedPara {
    pub(crate) offsets: OffsetMap,
    pub buffer: Buffer,
    pub(crate) visual_lines: Vec<VisualLineMetric>,
    /// Display text, including line breaks inserted for inline page breaks.
    pub text: String,
    pub shaped_width_px: i32,
    pub left_indent_px: i32,
    pub text_h_px: i32,
    pub total_h_px: i32,
    /// `(x, y, w, h)` inside the paragraph for each image at section content width.
    pub image_rects: Vec<(i32, i32, i32, i32)>,
    /// Line metrics in visual order.
    pub lines: Vec<ParaLineMetric>,
    /// The lines with nothing on them but a page break, which no slice has: the byte each starts
    /// at, its page and its place there, and whether the page behind the break was yet to come.
    pub(crate) bare_breaks: Vec<(usize, (usize, i32, i32), bool)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParaLineMetric {
    pub line_idx: usize,
    pub x_offset_px: i32,
    pub y_top_px: i32,
    pub height_px: i32,
    /// Byte range in `PaginatedPara::text`; a line ends where the next one starts.
    pub byte_start: usize,
    pub byte_end: usize,
}

/// Physically shaped cell paragraph at the table column width.
pub struct PaginatedCellPara {
    pub(crate) offsets: OffsetMap,
    pub buffer: Buffer,
    pub(crate) visual_lines: Vec<VisualLineMetric>,
    pub(crate) visible_lines: std::ops::Range<usize>,
    /// Top of the paragraph relative to the table's top.
    pub y_offset_px: i32,
    pub height_px: i32,
    /// Left text inset relative to the cell's padded left edge (`x_left - cell_left - CELL_PAD_X_PX`).
    pub left_indent_px: i32,
    /// `(x, y, w, h)` inside the paragraph for each of its images; a floating one has no width.
    pub image_rects: Vec<(i32, i32, i32, i32)>,
    /// Its charts, below its text.
    pub(crate) charts: Vec<WebObject>,
}

impl PaginatedCellPara {
    /// Top and bottom of each visual line in whole px, below the top of a row that starts
    /// `row_y` px below the table's top.
    pub fn lines(&self, row_y: i32) -> impl Iterator<Item = (i32, i32)> + '_ {
        let y = self.y_offset_px - row_y;
        self.visual_lines[self.visible_lines.clone()]
            .iter()
            .map(move |m| {
                (
                    y + m.top_px.round() as i32,
                    y + (m.top_px + m.height_px).round() as i32,
                )
            })
    }

    fn protected_lines(&self, row_y: i32) -> impl Iterator<Item = (i32, i32)> + '_ {
        let drawn = !self.charts.is_empty() || self.image_rects.iter().any(|r| r.2 > 0);
        let bare = drawn && self.buffer.lines.iter().all(|line| line.text().is_empty());
        self.lines(row_y)
            .zip(&self.visual_lines)
            .filter_map(move |((a, b), m)| {
                let base = m.top_px + m.baseline_px;
                let y = self.y_offset_px - row_y;
                (!bare).then_some((
                    a.min(y + (base + m.ink_top_px).floor() as i32),
                    b.max(y + (base + m.ink_bottom_px).ceil() as i32),
                ))
            })
    }

    // Keep glyph positions in the shaped buffer, translating only the vertical coordinate.
    fn visual_y(&self, y: i32) -> Option<i32> {
        self.buffer
            .layout_runs()
            .zip(self.lines(0))
            .find(|(run, _)| run.line_top as i32 == y)
            .map(|(_, (a, _))| a)
    }

    /// Top and bottom of each image and chart, as [`Self::lines`] gives those of the lines.
    pub fn image_spans(&self, row_y: i32) -> Vec<(i32, i32)> {
        let top = self.y_offset_px - row_y;
        let charts = self.charts.iter().map(|c| &c.rect);
        let shown = self.image_rects.iter().chain(charts);
        shown
            .filter(|r| r.2 > 0)
            .map(|r| (top + r.1, top + r.1 + r.3))
            .collect()
    }

    /// What a page may not cut through: the lines and the images. A paragraph of images alone
    /// has no line, as the empty one the editor keeps for the caret is not printed.
    pub fn split_units(&self, row_y: i32) -> Vec<(i32, i32)> {
        self.protected_lines(row_y)
            .chain(self.image_spans(row_y))
            .collect()
    }
}

/// Physically shaped table at its section's content width.
pub struct PaginatedTable {
    pub col_xs: Vec<i32>,
    pub padding: Vec<Vec<(i32, i32)>>,
    pub col_ws: Vec<i32>,
    pub row_ys: Vec<i32>,
    pub row_hs: Vec<i32>,
    pub total_h_px: i32,
    pub footprints: Vec<CellFootprint>,
    /// Indexed `[row_idx][cell_idx][para_idx]`.
    pub cells: Vec<Vec<Vec<PaginatedCellPara>>>,
    /// The tables nested in each cell, indexed `[row_idx][cell_idx]`, each with its top
    /// relative to this table's top. Its left edge is the cell's padded left edge.
    pub nested_tables: Vec<Vec<Vec<(i32, PaginatedTable)>>>,
}

impl PaginatedTable {
    pub(crate) fn visit_band(
        &self,
        src: &TableBlock,
        (x, y): (i32, i32),
        band: Range<i32>,
        visit: &mut impl FnMut(&ParaBlock, &PaginatedCellPara, i32, i32, &Range<i32>),
    ) {
        // Footprints are ordered by their master row. Skip the remaining
        // rows once even the top of a cell falls below this page fragment.
        for f in &self.footprints {
            let (r, c) = (f.physical_row, f.physical_col);
            if y + self.row_ys[r] >= band.end {
                break;
            }
            let top = y + self.row_ys[r];
            let bottom = top + self.row_hs[r..r + f.row_span].iter().sum::<i32>();
            let clipped = band.start.max(top)..band.end.min(bottom);
            if clipped.is_empty() {
                continue;
            }
            let cell = &src.rows[r].cells[c];
            for (p, para) in cell.paras.iter().zip(&self.cells[r][c]) {
                visit(
                    p,
                    para,
                    x + cell_para_x(self, para, f),
                    y + para.y_offset_px,
                    &clipped,
                );
            }
            for (nested, (dy, t)) in cell.nested_tables.iter().zip(&self.nested_tables[r][c]) {
                t.visit_band(
                    nested,
                    (x + self.edge(f.col_start) + self.padding[r][c].0, y + dy),
                    clipped.clone(),
                    visit,
                );
            }
        }
    }

    /// Left edge of grid column `g`; the right edge of the table past the last column.
    pub fn edge(&self, g: usize) -> i32 {
        let end = self.col_xs.last().zip(self.col_ws.last());
        let end = end.map_or(0, |(x, w)| x + w);
        self.col_xs.get(g).copied().unwrap_or(end)
    }

    /// Units belonging to masters starting in row r, in the enclosing table's coordinates.
    pub fn row_split_units(&self, r: usize, top: i32) -> Vec<(i32, i32)> {
        let mut spans = Vec::new();
        for f in self.footprints.iter().filter(|f| f.row_start == r) {
            let c = f.physical_col;
            spans.extend(self.cells[r][c].iter().flat_map(|p| p.split_units(-top)));
            for (y, nested) in &self.nested_tables[r][c] {
                for row in 0..nested.row_hs.len() {
                    spans.extend(nested.row_split_units(row, top + y));
                }
            }
        }
        spans
    }
}

/// A floating drawing (`<wp:anchor>`) on its page: a picture or a text box.
pub struct PageFloat {
    pub hit: RenderedObjectHit,
    anchor_y: Option<i32>,
    /// `(x, y, w, h)` in logical 96 dpi px relative to sheet top-left.
    pub rect_px: (i32, i32, i32, i32),
    pub behind_doc: bool,
    pub wrap: FloatingWrap,
    pub image_part_path: Option<String>,
    /// The picture, decoded; `None` for a text box.
    pub image: Option<ImageItem>,
    /// A text box is painted with its fill and outline even when it holds no text.
    pub textbox: bool,
    /// Text of each paragraph of the text box, from the one branch the document shows.
    pub textbox_lines: Vec<String>,
    /// `textbox_lines` shaped at the width of the box less its padding.
    pub textbox_paras: Vec<ResolvedStoryPara>,
    pub fill_rgb: Option<[u8; 3]>,
    pub border_rgb: Option<[u8; 3]>,
}

/// An equation of a body paragraph on its page, below the text of that paragraph; one alone
/// in its paragraph takes the line of the paragraph.
pub struct PageEquation {
    pub hit: RenderedObjectHit,
    /// `(x, y, w, h)` in logical 96 dpi px relative to sheet top-left; the equation is painted
    /// [`EQUATION_PAD_PX`] below the top.
    pub rect_px: (i32, i32, i32, i32),
    pub math_box: MathBox,
    /// Set on a line of its own, centred in its column.
    pub display: bool,
    pub latex: String,
}

/// A chart of a body paragraph on its page, below that paragraph: drawn, or for a kind that is
/// not, a card with its type, title, categories and series as text.
pub struct PageChart {
    pub hit: RenderedObjectHit,
    /// `(x, y, w, h)` in logical 96 dpi px relative to sheet top-left.
    pub rect_px: (i32, i32, i32, i32),
    /// The lines of the card, [`FLOAT_PAD_PX`] inside the box.
    pub paras: Vec<ResolvedStoryPara>,
    pub figure: Option<ChartFigure>,
}

/// The part of a section placed on one page, after column balancing.
pub struct PageSection {
    pub index: usize,
    pub slices: Range<usize>,
    pub top: i32,
    columns: Vec<(i32, i32)>,
    floats: Range<usize>,
    equations: Range<usize>,
    charts: Range<usize>,
    bands: Range<usize>,
    separators: Range<usize>,
}

pub struct LineLabel {
    pub number: u32,
    pub x: i32,
    pub y: i32,
    source: Option<(usize, usize)>,
}

/// One physical printed/rendered page sheet.
pub struct PageSheet {
    pub sections: Vec<PageSection>,
    pub line_labels: Vec<LineLabel>,
    pub background: Option<[u8; 4]>,
    pub borders: BoxPaint,
    pub borders_behind: bool,
    pub story_slot: HeaderFooterSlot,
    pub objects: Vec<RenderedObjectHit>,
    pub first_in_section: bool,
    pub page_index: usize,
    pub section_index: usize,
    pub display_page_num: u32,
    pub section_page_count: u32,
    /// Exact typographic points (`twips / 20.0`) for PDF media box.
    pub width_pt: f32,
    pub height_pt: f32,
    /// Logical 96 dpi px (`twips / 15.0`).
    pub width_px: i32,
    pub height_px: i32,
    /// `(left, top, content_w, content_h)` inside the sheet in logical 96 dpi px.
    pub content_rect_px: (i32, i32, i32, i32),
    /// Vertical origin of this sheet in stacked Paginated Canvas scroll space (unzoomed px).
    pub sheet_y_px: i32,
    pub header: Option<PageHeaderFooter>,
    pub footer: Option<PageHeaderFooter>,
    /// The text watermark of the header the page shows, drawn behind its content.
    pub watermark: Option<WatermarkSpec>,
    pub slices: Vec<PageSlice>,
    /// The page's footnotes, then the endnotes that follow the body on it.
    pub footnotes: Vec<PageFootnote>,
    /// Sheet-relative Y of the separator rule above the footnotes; on a page that has only
    /// endnotes, of the rule above those.
    pub footnote_rule_y_px: Option<i32>,
    /// `(x, w, y0, y1)` of each text column of the sections that have several, down to the
    /// bottom of the tallest column of its section on this page.
    pub column_bands: Vec<(i32, i32, i32, i32)>,
    /// `(x, y0, y1)` of the line between two columns of a section that asks for one.
    pub column_separators: Vec<(i32, i32, i32)>,
    /// Floating drawings anchored to a paragraph that starts on this page.
    pub floats: Vec<PageFloat>,
    /// Equations of the body paragraphs on this page.
    pub equations: Vec<PageEquation>,
    /// Summary cards of the charts of the body paragraphs on this page.
    pub charts: Vec<PageChart>,
}

/// Result of hit-testing a stacked Paginated Canvas logical coordinate against body content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaginatedHit {
    pub page_index: usize,
    pub focus: Focus,
    /// Coordinates local to the shaped buffer of the paragraph that was hit.
    pub local_x_px: i32,
    pub local_y_px: i32,
    /// Set when the hit landed on an inline image.
    pub image_idx: Option<usize>,
}

/// Caret position mapped into Paginated Canvas logical coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaginatedCaret {
    pub page_index: usize,
    /// X and Y relative to the sheet's top-left corner (logical px).
    pub sheet_x_px: i32,
    pub sheet_y_px: i32,
    pub height_px: i32,
    /// Absolute Y in stacked Paginated Canvas scroll space (`sheet.sheet_y_px + sheet_y_px`).
    pub doc_y_px: i32,
}

/// Complete physical pagination result.
pub struct PageLayout {
    markup: MarkupView,
    pub pages: Vec<PageSheet>,
    pub total_height_px: i32,
    pub max_page_w_px: i32,
    /// Bookmark name -> `(page_index, x_pt, y_pt_from_top)` for PDF internal links (`#bookmark`).
    pub bookmark_targets: HashMap<String, (usize, f32, f32)>,
    /// Shaped paragraphs keyed by `block_idx`.
    pub paras: HashMap<usize, PaginatedPara>,
    /// Shaped tables keyed by `block_idx`.
    pub tables: HashMap<usize, PaginatedTable>,
}

/// `num` as section number format `fmt` writes it: `decimal` (also when unset), `lowerRoman`,
/// `upperRoman`, `lowerLetter` or `upperLetter`.
pub fn format_page_number(num: u32, fmt: Option<&str>) -> String {
    format_counter(fmt.unwrap_or("decimal"), num as i32)
}

impl PageSheet {
    fn page_border(&mut self, sec: &SectionSetup) {
        let Some(b) = &sec.page_borders else { return };
        match b.display {
            PageBorderDisplay::FirstPage if !self.first_in_section => return,
            PageBorderDisplay::NotFirstPage if self.first_in_section => return,
            _ => {}
        }
        self.borders_behind = b.z_order == PageBorderZOrder::Back;
        let d = (f32::from(b.space_pt.unwrap_or(24)) * 96. / 72.).round() as i32;
        let (x, y, w, h) = match b.offset_from {
            PageBorderOffset::Page => (d, d, self.width_px - 2 * d, self.height_px - 2 * d),
            PageBorderOffset::Text => {
                let (x, y, w, h) = self.content_rect_px;
                (x - d, y - d, w + 2 * d, h + 2 * d)
            }
        };
        for (i, spec) in [&b.top, &b.right, &b.bottom, &b.left]
            .into_iter()
            .enumerate()
        {
            let Some((px, color)) = spec.as_ref().and_then(border_px) else {
                continue;
            };
            let rect = match i {
                0 => (x, y, w, px),
                1 => (x + w - px, y, px, h),
                2 => (x, y + h - px, w, px),
                _ => (x, y, px, h),
            };
            self.borders.lines.push((rect, color));
        }
    }

    /// Allocate spare height only after the columns, footnotes and endnotes have
    /// settled. Later continuous sections retain the space their content needs.
    fn align_sections(&mut self, secs: &[SectionSetup]) {
        if self.sections.iter().all(|s| {
            matches!(
                secs[s.index].vertical_align,
                None | Some(PageVerticalAlign::Top)
            )
        }) {
            return;
        }
        let (_, top, _, h) = self.content_rect_px;
        let pinned = self.footnotes.iter().any(|n| n.kind == NoteKind::Footnote);
        let floor = if pinned {
            self.footnote_rule_y_px.unwrap_or(top + h)
        } else {
            top + h
        };
        let bottom = self
            .slices
            .iter()
            .map(|s| s.y_px + s.h_px)
            .chain(self.equations.iter().map(|e| e.rect_px.1 + e.rect_px.3))
            .chain(self.charts.iter().map(|c| c.rect_px.1 + c.rect_px.3))
            .chain(
                self.footnotes
                    .iter()
                    .filter(|n| n.kind == NoteKind::Endnote)
                    .map(|n| n.rect_px.1 + n.rect_px.3),
            )
            .max()
            .unwrap_or(top);
        let mut shift = 0;
        for section in &mut self.sections {
            let align = secs[section.index]
                .vertical_align
                .unwrap_or(PageVerticalAlign::Top);
            let room = (floor - bottom - shift).max(0);
            let slices = &mut self.slices[section.slices.clone()];
            let mut starts: Vec<_> = if align == PageVerticalAlign::Both {
                slices.iter().map(|s| s.y_px).collect()
            } else {
                Vec::new()
            };
            starts.sort_unstable();
            starts.dedup();
            let offset = |y| {
                shift
                    + match align {
                        PageVerticalAlign::Top => 0,
                        PageVerticalAlign::Center => room / 2,
                        PageVerticalAlign::Bottom => room,
                        PageVerticalAlign::Both => {
                            let i = starts.partition_point(|&at| at <= y).saturating_sub(1);
                            (i as i64 * i64::from(room) / (starts.len().max(2) - 1) as i64) as i32
                        }
                    }
            };
            let dy = offset(section.top);
            for s in slices {
                s.y_px += offset(s.y_px);
            }
            for float in &mut self.floats[section.floats.clone()] {
                if let Some(y) = float.anchor_y {
                    float.rect_px.1 += offset(y);
                }
            }
            for e in &mut self.equations[section.equations.clone()] {
                e.rect_px.1 += offset(e.rect_px.1);
            }
            for c in &mut self.charts[section.charts.clone()] {
                c.rect_px.1 += offset(c.rect_px.1);
            }
            for (_, _, a, b) in &mut self.column_bands[section.bands.clone()] {
                *a += dy;
                *b += offset(*b);
            }
            for (_, a, b) in &mut self.column_separators[section.separators.clone()] {
                *a += dy;
                *b += offset(*b);
            }
            section.top += dy;
            shift = offset(i32::MAX);
        }
        for note in self
            .footnotes
            .iter_mut()
            .filter(|n| n.kind == NoteKind::Endnote)
        {
            note.rect_px.1 += shift;
        }
        if let Some(rule) = self.footnote_rule_y_px.as_mut().filter(|_| !pinned) {
            *rule += shift;
        }
    }
}

impl PageLayout {
    fn decorate(&mut self, secs: &[SectionSetup], blocks: &[CanvasBlock]) {
        let mut next = None;
        let mut last = None;
        for page in &mut self.pages {
            page.page_border(&secs[page.section_index]);
            page.align_sections(secs);
            let mut new_page = true;
            let mut bookmark = |p: &ParaBlock, x: i32, y: i32| {
                for name in &p.bookmarks {
                    self.bookmark_targets.entry(name.clone()).or_insert((
                        page.page_index,
                        x as f32 * 0.75,
                        y as f32 * 0.75,
                    ));
                }
            };
            for section in &page.sections {
                let spec = secs[section.index].line_numbering.as_ref();
                if let Some(n) = spec {
                    let reset = match n.restart.unwrap_or(LineNumberRestart::NewPage) {
                        LineNumberRestart::NewPage => new_page,
                        LineNumberRestart::NewSection => last != Some(section.index),
                        LineNumberRestart::Continuous => false,
                    };
                    if reset || next.is_none() {
                        next = Some(u32::from(n.start.unwrap_or(1)));
                    }
                }
                last = Some(section.index);
                new_page = false;
                for slice in &page.slices[section.slices.clone()] {
                    let col = section
                        .columns
                        .iter()
                        .rev()
                        .find(|c| c.0 <= slice.x_px)
                        .unwrap_or(&section.columns[0])
                        .0;
                    let mut label = |y, source| {
                        let (Some(spec), Some(number)) = (spec, &mut next) else {
                            return;
                        };
                        let step = u32::from(spec.count_by.unwrap_or(1));
                        if step > 0 && number.is_multiple_of(step) {
                            let distance = spec
                                .distance_twips
                                .map_or(16, |d| twips_to_px(bounded_twips(d)));
                            page.line_labels.push(LineLabel {
                                number: *number,
                                x: col - distance,
                                y,
                                source,
                            });
                        }
                        *number += 1;
                    };
                    match &slice.kind {
                        PageSliceKind::Paragraph {
                            block_idx,
                            line_start,
                            line_end,
                            src_y_px,
                            is_first,
                            ..
                        } => {
                            if let (true, CanvasBlock::Paragraph(p)) =
                                (*is_first, &blocks[*block_idx])
                            {
                                bookmark(p, slice.x_px, slice.y_px);
                            }
                            for i in *line_start..*line_end {
                                let line = &self.paras[block_idx].lines[i];
                                label(slice.y_px + line.y_top_px - src_y_px, Some((*block_idx, i)));
                            }
                        }
                        PageSliceKind::Table {
                            block_idx, rows, ..
                        } => {
                            let CanvasBlock::Table(src) = &blocks[*block_idx] else {
                                continue;
                            };
                            let t = &self.tables[block_idx];
                            for (from, to, offset) in t.content_bands(&[], rows) {
                                let y = slice.y_px + offset;
                                let band = y..y + to - from;
                                let mut lines = Vec::new();
                                t.visit_band(
                                    src,
                                    (slice.x_px, y - from),
                                    band,
                                    &mut |p, para, x, y, band| {
                                        if band.contains(&y) {
                                            bookmark(p, x, y);
                                        }
                                        if spec.is_some() {
                                            lines.extend(
                                                para.lines(para.y_offset_px - y)
                                                    .map(|(top, _)| top)
                                                    .filter(|n| band.contains(n)),
                                            );
                                        }
                                    },
                                );
                                lines.sort_unstable();
                                lines.dedup();
                                for y in lines {
                                    label(y, None);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// The box (shading and borders) of the part of a body paragraph that `sheet.slices[at]`
    /// puts on `sheet`, in sheet pixels. Paragraphs that share a box share it on one page: where
    /// a page parts them, the upper one closes with its bottom border and the lower one opens
    /// with its top border.
    pub fn para_box(
        &self,
        sheet: &PageSheet,
        at: usize,
        blocks: &[CanvasBlock],
    ) -> Option<BoxPaint> {
        // Block, paragraph, and whether the slice holds its first and its last line.
        let part = |i: usize| {
            let PageSliceKind::Paragraph {
                block_idx,
                line_end,
                image_end,
                is_first,
                ..
            } = &sheet.slices.get(i)?.kind
            else {
                return None;
            };
            let CanvasBlock::Paragraph(p) = blocks.get(*block_idx)? else {
                return None;
            };
            let lines = self.paras.get(block_idx)?.lines.len();
            let last = *line_end == lines && *image_end == p.images.len();
            Some((*block_idx, p, *is_first, last))
        };
        let (idx, p, first, last) = part(at)?;
        if p.borders.is_none() && p.shading.is_none() {
            return None;
        }
        let slice = &sheet.slices[at];
        // A neighbour in another column shares no box with this one.
        let bottom = slice.y_px + slice.h_px;
        let over = |i: &usize| sheet.slices[*i].y_px + sheet.slices[*i].h_px <= slice.y_px;
        let up = at.checked_sub(1).filter(over).and_then(part);
        let above = first && up.is_some_and(|(i, up, _, ends)| i + 1 == idx && ends && up.joins(p));
        let down = part(at + 1)
            .filter(|_| sheet.slices[at + 1].y_px >= bottom)
            .filter(|(i, down, starts, _)| last && *i == idx + 1 && *starts && p.joins(down));
        let below = down.map(|_| sheet.slices[at + 1].y_px - slice.y_px - slice.h_px);
        let rect = (slice.x_px, slice.y_px, slice.w_px, slice.h_px);
        Some(p.box_paint(rect, (first, last), BoxJoin { above, below }))
    }

    /// See [`format_page_number`].
    pub fn format_page_number(num: u32, fmt: Option<&str>) -> String {
        format_page_number(num, fmt)
    }

    /// 0-based index of the page at scroll position `doc_y_px`; in a gap, the page above it.
    pub fn page_at_y(&self, doc_y_px: i32) -> usize {
        let after = self.pages.partition_point(|p| p.sheet_y_px <= doc_y_px);
        after.saturating_sub(1)
    }

    /// What body content is at `(x_px, y_px)`: `x_px` from the left edge of the widest page
    /// (narrower sheets are centred), `y_px` in stacked scroll space: the slice the point is in,
    /// else the one nearest above or below it in its text column, else the nearest on the page.
    /// `None` in a page gap, a margin, a header, a footer or the notes.
    pub fn hit_test_body(
        &self,
        x_px: i32,
        y_px: i32,
        _blocks: &[CanvasBlock],
    ) -> Option<PaginatedHit> {
        let page = self.pages.get(self.page_at_y(y_px))?;
        let x = x_px - (self.max_page_w_px - page.width_px) / 2;
        let y = y_px - page.sheet_y_px;
        let (left, top, w, h) = page.content_rect_px;
        if !(left..left + w).contains(&x) || !(top..top + h).contains(&y) {
            return None;
        }
        if page.footnote_rule_y_px.is_some_and(|rule| y >= rule) {
            return None;
        }
        // How far `at` is outside `from..from + len`.
        let off = |from: i32, len: i32, at: i32| (from - at).max(at - (from + len - 1)).max(0);
        let (dx, dy) = (
            |s: &PageSlice| off(s.x_px, s.w_px, x),
            |s: &PageSlice| off(s.y_px, s.h_px, y),
        );
        let holds =
            |b: &&(i32, i32, i32, i32)| (b.0..b.0 + b.1).contains(&x) && (b.2..b.3).contains(&y);
        let band = page.column_bands.iter().find(holds);
        let (band_x, band_w) = band.map_or((left, w), |b| (b.0, b.1));
        let in_band = |s: &&PageSlice| (band_x..band_x + band_w).contains(&s.x_px);
        let slices = &page.slices;
        let far = |s: &&PageSlice| i64::from(dx(s)).pow(2) + i64::from(dy(s)).pow(2);
        let slice = slices
            .iter()
            .find(|s| dx(s) == 0 && dy(s) == 0)
            .or_else(|| slices.iter().filter(in_band).min_by_key(|s| dy(s)))
            .or_else(|| slices.iter().min_by_key(far))?;
        let (lx, ly) = (
            x - slice.x_px,
            (y - slice.y_px).clamp(0, (slice.h_px - 1).max(0)),
        );
        let hit = |focus, local_x_px, local_y_px, image_idx| PaginatedHit {
            page_index: page.page_index,
            focus,
            local_x_px,
            local_y_px,
            image_idx,
        };
        match &slice.kind {
            PageSliceKind::Paragraph {
                block_idx: block,
                image_start,
                image_end,
                src_y_px,
                ..
            } => {
                let para = self.paras.get(block)?;
                let py = ly + src_y_px;
                let image_idx = (*image_start..*image_end).find(|&i| {
                    let (ix, iy, iw, ih) = para.image_rects[i];
                    (ix..ix + iw).contains(&lx) && (iy..iy + ih).contains(&py)
                });
                let focus = match image_idx {
                    Some(image_idx) => Focus::Image {
                        block: *block,
                        image_idx,
                    },
                    None => Focus::Paragraph(*block),
                };
                Some(hit(focus, lx, py, image_idx))
            }
            PageSliceKind::Table {
                block_idx: block,
                repeated_header_rows,
                rows,
            } => {
                let t = self.tables.get(block)?;
                // The row under the point and the point's height in the whole table: in a
                // repeated header row, as in the row itself.
                let mut head_top = 0;
                let in_head = repeated_header_rows.iter().find_map(|&r| {
                    head_top += t.row_hs[r];
                    (ly < head_top).then(|| (r, t.row_ys[r] + ly - (head_top - t.row_hs[r])))
                });
                let (row, ty) = in_head.or_else(|| {
                    let part = rows.iter().find(|r| {
                        let h = r.clip_y_end - r.clip_y_start;
                        (r.slice_y_offset..r.slice_y_offset + h).contains(&ly)
                    })?;
                    let y = t.row_ys[part.row_idx] + part.clip_y_start + ly - part.slice_y_offset;
                    Some((part.row_idx, y))
                })?;
                let f = t.footprints.iter().find(|f| {
                    (f.row_start..f.row_start + f.row_span).contains(&row)
                        && (t.edge(f.col_start)..t.edge(f.col_start + f.col_span)).contains(&lx)
                })?;
                let paras = t.cells.get(f.physical_row)?.get(f.physical_col)?;
                let para = paras
                    .partition_point(|p| p.y_offset_px <= ty)
                    .saturating_sub(1);
                let cell = paras.get(para)?;
                let focus = Focus::Cell {
                    block: *block,
                    row: f.physical_row,
                    col: f.physical_col,
                    para,
                };
                let x = lx - cell_para_x(t, cell, f);
                let y = cell
                    .lines(0)
                    .zip(cell.buffer.layout_runs())
                    .take_while(|((a, _), _)| *a <= ty)
                    .last()
                    .map_or(0, |((a, _), run)| {
                        run.line_top as i32 + (ty - a).min((run.line_height as i32 - 1).max(0))
                    });
                Some(hit(focus, x, y, None))
            }
        }
    }

    /// The header or footer painted at `(page_x, page_y)`, a point as [`Self::hit_test_body`]
    /// takes it: the section of its page, and which story of that section it is. `None`
    /// anywhere else, the empty margin around a story included.
    pub fn hit_test_header_footer(
        &self,
        page_x: i32,
        page_y: i32,
    ) -> Option<(usize, HeaderFooterKind, HeaderFooterSlot)> {
        let page = self.pages.get(self.page_at_y(page_y))?;
        let x = page_x - (self.max_page_w_px - page.width_px) / 2;
        let y = page_y - page.sheet_y_px;
        let stories = page.header.iter().chain(&page.footer);
        let story = stories.into_iter().find(|s| {
            let (left, top, w, h) = s.rect_px;
            (left..left + w).contains(&x) && (top..top + h).contains(&y)
        })?;
        Some((page.section_index, story.kind, story.slot))
    }

    /// Maps a [`PaginatedHit`] back to the UTF-8 byte offset inside the target editable
    /// [`ParaBlock`]'s text (accounting for page breaks and tracked revisions).
    pub fn hit_to_caret_offset(&self, hit: PaginatedHit, blocks: &[CanvasBlock]) -> Option<usize> {
        let (buffer, src, offsets) = match hit.focus {
            Focus::Paragraph(block) | Focus::Image { block, .. } => {
                let shaped = self.paras.get(&block)?;
                let CanvasBlock::Paragraph(src) = blocks.get(block)? else {
                    return None;
                };
                (&shaped.buffer, src, &shaped.offsets)
            }
            Focus::Cell {
                block,
                row,
                col,
                para,
            } => {
                let cell = self
                    .tables
                    .get(&block)?
                    .cells
                    .get(row)?
                    .get(col)?
                    .get(para)?;
                let CanvasBlock::Table(t) = blocks.get(block)? else {
                    return None;
                };
                let src = t.rows.get(row)?.cells.get(col)?.paras.get(para)?;
                (&cell.buffer, src, &cell.offsets)
            }
        };
        let (x, y) = hit_point(buffer, hit.local_x_px, hit.local_y_px);
        let mut x = x as f32;
        if matches!(hit.focus, Focus::Cell { .. }) {
            // The integer caret can fall just left of a fractional right-aligned run.
            let run = buffer
                .layout_runs()
                .find(|r| (r.line_top..r.line_top + r.line_height).contains(&(y as f32)))?;
            if let Some(g) = run.glyphs.first().filter(|_| !run.rtl) {
                x = x.max(g.x);
            }
        }
        let cursor = buffer.hit(x, y as f32)?;
        let text = src.text();
        let mut edited = offsets.edited(offset_of(buffer, cursor)).min(text.len());
        while edited > 0 && !text.is_char_boundary(edited) {
            edited -= 1;
        }
        Some(edited)
    }

    /// Where the caret at byte `caret_byte` of the paragraph `focus` edits is on the pages; for
    /// an image, where the image is.
    pub fn caret_in_pages(
        &self,
        focus: Focus,
        caret_byte: usize,
        _blocks: &[CanvasBlock],
    ) -> Option<PaginatedCaret> {
        let caret = |page: &PageSheet, x: i32, y: i32, height_px: i32| PaginatedCaret {
            page_index: page.page_index,
            sheet_x_px: x,
            sheet_y_px: y,
            height_px,
            doc_y_px: page.sheet_y_px + y,
        };
        let slices = || {
            let pages = self.pages.iter();
            pages.flat_map(|page| page.slices.iter().map(move |s| (page, s)))
        };
        let Focus::Cell {
            block,
            row,
            col,
            para,
        } = focus
        else {
            let block = focus.block();
            let shaped = self.paras.get(&block)?;
            let (x, y, h) = match focus {
                Focus::Image { image_idx, .. } => {
                    let (x, y, _, h) = *shaped.image_rects.get(image_idx)?;
                    (x, y, h)
                }
                _ => caret_rect(
                    &shaped.buffer,
                    &shaped.text,
                    shaped.offsets.shown(caret_byte),
                ),
            };
            return slices().find_map(|(page, s)| match &s.kind {
                PageSliceKind::Paragraph {
                    block_idx,
                    src_y_px,
                    ..
                } if *block_idx == block && (*src_y_px..src_y_px + s.h_px).contains(&y) => {
                    Some(caret(page, s.x_px + x, s.y_px + y - src_y_px, h))
                }
                _ => None,
            });
        };
        let t = self.tables.get(&block)?;
        let cell = t.cells.get(row)?.get(col)?.get(para)?;
        let text = buffer_text(&cell.buffer);
        let at = cell.offsets.shown(caret_byte);
        let (x, y, h) = caret_rect(&cell.buffer, &text, at);
        let own = |f: &&CellFootprint| (f.physical_row, f.physical_col) == (row, col);
        let f = t.footprints.iter().find(own)?;
        let x = x + cell_para_x(t, cell, f);
        let ty = cell.visual_y(y)?;
        if ty
            >= t.row_ys[f.row_start]
                + t.row_hs[f.row_start..f.row_start + f.row_span]
                    .iter()
                    .sum::<i32>()
        {
            return None;
        }
        let at_row = t.row_ys.partition_point(|&top| top <= ty).saturating_sub(1);
        let in_row = ty - t.row_ys.get(at_row)?;
        slices().find_map(|(page, s)| match &s.kind {
            PageSliceKind::Table {
                block_idx, rows, ..
            } if *block_idx == block => {
                let holds = |r: &&TableRowSlice| {
                    r.row_idx == at_row && (r.clip_y_start..r.clip_y_end).contains(&in_row)
                };
                let part = rows.iter().find(holds)?;
                let y = s.y_px + part.slice_y_offset + in_row - part.clip_y_start;
                Some(caret(page, s.x_px + x, y, h))
            }
            _ => None,
        })
    }
}

/// Left edge, relative to the table's, of the text of the cell paragraph `cell`, whose cell has
/// footprint `f`.
fn cell_para_x(t: &PaginatedTable, cell: &PaginatedCellPara, f: &CellFootprint) -> i32 {
    t.edge(f.col_start) + t.padding[f.physical_row][f.physical_col].0 + cell.left_indent_px
}

fn buffer_text(buffer: &Buffer) -> String {
    let mut text = String::new();
    for (i, line) in buffer.lines.iter().enumerate() {
        text.push_str(line.text());
        if i + 1 < buffer.lines.len() && line.ending() != cosmic_text::LineEnding::None {
            text.push_str(line.ending().as_str());
        }
    }
    text
}

fn caret_rect(buffer: &Buffer, text: &str, offset: usize) -> (i32, i32, i32) {
    cursor_rect(buffer, cursor_at(buffer, offset.min(text.len())))
}

/// Project a cumulative boundary to logical pixels.
fn q(y: f64) -> i32 {
    y.round() as i32
}

/// The byte of the text of `buffer` each of its visual lines starts at.
fn line_starts(buffer: &Buffer) -> Vec<usize> {
    let (mut starts, mut end) = (Vec::new(), 0);
    for line in &buffer.lines {
        starts.push(end);
        end += line_bytes(line);
    }
    let mut last_line = None;
    let runs = buffer.layout_runs().map(|run| {
        // A buffer line starts at its first byte; a wrapped part of it at its first glyph.
        let wrapped = last_line.replace(run.line_i) == Some(run.line_i);
        let first = run.glyphs.iter().map(|g| g.start).min();
        starts[run.line_i] + first.filter(|_| wrapped).unwrap_or(0)
    });
    runs.collect()
}

/// The visual lines of `buffer` with their byte ranges in its text.
fn line_metrics(
    buffer: &Buffer,
    metrics: &mut [VisualLineMetric],
    synthetic: impl Fn(usize) -> bool,
) -> Vec<ParaLineMetric> {
    let end = buffer.lines.iter().map(line_bytes).sum();
    let mut lines: Vec<ParaLineMetric> = Vec::new();
    let mut y = 0.;
    for (line_idx, (byte_start, metric)) in line_starts(buffer).into_iter().zip(metrics).enumerate()
    {
        if let Some(prev) = lines.last_mut() {
            prev.byte_end = byte_start;
        }
        if synthetic(byte_start) {
            metric.height_px = 0.;
        }
        metric.top_px = y as f32;
        let top = q(y);
        y += f64::from(metric.height_px);
        lines.push(ParaLineMetric {
            line_idx,
            x_offset_px: line_offset(buffer, line_idx),
            y_top_px: top,
            height_px: q(y) - top,
            byte_start,
            byte_end: end,
        });
    }
    lines
}

/// Byte offsets in the text of `p` of its inline page breaks, in order. They are as loaded, so
/// after an edit each is moved back onto the text.
fn break_offsets(p: &ParaBlock) -> Vec<usize> {
    let marks = page_marks(p).into_iter();
    marks
        .filter_map(|(at, text)| text.is_none().then_some(at))
        .collect()
}

/// The same with the results of its page fields among them; a break has no text.
fn page_marks(p: &ParaBlock) -> Vec<(usize, Option<&str>)> {
    let text = p.text();
    let on_text = |mut at: usize| {
        at = at.min(text.len());
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        at
    };
    let marks = p.inline_anchors.iter().filter_map(|a| {
        let text = match &a.kind {
            InlineAnchorKind::PageBreak => None,
            InlineAnchorKind::PageField { text, .. } => Some(text.as_str()),
            _ => return None,
        };
        Some((on_text(a.byte_offset), text))
    });
    let mut marks: Vec<_> = marks.collect();
    marks.sort_by_key(|m| m.0);
    marks
}

/// The mapping retained alongside a buffer after its temporary paragraph is dropped.
fn offsets(p: &ParaBlock) -> OffsetMap {
    p.markup
        .as_ref()
        .map_or_else(|| p.drawn.clone(), |m| m.offsets.clone())
}

fn copy_para(
    fonts: &mut FontSystem,
    src: &ParaBlock,
    markup: MarkupView,
    breaks: bool,
) -> ParaBlock {
    let mut p = ParaBlock::new(
        fonts,
        src.id,
        Vec::new(),
        src.align,
        src.heading_level,
        100.0,
    );
    p.spacing.clone_from(&src.spacing);
    p.indent.clone_from(&src.indent);
    p.list.clone_from(&src.list);
    p.cell_style.clone_from(&src.cell_style);
    p.set_props(&src.props());
    p.tab_px = src.tab_px;
    p.has_revisions = src.has_revisions;
    p.preedit = src.preedit;
    p.images.clone_from(&src.images);
    p.runs.clone_from(&src.runs);
    p.copy_para_format(src);
    let unedited = || src.runs == runs_from_segments(&src.revision_segments);
    if matches!(markup, MarkupView::Original | MarkupView::All) && src.has_revisions && unedited() {
        let shown = |seg: &InlineSegment| match seg {
            InlineSegment::PageBreak if breaks => InlineSegment::LineBreak,
            other => other.clone(),
        };
        p.revision_segments = src.revision_segments.iter().map(shown).collect();
        p.runs = runs_from_segments(&p.revision_segments);
        let texts = page_marks(src).into_iter().filter_map(|m| m.1);
        p.field_texts = texts.map(str::to_owned).collect();
    } else {
        let (mut feeds, mut added) = (0, 0);
        for (at, field) in page_marks(src) {
            if field.is_none() && !breaks {
                continue;
            }
            let (text, at) = (field.unwrap_or("\n"), at + feeds);
            let shown = at + added;
            let mut start = 0;
            let holds = |run: &&mut StyledRunInput| {
                start += run.text.len();
                shown <= start
            };
            match p.runs.iter_mut().find(holds) {
                Some(run) => run.text.insert_str(shown + run.text.len() - start, text),
                None => p.runs.push(StyledRunInput {
                    text: text.to_string(),
                    ..field.map(|_| src.empty_style.clone()).unwrap_or_default()
                }),
            }
            match field {
                Some(_) => {
                    p.drawn.drawn(at, shown, text.len());
                    added += text.len();
                }
                None => feeds += 1,
            }
        }
    }
    if !breaks {
        p.rebuild(fonts);
    }
    p
}

/// `src` shaped `width` px wide. Its images `floating` are floating drawings: they take no
/// room in the paragraph.
fn shape_para(
    fonts: &mut FontSystem,
    markup: MarkupView,
    src: &ParaBlock,
    width: i32,
    floating: &[usize],
    section: Option<&SectionSetup>,
    mut prefix: Option<(&mut PaginatedPara, usize)>,
) -> PaginatedPara {
    let mut p = copy_para(fonts, src, markup, true);
    if let Some(sec) = section {
        p.grid_pitch_twips = active_grid_pitch(sec.doc_grid.as_ref(), p.snap_to_grid);
    }
    let mut nth = 0;
    p.images.retain(|_| {
        nth += 1;
        !floating.contains(&(nth - 1))
    });
    if let Some((old, i)) = prefix.as_mut() {
        let b = &mut old.buffer;
        let at = old.lines[*i].byte_start;
        let cut = cursor_at(b, at);
        if cut.index > 0 {
            let keep = *i - b.layout_runs().take_while(|r| r.line_i < cut.line).count();
            let mut line = b.lines.remove(cut.line);
            let (size, w, wrap) = (b.metrics().font_size, b.size().0, b.wrap());
            let (ell, mono, tab) = (b.ellipsize(), b.monospace_width(), b.tab_width());
            let tail = super::layout::preserve_split_prefix_justify(&mut line, keep, |l| {
                l.layout(fonts, size, w, wrap, ell, mono, tab, b.hinting());
            })
            .unwrap();
            b.lines.splice(cut.line..cut.line, [line, tail]);
        }
        let rest = b.lines.split_off(cut.line + usize::from(cut.index > 0));
        let indent = p.indent.get_or_insert_default();
        (indent.first_line_twips, indent.hanging_twips) = (Some(0), None);
        if p.runs.iter().any(|r| r.text.contains('\t')) && p.revision_segments.is_empty() {
            p.runs = p.runs_in(at, old.text.len());
            p.rebuild(fonts);
        } else {
            p.revision_segments.clear();
            p.runs.retain(|r| !r.text.contains('\t'));
            p.editor.with_buffer_mut(|buf| {
                buf.set_metrics(b.metrics());
                buf.lines = rest;
                buf.set_size(None, None);
            });
        }
    } else {
        p.rebuild(fonts);
    }
    p.layout(fonts, 0, 0, width);
    p.project(fonts, markup);
    let mut offsets = offsets(&p);
    for at in break_offsets(src) {
        offsets.page_break(at);
    }
    let old_height = p.text_height();
    let mut buffer = take_buffer(&mut p);
    let mut visual_lines = p.visual_lines;
    if let Some((old, i)) = prefix {
        buffer.lines.splice(..0, old.buffer.lines.drain(..));
        visual_lines.splice(..0, old.visual_lines.drain(..i));
        offsets = std::mem::take(&mut old.offsets);
    }
    let text = buffer_text(&buffer);
    // Keep LF indices for editing. Only runs between page anchors and the
    // outer edges of the paragraph are synthetic.
    let split = section.is_some_and(|s| s.split_pg_break_and_para_mark);
    let anchor = |pos| offsets.breaks.binary_search(&pos).is_ok();
    let lines = line_metrics(&buffer, &mut visual_lines, |at| {
        (text.is_empty() && !p.images.is_empty())
            || ((at == 0 || anchor(at)) && anchor(at + 1))
            || (!split && at == text.len() && anchor(at))
    });
    let text_h_px = lines.last().map_or(0, |l| l.y_top_px + l.height_px);
    let shift = text_h_px - old_height;
    for image in &mut p.images {
        image.rect.1 += shift;
    }
    let (mut rects, mut inline, mut bottom) = (Vec::new(), p.images.iter(), text_h_px);
    for i in 0..src.images.len() {
        let own = match floating.contains(&i) {
            true => None,
            false => inline.next(),
        };
        let rect = own.map_or((0, bottom, 0, 0), |image| image.rect);
        bottom = rect.1 + rect.3;
        rects.push(rect);
    }
    PaginatedPara {
        offsets,
        text,
        shaped_width_px: width,
        left_indent_px: p.x_left,
        text_h_px,
        total_h_px: p.height + shift,
        image_rects: rects,
        lines,
        bare_breaks: Vec::new(),
        visual_lines,
        buffer,
    }
}

impl PageLayout {
    /// The page that shows each page field of the body, by the index of the field, in a layout
    /// without markup.
    pub(crate) fn field_pages(&self, blocks: &[CanvasBlock]) -> HashMap<usize, usize> {
        fn fields<'a>(
            p: &'a ParaBlock,
            offsets: &'a OffsetMap,
        ) -> impl Iterator<Item = (usize, usize)> + 'a {
            let indexes = p.inline_anchors.iter().filter_map(|a| match a.kind {
                InlineAnchorKind::PageField { index, .. } => Some(index),
                _ => None,
            });
            // Fields and page breaks side by side share an offset in the text, so each field is
            // found by its turn. The last character of the result says where it is.
            let shown = indexes.enumerate();
            shown.filter_map(|(nth, index)| Some((index, offsets.drawn_at(nth)?)))
        }
        let mut out = HashMap::new();
        for (nth, page) in self.pages.iter().enumerate() {
            for slice in &page.slices {
                match (&slice.kind, &blocks[slice.kind.block_idx()]) {
                    (
                        PageSliceKind::Paragraph {
                            block_idx,
                            line_start,
                            line_end,
                            ..
                        },
                        CanvasBlock::Paragraph(p),
                    ) => {
                        let para = &self.paras[block_idx];
                        for (index, at) in fields(p, &para.offsets) {
                            let line = para.lines.iter().rposition(|l| l.byte_start <= at);
                            if (*line_start..*line_end).contains(&line.unwrap_or(0)) {
                                out.entry(index).or_insert(nth);
                            }
                        }
                    }
                    (
                        PageSliceKind::Table {
                            block_idx,
                            repeated_header_rows,
                            rows,
                        },
                        CanvasBlock::Table(src),
                    ) => {
                        let t = &self.tables[block_idx];
                        for (from, to, _) in t.content_bands(repeated_header_rows, rows) {
                            t.visit_band(src, (0, 0), from..to, &mut |p, para, _, y, clip| {
                                for (index, at) in fields(p, &para.offsets) {
                                    let cursor = cursor_at(&para.buffer, at);
                                    let line = cursor_rect(&para.buffer, cursor).1;
                                    let top =
                                        para.visual_y(line).map(|at| y - para.y_offset_px + at);
                                    if top.is_some_and(|top| clip.contains(&top)) {
                                        out.entry(index).or_insert(nth);
                                    }
                                }
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        out
    }

    /// Re-shapes one body paragraph in place when its text changed without changing its height,
    /// line count, indent or inline break geometry. Returns `true` when existing page breaks
    /// stay exact; `false` so the caller falls back to full [`paginate`].
    pub fn try_update_para(
        &mut self,
        fonts: &mut FontSystem,
        block_idx: usize,
        src: &ParaBlock,
        markup: MarkupView,
    ) -> bool {
        if self.markup != markup || !src.images.is_empty() || !break_offsets(src).is_empty() {
            return false;
        }
        let Some(old) = self.paras.get(&block_idx) else {
            return false;
        };
        let mut found = 0usize;
        for sheet in &self.pages {
            for slice in &sheet.slices {
                if matches!(
                    slice.kind,
                    PageSliceKind::Paragraph { block_idx: b, .. } if b == block_idx
                ) {
                    let boxes = !sheet.equations.is_empty() || !sheet.charts.is_empty();
                    if !sheet.floats.is_empty() || boxes {
                        return false;
                    }
                    found += 1;
                }
            }
        }
        if found != 1 {
            return false;
        }
        let fresh = shape_para(fonts, markup, src, old.shaped_width_px, &[], None, None);
        if fresh.total_h_px != old.total_h_px
            || fresh.text_h_px != old.text_h_px
            || fresh.left_indent_px != old.left_indent_px
            || fresh.lines.len() != old.lines.len()
            || fresh
                .lines
                .iter()
                .zip(&old.lines)
                .any(|(a, b)| (a.byte_start, a.x_offset_px) != (b.byte_start, b.x_offset_px))
            || !old.offsets.breaks.is_empty()
            || fresh
                .visual_lines
                .iter()
                .zip(&old.visual_lines)
                .any(|(a, b)| {
                    (a.top_px, a.height_px, a.baseline_px) != (b.top_px, b.height_px, b.baseline_px)
                })
        {
            return false;
        }
        for page in &mut self.pages {
            if let Some(slice) = page.slices.iter().find(
                |s| matches!(s.kind, PageSliceKind::Paragraph{block_idx:b,..} if b==block_idx),
            ) {
                for label in &mut page.line_labels {
                    if let Some((_, i)) = label.source.filter(|&(b, _)| b == block_idx) {
                        label.y = slice.y_px + fresh.lines[i].y_top_px;
                    }
                }
            }
        }
        self.paras.insert(block_idx, fresh);
        true
    }

    /// As [`Self::try_update_para`] for paragraph `para` of cell `(row, col)` of body table
    /// `block_idx`, `src`: re-shapes it in place when its height, indent and line metrics stay
    /// the same, so the rows and the page breaks do. Returns `false` for full [`paginate`].
    pub fn try_update_cell(
        &mut self,
        fonts: &mut FontSystem,
        block_idx: usize,
        src: &TableBlock,
        (row, col, para): (usize, usize, usize),
        markup: MarkupView,
    ) -> bool {
        let Some(cell) = src.rows.get(row).and_then(|r| r.cells.get(col)) else {
            return false;
        };
        let Some(p) = cell.paras.get(para) else {
            return false;
        };
        // An autofit table sizes its columns to the text of a cell that does not wrap.
        if self.markup != markup
            || !src.rows[row].visible(markup)
            || !p.images.is_empty()
            || !break_offsets(p).is_empty()
            || !(src.format.layout_fixed || !cell.format.no_wrap)
        {
            return false;
        }
        let Some(table) = self.tables.get_mut(&block_idx) else {
            return false;
        };
        let master = table.footprints.iter();
        let Some(f) = master
            .copied()
            .find(|f| (f.physical_row, f.physical_col) == (row, col))
        else {
            return false;
        };
        let x = table.edge(f.col_start);
        let w = table.edge(f.col_start + f.col_span) - x;
        let Some(&(l, r)) = table.padding.get(row).and_then(|c| c.get(col)) else {
            return false;
        };
        let old = table.cells.get_mut(row).and_then(|c| c.get_mut(col));
        let Some(old) = old.and_then(|c| c.get_mut(para)) else {
            return false;
        };
        if old.visible_lines != (0..old.visual_lines.len()) || !old.charts.is_empty() {
            return false;
        }
        let mut copy = copy_para(fonts, p, markup, false);
        let style = &cell.resolved_style;
        let at = (x + l, (w - l - r).max(1));
        super::table::layout_cell_para(fonts, &mut copy, style, at, markup, &HashMap::new());
        let left_indent_px = copy.x_left - (x + l);
        let offsets = offsets(&copy);
        let buffer = take_buffer(&mut copy);
        let metric = |m: &VisualLineMetric| (m.top_px, m.height_px, m.baseline_px);
        if copy.height != old.height_px
            || left_indent_px != old.left_indent_px
            || !copy
                .visual_lines
                .iter()
                .map(metric)
                .eq(old.visual_lines.iter().map(metric))
        {
            return false;
        }
        *old = PaginatedCellPara {
            offsets,
            buffer,
            visible_lines: 0..copy.visual_lines.len(),
            visual_lines: copy.visual_lines,
            y_offset_px: old.y_offset_px,
            height_px: copy.height,
            left_indent_px,
            image_rects: Vec::new(),
            charts: Vec::new(),
        };
        true
    }
}

/// The shaped text of `p`: its tracked-change layout when it has one.
fn take_buffer(p: &mut ParaBlock) -> Buffer {
    match p.markup.take() {
        Some(markup) => {
            p.visual_lines = markup.visual_lines;
            markup.buffer
        }
        None => p.editor.with_buffer(Clone::clone),
    }
}

/// Whether image `i` of `p` is one of the floating drawings `anchors`, which takes no room in
/// its paragraph.
fn floats(anchors: &[FloatingAnchor], p: &ParaBlock, i: usize) -> bool {
    let (path, drawing) = (p.orig_path.as_deref(), p.images[i].drawing_index);
    let own = |a: &FloatingAnchor| Some(a.anchor_path.as_str()) == path;
    anchors.iter().any(|a| own(a) && a.drawing_index == drawing)
}

/// A copy of `t`, the tables nested in it too, that a page width can lay out. The floating
/// drawings `anchors` are not among the images of its cells.
fn copy_table(
    fonts: &mut FontSystem,
    t: &TableBlock,
    markup: MarkupView,
    anchors: &[FloatingAnchor],
) -> TableBlock {
    let mut rows = Vec::with_capacity(t.rows.len());
    for row in &t.rows {
        let mut cells = Vec::with_capacity(row.cells.len());
        for cell in &row.cells {
            let paras = cell.paras.iter().map(|p| {
                let (mut copy, mut nth) = (copy_para(fonts, p, markup, false), 0);
                copy.images.retain(|_| {
                    nth += 1;
                    !floats(anchors, p, nth - 1)
                });
                // The charts of the document are found by it.
                copy.orig_path.clone_from(&p.orig_path);
                copy
            });
            let paras = paras.collect();
            let nested = cell.nested_tables.iter();
            let nested = nested.map(|n| copy_table(fonts, n, markup, anchors));
            cells.push(TableCellBlock {
                format: cell.format.clone(),
                id: cell.id,
                grid_span: cell.grid_span,
                v_merge: cell.v_merge,
                shading: None,
                v_align: cell.v_align,
                borders: None,
                resolved_style: cell.resolved_style.clone(),
                paras,
                nested_tables: nested.collect(),
                order: cell.order.clone(),
            });
        }
        rows.push(TableRowBlock {
            id: row.id,
            inserted: row.inserted,
            height: row.height,
            grid_before: row.grid_before,
            tbl_header: row.tbl_header,
            cant_split: row.cant_split,
            deleted: row.deleted,
            cells,
        });
    }
    TableBlock {
        format: t.format.clone(),
        id: t.id,
        orig_path: None,
        grid_cols_dxa: t.grid_cols_dxa.clone(),
        width: t.width,
        col_ids: t.col_ids.clone(),
        rows,
        has_merged_cells: t.has_merged_cells,
        borders: None,
        footprints: Vec::new(),
        y_top: 0,
        height: 0,
        col_xs: Vec::new(),
        col_ws: Vec::new(),
        row_ys: Vec::new(),
        row_hs: Vec::new(),
    }
}

/// A copy of `blocks` that the pages lay out and print without markup as they do `blocks`,
/// for an export that changes what it prints and leaves the document as it is.
pub fn export_copy(fonts: &mut FontSystem, blocks: &[CanvasBlock]) -> Vec<CanvasBlock> {
    // What printing reads of a paragraph and `copy_para` leaves out.
    fn para(p: &mut ParaBlock, src: &ParaBlock) {
        p.orig_path.clone_from(&src.orig_path);
        p.bookmarks.clone_from(&src.bookmarks);
        p.inline_anchors.clone_from(&src.inline_anchors);
        p.revision_segments.clone_from(&src.revision_segments);
        (p.page_break_before, p.flow, p.join) = (src.page_break_before, src.flow, src.join);
    }
    // The same of a table and `copy_table`.
    fn table(t: &mut TableBlock, src: &TableBlock) {
        t.orig_path.clone_from(&src.orig_path);
        t.borders.clone_from(&src.borders);
        let cells = t.rows.iter_mut().flat_map(|row| &mut row.cells);
        for (cell, src) in cells.zip(src.rows.iter().flat_map(|row| &row.cells)) {
            cell.shading.clone_from(&src.shading);
            cell.borders.clone_from(&src.borders);
            let paras = cell.paras.iter_mut().zip(&src.paras);
            paras.for_each(|(p, src)| para(p, src));
            let nested = cell.nested_tables.iter_mut().zip(&src.nested_tables);
            nested.for_each(|(t, src)| table(t, src));
        }
    }
    let copy = |block: &CanvasBlock| match block {
        CanvasBlock::Paragraph(src) => {
            let mut p = copy_para(fonts, src, MarkupView::NoMarkup, false);
            para(&mut p, src);
            CanvasBlock::Paragraph(p)
        }
        CanvasBlock::Table(src) => {
            let mut t = copy_table(fonts, src, MarkupView::NoMarkup, &[]);
            table(&mut t, src);
            CanvasBlock::Table(t)
        }
    };
    blocks.iter().map(copy).collect()
}

fn shape_table(
    fonts: &mut FontSystem,
    t: &TableBlock,
    width: i32,
    markup: MarkupView,
    (anchors, charts): (&[FloatingAnchor], &ObjectSources),
) -> PaginatedTable {
    let mut copy = copy_table(fonts, t, markup, anchors);
    copy.layout_with_objects(fonts, width as f32, width, 0, markup, charts);
    shaped_table(copy, t, 0, anchors)
}

/// What the pages need of `copy`, the laid-out copy of `src` with its left edge at `left`.
fn shaped_table(
    mut copy: TableBlock,
    src: &TableBlock,
    left: i32,
    anchors: &[FloatingAnchor],
) -> PaginatedTable {
    let mut cells = Vec::with_capacity(copy.rows.len());
    let mut nested_tables = Vec::with_capacity(copy.rows.len());
    for r in 0..copy.rows.len() {
        let mut row_cells = Vec::with_capacity(copy.rows[r].cells.len());
        let mut row_nested = Vec::with_capacity(copy.rows[r].cells.len());
        for c in 0..copy.rows[r].cells.len() {
            let (top, text_left) = (
                copy.y_top,
                left + copy.cell_span(r, c).0 + copy.rows[r].cells[c].padding(&copy.format).0,
            );
            let (cell, src) = (&mut copy.rows[r].cells[c], &src.rows[r].cells[c]);
            let shaped_para = |(p, src): (&mut ParaBlock, &ParaBlock)| {
                // One rect for each image of the paragraph, as the painters count them.
                let mut inline = p.images.iter();
                let mut rect = |i: usize| match floats(anchors, src, i) {
                    true => None,
                    false => inline.next().map(|image| image.rect),
                };
                let rects = (0..src.images.len())
                    .map(|i| rect(i).unwrap_or_default())
                    .collect();
                let offsets = offsets(p);
                let buffer = take_buffer(p);
                PaginatedCellPara {
                    offsets,
                    visible_lines: 0..p.visual_lines.len(),
                    visual_lines: std::mem::take(&mut p.visual_lines),
                    y_offset_px: p.y_top - top,
                    height_px: p.height,
                    left_indent_px: p.x_left - text_left,
                    image_rects: rects,
                    charts: std::mem::take(&mut p.web_objects),
                    buffer,
                }
            };
            let paras = cell.paras.iter_mut().zip(&src.paras);
            row_cells.push(paras.map(shaped_para).collect());
            let nested = std::mem::take(&mut cell.nested_tables).into_iter();
            let nested = nested.zip(&src.nested_tables);
            let shaped =
                nested.map(|(n, src)| (n.y_top - top, shaped_table(n, src, text_left, anchors)));
            row_nested.push(shaped.collect());
        }
        cells.push(row_cells);
        nested_tables.push(row_nested);
    }
    let mut table = PaginatedTable {
        cells,
        nested_tables,
        padding: copy
            .rows
            .iter()
            .map(|r| {
                r.cells
                    .iter()
                    .map(|c| {
                        let (l, _, r, _) = c.padding(&copy.format);
                        (l, r)
                    })
                    .collect()
            })
            .collect(),
        col_xs: copy.col_xs,
        col_ws: copy.col_ws,
        row_ys: copy.row_ys,
        row_hs: copy.row_hs,
        total_h_px: copy.height,
        footprints: copy.footprints,
    };
    table.clamp_exact(src);
    table
}

/// A cell grows only at the last flexible row of its footprint.
fn flexible(t: &PaginatedTable, src: &TableBlock, f: &CellFootprint) -> Option<usize> {
    (f.row_start..f.row_start + f.row_span).rev().find(|&r| {
        t.row_hs[r] > 0
            && !src.rows[r]
                .height
                .is_some_and(|h| h.rule == bitefoundry_docx::RowHeightRule::Exact)
    })
}

impl PaginatedTable {
    fn bottom(&self, end: usize) -> i32 {
        self.row_ys.get(end).copied().unwrap_or(self.total_h_px - 1)
    }

    fn clamp_exact(&mut self, src: &TableBlock) {
        for f in &self.footprints {
            if flexible(self, src, f).is_some() {
                continue;
            }
            let (r, c) = (f.physical_row, f.physical_col);
            let (_, t, _, b) = src.rows[r].cells[c].padding(&src.format);
            let top = self.row_ys[r] + t;
            let bottom = self.bottom(r + f.row_span) - b;
            let paras = &mut self.cells[r][c];
            let mut metrics: Vec<_> = paras
                .iter()
                .flat_map(|p| {
                    p.visual_lines.iter().map(|m| VisualLineMetric {
                        top_px: m.top_px + p.y_offset_px as f32,
                        ..*m
                    })
                })
                .collect();
            let visible =
                super::layout::clamp_exact_row_baselines(&mut metrics, top as f32, bottom as f32);
            let mut shown = metrics.into_iter().take(visible.end);
            for p in paras {
                p.visible_lines.end = shown.len().min(p.visual_lines.len());
                for (m, adjusted) in p.visual_lines.iter_mut().zip(&mut shown) {
                    m.baseline_px = adjusted.baseline_px;
                }
            }
        }
    }

    /// Make a common boundary in staggered cells without reshaping their justified lines.
    fn stagger(&mut self, src: &TableBlock, cut: i32, capacity: i32) {
        let mut growth = vec![0; self.row_hs.len()];
        for f in &self.footprints {
            let (r, c) = (f.physical_row, f.physical_col);
            let bottom = self.bottom(r + f.row_span);
            if !(self.row_ys[r] < cut && cut < bottom) {
                continue;
            }
            let cell = &src.rows[r].cells[c];
            let (mut shift, mut end) = (0, 0);
            for child in cell.stack() {
                match child {
                    CellChild::Para(i) => {
                        let p = &mut self.cells[r][c][i];
                        p.y_offset_px += shift;
                        let y = cut - p.y_offset_px;
                        let crosses = |&(a, b): &(i32, i32)| a < y && y < b;
                        let line = p
                            .protected_lines(p.y_offset_px)
                            .enumerate()
                            .find(|(_, unit)| crosses(unit));
                        let mut delta = 0;
                        if let Some((idx, (a, _))) = line {
                            delta = y - a;
                            for m in &mut p.visual_lines[idx..] {
                                m.top_px += delta as f32;
                            }
                        }
                        let charts = p.charts.iter_mut().map(|c| &mut c.rect);
                        for (_, top, w, h) in p.image_rects.iter_mut().chain(charts) {
                            if *w > 0 && *h <= capacity && crosses(&(*top, *top + *h)) {
                                delta = delta.max(y - *top);
                            }
                            *top += delta;
                        }
                        shift += delta;
                        p.height_px += delta;
                        end = p.y_offset_px + p.height_px;
                    }
                    CellChild::Table(i) => {
                        let (y, nested) = &mut self.nested_tables[r][c][i];
                        *y += shift;
                        let old = nested.total_h_px;
                        if *y < cut && cut < *y + old {
                            nested.stagger(&cell.nested_tables[i], cut - *y, capacity);
                        }
                        shift += nested.total_h_px - old;
                        end = *y + nested.total_h_px;
                    }
                }
            }
            if let Some(i) = flexible(self, src, f) {
                growth[i] = growth[i].max(end + cell.padding(&src.format).3 - bottom);
            }
        }
        let mut dy = 0;
        for (r, extra) in growth.into_iter().enumerate() {
            self.row_ys[r] += dy;
            self.row_hs[r] += extra;
            for p in self.cells[r].iter_mut().flatten() {
                p.y_offset_px += dy;
            }
            for (y, _) in self.nested_tables[r].iter_mut().flatten() {
                *y += dy;
            }
            dy += extra;
        }
        self.total_h_px += dy;
        self.clamp_exact(src);
    }
}

#[derive(Default)]
struct TableBreaks<'a> {
    capacity: i32,
    units: Vec<(i32, i32)>,
    ties: Vec<(i32, i32)>,
    tall: Vec<usize>,
    edges: Vec<i32>,
    notes: Vec<(i32, &'a InlineAnchorKind)>,
}

impl<'a> TableBreaks<'a> {
    fn new(t: &PaginatedTable, src: &'a TableBlock, capacity: i32) -> Self {
        let mut plan = Self {
            capacity,
            ..Default::default()
        };
        plan.collect(t, src, 0, t.total_h_px - 1);
        plan.safe();
        plan
    }

    fn collect(&mut self, t: &PaginatedTable, src: &'a TableBlock, y: i32, clip: i32) {
        let mut masters = t.footprints.iter().peekable();
        let (mut group, mut end, mut start) = (y, 0, self.units.len());
        let mut previous = Vec::new();
        let mut header = true;
        for (r, row) in src.rows.iter().enumerate() {
            let (top, bottom) = (y + t.row_ys[r], (y + t.bottom(r + 1)).min(clip));
            if top >= clip {
                break;
            }
            let first = self.units.len();
            end = end.max(r + 1);
            let mut next = Vec::new();
            while let Some(f) = masters.next_if(|f| f.row_start == r) {
                end = end.max(r + f.row_span);
                // Only fixed-height cells clip their ink at the cell edge. In a flexible
                // row the ink can straddle a candidate physical row boundary.
                let (lo, limit) = if flexible(t, src, f).is_some() {
                    (y, clip)
                } else {
                    (top, (y + t.bottom(r + f.row_span)).min(clip))
                };
                let c = f.physical_col;
                let cell = &row.cells[c];
                let mut keep = None;
                for child in cell.stack() {
                    let from = self.units.len();
                    match child {
                        CellChild::Para(i) => {
                            let (p, source) = (&t.cells[r][c][i], &cell.paras[i]);
                            self.units.extend(p.protected_lines(-y));
                            for image in p.image_spans(-y) {
                                if image.1 - image.0 > self.capacity {
                                    self.tall.push(self.units.len());
                                }
                                self.units.push(image);
                            }
                            for a in &source.inline_anchors {
                                if !matches!(
                                    a.kind,
                                    InlineAnchorKind::NoteRef {
                                        kind: NoteKind::Footnote,
                                        ..
                                    }
                                ) {
                                    continue;
                                }
                                let cursor = cursor_at(&p.buffer, p.offsets.shown(a.byte_offset));
                                if let Some(at) = p
                                    .visual_y(cursor_rect(&p.buffer, cursor).1)
                                    .filter(|at| y + at < limit)
                                {
                                    self.notes.push((y + at, &a.kind));
                                }
                            }
                        }
                        CellChild::Table(i) => {
                            let (dy, nested) = &t.nested_tables[r][c][i];
                            self.collect(nested, &cell.nested_tables[i], y + dy, limit);
                        }
                    }
                    let units = &mut self.units[from..];
                    for (a, b) in &mut *units {
                        *a = (*a).clamp(lo, limit);
                        *b = (*b).min(limit);
                    }
                    if let (Some(&(a, b)), Some(&(last, z))) = (units.first(), units.last()) {
                        if let Some(prev) = keep.take() {
                            self.ties.push((prev, b));
                        }
                        if let CellChild::Para(i) = child {
                            let flow = cell.paras[i].flow;
                            if flow.keep_lines {
                                self.ties.push((a, z));
                            }
                            if flow.keep_next {
                                keep = Some(last);
                            }
                        }
                    }
                }
                next.extend(keep);
            }
            if top == bottom {
                continue;
            }
            if let Some(b) = self.units[first..].iter().map(|u| u.1).min() {
                self.ties.extend(previous.drain(..).map(|a| (a, b)));
            }
            previous.extend(next);
            header &= row.tbl_header;
            if header {
                self.ties.push((y, bottom));
            }
            if row.cant_split {
                self.ties.push((top, bottom));
            }
            self.edges.push(bottom);
            if r + 1 < end && bottom < clip {
                self.ties.push((bottom - 1, bottom + 1));
                continue;
            }
            let units = &self.units[start..];
            if group < top {
                self.ties.push((group, bottom));
            }
            // Keep outer padding with the first and last content of this row or merge.
            if let Some(a) = units.iter().map(|u| u.0).min() {
                self.ties.push((group, (a + 1).min(bottom)));
            }
            if let Some(b) = units.iter().map(|u| u.1).max() {
                self.ties.push((b - 1, bottom));
            }
            (group, start) = (bottom, self.units.len());
        }
    }

    /// Sweep candidate endpoints. Touching intervals leave a legal cut between them.
    fn safe(&mut self) {
        self.edges
            .extend(self.units.iter().flat_map(|&(a, b)| [a, b]));
        self.edges.sort_unstable();
        self.ties.retain(|&(a, b)| b - a <= self.capacity);
        for (i, &unit) in self.units.iter().enumerate() {
            if self.tall.binary_search(&i).is_err() {
                self.ties.push(unit);
            }
        }
        self.ties.sort_unstable();
        let mut spans = self.ties.iter().peekable();
        let mut end = 0;
        self.edges.retain(|&y| {
            while let Some(&(_, b)) = spans.next_if(|&&(a, _)| a < y) {
                end = end.max(b);
            }
            y >= end
        });
    }
}

#[test]
fn exact_cell_baseline_clamps_the_complete_ink_to_fifteen_points() {
    use super::layout::CanvasDoc;
    use bitefoundry_docx::{ParagraphSpacing, RowHeight, RowHeightRule};

    let source = DocxDocument::create_blank().unwrap();
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &source, 600.);
    doc.insert_table(0, 1, 1);
    let CanvasBlock::Table(t) = &mut doc.blocks[0] else {
        unreachable!()
    };
    for text in ["Ag", "한글"] {
        let p = &mut t.rows[0].cells[0].paras[0];
        p.runs = vec![StyledRunInput {
            text: text.into(),
            font_size_half_pt: Some(20),
            ..Default::default()
        }];
        p.spacing = Some(ParagraphSpacing {
            line: Some(600),
            line_rule: Some("exact".into()),
            ..Default::default()
        });
        t.rows[0].height = None;
        let auto = shape_table(
            &mut doc.fonts,
            t,
            600,
            MarkupView::NoMarkup,
            (&[], &HashMap::new()),
        );
        let preferred = auto.cells[0][0][0].visual_lines[0];
        t.rows[0].height = Some(RowHeight {
            val_twips: 300,
            rule: RowHeightRule::Exact,
        });
        let fixed = shape_table(
            &mut doc.fonts,
            t,
            600,
            MarkupView::NoMarkup,
            (&[], &HashMap::new()),
        );
        let p = &fixed.cells[0][0][0];
        assert_eq!(p.visible_lines, 0..1);
        let m = p.visual_lines[0];
        assert_eq!(
            m.baseline_px,
            preferred
                .baseline_px
                .clamp(-m.ink_top_px, 20. - m.ink_bottom_px)
        );
        assert!(m.baseline_px + m.ink_top_px >= 0. && m.baseline_px + m.ink_bottom_px <= 20.);
    }
}

/// Text width of the first section's page.
pub(super) fn first_text_px(docx: &DocxDocument) -> i32 {
    Geom::of(docx.sections().first().unwrap_or(&SectionSetup::default())).content_w
}

pub(super) fn story_para(
    fonts: &mut FontSystem,
    runs: Vec<StyledRunInput>,
    align: ParagraphAlign,
    width: i32,
) -> ResolvedStoryPara {
    let mut p = ParaBlock::new(fonts, BlockId(0), runs, align, None, width as f32);
    resolve_story_para(fonts, &mut p, width)
}

fn resolve_story_para(fonts: &mut FontSystem, p: &mut ParaBlock, width: i32) -> ResolvedStoryPara {
    p.layout(fonts, 0, 0, width);
    p.layout_cell_images();
    let first = p.first_line_offset() + p.x_left;
    let mut buffer = take_buffer(p);
    buffer.lines[0].set_metadata(first as usize);
    for image in &mut p.images {
        image.rect.0 += p.x_left;
    }
    ResolvedStoryPara {
        align: p.align,
        runs: std::mem::take(&mut p.runs),
        visual_lines: std::mem::take(&mut p.visual_lines),
        buffer,
        y_offset_px: 0,
        height_px: p.height,
        images: std::mem::take(&mut p.images),
    }
}

/// The media parts read during one pagination, by part path; `None` for one that is missing.
type ImageCache = HashMap<String, Option<CachedImagePayload>>;

/// The runs of story paragraph `p` after `runs`, each page field as the text `field` gives
/// it, and with `media` its inline images, read from the part of the story.
fn story_content(
    p: &ParagraphData,
    mut runs: Vec<StyledRunInput>,
    field: &dyn Fn(PageFieldKind) -> String,
    media: &mut Option<(&DocxDocument, &mut ImageCache)>,
) -> (Vec<StyledRunInput>, Vec<ImageItem>) {
    let mut images = Vec::new();
    for seg in &p.segments {
        match (seg, &mut *media) {
            (InlineSegment::PageField { field: kind }, _) => {
                let style = runs.last().cloned().unwrap_or_default();
                let text = field(*kind);
                runs.push(StyledRunInput { text, ..style });
            }
            (
                InlineSegment::Image {
                    drawing_index,
                    part_path,
                    name,
                    width_emu,
                    height_emu,
                    ..
                },
                Some((docx, cache)),
            ) => {
                let payload = part_path.as_deref().and_then(|path| {
                    let read = || {
                        let bytes = docx.read_part_bytes(path).ok()?;
                        Some(CachedImagePayload::new(path, bytes))
                    };
                    cache.entry(path.to_string()).or_insert_with(read).as_ref()
                });
                let size = (*width_emu, *height_emu);
                images.push(ImageItem::from_cached_payload(
                    BlockId(0),
                    *drawing_index,
                    name.clone(),
                    size,
                    payload,
                ));
            }
            (other, _) => runs.extend(runs_from_segments(std::slice::from_ref(other))),
        }
    }
    normalize_runs(&mut runs);
    (runs, images)
}

fn story_block_para(
    fonts: &mut FontSystem,
    p: &ParagraphData,
    field: &dyn Fn(PageFieldKind) -> String,
    (docx, cache): (&DocxDocument, &mut ImageCache),
) -> ParaBlock {
    let (runs, images) = story_content(p, Vec::new(), field, &mut Some((docx, cache)));
    let mut para = ParaBlock::new(fonts, BlockId(0), runs, p.align, None, 100.);
    para.indent.clone_from(&p.indent);
    para.spacing.clone_from(&p.spacing);
    para.tabs.clone_from(&p.tabs);
    para.tab_px = docx.default_tab_stop_twips() as f32 / 15.;
    para.borders.clone_from(&p.borders);
    para.shading.clone_from(&p.shading);
    para.style_id.clone_from(&p.style);
    para.contextual_spacing = p.contextual_spacing;
    (para.before_lines, para.after_lines) = (p.before_lines, p.after_lines);
    para.look = StyleLook::File;
    para.list = p.list.as_ref().map(Into::into);
    para.images = images;
    if let Some(m) = p.para_mark_style.as_ref().filter(|_| para.runs.is_empty()) {
        let style = &mut para.empty_style;
        style.font.clone_from(&m.font);
        style.east_asia_font.clone_from(&m.east_asia_font);
        style.font_size_half_pt = m.size_half_pt;
        (style.bold, style.italic) = (m.bold, m.italic);
        style.color.clone_from(&m.color);
        para.rebuild(fonts);
    }
    para
}

/// The block that draws table `data` of a header or footer, the tables nested in it too:
/// what the file gives its rows and cells, with the page fields of every cell paragraph as the
/// text `field` gives them and its inline images read from the part of the story.
fn build_story_table(
    fonts: &mut FontSystem,
    docx: &DocxDocument,
    cache: &mut ImageCache,
    story: &HeaderFooterRef,
    data: &TableData,
    field: &dyn Fn(PageFieldKind) -> String,
) -> TableBlock {
    let formats = &story.table_formats;
    let (cols, source, grid) = super::table::display_grid(data);
    let format = formats.get(&data.path).cloned().unwrap_or_default();
    let mut rows = Vec::with_capacity(source.len());
    for (r, row) in source.iter().enumerate() {
        let row_format = format.rows.get(r);
        let mut cells = Vec::with_capacity(row.cells.len());
        for (c, cell) in row.cells.iter().enumerate() {
            let (mut paras, mut nested_tables, mut order) = (Vec::new(), Vec::new(), Vec::new());
            for block in &cell.blocks {
                match block {
                    BodyBlock::Paragraph(p) => {
                        let para = story_block_para(fonts, p, field, (docx, cache));
                        order.push(CellChild::Para(paras.len()));
                        paras.push(para);
                    }
                    BodyBlock::Table(t) => {
                        order.push(CellChild::Table(nested_tables.len()));
                        nested_tables.push(build_story_table(fonts, docx, cache, story, t, field));
                    }
                }
            }
            if paras.is_empty() {
                let align = ParagraphAlign::Left;
                paras.push(ParaBlock::new(
                    fonts,
                    BlockId(0),
                    Vec::new(),
                    align,
                    None,
                    100.0,
                ));
            }
            let format = row_format.and_then(|f| f.cells.get(c)).cloned();
            cells.push(TableCellBlock {
                format: format.unwrap_or_default(),
                id: BlockId(0),
                grid_span: cell.grid_span,
                v_merge: cell.v_merge,
                shading: cell.shading.clone(),
                v_align: cell.v_align,
                borders: cell.borders.clone(),
                resolved_style: cell.resolved_style.as_deref().cloned(),
                paras,
                nested_tables,
                order,
            });
        }
        rows.push(TableRowBlock {
            id: BlockId(0),
            inserted: false,
            height: row_format.and_then(|f| f.height),
            grid_before: row.grid_before,
            tbl_header: row.tbl_header,
            cant_split: row.cant_split,
            deleted: row.deleted,
            cells,
        });
    }
    TableBlock {
        format: format.into(),
        id: BlockId(0),
        orig_path: None,
        grid_cols_dxa: grid.to_vec(),
        width: data.width,
        col_ids: vec![BlockId(0); cols],
        rows,
        has_merged_cells: false,
        borders: data.borders.clone(),
        footprints: Vec::new(),
        y_top: 0,
        height: 0,
        col_xs: Vec::new(),
        col_ws: Vec::new(),
        row_ys: Vec::new(),
        row_hs: Vec::new(),
    }
}

/// The paragraphs and tables `blocks` of a header or footer in the order the file has them,
/// shaped `width` px wide and stacked.
fn story_blocks(
    fonts: &mut FontSystem,
    story: &HeaderFooterRef,
    sec: &SectionSetup,
    width: i32,
    field: &dyn Fn(PageFieldKind) -> String,
    (docx, cache): (&DocxDocument, &mut ImageCache),
) -> Vec<StoryBlock> {
    let (mut out, mut y, mut prev) = (Vec::new(), 0., None);
    for block in &story.blocks {
        match block {
            BodyBlock::Paragraph(p) => {
                let mut src = story_block_para(fonts, p, field, (docx, cache));
                let mut para = resolve_story_para(fonts, &mut src, width);
                y += Flow::paragraph_gap(sec, prev.as_ref(), Some(&src));
                para.y_offset_px = q(y);
                y += f64::from(para.height_px);
                prev = Some(src);
                out.push(StoryBlock::Paragraph(para));
            }
            BodyBlock::Table(data) => {
                y += Flow::paragraph_gap(sec, prev.take().as_ref(), None);
                let source = build_story_table(fonts, docx, cache, story, data, field);
                let shaped = shape_table(
                    fonts,
                    &source,
                    width,
                    MarkupView::NoMarkup,
                    (&[], &HashMap::new()),
                );
                let y_offset_px = q(y);
                y += f64::from(shaped.total_h_px);
                out.push(StoryBlock::Table {
                    y_offset_px,
                    shaped,
                    source,
                });
            }
        }
    }
    if let Some(StoryBlock::Paragraph(last)) = out.last_mut() {
        if story.blocks.len() == 1 && last.runs.is_empty() && last.images.is_empty() {
            return Vec::new();
        }
        last.height_px += q(y + Flow::paragraph_gap(sec, prev.as_ref(), None)) - q(y);
    }
    out
}

fn story_blocks_height(blocks: &[StoryBlock]) -> i32 {
    let bottom = |block: &StoryBlock| match block {
        StoryBlock::Paragraph(para) => para.y_offset_px + para.height_px,
        StoryBlock::Table {
            y_offset_px,
            shaped,
            ..
        } => y_offset_px + shaped.total_h_px,
    };
    blocks.iter().map(bottom).max().unwrap_or(0)
}

/// The paragraphs of a header, footer or note shaped `width` px wide and stacked. `field` gives
/// the text of a page field; `mark` is the note's own mark, set small before its text. With
/// `media` the inline images of the story are laid out below the text of their paragraphs; a
/// paragraph of images alone is as tall as its images.
fn story(
    fonts: &mut FontSystem,
    blocks: &[BodyBlock],
    width: i32,
    field: &dyn Fn(PageFieldKind) -> String,
    mark: Option<&str>,
    mut media: Option<(&DocxDocument, &mut ImageCache)>,
) -> Vec<ResolvedStoryPara> {
    let (mut out, mut y) = (Vec::new(), 0);
    for block in blocks {
        let BodyBlock::Paragraph(p) = block else {
            continue;
        };
        let mut runs = Vec::new();
        if let Some(mark) = mark.filter(|_| out.is_empty()) {
            let spaced = p.text.starts_with(char::is_whitespace);
            // The mark is set in the font of the text it stands before.
            let font = runs_from_segments(&p.segments)
                .into_iter()
                .find_map(|r| r.font);
            runs.push(StyledRunInput {
                text: mark.to_string(),
                vert_align: Some(VertAlign::Superscript),
                font: font.clone(),
                ..StyledRunInput::default()
            });
            runs.push(StyledRunInput {
                text: if spaced { "" } else { " " }.to_string(),
                font,
                ..StyledRunInput::default()
            });
        }
        let (runs, mut images) = story_content(p, runs, field, &mut media);
        let bare = !images.is_empty() && runs.iter().all(|r| r.text.is_empty());
        let mut para = story_para(fonts, runs, p.align, width);
        let mut bottom = if bare { -IMAGE_GAP } else { para.height_px };
        for image in &mut images {
            let (w, h) = image.size_px(width);
            image.rect = (0, bottom + IMAGE_GAP, w, h);
            bottom += IMAGE_GAP + h;
            para.height_px = bottom;
        }
        para.images = images;
        para.y_offset_px = y;
        y += para.height_px;
        out.push(para);
    }
    out
}

/// The lines of the summary card of `chart`: its heading, its categories and its series.
pub(super) fn chart_lines(chart: &ChartSummary) -> Vec<String> {
    let listed = |items: &[String]| {
        let shown = items.iter().take(CHART_MAX_VALUES);
        let shown = shown.map(String::as_str).collect::<Vec<_>>().join(", ");
        match items.len().saturating_sub(CHART_MAX_VALUES) {
            0 => shown,
            more => format!("{shown} (+{more} more)"),
        }
    };
    let mut head = "Chart".to_string();
    if !chart.chart_type.is_empty() {
        head += &format!(" ({})", chart.chart_type);
    }
    if let Some(title) = chart.title.as_deref().filter(|t| !t.is_empty()) {
        head += &format!(": {title}");
    }
    let mut lines = vec![head];
    if !chart.categories.is_empty() {
        lines.push(format!("Categories: {}", listed(&chart.categories)));
    }
    for (i, series) in chart.series.iter().take(CHART_MAX_SERIES).enumerate() {
        let name = series.name.clone();
        let name = name.unwrap_or_else(|| format!("Series {}", i + 1));
        lines.push(format!("{name}: {}", listed(&series.values)));
    }
    if chart.series.len() > CHART_MAX_SERIES {
        let more = chart.series.len() - CHART_MAX_SERIES;
        lines.push(format!("+{more} more series"));
    }
    lines
}

fn stack_height(paras: &[ResolvedStoryPara]) -> i32 {
    paras.iter().map(|p| p.height_px).sum()
}

/// Takes from the front of `paras` what fits in `avail` px: whole paragraphs, then the lines of
/// the next one that still fit.
fn take_fit(
    fonts: &mut FontSystem,
    paras: &mut Vec<ResolvedStoryPara>,
    avail: i32,
    width: i32,
) -> Vec<ResolvedStoryPara> {
    let (mut out, mut used) = (Vec::new(), 0);
    while let Some(next) = paras.first_mut() {
        if next.height_px <= avail.saturating_sub(used) {
            let mut whole = paras.remove(0);
            whole.y_offset_px = used;
            used += whole.height_px;
            out.push(whole);
            continue;
        }
        let lines = line_metrics(&next.buffer, &mut next.visual_lines, |_| false);
        let fits = |l: &&ParaLineMetric| {
            l.y_top_px.saturating_add(l.height_px) <= avail.saturating_sub(used)
        };
        let fit = lines.iter().take_while(fits).count();
        if (1..lines.len()).contains(&fit) {
            let cut = lines[fit].byte_start;
            let (mut head, mut tail, mut start) = (Vec::new(), Vec::new(), 0);
            for run in &next.runs {
                let at = run.text.floor_char_boundary(cut.saturating_sub(start));
                let part = |text: &str| StyledRunInput {
                    text: text.to_string(),
                    ..run.clone()
                };
                head.push(part(&run.text[..at]));
                tail.push(part(&run.text[at..]));
                start += run.text.len();
            }
            normalize_runs(&mut head);
            normalize_runs(&mut tail);
            if head.is_empty() || tail.is_empty() {
                break;
            }
            let align = next.align;
            let mut head = story_para(fonts, head, align, width);
            head.y_offset_px = used;
            out.push(head);
            paras[0] = story_para(fonts, tail, align, width);
        }
        break;
    }
    out
}

/// Sheet and content box of a section's pages.
#[derive(Clone, Copy)]
struct Geom {
    width_pt: f32,
    height_pt: f32,
    width_px: i32,
    height_px: i32,
    left: i32,
    top: i32,
    content_w: i32,
    content_h: f64,
}

impl Geom {
    fn of(sec: &SectionSetup) -> Self {
        let (w, h) = (
            sec.width_twips.clamp(1440, MAX_TWIPS),
            sec.height_twips.clamp(1440, MAX_TWIPS),
        );
        let (width_px, height_px) = (twips_to_px(w as i32), twips_to_px(h as i32));
        let m = &sec.margins;
        let left = twips_to_px(bounded_twips(m.left_twips.saturating_add(m.gutter_twips)));
        let right = twips_to_px(bounded_twips(m.right_twips));
        let top = twips_to_px(bounded_twips(m.top_twips.unsigned_abs()));
        let margins = f64::from(m.top_twips.unsigned_abs().min(MAX_TWIPS))
            + f64::from(m.bottom_twips.unsigned_abs().min(MAX_TWIPS));
        Self {
            width_pt: w as f32 / 20.0,
            height_pt: h as f32 / 20.0,
            width_px,
            height_px,
            left,
            top,
            content_w: (width_px - left - right).max(60),
            content_h: ((f64::from(h) - margins) / 15.).max(0.),
        }
    }
}

/// Page count of the document, and of each of its sections.
type Totals = (usize, Vec<u32>);

/// The header and the footer that a sheet of section `at` shows, with their slot: that of the
/// first sheet of a section with a different first page, else of an even page number in a
/// document with even and odd headers, else the default one. `num` is the page number of the
/// sheet. A section without the slot shows that of the nearest section before it.
pub(crate) fn resolve_slot_refs(
    secs: &[SectionSetup],
    at: usize,
    first: bool,
    num: u32,
    even_odd: bool,
) -> (
    HeaderFooterSlot,
    Option<&HeaderFooterRef>,
    Option<&HeaderFooterRef>,
) {
    let slot = if secs[at].different_first_page && first {
        HeaderFooterSlot::First
    } else if even_odd && num.is_multiple_of(2) {
        HeaderFooterSlot::Even
    } else {
        HeaderFooterSlot::Default
    };
    let found = |header: bool| {
        secs[..=at].iter().rev().find_map(|s| {
            let refs = if header {
                &s.header_refs
            } else {
                &s.footer_refs
            };
            refs.iter().find(|r| r.slot == slot)
        })
    };
    (slot, found(true), found(false))
}

/// `story` shows the page count of the document or of its section, in a table cell or not.
fn uses_totals(story: &HeaderFooterRef) -> bool {
    fn shown(blocks: &[BodyBlock]) -> bool {
        let total = |seg: &InlineSegment| {
            let InlineSegment::PageField { field } = seg else {
                return false;
            };
            *field != PageFieldKind::Page
        };
        blocks.iter().any(|block| match block {
            BodyBlock::Paragraph(p) => p.segments.iter().any(total),
            BodyBlock::Table(t) => {
                let mut cells = t.rows.iter().flat_map(|row| &row.cells);
                cells.any(|cell| shown(&cell.blocks))
            }
        })
    }
    shown(&story.blocks)
}

/// The header and the footer of a sheet, the watermark of that header and the content box they
/// leave the body.
type SheetStories = (
    Option<PageHeaderFooter>,
    Option<PageHeaderFooter>,
    Option<WatermarkSpec>,
    (i32, i32, i32, f64),
);

/// The [`SheetStories`] of a sheet of section `at` with page number `num`, which is the `first`
/// of its section or not. A top or bottom margin of zero or more grows to clear its story; one
/// written below zero stays as written. `totals` are the page counts of the document and of the
/// section.
fn sheet_stories(
    fonts: &mut FontSystem,
    (docx, secs): (&DocxDocument, &[SectionSetup]),
    images: &mut ImageCache,
    (at, first, num): (usize, bool, u32),
    totals: (usize, u32),
) -> SheetStories {
    let (sec, g) = (&secs[at], Geom::of(&secs[at]));
    let m = &sec.margins;
    let (slot, header, footer) =
        resolve_slot_refs(secs, at, first, num, docx.even_and_odd_headers());
    let field = |kind| match kind {
        PageFieldKind::Page => format_page_number(num, sec.page_num_fmt.as_deref()),
        PageFieldKind::NumPages => totals.0.to_string(),
        PageFieldKind::SectionPages => totals.1.to_string(),
    };
    let mut shape = |found: Option<&HeaderFooterRef>| {
        let media = (docx, &mut *images);
        found.map(|found| story_blocks(fonts, found, sec, g.content_w, &field, media))
    };
    let watermark = header.and_then(|h| h.watermark.clone());
    let (header, footer) = (shape(header), shape(footer));
    let (head_h, foot_h) = (
        header.as_deref().map(story_blocks_height),
        footer.as_deref().map(story_blocks_height),
    );
    let head_y = twips_to_px(bounded_twips(m.header_twips));
    let foot_gap = twips_to_px(bounded_twips(m.footer_twips));
    let mut top = g.top;
    let bottom_margin = twips_to_px(bounded_twips(m.bottom_twips.unsigned_abs()));
    let mut bottom = bottom_margin;
    if let Some(h) = head_h.filter(|_| m.top_twips >= 0) {
        top = top.max(head_y.saturating_add(h));
    }
    if let Some(h) = foot_h.filter(|_| m.bottom_twips >= 0) {
        bottom = bottom.max(foot_gap.saturating_add(h));
    }
    let placed = |kind, blocks: Option<Vec<StoryBlock>>, y: i32| {
        let blocks = blocks?;
        let h = story_blocks_height(&blocks);
        Some(PageHeaderFooter {
            kind,
            slot,
            rect_px: (g.left, y, g.content_w, h),
            blocks,
        })
    };
    let foot_y = (g.height_px - foot_gap).saturating_sub(foot_h.unwrap_or(0));
    (
        placed(HeaderFooterKind::Header, header, head_y),
        placed(HeaderFooterKind::Footer, footer, foot_y),
        watermark,
        (
            g.left,
            top,
            g.content_w,
            (g.content_h - f64::from(top - g.top) - f64::from(bottom - bottom_margin)).max(1.),
        ),
    )
}

/// The box, with the distance it keeps, of a floating drawing that text does not run over.
#[derive(Clone, Copy)]
struct Excl {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    /// Side the text flows past it on; `None` when text is only above and below it.
    side: Option<WrapSide>,
}

/// `(x, width)` in sheet px of each text column of `sec`, whose pages have geometry `g`.
fn columns_px(sec: &SectionSetup, g: &Geom) -> Vec<(i32, i32)> {
    let mut out = Vec::new();
    let spec = &sec.columns;
    let num = if spec.num == 0 && !spec.equal_width {
        spec.cols.len().min(45) as u16
    } else {
        spec.num.min(45)
    };
    if num > 1 {
        let mut at = 0u32;
        let columns = bitefoundry_docx::SectionColumns {
            num,
            cols: spec.cols[..spec.cols.len().min(usize::from(num))].to_vec(),
            ..*spec
        };
        let widths = columns.effective_column_widths_twips(g.content_w as u32 * 15);
        for (width, gap) in widths {
            out.push((
                g.left + twips_to_px(at as i32),
                twips_to_px(width as i32).max(24),
            ));
            at = at.saturating_add(width).saturating_add(gap).min(MAX_TWIPS);
        }
    }
    if out.len() < 2 {
        return vec![(g.left, g.content_w)];
    }
    out
}

/// Top and height of each line of `para`, then of each image with the gap above it; a floating
/// image takes no room.
fn para_units(para: &PaginatedPara) -> Vec<(i32, f64)> {
    let lines = para
        .lines
        .iter()
        .zip(&para.visual_lines)
        .map(|(l, m)| (l.y_top_px, f64::from(m.height_px)));
    let room = |r: &(i32, i32, i32, i32)| match r.2 {
        0 => (r.1, 0.),
        _ if r.1 == 0 => (0, f64::from(r.3)),
        _ => (r.1 - IMAGE_GAP, f64::from(r.3 + IMAGE_GAP)),
    };
    lines.chain(para.image_rects.iter().map(room)).collect()
}

/// Height of the lines of `para` that start on one page: all of them for `keepLines`; under
/// widow control the first two, or all of up to three; else the first.
fn head_need(flow: ParaFlow, para: &PaginatedPara) -> f64 {
    // Widow control and keepLines stop at the first explicit break.
    let lines = para.offsets.breaks.first().map_or(para.lines.len(), |&at| {
        para.lines.partition_point(|l| l.byte_start < at)
    });
    let together = match flow {
        _ if flow.keep_lines => lines,
        _ if flow.widow_control && lines > 3 => 2,
        _ if flow.widow_control => lines,
        _ => 1,
    };
    let heights = para_units(para).into_iter().map(|u| u.1);
    heights.take(together.max(1)).sum()
}

/// Floating drawing `a` where it lies on a page of geometry `g`, anchored to a paragraph whose
/// top is at `para_y` in the column `(left, width)`, with what it keeps text out of. `images`
/// are the pictures of that paragraph.
fn page_float(
    fonts: &mut FontSystem,
    docx: &DocxDocument,
    a: &FloatingAnchor,
    (block_idx, images): (usize, &[ImageItem]),
    g: &Geom,
    (left, width): (i32, i32),
    para_y: i32,
) -> (PageFloat, Option<Excl>) {
    let px = |emu: i128| {
        (emu / EMU_PER_PX as i128).clamp(-i128::from(MAX_PAGE_PX), i128::from(MAX_PAGE_PX)) as i32
    };
    let (w, h) = (
        px(a.width_emu.into()).max(1),
        px(a.height_emu.into()).max(1),
    );
    let place = |(from, room): (i32, i32), size: i32, align: Option<&str>, offset: i64| match align
    {
        Some("center") => from.saturating_add((room - size) / 2),
        Some("right" | "bottom" | "outside") => from.saturating_add(room - size),
        Some(_) => from,
        None => from.saturating_add(px(offset.into())),
    };
    let across = match a.relative_h.as_str() {
        "page" => (0, g.width_px),
        "margin" => (g.left, g.content_w),
        _ => (left, width),
    };
    let down = match a.relative_v.as_str() {
        "page" => (0, g.height_px),
        "margin" => (g.top, q(g.content_h)),
        _ => (para_y, h),
    };
    let x = place(across, w, a.align_h.as_deref(), a.pos_h_emu);
    let y = place(down, h, a.align_v.as_deref(), a.pos_v_emu);
    let target = a.textbox_target.as_deref();
    let boxed = target.and_then(|t| docx.textboxes().iter().find(|b| b.target == t));
    let lines = boxed.map_or_else(Vec::new, |b| b.paragraphs.clone());
    let (paras, _) = card_paras(fonts, &lines, w, false);
    let rgb = |hex: Option<&String>| {
        let hex = hex.filter(|hex| hex.len() == 6)?;
        let v = u32::from_str_radix(hex, 16).ok()?;
        Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
    };
    let image = images.iter().find(|i| i.drawing_index == a.drawing_index);
    let side = match &a.wrap {
        FloatingWrap::TopAndBottom => Some(None),
        FloatingWrap::Square { side }
        | FloatingWrap::Tight { side }
        | FloatingWrap::Through { side } => Some(Some(*side)),
        FloatingWrap::None | FloatingWrap::BehindText | FloatingWrap::Other(_) => None,
    };
    let excl = side.map(|side| Excl {
        x0: x.saturating_sub(px(a.dist_l_emu.into())),
        y0: y.saturating_sub(px(a.dist_t_emu.into())),
        x1: x.saturating_add(w).saturating_add(px(a.dist_r_emu.into())),
        y1: y.saturating_add(h).saturating_add(px(a.dist_b_emu.into())),
        side,
    });
    let mut hit = RenderedObjectHit::new(
        &a.anchor_path,
        block_idx,
        if boxed.is_some() {
            ObjectKind::Textbox
        } else {
            ObjectKind::Image
        },
        target.unwrap_or(&a.target),
        (x, y, w, h),
    );
    hit.behind_doc = behind(a);
    hit.drawing_index = boxed.is_none().then_some(a.drawing_index);
    let float = PageFloat {
        hit,
        rect_px: (x, y, w, h),
        anchor_y: (!matches!(a.relative_v.as_str(), "page" | "margin")).then_some(para_y),
        behind_doc: behind(a),
        wrap: a.wrap.clone(),
        image_part_path: a.image_part_path.clone(),
        image: image.filter(|_| boxed.is_none()).cloned(),
        textbox: boxed.is_some(),
        textbox_lines: lines,
        textbox_paras: paras,
        fill_rgb: rgb(boxed.and_then(|b| b.fill_color.as_ref())),
        border_rgb: rgb(boxed.and_then(|b| b.border_color.as_ref())),
    };
    (float, excl)
}

/// A footnote that is being placed: what is left of it.
struct Pending {
    kind: NoteKind,
    id: i32,
    mark: String,
    /// A part of it is on an earlier page.
    continued: bool,
    paras: Vec<ResolvedStoryPara>,
}

fn balance_target(
    mut low: i32,
    full: f64,
    monotone: bool,
    fits: impl Fn(f64) -> bool,
) -> Option<f64> {
    let mut high = full.ceil() as i32;
    let height = |t| f64::from(t).min(full);
    // Moving a negative gap to the top discards it, so a taller target may fail.
    if !monotone {
        return (low..=high).map(height).find(|&t| fits(t));
    }
    while low < high {
        let mid = low + (high - low) / 2;
        if fits(height(mid)) {
            high = mid;
        } else {
            low = mid + 1;
        }
    }
    (low <= high && fits(height(low))).then(|| height(low))
}
/// The pages being filled, top to bottom.
struct Flow<'a> {
    fonts: &'a mut FontSystem,
    blocks: &'a [CanvasBlock],
    docx: &'a DocxDocument,
    negative_table_gap: bool,
    secs: &'a [SectionSetup],
    markup: MarkupView,
    out: PageLayout,
    /// Section of the block being placed, and its geometry.
    sec: usize,
    geom: Geom,
    /// Sheet-relative top of the next body slice on the last page.
    y: f64,
    body_h: f64,
    pending_break: bool,
    /// Footnotes, or what is left of them, that go on the next page.
    carry: Vec<Pending>,
    /// `(x, width)` of each text column of the section, and the one being filled.
    cols: Vec<(i32, i32)>,
    col: usize,
    /// Sheet-relative top of the section's columns on the last page.
    col_top: f64,
    /// A slice is in the column being filled.
    col_used: bool,
    /// A column break moved text on the last page: its columns stay as the break left them.
    col_break: bool,
    /// First slice of the section on the last page.
    sec_from: usize,
    /// What the floating drawings of the last page keep text out of.
    excl: Vec<Excl>,
    images: &'a mut ImageCache,
    charts: &'a ObjectSources,
    /// Paragraphs shaped before, by block, for the width each was shaped in.
    ready: HashMap<usize, PaginatedPara>,
    /// The page counts an earlier run of the flow ended with; without them a header or footer
    /// is measured with the pages there are so far.
    totals: Option<Totals>,
}

impl Flow<'_> {
    fn page(&mut self) -> &mut PageSheet {
        let last = self.out.pages.len() - 1;
        &mut self.out.pages[last]
    }

    fn footnotes_height(&self) -> i32 {
        let notes = self.out.pages.last().map_or(&[][..], |p| &p.footnotes);
        let notes = notes.iter().filter(|n| n.kind == NoteKind::Footnote);
        notes.map(|n| n.rect_px.3).sum()
    }

    /// The geometry of the section, with the top and the height that the header and footer of
    /// the page being filled leave its body.
    fn sheet_geom(&self) -> Geom {
        self.out.pages.last().map_or(self.geom, |p| Geom {
            top: p.content_rect_px.1,
            content_h: self.body_h,
            ..self.geom
        })
    }

    /// Height the body can still take on the page, above its footnotes.
    fn avail(&self) -> f64 {
        let page = self.out.pages.last();
        let top = page.map_or(0, |p| p.content_rect_px.1);
        let notes = self.footnotes_height();
        let rule = if notes > 0 { FOOTNOTE_RULE_GAP_PX } else { 0 };
        f64::from(top - notes - rule) + self.body_h - self.y
    }

    /// Nothing is on the page yet.
    fn blank(&self) -> bool {
        let page = self.out.pages.last();
        page.is_none_or(|p| {
            let boxes = p.equations.is_empty() && p.charts.is_empty();
            p.slices.is_empty() && p.footnotes.is_empty() && boxes
        })
    }

    /// Nothing is in the column yet.
    fn fresh(&self) -> bool {
        match self.col {
            0 => self.blank(),
            _ => !self.col_used,
        }
    }

    /// Goes on in the next column of the page; after the last one, on a new page.
    fn advance(&mut self) {
        if self.col + 1 < self.cols.len() {
            self.col += 1;
            self.y = self.col_top;
            self.col_used = false;
        } else {
            self.new_page();
        }
    }

    /// The columns of the section start at the flow position.
    fn begin_columns(&mut self) {
        (self.col, self.col_top) = (0, self.y);
        (self.col_used, self.col_break) = (false, false);
    }

    /// The rects of the equations and the chart cards of the section on the last page.
    fn section_boxes(&self) -> impl Iterator<Item = (i32, i32, i32, i32)> + '_ {
        let page = self.out.pages.last();
        let equations = page.map_or(&[][..], |p| &p.equations);
        let charts = page.map_or(&[][..], |p| &p.charts);
        let rects = equations.iter().map(|e| e.rect_px);
        let rects = rects.chain(charts.iter().map(|c| c.rect_px));
        rects.filter(|r| r.1 >= q(self.col_top))
    }

    /// Bottom of what the section has on the last page: its slices, equations and chart cards.
    fn placed_bottom(&self) -> Option<i32> {
        let slices = self.out.pages.last().map_or(&[][..], |p| &p.slices);
        let placed = slices.get(self.sec_from..).unwrap_or(&[]);
        let equations = self.section_boxes().map(|r| r.1 + r.3);
        placed
            .iter()
            .map(|s| s.y_px + s.h_px)
            .chain(equations)
            .max()
    }

    /// Records the columns the section has on the last page, and the lines between them.
    fn seal(&mut self) {
        let top = q(self.col_top);
        let sep = self.secs[self.sec].columns.sep;
        let bottom = self.placed_bottom();
        let Some(page) = self.out.pages.last_mut() else {
            return;
        };
        let from = self.sec_from;
        self.sec_from = page.slices.len();
        let prev = page.sections.last();
        let equations = prev.map_or(0, |p| p.equations.end)..page.equations.len();
        let charts = prev.map_or(0, |p| p.charts.end)..page.charts.len();
        let floats = prev.map_or(0, |p| p.floats.end)..page.floats.len();
        if from == self.sec_from && equations.is_empty() && charts.is_empty() && floats.is_empty() {
            return;
        }
        let (bands, seps) = (page.column_bands.len(), page.column_separators.len());
        if let Some(bottom) = bottom.filter(|_| self.cols.len() > 1) {
            for (i, &(x, w)) in self.cols.iter().enumerate() {
                page.column_bands.push((x, w, top, bottom));
                if let Some(next) = self.cols.get(i + 1).filter(|_| sep) {
                    let mid = (x + w + next.0) / 2;
                    page.column_separators.push((mid, top, bottom));
                }
            }
        }
        page.sections.push(PageSection {
            index: self.sec,
            slices: from..self.sec_from,
            top,
            columns: self.cols.clone(),
            floats,
            equations,
            charts,
            bands: bands..page.column_bands.len(),
            separators: seps..page.column_separators.len(),
        });
    }

    /// Ends the section on the last page: its columns are evened out, and the flow goes on
    /// below the tallest of them.
    fn end_section(&mut self) {
        if self.cols.len() > 1 {
            if !self.balance() {
                if let Some(bottom) = self.placed_bottom().filter(|&v| v > q(self.y)) {
                    self.y = f64::from(bottom);
                }
            }
            self.col = 0;
        }
        self.seal();
    }

    /// Evens out the columns of the section on the last page: its lines and rows are dealt out
    /// again over columns of the lowest height that holds them all. Columns of unequal width,
    /// a column break, an equation or a drawing that text flows around leave the page as it was filled, as
    /// `<w:noColumnBalance/>` does. Returns whether the columns were evened out.
    fn balance(&mut self) -> bool {
        /// One line, image or table part: its slice, its place and top in its paragraph, the
        /// lines of that paragraph, the gap above it, its height and its indent in the column,
        /// and whether `keepNext`, `keepLines` and widow control let a column start with it.
        struct Unit {
            can_break_before: bool,
            slice: usize,
            at: usize,
            lines: usize,
            top: i32,
            gap: f64,
            h: f64,
            dx: i32,
        }
        let (n, top) = (self.cols.len(), self.col_top);
        let even = self.cols.iter().all(|c| c.1 == self.cols[0].1);
        let kept = self.col_break || !self.excl.is_empty() || self.docx.no_column_balance();
        if n < 2 || !even || kept || self.section_boxes().next().is_some() {
            return false;
        }
        let last = self.out.pages.len() - 1;
        let from = self.sec_from.min(self.out.pages[last].slices.len());
        let old = self.out.pages[last].slices.split_off(from);
        let col_of = |x: i32| self.cols.iter().rposition(|c| c.0 <= x).unwrap_or(0);
        let mut units = Vec::new();
        for (slice, s) in old.iter().enumerate() {
            let col = col_of(s.x_px);
            let dx = s.x_px - self.cols[col].0;
            let (block, starts) = match &s.kind {
                PageSliceKind::Paragraph {
                    block_idx,
                    is_first,
                    ..
                } => (*block_idx, *is_first),
                PageSliceKind::Table {
                    block_idx, rows, ..
                } => (
                    *block_idx,
                    rows.first()
                        .is_some_and(|r| (r.row_idx, r.clip_y_start) == (0, 0)),
                ),
            };
            let gap = if starts && (slice > 0 || block == 0 || from > 0) {
                self.block_gap(block)
            } else {
                0.
            };
            let flow_of = |b: usize| match self.blocks.get(b) {
                Some(CanvasBlock::Paragraph(p)) => Some(p.flow),
                _ => None,
            };
            let above = block.checked_sub(1).and_then(flow_of);
            let follows = starts && above.is_some_and(|f| f.keep_next);
            let part = match &s.kind {
                PageSliceKind::Paragraph {
                    block_idx,
                    line_start,
                    line_end,
                    image_start,
                    image_end,
                    ..
                } => self
                    .out
                    .paras
                    .get(block_idx)
                    .map(|para| (para, line_start + image_start..line_end + image_end)),
                PageSliceKind::Table { .. } => None,
            };
            let Some((para, range)) = part else {
                units.push(Unit {
                    can_break_before: !follows,
                    slice,
                    at: 0,
                    lines: 0,
                    top: 0,
                    gap,
                    h: f64::from(s.h_px),
                    dx,
                });
                continue;
            };
            let all = para_units(para);
            let lines = para.lines.len();
            let held = |f: ParaFlow, at: usize| {
                at < lines && (f.keep_lines || (f.widow_control && (at == 1 || at + 1 == lines)))
            };
            for at in range.clone() {
                units.push(Unit {
                    can_break_before: match at {
                        0 => !follows,
                        _ => !flow_of(block).is_some_and(|f| held(f, at)),
                    },
                    slice,
                    at,
                    lines: para.lines.len(),
                    top: all[at].0,
                    gap: if at == range.start { gap } else { 0. },
                    h: all[at].1,
                    dx,
                });
            }
        }
        // Height through the next legal break, including each retained gap once.
        let mut held = vec![0.; units.len()];
        for (i, u) in units.iter().enumerate().rev() {
            held[i] += u.gap + u.h;
            if i > 0 && !u.can_break_before {
                held[i - 1] += held[i];
            }
        }
        let fill = |target: f64, place: &mut dyn FnMut(usize, usize, f64)| {
            let (mut col, mut used, mut tallest) = (0, 0., 0_f64);
            for (i, u) in units.iter().enumerate() {
                if u.can_break_before && used > 0. && used + held[i] > target && col + 1 < n {
                    (col, used) = (col + 1, 0.);
                }
                // The top of a column the text moved to starts without the gap.
                let gap = if used == 0. && col > 0 { 0. } else { u.gap };
                place(col, i, gap);
                used += gap + u.h;
                tallest = tallest.max(used);
            }
            tallest
        };
        let total: f64 = units.iter().map(|u| u.gap + u.h).sum();
        let full = self.avail() + self.y - top;
        let lowest = ((total / n as f64).floor() as i32).max(1);
        let monotone = units.iter().all(|u| u.gap >= 0.);
        let target = balance_target(lowest, full, monotone, |t| fill(t, &mut |_, _, _| {}) <= t);
        let Some(target) = target else {
            self.out.pages[last].slices.extend(old);
            return false;
        };
        let mut cols = vec![Vec::new(); n];
        let tallest = fill(target, &mut |col, i, gap| cols[col].push((i, gap)));
        let mut out: Vec<PageSlice> = Vec::new();
        for (c, placed) in cols.iter().enumerate() {
            // Block and next unit of the paragraph slice being built in this column.
            let (mut y, mut open) = (top, None);
            for &(i, gap) in placed {
                let (u, s) = (&units[i], &old[units[i].slice]);
                y += gap;
                let block = match &s.kind {
                    PageSliceKind::Paragraph { block_idx, .. } => Some(*block_idx),
                    PageSliceKind::Table { .. } => None,
                };
                let grown = out
                    .last_mut()
                    .filter(|_| gap == 0. && block.is_some() && open == block.map(|b| (b, u.at)));
                match (grown, block) {
                    (Some(slice), _) => {
                        slice.h_px = q(y + u.h) - slice.y_px;
                        if let PageSliceKind::Paragraph {
                            line_end,
                            image_end,
                            ..
                        } = &mut slice.kind
                        {
                            *line_end = (u.at + 1).min(u.lines);
                            *image_end = (u.at + 1).saturating_sub(u.lines);
                        }
                    }
                    (None, block) => out.push(PageSlice {
                        kind: match block {
                            Some(block_idx) => PageSliceKind::Paragraph {
                                block_idx,
                                line_start: u.at.min(u.lines),
                                line_end: (u.at + 1).min(u.lines),
                                image_start: u.at.saturating_sub(u.lines),
                                image_end: (u.at + 1).saturating_sub(u.lines),
                                src_y_px: u.top,
                                is_first: u.top == 0,
                            },
                            None => s.kind.clone(),
                        },
                        x_px: self.cols[c].0 + u.dx,
                        y_px: q(y),
                        w_px: s.w_px,
                        h_px: q(y + u.h) - q(y),
                    }),
                }
                open = block.map(|b| (b, u.at + 1));
                y += u.h;
            }
        }
        self.y = top + tallest;
        self.out.pages[last].slices.extend(out);
        true
    }

    /// Bottom of the drawings with text only above and below them that a line `h` px high at
    /// the flow position would touch.
    fn band_end(&self, h: f64) -> Option<i32> {
        let (left, width) = self.cols[self.col];
        let (top, bottom) = (q(self.y), q(self.y + h.max(1.)));
        let touched = |e: &&Excl| {
            e.side.is_none()
                && (e.y0 < bottom && top < e.y1)
                && (e.x0 < left + width && left < e.x1)
        };
        self.excl.iter().filter(touched).map(|e| e.y1).max()
    }

    /// `src` shaped `width` px wide. Its images `floating` are floating drawings: they take no
    /// room in the paragraph.
    fn shape(&mut self, src: &ParaBlock, width: i32, floating: &[usize]) -> PaginatedPara {
        shape_para(
            self.fonts,
            self.markup,
            src,
            width,
            floating,
            Some(&self.secs[self.sec]),
            None,
        )
    }

    /// Whether a `PAGEREF` asks for the page behind the trailing break of the last paragraph:
    /// its bookmark starts there.
    fn pending_page_is_referenced(&self) -> bool {
        let mut laid_out = self.blocks.iter().enumerate().rev();
        let last = laid_out.find_map(|(idx, block)| match block {
            CanvasBlock::Paragraph(p) => Some((p, self.out.paras.get(&idx)?)),
            CanvasBlock::Table(_) => None,
        });
        let Some((src, para)) = last.filter(|(p, _)| p.orig_path.is_some()) else {
            return false;
        };
        let docx = self.docx;
        let mut behind = docx.bookmarks().iter().filter(|b| {
            b.story == docx.main_part()
                && b.start_path == src.orig_path
                && b.page_breaks_before >= para.offsets.breaks.len()
        });
        behind.any(|b| {
            let mut fields = docx.fields().iter();
            fields.any(
                |f| matches!(&f.kind, FieldKind::PageRef { bookmark, .. } if *bookmark == b.name),
            )
        })
    }

    fn new_page(&mut self) {
        self.pending_break = false;
        self.seal();
        let (sec, g) = (&self.secs[self.sec], self.geom);
        let prev = self.out.pages.last();
        let mut num = prev.map_or(1, |p| p.display_page_num.saturating_add(1));
        let first = prev.is_none_or(|p| {
            p.section_index != self.sec && p.sections.iter().all(|s| s.index != self.sec)
        });
        if first {
            num = sec.page_num_start.unwrap_or(num);
            // An odd or even section break skips a number, as the blank page it stands for.
            match sec.break_type {
                SectionBreakType::OddPage if num.is_multiple_of(2) => num = num.saturating_add(1),
                SectionBreakType::EvenPage if !num.is_multiple_of(2) => num = num.saturating_add(1),
                _ => {}
            }
        }
        let sheet_y_px = prev.map_or(0, |p| {
            p.sheet_y_px.saturating_add(p.height_px + PAGE_GAP_PX)
        });
        let in_sec = |p: &&PageSheet| p.section_index == self.sec;
        let totals = match &self.totals {
            Some((total, counts)) => (*total, counts[self.sec]),
            None => (
                self.out.pages.len() + 1,
                self.out.pages.iter().filter(in_sec).count() as u32 + 1,
            ),
        };
        let (header, footer, watermark, (x, y, w, h)) = sheet_stories(
            self.fonts,
            (self.docx, self.secs),
            self.images,
            (self.sec, first, num),
            totals,
        );
        self.out.pages.push(PageSheet {
            story_slot: resolve_slot_refs(
                self.secs,
                self.sec,
                first,
                num,
                self.docx.even_and_odd_headers(),
            )
            .0,
            objects: Vec::new(),
            first_in_section: first,
            sections: Vec::new(),
            line_labels: Vec::new(),
            borders: BoxPaint::default(),
            borders_behind: false,
            background: self
                .docx
                .page_background()
                .and_then(parse_hex_color)
                .map(|c| c.as_rgba()),
            page_index: self.out.pages.len(),
            section_index: self.sec,
            display_page_num: num,
            section_page_count: 0,
            width_pt: g.width_pt,
            height_pt: g.height_pt,
            width_px: g.width_px,
            height_px: g.height_px,
            content_rect_px: (x, y, w, q(h)),
            sheet_y_px,
            header,
            footer,
            watermark,
            slices: Vec::new(),
            footnotes: Vec::new(),
            footnote_rule_y_px: None,
            column_bands: Vec::new(),
            column_separators: Vec::new(),
            floats: Vec::new(),
            equations: Vec::new(),
            charts: Vec::new(),
        });
        self.y = f64::from(y);
        self.body_h = h;
        self.begin_columns();
        self.sec_from = 0;
        self.excl.clear();
        let carried = std::mem::take(&mut self.carry);
        self.place_notes(carried);
    }

    /// The footnotes that the anchors `refs` of one line or row refer to, shaped.
    fn pending<'r>(&mut self, refs: impl Iterator<Item = &'r InlineAnchorKind>) -> Vec<Pending> {
        let mut out = Vec::new();
        for anchor in refs {
            let InlineAnchorKind::NoteRef {
                kind: NoteKind::Footnote,
                id,
                display_mark,
            } = anchor
            else {
                continue;
            };
            let is_it =
                |n: &&bitefoundry_docx::NoteItem| (n.kind, n.id) == (NoteKind::Footnote, *id);
            let Some(note) = self.docx.notes().iter().find(is_it) else {
                continue;
            };
            let width = self.geom.content_w;
            let field = |_| String::new();
            out.push(Pending {
                kind: NoteKind::Footnote,
                id: *id,
                mark: display_mark.clone(),
                continued: false,
                paras: story(
                    self.fonts,
                    &note.blocks,
                    width,
                    &field,
                    Some(display_mark),
                    None,
                ),
            });
        }
        out
    }

    /// Height `notes` add to the footnotes of the page.
    fn notes_need(&self, notes: &[Pending]) -> i32 {
        let h: i32 = notes.iter().map(|n| stack_height(&n.paras)).sum();
        let first = h > 0 && self.footnotes_height() == 0;
        h + if first { FOOTNOTE_RULE_GAP_PX } else { 0 }
    }

    /// Puts `notes` at the bottom of the page. What does not fit goes on the next page.
    fn place_notes(&mut self, notes: Vec<Pending>) {
        for mut note in notes {
            if !self.carry.is_empty() {
                self.carry.push(note);
                continue;
            }
            let g = self.geom;
            let rule = if self.footnotes_height() == 0 {
                FOOTNOTE_RULE_GAP_PX
            } else {
                0
            };
            let avail = (self.avail().floor() as i32).saturating_sub(rule);
            let fit = take_fit(self.fonts, &mut note.paras, avail, g.content_w);
            if !fit.is_empty() {
                let page = self.page();
                page.footnotes.push(PageFootnote {
                    kind: note.kind,
                    id: note.id,
                    display_mark: note.mark.clone(),
                    continued: note.continued,
                    rect_px: (g.left, 0, g.content_w, stack_height(&fit)),
                    paragraphs: fit,
                });
                note.continued = true;
                // The footnotes stand on the bottom margin, under their rule.
                let (_, top, _, h) = page.content_rect_px;
                let mut y = top + h - page.footnotes.iter().map(|n| n.rect_px.3).sum::<i32>();
                page.footnote_rule_y_px = Some(y - FOOTNOTE_RULE_GAP_PX);
                for placed in &mut page.footnotes {
                    placed.rect_px.1 = y;
                    y += placed.rect_px.3;
                }
            }
            if !note.paras.is_empty() {
                self.carry.push(note);
            }
        }
    }

    fn gap(&self, prev: Option<&ParaBlock>, cur: Option<&ParaBlock>) -> f64 {
        Self::paragraph_gap(&self.secs[self.sec], prev, cur)
    }

    fn paragraph_gap(sec: &SectionSetup, prev: Option<&ParaBlock>, cur: Option<&ParaBlock>) -> f64 {
        let pitch = |p: &ParaBlock| active_grid_pitch(sec.doc_grid.as_ref(), p.snap_to_grid);
        let after = prev.map_or(0., |p| {
            lines_or_twips_px(
                p.after_lines,
                p.spacing
                    .as_ref()
                    .and_then(|s| s.after_twips)
                    .map(bounded_twips),
                pitch(p),
            )
        });
        let before = cur.map_or(0., |p| {
            lines_or_twips_px(
                p.before_lines,
                p.spacing
                    .as_ref()
                    .and_then(|s| s.before_twips)
                    .map(bounded_twips),
                pitch(p),
            )
        });
        match (prev, cur) {
            (Some(a), Some(b)) => para_boundary_gap_px(
                after,
                a.contextual_spacing == Some(true),
                a.style_id.as_deref(),
                before,
                b.contextual_spacing == Some(true),
                b.style_id.as_deref(),
            ),
            _ => after + before,
        }
    }

    fn block_gap(&self, idx: usize) -> f64 {
        let para = |i| match &self.blocks[i] {
            CanvasBlock::Paragraph(p) => Some(p),
            _ => None,
        };
        self.gap(idx.checked_sub(1).and_then(para), para(idx))
    }

    fn start_need(
        &mut self,
        idx: usize,
        src: &ParaBlock,
        para: &PaginatedPara,
        width: i32,
        chained: bool,
    ) -> Option<f64> {
        let all = |p: &PaginatedPara| para_units(p).iter().map(|u| u.1).sum::<f64>();
        let own = head_need(src.flow, para);
        let unkept = ParaFlow {
            keep_lines: false,
            ..src.flow
        };
        // `above`: the paragraphs of the chain so far, whole, with the space between them.
        let (blocks, mut kept, mut above, mut last) = (self.blocks, own, all(para), src);
        // A table with no row is not there: the chain goes on with the block below it.
        let shown = |b: &&CanvasBlock| !matches!(b, CanvasBlock::Table(t) if t.rows.is_empty());
        let page = self.sheet_geom().content_h;
        for next in blocks.get(idx + 1..).unwrap_or(&[]).iter().filter(shown) {
            // Paragraph pairs clamp their gap to zero. A following table may keep negative after-lines.
            if kept > page && !self.negative_table_gap {
                break;
            }
            let ends_section =
                last.orig_path.is_some() && last.orig_path == self.secs[self.sec].end_para_path;
            if !(chained && last.flow.keep_next) || ends_section {
                break;
            }
            match next {
                CanvasBlock::Paragraph(p) if !p.page_break_before => {
                    let shaped = self.shape(p, width, &[]);
                    above += self.gap(Some(last), Some(p));
                    kept = above + head_need(p.flow, &shaped);
                    (above, last) = (above + all(&shaped), p);
                }
                CanvasBlock::Paragraph(_) => break,
                CanvasBlock::Table(t) => {
                    let anchors = self.docx.floating_anchors();
                    let rows =
                        shape_table(self.fonts, t, width, self.markup, (anchors, self.charts))
                            .row_hs;
                    kept = above
                        + self.gap(Some(last), None)
                        + f64::from(rows.into_iter().find(|&h| h > 0).unwrap_or(0));
                    break;
                }
            }
        }
        [kept, own, head_need(unkept, para)]
            .into_iter()
            .find(|need| *need <= page)
    }

    fn line_room((left, width): (i32, i32), mut y: f64, h: f64, excl: &[Excl]) -> (i32, i32, f64) {
        loop {
            let (mut lo, mut hi) = (left, left + width);
            let mut bottom = None;
            for e in excl {
                if e.y0 >= q(y + h) || q(y) >= e.y1 || e.x0 >= left + width || left >= e.x1 {
                    continue;
                }
                bottom = Some(bottom.map_or(e.y1, |b: i32| b.min(e.y1)));
                let right = match e.side {
                    None => {
                        hi = lo;
                        continue;
                    }
                    Some(WrapSide::Left) => false,
                    Some(WrapSide::Right) => true,
                    _ => left + width - e.x1 > e.x0 - left,
                };
                if right {
                    lo = lo.max(e.x1);
                } else {
                    hi = hi.min(e.x0);
                }
            }
            if let Some(next) = bottom.filter(|_| hi - lo < MIN_WRAP_W_PX) {
                y = f64::from(next);
            } else {
                return (lo, hi - lo, y);
            }
        }
    }

    fn paragraph(&mut self, idx: usize, src: &ParaBlock) {
        let docx = self.docx;
        let path = src.orig_path.as_deref();
        let anchored = |a: &&FloatingAnchor| Some(a.anchor_path.as_str()) == path;
        let anchors: Vec<&FloatingAnchor> =
            docx.floating_anchors().iter().filter(anchored).collect();
        // The images of the paragraph that are floating drawings: they are not in its lines.
        let floats = |i: &usize| {
            let drawing = src.images[*i].drawing_index;
            anchors.iter().any(|a| a.drawing_index == drawing)
        };
        let floating: Vec<usize> = (0..src.images.len()).filter(floats).collect();
        if src.page_break_before && !self.blank() {
            self.new_page();
        }
        let (mut left, mut width) = self.cols[self.col];
        let ready = self.ready.remove(&idx);
        let mut para = match ready.filter(|p| p.shaped_width_px == width) {
            Some(para) => para,
            None => self.shape(src, width, &floating),
        };
        let extra = para.offsets.clone();
        let breaks = &extra.breaks;
        let text = src.text();
        let feed = |c: usize| {
            let (byte, ch) = text.char_indices().nth(c)?;
            (ch == '\n').then(|| extra.shown(byte) + 1)
        };
        let col_breaks: Vec<usize> = match path.filter(|_| self.cols.len() > 1) {
            Some(path) => docx.paragraph_column_breaks(path),
            None => Vec::new(),
        }
        .into_iter()
        .filter_map(feed)
        .collect();
        if idx == 0 || !self.fresh() {
            self.y += self.block_gap(idx);
        }
        // A paragraph is shaped for the column it starts in, and its drawings lie on the page
        // it starts on: when what must start with it does not fit, it moves on before either
        // is settled.
        let chained = breaks.is_empty() && col_breaks.is_empty();
        let need = self.start_need(idx, src, &para, width, chained);
        if need.is_some_and(|need| need > self.avail()) && !self.fresh() {
            self.advance();
            let was = width;
            (left, width) = self.cols[self.col];
            if width != was {
                para = self.shape(src, width, &floating);
            }
        }
        for a in &anchors {
            let at = ((left, width), q(self.y));
            let g = self.sheet_geom();
            let (float, excl) = page_float(self.fonts, docx, a, (idx, &src.images), &g, at.0, at.1);
            self.excl.extend(excl);
            self.page().floats.push(float);
        }
        let mut units = para_units(&para);
        let mut lines = para.lines.len();
        // Pushes units `from.0..to`, whose first is at sheet height `from.1`, as one slice of
        // the column whose left edge is `left`.
        type Band<'a> = (i32, &'a PaginatedPara, &'a [(i32, f64)]);
        let close = |flow: &mut Self, from: (usize, f64), to: usize, (left, p, units): Band| {
            let (lines, indent, width) = (p.lines.len(), p.left_indent_px, p.shaped_width_px);
            if to == from.0 || flow.y == from.1 {
                return;
            }
            let kind = PageSliceKind::Paragraph {
                block_idx: idx,
                line_start: from.0.min(lines),
                line_end: to.min(lines),
                image_start: from.0.saturating_sub(lines),
                image_end: to.saturating_sub(lines),
                src_y_px: units[from.0].0,
                is_first: units[from.0].0 == 0,
            };
            let h_px = q(flow.y) - q(from.1);
            flow.col_used = true;
            flow.page().slices.push(PageSlice {
                kind,
                x_px: left + indent,
                y_px: q(from.1),
                w_px: width - indent,
                h_px,
            });
        };
        let mut open = (0, self.y);
        let mut bare_breaks = Vec::new();
        let (mut i, mut attempted) = (0, None);
        while i < units.len() {
            let h = units[i].1;
            let first = attempted.replace(i) != Some(i) && i > 0;
            let line = para.lines.get(i);
            if first && line.is_some_and(|l| col_breaks.contains(&l.byte_start)) {
                close(self, open, i, (left, &para, &units));
                self.advance();
                self.col_break = self.col > 0;
                left = self.cols[self.col].0;
                open = (i, self.y);
            }
            // A trailing anchor waits for the next block. A second anchor
            // or a real paragraph mark is already content on the next page.
            if first && line.is_some_and(|l| breaks.binary_search(&l.byte_start).is_ok()) {
                close(self, open, i, (left, &para, &units));
                self.pending_break = h == 0. && i + 1 == units.len();
                if !self.pending_break {
                    self.new_page();
                    left = self.cols[self.col].0;
                }
                open = (i, self.y);
            }
            if let Some(line) = line.filter(|_| h == 0.) {
                let place = (
                    self.page().page_index,
                    left + para.left_indent_px,
                    q(self.y),
                );
                bare_breaks.push((line.byte_start, place, self.pending_break));
                i += 1;
                open = (i, self.y);
                continue;
            }
            let room = Self::line_room(self.cols[self.col], self.y, h, &self.excl);
            if room != (left, width, self.y) {
                close(self, open, i, (left, &para, &units));
                (left, width, self.y) = room;
                open = (i, self.y);
                if i < lines && width != para.shaped_width_px {
                    let prefix = (i > 0).then_some((&mut para, i));
                    let sec = Some(&self.secs[self.sec]);
                    para = shape_para(self.fonts, self.markup, src, width, &floating, sec, prefix);
                    units = para_units(&para);
                    lines = para.lines.len();
                }
            }
            let line = para.lines.get(i);
            let h = units[i].1;
            let on_line = |a: &&super::layout::InlineAnchor| {
                let at = extra.shown(a.byte_offset);
                line.is_some_and(|l| l.byte_start <= at && (at < l.byte_end || i + 1 == lines))
            };
            let refs = src.inline_anchors.iter().filter(on_line).map(|a| &a.kind);
            let notes = self.pending(refs);
            // Widow control: the line before the last goes on with it when the last does not
            // fit, while a line of the paragraph stays behind.
            let widow = src.flow.widow_control
                && (breaks.is_empty() && col_breaks.is_empty())
                && (i + 2 == lines && i > open.0)
                && h + units[i + 1].1 + f64::from(self.notes_need(&notes)) > self.avail();
            if widow
                || (h + f64::from(self.notes_need(&notes)) > self.avail()
                    && !(self.fresh() && open.0 == i))
            {
                close(self, open, i, (left, &para, &units));
                self.advance();
                left = self.cols[self.col].0;
                open = (i, self.y);
                continue;
            }
            i += 1;
            self.y += h;
            self.place_notes(notes);
        }
        // The equations of the paragraph go below its text, each on a line of its own; one alone
        // in a paragraph with no text takes the line of the paragraph.
        let indent = para.left_indent_px;
        let equations = docx.equations().iter();
        let equations = equations.filter(|e| Some(e.para_path.as_str()) == path);
        let size = para.buffer.metrics().font_size;
        let line_h = units.first().map_or(0., |u| u.1);
        let bare = text.is_empty() && units.len() == 1;
        for (nth, eq) in equations.enumerate() {
            let math_box = layout_equation(self.fonts, &eq.nodes, size);
            let w = math_box.width_px.ceil() as i32;
            let h = math_box.height_px().ceil() as i32 + 2 * EQUATION_PAD_PX;
            let mut floor = self.y;
            let on_line = nth == 0 && bare && f64::from(h) - line_h <= self.avail();
            if on_line {
                self.y -= line_h;
            } else if f64::from(h) > self.avail() && !self.fresh() {
                close(self, open, units.len(), (left, &para, &units));
                self.advance();
                left = self.cols[self.col].0;
                (open, floor) = ((units.len(), self.y), self.y);
                self.col_used = true;
            }
            let x = match eq.display {
                true => left + ((width - w) / 2).max(0),
                // Right of the caret of the line it shares.
                false => left + indent + if on_line { EQUATION_PAD_PX } else { 0 },
            };
            let rect_px = (x, q(self.y), w, h);
            self.page().equations.push(PageEquation {
                hit: RenderedObjectHit::new(
                    &eq.para_path,
                    idx,
                    ObjectKind::Equation,
                    &eq.target,
                    rect_px,
                ),
                rect_px,
                math_box,
                display: eq.display,
                latex: eq.latex.clone(),
            });
            self.y = (self.y + f64::from(h)).max(floor);
        }
        // Below them, the charts of the paragraph.
        let charts = path.and_then(|p| self.charts.get(p)).into_iter().flatten();
        for chart in charts {
            let WebSource::Chart(chart) = chart else {
                continue;
            };
            let object = chart.place(self.fonts, width);
            let (_, _, w, h) = object.rect;
            if f64::from(h) > self.avail() && !self.fresh() {
                close(self, open, units.len(), (left, &para, &units));
                self.advance();
                left = self.cols[self.col].0;
                open = (units.len(), self.y);
            }
            self.col_used = true;
            let rect_px = (left, q(self.y), w, h);
            let path = path.unwrap_or_default();
            let hit = RenderedObjectHit::new(path, idx, ObjectKind::Chart, &object.target, rect_px);
            self.page().charts.push(PageChart {
                hit,
                rect_px,
                paras: object.paras,
                figure: object.figure,
            });
            self.y += f64::from(h);
        }
        close(self, open, units.len(), (left, &para, &units));
        para.bare_breaks = bare_breaks;
        self.out.paras.insert(idx, para);
    }

    fn table(&mut self, idx: usize, src: &TableBlock) {
        // A table with no row, every one taken out by an export, takes no room.
        if src.rows.is_empty() {
            return;
        }
        let (_, width) = self.cols[self.col];
        if !self.fresh() {
            self.y += self.block_gap(idx);
        }
        while let Some(below) = self.band_end(1.) {
            self.y = f64::from(below);
        }
        let mut t = shape_table(
            self.fonts,
            src,
            width,
            self.markup,
            (self.docx.floating_anchors(), self.charts),
        );
        let visible: Vec<_> = (0..src.rows.len()).filter(|&r| t.row_hs[r] > 0).collect();
        if visible.is_empty() {
            return;
        }
        let headers: Vec<_> = visible
            .iter()
            .copied()
            .take_while(|&r| src.rows[r].tbl_header)
            .collect();
        let heads = headers.last().map_or(0, |&r| r + 1);
        let head_h: i32 = t.row_hs[..heads].iter().sum();
        type Rows = Vec<TableRowSlice>;
        let close = |flow: &mut Self, (left, top): (i32, f64), head: &[usize], rows: Rows| {
            if rows.is_empty() {
                return;
            }
            flow.col_used = true;
            let kind = PageSliceKind::Table {
                block_idx: idx,
                repeated_header_rows: head.to_vec(),
                rows,
            };
            let h_px = q(flow.y) - q(top);
            flow.page().slices.push(PageSlice {
                kind,
                x_px: left,
                y_px: q(top),
                w_px: width,
                h_px,
            });
        };
        let mut start = 0;
        let mut breaks = TableBreaks::default();
        while start < t.total_h_px - 1 {
            let capacity = q(self.sheet_geom().content_h);
            if breaks.capacity != capacity || breaks.edges.is_empty() {
                breaks = TableBreaks::new(&t, src, capacity);
            }
            let avail = q(self.y + self.avail()) - q(self.y);
            let mut repeat = if start >= head_h { head_h } else { 0 };
            let mut limit = start + avail - repeat;
            let (cut, notes) = loop {
                let safe = breaks.edges.partition_point(|&e| e <= limit);
                let edge = safe
                    .checked_sub(1)
                    .map_or(start, |i| breaks.edges[i].max(start));
                let crossing = |&(a, b): &(i32, i32)| a < limit && limit < b;
                let large =
                    limit > start && breaks.tall.iter().any(|&i| crossing(&breaks.units[i]));
                let mut cut = if large && !breaks.ties.iter().any(crossing) {
                    limit
                } else {
                    edge
                };
                let forced = cut == start;
                if forced {
                    let next = breaks.edges.partition_point(|&e| e <= start);
                    let first_safe = breaks.edges[next];
                    let first = breaks
                        .units
                        .iter()
                        .filter(|u| u.1 > start)
                        .map(|u| u.1)
                        .min()
                        .unwrap_or(first_safe);
                    if repeat > 0 && (first > limit || first_safe <= start + avail) {
                        repeat = 0;
                        limit = start + avail;
                        continue;
                    }
                    if !self.fresh() {
                        break (start, Vec::new());
                    }
                    // A single oversized text line still belongs on the fresh column.
                    // If its note cannot fit, place_notes carries complete note lines forward.
                    cut = if first_safe <= start + avail - repeat {
                        first_safe
                    } else {
                        limit.max(first).min(first_safe)
                    };
                }
                let refs = breaks
                    .notes
                    .iter()
                    .filter(|(y, _)| (start..cut).contains(y));
                let notes = self.pending(refs.clone().map(|&(_, a)| a));
                let room = start + avail - repeat - self.notes_need(&notes);
                if cut <= room || cut > limit {
                    if forced && breaks.ties.iter().any(|&(a, b)| a < cut && cut < b) {
                        t.stagger(src, cut, capacity);
                        breaks = TableBreaks::new(&t, src, capacity);
                        let refs = breaks
                            .notes
                            .iter()
                            .filter(|(y, _)| (start..cut).contains(y));
                        break (cut, self.pending(refs.map(|&(_, a)| a)));
                    }
                    break (cut, notes);
                }
                // Removing the last reference also releases its reserved note height.
                let last = refs.map(|n| n.0).max().unwrap_or(start);
                limit = room.max(last);
            };
            if cut == start {
                self.advance();
                continue;
            }
            let spans = |f: &&CellFootprint| {
                f.row_span > 1
                    && t.row_ys[f.row_start] < start
                    && start < t.bottom(f.row_start + f.row_span)
            };
            let masters = t.footprints.iter().filter(spans);
            let mut merges = masters.map(|f| (f.physical_col, f.physical_row)).collect();
            let mut rows = Vec::new();
            let first = visible.partition_point(|&r| t.bottom(r + 1) <= start);
            for &r in &visible[first..] {
                let y = t.row_ys[r];
                if y >= cut {
                    break;
                }
                rows.push(TableRowSlice {
                    row_idx: r,
                    clip_y_start: (start - y).max(0),
                    clip_y_end: (cut - y).min(t.row_hs[r]),
                    slice_y_offset: repeat + (y - start).max(0),
                    continued_vmerges: std::mem::take(&mut merges),
                });
            }
            let top = self.y;
            let last = cut == t.total_h_px - 1;
            self.y += f64::from(repeat + cut - start + i32::from(last));
            let head = if repeat > 0 { &headers[..] } else { &[] };
            close(self, (self.cols[self.col].0, top), head, rows);
            start = cut;
            self.place_notes(notes);
            if !last {
                self.advance();
            }
        }
        self.out.tables.insert(idx, t);
    }

    /// Endnotes follow the last body block, under their own rule, on as many pages as they need.
    fn endnotes(&mut self) {
        let docx = self.docx;
        let mut notes = docx.notes().iter().filter(|n| n.kind == NoteKind::Endnote);
        let mut next = notes.next();
        if next.is_some() {
            let y = q(self.y);
            let page = self.page();
            page.footnote_rule_y_px = page.footnote_rule_y_px.or(Some(y));
            self.y += f64::from(FOOTNOTE_RULE_GAP_PX);
        }
        let mut fresh = false;
        while let Some(note) = next {
            let g = self.geom;
            let mark = note.display_mark.as_str();
            let field = |_| String::new();
            let mut paras = story(
                self.fonts,
                &note.blocks,
                g.content_w,
                &field,
                Some(mark),
                None,
            );
            let mut continued = false;
            loop {
                let avail = self.avail().floor() as i32;
                let fit = take_fit(self.fonts, &mut paras, avail, g.content_w);
                let (h, y) = (stack_height(&fit), q(self.y));
                let placed = !fit.is_empty();
                if placed {
                    self.page().footnotes.push(PageFootnote {
                        kind: NoteKind::Endnote,
                        id: note.id,
                        display_mark: mark.to_string(),
                        continued,
                        rect_px: (g.left, y, g.content_w, h),
                        paragraphs: fit,
                    });
                    self.y += f64::from(h);
                    continued = true;
                }
                // A line that no page can hold is left out.
                if paras.is_empty() || (fresh && !placed) {
                    break;
                }
                self.new_page();
                fresh = true;
            }
            fresh = false;
            next = notes.next();
        }
    }

    /// Flushes the notes, then gives each page its section page count, and the page counts that
    /// its header and footer show. Returns those counts when they changed the room that a header
    /// or footer takes on its page.
    fn finish(mut self) -> (PageLayout, Option<Totals>) {
        let left = |carry: &[Pending]| carry.iter().map(|n| stack_height(&n.paras)).sum::<i32>();
        while !self.carry.is_empty() {
            let before = left(&self.carry);
            self.new_page();
            if left(&self.carry) == before {
                break;
            }
        }
        self.endnotes();
        let Self {
            fonts,
            docx,
            secs,
            images,
            mut out,
            ..
        } = self;
        let total = out.pages.len();
        let mut counts = vec![0u32; secs.len()];
        for page in &out.pages {
            counts[page.section_index] += 1;
        }
        let mut stale = false;
        for page in &mut out.pages {
            let (at, num) = (page.section_index, page.display_page_num);
            page.section_page_count = counts[at];
            let first = page.first_in_section;
            let even_odd = docx.even_and_odd_headers();
            let (_, header, footer) = resolve_slot_refs(secs, at, first, num, even_odd);
            if !header.into_iter().chain(footer).any(uses_totals) {
                continue;
            }
            let sheet = (at, first, num);
            let (header, footer, _, (x, y, w, h)) =
                sheet_stories(fonts, (docx, secs), images, sheet, (total, counts[at]));
            stale |= (x, y, w, q(h)) != page.content_rect_px;
            (page.header, page.footer) = (header, footer);
        }
        out.decorate(secs, self.blocks);
        // Balancing and vertical alignment may both move the host row.
        let mut placed = std::collections::HashSet::new();
        let anchors = docx.floating_anchors();
        for page in out.pages.iter_mut().filter(|_| !anchors.is_empty()) {
            for section in &page.sections {
                let mut g = Geom::of(&secs[section.index]);
                (g.top, g.content_h) = (page.content_rect_px.1, page.content_rect_px.3.into());
                for s in &page.slices[section.slices.clone()] {
                    let (i, rows) = match &s.kind {
                        PageSliceKind::Table {
                            block_idx, rows, ..
                        } => (*block_idx, rows),
                        _ => continue,
                    };
                    let CanvasBlock::Table(src) = &self.blocks[i] else {
                        continue;
                    };
                    let t = &out.tables[&i];
                    let col = section.columns.iter().find(|c| c.0 == s.x_px).unwrap();
                    let row = &rows[0];
                    let y = s.y_px + row.slice_y_offset;
                    let origin = (s.x_px, y - t.row_ys[row.row_idx] - row.clip_y_start);
                    let band = y..s.y_px + s.h_px;
                    t.visit_band(src, origin, band, &mut |p, para, _, y, clip| {
                        let path = p.orig_path.as_deref();
                        let here = |a: &&FloatingAnchor| Some(a.anchor_path.as_str()) == path;
                        let mut lines = para.lines(para.y_offset_px - y);
                        let visible = |&(a, b): &(i32, i32)| a < clip.end && b > clip.start;
                        let Some((y, _)) = lines.find(visible) else {
                            return;
                        };
                        for a in anchors.iter().filter(here) {
                            if placed.insert((&a.anchor_path, a.drawing_index)) {
                                let host = (i, p.images.as_slice());
                                let (float, _) = page_float(fonts, docx, a, host, &g, *col, y);
                                page.floats.push(float);
                            }
                        }
                    });
                }
            }
        }
        let last = out.pages.last();
        out.total_height_px = last.map_or(0, |p| p.sheet_y_px.saturating_add(p.height_px));
        out.max_page_w_px = out.pages.iter().map(|p| p.width_px).max().unwrap_or(0);
        out.place_objects(self.blocks);
        (out, stale.then_some((total, counts)))
    }
}

/// Lay out physical sheets in the requested revision view while keeping the draft editable.
pub fn paginate(
    fonts: &mut FontSystem,
    blocks: &[CanvasBlock],
    docx: &DocxDocument,
    markup: MarkupView,
) -> PageLayout {
    let docx_charts = (docx, &chart_sources(docx));
    let mut layout = paginate_with(fonts, blocks, docx_charts, markup, HashMap::new());
    layout.settle_bookmarks(blocks, docx);
    layout
}

/// A bookmarked paragraph in parts on several pages or columns.
struct Parted {
    src: *const ParaBlock,
    path: String,
    names: Vec<String>,
    /// The text as shown, and where the page breaks in it end.
    text: String,
    breaks: Vec<usize>,
    /// The byte each part starts at, with its place as in [`PageLayout::bookmark_targets`].
    parts: Vec<(usize, (usize, f32, f32))>,
}

impl Parted {
    /// The part the bookmark `name` starts in.
    fn part_of(&self, docx: &DocxDocument, name: &str) -> Option<usize> {
        let mut own = docx.bookmarks().iter();
        let own = own.find(|b| b.name == name && b.story == docx.main_part())?;
        if own.start_path.as_ref() != Some(&self.path) {
            return None;
        }
        // The text between two page breaks holds the bookmark. The engine leaves the breaks
        // out of its count of characters; the text of a cell does not show them.
        let nth = own.page_breaks_before.min(self.breaks.len());
        let from = nth.checked_sub(1).map_or(0, |i| self.breaks[i]);
        let to = self.breaks.get(nth).map_or(self.text.len(), |end| end - 1);
        let before = self.text[..from].chars().count() - nth;
        let mut chars = self.text[from..to].char_indices();
        let at = chars.nth(own.start_char?.saturating_sub(before));
        let at = at.map_or(to, |(at, _)| from + at);
        Some(self.parts.partition_point(|p| p.0 <= at).saturating_sub(1))
    }
}

impl PageLayout {
    /// The shaped paragraphs that can be laid out on other pages as they are. A floating drawing
    /// may have cut the lines of any paragraph.
    pub(super) fn plain_paras(mut self, blocks: &[CanvasBlock]) -> HashMap<usize, PaginatedPara> {
        let whole = self.pages.iter().all(|page| page.floats.is_empty());
        let plain = |i: &usize| matches!(&blocks[*i], CanvasBlock::Paragraph(p) if p.plain());
        self.paras.retain(|i, _| whole && plain(i));
        self.paras
    }

    /// Moves the target of each bookmark in a paragraph that a page break parts to the part it
    /// starts in.
    fn settle_bookmarks(&mut self, blocks: &[CanvasBlock], docx: &DocxDocument) {
        let mut all: Vec<Parted> = Vec::new();
        let marked = matches!(self.markup, MarkupView::All | MarkupView::Original);
        let mut add = |src: &ParaBlock, buffer: &Buffer, breaks: &[usize], at, (page, x, y)| {
            let place = (page, x as f32 * 0.75, y as f32 * 0.75);
            if let Some(known) = all.iter_mut().find(|p| std::ptr::eq(p.src, src)) {
                known.parts.push((at, place));
            } else if let Some(path) = &src.orig_path {
                all.push(Parted {
                    src,
                    path: path.clone(),
                    names: src.bookmarks.clone(),
                    text: buffer_text(buffer),
                    breaks: breaks.to_vec(),
                    parts: vec![(at, place)],
                });
            }
        };
        // The text of a paragraph shown with its deletions is not what the engine counts.
        let wanted = |p: &ParaBlock| !p.bookmarks.is_empty() && !(marked && p.has_revisions);
        for page in &self.pages {
            for slice in &page.slices {
                match (&slice.kind, &blocks[slice.kind.block_idx()]) {
                    (
                        PageSliceKind::Paragraph {
                            block_idx,
                            line_start,
                            line_end,
                            ..
                        },
                        CanvasBlock::Paragraph(p),
                    ) if wanted(p) && line_start < line_end => {
                        let para = &self.paras[block_idx];
                        let at = para.lines[*line_start].byte_start;
                        let place = (page.page_index, slice.x_px, slice.y_px);
                        add(p, &para.buffer, &para.offsets.breaks, at, place);
                    }
                    (
                        PageSliceKind::Table {
                            block_idx, rows, ..
                        },
                        CanvasBlock::Table(src),
                    ) => {
                        let t = &self.tables[block_idx];
                        for (from, to, offset) in t.content_bands(&[], rows) {
                            let y = slice.y_px + offset;
                            let (origin, band) = ((slice.x_px, y - from), y..y + to - from);
                            t.visit_band(src, origin, band, &mut |p, para, x, y, band| {
                                if !wanted(p) {
                                    return;
                                }
                                let mut lines = para.lines(para.y_offset_px - y).enumerate();
                                if let Some((nth, (top, _))) =
                                    lines.find(|(_, (top, _))| band.contains(top))
                                {
                                    let starts = line_starts(&para.buffer);
                                    let at = starts[para.visible_lines.start + nth];
                                    add(p, &para.buffer, &[], at, (page.page_index, x, top));
                                }
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        for (idx, para) in &self.paras {
            if let CanvasBlock::Paragraph(p) = &blocks[*idx] {
                for &(at, place, pending) in para.bare_breaks.iter().filter(|_| wanted(p)) {
                    // What is behind a trailing break is at the top of the page after it.
                    let next = self.pages.get(place.0 + 1).filter(|_| pending);
                    let place = next.map_or(place, |page| {
                        let (x, y, ..) = page.content_rect_px;
                        (page.page_index, x + para.left_indent_px, y)
                    });
                    add(p, &para.buffer, &para.offsets.breaks, at, place);
                }
            }
        }
        for para in all.iter_mut().filter(|p| p.parts.len() > 1) {
            para.parts.sort_by_key(|part| part.0);
            for name in &para.names {
                if let Some(part) = para.part_of(docx, name) {
                    let place = para.parts[part].1;
                    self.bookmark_targets.insert(name.clone(), place);
                }
            }
        }
    }
}

/// [`paginate`] with the charts of the document already read, and the paragraphs `ready` shaped.
pub(super) fn paginate_with(
    fonts: &mut FontSystem,
    blocks: &[CanvasBlock],
    docx: (&DocxDocument, &ObjectSources),
    markup: MarkupView,
    ready: HashMap<usize, PaginatedPara>,
) -> PageLayout {
    let mut images = HashMap::new();
    let (out, stale) = flow_pages(fonts, blocks, docx, markup, (&mut images, ready), None);
    // A header or footer that shows a page count takes another height with the final counts:
    // the pages are laid out once more with the room it then takes.
    match stale {
        Some(totals) => {
            let shaped = (&mut images, out.plain_paras(blocks));
            flow_pages(fonts, blocks, docx, markup, shaped, Some(totals)).0
        }
        None => out,
    }
}

/// One run of the flow for [`paginate`]; see [`Flow::finish`] for what it returns.
fn flow_pages(
    fonts: &mut FontSystem,
    blocks: &[CanvasBlock],
    (docx, charts): (&DocxDocument, &ObjectSources),
    markup: MarkupView,
    (images, ready): (&mut ImageCache, HashMap<usize, PaginatedPara>),
    totals: Option<Totals>,
) -> (PageLayout, Option<Totals>) {
    let fallback = [SectionSetup::default()];
    let secs = match docx.sections() {
        [] => &fallback[..],
        secs => secs,
    };
    let mut flow = Flow {
        fonts,
        blocks,
        docx,
        charts,
        negative_table_gap: blocks.iter().any(
            |b| matches!(b, CanvasBlock::Paragraph(p) if p.after_lines.is_some_and(|l| l < 0)),
        ),
        secs,
        markup,
        out: PageLayout {
            markup,
            pages: Vec::new(),
            total_height_px: 0,
            max_page_w_px: 0,
            bookmark_targets: HashMap::new(),
            paras: HashMap::new(),
            tables: HashMap::new(),
        },
        sec: 0,
        geom: Geom::of(&secs[0]),
        y: 0.,
        body_h: 0.,
        pending_break: false,
        carry: Vec::new(),
        cols: columns_px(&secs[0], &Geom::of(&secs[0])),
        col: 0,
        col_top: 0.,
        col_used: false,
        col_break: false,
        sec_from: 0,
        excl: Vec::new(),
        images,
        ready,
        totals,
    };
    flow.new_page();
    for (idx, block) in blocks.iter().enumerate() {
        let ends_section = match block {
            CanvasBlock::Paragraph(p) => {
                let end = p.orig_path.is_some() && p.orig_path == secs[flow.sec].end_para_path;
                let boundary = end
                    && p.runs.is_empty()
                    && p.inline_anchors.is_empty()
                    && p.images.is_empty()
                    && p.web_objects.is_empty()
                    && !matches!(docx.blocks().get(idx), Some(BodyBlock::Paragraph(data)) if !data.segments.is_empty());
                if !boundary {
                    if flow.pending_break {
                        flow.new_page();
                    }
                    flow.paragraph(idx, p);
                }
                end
            }
            CanvasBlock::Table(t) => {
                if flow.pending_break && !t.rows.is_empty() {
                    flow.new_page();
                }
                flow.table(idx, t);
                false
            }
        };
        if ends_section && flow.sec + 1 < secs.len() && idx + 1 < blocks.len() {
            let before = flow.geom;
            let (next, top) = (flow.col + 1, flow.col_top);
            let next_column = secs[flow.sec + 1].break_type == SectionBreakType::NextColumn;
            flow.col_break |= next_column;
            flow.end_section();
            flow.sec += 1;
            flow.geom = Geom::of(&secs[flow.sec]);
            flow.cols = columns_px(&secs[flow.sec], &flow.geom);
            // A continuous break stays on the page while the paper is the same; the first line
            // that does not fit then opens the section's own first page.
            let same_paper =
                (before.width_px, before.height_px) == (flow.geom.width_px, flow.geom.height_px);
            if same_paper && next_column && next < flow.cols.len() {
                flow.y = top;
                flow.begin_columns();
                flow.col = next;
                flow.col_break = true;
            } else if secs[flow.sec].break_type != SectionBreakType::Continuous || !same_paper {
                flow.new_page();
            } else {
                flow.begin_columns();
            }
        }
    }
    flow.end_section();
    // A trailing break at the end of the document opens no page unless a reference needs it.
    if flow.pending_break && flow.pending_page_is_referenced() {
        flow.new_page();
    }
    flow.finish()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeaderFooterBandHit {
    pub section_index: usize,
    pub kind: HeaderFooterKind,
    pub slot: HeaderFooterSlot,
    /// Sheet-relative, like the story's own rectangle.
    pub rect_px: (i32, i32, i32, i32),
    pub has_content: bool,
}

impl PageSheet {
    pub fn story_band(&self, kind: HeaderFooterKind) -> HeaderFooterBandHit {
        let (_, top, _, height) = self.content_rect_px;
        let (y, h, story) = match kind {
            HeaderFooterKind::Header => (0, top, &self.header),
            HeaderFooterKind::Footer => (top + height, self.height_px - top - height, &self.footer),
        };
        let has_content = story.as_ref().is_some_and(|s| {
            s.blocks.iter().any(|b| match b {
                StoryBlock::Table { .. } => true,
                StoryBlock::Paragraph(p) => {
                    !p.images.is_empty() || p.runs.iter().any(|r| !r.text.is_empty())
                }
            })
        });
        HeaderFooterBandHit {
            section_index: self.section_index,
            kind,
            slot: self.story_slot,
            rect_px: (0, y, self.width_px, h),
            has_content,
        }
    }
}

impl PaginatedTable {
    // A master crossing physical rows has one content band per page fragment.
    pub(crate) fn content_bands(
        &self,
        heads: &[usize],
        rows: &[TableRowSlice],
    ) -> Vec<(i32, i32, i32)> {
        let mut bands: Vec<(i32, i32, i32)> = Vec::new();
        for (r, from, to, offset) in self.row_bands(heads, rows) {
            let y = self.row_ys[r];
            if let Some(last) = bands.last_mut().filter(|last| last.1 == y + from) {
                last.1 = y + to;
            } else {
                bands.push((y + from, y + to, offset));
            }
        }
        bands
    }

    /// Original row, clip start/end within that row and Y inside the slice.
    pub fn row_bands(
        &self,
        heads: &[usize],
        rows: &[TableRowSlice],
    ) -> Vec<(usize, i32, i32, i32)> {
        let mut top = 0;
        let repeated = heads.iter().map(|&r| {
            let y = top;
            top += self.row_hs[r];
            (r, 0, self.row_hs[r], y)
        });
        repeated
            .chain(
                rows.iter()
                    .map(|r| (r.row_idx, r.clip_y_start, r.clip_y_end, r.slice_y_offset)),
            )
            .collect()
    }
}

impl PageLayout {
    pub fn header_footer_band_at(&self, page_x: i32, page_y: i32) -> Option<HeaderFooterBandHit> {
        let page = self.pages.get(self.page_at_y(page_y))?;
        let x = page_x - (self.max_page_w_px - page.width_px) / 2;
        let y = page_y - page.sheet_y_px;
        [HeaderFooterKind::Header, HeaderFooterKind::Footer]
            .map(|k| page.story_band(k))
            .into_iter()
            .find(|b| {
                let (l, t, w, h) = b.rect_px;
                (l..l + w).contains(&x) && (t..t + h).contains(&y)
            })
    }

    pub fn hit_test_object(
        &self,
        x: i32,
        y: i32,
        include_behind: bool,
    ) -> Option<RenderedObjectHit> {
        let page = self.pages.get(self.page_at_y(y))?;
        page.objects
            .iter()
            .rev()
            .find(|o| o.contains(x, y, include_behind))
            .cloned()
    }

    /// Resolve positions after balancing and vertical alignment, in paint order.
    fn place_objects(&mut self, blocks: &[CanvasBlock]) {
        for page in &mut self.pages {
            let dx = (self.max_page_w_px - page.width_px) / 2;
            let dy = page.sheet_y_px;
            let objects = &mut page.objects;
            let mut add = |hit: &mut RenderedObjectHit, (x, y, w, h)| {
                hit.rect_doc_px = (x + dx, y + dy, w, h);
                hit.z_order = objects.len();
                objects.push(hit.clone());
            };
            for f in &mut page.floats {
                if f.behind_doc {
                    add(&mut f.hit, f.rect_px);
                }
            }
            for slice in &page.slices {
                let (x, y) = (slice.x_px, slice.y_px);
                match &slice.kind {
                    PageSliceKind::Paragraph {
                        block_idx,
                        image_start,
                        image_end,
                        src_y_px,
                        ..
                    } => {
                        let CanvasBlock::Paragraph(p) = &blocks[*block_idx] else {
                            continue;
                        };
                        for i in *image_start..*image_end {
                            let (ix, iy, w, h) = self.paras[block_idx].image_rects[i];
                            if w > 0 {
                                let rect = (x + ix, y + iy - src_y_px, w, h);
                                add(
                                    &mut RenderedObjectHit::image(
                                        p,
                                        &p.images[i],
                                        *block_idx,
                                        rect,
                                    ),
                                    rect,
                                );
                            }
                        }
                    }
                    PageSliceKind::Table {
                        block_idx,
                        repeated_header_rows,
                        rows,
                    } => {
                        let CanvasBlock::Table(src) = &blocks[*block_idx] else {
                            continue;
                        };
                        let t = &self.tables[block_idx];
                        for (from, to, offset) in t.content_bands(repeated_header_rows, rows) {
                            let band = y + offset..y + offset + to - from;
                            t.visit_band(
                                src,
                                (x, y + offset - from),
                                band,
                                &mut |p, para, x, y, clip| {
                                    for (image, &(ix, iy, w, h)) in
                                        p.images.iter().zip(&para.image_rects)
                                    {
                                        let top = (y + iy).max(clip.start);
                                        let bottom = (y + iy + h).min(clip.end);
                                        if bottom > top && w > 0 {
                                            let rect = (x + ix, top, w, bottom - top);
                                            add(
                                                &mut RenderedObjectHit::image(
                                                    p, image, *block_idx, rect,
                                                ),
                                                rect,
                                            );
                                        }
                                    }
                                    let path = p.orig_path.as_deref().unwrap_or_default();
                                    for chart in &para.charts {
                                        let (ix, iy, w, h) = chart.rect;
                                        let top = (y + iy).max(clip.start);
                                        let bottom = (y + iy + h).min(clip.end);
                                        if bottom > top {
                                            let rect = (x + ix, top, w, bottom - top);
                                            let mut hit = RenderedObjectHit::new(
                                                path,
                                                *block_idx,
                                                chart.kind,
                                                &chart.target,
                                                rect,
                                            );
                                            add(&mut hit, rect);
                                        }
                                    }
                                },
                            );
                        }
                    }
                }
            }
            for e in &mut page.equations {
                add(&mut e.hit, e.rect_px);
            }
            for c in &mut page.charts {
                add(&mut c.hit, c.rect_px);
            }
            for f in page.floats.iter_mut().filter(|f| !f.behind_doc) {
                add(&mut f.hit, f.rect_px);
            }
        }
    }
}

#[cfg(test)]
mod w1b {
    use super::*;

    #[test]
    fn columns_and_sheet_geometry_are_bounded_before_layout() {
        let mut sec = SectionSetup {
            width_twips: u32::MAX,
            height_twips: 0,
            ..Default::default()
        };
        sec.margins.left_twips = u32::MAX;
        sec.margins.gutter_twips = u32::MAX;
        sec.margins.top_twips = i32::MIN;
        sec.margins.bottom_twips = i32::MIN;
        sec.columns.num = u16::MAX;
        sec.columns.space_twips = u32::MAX;
        let geom = Geom::of(&sec);
        assert_eq!((geom.width_px, geom.height_px, geom.top), (2112, 96, 2112));
        assert_eq!(columns_px(&sec, &geom).len(), 45);
        sec.columns.equal_width = false;
        sec.columns.cols = vec![
            bitefoundry_docx::ColumnSpec {
                width_twips: u32::MAX,
                space_twips: u32::MAX
            };
            100
        ];
        for count in [0, u16::MAX] {
            sec.columns.num = count;
            let columns = columns_px(&sec, &geom);
            assert_eq!(columns.len(), 45);
            assert!(columns
                .iter()
                .all(|&(x, w)| x <= geom.left + geom.content_w && w > 0));
        }
        let doc = DocxDocument::create_blank().unwrap();
        let (_, _, _, (_, top, _, h)) = sheet_stories(
            &mut FontSystem::new(),
            (&doc, &[sec]),
            &mut ImageCache::new(),
            (0, true, 1),
            (1, 1),
        );
        assert_eq!((top, h), (2112, 1.));
    }

    #[test]
    fn negative_gap_can_lose_a_feasible_target_at_the_next_pixel() {
        let fits = |target: f64| {
            let (mut used, mut col) = (0., 0);
            for (gap, h) in [(0., 10.), (0., 2.), (-9., 10.), (0., 6.), (0., 9.)] {
                if used > 0. && used + gap + h > target && col < 2 {
                    col += 1;
                    used = 0.;
                }
                used += h + if used == 0. { 0. } else { gap };
                if used > target {
                    return false;
                }
            }
            true
        };
        assert!(fits(11.) && !fits(12.));
        assert_eq!(balance_target(9, 16., false, fits), Some(10.));
        for t in 1..=101 {
            let fits = |h| h >= f64::from(t);
            assert_eq!(
                balance_target(1, 100., true, fits),
                balance_target(1, 100., false, fits)
            );
        }
    }

    #[test]
    fn opposing_floats_intersect_and_rescan_at_first_bottom() {
        let left = Excl {
            x0: 0,
            x1: 100,
            y0: 0,
            y1: 90,
            side: Some(WrapSide::Right),
        };
        let right = Excl {
            x0: 250,
            x1: 400,
            y0: 0,
            y1: 70,
            side: Some(WrapSide::Left),
        };
        let room = |floats: &[Excl]| Flow::line_room((0, 400), 0., 16., floats);
        assert_eq!(room(&[left, right]), (100, 150, 0.));
        let wide = Excl { x0: 120, ..right };
        assert_eq!(room(&[wide, left]), (100, 300, 70.));
        let full = Excl {
            y0: 80,
            y1: 120,
            side: None,
            ..right
        };
        assert_eq!(room(&[left, full, wide]), (0, 400, 120.));
    }

    #[test]
    fn note_splitting_consumes_complete_utf8_and_hard_breaks() {
        let mut fonts = FontSystem::new();
        let text = "한글\r\n😀 abc ".repeat(8);
        let runs = vec![StyledRunInput {
            text: text.clone(),
            ..Default::default()
        }];
        let mut paras = vec![story_para(&mut fonts, runs, ParagraphAlign::Left, 120)];
        let mut remaining = text.len();
        let mut rebuilt = String::new();
        while !paras.is_empty() {
            let fit = take_fit(&mut fonts, &mut paras, 55, 120);
            for p in fit {
                rebuilt.push_str(&super::super::layout::runs_text(&p.runs));
            }
            let next = paras
                .iter()
                .flat_map(|p| &p.runs)
                .map(|r| r.text.len())
                .sum();
            assert!(next < remaining);
            remaining = next;
        }
        assert_eq!(rebuilt, text);
    }
}
