//! Viewport geometry, pixel painting and terminal graphics encoding for the canvas.

use std::io::{self, Write};
use std::sync::Arc;

use anyhow::{anyhow, Result};
use bitefoundry_docx::{BorderSpec, CellBorders};
use bitefoundry_media::{
    compute_sixel_safe_pixel_height, decode_and_render_for_protocol, encode_sixel_rgba, FitBox,
    TerminalGraphicsCaps,
};
use cosmic_text::{Attrs, Buffer, Color, Edit, Family, FontSystem, Metrics, Shaping, SwashCache};
use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder};
use unicode_width::UnicodeWidthChar;

use super::image::{blit, ImageItem};
use super::layout::{
    parse_hex_color, CanvasBlock, CanvasDoc, Focus, MarkupView, ParaBlock, DEFAULT_FONT,
    HIGHLIGHTS, INK, META_BOLD, PAGE_BREAK_H,
};
use super::table::TableBlock;

pub const DESK_BG: [u8; 4] = [0xE2, 0xE8, 0xF0, 0xFF];
const SHADOW_BG: [u8; 4] = [0xCB, 0xD5, 0xE1, 0xFF];
const PAPER_BG: [u8; 4] = [0xFF, 0xFF, 0xFF, 0xFF];
const BORDER_BG: [u8; 4] = [0x94, 0xA3, 0xB8, 0xFF];
const HEADER_BG: [u8; 4] = [0xF8, 0xFA, 0xFC, 0xFF];
const PLACEHOLDER_BG: [u8; 4] = [0xF1, 0xF5, 0xF9, 0xFF];
/// Border of the focused table cell and outline of the selected image.
const FOCUS_BORDER: [u8; 4] = [0x25, 0x63, 0xEB, 0xFF];
const REVISION_BAR: [u8; 4] = [0xB9, 0x1C, 0x1C, 0xFF];
const COMMENT_MARK: [u8; 4] = [0xF5, 0x9E, 0x0B, 0xFF];
const CURSOR_COLOR: Color = Color::rgb(0x1D, 0x4E, 0xD8);
const SELECT_BG: Color = Color::rgb(0xBF, 0xDB, 0xFE);
const SELECT_FG: Color = Color::rgb(0x0F, 0x17, 0x2A);

/// Gap between the top of the canvas and the paper, and between the paper edge and the text.
const PAPER_TOP: i32 = 14;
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
}

