//! Two-dimensional layout of an equation: the tree of [`MathNode`]s measured with the fonts of the
//! canvas and laid out as glyph runs and rules. The print view and the PDF export paint the
//! same [`MathBox`], so an equation looks the same on both.

use std::collections::BTreeSet;

use anyhow::Result;
use bitefoundry_docx::MathNode;
use cosmic_text::{Attrs, Buffer, Color, FontSystem, LayoutRun, Metrics, Shaping, SwashCache};
use krilla::surface::Surface;

use super::layout::InstalledFonts;
use crate::pdf::{draw_layout_run, stroke_line_pt, PdfFontCache, PX_TO_PT};

/// Height of a line of text above and below its baseline, as parts of the font size.
const ASCENT: f32 = 0.76;
const DESCENT: f32 = 0.24;
/// Height of the math axis, where a fraction bar lies, above the baseline.
const AXIS: f32 = 0.35;
fn math_px(px: f32) -> f32 {
    if px.is_finite() && px > 0. {
        px.min(256.)
    } else {
        5.
    }
}

/// One thing an equation draws. `x` grows to the right from the left edge of its box and `y`
/// grows downwards from the baseline of the box.
#[derive(Debug, Clone, PartialEq)]
pub enum MathDraw {
    Text {
        x: f32,
        y_baseline: f32,
        font_size_px: f32,
        text: String,
    },
    /// A fraction bar, a stroke of a radical or its overline.
    Line {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        thickness: f32,
    },
}

/// An equation laid out: its size about the baseline and what it draws.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MathBox {
    pub width_px: f32,
    pub ascent_px: f32,
    pub descent_px: f32,
    pub items: Vec<MathDraw>,
}

impl MathBox {
    pub fn height_px(&self) -> f32 {
        self.ascent_px + self.descent_px
    }

    /// Adds what `part` draws, moved by `(dx, dy)`. The size of the box stays as it is.
    fn place(&mut self, part: MathBox, dx: f32, dy: f32) {
        self.items
            .extend(part.items.into_iter().map(|item| match item {
                MathDraw::Text {
                    x,
                    y_baseline,
                    font_size_px,
                    text,
                } => MathDraw::Text {
                    x: x + dx,
                    y_baseline: y_baseline + dy,
                    font_size_px,
                    text,
                },
                MathDraw::Line {
                    x0,
                    y0,
                    x1,
                    y1,
                    thickness,
                } => MathDraw::Line {
                    x0: x0 + dx,
                    y0: y0 + dy,
                    x1: x1 + dx,
                    y1: y1 + dy,
                    thickness,
                },
            }));
    }

    fn line(&mut self, (x0, y0): (f32, f32), (x1, y1): (f32, f32), thickness: f32) {
        self.items.push(MathDraw::Line {
            x0,
            y0,
            x1,
            y1,
            thickness,
        });
    }
}

/// What stands for a math character in a font that has no glyph for it.
fn ascii_fallback(c: char) -> &'static str {
    match c {
        '∑' => "Sum",
        '∫' => "Int",
        '∏' => "Prod",
        '±' => "+/-",
        '×' => "x",
        '≤' => "<=",
        '≥' => ">=",
        '≠' => "!=",
        '−' => "-",
        '⋅' => ".",
        '∞' => "inf",
        _ => "?",
    }
}

/// `text` with each character that `has_glyph` refuses written in ASCII: `∑` as `Sum`, `≤` as
/// `<=`, and `?` for one with no such spelling.
pub fn glyph_safe_text(text: &str, has_glyph: impl Fn(char) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c.is_whitespace() || has_glyph(c) {
            true => out.push(c),
            false => out.push_str(ascii_fallback(c)),
        }
    }
    out
}

pub(super) fn shape(fonts: &mut FontSystem, text: &str, size_px: f32) -> Buffer {
    let size_px = math_px(size_px);
    let mut buffer = Buffer::new(fonts, Metrics::new(size_px, size_px * 1.25));
    let attrs = Attrs::new().family(InstalledFonts::of(fonts).family(None));
    buffer.set_text(text, &attrs, Shaping::Advanced, None);
    buffer.shape_until_scroll(fonts, false);
    buffer
}

