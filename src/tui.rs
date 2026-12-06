//! Interactive viewer: stats bar, Outline / Comments drawer, `DocViewer` canvas, `/` search.

use std::path::Path;

use anyhow::Result;
use bitefoundry_docx::{
    tui::{DocHit, DocViewState, DocViewer},
    DocxDocument,
};
use bitefoundry_runtime::sanitize_terminal_inline;
use bitefoundry_theme::{builtin_theme, editorial_dark, SemanticStyles};
use bitefoundry_tui_chrome::{
    fill_surface, is_actionable_key, normalize_ime_key, open_resilient_stdout,
    paint_vertical_divider, printable_text_char, render_help_modal, render_responsive_keycap_hints,
    render_section_header, selection_offset, truncate_width, ActionDescriptor, ActionRegistry,
    FrameStyles, HelpModalConfig, TerminalGuard, TerminalOptions,
};
use bitefoundry_tui_mouse::HitMap;
use ratatui::{
    buffer::Buffer,
    crossterm::event::{self, Event, KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind},
    layout::{Constraint, Layout, Rect},
    Frame,
};

use crate::ops;

const fn action(
    keys: &'static [&'static str],
    label: &'static str,
    group: &'static str,
) -> ActionDescriptor<u8, ()> {
    ActionDescriptor {
        id: 0,
        keys,
        leader: None,
        chord: None,
        label,
        group,
        scopes: &[],
        priority: 0,
        hint_label: None,
    }
}

static ACTIONS: [ActionDescriptor<u8, ()>; 10] = [
    action(&["j k", "↑ ↓"], "Scroll", "Navigate"),
    action(&["PgUp", "PgDn"], "Page up / down", "Navigate"),
    action(&["Home g", "End G"], "Top / bottom", "Navigate"),
    action(&["o"], "Outline drawer (press again to close)", "Drawer"),
    action(&["c"], "Comments drawer (press again to close)", "Drawer"),
    action(
        &["↑ ↓", "Enter", "click"],
        "Pick an entry and jump to it",
        "Drawer",
    ),
    action(&["/"], "Search (Enter jumps, Esc clears)", "Search"),
    action(&["n", "N"], "Next / previous match", "Search"),
    action(&["?"], "Toggle this help", "View"),
    action(&["q", "Esc"], "Quit", "View"),
];
const KEYMAP: ActionRegistry<u8, ()> = ActionRegistry::new(&ACTIONS);

const HINTS_FULL: &[(&str, &str)] = &[
    ("o", "outline"),
    ("c", "comments"),
    ("/", "search"),
    ("?", "help"),
    ("q", "quit"),
];
const HINTS_SHORT: &[(&str, &str)] = &[("?", "help"), ("q", "quit")];

const DRAWER_WIDTH: u16 = 36;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drawer {
    Outline,
    Comments,
}

pub struct App {
    name: String,
    doc: DocxDocument,
    pub state: DocViewState,
    pub drawer: Option<Drawer>,
    /// Selected drawer entry (heading or comment index).
    pub selected: usize,
    drawer_offset: usize,
    /// Query being typed after `/`; `None` when not typing.
    pub search_input: Option<String>,
    pub help: bool,
    drawer_hits: HitMap<usize>,
    styles: SemanticStyles,
    pub quit: bool,
}

impl App {
    pub fn open(path: &Path, styles: SemanticStyles) -> Result<Self> {
        let doc = ops::open(path)?;
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        Ok(Self {
            name,
            doc,
            state: DocViewState::new(),
            drawer: None,
            selected: 0,
            drawer_offset: 0,
            search_input: None,
            help: false,
            drawer_hits: HitMap::new(),
            styles,
            quit: false,
        })
    }

    fn drawer_len(&self) -> usize {
        match self.drawer {
            Some(Drawer::Outline) => self.doc.outline().headings.len(),
            Some(Drawer::Comments) => self.doc.comments().len(),
            None => 0,
        }
    }

    fn toggle(&mut self, drawer: Drawer) {
        self.drawer = (self.drawer != Some(drawer)).then_some(drawer);
        self.selected = 0;
        self.drawer_offset = 0;
    }