impl ViewportTransform {
    pub fn new(
        term: (u16, u16),
        cell_px: (u16, u16),
        sidebar_open: bool,
        scroll_y_px: i32,
    ) -> Self {
        let (term_w, term_h) = term;
        let cell_w = u32::from(cell_px.0.max(4));
        let cell_h = u32::from(cell_px.1.max(8));
        let sidebar_w = if sidebar_open && term_w >= 30 {
            32u16.min(term_w / 3)
        } else {
            0
        };
        let canvas_cols = term_w - sidebar_w;
        let canvas_rows = term_h.saturating_sub(2);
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
            sidebar_w,
            canvas_col0: sidebar_w,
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

    pub fn doc_to_canvas(&self, x: i32, y: i32) -> (i32, i32) {
        (self.text_x + x, PAPER_TOP + PAD_Y + y - self.scroll_y_px)
    }

    pub fn canvas_to_doc(&self, px: i32, py: i32) -> (i32, i32) {
        (px - self.text_x, py - PAPER_TOP - PAD_Y + self.scroll_y_px)
    }

    /// Document point under the centre of terminal cell `(col, row)`; `None` on the toolbar,
    /// the status bar or the sidebar.
    pub fn cell_to_doc(&self, col: u16, row: u16) -> Option<(i32, i32)> {
        let on_canvas =
            row >= 1 && row <= self.canvas_rows && col >= self.canvas_col0 && col < self.term_w;
        on_canvas.then(|| {
            let px = u32::from(col - self.canvas_col0) * self.cell_w + self.cell_w / 2;
            let py = u32::from(row - 1) * self.cell_h + self.cell_h / 2;
            self.canvas_to_doc(px as i32, py as i32)
        })
    }

    /// Terminal cell showing document point `(x, y)`; `None` when it is scrolled out of view.
    pub fn doc_to_cell(&self, x: i32, y: i32) -> Option<(u16, u16)> {
        let (px, py) = self.doc_to_canvas(x, y);
        let visible = px >= 0 && py >= 0 && (px as u32) < self.px_w && (py as u32) < self.px_h;
        visible.then(|| {
            (
                self.canvas_col0 + (px as u32 / self.cell_w) as u16,
                1 + (py as u32 / self.cell_h) as u16,
            )
        })
    }

    /// Largest useful scroll offset for a document `doc_h` pixels tall.
    pub fn max_scroll(&self, doc_h: i32) -> i32 {
        (doc_h + 2 * (PAPER_TOP + PAD_Y) - self.px_h as i32).max(0)
    }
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
/// edge the file says nothing about is a thin grey line.
fn border_stroke(spec: Option<&BorderSpec>) -> Option<(i32, [u8; 4])> {
    let Some(spec) = spec else {
        return Some((1, BORDER_BG));
    };
    if matches!(spec.style.as_str(), "none" | "nil") {
        return None;
    }
    // Eighths of a point to pixels at 96 dpi.
    let px = (spec.size_eighths_pt.unwrap_or(4) as f32 / 6.0).round() as i32;
    let color = spec.color.as_deref().and_then(parse_hex_color);
    Some((px.clamp(1, 3), color.map_or(BORDER_BG, |c| c.as_rgba())))
}

/// The canvas being painted and what it is painted with.
struct Painter<'a> {
    rgba: &'a mut [u8],
    size: (i32, i32),
    fonts: &'a mut FontSystem,
    swash: &'a mut SwashCache,
    vt: &'a ViewportTransform,
}

impl Painter<'_> {
    /// Draws the text of `p` and the images below it. `selected` is the index of the image
    /// that has the focus.
    fn para(&mut self, p: &mut ParaBlock, caret: bool, selected: Option<usize>) {
        let (w, h) = self.size;
        let (ox, oy) = self.vt.doc_to_canvas(p.x_left, p.y_top);
        let rgba = &mut *self.rgba;
        let db = self.fonts.db();
        // Glyph boxes `(x0, x1, y0, y1, dy, faux_bold)`: the pixels of super- and subscript move
        // by `dy`, and bold text in a font without a bold face is drawn twice, a pixel apart.
        let mut shifted: Vec<(i32, i32, i32, i32, i32, bool)> = Vec::new();
        // With all markup on, the tracked changes are drawn in place of the editor's text.
        let caret_at = p.shown_markup().map(|_| p.caret_rect());
        let mut glyph_boxes = |buffer: &Buffer| {
            for run in buffer.layout_runs() {
                let (top, line_h) = (run.line_top as i32, run.line_height as i32);
                for glyph in run.glyphs {
                    let (x, gw) = (glyph.x as i32, glyph.w.ceil() as i32 + 1);
                    let highlight = (glyph.metadata >> 2 & 0x1F).checked_sub(1);
                    if let Some((_, color)) = highlight.and_then(|i| HIGHLIGHTS.get(i)) {
                        fill_rect(rgba, w, h, (ox + x, oy + top, gw, line_h), *color);
                    }
                    let dy = match glyph.metadata & 3 {
                        1 => -(run.line_height * 0.22),
                        2 => run.line_height * 0.16,
                        _ => 0.0,
                    };
                    let faux_bold = glyph.metadata & META_BOLD != 0
                        && db.face(glyph.font_id).is_some_and(|f| f.weight.0 < 600);
                    if dy != 0.0 || faux_bold {
                        shifted.push((x, x + gw, top, top + line_h, dy as i32, faux_bold));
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
            let inside = |s: &&(i32, i32, i32, i32, i32, bool)| {
                (s.0..s.1).contains(&rx) && (s.2..s.3).contains(&ry)
            };
            let glyph = (rw, rh) == (1, 1);
            let (dy, faux_bold) = shifted
                .iter()
                .find(inside)
                .filter(|_| glyph)
                .map_or((0, false), |s| (s.4, s.5));
            let ry = ry + dy;
            if faux_bold {
                let (r, g, b, a) = color.as_rgba_tuple();
                let soft = Color::rgba(r, g, b, (u16::from(a) * 3 / 4) as u8);
                blend_rect(rgba, w, h, (ox + rx + 1, oy + ry, 1, 1), soft);
            }
            // The editor reports its caret as a 1px-wide rectangle of line height.
            let is_caret = rw == 1 && rh > 1 && color == CURSOR_COLOR;
            if is_caret && !caret {
                return;
            }
            let rw = if is_caret { 2 } else { rw as i32 };
            blend_rect(rgba, w, h, (ox + rx, oy + ry, rw, rh as i32), color);
        };
        match (caret_at, &mut p.markup) {
            (Some((x, y, line_h)), Some(markup)) => {
                markup.buffer.draw(self.fonts, self.swash, INK, &mut put);
                put(x, y, 1, line_h as u32, CURSOR_COLOR);
            }
            _ => {
                let (fonts, swash) = (&mut *self.fonts, &mut *self.swash);
                p.editor
                    .draw(fonts, swash, INK, CURSOR_COLOR, SELECT_BG, SELECT_FG, put);
            }
        }
        for (idx, image) in p.images.iter().enumerate() {
            let (ix, iy, iw, ih) = image.rect;
            let rect = (ox + ix, oy + iy, iw, ih);
            match &image.pixels {
                Some(pixels) => blit(self.rgba, w, h, rect, pixels),
                None => self.placeholder(rect, image),
            }
            if selected == Some(idx) {
                let outline = (rect.0 - 2, rect.1 - 2, iw + 4, ih + 4);
                stroke_rect(self.rgba, self.size, outline, 2, FOCUS_BORDER);
            }
        }
    }

    /// Draws one line of `text` with its top at `y`. `anchor` says which point of the line is
    /// at `x`: `0.0` its left end, `0.5` its centre, `1.0` its right end.
    fn label(&mut self, text: &str, metrics: Metrics, (x, y): (i32, i32), anchor: f32) {
        let (w, h) = self.size;
        let mut label = Buffer::new(self.fonts, metrics);
        let attrs = Attrs::new().family(Family::Name(DEFAULT_FONT)).color(INK);
        label.set_text(text, &attrs, Shaping::Advanced, None);
        label.shape_until_scroll(self.fonts, false);
        let width = label.layout_runs().next().map_or(0.0, |run| run.line_w);
        let x = x - (width * anchor) as i32;
        let rgba = &mut *self.rgba;
        label.draw(self.fonts, self.swash, INK, |rx, ry, rw, rh, color| {
            blend_rect(rgba, w, h, (x + rx, y + ry, rw as i32, rh as i32), color);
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
                fill_rect(self.rgba, w, h, dash, BORDER_BG);
            }
        }
        self.label("Page Break", Metrics::new(11.0, 14.0), (centre, y + 4), 0.5);
    }

    /// A labelled box in place of an image that cannot be shown.
    fn placeholder(&mut self, rect: (i32, i32, i32, i32), image: &ImageItem) {
        let (w, h) = self.size;
        fill_rect(self.rgba, w, h, rect, PLACEHOLDER_BG);
        stroke_rect(self.rgba, self.size, rect, 1, BORDER_BG);
        let mut label = Buffer::new(self.fonts, Metrics::new(13.0, 18.0));
        label.set_size(Some((rect.2 - 12).max(24) as f32), Some(rect.3 as f32));
        let attrs = Attrs::new().family(Family::Name(DEFAULT_FONT)).color(INK);
        label.set_text(&image.label(), &attrs, Shaping::Advanced, None);
        label.shape_until_scroll(self.fonts, false);
        let rgba = &mut *self.rgba;
        label.draw(self.fonts, self.swash, INK, |rx, ry, rw, rh, color| {
            let at = (rect.0 + 6 + rx, rect.1 + 4 + ry, rw as i32, rh as i32);
            blend_rect(rgba, w, h, at, color);
        });
    }

    /// Draws every cell of `t` with its fill, borders and text; `active` is the focused cell.
    /// A merged cell is drawn once, over all the rows and columns it spans.
    fn table(&mut self, t: &mut TableBlock, active: Option<(usize, usize)>, show_caret: bool) {
        type Edge = fn(&CellBorders) -> &Option<BorderSpec>;
        let (w, h) = self.size;
        let (ox, oy) = self.vt.doc_to_canvas(0, t.y_top);
        let (rows, cols) = (t.rows.len(), t.col_ids.len());
        let focused = active.filter(|&(r, c)| t.rows.get(r).is_some_and(|row| c < row.cells.len()));
        let focused = focused.map(|(r, c)| t.master(r, c));
        let mut focus_rect = None;
        for f in t.footprints.clone() {
            let (x, y, cw, ch) = t.cell_rect(&f);
            // One pixel wider and taller, so neighbouring cells share their border line.
            let (x, y, cw, ch) = (ox + x, oy + y, cw + 1, ch + 1);
            let at = (f.physical_row, f.physical_col);
            let cell = &t.rows[at.0].cells[at.1];
            let shading = cell.shading.as_deref().and_then(parse_hex_color);
            let fill = shading.map(|c| c.as_rgba());
            if let Some(fill) = fill.or((at.0 == 0).then_some(HEADER_BG)) {
                fill_rect(self.rgba, w, h, (x, y, cw, ch), fill);
            }
            // The cell's own border, else the table's: its outer one on the table's edge and
            // its inside one between cells.
            let stroke = |own: Edge, inside: Edge, outer: bool| {
                let of_cell = cell.borders.as_ref().and_then(|b| own(b).as_ref());
                let of_table = t.borders.as_ref();
                let of_table =
                    of_table.and_then(|b| if outer { own(b) } else { inside(b) }.as_ref());
                border_stroke(of_cell.or(of_table))
            };
            let (bottom, right) = (f.row_start + f.row_span, f.col_start + f.col_span);
            let edges = [
                stroke(|b| &b.top, |b| &b.inside_h, f.row_start == 0),
                stroke(|b| &b.bottom, |b| &b.inside_h, bottom == rows),
                stroke(|b| &b.left, |b| &b.inside_v, f.col_start == 0),
                stroke(|b| &b.right, |b| &b.inside_v, right == cols),
            ];
            for (side, edge) in edges.into_iter().enumerate() {
                let Some((px, color)) = edge else { continue };
                let line = match side {
                    0 => (x, y, cw, px),
                    1 => (x, y + ch - px, cw, px),
                    2 => (x, y, px, ch),
                    _ => (x + cw - px, y, px, ch),
                };
                fill_rect(self.rgba, w, h, line, color);
            }
            if focused == Some(at) {
                focus_rect = Some((x, y, cw, ch));
            }
            let caret = show_caret && focused == Some(at);
            self.para(&mut t.rows[at.0].cells[at.1].para, caret, None);
        }
        if let Some(rect) = focus_rect {
            stroke_rect(self.rgba, self.size, rect, 2, FOCUS_BORDER);
        }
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
    let focus = focus.into();
    let (w, h) = (vt.px_w as i32, vt.px_h as i32);
    rgba.resize((vt.px_w as usize) * (vt.px_h as usize) * 4, 0);
    for px in rgba.as_chunks_mut::<4>().0 {
        *px = DESK_BG;
    }
    let paper_y = PAPER_TOP - vt.scroll_y_px;
    let paper_h = doc.height + 2 * PAD_Y;
    let paper = (vt.paper_x, paper_y, vt.paper_w, paper_h);
    fill_rect(
        rgba,
        w,
        h,
        (paper.0 + 5, paper.1 + 5, paper.2, paper.3),
        SHADOW_BG,
    );
    fill_rect(
        rgba,
        w,
        h,
        (paper.0 - 1, paper.1 - 1, paper.2 + 2, paper.3 + 2),
        BORDER_BG,
    );
    fill_rect(rgba, w, h, paper, PAPER_BG);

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
                    painter.label(&list.marker, metrics, (ox + p.x_left - 6, oy), 1.0);
                }
                if p.has_revisions && *markup != MarkupView::NoMarkup {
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
                    Focus::Cell { block, row, col } if block == idx => Some((row, col)),
                    _ => None,
                };
                painter.table(t, active, show_caret);
            }
        }
    }
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Number of terminal rows after which a 6-pixel Sixel band ends exactly on a row boundary.
pub fn band_rows(cell_h: u32) -> u16 {
    (6 / gcd(cell_h, 6)) as u16
}

/// A run of canvas rows to repaint with one Sixel image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SixelStrip {
    /// First canvas row (`0` is the terminal row under the toolbar).
    pub row0: u16,
    pub rows: u16,
    /// Pixel height actually encoded; a multiple of 6 so no band spills into the status bar.
    pub px_h: u32,
}

