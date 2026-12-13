//! Studio ruler, activity rail, drawer and overlay scrollbars.
//! Hit rectangles are absolute cells. Draw into the indicated region or overlay only.
use super::{
    chrome_contract::{CanvasLayoutRects, CanvasProjection, ChromeHit, RailItem, RulerUnit},
    dialog::Editor,
    picker::FileEntry,
    pixel_icons::{draw_icon, IconId},
    pixel_ui::{
        cell_pixels, ui_font_px, DrawCtx, PixelHitCollector, PixelOverlayRect, PxRect, Rgba,
        UiFontRole,
    },
    rail::DrawerView,
    ribbon::{hover_command, RibbonSnapshot},
    ruler::{RulerHits, RulerMarker, RulerSnapshot},
};
use bitefoundry_docx::TabAlign;
use bitefoundry_runtime::sanitize_terminal_inline;
use bitefoundry_tui_chrome::selection_offset;
use bitefoundry_tui_mouse::{HitMap, HorizontalScrollbarGeom, ScrollbarGeom};
use cosmic_text::{Attrs, Family, Weight};
use ratatui::layout::Rect;
use tiny_skia::PathBuilder;
use unicode_width::UnicodeWidthStr;

type Cell = (u16, u16);

fn scale(cell: Cell) -> f32 {
    f32::from(cell.1) / 18.
}

fn inset([x, y, w, h]: PxRect, dx: f32, dy: f32) -> PxRect {
    [x + dx, y + dy, w - 2. * dx, h - 2. * dy]
}

fn semibold() -> Attrs<'static> {
    Attrs::new()
        .family(Family::SansSerif)
        .weight(Weight::SEMIBOLD)
}

fn centered(ctx: &mut DrawCtx<'_>, text: &str, [x, y, w, h]: PxRect, px: f32, color: Rgba) {
    let attrs = semibold();
    let width = ctx.measure_text(text, px, attrs.clone());
    let dx = ((w - width) * 0.5).max(0.);
    ctx.draw_text(text, [x + dx, y, w - dx, h], px, color, attrs);
}

/// Pass the screen x returned by RulerDragState::preview, including snapping and grab offset.
#[derive(Clone, Copy)]
pub struct RulerDragPreview {
    pub marker: RulerMarker,
    pub screen_x: f64,
}

pub struct RulerInput<'a> {
    pub area: Rect,
    pub cell: Cell,
    /// Ruler region's PixelRegion::safe_height for the active protocol.
    pub safe_height: u32,
    pub snapshot: &'a RulerSnapshot,
    pub view: &'a CanvasProjection,
    pub preview: Option<RulerDragPreview>,
    pub hover: Option<&'a ChromeHit>,
}

fn align_label(align: TabAlign) -> &'static str {
    match align {
        TabAlign::Left => "L",
        TabAlign::Right => "R",
        TabAlign::Center => "C",
        TabAlign::Decimal => ".",
        TabAlign::Clear => "",
    }
}