    /// Selects drawer entry `idx` and scrolls the canvas to it.
    fn jump(&mut self, idx: usize) {
        self.selected = idx;
        match self.drawer {
            Some(Drawer::Outline) => {
                if let Some(heading) = self.doc.outline().headings.get(idx) {
                    if !self.state.jump_to_path(&heading.path) {
                        self.state.jump_to_heading(idx);
                    }
                }
            }
            Some(Drawer::Comments) => {
                let comment = self.doc.comments().get(idx);
                if let Some(path) = comment.and_then(|c| c.anchor_path.as_deref()) {
                    self.state.jump_to_path(path);
                }
            }
            None => {}
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if !is_actionable_key(key) {
            return;
        }
        if let Some(query) = &mut self.search_input {
            match key.code {
                KeyCode::Enter => {
                    self.search_input = None;
                    self.state.jump_to_next_match();
                }
                KeyCode::Esc => {
                    self.search_input = None;
                    self.state.set_search_query("");
                }
                KeyCode::Backspace => {
                    query.pop();
                    self.state.set_search_query(query.as_str());
                }
                _ => {
                    if let Some(ch) = printable_text_char(key) {
                        query.push(ch);
                        self.state.set_search_query(query.as_str());
                    }
                }
            }
            return;
        }
        let key = normalize_ime_key(key);
        if self.help {
            if matches!(key.code, KeyCode::Char('?' | 'q') | KeyCode::Esc) {
                self.help = false;
            }
            return;
        }
        let in_drawer = self.drawer.is_some();
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Char('?') => self.help = true,
            KeyCode::Char('o') => self.toggle(Drawer::Outline),
            KeyCode::Char('c') => self.toggle(Drawer::Comments),
            KeyCode::Char('/') => self.search_input = Some(String::new()),
            KeyCode::Char('n') => {
                self.state.jump_to_next_match();
            }
            KeyCode::Char('N') => {
                self.state.jump_to_prev_match();
            }
            KeyCode::Up if in_drawer => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down if in_drawer => {
                self.selected = (self.selected + 1).min(self.drawer_len().saturating_sub(1));
            }
            KeyCode::Enter if in_drawer => self.jump(self.selected),
            KeyCode::Down | KeyCode::Char('j') => self.state.scroll_down(1),
            KeyCode::Up | KeyCode::Char('k') => self.state.scroll_up(1),
            KeyCode::PageDown => self.state.page_down(),
            KeyCode::PageUp => self.state.page_up(),
            KeyCode::Home | KeyCode::Char('g') => self.state.scroll = 0,
            KeyCode::End | KeyCode::Char('G') => self.state.scroll_down(usize::MAX),
            _ => {}
        }
    }

    /// Pasted text goes into the search query while typing one.
    pub fn paste(&mut self, text: &str) {
        if let Some(query) = &mut self.search_input {
            query.push_str(text.lines().next().unwrap_or_default());
            self.state.set_search_query(query.as_str());
        }
    }