/// Rows that differ between `cur` and `prev`, widened to whole Sixel bands. A `prev` of another
/// size (first frame, resize) makes every row dirty.
pub fn dirty_strip(
    cur: &[u8],
    prev: &[u8],
    px_w: u32,
    cell_h: u32,
    canvas_rows: u16,
) -> Option<SixelStrip> {
    let row_bytes = (px_w as usize) * (cell_h as usize) * 4;
    if row_bytes == 0 || canvas_rows == 0 {
        return None;
    }
    let dirty = |r: &u16| {
        let s = usize::from(*r) * row_bytes;
        prev.len() != cur.len() || cur[s..s + row_bytes] != prev[s..s + row_bytes]
    };
    let first = (0..canvas_rows).find(dirty)?;
    let last = (0..canvas_rows).rev().find(dirty)?;
    let band = band_rows(cell_h);
    let row0 = (first / band) * band;
    let end = ((last + 1).div_ceil(band) * band).min(canvas_rows);
    let rows = end - row0;
    let mut px_h = u32::from(rows) * cell_h;
    if end == canvas_rows {
        px_h = px_h.min(compute_sixel_safe_pixel_height(rows, cell_h as u16));
    }
    (px_h >= 6).then_some(SixelStrip { row0, rows, px_h })
}

