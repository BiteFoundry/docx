//! Pure-Rust PDF rendering adapter built on `krilla 0.8` + `cosmic-text`.
//!
//! Shares `cosmic-text` glyph shaping and `fontdb` face loading with the Canvas so rendered
//! line breaks, Korean/CJK fallback fonts, images, and clickable links match print layout.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use anyhow::{anyhow, bail, ensure, Result};
use bitefoundry_docx::{
    BorderSpec, CellBorders, DocxDocument, NoteKind, RowHeightRule, StyledRunInput,
};
use bitefoundry_runtime::canonicalize_existing_ancestor;
use cosmic_text::{fontdb, Attrs, Buffer, Color, FontSystem, LayoutRun, Metrics, Shaping};
use krilla::action::{Action, LinkAction};
use krilla::annotation::{LinkAnnotation, Target};
use krilla::color::rgb;
use krilla::destination::{Destination, XyzDestination};
use krilla::geom::{PathBuilder, Point, Rect, Size, Transform};
use krilla::image::Image as KrillaImage;
use krilla::metadata::Metadata;
use krilla::num::NormalizedF32;
use krilla::outline::{Outline, OutlineNode};
use krilla::page::{Page, PageSettings};
use krilla::paint::{Fill, FillRule, Stroke, StrokeDash};
use krilla::surface::Surface;
use krilla::text::{Font as KrillaFont, GlyphId, KrillaGlyph, Tag};
use krilla::{Data, Document};
use serde::Serialize;

use crate::canvas::chart_render::ChartFigure;
use crate::canvas::image::{validate_dimensions, validate_image_header, ImageItem};
use crate::canvas::layout::{
    decorations, glyph_highlight, glyph_shading, line_bytes, line_offset, run_leaders, visual_runs,
    watermark_buffer, BoxPaint, CanvasBlock, CanvasDoc, InlineAnchor, InlineAnchorKind,
    InstalledFonts, MarkupView, OffsetMap, ParaBlock, VisualLineMetric, DELETED_COLOR, INK,
};
use crate::canvas::math_layout::paint_math_box_pdf;
use crate::canvas::paginate::{
    paginate, PageLayout, PageSheet, PageSliceKind, PaginatedTable, ResolvedStoryPara, StoryBlock,
    CHART_FILL_RGB, EQUATION_PAD_PX, FLOAT_PAD_PX, FOOTNOTE_RULE_GAP_PX,
};
use crate::canvas::render::{legible, PaperPalette};
use crate::canvas::table::TableBlock;
use crate::fonts::{font_system, missing_glyphs, MissingGlyphs};

/// CSS pixels (96 dpi) to PDF points (72 dpi).
pub const PX_TO_PT: f32 = 0.75;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PdfExportOutcome {
    pub output: String,
    pub pages: usize,
    pub bytes_written: usize,
    /// The text on those pages that no font has a glyph for.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<MissingGlyphs>,
}

/// Caches `krilla::text::Font` instances per `(fontdb::ID, weight)` across all pages so each
/// referenced font face is parsed and subsetted once per exported PDF.
#[derive(Default)]
pub struct PdfFontCache {
    fonts: HashMap<(fontdb::ID, u16), KrillaFont>,
}

impl PdfFontCache {
    pub fn resolve(
        &mut self,
        fonts: &FontSystem,
        id: fontdb::ID,
        weight: u16,
    ) -> Result<KrillaFont> {
        if let Some(font) = self.fonts.get(&(id, weight)) {
            return Ok(font.clone());
        }
        let db = fonts.db();
        let face_name = db
            .face(id)
            .and_then(|f| f.families.first().map(|(n, _)| n.clone()))
            .unwrap_or_else(|| format!("{id:?}"));
        let loaded = db.with_face_data(id, |bytes, index| {
            let data = Data::from(bytes.to_vec());
            let coords = [(Tag::new(b"wght"), f32::from(weight))];
            KrillaFont::new_variable(data.clone(), index, &coords)
                .or_else(|| KrillaFont::new(data, index))
        });
        let font = loaded
            .flatten()
            .ok_or_else(|| anyhow!("cannot embed font face \"{face_name}\" into PDF"))?;
        self.fonts.insert((id, weight), font.clone());
        Ok(font)
    }
}

pub fn fill_color(r: u8, g: u8, b: u8) -> Fill {
    Fill {
        paint: rgb::Color::new(r, g, b).into(),
        opacity: NormalizedF32::ONE,
        rule: Default::default(),
    }
}

pub fn stroke_color(r: u8, g: u8, b: u8, width_pt: f32) -> Stroke {
    Stroke {
        paint: rgb::Color::new(r, g, b).into(),
        width: width_pt,
        opacity: NormalizedF32::ONE,
        ..Stroke::default()
    }
}

pub fn fill_rect_pt(surface: &mut Surface<'_>, x: f32, y: f32, w: f32, h: f32, rgba: [u8; 4]) {
    if w <= 0.0 || h <= 0.0 || rgba[3] == 0 {
        return;
    }
    let Some(rect) = Rect::from_xywh(x, y, w, h) else {
        return;
    };
    let mut pb = PathBuilder::new();
    pb.push_rect(rect);
    let Some(path) = pb.finish() else {
        return;
    };
    let opacity = NormalizedF32::new(f32::from(rgba[3]) / 255.0).unwrap_or(NormalizedF32::ONE);
    surface.set_stroke(None);
    surface.set_fill(Some(Fill {
        paint: rgb::Color::new(rgba[0], rgba[1], rgba[2]).into(),
        opacity,
        rule: Default::default(),
    }));
    surface.draw_path(&path);
}

pub fn stroke_line_pt(
    surface: &mut Surface<'_>,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    width_pt: f32,
    rgb_color: [u8; 3],
) {
    stroke_dashed(surface, (x0, y0, x1, y1), width_pt, rgb_color, None);
}

/// [`stroke_line_pt`] broken into the dashes of `dash`.
fn stroke_dashed(
    surface: &mut Surface<'_>,
    (x0, y0, x1, y1): (f32, f32, f32, f32),
    width_pt: f32,
    [r, g, b]: [u8; 3],
    dash: Option<StrokeDash>,
) {
    if width_pt <= 0.0 {
        return;
    }
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y0);
    pb.line_to(x1, y1);
    let Some(path) = pb.finish() else {
        return;
    };
    surface.set_fill(None);
    surface.set_stroke(Some(Stroke {
        dash,
        ..stroke_color(r, g, b, width_pt)
    }));
    surface.draw_path(&path);
}

/// Strokes a level or upright border of OOXML `style` along `line` pt: `dashed` and `dotted`
/// broken into dashes and dots, `double` as two lines `width_pt` apart, any other solid.
fn border_line_pt(
    surface: &mut Surface<'_>,
    line: (f32, f32, f32, f32),
    width_pt: f32,
    color: [u8; 3],
    style: &str,
) {
    let (x0, y0, x1, y1) = line;
    if style == "double" {
        let (dx, dy) = if y0 == y1 {
            (0., width_pt)
        } else {
            (width_pt, 0.)
        };
        for s in [-1., 1.] {
            let line = (x0 + s * dx, y0 + s * dy, x1 + s * dx, y1 + s * dy);
            stroke_dashed(surface, line, width_pt, color, None);
        }
        return;
    }
    let unit = width_pt.max(1.);
    let array = match style {
        "dashed" => vec![4. * unit, 2. * unit],
        "dotted" => vec![unit, unit],
        _ => Vec::new(),
    };
    let dash = (!array.is_empty()).then_some(StrokeDash { array, offset: 0. });
    stroke_dashed(surface, line, width_pt, color, dash);
}

