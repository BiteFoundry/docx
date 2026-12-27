//! Pixel title, tabs, ribbon and status bar.
use super::{
    chrome_contract::{
        CanvasLayoutRects, ChromeHit as Hit, OverflowEntry, RibbonCommand as Cmd, RibbonTab as Tab,
        StatusControl as S, ToolbarMode,
    },
    dialog::Editor,
    layout::{parse_hex_color, MarkupView, HIGHLIGHTS},
    pixel_icons::{draw_icon, IconId as Icon},
    pixel_ui::{cell_pixels, ui_font_px, DrawCtx, PixelHitCollector, PxRect, Rgba, UiFontRole},
    ribbon::{
        hover_command, tab_commands, tab_label, RibbonSnapshot, RibbonState, TriState, PRIMARY,
    },
};
use bitefoundry_pixel_ui::TextShapeCache;
use bitefoundry_runtime::sanitize_terminal_inline;
use bitefoundry_tui_chrome::{middle_truncate, truncate_width};
use bitefoundry_tui_mouse::{visual_col_to_byte_offset, HitMap};
use cosmic_text::{Attrs, Family};
use ratatui::layout::Rect;
use unicode_width::UnicodeWidthStr;

pub struct TopChromeInput<'a> {
    pub layout: CanvasLayoutRects,
    pub cell: (u16, u16),
    /// Top region's PixelRegion::safe_height(protocol), in pixels.
    pub safe_height: u32,
    pub snapshot: &'a RibbonSnapshot,
    pub state: &'a RibbonState,
    pub mode: ToolbarMode,
    pub hover: Option<&'a Hit>,
}

pub struct StatusPrompt<'a> {
    pub label: &'a str,
    pub text: &'a str,
    pub editor: &'a mut Editor,
}

pub struct StatusBarInput<'a> {
    pub area: Rect,
    pub cell: (u16, u16),
    /// Status region's PixelRegion::safe_height(protocol), in pixels.
    pub safe_height: u32,
    pub snapshot: &'a RibbonSnapshot,
    pub hover: Option<&'a Hit>,
    pub prompt: Option<StatusPrompt<'a>>,
    pub alert: Option<&'a str>,
}

#[derive(Debug, Default)]
pub struct TopPaintResult {
    pub overflow: Vec<OverflowEntry>,
    pub visible_labels: Vec<String>,
    pub active: Vec<Hit>,
    pub mixed: Vec<Hit>,
}

#[derive(Debug, Default)]
pub struct StatusPaintResult {
    pub visible_labels: Vec<String>,
    pub active: Vec<Hit>,
    pub zoom_slider_rect: Option<Rect>,
    pub prompt_rect: Option<Rect>,
    pub prompt_cursor: Option<(u16, u16)>,
}

/// Both regions can be repainted independently.
#[derive(Debug, Default)]
pub struct TopStatusSummary {
    pub top: TopPaintResult,
    pub status: StatusPaintResult,
}

fn take(row: &mut Rect, cols: u16) -> Rect {
    let width = cols.min(row.width);
    let r = Rect { width, ..*row };
    row.x += width;
    row.width -= width;
    r
}

fn take_end(row: &mut Rect, cols: u16) -> Rect {
    let width = cols.min(row.width);
    row.width -= width;
    Rect {
        x: row.right(),
        width,
        ..*row
    }
}

fn inset([x, y, w, h]: PxRect, dx: f32, dy: f32) -> PxRect {
    [x + dx, y + dy, w - 2. * dx, h - 2. * dy]
}

fn sans() -> Attrs<'static> {
    Attrs::new().family(Family::SansSerif)
}

struct BarFonts {
    primary: f32,
    secondary: f32,
    badge: f32,
}

impl BarFonts {
    fn new(cell: (u16, u16), safe_height: u32) -> Self {
        let px = |role| ui_font_px(cell, role, safe_height as i32) as f32;
        Self {
            primary: px(UiFontRole::Primary),
            secondary: px(UiFontRole::Secondary),
            badge: px(UiFontRole::ScaleBadge),
        }
    }
}

struct Bar<'a, 'b> {
    ctx: &'a mut DrawCtx<'b>,
    shapes: &'a mut TextShapeCache,
    font_gen: u64,
    hits: PixelHitCollector<'a>,
    snapshot: &'a RibbonSnapshot,
    hover: Option<&'a Hit>,
    origin: Rect,
    cell: (u16, u16),
    safe: f32,
    font: BarFonts,
    labels: &'a mut Vec<String>,
    active: &'a mut Vec<Hit>,
}

impl Bar<'_, '_> {
    fn px(&self, r: Rect) -> PxRect {
        let mut b = cell_pixels(r, self.origin, self.cell);
        b[3] = b[3].min(self.safe - b[1]).max(0.);
        b
    }

    fn scale(&self) -> f32 {
        (self.cell.1 as f32 / 18.).min(self.cell.0 as f32 / 8.)
    }

    fn pill(&self, r: Rect) -> PxRect {
        let b = self.px(r);
        let dy = ((b[3] - 28. * self.scale()) / 2.).max(1.);
        inset(b, 1., dy)
    }

