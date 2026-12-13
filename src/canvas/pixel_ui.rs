//! Studio drawing primitives. Rectangles in pixels use [x, y, width, height].
use super::{chrome_contract::ChromeHit, dialog::Editor};
use bitefoundry_theme::SemanticStyles;
use bitefoundry_tui_mouse::{visual_col_to_byte_offset, HitMap};
use cosmic_text::{
    Attrs, Buffer, CacheKey, Ellipsize, EllipsizeHeightLimit, Family, FontSystem, Hinting,
    LayoutGlyph, Metrics, PhysicalGlyph, Shaping, SwashCache, SwashContent, SwashImage, Weight,
    Wrap,
};
use ratatui::layout::Rect;
use std::sync::LazyLock;
use tiny_skia::{
    FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, PixmapMut, Stroke, Transform,
};
use unicode_width::UnicodeWidthStr;

pub type Rgba = [u8; 4];
pub type PxRect = [f32; 4];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StudioPalette {
    pub chrome_bg: Rgba,
    pub chrome_bar: Rgba,
    pub chrome_rail: Rgba,
    pub chrome_drawer: Rgba,
    pub surface_elevated: Rgba,
    pub border: Rgba,
    pub border_strong: Rgba,
    pub hairline: Rgba,
    pub ink: Rgba,
    pub ink_soft: Rgba,
    pub muted: Rgba,
    pub subtle: Rgba,
    pub btn_hover: Rgba,
    pub btn_press: Rgba,
    pub accent: Rgba,
    pub accent_soft: Rgba,
    pub accent_soft_hover: Rgba,
    pub ctx_accent: Rgba,
    pub ctx_soft: Rgba,
    pub saved_dot: Rgba,
    pub dirty_dot: Rgba,
    pub badge_blue: Rgba,
    pub badge_amber: Rgba,
    pub ruler_bg: Rgba,
    pub ruler_margin: Rgba,
    pub ruler_active: Rgba,
    pub ruler_tick: Rgba,
    pub ruler_num: Rgba,
    pub ruler_marker: Rgba,
    pub desk_bg: Rgba,
    pub paper_bg: Rgba,
    pub paper_border: Rgba,
    pub popover_bg: Rgba,
    pub popover_border: Rgba,
    pub scroll_thumb: Rgba,
    pub scroll_thumb_hover: Rgba,
}

