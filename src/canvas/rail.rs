//! Activity rail and the shared list drawer, painted after the document for overlays.
use super::chrome_contract::{CanvasLayoutRects, ChromeHit, RailItem};
use super::ribbon::{ChromeRenderCtx, RibbonSnapshot};
use bitefoundry_runtime::sanitize_terminal_inline;
use bitefoundry_tui_chrome::{
    frame::{fill_surface, paint_accent_row, paint_vertical_divider},
    selection_offset, truncate_width,
};
use bitefoundry_tui_mouse::{divider_hit_rect, PaneDividerDrag};
use ratatui::{
    layout::Rect,
    style::Modifier,
    widgets::{Block, Widget},
};
use unicode_width::UnicodeWidthStr;

pub fn render_rail(ctx: &mut ChromeRenderCtx<'_>, snap: &RibbonSnapshot) {
    let area = ctx.layout.rail;
    fill_surface(ctx.buf, area, ctx.frame.sidebar);
    let items = [
        (RailItem::Files, "Fil", "F", 0),
        (RailItem::Outline, "Out", "O", 0),
        (RailItem::Comments, "Cmt", "C", snap.unread_comments),
        (RailItem::Revisions, "Rev", "R", snap.unread_revisions),
        (RailItem::Notes, "Nte", "N", 0),
        (RailItem::Bookmarks, "Bmk", "B", 0),
        (RailItem::Stats, "Sum", "W", 0),
    ];
    for (y, (item, long, short, count)) in (area.y..area.bottom()).zip(items) {
        let active = snap.active_rail == Some(item);
        let mark = if active { ">" } else { " " };
        let label = if area.width >= 4 { long } else { short };
        let mut text = format!("{mark}{label}");
        if count > 0 && area.width as usize > text.len() {
            if count < 10 {
                text.push_str(&count.to_string())
            } else {
                text.push('+')
            }
        }
        let style = if active {
            ctx.frame.active_pill.add_modifier(Modifier::BOLD)
        } else {
            ctx.frame.sidebar
        };
        ctx.paint(
            Rect::new(area.x, y, area.width, 1),
            &text,
            style,
            ChromeHit::Rail(item),
        );
        if active && area.width > 0 {
            ctx.buf[(area.x, y)].set_style(ctx.styles.accent_rail_style());
        }
    }
}

/// Resolve the same breakpoints as the initial layout on divider double-click.
pub fn default_drawer_width(term_w: u16) -> u16 {
    CanvasLayoutRects::compute(term_w, 0, false, false, true, None)
        .drawer
        .width
}

/// Call on a DrawerDivider press. Subsequent moves use PaneDividerDrag::update.
pub fn start_drawer_resize(drag: &mut PaneDividerDrag, layout: &CanvasLayoutRects, col: u16) {
    if !layout.drawer_divider.is_empty() {
        drag.start(0, col, layout.drawer.width);
    }
}

#[derive(Debug, Default)]
pub struct DrawerView<'a> {
    pub title: &'a str,
    pub query: Option<&'a str>,
    pub actions: &'a [&'a str],
    pub items: &'a [String],
    pub selected: Option<usize>,
    pub offset: usize,
    pub empty_message: &'a str,
    pub empty_action: Option<&'a str>,
    pub dragging: bool,
}

fn drawer_action(ctx: &mut ChromeRenderCtx<'_>, row: &mut Rect, label: &str) {
    if row.is_empty() {
        return;
    }
    let text = truncate_width(
        &format!("[{}]", sanitize_terminal_inline(label)),
        row.width as usize,
    );
    let width = text.width() as u16;
    ctx.paint(
        Rect::new(row.x, row.y, width, 1),
        &text,
        ctx.frame.pill,
        ChromeHit::DrawerAction(label.into()),
    );
    let used = (width + 1).min(row.width);
    row.x += used;
    row.width -= used;
}

/// Returns the first visible list index for the next scroll or selection update.
pub fn render_drawer(ctx: &mut ChromeRenderCtx<'_>, view: &DrawerView<'_>) -> usize {
    let area = ctx.layout.drawer;
    if area.is_empty() {
        return 0;
    }
    let inner = if ctx.layout.drawer_overlay {
        fill_surface(ctx.buf, area, ctx.frame.elevated);
        let border = Block::bordered().border_style(ctx.frame.rule_focused);
        let inside = border.inner(area);
        border.render(area, ctx.buf);
        inside
    } else {
        fill_surface(ctx.buf, area, ctx.frame.sidebar);
        let d = ctx.layout.drawer_divider;
        paint_vertical_divider(
            ctx.buf,
            d.x,
            d.y,
            d.height,
            view.dragging || ctx.hover == Some(&ChromeHit::DrawerDivider),
            &ctx.frame,
        );
        ctx.hits.push(
            divider_hit_rect(d.x, d.y, d.height, 0),
            ChromeHit::DrawerDivider,
        );
        area
    };
    if inner.is_empty() {
        return 0;
    }
    let mut rows = inner.rows();
    let mut header = rows.next().unwrap();
    let close_width = header.width.min(3);
    header.width -= close_width;
    let title = truncate_width(&sanitize_terminal_inline(view.title), header.width as usize);
    ctx.buf
        .set_string(header.x, header.y, title, ctx.frame.title);
    ctx.paint(
        Rect::new(header.right(), header.y, close_width, 1),
        "[x]",
        ctx.frame.pill,
        ChromeHit::DrawerClose,
    );
    if let Some(query) = view.query {
        if let Some(row) = rows.next() {
            let text = truncate_width(
                &format!("/ {}", sanitize_terminal_inline(query)),
                row.width as usize,
            );
            ctx.paint(
                row,
                &text,
                ctx.frame.pill,
                ChromeHit::DrawerAction("Search".into()),
            );
        }
    }
    if !view.actions.is_empty() {
        if let Some(mut row) = rows.next() {
            for &action in view.actions {
                if sanitize_terminal_inline(action).width() + 2 > row.width as usize
                    && row.x != inner.x
                {
                    let Some(next) = rows.next() else { break };
                    row = next;
                }
                drawer_action(ctx, &mut row, action);
            }
        }
    }
    if view.items.is_empty() {
        if let Some(row) = rows.next() {
            let message = truncate_width(
                &sanitize_terminal_inline(view.empty_message),
                row.width as usize,
            );
            ctx.buf.set_string(row.x, row.y, message, ctx.frame.muted);
        }
        if let (Some(label), Some(mut row)) = (view.empty_action, rows.next()) {
            drawer_action(ctx, &mut row, label);
        }
        return 0;
    }
    let mut rows = rows.peekable();
    let height = rows
        .peek()
        .map_or(0, |row| (inner.bottom() - row.y) as usize);
    let offset = if let Some(index) = view.selected {
        selection_offset(index, view.items.len(), height, view.offset)
    } else {
        view.offset.min(view.items.len().saturating_sub(height))
    };
    for (row, (index, item)) in rows.zip(view.items.iter().enumerate().skip(offset)) {
        let selected = view.selected == Some(index);
        let hit = ChromeHit::DrawerItem(index);
        let style = if selected {
            ctx.frame.selected
        } else if ctx.hover == Some(&hit) {
            ctx.frame.hover
        } else {
            ctx.frame.body
        };
        paint_accent_row(ctx.buf, row, row.y, selected, true, &ctx.frame);
        let label = truncate_width(
            &sanitize_terminal_inline(item),
            row.width.saturating_sub(1) as usize,
        );
        if row.width > 1 {
            ctx.buf.set_string(row.x + 1, row.y, label, style);
        }
        ctx.hits.push(row, hit);
    }
    offset
}