/// The byte ranges of the clusters of `run` that no font of the host has a glyph for, white
/// space aside, each once.
pub(crate) fn missing_clusters(run: &LayoutRun) -> BTreeSet<(usize, usize)> {
    let absent = run.glyphs.iter().filter(|g| g.glyph_id == 0);
    let shown = |r: &(usize, usize)| run.text.get(r.0..r.1).is_some_and(|t| !t.trim().is_empty());
    absent.map(|g| (g.start, g.end)).filter(shown).collect()
}

/// The characters of `buffer` that no font of the host has a glyph for.
fn missing(buffer: &Buffer) -> Vec<char> {
    let mut out = Vec::new();
    for run in buffer.layout_runs() {
        for (start, end) in missing_clusters(&run) {
            out.extend(run.text[start..end].chars().filter(|c| !c.is_whitespace()));
        }
    }
    out
}

/// `text` set at `size_px`, with the characters the host cannot draw spelled in ASCII.
fn text_box(fonts: &mut FontSystem, text: &str, size_px: f32) -> MathBox {
    let size_px = math_px(size_px);
    let mut text = text.to_string();
    let mut buffer = shape(fonts, &text, size_px);
    let absent = missing(&buffer);
    if !absent.is_empty() {
        text = glyph_safe_text(&text, |c| !absent.contains(&c));
        buffer = shape(fonts, &text, size_px);
    }
    let width_px = buffer
        .layout_runs()
        .map(|run| run.line_w)
        .fold(0.0, f32::max);
    MathBox {
        width_px,
        ascent_px: ASCENT * size_px,
        descent_px: DESCENT * size_px,
        items: match text.is_empty() {
            true => Vec::new(),
            false => vec![MathDraw::Text {
                x: 0.0,
                y_baseline: 0.0,
                font_size_px: size_px,
                text,
            }],
        },
    }
}

/// `nodes` side by side on one baseline.
fn row(fonts: &mut FontSystem, nodes: &[MathNode], px: f32) -> MathBox {
    let mut out = MathBox {
        ascent_px: ASCENT * px,
        descent_px: DESCENT * px,
        ..MathBox::default()
    };
    for n in nodes {
        let part = node(fonts, n, px);
        let (w, a, d) = (part.width_px, part.ascent_px, part.descent_px);
        out.place(part, out.width_px, 0.0);
        out.width_px += w;
        out.ascent_px = out.ascent_px.max(a);
        out.descent_px = out.descent_px.max(d);
    }
    out
}

/// `base` with `sup` raised and `sub` lowered at its right.
fn scripts(
    fonts: &mut FontSystem,
    base: MathBox,
    sub: Option<&[MathNode]>,
    sup: Option<&[MathNode]>,
    px: f32,
) -> MathBox {
    let (x, small) = (base.width_px + 0.05 * px, 0.70 * px);
    let mut out = MathBox {
        width_px: x,
        ascent_px: base.ascent_px,
        descent_px: base.descent_px,
        items: Vec::new(),
    };
    // A tall base carries its scripts at its top and its bottom.
    let up = (0.42 * px).max(base.ascent_px - 0.45 * px);
    let down = (0.25 * px).max(base.descent_px);
    out.place(base, 0.0, 0.0);
    for (script, dy) in [(sup, -up), (sub, down)] {
        let Some(script) = script else {
            continue;
        };
        let part = row(fonts, script, small);
        out.width_px = out.width_px.max(x + part.width_px);
        out.ascent_px = out.ascent_px.max(part.ascent_px - dy);
        out.descent_px = out.descent_px.max(part.descent_px + dy);
        out.place(part, x, dy);
    }
    out
}

