//! Pixel overlays. Plan in absolute cells, then paint into a surface rooted at
//! `origin` (including shadow padding). Hits and cursors stay absolute.
use super::{
    chrome_contract::{ChromeHit, RibbonCommand},
    dialog::Editor,
    picker::{palette_matches, PalettePicker},
    pixel_icons::{draw_icon, IconId},
    pixel_ui::{cell_pixels, ui_font_px, DrawCtx, PixelOverlayRect, PxRect, Rgba, UiFontRole},
    popover::{
        row, take, Action, FindBar, FontTarget, Popover, PopoverChoice as Pick, PopoverKind,
        PopoverKind::*, SelectionMiniBar, Tile,
    },
};
pub use bitefoundry_pixel_ui::widgets::ContextMenuPaintResult;
use bitefoundry_pixel_ui::widgets::{ContextMenu, Toast};
use bitefoundry_pixel_ui::TextShapeCache;
use bitefoundry_tui_chrome::{ContextMenuState, ToastLevel};
use bitefoundry_tui_mouse::HitMap;
use cosmic_text::{Attrs, Family, Weight};
use ratatui::{layout::Rect, style::Color};
use unicode_width::UnicodeWidthStr;

type Cell = (u16, u16);

pub struct PopoverPaintResult {
    pub rect: Rect,
    pub cursor: Option<Cell>,
    pub visible_labels: Vec<String>,
}

pub struct FindBarPaintResult {
    pub rect: Rect,
    pub cursor: Option<Cell>,
}

pub struct CommandPalettePaintResult {
    pub card_rect: Rect,
    /// Indices in palette_matches(query), before viewport scrolling.
    pub item_hits: Vec<(Rect, usize)>,
    pub cursor: Cell,
    pub visible_labels: Vec<String>,
}

impl CommandPalettePaintResult {
    pub fn dismisses(&self, x: u16, y: u16) -> bool {
        !self.card_rect.contains((x, y).into())
    }
}

fn scale(cell: Cell) -> f32 {
    f32::from(cell.1) / 18.
}

fn columns(dp: f32, cell: Cell) -> u16 {
    (dp * scale(cell) / f32::from(cell.0)).ceil() as u16
}

fn inset([x, y, w, h]: PxRect, pad: f32) -> PxRect {
    [x + pad, y + pad, w - pad * 2., h - pad * 2.]
}

fn inner(mut r: Rect) -> Rect {
    if r.width > 2 {
        r.x += 1;
        r.width -= 2;
    }
    r
}

// Shared cumulative boundaries keep adjacent controls disjoint even at odd widths.
fn segment(r: Rect, i: usize, n: usize) -> Rect {
    let edge = |j: usize| r.x + (usize::from(r.width) * j / n) as u16;
    let x = edge(i);
    Rect::new(x, r.y, edge(i + 1) - x, r.height)
}

struct Painter<'a, 'b> {
    ctx: &'a mut DrawCtx<'b>,
    /// Fixed labels are shaped once per font generation when the caller keeps a cache.
    shapes: Option<(&'a mut TextShapeCache, u64)>,
    origin: Rect,
    cell: Cell,
    primary: f32,
    secondary: f32,
}

impl<'a, 'b> Painter<'a, 'b> {
    fn new(ctx: &'a mut DrawCtx<'b>, origin: Rect, cell: Cell) -> Self {
        // DrawCtx adjusts the baseline and clip for tail bands, including input_strip.
        let px = |role| ui_font_px(cell, role, cell.1.into()) as f32;
        Self {
            ctx,
            shapes: None,
            origin,
            cell,
            primary: px(UiFontRole::Primary),
            secondary: px(UiFontRole::Secondary),
        }
    }

    fn px(&self, r: Rect) -> PxRect {
        cell_pixels(r, self.origin, self.cell)
    }

    fn dp(&self, size: f32) -> f32 {
        size * scale(self.cell)
    }

    fn card(&mut self, r: Rect, radius: f32, bg: Rgba) {
        if r.is_empty() {
            return;
        }
        let b = inset(self.px(r), 0.5);
        let radius = self.dp(radius);
        self.ctx.surf.shadow(b, radius);
        self.ctx.surf.fill_rounded_rect(b, radius, bg);
        self.ctx
            .surf
            .stroke_rounded_rect(b, radius, 1., self.ctx.palette.popover_border);
    }