impl StudioPalette {
    pub const LIGHT: Self = Self {
        chrome_bg: 0xF8FAFCFF_u32.to_be_bytes(),
        chrome_bar: 0xF1F5F9FF_u32.to_be_bytes(),
        chrome_rail: 0xF4F7FAFF_u32.to_be_bytes(),
        chrome_drawer: 0xF8FAFCFF_u32.to_be_bytes(),
        surface_elevated: 0xFFFFFFFF_u32.to_be_bytes(),
        border: 0xE2E8F0FF_u32.to_be_bytes(),
        border_strong: 0xCBD5E1FF_u32.to_be_bytes(),
        hairline: 0xE5EAF0FF_u32.to_be_bytes(),
        ink: 0x0F172AFF_u32.to_be_bytes(),
        ink_soft: 0x334155FF_u32.to_be_bytes(),
        muted: 0x64748BFF_u32.to_be_bytes(),
        subtle: 0x94A3B8FF_u32.to_be_bytes(),
        btn_hover: 0x0F172A0F_u32.to_be_bytes(),
        btn_press: 0x0F172A17_u32.to_be_bytes(),
        accent: 0x2563EBFF_u32.to_be_bytes(),
        accent_soft: 0x2563EB1C_u32.to_be_bytes(),
        accent_soft_hover: 0x2563EB2B_u32.to_be_bytes(),
        ctx_accent: 0x0F766EFF_u32.to_be_bytes(),
        ctx_soft: 0x0F766E1A_u32.to_be_bytes(),
        saved_dot: 0x10B981FF_u32.to_be_bytes(),
        dirty_dot: 0xF59E0BFF_u32.to_be_bytes(),
        badge_blue: 0x2563EBFF_u32.to_be_bytes(),
        badge_amber: 0xD97706FF_u32.to_be_bytes(),
        ruler_bg: 0xF1F5F9FF_u32.to_be_bytes(),
        ruler_margin: 0xE4EAF2FF_u32.to_be_bytes(),
        ruler_active: 0xFFFFFFFF_u32.to_be_bytes(),
        ruler_tick: 0x94A3B8FF_u32.to_be_bytes(),
        ruler_num: 0x64748BFF_u32.to_be_bytes(),
        ruler_marker: 0x475569FF_u32.to_be_bytes(),
        desk_bg: 0xE8EDF3FF_u32.to_be_bytes(),
        paper_bg: 0xFFFFFFFF_u32.to_be_bytes(),
        paper_border: 0xD8DFE8FF_u32.to_be_bytes(),
        popover_bg: 0xFFFFFFF7_u32.to_be_bytes(),
        popover_border: 0x0F172A1C_u32.to_be_bytes(),
        scroll_thumb: 0x0F172A2E_u32.to_be_bytes(),
        scroll_thumb_hover: 0x0F172A57_u32.to_be_bytes(),
    };
    pub const DARK: Self = Self {
        chrome_bg: 0x14171FFF_u32.to_be_bytes(),
        chrome_bar: 0x181C26FF_u32.to_be_bytes(),
        chrome_rail: 0x12151DFF_u32.to_be_bytes(),
        chrome_drawer: 0x151923FF_u32.to_be_bytes(),
        surface_elevated: 0x1E2432FF_u32.to_be_bytes(),
        border: 0x272D3BFF_u32.to_be_bytes(),
        border_strong: 0x363E4FFF_u32.to_be_bytes(),
        hairline: 0x232936FF_u32.to_be_bytes(),
        ink: 0xE6EDF7FF_u32.to_be_bytes(),
        ink_soft: 0xCBD5E1FF_u32.to_be_bytes(),
        muted: 0x8B97ADFF_u32.to_be_bytes(),
        subtle: 0x64748BFF_u32.to_be_bytes(),
        btn_hover: 0xFFFFFF12_u32.to_be_bytes(),
        btn_press: 0xFFFFFF1C_u32.to_be_bytes(),
        accent: 0x60A5FAFF_u32.to_be_bytes(),
        accent_soft: 0x60A5FA29_u32.to_be_bytes(),
        accent_soft_hover: 0x60A5FA3D_u32.to_be_bytes(),
        ctx_accent: 0x2DD4BFFF_u32.to_be_bytes(),
        ctx_soft: 0x2DD4BF24_u32.to_be_bytes(),
        saved_dot: 0x10B981FF_u32.to_be_bytes(),
        dirty_dot: 0xF59E0BFF_u32.to_be_bytes(),
        badge_blue: 0x60A5FAFF_u32.to_be_bytes(),
        badge_amber: 0xD97706FF_u32.to_be_bytes(),
        ruler_bg: 0x141821FF_u32.to_be_bytes(),
        ruler_margin: 0x10141DFF_u32.to_be_bytes(),
        ruler_active: 0x1B202CFF_u32.to_be_bytes(),
        ruler_tick: 0x475569FF_u32.to_be_bytes(),
        ruler_num: 0x7E8BA3FF_u32.to_be_bytes(),
        ruler_marker: 0x94A3B8FF_u32.to_be_bytes(),
        desk_bg: 0x0D1117FF_u32.to_be_bytes(),
        paper_bg: 0x1B202CFF_u32.to_be_bytes(),
        paper_border: 0x2B3345FF_u32.to_be_bytes(),
        popover_bg: 0x181D28F7_u32.to_be_bytes(),
        popover_border: 0xFFFFFF1C_u32.to_be_bytes(),
        scroll_thumb: 0xFFFFFF29_u32.to_be_bytes(),
        scroll_thumb_hover: 0xFFFFFF4D_u32.to_be_bytes(),
    };

