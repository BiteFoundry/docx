//! Canvas document model: blocks with stable identity, paragraph editing on run data, and the
//! diff that turns the edited document into save operations.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock, PoisonError};

use bitefoundry_docx::numbering::format_counter;
use bitefoundry_docx::{
    BodyBlock, BorderSpec, CellBorders, CellFormat, CellVAlign, DocEdit, DocStats, DocTarget,
    DocxDocument, DocxError, InlineSegment, ListKind, ListMarker, ListSpec, PageFieldKind,
    ParagraphAlign, ParagraphBorders, ParagraphData, ParagraphIndent, ParagraphSpacing, PropChange,
    RevisionKind, RowHeight, StyledRunInput, TabAlign, TabLeader, TabStop, TableCellData,
    TableCellResolvedStyle, TableData, TableFormat, TableWidth, VertAlign, WatermarkSpec,
};
use cosmic_text::skrifa::{
    instance::{LocationRef, Size},
    raw::TableProvider,
    FontRef, GlyphId, MetadataProvider,
};
use cosmic_text::{
    fontdb, Action, Align, Attrs, AttrsList, Buffer, BufferLine, Color, Cursor, Edit, Editor,
    Family, FontSystem, LayoutRun, LineEnding, Metrics, Selection, Shaping, Style, Weight,
};

use super::chart_render::{chart_figure, ChartFigure};
use super::image::{CachedImagePayload, ImageItem, EMU_PER_PX, IMAGE_GAP};
use super::math_layout::{layout_equation, MathBox};
use super::paginate::{
    chart_lines, first_text_px, story_para, ResolvedStoryPara, EQUATION_PAD_PX, FLOAT_PAD_PX,
};
use super::table::{CellChild, TableBlock, TableCellBlock, TableRowBlock};
use super::undo::{UndoBlockData, UndoCell, UndoCellPara, UndoPara, UndoRow};

/// Identity of a block that survives edits, undo and saves; paths are derived from it at save.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlockId(pub u64);

pub const DEFAULT_FONT: &str = "Malgun Gothic";
/// The proportional families that set text whose own font is unset or not installed, in order
/// of preference.
const DEFAULT_FAMILIES: [&str; 7] = [
    DEFAULT_FONT,
    "맑은 고딕",
    "Carlito",
    "Liberation Sans",
    "Apple SD Gothic Neo",
    "Noto Sans CJK KR",
    "DejaVu Sans",
];

/// A font system over the fonts of the host and of `--font-dir`, which are found and read once
/// per process.
pub fn shared_font_system() -> FontSystem {
    static SYSTEM: OnceLock<(String, fontdb::Database)> = OnceLock::new();
    let (locale, db) = SYSTEM.get_or_init(|| {
        let (locale, mut db) = FontSystem::new().into_locale_and_db();
        crate::fonts::load_font_dir(&mut db);
        (locale, db)
    });
    FontSystem::new_with_locale_and_db(locale.clone(), db.clone())
}

/// The font families of a host by lowercase name, each as its font file spells it: the font
/// database and the shaper match a family name letter for letter.
pub struct InstalledFonts(HashMap<String, String>);

impl InstalledFonts {
    /// The families of `fonts`, listed once for each number of faces a font system holds.
    pub fn of(fonts: &FontSystem) -> &'static Self {
        static SEEN: Mutex<Vec<(usize, &'static InstalledFonts)>> = Mutex::new(Vec::new());
        let faces = fonts.db().len();
        let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(&(_, known)) = seen.iter().find(|known| known.0 == faces) {
            return known;
        }
        let mut names = HashMap::new();
        for (name, _) in fonts.db().faces().flat_map(|face| &face.families) {
            names
                .entry(name.to_lowercase())
                .or_insert_with(|| name.clone());
        }
        let known: &'static Self = Box::leak(Box::new(Self(names)));
        seen.push((faces, known));
        known
    }

    /// The family that draws text set in font `requested`: that font when it is installed,
    /// however its name is capitalised, else the first installed font of its kind, else the
    /// default family. Only what is drawn takes it; the runs keep the font as written.
    pub fn family(&'static self, requested: Option<&str>) -> Family<'static> {
        let installed = |name: &str| self.0.get(&name.to_lowercase()).map(String::as_str);
        if let Some(own) = requested.and_then(installed) {
            return Family::Name(own);
        }
        let korean = &["맑은 고딕", DEFAULT_FONT, "NanumGothic", "나눔고딕"];
        let kind: &[&str] = match requested.map(str::to_lowercase).as_deref() {
            Some("aptos") => &["Calibri", "Carlito", "Liberation Sans", "DejaVu Sans"],
            Some("calibri") => &["Carlito", "Liberation Sans", "DejaVu Sans", "Noto Sans"],
            Some("cambria") => &["Caladea", "Liberation Serif", "DejaVu Serif"],
            Some("arial" | "helvetica") => &["Liberation Sans", "Carlito", "DejaVu Sans"],
            Some("times new roman" | "times") => &["Liberation Serif", "Caladea", "DejaVu Serif"],
            Some("courier new" | "consolas") => &["Liberation Mono", "DejaVu Sans Mono"],
            Some("batang" | "바탕") => &["Batang", "바탕", "Noto Serif CJK KR", "NanumMyeongjo"],
            Some("gulim" | "굴림") => &["Gulim", "굴림"],
            Some("dotum" | "돋움") => &["Dotum", "돋움"],
            Some("malgun gothic" | "맑은 고딕") => korean,
            _ => &[],
        };
        let first = |names: &[&str]| names.iter().find_map(|name| installed(name));
        let family = first(kind).or_else(|| match kind.first() {
            Some(&"Gulim" | &"Dotum" | &"맑은 고딕") => {
                first(korean).or_else(|| first(&["Noto Sans CJK KR", "Apple SD Gothic Neo"]))
            }
            _ => None,
        });
        match family {
            Some(name) => Family::Name(name),
            None if kind.first() == Some(&"Liberation Mono") => Family::Monospace,
            None => first(&DEFAULT_FAMILIES).map_or(Family::SansSerif, Family::Name),
        }
    }
}
pub const DEFAULT_HALF_PT: u16 = 22;
/// Vertical gap between blocks in pixels.
pub const BLOCK_GAP: i32 = 8;
/// Ink of text that sets no colour, on light paper and in print.
pub const INK: Color = Color::rgb(0x1E, 0x29, 0x3B);
pub const PREEDIT_COLOR: Color = Color::rgb(0x1D, 0x4E, 0xD8);
/// Colour of hyperlink text that has no colour of its own.
pub const LINK_COLOR: Color = Color::rgb(0x1D, 0x4E, 0xD8);
/// Hanging indent of one list level in pixels; the marker is drawn in it.
pub const LIST_INDENT: i32 = 24;
/// Height of the strip a page break takes above its paragraph.
pub const PAGE_BREAK_H: i32 = 22;
/// `w:highlight` names and the pastel each is painted with; an unknown name gets the first.
pub const HIGHLIGHTS: [(&str, [u8; 4]); 16] = [
    ("yellow", [0xFE, 0xF0, 0x8A, 0xFF]),
    ("green", [0xBB, 0xF7, 0xD0, 0xFF]),
    ("cyan", [0xA5, 0xF3, 0xFC, 0xFF]),
    ("magenta", [0xF5, 0xD0, 0xFE, 0xFF]),
    ("blue", [0xBF, 0xDB, 0xFE, 0xFF]),
    ("red", [0xFE, 0xCA, 0xCA, 0xFF]),
    ("lightGray", [0xE2, 0xE8, 0xF0, 0xFF]),
    ("darkBlue", [0x00, 0x00, 0x80, 0xFF]),
    ("darkCyan", [0x00, 0x80, 0x80, 0xFF]),
    ("darkGreen", [0x00, 0x80, 0x00, 0xFF]),
    ("darkMagenta", [0x80, 0x00, 0x80, 0xFF]),
    ("darkRed", [0x80, 0x00, 0x00, 0xFF]),
    ("darkYellow", [0x80, 0x80, 0x00, 0xFF]),
    ("darkGray", [0x80, 0x80, 0x80, 0xFF]),
    ("black", [0x00, 0x00, 0x00, 0xFF]),
    ("white", [0xFF, 0xFF, 0xFF, 0xFF]),
];
/// Text colour of a tracked insertion and of a tracked deletion in [`MarkupView::All`].
pub const INSERTED_COLOR: Color = Color::rgb(0x1D, 0x4E, 0xD8);
pub const DELETED_COLOR: Color = Color::rgb(0xB9, 0x1C, 0x1C);

/// How tracked changes are shown, cycled by `Alt+M`. It never changes what is edited or saved.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MarkupView {
    /// A red bar beside each paragraph that has tracked changes.
    #[default]
    Simple,
    /// The bar, with insertions underlined in blue and deletions struck through in crimson.
    All,
    /// The text as if every change was accepted, without any mark.
    NoMarkup,
    /// The pre-edit text and tracked table rows, without any mark.
    Original,
}
impl MarkupView {
    pub(crate) fn bars(self) -> bool {
        matches!(self, Self::Simple | Self::All)
    }
}

const META_DOUBLE_STRIKE: usize = 1 << 8;
// Bits 13..37 contain the RGB shading. The next bit is single strike,
// followed by four bits for the underline pattern (including IME preedit).
const META_STRIKE: usize = 1 << 37;
const UNDERLINE: usize = 1 << 38;
const PREEDIT: usize = 8 * UNDERLINE;

fn underline(run: &StyledRunInput) -> usize {
    UNDERLINE
        * match run.underline_style.as_deref() {
            Some("none") => 0,
            Some("double") => 2,
            Some("dotted") => 3,
            Some("dash") => 4,
            Some("wave") => 5,
            Some("thick") => 6,
            Some("words") => 7,
            Some(_) => 1,
            None => usize::from(run.underline || run.hyperlink.is_some()),
        }
}

fn script_shift(meta: usize) -> f32 {
    match meta & 3 {
        1 => -0.22,
        2 => 0.16,
        _ => 0.,
    }
}

/// Generate identical stroke geometry for raster and vector painters. Keep the
/// phase of a patterned line across all glyphs with the same decoration.
pub(crate) fn decorations(
    run: &cosmic_text::LayoutRun<'_>,
    ink: Color,
    mut draw: impl FnMut(i32, i32, u32, u32, Color),
) {
    let mut rest = run.glyphs;
    while let Some(first) = rest.first() {
        let meta = first.metadata;
        let style = meta / UNDERLINE;
        if style == 0 && meta & (META_STRIKE | META_DOUBLE_STRIKE) == 0 {
            rest = &rest[1..];
            continue;
        }
        let space = |g: &cosmic_text::LayoutGlyph| {
            style == 7
                && run
                    .text
                    .get(g.start..g.end)
                    .is_some_and(|s| s.trim().is_empty())
        };
        let n = rest
            .iter()
            .take_while(|g| {
                g.metadata == meta
                    && g.color_opt == first.color_opt
                    && g.font_size == first.font_size
                    && space(g) == space(first)
            })
            .count();
        let span = &rest[..n];
        rest = &rest[n..];
        let x = (first.x.round() as i32).clamp(0, MAX_PAGE_PX);
        let end = span
            .last()
            .map_or(x, |g| (g.x + g.w).round() as i32)
            .min(MAX_PAGE_PX);
        if end <= x {
            continue;
        }
        let color = first.color_opt.unwrap_or(ink);
        let size = first.font_size;
        let thickness = (size / 16.).round().max(1.) as i32;
        let base = (run.line_y + script_shift(meta) * run.line_height).round() as i32;
        let mut line = |y, style, color| {
            let (length, step) = match style {
                3 => (thickness, 3 * thickness),
                4 => (4 * thickness, 6 * thickness),
                5 => (1, 1),
                _ => (end - x, end - x),
            };
            for at in (x..end).step_by(step.max(1) as usize) {
                let wave = if style == 5 {
                    [0, 1, 2, 1, 0, -1, -2, -1][((at - x) / thickness % 8) as usize]
                } else {
                    0
                };
                let h = if style == 6 { 2 * thickness } else { thickness };
                draw(at, y + wave, length.min(end - at) as u32, h as u32, color);
                if style == 2 {
                    draw(at, y + 2 * thickness, length as u32, h as u32, color);
                }
            }
        };
        if style != 0 && !space(first) {
            line(
                base + 2 * thickness,
                style,
                if meta & PREEDIT != 0 {
                    PREEDIT_COLOR
                } else {
                    color
                },
            );
        }
        let mid = base - (size * 0.3).round() as i32;
        if meta & META_DOUBLE_STRIKE != 0 {
            line(mid - thickness, 2, color);
        } else if meta & META_STRIKE != 0 {
            line(mid, 1, color);
        }
    }
}

/// Glyph tag bit of bold text, which the painter thickens when the font has no bold face.
pub const META_BOLD: usize = 1 << 9;
/// Glyph tag bit of a tab. A tab is shaped as a space whose advance is the way to its tab stop,
/// so painting, hit-testing and the PDF all read the same glyph positions.
pub const META_TAB: usize = 1 << 7;
/// Glyph tag bits 10-11: the leader that fills a tab. Bit 12 marks run shading, whose RGB is in
/// bits 13-36 (the tag is 64 bits wide on every platform the app ships for).
const LEADER_SHIFT: u32 = 10;
const META_SHADE: usize = 1 << 12;
const SHADE_SHIFT: u32 = 13;

/// The leader of the tab a glyph with tag `metadata` stands for.
pub fn glyph_leader(metadata: usize) -> TabLeader {
    match (metadata >> LEADER_SHIFT) & 3 {
        _ if metadata & META_TAB == 0 => TabLeader::None,
        1 => TabLeader::Dot,
        2 => TabLeader::Hyphen,
        3 => TabLeader::Underscore,
        _ => TabLeader::None,
    }
}

/// The run shading (`w:rPr/w:shd`) behind a glyph with tag `metadata`.
pub fn glyph_shading(metadata: usize) -> Option<[u8; 4]> {
    let rgb = metadata >> SHADE_SHIFT;
    let byte = |shift: u32| (rgb >> shift) as u8;
    (metadata & META_SHADE != 0).then(|| [byte(16), byte(8), byte(0), 0xFF])
}

/// The `w:highlight` pastel behind a glyph with tag `metadata`.
pub fn glyph_highlight(metadata: usize) -> Option<[u8; 4]> {
    let index = (metadata >> 2 & 0x1F).checked_sub(1)?;
    HIGHLIGHTS.get(index).map(|h| h.1)
}

/// Where the look of a paragraph's text comes from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StyleLook {
    /// Made on the canvas: a heading is bold, in the size of its level where a run sets none.
    #[default]
    Fresh,
    /// As loaded: the runs carry what the paragraph style resolves to, bold or not.
    File,
    /// Given another style since it was loaded: a heading is bold and in the size of its level,
    /// until a save loads what the style really resolves to.
    Restyled,
}

/// What shapes the runs of one paragraph, beyond the runs themselves.
#[derive(Clone, Copy)]
struct ParaCx<'a> {
    heading: Option<u8>,
    cell: CellText<'a>,
    look: StyleLook,
    fonts: &'static InstalledFonts,
}

/// `ch` as capitals show it. A letter whose capital takes another number of bytes stays as it
/// is, so an offset in the text that is drawn is the same offset in the text that is edited.
fn capital(ch: char) -> char {
    let mut upper = ch.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(up), None) if up.len_utf8() == ch.len_utf8() => up,
        _ => ch,
    }
}

/// The text that is drawn for `runs`: capitals for `caps` and `smallCaps` and a space for each
/// tab, byte for byte as long as the text of the runs, which keeps the characters as typed.
pub fn shown_text(runs: &[StyledRunInput]) -> String {
    let mut out = String::new();
    for run in runs {
        let upper = run.caps || run.small_caps;
        out.extend(run.text.chars().map(|ch| match ch {
            '\t' => ' ',
            ch if upper => capital(ch),
            ch => ch,
        }));
    }
    out
}

/// Adds to `spans` what is drawn for `text`, a part of `run` shaped with `attrs`. Capitals
/// replace the letters of `caps` and `smallCaps`, the small ones at four fifths of the size. With
/// `tabs`, each tab becomes a space that takes its advance (as letter spacing, in em) and its
/// leader from there; without, a tab stays a tab.
fn east_asian(ch: char) -> bool {
    matches!(ch as u32, 0x1100..=0x11ff | 0x2e80..=0xa4cf | 0xa960..=0xa97f |
        0xac00..=0xd7ff | 0xf900..=0xfaff | 0xfe10..=0xfe4f | 0xff01..=0xffef |
        0x1b000..=0x1b2ff | 0x20000..=0x323af)
}

fn push_spans<'a>(
    spans: &mut Vec<(String, Attrs<'a>)>,
    text: &str,
    run: &StyledRunInput,
    attrs: &Attrs<'a>,
    ea: Option<Family<'a>>,
    mut tabs: Option<&mut dyn Iterator<Item = (f32, TabLeader)>>,
) {
    let small = |ch: char| run.small_caps && ch.is_lowercase() && capital(ch) != ch;
    let mut last = None;
    for ch in text.chars() {
        let tab = ch == '\t' && tabs.is_some();
        let class = if unicode_normalization::char::is_combining_mark(ch) {
            last.unwrap_or((false, false, false))
        } else {
            (tab, small(ch), ea.is_some() && east_asian(ch))
        };
        if tab || last != Some(class) {
            let mut attrs = attrs.clone();
            if let Some(tabs) = tabs.as_mut().filter(|_| tab) {
                let (em, leader) = tabs.next().unwrap_or((0.0, TabLeader::None));
                attrs.metadata |= META_TAB | (leader as usize) << LEADER_SHIFT;
                attrs = attrs.letter_spacing(em);
            } else if let Some(metrics) = attrs.metrics_opt.filter(|_| class.1) {
                let metrics = Metrics::from(metrics);
                attrs = attrs.metrics(Metrics::new(metrics.font_size * 0.8, metrics.line_height));
            }
            if let Some(family) = ea.filter(|_| class.2) {
                attrs = attrs.family(family);
            }
            if let (false, Some(twips), Some(metrics)) =
                (tab, run.letter_spacing_twips, attrs.metrics_opt)
            {
                let size = Metrics::from(metrics).font_size;
                if size > 0. {
                    attrs = attrs.letter_spacing(
                        (twips as f32 / 15.).clamp(-(MAX_PAGE_PX as f32), MAX_PAGE_PX as f32)
                            / size,
                    );
                }
            }
            spans.push((String::new(), attrs));
        }
        last = Some(class);
        let shown = match ch {
            _ if tab => ' ',
            ch if run.caps || run.small_caps => capital(ch),
            ch => ch,
        };
        if let Some((text, _)) = spans.last_mut() {
            text.push(shown);
        }
    }
}

/// The tab stops a paragraph's tabs go to, in pixels from its leading text margin.
struct TabGrid<'a> {
    stops: &'a [TabStop],
    /// Where the text of the paragraph starts, right of its indent.
    origin: f32,
    /// A hanging indent makes `origin` a stop of its own.
    hanging: bool,
    /// Distance between the automatic stops that follow the last custom one.
    default_px: f32,
}

impl TabGrid<'_> {
    /// The first stop right of `x`: its position, alignment and leader.
    fn next(&self, x: f32) -> (f32, TabAlign, TabLeader) {
        let custom = self.stops.iter().filter(|s| s.align != TabAlign::Clear);
        let custom = custom.map(|s| (s.pos_twips as f32 / 15.0, s.align, s.leader));
        let hanging = (self.origin, TabAlign::Left, TabLeader::None);
        let stops = custom.chain(self.hanging.then_some(hanging));
        let next = stops
            .filter(|s| s.0 > x + 0.5)
            .min_by(|a, b| a.0.total_cmp(&b.0));
        next.unwrap_or_else(|| {
            let at = (((x + 0.5) / self.default_px).floor() + 1.0) * self.default_px;
            (at, TabAlign::Left, TabLeader::None)
        })
    }
}

/// The letter spacing (in em) and the leader of every tab of `text`, in text order, that puts
/// what follows each tab on its stop of `grid`: starting at a left stop, centred on a centre
/// stop, ending at a right stop, with its first `.` (or its end) at a decimal stop, and never
/// left of where the tab begins. `buffer` is `text` shaped with the spacing `now`.
fn fit_tabs(
    buffer: &Buffer,
    text: &str,
    now: &[(f32, TabLeader)],
    grid: &TabGrid<'_>,
) -> Vec<(f32, TabLeader)> {
    let tabs: Vec<_> = text.match_indices('\t').map(|(i, _)| i).collect();
    let total = tabs.len();
    let mut fit: Vec<(f32, TabLeader)> = (0..total)
        .map(|k| now.get(k).copied().unwrap_or((0.0, TabLeader::None)))
        .collect();
    let mut line_starts = vec![0];
    for line in &buffer.lines {
        line_starts.push(line_starts.last().unwrap() + line_bytes(line));
    }
    for (i_line, run) in buffer.layout_runs().enumerate() {
        let glyphs = run.glyphs;
        let line_x = glyphs.first().map_or(0.0, |g| g.x);
        let line_start = line_starts.get(run.line_i).copied().unwrap_or(text.len());
        // How far the tabs before this one on the line move what follows them.
        let mut shift = 0.0;
        for (i, tab) in glyphs.iter().enumerate() {
            if tab.metadata & META_TAB == 0 {
                continue;
            }
            let at = (line_start + tab.start).min(text.len());
            let k = tabs.partition_point(|&i| i < at);
            let rest = &glyphs[i + 1..];
            let end = rest.iter().position(|g| g.metadata & META_TAB != 0);
            let segment = &rest[..end.unwrap_or(rest.len())];
            let width =
                |glyphs: &[cosmic_text::LayoutGlyph]| glyphs.iter().map(|g| g.w).sum::<f32>();
            let is_dot = |g: &cosmic_text::LayoutGlyph| run.text.get(g.start..g.end) == Some(".");
            let dot = segment.iter().position(is_dot).unwrap_or(segment.len());
            let start = grid.origin + line_offset(buffer, i_line) as f32 + tab.x - line_x + shift;
            let (stop, align, leader) = grid.next(start);
            let lead: f32 = match align {
                TabAlign::Left | TabAlign::Clear => 0.0,
                TabAlign::Center => width(segment) / 2.0,
                TabAlign::Right => width(segment),
                TabAlign::Decimal => width(&segment[..dot]),
            };
            let edge =
                (grid.origin + buffer.size().0.unwrap_or(f32::INFINITY)).min(MAX_PAGE_PX as f32);
            // An out-of-page stop would wrap away the space that carries its leader.
            let end = if stop > edge {
                edge - width(segment).ceil()
            } else {
                stop - lead
            };
            let advance = (end - start).clamp(0., MAX_PAGE_PX as f32);
            shift += advance - tab.w;
            // The space as its font draws it, without the spacing it was shaped with.
            let applied = now.get(k).map_or(0.0, |f| f.0);
            let space = tab.w - applied * tab.font_size;
            if let Some(slot) = fit.get_mut(k).filter(|_| tab.font_size > 0.0) {
                *slot = ((advance - space) / tab.font_size, leader);
            }
        }
    }
    fit
}

/// One tab leader of a shaped paragraph: where it runs on its visual line, in pixels from the
/// top-left of the text.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LeaderSpan {
    /// Index of the visual line among the layout runs of the buffer.
    pub line_idx: usize,
    pub x0_px: f32,
    pub x1_px: f32,
    pub baseline_y_px: f32,
    pub leader: TabLeader,
    /// Colour of the tab's run; `None` for the ink of what shows it.
    pub color: Option<Color>,
    pub font_size_px: f32,
}

impl LeaderSpan {
    /// The dots, dashes or rule of the leader as `(x, y, width, height)` in pixels. The canvas
    /// and the PDF both paint these, and dots line up from one line to the next.
    pub fn marks(&self) -> Vec<(f32, f32, f32, f32)> {
        let size = self.font_size_px;
        if !size.is_finite() || size <= 0. {
            return Vec::new();
        }
        let thick = (size / 12.0).max(1.0);
        let x0 = self.x0_px.max(0.) + size * 0.1;
        let x1 = self.x1_px.min(MAX_PAGE_PX as f32) - size * 0.1;
        let (w, period, y) = match self.leader {
            TabLeader::None => return Vec::new(),
            TabLeader::Underscore => {
                let rule = (x0, self.baseline_y_px + 1.0, x1 - x0, thick);
                return if x1 > x0 { vec![rule] } else { Vec::new() };
            }
            TabLeader::Dot => (thick, size * 0.3, self.baseline_y_px - thick),
            TabLeader::Hyphen => (size * 0.25, size * 0.45, self.baseline_y_px - size * 0.3),
        };
        let mut marks = Vec::new();
        if !period.is_finite() || period <= 0. {
            return marks;
        }
        let first = (x0 / period).ceil();
        for i in 0..4096 {
            let x = (first + i as f32) * period;
            if !x.is_finite() || x + w > x1 {
                break;
            }
            marks.push((x, y, w, thick));
        }
        marks
    }
}

/// The tab leaders of visual line `line_idx`, the layout run `run`, in text order.
pub fn run_leaders(run: &cosmic_text::LayoutRun<'_>, line_idx: usize) -> Vec<LeaderSpan> {
    let leaders = run.glyphs.iter().map(|g| (g, glyph_leader(g.metadata)));
    let spans = leaders.filter(|(_, leader)| *leader != TabLeader::None);
    let span = |(glyph, leader): (&cosmic_text::LayoutGlyph, TabLeader)| LeaderSpan {
        line_idx,
        x0_px: glyph.x,
        x1_px: (glyph.x + glyph.w).min(MAX_PAGE_PX as f32),
        baseline_y_px: run.line_y,
        leader,
        color: glyph.color_opt,
        font_size_px: glyph.font_size,
    };
    spans.map(span).collect()
}

/// The tab leaders of the shaped `buffer`, in line and text order.
pub fn leader_spans(buffer: &Buffer) -> Vec<LeaderSpan> {
    let runs = visual_runs(buffer, &[]).enumerate();
    runs.flat_map(|(i, run)| run_leaders(&run, i))
        .map(|mut span| {
            let delta = line_offset(buffer, span.line_idx) as f32;
            span.x0_px += delta;
            span.x1_px = (span.x1_px + delta).min(MAX_PAGE_PX as f32);
            span
        })
        .collect()
}

/// How the box of a paragraph (its shading and borders) meets its neighbours. Two paragraphs
/// one after the other with the same complete set of borders share one box: the upper one
/// draws no bottom border and the lower one no top border, and the `between` border, when the
/// set has one, is the single line between them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BoxJoin {
    /// The paragraph above has the same borders.
    pub above: bool,
    /// The paragraph below has the same borders; the gap down to its box, in pixels.
    pub below: Option<i32>,
}

/// Sets how the box of each paragraph joins its neighbours'. `None` stands for whatever else is
/// between two paragraphs, a table for one.
pub(super) fn join_boxes<'a>(paras: impl Iterator<Item = Option<&'a mut ParaBlock>>) {
    let mut above: Option<&mut ParaBlock> = None;
    for p in paras {
        let Some(p) = p else {
            above = None;
            continue;
        };
        p.join = BoxJoin::default();
        if let Some(up) = above.filter(|up| up.joins(p)) {
            up.join.below = Some(p.y_top - up.y_top - up.height);
            p.join.above = true;
        }
        above = Some(p);
    }
}

pub(super) const MAX_TWIPS: u32 = 31_680;
pub(super) const MAX_PAGE_PX: i32 = (MAX_TWIPS / 15) as i32;

pub(super) fn bounded_twips(t: u32) -> i32 {
    t.min(MAX_TWIPS) as i32
}

/// Twips to pixels at 96 dpi (1440 twips = 96 px).
pub fn twips_to_px(twips: i32) -> i32 {
    (twips as f32 / 15.0).round() as i32
}