    fn fill(&mut self, r: Rect, color: Rgba) {
        self.ctx
            .surf
            .fill_rounded_rect(inset(self.px(r), 1.), self.dp(5.), color);
    }

    fn draw(&mut self, text: &str, rect: PxRect, px: f32, color: Rgba, attrs: Attrs) {
        match &mut self.shapes {
            Some((c, gen)) => self
                .ctx
                .draw_text_cached(c, *gen, text, rect, px, color, attrs),
            None => self.ctx.draw_text(text, rect, px, color, attrs),
        }
    }

    fn measure(&mut self, text: &str, px: f32) -> f32 {
        match &mut self.shapes {
            Some((c, gen)) => self
                .ctx
                .measure_text_cached(c, *gen, text, px, Attrs::new()),
            None => self.ctx.measure_text(text, px, Attrs::new()),
        }
    }

    fn text(&mut self, r: Rect, text: &str, color: Rgba) {
        self.draw(text, self.px(r), self.primary, color, Attrs::new());
    }

    fn title(&mut self, r: Rect, text: &str) {
        self.draw(
            text,
            self.px(r),
            self.primary,
            self.ctx.palette.ink_soft,
            Attrs::new().weight(Weight::BOLD),
        );
    }

    fn center(&mut self, r: Rect, text: &str, color: Rgba) {
        let [x, y, w, h] = self.px(r);
        let size = self.secondary;
        let dx = ((w - self.measure(text, size)) / 2.).max(0.);
        self.draw(text, [x + dx, y, w - dx, h], size, color, Attrs::new());
    }

    fn button(&mut self, r: Rect, label: &str, active: bool) {
        let p = self.ctx.palette;
        self.fill(
            r,
            if active {
                p.accent_soft_hover
            } else {
                p.chrome_bar
            },
        );
        self.center(r, label, if active { p.accent } else { p.ink_soft });
    }

    fn icon(&mut self, r: Rect, id: IconId, color: Rgba) {
        let [x, y, w, h] = self.px(r);
        let size = self.dp(16.).min(w - 2.).min(h - 2.);
        if size > 0. {
            draw_icon(
                self.ctx.surf,
                id,
                x + (w - size) / 2.,
                y + (h - size) / 2.,
                size,
                color,
            );
        }
    }

    fn input(&mut self, r: Rect, editor: &mut Editor, text: &str, active: bool, placeholder: &str) {
        let p = self.ctx.palette;
        self.fill(r, p.chrome_bar);
        if active {
            self.ctx
                .surf
                .stroke_rounded_rect(inset(self.px(r), 0.5), self.dp(4.), 1., p.accent);
        }
        if text.is_empty() {
            self.text(r, placeholder, p.muted);
        }
        self.ctx
            .input_strip(editor, text, r, self.origin, self.cell, active);
    }

    fn menu_row(
        &mut self,
        mut r: Rect,
        label: &str,
        shortcut: &str,
        enabled: bool,
        selected: bool,
    ) {
        let p = self.ctx.palette;
        if enabled && selected {
            self.fill(r, p.accent_soft);
        }
        let fg = if !enabled {
            p.subtle
        } else if selected {
            p.accent
        } else {
            p.ink
        };
        if !shortcut.is_empty() {
            let w = (shortcut.width() as u16 + 1).min(r.width / 2);
            let left = r.width - w;
            let name = take(&mut r, left);
            self.fill(r, p.chrome_bar);
            self.center(r, shortcut, if enabled { p.muted } else { p.subtle });
            r = name;
        }
        self.text(r, label, fg);
    }