    pub fn from_semantic(styles: &SemanticStyles, dark_paper: bool) -> Self {
        let t = styles.tokens();
        let mut p = if t.is_light { Self::LIGHT } else { Self::DARK };
        let paper = if dark_paper { Self::DARK } else { Self::LIGHT };
        p.paper_bg = paper.paper_bg;
        p.desk_bg = paper.desk_bg;
        p.paper_border = paper.paper_border;
        let tint = |color, [r, g, b, a]: Rgba| {
            let (r, g, b) = bitefoundry_media::color_to_rgb(color, (r, g, b));
            [r, g, b, a]
        };
        p.chrome_bg = tint(t.bg_canvas, p.chrome_bg);
        p.chrome_bar = tint(t.bg_header, p.chrome_bar);
        p.chrome_rail = tint(t.bg_sidebar, p.chrome_rail);
        p.chrome_drawer = tint(t.bg_sidebar, p.chrome_drawer);
        p.surface_elevated = tint(t.bg_elevated, p.surface_elevated);
        p.border = tint(t.border, p.border);
        p.border_strong = tint(t.border_focus, p.border_strong);
        p.hairline = tint(t.divider, p.hairline);
        p.ink = tint(t.fg_primary, p.ink);
        p.ink_soft = tint(t.fg_secondary, p.ink_soft);
        p.muted = tint(t.fg_muted, p.muted);
        p.subtle = tint(t.fg_subtle, p.subtle);
        p.btn_hover = tint(t.fg_primary, p.btn_hover);
        p.btn_press = tint(t.fg_primary, p.btn_press);
        p.accent = tint(t.accent, p.accent);
        p.accent_soft = tint(t.accent, p.accent_soft);
        p.accent_soft_hover = tint(t.accent, p.accent_soft_hover);
        p.ctx_accent = tint(t.success, p.ctx_accent);
        p.ctx_soft = tint(t.success, p.ctx_soft);
        p.saved_dot = tint(t.success, p.saved_dot);
        p.dirty_dot = tint(t.warning, p.dirty_dot);
        p.badge_blue = tint(t.accent, p.badge_blue);
        p.badge_amber = tint(t.warning, p.badge_amber);
        p.ruler_bg = tint(t.bg_header, p.ruler_bg);
        p.ruler_margin = tint(t.bg_sidebar, p.ruler_margin);
        p.ruler_active = tint(t.bg_elevated, p.ruler_active);
        p.ruler_tick = tint(t.fg_subtle, p.ruler_tick);
        p.ruler_num = tint(t.fg_muted, p.ruler_num);
        p.ruler_marker = tint(t.fg_secondary, p.ruler_marker);
        p.popover_bg = tint(t.bg_elevated, p.popover_bg);
        p.popover_border = tint(t.fg_primary, p.popover_border);
        p.scroll_thumb = tint(t.fg_primary, p.scroll_thumb);
        p.scroll_thumb_hover = tint(t.fg_primary, p.scroll_thumb_hover);
        p
    }
}

pub struct DrawCtx<'a> {
    pub surf: &'a mut PixelSurface<'a>,
    pub palette: &'a StudioPalette,
    pub fonts: &'a mut FontSystem,
    pub swash: &'a mut SwashCache,
}

pub struct PixelSurface<'a> {
    pix: PixmapMut<'a>,
    tail_bands: Vec<(i32, i32, i32, i32)>,
}

fn paint([r, g, b, a]: Rgba) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(r, g, b, a);
    p
}

fn rounded([x, y, w, h]: PxRect, radius: f32) -> Option<Path> {
    let rect = tiny_skia::Rect::from_xywh(x, y, w, h)?;
    let r = radius.min(w / 2.).min(h / 2.);
    if r <= 0. {
        return Some(PathBuilder::from_rect(rect));
    }
    let mut p = PathBuilder::new();
    let (right, bottom) = (rect.right(), rect.bottom());
    p.move_to(x + r, y);
    p.line_to(right - r, y);
    p.quad_to(right, y, right, y + r);
    p.line_to(right, bottom - r);
    p.quad_to(right, bottom, right - r, bottom);
    p.line_to(x + r, bottom);
    p.quad_to(x, bottom, x, bottom - r);
    p.line_to(x, y + r);
    p.quad_to(x, y, x + r, y);
    p.close();
    p.finish()
}

impl<'a> PixelSurface<'a> {
    pub fn new(data: &'a mut [u8], width: u32, height: u32) -> Self {
        Self {
            pix: PixmapMut::from_bytes(data, width, height).expect("nonempty RGBA surface"),
            tail_bands: Vec::new(),
        }
    }
    /// Unsent Sixel rows in surface coordinates (x0, x1, safe bottom, region bottom).
    pub fn set_tail_bands(&mut self, bands: Vec<(i32, i32, i32, i32)>) {
        self.tail_bands = bands;
    }