fn same_style(a: &StyledRunInput, b: &StyledRunInput) -> bool {
    a.bold == b.bold
        && a.italic == b.italic
        && a.underline == b.underline
        && a.strike == b.strike
        && a.double_strike == b.double_strike
        && a.underline_style == b.underline_style
        && a.letter_spacing_twips == b.letter_spacing_twips
        && a.east_asia_font == b.east_asia_font
        && a.char_style == b.char_style
        && a.font == b.font
        && a.font_size_half_pt == b.font_size_half_pt
        && a.color == b.color
        && a.highlight == b.highlight
        && a.shading == b.shading
        && a.vert_align == b.vert_align
        && a.caps == b.caps
        && a.small_caps == b.small_caps
        && a.hyperlink == b.hyperlink
}

/// Drops empty runs and merges neighbours that share a style.
pub fn normalize_runs(runs: &mut Vec<StyledRunInput>) {
    let mut out: Vec<StyledRunInput> = Vec::with_capacity(runs.len());
    for run in runs.drain(..) {
        if run.text.is_empty() {
            continue;
        }
        match out.last_mut() {
            Some(last) if same_style(last, &run) => last.text.push_str(&run.text),
            _ => out.push(run),
        }
    }
    *runs = out;
}

pub fn runs_text(runs: &[StyledRunInput]) -> String {
    runs.iter().map(|r| r.text.as_str()).collect()
}

/// Makes `offset` a run boundary and returns the index of the first run at or after it.
fn split_runs_at(runs: &mut Vec<StyledRunInput>, offset: usize) -> usize {
    let mut start = 0;
    for i in 0..runs.len() {
        let end = start + runs[i].text.len();
        if offset == start {
            return i;
        }
        if offset < end {
            let at = runs[i].text.floor_char_boundary(offset - start);
            if at == 0 {
                return i;
            }
            let tail = runs[i].text.split_off(at);
            let mut right = runs[i].clone();
            right.text = tail;
            runs.insert(i + 1, right);
            return i + 1;
        }
        start = end;
    }
    runs.len()
}

/// Visible, editable runs of a paragraph. Deleted (`<w:del>`) text is never loaded, so an edit
/// cannot bring it back.
pub fn runs_from_paragraph(p: &ParagraphData) -> Vec<StyledRunInput> {
    runs_from_segments(&p.segments)
}

/// The editable runs of `segments`: everything but deleted text, page breaks and images.
pub fn runs_from_segments(segments: &[InlineSegment]) -> Vec<StyledRunInput> {
    let mut runs: Vec<StyledRunInput> = Vec::new();
    let push_char = |runs: &mut Vec<StyledRunInput>, ch: char| match runs.last_mut() {
        Some(last) => last.text.push(ch),
        None => runs.push(StyledRunInput {
            text: ch.to_string(),
            ..StyledRunInput::default()
        }),
    };
    for seg in segments {
        match seg {
            InlineSegment::Text {
                text,
                bold,
                italic,
                underline,
                strike,
                double_strike,
                underline_style,
                letter_spacing_twips,
                east_asia_font,
                char_style,
                font,
                font_size_half_pt,
                color,
                highlight,
                shading,
                vert_align,
                caps,
                small_caps,
                hyperlink,
            } => runs.push(StyledRunInput {
                text: text.clone(),
                bold: *bold,
                italic: *italic,
                underline: *underline,
                strike: *strike,
                double_strike: *double_strike,
                underline_style: underline_style.clone(),
                letter_spacing_twips: *letter_spacing_twips,
                east_asia_font: east_asia_font.clone(),
                char_style: char_style.clone(),
                font: font.clone(),
                font_size_half_pt: *font_size_half_pt,
                color: color.clone(),
                highlight: highlight.clone(),
                shading: shading.clone(),
                vert_align: *vert_align,
                caps: *caps,
                small_caps: *small_caps,
                hyperlink: hyperlink.clone(),
            }),
            InlineSegment::Inserted {
                text,
                font,
                east_asia_font,
                font_size_half_pt,
                bold,
                italic,
                ..
            } => runs.push(StyledRunInput {
                text: text.clone(),
                font: font.clone(),
                east_asia_font: east_asia_font.clone(),
                font_size_half_pt: *font_size_half_pt,
                bold: *bold,
                italic: *italic,
                ..StyledRunInput::default()
            }),
            InlineSegment::Tab => push_char(&mut runs, '\t'),
            InlineSegment::LineBreak => push_char(&mut runs, '\n'),
            InlineSegment::PageBreak
            | InlineSegment::PageField { .. }
            | InlineSegment::NoteRef { .. }
            | InlineSegment::Deleted { .. }
            | InlineSegment::Image { .. } => {}
        }
    }
    normalize_runs(&mut runs);
    runs
}

/// What the table style sets for the text of a cell. It only fills in what a run leaves unset,
/// and only in what is drawn.
type CellText<'a> = Option<&'a TableCellResolvedStyle>;

fn run_px(run: &StyledRunInput, cx: ParaCx<'_>) -> f32 {
    let half_pt = run.font_size_half_pt.filter(|&v| v > 0);
    let half_pt = half_pt.or(cx.cell.and_then(|c| c.font_size_half_pt).filter(|&v| v > 0));
    // Half-points to CSS pixels at 96 dpi.
    let own = half_pt.map(|half_pt| f32::from(half_pt) * 2.0 / 3.0);
    let level = match cx.heading {
        Some(1) => Some(26.0),
        Some(2) => Some(22.0),
        Some(3) => Some(19.0),
        _ => None,
    };
    let px = match cx.look {
        StyleLook::Restyled => level.or(own),
        StyleLook::Fresh => own.or(level),
        StyleLook::File => own,
    };
    px.unwrap_or(f32::from(DEFAULT_HALF_PT) * 2.0 / 3.0)
        .clamp(1., 2184.)
}

/// The first pass only needs the advance size. Resolve height after font fallback and wrapping.
fn run_metrics(run: &StyledRunInput, cx: ParaCx<'_>) -> Metrics {
    let px = run_px(run, cx);
    let small = run.vert_align.is_some_and(|v| v != VertAlign::Baseline);
    Metrics::new(if small { px * 0.72 } else { px }, px)
}

/// Paragraph-local top, line-local baseline and baseline-relative ink, in 96 dpi pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct VisualLineMetric {
    pub top_px: f32,
    pub height_px: f32,
    pub baseline_px: f32,
    pub ink_top_px: f32,
    pub ink_bottom_px: f32,
}

pub(crate) fn visual_runs<'a>(
    buffer: &'a Buffer,
    visual_lines: &'a [VisualLineMetric],
) -> impl Iterator<Item = LayoutRun<'a>> {
    buffer.layout_runs().enumerate().map(|(i, mut run)| {
        if let Some(m) = visual_lines.get(i) {
            run.line_top = m.top_px;
            run.line_height = m.height_px;
            run.line_y = m.top_px + m.baseline_px;
        }
        run
    })
}

pub(crate) fn active_grid_pitch(
    grid: Option<&bitefoundry_docx::DocGrid>,
    snap: Option<bool>,
) -> Option<i32> {
    let g = grid?;
    match (snap, g.grid_type.as_deref()) {
        (None | Some(true), Some("lines" | "linesAndChars")) => g
            .line_pitch
            .filter(|p| *p > 0)
            .map(|p| p.min(MAX_TWIPS as i32)),
        _ => None,
    }
}

fn line_box(n: f32, b: f32, spacing: Option<&ParagraphSpacing>, pitch: Option<i32>) -> (f32, f32) {
    let (mut h, mut base) = (n, b);
    if let Some((l, rule)) =
        spacing.and_then(|s| Some((bounded_twips(s.line?) as f32, s.line_rule.as_deref())))
    {
        match rule {
            Some("exact") => {
                h = (l / 15.).max(1.);
                return (h, 0.8 * h);
            }
            Some("atLeast") => {
                h = n.max(l / 15.);
                base += h - n;
            }
            _ if l > 0. => h = n * l / 240.,
            _ => {}
        }
    }
    if let Some(pitch) = pitch.filter(|&p| p > 0) {
        let unit = pitch as f32 / 15.;
        let snapped = (h / unit).ceil() * unit;
        base += (snapped - h) * 0.5;
        h = snapped;
    }
    (h, base)
}

fn natural(a: f32, d: f32, hhea: f32, korean: bool) -> (f32, f32) {
    if korean {
        (1.30 * (a + d), a + 0.15 * (a + d))
    } else {
        let extra = (hhea - a - d).max(0.);
        (a + d + extra, a + extra)
    }
}

/// Group glyphs by the actual face, so each TTC face is opened once per shape.
pub(crate) fn compute_visual_lines(
    buffer: &Buffer,
    fonts: &FontSystem,
    spacing: Option<&ParagraphSpacing>,
    pitch: Option<i32>,
) -> Vec<VisualLineMetric> {
    let db = fonts.db();
    let mut faces = HashMap::<_, Vec<_>>::new();
    let mut sizes = Vec::new();
    let mut ink = Vec::new();
    for (i, run) in buffer.layout_runs().enumerate() {
        sizes.push((0f32, 0f32));
        for g in run.glyphs {
            faces.entry(g.font_id).or_default().push((
                i,
                g.font_size,
                g.metadata,
                (!run.text[g.start..g.end].trim().is_empty()).then_some(g),
            ));
        }
        if run.glyphs.is_empty() {
            let attrs = buffer.lines[run.line_i].attrs_list().defaults();
            let query = fontdb::Query {
                families: &[attrs.family],
                weight: attrs.weight,
                style: attrs.style,
                stretch: attrs.stretch,
            };
            if let Some(id) = db.query(&query) {
                let metrics = attrs.metrics_opt.map_or(buffer.metrics(), Metrics::from);
                faces
                    .entry(id)
                    .or_default()
                    .push((i, metrics.font_size, attrs.metadata, None));
            }
        }
    }
    for (id, glyphs) in faces {
        db.with_face_data(id, |bytes, index| {
            let font = FontRef::from_index(bytes, index).ok()?;
            let upem = f32::from(font.head().ok()?.units_per_em());
            let h = font.hhea().ok()?;
            let asc = f32::from(h.ascender().to_i16());
            let desc = -f32::from(h.descender().to_i16());
            let total = asc + desc + f32::from(h.line_gap().to_i16());
            let os = font.os2().ok();
            let (a, d) = os.as_ref().map_or((asc, desc), |t| {
                (f32::from(t.us_win_ascent()), f32::from(t.us_win_descent()))
            });
            let korean = os.and_then(|t| t.ul_code_page_range_1()).unwrap_or(0) & (1 << 19) != 0
                && db.face(id)?.families.iter().any(|(name, _)| {
                    matches!(
                        name.as_str(),
                        "Malgun Gothic" | "Batang" | "Gulim" | "맑은 고딕" | "바탕" | "굴림"
                    )
                });
            let mut bounds = HashMap::new();
            for (i, px, meta, glyph) in glyphs {
                let scale = px / upem;
                let script = meta & 3;
                let s = if script == 0 { scale } else { scale / 0.72 };
                let (n, b) = natural(a * s, d * s, total * s, korean);
                let (above, below) = &mut sizes[i];
                *above = above.max(b);
                *below = below.max(n - b);
                let Some(g) = glyph else { continue };
                let (top, bottom) =
                    *bounds.entry((px.to_bits(), g.glyph_id)).or_insert_with(|| {
                        font.glyph_metrics(Size::new(px), LocationRef::default())
                            .bounds(GlyphId::new(g.glyph_id.into()))
                            .filter(|r| r.y_max > r.y_min)
                            .map_or((-a * scale, d * scale), |r| (-r.y_max, -r.y_min))
                    });
                let y = g.y - px * g.y_offset;
                ink.push((i, script, y + top, y + bottom));
            }
            Some(())
        });
    }
    let mut top = 0f64;
    let mut lines = Vec::with_capacity(sizes.len());
    for (above, below) in sizes {
        let (n, b) = if above + below > 0. {
            (above + below, above)
        } else {
            (buffer.metrics().font_size, buffer.metrics().font_size * 0.8)
        };
        let (height_px, baseline_px) = line_box(n, b, spacing, pitch);
        lines.push(VisualLineMetric {
            top_px: top as f32,
            height_px,
            baseline_px,
            ink_top_px: f32::INFINITY,
            ink_bottom_px: f32::NEG_INFINITY,
        });
        top += f64::from(height_px);
    }
    for (i, script, a, b) in ink {
        let m = &mut lines[i];
        let dy = script_shift(script) * m.height_px;
        m.ink_top_px = m.ink_top_px.min(a + dy);
        m.ink_bottom_px = m.ink_bottom_px.max(b + dy);
    }
    for m in &mut lines {
        if m.ink_top_px > m.ink_bottom_px {
            (m.ink_top_px, m.ink_bottom_px) = (0., 0.);
        }
    }
    lines
}

/// Keep a common baseline shift for the longest prefix whose ink fits.
#[allow(dead_code, reason = "used by exact cell pagination in P2")]
pub(crate) fn clamp_exact_row_baselines(
    lines: &mut [VisualLineMetric],
    top: f32,
    bottom: f32,
) -> std::ops::Range<usize> {
    let (mut lo, mut hi, mut end) = (f32::NEG_INFINITY, f32::INFINITY, 0);
    for m in lines.iter() {
        let y = m.top_px + m.baseline_px;
        let min = lo.max(top - m.ink_top_px - y);
        let max = hi.min(bottom - m.ink_bottom_px - y);
        if min > max {
            break;
        }
        (lo, hi) = (min, max);
        end += 1;
    }
    for m in &mut lines[..end] {
        m.baseline_px += 0f32.clamp(lo, hi);
    }
    0..end
}

#[allow(dead_code, reason = "shared by table and page layout in T/P1")]
pub(crate) fn para_boundary_gap_px(
    a: f64,
    prev_ctx: bool,
    prev_style: Option<&str>,
    b: f64,
    cur_ctx: bool,
    cur_style: Option<&str>,
) -> f64 {
    let mut gap = a.max(b);
    if prev_style == cur_style {
        if prev_ctx {
            gap -= a;
        }
        if cur_ctx {
            gap -= b;
        }
    }
    gap.max(0.)
}

#[allow(dead_code, reason = "shared by table and page layout in T/P1")]
pub(crate) fn lines_or_twips_px(lines: Option<i32>, twips: Option<i32>, pitch: Option<i32>) -> f64 {
    lines
        .map_or_else(
            || f64::from(twips.unwrap_or(0)),
            |l| f64::from(l) / 100. * f64::from(pitch.unwrap_or(240)),
        )
        .clamp(-f64::from(MAX_TWIPS), f64::from(MAX_TWIPS))
        / 15.
}

pub(super) fn parse_hex_color(hex: &str) -> Option<Color> {
    let v = u32::from_str_radix(hex.trim_start_matches('#'), 16).ok()?;
    (hex.trim_start_matches('#').len() == 6).then(|| {
        Color::rgb(
            ((v >> 16) & 0xFF) as u8,
            ((v >> 8) & 0xFF) as u8,
            (v & 0xFF) as u8,
        )
    })
}

fn run_attrs<'a>(run: &'a StyledRunInput, cx: ParaCx<'a>) -> Attrs<'a> {
    let cell = cx.cell;
    // Glyph tag read back when painting: bits 0-1 are 1 for superscript and 2 for subscript,
    // bits 2-6 the 1-based index into `HIGHLIGHTS`, `META_BOLD` marks bold text and
    // `META_SHADE` run shading, with its colour above it.
    let highlight = run.highlight.as_deref().filter(|name| *name != "none");
    let highlight = highlight.map_or(0, |name| {
        1 + HIGHLIGHTS.iter().position(|h| h.0 == name).unwrap_or(0)
    });
    let vert = match run.vert_align {
        Some(VertAlign::Superscript) => 1,
        Some(VertAlign::Subscript) => 2,
        _ => 0,
    };
    let shade = run.shading.as_deref().and_then(parse_hex_color);
    let shade = shade.map_or(0, |c| {
        let rgb = usize::from(c.r()) << 16 | usize::from(c.g()) << 8 | usize::from(c.b());
        META_SHADE | rgb << SHADE_SHIFT
    });
    // A paragraph as loaded carries the bold of its style in its runs; a heading that the
    // canvas made, or gave its style, is bold.
    let heading_bold = cx.heading.is_some() && cx.look != StyleLook::File;
    let bold = run.bold || heading_bold || cell.and_then(|c| c.bold) == Some(true);
    let italic = run.italic || cell.and_then(|c| c.italic) == Some(true);
    let ea = run.east_asia_font.as_deref();
    let font = run.font.as_deref().or(ea.filter(|_| run.text.is_empty()));
    let font = font.or(cell.and_then(|c| c.font.as_deref()));
    let color = run
        .color
        .as_deref()
        .or(cell.and_then(|c| c.color.as_deref()));
    let color = color.and_then(parse_hex_color);
    let color = color.or(run.hyperlink.is_some().then_some(LINK_COLOR));
    let mut attrs = Attrs::new()
        .family(cx.fonts.family(font))
        .metrics(run_metrics(run, cx))
        .metadata(highlight << 2 | vert | shade | if bold { META_BOLD } else { 0 })
        .weight(if bold { Weight::BOLD } else { Weight::NORMAL })
        .style(if italic { Style::Italic } else { Style::Normal });
    // Text with no colour of its own is drawn in the ink of what shows it: the paper of the
    // canvas, light or dark, and `INK` in a PDF.
    if let Some(color) = color {
        attrs = attrs.color(color);
    }
    attrs.metadata |= underline(run);
    if run.double_strike == Some(true) {
        attrs.metadata |= META_DOUBLE_STRIKE;
    }
    if run.strike {
        attrs.metadata |= META_STRIKE;
    }
    attrs
}

fn cosmic_align(align: ParagraphAlign) -> Align {
    match align {
        ParagraphAlign::Left => Align::Left,
        ParagraphAlign::Center => Align::Center,
        ParagraphAlign::Right => Align::Right,
        ParagraphAlign::Justify => Align::Justified,
    }
}

/// A soft split has no line ending. Keep offsets in the original UTF-8 string.
pub(crate) fn line_bytes(line: &BufferLine) -> usize {
    line.text().len() + line.ending().as_str().len()
}

pub(crate) fn cursor_at(buffer: &Buffer, mut at: usize) -> Cursor {
    for (i, line) in buffer.lines.iter().enumerate() {
        if at < line_bytes(line) || i + 1 == buffer.lines.len() {
            return Cursor::new(i, line.text().floor_char_boundary(at));
        }
        at -= line_bytes(line);
    }
    Cursor::new(0, 0)
}

pub(crate) fn offset_of(buffer: &Buffer, cursor: Cursor) -> usize {
    buffer
        .lines
        .iter()
        .take(cursor.line)
        .map(line_bytes)
        .sum::<usize>()
        + cursor.index
}

/// Signed displacement from L of one visual run. Stored on the shaped buffer so
/// it survives copies into cells, page slices and export.
pub fn line_offset(buffer: &Buffer, visual: usize) -> i32 {
    if visual == 0 {
        buffer.lines[0].metadata().unwrap_or(0) as i32
    } else {
        0
    }
}

pub(super) fn hit_point(buffer: &Buffer, x: i32, y: i32) -> (i32, i32) {
    let first = buffer
        .layout_runs()
        .next()
        .is_some_and(|r| (y as f32) < r.line_top + r.line_height);
    (x - if first { line_offset(buffer, 0) } else { 0 }, y)
}

/// Exact displayed glyph byte for link and word hits. Unlike a caret hit,
/// whitespace outside a run never selects its closest character.
pub fn glyph_at(buffer: &Buffer, x: i32, y: i32) -> Option<usize> {
    glyph_at_band(buffer, x, y, 0)
}

/// Like [`glyph_at`], allowing a vertical terminal-cell half-height `band` so a line shorter than
/// one terminal cell row (e.g. 18 px line inside a 20 px cell) remains clickable when the cell
/// physically overlaps the line even though its center falls 1–2 px outside `[line_top, bottom)`.
pub(crate) fn glyph_at_band(buffer: &Buffer, x: i32, y: i32, band: i32) -> Option<usize> {
    let (x, y) = hit_point(buffer, x, y);
    let yf = y as f32;
    let run = buffer
        .layout_runs()
        .find(|r| (r.line_top..r.line_top + r.line_height).contains(&yf))
        .or_else(|| {
            if band <= 0 {
                return None;
            }
            let (lo, hi) = (yf - band as f32, yf + band as f32);
            buffer
                .layout_runs()
                .filter(|r| r.line_top + r.line_height > lo && r.line_top < hi)
                .min_by(|a, b| {
                    let dist = |r: &cosmic_text::LayoutRun<'_>| {
                        if yf < r.line_top {
                            r.line_top - yf
                        } else {
                            yf - (r.line_top + r.line_height)
                        }
                    };
                    dist(a).total_cmp(&dist(b))
                })
        })?;
    let g = run
        .glyphs
        .iter()
        .find(|g| (g.x..g.x + g.w).contains(&(x as f32)))?;
    Some(offset_of(buffer, Cursor::new(run.line_i, g.start)))
}

pub(super) fn cursor_rect(buffer: &Buffer, cursor: Cursor) -> (i32, i32, i32) {
    let mut end = None;
    for (i, run) in buffer
        .layout_runs()
        .enumerate()
        .filter(|(_, r)| r.line_i == cursor.line)
    {
        if let Some(x) = run.cursor_position(&cursor) {
            let rect = (
                x as i32 + line_offset(buffer, i),
                run.line_top as i32,
                run.line_height as i32,
            );
            if run.glyphs.iter().any(|g| g.start == cursor.index) {
                return rect;
            }
            end = Some(rect);
        }
    }
    end.unwrap_or((0, 0, buffer.metrics().line_height as i32))
}

/// Shape the complete first hard line at R-F to locate the first cluster of
/// the next run. split_off carries the rich spans and leaves LineEnding::None.
/// Only the prefix gets its own cached width. All remaining lines use R-L.
fn shape_lines(buffer: &mut Buffer, fonts: &mut FontSystem, delta: i32) {
    buffer.shape_until_scroll(fonts, false);
    if delta == 0 {
        return;
    }
    let width = buffer.size().0.unwrap() - delta as f32;
    let size = buffer.metrics().font_size;
    let wrap = buffer.wrap();
    let (ellipsize, mono, tab, hinting) = (
        buffer.ellipsize(),
        buffer.monospace_width(),
        buffer.tab_width(),
        buffer.hinting(),
    );
    let shape = |line: &mut BufferLine, fonts: &mut FontSystem, wrap| {
        line.reset_layout();
        line.layout(
            fonts,
            size,
            Some(width),
            wrap,
            ellipsize,
            mono,
            tab,
            hinting,
        );
    };
    let line = &mut buffer.lines[0];
    shape(line, fonts, wrap);
    if let Some(tail) = preserve_split_prefix_justify(line, 1, |prefix| {
        shape(prefix, fonts, cosmic_text::Wrap::None)
    }) {
        buffer.lines.insert(1, tail);
        buffer.line_layout(fonts, 1);
    }
    buffer.lines[0].set_metadata(delta as usize);
}

/// Split before visual line `keep`. Reshape the prefix at its old width, preserving
/// justification and the zero advance of discarded wrap spaces on its last line.
pub(crate) fn preserve_split_prefix_justify(
    line: &mut BufferLine,
    keep: usize,
    mut reshape: impl FnMut(&mut BufferLine),
) -> Option<BufferLine> {
    let lines = line.layout_opt()?;
    let cut = lines.get(keep)?.glyphs.iter().map(|g| g.start).min();
    if let Some(at) = cut.filter(|&at| at > 0 && at < line.text().len()) {
        let blank = |text: &str, g: &cosmic_text::LayoutGlyph| {
            text[g.start..g.end].chars().all(char::is_whitespace)
        };
        let advances: HashMap<_, _> = lines[..keep]
            .last()?
            .glyphs
            .iter()
            .filter(|g| blank(line.text(), g))
            .map(|g| (g.start, g.w))
            .collect();
        let tail = line.split_off(at);
        reshape(line);
        let mut adjusted = None;
        for g in &line.layout_opt().unwrap().last().unwrap().glyphs {
            if !blank(line.text(), g) {
                continue;
            }
            let change = advances.get(&g.start).copied().unwrap_or_default() - g.w;
            if change.abs() > 0.001 && g.font_size > 0. {
                let attrs = line.attrs_list().get_span(g.start);
                let spacing = attrs.letter_spacing_opt.map_or(0., |s| s.0) + change / g.font_size;
                adjusted
                    .get_or_insert_with(|| line.attrs_list().clone())
                    .add_span(g.start..g.end, &attrs.letter_spacing(spacing));
            }
        }
        if let Some(attrs) = adjusted {
            line.set_attrs_list(attrs);
            reshape(line);
        }
        return Some(tail);
    }
    None
}

fn buffer_height(buffer: &Buffer) -> i32 {
    buffer
        .layout_runs()
        .last()
        .map_or(buffer.metrics().line_height, |run| {
            run.line_top + run.line_height
        })
        .ceil() as i32
}

/// List membership of a paragraph. `num_id` is the file's `w:numId`, or a negative id shared by
/// the items of a list that is not saved yet. `marker` is set again by every layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasList {
    pub kind: ListKind,
    pub level: u8,
    pub num_id: Option<i32>,
    pub start_override: Option<i32>,
    pub marker: String,
}

impl CanvasList {
    // A positive num_id references the existing definition irrespective of ListSpec.kind.
    fn unchanged(&self, lm: &ListMarker) -> bool {
        self.num_id == Some(lm.num_id) && self.level == lm.ilvl && self.start_override.is_none()
    }

    pub fn spec(&self) -> ListSpec {
        ListSpec {
            kind: self.kind,
            level: self.level,
            num_id: self.num_id,
            start_override: self.start_override,
        }
    }
}

impl From<&ListSpec> for CanvasList {
    fn from(spec: &ListSpec) -> Self {
        Self {
            kind: spec.kind,
            level: spec.level,
            num_id: spec.num_id,
            start_override: spec.start_override,
            marker: String::new(),
        }
    }
}

impl From<&ListMarker> for CanvasList {
    fn from(lm: &ListMarker) -> Self {
        // The engine exposes membership and the displayed marker, not the template.
        // The ordered/bullet distinction is for the toolbar and new items only.
        Self {
            kind: if lm.ordered {
                ListKind::Decimal
            } else {
                ListKind::Bullet
            },
            level: lm.ilvl,
            num_id: Some(lm.num_id),
            start_override: None,
            marker: lm.marker.clone(),
        }
    }
}

/// Marker of a list item at level `at`, given the item counts of its list up to that level. It
/// is the marker the saved list gets: `1.1.` below `1.`, and `1)` below `가.`.
fn list_marker(kind: ListKind, at: usize, counts: &[Option<i32>; 9]) -> String {
    let n = counts[at].unwrap_or(1);
    let fmt = match kind {
        ListKind::Bullet => return ["•", "◦", "▪"][at % 3].to_string(),
        ListKind::Decimal => {
            return counts[..=at]
                .iter()
                .map(|n| format!("{}.", n.unwrap_or(1)))
                .collect()
        }
        ListKind::Ganada if at.is_multiple_of(2) => "ganada",
        ListKind::Ganada => return format!("{n})"),
        ListKind::LowerLetter => "lowerLetter",
        ListKind::UpperLetter => "upperLetter",
        ListKind::LowerRoman => "lowerRoman",
        ListKind::UpperRoman => "upperRoman",
        ListKind::Chosung => "chosung",
        ListKind::KoreanCounting => "koreanCounting",
        ListKind::DecimalEnclosedCircle => return format_counter("decimalEnclosedCircle", n),
    };
    format!("{}.", format_counter(fmt, n))
}

/// Shading, vertical alignment and borders of a cell, and what its table style resolves to.
type CellStyle = (
    Option<String>,
    Option<CellVAlign>,
    Option<CellBorders>,
    Option<TableCellResolvedStyle>,
);