    fn rule(&mut self, r: Rect) {
        let [x, y, w, _] = self.px(r);
        self.ctx
            .surf
            .fill_rect([x, y, w, 1.], self.ctx.palette.hairline);
    }
}

fn bands(kind: &PopoverKind) -> (u16, u16) {
    match kind {
        Font { target, .. } => (3, u16::from(*target == FontTarget::EastAsia)),
        Styles { .. } => (3, 1),
        TableGrid { .. } | FontSize { .. } | ColorSwatch { .. } | ZoomMenu { .. } => (1, 1),
        _ => (1, 0),
    }
}

pub fn plan_popover_rect(area: Rect, cell: Cell, popover: &Popover) -> Rect {
    let kind = &popover.kind;
    let width = match kind {
        TableGrid { .. } if area.width < 100 || area.height < 18 => 22,
        TableGrid { .. } => columns(197., cell).clamp(20, 30) + 2,
        Font { .. } | Menu { .. } => 50,
        Styles { .. } | ListGallery { .. } | ColorSwatch { .. } => 38,
        FontSize { .. } | ZoomMenu { .. } | HighlightSwatch { .. } => 24,
        _ => 32,
    };
    let (top, bottom) = bands(kind);
    let anchor = popover.anchor;
    let space = area
        .bottom()
        .saturating_sub(anchor.bottom())
        .max(anchor.y.saturating_sub(area.y));
    // Keep the trigger clear when scrolling can make room. Never truncate the grid.
    let height = if matches!(kind, TableGrid { .. }) {
        10
    } else {
        let rows = kind.tiles().len().div_ceil(kind.columns()).max(1);
        let desired = rows * 2 + usize::from(top + bottom);
        desired.min(usize::from(space.max(top + bottom + 2))) as u16
    };
    PixelOverlayRect::place(area, anchor, width, height).rect
}

fn heading(kind: &PopoverKind, selected: Option<&Tile>) -> String {
    match kind {
        Menu { title, .. } | SimpleChoices { title, .. } => title.clone(),
        Font {
            current, installed, ..
        } => match current {
            Some(name) if !installed.contains(name) => format!("Font  {name} (unavailable)"),
            Some(name) => format!("Font  {name}"),
            None => "Font".into(),
        },
        Styles { .. } => "Styles".into(),
        FontSize {
            current_half_pt, ..
        } => current_half_pt.map_or_else(
            || "Font size".into(),
            |n| format!("Font size  {} pt", f32::from(n) / 2.),
        ),
        ZoomMenu { current_pct, .. } => format!("Zoom  {current_pct}%"),
        ColorSwatch { target, .. } => {
            format!("{target:?}  {}", selected.map_or("", |t| t.label.as_str()))
        }
        HighlightSwatch { .. } => "Highlight".into(),
        UnderlineStyle { .. } => "Underline".into(),
        ListGallery { .. } => "Lists".into(),
        MarkupMenu { .. } => "Markup".into(),
        TableGrid {
            hover_cols,
            hover_rows,
            ..
        } => format!("{hover_cols} × {hover_rows} Table"),
    }
}

impl Painter<'_, '_> {
    fn popover_input(
        &mut self,
        r: Rect,
        pop: &mut Popover,
        hits: &mut HitMap<Action>,
        second: bool,
        hint: &str,
    ) {
        let (custom, field) = pop.input_mode();
        let active = matches!(pop.kind, Font { .. } | Styles { .. }) || (custom && field == second);
        if let Some(text) = pop.kind.input(second) {
            self.input(r, &mut pop.editor, text, active, hint);
            hits.push(r, Action::Input(second));
        }
    }