    fn text_bottom(&self, [x, y, w, h]: PxRect) -> f32 {
        let mut bottom = y + h;
        for &(x0, x1, safe, end) in &self.tail_bands {
            if x < x1 as f32 && x + w > x0 as f32 && y < end as f32 && y + h > safe as f32 {
                bottom = bottom.min(safe as f32);
            }
        }
        bottom
    }
    pub fn width(&self) -> u32 {
        self.pix.width()
    }
    pub fn height(&self) -> u32 {
        self.pix.height()
    }
    pub fn clear(&mut self, [r, g, b, _]: Rgba) {
        self.pix.fill(tiny_skia::Color::from_rgba8(r, g, b, 255));
    }
    pub fn fill_rect(&mut self, [x, y, w, h]: PxRect, color: Rgba) {
        if let Some(rect) = tiny_skia::Rect::from_xywh(x, y, w, h) {
            self.pix
                .fill_rect(rect, &paint(color), Transform::identity(), None);
        }
    }
    pub fn fill_path(&mut self, path: &Path, color: Rgba) {
        self.pix.fill_path(
            path,
            &paint(color),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
    pub fn stroke_path(&mut self, path: &Path, width: f32, color: Rgba) {
        let stroke = Stroke {
            width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        self.pix
            .stroke_path(path, &paint(color), &stroke, Transform::identity(), None);
    }
    pub fn fill_rounded_rect(&mut self, rect: PxRect, radius: f32, color: Rgba) {
        if let Some(path) = rounded(rect, radius) {
            self.fill_path(&path, color);
        }
    }
    pub fn stroke_rounded_rect(&mut self, rect: PxRect, radius: f32, width: f32, color: Rgba) {
        if let Some(path) = rounded(rect, radius) {
            self.stroke_path(&path, width, color);
        }
    }
    pub fn fill_circle(&mut self, x: f32, y: f32, radius: f32, color: Rgba) {
        if let Some(path) = PathBuilder::from_circle(x, y, radius) {
            self.fill_path(&path, color);
        }
    }
    pub fn draw_line(&mut self, from: [f32; 2], to: [f32; 2], width: f32, color: Rgba) {
        let mut p = PathBuilder::new();
        p.move_to(from[0], from[1]);
        p.line_to(to[0], to[1]);
        if let Some(path) = p.finish() {
            self.stroke_path(&path, width, color);
        }
    }
    pub fn draw_dashed_vline(&mut self, x: f32, mut y: f32, end: f32, color: Rgba) {
        while y < end {
            self.fill_rect([x, y, 1., (end - y).min(4.)], color);
            y += 7.;
        }
    }
    pub fn shadow(&mut self, [x, y, w, h]: PxRect, radius: f32) {
        for (spread, dy, a) in [(6., 4., 8), (3., 2., 12), (1., 1., 18)] {
            self.fill_rounded_rect(
                [
                    x - spread,
                    y + dy - spread,
                    w + 2. * spread,
                    h + 2. * spread,
                ],
                radius + spread,
                [0, 0, 0, a],
            );
        }
    }

    /// Straight RGBA and mask coverage, or already-premultiplied COLR channels.
    fn blend(&mut self, x: u32, y: u32, src: Rgba, opacity: u8, premul: bool) {
        let pos = ((y * self.width() + x) * 4) as usize;
        let dst = &mut self.pix.data_mut()[pos..pos + 4];
        let a = u32::from(src[3]) * u32::from(opacity) / 255;
        let scale = if premul { u32::from(opacity) } else { a };
        for i in 0..3 {
            dst[i] =
                ((u32::from(src[i]) * scale + u32::from(dst[i]) * (255 - a)) / 255).min(255) as u8;
        }
    }

    pub fn blend_mask(&mut self, x: u32, y: u32, color: Rgba, coverage: u8) {
        if x < self.width() && y < self.height() {
            self.blend(x, y, color, coverage, false);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelOverlayRect {
    pub rect: Rect,
}

impl PixelOverlayRect {
    /// Prefer below, then above. Keep a full card even when it must overlap its trigger.
    pub fn place(area: Rect, anchor: Rect, width: u16, height: u16) -> Self {
        let y = if area.bottom().saturating_sub(anchor.bottom()) >= height {
            anchor.bottom()
        } else {
            anchor.y.saturating_sub(height)
        };
        Self {
            rect: bitefoundry_tui_chrome::anchored_popup_rect(area, (anchor.x, y), width, height),
        }
    }
}

pub struct PixelHitCollector<'a> {
    pub area: Rect,
    pub hits: &'a mut HitMap<ChromeHit>,
}

impl PixelHitCollector<'_> {
    /// Absolute terminal columns. Draw in the returned clipped budget.
    pub fn register(&mut self, col0: u16, col1: u16, hit: ChromeHit) -> Rect {
        let r = Rect::new(
            col0,
            self.area.y,
            col1.saturating_sub(col0),
            self.area.height,
        )
        .intersection(self.area);
        self.hits.push(r, hit);
        r
    }
}

/// Convert an absolute cell rectangle to pixels on a surface rooted at origin.
pub fn cell_pixels(r: Rect, origin: Rect, (cw, ch): (u16, u16)) -> PxRect {
    let (cw, ch) = (f32::from(cw), f32::from(ch));
    [
        (f32::from(r.x) - f32::from(origin.x)) * cw,
        (f32::from(r.y) - f32::from(origin.y)) * ch,
        f32::from(r.width) * cw,
        f32::from(r.height) * ch,
    ]
}

#[derive(Clone, Copy)]
#[allow(
    dead_code,
    reason = "Secondary and ScaleBadge are for the bar and ruler painters"
)]
pub(super) enum UiFontRole {
    Primary,
    Secondary,
    ScaleBadge,
}

pub(super) fn ui_font_px((cw, ch): (u16, u16), role: UiFontRole, available_h: i32) -> i32 {
    let base = (0.8 * f64::from(ch)).min(1.625 * f64::from(cw)).round();
    let px = match role {
        UiFontRole::Primary => base,
        UiFontRole::Secondary => base * 0.875,
        UiFontRole::ScaleBadge => base * 0.75,
    };
    (px.round() as i32).min((f64::from(available_h.max(0)) / 1.2) as i32)
}

/// Round the final origin once, including the shaping offsets and the viewport scale.
pub(super) fn snapped_glyph(g: &LayoutGlyph, baseline: [f64; 2], scale: f64) -> PhysicalGlyph {
    let size = f64::from(g.font_size);
    let gx = baseline[0] + (f64::from(g.x) + size * f64::from(g.x_offset)) * scale;
    let gy = baseline[1] + (f64::from(g.y) - size * f64::from(g.y_offset)) * scale;
    let (cache_key, x, y) = CacheKey::new(
        g.font_id,
        g.glyph_id,
        (size * scale) as f32,
        (gx.round() as f32, gy.round() as f32),
        g.font_weight,
        g.cache_key_flags,
    );
    PhysicalGlyph { cache_key, x, y }
}

struct GlyphTransfer {
    lin: [u32; 256],
    enc: Box<[u8]>,
    dark: [u32; 256],
    light: [u32; 256],
}

static TRANSFER: LazyLock<GlyphTransfer> = LazyLock::new(|| {
    let linear = |v: f64| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let fixed = |v: f64| (65535. * v).round() as u32;
    let lin = std::array::from_fn(|i| fixed(linear(i as f64 / 255.)));
    let enc = (0..=65535)
        .map(|j| {
            let v = f64::from(j) / 65535.;
            let e = if v <= 0.0031308 {
                12.92 * v
            } else {
                1.055 * v.powf(1. / 2.4) - 0.055
            };
            (255. * e).round() as u8
        })
        .collect();
    let mut dark = [0; 256];
    let mut light = [0; 256];
    for i in 0..256 {
        let c = i as f64 / 255.;
        let t = (c + c * c * (3. - 2. * c)) / 2.;
        let u = t + t * (1. - t) / 8.;
        let cap = if i < 255 { 65535 - 16 } else { 65535 };
        dark[i] = fixed(1. - linear(1. - u)).min(cap);
        light[i] = fixed(linear(t)).min(cap);
    }
    GlyphTransfer {
        lin,
        enc,
        dark,
        light,
    }
});

pub(super) fn blend_glyph_mask(dst: Rgba, ink: Rgba, coverage: u8) -> Rgba {
    let lut = &*TRANSFER;
    let luma = |[r, g, b, _]: Rgba| 54 * u32::from(r) + 183 * u32::from(g) + 19 * u32::from(b);
    let weights = if luma(ink) < luma(dst) {
        &lut.dark
    } else {
        &lut.light
    };
    let a = (weights[coverage as usize] * u32::from(ink[3]) + 127) / 255;
    let mut out = [255; 4];
    for i in 0..3 {
        let sum = lut.lin[ink[i] as usize] * a + lut.lin[dst[i] as usize] * (65535 - a);
        out[i] = lut.enc[((sum + 32767) / 65535) as usize];
    }
    out
}

// Swash blits COLR layers onto transparent black, while embedded PNGs are straight RGBA.
// cosmic-text selects the COLR v0 outline first when both representations are present.
pub(super) fn color_outline(fonts: &FontSystem, key: CacheKey) -> bool {
    use cosmic_text::skrifa::{color::ColorGlyphFormat, FontRef, GlyphId, MetadataProvider};
    fonts
        .db()
        .with_face_data(key.font_id, |bytes, index| {
            FontRef::from_index(bytes, index).is_ok_and(|font| {
                font.color_glyphs()
                    .get_with_format(GlyphId::new(key.glyph_id.into()), ColorGlyphFormat::ColrV0)
                    .is_some()
            })
        })
        .unwrap_or(false)
}

pub(super) fn needs_synthetic_bold(
    fonts: &mut FontSystem,
    key: CacheKey,
    content: SwashContent,
) -> bool {
    content == SwashContent::Mask
        && fonts
            .db()
            .face(key.font_id)
            .is_some_and(|f| f.weight.0 < 600)
        && fonts
            .get_font(key.font_id, key.font_weight)
            .is_some_and(|font| {
                font.as_swash()
                    .variations()
                    .find_by_tag(u32::from_be_bytes(*b"wght"))
                    .is_none()
            })
}

pub(super) fn widened_coverage(row: &[u8], x: usize) -> u8 {
    // Read the original row, including one transparent sample past its right edge.
    let a = row.get(x).copied().unwrap_or(0);
    let left = if x == 0 { 0 } else { row[x - 1] };
    a + ((u32::from(255 - a) * u32::from(left.saturating_sub(a)) + 255) / 510) as u8
}

impl PixelSurface<'_> {
    /// Clip edges are [x0, y0, x1, y1], with exclusive right and bottom.
    pub(super) fn blend_glyph_image(
        &mut self,
        fonts: &mut FontSystem,
        glyph: &PhysicalGlyph,
        image: &SwashImage,
        color: Rgba,
        bold: bool,
        [x0, y0, x1, y1]: [i32; 4],
    ) {
        let widen = bold && needs_synthetic_bold(fonts, glyph.cache_key, image.content);
        let premul = image.content == SwashContent::Color && color_outline(fonts, glyph.cache_key);
        let p = image.placement;
        let left = glyph.x + p.left;
        let top = glyph.y - p.top;
        let right = x1
            .min(self.width() as i32)
            .min(left + p.width as i32 + i32::from(widen));
        let bottom = y1.min(self.height() as i32).min(top + p.height as i32);
        for py in top.max(y0).max(0)..bottom {
            let row = (py - top) as usize * p.width as usize;
            for px in left.max(x0).max(0)..right {
                let x = (px - left) as usize;
                let i = row + x;
                match image.content {
                    SwashContent::Mask => {
                        let coverage = if widen {
                            widened_coverage(&image.data[row..row + p.width as usize], x)
                        } else {
                            image.data[i]
                        };
                        let pos = py as usize * self.width() as usize + px as usize;
                        let dst = &mut self.pix.data_mut().as_chunks_mut::<4>().0[pos];
                        *dst = blend_glyph_mask(*dst, color, coverage);
                    }
                    SwashContent::Color => {
                        let src = image.data.as_chunks::<4>().0[i];
                        self.blend(px as u32, py as u32, src, color[3], premul);
                    }
                    SwashContent::SubpixelMask => {
                        self.blend(px as u32, py as u32, color, image.data[i * 4 + 1], false);
                    }
                }
            }
        }
    }
}

impl DrawCtx<'_> {
    fn shape(&mut self, text: &str, px: f32, attrs: Attrs<'_>, width: Option<f32>) -> Buffer {
        let mut b = Buffer::new_empty(Metrics::new(px, px * 1.2));
        b.set_hinting(Hinting::Enabled);
        b.set_wrap(Wrap::None);
        if width.is_some() {
            b.set_size(width, None);
            b.set_ellipsize(Ellipsize::End(EllipsizeHeightLimit::Lines(1)));
        }
        b.set_text(text, &attrs, Shaping::Advanced, None);
        b.shape_until_scroll(self.fonts, false);
        b
    }
    pub fn measure_text(&mut self, text: &str, px: f32, attrs: Attrs<'_>) -> f32 {
        if px <= 0. {
            return 0.;
        }
        self.shape(text, px, attrs, None)
            .layout_runs()
            .next()
            .map_or(0., |r| r.line_w)
    }
    /// Vertically centered, clipped single line with end ellipsis.
    pub fn draw_text(&mut self, text: &str, rect: PxRect, px: f32, color: Rgba, attrs: Attrs<'_>) {
        if px <= 0. || rect[2] <= 0. || rect[3] <= 0. {
            return;
        }
        let b = self.shape(text, px, attrs, Some(rect[2]));
        self.draw_run(&b, rect, color, None);
    }