/// `mark` as tall as `inner`, centred on it; nothing for an empty mark.
fn fence(fonts: &mut FontSystem, mark: &str, inner: &MathBox, px: f32) -> (MathBox, f32) {
    if mark.is_empty() {
        return (MathBox::default(), 0.0);
    }
    let size = math_px(inner.height_px().max(px));
    let centre = (inner.descent_px - inner.ascent_px) / 2.0;
    (
        text_box(fonts, mark, size),
        centre + (ASCENT - DESCENT) / 2.0 * size,
    )
}

fn node(fonts: &mut FontSystem, node: &MathNode, px: f32) -> MathBox {
    let px = math_px(px);
    let rule = (0.06 * px).max(1.0);
    match node {
        MathNode::Run(text) | MathNode::Raw(text) => text_box(fonts, text, px),
        MathNode::Frac { num, den } => {
            let (num, den) = (row(fonts, num, 0.85 * px), row(fonts, den, 0.85 * px));
            let (pad, gap) = (0.15 * px, 0.12 * px);
            let width = num.width_px.max(den.width_px) + 2.0 * pad;
            let bar_y = -AXIS * px;
            let (num_y, den_y) = (bar_y - gap - num.descent_px, bar_y + gap + den.ascent_px);
            let mut out = MathBox {
                width_px: width + 0.1 * px,
                ascent_px: num.ascent_px - num_y,
                descent_px: den.descent_px + den_y,
                items: Vec::new(),
            };
            let x0 = 0.05 * px;
            let centred = |part: &MathBox| x0 + (width - part.width_px) / 2.0;
            let (num_x, den_x) = (centred(&num), centred(&den));
            out.place(num, num_x, num_y);
            out.line((x0, bar_y), (x0 + width, bar_y), rule);
            out.place(den, den_x, den_y);
            out
        }
        MathNode::Sup { base, sup } => {
            let base = row(fonts, base, px);
            scripts(fonts, base, None, Some(sup), px)
        }
        MathNode::Sub { base, sub } => {
            let base = row(fonts, base, px);
            scripts(fonts, base, Some(sub), None, px)
        }
        MathNode::SubSup { base, sub, sup } => {
            let base = row(fonts, base, px);
            scripts(fonts, base, Some(sub), Some(sup), px)
        }
        MathNode::Sqrt { degree, body } => {
            let body = row(fonts, body, px);
            let degree = degree.as_ref().map(|d| row(fonts, d, 0.60 * px));
            let over_y = -(body.ascent_px + 0.12 * px);
            let foot_y = body.descent_px;
            let tick_y = foot_y - 0.45 * (foot_y - over_y);
            // The degree sits in the crook of the radical, which moves right to make room.
            let deg_w = degree.as_ref().map_or(0.0, |d| d.width_px);
            let x = (deg_w - 0.25 * px).max(0.0);
            let body_x = x + 0.60 * px;
            let end = body_x + body.width_px + 0.08 * px;
            let mut out = MathBox {
                width_px: end + 0.05 * px,
                ascent_px: rule - over_y,
                descent_px: foot_y + rule,
                items: Vec::new(),
            };
            let hook = [
                (x + 0.04 * px, tick_y),
                (x + 0.16 * px, tick_y - 0.07 * px),
                (x + 0.32 * px, foot_y),
                (x + 0.52 * px, over_y),
                (end, over_y),
            ];
            for pair in hook.windows(2) {
                out.line(pair[0], pair[1], rule);
            }
            if let Some(degree) = degree {
                let y = tick_y - 0.14 * px - degree.descent_px;
                out.ascent_px = out.ascent_px.max(degree.ascent_px - y);
                out.place(degree, 0.0, y);
            }
            out.place(body, body_x, 0.0);
            out
        }
        MathNode::Nary { op, sub, sup, body } => {
            let big = math_px(1.35 * px);
            // The operator is centred on the math axis.
            let drop = (ASCENT - DESCENT) / 2.0 * big - AXIS * px;
            let mut sign = text_box(fonts, op, big);
            let items = std::mem::take(&mut sign.items);
            sign.ascent_px -= drop;
            sign.descent_px += drop;
            sign.place(
                MathBox {
                    items,
                    ..MathBox::default()
                },
                0.0,
                drop,
            );
            let mut out = scripts(fonts, sign, sub.as_deref(), sup.as_deref(), px);
            let body = row(fonts, body, px);
            let x = out.width_px + 0.15 * px;
            out.width_px = x + body.width_px;
            out.ascent_px = out.ascent_px.max(body.ascent_px);
            out.descent_px = out.descent_px.max(body.descent_px);
            out.place(body, x, 0.0);
            out
        }
        MathNode::Delim { open, close, inner } => {
            let inner = row(fonts, inner, px);
            let (open, open_y) = fence(fonts, open, &inner, px);
            let (close, close_y) = fence(fonts, close, &inner, px);
            let mut out = MathBox {
                width_px: open.width_px + inner.width_px + close.width_px,
                ascent_px: inner.ascent_px,
                descent_px: inner.descent_px,
                items: Vec::new(),
            };
            let (inner_x, close_x) = (open.width_px, open.width_px + inner.width_px);
            for (mark, y) in [(&open, open_y), (&close, close_y)] {
                out.ascent_px = out.ascent_px.max(mark.ascent_px - y);
                out.descent_px = out.descent_px.max(mark.descent_px + y);
            }
            out.place(open, 0.0, open_y);
            out.place(inner, inner_x, 0.0);
            out.place(close, close_x, close_y);
            out
        }
        MathNode::Matrix { rows } => {
            let cells: Vec<Vec<MathBox>> = rows
                .iter()
                .map(|r| r.iter().map(|cell| row(fonts, cell, px)).collect())
                .collect();
            let cols = cells.iter().map(Vec::len).max().unwrap_or(0);
            let col_w = |c: usize| {
                let widths = cells.iter().filter_map(|r| r.get(c)).map(|b| b.width_px);
                widths.fold(0.0, f32::max)
            };
            let col_ws: Vec<f32> = (0..cols).map(col_w).collect();
            let (col_gap, row_gap) = (0.8 * px, 0.3 * px);
            let extent =
                |r: &Vec<MathBox>, of: fn(&MathBox) -> f32| r.iter().map(of).fold(0.0, f32::max);
            let row_hs: Vec<(f32, f32)> = cells
                .iter()
                .map(|r| (extent(r, |b| b.ascent_px), extent(r, |b| b.descent_px)))
                .collect();
            let gaps = |n: usize, gap: f32| n.saturating_sub(1) as f32 * gap;
            let height = row_hs.iter().map(|h| h.0 + h.1).sum::<f32>() + gaps(cells.len(), row_gap);
            let mut top = -AXIS * px - height / 2.0;
            let mut out = MathBox {
                width_px: col_ws.iter().sum::<f32>() + gaps(cols, col_gap),
                ascent_px: -top,
                descent_px: top + height,
                items: Vec::new(),
            };
            for (r, (ascent, descent)) in cells.into_iter().zip(row_hs) {
                let mut x = 0.0;
                for (cell, w) in r.into_iter().zip(&col_ws) {
                    let dx = x + (w - cell.width_px) / 2.0;
                    out.place(cell, dx, top + ascent);
                    x += w + col_gap;
                }
                top += ascent + descent + row_gap;
            }
            out
        }
    }
}