    fn controls(
        &mut self,
        r: Rect,
        pop: &mut Popover,
        hits: &mut HitMap<Action>,
        labels: &mut Vec<String>,
    ) {
        let p = self.ctx.palette;
        let (top, bottom) = bands(&pop.kind);
        let mut header = row(r, r.y);
        let w = header.width.saturating_sub(2);
        let title = take(&mut header, w);
        self.title(title, &labels[0]);
        self.icon(header, IconId::Close, p.muted);
        hits.push(header, Action::Close);
        if top == 3 && r.height >= 3 {
            let mut search = row(r, r.y + 1);
            self.icon(take(&mut search, 3), IconId::Search, p.muted);
            self.popover_input(search, pop, hits, false, "Search…");
            let (tabs, active): (&[&str], usize) = match pop.kind {
                Font { target, .. } => (&["Latin", "East Asia", "Both"], target as usize),
                Styles { tab, .. } => (&["Paragraph", "Character"], tab as usize),
                _ => unreachable!(),
            };
            for (i, &name) in tabs.iter().enumerate() {
                let tab = segment(row(r, r.y + 2), i, tabs.len());
                self.button(tab, name, i == active);
                hits.push(tab, Action::Tab(i));
                labels.push(name.into());
            }
        }
        if bottom == 0 || r.height <= top {
            return;
        }
        let mut line = row(r, r.bottom() - 1);
        let mut button = |this: &mut Self, r, text: &str, action, hits: &mut HitMap<Action>| {
            this.button(r, text, action == Action::Apply);
            hits.push(r, action);
            labels.push(text.into());
        };
        match pop.kind {
            Font { .. } => button(self, line, "Clear EA", Action::Clear, hits),
            Styles { .. } => {
                for (i, (label, action)) in [
                    ("+ New", Action::New),
                    ("Edit", Action::Edit),
                    ("Defaults", Action::Defaults),
                ]
                .into_iter()
                .enumerate()
                {
                    button(self, segment(line, i, 3), label, action, hits);
                }
            }
            TableGrid { .. } => {
                let w = line.width.saturating_sub(6) / 2;
                for (name, second) in [("Cols", false), ("Rows", true)] {
                    let mut part = take(&mut line, w);
                    self.center(take(&mut part, 4), name, p.muted);
                    self.popover_input(part, pop, hits, second, "");
                }
                button(self, line, "Insert", Action::Apply, hits);
            }
            _ => {
                let hint = match pop.kind {
                    ColorSwatch { .. } => {
                        button(self, take(&mut line, 6), "Auto", Action::Auto, hits);
                        button(self, take(&mut line, 6), "Clear", Action::Clear, hits);
                        "#RRGGBB"
                    }
                    ZoomMenu { .. } => "Custom %",
                    _ => "Custom pt",
                };
                let w = line.width.saturating_sub(6);
                self.popover_input(take(&mut line, w), pop, hits, false, hint);
                button(self, line, "Apply", Action::Apply, hits);
            }
        }
    }

    fn table_square(&mut self, r: Rect, lit: bool) {
        let p = self.ctx.palette;
        let [x, y, w, h] = self.px(r);
        let side = (w.min(h) - 2.).min(if r.width <= 2 { 14. } else { self.dp(16.) });
        let rect = [x + (w - side) / 2., y + (h - side) / 2., side, side];
        self.ctx.surf.fill_rounded_rect(
            rect,
            2.5,
            if lit {
                p.accent_soft
            } else {
                p.surface_elevated
            },
        );
        self.ctx.surf.stroke_rounded_rect(
            rect,
            2.5,
            1.,
            if lit { p.accent } else { p.border_strong },
        );
    }

    fn underline(&mut self, r: Rect, pattern: &str) {
        let p = self.ctx.palette;
        let [x, y, w, h] = self.px(r);
        let y = y + h * 0.7;
        let mut line = |x, y, w, height| self.ctx.surf.fill_rect([x, y, w, height], p.ink);
        match pattern {
            "none" => (),
            "double" => {
                line(x, y - 2., w, 1.);
                line(x, y + 1., w, 1.);
            }
            "wave" => {
                let mut a = x;
                let mut dy = 1.5;
                while a + 3. <= x + w {
                    self.ctx
                        .surf
                        .draw_line([a, y - dy], [a + 3., y + dy], 1.3, p.ink);
                    dy = -dy;
                    a += 3.;
                }
            }
            "dotted" | "dash" | "words" => {
                let length = match pattern {
                    "dotted" => 1.5,
                    "words" => w * 0.4,
                    _ => 6.,
                };
                let mut a = x;
                while a < x + w {
                    line(a, y, length.min(x + w - a), 1.5);
                    a += length + if pattern == "words" { w * 0.2 } else { 3. };
                }
            }
            _ => line(x, y, w, if pattern == "thick" { 3. } else { 1. }),
        }
    }