    fn draw_run(&mut self, b: &Buffer, [x, y, w, h]: PxRect, color: Rgba, cell_w: Option<f32>) {
        let Some(run) = b.layout_runs().next() else {
            return;
        };
        let bottom = self.surf.text_bottom([x, y, w, h]);
        let baseline = (y + (bottom - y - run.line_height) * 0.5 + run.line_y).round();
        let clip = [x as i32, y as i32, (x + w) as i32, bottom as i32];
        for g in run.glyphs {
            let dx = cell_w.map_or(0., |cw| {
                run.text[..g.start].width() as f64 * f64::from(cw) - f64::from(g.x)
            });
            let glyph = snapped_glyph(g, [f64::from(x) + dx, f64::from(baseline)], 1.);
            let Some(image) = self.swash.get_image(self.fonts, glyph.cache_key) else {
                continue;
            };
            self.surf.blend_glyph_image(
                self.fonts,
                &glyph,
                image,
                color,
                g.font_weight >= Weight::BOLD,
                clip,
            );
        }
    }

    /// Use Editor::click's horizontal scroll and cell boundaries. The cursor is absolute.
    pub fn input_strip(
        &mut self,
        editor: &mut Editor,
        text: &str,
        field: Rect,
        origin: Rect,
        cell: (u16, u16),
        active: bool,
    ) -> Option<(u16, u16)> {
        if field.is_empty() {
            if active {
                editor.cursor = None;
            }
            return None;
        }
        let prefix = &text[..text.floor_char_boundary(editor.caret)];
        let skip = prefix.width().saturating_sub(usize::from(field.width - 1));
        let start = if active {
            visual_col_to_byte_offset(prefix, skip as u16)
        } else {
            0
        };
        let tail = &text[start..];
        let visible = &tail[..visual_col_to_byte_offset(tail, field.width)];
        let rect = cell_pixels(field, origin, cell);
        let cw = f32::from(cell.0);
        let px = ui_font_px(cell, UiFontRole::Primary, rect[3] as i32);
        if px > 0 {
            let b = self.shape(
                visible,
                px as f32,
                Attrs::new().family(Family::Monospace),
                None,
            );
            self.draw_run(&b, rect, self.palette.ink, Some(cw));
        }
        if !active {
            return None;
        }
        let before = &prefix[start..];
        let col = (before.width() as u16).min(field.width - 1);
        let bottom = self.surf.text_bottom(rect);
        if editor.composing() && bottom > rect[1] {
            let pre =
                before[..before.floor_char_boundary(before.len().saturating_sub(1))].width() as f32;
            self.surf.fill_rect(
                [
                    rect[0] + pre * cw,
                    bottom - 1.,
                    (f32::from(col) - pre) * cw,
                    1.,
                ],
                self.palette.accent,
            );
        }
        editor.cursor = Some((field.x + col, field.y));
        editor.cursor
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cosmic_text::{CacheKeyFlags, SubpixelBin};

    const BLACK: Rgba = [0, 0, 0, 255];
    const WHITE: Rgba = [255; 4];

    #[test]
    fn snapped_mask_and_transfer() {
        for (dst, ink, expected) in [
            (WHITE, BLACK, [255, 198, 119, 46, 0]),
            (BLACK, WHITE, [0, 52, 128, 204, 255]),
        ] {
            for (c, value) in [0, 64, 128, 192, 255].into_iter().zip(expected) {
                let [r, g, b, a] = blend_glyph_mask(dst, ink, c);
                assert_eq!([r, r, 255], [g, b, a]);
                assert!(r.abs_diff(value) <= 1, "coverage {c}: {r} vs {value}");
            }
            assert_eq!(blend_glyph_mask(dst, ink, 0), dst);
            assert_eq!(blend_glyph_mask(dst, ink, 255), ink);
        }
        for weights in [&TRANSFER.dark, &TRANSFER.light] {
            assert!(weights[..255].iter().all(|&k| k <= 65535 - 16));
            assert_eq!(weights[255], 65535);
        }
        let bg = [17, 38, 174, 255];
        assert_eq!(blend_glyph_mask(bg, [231, 10, 19, 0], 128), bg);
        assert_eq!(
            blend_glyph_mask(WHITE, [0, 0, 0, 128], 255),
            [187, 187, 187, 255]
        );

        let mut pixels = [WHITE; 12];
        let mut surf = PixelSurface::new(pixels.as_flattened_mut(), 3, 4);
        let mut fonts = FontSystem::new();
        let mut ctx = DrawCtx {
            surf: &mut surf,
            palette: &StudioPalette::LIGHT,
            fonts: &mut fonts,
            swash: &mut SwashCache::new(),
        };
        let buffer = ctx.shape("I", 10., Attrs::new(), None);
        assert_eq!(buffer.hinting(), Hinting::Enabled);
        let mut g = buffer.layout_runs().next().unwrap().glyphs[0].clone();
        g.x = 1.25;
        g.y = 1.5;
        g.x_offset = 0.125;
        g.y_offset = 0.125;
        g.font_weight = Weight::BOLD;
        g.cache_key_flags = CacheKeyFlags::FAKE_ITALIC;
        let glyph = snapped_glyph(&g, [-0.6, 3.3], 1.5);
        let key = glyph.cache_key;
        assert_eq!((glyph.x, glyph.y), (3, 4));
        assert_eq!(
            (key.x_bin, key.y_bin),
            (SubpixelBin::Zero, SubpixelBin::Zero)
        );
        assert_eq!(key.font_size_bits, 15_f32.to_bits());
        assert_eq!((key.font_id, key.glyph_id), (g.font_id, g.glyph_id));
        assert_eq!(
            (key.font_weight, key.flags),
            (Weight::BOLD, CacheKeyFlags::FAKE_ITALIC)
        );

        let mut image = SwashImage::new();
        image.placement.left = -2;
        image.placement.top = 4;
        image.placement.width = 1;
        image.placement.height = 4;
        image.data = vec![255; 4];
        ctx.surf
            .blend_glyph_image(ctx.fonts, &glyph, &image, BLACK, false, [0, 0, 3, 4]);
        assert_eq!(pixels.as_slice(), [WHITE, BLACK, WHITE].repeat(4));
        let row = [255, 64, 0, 255];
        assert_eq!(
            [0, 1, 2, 3, 4].map(|x| widened_coverage(&row, x)),
            [255, 136, 32, 255, 128]
        );
        assert!(!needs_synthetic_bold(&mut fonts, key, SwashContent::Color));
    }

    #[test]
    #[cfg(windows)]
    fn synthetic_bold_respects_face_and_weight_axis() {
        let dir = std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap()).join("Fonts");
        for (file, widen) in [
            ("arial.ttf", true),
            ("arialbd.ttf", false),
            ("SegUIVar.ttf", false),
        ] {
            let mut db = cosmic_text::fontdb::Database::new();
            let path = dir.join(file);
            // Segoe UI Variable ships with Windows 11.
            if file == "SegUIVar.ttf" && !path.exists() {
                continue;
            }
            db.load_font_file(path).unwrap();
            let id = db.faces().next().unwrap().id;
            let mut fonts = FontSystem::new_with_locale_and_db("en-US".into(), db);
            let (key, ..) =
                CacheKey::new(id, 1, 15., (0., 0.), Weight::BOLD, CacheKeyFlags::empty());
            assert_eq!(
                needs_synthetic_bold(&mut fonts, key, SwashContent::Mask),
                widen,
                "{file}"
            );
            assert!(!needs_synthetic_bold(&mut fonts, key, SwashContent::Color));
        }
    }