/// Draws one shaped `cosmic-text` `LayoutRun` onto `surface` at document origin `(ox_px, oy_px)`
/// (in 96-dpi CSS pixels, converted once to 72-dpi PDF points).
pub fn draw_layout_run(
    surface: &mut Surface<'_>,
    fonts: &FontSystem,
    cache: &mut PdfFontCache,
    run: &LayoutRun<'_>,
    ox_px: f32,
    oy_px: f32,
    default_color: Color,
) -> Result<()> {
    let ink = (default_color, NormalizedF32::ONE);
    draw_run(surface, fonts, cache, run, (ox_px, oy_px), ink)
}

/// [`draw_layout_run`] with the opacity the glyphs are filled at.
fn draw_run(
    surface: &mut Surface<'_>,
    fonts: &FontSystem,
    cache: &mut PdfFontCache,
    run: &LayoutRun<'_>,
    (ox_px, oy_px): (f32, f32),
    (default_color, opacity): (Color, NormalizedF32),
) -> Result<()> {
    let glyphs = run.glyphs;
    if glyphs.is_empty() {
        return Ok(());
    }
    let mut i = 0;
    while i < glyphs.len() {
        let first = &glyphs[i];
        let font_id = first.font_id;
        let weight = first.font_weight.0;
        let size_px = first.font_size;
        let color_of = |g: &cosmic_text::LayoutGlyph| {
            g.color_opt
                .map_or(default_color, |c| legible(default_color, c))
        };
        let color = color_of(first);
        let vert = first.metadata & 3;
        let mut end = i + 1;
        while end < glyphs.len() {
            let g = &glyphs[end];
            if g.font_id != font_id
                || g.font_weight.0 != weight
                || (g.font_size - size_px).abs() > f32::EPSILON
                || color_of(g) != color
                || g.metadata != first.metadata
            {
                break;
            }
            end += 1;
        }
        let font = cache.resolve(fonts, font_id, weight)?;
        let size_pt = (size_px * PX_TO_PT).max(0.5);
        let dy_px = match vert {
            1 => -(run.line_height * 0.22),
            2 => run.line_height * 0.16,
            _ => 0.0,
        };
        let mut krilla_glyphs = Vec::with_capacity(end - i);
        for g in &glyphs[i..end] {
            // `krilla` slices `run.text[text_range]` when emitting `.notdef` / `/ActualText`;
            // keep valid UTF-8 ranges so unmapped symbols (e.g. emojis on headless Linux) render
            // `.notdef` cleanly instead of aborting the whole PDF export.
            let text_range = if run.text.get(g.start..g.end).is_some() {
                g.start..g.end
            } else {
                0..0
            };
            krilla_glyphs.push(KrillaGlyph {
                glyph_id: GlyphId::new(u32::from(g.glyph_id)),
                text_range,
                x_advance: if size_px > 0.0 { g.w / size_px } else { 0.0 },
                x_offset: g.x_offset,
                y_offset: g.y_offset,
                y_advance: 0.0,
                location: None,
            });
        }
        let (r, g, b, _) = color.as_rgba_tuple();
        surface.set_stroke(None);
        surface.set_fill(Some(Fill {
            opacity,
            ..fill_color(r, g, b)
        }));
        let origin = Point::from_xy(
            (ox_px + first.x) * PX_TO_PT,
            (oy_px + run.line_y + dy_px) * PX_TO_PT,
        );
        surface.draw_glyphs(origin, &krilla_glyphs, font, run.text, size_pt, false);
        i = end;
    }
    Ok(())
}

/// Converts raw image bytes or pre-decoded RGBA pixels into a `krilla::image::Image`. PNG, JPEG
/// and WebP bytes are embedded as they are, decoded only when the PDF is written.
pub fn krilla_image(
    raw: Option<(&[u8], &str)>,
    rgba: Option<(&[u8], u32, u32)>,
) -> Result<KrillaImage> {
    if let Some((bytes, ext)) = raw {
        let (w, h) = validate_image_header(bytes)?;
        let data = || Data::from(bytes.to_vec());
        let lazy = match ext {
            "png" => KrillaImage::from_png(data(), false),
            "jpg" | "jpeg" => KrillaImage::from_jpeg(data(), true),
            "webp" => KrillaImage::from_webp(data(), false),
            _ => Err(String::new()),
        };
        if let Ok(img) = lazy {
            return Ok(img);
        }
        if rgba.is_none() {
            let pixels = crate::canvas::image::decode_validated(bytes)?;
            return Ok(KrillaImage::from_rgba8(pixels.into_raw(), w, h));
        }
    }
    if let Some((pixels, w, h)) = rgba {
        validate_dimensions(w, h)?;
        ensure!(
            pixels.len() == w as usize * h as usize * 4,
            "invalid RGBA image length"
        );
        return Ok(KrillaImage::from_rgba8(pixels.to_vec(), w, h));
    }
    bail!("unsupported or missing image data for PDF export")
}

/// Draws `image` into the destination rectangle `(x_pt, y_pt, w_pt, h_pt)` on `surface`.
pub fn draw_image_pt(
    surface: &mut Surface<'_>,
    image: KrillaImage,
    x_pt: f32,
    y_pt: f32,
    w_pt: f32,
    h_pt: f32,
) {
    let Some(size) = Size::from_wh(w_pt, h_pt) else {
        return;
    };
    surface.push_transform(&Transform::from_translate(x_pt, y_pt));
    surface.draw_image(image, size);
    surface.pop();
}

/// Links `rect_pt` to `uri`; a target other than `http`, `https` or `mailto` gets no link.
pub fn add_uri_link(page: &mut Page<'_>, rect_pt: Rect, uri: String) {
    if !bitefoundry_runtime::safe_text::is_openable_url(&uri) {
        return;
    }
    page.add_annotation(
        LinkAnnotation::new(rect_pt, Target::Action(Action::Link(LinkAction::new(uri)))).into(),
    );
}

pub fn add_internal_link(page: &mut Page<'_>, rect_pt: Rect, target_page: usize, y_pt: f32) {
    add_bookmark_link(page, rect_pt, (target_page, 0., y_pt));
}

fn add_bookmark_link(
    page: &mut Page<'_>,
    rect_pt: Rect,
    (target_page, x_pt, y_pt): (usize, f32, f32),
) {
    let dest = XyzDestination::new(target_page, Point::from_xy(x_pt, y_pt));
    page.add_annotation(
        LinkAnnotation::new(rect_pt, Target::Destination(Destination::Xyz(dest))).into(),
    );
}

/// Runs `draw` clipped to `path`, always popping the clip path even if `draw` returns `Err`.
/// `krilla::Surface::drop` panics with `assertion failed: self.push_instructions.is_empty()` if
/// an error unwinds past an unpopped push.
pub fn with_clip(
    surface: &mut Surface<'_>,
    path: &krilla::geom::Path,
    draw: impl FnOnce(&mut Surface<'_>) -> Result<()>,
) -> Result<()> {
    surface.push_clip_path(path, &FillRule::default());
    let res = draw(surface);
    surface.pop();
    res
}

/// Starts a `krilla` PDF page of size `w_pt` x `h_pt`.
pub fn start_page(doc: &mut Document, w_pt: f32, h_pt: f32) -> Result<Page<'_>> {
    let settings = PageSettings::from_wh(w_pt, h_pt)
        .ok_or_else(|| anyhow!("invalid PDF page dimensions {w_pt}x{h_pt} pt"))?;
    Ok(doc.start_page_with(settings))
}

/// Colour of a border or rule the document gives no colour.
const LINE_RGB: [u8; 3] = [0x33, 0x33, 0x33];