    fn tile(
        &mut self,
        mut r: Rect,
        t: &Tile,
        kind: &PopoverKind,
        i: usize,
        start: usize,
        selected: bool,
    ) {
        let p = self.ctx.palette;
        if let Menu { entries, .. } = kind {
            let e = &entries[i];
            let group = take(&mut r, 12);
            if i == start || e.group != entries[i - 1].group {
                self.rule(group.union(r));
                self.draw(
                    e.group,
                    self.px(group),
                    self.secondary,
                    p.muted,
                    Attrs::new().weight(Weight::BOLD),
                );
            }
            if t.active {
                self.icon(take(&mut r, 2), IconId::Check, p.accent);
            }
            if e.has_dropdown {
                let width = r.width.saturating_sub(2);
                let name = take(&mut r, width);
                self.icon(r, IconId::ChevronDown, p.muted);
                r = name;
            }
            self.menu_row(
                r,
                &e.label,
                e.shortcut.as_deref().unwrap_or_default(),
                t.enabled,
                selected,
            );
            return;
        }
        if selected {
            self.fill(r, p.accent_soft);
        }
        if let Some(Color::Rgb(red, green, blue)) = t.color {
            let [x, y, w, h] = self.px(r);
            let radius = (w.min(h) / 2. - 3.).min(self.dp(10.));
            let (cx, cy) = (x + w / 2., y + h / 2.);
            let border = if t.active { p.accent } else { p.border_strong };
            self.ctx
                .surf
                .fill_circle(cx, cy, radius + if t.active { 3. } else { 1. }, border);
            if t.active {
                self.ctx
                    .surf
                    .fill_circle(cx, cy, radius + 1., p.surface_elevated);
            }
            self.ctx
                .surf
                .fill_circle(cx, cy, radius, [red, green, blue, 255]);
            return;
        }
        let fg = if selected || t.active {
            p.accent
        } else {
            p.ink
        };
        if matches!(kind, ListGallery { .. } | HighlightSwatch { .. }) {
            self.ctx.surf.stroke_rounded_rect(
                inset(self.px(r), 1.5),
                self.dp(5.),
                1.,
                if t.active { p.accent } else { p.border },
            );
            if let Pick::List(Some(_)) = t.pick {
                let preview = take(&mut r, 5);
                self.center(preview, &t.label, fg);
                let [x, y, w, h] = self.px(r);
                for n in [0.3, 0.5, 0.7] {
                    self.ctx
                        .surf
                        .fill_rect([x, y + h * n, w - 4., 1.], p.subtle);
                }
            } else {
                self.center(r, t.label.trim_matches(['[', ']']), fg);
            }
            return;
        }
        let check = take(&mut r, 3);
        if t.active {
            self.icon(check, IconId::Check, p.accent);
        }
        match &t.pick {
            Pick::Font {
                family: Some(name), ..
            } => {
                let group = take(&mut r, 9);
                self.center(
                    group,
                    t.label.split_whitespace().next().unwrap_or_default(),
                    p.muted,
                );
                self.draw(
                    &format!("가나다 Aa 09   {name}"),
                    self.px(r),
                    self.primary,
                    fg,
                    Attrs::new().family(Family::Name(name)),
                );
            }
            Pick::Style(style) => {
                let weight = if style.heading_level.is_some() {
                    Weight::BOLD
                } else {
                    Weight::NORMAL
                };
                self.draw(
                    &t.label,
                    self.px(r),
                    self.primary,
                    fg,
                    Attrs::new().weight(weight),
                );
            }
            Pick::Underline(pattern) => {
                self.text(take(&mut r, 10), pattern, fg);
                self.underline(inner(r), pattern);
            }
            _ => self.text(r, &t.label, fg),
        }
    }
}

pub fn paint_pixel_popover(
    ctx: &mut DrawCtx<'_>,
    origin: Rect,
    cell: Cell,
    rect: Rect,
    pop: &mut Popover,
    canvas_hits: &mut HitMap<ChromeHit>,
) -> PopoverPaintResult {
    paint_pixel_popover_with(ctx, None, origin, cell, rect, pop, canvas_hits)
}

/// [`paint_pixel_popover`] shaping its fixed labels once per `font_gen` in `shapes`.
pub fn paint_pixel_popover_with(
    ctx: &mut DrawCtx<'_>,
    shapes: Option<(&mut TextShapeCache, u64)>,
    origin: Rect,
    cell: Cell,
    rect: Rect,
    pop: &mut Popover,
    canvas_hits: &mut HitMap<ChromeHit>,
) -> PopoverPaintResult {
    let p = ctx.palette;
    let mut painter = Painter::new(ctx, origin, cell);
    painter.shapes = shapes;
    painter.card(rect, 10., p.popover_bg);
    let mut hits = HitMap::new();
    pop.editor.cursor = None;
    let (tiles, selected) = pop.tiles_and_selection();
    let mut visible_labels = vec![pop
        .error
        .map_or_else(|| heading(&pop.kind, tiles.get(selected)), String::from)];
    let r = inner(rect);
    painter.controls(r, pop, &mut hits, &mut visible_labels);
    let (top, bottom) = bands(&pop.kind);
    let table = matches!(pop.kind, TableGrid { .. });
    let lanes = pop.kind.columns();
    let count = if table { 80 } else { tiles.len() };
    let rows = count.div_ceil(lanes);
    let available = r.height.saturating_sub(top + bottom);
    let pitch = if table || available < 2 { 1 } else { 2 };
    let visible = usize::from(available / pitch);
    let start = pop.scroll_start(selected, rows, visible);
    if count == 0 && visible > 0 {
        painter.center(row(r, r.y + top), "No matches", p.muted);
    }
    for i in start..count.min(start + visible * lanes) {
        let y = r.y + top + ((i - start) / lanes) as u16 * pitch;
        let tile = segment(Rect::new(r.x, y, r.width, pitch), i % lanes, lanes);
        if let Some(item) = tiles.get(i) {
            painter.tile(tile, item, &pop.kind, i, start, i == selected);
            visible_labels.push(item.label.clone());
        } else {
            painter.table_square(
                tile,
                i % lanes <= selected % lanes && i / lanes <= selected / lanes,
            );
        }
        hits.push(tile, Action::Item(i));
        canvas_hits.push(tile, ChromeHit::PopoverItem(i));
    }
    pop.set_pixel_layout(rect, hits);
    PopoverPaintResult {
        rect,
        cursor: pop.editor.cursor,
        visible_labels,
    }
}

pub fn plan_minibar_rect(area: Rect, mini: &SelectionMiniBar, overlays: &[Rect]) -> Rect {
    mini.placement(area, 42, if area.height < 18 { 1 } else { 2 }, overlays)
}

pub fn paint_pixel_minibar(
    ctx: &mut DrawCtx<'_>,
    origin: Rect,
    cell: Cell,
    rect: Rect,
    hits: &mut HitMap<ChromeHit>,
) -> Rect {
    use RibbonCommand::*;
    if rect.is_empty() {
        return rect;
    }
    let p = ctx.palette;
    let mut painter = Painter::new(ctx, origin, cell);
    painter.card(rect, 9., p.popover_bg);
    let mut line = inner(rect);
    for (cmd, id) in [
        (Bold, IconId::Bold),
        (Italic, IconId::Italic),
        (UnderlineStyle, IconId::Underline),
        (Strikethrough, IconId::Strike),
        (TextColor, IconId::TextColor),
        (Highlight, IconId::Highlight),
        (AddComment, IconId::AddComment),
    ] {
        if matches!(cmd, TextColor | AddComment) {
            let [x, y, w, h] = painter.px(take(&mut line, 1));
            painter
                .ctx
                .surf
                .fill_rect([x + w / 2., y + h / 4., 1., h / 2.], p.border);
        }
        let r = take(&mut line, 3);
        painter.icon(
            r,
            id,
            if cmd == AddComment {
                p.accent
            } else {
                p.ink_soft
            },
        );
        hits.push(r, ChromeHit::MiniBar(cmd));
    }
    for (i, (cmd, label)) in [(Copy, "Copy"), (Cut, "Cut"), (Paste, "Paste")]
        .into_iter()
        .enumerate()
    {
        let r = segment(line, i, 3);
        painter.center(r, label, p.ink_soft);
        hits.push(r, ChromeHit::MiniBar(cmd));
    }
    rect
}

pub fn plan_context_menu_rect(area: Rect, menu: &ContextMenuState) -> Rect {
    menu.popup_rect(area)
}

pub fn paint_pixel_context_menu(
    ctx: &mut DrawCtx<'_>,
    origin: Rect,
    cell: Cell,
    area: Rect,
    menu: &ContextMenuState,
) -> ContextMenuPaintResult {
    ContextMenu { menu }.render(ctx, origin, cell, area)
}

pub fn plan_find_bar_rect(doc: Rect, bar: &FindBar) -> Rect {
    let width = doc.width.min(60);
    Rect::new(
        doc.right() - width,
        doc.y,
        width,
        doc.height.min(1 + u16::from(bar.show_replace)),
    )
}

pub fn paint_pixel_find_bar(
    ctx: &mut DrawCtx<'_>,
    origin: Rect,
    cell: Cell,
    doc: Rect,
    bar: &mut FindBar,
    hits: &mut HitMap<ChromeHit>,
) -> FindBarPaintResult {
    let rect = plan_find_bar_rect(doc, bar);
    let p = ctx.palette;
    let mut painter = Painter::new(ctx, origin, cell);
    painter.card(rect, 10., p.popover_bg);
    bar.editor.cursor = None;
    bar.set_input_rect(false, Rect::ZERO);
    bar.set_input_rect(true, Rect::ZERO);
    let find = [
        ("prev", "", false),
        ("next", "", false),
        ("case", "Aa", bar.case_sensitive),
        ("word", "Word", bar.whole_word),
        ("more", "", bar.show_replace),
        ("close", "", false),
    ];
    let replace = [("replace", "Replace", false), ("all", "Replace all", false)];
    for i in 0..rect.height {
        let second = i == 1;
        let mut line = inner(row(rect, rect.y + i));
        let controls = if second { &replace[..] } else { &find[..] };
        let controls_w = 24.min(line.width / 2);
        let count_w = 8.min(line.width / 6);
        let field_w = line.width - controls_w - count_w;
        let field = take(&mut line, field_w);
        bar.set_input_rect(second, field);
        let (key, text, hint) = if second {
            ("with", &bar.replacement, "Replace with…")
        } else {
            ("find", &bar.query, "Find…")
        };
        hits.push(field, ChromeHit::FindControl(key));
        painter.input(field, &mut bar.editor, text, bar.in_replace == second, hint);
        let count = take(&mut line, count_w);
        if !second {
            painter.center(count, &format!("{}/{}", bar.current, bar.total), p.muted);
        }
        for (j, &(key, label, active)) in controls.iter().enumerate() {
            let r = segment(line, j, controls.len());
            hits.push(r, ChromeHit::FindControl(key));
            let icon = match key {
                "prev" => IconId::ChevronUp,
                "next" => IconId::ChevronDown,
                "more" => IconId::More,
                "close" => IconId::Close,
                _ => {
                    painter.button(r, label, active);
                    continue;
                }
            };
            if active {
                painter.fill(r, p.accent_soft);
            }
            painter.icon(r, icon, if active { p.accent } else { p.ink_soft });
        }
    }
    FindBarPaintResult {
        rect,
        cursor: bar.editor.cursor,
    }
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let (w, h) = (width.min(area.width), height.min(area.height));
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    )
}