    pub fn handle_mouse(&mut self, m: MouseEvent) {
        if self.help || self.search_input.is_some() {
            return;
        }
        match m.kind {
            MouseEventKind::ScrollDown => self.state.scroll_down(3),
            MouseEventKind::ScrollUp => self.state.scroll_up(3),
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(idx) = self.drawer_hits.hit(m.column, m.row) {
                    return self.jump(idx);
                }
                // A comment marker on the canvas opens the Comments drawer at that comment.
                if let Some(DocHit::Comment(id)) = self.state.hit_test(m.column, m.row) {
                    if let Some(idx) = self.doc.comments().iter().position(|c| &c.id == id) {
                        self.drawer = Some(Drawer::Comments);
                        self.selected = idx;
                    }
                }
            }
            _ => {}
        }
    }

    pub fn draw(&mut self, frame: &mut Frame<'_>) {
        let area = frame.area();
        if area.height < 3 || area.width < 10 {
            return;
        }
        let fs = FrameStyles::from_semantic(&self.styles);
        let [bar, body, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(area);
        fill_surface(frame.buffer_mut(), area, self.styles.canvas_style());
        self.draw_bar(frame.buffer_mut(), bar, &fs);

        self.drawer_hits.clear();
        let canvas = match self.drawer {
            Some(drawer) => {
                let [side, canvas] = Layout::horizontal([
                    Constraint::Length(DRAWER_WIDTH.min(body.width / 2)),
                    Constraint::Min(1),
                ])
                .areas(body);
                self.draw_drawer(frame.buffer_mut(), side, drawer, &fs);
                canvas
            }
            None => body,
        };
        frame.render_stateful_widget(
            DocViewer::new(self.doc.blocks(), self.styles.tokens()).comments(self.doc.comments()),
            canvas,
            &mut self.state,
        );

        if let Some(x) = self.draw_footer(frame.buffer_mut(), footer, &fs) {
            frame.set_cursor_position((x, footer.y));
        }
        if self.help {
            let cfg = HelpModalConfig {
                title: "docx keys",
                ..HelpModalConfig::default()
            };
            render_help_modal(frame.buffer_mut(), area, &KEYMAP, &cfg, &self.styles);
        }
    }

    /// File name, `[signed]`, then paragraph / table / revision / comment counts.
    fn draw_bar(&self, buf: &mut Buffer, bar: Rect, fs: &FrameStyles) {
        fill_surface(buf, bar, fs.bar);
        let o = self.doc.outline();
        let room = |x: u16| usize::from(bar.right().saturating_sub(x));
        let name = format!(" {} ", sanitize_terminal_inline(&self.name));
        let (mut x, _) = buf.set_stringn(bar.x, bar.y, &name, room(bar.x), fs.active_pill);
        if o.digitally_signed {
            x = buf
                .set_stringn(x + 1, bar.y, "[signed]", room(x + 1), fs.accent)
                .0;
        }
        let stats = format!(
            "  paragraphs {} · tables {} · revisions {} · comments {}",
            o.paragraph_count, o.table_count, o.revision_count, o.comment_count
        );
        buf.set_stringn(x, bar.y, &stats, room(x), fs.muted);
    }

    fn draw_drawer(&mut self, buf: &mut Buffer, area: Rect, drawer: Drawer, fs: &FrameStyles) {
        fill_surface(buf, area, fs.sidebar);
        let divider_x = area.right().saturating_sub(1);
        paint_vertical_divider(buf, divider_x, area.y, area.height, false, fs);
        let inner = Rect {
            width: area.width.saturating_sub(1),
            ..area
        };
        let items: Vec<String> = match drawer {
            Drawer::Outline => self
                .doc
                .outline()
                .headings
                .iter()
                .map(|h| {
                    let indent = "  ".repeat(usize::from(h.level.saturating_sub(1)));
                    format!("{indent}{}", h.text)
                })
                .collect(),
            Drawer::Comments => self
                .doc
                .comments()
                .iter()
                .map(|c| {
                    let author = c.author.as_deref().unwrap_or("-");
                    format!("#{} {author}: {}", c.id, c.text)
                })
                .collect(),
        };
        let title = match drawer {
            Drawer::Outline => format!("Outline {}", items.len()),
            Drawer::Comments => format!("Comments {}", items.len()),
        };
        render_section_header(buf, Rect { height: 1, ..inner }, &title, true, fs);

        let rows = usize::from(inner.height.saturating_sub(1));
        self.drawer_offset = selection_offset(self.selected, items.len(), rows, self.drawer_offset);
        let width = usize::from(inner.width.saturating_sub(2));
        let visible = items.iter().enumerate().skip(self.drawer_offset);
        for (y, (idx, item)) in (inner.y + 1..inner.bottom()).zip(visible) {
            let row = Rect::new(inner.x, y, inner.width, 1);
            let style = if idx == self.selected {
                fill_surface(buf, row, fs.selected);
                fs.selected
            } else {
                fs.body
            };
            let text = truncate_width(&sanitize_terminal_inline(item), width);
            buf.set_string(inner.x + 1, y, text, style);
            self.drawer_hits.push(row, idx);
        }
    }

    /// Search input or the active query on the left, key hints on the right. Returns the caret
    /// column while a query is being typed.
    fn draw_footer(&self, buf: &mut Buffer, footer: Rect, fs: &FrameStyles) -> Option<u16> {
        fill_surface(buf, footer, fs.bar);
        let width = usize::from(footer.width);
        if let Some(query) = &self.search_input {
            let text = format!(" /{}", sanitize_terminal_inline(query));
            let (x, _) = buf.set_stringn(footer.x, footer.y, &text, width, fs.body);
            return Some(x.min(footer.right().saturating_sub(1)));
        }
        let mut x = footer.x;
        if !self.state.search_query.is_empty() {
            let text = format!(
                " /{}  matches on {} lines",
                sanitize_terminal_inline(&self.state.search_query),
                self.state.search_match_lines.len()
            );
            x = buf
                .set_stringn(footer.x, footer.y, &text, width, fs.muted)
                .0;
        }
        render_responsive_keycap_hints(
            buf,
            footer.right(),
            footer.y,
            footer.right().saturating_sub(x + 1),
            &[HINTS_FULL, HINTS_SHORT],
            fs.keycap,
            fs.muted,
            fs.rule,
        );
        None
    }
}

pub fn run(path: &Path) -> Result<()> {
    let theme = builtin_theme("editorial-auto").unwrap_or_else(editorial_dark);
    let mut app = App::open(path, SemanticStyles::new(theme))?;
    let _guard = TerminalGuard::enter_with_options(TerminalOptions::default())?;
    let mut terminal = open_resilient_stdout()?;
    while !app.quit {
        terminal.draw(|frame| app.draw(frame))?;
        match event::read()? {
            Event::Key(key) => app.handle_key(key),
            Event::Mouse(mouse) => app.handle_mouse(mouse),
            Event::Paste(text) => app.paste(&text),
            _ => {}
        }
    }
    Ok(())
}
