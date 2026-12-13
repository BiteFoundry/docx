//! Viewport geometry, pixel painting and terminal graphics encoding for the canvas.

use std::io::{self, Write};
use std::ops::Range;

use super::chrome_contract::CanvasProjection;
use bitefoundry_docx::{BorderSpec, CellBorders, CellFootprint, WatermarkSpec};
use bitefoundry_media::CanvasBandGeom;
use cosmic_text::{Attrs, Buffer, Color, Edit, Family, FontSystem, Metrics, Shaping, SwashCache};
use ratatui::layout::Rect as CellRect;
use unicode_width::UnicodeWidthChar;

use super::image::{blit, blit_clipped, ImageItem, EMU_PER_PX};
use super::layout::{
    cursor_at, decorations, glyph_highlight, glyph_shading, leader_spans, line_offset,
    parse_hex_color, run_leaders, watermark_buffer, BoxPaint, CanvasBlock, CanvasDoc, Focus,
    InlineAnchorKind, InstalledFonts, LeaderSpan, MarkupView, ParaBlock, INK, META_BOLD, META_TAB,
    PAGE_BREAK_H,
};
use super::math_layout::paint_math_box_rgba;
use super::paginate::{
    PageLayout, PageSheet, PageSlice, PageSliceKind, PaginatedCellPara, PaginatedTable,
    ResolvedStoryPara, StoryBlock, CHART_FILL_RGB, EQUATION_PAD_PX, FLOAT_PAD_PX,
    FOOTNOTE_RULE_GAP_PX,
};
use super::table::TableBlock;

/// Border of the focused table cell and outline of the selected image.
const FOCUS_BORDER: [u8; 4] = [0x25, 0x63, 0xEB, 0xFF];
const REVISION_BAR: [u8; 4] = [0xB9, 0x1C, 0x1C, 0xFF];
const COMMENT_MARK: [u8; 4] = [0xF5, 0x9E, 0x0B, 0xFF];
/// Wash over a table row with a pending tracked deletion, while all markup shows.
const DELETED_ROW_WASH: Color = Color::rgba(0xB9, 0x1C, 0x1C, 0x30);

/// The colours of the desk, the paper and what the canvas itself draws on it. They are only
/// painted: no colour of a palette reaches the document or a PDF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaperPalette {
    pub desk: [u8; 4],
    pub shadow: [u8; 4],
    pub paper: [u8; 4],
    /// Edge of the paper, and a border or rule the document gives no colour.
    pub border: [u8; 4],
    /// Tint of the first row of a table that has no fill of its own.
    pub header: [u8; 4],
    pub placeholder: [u8; 4],
    /// Text that sets no colour.
    pub ink: Color,
    /// Headers and footers in the print view.
    pub muted: Color,
    pub cursor: Color,
    pub select_bg: Color,
    pub select_fg: Color,
    /// The marks of `F8`.
    pub invisible: [u8; 4],
    /// Background and text of the sidebar's terminal cells.
    pub sidebar: ((u8, u8, u8), (u8, u8, u8)),
}

impl PaperPalette {
    pub const LIGHT: Self = Self {
        desk: super::pixel_ui::StudioPalette::LIGHT.desk_bg,
        shadow: [0xCB, 0xD5, 0xE1, 0xFF],
        paper: super::pixel_ui::StudioPalette::LIGHT.paper_bg,
        border: super::pixel_ui::StudioPalette::LIGHT.paper_border,
        header: [0xF8, 0xFA, 0xFC, 0xFF],
        placeholder: [0xF1, 0xF5, 0xF9, 0xFF],
        ink: INK,
        muted: Color::rgb(0x64, 0x74, 0x8B),
        cursor: Color::rgb(0x1D, 0x4E, 0xD8),
        select_bg: Color::rgb(0xBF, 0xDB, 0xFE),
        select_fg: Color::rgb(0x0F, 0x17, 0x2A),
        invisible: [0x9C, 0xA3, 0xAF, 0xFF],
        sidebar: ((241, 245, 249), (30, 41, 59)),
    };
    /// `Alt+D`: light ink on dark paper.
    pub const DARK: Self = Self {
        desk: super::pixel_ui::StudioPalette::DARK.desk_bg,
        shadow: [0x33, 0x41, 0x55, 0xFF],
        paper: super::pixel_ui::StudioPalette::DARK.paper_bg,
        border: super::pixel_ui::StudioPalette::DARK.paper_border,
        header: [0x33, 0x41, 0x55, 0xFF],
        placeholder: [0x33, 0x41, 0x55, 0xFF],
        ink: Color::rgb(0xE2, 0xE8, 0xF0),
        muted: Color::rgb(0x94, 0xA3, 0xB8),
        cursor: Color::rgb(0x60, 0xA5, 0xFA),
        select_bg: Color::rgb(0x1D, 0x4E, 0xD8),
        select_fg: Color::rgb(0xF8, 0xFA, 0xFC),
        invisible: [0x64, 0x74, 0x8B, 0xFF],
        sidebar: ((30, 41, 59), (226, 232, 240)),
    };

    pub fn of(dark: bool) -> &'static Self {
        if dark {
            &Self::DARK
        } else {
            &Self::LIGHT
        }
    }

    /// Ink of the text on `fill`, or on the paper: a light fill keeps its dark ink on the dark
    /// paper too.
    pub(crate) fn ink_on(&self, fill: Option<[u8; 4]>) -> Color {
        match fill {
            Some([r, g, b, _]) => {
                let linear = |c: u8| {
                    let v = f32::from(c) / 255.;
                    if v <= 0.04045 {
                        v / 12.92
                    } else {
                        ((v + 0.055) / 1.055).powf(2.4)
                    }
                };
                let luminance = 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b);
                if luminance < 0.179 {
                    Self::DARK.ink
                } else {
                    Self::LIGHT.ink
                }
            }
            None => self.ink,
        }
    }
}

/// How the canvas is painted, beyond what the document says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CanvasLook {
    pub editing_story: Option<(
        usize,
        bitefoundry_docx::HeaderFooterKind,
        bitefoundry_docx::HeaderFooterSlot,
    )>,
    /// `Alt+D`.
    pub dark_paper: bool,
    /// `F8`: marks for spaces, tabs, line breaks and paragraph ends.
    pub show_invisibles: bool,
}

/// What the print view paints that is neither body text nor look.
#[derive(Debug, Clone, Copy, Default)]
pub struct PageMarks<'a> {
    /// Text watermark behind every page.
    pub watermark: Option<&'a WatermarkSpec>,
    /// A content control has the keyboard: its paragraph gets a bar in place of the caret.
    pub control: bool,
}

/// Width of the bar beside the paragraph of the content control that has the keyboard.
const CONTROL_BAR_W: i32 = 4;

fn luma(c: Color) -> u32 {
    (u32::from(c.r()) * 299 + u32::from(c.g()) * 587 + u32::from(c.b()) * 114) / 1000
}

/// The colour that text of `color` is drawn in where the ink is `ink`: with a light ink the
/// backdrop is dark, and text too dark to read there is drawn in the ink.
pub(crate) fn legible(ink: Color, color: Color) -> Color {
    if luma(ink) >= 128 && luma(color) < 64 {
        Color::rgba(ink.r(), ink.g(), ink.b(), color.a())
    } else {
        color
    }
}

/// The marks of `F8`, drawn as pixels so that they need no font: a tab, a line break and the
/// end of a paragraph. A space is a dot.
type Mark = &'static [&'static str];
const TAB_MARK: Mark = &["....#..", ".....#.", "#######", ".....#.", "....#.."];
const BREAK_MARK: Mark = &[
    "......#", "..#...#", ".#....#", "#######", ".#.....", "..#....",
];
const PILCROW_MARK: Mark = &[
    ".#####", "###.#.", "###.#.", ".##.#.", "..#.#.", "..#.#.", "..#.#.", "..#.#.",
];
const PAPER_TOP: i32 = 16;
const PAD_Y: i32 = 28;

/// The one mapping between terminal cells, canvas pixels and document coordinates. Painting,
/// mouse hit-testing and the hardware (IME) cursor all go through it.
///
/// Document coordinates are pixels relative to the top-left of the text column, unscrolled.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportTransform {
    pub term_w: u16,
    pub term_h: u16,
    pub cell_w: u32,
    pub cell_h: u32,
    /// Width of the docked left sidebar in cells; `0` when closed.
    pub sidebar_w: u16,
    pub origin_row: u16,
    pub canvas_col0: u16,
    pub canvas_cols: u16,
    pub canvas_rows: u16,
    pub px_w: u32,
    pub px_h: u32,
    pub paper_x: i32,
    pub paper_w: i32,
    pub text_x: i32,
    pub text_w: f32,
    pub scroll_y_px: i32,
    pub(super) web: Option<CanvasProjection>,
}

impl ViewportTransform {
    pub fn band_geom(&self) -> CanvasBandGeom {
        CanvasBandGeom {
            origin_col: self.canvas_col0,
            origin_row: self.origin_row,
            cols: self.canvas_cols,
            rows: self.canvas_rows,
            px_w: self.px_w,
            cell_h: self.cell_h as u16,
        }
    }

    pub fn new(
        term: (u16, u16),
        cell_px: (u16, u16),
        sidebar_open: bool,
        scroll_y_px: i32,
    ) -> Self {
        let sidebar_w = if sidebar_open && term.0 >= 30 {
            32u16.min(term.0 / 3)
        } else {
            0
        };
        let rect = CellRect::new(sidebar_w, 1, term.0 - sidebar_w, term.1.saturating_sub(2));
        Self {
            sidebar_w,
            ..Self::from_rect(term, cell_px, rect, scroll_y_px)
        }
    }

    pub fn from_rect(
        term: (u16, u16),
        cell_px: (u16, u16),
        doc: CellRect,
        scroll_y_px: i32,
    ) -> Self {
        let (term_w, term_h) = term;
        let cell_w = u32::from(cell_px.0.max(4));
        let cell_h = u32::from(cell_px.1.max(8));
        let (canvas_cols, canvas_rows) = (doc.width, doc.height);
        let px_w = u32::from(canvas_cols) * cell_w;
        let px_h = u32::from(canvas_rows) * cell_h;
        let paper_w = (px_w as i32 - 40).clamp(220, 880);
        let paper_x = ((px_w as i32 - paper_w) / 2).max(0);
        let pad_x = 44.min(paper_w / 8);
        Self {
            term_w,
            term_h,
            cell_w,
            cell_h,
            sidebar_w: 0,
            web: None,
            origin_row: doc.y,
            canvas_col0: doc.x,
            canvas_cols,
            canvas_rows,
            px_w,
            px_h,
            paper_x,
            paper_w,
            text_x: paper_x + pad_x,
            text_w: (paper_w - pad_x * 2) as f32,
            scroll_y_px,
        }
    }

    pub fn viewport_px(&self) -> [f64; 2] {
        [self.px_w.into(), self.px_h.into()]
    }

    pub(super) fn web_size(&self, height: i32) -> [f64; 2] {
        [self.paper_w.into(), (height + 2 * PAD_Y).into()]
    }

    pub(super) fn web_point(&self, x: i32, y: i32) -> [f64; 2] {
        [(self.text_x - self.paper_x + x).into(), (PAD_Y + y).into()]
    }