/// What the file holds that the baseline and the undo data have no field for, by the id of the
/// paragraph, table, row or cell.
#[derive(Default)]
struct SavedProps {
    formats: HashMap<BlockId, std::sync::Arc<TableFormat>>,
    heights: HashMap<BlockId, (Option<RowHeight>, bool)>,
    cell_formats: HashMap<BlockId, CellFormat>,
    /// List, page break and bookmark names of each paragraph, in the body or in a cell.
    paras: HashMap<BlockId, SavedPara>,
    /// Segments of each paragraph that has tracked changes.
    revisions: HashMap<BlockId, Vec<InlineSegment>>,
    anchors: HashMap<BlockId, Vec<InlineAnchor>>,
    cells: HashMap<BlockId, CellStyle>,
    /// The tables nested in each cell that has any, and where they are among its paragraphs.
    /// A cell rebuilt by an undo step draws them again from here.
    nested: HashMap<BlockId, (Vec<TableData>, Vec<CellChild>)>,
    /// `gridBefore`, `tblHeader`, `cantSplit` and `deleted` of each row.
    rows: HashMap<BlockId, (u16, bool, bool, bool)>,
    /// Borders and width of each table.
    tables: HashMap<BlockId, (Option<CellBorders>, Option<TableWidth>)>,
}

/// Display buffer for All and Original. The editable runs keep their own UTF-8 offsets.
pub struct MarkupLayout {
    pub buffer: Buffer,
    pub(super) visual_lines: Vec<VisualLineMetric>,
    text: String,
    /// Replacements and one-sided changes between the editing and display buffers.
    pub(super) offsets: OffsetMap,
}

#[derive(Default, Clone)]
pub(crate) struct OffsetMap {
    // (editable start, displayed start, editable bytes, displayed bytes)
    changes: Vec<(usize, usize, usize, usize)>,
    pub(super) breaks: Vec<usize>,
    feeds: Vec<usize>,
}

impl OffsetMap {
    pub(crate) fn shown(&self, at: usize) -> usize {
        self.translate(at + self.feeds.partition_point(|&x| x <= at), false)
    }
    pub(crate) fn edited(&self, at: usize) -> usize {
        let n = self.translate(at, true);
        n - self.breaks.partition_point(|&x| x <= at)
    }

    fn translate(&self, at: usize, reverse: bool) -> usize {
        let (mut from, mut to) = (0, 0);
        for &(a, b, n, m) in &self.changes {
            let (a, b, n, m) = if reverse { (b, a, m, n) } else { (a, b, n, m) };
            if at < a {
                break;
            }
            if at < a + n {
                return b;
            }
            (from, to) = (a + n, b + m);
        }
        to + (at - from)
    }

    /// `len` bytes that the pages show at `shown` and the editable text does not have at `at`.
    pub(super) fn drawn(&mut self, at: usize, shown: usize, len: usize) {
        self.changes.push((at, shown, 0, len));
    }

    /// The last byte the pages show of the `nth` text [`Self::drawn`] added, or where it would be
    /// when it is empty.
    pub(super) fn drawn_at(&self, nth: usize) -> Option<usize> {
        let &(_, shown, _, len) = self.changes.get(nth)?;
        Some(shown + len.saturating_sub(1))
    }

    pub(super) fn page_break(&mut self, at: usize) {
        let feed_pos = at + self.feeds.len();
        let end = self.translate(feed_pos, false) + 1;
        self.feeds.push(at);
        self.breaks.push(end);
    }
}

impl MarkupLayout {
    pub(super) fn cursor(&self, at: usize) -> Cursor {
        cursor_at(&self.buffer, self.offsets.shown(at).min(self.text.len()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineAnchorKind {
    PageBreak,
    NoteRef {
        kind: bitefoundry_docx::NoteKind,
        id: i32,
        display_mark: String,
    },
    Image {
        image_idx: usize,
    },
    /// A `PAGE`, `NUMPAGES` or `SECTIONPAGES` field: its index among the fields of the document
    /// and its stored result, which the pages show.
    PageField {
        index: usize,
        text: String,
    },
}

/// Something in a paragraph that is not text and takes no place in its runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineAnchor {
    /// UTF-8 byte offset in accepted `ParaBlock::text()` where this anchor sits.
    pub byte_offset: usize,
    pub kind: InlineAnchorKind,
}

/// Index and stored result of each page field of a paragraph, by its path.
type PageFields = HashMap<String, Vec<Option<(usize, String)>>>;

/// The fields behind the page fields of the body, which the reader gives without their results.
fn page_fields(docx: &DocxDocument) -> PageFields {
    fn visit(
        blocks: &[BodyBlock],
        left: &mut Vec<(usize, PageFieldKind, &bitefoundry_docx::FieldItem)>,
        out: &mut PageFields,
    ) {
        for block in blocks {
            match block {
                BodyBlock::Paragraph(p) => {
                    for seg in &p.segments {
                        let InlineSegment::PageField { field } = seg else {
                            continue;
                        };
                        // One in a block control has the path of the body.
                        let own = |f: &str| f == p.path || f == "/body";
                        let own = left
                            .iter()
                            .position(|(_, kind, f)| kind == field && own(&f.start_path));
                        let own = own.map(|at| left.remove(at));
                        let own = own.map(|(index, _, f)| (index, f.cached_result.clone()));
                        out.entry(p.path.clone()).or_default().push(own);
                    }
                }
                BodyBlock::Table(t) => {
                    let cells = t.rows.iter().flat_map(|row| &row.cells);
                    cells.for_each(|cell| visit(&cell.blocks, left, out));
                }
            }
        }
    }
    let fields = docx.fields().iter().enumerate();
    let own = fields.filter(|(_, f)| f.story == docx.main_part());
    let mut left = own
        .filter_map(|(i, f)| Some((i, page_field_kind(&f.kind)?, f)))
        .collect();
    let mut out = PageFields::new();
    visit(docx.blocks(), &mut left, &mut out);
    out
}

pub(crate) fn page_field_kind(kind: &bitefoundry_docx::FieldKind) -> Option<PageFieldKind> {
    Some(match kind {
        bitefoundry_docx::FieldKind::Page => PageFieldKind::Page,
        bitefoundry_docx::FieldKind::NumPages => PageFieldKind::NumPages,
        bitefoundry_docx::FieldKind::SectionPages => PageFieldKind::SectionPages,
        _ => return None,
    })
}

/// The page breaks, note references, images and page fields of `p`, in document order.
fn inline_anchors(p: &ParagraphData, fields: &PageFields) -> Vec<InlineAnchor> {
    let (mut byte_offset, mut images) = (0, 0);
    let mut fields = fields.get(&p.path).into_iter().flatten();
    let mut anchors = Vec::new();
    for seg in &p.segments {
        let kind = match seg {
            InlineSegment::Text { text, .. } | InlineSegment::Inserted { text, .. } => {
                byte_offset += text.len();
                continue;
            }
            InlineSegment::Tab | InlineSegment::LineBreak => {
                byte_offset += 1;
                continue;
            }
            InlineSegment::Deleted { .. } => continue,
            InlineSegment::PageField { .. } => match fields.next() {
                Some(Some((index, text))) => InlineAnchorKind::PageField {
                    index: *index,
                    text: text.clone(),
                },
                _ => continue,
            },
            InlineSegment::PageBreak => InlineAnchorKind::PageBreak,
            InlineSegment::NoteRef {
                note_kind,
                id,
                display_mark,
            } => InlineAnchorKind::NoteRef {
                kind: *note_kind,
                id: *id,
                display_mark: display_mark.clone(),
            },
            InlineSegment::Image { .. } => {
                images += 1;
                InlineAnchorKind::Image {
                    image_idx: images - 1,
                }
            }
        };
        anchors.push(InlineAnchor { byte_offset, kind });
    }
    anchors
}

/// What a paragraph asks of the page breaks around it (`w:keepNext`, `w:keepLines`,
/// `w:widowControl`), as the file resolves them. The canvas does not edit them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParaFlow {
    pub keep_next: bool,
    pub keep_lines: bool,
    pub widow_control: bool,
}

fn flow_of(p: &ParagraphData) -> ParaFlow {
    ParaFlow {
        keep_next: p.keep_next,
        keep_lines: p.keep_lines,
        widow_control: p.widow_control,
    }
}

struct SavedPara {
    list: Option<ListMarker>,
    page_break_before: bool,
    bookmarks: Vec<String>,
    flow: ParaFlow,
    mark: Option<Box<bitefoundry_docx::ParagraphMarkStyle>>,
    before_lines: Option<i32>,
    after_lines: Option<i32>,
    contextual_spacing: Option<bool>,
    snap_to_grid: Option<bool>,
    grid_pitch_twips: Option<i32>,
}

impl SavedPara {
    fn new(p: &ParagraphData, pitch: Option<i32>) -> Self {
        Self {
            list: p.list.clone(),
            page_break_before: p.page_break_before,
            bookmarks: p.bookmark_names.clone(),
            flow: flow_of(p),
            mark: p.para_mark_style.clone(),
            before_lines: p.before_lines,
            after_lines: p.after_lines,
            contextual_spacing: p.contextual_spacing,
            snap_to_grid: p.snap_to_grid,
            grid_pitch_twips: pitch.filter(|_| p.snap_to_grid != Some(false)),
        }
    }

    fn apply(&self, p: &mut ParaBlock) {
        p.list = self.list.as_ref().map(CanvasList::from);
        p.list_marker.clone_from(&self.list);
        p.bookmarks.clone_from(&self.bookmarks);
        p.flow = self.flow;
        p.before_lines = self.before_lines;
        p.after_lines = self.after_lines;
        p.contextual_spacing = self.contextual_spacing;
        p.snap_to_grid = self.snap_to_grid;
        p.grid_pitch_twips = self.grid_pitch_twips;
        if let Some(mark) = &self.mark {
            p.file_mark = true;
            p.empty_style = mark_style(mark);
        }
    }

    /// Whether `p` holds what [`Self::apply`] gives it.
    fn holds(&self, p: &ParaBlock) -> bool {
        let list = match (&p.list, &self.list) {
            (Some(list), Some(lm)) => list.unchanged(lm),
            (list, lm) => list.is_none() && lm.is_none(),
        };
        list && p.list_marker == self.list
            && p.bookmarks == self.bookmarks
            && p.flow == self.flow
            && (p.before_lines, p.after_lines) == (self.before_lines, self.after_lines)
            && (p.contextual_spacing, p.snap_to_grid)
                == (self.contextual_spacing, self.snap_to_grid)
            && p.grid_pitch_twips == self.grid_pitch_twips
            && (self.mark.as_ref()).is_none_or(|m| p.file_mark && p.empty_style == mark_style(m))
    }
}

/// The style of the text typed into a paragraph that has none, from its paragraph mark.
fn mark_style(mark: &bitefoundry_docx::ParagraphMarkStyle) -> StyledRunInput {
    StyledRunInput {
        font: mark.font.clone(),
        east_asia_font: mark.east_asia_font.clone(),
        font_size_half_pt: mark.size_half_pt,
        bold: mark.bold,
        italic: mark.italic,
        color: mark.color.clone(),
        ..Default::default()
    }
}

/// One editable paragraph: `runs` is the data that gets saved, `editor` is its laid-out cache.
pub struct ParaBlock {
    pub(crate) web_objects: Vec<WebObject>,
    pub id: BlockId,
    pub orig_path: Option<String>,
    pub heading_level: Option<u8>,
    pub align: ParagraphAlign,
    pub spacing: Option<ParagraphSpacing>,
    pub before_lines: Option<i32>,
    pub after_lines: Option<i32>,
    pub contextual_spacing: Option<bool>,
    pub snap_to_grid: Option<bool>,
    list_marker: Option<ListMarker>,
    pub indent: Option<ParagraphIndent>,
    pub has_revisions: bool,
    /// What the file holds for a paragraph with tracked changes, deleted text included.
    pub revision_segments: Vec<InlineSegment>,
    /// Projection of the unedited revision segments in All or Original view.
    pub(super) markup: Option<MarkupLayout>,
    pub comment_ids: Vec<String>,
    pub list: Option<CanvasList>,
    /// Names of the bookmarks that start in the paragraph, which `#name` links jump to.
    pub bookmarks: Vec<String>,
    pub page_break_before: bool,
    pub flow: ParaFlow,
    /// Where the file has page breaks, note references and images in the text, as loaded.
    pub inline_anchors: Vec<InlineAnchor>,
    /// On a copy for the pages: the results of its page fields, and where `runs` holds them.
    pub(super) field_texts: Vec<String>,
    pub(super) drawn: OffsetMap,
    pub runs: Vec<StyledRunInput>,
    /// Text defaults from the table style of the cell the paragraph is in. They are only drawn
    /// and never reach `runs`.
    pub cell_style: Option<TableCellResolvedStyle>,
    pub editor: Editor<'static>,
    pub(crate) visual_lines: Vec<VisualLineMetric>,
    pub(crate) grid_pitch_twips: Option<i32>,
    /// Style used while the paragraph has no text.
    pub(super) empty_style: StyledRunInput,
    file_mark: bool,
    /// Byte range of the Hangul syllable being composed, drawn underlined.
    pub preedit: Option<(usize, usize)>,
    /// Inline images, drawn below the text.
    pub images: Vec<ImageItem>,
    /// Document position of the text's top-left corner (`x_left` is `0` outside a table).
    pub x_left: i32,
    pub y_top: i32,
    /// Height of the text and the images below it.
    pub height: i32,
    /// The paragraph style (`w:pStyle`), when the paragraph names one.
    pub style_id: Option<String>,
    /// Custom tab stops, shading (6-hex RGB) and borders of the paragraph, style included.
    pub tabs: Vec<TabStop>,
    pub borders: Option<ParagraphBorders>,
    pub shading: Option<String>,
    pub look: StyleLook,
    /// How the box meets the paragraphs around it; the layout of the document sets it.
    pub join: BoxJoin,
    /// Distance between the automatic tab stops, in pixels.
    pub(super) tab_px: f32,
    /// Letter spacing (in em) and leader of each tab, as last fitted to the tab stops.
    indent_origin: i32,
    tab_fit: Vec<(f32, TabLeader)>,
    /// Laid out already, for the document this one took the place of.
    laid_out: bool,
}

/// What the box of a paragraph paints, as `(x, y, w, h)` rectangles in pixels: its shading,
/// then its border lines. A line without a colour takes the ink of what shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoxPaint {
    pub fill: Option<(PxRect, [u8; 4])>,
    pub lines: Vec<(PxRect, Option<[u8; 4]>)>,
}

/// A rectangle `(x, y, w, h)` in pixels.
pub type PxRect = (i32, i32, i32, i32);

/// How far the box of a paragraph reaches left and right of its text.
pub const BOX_PAD: i32 = 4;

/// Width in pixels and colour of a border line; `None` for a border that draws nothing.
pub(super) fn border_px(spec: &BorderSpec) -> Option<(i32, Option<[u8; 4]>)> {
    if matches!(spec.style.as_str(), "none" | "nil") {
        return None;
    }
    // Eighths of a point to pixels at 96 dpi.
    let px = (spec.size_eighths_pt.unwrap_or(4) as f32 / 6.0).round() as i32;
    let color = spec.color.as_deref().and_then(parse_hex_color);
    Some((px.clamp(1, 3), color.map(|c| c.as_rgba())))
}

impl ParaBlock {
    /// The paragraph style and box, as undo and the saved baseline keep them.
    pub fn props(&self) -> UndoPara {
        UndoPara {
            style_id: self.style_id.clone(),
            tabs: self.tabs.clone(),
            borders: self.borders.clone(),
            shading: self.shading.clone(),
            look: self.look,
        }
    }

    /// Takes the paragraph style and box of `props`; the caller lays the paragraph out again.
    pub(super) fn set_props(&mut self, props: &UndoPara) {
        self.style_id.clone_from(&props.style_id);
        self.tabs.clone_from(&props.tabs);
        self.borders.clone_from(&props.borders);
        self.shading.clone_from(&props.shading);
        self.look = props.look;
    }

    /// Whether `below`, the next paragraph, shares the box of this one.
    pub(super) fn joins(&self, below: &ParaBlock) -> bool {
        self.borders.is_some() && self.borders == below.borders && !below.page_break_before
    }

    /// Width the text is laid out in, in pixels.
    pub fn text_width(&self) -> i32 {
        self.editor.with_buffer(|b| b.size().0.unwrap_or(0.0)) as i32
    }

    /// The box of the paragraph where its text takes `rect`. `first` and `last` say whether
    /// `rect` holds the top and the bottom of the paragraph, which a page may cut; `join` how
    /// the box meets its neighbours there.
    pub fn box_paint(
        &self,
        (x, y, w, h): (i32, i32, i32, i32),
        (first, last): (bool, bool),
        join: BoxJoin,
    ) -> BoxPaint {
        let (x, w) = (x - BOX_PAD, w + 2 * BOX_PAD);
        let shade = self.shading.as_deref().and_then(parse_hex_color);
        let mut paint = BoxPaint {
            fill: shade.map(|c| ((x, y, w, h), c.as_rgba())),
            lines: Vec::new(),
        };
        let Some(borders) = &self.borders else {
            return paint;
        };
        let gap = join.below.filter(|_| last);
        let side_h = h + gap.unwrap_or(0);
        let mut line = |spec: &Option<BorderSpec>, at: &dyn Fn(i32) -> (i32, i32, i32, i32)| {
            if let Some((px, color)) = spec.as_ref().and_then(border_px) {
                paint.lines.push((at(px), color));
            }
        };
        if first && !join.above {
            line(&borders.top, &|px| (x, y, w, px));
        }
        match gap {
            Some(gap) => line(&borders.between, &|px| (x, y + h + (gap - px) / 2, w, px)),
            None if last => line(&borders.bottom, &|px| (x, y + h - px, w, px)),
            None => {}
        }
        line(&borders.left, &|px| (x, y, px, side_h));
        line(&borders.right, &|px| (x + w - px, y, px, side_h));
        paint
    }

    /// The box of the paragraph on the continuous canvas, in document pixels.
    pub fn doc_box(&self) -> BoxPaint {
        let rect = (self.x_left, self.y_top, self.text_width(), self.height);
        self.box_paint(rect, (true, true), self.join)
    }

    pub(super) fn new(
        fonts: &mut FontSystem,
        id: BlockId,
        runs: Vec<StyledRunInput>,
        align: ParagraphAlign,
        heading_level: Option<u8>,
        text_w: f32,
    ) -> Self {
        let mut block = Self::unshaped(fonts, id, runs, align, heading_level, text_w);
        block.rebuild(fonts);
        block
    }

    /// As [`Self::new`], leaving the text to be shaped by [`Self::rebuild`].
    fn unshaped(
        fonts: &mut FontSystem,
        id: BlockId,
        runs: Vec<StyledRunInput>,
        align: ParagraphAlign,
        heading_level: Option<u8>,
        text_w: f32,
    ) -> Self {
        let mut buffer = Buffer::new(fonts, Metrics::new(15.0, 23.0));
        buffer.set_size(Some(text_w), None);
        let empty_style = runs.first().map(style_of).unwrap_or_default();
        Self {
            id,
            web_objects: vec![],
            orig_path: None,
            heading_level,
            align,
            spacing: None,
            before_lines: None,
            after_lines: None,
            contextual_spacing: None,
            snap_to_grid: None,
            list_marker: None,
            indent: None,
            has_revisions: false,
            revision_segments: Vec::new(),
            markup: None,
            comment_ids: Vec::new(),
            list: None,
            bookmarks: Vec::new(),
            page_break_before: false,
            // What a paragraph without the three elements has in the file.
            flow: ParaFlow {
                keep_next: false,
                keep_lines: false,
                widow_control: true,
            },
            inline_anchors: Vec::new(),
            field_texts: Vec::new(),
            drawn: OffsetMap::default(),
            runs,
            cell_style: None,
            editor: Editor::new(buffer),
            visual_lines: Vec::new(),
            grid_pitch_twips: None,
            empty_style,
            file_mark: false,
            preedit: None,
            images: Vec::new(),
            x_left: 0,
            y_top: 0,
            height: 0,
            style_id: None,
            tabs: Vec::new(),
            borders: None,
            shading: None,
            look: StyleLook::Fresh,
            join: BoxJoin::default(),
            tab_px: 48.0,
            indent_origin: 0,
            tab_fit: Vec::new(),
            laid_out: false,
        }
    }

    /// Whether the paragraph is text alone, whose shape depends on nothing around it but the
    /// width and the grid. The fit of a tab depends on the one before it.
    pub(super) fn plain(&self) -> bool {
        self.images.is_empty()
            && self.inline_anchors.is_empty()
            && self.web_objects.is_empty()
            && !self.has_revisions
            && self.preedit.is_none()
            && !self.runs.iter().any(|run| run.text.contains('\t'))
    }

    /// Takes the laid-out text of `old`, a paragraph of the same width; `false` when it does
    /// not look the same.
    fn take_shape(&mut self, old: &mut Self) -> bool {
        let same = self.plain()
            && self.runs == old.runs
            && self.empty_style == old.empty_style
            && (self.align, self.heading_level) == (old.align, old.heading_level)
            && (&self.spacing, &self.indent) == (&old.spacing, &old.indent)
            && (&self.list, &self.list_marker) == (&old.list, &old.list_marker)
            && self.grid_pitch_twips == old.grid_pitch_twips
            && self.props() == old.props();
        if same {
            std::mem::swap(&mut self.editor, &mut old.editor);
            self.editor.set_selection(Selection::None);
            self.editor.set_cursor(Cursor::new(0, 0));
            self.visual_lines = std::mem::take(&mut old.visual_lines);
            self.indent_origin = old.indent_origin;
            (self.x_left, self.height) = (old.x_left, old.height);
            self.laid_out = true;
        }
        same
    }

    pub fn text(&self) -> String {
        runs_text(&self.runs)
    }

    /// Height of the laid-out text alone, without the images below it.
    pub fn text_height(&self) -> i32 {
        match self.shown_markup() {
            Some(m) if m.text.is_empty() && !self.images.is_empty() => 0,
            None if self.runs.is_empty() && !self.images.is_empty() => 0,
            Some(markup) => buffer_height(&markup.buffer),
            None => self.editor.with_buffer(buffer_height),
        }
    }

    /// The projected layout, including during selection.
    pub(super) fn shown_markup(&self) -> Option<&MarkupLayout> {
        self.markup.as_ref()
    }

    pub(crate) fn copy_para_format(&mut self, src: &Self) {
        self.flow = src.flow;
        self.before_lines = src.before_lines;
        self.after_lines = src.after_lines;
        self.contextual_spacing = src.contextual_spacing;
        self.snap_to_grid = src.snap_to_grid;
        self.grid_pitch_twips = src.grid_pitch_twips;
        self.list_marker.clone_from(&src.list_marker);
        self.empty_style.clone_from(&src.empty_style);
    }

    pub(super) fn project(&mut self, fonts: &mut FontSystem, mode: MarkupView) {
        let segments = &self.revision_segments;
        if !matches!(mode, MarkupView::All | MarkupView::Original)
            || segments.is_empty()
            || self.runs != runs_from_segments(segments)
        {
            return;
        }
        let hex = |c: Color| format!("{:02X}{:02X}{:02X}", c.r(), c.g(), c.b());
        let original = mode == MarkupView::Original;
        let mut offsets = OffsetMap::default();
        let (mut edit, mut display) = (0, 0);
        let mut runs = Vec::new();
        let mut changing = false;
        let mut fields = self.field_texts.iter();
        for seg in segments {
            let (n, m, part) = match seg {
                InlineSegment::Inserted { text, .. } if original => (text.len(), 0, None),
                InlineSegment::Deleted { text, .. } => (
                    0,
                    text.len(),
                    Some(StyledRunInput {
                        text: text.clone(),
                        strike: !original,
                        color: (!original).then(|| hex(DELETED_COLOR)),
                        ..Default::default()
                    }),
                ),
                InlineSegment::PageField { .. } if fields.len() > 0 => {
                    let text = fields.next().cloned().unwrap_or_default();
                    let look = self.runs.first().unwrap_or(&self.empty_style).clone();
                    (0, text.len(), Some(StyledRunInput { text, ..look }))
                }
                other => {
                    let mut part = runs_from_segments(std::slice::from_ref(other));
                    if let Some(run) = part.first_mut() {
                        if matches!(other, InlineSegment::Inserted { .. }) {
                            run.color = Some(hex(INSERTED_COLOR));
                            run.underline = true;
                        }
                        edit += run.text.len();
                        display += run.text.len();
                        runs.extend(part);
                    }
                    changing = false;
                    continue;
                }
            };
            if !changing {
                offsets.changes.push((edit, display, 0, 0));
            }
            if let Some(change) = offsets.changes.last_mut() {
                change.2 += n;
                change.3 += m;
            }
            changing = true;
            edit += n;
            display += m;
            runs.extend(part);
        }
        let text = runs_text(&runs);
        let width = self.editor.with_buffer(|b| b.size().0);
        let mut shown = Self::new(
            fonts,
            self.id,
            runs,
            self.align,
            self.heading_level,
            width.unwrap_or_default(),
        );
        shown.copy_para_format(self);
        shown.spacing.clone_from(&self.spacing);
        shown.cell_style.clone_from(&self.cell_style);
        shown.set_props(&self.props());
        shown.tab_px = self.tab_px;
        shown.rebuild(fonts);
        shown.editor.with_buffer_mut(|b| b.set_size(width, None));
        let delta = self.editor.with_buffer(|b| line_offset(b, 0));
        shown.shape_text(fonts, self.indent_origin, delta);
        let before = self.image_origin();
        self.markup = Some(MarkupLayout {
            buffer: shown.editor.with_buffer(Clone::clone),
            visual_lines: shown.visual_lines,
            text,
            offsets,
        });
        let extra = self.image_origin() - before;
        self.height += extra;
        for image in &mut self.images {
            image.rect.1 += extra;
        }
    }

    /// The point of the editor's own layout that shows the text drawn at `(x, y)`.
    fn editor_point(&self, x: i32, y: i32) -> (i32, i32) {
        let y = y.max(0);
        self.editor.with_buffer(|b| {
            let Some(m) = self.shown_markup() else {
                return hit_point(b, x, y);
            };
            let (x, y) = hit_point(&m.buffer, x, y);
            let Some(hit) = m.buffer.hit(x as f32, y as f32) else {
                return (x, y);
            };
            let at = m.offsets.edited(offset_of(&m.buffer, hit));
            let (x, y, h) = cursor_rect(b, cursor_at(b, at));
            hit_point(b, x, y + h / 2)
        })
    }

    /// Runs of the text in `start..end`.
    pub fn runs_in(&self, start: usize, end: usize) -> Vec<StyledRunInput> {
        let mut runs = self.runs.clone();
        let to = split_runs_at(&mut runs, end);
        runs.truncate(to);
        let from = split_runs_at(&mut runs, start);
        runs.split_off(from)
    }

    /// Shapes the text and places the paragraph, with its images, at `(x_left, y_top)`. The
    /// indents and the list level narrow the text, leaving at least 24 pixels for wrapping.
    pub(super) fn layout(&mut self, fonts: &mut FontSystem, x_left: i32, y_top: i32, text_w: i32) {
        let indent = self.indent.as_ref();
        let px = |twips: Option<i32>| twips.map_or(0, twips_to_px).max(0);
        let list = self.list.as_ref();
        let marker = self
            .list_marker
            .as_ref()
            .filter(|m| list.is_some_and(|l| l.num_id == Some(m.num_id) && l.level == m.ilvl));
        let room = (text_w - 24).max(0);
        let left = indent
            .and_then(|i| i.left_twips)
            .or_else(|| marker?.left_twips);
        let fallback = || list.map_or(0, |l| (i32::from(l.level) + 1) * LIST_INDENT);
        let left = left.map_or_else(fallback, twips_to_px).clamp(0, room);
        let right = px(indent.and_then(|i| i.right_twips)).min(room - left);
        let advance = |t: Option<u32>| twips_to_px(bounded_twips(t.unwrap_or_default()));
        let first = indent.and_then(|i| i.first_line_twips);
        let hanging = indent.and_then(|i| i.hanging_twips);
        let (first, hanging) = match (first, hanging, marker) {
            (None, None, Some(m)) => (px(m.first_line_twips), px(m.hanging_twips)),
            _ => (advance(first), advance(hanging)),
        };
        // List markers already hang to the left of the body in the renderer.
        let delta = match (list, hanging) {
            (Some(_), 1..) => 0,
            (None, 1..) => -hanging.min(left),
            _ => first.min(room - right - left),
        };
        let width = (text_w - left - right).max(24) as f32;
        self.editor
            .with_buffer_mut(|b| b.set_size(Some(width), None));
        self.shape_text(fonts, left, delta);
        (self.x_left, self.y_top) = (x_left + left, y_top);
        self.layout_images(text_w);
    }