pub fn paint_pixel_ruler(
    ctx: &mut DrawCtx<'_>,
    input: RulerInput<'_>,
    hits: &mut HitMap<ChromeHit>,
) -> RulerHits {
    let area = input.area;
    if area.is_empty() {
        return RulerHits::from_pixel(area, []);
    }
    let p = ctx.palette;
    let s = scale(input.cell);
    let h = input.safe_height as f32;
    let number = ui_font_px(input.cell, UiFontRole::ScaleBadge, input.safe_height as i32) as f32;
    let snap = input.snapshot;
    ctx.surf.clear(p.ruler_bg);
    let mut collector = PixelHitCollector { area, hits };
    let unit = match snap.unit {
        RulerUnit::Cm => "cm",
        RulerUnit::Inch => "in",
    };
    for (start, end, label, hit) in [
        (0, 2, unit, ChromeHit::RulerUnitToggle),
        (
            2,
            5,
            align_label(snap.active_tab_align),
            ChromeHit::RulerTabAlign,
        ),
    ] {
        let hover = input.hover == Some(&hit);
        let r = collector.register(
            area.x.saturating_add(start),
            area.x.saturating_add(end),
            hit,
        );
        let [x, _, w, _] = cell_pixels(r, area, input.cell);
        let bh = (h - 2.).min(19. * s);
        let button = [x + 0.5, (h - bh) * 0.5, w - 1., bh];
        ctx.surf.fill_rounded_rect(
            button,
            4. * s,
            if hover {
                p.accent_soft_hover
            } else {
                p.surface_elevated
            },
        );
        centered(ctx, label, button, number, p.accent);
    }
    let track = collector.register(
        area.x.saturating_add(5),
        area.right(),
        ChromeHit::RulerTrack,
    );
    ctx.surf
        .fill_rect([0., h - 1., ctx.surf.width() as f32, 1.], p.hairline);
    if track.is_empty() {
        return RulerHits::from_pixel(area, []);
    }
    let [start, _, w, _] = cell_pixels(track, area, input.cell);
    let end = start + w;
    let screen = |x| input.view.screen([x, 0.])[0] as f32;
    for (a, b, color) in [
        (snap.page_left_doc_x, snap.page_right_doc_x, p.ruler_margin),
        (snap.text_left_doc_x, snap.text_right_doc_x, p.ruler_active),
    ] {
        let left = screen(a).max(start);
        ctx.surf
            .fill_rect([left, 0., screen(b).min(end) - left, h - 1.], color);
    }
    let left = screen(snap.text_left_doc_x);
    let right = screen(snap.text_right_doc_x).min(end - 1.);
    let (step, major) = snap.step();
    let pitch = (step * input.view.scale) as f32;
    let first = ((start - left) / pitch).ceil().max(0.) as i32;
    let last = ((right - left) / pitch).floor() as i32;
    let label_w = ctx.measure_text(&(last / major).to_string(), number, semibold());
    let spacing = (label_w + 4. * s).max(number * 1.8);
    let stride = (spacing / (pitch * major as f32)).ceil().max(1.) as i32;
    let label_h = (h * 0.6).max(number).min(h - 1.);
    for i in first..=last {
        let x = (left + i as f32 * pitch).round();
        let length = if i % major == 0 {
            0.38
        } else if i % (major / 2) == 0 {
            0.26
        } else {
            0.14
        };
        let len = (h * length).round().min(h - 1. - label_h);
        ctx.surf.fill_rect([x, h - 1. - len, 1., len], p.ruler_tick);
        if i % major == 0 && (i / major) % stride == 0 {
            let half = (spacing / 2.).min(x - start).min(end - x);
            centered(
                ctx,
                &(i / major).to_string(),
                [x - half, 0., half * 2., label_h],
                number,
                p.ruler_num,
            );
        }
    }

    use RulerMarker::*;
    let mut targets = Vec::new();
    let bottom = area.height - 1;
    let mut used = vec![false; usize::from(area.width) * usize::from(area.height)];
    let cw = f32::from(input.cell.0);
    let tabs = snap
        .tabs
        .iter()
        .enumerate()
        .filter(|(_, tab)| tab.align != TabAlign::Clear)
        .map(|(i, _)| TabStop(i));
    for marker in [
        FirstLineIndent,
        HangingIndent,
        LeftIndentBox,
        RightIndent,
        LeftMargin,
        RightMargin,
    ]
    .into_iter()
    .chain(tabs)
    {
        let active = input.preview.filter(|drag| drag.marker == marker);
        let physical =
            active.map_or_else(|| snap.marker_x(marker, input.view), |drag| drag.screen_x) as f32;
        if !(start..end).contains(&physical) {
            continue;
        }
        let row = match marker {
            FirstLineIndent | LeftMargin | RightMargin => 0,
            _ => bottom,
        };
        let col = (physical / cw).floor() as i32;
        // Prefer the adjoining margin side for the left edge, and the right for the box.
        let direction = if marker == LeftMargin { -1 } else { 1 };
        let start = usize::from(row) * usize::from(area.width);
        let occupied = &mut used[start..start + usize::from(area.width)];
        let Some(target) = (0..i32::from(track.width))
            .flat_map(|d| [col + d * direction, col - d * direction])
            .find(|&c| (5..i32::from(area.width)).contains(&c) && !occupied[c as usize])
        else {
            continue;
        };
        occupied[target as usize] = true;
        targets.push((target, row, marker));
        let x = (target as f32 + 0.5) * cw;
        let color = if active.is_some() || matches!(marker, TabStop(_)) {
            p.accent
        } else {
            p.ruler_marker
        };
        if target != col {
            let line = match marker {
                FirstLineIndent | LeftMargin | RightMargin => 1.,
                _ => h - 2.,
            };
            ctx.surf.fill_rect(
                [physical.min(x), line, (x - physical).abs(), 1.],
                p.ruler_tick,
            );
        }
        paint_marker(
            ctx,
            snap,
            marker,
            [x - cw / 2., 0., cw, h],
            physical,
            s,
            color,
        );
    }
    if let Some(drag) = input.preview {
        let doc_x = input.view.doc([drag.screen_x, 0.])[0];
        let value = match drag.marker {
            LeftMargin => doc_x - snap.page_left_doc_x,
            RightMargin => snap.page_right_doc_x - doc_x,
            RightIndent => snap.text_right_doc_x - doc_x,
            _ => doc_x - snap.text_left_doc_x,
        } / (step * f64::from(major));
        let text = format!("{value:.2} {unit}");
        let px = ui_font_px(input.cell, UiFontRole::Secondary, input.safe_height as i32) as f32;
        let width = (ctx.measure_text(&text, px, semibold()) + 14. * s).min(w);
        let x = drag.screen_x as f32;
        let side = if x + cw * 2. + width <= end {
            x + cw * 2.
        } else {
            x - cw * 2. - width
        };
        let bh = (h - 1.).min(20. * s);
        let pill = [side.min(end - width).max(start), (h - bh) * 0.5, width, bh];
        ctx.surf.fill_rounded_rect(pill, bh / 2., p.accent);
        centered(ctx, &text, pill, px, p.chrome_bg);
    }
    RulerHits::from_pixel(area, targets)
}