fn hex_rgb(hex: &str) -> Option<[u8; 3]> {
    let v = u32::from_str_radix(hex, 16)
        .ok()
        .filter(|_| hex.len() == 6)?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

/// Paints the box of a paragraph, as the canvas does: its shading, then its border lines.
fn draw_box(surface: &mut Surface<'_>, paint: &BoxPaint, ink: Color) -> Color {
    let (ink_r, ink_g, ink_b, ink_a) = ink.as_rgba_tuple();
    let fill = paint.fill.iter().copied();
    let lines = paint
        .lines
        .iter()
        .map(|(rect, color)| (*rect, color.unwrap_or([ink_r, ink_g, ink_b, ink_a])));
    for ((x, y, w, h), color) in fill.chain(lines) {
        let pt = |v: i32| v as f32 * PX_TO_PT;
        fill_rect_pt(surface, pt(x), pt(y), pt(w), pt(h), color);
    }
    paint
        .fill
        .map_or(ink, |(_, c)| PaperPalette::LIGHT.ink_on(Some(c)))
}

/// What one export paints with, and the links of the page being painted.
struct Painter<'a> {
    fonts: &'a mut FontSystem,
    cache: &'a mut PdfFontCache,
    /// Rectangle in points and target of each link on the page.
    links: Vec<(Rect, String)>,
    /// The PDF image of each picture by the address of its bytes, which are kept so that no
    /// other picture takes that address: a picture shown many times is embedded once.
    images: HashMap<*const Vec<u8>, (Arc<Vec<u8>>, KrillaImage)>,
    /// How tracked changes print.
    markup: MarkupView,
    ink: Color,
}

/// The text a buffer was shaped from: its runs, the note references in them and, for a paragraph
/// of the body or of a cell, its editable source and the map into the shaped buffer.
type TextSource<'a> = (
    &'a [StyledRunInput],
    &'a [InlineAnchor],
    Option<(&'a ParaBlock, &'a OffsetMap)>,
);