    fn icon(&mut self, [x, y, w, h]: PxRect, icon: Icon, color: Rgba) {
        let size = (17. * self.scale()).min(h - 1.).min(w - 1.);
        if size > 0. {
            draw_icon(
                self.ctx.surf,
                icon,
                x + (w - size) / 2.,
                y + (h - size) / 2.,
                size,
                color,
            );
        }
    }

    fn measure_px(&mut self, text: &str, px: f32) -> f32 {
        self.ctx
            .measure_text_cached(self.shapes, self.font_gen, text, px, sans())
    }

    fn draw(&mut self, text: &str, rect: PxRect, px: f32, color: Rgba) {
        self.ctx
            .draw_text_cached(self.shapes, self.font_gen, text, rect, px, color, sans());
    }

    fn measure(&mut self, text: &str) -> f32 {
        self.measure_px(text, self.font.primary)
    }

    fn badge_width(&mut self, code: &str) -> f32 {
        self.measure_px(code, self.font.badge) + 6.
    }

    fn badge_text(&mut self, rect: PxRect, code: &str, ink: Rgba) {
        self.draw(code, inset(rect, 2.5, 0.), self.font.badge, ink);
        self.labels.push(code.to_owned());
    }

    fn columns(&mut self, text: &str) -> u16 {
        (self.measure(text) / self.cell.0 as f32).ceil() as u16
    }