    /// Projection for Continuous overlays in the same text-local coordinates as canvas_to_doc.
    pub fn text_projection(&self) -> CanvasProjection {
        if let Some(mut web) = self.web {
            let [l, t] = self.web_point(0, 0);
            web.origin[0] += web.scale * l;
            web.origin[1] += web.scale * t;
            web
        } else {
            let (x, y) = self.doc_to_canvas(0, 0);
            let mut view =
                CanvasProjection::new(self.viewport_px(), self.viewport_px(), 1., [0.; 2]);
            view.origin = [x.into(), y.into()];
            view
        }
    }
    pub fn doc_to_canvas(&self, x: i32, y: i32) -> (i32, i32) {
        if let Some(web) = self.web {
            let [x, y] = web.screen(self.web_point(x, y));
            return (x.round() as i32, y.round() as i32);
        }
        (self.text_x + x, PAPER_TOP + PAD_Y + y - self.scroll_y_px)
    }
    pub fn canvas_to_doc(&self, x: impl Into<f64>, y: impl Into<f64>) -> (i32, i32) {
        let (x, y) = (x.into(), y.into());
        if let Some(web) = self.web {
            let [x, y] = web.doc([x, y]);
            let [left, top] = self.web_point(0, 0);
            return ((x - left).floor() as i32, (y - top).floor() as i32);
        }
        (
            x.floor() as i32 - self.text_x,
            y.floor() as i32 - PAPER_TOP - PAD_Y + self.scroll_y_px,
        )
    }
    /// Exact cell centre, including the half pixel on an odd-sized grid.
    pub fn cell_to_canvas(&self, col: u16, row: u16) -> Option<(f64, f64)> {
        let x = col.checked_sub(self.canvas_col0)?;
        let y = row.checked_sub(self.origin_row)?;
        (x < self.canvas_cols && y < self.canvas_rows).then(|| {
            (
                (f64::from(x) + 0.5) * f64::from(self.cell_w),
                (f64::from(y) + 0.5) * f64::from(self.cell_h),
            )
        })
    }

    /// Document point under the centre of terminal cell `(col, row)`; `None` off the canvas.
    pub fn cell_to_doc(&self, col: u16, row: u16) -> Option<(i32, i32)> {
        let (px, py) = self.cell_to_canvas(col, row)?;
        Some(self.canvas_to_doc(px, py))
    }

    /// Terminal cell showing document point `(x, y)`; `None` when it is scrolled out of view.
    pub fn doc_to_cell(&self, x: i32, y: i32) -> Option<(u16, u16)> {
        if let Some(web) = self.web {
            let [px, py] = web.screen(self.web_point(x, y));
            return self.canvas_to_cell(px, py);
        }
        let (px, py) = self.doc_to_canvas(x, y);
        self.canvas_to_cell(px, py)
    }

    pub fn canvas_to_cell(&self, px: impl Into<f64>, py: impl Into<f64>) -> Option<(u16, u16)> {
        let (px, py) = (px.into(), py.into());
        ((0.0..self.px_w.into()).contains(&px) && (0.0..self.px_h.into()).contains(&py)).then(
            || {
                (
                    self.canvas_col0 + (px / f64::from(self.cell_w)) as u16,
                    self.origin_row + (py / f64::from(self.cell_h)) as u16,
                )
            },
        )
    }

    /// Largest useful scroll offset for a document `doc_h` pixels tall.
    pub fn max_scroll(&self, doc_h: i32) -> i32 {
        let scale = self.web.map_or(1., |web| web.scale);
        CanvasProjection::new(self.viewport_px(), self.web_size(doc_h), scale, [0.; 2]).limit[1]
            .ceil() as i32
    }
}

/// How the print view shows the stacked pages: zoomed, panned and scrolled. Page coordinates
/// are unzoomed pixels, `x` from the left edge of the widest page and `y` down the stack.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageView {
    pub vt: ViewportTransform,
    pub projection: CanvasProjection,
    pub max_scroll_x: i32,
    pub max_scroll_y: i32,
}

impl PageView {
    pub fn new(
        vt: &ViewportTransform,
        layout: &PageLayout,
        zoom_pct: u16,
        scroll_x_px: i32,
    ) -> Self {
        Self::project(
            *vt,
            CanvasProjection::new(
                vt.viewport_px(),
                [layout.max_page_w_px.into(), layout.total_height_px.into()],
                f64::from(zoom_pct) / 100.,
                [scroll_x_px.into(), vt.scroll_y_px.into()],
            ),
        )
    }
    pub(super) fn project(vt: ViewportTransform, projection: CanvasProjection) -> Self {
        Self {
            vt,
            projection,
            max_scroll_x: projection.limit[0].ceil() as i32,
            max_scroll_y: projection.limit[1].ceil() as i32,
        }
    }
    pub fn to_doc(&self, x: impl Into<f64>, y: impl Into<f64>) -> (i32, i32) {
        let [x, y] = self.projection.doc([x.into(), y.into()]);
        (x.floor() as i32, y.floor() as i32)
    }
    pub fn to_canvas(&self, x: i32, y: i32) -> (i32, i32) {
        let [x, y] = self.projection.screen([x.into(), y.into()]);
        (x.round() as i32, y.round() as i32)
    }
}

/// The integer scratch raster encloses the logical window. Sample at the inverse
/// projection of each destination pixel centre, independent of the rounded extent.
struct Raster {
    start: [i32; 2],
    size: [i32; 2],
    projection: CanvasProjection,
}
impl Raster {
    fn new(projection: CanvasProjection) -> Self {
        let mut start = projection.doc([0.; 2]).map(|v| v.floor() as i32);
        let mut end = projection.doc(projection.viewport_px);
        // Tiny fit scales can leave thousands of logical pixels of empty desk.
        // Keep only the sheet and its shadow, extending the outermost pixels.
        if projection.scale < 1. {
            for i in 0..2 {
                start[i] = start[i].max(-8);
                end[i] = end[i].min(projection.doc_size[i] + 8.);
            }
        }
        let size = std::array::from_fn(|i| end[i].ceil() as i32 - start[i]);
        Self {
            start,
            size,
            projection,
        }
    }

    fn finish(&self, canvas: Vec<u8>, out: &mut Vec<u8>) {
        let [w, h] = self.projection.viewport_px.map(|v| v as usize);
        let [width, height] = self.size.map(|v| v as usize);
        if self.projection.scale == 1. && (w, h) == (width, height) {
            *out = canvas;
            return;
        }
        out.resize(w * h * 4, 0);
        let offset = self.projection.doc([0.5; 2]);
        let sample = |axis: usize, i: usize| {
            let p =
                offset[axis] + i as f64 / self.projection.scale - f64::from(self.start[axis]) - 0.5;
            let p = p.clamp(0., f64::from(self.size[axis] - 1));
            (p as usize, (p.fract() * 256.) as u32)
        };
        let xs: Vec<_> = (0..w).map(|x| sample(0, x)).collect();
        for y in 0..h {
            let (sy, fy) = sample(1, y);
            for (x, &(sx, fx)) in xs.iter().enumerate() {
                let row = |r: usize, c: usize| {
                    let at = |u: usize| u32::from(canvas[(r * width + u) * 4 + c]);
                    at(sx) * (256 - fx) + at((sx + 1).min(width - 1)) * fx
                };
                for c in 0..4 {
                    out[(y * w + x) * 4 + c] =
                        ((row(sy, c) * (256 - fy) + row((sy + 1).min(height - 1), c) * fy + 32768)
                            >> 16) as u8;
                }
            }
        }
    }
}

/// `(x, y, width, height)` in canvas pixels.
type Rect = (i32, i32, i32, i32);

/// The part of `rect` between canvas rows `clip.0` and `clip.1`.
fn clip_rect((x, y, w, h): (i32, i32, i32, i32), clip: (i32, i32)) -> (i32, i32, i32, i32) {
    let top = y.max(clip.0);
    (x, top, w, (y + h).min(clip.1) - top)
}

/// Fill of `cell`: its own shading, else its table style's, else the tint `header` in the
/// first row, which the canvas gives and a printed page does not.
fn cell_fill(
    t: &TableBlock,
    at: (usize, usize),
    first: bool,
    header: Option<[u8; 4]>,
) -> Option<[u8; 4]> {
    let cell = &t.rows[at.0].cells[at.1];
    cell.shading(&t.format)
        .and_then(parse_hex_color)
        .map(|c| c.as_rgba())
        .or(header.filter(|_| first && t.format.look.is_none_or(|l| l.first_row)))
}

fn cell_borders(
    t: &TableBlock,
    f: &CellFootprint,
    (x, y, cw, ch): (i32, i32, i32, i32),
    plain: [u8; 4],
    (first, last): (bool, bool),
) -> Vec<(Rect, [u8; 4])> {
    type Edge = fn(&CellBorders) -> &Option<BorderSpec>;
    let cell = &t.rows[f.physical_row].cells[f.physical_col];
    let stroke = |own: Edge, inside: Edge, outer: bool| {
        let styled = cell.resolved_style.as_ref();
        let of_cell = cell.borders.as_ref();
        let of_cell = of_cell.or_else(|| styled.and_then(|s| s.borders.as_ref()));
        let of_cell = of_cell.and_then(|b| own(b).as_ref());
        let of_table = t.borders.as_ref();
        let of_table = of_table.and_then(|b| if outer { own(b) } else { inside(b) }.as_ref());
        border_stroke(of_cell.or(of_table), plain)
    };
    let right = f.col_start + f.col_span;
    let edges = [
        stroke(|b| &b.top, |b| &b.inside_h, first),
        stroke(|b| &b.bottom, |b| &b.inside_h, last),
        stroke(|b| &b.left, |b| &b.inside_v, f.col_start == 0),
        stroke(|b| &b.right, |b| &b.inside_v, right == t.col_ids.len()),
    ];
    let line = |(side, edge): (usize, Option<(i32, [u8; 4])>)| {
        let (px, color) = edge?;
        let line = match side {
            0 => (x, y, cw, px),
            1 => (x, y + ch - px, cw, px),
            2 => (x, y, px, ch),
            _ => (x + cw - px, y, px, ch),
        };
        Some((line, color))
    };
    edges.into_iter().enumerate().filter_map(line).collect()
}

/// Exact visual spans of a byte selection, relative to the paragraph origin.
pub fn selection_rects(
    buffer: &Buffer,
    range: Range<usize>,
    lines: Range<usize>,
) -> Vec<(i32, i32, i32, i32)> {
    let (a, b) = (cursor_at(buffer, range.start), cursor_at(buffer, range.end));
    let mut out = Vec::new();
    for (i, run) in buffer
        .layout_runs()
        .enumerate()
        .skip(lines.start)
        .take(lines.len())
    {
        if (a.line..=b.line).contains(&run.line_i) {
            for (x, w) in run.highlight(a, b) {
                out.push((
                    x as i32 + line_offset(buffer, i),
                    run.line_top as i32,
                    w.ceil() as i32,
                    run.line_height as i32,
                ));
            }
        }
    }
    out
}

/// What the slices of one page of the print view are painted from.
struct PageCx<'a> {
    layout: &'a PageLayout,
    blocks: &'a [CanvasBlock],
    markup: MarkupView,
    focus: Focus,
    page: usize,
    /// Canvas pixel of the sheet's top-left corner.
    origin: (i32, i32),
}

fn fill_rect(rgba: &mut [u8], w: i32, h: i32, rect: (i32, i32, i32, i32), color: [u8; 4]) {
    let (x, y, rw, rh) = rect;
    let (x0, y0) = (x.max(0), y.max(0));
    let (x1, y1) = ((x + rw).min(w), (y + rh).min(h));
    for py in y0..y1 {
        let row = (py as usize) * (w as usize) * 4;
        for px in x0.max(0)..x1 {
            let idx = row + (px as usize) * 4;
            rgba[idx..idx + 4].copy_from_slice(&color);
        }
    }
}

fn blend_rect(rgba: &mut [u8], w: i32, h: i32, rect: (i32, i32, i32, i32), color: Color) {
    let (x, y, rw, rh) = rect;
    let (sr, sg, sb, sa) = color.as_rgba_tuple();
    let (x0, y0) = (x.max(0), y.max(0));
    let (x1, y1) = ((x + rw).min(w), (y + rh).min(h));
    let a = u32::from(sa);
    let mix = |src: u8, dst: u8| ((u32::from(src) * a + u32::from(dst) * (255 - a)) / 255) as u8;
    for py in y0..y1 {
        let row = (py as usize) * (w as usize) * 4;
        for px in x0..x1 {
            let idx = row + (px as usize) * 4;
            rgba[idx] = mix(sr, rgba[idx]);
            rgba[idx + 1] = mix(sg, rgba[idx + 1]);
            rgba[idx + 2] = mix(sb, rgba[idx + 2]);
        }
    }
}