impl Painter<'_> {
    /// The bar left of a paragraph with tracked changes, 3 px wide from `x`, as the canvas
    /// draws it.
    fn revision_bar(&self, surface: &mut Surface<'_>, p: &ParaBlock, (x, y, h): (i32, i32, i32)) {
        if p.has_revisions && self.markup.bars() {
            let (r, g, b, a) = DELETED_COLOR.as_rgba_tuple();
            let pt = |v: i32| v as f32 * PX_TO_PT;
            fill_rect_pt(surface, pt(x), pt(y), pt(3), pt(h), [r, g, b, a]);
        }
    }

    /// Draws `image` in `rect` px, which is relative to `origin` px. An image whose bytes the
    /// document does not hold prints nothing.
    fn image(
        &mut self,
        surface: &mut Surface<'_>,
        image: &ImageItem,
        rect: (i32, i32, i32, i32),
        origin: (f32, f32),
    ) -> Result<()> {
        let source = image.source.as_ref();
        let made = source.and_then(|(bytes, _)| self.images.get(&Arc::as_ptr(bytes)));
        let made = match made {
            Some((_, made)) => Ok(made.clone()),
            None => {
                let raw = source.map(|(bytes, ext)| (bytes.as_slice(), ext.as_str()));
                let pixels = image.pixels.as_ref();
                krilla_image(raw, pixels.map(|p| (p.rgba.as_slice(), p.width, p.height)))
            }
        };
        let made = match made {
            Ok(made) => made,
            Err(err) if matches!(err.downcast_ref(), Some(image::ImageError::Limits(_))) => {
                return Err(err)
            }
            Err(_) => return Ok(()), // Missing or unsupported resource.
        };
        if let Some((bytes, _)) = source {
            let kept = (bytes.clone(), made.clone());
            self.images.entry(Arc::as_ptr(bytes)).or_insert(kept);
        }
        let at = |v: i32, origin: f32| (origin + v as f32) * PX_TO_PT;
        let (w, h) = (rect.2 as f32 * PX_TO_PT, rect.3 as f32 * PX_TO_PT);
        let (x, y) = (at(rect.0, origin.0), at(rect.1, origin.1));
        draw_image_pt(surface, made, x, y, w, h);
        Ok(())
    }

    /// Draws the watermark of `sheet` about its centre, turned up to the right when it is
    /// diagonal. It is drawn before the page's own content, which so lies over it.
    fn watermark(&mut self, surface: &mut Surface<'_>, sheet: &PageSheet) -> Result<()> {
        let mark = sheet.watermark.as_ref();
        let Some(mark) = mark.filter(|m| !m.text.trim().is_empty()) else {
            return Ok(());
        };
        let page = (sheet.width_px as f32, sheet.height_px as f32);
        let (buffer, w, h) = watermark_buffer(self.fonts, mark, page);
        let [r, g, b] = mark.color.as_deref().and_then(hex_rgb).unwrap_or([0xC0; 3]);
        let opacity = if mark.semitransparent { 0.45 } else { 1.0 };
        let ink = (
            Color::rgb(r, g, b),
            NormalizedF32::new(opacity).unwrap_or(NormalizedF32::ONE),
        );
        let turn = if mark.diagonal { -45.0 } else { 0.0 };
        let centre = Transform::from_translate(sheet.width_pt / 2.0, sheet.height_pt / 2.0);
        surface.push_transform(&centre);
        surface.push_transform(&Transform::from_rotate(turn));
        let mut drawn = Ok(());
        for run in visual_runs(&buffer, &[]) {
            let at = (-w / 2.0, -h / 2.0);
            drawn = drawn.and(draw_run(surface, self.fonts, self.cache, &run, at, ink));
        }
        surface.pop();
        surface.pop();
        drawn
    }

    /// Draws one line of `text`, set in `font`, with its top at `y` px: its left end at `x`, or
    /// with `right` its right end.
    fn label(
        &mut self,
        surface: &mut Surface<'_>,
        (text, font): (&str, Option<&str>),
        metrics: Metrics,
        (x, y): (f32, f32),
        right: bool,
    ) -> Result<()> {
        let mut label = Buffer::new(self.fonts, metrics);
        let attrs = Attrs::new().family(InstalledFonts::of(self.fonts).family(font));
        label.set_text(text, &attrs, Shaping::Advanced, None);
        label.shape_until_scroll(self.fonts, false);
        for run in visual_runs(&label, &[]) {
            let x = if right { x - run.line_w } else { x };
            draw_layout_run(surface, self.fonts, self.cache, &run, x, y, self.ink)?;
        }
        Ok(())
    }

    /// Draws visual lines `lines` of `buffer`, whose top-left is at `(ox, oy)` px on the page:
    /// highlights, glyphs, underlines, strike-throughs and the marks of the note references in
    /// `anchors`. The links of `runs`, the text the buffer was shaped from, are kept for the page.
    /// The buffer also holds what [`extras`] lists, which the offsets of links and marks skip.
    fn text(
        &mut self,
        surface: &mut Surface<'_>,
        (buffer, visual_lines): (&Buffer, &[VisualLineMetric]),
        (runs, anchors, own): TextSource<'_>,
        lines: Range<usize>,
        (ox, oy): (f32, f32),
    ) -> Result<()> {
        // Where each line of the buffer starts in its text, the lines joined by line breaks.
        let (mut starts, mut len) = (Vec::new(), 0);
        for line in &buffer.lines {
            starts.push(len);
            len += line_bytes(line);
        }
        let to_shaped = |at: usize| own.map_or(at, |(_, map)| map.shown(at));
        let (mut links, mut at) = (Vec::new(), 0);
        for run in runs {
            let end = at + run.text.len();
            if let Some(target) = run.hyperlink.as_ref().filter(|_| end > at) {
                // The link ends with its last byte: a deletion after it is not part of it.
                links.push((to_shaped(at), to_shaped(end - 1) + 1, target));
            }
            at = end;
        }
        let marks = anchors.iter().filter_map(|a| match &a.kind {
            InlineAnchorKind::NoteRef { display_mark, .. } => {
                let font = own.and_then(|(p, _)| p.font_at(a.byte_offset));
                Some((to_shaped(a.byte_offset), (display_mark.as_str(), font)))
            }
            _ => None,
        });
        let marks: Vec<(usize, (&str, Option<&str>))> = marks.collect();
        let small = buffer.metrics().font_size * 0.65;
        let mut visual = visual_runs(buffer, visual_lines).enumerate().peekable();
        while let Some((i, run)) = visual.next() {
            if !lines.contains(&i) {
                continue;
            }
            let ox = ox + line_offset(buffer, i) as f32;
            let (top, line_h) = (oy + run.line_top, run.line_height);
            for g in run.glyphs {
                // The highlight of a run lies over its shading.
                let backs = [glyph_shading(g.metadata), glyph_highlight(g.metadata)];
                for color in backs.into_iter().flatten() {
                    // Half a pixel wider, so neighbouring boxes leave no seam.
                    let (x, w) = ((ox + g.x) * PX_TO_PT, (g.w + 0.5) * PX_TO_PT);
                    fill_rect_pt(surface, x, top * PX_TO_PT, w, line_h * PX_TO_PT, color);
                }
            }
            draw_layout_run(surface, self.fonts, self.cache, &run, ox, oy, self.ink)?;
            for span in run_leaders(&run, i) {
                let (r, g, b, a) = span.color.unwrap_or(self.ink).as_rgba_tuple();
                for (x, y, w, h) in span.marks() {
                    let (x, y) = ((ox + x) * PX_TO_PT, (oy + y) * PX_TO_PT);
                    fill_rect_pt(surface, x, y, w * PX_TO_PT, h * PX_TO_PT, [r, g, b, a]);
                }
            }
            // Left and right end in px of the glyphs that `keep` picks.
            let extent = |keep: &dyn Fn(usize) -> bool| {
                let picked = run.glyphs.iter().enumerate().filter(|(i, _)| keep(*i));
                let ends = picked.map(|(_, g)| (g.x, g.x + g.w));
                ends.reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
            };
            decorations(&run, self.ink, |x, y, w, h, color| {
                fill_rect_pt(
                    surface,
                    (ox + x as f32) * PX_TO_PT,
                    (oy + y as f32) * PX_TO_PT,
                    w as f32 * PX_TO_PT,
                    h as f32 * PX_TO_PT,
                    color.as_rgba(),
                );
            });
            let base = starts[run.line_i];
            for (start, end, target) in &links {
                let inside = |i: usize| (*start..*end).contains(&(base + run.glyphs[i].start));
                let rect = extent(&inside).and_then(|(x0, x1)| {
                    let (x, w) = ((ox + x0) * PX_TO_PT, (x1 - x0) * PX_TO_PT);
                    Rect::from_xywh(x, top * PX_TO_PT, w, line_h * PX_TO_PT)
                });
                if let Some(rect) = rect {
                    self.links.push((rect, (*target).clone()));
                }
            }
            // A mark stands before the glyph at its offset, or at the end of the paragraph line.
            let line_end = base + run.text.len();
            for (at, mark) in &marks {
                let holds =
                    |g: &&cosmic_text::LayoutGlyph| (base + g.start..base + g.end).contains(at);
                let before = run.glyphs.iter().find(holds).map(|g| g.x);
                let ends_line = *at == line_end
                    && visual
                        .peek()
                        .is_none_or(|(_, next)| next.line_i != run.line_i)
                    && run.glyphs.iter().all(|g| base + g.end <= *at);
                let end = || extent(&|_| true).map_or(0.0, |e| e.1);
                if let Some(x) = before.or_else(|| ends_line.then(end)) {
                    let metrics = Metrics::new(small, small * 1.2);
                    self.label(surface, *mark, metrics, (ox + x, top), false)?;
                }
            }
        }
        Ok(())
    }

    /// Draws the paragraphs of a header, footer or note stacked from `(x, y)` px.
    fn story(
        &mut self,
        surface: &mut Surface<'_>,
        paras: &[ResolvedStoryPara],
        (x, y): (i32, i32),
    ) -> Result<()> {
        for para in paras {
            let at = (x as f32, (y + para.y_offset_px) as f32);
            let src = (&para.runs[..], &[][..], None);
            let shaped = (&para.buffer, para.visual_lines.as_slice());
            self.text(surface, shaped, src, 0..usize::MAX, at)?;
            for image in &para.images {
                self.image(surface, image, image.rect, at)?;
            }
        }
        Ok(())
    }

    /// Draws the part `clip.0..clip.1` px of row `row`, with the top of that part at `top` px on
    /// the page and the table's left edge at `left`: of every cell on the row its shading, text
    /// and the borders the document gives it. A cell merged over several rows is drawn with each.
    fn table_row(
        &mut self,
        surface: &mut Surface<'_>,
        (t, src): (&PaginatedTable, &TableBlock),
        row: usize,
        clip: (i32, i32),
        (left, top): (i32, i32),
    ) -> Result<()> {
        type Edge = fn(&CellBorders) -> &Option<BorderSpec>;
        let table_end = t
            .col_xs
            .last()
            .zip(t.col_ws.last())
            .map_or(0, |(x, w)| x + w);
        let edge = |g: usize| left + t.col_xs.get(g).copied().unwrap_or(table_end);
        let table_top = top - clip.0 - t.row_ys[row];
        let (y0, y1) = (
            top as f32 * PX_TO_PT,
            (top + clip.1 - clip.0) as f32 * PX_TO_PT,
        );
        let on_row = |f: &&bitefoundry_docx::CellFootprint| {
            (f.row_start..f.row_start + f.row_span).contains(&row)
        };
        for f in t.footprints.iter().filter(on_row) {
            let cell = &src.rows[f.physical_row].cells[f.physical_col];
            let styled = cell.resolved_style.as_ref();
            let (right, bottom) = (f.col_start + f.col_span, f.row_start + f.row_span);
            let (x0, x1) = (
                edge(f.col_start) as f32 * PX_TO_PT,
                edge(right) as f32 * PX_TO_PT,
            );
            let mut pb = PathBuilder::new();
            if let Some(rect) = Rect::from_ltrb(x0, y0, x1, y1) {
                pb.push_rect(rect);
            }
            let Some(path) = pb.finish() else { continue };
            let (pad_l, pad_r) = t.padding[f.physical_row][f.physical_col];
            let outer_ink = self.ink;
            let first_link = self.links.len();
            with_clip(surface, &path, |surface| {
                if let Some([r, g, b]) = cell.shading(&src.format).and_then(hex_rgb) {
                    self.ink = PaperPalette::LIGHT.ink_on(Some([r, g, b, 255]));
                    fill_rect_pt(surface, x0, y0, x1 - x0, y1 - y0, [r, g, b, 0xFF]);
                }
                let exact_bottom = row + 1 == bottom
                    && src.rows[row]
                        .height
                        .is_some_and(|h| h.rule == RowHeightRule::Exact);
                let paras = t.cells[f.physical_row][f.physical_col].iter();
                for (para, p) in paras.zip(&cell.paras) {
                    // Only the lines on this part of the row: a clip hides glyphs but leaves their
                    // text in the page.
                    let boxes = || para.lines(t.row_ys[row]);
                    // lines() already skips hidden lines. Restore the buffer's visual indices.
                    let start = para.visible_lines.start;
                    let first = start + boxes().take_while(|line| line.1 <= clip.0).count();
                    let visible = &para.visual_lines[para.visible_lines.clone()];
                    let limit = (t.row_ys[row] + t.row_hs[row] - para.y_offset_px) as f32;
                    let shown = boxes().zip(visible).take_while(|((top, _), m)| {
                        let ink_bottom = m.top_px + m.baseline_px + m.ink_bottom_px;
                        *top < clip.1 && (!exact_bottom || ink_bottom <= limit)
                    });
                    let lines = first..start + shown.count();
                    let (x, y) = (
                        edge(f.col_start) + pad_l + para.left_indent_px,
                        table_top + para.y_offset_px,
                    );
                    if !lines.is_empty() {
                        let width = edge(right) - pad_r - x;
                        let rect = (x, y, width, para.height_px);
                        let cell_ink = self.ink;
                        self.ink =
                            draw_box(surface, &p.box_paint(rect, (true, true), p.join), cell_ink);
                        self.revision_bar(surface, p, (edge(f.col_start) + 3, y, para.height_px));
                        let (x, y) = (x as f32, y as f32);
                        if let Some(list) = p.list.as_ref().filter(|_| first == 0) {
                            let (marker, metrics) =
                                ((&*list.marker, p.font_at(0)), para.buffer.metrics());
                            self.label(
                                surface,
                                marker,
                                metrics,
                                (x + line_offset(&para.buffer, 0) as f32 - 6.0, y),
                                true,
                            )?;
                        }
                        let src = (&p.runs[..], &p.inline_anchors[..], Some((p, &para.offsets)));
                        let shaped = (&para.buffer, para.visual_lines.as_slice());
                        self.text(surface, shaped, src, lines, (x, y))?;
                        self.ink = cell_ink;
                    }
                    // The images on this part of the row, each drawn whole: the clip crops it.
                    for (image, &(ix, iy, iw, ih)) in p.images.iter().zip(&para.image_rects) {
                        let top = para.y_offset_px + iy - t.row_ys[row];
                        if iw > 0 && ih > 0 && top < clip.1 && top + ih > clip.0 {
                            self.image(surface, image, (ix, iy, iw, ih), (x as f32, y as f32))?;
                        }
                    }
                    for chart in &para.charts {
                        let (ix, iy, w, h) = chart.rect;
                        let top = para.y_offset_px + iy - t.row_ys[row];
                        if top < clip.1 && top + h > clip.0 {
                            let rect = (x + ix, y + iy, w, h);
                            self.chart(surface, rect, chart.figure.as_ref(), &chart.paras)?;
                        }
                    }
                }
                // Of each row of a nested table, the part on this part of the row that holds it.
                let band = (t.row_ys[row] + clip.0, t.row_ys[row] + clip.1);
                let nested = t.nested_tables[f.physical_row][f.physical_col].iter();
                for ((y, shaped), nested) in nested.zip(&cell.nested_tables) {
                    for (r, (ry, rh)) in shaped.row_ys.iter().zip(&shaped.row_hs).enumerate() {
                        let (from, to) = ((y + ry).max(band.0), (y + ry + rh).min(band.1));
                        if from < to {
                            let part = (from - y - ry, to - y - ry);
                            let at = (edge(f.col_start) + pad_l, table_top + from);
                            self.table_row(surface, (shaped, nested), r, part, at)?;
                        }
                    }
                }
                Ok(())
            })?;
            // A link outside this part of the row belongs to another part.
            self.ink = outer_ink;
            let mut at = 0;
            self.links.retain(|(rect, _)| {
                at += 1;
                at <= first_link || (y0..y1).contains(&((rect.top() + rect.bottom()) / 2.0))
            });
            // Each side its own: the cell's border, else its style's, else the table's: its
            // outer one on the table's edge and its inside one between cells. An edge the
            // document says nothing about has none.
            let stroke = |own: Edge, inside: Edge, outer: bool| {
                let of_cell = cell.borders.as_ref().and_then(|b| own(b).as_ref());
                let of_style = styled.and_then(|s| s.borders.as_ref());
                let of_cell = of_cell.or_else(|| of_style.and_then(|b| own(b).as_ref()));
                let of_table = src.borders.as_ref();
                let of_table =
                    of_table.and_then(|b| if outer { own(b) } else { inside(b) }.as_ref());
                let spec = of_cell.or(of_table)?;
                let width = spec.size_eighths_pt.map_or(0.5, |s| s as f32 / 8.0);
                let color = spec.color.as_deref().and_then(hex_rgb).unwrap_or(LINE_RGB);
                let style = spec.style.as_str();
                (!matches!(style, "none" | "nil")).then_some((width, color, style))
            };
            let cols = t.col_xs.len();
            let starts = f.row_start == row && clip.0 == 0;
            let ends = bottom == row + 1 && clip.1 == t.row_hs[row];
            let edges = [
                (
                    stroke(|b| &b.top, |b| &b.inside_h, t.row_ys[f.row_start] == 0),
                    starts,
                    (x0, y0, x1, y0),
                ),
                (
                    stroke(
                        |b| &b.bottom,
                        |b| &b.inside_h,
                        t.row_ys[bottom - 1] + t.row_hs[bottom - 1] + 1 == t.total_h_px,
                    ),
                    ends,
                    (x0, y1, x1, y1),
                ),
                (
                    stroke(|b| &b.left, |b| &b.inside_v, f.col_start == 0),
                    true,
                    (x0, y0, x0, y1),
                ),
                (
                    stroke(|b| &b.right, |b| &b.inside_v, right == cols),
                    true,
                    (x1, y0, x1, y1),
                ),
            ];
            for (edge, shown, line) in edges {
                if let Some((width, color, style)) = edge.filter(|_| shown) {
                    border_line_pt(surface, line, width, color, style);
                }
            }
        }
        // A row with a pending tracked deletion: the bar left of it, as the canvas draws it,
        // and with all markup a wash over it.
        if (src.rows[row].deleted || src.rows[row].inserted) && self.markup.bars() {
            let (r, g, b, _) = DELETED_COLOR.as_rgba_tuple();
            let (x, w) = (
                edge(0) as f32 * PX_TO_PT,
                (table_end - t.edge(0)) as f32 * PX_TO_PT,
            );
            fill_rect_pt(surface, x - 4.5, y0, 2.25, y1 - y0, [r, g, b, 0xFF]);
            if src.rows[row].deleted && self.markup == MarkupView::All {
                fill_rect_pt(surface, x, y0, w, y1 - y0, [r, g, b, 0x30]);
            }
        }
        Ok(())
    }

    /// Draws the floating drawings of `sheet` that lie `behind` the text or over it: a picture,
    /// or a text box with its fill, outline and text.
    fn floats(&mut self, surface: &mut Surface<'_>, sheet: &PageSheet, behind: bool) -> Result<()> {
        for float in sheet.floats.iter().filter(|f| f.behind_doc == behind) {
            if let Some(image) = &float.image {
                self.image(surface, image, float.rect_px, (0., 0.))?;
            }
            if !float.textbox {
                continue;
            }
            let (fill, line) = (float.fill_rgb, float.border_rgb.unwrap_or(LINE_RGB));
            self.boxed_story(surface, float.rect_px, fill, line, &float.textbox_paras)?;
        }
        Ok(())
    }

    /// Draws a box at `rect` px with its fill, if it has one, and outline, and its text
    /// [`FLOAT_PAD_PX`] inside.
    /// A chart in `rect` px as vectors on white, or else its card.
    fn chart(
        &mut self,
        surface: &mut Surface<'_>,
        rect: (i32, i32, i32, i32),
        figure: Option<&ChartFigure>,
        card: &[ResolvedStoryPara],
    ) -> Result<()> {
        let Some(figure) = figure else {
            return self.boxed_story(surface, rect, Some(CHART_FILL_RGB), LINE_RGB, card);
        };
        self.boxed_story(surface, rect, Some([0xFF; 3]), LINE_RGB, &[])?;
        let at = (rect.0 as f32, rect.1 as f32);
        for shape in &figure.shapes {
            let Some(path) = shape.pdf_path(at, PX_TO_PT) else {
                continue;
            };
            let [r, g, b] = shape.color;
            let line = shape.stroke_px;
            surface.set_fill(line.is_none().then(|| fill_color(r, g, b)));
            surface.set_stroke(line.map(|w| stroke_color(r, g, b, w * PX_TO_PT)));
            surface.draw_path(&path);
        }
        surface.set_stroke(None);
        let ink = PaperPalette::LIGHT.ink_on(Some([0xFF; 4]));
        paint_math_box_pdf(surface, self.fonts, self.cache, &figure.text, at, ink)
    }

    fn boxed_story(
        &mut self,
        surface: &mut Surface<'_>,
        (x, y, w, h): (i32, i32, i32, i32),
        fill: Option<[u8; 3]>,
        line: [u8; 3],
        paras: &[ResolvedStoryPara],
    ) -> Result<()> {
        let pt = |v: i32| v as f32 * PX_TO_PT;
        if let Some([r, g, b]) = fill {
            fill_rect_pt(surface, pt(x), pt(y), pt(w), pt(h), [r, g, b, 0xFF]);
        }
        let (x0, y0, x1, y1) = (pt(x), pt(y), pt(x + w), pt(y + h));
        for (ax, ay, bx, by) in [
            (x0, y0, x1, y0),
            (x1, y0, x1, y1),
            (x1, y1, x0, y1),
            (x0, y1, x0, y0),
        ] {
            stroke_line_pt(surface, ax, ay, bx, by, PX_TO_PT, line);
        }
        let ink = self.ink;
        if let Some([r, g, b]) = fill {
            self.ink = PaperPalette::LIGHT.ink_on(Some([r, g, b, 255]));
        }
        self.story(surface, paras, (x + FLOAT_PAD_PX, y + FLOAT_PAD_PX))?;
        self.ink = ink;
        Ok(())
    }

    /// Draws what the document prints on `sheet`: header, footer, body and notes.
    fn sheet(
        &mut self,
        surface: &mut Surface<'_>,
        sheet: &PageSheet,
        layout: &PageLayout,
        blocks: &[CanvasBlock],
        first_endnote: Option<i32>,
    ) -> Result<()> {
        self.ink = PaperPalette::LIGHT.ink_on(sheet.background);
        if let Some(c) = sheet.background {
            fill_rect_pt(surface, 0., 0., sheet.width_pt, sheet.height_pt, c);
        }
        if sheet.borders_behind {
            draw_box(surface, &sheet.borders, self.ink);
        }
        self.watermark(surface, sheet)?;
        self.floats(surface, sheet, true)?;
        for story in sheet.header.iter().chain(&sheet.footer) {
            let (x, y) = (story.rect_px.0, story.rect_px.1);
            for block in &story.blocks {
                match block {
                    StoryBlock::Paragraph(para) => {
                        self.story(surface, std::slice::from_ref(para), (x, y))?;
                    }
                    StoryBlock::Table {
                        y_offset_px,
                        shaped,
                        source,
                    } => {
                        for (r, &h) in shaped.row_hs.iter().enumerate() {
                            let at = (x, y + y_offset_px + shaped.row_ys[r]);
                            self.table_row(surface, (shaped, source), r, (0, h), at)?;
                        }
                    }
                }
            }
        }
        for (nth, slice) in sheet.slices.iter().enumerate() {
            match &slice.kind {
                PageSliceKind::Paragraph {
                    block_idx,
                    line_start,
                    line_end,
                    image_start,
                    image_end,
                    src_y_px,
                    is_first,
                } => {
                    let para = layout.paras.get(block_idx);
                    let (Some(para), Some(CanvasBlock::Paragraph(src))) =
                        (para, blocks.get(*block_idx))
                    else {
                        continue;
                    };
                    let (x, y) = (slice.x_px as f32, (slice.y_px - src_y_px) as f32);
                    let ink = self.ink;
                    if let Some(paint) = layout.para_box(sheet, nth, blocks) {
                        self.ink = draw_box(surface, &paint, ink);
                    }
                    let bar_x = slice.x_px - para.left_indent_px - 12;
                    self.revision_bar(surface, src, (bar_x, slice.y_px, slice.h_px));
                    if let Some(list) = src.list.as_ref().filter(|_| *is_first) {
                        let (marker, metrics) =
                            ((&*list.marker, src.font_at(0)), para.buffer.metrics());
                        self.label(
                            surface,
                            marker,
                            metrics,
                            (x + line_offset(&para.buffer, 0) as f32 - 6.0, y),
                            true,
                        )?;
                    }
                    let text = (
                        &src.runs[..],
                        &src.inline_anchors[..],
                        Some((src, &para.offsets)),
                    );
                    let shaped = (&para.buffer, para.visual_lines.as_slice());
                    self.text(surface, shaped, text, *line_start..*line_end, (x, y))?;
                    self.ink = ink;
                    let images = src.images.iter().zip(&para.image_rects);
                    // A floating drawing is drawn with the floats of its page.
                    let images = images.take(*image_end).skip(*image_start);
                    for (image, rect) in images.filter(|(_, rect)| rect.2 > 0) {
                        self.image(surface, image, *rect, (x, y))?;
                    }
                }
                PageSliceKind::Table {
                    block_idx,
                    repeated_header_rows,
                    rows,
                } => {
                    let table = layout.tables.get(block_idx);
                    let (Some(t), Some(CanvasBlock::Table(src))) = (table, blocks.get(*block_idx))
                    else {
                        continue;
                    };
                    let mut y = slice.y_px;
                    for &row in repeated_header_rows {
                        let at = (slice.x_px, y);
                        self.table_row(surface, (t, src), row, (0, t.row_hs[row]), at)?;
                        y += t.row_hs[row];
                    }
                    for part in rows {
                        let clip = (part.clip_y_start, part.clip_y_end);
                        let at = (slice.x_px, slice.y_px + part.slice_y_offset);
                        self.table_row(surface, (t, src), part.row_idx, clip, at)?;
                    }
                }
            }
        }
        for eq in &sheet.equations {
            let at = (eq.rect_px.0 as f32, (eq.rect_px.1 + EQUATION_PAD_PX) as f32);
            paint_math_box_pdf(surface, self.fonts, self.cache, &eq.math_box, at, self.ink)?;
        }
        for chart in &sheet.charts {
            self.chart(surface, chart.rect_px, chart.figure.as_ref(), &chart.paras)?;
        }
        for &(x, y0, y1) in &sheet.column_separators {
            let (x, y0, y1) = (
                x as f32 * PX_TO_PT,
                y0 as f32 * PX_TO_PT,
                y1 as f32 * PX_TO_PT,
            );
            stroke_line_pt(surface, x, y0, x, y1, 0.5, LINE_RGB);
        }
        // The rule above the notes is a third of the text width, as Word draws it.
        let (left, _, content_w, _) = sheet.content_rect_px;
        let mut rule = |y: i32| {
            let (x0, x1) = (
                left as f32 * PX_TO_PT,
                (left + content_w / 3) as f32 * PX_TO_PT,
            );
            let y = y as f32 * PX_TO_PT;
            stroke_line_pt(surface, x0, y, x1, y, 0.5, LINE_RGB);
        };
        let notes = &sheet.footnotes;
        if let Some(y) = sheet.footnote_rule_y_px {
            rule(y);
        }
        // Endnotes that begin on a page with footnotes get a rule of their own.
        let begins = |n: &&crate::canvas::paginate::PageFootnote| {
            !n.continued && Some(n.id) == first_endnote
        };
        let endnote = notes
            .iter()
            .filter(|n| n.kind == NoteKind::Endnote)
            .find(begins);
        if let Some(n) = endnote.filter(|_| notes.iter().any(|n| n.kind == NoteKind::Footnote)) {
            rule(n.rect_px.1 - FOOTNOTE_RULE_GAP_PX);
        }
        for note in notes {
            self.story(surface, &note.paragraphs, (note.rect_px.0, note.rect_px.1))?;
        }
        for label in &sheet.line_labels {
            self.label(
                surface,
                (&label.number.to_string(), None),
                Metrics::new(12., 16.),
                (label.x as f32, label.y as f32),
                true,
            )?;
        }
        self.floats(surface, sheet, false)?;
        if !sheet.borders_behind {
            draw_box(surface, &sheet.borders, self.ink);
        }
        Ok(())
    }
}