    #[test]
    fn ui_sizes_and_sixel_text_bounds() {
        use UiFontRole::*;
        for (cell, expected) in [
            ((8, 16), [13, 11, 10]),
            ((10, 20), [16, 14, 12]),
            ((15, 30), [24, 21, 18]),
        ] {
            assert_eq!(
                [Primary, Secondary, ScaleBadge].map(|role| ui_font_px(cell, role, cell.1.into())),
                expected
            );
        }
        assert_eq!(ui_font_px((15, 30), Primary, 13), 10);
        assert_eq!(ui_font_px((8, 16), Secondary, -1), 0);
        assert_eq!(ui_font_px((8, 16), Primary, 0), 0);

        let mut pixels = [WHITE; 48 * 24];
        let mut surf = PixelSurface::new(pixels.as_flattened_mut(), 48, 24);
        surf.set_tail_bands(vec![(0, 16, 18, 22)]);
        assert_eq!(surf.text_bottom([0., 22., 16., 2.]), 24.);
        assert_eq!(surf.text_bottom([0., 0., 16., 16.]), 16.);
        let mut ctx = DrawCtx {
            surf: &mut surf,
            palette: &StudioPalette::LIGHT,
            fonts: &mut FontSystem::new(),
            swash: &mut SwashCache::new(),
        };
        assert_eq!(ctx.measure_text("I", 0., Attrs::new()), 0.);
        ctx.draw_text("I", [0., 0., 16., 22.], 0., BLACK, Attrs::new());
        for (x, h) in [(0., 22.), (16., 18.), (32., 22.)] {
            ctx.draw_text("I", [x, 0., 16., h], 13., BLACK, Attrs::new());
        }
        let rows = pixels.as_chunks::<48>().0;
        assert!(rows.iter().all(|r| r[..16] == r[16..32]));
        assert!(rows.iter().any(|r| r[..16] != r[32..]));
        assert!(rows[18..].iter().all(|r| r[..16] == [WHITE; 16]));
    }
}