    fn image_origin(&self) -> i32 {
        match self.text_height() {
            0 if !self.images.is_empty() => -IMAGE_GAP,
            height => height,
        }
    }

    /// Places the images of a paragraph of a table cell, after [`Self::layout`]: as wide as its
    /// text may be, and at its top when it has no text, so no empty line stands above them.
    pub(super) fn layout_cell_images(&mut self) {
        if self.images.is_empty() {
            return;
        }
        let width = self.editor.with_buffer(|b| b.size().0).unwrap_or(0.0) as i32;
        self.layout_images(width);
    }

    fn layout_images(&mut self, width: i32) {
        let mut bottom = self.image_origin();
        for image in &mut self.images {
            let (w, h) = image.size_px(width);
            image.rect = (0, bottom + IMAGE_GAP, w, h);
            bottom += IMAGE_GAP + h;
        }
        self.height = bottom;
    }

    pub fn caret(&self) -> usize {
        self.editor
            .with_buffer(|b| offset_of(b, self.editor.cursor()))
    }

    pub fn set_caret(&mut self, offset: usize) {
        self.editor
            .set_cursor(self.editor.with_buffer(|b| cursor_at(b, offset)));
    }

    pub fn selection(&self) -> Option<(usize, usize)> {
        let (start, end) = self.editor.selection_bounds()?;
        let range = self
            .editor
            .with_buffer(|b| (offset_of(b, start), offset_of(b, end)));
        (range.0 < range.1).then_some(range)
    }

    pub fn select(&mut self, start: usize, end: usize) {
        let anchor = self.editor.with_buffer(|b| cursor_at(b, start));
        self.editor.set_selection(Selection::Normal(anchor));
        self.set_caret(end);
    }

    pub fn first_line_offset(&self) -> i32 {
        self.editor.with_buffer(|b| line_offset(b, 0))
    }

    /// Style of the character before `offset`, which is what typing there continues.
    pub fn style_at(&self, offset: usize) -> StyledRunInput {
        // Keep inherited paragraph-mark properties out of newly typed runs.
        if self.file_mark && self.runs.is_empty() {
            return StyledRunInput::default();
        }
        let mut end = 0;
        for run in &self.runs {
            end += run.text.len();
            if offset <= end {
                return style_of(run);
            }
        }
        self.runs
            .last()
            .map_or_else(|| self.empty_style.clone(), style_of)
    }

    /// The font written for the character before `offset`, else the one of the cell's table
    /// style: what a list marker, at offset 0, or a note mark at `offset` is set in.
    pub fn font_at(&self, offset: usize) -> Option<&str> {
        let mut at = offset;
        let run = self
            .runs
            .iter()
            .find(|run| {
                if at < run.text.len() {
                    return true;
                }
                at -= run.text.len();
                false
            })
            .unwrap_or_else(|| {
                let last = self.runs.last().unwrap_or(&self.empty_style);
                at = last.text.len();
                last
            });
        let ch = run
            .text
            .get(at..)
            .and_then(|s| s.chars().next())
            .or_else(|| run.text.chars().next_back());
        let font = run
            .east_asia_font
            .as_deref()
            .filter(|_| ch.is_some_and(east_asian))
            .or(run.font.as_deref());
        font.or(self.cell_style.as_ref().and_then(|c| c.font.as_deref()))
    }

    /// Byte range of the run that holds the character before `offset`.
    pub fn run_span(&self, offset: usize) -> Option<(usize, usize)> {
        let mut start = 0;
        self.runs.iter().find_map(|run| {
            let span = (start, start + run.text.len());
            start = span.1;
            (offset <= span.1).then_some(span)
        })
    }

    /// Caret rectangle inside the paragraph as `(x, y, height)`.
    pub fn caret_rect(&self) -> (i32, i32, i32) {
        if !self.images.is_empty() && self.text_height() == 0 {
            return (-2, 0, self.editor.with_buffer(buffer_height));
        }
        if let Some(markup) = self.shown_markup() {
            return cursor_rect(&markup.buffer, markup.cursor(self.caret()));
        }
        let cursor = self.editor.cursor();
        self.editor
            .with_buffer(|buffer| cursor_rect(buffer, cursor))
    }

    fn insert(&mut self, offset: usize, text: &str, style: &StyledRunInput) {
        let at = split_runs_at(&mut self.runs, offset);
        self.runs.insert(
            at,
            StyledRunInput {
                text: text.to_string(),
                ..style.clone()
            },
        );
        self.settle();
    }

    fn delete(&mut self, start: usize, end: usize) {
        let a = split_runs_at(&mut self.runs, start);
        let b = split_runs_at(&mut self.runs, end);
        if let Some(first) = self.runs.get(a) {
            self.empty_style = style_of(first);
        }
        self.runs.drain(a..b);
        self.settle();
    }

    fn settle(&mut self) {
        self.file_mark = false;
        normalize_runs(&mut self.runs);
        if let Some(first) = self.runs.first() {
            self.empty_style = style_of(first);
        }
    }

    pub(super) fn shape_text(&mut self, fonts: &mut FontSystem, left: i32, delta: i32) {
        self.indent_origin = left;
        let remap = delta != 0 || self.first_line_offset() != 0;
        let saved = remap.then(|| (self.caret(), self.selection()));
        if self.first_line_offset() != 0 {
            self.set_text(InstalledFonts::of(fonts));
        }
        self.editor
            .with_buffer_mut(|b| shape_lines(b, fonts, delta));
        self.settle_tabs(fonts, left as f32, delta);
        self.measure_lines(fonts, delta);
        if let Some((caret, selection)) = saved {
            self.restore_selection(caret, selection);
        }
    }

    fn settle_tabs(&mut self, fonts: &mut FontSystem, origin: f32, delta: i32) {
        if !self.runs.iter().any(|run| run.text.contains('\t')) {
            self.tab_fit.clear();
            return;
        }
        let text = self.text();
        for _ in 0..3 {
            let grid = TabGrid {
                stops: &self.tabs,
                origin,
                hanging: delta < 0,
                default_px: self.tab_px.max(1.0),
            };
            let now = &self.tab_fit;
            let fit = self.editor.with_buffer(|b| fit_tabs(b, &text, now, &grid));
            let same = |(a, b): (&(f32, TabLeader), &(f32, TabLeader))| {
                (a.0 - b.0).abs() < 0.005 && a.1 == b.1
            };
            if fit.len() == now.len() && fit.iter().zip(now).all(same) {
                break;
            }
            self.tab_fit = fit;
            self.set_text(InstalledFonts::of(fonts));
            self.editor
                .with_buffer_mut(|b| shape_lines(b, fonts, delta));
        }
    }

    pub(super) fn rebuild_cell(
        &mut self,
        fonts: &mut FontSystem,
        style: &Option<TableCellResolvedStyle>,
    ) {
        let (caret, selection) = (self.caret(), self.selection());
        self.cell_style.clone_from(style);
        self.rebuild(fonts);
        self.restore_selection(caret, selection);
    }

    fn restore_selection(&mut self, caret: usize, selection: Option<(usize, usize)>) {
        if let Some((a, b)) = selection {
            self.select(if caret == a { b } else { a }, caret);
        } else {
            self.set_caret(caret);
        }
    }

    /// Re-lays the paragraph out from `runs`; the caller places the caret afterwards.
    pub(super) fn rebuild(&mut self, fonts: &mut FontSystem) {
        self.set_text(InstalledFonts::of(fonts));
        self.editor.set_selection(Selection::None);
        self.editor.set_cursor(Cursor::new(0, 0));
        self.editor.shape_as_needed(fonts, false);
        self.measure_lines(fonts, 0);
    }

    /// Keep the editor's integer hit boxes on the same rounded boundaries as pagination.
    fn measure_lines(&mut self, fonts: &mut FontSystem, delta: i32) {
        self.editor.with_buffer_mut(|b| {
            self.visual_lines =
                compute_visual_lines(b, fonts, self.spacing.as_ref(), self.grid_pitch_twips);
            let mut metrics = self.visual_lines.iter();
            let (size, width, wrap) = (b.metrics().font_size, b.size().0, b.wrap());
            let (ellipsize, mono, tab, hinting) = (
                b.ellipsize(),
                b.monospace_width(),
                b.tab_width(),
                b.hinting(),
            );
            let split = delta != 0 && b.lines.len() > 1 && b.lines[0].ending() == LineEnding::None;
            for (idx, line) in b.lines.iter_mut().enumerate() {
                let mut changed = None;
                let attrs = line.attrs_list();
                for (run, m) in line.layout_opt().into_iter().flatten().zip(&mut metrics) {
                    let h = (m.top_px + m.height_px).round() - m.top_px.round();
                    if run.glyphs.is_empty() && run.line_height_opt != Some(h) {
                        changed = Some(AttrsList::new(
                            &attrs.defaults().metrics(Metrics::new(size, h)),
                        ));
                    }
                    for g in &run.glyphs {
                        if g.line_height_opt == Some(h) {
                            continue;
                        }
                        let span = attrs
                            .get_span(g.start)
                            .metrics(Metrics::new(g.font_size, h));
                        changed
                            .get_or_insert_with(|| attrs.clone())
                            .add_span(g.start..g.end, &span);
                    }
                }
                if let Some(attrs) = changed {
                    line.set_attrs_list(attrs);
                    let width = width.map(|w| if idx == 0 { w - delta as f32 } else { w });
                    let wrap = if idx == 0 && split && line.align() == Some(Align::Justified) {
                        cosmic_text::Wrap::None
                    } else {
                        wrap
                    };
                    line.layout(fonts, size, width, wrap, ellipsize, mono, tab, hinting);
                }
            }
        });
    }

    /// Visit the editable text with its fractional line boxes and resolved baselines.
    pub fn for_each_visual_run(&self, visit: impl FnMut(LayoutRun<'_>)) {
        self.editor
            .with_buffer(|b| visual_runs(b, &self.visual_lines).for_each(visit));
    }

    /// Gives the editor what is drawn for `runs`: the same bytes line for line, in capitals
    /// where a run shows capitals and with each tab as wide as `tab_fit` has it.
    fn set_text(&mut self, fonts: &'static InstalledFonts) {
        let cx = ParaCx {
            heading: self.heading_level,
            cell: self.cell_style.as_ref(),
            look: self.look,
            fonts,
        };
        let base = self.runs.first().unwrap_or(&self.empty_style);
        let base_attrs = run_attrs(base, cx);
        let (pre_start, pre_end) = self.preedit.unwrap_or((usize::MAX, usize::MAX));
        let mut spans: Vec<(String, Attrs<'_>)> = Vec::with_capacity(self.runs.len() + 2);
        let mut tabs = self.tab_fit.iter().copied();
        let mut start = 0;
        for run in &self.runs {
            let end = start + run.text.len();
            let attrs = run_attrs(run, cx);
            // Cut the run where the composing syllable begins and ends.
            // A range that the text has moved under since is cut back onto a character.
            let cut = |at: usize| run.text.floor_char_boundary(at.clamp(start, end) - start);
            let cut_a = cut(pre_start);
            let cut_b = cut(pre_end).max(cut_a);
            let mut composing = attrs.clone();
            if run.underline_style.is_none() && underline(run) == 0 {
                composing.metadata |= PREEDIT;
            }
            let ea = run
                .east_asia_font
                .as_deref()
                .map(|name| fonts.family(Some(name)));
            let parts = [
                (&run.text[..cut_a], &attrs),
                (&run.text[cut_a..cut_b], &composing),
                (&run.text[cut_b..], &attrs),
            ];
            for (text, attrs) in parts {
                push_spans(&mut spans, text, run, attrs, ea, Some(&mut tabs));
            }
            start = end;
        }
        if spans.is_empty() {
            spans.push((String::new(), base_attrs.clone()));
        }
        // Rich shaping splits ASCII and bidi text differently. Feed it one LF per
        // hard break and retain the original byte sequence, even across run edges.
        let mut endings = Vec::new();
        let mut previous = None;
        for (text, _) in &mut spans {
            text.retain(|ch| {
                match (previous.take(), ch) {
                    (Some('\r'), '\n') => *endings.last_mut().unwrap() = LineEnding::CrLf,
                    (Some('\n'), '\r') => *endings.last_mut().unwrap() = LineEnding::LfCr,
                    (_, '\r' | '\n') => {
                        endings.push(if ch == '\r' {
                            LineEnding::Cr
                        } else {
                            LineEnding::Lf
                        });
                        previous = Some(ch);
                        return true;
                    }
                    _ => return true,
                }
                false
            });
            if text.contains('\r') {
                *text = text.replace('\r', "\n");
            }
        }
        let spans = spans
            .iter()
            .map(|(text, attrs)| (text.as_str(), attrs.clone()));
        let align = cosmic_align(self.align);
        let metrics = run_metrics(base, cx);
        self.editor.with_buffer_mut(|buffer| {
            buffer.set_metrics(metrics);
            buffer.set_rich_text(spans, &base_attrs, Shaping::Advanced, Some(align));
            // The buffer drops the empty line after a trailing newline; the caret needs it.
            while buffer.lines.len() <= endings.len() {
                buffer.lines.push(BufferLine::new(
                    "",
                    LineEnding::None,
                    AttrsList::new(&base_attrs),
                    Shaping::Advanced,
                ));
            }
            for (i, line) in buffer.lines.iter_mut().enumerate() {
                line.set_ending(endings.get(i).copied().unwrap_or(LineEnding::None));
            }
        });
    }
}

fn style_of(run: &StyledRunInput) -> StyledRunInput {
    StyledRunInput {
        text: String::new(),
        ..run.clone()
    }
}

// Nearly every block is a paragraph, so boxing the larger variant would save nothing.
#[allow(clippy::large_enum_variant)]
pub enum CanvasBlock {
    Paragraph(ParaBlock),
    Table(TableBlock),
}

impl CanvasBlock {
    pub fn id(&self) -> BlockId {
        match self {
            Self::Paragraph(p) => p.id,
            Self::Table(t) => t.id,
        }
    }

    pub fn y_top(&self) -> i32 {
        match self {
            Self::Paragraph(p) => p.y_top,
            Self::Table(t) => t.y_top,
        }
    }

    pub fn height(&self) -> i32 {
        match self {
            Self::Paragraph(p) => p.height,
            Self::Table(t) => t.height,
        }
    }
}

/// What the keyboard acts on: a body paragraph, a table cell, or a selected image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Paragraph(usize),
    /// Paragraph `para` of a table cell.
    Cell {
        block: usize,
        row: usize,
        col: usize,
        para: usize,
    },
    Image {
        block: usize,
        image_idx: usize,
    },
}

impl Focus {
    pub fn block(self) -> usize {
        match self {
            Self::Paragraph(block) | Self::Cell { block, .. } | Self::Image { block, .. } => block,
        }
    }
}

impl From<usize> for Focus {
    fn from(block: usize) -> Self {
        Self::Paragraph(block)
    }
}

/// The text of watermark `mark` shaped on one line for a page of `page` px, with its width and
/// height in px: as large as fits 70% of the page's diagonal, or of its width when the text lies
/// level, between 28 and 72 pt. The canvas and the PDF both draw it from this.
pub fn watermark_buffer(
    fonts: &mut FontSystem,
    mark: &WatermarkSpec,
    (page_w, page_h): (f32, f32),
) -> (Buffer, f32, f32) {
    if mark.text.len() > 4096 {
        return (Buffer::new(fonts, Metrics::new(1., 1.)), 0., 0.);
    }
    let attrs = Attrs::new().family(InstalledFonts::of(fonts).family(mark.font.as_deref()));
    let mut shape = |size: f32| {
        let mut buffer = Buffer::new(fonts, Metrics::new(size, size * 1.2));
        buffer.set_text(mark.text.trim(), &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(fonts, false);
        let width = buffer.layout_runs().next().map_or(0.0, |run| run.line_w);
        (buffer, width)
    };
    let room = 0.7
        * if mark.diagonal {
            page_w.hypot(page_h)
        } else {
            page_w
        };
    let (_, at_100) = shape(100.0);
    // 96 px are 72 pt.
    let size = (100.0 * room / at_100.max(1.0)).clamp(28.0 * 96.0 / 72.0, 96.0);
    let (buffer, width) = shape(size);
    (buffer, width, size * 1.2)
}

/// The table cell that `at` is in.
fn cell_in(blocks: &mut [CanvasBlock], at: Focus) -> Option<&mut TableCellBlock> {
    match (blocks.get_mut(at.block())?, at) {
        (CanvasBlock::Table(t), Focus::Cell { row, col, .. }) => {
            t.rows.get_mut(row)?.cells.get_mut(col)
        }
        _ => None,
    }
}

/// The paragraph `at` edits: a body paragraph (also the one holding a selected image) or a
/// paragraph of a table cell.
fn para_in(blocks: &mut [CanvasBlock], at: Focus) -> Option<&mut ParaBlock> {
    match (blocks.get_mut(at.block())?, at) {
        (CanvasBlock::Paragraph(p), _) => Some(p),
        (CanvasBlock::Table(t), Focus::Cell { row, col, para, .. }) => {
            t.rows.get_mut(row)?.cells.get_mut(col)?.paras.get_mut(para)
        }
        (CanvasBlock::Table(_), _) => None,
    }
}

/// Paragraph state as last saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselinePara {
    pub runs: Vec<StyledRunInput>,
    pub align: ParagraphAlign,
    pub spacing: Option<ParagraphSpacing>,
    pub indent: Option<ParagraphIndent>,
    pub heading_level: Option<u8>,
    pub has_revisions: bool,
    pub comment_ids: Vec<String>,
    /// Each image with its 0-based `<w:drawing>` index, in document order.
    pub images: Vec<(BlockId, usize)>,
    /// The paragraph style and box (`style_id`, `tabs`, `borders`, `shading`).
    pub props: UndoPara,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineCell {
    pub id: BlockId,
    /// The cell's paragraphs, never empty.
    pub paras: Vec<BaselineCellPara>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineCellPara {
    pub id: BlockId,
    pub path: String,
    pub runs: Vec<StyledRunInput>,
    pub align: ParagraphAlign,
    pub has_revisions: bool,
    pub comment_ids: Vec<String>,
    pub props: UndoPara,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineRow {
    pub id: BlockId,
    pub cells: Vec<BaselineCell>,
}

/// Table state as last saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineTable {
    pub cols: Vec<BlockId>,
    pub rows: Vec<BaselineRow>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineBlock {
    pub id: BlockId,
    pub path: String,
    /// `None` for a table.
    pub para: Option<BaselinePara>,
    /// `None` for a paragraph.
    pub table: Option<BaselineTable>,
}

/// The document as it is on disk, in order, keyed by the same [`BlockId`]s as the canvas.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SavedBaseline {
    pub blocks: Vec<BaselineBlock>,
}

#[derive(Debug, Clone)]
pub struct CellParaView<'a> {
    pub id: BlockId,
    pub runs: &'a [StyledRunInput],
    pub align: ParagraphAlign,
    pub props: UndoPara,
}

#[derive(Debug, Clone)]
pub struct CellView<'a> {
    pub id: BlockId,
    pub paras: Vec<CellParaView<'a>>,
}

#[derive(Debug, Clone)]
pub struct RowView<'a> {
    pub id: BlockId,
    pub cells: Vec<CellView<'a>>,
}

/// Borrowed view of one current block, the input of [`diff_blocks`].
#[derive(Debug, Clone)]
pub enum BlockView<'a> {
    Paragraph {
        id: BlockId,
        runs: &'a [StyledRunInput],
        align: ParagraphAlign,
        spacing: &'a Option<ParagraphSpacing>,
        indent: &'a Option<ParagraphIndent>,
        heading_level: Option<u8>,
        images: &'a [ImageItem],
        /// The list to save, when it is not the one in the file (`Some(None)` takes it off).
        list: Option<Option<ListSpec>>,
        /// The page break to save, when it is not the one in the file.
        page_break_before: Option<bool>,
        props: Box<UndoPara>,
    },
    Table {
        id: BlockId,
        cols: &'a [BlockId],
        rows: Vec<RowView<'a>>,
    },
}

impl BlockView<'_> {
    pub fn id(&self) -> BlockId {
        match self {
            Self::Paragraph { id, .. } | Self::Table { id, .. } => *id,
        }
    }
}

impl<'a> From<&'a UndoBlockData> for BlockView<'a> {
    fn from(data: &'a UndoBlockData) -> Self {
        match data {
            UndoBlockData::Paragraph {
                id,
                runs,
                align,
                spacing,
                indent,
                heading_level,
                images,
                list,
                page_break_before,
                props,
            } => Self::Paragraph {
                props: props.clone(),
                id: *id,
                runs,
                align: *align,
                spacing,
                indent,
                heading_level: *heading_level,
                images,
                // With no file to compare with, whatever is set is new.
                list: list.clone().map(Some),
                page_break_before: page_break_before.then_some(true),
            },
            UndoBlockData::Table {
                id, col_ids, rows, ..
            } => {
                let para_view = |p: &'a UndoCellPara| CellParaView {
                    id: p.id,
                    runs: &p.runs,
                    align: p.align,
                    props: p.props.clone(),
                };
                Self::Table {
                    id: *id,
                    cols: col_ids,
                    rows: rows
                        .iter()
                        .map(|row| RowView {
                            id: row.id,
                            cells: row
                                .cells
                                .iter()
                                .map(|cell| CellView {
                                    id: cell.id,
                                    paras: cell.paras.iter().map(para_view).collect(),
                                })
                                .collect(),
                        })
                        .collect(),
                }
            }
        }
    }
}

/// 1-based semantic path of `live[idx]`, counting blocks of the same kind before it.
pub(super) fn live_path(live: &[(BlockId, bool)], idx: usize) -> String {
    let is_table = live[idx].1;
    let n = live[..=idx].iter().filter(|b| b.1 == is_table).count();
    if is_table {
        format!("/body/tbl[{n}]")
    } else {
        format!("/body/p[{n}]")
    }
}

/// The edits that give the paragraph at `path`, which has the style and box of `old`, those of
/// `now`: its runs stay as they are in the file.
fn prop_edits(edits: &mut Vec<DocEdit>, path: &str, old: &UndoPara, now: &UndoPara) {
    if old.style_id != now.style_id {
        // A paragraph without a style of its own has the default one.
        let style_id = now.style_id.clone().unwrap_or_else(|| "Normal".to_string());
        let path = path.to_string();
        edits.push(DocEdit::SetParagraphStyle { path, style_id });
    }
    let tabs = match &now.tabs {
        tabs if *tabs == old.tabs => PropChange::Keep,
        tabs if tabs.is_empty() => PropChange::Clear,
        tabs => PropChange::Set(tabs.clone()),
    };
    let borders = match &now.borders {
        borders if *borders == old.borders => PropChange::Keep,
        Some(borders) => PropChange::Set(Box::new(borders.clone())),
        None => PropChange::Clear,
    };
    let shading = match &now.shading {
        shading if *shading == old.shading => PropChange::Keep,
        Some(shading) => PropChange::Set(shading.clone()),
        None => PropChange::Clear,
    };
    if !(tabs.is_keep() && borders.is_keep() && shading.is_keep()) {
        edits.push(DocEdit::SetParagraphProps {
            path: path.to_string(),
            align: None,
            spacing: None,
            indent: None,
            page_break_before: None,
            keep_next: None,
            keep_lines: None,
            widow_control: None,
            tabs,
            borders,
            shading,
        });
    }
}