/// The headings of the body and of its tables as PDF bookmarks, each under the nearest heading
/// of a lower level before it; a heading without text gets none. `None` for a document without
/// headings.
fn outline(layout: &PageLayout, blocks: &[CanvasBlock]) -> Option<Outline> {
    let (mut out, mut open) = (Outline::new(), Vec::<(u8, OutlineNode)>::new());
    let mut any = false;
    // Closes the open headings of `level` and deeper, each into the heading above it.
    let close = |open: &mut Vec<(u8, OutlineNode)>, out: &mut Outline, level: u8| {
        while let Some((_, node)) = open.pop_if(|(l, _)| *l >= level) {
            match open.last_mut() {
                Some((_, parent)) => parent.push_child(node),
                None => out.push_child(node),
            }
        }
    };
    let mut add = |page: usize, level: u8, text: &str, y: i32| {
        if text.trim().is_empty() {
            return;
        }
        close(&mut open, &mut out, level);
        let top = Point::from_xy(0.0, y as f32 * PX_TO_PT);
        let node = OutlineNode::new(text.trim().to_string(), XyzDestination::new(page, top));
        open.push((level, node));
        any = true;
    };
    // A heading in a cell is listed on the page its first line is on, once.
    let mut listed = HashSet::new();
    for (page, sheet) in layout.pages.iter().enumerate() {
        for slice in &sheet.slices {
            match &slice.kind {
                PageSliceKind::Paragraph {
                    block_idx,
                    is_first: true,
                    ..
                } => {
                    let Some(CanvasBlock::Paragraph(p)) = blocks.get(*block_idx) else {
                        continue;
                    };
                    if let Some(level) = p.heading_level {
                        add(page, level, &layout.paras[block_idx].text, slice.y_px);
                    }
                }
                PageSliceKind::Table {
                    block_idx, rows, ..
                } => {
                    let table = layout.tables.get(block_idx);
                    let (Some(t), Some(CanvasBlock::Table(src))) = (table, blocks.get(*block_idx))
                    else {
                        continue;
                    };
                    for part in rows {
                        let y = slice.y_px + part.slice_y_offset;
                        let top = y - part.clip_y_start - t.row_ys[part.row_idx];
                        let band = y..y + part.clip_y_end - part.clip_y_start;
                        t.visit_band(src, (slice.x_px, top), band, &mut |p, _, _, y, clip| {
                            let level = p.heading_level.filter(|_| clip.contains(&y));
                            if let Some(level) = level.filter(|_| listed.insert(p.id)) {
                                add(page, level, &p.text(), y);
                            }
                        });
                    }
                }
                PageSliceKind::Paragraph { .. } => {}
            }
        }
    }
    close(&mut open, &mut out, 0);
    any.then_some(out)
}