/// Outlines `rect` with a border `t` pixels thick, drawn inside it.
fn stroke_rect(
    rgba: &mut [u8],
    (w, h): (i32, i32),
    rect: (i32, i32, i32, i32),
    t: i32,
    color: [u8; 4],
) {
    let (x, y, rw, rh) = rect;
    fill_rect(rgba, w, h, (x, y, rw, t), color);
    fill_rect(rgba, w, h, (x, y + rh - t, rw, t), color);
    fill_rect(rgba, w, h, (x, y, t, rh), color);
    fill_rect(rgba, w, h, (x + rw - t, y, t, rh), color);
}

/// Thickness in pixels and colour of a border edge; `None` for an edge set to no border. An
/// edge the file says nothing about is a thin line of the colour `plain`.
fn border_stroke(spec: Option<&BorderSpec>, plain: [u8; 4]) -> Option<(i32, [u8; 4])> {
    let Some(spec) = spec else {
        return Some((1, plain));
    };
    if matches!(spec.style.as_str(), "none" | "nil") {
        return None;
    }
    // Eighths of a point to pixels at 96 dpi.
    let px = (spec.size_eighths_pt.unwrap_or(4) as f32 / 6.0).round() as i32;
    let color = spec.color.as_deref().and_then(parse_hex_color);
    Some((px.clamp(1, 3), color.map_or(plain, |c| c.as_rgba())))
}

/// The canvas being painted and what it is painted with.
struct Painter<'a> {
    rgba: &'a mut [u8],
    size: (i32, i32),
    fonts: &'a mut FontSystem,
    swash: &'a mut SwashCache,
    vt: &'a ViewportTransform,
    /// Canvas rows that the print view paints in: a table row cut by a page shows only its part.
    clip: (i32, i32),
    pal: &'static PaperPalette,
    /// Ink of text that sets no colour, on what is being painted: the paper or a cell's fill.
    ink: Color,
    show_invisibles: bool,
    /// Painting a page as it prints: only what the document says is drawn.
    print_mode: bool,
}

