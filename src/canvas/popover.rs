//! Anchored, cell-based controls. Rendering records the exact targets for the next event.
pub use super::picker::StyleEntry as StyleGalleryItem;
use super::{
    chrome_contract::{ChromeHit, OverflowEntry, RibbonCommand, ZoomMode},
    dialog::{toggle_ime, valid_hex, Editor, Paper},
    layout::{parse_hex_color, MarkupView, HIGHLIGHTS},
    picker::filter_families,
    ZOOM_STOPS,
};
use bitefoundry_docx::{
    types::SectionBreakType, HeaderFooterSlot, ListKind, PageNumberStyle, ProtectionKind, TabAlign,
};
use bitefoundry_tui_chrome::{
    anchored_popup_rect,
    frame::{draw_elevated_card, fill_surface, FrameStyles},
    is_actionable_key,
};
use bitefoundry_tui_mouse::HitMap;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
};
use unicode_width::UnicodeWidthStr;

pub fn place_popover(area: Rect, anchor: Rect, desired_w: u16, desired_h: u16) -> Rect {
    let below = area.bottom().saturating_sub(anchor.bottom());
    let above = anchor.y.saturating_sub(area.y);
    let (y, h) = if below < desired_h && above > below {
        let h = desired_h.min(above);
        (anchor.y - h, h)
    } else {
        (anchor.bottom(), desired_h.min(below))
    };
    anchored_popup_rect(area, (anchor.x, y), desired_w, h)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontTarget {
    Latin,
    EastAsia,
    Both,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StyleGalleryTab {
    Paragraph,
    Character,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorTarget {
    Text,
    Shading,
    PageBg,
    Border,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ink {
    Auto,
    Clear,
    Rgb(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum PopoverChoice {
    Command(RibbonCommand),
    Font {
        target: FontTarget,
        family: Option<String>,
    },
    FontSize(u16),
    Style(StyleGalleryItem),
    EditStyle(StyleGalleryItem),
    Color(ColorTarget, Ink),
    Highlight(String),
    Underline(String),
    List(Option<ListKind>),
    InsertTable {
        rows: usize,
        cols: usize,
    },
    Zoom(ZoomMode),
    Markup(MarkupView),
    /// Top, right, bottom, left in mm.
    Margins([f64; 4]),
    Paper(Paper),
    Landscape(bool),
    Columns(u16),
    Section(SectionBreakType),
    LineSpacing(u32),
    PageNumber(PageNumberStyle),
    Slot(HeaderFooterSlot),
    Protection(Option<ProtectionKind>),
    Tab(TabAlign),
}
#[derive(Debug, Clone, PartialEq)]
pub enum PopoverOutcome {
    Pending,
    Selected(PopoverChoice),
    Cancelled,
}
use PopoverChoice as Pick;
use PopoverOutcome::*;

#[derive(Debug, Clone, PartialEq)]
pub struct SimpleChoice {
    pub label: String,
    pub choice: PopoverChoice,
}

#[derive(Debug, Clone)]
pub enum PopoverKind {
    Menu {
        title: String,
        entries: Vec<OverflowEntry>,
        selected: usize,
        scroll: usize,
    },
    Font {
        query: String,
        target: FontTarget,
        recent: Vec<String>,
        installed: Vec<String>,
        current: Option<String>,
        selected: usize,
        scroll: usize,
    },
    FontSize {
        current_half_pt: Option<u16>,
        custom: String,
        selected: usize,
    },
    Styles {
        tab: StyleGalleryTab,
        query: String,
        entries: Vec<StyleGalleryItem>,
        selected: usize,
        scroll: usize,
    },
    ColorSwatch {
        target: ColorTarget,
        current_hex: Option<String>,
        recent: Vec<String>,
        custom_hex: String,
        selected: usize,
    },
    HighlightSwatch {
        current: Option<String>,
        selected: usize,
    },
    UnderlineStyle {
        current: Option<String>,
        selected: usize,
    },
    ListGallery {
        current: Option<ListKind>,
        selected: usize,
    },
    TableGrid {
        hover_cols: u16,
        hover_rows: u16,
        dragging: bool,
        custom_cols: String,
        custom_rows: String,
        editing_custom: bool,
    },
    ZoomMenu {
        mode: ZoomMode,
        current_pct: u16,
        custom: String,
        selected: usize,
    },
    MarkupMenu {
        current: MarkupView,
        selected: usize,
    },
    SimpleChoices {
        title: String,
        choices: Vec<SimpleChoice>,
        selected: usize,
        scroll: usize,
    },
}
use PopoverKind::*;

#[derive(Debug, Clone, Copy)]
pub enum QuickMenu {
    Margins,
    Paper,
    Orientation,
    Columns,
    Breaks,
    LineSpacing,
    PageNumber,
    PasteSpecial,
    HeaderFooterSlot,
    Protection,
    TabAlign,
}

impl QuickMenu {
    pub fn menu(self) -> PopoverKind {
        use HeaderFooterSlot as Slot;
        use RibbonCommand as Cmd;
        use SectionBreakType as Break;
        use TabAlign as Tab;
        let (title, options): (&str, Vec<(&str, Pick)>) = match self {
            Self::Margins => (
                "Margins",
                vec![
                    ("Normal  25.4 mm", Pick::Margins([25.4; 4])),
                    ("Narrow  12.7 mm", Pick::Margins([12.7; 4])),
                    (
                        "Wide  38.1 mm sides",
                        Pick::Margins([25.4, 38.1, 25.4, 38.1]),
                    ),
                    ("Custom…", Pick::Command(Cmd::PageSetup)),
                ],
            ),
            Self::Paper => (
                "Paper",
                Paper::ALL
                    .into_iter()
                    .map(|p| (p.name(), Pick::Paper(p)))
                    .collect(),
            ),
            Self::Orientation => (
                "Orientation",
                vec![
                    ("▯ Portrait", Pick::Landscape(false)),
                    ("▭ Landscape", Pick::Landscape(true)),
                ],
            ),
            Self::Columns => (
                "Columns",
                vec![
                    ("▮ One", Pick::Columns(1)),
                    ("▮▮ Two", Pick::Columns(2)),
                    ("▮▮▮ Three", Pick::Columns(3)),
                    ("More…", Pick::Command(Cmd::PageSetup)),
                ],
            ),
            Self::Breaks => (
                "Breaks",
                vec![
                    ("Page", Pick::Command(Cmd::PageBreak)),
                    ("Column", Pick::Section(Break::NextColumn)),
                    ("Next page", Pick::Section(Break::NextPage)),
                    ("Continuous", Pick::Section(Break::Continuous)),
                    ("Even page", Pick::Section(Break::EvenPage)),
                    ("Odd page", Pick::Section(Break::OddPage)),
                ],
            ),
            Self::LineSpacing => (
                "Line spacing",
                vec![
                    ("1.0", Pick::LineSpacing(240)),
                    ("1.15", Pick::LineSpacing(276)),
                    ("1.5", Pick::LineSpacing(360)),
                    ("2.0", Pick::LineSpacing(480)),
                    ("2.5", Pick::LineSpacing(600)),
                    ("3.0", Pick::LineSpacing(720)),
                ],
            ),
            Self::PageNumber => (
                "Page number",
                vec![
                    ("1", Pick::PageNumber(PageNumberStyle::PlainCenter)),
                    (
                        "Page 1 of 3",
                        Pick::PageNumber(PageNumberStyle::PageOfTotal),
                    ),
                    ("Format…", Pick::Command(Cmd::PageNumberFormat)),
                ],
            ),
            Self::PasteSpecial => (
                "Paste special",
                vec![
                    ("Keep formatting", Pick::Command(Cmd::Paste)),
                    (
                        "Match destination",
                        Pick::Command(Cmd::PasteMatchDestination),
                    ),
                    ("Text only", Pick::Command(Cmd::PasteText)),
                ],
            ),
            Self::HeaderFooterSlot => (
                "Header / footer",
                vec![
                    ("Default", Pick::Slot(Slot::Default)),
                    ("First", Pick::Slot(Slot::First)),
                    ("Even", Pick::Slot(Slot::Even)),
                ],
            ),
            Self::Protection => (
                "Protection",
                vec![
                    (
                        "Read only",
                        Pick::Protection(Some(ProtectionKind::ReadOnly)),
                    ),
                    ("Comments", Pick::Protection(Some(ProtectionKind::Comments))),
                    (
                        "Tracked changes",
                        Pick::Protection(Some(ProtectionKind::TrackedChanges)),
                    ),
                    ("Forms", Pick::Protection(Some(ProtectionKind::Forms))),
                    ("Remove…", Pick::Protection(None)),
                ],
            ),
            Self::TabAlign => (
                "Tab alignment",
                vec![
                    ("Left", Pick::Tab(Tab::Left)),
                    ("Center", Pick::Tab(Tab::Center)),
                    ("Right", Pick::Tab(Tab::Right)),
                    ("Decimal", Pick::Tab(Tab::Decimal)),
                    ("Clear", Pick::Tab(Tab::Clear)),
                ],
            ),
        };
        SimpleChoices {
            title: title.into(),
            choices: options
                .into_iter()
                .map(|(label, choice)| SimpleChoice {
                    label: label.into(),
                    choice,
                })
                .collect(),
            selected: 0,
            scroll: 0,
        }
    }
}

const SIZES: [u16; 15] = [16, 18, 20, 21, 22, 24, 28, 32, 36, 40, 48, 56, 72, 96, 144];
const PATTERNS: [(&str, &str); 8] = [
    ("single", "______"),
    ("double", "======"),
    ("dotted", "......"),
    ("dash", "- - - "),
    ("wave", "~~~~~~"),
    ("thick", "━━━━━━"),
    ("words", "Aa  Bb"),
    ("none", "(none)"),
];
const LISTS: [(&str, ListKind); 10] = [
    ("•  ◦", ListKind::Bullet),
    ("1.  1.1", ListKind::Decimal),
    ("가.  나.", ListKind::Ganada),
    ("a.  b.", ListKind::LowerLetter),
    ("A.  B.", ListKind::UpperLetter),
    ("i.  ii.", ListKind::LowerRoman),
    ("I.  II.", ListKind::UpperRoman),
    ("ㄱ.  ㄴ.", ListKind::Chosung),
    ("일.  이.", ListKind::KoreanCounting),
    ("①  ②", ListKind::DecimalEnclosedCircle),
];

pub(super) struct Tile {
    pub(super) label: String,
    pub(super) pick: Pick,
    pub(super) active: bool,
    pub(super) enabled: bool,
    pub(super) color: Option<Color>,
}
impl Tile {
    fn new(label: impl Into<String>, pick: Pick, active: bool) -> Self {
        Self {
            label: label.into(),
            pick,
            active,
            enabled: true,
            color: None,
        }
    }
}
impl PopoverKind {
    pub fn table() -> Self {
        TableGrid {
            hover_cols: 1,
            hover_rows: 1,
            dragging: false,
            custom_cols: String::new(),
            custom_rows: String::new(),
            editing_custom: false,
        }
    }
    pub(super) fn columns(&self) -> usize {
        match self {
            TableGrid { .. } => 10,
            ColorSwatch { .. } => 8,
            HighlightSwatch { .. } => 4,
            ListGallery { .. } => 3,
            _ => 1,
        }
    }
    fn index(&mut self) -> &mut usize {
        match self {
            Menu { selected, .. }
            | Font { selected, .. }
            | FontSize { selected, .. }
            | Styles { selected, .. }
            | ColorSwatch { selected, .. }
            | HighlightSwatch { selected, .. }
            | UnderlineStyle { selected, .. }
            | ListGallery { selected, .. }
            | ZoomMenu { selected, .. }
            | MarkupMenu { selected, .. }
            | SimpleChoices { selected, .. } => selected,
            TableGrid { .. } => unreachable!("table uses two coordinates"),
        }
    }
    pub(super) fn input(&mut self, second: bool) -> Option<&mut String> {
        match self {
            Font { query, .. } | Styles { query, .. } => Some(query),
            FontSize { custom, .. }
            | ZoomMenu { custom, .. }
            | ColorSwatch {
                custom_hex: custom, ..
            } => Some(custom),
            TableGrid {
                custom_cols,
                custom_rows,
                ..
            } => Some(if second { custom_rows } else { custom_cols }),
            _ => None,
        }
    }
    pub(super) fn tiles(&self) -> Vec<Tile> {
        match self {
            Menu { entries, .. } => entries
                .iter()
                .map(|e| {
                    let mut t = Tile::new(
                        format!(
                            "{}  {}{}  {}",
                            e.group,
                            e.label,
                            if e.has_dropdown { " ▾" } else { "" },
                            e.shortcut.as_deref().unwrap_or_default()
                        ),
                        Pick::Command(e.command),
                        e.active,
                    );
                    t.enabled = e.enabled;
                    t
                })
                .collect(),
            SimpleChoices { choices, .. } => choices
                .iter()
                .map(|v| Tile::new(&v.label, v.choice.clone(), false))
                .collect(),
            Font {
                target,
                recent,
                installed,
                current,
                query,
                ..
            } => {
                let mut seen = std::collections::HashSet::new();
                let mut tiles = Vec::new();
                for (source, label) in [(recent, "Recent"), (installed, "Installed")] {
                    for family in filter_families(source, query) {
                        if seen.insert(family.to_lowercase()) {
                            tiles.push(Tile::new(
                                format!("{label:9}  가나다 Aa 09   {family}"),
                                Pick::Font {
                                    target: *target,
                                    family: Some(family.into()),
                                },
                                current.as_deref() == Some(family),
                            ))
                        }
                    }
                }
                tiles
            }
            FontSize {
                current_half_pt, ..
            } => SIZES
                .into_iter()
                .map(|n| {
                    Tile::new(
                        format!("{} pt", n as f32 / 2.),
                        Pick::FontSize(n),
                        Some(n) == *current_half_pt,
                    )
                })
                .collect(),
            Styles {
                entries,
                tab,
                query,
                ..
            } => {
                let q = query.to_lowercase();
                entries
                    .iter()
                    .filter(|e| {
                        e.character == (*tab == StyleGalleryTab::Character)
                            && e.label().to_lowercase().contains(&q)
                    })
                    .map(|e| {
                        let sample = e.heading_level.map_or("Aa".into(), |l| format!("H{l}"));
                        Tile::new(
                            format!("{sample}  {}", e.label()),
                            Pick::Style(e.clone()),
                            false,
                        )
                    })
                    .collect()
            }
            ColorSwatch {
                target,
                current_hex,
                recent,
                ..
            } => {
                // Document palette, independent of the terminal theme.
                let mut tiles = Vec::new();
                let mut add = |hex: String| {
                    if let Some(rgb) = parse_hex_color(&hex) {
                        let active = current_hex
                            .as_ref()
                            .is_some_and(|s| s.trim_start_matches('#').eq_ignore_ascii_case(&hex));
                        let mut t = Tile::new(
                            format!("#{hex}"),
                            Pick::Color(*target, Ink::Rgb(hex)),
                            active,
                        );
                        t.color = Some(Color::Rgb(rgb.r(), rgb.g(), rgb.b()));
                        tiles.push(t);
                    }
                };
                for tint in [0, 35, 70] {
                    for base in [
                        0x000000, 0x44546a, 0x4472c4, 0xed7d31, 0xa5a5a5, 0xffc000, 0x5b9bd5,
                        0x70ad47,
                    ] {
                        let channel = |shift: u32| {
                            let n = (base >> shift) & 255;
                            n + (255 - n) * tint / 100
                        };
                        add(format!(
                            "{:02X}{:02X}{:02X}",
                            channel(16),
                            channel(8),
                            channel(0)
                        ));
                    }
                }
                for hex in [
                    "FFFFFF", "FF0000", "FFFF00", "00FF00", "00FFFF", "0000FF", "7030A0", "FF00FF",
                ]
                .into_iter()
                .chain(recent.iter().map(String::as_str))
                {
                    add(hex.trim_start_matches('#').to_uppercase());
                }
                tiles
            }
            HighlightSwatch { current, .. } => {
                let mut tiles: Vec<_> = HIGHLIGHTS
                    .iter()
                    .map(|&(name, [r, g, b, _])| {
                        let mut t = Tile::new(
                            name,
                            Pick::Highlight(name.into()),
                            current.as_deref() == Some(name),
                        );
                        t.color = Some(Color::Rgb(r, g, b));
                        t
                    })
                    .collect();
                tiles.push(Tile::new(
                    "[None]",
                    Pick::Highlight("none".into()),
                    current.as_deref() == Some("none"),
                ));
                tiles
            }
            UnderlineStyle { current, .. } => PATTERNS
                .iter()
                .map(|&(name, line)| {
                    Tile::new(
                        format!("Aa Bb  {line}  {name}"),
                        Pick::Underline(name.into()),
                        current.as_deref() == Some(name),
                    )
                })
                .collect(),
            ListGallery { current, .. } => {
                let mut v: Vec<_> = LISTS
                    .iter()
                    .map(|&(label, kind)| {
                        Tile::new(label, Pick::List(Some(kind)), *current == Some(kind))
                    })
                    .collect();
                v.push(Tile::new("[None]", Pick::List(None), current.is_none()));
                v.push(Tile::new(
                    "[Restart…]",
                    Pick::Command(RibbonCommand::RestartList),
                    false,
                ));
                v
            }
            ZoomMenu { mode, .. } => ZOOM_STOPS
                .into_iter()
                .map(|n| (format!("{n}%"), ZoomMode::Manual(n)))
                .chain([
                    ("Fit Width".into(), ZoomMode::FitWidth),
                    ("Fit Page".into(), ZoomMode::FitPage),
                ])
                .map(|(label, m)| Tile::new(label, Pick::Zoom(m), *mode == m))
                .collect(),
            MarkupMenu { current, .. } => [
                MarkupView::Simple,
                MarkupView::All,
                MarkupView::NoMarkup,
                MarkupView::Original,
            ]
            .into_iter()
            .map(|m| Tile::new(format!("{m:?}"), Pick::Markup(m), *current == m))
            .collect(),
            TableGrid { .. } => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Item(usize),
    Input(bool),
    Tab(usize),
    New,
    Edit,
    Defaults,
    Auto,
    Clear,
    Apply,
    Close,
}

pub struct Popover {
    pub anchor: Rect,
    pub kind: PopoverKind,
    pub rect: Rect,
    pub error: Option<&'static str>,
    pub editor: Editor,
    hits: HitMap<Action>,
    scroll: usize,
    custom: bool,
    second: bool,
}

pub(super) fn row(area: Rect, y: u16) -> Rect {
    Rect::new(area.x, y, area.width, 1).intersection(area)
}
pub(super) fn paint(buf: &mut Buffer, r: Rect, text: &str, style: Style) {
    if !r.is_empty() {
        fill_surface(buf, r, style);
        buf.set_stringn(r.x, r.y, text, r.width as usize, style);
    }
}
pub(super) fn take(r: &mut Rect, w: u16) -> Rect {
    let part = Rect::new(r.x, r.y, w.min(r.width), r.height);
    r.x = part.right();
    r.width -= part.width;
    part
}

impl Popover {
    pub fn new(anchor: Rect, mut kind: PopoverKind) -> Self {
        let custom = match &kind {
            TableGrid { editing_custom, .. } => *editing_custom,
            FontSize { custom, .. }
            | ZoomMenu { custom, .. }
            | ColorSwatch {
                custom_hex: custom, ..
            } => !custom.is_empty(),
            _ => false,
        };
        let mut editor = Editor::default();
        if let Some(input) = kind.input(false) {
            editor.caret = input.len();
        }
        Self {
            anchor,
            kind,
            rect: Rect::ZERO,
            error: None,
            editor,
            hits: HitMap::new(),
            scroll: 0,
            custom,
            second: false,
        }
    }

    pub(super) fn set_pixel_layout(&mut self, rect: Rect, hits: HitMap<Action>) {
        self.rect = rect;
        self.hits = hits;
    }

    pub(super) fn input_mode(&self) -> (bool, bool) {
        (self.custom, self.second)
    }

    /// Keep the selection in the filtered list. The grid stores coordinates instead.
    pub(super) fn tiles_and_selection(&mut self) -> (Vec<Tile>, usize) {
        let tiles = self.kind.tiles();
        if !matches!(self.kind, TableGrid { .. }) {
            let selected = self.kind.index();
            *selected = (*selected).min(tiles.len().saturating_sub(1));
        }
        (tiles, self.selected())
    }

    pub(super) fn scroll_start(&mut self, i: usize, rows: usize, visible: usize) -> usize {
        let lanes = self.kind.columns();
        let scroll = match &mut self.kind {
            Menu { scroll, .. }
            | SimpleChoices { scroll, .. }
            | Font { scroll, .. }
            | Styles { scroll, .. } => scroll,
            _ => &mut self.scroll,
        };
        *scroll = (*scroll)
            .min(i / lanes)
            .max((i / lanes + 1).saturating_sub(visible))
            .min(rows.saturating_sub(visible));
        *scroll * lanes
    }

    pub(super) fn selected(&mut self) -> usize {
        if let TableGrid {
            hover_cols,
            hover_rows,
            ..
        } = &self.kind
        {
            usize::from((hover_rows.clamp(&1, &8) - 1) * 10 + hover_cols.clamp(&1, &10) - 1)
        } else {
            *self.kind.index()
        }
    }
    fn select(&mut self, i: usize) {
        if let TableGrid {
            hover_cols,
            hover_rows,
            editing_custom,
            ..
        } = &mut self.kind
        {
            *hover_cols = (i % 10 + 1) as u16;
            *hover_rows = (i / 10 + 1) as u16;
            *editing_custom = false;
            self.second = false;
        } else {
            *self.kind.index() = i
        }
        self.custom = false;
        self.error = None;
    }

    fn focus_input(&mut self, second: bool) {
        self.second = second;
        self.editor.flush();
        if let Some(s) = self.kind.input(second) {
            self.editor.caret = s.len();
        }
        if let TableGrid { editing_custom, .. } = &mut self.kind {
            *editing_custom = true;
        }
        self.custom = !matches!(self.kind, Font { .. } | Styles { .. });
    }

    fn after_edit(&mut self) {
        self.error = None;
        if matches!(self.kind, Font { .. } | Styles { .. }) {
            self.select(0)
        } else {
            self.custom = true;
            if let TableGrid { editing_custom, .. } = &mut self.kind {
                *editing_custom = true;
            }
        }
    }
    pub fn handle_paste(&mut self, text: &str) {
        if let Some(s) = self.kind.input(self.second) {
            self.editor.paste(s, text, false);
            self.after_edit();
        }
    }

    fn apply(&mut self) -> PopoverOutcome {
        let result = match &self.kind {
            FontSize { custom, .. } => custom
                .trim()
                .parse::<f64>()
                .ok()
                .map(|v| 2. * v)
                .filter(|v| (2.0..=3200.0).contains(v) && v.fract() == 0.)
                .map(|v| Pick::FontSize(v as u16))
                .ok_or("Use 1–1600 pt in 0.5 pt steps"),
            ZoomMenu { custom, .. } => custom
                .trim()
                .parse::<u16>()
                .ok()
                .filter(|v| (50..=200).contains(v))
                .map(|v| Pick::Zoom(ZoomMode::Manual(v)))
                .ok_or("Use 50–200%"),
            ColorSwatch {
                target, custom_hex, ..
            } => valid_hex(custom_hex)
                .map(|v| Pick::Color(*target, Ink::Rgb(v)))
                .ok_or("Use #RRGGBB"),
            TableGrid {
                custom_cols,
                custom_rows,
                ..
            } => {
                let count = |s: &str| s.trim().parse::<usize>().ok().filter(|&v| v > 0);
                count(custom_rows)
                    .zip(count(custom_cols))
                    .map(|(rows, cols)| Pick::InsertTable { rows, cols })
                    .ok_or("Enter positive rows and columns")
            }
            _ => return Pending,
        };
        match result {
            Ok(p) => Selected(p),
            Err(e) => {
                self.error = Some(e);
                Pending
            }
        }
    }
    fn activate(&mut self, action: Action) -> PopoverOutcome {
        self.editor.flush();
        match action {
            Action::Close => return Cancelled,
            Action::Input(second) => self.focus_input(second),
            Action::Tab(i) => {
                match &mut self.kind {
                    Font { target, .. } => {
                        *target = [FontTarget::Latin, FontTarget::EastAsia, FontTarget::Both][i]
                    }
                    Styles { tab, .. } => {
                        *tab = [StyleGalleryTab::Paragraph, StyleGalleryTab::Character][i]
                    }
                    _ => {}
                }
                self.select(0);
            }
            Action::Item(i) => {
                self.select(i);
                if let TableGrid {
                    hover_rows,
                    hover_cols,
                    ..
                } = self.kind
                {
                    return Selected(Pick::InsertTable {
                        rows: hover_rows.into(),
                        cols: hover_cols.into(),
                    });
                }
                if let Some(t) = self.kind.tiles().into_iter().nth(i).filter(|t| t.enabled) {
                    return Selected(t.pick);
                }
            }
            Action::New => return Selected(Pick::Command(RibbonCommand::NewStyle)),
            Action::Edit => {
                let i = self.selected();
                if let Some(Pick::Style(style)) =
                    self.kind.tiles().into_iter().nth(i).map(|t| t.pick)
                {
                    return Selected(Pick::EditStyle(style));
                }
            }
            Action::Defaults => return Selected(Pick::Command(RibbonCommand::Defaults)),
            Action::Apply => return self.apply(),
            Action::Clear | Action::Auto => match self.kind {
                ColorSwatch { target, .. } => {
                    return Selected(Pick::Color(
                        target,
                        if action == Action::Auto {
                            Ink::Auto
                        } else {
                            Ink::Clear
                        },
                    ))
                }
                Font { .. } => {
                    return Selected(Pick::Font {
                        target: FontTarget::EastAsia,
                        family: None,
                    })
                }
                _ => {}
            },
        }
        Pending
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> PopoverOutcome {
        if !is_actionable_key(key) || toggle_ime(&mut self.editor, key) {
            return Pending;
        }
        use KeyCode::*;
        if let Font { query, target, .. } = &self.kind {
            if key.code == Delete && key.modifiers.contains(KeyModifiers::CONTROL) {
                return self.activate(Action::Clear);
            }
            if key.code == Enter
                && key.modifiers.contains(KeyModifiers::CONTROL)
                && !query.trim().is_empty()
                && self.kind.tiles().is_empty()
            {
                return Selected(Pick::Font {
                    target: *target,
                    family: Some(query.trim().into()),
                });
            }
        }
        let i = self.selected();
        let lanes = self.kind.columns();
        match key.code {
            Esc => return Cancelled,
            Enter => {
                return self.activate(if self.custom {
                    Action::Apply
                } else {
                    Action::Item(i)
                })
            }
            Tab | BackTab => {
                let backwards = key.code == BackTab || key.modifiers.contains(KeyModifiers::SHIFT);
                match self.kind {
                    Font { target, .. } => {
                        return self.activate(Action::Tab(
                            (target as usize + if backwards { 2 } else { 1 }) % 3,
                        ))
                    }
                    Styles { tab, .. } => return self.activate(Action::Tab(1 - tab as usize)),
                    TableGrid { .. } if self.custom && self.second == backwards => {
                        self.focus_input(!self.second)
                    }
                    _ if self.custom => self.select(i),
                    TableGrid { .. } => self.focus_input(backwards),
                    FontSize { .. } | ZoomMenu { .. } | ColorSwatch { .. } => {
                        self.focus_input(false)
                    }
                    _ => {}
                }
            }
            Up | Down | PageDown | PageUp | Home | End | Left | Right
                if matches!(key.code, Up | Down | PageUp | PageDown)
                    || (!self.custom && lanes > 1)
                    || (!self.custom && self.kind.input(false).is_none()) =>
            {
                let count = if lanes == 10 {
                    80
                } else {
                    self.kind.tiles().len()
                };
                let last = count.saturating_sub(1);
                let step = if matches!(key.code, PageUp | PageDown) {
                    lanes * usize::from(self.rect.height.saturating_sub(4).max(1))
                } else {
                    lanes
                };
                let next = match key.code {
                    Home => 0,
                    End => last,
                    Up | PageUp => i.saturating_sub(step).max(i % lanes),
                    Down | PageDown => {
                        if i + step <= last {
                            i + step
                        } else if i / lanes < last / lanes {
                            last
                        } else {
                            i
                        }
                    }
                    Right if i % lanes + 1 < lanes => i + 1,
                    Left if !i.is_multiple_of(lanes) => i - 1,
                    _ => i,
                };
                self.select(next.min(last));
            }
            _ => {
                let ime = matches!(self.kind, Font { .. } | Styles { .. });
                if let Some(s) = self.kind.input(self.second) {
                    if self.editor.edit(s, key, ime) {
                        self.after_edit()
                    }
                }
            }
        }
        Pending
    }

    pub fn handle_mouse(&mut self, event: MouseEvent) -> PopoverOutcome {
        use MouseButton::Left;
        use MouseEventKind::*;
        let (x, y) = (event.column, event.row);
        let hit = self.hits.hit(x, y);
        let inside = self.rect.contains((x, y).into());
        if let TableGrid { dragging, .. } = &mut self.kind {
            if event.kind == Up(Left) && *dragging {
                *dragging = false;
                return if let Some(action @ Action::Item(_)) = hit {
                    self.activate(action)
                } else {
                    Cancelled
                };
            }
            if let Some(Action::Item(i)) = hit {
                if event.kind == Down(Left) {
                    *dragging = true
                }
                if matches!(event.kind, Drag(Left) | Down(Left))
                    || (event.kind == Moved && !self.custom)
                {
                    self.select(i);
                    return Pending;
                }
            }
        }
        match event.kind {
            Down(_) if !inside => return Cancelled,
            Down(Left) => {
                if let Some(a) = hit {
                    let old_caret = self.editor.caret;
                    let (custom, old_second) = self.input_mode();
                    let editing = custom || matches!(self.kind, Font { .. } | Styles { .. });
                    let result = self.activate(a);
                    if let Action::Input(second) = a {
                        self.editor.caret = if editing && second == old_second {
                            old_caret
                        } else {
                            0
                        };
                        let r = self.hits.find_rect(|v| *v == a).unwrap();
                        if let Some(s) = self.kind.input(second) {
                            self.editor.click(s, r, x, y, false);
                        }
                    }
                    return result;
                }
            }
            Moved if !self.custom => {
                if let Some(Action::Item(i)) = hit {
                    self.select(i)
                }
            }
            ScrollUp | ScrollDown if inside => {
                return self.handle_key(KeyEvent::new(
                    if event.kind == ScrollUp {
                        KeyCode::Up
                    } else {
                        KeyCode::Down
                    },
                    KeyModifiers::NONE,
                ))
            }
            _ => {}
        }
        Pending
    }

    pub fn render(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        s: &FrameStyles,
        hits: &mut HitMap<ChromeHit>,
    ) -> Rect {
        let mut targets = std::mem::take(&mut self.hits);
        targets.clear();
        self.editor.cursor = None;
        let (tiles, i) = self.tiles_and_selection();
        let lanes = self.kind.columns();
        let table = matches!(self.kind, TableGrid { .. });
        let rows = if table {
            8
        } else {
            tiles.len().div_ceil(lanes).max(1)
        };
        let mut tabs: &[&str] = &[];
        let mut active_tab = 0;
        let mut footer = 0;
        let mut header = 0;
        let mut width = 40;
        let mut buttons: &[(&str, Action)] = &[];
        let title = match &self.kind {
            Menu { title, .. } | SimpleChoices { title, .. } => {
                width = tiles
                    .iter()
                    .map(|t| t.label.width() + 6)
                    .max()
                    .unwrap_or(0)
                    .clamp(28, 76) as u16;
                title.clone()
            }
            Font {
                target,
                current,
                installed,
                ..
            } => {
                tabs = &["[Latin]", "[East Asia]", "[Both]"];
                active_tab = *target as usize;
                header = 2;
                width = 55;
                if *target == FontTarget::EastAsia {
                    buttons = &[("[Clear EA]", Action::Clear)];
                    footer = 1
                }
                let name = current.as_deref().unwrap_or_default();
                let missing = current.as_ref().is_some_and(|v| !installed.contains(v));
                format!(
                    "Font  {name}{}",
                    if missing { " (unavailable)" } else { "" }
                )
            }
            Styles { tab, .. } => {
                tabs = &["[Paragraph]", "[Character]"];
                active_tab = *tab as usize;
                header = 2;
                footer = 1;
                width = 48;
                buttons = &[
                    ("[+ New]", Action::New),
                    ("[Edit]", Action::Edit),
                    ("[Doc defaults]", Action::Defaults),
                ];
                "Styles".into()
            }
            FontSize {
                current_half_pt, ..
            } => {
                footer = 1;
                format!(
                    "Font size  {}",
                    current_half_pt.map_or(String::new(), |v| format!("{} pt", v as f32 / 2.))
                )
            }
            ZoomMenu { current_pct, .. } => {
                footer = 1;
                format!("Zoom  {current_pct}%")
            }
            ColorSwatch { target, .. } => {
                footer = 1;
                width = 48;
                buttons = &[("[Auto]", Action::Auto), ("[Clear]", Action::Clear)];
                let group = match i {
                    0..24 => "Theme",
                    24..32 => "Standard",
                    _ => "Recent",
                };
                format!("{target:?}  {group}  {}", tiles[i].label)
            }
            HighlightSwatch { .. } => {
                width = 58;
                "Highlight".into()
            }
            UnderlineStyle { .. } => "Underline".into(),
            ListGallery { .. } => {
                width = 47;
                "Lists".into()
            }
            MarkupMenu { .. } => "Markup".into(),
            TableGrid {
                hover_cols,
                hover_rows,
                ..
            } => {
                width = 34;
                footer = 1;
                format!("Table  {hover_cols} columns × {hover_rows} rows")
            }
        };
        let h = rows.min(u16::MAX as usize - 6) as u16 + 2 + header + footer;
        let r = place_popover(area.intersection(buf.area), self.anchor, width, h);
        self.set_pixel_layout(r, targets);
        let body = draw_elevated_card(
            buf,
            r,
            self.error.unwrap_or(&title),
            self.error.map(|_| s.accent),
            s,
        );
        if body.is_empty() {
            self.rect = Rect::ZERO;
            return self.rect;
        }
        if r.width >= 8 && s.use_tonal_chrome() {
            self.hits.add_line(r.right() - 5, r.y, 3, Action::Close);
        }
        if header > 0 {
            let mut line = row(body, body.y);
            paint(buf, take(&mut line, 8), "Search", s.muted);
            let value = self.kind.input(false).unwrap();
            self.editor.draw(buf, line, value, s, true, false);
            self.hits.push(line, Action::Input(false));
            let mut line = row(body, body.y + 1);
            for (j, label) in tabs.iter().enumerate() {
                let tab = take(&mut line, label.width() as u16 + 1);
                paint(
                    buf,
                    tab,
                    label,
                    if active_tab == j {
                        s.active_pill
                    } else {
                        s.pill
                    },
                );
                self.hits.push(tab, Action::Tab(j));
            }
        }
        let visible = usize::from(body.height.saturating_sub(header + footer));
        let start = self.scroll_start(i, rows, visible);
        let cell_w = if table { 3 } else { body.width / lanes as u16 };
        for n in start..(start + visible * lanes).min(if table { 80 } else { tiles.len() }) {
            let (dx, dy) = ((n % lanes) as u16 * cell_w, ((n - start) / lanes) as u16);
            let cell = Rect::new(body.x.saturating_add(dx), body.y + header + dy, cell_w, 1)
                .intersection(body);
            if table {
                let filled = n % 10 <= i % 10 && n / 10 <= i / 10;
                paint(
                    buf,
                    cell,
                    if filled { "██ " } else { "·· " },
                    if i == n {
                        s.selected
                    } else if filled {
                        s.accent
                    } else {
                        s.muted
                    },
                );
            } else if let Some(t) = tiles.get(n) {
                let mut style = if !t.enabled {
                    s.muted
                } else if n == i {
                    s.selected
                } else {
                    s.body
                };
                let marker = if n == i {
                    ">"
                } else if t.active {
                    "✓"
                } else {
                    " "
                };
                let mut label = format!("{marker} {}", t.label);
                if let Some(Color::Rgb(r, g, b)) = t.color {
                    let ink = if 299 * r as u32 + 587 * g as u32 + 114 * b as u32 > 128000 {
                        Color::Black
                    } else {
                        Color::White
                    };
                    style = style.bg(Color::Rgb(r, g, b)).fg(ink);
                    if lanes == 8 {
                        label = format!("{marker}{}", if t.active { "✓" } else { " " });
                    }
                }
                if matches!(&t.pick,Pick::Style(e) if e.heading_level.is_some()) {
                    style = style.add_modifier(Modifier::BOLD)
                }
                paint(buf, cell, &label, style);
            }
            self.hits.push(cell, Action::Item(n));
            hits.push(cell, ChromeHit::PopoverItem(n));
        }
        if tiles.is_empty() && !table && visible > 0 {
            paint(buf, row(body, body.y + header), "No matches", s.muted)
        }
        if footer > 0 {
            let mut line = row(body, body.bottom() - 1);
            for &(label, a) in buttons {
                let button = take(&mut line, label.width() as u16 + 1);
                paint(buf, button, label, s.pill);
                self.hits.push(button, a);
            }
            if header == 0 {
                let input_w = line.width.saturating_sub(8) / if table { 2 } else { 1 };
                for second in [false, true].into_iter().take(if table { 2 } else { 1 }) {
                    let mut field = take(&mut line, input_w);
                    let label = if table {
                        if second {
                            "Rows "
                        } else {
                            "Cols "
                        }
                    } else {
                        "Custom "
                    };
                    paint(buf, take(&mut field, label.len() as u16), label, s.muted);
                    let value = self.kind.input(second).unwrap();
                    self.editor.draw(
                        buf,
                        field,
                        value,
                        s,
                        self.custom && self.second == second,
                        false,
                    );
                    self.hits.push(field, Action::Input(second));
                }
                paint(
                    buf,
                    line,
                    if table { "[Insert]" } else { "[Apply]" },
                    s.active_pill,
                );
                self.hits.push(line, Action::Apply);
            }
        }
        r
    }
}

#[derive(Default)]
pub struct SelectionMiniBar {
    selection: Option<Rect>,
}
impl SelectionMiniBar {
    pub(super) fn selection(&self) -> Option<Rect> {
        self.selection
    }

    pub(super) fn placement(&self, area: Rect, w: u16, h: u16, overlays: &[Rect]) -> Rect {
        let Some(sel) = self.selection() else {
            return Rect::ZERO;
        };
        let y = if sel.y.saturating_sub(area.y) >= h {
            sel.y - h
        } else {
            sel.bottom()
        };
        let r = anchored_popup_rect(area, (sel.x, y), w, h);
        if r.width < w || r.y != y || overlays.iter().any(|o| r.intersects(*o)) {
            return Rect::ZERO;
        }
        r
    }

    pub fn show(&mut self, selection: Rect) {
        self.selection = (!selection.is_empty()).then_some(selection)
    }
    pub fn dismiss(&mut self) {
        self.selection = None
    }
    pub fn handle_key(&mut self, key: KeyEvent) {
        if is_actionable_key(key)
            && (matches!(
                key.code,
                KeyCode::Esc | KeyCode::Backspace | KeyCode::Delete | KeyCode::Enter
            ) || bitefoundry_tui_chrome::printable_text_char(key).is_some())
        {
            self.dismiss()
        }
    }
    pub fn render(
        &self,
        buf: &mut Buffer,
        area: Rect,
        s: &FrameStyles,
        hits: &mut HitMap<ChromeHit>,
        overlays: &[Rect],
    ) -> Rect {
        use RibbonCommand::*;
        let buttons = [
            ("[B]", Bold),
            ("[I]", Italic),
            ("[U▾]", UnderlineStyle),
            ("[A▾]", TextColor),
            ("[🖍▾]", Highlight),
            ("[+Cmt]", AddComment),
            ("[Copy]", Copy),
            ("[Cut]", Cut),
            ("[Paste]", Paste),
        ];
        let w = buttons
            .iter()
            .map(|(label, _)| label.width() as u16 + 1)
            .sum::<u16>()
            - 1;
        let r = self.placement(area.intersection(buf.area), w, 1, overlays);
        if r.is_empty() {
            return Rect::ZERO;
        }
        fill_surface(buf, r, s.elevated);
        let mut line = r;
        for (label, cmd) in buttons {
            let button = take(&mut line, label.width() as u16);
            paint(buf, button, label, s.pill);
            hits.push(button, ChromeHit::MiniBar(cmd));
            take(&mut line, 1);
        }
        r
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindAction {
    Pending,
    Changed,
    Next,
    Previous,
    Replace,
    ReplaceAll,
    Close,
}
#[derive(Default)]
pub struct FindBar {
    pub query: String,
    pub replacement: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub show_replace: bool,
    pub in_replace: bool,
    pub current: usize,
    pub total: usize,
    pub editor: Editor,
    inputs: [Rect; 2],
}
impl FindBar {
    pub(super) fn input_rect(&self, replace: bool) -> Rect {
        self.inputs[replace as usize]
    }
    pub(super) fn set_input_rect(&mut self, replace: bool, rect: Rect) {
        self.inputs[replace as usize] = rect;
    }

    fn focus(&mut self, replace: bool) {
        self.editor.flush();
        self.in_replace = replace;
        self.show_replace |= replace;
        self.editor.caret = if replace {
            self.replacement.len()
        } else {
            self.query.len()
        };
    }
    fn change(&self) -> FindAction {
        if self.in_replace {
            FindAction::Pending
        } else {
            FindAction::Changed
        }
    }
    pub fn handle_paste(&mut self, value: &str) -> FindAction {
        self.editor.paste(
            if self.in_replace {
                &mut self.replacement
            } else {
                &mut self.query
            },
            value,
            false,
        );
        self.change()
    }
    pub fn handle_key(&mut self, key: KeyEvent) -> FindAction {
        use FindAction::*;
        if !is_actionable_key(key) || toggle_ime(&mut self.editor, key) {
            return Pending;
        }
        let action = match key.code {
            KeyCode::Esc => Close,
            KeyCode::Tab | KeyCode::BackTab => {
                self.focus(!self.in_replace);
                Pending
            }
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => Previous,
            KeyCode::Enter if self.in_replace => Replace,
            KeyCode::Enter => Next,
            KeyCode::Char('a' | 'A') if key.modifiers.contains(KeyModifiers::ALT) => {
                self.show_replace = true;
                ReplaceAll
            }
            _ => {
                let s = if self.in_replace {
                    &mut self.replacement
                } else {
                    &mut self.query
                };
                return if self.editor.edit(s, key, true) {
                    self.change()
                } else {
                    Pending
                };
            }
        };
        self.editor.flush();
        action
    }
    /// Pass the FindControl hit from the frame. Non-bar clicks stay with the canvas.
    pub fn click(&mut self, control: &str, x: u16, y: u16) -> FindAction {
        use FindAction::*;
        self.editor.flush();
        match control {
            "find" | "with" => {
                let replace = control == "with";
                if self.in_replace != replace {
                    self.focus(replace);
                    self.editor.caret = 0;
                }
                self.editor.click(
                    if replace {
                        &self.replacement
                    } else {
                        &self.query
                    },
                    self.input_rect(replace),
                    x,
                    y,
                    false,
                );
                Pending
            }
            "prev" => Previous,
            "next" => Next,
            "replace" => Replace,
            "all" => ReplaceAll,
            "close" => Close,
            "case" => {
                self.case_sensitive ^= true;
                Changed
            }
            "word" => {
                self.whole_word ^= true;
                Changed
            }
            "more" => {
                self.show_replace ^= true;
                self.focus(self.show_replace);
                Pending
            }
            _ => Pending,
        }
    }
    pub fn render(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        s: &FrameStyles,
        hits: &mut HitMap<ChromeHit>,
    ) -> Rect {
        let area = area.intersection(buf.area);
        let w = area.width.min(78);
        let r = Rect::new(
            area.right() - w,
            area.y,
            w,
            area.height.min(1 + self.show_replace as u16),
        );
        fill_surface(buf, r, s.elevated);
        let count = format!(" {}/{} ", self.current, self.total);
        let buttons = [
            ("prev", "[Prev]", false),
            ("next", "[Next]", false),
            ("case", "[Aa]", self.case_sensitive),
            ("word", "[Word]", self.whole_word),
            ("more", "[More]", self.show_replace),
            ("close", "[x]", false),
        ];
        let replace = [
            ("replace", "[Replace]", false),
            ("all", "[Replace All]", false),
        ];
        let field_w = w
            .saturating_sub(
                5 + count.len() as u16 + buttons.iter().map(|b| b.1.len() as u16).sum::<u16>(),
            )
            .max(1);
        for n in 0..r.height {
            let second = n == 1;
            let mut line = row(r, r.y + n);
            paint(
                buf,
                take(&mut line, 5),
                if second { "With" } else { "Find" },
                s.accent,
            );
            let field = take(&mut line, field_w);
            self.set_input_rect(second, field);
            hits.push(
                field,
                ChromeHit::FindControl(if second { "with" } else { "find" }),
            );
            self.editor.draw(
                buf,
                field,
                if second {
                    &self.replacement
                } else {
                    &self.query
                },
                s,
                self.in_replace == second,
                false,
            );
            if !second {
                paint(buf, take(&mut line, count.len() as u16), &count, s.muted)
            }
            for &(key, label, active) in if second { &replace[..] } else { &buttons[..] } {
                let button = take(&mut line, label.len() as u16);
                paint(
                    buf,
                    button,
                    label,
                    if active { s.active_pill } else { s.pill },
                );
                hits.push(button, ChromeHit::FindControl(key));
            }
        }
        r
    }
}