/// The document properties a PDF viewer shows, from the core properties of `docx`.
fn metadata(docx: &DocxDocument) -> Metadata {
    let props = docx.core_properties();
    Metadata::new()
        .title(props.title.unwrap_or_default())
        .authors(props.creator.into_iter().collect())
        .description(props.subject.or(props.description).unwrap_or_default())
        .keywords(props.keywords.into_iter().collect())
        .creator("BiteFoundry docx".into())
}

/// Exports `docx` as it is saved to a searchable PDF at `output_path`, as if every tracked
/// change was accepted; see [`export_canvas_draft_to_pdf`].
pub fn export_docx_to_pdf(
    docx: &DocxDocument,
    source_path: Option<&Path>,
    output_path: &Path,
) -> Result<PdfExportOutcome> {
    export_docx_to_pdf_with_markup(docx, source_path, output_path, MarkupView::NoMarkup)
}

/// [`export_docx_to_pdf`] with tracked changes printed as `markup` says: a bar beside each
/// changed paragraph, and with [`MarkupView::All`] the insertions and deletions marked too.
pub fn export_docx_to_pdf_with_markup(
    docx: &DocxDocument,
    source_path: Option<&Path>,
    output_path: &Path,
    markup: MarkupView,
) -> Result<PdfExportOutcome> {
    export_pdf_range_as(docx, source_path, output_path, markup, None)
}
pub fn export_pdf_range_as(
    docx: &DocxDocument,
    source_path: Option<&Path>,
    output_path: &Path,
    markup: MarkupView,
    pages: Option<&str>,
) -> Result<PdfExportOutcome> {
    let (mut doc, _) = CanvasDoc::try_from_docx(font_system()?, docx, 600.0)?;
    let paths = (source_path, output_path);
    let cache = &mut PdfFontCache::default();
    export_draft(
        &mut doc.fonts,
        &doc.blocks,
        docx,
        paths,
        markup,
        pages,
        cache,
    )
}