pub fn plan_command_palette_rect(area: Rect, cell: Cell) -> Rect {
    centered(area, columns(440., cell), 20)
}

/// What the command palette dims the screen behind its card with.
pub const COMMAND_PALETTE_SCRIM: Rgba = [15, 23, 42, 61];

/// Composite over the entire viewport so the scrim covers all five regions.
pub fn paint_pixel_command_palette(
    ctx: &mut DrawCtx<'_>,
    area: Rect,
    cell: Cell,
    picker: &PalettePicker,
    composing: bool,
) -> CommandPalettePaintResult {
    ctx.surf
        .fill_rect(cell_pixels(area, area, cell), COMMAND_PALETTE_SCRIM);
    paint_pixel_command_palette_card(ctx, area, area, cell, picker, composing)
}

/// The command palette card alone, centred in `area`, on a surface rooted at `origin`, such as
/// the card's shadow under a compositor that dims the rest with [`COMMAND_PALETTE_SCRIM`].
pub fn paint_pixel_command_palette_card(
    ctx: &mut DrawCtx<'_>,
    origin: Rect,
    area: Rect,
    cell: Cell,
    picker: &PalettePicker,
    composing: bool,
) -> CommandPalettePaintResult {
    let card_rect = plan_command_palette_rect(area, cell);
    let p = ctx.palette;
    let mut painter = Painter::new(ctx, origin, cell);
    painter.card(card_rect, 10., p.popover_bg);
    let r = inner(card_rect);
    let mut field = row(r, r.y);
    if r.width > 4 {
        painter.icon(take(&mut field, 3), IconId::Search, p.muted);
    }
    let mut editor = Editor::default();
    editor.caret = picker.query.len();
    painter.input(field, &mut editor, &picker.query, true, "Type a command…");
    let cursor = editor.cursor.unwrap_or((field.x, field.y));
    // The palette uses the app's end-of-line composer, unlike editable popover fields.
    if composing {
        if let Some(last) = picker.query.chars().next_back() {
            let width = unicode_width::UnicodeWidthChar::width(last).unwrap_or_default() as u16;
            let x = cursor.0.saturating_sub(width).max(field.x);
            let [x, y, w, h] = painter.px(Rect::new(x, field.y, cursor.0 - x, 1));
            painter.ctx.surf.fill_rect([x, y + h - 1., w, 1.], p.accent);
        }
    }
    let entries = palette_matches(&picker.query);
    let selected = picker.selected.min(entries.len().saturating_sub(1));
    let pitch = if r.height < 14 { 1 } else { 2 };
    let visible = usize::from(r.height.saturating_sub(1) / pitch);
    let start = selected
        .saturating_sub(visible / 2)
        .min(entries.len().saturating_sub(visible));
    let mut item_hits = Vec::new();
    let mut visible_labels = Vec::new();
    for (i, entry) in entries.iter().enumerate().skip(start).take(visible) {
        let line = Rect::new(r.x, r.y + 1 + (i - start) as u16 * pitch, r.width, pitch);
        painter.menu_row(line, entry.title, entry.shortcut, true, i == selected);
        item_hits.push((line, i));
        visible_labels.push(entry.title.into());
    }
    if entries.is_empty() && visible > 0 {
        painter.center(row(r, r.y + 1), "No matching commands", p.muted);
    }
    CommandPalettePaintResult {
        card_rect,
        item_hits,
        cursor,
        visible_labels,
    }
}