fn paint_marker(
    ctx: &mut DrawCtx<'_>,
    snap: &RulerSnapshot,
    marker: RulerMarker,
    [x, _, w, h]: PxRect,
    physical: f32,
    s: f32,
    color: Rgba,
) {
    use RulerMarker::*;
    let cx = x + w / 2.;
    let half = (w * 0.46).min(5. * s);
    let size = (h * 0.42).min(8. * s);
    match marker {
        FirstLineIndent | HangingIndent | RightIndent => {
            // Leave room under the hanging triangle for the adjoining box handle.
            let (base, tip) = match marker {
                FirstLineIndent => (1., 1. + size),
                HangingIndent => (h - 1. - size * 0.55, h - 1. - size * 1.55),
                _ => (h - 2., h - 2. - size),
            };
            let mut path = PathBuilder::new();
            path.move_to(cx - half, base);
            path.line_to(cx + half, base);
            path.line_to(physical.clamp(cx - half, cx + half), tip);
            path.close();
            if let Some(path) = path.finish() {
                ctx.surf.fill_path(&path, color);
            }
        }
        LeftIndentBox => ctx.surf.fill_rounded_rect(
            [cx - half, h - size * 0.55 - 1., 2. * half, size * 0.55],
            s,
            color,
        ),
        LeftMargin | RightMargin => {
            let edge = if marker == LeftMargin {
                cx + half - 1.
            } else {
                cx - half
            };
            ctx.surf.fill_rect([edge.round(), 1., 1., size], color);
            ctx.surf
                .fill_rect([cx - half, 1., 2. * half, 2. * s], color);
        }
        TabStop(i) => centered(
            ctx,
            align_label(snap.tabs[i].align),
            [x, h * 0.5 - 1., w, h * 0.5],
            (11. * s).min(h * 0.49),
            color,
        ),
    }
}