/// Writes `strip` of `cur` as Sixel at its terminal position and records exactly those rows in
/// `prev`. Returns the number of bytes written.
pub fn emit_sixel_strip<W: Write>(
    out: &mut W,
    cur: &[u8],
    prev: &mut Vec<u8>,
    vt: &ViewportTransform,
    strip: SixelStrip,
) -> io::Result<usize> {
    let row_bytes = (vt.px_w as usize) * (vt.cell_h as usize) * 4;
    let start = usize::from(strip.row0) * row_bytes;
    let encoded_end = start + (strip.px_h as usize) * (vt.px_w as usize) * 4;
    let sixel = encode_sixel_rgba(&cur[start..encoded_end], vt.px_w, strip.px_h);
    write!(
        out,
        "\x1b[{};{}H{}",
        strip.row0 + 2,
        vt.canvas_col0 + 1,
        sixel
    )?;
    // A `prev` of another size only happens with a strip that spans the whole canvas.
    prev.resize(cur.len(), 0);
    let end = start + usize::from(strip.rows) * row_bytes;
    prev[start..end].copy_from_slice(&cur[start..end]);
    Ok(sixel.len())
}

pub fn encode_png(rgba: &[u8], w: u32, h: u32) -> Result<Vec<u8>> {
    let mut png = Vec::new();
    PngEncoder::new(&mut png).write_image(rgba, w, h, ExtendedColorType::Rgba8)?;
    Ok(png)
}

/// Whole canvas frame as a Kitty or iTerm2 escape payload (per `caps.protocol`).
pub fn pixel_frame_payload(
    rgba: &[u8],
    vt: &ViewportTransform,
    caps: TerminalGraphicsCaps,
) -> Result<Arc<str>> {
    let png = encode_png(rgba, vt.px_w, vt.px_h)?;
    let fit = FitBox {
        view_cols: vt.canvas_cols,
        view_rows: vt.canvas_rows,
        zoom_pct: 100,
        scrollable: false,
    };
    let bg = (DESK_BG[0], DESK_BG[1], DESK_BG[2]);
    decode_and_render_for_protocol(&png, fit, bg, caps)?
        .pixel_payload
        .ok_or_else(|| anyhow!("{} produced no pixel payload", caps.protocol.as_str()))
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