impl Painter<'_> {
    /// The tint of the first row of a table that sets no fill, on the canvas only.
    fn header(&self) -> Option<[u8; 4]> {
        (!self.print_mode).then_some(self.pal.header)
    }

    fn family(&self, font: Option<&str>) -> Family<'static> {
        InstalledFonts::of(self.fonts).family(font)
    }

    /// Paints the box of a paragraph, `paint` moved by `(dx, dy)`: its shading, then its
    /// borders. Returns the ink of the text on it.
    fn boxed(&mut self, paint: &BoxPaint, (dx, dy): (i32, i32)) -> Color {
        let moved = |(x, y, w, h): (i32, i32, i32, i32)| (x + dx, y + dy, w, h);
        if let Some((rect, color)) = paint.fill {
            self.fill(moved(rect), color);
        }
        for (rect, color) in &paint.lines {
            self.fill(moved(*rect), color.unwrap_or(self.ink.as_rgba()));
        }
        paint
            .fill
            .map_or(self.ink, |fill| self.pal.ink_on(Some(fill.1)))
    }

    /// The dots, dashes or rule of tab leader `span`, as `(x, y, w, h)` in whole pixels.
    fn leader_marks(span: &LeaderSpan) -> impl Iterator<Item = (i32, i32, i32, i32)> {
        let px = |v: f32| v.round() as i32;
        let marks = span.marks().into_iter();
        marks.map(move |(x, y, w, h)| (px(x), px(y), px(w).max(1), px(h).max(1)))
    }

    /// Draws the text of `p` and the images below it. `selected` is the index of the image
    /// that has the focus.
    fn para(&mut self, p: &mut ParaBlock, caret: bool, selected: Option<usize>) {
        let (w, h) = self.size;
        let (ox, oy) = self.vt.doc_to_canvas(p.x_left, p.y_top);
        let paper_ink = self.ink;
        self.ink = self.boxed(&p.doc_box(), self.vt.doc_to_canvas(0, 0));
        if p.first_line_offset() != 0 {
            let mut draw = |buffer: &Buffer, offsets: &super::layout::OffsetMap| {
                self.selection(p, buffer, offsets, (ox, oy), 0..usize::MAX);
                self.text(buffer, (ox, oy), 0..usize::MAX, None);
                if self.show_invisibles {
                    self.invisibles(buffer, (ox, oy), 0..usize::MAX);
                }
            };
            match p.shown_markup() {
                Some(m) => draw(&m.buffer, &m.offsets),
                None => p.editor.with_buffer(|b| draw(b, &Default::default())),
            }
            if caret {
                let (x, y, h) = p.caret_rect();
                self.blend((ox + x, oy + y, 2, h), self.pal.cursor);
            }
        } else {
            self.editor_text(p, caret, (ox, oy));
        }
        for (idx, image) in p.images.iter().enumerate() {
            let (ix, iy, iw, ih) = image.rect;
            let rect = (ox + ix, oy + iy, iw, ih);
            match &image.pixels {
                Some(pixels) => blit_clipped(self.rgba, w, h, rect, self.clip, pixels),
                None => self.placeholder(rect, image),
            }
            if selected == Some(idx) {
                let outline = (rect.0 - 2, rect.1 - 2, iw + 4, ih + 4);
                stroke_rect(self.rgba, self.size, outline, 2, FOCUS_BORDER);
                image_handles(self.rgba, self.size, rect);
            }
        }
        for item in &p.web_objects {
            let (x, y, w, h) = item.rect;
            let rect = (ox + x, oy + y, w, h);
            if let Some(math) = &item.math {
                self.equation(math, rect.0, rect.1);
            } else {
                let fill =
                    (item.kind == super::layout::ObjectKind::Chart).then_some(CHART_FILL_RGB);
                self.boxed_story(rect, fill, None, &item.paras);
            }
        }
        self.ink = paper_ink;
    }

    fn editor_text(&mut self, p: &mut ParaBlock, caret: bool, (ox, oy): (i32, i32)) {
        let (w, h) = self.size;
        let rgba = &mut *self.rgba;
        let db = self.fonts.db();
        let (pal, ink) = (self.pal, self.ink);
        // Glyph boxes `(x0, x1, y0, y1, dy, faux_bold, alternate_ink)`: the pixels of super- and
        // subscript move by `dy`, bold text in a font without a bold face is drawn twice, a pixel
        // apart, and light ink on a light highlight is drawn dark.
        let mut shifted: Vec<(i32, i32, i32, i32, i32, bool, bool)> = Vec::new();
        // With all markup on, the tracked changes are drawn in place of the editor's text.
        let selection = p.selection();
        let clip = self.clip;
        let caret_at = p.shown_markup().map(|_| p.caret_rect());
        let mut glyph_boxes = |buffer: &Buffer| {
            for run in buffer.layout_runs() {
                let (top, line_h) = (run.line_top as i32, run.line_height as i32);
                for glyph in run.glyphs {
                    let (x, gw) = (glyph.x as i32, glyph.w.ceil() as i32 + 1);
                    // The highlight of a run lies over its shading.
                    let shade = glyph_shading(glyph.metadata);
                    let highlight = glyph_highlight(glyph.metadata);
                    for color in [shade, highlight].into_iter().flatten() {
                        fill_rect(
                            rgba,
                            w,
                            h,
                            clip_rect((ox + x, oy + top, gw, line_h), clip),
                            color,
                        );
                    }
                    let back = highlight.or(shade);
                    let alternate_ink = back.is_some() && pal.ink_on(back) != ink;
                    let dy = match glyph.metadata & 3 {
                        1 => -(run.line_height * 0.22),
                        2 => run.line_height * 0.16,
                        _ => 0.0,
                    };
                    let faux_bold = glyph.metadata & META_BOLD != 0
                        && db.face(glyph.font_id).is_some_and(|f| f.weight.0 < 600);
                    if dy != 0.0 || faux_bold || alternate_ink {
                        let (bottom, dy) = (top + line_h, dy as i32);
                        shifted.push((x, x + gw, top, bottom, dy, faux_bold, alternate_ink));
                    }
                }
            }
        };
        match (caret_at, &p.markup) {
            (Some(_), Some(markup)) => glyph_boxes(&markup.buffer),
            _ => p.editor.with_buffer(glyph_boxes),
        }
        let mut put = |rx: i32, ry: i32, rw: u32, rh: u32, color: Color| {
            // Glyphs arrive one pixel at a time; everything else is a larger rectangle.
            let inside = |s: &&(i32, i32, i32, i32, i32, bool, bool)| {
                (s.0..s.1).contains(&rx) && (s.2..s.3).contains(&ry)
            };
            let glyph = (rw, rh) == (1, 1);
            let (dy, faux_bold, alternate_ink) = shifted
                .iter()
                .find(inside)
                .filter(|_| glyph)
                .map_or((0, false, false), |s| (s.4, s.5, s.6));
            let ry = ry + dy;
            let own_ink = (color.r(), color.g(), color.b()) == (ink.r(), ink.g(), ink.b());
            let color = if alternate_ink && own_ink {
                let opposite = if ink == PaperPalette::LIGHT.ink {
                    PaperPalette::DARK.ink
                } else {
                    PaperPalette::LIGHT.ink
                };
                Color::rgba(opposite.r(), opposite.g(), opposite.b(), color.a())
            } else {
                legible(ink, color)
            };
            if faux_bold {
                let (r, g, b, a) = color.as_rgba_tuple();
                let soft = Color::rgba(r, g, b, (u16::from(a) * 3 / 4) as u8);
                blend_rect(
                    rgba,
                    w,
                    h,
                    clip_rect((ox + rx + 1, oy + ry, 1, 1), clip),
                    soft,
                );
            }
            // The editor reports its caret as a 1px-wide rectangle of line height.
            let is_caret = rw == 1 && rh > 1 && color == pal.cursor;
            if is_caret && !caret {
                return;
            }
            let rw = if is_caret { 2 } else { rw as i32 };
            blend_rect(
                rgba,
                w,
                h,
                clip_rect((ox + rx, oy + ry, rw, rh as i32), clip),
                color,
            );
        };
        match (caret_at, &mut p.markup) {
            (Some((x, y, line_h)), Some(markup)) => {
                if let Some((a, b)) = selection {
                    let (a, b) = (markup.cursor(a), markup.cursor(b));
                    for run in markup
                        .buffer
                        .layout_runs()
                        .filter(|r| (a.line..=b.line).contains(&r.line_i))
                    {
                        for (x, w) in run.highlight(a, b) {
                            put(
                                x as i32,
                                run.line_top as i32,
                                w.ceil() as u32,
                                run.line_height as u32,
                                pal.select_bg,
                            );
                        }
                    }
                }
                markup.buffer.draw(self.fonts, self.swash, ink, &mut put);
                put(x, y, 1, line_h as u32, pal.cursor);
            }
            _ => {
                let (fonts, swash) = (&mut *self.fonts, &mut *self.swash);
                let (select_bg, select_fg) = (pal.select_bg, pal.select_fg);
                p.editor
                    .draw(fonts, swash, ink, pal.cursor, select_bg, select_fg, put);
            }
        }
        let mut lines = |buffer: &Buffer| {
            for run in buffer.layout_runs() {
                decorations(&run, ink, |x, y, pw, ph, c| {
                    blend_rect(
                        rgba,
                        w,
                        h,
                        clip_rect((ox + x, oy + y, pw as i32, ph as i32), clip),
                        legible(ink, c),
                    )
                });
            }
        };
        match p.shown_markup() {
            Some(m) => lines(&m.buffer),
            None => p.editor.with_buffer(lines),
        }
        let leaders = match p.shown_markup() {
            Some(markup) => leader_spans(&markup.buffer),
            None => p.editor.with_buffer(leader_spans),
        };
        for span in &leaders {
            let color = span.color.map_or(ink, |c| legible(ink, c));
            for (x, y, mw, mh) in Self::leader_marks(span) {
                self.blend((ox + x, oy + y, mw, mh), color);
            }
        }
        if self.show_invisibles {
            match p.shown_markup() {
                Some(markup) => self.invisibles(&markup.buffer, (ox, oy), 0..usize::MAX),
                None => p
                    .editor
                    .with_buffer(|buffer| self.invisibles(buffer, (ox, oy), 0..usize::MAX)),
            }
        }
    }

    /// Draws one line of `text`, set in `font`, with its top at `y`. `anchor` says which point
    /// of the line is at `x`: `0.0` its left end, `0.5` its centre, `1.0` its right end.
    fn label(
        &mut self,
        (text, font): (&str, Option<&str>),
        metrics: Metrics,
        (x, y): (i32, i32),
        anchor: f32,
    ) {
        let (w, h) = self.size;
        let mut label = Buffer::new(self.fonts, metrics);
        let attrs = Attrs::new().family(self.family(font));
        label.set_text(text, &attrs, Shaping::Advanced, None);
        label.shape_until_scroll(self.fonts, false);
        let width = label.layout_runs().next().map_or(0.0, |run| run.line_w);
        let x = x - (width * anchor) as i32;
        let (rgba, clip) = (&mut *self.rgba, self.clip);
        label.draw(self.fonts, self.swash, self.ink, |rx, ry, rw, rh, color| {
            let rect = clip_rect((x + rx, y + ry, rw as i32, rh as i32), clip);
            blend_rect(rgba, w, h, rect, color);
        });
    }

    /// The dashed line and label of a page break, in the strip that starts at canvas row `y`.
    fn page_break(&mut self, y: i32) {
        let (w, h) = self.size;
        let (left, right) = (self.vt.paper_x, self.vt.paper_x + self.vt.paper_w);
        let centre = (left + right) / 2;
        for x in (left + 8..right - 12).step_by(8) {
            // The label sits in a gap in the middle of the line.
            if (x - centre).abs() > 48 {
                let dash = (x, y + PAGE_BREAK_H / 2, 5, 1);
                fill_rect(self.rgba, w, h, dash, self.pal.border);
            }
        }
        self.label(
            ("Page Break", None),
            Metrics::new(11.0, 14.0),
            (centre, y + 4),
            0.5,
        );
    }

    /// The images of cell paragraph `p`, whose text starts at canvas `(x, y)`: of each the part
    /// in the clip band.
    fn cell_images(&mut self, p: &ParaBlock, shaped: &PaginatedCellPara, (x, y): (i32, i32)) {
        for (image, &(ix, iy, iw, ih)) in p.images.iter().zip(&shaped.image_rects) {
            let rect = (x + ix, y + iy, iw, ih);
            if iw == 0 || rect.1 >= self.clip.1 || rect.1 + ih <= self.clip.0 {
                continue;
            }
            let (w, h) = self.size;
            match &image.pixels {
                Some(pixels) => blit_clipped(self.rgba, w, h, rect, self.clip, pixels),
                None => self.placeholder(rect, image),
            }
        }
    }

    /// A labelled box in place of an image that cannot be shown: of it the part in the clip band.
    fn placeholder(&mut self, rect: (i32, i32, i32, i32), image: &ImageItem) {
        let (w, h) = self.size;
        let (x, y, rw, rh) = rect;
        self.fill(rect, self.pal.placeholder);
        for side in [
            (x, y, rw, 1),
            (x, y + rh - 1, rw, 1),
            (x, y, 1, rh),
            (x + rw - 1, y, 1, rh),
        ] {
            self.fill(side, self.pal.border);
        }
        let mut label = Buffer::new(self.fonts, Metrics::new(13.0, 18.0));
        label.set_size(Some((rect.2 - 12).max(24) as f32), Some(rect.3 as f32));
        let attrs = Attrs::new().family(self.family(None));
        label.set_text(&image.label(), &attrs, Shaping::Advanced, None);
        label.shape_until_scroll(self.fonts, false);
        let (rgba, clip) = (&mut *self.rgba, self.clip);
        label.draw(
            self.fonts,
            self.swash,
            self.pal.ink,
            |rx, ry, rw, rh, color| {
                let at = (rect.0 + 6 + rx, rect.1 + 4 + ry, rw as i32, rh as i32);
                blend_rect(rgba, w, h, clip_rect(at, clip), color);
            },
        );
    }

    /// Draws every cell of `t` with its fill, borders and text; `active` is the focused cell
    /// and paragraph, which gets the caret when `show_caret` is set. A merged cell is drawn
    /// once, over all the rows and columns it spans. What the cell does not set itself comes
    /// from its table style. The table's left edge is at document x `left`; a table nested in a
    /// cell is drawn with the cell.
    fn table(
        &mut self,
        t: &mut TableBlock,
        left: i32,
        active: Option<(usize, usize, usize)>,
        show_caret: bool,
        markup: MarkupView,
    ) {
        let (ox, oy) = self.vt.doc_to_canvas(left, t.y_top);
        let outer_ink = self.ink;
        let focused =
            active.filter(|&(r, c, _)| t.rows.get(r).is_some_and(|row| c < row.cells.len()));
        let focused = focused.map(|(r, c, _)| t.master(r, c));
        let mut focus_rect = None;
        for f in t.footprints.clone() {
            let (x, y, cw, ch) = t.cell_rect(&f);
            // One pixel wider and taller, so neighbouring cells share their border line.
            let (x, y, cw, ch) = (ox + x, oy + y, cw + 1, ch + 1);
            let at = (f.physical_row, f.physical_col);
            let fill = cell_fill(t, at, y == oy, self.header());
            if let Some(fill) = fill {
                self.fill((x, y, cw, ch), fill);
            }
            self.ink = fill.map_or(outer_ink, |c| self.pal.ink_on(Some(c)));
            for (line, color) in cell_borders(
                t,
                &f,
                (x, y, cw, ch),
                self.pal.border,
                (y == oy, y + ch == oy + t.height),
            ) {
                self.fill(line, color);
            }
            if focused == Some(at) {
                focus_rect = Some((x, y, cw, ch));
            }
            let clip = self.clip;
            self.clip = (clip.0.max(y), clip.1.min(y + ch - 1));
            let caret = active.filter(|_| show_caret && focused == Some(at));
            for (idx, p) in t.rows[at.0].cells[at.1].paras.iter_mut().enumerate() {
                let (px, py) = self.vt.doc_to_canvas(p.x_left, p.y_top);
                if let Some(list) = &p.list {
                    let metrics = p.editor.with_buffer(Buffer::metrics);
                    self.label(
                        (&list.marker, p.font_at(0)),
                        metrics,
                        (px + p.first_line_offset() - 6, py),
                        1.0,
                    );
                }
                // The marks of the paragraph sit inside the cell: revisions left, comments right.
                if p.has_revisions && markup.bars() {
                    self.fill((x + 3, py, 3, p.height), REVISION_BAR);
                }
                if !p.comment_ids.is_empty() {
                    self.fill((x + cw - 7, py + 4, 4, 8), COMMENT_MARK);
                }
                self.para(p, caret.is_some_and(|a| a.2 == idx), None);
            }
            let text_left =
                left + t.cell_rect(&f).0 + t.rows[at.0].cells[at.1].padding(&t.format).0;
            for nested in &mut t.rows[at.0].cells[at.1].nested_tables {
                self.table(nested, text_left, None, false, markup);
            }
            self.clip = clip;
            self.ink = outer_ink;
        }
        let table_w = t.col_ws.iter().sum();
        for (r, row) in t
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.deleted || row.inserted)
        {
            self.revised_row(
                markup,
                row.deleted,
                (
                    ox + t.col_xs.first().copied().unwrap_or(0),
                    oy + t.row_ys[r],
                    table_w,
                    t.row_hs[r],
                ),
            );
        }
        if let Some(rect) = focus_rect {
            stroke_rect(self.rgba, self.size, rect, 2, FOCUS_BORDER);
        }
    }

    /// Paints watermark `mark` on the paper of the sheet at `(left, top)`, `pw` x `ph` px: its
    /// text is drawn into a mask, and each pixel of the sheet takes the colour of the mark by
    /// what the mask holds where the pixel lies in the turned text.
    fn watermark(&mut self, mark: &WatermarkSpec, (left, top, pw, ph): (i32, i32, i32, i32)) {
        let (mut buffer, tw, th) = watermark_buffer(self.fonts, mark, (pw as f32, ph as f32));
        let (mw, mh) = (tw.ceil() as i32 + 2, th.ceil() as i32 + 2);
        let mut mask = vec![0u8; (mw * mh) as usize];
        buffer.draw(self.fonts, self.swash, INK, |x, y, w, h, color| {
            for (px, py) in
                (y..y + h as i32).flat_map(|py| (x..x + w as i32).map(move |px| (px, py)))
            {
                if (0..mw).contains(&px) && (0..mh).contains(&py) {
                    let at = (py * mw + px) as usize;
                    mask[at] = mask[at].max(color.a());
                }
            }
        });
        let covered = |x: i32, y: i32| {
            let inside = (0..mw).contains(&x) && (0..mh).contains(&y);
            f32::from(if inside {
                mask[(y * mw + x) as usize]
            } else {
                0
            })
        };
        let silver = Color::rgb(0xC0, 0xC0, 0xC0);
        let color = mark.color.as_deref().and_then(parse_hex_color);
        let (r, g, b, _) = color.unwrap_or(silver).as_rgba_tuple();
        let strength = if mark.semitransparent { 0.35 } else { 0.85 };
        let turn: f32 = if mark.diagonal { -45.0 } else { 0.0 };
        let (sin, cos) = turn.to_radians().sin_cos();
        let (cx, cy) = (pw as f32 / 2.0, ph as f32 / 2.0);
        // Half the box that the turned text takes on the sheet.
        let half_w = (tw * cos.abs() + th * sin.abs()) / 2.0 + 1.0;
        let half_h = (tw * sin.abs() + th * cos.abs()) / 2.0 + 1.0;
        let rows = ((cy - half_h) as i32).max(0)..((cy + half_h) as i32 + 1).min(ph);
        let cols = ((cx - half_w) as i32).max(0)..((cx + half_w) as i32 + 1).min(pw);
        for (sx, sy) in rows.flat_map(|sy| cols.clone().map(move |sx| (sx, sy))) {
            let (dx, dy) = (sx as f32 - cx, sy as f32 - cy);
            // The point of the level text that the turn brings to this pixel.
            let (u, v) = (
                dx * cos + dy * sin + tw / 2.0,
                dy * cos - dx * sin + th / 2.0,
            );
            let (x0, y0) = (u.floor(), v.floor());
            let (fx, fy) = (u - x0, v - y0);
            let (x0, y0) = (x0 as i32, y0 as i32);
            let top_row = covered(x0, y0) * (1.0 - fx) + covered(x0 + 1, y0) * fx;
            let bottom_row = covered(x0, y0 + 1) * (1.0 - fx) + covered(x0 + 1, y0 + 1) * fx;
            let alpha = ((top_row * (1.0 - fy) + bottom_row * fy) * strength) as u8;
            if alpha > 0 {
                self.blend((left + sx, top + sy, 1, 1), Color::rgba(r, g, b, alpha));
            }
        }
    }

    /// Paints the floating drawings of `page`, whose sheet is at `(left, top)`, that lie
    /// `behind` the text or over it: a picture, or a text box with its fill, outline and text.
    fn floats(&mut self, page: &PageSheet, (left, top): (i32, i32), behind: bool) {
        for float in page.floats.iter().filter(|f| f.behind_doc == behind) {
            let (x, y, w, h) = float.rect_px;
            let rect = (left + x, top + y, w, h);
            match float.image.as_ref().map(|image| (image, &image.pixels)) {
                Some((_, Some(pixels))) => blit(self.rgba, self.size.0, self.size.1, rect, pixels),
                Some((image, None)) => self.placeholder(rect, image),
                None => {}
            }
            if !float.textbox {
                continue;
            }
            let (fill, line) = (float.fill_rgb, float.border_rgb);
            self.boxed_story(rect, fill, line, &float.textbox_paras);
        }
    }

    /// Paints the summary cards of the charts of `page`, whose sheet is at `(left, top)`.
    fn charts(&mut self, page: &PageSheet, (left, top): (i32, i32)) {
        for chart in &page.charts {
            let (x, y, w, h) = chart.rect_px;
            let rect = (left + x, top + y, w, h);
            self.boxed_story(rect, Some(CHART_FILL_RGB), None, &chart.paras);
        }
    }

    /// Paints a box at `rect` with its fill and outline, the paper and the border colour where
    /// it names none, and its text [`FLOAT_PAD_PX`] inside.
    fn boxed_story(
        &mut self,
        rect: (i32, i32, i32, i32),
        fill: Option<[u8; 3]>,
        line: Option<[u8; 3]>,
        paras: &[ResolvedStoryPara],
    ) {
        let rgba = |[r, g, b]: [u8; 3]| [r, g, b, 0xFF];
        let fill = fill.map_or(self.pal.paper, rgba);
        self.fill(rect, fill);
        let line = line.map_or(self.pal.border, rgba);
        stroke_rect(self.rgba, self.size, rect, 1, line);
        let paper_ink = std::mem::replace(&mut self.ink, self.pal.ink_on(Some(fill)));
        for para in paras {
            let at = (
                rect.0 + FLOAT_PAD_PX,
                rect.1 + FLOAT_PAD_PX + para.y_offset_px,
            );
            self.text(&para.buffer, at, 0..usize::MAX, None);
        }
        self.ink = paper_ink;
    }

    /// Paints the equations of `page`, whose sheet is at `(left, top)`, in the ink of the paper.
    fn equations(&mut self, page: &PageSheet, (left, top): (i32, i32)) {
        for eq in &page.equations {
            self.equation(&eq.math_box, left + eq.rect_px.0, top + eq.rect_px.1);
        }
    }

    fn equation(&mut self, math: &super::math_layout::MathBox, x: i32, y: i32) {
        let ((w, h), clip, ink) = (self.size, self.clip, self.ink);
        let rgba = &mut *self.rgba;
        let mut put =
            |x, y, rw, rh, color| blend_rect(rgba, w, h, clip_rect((x, y, rw, rh), clip), color);
        paint_math_box_rgba(
            self.fonts,
            self.swash,
            math,
            (x as f32, (y + EQUATION_PAD_PX) as f32),
            ink,
            &mut put,
        );
    }

    fn fill(&mut self, rect: (i32, i32, i32, i32), color: [u8; 4]) {
        let (w, h) = self.size;
        fill_rect(self.rgba, w, h, clip_rect(rect, self.clip), color);
    }

    fn blend(&mut self, rect: (i32, i32, i32, i32), color: Color) {
        let (w, h) = self.size;
        blend_rect(self.rgba, w, h, clip_rect(rect, self.clip), color);
    }

    /// The marks of a table row with a pending tracked deletion that takes `(x, y, w, h)`: the
    /// revision bar left of it and, with all markup, a wash over it.
    fn revised_row(
        &mut self,
        markup: MarkupView,
        deleted: bool,
        (x, y, w, h): (i32, i32, i32, i32),
    ) {
        if markup.bars() {
            self.fill((x - 6, y, 3, h), REVISION_BAR);
        }
        if deleted && markup == MarkupView::All {
            self.blend((x, y, w, h), DELETED_ROW_WASH);
        }
    }

    /// Draws the visual lines `lines` of the shaped `buffer`, whose top-left is at `(ox, oy)`.
    /// `ink` replaces the colour of the text.
    fn text(
        &mut self,
        buffer: &Buffer,
        (ox, oy): (i32, i32),
        lines: Range<usize>,
        ink: Option<Color>,
    ) {
        let ((w, h), clip) = (self.size, self.clip);
        let (pal, paper_ink) = (self.pal, self.ink);
        let rgba = &mut *self.rgba;
        let mut put = |ox: i32, x: i32, y: i32, pw: u32, ph: u32, color: Color| {
            let color = ink.map_or(color, |i| Color::rgba(i.r(), i.g(), i.b(), color.a()));
            let rect = clip_rect((ox + x, oy + y, pw as i32, ph as i32), clip);
            blend_rect(rgba, w, h, rect, color);
        };
        // What is behind a glyph: the shading of its run, and over it the highlight.
        let backs = |glyph: &cosmic_text::LayoutGlyph| {
            [
                glyph_shading(glyph.metadata),
                glyph_highlight(glyph.metadata),
            ]
        };
        for (i, run) in buffer
            .layout_runs()
            .enumerate()
            .skip(lines.start)
            .take(lines.len())
        {
            let ox = ox + line_offset(buffer, i);
            let (top, line_h) = (run.line_top as i32, run.line_height as u32);
            for glyph in run.glyphs {
                for [r, g, b, a] in backs(glyph).into_iter().flatten() {
                    let mark = Color::rgba(r, g, b, a);
                    put(
                        ox,
                        glyph.x as i32,
                        top,
                        glyph.w.ceil() as u32 + 1,
                        line_h,
                        mark,
                    );
                }
            }
            for glyph in run.glyphs {
                // Super- and subscript move, and bold text in a font without a bold face is
                // drawn twice, a pixel apart: as on the continuous canvas.
                let dy = match glyph.metadata & 3 {
                    1 => -(run.line_height * 0.22),
                    2 => run.line_height * 0.16,
                    _ => 0.0,
                } as i32;
                let face = self.fonts.db().face(glyph.font_id);
                let faux_bold =
                    glyph.metadata & META_BOLD != 0 && face.is_some_and(|f| f.weight.0 < 600);
                let at = glyph.physical((0.0, run.line_y), 1.0);
                // Ink on the paper or the cell's fill, dark ink on a light highlight.
                let [shade, highlight] = backs(glyph);
                let glyph_ink = match highlight.or(shade) {
                    Some(mark) => pal.ink_on(Some(mark)),
                    None => paper_ink,
                };
                let color = glyph.color_opt.map_or(glyph_ink, |c| legible(glyph_ink, c));
                let key = at.cache_key;
                self.swash
                    .with_pixels(self.fonts, key, color, |x, y, color| {
                        put(ox, at.x + x, at.y + y + dy, 1, 1, color);
                        if faux_bold {
                            let (r, g, b, a) = color.as_rgba_tuple();
                            let soft = Color::rgba(r, g, b, (u16::from(a) * 3 / 4) as u8);
                            put(ox, at.x + x + 1, at.y + y + dy, 1, 1, soft);
                        }
                    });
            }
            decorations(&run, paper_ink, |x, y, pw, ph, c| {
                put(ox, x, y, pw, ph, legible(paper_ink, c))
            });
            for span in run_leaders(&run, 0) {
                let color = span.color.map_or(paper_ink, |c| legible(paper_ink, c));
                for (x, y, mw, mh) in Self::leader_marks(&span) {
                    put(ox, x, y, mw as u32, mh as u32, color);
                }
            }
        }
    }

    /// Draws the pixels of `mark` from `x`, centred on canvas row `mid`.
    fn mark(&mut self, mark: Mark, (x, mid): (i32, i32)) {
        let top = mid - mark.len() as i32 / 2;
        for (dy, row) in mark.iter().enumerate() {
            for (dx, _) in row.bytes().enumerate().filter(|(_, bit)| *bit == b'#') {
                let dot = (x + dx as i32, top + dy as i32, 1, 1);
                self.fill(dot, self.pal.invisible);
            }
        }
    }

    /// `F8`: marks what does not print on the visual lines `lines` of the shaped `buffer`,
    /// whose top-left is at `(ox, oy)`: a dot in each space, an arrow in each tab, and after
    /// the last glyph of a line a return arrow where a line break ends it or a pilcrow where
    /// the paragraph ends. The marks are painted over the text and take no room.
    fn invisibles(&mut self, buffer: &Buffer, (ox, oy): (i32, i32), lines: Range<usize>) {
        let mut runs = buffer.layout_runs().enumerate().peekable();
        while let Some((i, run)) = runs.next() {
            let next_line = runs.peek().map(|(_, next)| next.line_i);
            if !lines.contains(&i) {
                continue;
            }
            let ox = ox + line_offset(buffer, i);
            let mid = oy + (run.line_top + run.line_height / 2.0) as i32;
            let mut end = 0.0f32;
            for glyph in run.glyphs {
                end = end.max(glyph.x + glyph.w);
                match run.text.get(glyph.start..glyph.end) {
                    // A tab is shaped as a space as wide as the way to its tab stop.
                    _ if glyph.metadata & META_TAB != 0 => {
                        self.mark(TAB_MARK, (ox + glyph.x as i32 + 2, mid));
                    }
                    Some(" " | "\u{a0}") => {
                        let centre = ox + (glyph.x + glyph.w / 2.0) as i32;
                        self.fill((centre - 1, mid - 1, 2, 2), self.pal.invisible);
                    }
                    Some("\t") => self.mark(TAB_MARK, (ox + glyph.x as i32 + 2, mid)),
                    _ => {}
                }
            }
            match next_line {
                // The line only wraps.
                Some(line)
                    if line == run.line_i
                        || buffer.lines[run.line_i].ending() == cosmic_text::LineEnding::None => {}
                Some(_) => self.mark(BREAK_MARK, (ox + end as i32 + 3, mid)),
                None => self.mark(PILCROW_MARK, (ox + end as i32 + 3, mid)),
            }
        }
    }

    fn selection(
        &mut self,
        p: &ParaBlock,
        buffer: &Buffer,
        offsets: &super::layout::OffsetMap,
        (ox, oy): (i32, i32),
        lines: Range<usize>,
    ) {
        if self.print_mode {
            return;
        }
        if let Some((a, b)) = p.selection() {
            for (x, y, w, h) in selection_rects(buffer, offsets.shown(a)..offsets.shown(b), lines) {
                self.blend((ox + x, oy + y, w, h), self.pal.select_bg);
            }
        }
    }

    /// The part of a body paragraph that `slice` puts on this page.
    fn page_para(&mut self, cx: &PageCx, slice: &PageSlice) {
        let PageSliceKind::Paragraph {
            block_idx,
            line_start,
            line_end,
            image_start,
            image_end,
            src_y_px,
            is_first,
        } = &slice.kind
        else {
            return;
        };
        let Some(CanvasBlock::Paragraph(src)) = cx.blocks.get(*block_idx) else {
            return;
        };
        let shaped = &cx.layout.paras[block_idx];
        let (x, y) = (cx.origin.0 + slice.x_px, cx.origin.1 + slice.y_px);
        // Canvas row of the top of the whole paragraph.
        let top = y - src_y_px;
        let at = Focus::Paragraph(*block_idx);
        let sheet = &cx.layout.pages[cx.page];
        let nth = sheet.slices.iter().position(|s| std::ptr::eq(s, slice));
        let paper_ink = self.ink;
        if let Some(paint) = nth.and_then(|i| cx.layout.para_box(sheet, i, cx.blocks)) {
            self.ink = self.boxed(&paint, cx.origin);
        }
        self.selection(
            src,
            &shaped.buffer,
            &shaped.offsets,
            (x, top),
            *line_start..*line_end,
        );
        self.text(&shaped.buffer, (x, top), *line_start..*line_end, None);
        if self.show_invisibles {
            self.invisibles(&shaped.buffer, (x, top), *line_start..*line_end);
        }
        if let Some(list) = src.list.as_ref().filter(|_| *is_first) {
            self.label(
                (&list.marker, src.font_at(0)),
                shaped.buffer.metrics(),
                (x + line_offset(&shaped.buffer, 0) - 6, y),
                1.0,
            );
        }
        for anchor in &src.inline_anchors {
            let InlineAnchorKind::NoteRef { display_mark, .. } = &anchor.kind else {
                continue;
            };
            let mark = cx.layout.caret_in_pages(at, anchor.byte_offset, cx.blocks);
            if let Some(c) = mark.filter(|c| c.page_index == cx.page) {
                let at = (cx.origin.0 + c.sheet_x_px, cx.origin.1 + c.sheet_y_px - 2);
                let font = src.font_at(anchor.byte_offset);
                self.label((display_mark, font), Metrics::new(9.0, 11.0), at, 0.0);
            }
        }
        self.ink = paper_ink;
        if src.has_revisions && cx.markup.bars() {
            let bar = (x - shaped.left_indent_px - 12, y, 3, slice.h_px);
            self.fill(bar, REVISION_BAR);
        }
        if !src.comment_ids.is_empty() && *is_first {
            self.fill((x + slice.w_px + 6, y + 4, 8, 8), COMMENT_MARK);
        }
        for idx in *image_start..*image_end {
            let ((ix, iy, iw, ih), image) = (shaped.image_rects[idx], &src.images[idx]);
            // A floating drawing is painted with the floats of its page.
            if iw == 0 {
                continue;
            }
            let rect = (x + ix, top + iy, iw, ih);
            match &image.pixels {
                Some(pixels) => blit(self.rgba, self.size.0, self.size.1, rect, pixels),
                None => self.placeholder(rect, image),
            }
            let selected = Focus::Image {
                block: *block_idx,
                image_idx: idx,
            };
            if !self.print_mode && cx.focus == selected {
                let outline = (rect.0 - 2, rect.1 - 2, iw + 4, ih + 4);
                stroke_rect(self.rgba, self.size, outline, 2, FOCUS_BORDER);
                image_handles(self.rgba, self.size, rect);
            }
        }
    }

    /// Every cell of `t`, a table nested in a cell, with its top-left at canvas `(x, y)`: its
    /// fill, borders and text, and the tables nested in it. It is drawn whole; the clip band of
    /// the row that holds it shows the part on this page.
    fn page_nested(
        &mut self,
        (t, src): (&PaginatedTable, &TableBlock),
        (x, y): (i32, i32),
        markup: MarkupView,
    ) {
        let outer_ink = self.ink;
        for f in &t.footprints {
            let at = (f.physical_row, f.physical_col);
            let cell = &src.rows[at.0].cells[at.1];
            let (left, right) = (t.edge(f.col_start), t.edge(f.col_start + f.col_span));
            let height: i32 = t.row_hs[f.row_start..f.row_start + f.row_span].iter().sum();
            let rect = (
                x + left,
                y + t.row_ys[f.row_start],
                right - left + 1,
                height + 1,
            );
            let fill = cell_fill(src, at, t.row_ys[at.0] == 0, self.header());
            if let Some(fill) = fill {
                self.fill(rect, fill);
            }
            let cell_ink = fill.map_or(outer_ink, |c| self.pal.ink_on(Some(c)));
            for (line, color) in cell_borders(
                src,
                f,
                rect,
                self.pal.border,
                (
                    t.row_ys[at.0] == 0,
                    t.row_ys[at.0] + height + 1 == t.total_h_px,
                ),
            ) {
                self.fill(line, color);
            }
            let clip = self.clip;
            self.clip = (clip.0.max(rect.1), clip.1.min(rect.1 + height));
            let (l, r) = t.padding[at.0][at.1];
            let text_x = x + left + l;
            for (shaped, p) in t.cells[at.0][at.1].iter().zip(&cell.paras) {
                let (px, py) = (text_x + shaped.left_indent_px, y + shaped.y_offset_px);
                let width = x + right - r - px;
                let paint = p.box_paint((px, py, width, shaped.height_px), (true, true), p.join);
                self.ink = cell_ink;
                self.ink = self.boxed(&paint, (0, 0));
                if let Some(list) = &p.list {
                    let marker = (list.marker.as_str(), p.font_at(0));
                    self.label(
                        marker,
                        shaped.buffer.metrics(),
                        (px + line_offset(&shaped.buffer, 0) - 6, py),
                        1.0,
                    );
                }
                self.text(&shaped.buffer, (px, py), 0..usize::MAX, None);
                self.cell_images(p, shaped, (px, py));
            }
            let nested = t.nested_tables[at.0][at.1].iter().zip(&cell.nested_tables);
            for ((top, shaped), nested) in nested {
                self.ink = cell_ink;
                self.page_nested((shaped, nested), (text_x, y + top), markup);
            }
            self.clip = clip;
        }
        for (r, row) in src
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.deleted || row.inserted)
        {
            self.revised_row(
                markup,
                row.deleted,
                (
                    x + t.edge(0),
                    y + t.row_ys[r],
                    t.edge(usize::MAX) - t.edge(0),
                    t.row_hs[r],
                ),
            );
        }
        self.ink = outer_ink;
    }

    /// The rows of a table that `slice` puts on this page, each in its own clip band: a row
    /// that a page cuts shows only its part, and a merged cell shows in every row it spans.
    fn page_table(&mut self, cx: &PageCx, slice: &PageSlice) {
        let PageSliceKind::Table {
            block_idx,
            repeated_header_rows,
            rows,
        } = &slice.kind
        else {
            return;
        };
        let Some(CanvasBlock::Table(src)) = cx.blocks.get(*block_idx) else {
            return;
        };
        let t = &cx.layout.tables[block_idx];
        let (x, y) = (cx.origin.0 + slice.x_px, cx.origin.1 + slice.y_px);
        let right_end = t.col_xs.last().zip(t.col_ws.last());
        let right_end = right_end.map_or(0, |(x, w)| x + w);
        let edge = |g: usize| t.col_xs.get(g).copied().unwrap_or(right_end);
        let outer_ink = self.ink;
        let focused = match cx.focus {
            Focus::Cell {
                block, row, col, ..
            } if block == *block_idx => Some(src.master(row, col)),
            _ => None,
        };
        // Row, the part of its height on this page, and where that part starts in the slice.
        // The header rows repeated from an earlier page come first.
        for (row, from, to, offset) in t.row_bands(repeated_header_rows, rows) {
            // A row that ends here also shows its bottom border, one pixel below it.
            let border = i32::from(to == t.row_hs[row]);
            let band_top = y + offset;
            self.clip = (
                band_top.max(0),
                (band_top + to - from + border).min(self.size.1),
            );
            let table_top = y + offset - from - t.row_ys[row];
            let mut focus_rect = None;
            let in_row =
                |f: &&CellFootprint| (f.row_start..f.row_start + f.row_span).contains(&row);
            for f in t.footprints.iter().filter(in_row) {
                let at = (f.physical_row, f.physical_col);
                let cell = &src.rows[at.0].cells[at.1];
                let (left, right) = (edge(f.col_start), edge(f.col_start + f.col_span));
                let height: i32 = t.row_hs[f.row_start..f.row_start + f.row_span].iter().sum();
                // One pixel wider and taller, so neighbouring cells share their border line.
                let cell_top = table_top + t.row_ys[f.row_start];
                let rect = (x + left, cell_top, right - left + 1, height + 1);
                let fill = cell_fill(src, at, t.row_ys[at.0] == 0, self.header());
                if let Some(fill) = fill {
                    self.fill(rect, fill);
                }
                self.ink = fill.map_or(outer_ink, |c| self.pal.ink_on(Some(c)));
                for (line, color) in cell_borders(
                    src,
                    f,
                    rect,
                    self.pal.border,
                    (
                        t.row_ys[at.0] == 0,
                        t.row_ys[at.0] + height + 1 == t.total_h_px,
                    ),
                ) {
                    self.fill(line, color);
                }
                if focused == Some(at) {
                    focus_rect = Some(rect);
                }
                let clip = self.clip;
                self.clip.1 = self.clip.1.min(band_top + to - from);
                let (l, r) = t.padding[at.0][at.1];
                let text_x = left + l;
                let text_box = (
                    slice.x_px + text_x,
                    slice.y_px,
                    right - text_x - r,
                    slice.h_px,
                );
                for (shaped, p) in t.cells[at.0][at.1].iter().zip(&cell.paras) {
                    let (px, py) = (
                        x + text_x + shaped.left_indent_px,
                        table_top + shaped.y_offset_px,
                    );
                    let width = text_box.2 - shaped.left_indent_px;
                    let paint =
                        p.box_paint((px, py, width, shaped.height_px), (true, true), p.join);
                    let cell_ink = self.ink;
                    self.ink = self.boxed(&paint, (0, 0));
                    self.selection(p, &shaped.buffer, &shaped.offsets, (px, py), 0..usize::MAX);
                    if let Some(list) = &p.list {
                        let marker = (list.marker.as_str(), p.font_at(0));
                        self.label(
                            marker,
                            shaped.buffer.metrics(),
                            (px + line_offset(&shaped.buffer, 0) - 6, py),
                            1.0,
                        );
                    }
                    // The marks of the paragraph sit inside the cell, as on the continuous
                    // canvas: revisions left, comments right.
                    if p.has_revisions && cx.markup.bars() {
                        self.fill((rect.0 + 3, py, 3, shaped.height_px), REVISION_BAR);
                    }
                    if !p.comment_ids.is_empty() {
                        self.fill((rect.0 + rect.2 - 7, py + 4, 4, 8), COMMENT_MARK);
                    }
                    self.text(&shaped.buffer, (px, py), 0..usize::MAX, None);
                    self.cell_images(p, shaped, (px, py));
                    self.ink = cell_ink;
                    if self.show_invisibles {
                        self.invisibles(&shaped.buffer, (px, py), 0..usize::MAX);
                    }
                }
                let nested = t.nested_tables[at.0][at.1].iter().zip(&cell.nested_tables);
                for ((top, shaped), nested) in nested {
                    self.page_nested((shaped, nested), (x + text_x, table_top + top), cx.markup);
                }
                self.clip = clip;
                self.ink = outer_ink;
            }
            if src.rows[row].deleted || src.rows[row].inserted {
                self.revised_row(
                    cx.markup,
                    src.rows[row].deleted,
                    (x + edge(0), band_top, right_end - edge(0), to - from),
                );
            }
            if let Some((fx, fy, fw, fh)) = focus_rect {
                for side in [
                    (fx, fy, fw, 2),
                    (fx, fy + fh - 2, fw, 2),
                    (fx, fy, 2, fh),
                    (fx + fw - 2, fy, 2, fh),
                ] {
                    self.fill(side, FOCUS_BORDER);
                }
            }
        }
        self.clip = (0, self.size.1);
    }
}