pub struct RailInput<'a> {
    pub layout: &'a CanvasLayoutRects,
    pub cell: Cell,
    pub safe_height: u32,
    pub snapshot: &'a RibbonSnapshot,
    pub hover: Option<&'a ChromeHit>,
}

/// Composite `area` over the base regions and paint the tooltip in that local surface.
#[derive(Debug)]
pub struct RailTooltipSpec {
    pub area: Rect,
    pub label: String,
    card: PxRect,
    scale: f32,
    font: f32,
}

/// Include the shadow's 6px horizontal spread and 10px bottom reach.
fn overlay_bounds(layout: &CanvasLayoutRects, card: PixelOverlayRect, cell: Cell) -> Rect {
    let r = card.rect;
    let dx = 6u16.div_ceil(cell.0);
    let dy = 10u16.div_ceil(cell.1);
    let x = r.x.saturating_sub(dx);
    let y = r.y.saturating_sub(dy);
    let right = r.right().saturating_add(dx).min(layout.tab_bar.right());
    let bottom = r.bottom().saturating_add(dy).min(layout.status.bottom());
    Rect::new(x, y, right - x, bottom - y)
}

pub fn paint_pixel_rail(
    ctx: &mut DrawCtx<'_>,
    input: RailInput<'_>,
    hits: &mut HitMap<ChromeHit>,
) -> Option<RailTooltipSpec> {
    let rail = input.layout.rail;
    if rail.is_empty() {
        return None;
    }
    let snap = input.snapshot;
    let p = ctx.palette;
    let [_, _, w, h] = cell_pixels(rail, rail, input.cell);
    ctx.surf.fill_rect([0., 0., w, h], p.chrome_rail);
    ctx.surf.fill_rect([w - 1., 0., 1., h], p.border);
    let s = scale(input.cell).min(w / 44.);
    let items = [
        (RailItem::Files, IconId::Files, 0),
        (RailItem::Outline, IconId::Outline, 0),
        (RailItem::Comments, IconId::Comments, snap.unread_comments),
        (
            RailItem::Revisions,
            IconId::Revisions,
            snap.unread_revisions,
        ),
        (RailItem::Notes, IconId::Notes, 0),
        (RailItem::Bookmarks, IconId::Bookmarks, 0),
        (RailItem::Stats, IconId::Stats, 0),
    ];
    let rows = if rail.height >= 2 * items.len() as u16 {
        2
    } else {
        1
    };
    let mut tooltip = None;
    let px = ui_font_px(input.cell, UiFontRole::ScaleBadge, input.cell.1.into()) as f32;
    for (i, (item, icon, count)) in items.into_iter().enumerate() {
        let row = if item == RailItem::Stats {
            rail.bottom() - rows
        } else {
            let row = rail.y + i as u16 * rows;
            if row + rows > rail.bottom() - rows {
                continue;
            }
            row
        };
        let rect = Rect::new(rail.x, row, rail.width, rows);
        let hit = ChromeHit::Rail(item);
        let hover = input.hover == Some(&hit);
        let active = snap.active_rail == Some(item);
        let [_, y, _, height] = cell_pixels(rect, rail, input.cell);
        let height = height.min(input.safe_height as f32 - y);
        let (cx, cy) = (w / 2., y + height / 2.);
        let side = (32. * s).min(height - 2.);
        let button = [cx - side / 2., cy - side / 2., side, side];
        if active || hover {
            ctx.surf.fill_rounded_rect(
                button,
                7. * s,
                if active { p.accent_soft } else { p.btn_hover },
            );
        }
        if active {
            let bar = (18. * s).min(side);
            ctx.surf
                .fill_rounded_rect([0., cy - bar / 2., 2.5 * s, bar], s, p.accent);
        }
        let size = (18. * s).min(height - 4.);
        let ink = if active {
            p.accent
        } else if hover {
            p.ink
        } else {
            p.muted
        };
        draw_icon(ctx.surf, icon, cx - size / 2., cy - size / 2., size, ink);
        if count > 0 {
            let badge = if item == RailItem::Comments {
                p.badge_blue
            } else {
                p.badge_amber
            };
            let label = count.to_string();
            let r = (7. * s).max(px * 0.6).min(height / 2. - 1.);
            let width = (ctx.measure_text(&label, px, semibold()) + (8. * s).max(8.))
                .max(2. * r)
                .min(w - 3.);
            let pill = [w - width - 2., y + 1., width, 2. * r];
            ctx.surf
                .fill_rounded_rect(inset(pill, -1., -1.), r + 1., p.chrome_rail);
            ctx.surf.fill_rounded_rect(pill, r, badge);
            centered(ctx, &label, pill, px, [255; 4]);
        }
        if hover && input.layout.drawer.is_empty() {
            let meta = snap.meta(hover_command(&hit).unwrap());
            let label = if meta.shortcut.is_empty() {
                meta.label.into()
            } else {
                format!("{} ({})", meta.label, meta.shortcut)
            };
            let font = ui_font_px(input.cell, UiFontRole::Secondary, input.cell.1.into()) as f32;
            let width = ctx.measure_text(&label, font, Attrs::new()) + 20. * s;
            let cols = (width / f32::from(input.cell.0)).ceil() as u16;
            let space = Rect::new(rail.right(), row, input.layout.doc.width, rows);
            let card = PixelOverlayRect::place(space, Rect::new(space.x, row, 0, 0), cols, rows);
            let area = overlay_bounds(input.layout, card, input.cell);
            let [x, top, width, _] = cell_pixels(card.rect, area, input.cell);
            let bh = (22. * s).min(height);
            tooltip = Some(RailTooltipSpec {
                area,
                label,
                card: [x + 3. * s, top + (height - bh) / 2., width - 3. * s, bh],
                scale: s,
                font,
            });
        }
        hits.push(rect, hit);
    }
    tooltip
}