/// Exports the live Canvas draft (including unsaved typing, without mutating `dirty()` or undo
/// state) to a searchable PDF at `output_path`, refusing to overwrite `source_path`. Only what
/// the document prints is drawn. The file is written beside `output_path` and moved over it, so
/// an export that fails leaves an earlier PDF as it was.
pub fn export_canvas_draft_to_pdf(
    fonts: &mut FontSystem,
    blocks: &[CanvasBlock],
    docx: &DocxDocument,
    source_path: Option<&Path>,
    output_path: &Path,
) -> Result<PdfExportOutcome> {
    export_canvas_draft_to_pdf_with_options(
        fonts,
        blocks,
        docx,
        source_path,
        output_path,
        MarkupView::NoMarkup,
        None,
    )
}

/// Select physical pages after pagination, keeping page fields and section counts intact.
pub fn export_canvas_draft_to_pdf_with_options(
    fonts: &mut FontSystem,
    blocks: &[CanvasBlock],
    docx: &DocxDocument,
    source_path: Option<&Path>,
    output_path: &Path,
    markup: MarkupView,
    page_spec: Option<&str>,
) -> Result<PdfExportOutcome> {
    export_draft(
        fonts,
        blocks,
        docx,
        (source_path, output_path),
        markup,
        page_spec,
        &mut PdfFontCache::default(),
    )
}

/// Exports one document after another with the fonts loaded once: the system fonts and the faces
/// already embedded are kept from one export to the next.
#[derive(Default)]
pub struct PdfExporter {
    fonts: Option<FontSystem>,
    /// Faces by their id in `fonts`, so it is only ever used with that font system.
    cache: PdfFontCache,
}