/// Paints the desk, the paper and every visible block into `rgba` (`vt.px_w` x `vt.px_h`).
/// The caret is drawn only in the paragraph or cell that `focus` names, and only when
/// `show_caret` is set; a focused image gets an outline instead.
pub fn paint_canvas(
    doc: &mut CanvasDoc,
    swash: &mut SwashCache,
    vt: &ViewportTransform,
    focus: impl Into<Focus>,
    show_caret: bool,
    rgba: &mut Vec<u8>,
) {
    let look = CanvasLook::default();
    paint_canvas_as(doc, swash, vt, focus.into(), show_caret, look, rgba);
}

/// [`paint_canvas`] on the paper and with the marks that `look` asks for.
pub fn paint_canvas_as(
    doc: &mut CanvasDoc,
    swash: &mut SwashCache,
    vt: &ViewportTransform,
    focus: Focus,
    show_caret: bool,
    look: CanvasLook,
    rgba: &mut Vec<u8>,
) {
    if let Some(web) = vt.web {
        let raster = Raster::new(web);
        let [x, y] = raster.start;
        let [w, h] = raster.size;
        let local = ViewportTransform {
            web: None,
            px_w: w as u32,
            px_h: h as u32,
            paper_x: -x,
            text_x: vt.text_x - vt.paper_x - x,
            scroll_y_px: PAPER_TOP + y,
            ..*vt
        };
        let mut canvas = std::mem::take(rgba);
        paint_canvas_as(doc, swash, &local, focus, false, look, &mut canvas);
        raster.finish(canvas, rgba);
        if let Some(p) = doc
            .para_at(focus)
            .filter(|_| show_caret && !matches!(focus, Focus::Image { .. }))
        {
            let (x, y, height) = p.caret_rect();
            let point = vt.web_point(p.x_left + x, p.y_top + y);
            paint_cursor(
                rgba,
                web,
                point,
                height,
                false,
                PaperPalette::of(look.dark_paper).cursor,
            );
        }
        return;
    }
    let pal = PaperPalette::of(look.dark_paper);
    let (w, h) = (vt.px_w as i32, vt.px_h as i32);
    rgba.resize((vt.px_w as usize) * (vt.px_h as usize) * 4, 0);
    for px in rgba.as_chunks_mut::<4>().0 {
        *px = pal.desk;
    }
    let paper_y = PAPER_TOP - vt.scroll_y_px;
    let paper_h = (doc.height + 2 * PAD_Y).max(h - paper_y);
    let paper = (vt.paper_x, paper_y, vt.paper_w, paper_h);
    fill_rect(
        rgba,
        w,
        h,
        (paper.0 + 5, paper.1 + 5, paper.2, paper.3),
        pal.shadow,
    );
    fill_rect(
        rgba,
        w,
        h,
        (paper.0 - 1, paper.1 - 1, paper.2 + 2, paper.3 + 2),
        pal.border,
    );
    fill_rect(rgba, w, h, paper, pal.paper);

    let CanvasDoc {
        fonts,
        blocks,
        markup,
        ..
    } = doc;
    let mut painter = Painter {
        rgba,
        size: (w, h),
        fonts,
        swash,
        vt,
        clip: (0, h),
        pal,
        ink: pal.ink,
        show_invisibles: look.show_invisibles,
        print_mode: false,
    };
    for (idx, block) in blocks.iter_mut().enumerate() {
        let (ox, oy) = vt.doc_to_canvas(0, block.y_top());
        if oy + block.height() < 0 || oy - PAGE_BREAK_H >= h {
            continue;
        }
        match block {
            CanvasBlock::Paragraph(p) => {
                if p.page_break_before {
                    painter.page_break(oy - PAGE_BREAK_H);
                }
                if let Some(list) = &p.list {
                    // The marker ends a little left of the first line of the text.
                    let metrics = p.editor.with_buffer(Buffer::metrics);
                    let marker = (list.marker.as_str(), p.font_at(0));
                    painter.label(
                        marker,
                        metrics,
                        (ox + p.x_left + p.first_line_offset() - 6, oy),
                        1.0,
                    );
                }
                if p.has_revisions && markup.bars() {
                    fill_rect(painter.rgba, w, h, (ox - 12, oy, 3, p.height), REVISION_BAR);
                }
                if !p.comment_ids.is_empty() {
                    let right = ox + vt.text_w as i32;
                    fill_rect(painter.rgba, w, h, (right + 6, oy + 4, 8, 8), COMMENT_MARK);
                }
                let selected = match focus {
                    Focus::Image { block, image_idx } if block == idx => Some(image_idx),
                    _ => None,
                };
                painter.para(p, show_caret && focus.block() == idx, selected);
            }
            CanvasBlock::Table(t) => {
                let active = match focus {
                    Focus::Cell {
                        block,
                        row,
                        col,
                        para,
                    } if block == idx => Some((row, col, para)),
                    _ => None,
                };
                painter.table(t, 0, active, show_caret, *markup);
            }
        }
    }
}