pub fn paint_rail_tooltip(ctx: &mut DrawCtx<'_>, spec: &RailTooltipSpec) {
    let s = spec.scale;
    ctx.surf.shadow(spec.card, 6. * s);
    ctx.surf
        .fill_rounded_rect(spec.card, 6. * s, ctx.palette.ink);
    ctx.draw_text(
        &spec.label,
        inset(spec.card, 8. * s, 0.),
        spec.font,
        ctx.palette.chrome_bg,
        Attrs::new(),
    );
}

pub struct DrawerPaintInput<'a> {
    pub layout: &'a CanvasLayoutRects,
    pub cell: Cell,
    /// Visible height measured from the drawer's top, excluding the Sixel tail.
    pub safe_height: u32,
    pub view: &'a DrawerView<'a>,
    /// FilePicker::matches in the same order as view.items, or an empty slice.
    pub files: &'a [&'a FileEntry],
    pub composing: bool,
    pub hover: Option<&'a ChromeHit>,
}

#[derive(Debug, Default)]
pub struct DrawerPaintResult {
    pub cursor: Option<Cell>,
    pub visible_items: Vec<String>,
    /// Feed back into the next DrawerView after keyboard selection or scrolling.
    pub offset: usize,
}

impl DrawerPaintInput<'_> {
    /// Paint into Left when docked, or pass this area to composite_overlay.
    pub fn surface_area(&self) -> Rect {
        let l = self.layout;
        if l.drawer_overlay {
            overlay_bounds(l, PixelOverlayRect { rect: l.drawer }, self.cell)
        } else {
            l.rail.union(l.drawer)
        }
    }

    fn pixels(&self, rect: Rect) -> PxRect {
        let origin = self.surface_area();
        let [x, y, w, h] = cell_pixels(rect, origin, self.cell);
        let bottom = f32::from(self.layout.drawer.y - origin.y) * f32::from(self.cell.1)
            + self.safe_height as f32;
        [x, y, w, h.min(bottom - y)]
    }

    fn query(&self, ctx: &mut DrawCtx<'_>, row: Rect, text: &str) -> Option<Cell> {
        let s = scale(self.cell);
        let p = ctx.palette;
        let [x, y, w, h] = inset(self.pixels(row), 2. * s, 1.);
        ctx.surf
            .fill_rounded_rect([x, y, w, h], 5. * s, p.surface_elevated);
        ctx.surf
            .stroke_rounded_rect([x, y, w, h], 5. * s, 1., p.accent);
        let size = (12. * s).min(h - 2.).min(f32::from(self.cell.0) * 1.5);
        draw_icon(
            ctx.surf,
            IconId::Search,
            x + 2. * s,
            y + (h - size) / 2.,
            size,
            p.muted,
        );
        let field = Rect::new(
            row.x.saturating_add(2),
            row.y,
            row.width.saturating_sub(3),
            1,
        );
        let mut editor = Editor::default();
        editor.caret = text.len();
        let cursor = ctx.input_strip(
            &mut editor,
            text,
            field,
            self.surface_area(),
            self.cell,
            true,
        )?;
        if self.composing {
            if let Some(ch) = text.chars().next_back() {
                let width = text[text.len() - ch.len_utf8()..].width() as u16;
                let preedit = Rect::new(cursor.0.saturating_sub(width), cursor.1, width, 1)
                    .intersection(field);
                let [x, y, w, h] = self.pixels(preedit);
                ctx.surf.fill_rect([x, y + h - 2., w, 1.], p.accent);
            }
        }
        Some(cursor)
    }

    fn action(
        &self,
        ctx: &mut DrawCtx<'_>,
        hits: &mut HitMap<ChromeHit>,
        rect: Rect,
        label: &str,
        font: f32,
    ) {
        let hit = ChromeHit::DrawerAction(label.into());
        let s = scale(self.cell);
        let p = ctx.palette;
        let chip = inset(self.pixels(rect), 1., 1.);
        let color = if self.hover == Some(&hit) {
            p.accent_soft_hover
        } else {
            p.accent_soft
        };
        ctx.surf.fill_rounded_rect(chip, 5. * s, color);
        centered(ctx, &sanitize_terminal_inline(label), chip, font, p.accent);
        hits.push(rect, hit);
    }
}