/// Lays the equation `nodes` out at a font size of `base_font_px`, measured with `fonts`.
pub fn layout_equation(fonts: &mut FontSystem, nodes: &[MathNode], base_font_px: f32) -> MathBox {
    row(fonts, nodes, math_px(base_font_px))
}

/// Paints `math_box`, whose top-left corner is at `(ox, oy)`, in `ink`: `put` takes each
/// rectangle `(x, y, w, h)` of pixels with the colour to blend into it.
pub fn paint_math_box_rgba(
    fonts: &mut FontSystem,
    swash: &mut SwashCache,
    math_box: &MathBox,
    (ox, oy): (f32, f32),
    ink: Color,
    put: &mut dyn FnMut(i32, i32, i32, i32, Color),
) {
    let base = oy + math_box.ascent_px;
    for item in &math_box.items {
        match item {
            MathDraw::Text {
                x,
                y_baseline,
                font_size_px,
                text,
            } => {
                let mut buffer = shape(fonts, text, *font_size_px);
                let line_y = buffer.layout_runs().next().map_or(0.0, |run| run.line_y);
                let dx = (ox + x).round() as i32;
                let dy = (base + y_baseline - line_y).round() as i32;
                buffer.draw(fonts, swash, ink, |x, y, w, h, color| {
                    put(
                        x.saturating_add(dx),
                        y.saturating_add(dy),
                        w as i32,
                        h as i32,
                        color,
                    );
                });
            }
            MathDraw::Line {
                x0,
                y0,
                x1,
                y1,
                thickness,
            } => {
                let t = thickness.round().max(1.0) as i32;
                let (x0, y0, x1, y1) = (ox + x0, base + y0, ox + x1, base + y1);
                // A level rule is one rectangle; a slanted stroke is a square at each step.
                if (y1 - y0).abs() < 0.5 {
                    let (left, right) = (x0.min(x1).round() as i32, x0.max(x1).round() as i32);
                    put(
                        left,
                        (y0.round() as i32).saturating_sub(t / 2),
                        right.saturating_sub(left).max(1),
                        t,
                        ink,
                    );
                    continue;
                }
                let steps = (x1 - x0)
                    .abs()
                    .max((y1 - y0).abs())
                    .ceil()
                    .clamp(1.0, 4096.0) as i32;
                for i in 0..=steps {
                    let f = i as f32 / steps as f32;
                    let (x, y) = (x0 + (x1 - x0) * f, y0 + (y1 - y0) * f);
                    put(
                        (x.round() as i32).saturating_sub(t / 2),
                        (y.round() as i32).saturating_sub(t / 2),
                        t,
                        t,
                        ink,
                    );
                }
            }
        }
    }
}