/// Marks the paragraph at `focus`, which holds the content control that has the keyboard, on a
/// canvas that [`paint_canvas_as`] painted: a bar left of the line the caret is on.
pub fn paint_control_mark(doc: &CanvasDoc, vt: &ViewportTransform, focus: Focus, rgba: &mut [u8]) {
    let Some(p) = doc.para_at(focus) else { return };
    let (cx, cy, line_h) = p.caret_rect();
    if let Some(web) = vt.web {
        return paint_cursor(
            rgba,
            web,
            vt.web_point(p.x_left + cx, p.y_top + cy),
            line_h,
            true,
            Color::rgb(0, 0, 0),
        );
    }
    let (x, y) = vt.doc_to_canvas(p.x_left + cx, p.y_top + cy);
    let bar = (x - CONTROL_BAR_W - 2, y, CONTROL_BAR_W, line_h);
    fill_rect(rgba, vt.px_w as i32, vt.px_h as i32, bar, FOCUS_BORDER);
}

/// Paints the print view: the desk and every page of `layout` that `view` shows, with its
/// watermark, header, footer, body slices and notes, then the caret or the bar of `marks`. The pages are painted unzoomed and
/// the canvas is scaled once at the end, so at 100% no pixel is resampled.
pub fn paint_paginated_canvas(
    layout: &PageLayout,
    doc: &mut CanvasDoc,
    swash: &mut SwashCache,
    view: &PageView,
    (focus, show_caret): (Focus, bool),
    (look, marks): (CanvasLook, PageMarks<'_>),
    rgba: &mut Vec<u8>,
) {
    paint_pages(
        layout,
        doc,
        swash,
        view,
        (focus, show_caret),
        (look, marks, false),
        rgba,
    );
}

/// [`paint_paginated_canvas`], or with `print_mode` the pages as they print: a table row has
/// only the fill the document gives it, and a header or footer its own colours.
fn paint_pages(
    layout: &PageLayout,
    doc: &mut CanvasDoc,
    swash: &mut SwashCache,
    view: &PageView,
    (focus, show_caret): (Focus, bool),
    (look, marks, print_mode): (CanvasLook, PageMarks<'_>, bool),
    rgba: &mut Vec<u8>,
) {
    let pal = PaperPalette::of(look.dark_paper);
    let raster = Raster::new(view.projection);
    let [w, h] = raster.size;
    let mut canvas = std::mem::take(rgba);
    canvas.resize((w as usize) * (h as usize) * 4, 0);
    for px in canvas.as_chunks_mut::<4>().0 {
        *px = pal.desk;
    }
    let caret = doc.para_at(focus).map(ParaBlock::caret);
    let caret = caret.filter(|_| show_caret && !matches!(focus, Focus::Image { .. }));
    let caret = caret.and_then(|byte| layout.caret_in_pages(focus, byte, &doc.blocks));
    let origin = |page: &PageSheet| {
        let centred = (layout.max_page_w_px - page.width_px) / 2;
        (centred - raster.start[0], page.sheet_y_px - raster.start[1])
    };
    let mut painter = Painter {
        rgba: &mut canvas,
        size: (w, h),
        fonts: &mut doc.fonts,
        swash,
        vt: &view.vt,
        clip: (0, h),
        pal,
        ink: pal.ink,
        show_invisibles: look.show_invisibles,
        print_mode,
    };
    let editing = look.editing_story.filter(|_| !print_mode);
    for page in &layout.pages {
        let (left, top) = origin(page);
        if top + page.height_px + 5 < 0 || top > h {
            continue;
        }
        let (pw, ph) = (page.width_px, page.height_px);
        painter.fill((left + 5, top + 5, pw, ph), pal.shadow);
        painter.fill((left - 1, top - 1, pw + 2, ph + 2), pal.border);
        painter.fill((left, top, pw, ph), page.background.unwrap_or(pal.paper));
        painter.ink = pal.ink_on(page.background);
        if page.borders_behind {
            painter.boxed(&page.borders, (left, top));
        }
        if let Some(mark) = marks.watermark.filter(|m| !m.text.trim().is_empty()) {
            painter.watermark(mark, (left, top, pw, ph));
        }
        painter.floats(page, (left, top), true);
        for story in page.header.iter().chain(&page.footer) {
            let active = editing == Some((page.section_index, story.kind, story.slot));
            let story_ink = (!print_mode && !active).then_some(pal.muted);
            let (x, y) = (left + story.rect_px.0, top + story.rect_px.1);
            for block in &story.blocks {
                let para = match block {
                    StoryBlock::Paragraph(para) => para,
                    StoryBlock::Table {
                        y_offset_px,
                        shaped,
                        source,
                    } => {
                        painter.page_nested((shaped, source), (x, y + y_offset_px), doc.markup);
                        continue;
                    }
                };
                let at = (x, y + para.y_offset_px);
                painter.text(&para.buffer, at, 0..usize::MAX, story_ink);
                for image in &para.images {
                    let (ix, iy, iw, ih) = image.rect;
                    let rect = (at.0 + ix, at.1 + iy, iw, ih);
                    match &image.pixels {
                        Some(pixels) => blit(painter.rgba, w, h, rect, pixels),
                        None => painter.placeholder(rect, image),
                    }
                }
            }
        }
        let cx = PageCx {
            layout,
            blocks: &doc.blocks,
            markup: doc.markup,
            focus,
            page: page.page_index,
            origin: (left, top),
        };
        for slice in &page.slices {
            painter.page_para(&cx, slice);
            painter.page_table(&cx, slice);
        }
        painter.equations(page, (left, top));
        painter.charts(page, (left, top));
        for &(x, y0, y1) in &page.column_separators {
            painter.fill((left + x, top + y0, 1, y1 - y0), pal.border);
        }
        if let Some(rule_y) = page.footnote_rule_y_px {
            let (content_left, _, content_w, _) = page.content_rect_px;
            let y = top + rule_y + FOOTNOTE_RULE_GAP_PX / 2;
            painter.fill((left + content_left, y, content_w / 3, 1), pal.border);
        }
        for note in &page.footnotes {
            let (x, y) = (left + note.rect_px.0, top + note.rect_px.1);
            for para in &note.paragraphs {
                painter.text(&para.buffer, (x, y + para.y_offset_px), 0..usize::MAX, None);
            }
        }
        for label in &page.line_labels {
            painter.label(
                (&label.number.to_string(), None),
                Metrics::new(12., 16.),
                (left + label.x, top + label.y),
                1.,
            );
        }
        painter.floats(page, (left, top), false);
        if !page.borders_behind {
            painter.boxed(&page.borders, (left, top));
        }
        if let Some((sec, kind, slot)) = editing {
            let (_, body_top, _, height) = page.content_rect_px;
            let [r, g, b, _] = page.background.unwrap_or(pal.paper);
            painter.blend(
                (left, top + body_top, pw, height),
                Color::rgba(r, g, b, 150),
            );
            let band = page.story_band(kind);
            if (sec, slot) == (band.section_index, band.slot) {
                let (x, y, w, h) = band.rect_px;
                stroke_rect(
                    painter.rgba,
                    painter.size,
                    (left + x, top + y, w, h),
                    2,
                    FOCUS_BORDER,
                );
            }
        }
    }
    raster.finish(canvas, rgba);
    if let Some(c) = caret.filter(|_| editing.is_none()) {
        let page = &layout.pages[c.page_index];
        let x = (layout.max_page_w_px - page.width_px) / 2 + c.sheet_x_px;
        paint_cursor(
            rgba,
            view.projection,
            [x.into(), c.doc_y_px.into()],
            c.height_px,
            marks.control,
            pal.cursor,
        );
    }
}

/// Live caret on the composed surface, independent of document rasterization.
pub(super) fn live_caret(
    surf: &mut super::pixel_ui::PixelSurface<'_>,
    view: CanvasProjection,
    point: [f64; 2],
    height: f64,
    dark: bool,
) {
    let [x, y] = view.screen(point).map(|v| v.round() as f32);
    surf.fill_rect(
        [x, y, 2., (height * view.scale).round().max(1.) as f32],
        PaperPalette::of(dark).cursor.as_rgba(),
    );
}

fn paint_cursor(
    rgba: &mut [u8],
    view: CanvasProjection,
    point: [f64; 2],
    height: i32,
    control: bool,
    color: Color,
) {
    let [w, h] = view.viewport_px.map(|v| v as i32);
    let [x, y] = view.screen(point).map(|v| v.round() as i32);
    let height = (f64::from(height) * view.scale).round().max(1.) as i32;
    if control {
        fill_rect(
            rgba,
            w,
            h,
            (x - CONTROL_BAR_W - 2, y, CONTROL_BAR_W, height),
            FOCUS_BORDER,
        );
    } else {
        blend_rect(rgba, w, h, (x, y, 2, height), color);
    }
}

/// Page `page_index` of `layout` alone, as it prints: `(width, height, RGBA)` at 96 dpi on
/// light paper, without desk, caret or formatting marks. The print view paints it, looking at
/// exactly that sheet.
pub fn paint_page_rgba(
    layout: &PageLayout,
    page_index: usize,
    doc: &mut CanvasDoc,
    swash: &mut SwashCache,
    watermark: Option<&WatermarkSpec>,
) -> (u32, u32, Vec<u8>) {
    let page = &layout.pages[page_index];
    let (w, h) = (page.width_px as u32, page.height_px as u32);
    // The print view reads only the pixel size of the viewport.
    let mut vt = ViewportTransform::new((0, 0), (0, 0), false, 0);
    (vt.px_w, vt.px_h) = (w, h);
    let mut print = CanvasProjection::new(vt.viewport_px(), vt.viewport_px(), 1., [0.; 2]);
    print.origin = [
        -f64::from((layout.max_page_w_px - page.width_px) / 2),
        -f64::from(page.sheet_y_px),
    ];
    let view = PageView::project(vt, print);
    let marks = PageMarks {
        watermark,
        control: false,
    };
    let mut rgba = Vec::new();
    paint_pages(
        layout,
        doc,
        swash,
        &view,
        (Focus::Paragraph(0), false),
        (CanvasLook::default(), marks, true),
        &mut rgba,
    );
    (w, h, rgba)
}

/// `text` cut or padded with spaces to exactly `cols` terminal columns.
pub fn fit_cols(text: &str, cols: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let cw = ch.width().unwrap_or(0);
        if used + cw > cols {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.extend(std::iter::repeat_n(' ', cols - used));
    out
}

/// Writes one run of native terminal cells at 0-based `(col, row)` in the given colours.
pub fn write_cells<W: Write>(
    out: &mut W,
    (col, row): (u16, u16),
    cols: u16,
    (bg, fg): ((u8, u8, u8), (u8, u8, u8)),
    text: &str,
) -> io::Result<()> {
    write!(
        out,
        "\x1b[{};{}H\x1b[48;2;{};{};{}m\x1b[38;2;{};{};{}m{}\x1b[0m",
        row + 1,
        col + 1,
        bg.0,
        bg.1,
        bg.2,
        fg.0,
        fg.1,
        fg.2,
        fit_cols(text, usize::from(cols))
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeHandle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageResizeAnchor {
    pub orig_emu: (u64, u64),
    pub orig_display_logical_px: (f64, f64),
    pub orig_rect_doc_px: (i32, i32, i32, i32),
}
impl ImageResizeAnchor {
    pub fn new(image: &ImageItem, rect: super::layout::PxRect) -> Self {
        let orig_emu = if image.width_emu > 0 && image.height_emu > 0 {
            (image.width_emu, image.height_emu)
        } else {
            // Match the renderer's natural size when the source omits extents.
            let (w, h) = image.size_px(i32::MAX);
            (w as u64 * EMU_PER_PX, h as u64 * EMU_PER_PX)
        };
        Self {
            orig_emu,
            orig_display_logical_px: (rect.2.into(), rect.3.into()),
            orig_rect_doc_px: rect,
        }
    }
    /// Keep the opposite edge or corner stationary.
    pub fn preview_rect(&self, handle: ResizeHandle, emu: (u64, u64)) -> super::layout::PxRect {
        let (x, y, w, h) = self.orig_rect_doc_px;
        let width = (w as f64 * emu.0 as f64 / self.orig_emu.0 as f64)
            .round()
            .max(1.) as i32;
        let height = (h as f64 * emu.1 as f64 / self.orig_emu.1 as f64)
            .round()
            .max(1.) as i32;
        let (dx, dy) = handle.axes();
        (
            x + ((w - width) as f64 * (1. - dx) / 2.).round() as i32,
            y + ((h - height) as f64 * (1. - dy) / 2.).round() as i32,
            width,
            height,
        )
    }
}
impl ResizeHandle {
    const ALL: [Self; 8] = [
        Self::TopLeft,
        Self::Top,
        Self::TopRight,
        Self::Right,
        Self::BottomRight,
        Self::Bottom,
        Self::BottomLeft,
        Self::Left,
    ];
    fn axes(self) -> (f64, f64) {
        use ResizeHandle::*;
        match self {
            TopLeft => (-1., -1.),
            Top => (0., -1.),
            TopRight => (1., -1.),
            Right => (1., 0.),
            BottomRight => (1., 1.),
            Bottom => (0., 1.),
            BottomLeft => (-1., 1.),
            Left => (-1., 0.),
        }
    }
    fn point(self, (x, y, w, h): (f64, f64, f64, f64)) -> (f64, f64) {
        let (a, b) = self.axes();
        (x + (a + 1.) * w / 2., y + (b + 1.) * h / 2.)
    }
    pub fn lock_aspect(self, shift: bool) -> bool {
        let (x, y) = self.axes();
        (x * y != 0.) ^ shift
    }
}

pub fn image_handle_hit(
    rect_screen_px: (f64, f64, f64, f64),
    screen_pt: [f64; 2],
    cell_px: (f64, f64),
) -> Option<ResizeHandle> {
    ResizeHandle::ALL
        .into_iter()
        .filter_map(|h| {
            let (x, y) = h.point(rect_screen_px);
            let (dx, dy) = (x - screen_pt[0], y - screen_pt[1]);
            (dx.abs() <= cell_px.0.max(4.) && dy.abs() <= cell_px.1.max(4.))
                .then_some((h, dx * dx + dy * dy))
        })
        .min_by(|a, b| {
            b.0.lock_aspect(false)
                .cmp(&a.0.lock_aspect(false))
                .then_with(|| a.1.total_cmp(&b.1))
        })
        .map(|a| a.0)
}

pub fn compute_resized_emu(
    anchor: &ImageResizeAnchor,
    handle: ResizeHandle,
    delta_screen_px: [f64; 2],
    scale: f64,
    lock_aspect: bool,
) -> (u64, u64) {
    let (w, h) = (anchor.orig_emu.0 as f64, anchor.orig_emu.1 as f64);
    let (a, b) = handle.axes();
    let (dw, dh) = anchor.orig_display_logical_px;
    let dx = a * delta_screen_px[0] / scale * (w / dw);
    let dy = b * delta_screen_px[1] / scale * (h / dh);
    let emu = |v: f64| v.round().max(EMU_PER_PX as f64) as u64;
    if lock_aspect {
        let ratio = if (dx / w).abs() >= (dy / h).abs() {
            dx / w
        } else {
            dy / h
        };
        let factor = (1. + ratio).max(EMU_PER_PX as f64 / w.min(h));
        (emu(w * factor), emu(h * factor))
    } else {
        (emu(w + dx), emu(h + dy))
    }
}

fn image_handles(rgba: &mut [u8], size: (i32, i32), (x, y, w, h): super::layout::PxRect) {
    for handle in ResizeHandle::ALL {
        let (px, py) = handle.point((x.into(), y.into(), w.into(), h.into()));
        let square = (px.round() as i32 - 3, py.round() as i32 - 3, 7, 7);
        fill_rect(rgba, size.0, size.1, square, FOCUS_BORDER);
        stroke_rect(rgba, size, square, 1, [255; 4]);
    }
}

/// Transient chrome composited on the screen raster, outside the print path.
/// For Continuous pass the projection with its origin at the text area.
pub struct DirectOverlay<'a> {
    pub rgba: &'a mut [u8],
    pub view: CanvasProjection,
    pub fonts: &'a mut FontSystem,
    pub swash: &'a mut SwashCache,
}
impl DirectOverlay<'_> {
    pub fn story_caret(&mut self, point: [f64; 2], height: f64) {
        paint_cursor(
            self.rgba,
            self.view,
            point,
            height as i32,
            false,
            Color::rgb(37, 99, 235),
        );
    }
    pub fn selection(&mut self, left: i32, top: i32, right: i32, bottom: i32) {
        let [x, y] = self.point(left, top);
        let [r, b] = self.point(right, bottom);
        let (w, h) = self.size();
        blend_rect(
            self.rgba,
            w,
            h,
            (x, y, r - x, b - y),
            Color::rgba(37, 99, 235, 60),
        );
    }
    fn size(&self) -> (i32, i32) {
        (
            self.view.viewport_px[0] as i32,
            self.view.viewport_px[1] as i32,
        )
    }
    fn point(&self, x: i32, y: i32) -> [i32; 2] {
        self.view
            .screen([x.into(), y.into()])
            .map(|v| v.round() as i32)
    }
    fn dashed(&mut self, vertical: bool, pos: i32, start: i32, end: i32, color: [u8; 4]) {
        let (w, h) = self.size();
        let end = end.min(if vertical { h } else { w });
        for i in (start.max(0)..end).step_by(8) {
            let n = (end - i).min(4);
            let rect = if vertical {
                (pos, i, 1, n)
            } else {
                (i, pos, n, 1)
            };
            fill_rect(self.rgba, w, h, rect, color);
        }
    }
    pub fn guide(&mut self, vertical: bool, screen_px: f64) {
        self.dashed(
            vertical,
            screen_px.round() as i32,
            0,
            if vertical {
                self.size().1
            } else {
                self.size().0
            },
            FOCUS_BORDER,
        );
    }
    fn chip(&mut self, text: &str, cx: i32, cy: i32) {
        let (w, h) = self.size();
        let mut b = Buffer::new(self.fonts, Metrics::new(12., 16.));
        b.set_text(text, &Attrs::new(), Shaping::Advanced, None);
        b.shape_until_scroll(self.fonts, false);
        let width = b.layout_runs().next().map_or(0., |r| r.line_w).ceil() as i32 + 8;
        let x = (cx - width / 2).clamp(0, (w - width).max(0));
        let y = (cy - 9).clamp(0, (h - 18).max(0));
        let rect = (x, y, width, 18);
        fill_rect(self.rgba, w, h, rect, [239, 246, 255, 255]);
        stroke_rect(self.rgba, (w, h), rect, 1, FOCUS_BORDER);
        b.draw(
            self.fonts,
            self.swash,
            Color::rgb(24, 66, 152),
            |rx, ry, rw, rh, c| {
                blend_rect(
                    self.rgba,
                    w,
                    h,
                    (x + 4 + rx, y + 1 + ry, rw as i32, rh as i32),
                    c,
                );
            },
        );
    }
    pub fn image(&mut self, rect: super::layout::PxRect, preview_emu: Option<(u64, u64)>) {
        let (x, y, w, h) = rect;
        let [l, t] = self.point(x, y);
        let [r, b] = self.point(x + w, y + h);
        let size = self.size();
        let screen = (l, t, r - l, b - t);
        if let Some((cw, ch)) = preview_emu {
            for y in [t, b] {
                self.dashed(false, y, l, r, FOCUS_BORDER);
            }
            for x in [l, r] {
                self.dashed(true, x, t, b, FOCUS_BORDER);
            }
            let label = format!("{:.1} × {:.1} mm", cw as f64 / 36000., ch as f64 / 36000.);
            self.chip(&label, (l + r) / 2, t - 16);
        } else {
            stroke_rect(self.rgba, size, screen, 1, FOCUS_BORDER);
            image_handles(self.rgba, size, screen);
        }
    }

    pub fn table(
        &mut self,
        grid: &super::table::TableGeometry,
        hover: Option<super::table::TableAffordance>,
        show_gridlines: bool,
    ) {
        use super::table::TableAffordance::*;
        let (Some(first), Some(last)) = (grid.rows.first(), grid.rows.last()) else {
            return;
        };
        let [l, t] = self.point(grid.edges[0], first.1);
        let [r, b] = self.point(*grid.edges.last().unwrap(), last.2);
        if show_gridlines {
            let line = [151, 171, 197, 255];
            for &x in &grid.edges {
                self.dashed(true, self.point(x, 0)[0], t, b, line);
            }
            self.dashed(false, t, l, r, line);
            for &(_, _, y) in &grid.rows {
                self.dashed(false, self.point(0, y)[1], l, r, line);
            }
        }
        match hover {
            Some(AddCol { boundary, .. }) => {
                self.chip("+Col", self.point(grid.edges[boundary], 0)[0], t - 16)
            }
            Some(AddRow { after_row, .. }) => {
                let y = grid
                    .rows
                    .iter()
                    .find(|r| Some(r.0) == after_row)
                    .map_or(first.1, |r| r.2);
                self.chip("+Row", l - 20, self.point(0, y)[1]);
            }
            Some(ColBorder { x_px, .. }) => {
                self.dashed(true, self.point(x_px, 0)[0], t, b, FOCUS_BORDER)
            }
            Some(RowBorder { y_px, .. }) => {
                self.dashed(false, self.point(0, y_px)[1], l, r, FOCUS_BORDER)
            }
            _ => {}
        }
    }
}