pub fn paint_pixel_drawer(
    ctx: &mut DrawCtx<'_>,
    input: DrawerPaintInput<'_>,
    hits: &mut HitMap<ChromeHit>,
) -> DrawerPaintResult {
    let mut result = DrawerPaintResult::default();
    let l = input.layout;
    let view = input.view;
    let p = ctx.palette;
    let s = scale(input.cell);
    let mut inner = l.drawer;
    let primary = ui_font_px(input.cell, UiFontRole::Primary, input.cell.1.into()) as f32;
    let secondary = ui_font_px(input.cell, UiFontRole::Secondary, input.cell.1.into()) as f32;
    if inner.is_empty() {
        return result;
    }
    let bounds = input.pixels(inner);
    if l.drawer_overlay {
        ctx.surf.shadow(bounds, 10. * s);
        ctx.surf.fill_rounded_rect(bounds, 10. * s, p.popover_bg);
        ctx.surf
            .stroke_rounded_rect(inset(bounds, 0.5, 0.5), 10. * s, 1., p.popover_border);
    } else {
        ctx.surf.fill_rect(bounds, p.chrome_drawer);
        let [x, y, w, h] = bounds;
        let active = view.dragging || input.hover == Some(&ChromeHit::DrawerDivider);
        ctx.surf.fill_rect(
            [x + w - 1., y, 1., h],
            if active { p.accent } else { p.hairline },
        );
        hits.push(l.drawer_divider, ChromeHit::DrawerDivider);
        inner.width -= l.drawer_divider.width;
    }
    let mut rows = inner.rows().peekable();
    let Some(mut header) = rows.next() else {
        return result;
    };
    let close_w = header.width.min(3);
    header.width -= close_w;
    let close = Rect::new(header.right(), header.y, close_w, 1);
    ctx.draw_text(
        &sanitize_terminal_inline(view.title),
        inset(input.pixels(header), 6. * s, 0.),
        primary,
        p.ink,
        Attrs::new().weight(Weight::BOLD),
    );
    let [x, y, w, h] = input.pixels(close);
    if input.hover == Some(&ChromeHit::DrawerClose) {
        ctx.surf
            .fill_rounded_rect(inset([x, y, w, h], 2., 1.), 4. * s, p.btn_hover);
    }
    let size = (14. * s).min(h - 2.).min(w);
    draw_icon(
        ctx.surf,
        IconId::Close,
        x + (w - size) / 2.,
        y + (h - size) / 2.,
        size,
        p.muted,
    );
    hits.push(close, ChromeHit::DrawerClose);
    if let Some(query) = view.query {
        if let Some(row) = rows.next() {
            result.cursor = input.query(ctx, row, query);
            hits.push(row, ChromeHit::DrawerAction("Search".into()));
        }
    }
    let mut remaining = Rect::ZERO;
    for &label in view.actions {
        let width = (sanitize_terminal_inline(label).width() + 2).min(inner.width as usize) as u16;
        if remaining.width < width {
            let Some(next) = rows.next() else {
                return result;
            };
            remaining = next;
        }
        input.action(
            ctx,
            hits,
            Rect::new(remaining.x, remaining.y, width, 1),
            label,
            secondary,
        );
        remaining.x += width;
        remaining.width -= width;
    }
    let Some(&first) = rows.peek() else {
        return result;
    };
    if view.items.is_empty() {
        let card = inset(input.pixels(first), 3. * s, 1.);
        ctx.surf.fill_rounded_rect(card, 5. * s, p.surface_elevated);
        centered(
            ctx,
            &sanitize_terminal_inline(view.empty_message),
            card,
            secondary,
            p.muted,
        );
        if let Some(label) = view.empty_action {
            if let Some(row) = rows.nth(1) {
                input.action(ctx, hits, row, label, secondary);
            }
        }
        return result;
    }
    let available = inner.bottom() - first.y;
    let details = input
        .files
        .iter()
        .any(|file| file.subtitle.is_some() || file.snippet.is_some());
    let lines = if details && available >= 2 { 2 } else { 1 };
    let capacity = usize::from(available / lines);
    result.offset = match view.selected {
        Some(i) => selection_offset(i, view.items.len(), capacity, view.offset),
        None => view.offset.min(view.items.len().saturating_sub(capacity)),
    };
    for (n, (i, item)) in view
        .items
        .iter()
        .enumerate()
        .skip(result.offset)
        .take(capacity)
        .enumerate()
    {
        let row = Rect::new(first.x, first.y + n as u16 * lines, first.width, lines);
        let hit = ChromeHit::DrawerItem(i);
        let selected = view.selected == Some(i);
        let hovered = input.hover == Some(&hit);
        let fill = match (selected, hovered) {
            (true, true) => p.accent_soft_hover,
            (true, false) => p.accent_soft,
            (false, true) => p.btn_hover,
            _ => p.surface_elevated,
        };
        let card = inset(input.pixels(row), 3. * s, 1.);
        ctx.surf.fill_rounded_rect(card, 5. * s, fill);
        let [x, y, w, h] = inset(card, 5. * s, 0.);
        let line = h / f32::from(lines);
        let label = sanitize_terminal_inline(item);
        ctx.draw_text(
            &label,
            [x, y, w, line],
            primary,
            if selected { p.accent } else { p.ink_soft },
            Attrs::new(),
        );
        if lines > 1 {
            if let Some(file) = input.files.get(i) {
                let detail = [file.subtitle.as_deref(), file.snippet.as_deref()]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" · ");
                ctx.draw_text(
                    &sanitize_terminal_inline(&detail),
                    [x, y + line, w, line],
                    secondary,
                    p.muted,
                    Attrs::new(),
                );
            }
        }
        result.visible_items.push(label.into_owned());
        hits.push(row, hit);
    }
    result
}