impl PdfExporter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Writes `docx` as a PDF to `out`, with tracked changes printed as `markup` says.
    pub fn export(
        &mut self,
        docx: &DocxDocument,
        out: &Path,
        markup: MarkupView,
    ) -> Result<PdfExportOutcome> {
        let fonts = match self.fonts.take() {
            Some(fonts) => fonts,
            None => {
                self.cache = PdfFontCache::default();
                font_system()?
            }
        };
        let (mut canvas, _) = CanvasDoc::try_from_docx(fonts, docx, 602.0)?;
        let (fonts, blocks) = (&mut canvas.fonts, &canvas.blocks);
        let result = export_draft(
            fonts,
            blocks,
            docx,
            (None, out),
            markup,
            None,
            &mut self.cache,
        );
        self.fonts = Some(canvas.fonts);
        result
    }
}

fn export_draft(
    fonts: &mut FontSystem,
    blocks: &[CanvasBlock],
    docx: &DocxDocument,
    (source_path, output_path): (Option<&Path>, &Path),
    markup: MarkupView,
    page_spec: Option<&str>,
    cache: &mut PdfFontCache,
) -> Result<PdfExportOutcome> {
    let resolved = canonicalize_existing_ancestor(output_path);
    if source_path.is_some_and(|src| canonicalize_existing_ancestor(src) == resolved) {
        bail!(
            "refusing to overwrite source document {} with PDF output",
            output_path.display()
        );
    }
    let mut layout = paginate(fonts, blocks, docx, markup);
    let pages = crate::render_png::page_selection(page_spec, layout.pages.len())?;
    layout
        .pages
        .retain(|p| pages.binary_search(&(p.page_index + 1)).is_ok());
    layout.bookmark_targets.retain(|_, (index, _, _)| {
        let Ok(dest) = pages.binary_search(&(*index + 1)) else {
            return false;
        };
        *index = dest;
        true
    });
    let first_endnote = docx.notes().iter().find(|n| n.kind == NoteKind::Endnote);
    let first_endnote = first_endnote.map(|n| n.id);
    let mut painter = Painter {
        fonts,
        cache,
        links: Vec::new(),
        images: HashMap::new(),
        ink: INK,
        markup,
    };
    let mut pdf_doc = Document::new();
    pdf_doc.set_metadata(metadata(docx));
    if let Some(outline) = outline(&layout, blocks) {
        pdf_doc.set_outline(outline);
    }
    for sheet in &layout.pages {
        let mut page = start_page(&mut pdf_doc, sheet.width_pt, sheet.height_pt)?;
        let mut surface = page.surface();
        painter.sheet(&mut surface, sheet, &layout, blocks, first_endnote)?;
        surface.finish();
        for (rect, target) in painter.links.drain(..) {
            match target.strip_prefix('#') {
                Some(name) => {
                    if let Some(&destination) = layout.bookmark_targets.get(name) {
                        add_bookmark_link(&mut page, rect, destination);
                    }
                }
                None => add_uri_link(&mut page, rect, target),
            }
        }
        page.finish();
    }
    let bytes = pdf_doc
        .finish()
        .map_err(|err| anyhow!("failed to finalize PDF: {err:?}"))?;
    crate::ops::write_replacing(output_path, &bytes)?;
    Ok(PdfExportOutcome {
        output: output_path.display().to_string(),
        pages: layout.pages.len(),
        bytes_written: bytes.len(),
        warnings: missing_glyphs(painter.fonts, &layout, blocks, &layout.pages),
    })
}

#[test]
fn pdf_cell_emits_only_visible_lines_at_their_visual_baselines() {
    use crate::canvas::layout::Focus;

    let doc = DocxDocument::create_blank().unwrap();
    let (mut canvas, _) = CanvasDoc::from_docx(FontSystem::new(), &doc, 600.);
    canvas.insert_table(0, 1, 1);
    let cell = Focus::Cell {
        block: 0,
        row: 0,
        col: 0,
        para: 0,
    };
    canvas.insert(cell, 0, "A\nB\nC", &StyledRunInput::default());
    let markup = MarkupView::NoMarkup;
    let mut layout = paginate(&mut canvas.fonts, &canvas.blocks, &doc, markup);
    let table = layout.tables.get_mut(&0).unwrap();
    let para = &mut table.cells[0][0][0];
    para.visible_lines = 1..2;
    let line = &mut para.visual_lines[1];
    line.baseline_px -= 5.;
    let expected = para.y_offset_px as f32 + line.top_px + line.baseline_px;

    let mut pdf = Document::new_with(krilla::SerializeSettings {
        compress_content_streams: false,
        ..Default::default()
    });
    let mut page = start_page(&mut pdf, 612., 792.).unwrap();
    let mut painter = Painter {
        fonts: &mut canvas.fonts,
        cache: &mut PdfFontCache::default(),
        links: Vec::new(),
        images: HashMap::new(),
        ink: INK,
        markup,
    };
    let CanvasBlock::Table(src) = &canvas.blocks[0] else {
        unreachable!()
    };
    painter
        .table_row(
            &mut page.surface(),
            (table, src),
            0,
            (0, table.row_hs[0]),
            (0, 0),
        )
        .unwrap();
    page.finish();

    // The final operand of each PDF text matrix is the baseline in points.
    let bytes = pdf.finish().unwrap();
    let stream = String::from_utf8_lossy(&bytes);
    let mut matrices = stream.match_indices(" Tm");
    let (pos, _) = matrices.next().unwrap();
    let y: f32 = stream[..pos]
        .split_whitespace()
        .next_back()
        .unwrap()
        .parse()
        .unwrap();
    assert!((y / PX_TO_PT - expected).abs() <= 1.);
    assert!(matrices.next().is_none());
}

#[test]
fn wrapped_note_mark_only_prints_on_the_actual_final_slice() {
    let mut fonts = FontSystem::new();
    let text = "word ".repeat(20);
    let mut buffer = Buffer::new(&mut fonts, Metrics::new(16., 20.));
    buffer.set_size(Some(100.), None);
    buffer.set_text(&text, &Attrs::new(), Shaping::Advanced, None);
    buffer.shape_until_scroll(&mut fonts, false);
    let n = buffer.layout_runs().count();
    assert!(n > 1);
    let mark = InlineAnchor {
        byte_offset: text.len(),
        kind: InlineAnchorKind::NoteRef {
            kind: NoteKind::Footnote,
            id: 1,
            display_mark: "1".into(),
        },
    };
    let mut painter = Painter {
        fonts: &mut fonts,
        cache: &mut PdfFontCache::default(),
        links: Vec::new(),
        images: HashMap::new(),
        ink: INK,
        markup: MarkupView::NoMarkup,
    };
    let mut count = |lines, anchors: &[InlineAnchor]| {
        let mut doc = Document::new_with(krilla::SerializeSettings {
            compress_content_streams: false,
            ..Default::default()
        });
        let mut page = start_page(&mut doc, 612., 792.).unwrap();
        painter
            .text(
                &mut page.surface(),
                (&buffer, &[]),
                (&[], anchors, None),
                lines,
                (0., 0.),
            )
            .unwrap();
        page.finish();
        String::from_utf8_lossy(&doc.finish().unwrap())
            .matches(" Tm")
            .count()
    };
    let marks = [mark];
    for (lines, extra) in [(0..n - 1, 0), (n - 1..n, 1), (0..n, 1)] {
        assert_eq!(count(lines.clone(), &marks), count(lines, &[]) + extra);
    }
}