    // Fit against shaped advances so the recorded label is exactly what was drawn.
    fn fit(&mut self, text: &str, width: f32, middle: bool) -> String {
        let text = sanitize_terminal_inline(text);
        if self.measure(&text) <= width {
            return text.into_owned();
        }
        let truncate = if middle {
            middle_truncate
        } else {
            truncate_width
        };
        let (mut low, mut high) = (0, text.width());
        while low < high {
            let mid = (low + high).div_ceil(2);
            if self.measure(&truncate(&text, mid)) <= width {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        truncate(&text, low)
    }

    fn text(&mut self, [x, y, w, h]: PxRect, text: &str, color: Rgba, center: bool) {
        let label = self.fit(text, w - 1., false);
        if label.is_empty() {
            return;
        }
        let offset = if center {
            ((w - self.measure(&label) - 1.) / 2.).max(0.)
        } else {
            0.
        };
        self.draw(
            &label,
            [x + offset, y, w - offset, h],
            self.font.primary,
            color,
        );
        self.labels.push(label);
    }

    fn gap(&mut self, row: &mut Rect) {
        let [x, y, w, h] = self.px(take(row, 1));
        if w > 0. {
            self.ctx.surf.fill_rect(
                [(x + w / 2.).floor(), y + h * 0.22, 1., h * 0.56],
                self.ctx.palette.border_strong,
            );
        }
    }

    fn button(&mut self, r: Rect, hit: Hit, checked: TriState) -> Rgba {
        let p = self.ctx.palette;
        let hot = self.hover == Some(&hit);
        let disabled =
            hover_command(&hit).is_some_and(|c| self.snapshot.disabled_reason(c).is_some());
        let b = self.pill(r);
        let selected = checked != TriState::Off;
        let seg = matches!(hit, Hit::Status(S::ViewPaginated | S::ViewContinuous));
        if hit == Hit::Qat(Cmd::CommandPalette) || (seg && selected) {
            self.ctx.surf.fill_rounded_rect(b, 6., p.surface_elevated);
            self.ctx.surf.stroke_rounded_rect(b, 6., 1., p.border);
        }
        if selected && !seg {
            self.ctx.surf.fill_rounded_rect(
                b,
                6.,
                if hot {
                    p.accent_soft_hover
                } else {
                    p.accent_soft
                },
            );
        } else if hot && !disabled {
            self.ctx.surf.fill_rounded_rect(b, 6., p.btn_hover);
        }
        if checked == TriState::Mixed {
            let [x, y, w, _] = b;
            self.ctx
                .surf
                .fill_rect([x + w - 8., y + 2., 6., 2.], p.accent);
        }
        if selected {
            self.active.push(hit.clone());
        }
        self.hits.register(r.x, r.right(), hit);
        if disabled {
            p.subtle
        } else if selected {
            p.accent
        } else {
            p.ink_soft
        }
    }

    fn title(&mut self, row: Rect) {
        let s = self.snapshot;
        let p = self.ctx.palette;
        self.hits.register(row.x, row.right(), Hit::Title);
        let [left, y, w, h] = self.px(row);
        let unit = (16. * self.scale()).min(h).min(w / 2.);
        let lock = s.lock_badge.as_deref().map(sanitize_terminal_inline);
        let badge = lock.as_deref().map_or(0., |label| {
            let width = self.measure_px(label, self.font.secondary) + unit + 4.;
            if width + unit * 5. <= w {
                width
            } else {
                unit
            }
        });
        let label = self.fit(&s.title, w - unit - badge - 2., true);
        let width = unit + badge + self.measure(&label) + 2.;
        let x = ((self.ctx.surf.width() as f32 - width) / 2.)
            .min(left + w - width)
            .max(left);
        self.ctx.surf.fill_circle(
            x + unit / 2.,
            y + h / 2.,
            unit * 0.22,
            if s.dirty { p.dirty_dot } else { p.saved_dot },
        );
        if let Some(text) = lock {
            self.icon([x + unit, y, unit, h], Icon::Lock, p.muted);
            if badge > unit {
                let rect = [x + 2. * unit, y, badge - unit, h];
                self.draw(&text, rect, self.font.secondary, p.muted);
                self.labels.push(text.into_owned());
            }
        }
        self.text(
            [x + unit + badge, y, width - unit - badge, h],
            &label,
            p.ink,
            false,
        );
    }

    fn tabs(&mut self, input: &TopChromeInput, overflow: &mut Vec<OverflowEntry>) {
        let state = input.state;
        let mut row = self.hits.area;
        let width = row.width;
        let narrow = width < 100;
        let p = self.ctx.palette;
        let [_, _, w, h] = self.px(row);
        self.ctx.surf.fill_rect([0., 0., w, h], p.chrome_bg);
        self.ctx.surf.fill_rect([0., h - 1., w, 1.], p.hairline);

        let file = take(&mut row, 8);
        self.hits.register(file.x, file.right(), Hit::FileMenu);
        let [x, y, w, h] = self.pill(file);
        let hot = self.hover == Some(&Hit::FileMenu);
        self.ctx.surf.fill_rounded_rect(
            [x, y, w, h],
            6.,
            if hot { p.accent_soft } else { p.btn_hover },
        );
        let d = (16. * self.scale()).min(h - 2.);
        let mark = [x + 4., y + (h - d) / 2., d, d];
        self.ctx.surf.fill_rounded_rect(mark, 3., p.badge_blue);
        self.draw("D", inset(mark, d * 0.16, 0.), self.font.badge, [255; 4]);
        self.text([x + d + 4., y, w - d - 18., h], "File", p.ink, true);
        self.icon([x + w - 15., y, 12., h], Icon::ChevronDown, p.muted);

        let size = if narrow { 3 } else { 4 };
        if !state.expanded || !state.pinned {
            let r = take_end(&mut row, size);
            let ink = self.button(r, Hit::PinToggle, TriState::Off);
            self.icon(self.pill(r), Icon::Pin, ink);
        }
        if width >= 120 {
            let r = take_end(&mut row, 4);
            let ink = self.button(
                r,
                Hit::ToolbarModeToggle,
                if input.mode == ToolbarMode::Compact {
                    TriState::On
                } else {
                    TriState::Off
                },
            );
            let [x, y, w, h] = self.pill(r);
            let n = if input.mode == ToolbarMode::Compact {
                2
            } else {
                3
            };
            for i in 0..n {
                self.ctx.surf.fill_rounded_rect(
                    [
                        x + w * 0.23,
                        y + h / 2. + (i as f32 - (n - 1) as f32 / 2.) * 4. - 1.,
                        w * 0.54,
                        2.,
                    ],
                    1.,
                    ink,
                );
            }
        }
        for (cmd, icon) in [
            (Cmd::Print, Icon::Print),
            (Cmd::CommandPalette, Icon::Search),
            (Cmd::Save, Icon::Save),
            (Cmd::Redo, Icon::Redo),
            (Cmd::Undo, Icon::Undo),
            (Cmd::OpenFile, Icon::OpenFile),
        ] {
            if cmd == Cmd::Print && narrow {
                overflow.push(self.snapshot.entry(cmd));
                continue;
            }
            let commands = cmd == Cmd::CommandPalette;
            let full = width >= 144;
            let cols = if commands {
                if full {
                    15
                } else {
                    6
                }
            } else {
                size
            };
            let r = take_end(&mut row, cols);
            let ink = self.button(r, Hit::Qat(cmd), self.snapshot.checked(cmd));
            let [x, y, w, h] = self.pill(r);
            if commands {
                let d = (22. * self.scale()).min(w / 2.);
                self.icon([x + 2., y, d, h], icon, ink);
                let key = self.badge_width("F9");
                let badge = [x + w - key - 2., y + 1., key, h - 2.];
                self.ctx.surf.fill_rounded_rect(badge, 3., p.chrome_bar);
                if full {
                    self.text(
                        [x + d + 2., y, w - d - key - 4., h],
                        "Commands",
                        p.muted,
                        true,
                    );
                }
                self.badge_text(badge, "F9", p.ink_soft);
            } else {
                self.icon([x, y, w, h], icon, ink);
            }
        }
        let ctx = self.snapshot.context().tabs();
        for &tab in PRIMARY.iter().chain(ctx) {
            let active = tab == state.active_tab;
            let contextual = ctx.contains(&tab);
            let label = tab_label(tab, width < 120);
            let cols = self.columns(label) + if contextual { 3 } else { 2 };
            if (narrow && !matches!(tab, Tab::Home | Tab::Insert) && !active)
                || row.width < cols + 6
            {
                overflow.push(self.snapshot.entry(Cmd::SelectTab(tab)));
                continue;
            }
            let r = take(&mut row, cols);
            let hit = Hit::Tab(tab);
            let hot = self.hover == Some(&hit);
            if active {
                self.active.push(hit.clone());
            }
            self.hits.register(r.x, r.right(), hit);
            let mut b = self.pill(r);
            let (ink, bg) = match (contextual, active) {
                (true, true) => (p.chrome_bg, p.ctx_accent),
                (true, false) => (p.ctx_accent, p.ctx_soft),
                (false, true) => (
                    p.accent,
                    if hot {
                        p.accent_soft_hover
                    } else {
                        p.accent_soft
                    },
                ),
                _ => (p.ink_soft, if hot { p.btn_hover } else { p.chrome_bg }),
            };
            self.ctx.surf.fill_rounded_rect(b, 6., bg);
            if contextual {
                let dot = (12. * self.scale()).min(b[3]);
                self.ctx
                    .surf
                    .fill_circle(b[0] + dot * 0.65, b[1] + b[3] / 2., dot * 0.23, ink);
                b[0] += dot;
                b[2] -= dot;
            }
            self.text(b, label, ink, true);
        }
        if !state.expanded && !overflow.is_empty() {
            let r = take(&mut row, 4);
            let ink = self.button(r, Hit::Overflow, TriState::Off);
            self.icon(self.pill(r), Icon::More, ink);
        }
        self.title(row);
    }

    fn ribbon(
        &mut self,
        input: &TopChromeInput,
        overflow: &mut Vec<OverflowEntry>,
        mixed: &mut Vec<Hit>,
    ) {
        use Cmd::*;
        let mut row = self.hits.area;
        let width = row.width;
        let p = self.ctx.palette;
        let [x, y, w, h] = self.px(row);
        self.ctx.surf.fill_rect([x, y + h - 1., w, 1.], p.border);
        let tab = input.state.active_tab;
        let compact = tab == Tab::Home && input.mode == ToolbarMode::Compact;
        let s = self.snapshot;
        let mut controls = Vec::new();
        if compact {
            // Total widths include split arrows. The five groups occupy 29+16+12+16+14.
            let [style, font, size] = if width >= 99 { [10, 13, 6] } else { [6, 9, 5] };
            let groups: &[&[(Cmd, u16)]] = &[
                &[(StylePicker, style), (FontPicker, font), (FontSize, size)],
                &[(Bold, 4), (Italic, 4), (Underline, 5), (Strikethrough, 3)],
                &[(TextColor, 6), (Highlight, 6)],
                &[
                    (AlignLeft, 4),
                    (AlignCenter, 4),
                    (AlignRight, 4),
                    (Justify, 4),
                ],
                &[(LineSpacing, 5), (InsertTable, 6), (AddComment, 3)],
            ];
            let mut remaining = width.saturating_sub(8);
            for (i, group) in groups.iter().enumerate() {
                let need = group.iter().map(|t| t.1).sum::<u16>() + u16::from(i != 0);
                if remaining < need {
                    // Insert and Comment are compact shortcuts from other tabs.
                    overflow.extend(groups[4][1..].iter().map(|&(c, _)| s.entry(c)));
                    break;
                }
                remaining -= need;
                for (j, &(cmd, cols)) in group.iter().enumerate() {
                    controls.push((cmd, cols, i != 0 && j == 0));
                }
            }
            overflow.extend(
                tab_commands(tab)
                    .filter(|&c| !controls.iter().any(|t| t.0 == c))
                    .map(|c| s.entry(c)),
            );
        } else {
            let mut group = "";
            for cmd in tab_commands(tab) {
                let meta = s.meta(cmd);
                let cols = match cmd {
                    FontPicker => 13,
                    StylePicker => 10,
                    FontSize => 6,
                    _ => {
                        let body = if command_icon(cmd).is_some() {
                            4
                        } else {
                            self.columns(&button_label(s, cmd, width)) + 2
                        };
                        body + 2 * u16::from(meta.has_dropdown)
                    }
                };
                controls.push((cmd, cols, !group.is_empty() && group != meta.group));
                group = meta.group;
            }
        }
        let total = controls
            .iter()
            .map(|&(_, n, sep)| n + u16::from(sep))
            .sum::<u16>();
        let collapse = take_end(&mut row, 4);
        let ink = self.button(collapse, Hit::CollapseToggle, TriState::Off);
        self.icon(self.pill(collapse), Icon::ChevronUp, ink);
        if !overflow.is_empty() || total > row.width {
            let more = take_end(&mut row, 4);
            let ink = self.button(more, Hit::Overflow, TriState::Off);
            self.icon(self.pill(more), Icon::More, ink);
        }
        if compact {
            let margin = ((width.saturating_sub(total)) / 2).min(row.width.saturating_sub(total));
            take(&mut row, margin);
        }
        for (cmd, n, sep) in controls {
            if n + u16::from(sep) > row.width {
                overflow.push(s.entry(cmd));
                row.width = 0;
                continue;
            }
            if sep {
                self.gap(&mut row);
            }
            let mut r = take(&mut row, n);
            if matches!(cmd, StylePicker | FontPicker | FontSize) {
                // Both hit targets share one elevated picker surface.
                let pill = self.pill(r);
                self.ctx
                    .surf
                    .fill_rounded_rect(pill, 6., p.surface_elevated);
                self.ctx.surf.stroke_rounded_rect(pill, 6., 1., p.border);
            }
            let checked = s.checked(cmd);
            if checked == TriState::Mixed {
                mixed.push(Hit::Button(cmd));
            }
            if s.meta(cmd).has_dropdown {
                let arrow = take_end(&mut r, 2);
                let ink = self.button(arrow, Hit::SplitArrow(cmd), TriState::Off);
                self.icon(inset(self.pill(arrow), 1., 0.), Icon::ChevronDown, ink);
            }
            let ink = self.button(r, Hit::Button(cmd), checked);
            let mut b = self.pill(r);
            if let Some(icon) = command_icon(cmd) {
                if matches!(cmd, TextColor | Highlight) {
                    let color = if cmd == TextColor {
                        s.text_color
                            .as_deref()
                            .and_then(parse_hex_color)
                            .map_or(p.ink, |c| c.as_rgba())
                    } else {
                        HIGHLIGHTS
                            .iter()
                            .find(|(name, _)| Some(*name) == s.highlight.as_deref())
                            .unwrap_or(&HIGHLIGHTS[0])
                            .1
                    };
                    let sw = (14. * self.scale()).min(b[2]);
                    let sh = (3. * self.scale()).min(b[3] * 0.23);
                    self.ctx.surf.fill_rounded_rect(
                        [b[0] + (b[2] - sw) / 2., b[1] + b[3] - sh, sw, sh],
                        1.,
                        color,
                    );
                    b[3] -= sh;
                }
                self.icon(b, icon, ink);
            } else {
                self.text(inset(b, 2., 0.), &button_label(s, cmd, width), ink, true);
            }
        }
    }

    fn keytips(&mut self, state: &RibbonState, start: usize) {
        let Some(tips) = &state.keytips else {
            return;
        };
        let entries = &self.hits.hits.entries()[start..];
        let mut badges = Vec::new();
        for (r, hit) in entries {
            if matches!(hit, Hit::SplitArrow(_) | Hit::Title) {
                continue;
            }
            let Some(cmd) = hover_command(hit) else {
                continue;
            };
            let code = self.snapshot.meta(cmd).code;
            let choice = tips.choices().contains(&cmd);
            if cmd == tips.focused
                || choice
                || (!tips.prefix.is_empty()
                    && tips.choices().is_empty()
                    && code.starts_with(&tips.prefix))
            {
                badges.push((*r, cmd, if choice { tips.prefix.as_str() } else { code }));
            }
        }
        // A keyboard-only selection may currently be in overflow or on another tab.
        let hidden = !badges.iter().any(|b| b.1 == tips.focused);
        let anchor = entries
            .iter()
            .find(|(_, h)| *h == Hit::Overflow)
            .or_else(|| {
                entries
                    .iter()
                    .find(|(_, h)| *h == Hit::Tab(state.active_tab))
            });
        if let (true, Some((r, _))) = (hidden, anchor) {
            badges.retain(|b| b.0 != *r);
            badges.push((*r, tips.focused, self.snapshot.meta(tips.focused).code));
        }
        let p = self.ctx.palette;
        let size = self.font.badge;
        for (r, cmd, code) in badges {
            let [x, y, w, h] = self.px(r);
            if size <= 0. || h <= 0. {
                continue;
            }
            let bw = self.badge_width(code);
            let left = (x + (w - bw) / 2.)
                .min(self.ctx.surf.width() as f32 - bw)
                .max(0.)
                .round();
            let bh = (size * 1.35).min(h);
            let b = if r.height == 1 {
                // There is no room below the glyphs. Cover the label for this badge.
                let background = if r.y == self.origin.y {
                    p.chrome_bg
                } else {
                    p.chrome_bar
                };
                self.ctx.surf.fill_rect([x, y, w, h - 1.], background);
                [left, y + (h - bh) / 2., bw, bh]
            } else {
                [left, y + h - bh, bw, bh]
            };
            self.ctx.surf.fill_rounded_rect(b, 3., [22, 31, 48, 255]);
            if cmd == tips.focused {
                self.ctx
                    .surf
                    .stroke_rounded_rect(inset(b, 0.6, 0.6), 2.4, 1., p.accent);
            }
            self.badge_text(b, code, [255; 4]);
        }
    }
}

fn command_icon(cmd: Cmd) -> Option<Icon> {
    use Cmd::*;
    Some(match cmd {
        Bold => Icon::Bold,
        Italic => Icon::Italic,
        Underline => Icon::Underline,
        Strikethrough => Icon::Strike,
        TextColor => Icon::TextColor,
        Highlight => Icon::Highlight,
        AlignLeft => Icon::AlignLeft,
        AlignCenter => Icon::AlignCenter,
        AlignRight => Icon::AlignRight,
        Justify => Icon::Justify,
        LineSpacing => Icon::LineSpacing,
        InsertTable => Icon::Table,
        AddComment => Icon::AddComment,
        ZoomIn => Icon::Plus,
        ZoomOut => Icon::Minus,
        _ => return None,
    })
}

fn button_label(s: &RibbonSnapshot, cmd: Cmd, width: u16) -> String {
    match cmd {
        Cmd::FontPicker => s.font_name.clone(),
        Cmd::StylePicker => s.active_style.clone(),
        Cmd::FontSize => format!("{}", s.font_size_half_pt as f32 / 2.),
        Cmd::ZoomMenu => format!("{}%", s.zoom_pct),
        _ if width < 144 => s.meta(cmd).short_label.into(),
        _ => s.meta(cmd).label.into(),
    }
}

pub fn paint_top(
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<Hit>,
    input: TopChromeInput<'_>,
) -> TopPaintResult {
    paint_top_with(ctx, (&mut TextShapeCache::new(), 0), hits, input)
}

/// [`paint_top`] shaping its fixed labels once per `font_gen` in `shapes`.
pub fn paint_top_with(
    ctx: &mut DrawCtx<'_>,
    (shapes, font_gen): (&mut TextShapeCache, u64),
    hits: &mut HitMap<Hit>,
    input: TopChromeInput<'_>,
) -> TopPaintResult {
    let mut result = TopPaintResult::default();
    let start = hits.len();
    let area = input.layout.tab_bar;
    ctx.surf.clear(if input.layout.ribbon.is_empty() {
        ctx.palette.chrome_bg
    } else {
        ctx.palette.chrome_bar
    });
    let mut bar = Bar {
        ctx,
        shapes,
        font_gen,
        hits: PixelHitCollector { area, hits },
        snapshot: input.snapshot,
        hover: input.hover,
        origin: area,
        cell: input.cell,
        safe: input.safe_height as f32,
        font: BarFonts::new(input.cell, input.safe_height),
        labels: &mut result.visible_labels,
        active: &mut result.active,
    };
    bar.tabs(&input, &mut result.overflow);
    if input.state.expanded && !input.layout.ribbon.is_empty() {
        bar.hits.area = input.layout.ribbon;
        bar.ribbon(&input, &mut result.overflow, &mut result.mixed);
    }
    bar.keytips(input.state, start);
    if let Some(notice) = &input.snapshot.banner {
        bar.banner(input.layout.banner, notice);
    }
    result
}

/// Map click and drag columns to the same endpoints used when painting the thumb.
pub fn zoom_at(track: Rect, column: u16) -> u16 {
    let span = u32::from(track.width.saturating_sub(1).max(1));
    let offset = u32::from(column.saturating_sub(track.x)).min(span);
    50 + ((150 * offset + span / 2) / span) as u16
}

impl Bar<'_, '_> {
    fn slider(&mut self, r: Rect) {
        let p = self.ctx.palette;
        let [x, y, w, h] = self.px(r);
        let cw = self.cell.0 as f32;
        let start = x + cw / 2.;
        let cy = y + h / 2.;
        let span = w - cw;
        let offset = span * (self.snapshot.zoom_pct.clamp(50, 200) - 50) as f32 / 150.;
        let radius = (5. * self.scale()).min(h / 2. - 1.).min(cw / 2.);
        self.ctx
            .surf
            .fill_rounded_rect([start, cy - 1.5, span, 3.], 1.5, p.border_strong);
        self.ctx
            .surf
            .fill_rounded_rect([start, cy - 1.5, offset, 3.], 1.5, p.accent);
        self.ctx
            .surf
            .fill_circle(start + offset, cy, radius, p.accent);
        self.ctx
            .surf
            .fill_circle(start + offset, cy, radius * 0.55, p.surface_elevated);
    }

    /// A notice across the row `r`.
    fn banner(&mut self, r: Rect, notice: &str) {
        let (b, p) = (self.px(r), self.ctx.palette);
        if r.is_empty() {
            return;
        }
        self.font = BarFonts::new(self.cell, b[3] as u32);
        self.ctx.surf.fill_rect(b, p.accent_soft);
        self.ctx.surf.fill_rect([b[0], b[1], 3., b[3]], p.dirty_dot);
        self.text(inset(b, 8., 0.), notice, p.ink, false);
    }

    fn status_button(&mut self, r: Rect, control: S, label: &str) {
        if r.is_empty() {
            return;
        }
        let hit = Hit::Status(control);
        let checked = hover_command(&hit).map_or(TriState::Off, |cmd| self.snapshot.checked(cmd));
        let ink = self.button(r, hit, checked);
        let mut b = self.pill(r);
        match control {
            S::ZoomOut => return self.icon(b, Icon::Minus, ink),
            S::ZoomIn => return self.icon(b, Icon::Plus, ink),
            S::ZoomSlider => return self.slider(r),
            S::MarkupMenu | S::ZoomMenu => {
                let d = (12. * self.scale()).min(b[2] / 3.);
                b[2] -= d;
                self.icon([b[0] + b[2], b[1], d, b[3]], Icon::ChevronDown, ink);
            }
            S::TrackToggle => {
                let d = (12. * self.scale()).min(b[2] / 3.);
                self.ctx.surf.fill_circle(
                    b[0] + d * 0.65,
                    b[1] + b[3] / 2.,
                    d * 0.24,
                    if self.snapshot.track_session {
                        ink
                    } else {
                        self.ctx.palette.subtle
                    },
                );
                b[0] += d;
                b[2] -= d;
            }
            _ => {}
        }
        self.text(b, label, ink, true);
    }

    fn status(&mut self, alert: Option<&str>) -> Option<Rect> {
        let s = self.snapshot;
        let p = self.ctx.palette;
        let mut row = self.hits.area;
        let wide = row.width >= 120;
        let stats = row.width >= 100;
        let slider = if row.width >= 144 { 16 } else { 0 };
        let markup = match s.markup {
            MarkupView::Simple => "Simple",
            MarkupView::All => "All",
            MarkupView::NoMarkup => "Final",
            MarkupView::Original => "Original",
        };
        let markup = if wide {
            format!("{markup} Markup")
        } else {
            markup.to_owned()
        };
        let zoom = format!("{}%", s.zoom_pct);
        let right = [
            (S::MarkupMenu, if wide { 16 } else { 10 }, markup.as_str()),
            (
                S::TrackToggle,
                if wide { 15 } else { 8 },
                if wide { "Track Changes" } else { "Track" },
            ),
            (S::HangulToggle, 4, if s.hangul { "한" } else { "EN" }),
            (S::ViewPaginated, 5, "Page"),
            (S::ViewContinuous, 5, "Web"),
            (S::ZoomOut, 3, ""),
            (S::ZoomSlider, slider, ""),
            (S::ZoomMenu, 7, &zoom),
            (S::ZoomIn, 3, ""),
            (S::FitWidth, 4, "Fit"),
        ];
        let mut controls = take_end(&mut row, right.iter().map(|item| item.1).sum::<u16>() + 2);
        // Let a notice take the hint slot first, then stats, page and finally the whole bar.
        let reserve = alert.map_or(0, |message| self.columns(message).saturating_add(3));
        let page = format!("Page {} / {}", s.page_cur, s.page_total);
        let page_cols = self.columns(&page) + 2;
        if reserve.saturating_add(page_cols) <= row.width || alert.is_none() {
            self.status_button(take(&mut row, page_cols), S::PageJump, &page);
            if stats {
                let counts = format!("{} words · {} chars", s.words, s.chars);
                let cols = self.columns(&counts) + 2;
                if reserve.saturating_add(cols + 2) <= row.width || alert.is_none() {
                    self.gap(&mut row);
                    self.status_button(take(&mut row, cols), S::Stats, &counts);
                    self.gap(&mut row);
                }
            }
        }
        if let Some(message) = alert {
            if reserve > row.width {
                row = self.hits.area;
                controls.width = 0;
            }
            let b = self.pill(row);
            self.ctx.surf.fill_rounded_rect(b, 5., p.accent_soft);
            self.ctx
                .surf
                .fill_rect([b[0] + 2., b[1], 3., b[3]], p.dirty_dot);
            self.text(inset(b, 8., 0.), message, p.ink, false);
        } else if stats {
            let hint = match self.hover {
                Some(Hit::ToolbarModeToggle) => "Compact Toolbar".into(),
                Some(hit) if let Some(cmd) = hover_command(hit) => {
                    let m = s.meta(cmd);
                    if m.shortcut.is_empty() {
                        m.label.into()
                    } else {
                        format!("{} · {}", m.label, m.shortcut)
                    }
                }
                _ => "Ready".into(),
            };
            self.text(inset(self.px(row), 4., 0.), &hint, p.muted, false);
        }
        let mut track = None;
        for (control, cols, label) in right {
            if controls.is_empty() {
                break;
            }
            if matches!(control, S::ViewPaginated | S::ZoomOut) {
                self.gap(&mut controls);
            }
            if control == S::ViewPaginated {
                let seg = Rect {
                    width: 10.min(controls.width),
                    ..controls
                };
                self.ctx
                    .surf
                    .fill_rounded_rect(self.pill(seg), 6., p.btn_hover);
            }
            let r = take(&mut controls, cols);
            if control == S::ZoomSlider && !r.is_empty() {
                track = Some(r);
            }
            self.status_button(r, control, label);
        }
        track
    }

    fn prompt(&mut self, prompt: StatusPrompt) -> (Rect, Option<(u16, u16)>) {
        let p = self.ctx.palette;
        let mut row = self.hits.area;
        let b = self.pill(row);
        self.ctx.surf.fill_rounded_rect(b, 5., p.surface_elevated);
        self.ctx.surf.stroke_rounded_rect(b, 5., 1., p.accent);
        let cols = self.columns(prompt.label).saturating_add(2);
        let label = take(&mut row, cols.min(self.hits.area.width / 2));
        self.text(self.px(label), prompt.label, p.accent, true);
        take_end(&mut row, 1);
        let surf = &mut self.ctx.surf;
        if self.safe < surf.height() as f32 {
            surf.set_tail_bands(vec![(
                0,
                surf.width() as i32,
                self.safe as i32,
                surf.height() as i32,
            )]);
        }
        let cursor = self.ctx.input_strip(
            prompt.editor,
            prompt.text,
            row,
            self.origin,
            self.cell,
            true,
        );
        let prefix = &prompt.text[..prompt.text.floor_char_boundary(prompt.editor.caret)];
        let skip = prefix
            .width()
            .saturating_sub(row.width.saturating_sub(1) as usize);
        let tail = &prompt.text[visual_col_to_byte_offset(prefix, skip as u16)..];
        self.labels
            .push(tail[..visual_col_to_byte_offset(tail, row.width)].into());
        (row, cursor)
    }
}

pub fn paint_status(
    ctx: &mut DrawCtx<'_>,
    hits: &mut HitMap<Hit>,
    input: StatusBarInput<'_>,
) -> StatusPaintResult {
    paint_status_with(ctx, (&mut TextShapeCache::new(), 0), hits, input)
}

/// [`paint_status`] shaping its fixed labels once per `font_gen` in `shapes`.
pub fn paint_status_with(
    ctx: &mut DrawCtx<'_>,
    (shapes, font_gen): (&mut TextShapeCache, u64),
    hits: &mut HitMap<Hit>,
    input: StatusBarInput<'_>,
) -> StatusPaintResult {
    let mut result = StatusPaintResult::default();
    let area = input.area;
    ctx.surf.clear(ctx.palette.chrome_bg);
    ctx.surf
        .fill_rect([0., 0., ctx.surf.width() as f32, 1.], ctx.palette.hairline);
    let mut bar = Bar {
        ctx,
        shapes,
        font_gen,
        hits: PixelHitCollector { area, hits },
        snapshot: input.snapshot,
        hover: input.hover,
        origin: area,
        cell: input.cell,
        safe: input.safe_height as f32,
        font: BarFonts::new(input.cell, input.safe_height),
        labels: &mut result.visible_labels,
        active: &mut result.active,
    };
    if let Some(prompt) = input.prompt {
        let (field, cursor) = bar.prompt(prompt);
        result.prompt_rect = Some(field);
        result.prompt_cursor = cursor;
    } else {
        result.zoom_slider_rect =
            bar.status(input.alert.or(input.snapshot.status_notice.as_deref()));
    }
    result
}

#[test]
fn bar_fonts_and_keytips_keep_their_size_on_narrow_hits() {
    use super::pixel_ui::{PixelSurface, StudioPalette};
    use cosmic_text::{FontSystem, SwashCache};
    use crossterm::event::{KeyCode, KeyEvent};

    let snapshot = RibbonSnapshot::default();
    let mut state = RibbonState::default();
    state.handle_keytip(KeyEvent::from(KeyCode::F(12)), &snapshot);
    let mut fonts = FontSystem::new();
    for (cell, primary, badge) in [((10, 20), 16., 12.), ((15, 30), 24., 18.)] {
        let area = Rect::new(0, 0, 8, 2);
        let mut pixels = vec![[0; 4]; 120 * 60];
        let mut surf = PixelSurface::new(pixels.as_flattened_mut(), 120, 60);
        let mut ctx = DrawCtx {
            surf: &mut surf,
            palette: &StudioPalette::LIGHT,
            fonts: &mut fonts,
            swash: &mut SwashCache::new(),
        };
        let mut hits = HitMap::new();
        hits.push(Rect::new(3, 1, 1, 1), Hit::Tab(Tab::Home));
        let safe = if cell.1 == 20 { 36 } else { 60 };
        let mut bar = Bar {
            ctx: &mut ctx,
            shapes: &mut TextShapeCache::new(),
            font_gen: 0,
            hits: PixelHitCollector {
                area,
                hits: &mut hits,
            },
            snapshot: &snapshot,
            hover: None,
            origin: area,
            cell,
            safe: safe as f32,
            font: BarFonts::new(cell, safe),
            labels: &mut vec![],
            active: &mut vec![],
        };
        for row in area.rows() {
            bar.text(bar.px(row), "A", [255; 4], false);
        }
        let width = bar.measure_px("Q02", badge);
        bar.keytips(&state, 0);
        let sizes = ctx
            .swash
            .image_cache
            .keys()
            .map(|k| f32::from_bits(k.font_size_bits))
            .collect::<Vec<_>>();
        assert!(sizes.contains(&primary) && sizes.contains(&badge));
        assert!(sizes.iter().all(|px| [primary, badge].contains(px)));
        let xs = pixels
            .iter()
            .enumerate()
            .filter(|(_, c)| **c == [22, 31, 48, 255])
            .map(|(i, _)| i % 120);
        assert!((xs.clone().max().unwrap() - xs.min().unwrap()) as f32 >= width);
        assert!(
            pixels[safe as usize * 120..].iter().all(|c| *c == [0; 4]),
            "cell={cell:?} safe={safe} width={width} bad={:?}",
            pixels[safe as usize * 120..]
                .iter()
                .enumerate()
                .filter(|(_, c)| **c != [0; 4])
                .take(8)
                .map(|(i, c)| (i % 120, safe as usize + i / 120, *c))
                .collect::<Vec<_>>()
        );
    }
    assert_eq!(BarFonts::new((10, 20), 18).primary, 15.);
}