pub struct OverlayScrollInput<'a> {
    pub doc: Rect,
    pub cell: Cell,
    pub safe_height: u32,
    pub v_geom: ScrollbarGeom,
    pub h_geom: HorizontalScrollbarGeom,
    pub hover: Option<&'a ChromeHit>,
    pub drag: Option<&'a ChromeHit>,
}

/// Composite over the Doc surface. The geometry already includes its screen origin.
pub fn paint_overlay_scrollbars(ctx: &mut DrawCtx<'_>, input: OverlayScrollInput<'_>) {
    let s = scale(input.cell);
    let p = ctx.palette;
    let bottom = input.safe_height as f32;
    let color = |axis| {
        if input.hover == Some(&axis) || input.drag == Some(&axis) {
            p.scroll_thumb_hover
        } else {
            p.scroll_thumb
        }
    };
    if input.v_geom.is_scrollable() {
        let [x, y, w, h] = cell_pixels(input.v_geom.thumb_rect(), input.doc, input.cell);
        let gutter = (8. * s).min(w);
        let end = (y + h).min(bottom);
        ctx.surf.fill_rounded_rect(
            [x + w - gutter * 0.75, y, gutter * 0.5, end - y],
            gutter * 0.25,
            color(ChromeHit::VScroll),
        );
    }
    if input.h_geom.is_scrollable() {
        let [x, y, w, h] = cell_pixels(input.h_geom.thumb_rect(), input.doc, input.cell);
        let end = (y + h).min(bottom);
        let gutter = (8. * s).min(end - y);
        ctx.surf.fill_rounded_rect(
            [x, end - gutter * 0.75, w, gutter * 0.5],
            gutter * 0.25,
            color(ChromeHit::HScroll),
        );
    }
}