fn toast(message: &str) -> Toast<'_> {
    Toast {
        message,
        level: ToastLevel::Info,
    }
}

pub fn plan_toast_rect(area: Rect, message: &str) -> Rect {
    toast(message).rect(area)
}

pub fn paint_pixel_toast(
    ctx: &mut DrawCtx<'_>,
    origin: Rect,
    cell: Cell,
    area: Rect,
    message: &str,
) -> Rect {
    toast(message).render(ctx, origin, cell, area)
}

#[test]
fn card_rows_keep_the_same_font_across_a_sixel_tail() {
    use super::pixel_ui::{PixelSurface, StudioPalette};
    use cosmic_text::{FontSystem, SwashCache};

    let mut fonts = FontSystem::new();
    for (cell, primary, secondary) in [((10, 20), 16., 14.), ((15, 30), 24., 21.)] {
        let h = i32::from(cell.1);
        let mut pixels = vec![[0; 4]; 240 * 2 * h as usize];
        let mut surf = PixelSurface::new(pixels.as_flattened_mut(), 240, 2 * h as u32);
        surf.set_tail_bands(vec![(0, 120, 2 * h - 4, 2 * h)]);
        let mut ctx = DrawCtx {
            surf: &mut surf,
            palette: &StudioPalette::LIGHT,
            fonts: &mut fonts,
            swash: &mut SwashCache::new(),
        };
        let mut card = Painter::new(&mut ctx, Rect::ZERO, cell);
        assert_eq!((card.primary, card.secondary), (primary, secondary));
        for i in 0..2 {
            card.text(Rect::new(0, i, 8, 1), "Ag 한", [255; 4]);
            let height = if i == 0 { h } else { h - 4 };
            card.ctx.draw_text(
                "Ag 한",
                [120., f32::from(i * cell.1), 120., height as f32],
                primary,
                [255; 4],
                Attrs::new(),
            );
        }
        assert!(pixels.iter().any(|c| c[3] != 0));
        assert!(pixels
            .as_chunks::<240>()
            .0
            .iter()
            .all(|r| r[..120] == r[120..]));
    }
}