/// Edits for the paragraphs of the cells of the table at `path` that differ from `old` (every
/// cell with text when the table is new). Cell paths are the current positions, so these run
/// after the table's rows and columns are in place; each paragraph path is its position in the
/// cell at the moment that edit runs. `file_rows` are the rows the file has by then, which a
/// tracked save still counts the deleted ones among, as it does a cell's deleted paragraphs.
fn diff_cells(
    edits: &mut Vec<DocEdit>,
    path: &str,
    old: Option<&BaselineTable>,
    rows: &[RowView<'_>],
    file_rows: &[BlockId],
    track_changes: bool,
) {
    let saved: HashMap<BlockId, &BaselineCell> = old
        .iter()
        .flat_map(|t| t.rows.iter().flat_map(|row| &row.cells))
        .map(|cell| (cell.id, cell))
        .collect();
    let blank = UndoPara::default();
    for (r, row) in rows.iter().enumerate() {
        let r = file_rows.iter().position(|id| *id == row.id).unwrap_or(r);
        for (c, cell) in row.cells.iter().enumerate() {
            let p_path = |n: usize| format!("{path}/tr[{}]/tc[{}]/p[{}]", r + 1, c + 1, n + 1);
            let now = |id: BlockId| cell.paras.iter().find(|p| p.id == id);
            // The cell's paragraphs in the file; a new cell has one empty paragraph.
            let mut live: Vec<(BlockId, &[StyledRunInput], ParagraphAlign, &UndoPara)> =
                match saved.get(&cell.id) {
                    Some(old) => old
                        .paras
                        .iter()
                        .map(|p| (p.id, &p.runs[..], p.align, &p.props))
                        .collect(),
                    None => vec![(BlockId(0), &[], ParagraphAlign::Left, &blank)],
                };
            // The file's first paragraph is rewritten in place when the cell now starts with
            // one the file does not have, so a cell never loses its last paragraph on the way.
            let first = cell.paras[0].id;
            if !live.iter().any(|p| p.0 == first) {
                live[0].0 = first;
            }
            let mut kept = 0;
            live.retain(|p| {
                let stays = now(p.0).is_some();
                if !stays {
                    edits.push(DocEdit::DeleteParagraph { path: p_path(kept) });
                }
                kept += usize::from(stays || track_changes);
                stays || track_changes
            });
            for (idx, (id, runs, align, props)) in live.iter().enumerate() {
                let Some(para) = now(*id) else { continue };
                if para.runs == *runs && para.align != *align {
                    edits.push(DocEdit::SetParagraphProps {
                        path: p_path(idx),
                        align: Some(para.align),
                        spacing: None,
                        indent: None,
                        page_break_before: None,
                        keep_next: None,
                        keep_lines: None,
                        widow_control: None,
                        tabs: PropChange::Keep,
                        borders: PropChange::Keep,
                        shading: PropChange::Keep,
                    });
                } else if para.runs != *runs {
                    edits.push(DocEdit::SetParagraph {
                        path: p_path(idx),
                        runs: para.runs.to_vec(),
                        align: (*align != para.align).then_some(para.align),
                        spacing: None,
                        indent: None,
                        page_break_before: None,
                        preserve_base_style: true,
                        edit_hyperlinks: false,
                    });
                }
                prop_edits(edits, &p_path(idx), props, &para.props);
            }
            let mut at = 0;
            for para in &cell.paras {
                match live.iter().position(|p| p.0 == para.id) {
                    Some(idx) => at = idx + 1,
                    None => {
                        edits.push(DocEdit::InsertParagraphAfter {
                            after_path: Some(p_path(at - 1)),
                            runs: para.runs.to_vec(),
                            heading_level: None,
                            align: (para.align != ParagraphAlign::Left).then_some(para.align),
                            style_id: None,
                            list: None,
                        });
                        prop_edits(edits, &p_path(at), &blank, &para.props);
                        live.insert(at, (para.id, para.runs, para.align, &para.props));
                        at += 1;
                    }
                }
            }
        }
    }
}

/// Edits that turn the saved table `old` at `path` into `cols` x `rows`. Rows and columns are
/// added before any is deleted, so the table never loses its last row or column on the way. A
/// tracked save marks a deleted row and leaves it in the file.
fn diff_table(
    edits: &mut Vec<DocEdit>,
    path: &str,
    old: &BaselineTable,
    cols: &[BlockId],
    rows: &[RowView<'_>],
    track_changes: bool,
) {
    let table_path = || path.to_string();
    let mut live: Vec<BlockId> = old.rows.iter().map(|row| row.id).collect();
    let mut at = 0;
    for row in rows {
        match live.iter().position(|id| *id == row.id) {
            Some(idx) => at = idx + 1,
            None => {
                edits.push(DocEdit::TableAddRow {
                    table_path: table_path(),
                    at_row: Some(at + 1),
                    cells: Vec::new(),
                });
                live.insert(at, row.id);
                at += 1;
            }
        }
    }
    let mut live_cols = old.cols.clone();
    let mut at = 0;
    for col in cols {
        match live_cols.iter().position(|id| id == col) {
            Some(idx) => at = idx + 1,
            None => {
                edits.push(DocEdit::TableAddCol {
                    table_path: table_path(),
                    at_col: Some(at + 1),
                });
                live_cols.insert(at, *col);
                at += 1;
            }
        }
    }
    for row in &old.rows {
        if !rows.iter().any(|r| r.id == row.id) {
            let idx = live.iter().position(|id| *id == row.id).unwrap_or(0);
            edits.push(DocEdit::TableDeleteRow {
                table_path: table_path(),
                row: idx + 1,
            });
            if !track_changes {
                live.remove(idx);
            }
        }
    }
    for col in &old.cols {
        if !cols.contains(col) {
            let idx = live_cols.iter().position(|id| id == col).unwrap_or(0);
            edits.push(DocEdit::TableDeleteCol {
                table_path: table_path(),
                col: idx + 1,
            });
            live_cols.remove(idx);
        }
    }
    diff_cells(edits, path, Some(old), rows, &live, track_changes);
}

/// Edits that turn the saved document into `current`. Each path is the block's path at the moment
/// that edit runs, so an earlier delete or insert never shifts a later target.
pub fn diff_blocks(baseline: &SavedBaseline, current: &[BlockView<'_>]) -> Vec<DocEdit> {
    diff_blocks_with(baseline, current, false)
}

/// [`diff_blocks`] for a save that tracks changes when `track_changes` is set: a deleted
/// paragraph, table, row or cell paragraph is then marked and stays in the file, so the paths
/// of what follows it keep counting it.
pub fn diff_blocks_with(
    baseline: &SavedBaseline,
    current: &[BlockView<'_>],
    track_changes: bool,
) -> Vec<DocEdit> {
    diff_blocks_and_order(baseline, current, track_changes).0
}

fn diff_blocks_and_order(
    baseline: &SavedBaseline,
    current: &[BlockView<'_>],
    track_changes: bool,
) -> (Vec<DocEdit>, Vec<(BlockId, bool)>) {
    let mut edits = Vec::new();
    let mut live: Vec<(BlockId, bool)> = baseline
        .blocks
        .iter()
        .map(|b| (b.id, b.para.is_none()))
        .collect();
    let now: HashMap<BlockId, &BlockView<'_>> = current.iter().map(|b| (b.id(), b)).collect();
    let saved: HashMap<BlockId, &BaselineBlock> =
        baseline.blocks.iter().map(|b| (b.id, b)).collect();

    for block in &baseline.blocks {
        if now.contains_key(&block.id) {
            continue;
        }
        let idx = live.iter().position(|b| b.0 == block.id).unwrap_or(0);
        let path = live_path(&live, idx);
        match &block.table {
            None => edits.push(DocEdit::DeleteParagraph { path }),
            Some(_) if track_changes => edits.push(DocEdit::DeleteTable { path }),
            // Deleting its last row removes the table from the file.
            Some(table) => edits.extend(table.rows.iter().map(|_| DocEdit::TableDeleteRow {
                table_path: path.clone(),
                row: 1,
            })),
        }
        if !track_changes {
            live.remove(idx);
        }
    }

    for (idx, (id, _)) in live.iter().enumerate() {
        let Some(view) = now.get(id) else { continue };
        let path = live_path(&live, idx);
        match (*view, &saved[id].para, &saved[id].table) {
            (
                BlockView::Paragraph {
                    runs,
                    align,
                    spacing,
                    indent,
                    images,
                    page_break_before,
                    props,
                    ..
                },
                Some(old),
                _,
            ) => {
                // A drawing removed earlier in this batch shifts the index of the later ones.
                let mut removed = 0;
                for (image, drawing_index) in &old.images {
                    if !images.iter().any(|i| i.id == *image) {
                        edits.push(DocEdit::DeleteImage {
                            path: path.clone(),
                            drawing_index: drawing_index - removed,
                        });
                        removed += 1;
                    }
                }
                let spacing =
                    (old.spacing != **spacing).then(|| (*spacing).clone().unwrap_or_default());
                let indent =
                    (old.indent != **indent).then(|| (*indent).clone().unwrap_or_default());
                let has_link = |runs: &[StyledRunInput]| runs.iter().any(|r| r.hyperlink.is_some());
                let align = (old.align != *align).then_some(*align);
                if old.runs != *runs {
                    edits.push(DocEdit::SetParagraph {
                        path: path.clone(),
                        runs: runs.to_vec(),
                        align,
                        spacing,
                        indent,
                        page_break_before: *page_break_before,
                        preserve_base_style: true,
                        edit_hyperlinks: has_link(&old.runs) || has_link(runs),
                    });
                } else if align.is_some()
                    || spacing.is_some()
                    || indent.is_some()
                    || page_break_before.is_some()
                {
                    // The runs stay as the file has them: only the paragraph is reformatted.
                    edits.push(DocEdit::SetParagraphProps {
                        path: path.clone(),
                        align,
                        spacing,
                        indent,
                        page_break_before: *page_break_before,
                        keep_next: None,
                        keep_lines: None,
                        widow_control: None,
                        tabs: PropChange::Keep,
                        borders: PropChange::Keep,
                        shading: PropChange::Keep,
                    });
                }
                prop_edits(&mut edits, &path, &old.props, props);
            }
            (BlockView::Table { cols, rows, .. }, _, Some(old)) => {
                diff_table(&mut edits, &path, old, cols, rows, track_changes);
            }
            _ => {}
        }
    }

    // Index in `live` where the next new block goes.
    let mut cursor = 0;
    for block in current {
        if let Some(old) = saved.get(&block.id()) {
            let mut at = live.iter().position(|b| b.0 == block.id()).unwrap_or(0);
            // Emit list changes in document order alongside inserts. A new paragraph
            // may start a group that these existing paragraphs must continue.
            if let BlockView::Paragraph {
                list: Some(list), ..
            } = block
            {
                edits.push(DocEdit::SetParagraphList {
                    path: live_path(&live, at),
                    list: list.clone(),
                });
            }
            // An image a saved paragraph did not have (its deletion was saved, then undone)
            // goes into a paragraph of its own right after it.
            if let (BlockView::Paragraph { images, .. }, Some(old)) = (block, &old.para) {
                for image in images.iter() {
                    if old.images.iter().any(|(id, _)| *id == image.id) {
                        continue;
                    }
                    if let Some(edit) = image.insert_edit(Some(live_path(&live, at))) {
                        edits.push(edit);
                        at += 1;
                        live.insert(at, (image.id, false));
                    }
                }
            }
            cursor = at + 1;
            continue;
        }
        let after_path = cursor.checked_sub(1).map(|prev| live_path(&live, prev));
        match block {
            BlockView::Paragraph {
                id,
                runs,
                align,
                spacing,
                indent,
                heading_level,
                images,
                list,
                page_break_before,
                props,
            } => {
                live.insert(cursor, (*id, false));
                let align = (*align != ParagraphAlign::Left).then_some(*align);
                // A new paragraph with an image is created by the image insert, then filled.
                let image = images.first();
                let links = runs.iter().any(|r| r.hyperlink.is_some());
                let mut fill = !runs.is_empty() || align.is_some();
                match image.and_then(|i| i.insert_edit(after_path.clone())) {
                    Some(edit) => edits.push(edit),
                    None => {
                        edits.push(DocEdit::InsertParagraphAfter {
                            after_path,
                            runs: runs.to_vec(),
                            heading_level: *heading_level,
                            align,
                            style_id: None,
                            list: None,
                        });
                        fill = false;
                    }
                }
                // The insert carries no spacing, indent, page break, link or list, so those
                // follow in edits of their own.
                let breaks = page_break_before.is_some();
                if fill || spacing.is_some() || indent.is_some() || breaks || links {
                    edits.push(DocEdit::SetParagraph {
                        path: live_path(&live, cursor),
                        runs: runs.to_vec(),
                        align: align.filter(|_| fill),
                        spacing: (*spacing).clone(),
                        indent: (*indent).clone(),
                        page_break_before: *page_break_before,
                        preserve_base_style: true,
                        edit_hyperlinks: links,
                    });
                }
                // A new heading has the style of its level already.
                let base = UndoPara {
                    style_id: props.style_id.clone().filter(|_| heading_level.is_some()),
                    ..UndoPara::default()
                };
                prop_edits(&mut edits, &live_path(&live, cursor), &base, props);
                if let Some(list @ Some(_)) = list {
                    edits.push(DocEdit::SetParagraphList {
                        path: live_path(&live, cursor),
                        list: list.clone(),
                    });
                }
            }
            BlockView::Table { id, cols, rows } => {
                live.insert(cursor, (*id, true));
                edits.push(DocEdit::InsertTable {
                    after_path,
                    rows: rows.len(),
                    cols: cols.len(),
                });
                diff_cells(
                    &mut edits,
                    &live_path(&live, cursor),
                    None,
                    rows,
                    &[],
                    false,
                );
            }
        }
        cursor += 1;
    }
    (edits, live)
}

pub fn diff_to_edits(baseline: &SavedBaseline, doc: &CanvasDoc) -> Vec<DocEdit> {
    diff_to_edits_with(baseline, doc, false)
}

/// The edits of a save, which tracks changes when `track_changes` is set.
pub fn diff_to_edits_with(
    baseline: &SavedBaseline,
    doc: &CanvasDoc,
    track_changes: bool,
) -> Vec<DocEdit> {
    diff_and_order(baseline, doc, track_changes).0
}

/// Physical body order after all edits, including tracked deletions and restored images.
pub(super) fn diff_and_order(
    baseline: &SavedBaseline,
    doc: &CanvasDoc,
    track_changes: bool,
) -> (Vec<DocEdit>, Vec<(BlockId, bool)>) {
    let views: Vec<BlockView<'_>> = doc
        .blocks
        .iter()
        .map(|block| match block {
            CanvasBlock::Paragraph(p) => {
                let saved = doc.saved.paras.get(&p.id);
                let old_list = saved.and_then(|s| s.list.as_ref());
                let old_break = saved.is_some_and(|s| s.page_break_before);
                let list = match (&p.list, old_list) {
                    (Some(list), Some(lm)) if list.unchanged(lm) => None,
                    (Some(list), _) => Some(Some(list.spec())),
                    (None, _) => old_list.map(|_| None),
                };
                BlockView::Paragraph {
                    id: p.id,
                    runs: &p.runs,
                    align: p.align,
                    spacing: &p.spacing,
                    indent: &p.indent,
                    heading_level: p.heading_level,
                    images: &p.images,
                    list,
                    page_break_before: (p.page_break_before != old_break)
                        .then_some(p.page_break_before),
                    props: Box::new(p.props()),
                }
            }
            CanvasBlock::Table(t) => BlockView::Table {
                id: t.id,
                cols: &t.col_ids,
                rows: t
                    .rows
                    .iter()
                    .map(|row| RowView {
                        id: row.id,
                        cells: row
                            .cells
                            .iter()
                            .map(|cell| CellView {
                                id: cell.id,
                                paras: cell
                                    .paras
                                    .iter()
                                    .map(|p| CellParaView {
                                        id: p.id,
                                        runs: &p.runs,
                                        align: p.align,
                                        props: p.props(),
                                    })
                                    .collect(),
                            })
                            .collect(),
                    })
                    .collect(),
            },
        })
        .collect();
    diff_blocks_and_order(baseline, &views, track_changes)
}

/// The paragraphs of a file cell; a nested table is not one of them.
fn cell_paragraphs(cell: &TableCellData) -> impl Iterator<Item = &ParagraphData> {
    cell.blocks.iter().filter_map(|block| match block {
        BodyBlock::Paragraph(p) => Some(p),
        BodyBlock::Table(_) => None,
    })
}

/// The tables nested in a file cell, and its paragraphs and tables in the order the file has
/// them.
fn cell_nested(cell: &TableCellData) -> (Vec<TableData>, Vec<CellChild>) {
    let (mut tables, mut order, mut paras) = (Vec::new(), Vec::new(), 0);
    for block in &cell.blocks {
        match block {
            BodyBlock::Paragraph(_) => {
                order.push(CellChild::Para(paras));
                paras += 1;
            }
            BodyBlock::Table(t) => {
                if super::table::validate_tables(std::slice::from_ref(block)).is_ok() {
                    order.push(CellChild::Table(tables.len()));
                    tables.push(t.clone());
                }
            }
        }
    }
    (tables, order)
}

fn image_count(p: &ParagraphData) -> usize {
    let is_image = |seg: &&InlineSegment| matches!(seg, InlineSegment::Image { .. });
    p.segments.iter().filter(is_image).count()
}

/// Whether canvas block `mine` and file block `theirs` have the same shape, so `theirs` can
/// take over the ids of `mine`, its images, rows, cells and cell paragraphs.
fn lines_up(mine: &CanvasBlock, theirs: &BodyBlock) -> bool {
    match (mine, theirs) {
        (CanvasBlock::Paragraph(p), BodyBlock::Paragraph(q)) => p.images.len() == image_count(q),
        (CanvasBlock::Table(t), BodyBlock::Table(u)) => {
            let same = |(a, b): (&TableCellBlock, &TableCellData)| {
                a.paras.len() == cell_paragraphs(b).count().max(1)
            };
            let rows = t.rows.iter().zip(&u.rows);
            t.rows.len() == u.rows.len()
                && rows.into_iter().all(|(a, b)| {
                    a.cells.len() == b.cells.len() && a.cells.iter().zip(&b.cells).all(same)
                })
        }
        _ => false,
    }
}

/// What [`CanvasDoc::restore_with`] changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreDelta {
    /// The text of this body or cell paragraph alone; only its block was laid out again.
    Single(Focus),
    /// More than that; the whole document was laid out again.
    Full,
}

/// The plain paragraphs of the document that a reload replaces, to be shaped only once.
#[derive(Default)]
struct Shaped {
    /// Each with the index of its block, by text; the first one comes last.
    paras: HashMap<String, Vec<(usize, ParaBlock)>>,
    /// The new block and the old one of each paragraph taken over.
    taken: Vec<(usize, usize)>,
}

/// The editable document: ordered blocks plus the font system that lays them out.
pub struct CanvasDoc {
    web_sources: ObjectSources,
    page_fields: PageFields,
    /// The charts among the objects, for the pages.
    pub(super) charts: ObjectSources,
    behind_images: Vec<(String, usize)>,
    pub fonts: FontSystem,
    pub blocks: Vec<CanvasBlock>,
    pub text_w: f32,
    /// Text width of the first section's page, which `text_w` stands for.
    page_text_px: i32,
    /// Total laid-out height in pixels.
    pub height: i32,
    /// How tracked changes are drawn; [`Self::set_markup`] changes it.
    pub markup: MarkupView,
    /// Distance between the automatic tab stops (`w:defaultTabStop`).
    pub default_tab_stop_twips: u32,
    /// The paragraph the keyboard acts on, which [`Self::set_active_style_id`] and
    /// [`Self::set_active_para_box`] change. Caret actions and typing set it; whatever else
    /// moves the focus sets it too.
    pub active: Focus,
    next_id: u64,
    saved: SavedProps,
    formats: HashMap<String, std::sync::Arc<TableFormat>>,
    /// The interactive constructor retains load errors for its caller. Export
    /// entry points use try_from_docx to return them before writing any files.
    pub table_format_error: Option<DocxError>,
    /// The media parts of the images by part path, each with the part revision it was last
    /// read at: a part path says which picture it holds only within one revision.
    media: HashMap<String, (Option<u64>, Option<CachedImagePayload>)>,
    shaped: Shaped,
}

/// Checks the tables of the headers and footers, which the canvas paints as the file has them.
fn story_tables(docx: &DocxDocument) -> Result<(), DocxError> {
    for story in docx
        .sections()
        .iter()
        .flat_map(|s| s.header_refs.iter().chain(&s.footer_refs))
    {
        super::table::validate_tables(&story.blocks)?;
    }
    Ok(())
}

fn row_revision(docx: &DocxDocument, path: &str, r: usize, kind: RevisionKind) -> bool {
    let row = format!("{path}/tr[{}]", r + 1);
    docx.revisions()
        .iter()
        .any(|rev| rev.kind == kind && rev.path == row)
}

impl CanvasDoc {
    /// Builds the canvas document and its saved baseline from an opened file.
    pub fn from_docx(fonts: FontSystem, docx: &DocxDocument, text_w: f32) -> (Self, SavedBaseline) {
        let mut doc = Self::empty(fonts, text_w);
        let baseline = doc.load(docx, Vec::new());
        (doc, baseline)
    }

    /// As [`Self::from_docx`] in place of `old`, with its fonts, and the tracked changes drawn as
    /// `markup`. Paragraphs that look the same are not shaped again, which leaves out those with
    /// tracked changes; the pairs are their blocks here and in `old`.
    pub(super) fn replacing(
        old: &mut Self,
        docx: &DocxDocument,
        text_w: f32,
        markup: MarkupView,
    ) -> (Self, SavedBaseline, Vec<(usize, usize)>) {
        let fonts = std::mem::replace(&mut old.fonts, shared_font_system());
        let mut doc = Self::empty(fonts, text_w);
        doc.markup = markup;
        let blocks = std::mem::take(&mut old.blocks).into_iter().enumerate();
        for (i, block) in blocks.rev().filter(|_| old.text_w == text_w) {
            if let CanvasBlock::Paragraph(p) = block {
                if p.plain() {
                    let same = doc.shaped.paras.entry(p.text()).or_default();
                    same.push((i, p));
                }
            }
        }
        let baseline = doc.load(docx, Vec::new());
        let taken = std::mem::take(&mut doc.shaped).taken;
        (doc, baseline, taken)
    }

    fn empty(fonts: FontSystem, text_w: f32) -> Self {
        Self {
            fonts,
            web_sources: HashMap::new(),
            page_fields: HashMap::new(),
            charts: HashMap::new(),
            behind_images: vec![],
            blocks: Vec::new(),
            text_w,
            page_text_px: 0,
            height: 0,
            markup: MarkupView::default(),
            default_tab_stop_twips: 720,
            active: Focus::Paragraph(0),
            next_id: 1,
            saved: SavedProps::default(),
            formats: HashMap::new(),
            table_format_error: None,
            media: HashMap::new(),
            shaped: Shaped::default(),
        }
    }

    /// Replaces the blocks with the content of `docx`. Each block takes its ids, and those of
    /// its images, from the block of `old` at the same position.
    pub fn try_from_docx(
        fonts: FontSystem,
        docx: &DocxDocument,
        width: f32,
    ) -> Result<(Self, SavedBaseline), DocxError> {
        let (mut doc, baseline) = Self::from_docx(fonts, docx, width);
        if let Some(error) = doc.table_format_error.take() {
            return Err(error);
        }
        Ok((doc, baseline))
    }

    fn read_formats(&mut self, docx: &DocxDocument) {
        fn columns(blocks: &[BodyBlock]) -> Result<(), DocxError> {
            for block in blocks {
                let BodyBlock::Table(t) = block else { continue };
                super::table::read_columns(t)?;
                for cell in t.rows.iter().flat_map(|r| &r.cells) {
                    columns(&cell.blocks)?;
                }
            }
            Ok(())
        }
        self.page_fields = page_fields(docx);
        self.formats.clear();
        // One pass over the main part reads the format of every body table.
        self.table_format_error = docx
            .all_table_formats()
            .and_then(|formats| {
                let formats = formats
                    .into_iter()
                    .map(|(p, f)| (p, std::sync::Arc::new(f)));
                self.formats.extend(formats);
                columns(docx.blocks())
            })
            .and_then(|()| story_tables(docx))
            .err();
        self.read_objects(docx);
    }

    /// After an edit of the headers and footers alone, which leaves the body as the canvas holds
    /// it: checks their tables again.
    pub fn sync_stories(&mut self, docx: &DocxDocument) {
        if self.table_format_error.is_some() {
            // The error may be the body's, which the edit kept.
            self.read_formats(docx);
        } else {
            self.table_format_error = story_tables(docx).err();
        }
    }

    fn read_objects(&mut self, docx: &DocxDocument) {
        self.web_sources.clear();
        for eq in docx.equations() {
            self.web_sources
                .entry(eq.para_path.clone())
                .or_default()
                .push(WebSource::Equation(eq.clone()));
        }
        self.charts = chart_sources(docx);
        for (path, charts) in &self.charts {
            let own = self.web_sources.entry(path.clone()).or_default();
            own.extend(charts.iter().cloned());
        }
        self.behind_images.clear();
        for a in docx
            .floating_anchors()
            .iter()
            .filter(|a| a.textbox_target.is_none() && behind(a))
        {
            self.behind_images
                .push((a.anchor_path.clone(), a.drawing_index));
        }
        for b in docx.textboxes() {
            let a = docx
                .floating_anchors()
                .iter()
                .find(|a| a.textbox_target.as_ref() == Some(&b.target));
            self.web_sources
                .entry(b.anchor_path.clone())
                .or_default()
                .push(WebSource::Card {
                    kind: ObjectKind::Textbox,
                    target: b.target.clone(),
                    lines: b.paragraphs.clone(),
                    width: a.map(|a| (a.width_emu / 9525) as i32),
                    behind: a.is_some_and(behind),
                });
        }
    }

    fn load(&mut self, docx: &DocxDocument, old: Vec<CanvasBlock>) -> SavedBaseline {
        let mut baseline = SavedBaseline::default();
        self.default_tab_stop_twips = docx.default_tab_stop_twips();
        self.page_text_px = first_text_px(docx);
        self.read_formats(docx);
        self.blocks.clear();
        let mut sections = docx.sections().iter().peekable();
        for (i, body) in docx.blocks().iter().enumerate() {
            let section = sections.peek().copied();
            let grid = section.and_then(|s| s.doc_grid.as_ref());
            let id = match old.get(i) {
                Some(kept) => kept.id(),
                None => self.fresh_id(),
            };
            match body {
                BodyBlock::Paragraph(p) => {
                    let mut block = self.read_para(p, id, p.heading_level);
                    block.grid_pitch_twips = active_grid_pitch(grid, p.snap_to_grid);
                    let same = self.shaped.paras.get_mut(&block.text());
                    match same.and_then(|same| same.pop_if(|(_, old)| block.take_shape(old))) {
                        Some((old, _)) => self.shaped.taken.push((i, old)),
                        None => block.rebuild(&mut self.fonts),
                    }
                    if section.and_then(|s| s.end_para_path.as_ref()) == Some(&p.path) {
                        sections.next();
                    }
                    block.page_break_before = p.page_break_before;
                    let kept = match old.get(i) {
                        Some(CanvasBlock::Paragraph(o)) => {
                            // Keep the template chosen here for Enter after saving.
                            if let (Some(before), Some(after)) = (&o.list, &mut block.list) {
                                after.kind = before.kind;
                            }
                            o.images.as_slice()
                        }
                        _ => &[],
                    };
                    block.images = self.load_para_images(docx, p, kept);
                    baseline.blocks.push(BaselineBlock {
                        id,
                        path: p.path.clone(),
                        para: Some(BaselinePara {
                            runs: block.runs.clone(),
                            align: p.align,
                            spacing: p.spacing.clone(),
                            indent: p.indent.clone(),
                            heading_level: p.heading_level,
                            has_revisions: p.has_revisions,
                            comment_ids: p.comment_ids.clone(),
                            images: block
                                .images
                                .iter()
                                .map(|i| (i.id, i.drawing_index))
                                .collect(),
                            props: block.props(),
                        }),
                        table: None,
                    });
                    self.blocks.push(CanvasBlock::Paragraph(block));
                }
                BodyBlock::Table(t) => {
                    let kept = match old.get(i) {
                        Some(CanvasBlock::Table(o)) => Some(o),
                        _ => None,
                    };
                    let pitch =
                        active_grid_pitch(grid, section.map(|s| s.adjust_line_height_in_table));
                    let (table, saved) = self.load_table(docx, t, id, kept, pitch);
                    baseline.blocks.push(BaselineBlock {
                        id,
                        path: t.path.clone(),
                        para: None,
                        table: Some(saved),
                    });
                    self.blocks.push(CanvasBlock::Table(table));
                }
            }
        }
        self.save_props(docx, &baseline);
        self.layout();
        baseline
    }

    /// The media part `path` of `docx`. It is read once for each revision of the part and
    /// decoded only when its bytes are not the ones decoded before, for that path or for the
    /// image `kept`.
    fn media(
        &mut self,
        docx: &DocxDocument,
        path: &str,
        kept: Option<&ImageItem>,
    ) -> Option<&CachedImagePayload> {
        let revision = docx.part_revision(path);
        let entry = self.media.entry(path.to_string()).or_insert((None, None));
        if revision.is_none() || entry.0 != revision {
            let bytes = docx.read_part_bytes(path).ok();
            if bytes.as_ref() != entry.1.as_ref().map(|p| &*p.source) {
                entry.1 = bytes.map(|bytes| {
                    let held = kept.and_then(|k| Some((k.source.clone()?, k.pixels.clone())));
                    match held.filter(|((source, _), _)| **source == bytes) {
                        Some(((source, extension), pixels)) => CachedImagePayload {
                            source,
                            extension,
                            pixels,
                        },
                        None => CachedImagePayload::new(path, bytes),
                    }
                });
            }
            entry.0 = revision;
        }
        entry.1.as_ref()
    }

    /// The inline images of file paragraph `p`, in the body or in a table cell. Each takes the
    /// id of the image of `kept` at its place, and its pixels from the part `docx` names.
    fn load_para_images(
        &mut self,
        docx: &DocxDocument,
        p: &ParagraphData,
        kept: &[ImageItem],
    ) -> Vec<ImageItem> {
        let mut images = Vec::new();
        for seg in &p.segments {
            let InlineSegment::Image {
                drawing_index,
                part_path,
                name,
                width_emu,
                height_emu,
                ..
            } = seg
            else {
                continue;
            };
            let kept = kept.get(images.len());
            let id = match kept {
                Some(kept) => kept.id,
                None => self.fresh_id(),
            };
            let payload = part_path.as_deref();
            let payload = payload.and_then(|path| self.media(docx, path, kept));
            let size = (*width_emu, *height_emu);
            images.push(ImageItem::from_cached_payload(
                id,
                *drawing_index,
                name.clone(),
                size,
                payload,
            ));
        }
        images
    }

    /// The block for file paragraph `p`, with what the file holds for it beyond its runs.
    fn load_para(&mut self, p: &ParagraphData, id: BlockId, heading: Option<u8>) -> ParaBlock {
        let mut block = self.read_para(p, id, heading);
        block.rebuild(&mut self.fonts);
        block
    }

    /// As [`Self::load_para`], with the text not shaped yet.
    fn read_para(&mut self, p: &ParagraphData, id: BlockId, heading: Option<u8>) -> ParaBlock {
        let (runs, text_w) = (runs_from_paragraph(p), self.text_w);
        let mut block = ParaBlock::unshaped(&mut self.fonts, id, runs, p.align, heading, text_w);
        block.orig_path = Some(p.path.clone());
        block.indent.clone_from(&p.indent);
        block.style_id.clone_from(&p.style);
        block.tabs.clone_from(&p.tabs);
        block.borders.clone_from(&p.borders);
        block.shading.clone_from(&p.shading);
        // The runs of the file carry what the paragraph style resolves to.
        block.look = StyleLook::File;
        SavedPara::new(p, None).apply(&mut block);
        if p.spacing.is_some() || heading.is_some() || block.runs.is_empty() {
            block.spacing.clone_from(&p.spacing);
        }
        block.has_revisions = p.has_revisions;
        if p.has_revisions {
            block.revision_segments.clone_from(&p.segments);
        }
        block.comment_ids.clone_from(&p.comment_ids);
        block.inline_anchors = inline_anchors(p, &self.page_fields);
        block
    }

    /// Reads from `docx` what `baseline`, the ids of its blocks, has no field for. Called
    /// whenever the file the canvas compares with changes.
    pub fn sync_saved(&mut self, docx: &DocxDocument, baseline: &SavedBaseline) {
        self.read_formats(docx);
        self.save_props(docx, baseline);
    }

    fn save_props(&mut self, docx: &DocxDocument, baseline: &SavedBaseline) {
        let mut saved = SavedProps::default();
        let para = |saved: &mut SavedProps, id: BlockId, p: &ParagraphData, pitch| {
            saved.paras.insert(id, SavedPara::new(p, pitch));
            let anchors = inline_anchors(p, &self.page_fields);
            if !anchors.is_empty() {
                saved.anchors.insert(id, anchors);
            }
            if p.has_revisions {
                saved.revisions.insert(id, p.segments.clone());
            }
        };
        let mut sections = docx.sections().iter().peekable();
        for (block, body) in baseline.blocks.iter().zip(docx.blocks()) {
            let section = sections.peek().copied();
            let grid = section.and_then(|s| s.doc_grid.as_ref());
            match (body, &block.table) {
                (BodyBlock::Paragraph(p), _) => {
                    para(&mut saved, block.id, p, active_grid_pitch(grid, None));
                    if section.and_then(|s| s.end_para_path.as_ref()) == Some(&p.path) {
                        sections.next();
                    }
                }
                (BodyBlock::Table(t), Some(ids)) => {
                    let pitch =
                        active_grid_pitch(grid, section.map(|s| s.adjust_line_height_in_table));
                    saved.tables.insert(block.id, (t.borders.clone(), t.width));
                    let format = self.formats.get(&t.path).cloned().unwrap_or_default();
                    saved.formats.insert(block.id, format.clone());
                    for (r, (row_ids, row)) in ids.rows.iter().zip(&t.rows).enumerate() {
                        let fmt = format.rows.get(r);
                        saved.heights.insert(
                            row_ids.id,
                            (
                                fmt.and_then(|f| f.height),
                                row_revision(docx, &t.path, r, RevisionKind::TableRowInsert),
                            ),
                        );
                        let row_props = (
                            row.grid_before,
                            row.tbl_header,
                            row.cant_split,
                            row.deleted
                                || row_revision(docx, &t.path, r, RevisionKind::TableRowDelete),
                        );
                        saved.rows.insert(row_ids.id, row_props);
                        for (c, (cell_ids, cell)) in
                            row_ids.cells.iter().zip(&row.cells).enumerate()
                        {
                            if let Some(v) = fmt.and_then(|f| f.cells.get(c)) {
                                saved.cell_formats.insert(cell_ids.id, v.clone());
                            }
                            let resolved = cell.resolved_style.as_deref().cloned();
                            let (shading, borders) = (cell.shading.clone(), cell.borders.clone());
                            let style = (shading, cell.v_align, borders, resolved);
                            saved.cells.insert(cell_ids.id, style);
                            if cell.blocks.iter().any(|b| matches!(b, BodyBlock::Table(_))) {
                                saved.nested.insert(cell_ids.id, cell_nested(cell));
                            }
                            for (ids, p) in cell_ids.paras.iter().zip(cell_paragraphs(cell)) {
                                para(&mut saved, ids.id, p, pitch);
                            }
                        }
                    }
                }
                (BodyBlock::Table(_), None) => {}
            }
        }
        self.saved = saved;
    }

    /// The blocks that draw the tables `nested` in a cell. They have no baseline: nothing in
    /// them is edited or saved.
    fn load_nested(
        &mut self,
        docx: &DocxDocument,
        nested: &[TableData],
        pitch: Option<i32>,
    ) -> Vec<TableBlock> {
        let mut tables = Vec::with_capacity(nested.len());
        for data in nested {
            let id = self.fresh_id();
            tables.push(self.load_table(docx, data, id, None, pitch).0);
        }
        tables
    }

    /// Builds the table block for `data`. Each cell shows and edits its paragraphs; a table
    /// nested in it is shown between them and stays in the file untouched.
    fn load_table(
        &mut self,
        docx: &DocxDocument,
        data: &TableData,
        id: BlockId,
        kept: Option<&TableBlock>,
        pitch: Option<i32>,
    ) -> (TableBlock, BaselineTable) {
        // Keep the same empty placeholder in the baseline. Saving other blocks leaves
        // the original table in the package, including its unrepresentable grid.
        let (cols, source, grid) = super::table::display_grid(data);
        let format = self.formats.get(&data.path).cloned().unwrap_or_default();
        let mut col_ids = Vec::with_capacity(cols);
        for c in 0..cols {
            col_ids.push(match kept.and_then(|k| k.col_ids.get(c)) {
                Some(id) => *id,
                None => self.fresh_id(),
            });
        }
        let mut saved = BaselineTable {
            cols: col_ids.clone(),
            rows: Vec::new(),
        };
        let mut rows = Vec::new();
        for (r, row) in source.iter().enumerate() {
            let kept_row = kept.and_then(|k| k.rows.get(r));
            let row_id = match kept_row {
                Some(kept) => kept.id,
                None => self.fresh_id(),
            };
            let (mut cells, mut saved_cells) = (Vec::new(), Vec::new());
            for (c, cell) in row.cells.iter().enumerate() {
                let kept_cell = kept_row.and_then(|k| k.cells.get(c));
                let cell_id = match kept_cell {
                    Some(kept) => kept.id,
                    None => self.fresh_id(),
                };
                let (mut paras, mut saved_paras) = (Vec::new(), Vec::new());
                for (i, p) in cell_paragraphs(cell).enumerate() {
                    let kept = kept_cell.and_then(|k| k.paras.get(i));
                    let id = match kept {
                        Some(kept) => kept.id,
                        None => self.fresh_id(),
                    };
                    let mut para = self.load_para(p, id, p.heading_level);
                    para.grid_pitch_twips = pitch.filter(|_| p.snap_to_grid != Some(false));
                    let kept = kept.map_or(&[][..], |k| &k.images);
                    para.images = self.load_para_images(docx, p, kept);
                    saved_paras.push(BaselineCellPara {
                        id,
                        path: p.path.clone(),
                        runs: para.runs.clone(),
                        align: p.align,
                        has_revisions: p.has_revisions,
                        comment_ids: p.comment_ids.clone(),
                        props: para.props(),
                    });
                    paras.push(para);
                }
                if paras.is_empty() {
                    let (id, align, text_w) = (self.fresh_id(), ParagraphAlign::Left, self.text_w);
                    paras.push(ParaBlock::new(
                        &mut self.fonts,
                        id,
                        Vec::new(),
                        align,
                        None,
                        text_w,
                    ));
                    saved_paras.push(BaselineCellPara {
                        id,
                        path: format!("{}/p[1]", cell.path),
                        runs: Vec::new(),
                        align,
                        has_revisions: false,
                        comment_ids: Vec::new(),
                        props: UndoPara::default(),
                    });
                }
                saved_cells.push(BaselineCell {
                    id: cell_id,
                    paras: saved_paras,
                });
                let (nested, order) = cell_nested(cell);
                cells.push(TableCellBlock {
                    id: cell_id,
                    format: format
                        .rows
                        .get(r)
                        .and_then(|f| f.cells.get(c))
                        .cloned()
                        .unwrap_or_default(),
                    grid_span: cell.grid_span,
                    v_merge: cell.v_merge,
                    shading: cell.shading.clone(),
                    v_align: cell.v_align,
                    borders: cell.borders.clone(),
                    resolved_style: cell.resolved_style.as_deref().cloned(),
                    paras,
                    nested_tables: self.load_nested(docx, &nested, pitch),
                    order,
                });
            }
            saved.rows.push(BaselineRow {
                id: row_id,
                cells: saved_cells,
            });
            rows.push(TableRowBlock {
                id: row_id,
                grid_before: row.grid_before,
                tbl_header: row.tbl_header,
                cant_split: row.cant_split,
                deleted: row.deleted
                    || row_revision(docx, &data.path, r, RevisionKind::TableRowDelete),
                inserted: row_revision(docx, &data.path, r, RevisionKind::TableRowInsert),
                height: format.rows.get(r).and_then(|f| f.height),
                cells,
            });
        }
        let merged = |row: &TableRowBlock| {
            row.cells.len() != cols
                || row
                    .cells
                    .iter()
                    .any(|cell| cell.grid_span > 1 || cell.v_merge.is_some())
        };
        let table = TableBlock {
            id,
            format,
            orig_path: Some(data.path.clone()),
            grid_cols_dxa: grid.to_vec(),
            width: data.width,
            col_ids,
            has_merged_cells: rows.iter().any(merged),
            rows,
            borders: data.borders.clone(),
            footprints: Vec::new(),
            y_top: 0,
            height: 0,
            col_xs: Vec::new(),
            col_ws: Vec::new(),
            row_ys: Vec::new(),
            row_hs: Vec::new(),
        };
        (table, saved)
    }

    /// After a save: reloads from the reopened file, keeping the ids of the blocks, rows, cells
    /// and images that were saved. The flag is `false` when the file does not line up with the
    /// canvas block for block; everything then has a fresh id and older undo steps no longer
    /// apply.
    pub fn rebase(&mut self, docx: &DocxDocument) -> (SavedBaseline, bool) {
        let lines_up = self.blocks.len() == docx.blocks().len()
            && self
                .blocks
                .iter()
                .zip(docx.blocks())
                .all(|(mine, theirs)| lines_up(mine, theirs));
        let old = if lines_up {
            std::mem::take(&mut self.blocks)
        } else {
            Vec::new()
        };
        (self.load(docx, old), lines_up)
    }

    pub(super) fn fresh_id(&mut self) -> BlockId {
        let id = BlockId(self.next_id);
        self.next_id += 1;
        id
    }

    /// Numbers the list items and assigns each block its vertical position.
    pub fn layout(&mut self) {
        // Item counts per level of each list; a deeper level starts again under a new parent.
        let mut counts: HashMap<(Option<i32>, ListKind), [Option<i32>; 9]> = HashMap::new();
        let tab_px = self.default_tab_stop_twips as f32 / 15.0;
        for block in &mut self.blocks {
            match block {
                CanvasBlock::Paragraph(p) => p.tab_px = tab_px,
                CanvasBlock::Table(t) => {
                    let cells = t.rows.iter_mut().flat_map(|row| &mut row.cells);
                    cells
                        .flat_map(|cell| &mut cell.paras)
                        .for_each(|p| p.tab_px = tab_px);
                }
            }
            if let CanvasBlock::Paragraph(ParaBlock {
                id,
                list: Some(list),
                ..
            }) = block
            {
                let at = usize::from(list.level.min(8));
                let counts = counts.entry((list.num_id, list.kind)).or_default();
                for parent in &mut counts[..at] {
                    parent.get_or_insert(1);
                }
                counts[at] = Some(
                    list.start_override
                        .unwrap_or_else(|| counts[at].map_or(1, |n| n.saturating_add(1))),
                );
                counts[at + 1..].fill(None);
                if let Some(lm) = self
                    .saved
                    .paras
                    .get(id)
                    .and_then(|s| s.list.as_ref())
                    .filter(|lm| list.unchanged(lm))
                {
                    list.marker.clone_from(&lm.marker);
                } else {
                    list.marker = list_marker(list.kind, at, counts);
                }
            }
        }
        let (mut y, text_w) = (0i32, self.text_w);
        for block in &mut self.blocks {
            match block {
                CanvasBlock::Paragraph(p) => {
                    let spacing = p.spacing.as_ref();
                    let px =
                        |twips: Option<u32>| twips.map_or(0, |t| twips_to_px(bounded_twips(t)));
                    // A page break takes a strip right above the text.
                    let strip = if p.page_break_before { PAGE_BREAK_H } else { 0 };
                    let before = px(spacing.and_then(|s| s.before_twips)) + strip;
                    let after = px(spacing.and_then(|s| s.after_twips));
                    if std::mem::take(&mut p.laid_out) {
                        p.y_top = y.saturating_add(before);
                    } else {
                        p.markup = None;
                        p.layout(&mut self.fonts, 0, y.saturating_add(before), text_w as i32);
                        p.project(&mut self.fonts, self.markup);
                    }
                    p.place_objects(&mut self.fonts, &self.web_sources);
                    y = y.saturating_add(before + after);
                }
                CanvasBlock::Table(t) => {
                    t.layout_with_objects(
                        &mut self.fonts,
                        text_w,
                        self.page_text_px,
                        y,
                        self.markup,
                        &self.web_sources,
                    );
                }
            }
            y = y.saturating_add(block.height()).saturating_add(BLOCK_GAP);
        }
        self.height = (y - BLOCK_GAP).max(0);
        join_boxes(self.blocks.iter_mut().map(|block| match block {
            CanvasBlock::Paragraph(p) => Some(p),
            CanvasBlock::Table(_) => None,
        }));
    }

    /// The paragraph style of the active paragraph, when it names one.
    pub fn active_style_id(&self) -> Option<&str> {
        self.para_at(self.active)?.style_id.as_deref()
    }

    /// Gives the active paragraph the paragraph style `style_id`, a heading of `heading_level`
    /// when the style is one. Its runs stay as they are, so saving writes the style alone.
    /// `false` when nothing changed.
    pub fn set_active_style_id(&mut self, style_id: String, heading_level: Option<u8>) -> bool {
        let same = |p: &ParaBlock| {
            p.style_id.as_deref() == Some(&style_id) && p.heading_level == heading_level
        };
        if self.para_at(self.active).is_none_or(same) {
            return false;
        }
        self.edit_para(self.active, |p| {
            p.style_id = Some(style_id);
            p.heading_level = heading_level;
            p.look = StyleLook::Restyled;
            p.caret()
        });
        true
    }

    /// Changes the box of the active paragraph: each of `borders`, `shading` and `tabs` that
    /// is given replaces what the paragraph has (`Some(None)` takes it off). `false` when
    /// nothing changed.
    pub fn set_active_para_box(
        &mut self,
        borders: Option<Option<ParagraphBorders>>,
        shading: Option<Option<String>>,
        tabs: Option<Vec<TabStop>>,
    ) -> bool {
        let Some(old) = self.para_at(self.active).map(ParaBlock::props) else {
            return false;
        };
        let new = UndoPara {
            borders: borders.unwrap_or_else(|| old.borders.clone()),
            shading: shading.unwrap_or_else(|| old.shading.clone()),
            tabs: tabs.unwrap_or_else(|| old.tabs.clone()),
            ..old.clone()
        };
        if new == old {
            return false;
        }
        self.edit_para(self.active, |p| {
            p.set_props(&new);
            p.caret()
        });
        true
    }

    pub fn set_markup(&mut self, markup: MarkupView) {
        self.markup = markup;
        self.layout();
    }

    pub fn set_width(&mut self, text_w: f32) {
        self.text_w = text_w;
        for block in &mut self.blocks {
            // Table cells take their width from the table layout.
            if let CanvasBlock::Paragraph(p) = block {
                p.editor.with_buffer_mut(|b| b.set_size(Some(text_w), None));
            }
        }
        self.layout();
    }

    /// Body paragraph `idx`; `None` for a table.
    pub fn para(&self, idx: usize) -> Option<&ParaBlock> {
        match self.blocks.get(idx)? {
            CanvasBlock::Paragraph(p) => Some(p),
            CanvasBlock::Table(_) => None,
        }
    }

    pub fn para_mut(&mut self, idx: usize) -> Option<&mut ParaBlock> {
        match self.blocks.get_mut(idx)? {
            CanvasBlock::Paragraph(p) => Some(p),
            CanvasBlock::Table(_) => None,
        }
    }

    /// The paragraph that `at` edits: a body paragraph or a paragraph of a table cell.
    pub fn para_at(&self, at: Focus) -> Option<&ParaBlock> {
        match (self.blocks.get(at.block())?, at) {
            (CanvasBlock::Paragraph(p), _) => Some(p),
            (CanvasBlock::Table(t), Focus::Cell { row, col, para, .. }) => {
                t.rows.get(row)?.cells.get(col)?.paras.get(para)
            }
            (CanvasBlock::Table(_), _) => None,
        }
    }

    pub fn para_at_mut(&mut self, at: Focus) -> Option<&mut ParaBlock> {
        para_in(&mut self.blocks, at)
    }

    /// Visible text in reading order, visiting a merged cell only at its master.
    pub fn reading_order_focuses(&self) -> Vec<Focus> {
        let mut out = Vec::new();
        for (block, b) in self.blocks.iter().enumerate() {
            match b {
                CanvasBlock::Paragraph(_) => out.push(Focus::Paragraph(block)),
                CanvasBlock::Table(t) => {
                    for f in &t.footprints {
                        let (row, col) = (f.physical_row, f.physical_col);
                        out.extend((0..t.rows[row].cells[col].paras.len()).map(|para| {
                            Focus::Cell {
                                block,
                                row,
                                col,
                                para,
                            }
                        }));
                    }
                }
            }
        }
        out
    }

    /// Every editable paragraph in document order: body paragraphs and those of table cells.
    pub fn para_focuses(&self) -> Vec<Focus> {
        let mut out = Vec::new();
        for (block, b) in self.blocks.iter().enumerate() {
            match b {
                CanvasBlock::Paragraph(_) => out.push(Focus::Paragraph(block)),
                CanvasBlock::Table(t) => {
                    for (row, r) in t.rows.iter().enumerate() {
                        if !r.visible(self.markup) {
                            continue;
                        }
                        for (col, cell) in r.cells.iter().enumerate() {
                            let at = |para| Focus::Cell {
                                block,
                                row,
                                col,
                                para,
                            };
                            out.extend((0..cell.paras.len()).map(at));
                        }
                    }
                }
            }
        }
        out
    }

    /// Live counts over body paragraphs and table cells, as `DocxDocument::stats` counts them.
    pub fn stats(&self) -> DocStats {
        let is_table = |b: &&CanvasBlock| matches!(b, CanvasBlock::Table(_));
        let mut stats = DocStats {
            tables: self.blocks.iter().filter(is_table).count(),
            ..DocStats::default()
        };
        for text in self
            .para_focuses()
            .into_iter()
            .filter_map(|at| self.para_at(at))
            .map(ParaBlock::text)
        {
            stats.paragraphs += 1;
            stats.words += text.split_whitespace().count();
            for ch in text.chars() {
                stats.chars_with_spaces += 1;
                stats.chars_without_spaces += usize::from(!ch.is_whitespace());
                let hangul =
                    matches!(ch as u32, 0xAC00..=0xD7A3 | 0x3131..=0x318E | 0x1100..=0x11FF);
                stats.hangul_chars += usize::from(hangul);
            }
        }
        stats
    }

    /// Changes the spacing or indent of body paragraph `idx` and lays it out again.
    pub fn format_para(&mut self, idx: usize, change: impl FnOnce(&mut ParaBlock)) {
        self.edit_para(Focus::Paragraph(idx), |p| {
            change(p);
            p.caret()
        });
    }

    /// The `num_id` for body paragraphs `first..=last` becoming a `kind` list: that of a `kind`
    /// list right above or below, which they then continue, else a new negative id.
    pub fn list_group(&self, first: usize, last: usize, kind: ListKind) -> i32 {
        let near = |idx: Option<usize>| {
            let list = self.para(idx?)?.list.as_ref()?;
            list.num_id.filter(|_| list.kind == kind)
        };
        near(first.checked_sub(1))
            .or_else(|| near(last.checked_add(1)))
            .unwrap_or_else(|| self.fresh_list_group())
    }

    pub(super) fn fresh_list_group(&self) -> i32 {
        let ids = self.blocks.iter().filter_map(|b| match b {
            CanvasBlock::Paragraph(p) => p.list.as_ref()?.num_id,
            CanvasBlock::Table(_) => None,
        });
        if let Some(next) = ids.clone().fold(0, i32::min).checked_sub(1) {
            return next;
        }
        let used: std::collections::HashSet<_> = ids.filter(|&id| id < 0).collect();
        (i32::MIN..0).rev().find(|id| !used.contains(id)).unwrap()
    }

    pub fn index_of(&self, id: BlockId) -> Option<usize> {
        self.blocks.iter().position(|b| b.id() == id)
    }

    /// Where the paragraph with `id`, in the body or in a table cell, is now.
    pub fn focus_of(&self, id: BlockId) -> Option<Focus> {
        self.find_para(|p| p.id == id)
    }

    /// The first paragraph, in the body or in a table cell, that `matches`.
    pub fn find_para(&self, matches: impl Fn(&ParaBlock) -> bool) -> Option<Focus> {
        let found = |&at: &Focus| self.para_at(at).is_some_and(&matches);
        self.para_focuses().into_iter().find(found)
    }

    /// What a click at document point `(x, y)` on block `block` focuses.
    pub fn focus_at(&self, block: usize, x: i32, y: i32) -> Focus {
        match self.blocks.get(block) {
            Some(CanvasBlock::Paragraph(p)) => {
                let hit = |image: &ImageItem| {
                    let (ix, iy, iw, ih) = image.rect;
                    let (ix, iy) = (p.x_left + ix, p.y_top + iy);
                    (ix..ix + iw).contains(&x) && (iy..iy + ih).contains(&y)
                };
                match p.images.iter().position(hit) {
                    Some(image_idx) => Focus::Image { block, image_idx },
                    None => Focus::Paragraph(block),
                }
            }
            Some(CanvasBlock::Table(t)) => match t.hit_test(x, y - t.y_top) {
                Some((row, col, para)) => Focus::Cell {
                    block,
                    row,
                    col,
                    para,
                },
                None => Focus::Paragraph(block),
            },
            None => Focus::Paragraph(block),
        }
    }

    /// Index of the paragraph nearest to `from` in direction `step` (`-1` or `1`).
    pub fn adjacent_para(&self, from: usize, step: isize) -> Option<usize> {
        let mut idx = from.checked_add_signed(step)?;
        while idx < self.blocks.len() {
            if self.para(idx).is_some() {
                return Some(idx);
            }
            idx = idx.checked_add_signed(step)?;
        }
        None
    }

    /// Index of the block drawn at document height `y` (the nearest one when `y` is in a gap).
    pub fn block_at_y(&self, y: i32) -> Option<usize> {
        let after = self.blocks.partition_point(|b| b.y_top() <= y);
        let Some(prev) = after.checked_sub(1) else {
            return (!self.blocks.is_empty()).then_some(0);
        };
        if let Some(next) = self.blocks.get(after) {
            let prev_bottom = self.blocks[prev].y_top() + self.blocks[prev].height();
            if y >= prev_bottom && (next.y_top() - y) < (y - prev_bottom) {
                return Some(after);
            }
        }
        Some(prev)
    }

    /// Runs `edit` on the paragraph at `at`, re-lays it out and puts the caret at the returned
    /// offset.
    fn edit_para(&mut self, at: Focus, edit: impl FnOnce(&mut ParaBlock) -> usize) {
        let Some(p) = para_in(&mut self.blocks, at) else {
            return;
        };
        let caret = edit(p);
        p.rebuild(&mut self.fonts);
        p.set_caret(caret);
        self.layout();
    }

    /// As [`Self::edit_para`] for an `edit` of the text alone. Such an edit of a body or cell
    /// paragraph renumbers no list and moves no box, so its block alone is laid out again.
    fn edit_text(&mut self, at: Focus, edit: impl FnOnce(&mut ParaBlock) -> usize) {
        if self.markup == MarkupView::Original {
            self.set_markup(MarkupView::Simple);
        }
        if matches!(at, Focus::Image { .. }) {
            return self.edit_para(at, edit);
        }
        let Some(p) = para_in(&mut self.blocks, at) else {
            return;
        };
        let caret = edit(p);
        p.rebuild(&mut self.fonts);
        p.set_caret(caret);
        self.relayout_block(at.block());
    }

    /// Lays out block `idx` again in place, after a change to the text of one of its
    /// paragraphs; the blocks below it move by what its height changed.
    fn relayout_block(&mut self, idx: usize) {
        let Self { blocks, fonts, .. } = self;
        let Some((block, below)) = blocks.get_mut(idx..).and_then(<[_]>::split_first_mut) else {
            return;
        };
        let old_h = block.height();
        match block {
            CanvasBlock::Paragraph(p) => {
                p.markup = None;
                p.layout(fonts, 0, p.y_top, self.text_w as i32);
                p.project(fonts, self.markup);
                p.place_objects(fonts, &self.web_sources);
            }
            CanvasBlock::Table(t) => {
                let (text_w, page_text_px, y_top) = (self.text_w, self.page_text_px, t.y_top);
                t.layout_with_objects(
                    fonts,
                    text_w,
                    page_text_px,
                    y_top,
                    self.markup,
                    &self.web_sources,
                );
            }
        }
        let grown = block.height() - old_h;
        self.height += grown;
        for block in below.iter_mut().filter(|_| grown != 0) {
            match block {
                CanvasBlock::Paragraph(p) => p.y_top += grown,
                CanvasBlock::Table(t) => {
                    t.shift(0, grown);
                }
            }
        }
    }

    /// Runs a caret or selection `action` (in paragraph coordinates) on the paragraph at `at`.
    pub fn act(&mut self, at: Focus, action: Action) {
        self.active = at;
        if let Some(p) = para_in(&mut self.blocks, at) {
            // A point of the tracked-change layout is one of the text that the editor holds.
            let action = match action {
                Action::Click { x, y } => {
                    let (x, y) = p.editor_point(x, y);
                    Action::Click { x, y }
                }
                Action::DoubleClick { x, y } => {
                    let (x, y) = p.editor_point(x, y);
                    Action::DoubleClick { x, y }
                }
                Action::Drag { x, y } => {
                    let (x, y) = p.editor_point(x, y);
                    Action::Drag { x, y }
                }
                other => other,
            };
            p.editor.action(&mut self.fonts, action);
            p.editor.shape_as_needed(&mut self.fonts, false);
        }
    }

    pub fn insert(&mut self, at: Focus, offset: usize, text: &str, style: &StyledRunInput) {
        self.active = at;
        self.edit_text(at, |p| {
            p.insert(offset, text, style);
            offset + text.len()
        });
    }

    pub fn delete(&mut self, at: Focus, start: usize, end: usize) {
        self.active = at;
        self.edit_text(at, |p| {
            p.delete(start, end);
            start
        });
    }

    /// Sets the alignment of the paragraph at `at` and lays it out again.
    pub fn set_align(&mut self, at: Focus, align: ParagraphAlign) {
        self.edit_para(at, |p| {
            p.align = align;
            p.caret()
        });
    }

    /// Applies `change` to the style of `start..end` and keeps that range selected.
    pub fn restyle(
        &mut self,
        at: Focus,
        start: usize,
        end: usize,
        change: impl Fn(&mut StyledRunInput),
    ) {
        self.edit_para(at, |p| {
            let a = split_runs_at(&mut p.runs, start);
            let b = split_runs_at(&mut p.runs, end);
            p.runs[a..b].iter_mut().for_each(&change);
            p.settle();
            end
        });
        if let Some(p) = self.para_at_mut(at) {
            p.select(start, end);
        }
    }

    /// Marks `range` of the paragraph at `at` as the syllable being composed (or clears it).
    pub fn set_preedit(&mut self, at: Focus, range: Option<(usize, usize)>) {
        self.edit_text(at, |p| {
            p.preedit = range;
            range.map_or_else(|| p.caret(), |r| r.1)
        });
    }

    /// Puts `text` in place of `old`, the syllable that was being composed (empty when none
    /// was), and marks `preedit` as the one being composed now. The text and the mark change
    /// together, so the paragraph is laid out once and never with a mark the text has left.
    pub fn replace_preedit(
        &mut self,
        at: Focus,
        old: (usize, usize),
        text: &str,
        style: &StyledRunInput,
        preedit: Option<(usize, usize)>,
    ) {
        self.active = at;
        self.edit_text(at, |p| {
            if old.0 < old.1 {
                p.delete(old.0, old.1);
            }
            p.insert(old.0, text, style);
            p.preedit = preedit;
            old.0 + text.len()
        });
    }

    /// Splits the paragraph at `at` at `offset`; the tail becomes a new paragraph right after
    /// it, in the body or in the same table cell.
    pub fn split(&mut self, at: impl Into<Focus>, offset: usize) {
        let at = at.into();
        if self.markup == MarkupView::Original {
            self.markup = MarkupView::Simple;
        }
        let id = self.fresh_id();
        let text_w = self.text_w;
        let Some(p) = para_in(&mut self.blocks, at) else {
            return;
        };
        let at_end = offset >= p.text().len();
        let style = p.style_at(offset);
        let cut = split_runs_at(&mut p.runs, offset);
        let tail = p.runs.split_off(cut);
        if p.runs.is_empty() {
            p.empty_style = style.clone();
        }
        p.settle();
        p.rebuild(&mut self.fonts);
        // Enter at the end of a heading starts body text, as in Word.
        let heading = if at_end { None } else { p.heading_level };
        let mut new = ParaBlock::new(&mut self.fonts, id, tail, p.align, heading, text_w);
        // Enter in a list item starts the next item.
        new.list.clone_from(&p.list);
        new.list_marker.clone_from(&p.list_marker);
        if let Some(list) = &mut new.list {
            list.start_override = None;
        }
        // The new paragraph is of the same style and box, but body text after a heading.
        if heading.is_some() || p.heading_level.is_none() {
            new.set_props(&p.props());
        }
        if new.runs.is_empty() {
            new.empty_style = style;
        }
        new.rebuild(&mut self.fonts);
        match (cell_in(&mut self.blocks, at), at) {
            (Some(cell), Focus::Cell { para, .. }) => cell.paras.insert(para + 1, new),
            _ => self
                .blocks
                .insert(at.block() + 1, CanvasBlock::Paragraph(new)),
        }
        self.layout();
    }

    /// Joins the cell paragraph at `at` onto the end of the one before it in the same cell and
    /// returns the join offset. A paragraph with tracked changes stays a separate one, and so
    /// does one whose images the join would drop.
    pub fn merge_cell_para(&mut self, at: Focus) -> Option<usize> {
        let Focus::Cell {
            block,
            row,
            col,
            para,
        } = at
        else {
            return None;
        };
        let prev = para.checked_sub(1)?;
        let paras = &mut cell_in(&mut self.blocks, at)?.paras;
        if paras.get(para)?.has_revisions || paras[prev].has_revisions {
            return None;
        }
        // The file keeps a drawing with its paragraph: one with images is never joined away.
        // Below an empty paragraph it takes that one's place instead.
        if !paras[para].images.is_empty() {
            let empty = paras[prev].runs.is_empty() && paras[prev].images.is_empty();
            if !empty {
                return None;
            }
            paras.remove(prev);
            let para = prev;
            let at = Focus::Cell {
                block,
                row,
                col,
                para,
            };
            self.edit_para(at, |_| 0);
            return Some(0);
        }
        let removed = paras.remove(para);
        let offset = paras[prev].text().len();
        let para = prev;
        let prev = Focus::Cell {
            block,
            row,
            col,
            para,
        };
        self.edit_para(prev, |p| {
            p.runs.extend(removed.runs);
            p.settle();
            offset
        });
        Some(offset)
    }

    /// Joins paragraph `idx` onto the end of the block before it and returns the join offset.
    /// Only two plain paragraphs join: a table or a paragraph with tracked changes on either
    /// side stays a separate block, and so does a paragraph whose images the join would drop.
    pub fn merge_with_prev(&mut self, idx: usize) -> Option<usize> {
        let prev = idx.checked_sub(1)?;
        let plain = |p: &ParaBlock| !p.has_revisions;
        let joins = |p: &ParaBlock| plain(p) && p.images.is_empty();
        if !(self.para(prev).is_some_and(plain) && self.para(idx).is_some_and(joins)) {
            return None;
        }
        // Joining onto an empty paragraph removes the empty one, so the paragraph with the text
        // keeps its identity and with it its bookmarks and comments in the file.
        let empty = |p: &ParaBlock| p.runs.is_empty() && p.images.is_empty();
        if self.para(prev).is_some_and(empty) {
            self.blocks.remove(prev);
            self.edit_para(Focus::Paragraph(prev), |_| 0);
            return Some(0);
        }
        let CanvasBlock::Paragraph(removed) = self.blocks.remove(idx) else {
            return None;
        };
        let offset = self.para(prev).map_or(0, |p| p.text().len());
        self.edit_para(Focus::Paragraph(prev), |p| {
            p.runs.extend(removed.runs);
            p.settle();
            offset
        });
        Some(offset)
    }

    /// Inserts a new paragraph holding the image in `bytes` (PNG, JPEG, BMP or WebP) as block
    /// `at`. `size_emu` overrides the natural size.
    pub fn insert_image(
        &mut self,
        at: usize,
        bytes: Vec<u8>,
        name: Option<String>,
        size_emu: Option<(u64, u64)>,
    ) -> Result<(), String> {
        let image = ImageItem::from_bytes(self.fresh_id(), bytes, name, size_emu)?;
        let (id, align, text_w) = (self.fresh_id(), ParagraphAlign::Left, self.text_w);
        let mut para = ParaBlock::new(&mut self.fonts, id, Vec::new(), align, None, text_w);
        para.images.push(image);
        self.blocks.insert(at, CanvasBlock::Paragraph(para));
        self.layout();
        Ok(())
    }

    pub fn remove_image(&mut self, block: usize, image_idx: usize) {
        if let Some(p) = self.para_mut(block) {
            if image_idx < p.images.len() {
                p.images.remove(image_idx);
            }
        }
        self.layout();
    }

    pub fn snapshot(&self) -> Vec<UndoBlockData> {
        let para_data = |p: &ParaBlock| UndoCellPara {
            id: p.id,
            runs: p.runs.clone(),
            align: p.align,
            heading_level: p.heading_level,
            images: p.images.clone(),
            props: p.props(),
        };
        let cell_data = |cell: &TableCellBlock| UndoCell {
            id: cell.id,
            grid_span: cell.grid_span,
            v_merge: cell.v_merge,
            paras: cell.paras.iter().map(para_data).collect(),
        };
        self.blocks
            .iter()
            .map(|block| match block {
                CanvasBlock::Paragraph(p) => UndoBlockData::Paragraph {
                    id: p.id,
                    runs: p.runs.clone(),
                    align: p.align,
                    spacing: p.spacing.clone(),
                    indent: p.indent.clone(),
                    heading_level: p.heading_level,
                    images: p.images.clone(),
                    list: p.list.as_ref().map(CanvasList::spec),
                    page_break_before: p.page_break_before,
                    props: Box::new(p.props()),
                },
                CanvasBlock::Table(t) => UndoBlockData::Table {
                    id: t.id,
                    grid_cols_dxa: t.grid_cols_dxa.clone(),
                    col_ids: t.col_ids.clone(),
                    has_merged_cells: t.has_merged_cells,
                    rows: t
                        .rows
                        .iter()
                        .map(|row| UndoRow {
                            id: row.id,
                            cells: row.cells.iter().map(cell_data).collect(),
                        })
                        .collect(),
                },
            })
            .collect()
    }

    /// Brings `block` to the given content; whether it changed.
    fn restore_para(
        &mut self,
        block: &mut ParaBlock,
        runs: &[StyledRunInput],
        align: ParagraphAlign,
        heading_level: Option<u8>,
        props: &UndoPara,
    ) -> bool {
        if block.runs == runs
            && block.align == align
            && block.heading_level == heading_level
            && block.preedit.is_none()
            && block.props() == *props
        {
            return false;
        }
        block.set_props(props);
        block.runs = runs.to_vec();
        block.align = align;
        block.heading_level = heading_level;
        block.preedit = None;
        block.settle();
        block.rebuild(&mut self.fonts);
        true
    }

    /// `existing` (or a new paragraph) brought to the given content, and whether it is new or
    /// changed.
    fn restored_para(
        &mut self,
        existing: Option<ParaBlock>,
        id: BlockId,
        runs: &[StyledRunInput],
        align: ParagraphAlign,
        heading_level: Option<u8>,
        props: &UndoPara,
    ) -> (ParaBlock, bool) {
        let text_w = self.text_w;
        let (mut block, new) = match existing {
            Some(block) => (block, false),
            None => {
                let fonts = &mut self.fonts;
                let block = ParaBlock::new(fonts, id, Vec::new(), align, heading_level, text_w);
                (block, true)
            }
        };
        let edited = self.restore_para(&mut block, runs, align, heading_level, props);
        (block, new || edited)
    }

    /// Puts the marks that the file has on the paragraph at `path` back on `block`. Returns
    /// whether it did not have them already.
    fn restore_marks(
        &self,
        block: &mut ParaBlock,
        path: &str,
        revised: bool,
        comments: &[String],
    ) -> bool {
        let anchors = self
            .saved
            .anchors
            .get(&block.id)
            .map_or(&[][..], Vec::as_slice);
        let segments = self
            .saved
            .revisions
            .get(&block.id)
            .map_or(&[][..], Vec::as_slice);
        let saved = self.saved.paras.get(&block.id);
        if block.orig_path.as_deref() == Some(path)
            && block.has_revisions == revised
            && block.comment_ids == comments
            && block.inline_anchors == anchors
            && block.revision_segments == segments
            && saved.is_none_or(|s| s.holds(block))
        {
            return false;
        }
        block.orig_path = Some(path.to_string());
        block.has_revisions = revised;
        block.comment_ids = comments.to_vec();
        block.inline_anchors = anchors.to_vec();
        block.revision_segments = segments.to_vec();
        if let Some(saved) = saved {
            saved.apply(block);
            if block.runs.is_empty() {
                block.set_text(InstalledFonts::of(&self.fonts));
            }
        }
        true
    }

    /// Puts the document back to `snapshot`. Paragraphs and cells that still exist are reused;
    /// one that was removed since is rebuilt, taking its saved metadata from `baseline` and the
    /// images of its nested tables from `docx`, the file of that baseline.
    pub fn restore(
        &mut self,
        snapshot: &[UndoBlockData],
        baseline: &SavedBaseline,
        docx: &DocxDocument,
    ) {
        self.restore_with(snapshot, baseline, docx, true);
    }

    /// [`Self::restore`]. Unless `resynced`, the saved data the blocks were loaded with is still
    /// the canvas's, so a table of the same shape keeps its cells and layout, and a change to
    /// the text of one paragraph alone lays out only its block again.
    pub fn restore_with(
        &mut self,
        snapshot: &[UndoBlockData],
        baseline: &SavedBaseline,
        docx: &DocxDocument,
        resynced: bool,
    ) -> RestoreDelta {
        let saved_blocks: HashMap<BlockId, &BaselineBlock> =
            baseline.blocks.iter().map(|b| (b.id, b)).collect();
        let id_of = |data: &UndoBlockData| match data {
            UndoBlockData::Paragraph { id, .. } | UndoBlockData::Table { id, .. } => *id,
        };
        let in_place = !resynced
            && snapshot.len() == self.blocks.len()
            && snapshot
                .iter()
                .zip(&self.blocks)
                .all(|(d, b)| id_of(d) == b.id());
        // Whether anything but the text of the paragraphs in `changed` changed.
        let mut full = !in_place;
        let mut changed = Vec::new();
        let mut old: HashMap<BlockId, CanvasBlock> =
            self.blocks.drain(..).map(|b| (b.id(), b)).collect();
        for data in snapshot {
            let idx = self.blocks.len();
            match data {
                UndoBlockData::Table {
                    id,
                    grid_cols_dxa,
                    col_ids,
                    has_merged_cells,
                    rows,
                } => {
                    let saved = saved_blocks.get(id).copied();
                    let saved_paras: HashMap<BlockId, &BaselineCellPara> = saved
                        .iter()
                        .filter_map(|b| b.table.as_ref())
                        .flat_map(|t| t.rows.iter().flat_map(|row| &row.cells))
                        .flat_map(|cell| cell.paras.iter().map(|p| (p.id, p)))
                        .collect();
                    let same_shape = |t: &TableBlock| {
                        let cells = |a: &TableCellBlock, b: &UndoCell| {
                            (a.id, a.grid_span, a.v_merge) == (b.id, b.grid_span, b.v_merge)
                                && a.paras.len() == b.paras.len()
                                && a.paras
                                    .iter()
                                    .zip(&b.paras)
                                    .all(|(a, b)| a.id == b.id && a.images == b.images)
                        };
                        (&t.grid_cols_dxa, &t.col_ids, t.has_merged_cells)
                            == (grid_cols_dxa, col_ids, *has_merged_cells)
                            && t.rows.len() == rows.len()
                            && t.rows.iter().zip(rows).all(|(a, b)| {
                                a.id == b.id
                                    && a.cells.len() == b.cells.len()
                                    && a.cells.iter().zip(&b.cells).all(|(a, b)| cells(a, b))
                            })
                    };
                    let kept = match old.remove(id) {
                        Some(CanvasBlock::Table(t)) => Some(t),
                        _ => None,
                    };
                    match kept {
                        // The cells keep their styles, nested tables and layout.
                        Some(mut t) if !resynced && same_shape(&t) => {
                            for (r, row) in rows.iter().enumerate() {
                                for (c, cell) in row.cells.iter().enumerate() {
                                    for (n, p) in cell.paras.iter().enumerate() {
                                        let para = &mut t.rows[r].cells[c].paras[n];
                                        let (runs, align, level) =
                                            (&p.runs, p.align, p.heading_level);
                                        if self.restore_para(para, runs, align, level, &p.props) {
                                            let (row, col) = (r, c);
                                            changed.push(Focus::Cell {
                                                block: idx,
                                                row,
                                                col,
                                                para: n,
                                            });
                                        }
                                        if let Some(saved) = saved_paras.get(&p.id) {
                                            let (revised, comments) =
                                                (saved.has_revisions, &saved.comment_ids);
                                            full |= self.restore_marks(
                                                para,
                                                &saved.path,
                                                revised,
                                                comments,
                                            );
                                        }
                                    }
                                }
                            }
                            self.blocks.push(CanvasBlock::Table(t));
                        }
                        kept => {
                            full = true;
                            let mut paras: HashMap<BlockId, ParaBlock> = kept
                                .into_iter()
                                .flat_map(|t| t.rows)
                                .flat_map(|row| row.cells)
                                .flat_map(|cell| cell.paras)
                                .map(|p| (p.id, p))
                                .collect();
                            let mut restored = Vec::with_capacity(rows.len());
                            for row in rows {
                                let mut row_cells = Vec::with_capacity(row.cells.len());
                                for cell in &row.cells {
                                    let mut cell_paras = Vec::with_capacity(cell.paras.len());
                                    for p in &cell.paras {
                                        let existing = paras.remove(&p.id);
                                        let (mut para, _) = self.restored_para(
                                            existing,
                                            p.id,
                                            &p.runs,
                                            p.align,
                                            p.heading_level,
                                            &p.props,
                                        );
                                        if let Some(saved) = saved_paras.get(&p.id) {
                                            let (revised, comments) =
                                                (saved.has_revisions, &saved.comment_ids);
                                            self.restore_marks(
                                                &mut para,
                                                &saved.path,
                                                revised,
                                                comments,
                                            );
                                        }
                                        para.images.clone_from(&p.images);
                                        cell_paras.push(para);
                                    }
                                    let style = self.saved.cells.get(&cell.id).cloned();
                                    let (shading, v_align, borders, resolved_style) =
                                        style.unwrap_or_default();
                                    let (nested, order) = self
                                        .saved
                                        .nested
                                        .get(&cell.id)
                                        .cloned()
                                        .unwrap_or_default();
                                    row_cells.push(TableCellBlock {
                                        format: self
                                            .saved
                                            .cell_formats
                                            .get(&cell.id)
                                            .cloned()
                                            .unwrap_or_default(),
                                        id: cell.id,
                                        grid_span: cell.grid_span,
                                        v_merge: cell.v_merge,
                                        shading,
                                        v_align,
                                        borders,
                                        resolved_style,
                                        paras: cell_paras,
                                        nested_tables: self.load_nested(docx, &nested, None),
                                        order,
                                    });
                                }
                                let row_props = self.saved.rows.get(&row.id).copied();
                                let (grid_before, tbl_header, cant_split, deleted) =
                                    row_props.unwrap_or_default();
                                let (height, inserted) =
                                    self.saved.heights.get(&row.id).copied().unwrap_or_default();
                                restored.push(TableRowBlock {
                                    height,
                                    inserted,
                                    id: row.id,
                                    grid_before,
                                    tbl_header,
                                    cant_split,
                                    deleted,
                                    cells: row_cells,
                                });
                            }
                            let (borders, width) =
                                self.saved.tables.get(id).cloned().unwrap_or_default();
                            self.blocks.push(CanvasBlock::Table(TableBlock {
                                format: self.saved.formats.get(id).cloned().unwrap_or_default(),
                                id: *id,
                                orig_path: saved.map(|b| b.path.clone()),
                                grid_cols_dxa: grid_cols_dxa.clone(),
                                width,
                                col_ids: col_ids.clone(),
                                rows: restored,
                                has_merged_cells: *has_merged_cells,
                                borders,
                                footprints: Vec::new(),
                                y_top: 0,
                                height: 0,
                                col_xs: Vec::new(),
                                col_ws: Vec::new(),
                                row_ys: Vec::new(),
                                row_hs: Vec::new(),
                            }));
                        }
                    }
                }
                UndoBlockData::Paragraph {
                    id,
                    runs,
                    align,
                    spacing,
                    indent,
                    heading_level,
                    images,
                    list,
                    page_break_before,
                    props,
                } => {
                    let existing = match old.remove(id) {
                        Some(CanvasBlock::Paragraph(p)) => Some(p),
                        _ => None,
                    };
                    let (mut block, edited) =
                        self.restored_para(existing, *id, runs, *align, *heading_level, props);
                    if edited {
                        changed.push(Focus::Paragraph(idx));
                    }
                    // Undoing a review or comment step also puts the file's own marks back.
                    let saved = saved_blocks.get(id).copied();
                    if let Some((saved, para)) = saved.and_then(|b| Some((b, b.para.as_ref()?))) {
                        let (revised, comments) = (para.has_revisions, &para.comment_ids);
                        full |= self.restore_marks(&mut block, &saved.path, revised, comments);
                    }
                    if block.list.as_ref().map(CanvasList::spec) != *list {
                        full = true;
                        block.list = list.as_ref().map(CanvasList::from);
                    }
                    full |= block.page_break_before != *page_break_before;
                    block.page_break_before = *page_break_before;
                    if block.spacing != *spacing || block.indent != *indent {
                        full = true;
                        block.spacing.clone_from(spacing);
                        block.indent.clone_from(indent);
                        block.rebuild(&mut self.fonts);
                    }
                    if resynced || block.images != *images {
                        full |= block.images != *images;
                        block.images.clone_from(images);
                    }
                    self.blocks.push(CanvasBlock::Paragraph(block));
                }
            }
        }
        if let (false, &[focus]) = (full, changed.as_slice()) {
            self.relayout_block(focus.block());
            return RestoreDelta::Single(focus);
        }
        self.layout();
        RestoreDelta::Full
    }

    /// Index of the block that `path` (`/body/p[N]` or `/body/tbl[N]`) names right now.
    fn index_of_path(&self, path: &str) -> Option<usize> {
        let (is_table, rest) = match path.strip_prefix("/body/p[") {
            Some(rest) => (false, rest),
            None => (true, path.strip_prefix("/body/tbl[")?),
        };
        let n: usize = rest.strip_suffix(']')?.parse().ok()?;
        self.blocks
            .iter()
            .enumerate()
            .filter(|(_, b)| matches!(b, CanvasBlock::Table(_)) == is_table)
            .nth(n.checked_sub(1)?)
            .map(|(idx, _)| idx)
    }

    /// The paragraph that `path` (`/body/p[N]` or `/body/tbl[T]/tr[R]/tc[C]/p[P]`) names now.
    fn focus_of_path(&self, path: &str) -> Option<Focus> {
        match DocTarget::parse(path).ok()? {
            DocTarget::Paragraph(_) => self.index_of_path(path).map(Focus::Paragraph),
            DocTarget::CellParagraph { steps, paragraph } if steps.len() == 1 => {
                Some(Focus::Cell {
                    block: self.index_of_path(&format!("/body/tbl[{}]", steps[0].table))?,
                    row: steps[0].row - 1,
                    col: steps[0].col - 1,
                    para: paragraph - 1,
                })
            }
            _ => None,
        }
    }

    /// Block index right after the block `after_path` names; `0` for `None`.
    fn index_after(&self, after_path: Option<&str>) -> Option<usize> {
        match after_path {
            Some(path) => self.index_of_path(path).map(|idx| idx + 1),
            None => Some(0),
        }
    }

    /// Replays unsaved edits (as produced by [`diff_to_edits`]) onto the document, so work
    /// carried through the text viewer is back on the canvas.
    pub fn apply_edits(&mut self, edits: &[DocEdit]) {
        self.apply_edits_with(edits, false);
    }

    /// [`Self::apply_edits`] for edits from [`diff_to_edits_with`]. A tracked save leaves what
    /// it deletes in the file, where the paths of later edits count it, so with `track_changes`
    /// the deleted paragraphs, tables and rows go only after the last edit.
    pub fn apply_edits_with(&mut self, edits: &[DocEdit], track_changes: bool) {
        let mut gone = HashSet::new();
        for edit in edits {
            match edit {
                DocEdit::DeleteParagraph { path } => match self.focus_of_path(path) {
                    Some(at) if track_changes => {
                        gone.extend(para_in(&mut self.blocks, at).map(|p| p.id));
                    }
                    Some(at @ Focus::Cell { para, .. }) => match cell_in(&mut self.blocks, at) {
                        Some(cell) if para < cell.paras.len() && cell.paras.len() > 1 => {
                            cell.paras.remove(para);
                        }
                        // The file keeps the last paragraph of a cell, without its text.
                        _ => self.edit_para(at, |p| {
                            p.runs.clear();
                            0
                        }),
                    },
                    Some(at) => drop(self.blocks.remove(at.block())),
                    None => {}
                },
                DocEdit::SetParagraph {
                    path,
                    runs,
                    align,
                    spacing,
                    indent,
                    page_break_before,
                    ..
                } => {
                    if let Some(at) = self.focus_of_path(path) {
                        self.edit_para(at, |p| {
                            p.runs.clone_from(runs);
                            p.page_break_before = page_break_before.unwrap_or(p.page_break_before);
                            p.align = align.unwrap_or(p.align);
                            p.spacing = spacing.clone().or(p.spacing.take());
                            p.indent = indent.clone().or(p.indent.take());
                            p.settle();
                            0
                        });
                    }
                }
                DocEdit::SetParagraphStyle { path, style_id } => {
                    if let Some(at) = self.focus_of_path(path) {
                        // The canvas knows the styles by their ids alone: `Heading1` to
                        // `Heading9` are the headings until a save loads the document again.
                        let id = style_id.to_ascii_lowercase().replace(' ', "");
                        let level = id.strip_prefix("heading").and_then(|n| n.parse().ok());
                        self.edit_para(at, |p| {
                            p.style_id = Some(style_id.clone());
                            p.heading_level = level.filter(|n| (1..=9).contains(n));
                            p.look = StyleLook::Restyled;
                            0
                        });
                    }
                }
                DocEdit::SetParagraphProps {
                    path,
                    align,
                    spacing,
                    indent,
                    page_break_before,
                    keep_next: _,
                    keep_lines: _,
                    widow_control: _,
                    tabs,
                    borders,
                    shading,
                } => {
                    if let Some(at) = self.focus_of_path(path) {
                        self.edit_para(at, |p| {
                            p.align = align.unwrap_or(p.align);
                            p.spacing = spacing.clone().or(p.spacing.take());
                            p.indent = indent.clone().or(p.indent.take());
                            p.page_break_before = page_break_before.unwrap_or(p.page_break_before);
                            match tabs {
                                PropChange::Keep => {}
                                PropChange::Set(tabs) => p.tabs.clone_from(tabs),
                                PropChange::Clear => p.tabs.clear(),
                            }
                            match borders {
                                PropChange::Keep => {}
                                PropChange::Set(borders) => p.borders = Some((**borders).clone()),
                                PropChange::Clear => p.borders = None,
                            }
                            match shading {
                                PropChange::Keep => {}
                                PropChange::Set(shading) => p.shading = Some(shading.clone()),
                                PropChange::Clear => p.shading = None,
                            }
                            0
                        });
                    }
                }
                DocEdit::SetParagraphList { path, list } => {
                    let para = self.index_of_path(path).and_then(|idx| self.para_mut(idx));
                    if let Some(p) = para {
                        p.list = list.as_ref().map(CanvasList::from);
                    }
                }
                DocEdit::InsertParagraphAfter {
                    after_path,
                    runs,
                    heading_level,
                    align,
                    ..
                } => {
                    let id = self.fresh_id();
                    let block = ParaBlock::new(
                        &mut self.fonts,
                        id,
                        runs.clone(),
                        align.unwrap_or_default(),
                        *heading_level,
                        self.text_w,
                    );
                    let after = after_path.as_deref().and_then(|p| self.focus_of_path(p));
                    if let Some(at @ Focus::Cell { para, .. }) = after {
                        if let Some(cell) = cell_in(&mut self.blocks, at) {
                            cell.paras.insert((para + 1).min(cell.paras.len()), block);
                        }
                    } else if let Some(at) = self.index_after(after_path.as_deref()) {
                        self.blocks.insert(at, CanvasBlock::Paragraph(block));
                    }
                }
                DocEdit::InsertTable {
                    after_path,
                    rows,
                    cols,
                } => {
                    if let Some(at) = self.index_after(after_path.as_deref()) {
                        self.insert_table(at, *rows, *cols);
                    }
                }
                DocEdit::TableAddRow {
                    table_path, at_row, ..
                } => {
                    if let Some(block) = self.index_of_path(table_path) {
                        let rows = self.table(block).map_or(0, |t| t.rows.len());
                        if let Some(at) = at_row.map_or(Some(rows), |row| row.checked_sub(1)) {
                            self.table_add_row(block, at);
                        }
                    }
                }
                DocEdit::DeleteTable { path } => {
                    if let Some(block) = self.index_of_path(path) {
                        if track_changes {
                            gone.insert(self.blocks[block].id());
                        } else {
                            self.blocks.remove(block);
                        }
                    }
                }
                DocEdit::TableDeleteRow { table_path, row } => {
                    if let Some(block) = self.index_of_path(table_path) {
                        if let Some(at) = row.checked_sub(1) {
                            if track_changes {
                                let rows = self.table(block).map(|t| &t.rows[..]);
                                gone.extend(rows.and_then(|r| r.get(at)).map(|r| r.id));
                            } else {
                                self.table_delete_row(block, at);
                            }
                        }
                    }
                }
                DocEdit::TableAddCol { table_path, at_col } => {
                    if let Some(block) = self.index_of_path(table_path) {
                        let cols = self.table(block).map_or(0, |t| t.col_ids.len());
                        if let Some(at) = at_col.map_or(Some(cols), |col| col.checked_sub(1)) {
                            self.table_add_col(block, at);
                        }
                    }
                }
                DocEdit::TableDeleteCol { table_path, col } => {
                    if let Some(block) = self.index_of_path(table_path) {
                        if let Some(at) = col.checked_sub(1) {
                            self.table_delete_col(block, at);
                        }
                    }
                }
                DocEdit::InsertImage {
                    after_path,
                    image_bytes,
                    width_emu,
                    height_emu,
                    alt_name,
                    ..
                } => {
                    if let Some(at) = self.index_after(after_path.as_deref()) {
                        let size = width_emu.zip(*height_emu);
                        // These bytes were decoded before, when the image was first inserted.
                        let _ = self.insert_image(at, image_bytes.clone(), alt_name.clone(), size);
                    }
                }
                DocEdit::DeleteImage {
                    path,
                    drawing_index,
                } => {
                    let para = self.index_of_path(path).and_then(|idx| self.para_mut(idx));
                    if let Some(p) = para {
                        p.images.retain(|i| i.drawing_index != *drawing_index);
                        for image in &mut p.images {
                            if image.drawing_index > *drawing_index {
                                image.drawing_index -= 1;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if !gone.is_empty() {
            self.blocks.retain(|b| !gone.contains(&b.id()));
            for block in &mut self.blocks {
                let CanvasBlock::Table(t) = block else {
                    continue;
                };
                t.rows.retain(|r| !gone.contains(&r.id));
                for cell in t.rows.iter_mut().flat_map(|r| &mut r.cells) {
                    cell.paras.retain(|p| !gone.contains(&p.id));
                }
            }
        }
        self.layout();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectKind {
    Image,
    Textbox,
    Equation,
    Chart,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderedObjectHit {
    pub orig_para_path: String,
    pub block_idx: usize,
    pub kind: ObjectKind,
    pub engine_target: String,
    pub drawing_index: Option<usize>,
    pub rect_doc_px: PxRect,
    pub behind_doc: bool,
    pub z_order: usize,
}
impl RenderedObjectHit {
    pub(super) fn new(
        path: &str,
        block_idx: usize,
        kind: ObjectKind,
        target: &str,
        rect: PxRect,
    ) -> Self {
        Self {
            orig_para_path: path.into(),
            block_idx,
            kind,
            engine_target: target.into(),
            rect_doc_px: rect,
            drawing_index: None,
            behind_doc: false,
            z_order: 0,
        }
    }
    pub(super) fn image(p: &ParaBlock, i: &ImageItem, block: usize, rect: PxRect) -> Self {
        let path = p.orig_path.as_deref().unwrap_or_default();
        let mut hit = Self::new(path, block, ObjectKind::Image, path, rect);
        hit.drawing_index = Some(i.drawing_index);
        hit
    }
    pub(super) fn contains(&self, x: i32, y: i32, include_behind: bool) -> bool {
        let (l, t, w, h) = self.rect_doc_px;
        (include_behind || !self.behind_doc) && (l..l + w).contains(&x) && (t..t + h).contains(&y)
    }
}

pub(super) fn behind(a: &bitefoundry_docx::FloatingAnchor) -> bool {
    use bitefoundry_docx::FloatingWrap;
    matches!(a.wrap, FloatingWrap::BehindText) || (a.wrap == FloatingWrap::None && a.behind_doc)
}

/// A chart of the document: its data and, for a kind that is not drawn, the lines of its card.
pub(super) struct ChartSource {
    /// Empty for one that no edit addresses.
    target: String,
    data: bitefoundry_docx::ChartDetails,
    lines: Vec<String>,
}

pub(super) type ObjectSources = HashMap<String, Vec<WebSource>>;

/// The charts of `docx` by the paragraph that holds them.
pub(super) fn chart_sources(docx: &DocxDocument) -> ObjectSources {
    let mut out = ObjectSources::new();
    for data in docx.chart_details().unwrap_or_default() {
        let target = data.target.clone().unwrap_or_default();
        let lines = match docx.charts().iter().find(|c| c.target == target) {
            Some(chart) => chart_lines(chart),
            None => {
                let kinds: Vec<&str> = data.plots.iter().map(|p| p.kind.as_str()).collect();
                let series = data.plots.iter().flat_map(|p| &p.series);
                let named = |s: &bitefoundry_docx::ChartPlotSeries| bitefoundry_docx::ChartSeries {
                    name: s.name.clone(),
                    ..Default::default()
                };
                chart_lines(&bitefoundry_docx::ChartSummary {
                    chart_type: kinds.join("+"),
                    title: data.title.clone(),
                    series: series.map(named).collect(),
                    ..Default::default()
                })
            }
        };
        let source = ChartSource {
            target,
            lines,
            data,
        };
        let path = source.data.para_path.clone();
        let source = WebSource::Chart(std::sync::Arc::new(source));
        out.entry(path).or_default().push(source);
    }
    out
}

impl ChartSource {
    /// The chart in a column `width` px wide, at its own size or shrunk to fit it.
    pub(super) fn place(&self, fonts: &mut FontSystem, width: i32) -> WebObject {
        let chart = &self.data;
        let px = |emu: i64| (emu as f64 / EMU_PER_PX as f64).min(f64::from(MAX_PAGE_PX));
        let natural = chart.width_emu.map_or(f64::from(width), px).max(1.);
        let scale = (f64::from(width) / natural).min(1.);
        let w = ((natural * scale).round() as i32).max(1);
        let own = chart
            .height_emu
            .map(|v| ((px(v) * scale).round() as i32).max(1));
        let size = (w, own.unwrap_or(w * 7 / 12).max(1));
        let mut object = WebObject {
            rect: (0, 0, size.0, size.1),
            kind: ObjectKind::Chart,
            target: self.target.clone(),
            behind: false,
            math: None,
            figure: chart_figure(fonts, chart, size),
            paras: vec![],
        };
        if object.figure.is_none() {
            let (mut paras, card_h) = card_paras(fonts, &self.lines, w, true);
            let h = own.unwrap_or(card_h);
            let (mut size, mut used) = (DEFAULT_HALF_PT, card_h);
            while used > h && size > 1 {
                size -= 1;
                used = 2 * FLOAT_PAD_PX;
                for p in &mut paras {
                    let mut runs = std::mem::take(&mut p.runs);
                    runs[0].font_size_half_pt = Some(size);
                    *p = story_para(fonts, runs, p.align, w - 2 * FLOAT_PAD_PX);
                    p.y_offset_px = used - 2 * FLOAT_PAD_PX;
                    used += p.height_px;
                }
            }
            object.rect.3 = h;
            object.paras = paras;
        }
        object
    }
}

#[derive(Clone)]
pub(super) enum WebSource {
    Chart(std::sync::Arc<ChartSource>),
    Equation(bitefoundry_docx::MathEquation),
    Card {
        kind: ObjectKind,
        target: String,
        lines: Vec<String>,
        width: Option<i32>,
        behind: bool,
    },
}

pub(crate) struct WebObject {
    pub rect: PxRect,
    pub kind: ObjectKind,
    pub target: String,
    behind: bool,
    pub math: Option<MathBox>,
    /// What a chart of a 2D kind draws; any other one shows `paras` as its card.
    pub figure: Option<ChartFigure>,
    pub paras: Vec<ResolvedStoryPara>,
}

impl ParaBlock {
    // Continuous view stacks objects below their host, like inline pictures.
    pub(super) fn place_objects(&mut self, fonts: &mut FontSystem, sources: &ObjectSources) {
        self.web_objects.clear();
        let Some(items) = self.orig_path.as_ref().and_then(|p| sources.get(p)) else {
            return;
        };
        for item in items {
            let width = self.text_width();
            let top = self.height;
            let object = match item {
                WebSource::Equation(eq) => {
                    let size = self.editor.with_buffer(|b| b.metrics().font_size);
                    let math = layout_equation(fonts, &eq.nodes, size);
                    let w = math.width_px.ceil() as i32;
                    let h = math.height_px().ceil() as i32 + 2 * EQUATION_PAD_PX;
                    let x = if eq.display {
                        ((width - w) / 2).max(0)
                    } else {
                        0
                    };
                    WebObject {
                        rect: (x, top, w, h),
                        kind: ObjectKind::Equation,
                        target: eq.target.clone(),
                        behind: false,
                        math: Some(math),
                        figure: None,
                        paras: vec![],
                    }
                }
                WebSource::Chart(chart) => {
                    let mut object = chart.place(fonts, width);
                    object.rect.1 = top;
                    object
                }
                WebSource::Card {
                    kind,
                    target,
                    lines,
                    width: requested,
                    behind,
                } => {
                    let w = requested.unwrap_or(width).min(width).max(24);
                    let (paras, h) = card_paras(fonts, lines, w, *kind == ObjectKind::Chart);
                    WebObject {
                        rect: (0, top, w, h),
                        kind: *kind,
                        target: target.clone(),
                        behind: *behind,
                        math: None,
                        figure: None,
                        paras,
                    }
                }
            };
            self.height += object.rect.3 + FLOAT_PAD_PX;
            self.web_objects.push(object);
        }
    }
}
pub(super) fn card_paras(
    fonts: &mut FontSystem,
    lines: &[String],
    width: i32,
    heading: bool,
) -> (Vec<ResolvedStoryPara>, i32) {
    let mut at = 0;
    let mut paras = Vec::new();
    for (nth, text) in lines.iter().enumerate() {
        let run = StyledRunInput {
            text: text.clone(),
            bold: heading && nth == 0,
            ..Default::default()
        };
        let mut para = story_para(
            fonts,
            vec![run],
            ParagraphAlign::Left,
            (width - 2 * FLOAT_PAD_PX).max(1),
        );
        para.y_offset_px = at;
        at += para.height_px;
        paras.push(para);
    }
    (paras, at + 2 * FLOAT_PAD_PX)
}

impl CanvasDoc {
    pub fn rendered_objects(&self) -> Vec<RenderedObjectHit> {
        fn cells<'a>(t: &'a TableBlock, visit: &mut impl FnMut(&'a ParaBlock)) {
            for f in &t.footprints {
                let cell = &t.rows[f.physical_row].cells[f.physical_col];
                for p in &cell.paras {
                    visit(p);
                }
                for nested in &cell.nested_tables {
                    cells(nested, visit);
                }
            }
        }
        let mut out = Vec::new();
        for (idx, block) in self.blocks.iter().enumerate() {
            let mut visit = |p: &ParaBlock| {
                let rect = |(x, y, w, h): PxRect| (p.x_left + x, p.y_top + y, w, h);
                let path = p.orig_path.as_deref().unwrap_or_default();
                for image in &p.images {
                    let mut hit = RenderedObjectHit::image(p, image, idx, rect(image.rect));
                    hit.behind_doc = self
                        .behind_images
                        .iter()
                        .any(|(host, i)| host == path && *i == image.drawing_index);
                    out.push(hit);
                }
                for item in &p.web_objects {
                    let mut hit =
                        RenderedObjectHit::new(path, idx, item.kind, &item.target, rect(item.rect));
                    hit.behind_doc = item.behind;
                    out.push(hit);
                }
            };
            match block {
                CanvasBlock::Paragraph(p) => visit(p),
                CanvasBlock::Table(t) => cells(t, &mut visit),
            }
        }
        for (z, hit) in out.iter_mut().enumerate() {
            hit.z_order = z;
        }
        out
    }
    pub fn hit_test_object(
        &self,
        x: i32,
        y: i32,
        include_behind: bool,
    ) -> Option<RenderedObjectHit> {
        self.rendered_objects()
            .into_iter()
            .rev()
            .find(|hit| hit.contains(x, y, include_behind))
    }
}

#[cfg(test)]
mod rendering_tests {
    use super::*;

    #[test]
    fn underline_priority_and_double_strike_have_one_source_of_strokes() {
        let mut fonts = FontSystem::new();
        let mut sample = |style: Option<&str>, link: bool, underline: bool, double: bool| {
            let run = StyledRunInput {
                text: "한".into(),
                underline,
                underline_style: style.map(str::to_owned),
                hyperlink: link.then(|| "#mark".into()),
                double_strike: Some(double),
                strike: double,
                ..Default::default()
            };
            let mut p = ParaBlock::new(
                &mut fonts,
                BlockId(1),
                vec![run],
                ParagraphAlign::Left,
                None,
                300.,
            );
            p.preedit = Some((0, 3));
            p.rebuild(&mut fonts);
            let mut strokes = Vec::new();
            p.editor.with_buffer(|b| {
                for r in visual_runs(b, &p.visual_lines) {
                    assert!(r.decorations.is_empty());
                    decorations(&r, INK, |_, y, _, _, c| strokes.push((y, c)));
                }
            });
            strokes
        };
        assert!(sample(Some("none"), true, true, false).is_empty());
        assert_eq!(sample(None, false, false, false)[0].1, PREEDIT_COLOR);
        assert_eq!(sample(None, true, false, false).len(), 1);
        assert_eq!(sample(None, false, true, false)[0].1, INK);
        let custom = sample(Some("double"), true, true, false);
        assert_eq!(custom.len(), 2);
        assert!(custom[0].0 < custom[1].0);
        let strike = sample(Some("none"), false, false, true);
        assert_eq!(strike.len(), 2);
        assert!(strike[0].0 < strike[1].0 && strike[1].0 < custom[0].0);
        assert_eq!(
            sample(Some("dashLongHeavy"), false, false, false),
            sample(Some("single"), false, false, false)
        );
    }

    #[test]
    fn combining_marks_and_variation_selectors_keep_the_base_family() {
        let run = StyledRunInput::default();
        let mut spans = Vec::new();
        push_spans(
            &mut spans,
            "a\u{301}漢\u{fe0f}\u{e0100}b",
            &run,
            &Attrs::new(),
            Some(Family::Name("EA")),
            None,
        );
        assert_eq!(spans.len(), 3);
        assert_eq!(spans[1].0, "漢\u{fe0f}\u{e0100}");
        assert_eq!(spans[1].1.family, Family::Name("EA"));
    }

    #[test]
    fn hidden_insert_and_restored_delete_with_equal_total_length_change_middle_offsets() {
        let mut fonts = FontSystem::new();
        let mut p = ParaBlock::new(
            &mut fonts,
            BlockId(1),
            Vec::new(),
            ParagraphAlign::Left,
            None,
            400.,
        );
        p.revision_segments = vec![
            InlineSegment::Inserted {
                id: "1".into(),
                author: None,
                date: None,
                text: "나".into(),
                font: None,
                east_asia_font: None,
                font_size_half_pt: None,
                bold: false,
                italic: false,
            },
            InlineSegment::Tab,
            InlineSegment::LineBreak,
            InlineSegment::Deleted {
                id: "2".into(),
                author: None,
                date: None,
                text: "가".into(),
            },
        ];
        p.runs = runs_from_segments(&p.revision_segments);
        p.rebuild(&mut fonts);
        p.project(&mut fonts, MarkupView::Original);
        let m = p.shown_markup().unwrap();
        assert_eq!(m.text, "\t\n가");
        assert_eq!(m.offsets.shown(4), 1);
        assert_eq!(m.offsets.edited(1), 4);
        assert_eq!(m.offsets.edited(5), 5);
    }
}

#[cfg(test)]
mod line_metric_tests {
    use super::*;

    #[test]
    fn empty_file_marks_and_unstyled_headings_use_file_sizes() {
        let source = DocxDocument::create_blank().unwrap();
        let (mut doc, baseline) = CanvasDoc::from_docx(FontSystem::new(), &source, 500.);
        let BodyBlock::Paragraph(mut data) = source.blocks()[0].clone() else {
            unreachable!()
        };
        let id = doc.para(0).unwrap().id;
        let size = |p: &ParaBlock| p.editor.with_buffer(|b| b.metrics().font_size);
        let blank = doc.para(0).unwrap();
        assert_eq!(blank.empty_style.font, source.doc_defaults().font);
        assert_eq!(blank.style_at(0), StyledRunInput::default());
        data.para_mark_style = None;
        let plain = doc.load_para(&data, id, Some(1));
        assert_eq!(size(&plain), f32::from(DEFAULT_HALF_PT) * 2. / 3.);
        data.before_lines = Some(100);
        data.after_lines = Some(50);
        data.snap_to_grid = Some(false);
        data.contextual_spacing = Some(true);
        data.keep_next = true;
        let mut heights = Vec::new();
        for half in [16, 48] {
            data.para_mark_style = Some(Box::new(bitefoundry_docx::ParagraphMarkStyle {
                size_half_pt: Some(half),
                font: Some("Calibri".into()),
                ..Default::default()
            }));
            let p = doc.load_para(&data, id, Some(1));
            assert_eq!(size(&p), f32::from(half) * 2. / 3.);
            heights.push(p.text_height());
            doc.blocks[0] = CanvasBlock::Paragraph(p);
        }
        assert!(heights[1] > heights[0]);
        doc.saved.paras.insert(id, SavedPara::new(&data, Some(360)));
        let snapshot = doc.snapshot();
        doc.blocks.clear();
        doc.restore(&snapshot, &baseline, &source);
        let p = doc.para(0).unwrap();
        assert_eq!(p.text_height(), heights[1]);
        assert_eq!((p.before_lines, p.after_lines), (Some(100), Some(50)));
        assert_eq!(
            (p.snap_to_grid, p.contextual_spacing),
            (Some(false), Some(true))
        );
        assert!(p.flow.keep_next && p.grid_pitch_twips.is_none());
        let style = StyledRunInput {
            font_size_half_pt: Some(28),
            ..Default::default()
        };
        doc.insert(Focus::Paragraph(0), 0, "A", &style);
        doc.delete(Focus::Paragraph(0), 0, 1);
        assert_eq!(doc.para(0).unwrap().style_at(0).font_size_half_pt, Some(28));
    }

    #[test]
    fn font_aliases_precede_same_family_substitutes() {
        let resolve = |names: &[&str], requested| {
            let map = names
                .iter()
                .map(|&n| (n.to_lowercase(), n.to_owned()))
                .collect();
            Box::leak(Box::new(InstalledFonts(map))).family(Some(requested))
        };
        for (requested, alias, substitute) in [
            ("Aptos", "Calibri", "Carlito"),
            ("바탕", "Batang", "Noto Serif CJK KR"),
            ("굴림", "Gulim", "맑은 고딕"),
            ("돋움", "Dotum", "NanumGothic"),
        ] {
            assert_eq!(
                resolve(&[requested, alias], requested),
                Family::Name(requested)
            );
            assert_eq!(
                resolve(&[alias, substitute], requested),
                Family::Name(alias)
            );
            assert_eq!(resolve(&[substitute], requested), Family::Name(substitute));
        }
    }

    #[test]
    fn splitting_a_multiline_prefix_keeps_the_last_lines_glyph_positions() {
        let mut fonts = FontSystem::new();
        let text = "one two three four five six seven eight nine ten ".repeat(4);
        for align in [Align::Justified, Align::Right] {
            let mut b = Buffer::new(&mut fonts, Metrics::new(16., 20.));
            b.set_size(Some(144.), None);
            b.set_text(&text, &Attrs::new(), Shaping::Advanced, Some(align));
            b.shape_until_scroll(&mut fonts, false);
            let mut line = b.lines.remove(0);
            let positions = |l: &BufferLine| {
                l.layout_opt().unwrap()[1]
                    .glyphs
                    .iter()
                    .map(|g| (g.start, g.x))
                    .collect::<Vec<_>>()
            };
            let before = positions(&line);
            let tail = preserve_split_prefix_justify(&mut line, 2, |prefix| {
                prefix.layout(
                    &mut fonts,
                    16.,
                    b.size().0,
                    b.wrap(),
                    b.ellipsize(),
                    b.monospace_width(),
                    b.tab_width(),
                    b.hinting(),
                );
            })
            .unwrap();
            assert_eq!(format!("{}{}", line.text(), tail.text()), text);
            assert_eq!(line.layout_opt().unwrap().len(), 2);
            let after = positions(&line);
            assert!(after.len() >= before.len());
            for ((i, x), (j, y)) in before.into_iter().zip(after) {
                assert_eq!(i, j);
                assert!((x - y).abs() < 0.0001, "{align:?} byte {i}: {x} vs {y}");
            }
        }
    }

    #[test]
    fn reference_faces_and_a4_threshold() {
        let s = 22. * 2. / 3. / 2048.;
        let (n, b) = natural(1950. * s, 550. * s, 2500. * s, false);
        assert!((n - 17.903646).abs() < 0.00001 && (b - 13.964844).abs() < 0.00001);
        assert!(51. * n < 930.5333 && 52. * n > 930.5333 && 52. * n < 931.);
        let s = 20. * 2. / 3. / 2048.;
        let (n, b) = natural(2229. * s, 495. * s, 2724. * s, true);
        assert!((n - 23.054688).abs() < 0.00001 && (b - 17.171875).abs() < 0.00001);
        assert_eq!(natural(1854., 434., 2355., false), (2355., 1921.));
    }

    #[test]
    fn grid_rounds_up_and_centres_except_for_exact_spacing() {
        for kind in ["lines", "linesAndChars"] {
            let mut grid = bitefoundry_docx::DocGrid {
                grid_type: Some(kind.into()),
                line_pitch: Some(360),
            };
            let pitch = active_grid_pitch(Some(&grid), None);
            assert_eq!(line_box(18., 14., None, pitch), (24., 17.));
            assert_eq!(active_grid_pitch(Some(&grid), Some(false)), None);
            grid.line_pitch = Some(240);
            let pitch = active_grid_pitch(Some(&grid), Some(true));
            assert_eq!(line_box(18., 14., None, pitch), (32., 21.));
            let exact = ParagraphSpacing {
                line: Some(300),
                line_rule: Some("exact".into()),
                ..Default::default()
            };
            assert_eq!(line_box(18., 14., Some(&exact), pitch), (20., 16.));
            grid.line_pitch = Some(0);
            assert_eq!(active_grid_pitch(Some(&grid), None), None);
            grid.line_pitch = Some(360);
            grid.grid_type = None;
            assert_eq!(active_grid_pitch(Some(&grid), None), None);
        }
    }

    #[test]
    fn spacing_collapses_once_at_a_shared_style_boundary() {
        let gap = |a, b, style| para_boundary_gap_px(10., a, Some("Body"), 8., b, style);
        assert_eq!(gap(false, false, Some("Body")), 10.);
        assert_eq!(gap(false, true, Some("Body")), 2.);
        assert_eq!(gap(true, false, Some("Body")), 0.);
        assert_eq!(gap(true, true, Some("Body")), 0.);
        assert_eq!(gap(true, true, Some("Other")), 10.);
        assert_eq!(para_boundary_gap_px(1., false, None, 8., false, None), 8.);
        assert_eq!(lines_or_twips_px(Some(50), Some(1000), None), 8.);
        assert_eq!(lines_or_twips_px(Some(100), None, Some(360)), 24.);
        assert_eq!(lines_or_twips_px(None, Some(150), None), 10.);
    }

    #[test]
    fn script_ink_moves_with_line_height_and_whitespace_adds_no_ink() {
        let mut fonts = FontSystem::new();
        let mut measure = |text: &str, script| {
            let run = StyledRunInput {
                text: text.into(),
                font_size_half_pt: Some(22),
                vert_align: Some(script),
                ..Default::default()
            };
            let mut p = ParaBlock::new(
                &mut fonts,
                BlockId(0),
                vec![run],
                ParagraphAlign::Left,
                None,
                300.,
            );
            p.spacing = Some(ParagraphSpacing {
                line: Some(450),
                line_rule: Some("exact".into()),
                ..Default::default()
            });
            p.rebuild(&mut fonts);
            p.visual_lines[0]
        };
        let up = measure("Ag", VertAlign::Superscript);
        let down = measure("  Ag ", VertAlign::Subscript);
        let shift = (0.22 + 0.16) * 30.;
        assert!((down.ink_top_px - up.ink_top_px - shift).abs() < 0.0001);
        assert!((down.ink_bottom_px - up.ink_bottom_px - shift).abs() < 0.0001);
        let blank = measure(" ", VertAlign::Superscript);
        assert_eq!((blank.ink_top_px, blank.ink_bottom_px), (0., 0.));
    }

    #[test]
    fn exact_rows_move_ink_as_a_group_and_hide_only_overflow() {
        let mut fonts = FontSystem::new();
        for text in ["Ag", "한글"] {
            let run = StyledRunInput {
                text: format!("{text}\n{text}"),
                font: Some("Malgun Gothic".into()),
                font_size_half_pt: Some(20),
                ..Default::default()
            };
            let p = ParaBlock::new(
                &mut fonts,
                BlockId(0),
                vec![run],
                ParagraphAlign::Left,
                None,
                300.,
            );
            let mut lines = p.visual_lines.clone();
            assert_eq!(lines.len(), 2);
            let distance =
                |m: &[VisualLineMetric]| m[1].top_px + m[1].baseline_px - m[0].baseline_px;
            let before = distance(&lines);
            assert_eq!(clamp_exact_row_baselines(&mut lines, 12., 70.), 0..2);
            assert!((distance(&lines) - before).abs() < 0.0001);
            assert_eq!(clamp_exact_row_baselines(&mut lines, 0., 20.), 0..1);
            let m = lines[0];
            assert!(m.ink_top_px < 0. && m.ink_bottom_px > m.ink_top_px);
            assert!(m.baseline_px + m.ink_top_px >= 0.);
            assert!(m.baseline_px + m.ink_bottom_px <= 20.);
            p.editor.with_buffer(|b| {
                let mut runs = visual_runs(b, &lines);
                assert_eq!(runs.next().unwrap().line_y, m.baseline_px);
                let second = runs.next().unwrap();
                assert_eq!(second.line_top, lines[1].top_px);
                assert_eq!(second.line_height, lines[1].height_px);
                assert_eq!(second.line_y, lines[1].top_px + lines[1].baseline_px);
                assert_eq!(
                    visual_runs(b, &[]).next().unwrap().line_y,
                    b.layout_runs().next().unwrap().line_y
                );
            });
        }
        let line = VisualLineMetric {
            top_px: 0.,
            height_px: 24.,
            baseline_px: 17.,
            ink_top_px: -11.,
            ink_bottom_px: 3.,
        };
        let mut lines = [
            line,
            VisualLineMetric {
                top_px: 24.,
                ..line
            },
        ];
        assert_eq!(clamp_exact_row_baselines(&mut lines, 0., 16.), 0..1);
        assert_eq!(lines[0].baseline_px, 13.);
        assert_eq!(clamp_exact_row_baselines(&mut lines, 0., 8.), 0..0);
    }
}

#[cfg(test)]
mod w1b {
    use super::super::table::{read_columns, validate_tables};
    use super::*;

    #[test]
    fn consecutive_breaks_stay_between_deleted_ranges_in_both_projections() {
        let mut fonts = FontSystem::new();
        let deleted = |text: &str| InlineSegment::Deleted {
            id: "1".into(),
            author: None,
            date: None,
            text: text.into(),
        };
        for mode in [MarkupView::Original, MarkupView::All] {
            let mut p = ParaBlock::new(
                &mut fonts,
                BlockId(1),
                vec![StyledRunInput {
                    text: "\n\n".into(),
                    ..Default::default()
                }],
                ParagraphAlign::Left,
                None,
                300.,
            );
            p.has_revisions = true;
            p.revision_segments = vec![
                deleted("한"),
                InlineSegment::LineBreak,
                InlineSegment::LineBreak,
                deleted("😀"),
            ];
            p.project(&mut fonts, mode);
            let m = p.markup.as_mut().unwrap();
            assert_eq!(m.text, "한\n\n😀");
            let map = &mut m.offsets;
            map.page_break(0);
            map.page_break(0);
            assert_eq!(map.breaks, [4, 5]);
            assert_eq!(map.shown(0), 9);
            for at in [0, 3, 4, 5, 9] {
                assert_eq!(map.edited(at), 0);
            }
        }
    }

    #[test]
    fn oversized_grid_and_nested_span_are_not_copied_or_diffed_as_partial_tables() {
        let source = DocxDocument::create_blank().unwrap();
        let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &source, 500.);
        let mut data:TableData=serde_json::from_value(serde_json::json!({
            "path":"/body/tbl[1]", "grid_cols_dxa":[0,100],
            "rows":[{"grid_before":1, "cells":[{"path":"a","blocks":[],"grid_span":1022},{"path":"b","blocks":[]}]}]
        })).unwrap();
        assert_eq!(read_columns(&data).unwrap(), 1024);
        data.rows[0].grid_before = 2;
        assert!(read_columns(&data).is_err());
        data.rows[0].grid_before = u16::MAX;
        assert!(read_columns(&data).is_err());
        data.rows[0].grid_before = 1;
        data.rows[0].cells[0].grid_span = u16::MAX;
        let (mut table, baseline) = doc.load_table(&source, &data, BlockId(2), None, None);
        assert!(
            baseline.rows.is_empty() && table.rows.is_empty() && table.grid_cols_dxa.is_empty()
        );
        table.layout(&mut doc.fonts, 500., 500, 0, MarkupView::Simple);
        assert!(table.cell_at(0, -1).is_none());
        let mut outer = data.clone();
        outer.rows[0].cells[0].grid_span = 1;
        outer.rows[0].cells[0]
            .blocks
            .push(BodyBlock::Table(data.clone()));
        assert!(validate_tables(&[BodyBlock::Table(outer.clone())]).is_err());
        let (table, _) = doc.load_table(&source, &outer, BlockId(3), None, None);
        assert_eq!(table.grid_cols_dxa, [0, 100]);
        assert!(table.rows[0].cells[0].nested_tables.is_empty());
        data.rows.clear();
        data.grid_cols_dxa = vec![0; 1025];
        assert!(read_columns(&data).is_err());
        data.grid_cols_dxa.clear();
        assert_eq!(read_columns(&data).unwrap(), 0);
    }
}