#[test]
fn three_digit_rail_badge_widens_to_fit_semibold_text() {
    use super::pixel_ui::{PixelSurface, StudioPalette};
    use cosmic_text::{FontSystem, SwashCache};

    let layout = CanvasLayoutRects::compute_pixel(80, 24, true, true, false, None);
    let snapshot = RibbonSnapshot {
        unread_comments: 128,
        ..Default::default()
    };
    let mut fonts = FontSystem::new();
    for (cell, px) in [((10, 20), 12.), ((15, 30), 18.)] {
        let w = usize::from(layout.rail.width * cell.0);
        let h = u32::from(layout.rail.height * cell.1);
        let mut pixels = vec![[0; 4]; w * h as usize];
        let mut surf = PixelSurface::new(pixels.as_flattened_mut(), w as u32, h);
        let mut ctx = DrawCtx {
            surf: &mut surf,
            palette: &StudioPalette::LIGHT,
            fonts: &mut fonts,
            swash: &mut SwashCache::new(),
        };
        let width = ctx.measure_text("128", px, semibold());
        paint_pixel_rail(
            &mut ctx,
            RailInput {
                layout: &layout,
                cell,
                safe_height: h,
                snapshot: &snapshot,
                hover: None,
            },
            &mut HitMap::new(),
        );
        let cache = &ctx.swash.image_cache;
        assert!(!cache.is_empty());
        assert!(cache.keys().all(|k| f32::from_bits(k.font_size_bits) == px));
        let xs = pixels
            .iter()
            .enumerate()
            .filter(|(_, c)| **c == StudioPalette::LIGHT.badge_blue)
            .map(|(i, _)| i % w);
        let span = (xs.clone().max().unwrap() - xs.min().unwrap() + 1) as f32;
        let expected = width.min(w as f32 - 5.);
        assert!(
            span >= expected,
            "cell={cell:?} px={px} span={span} width={width} w={w}"
        );
    }
}