/// Draws `math_box`, whose top-left corner is at `(ox_px, oy_px)` on the page, onto `surface`:
/// its text as embedded glyphs that a reader can select, its rules as strokes. Text that the
/// fonts of the host cannot draw even spelled in ASCII is left out, so an export never fails
/// over a symbol.
pub fn paint_math_box_pdf(
    surface: &mut Surface<'_>,
    fonts: &mut FontSystem,
    cache: &mut PdfFontCache,
    math_box: &MathBox,
    (ox_px, oy_px): (f32, f32),
    ink: Color,
) -> Result<()> {
    let base = oy_px + math_box.ascent_px;
    let (r, g, b, _) = ink.as_rgba_tuple();
    for item in &math_box.items {
        match item {
            MathDraw::Text {
                x,
                y_baseline,
                font_size_px,
                text,
            } => {
                let mut buffer = shape(fonts, text, *font_size_px);
                let absent = missing(&buffer);
                if !absent.is_empty() {
                    let safe = glyph_safe_text(text, |c| !absent.contains(&c));
                    buffer = shape(fonts, &safe, *font_size_px);
                }
                if !missing(&buffer).is_empty() {
                    continue;
                }
                for run in buffer.layout_runs() {
                    let at = (ox_px + x, base + y_baseline - run.line_y);
                    draw_layout_run(surface, fonts, cache, &run, at.0, at.1, ink)?;
                }
            }
            MathDraw::Line {
                x0,
                y0,
                x1,
                y1,
                thickness,
            } => {
                let pt = |x: f32, y: f32| ((ox_px + x) * PX_TO_PT, (base + y) * PX_TO_PT);
                let ((x0, y0), (x1, y1)) = (pt(*x0, *y0), pt(*x1, *y1));
                stroke_line_pt(surface, x0, y0, x1, y1, thickness * PX_TO_PT, [r, g, b]);
            }
        }
    }
    Ok(())
}
