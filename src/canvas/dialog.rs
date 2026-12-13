//! Structured drafts. Only a successful submit yields application data.
use super::{
    chrome_contract::RulerUnit,
    popover::{paint, row, take},
};
use super::{Cmd, MarkupView};
use bitefoundry_docx::{
    types::{
        ChartSeriesInput, ChartSummary, CoreProperties, FloatingWrap, PageVerticalAlign,
        RowHeightRule, SdtInsertKind, SdtLock, SdtOption, SdtValue, TextDirection, WrapSide,
    },
    CellVAlign, NoteKind, ParagraphAlign, PropChange, ProtectionKind,
};
use bitefoundry_runtime::sanitize_terminal_inline;
use bitefoundry_tui_chrome::{
    edit_line,
    frame::{draw_elevated_card, fill_surface, FrameStyles},
    is_actionable_key, HangulComposer,
};
use bitefoundry_tui_mouse::{
    visual_col_to_byte_offset, visual_row_count, wrapped_click_to_byte_offset, HitMap,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{buffer::Buffer, layout::Rect, style::Modifier};
use unicode_width::UnicodeWidthStr;

pub(super) fn valid_hex(value: &str) -> Option<String> {
    let s = value.trim();
    let s = s.strip_prefix('#').unwrap_or(s);
    (s.len() == 6 && s.bytes().all(|v| v.is_ascii_hexdigit())).then(|| s.to_ascii_uppercase())
}

/// Composition lives in the prefix. The visible preedit already belongs to the draft.
#[derive(Default)]
pub struct Editor {
    pub hangul: bool,
    pub caret: usize,
    pub cursor: Option<(u16, u16)>,
    composer: HangulComposer,
    width: u16,
    clipped_rows: usize,
}
impl Editor {
    pub fn flush(&mut self) {
        self.composer.flush();
    }
    pub fn composing(&self) -> bool {
        self.composer.is_composing()
    }
    pub(super) fn toggle(&mut self, key: KeyEvent) -> bool {
        if key.code == KeyCode::F(2)
            || key.code == KeyCode::Char(' ') && key.modifiers == KeyModifiers::SHIFT
        {
            self.flush();
            self.hangul ^= true;
            true
        } else {
            false
        }
    }
    pub(super) fn edit(&mut self, s: &mut String, key: KeyEvent, ime: bool) -> bool {
        self.caret = s.floor_char_boundary(self.caret);
        let mut tail = s.split_off(self.caret);
        let changed = edit_line(s, key, (self.hangul && ime).then_some(&mut self.composer));
        self.caret = s.len();
        if !changed {
            match key.code {
                KeyCode::Left => self.caret = s.floor_char_boundary(self.caret.saturating_sub(1)),
                KeyCode::Right => self.caret += tail.chars().next().map_or(0, char::len_utf8),
                KeyCode::Home => self.caret = s.rfind('\n').map_or(0, |n| n + 1),
                KeyCode::End => self.caret += tail.find('\n').unwrap_or(tail.len()),
                KeyCode::Delete if !tail.is_empty() => {
                    tail.remove(0);
                }
                _ => {}
            }
        }
        s.push_str(&tail);
        changed || key.code == KeyCode::Delete
    }
    pub(super) fn paste(&mut self, s: &mut String, value: &str, multiline: bool) {
        self.flush();
        let value = if multiline {
            value.replace("\r\n", "\n").replace('\r', "\n")
        } else {
            value.replace(['\r', '\n'], "")
        };
        self.caret = s.floor_char_boundary(self.caret);
        s.insert_str(self.caret, &value);
        self.caret += value.len();
    }
    fn start(&self, s: &str, w: u16) -> usize {
        let prefix = &s[..s.floor_char_boundary(self.caret)];
        let skip = prefix.width().saturating_sub(w.saturating_sub(1) as usize);
        visual_col_to_byte_offset(prefix, skip as u16)
    }
    fn visual_row(&self, s: &str, w: u16) -> usize {
        let at = s.floor_char_boundary(self.caret);
        let n = visual_row_count(&s[..at], w).saturating_sub(1);
        n + usize::from(at < s.len() && wrapped_click_to_byte_offset(s, w, n + 1, 0, 0) == at)
    }
    fn vertical(&mut self, s: &str, down: bool) {
        self.flush();
        let w = if self.width == 0 {
            u16::MAX
        } else {
            self.width
        };
        let n = self.visual_row(s, w);
        let start = wrapped_click_to_byte_offset(s, w, n, 0, 0);
        let x = s[start..self.caret].width() as u16;
        let dest = if down { n + 1 } else { n.saturating_sub(1) };
        self.caret = wrapped_click_to_byte_offset(s, w, dest, x, 0);
    }
    pub(super) fn click(&mut self, s: &str, r: Rect, x: u16, y: u16, multi: bool) {
        self.flush();
        let col = x.saturating_sub(r.x);
        self.caret = if multi {
            let scroll = (self.visual_row(s, r.width) + 1)
                .saturating_sub(r.height as usize)
                .max(self.clipped_rows);
            wrapped_click_to_byte_offset(s, r.width, scroll, col, y.saturating_sub(r.y))
        } else {
            let start = self.start(s, r.width);
            start + visual_col_to_byte_offset(&s[start..], col)
        };
    }
    pub(super) fn draw(
        &mut self,
        buf: &mut Buffer,
        r: Rect,
        s: &str,
        styles: &FrameStyles,
        active: bool,
        multi: bool,
    ) {
        if r.is_empty() {
            return;
        }
        let style = if active { styles.selected } else { styles.pill };
        fill_surface(buf, r, style);
        let current = if active && multi {
            self.visual_row(s, r.width)
        } else {
            0
        };
        let scroll = (current + 1)
            .saturating_sub(r.height as usize)
            .max(self.clipped_rows);
        for dy in 0..r.height {
            let n = scroll + dy as usize;
            let (start, end) = if multi {
                (
                    wrapped_click_to_byte_offset(s, r.width, n, 0, 0),
                    wrapped_click_to_byte_offset(s, r.width, n, r.width, 0),
                )
            } else {
                (if active { self.start(s, r.width) } else { 0 }, s.len())
            };
            let y = r.y + dy;
            buf.set_stringn(r.x, y, &s[start..end], r.width as usize, style);
            if active && n == current {
                self.width = r.width;
                let prefix = &s[start..s.floor_char_boundary(self.caret).max(start)];
                let x = r.x + (prefix.width() as u16).min(r.width - 1);
                self.cursor = Some((x, y));
                buf[(x, y)].set_style(style.add_modifier(Modifier::REVERSED));
                if self.composing() {
                    let pre = r.x
                        + (prefix[..prefix.floor_char_boundary(prefix.len().saturating_sub(1))]
                            .width() as u16)
                            .min(r.width - 1);
                    buf[(pre, y)].set_style(style.add_modifier(Modifier::UNDERLINED));
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paper {
    A4,
    Letter,
    Legal,
    A3,
    A5,
    B5,
}
impl Paper {
    pub const ALL: [Self; 6] = [
        Self::A4,
        Self::Letter,
        Self::Legal,
        Self::A3,
        Self::A5,
        Self::B5,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Self::A4 => "A4",
            Self::Letter => "Letter",
            Self::Legal => "Legal",
            Self::A3 => "A3",
            Self::A5 => "A5",
            Self::B5 => "B5",
        }
    }
    pub fn mm(self) -> (f64, f64) {
        match self {
            Self::A4 => (210., 297.),
            Self::Letter => (215.9, 279.4),
            Self::Legal => (215.9, 355.6),
            Self::A3 => (297., 420.),
            Self::A5 => (148., 210.),
            Self::B5 => (176., 250.),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogKind {
    Story,
    Literal(&'static str),
    Indents,
    DeleteObject,
    Output(Cmd),
    DocumentProperties,
    Protection,
    SignedSave,
    PageSetup,
    TableProps,
    RowProps,
    CellProps,
    Watermark,
    StyleEditor,
    DocDefaults,
    ChartData,
    Equation,
    Hyperlink,
    Bookmark,
    InsertField,
    Textbox,
    InsertImage,
    ResizeImage,
    Comment,
    Note,
    ContentControl,
    RestartList,
    LetterSpacing,
    GoTo,
    Preferences,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignedSaveChoice {
    SaveUnsignedCopy,
    OverwriteOriginal,
    Cancel,
}
#[derive(Debug, Clone, PartialEq)]
pub struct StyleSettings {
    pub font: Option<String>,
    pub east_asia_font: Option<String>,
    pub font_size_half_pt: Option<u16>,
    pub color: Option<String>,
    pub align: Option<ParagraphAlign>,
    pub line: Option<u32>,
}
#[derive(Debug, Clone, PartialEq)]
pub enum Destination {
    Page(usize),
    Section(usize),
    Bookmark(String),
}
#[derive(Debug, Clone, PartialEq)]
pub enum DialogResult {
    EditTextbox(String),
    EditEquation(String),
    Story {
        section: usize,
        footer: bool,
        slot: usize,
        text: String,
    },
    Literal(String),
    Indents(bitefoundry_docx::ParagraphIndent),
    DeleteObject,
    Output(crate::ops::DraftOutput),
    Properties(std::collections::BTreeMap<&'static str, PropChange<String>>),
    Protection {
        kind: Option<ProtectionKind>,
        force_unprotect: bool,
    },
    SignedSave(SignedSaveChoice),
    /// Zero-based section. Margins in clockwise order from the top.
    PageSetup {
        scope_all: bool,
        section_index: usize,
        paper: Paper,
        landscape: bool,
        margins_mm: [f64; 4],
        gutter_mm: f64,
        hdr_mm: f64,
        ftr_mm: f64,
        columns: u16,
        gap_mm: f64,
        col_sep: bool,
        v_align: PageVerticalAlign,
        line_numbers: bool,
        line_interval: u16,
        page_num_fmt: PropChange<String>,
        page_num_start: PropChange<u32>,
        borders: PropChange<String>,
        page_bg: PropChange<String>,
        different_first: bool,
    },
    TableProps {
        align: PropChange<ParagraphAlign>,
        indent_mm: PropChange<f64>,
        width_mm: PropChange<f64>,
        fixed: Option<bool>,
        borders: PropChange<String>,
        shading: PropChange<String>,
        margins_mm: [PropChange<f64>; 4],
    },
    RowProps {
        height_mm: PropChange<f64>,
        rule: RowHeightRule,
        repeat: Option<bool>,
        allow_split: Option<bool>,
    },
    CellProps {
        margins_mm: [PropChange<f64>; 4],
        v_align: PropChange<CellVAlign>,
        direction: PropChange<TextDirection>,
        no_wrap: Option<bool>,
        shading: PropChange<String>,
        borders: PropChange<String>,
    },
    Watermark {
        section_index: Option<usize>,
        text: String,
        font: Option<String>,
        color: Option<String>,
        diagonal: bool,
        semitransparent: bool,
        clear: bool,
    },
    UpsertStyle {
        style_id: String,
        name: Option<String>,
        is_character: bool,
        based_on: Option<String>,
        next: Option<String>,
        is_default: Option<bool>,
        quick_format: Option<bool>,
        bold: Option<bool>,
        italic: Option<bool>,
        underline: Option<bool>,
        settings: StyleSettings,
    },
    SetDocDefaults(StyleSettings),
    ChartData {
        title: String,
        categories: Vec<String>,
        series: Vec<ChartSeriesInput>,
        workbook: Option<String>,
        replace_workbook: bool,
    },
    Equation {
        latex: String,
        display: bool,
    },
    Hyperlink {
        display: String,
        target: String,
        remove: bool,
    },
    Bookmark(String),
    InsertField {
        instruction: String,
        cached: String,
    },
    Textbox {
        text: String,
        wrap: FloatingWrap,
        width_mm: f64,
        height_mm: f64,
    },
    InsertImage {
        path: String,
        alt: String,
        width_mm: f64,
        height_mm: f64,
        lock_aspect: bool,
    },
    ResizeImage {
        width_mm: f64,
        height_mm: f64,
        lock_aspect: bool,
    },
    Comment {
        author: String,
        text: String,
    },
    Note {
        kind: NoteKind,
        rich_story: bool,
        text: String,
    },
    InsertSdt {
        kind: SdtInsertKind,
        alias: Option<String>,
        tag: Option<String>,
        placeholder: Option<String>,
        lock: SdtLock,
        value: Option<SdtValue>,
    },
    RestartList {
        start: i32,
    },
    LetterSpacing(PropChange<i32>),
    GoTo(Destination),
    Preferences {
        theme_id: String,
        dark_paper: bool,
        ruler_unit: RulerUnit,
        show_mini_bar: bool,
        legacy_ctrl_equals_subscript: bool,
    },
}
#[derive(Debug, Clone, PartialEq)]
pub enum DialogOutcome {
    Pending,
    Submitted(Box<DialogResult>),
    Cancelled,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FieldKind {
    Text,
    MultilineText,
    Number {
        min: f64,
        max: f64,
        step: f64,
        decimals: usize,
        unit: &'static str,
    },
    Select {
        options: Vec<String>,
        selected: usize,
    },
    Checkbox(bool),
    ColorHex,
    ChoiceButtons(Vec<String>),
    Grid {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
        cur_row: usize,
        cur_col: usize,
    },
}

#[derive(Debug, Clone)]
pub struct Field {
    pub label: &'static str,
    pub kind: FieldKind,
    pub value: String,
    pub error: Option<String>,
    pub clear: bool,
    pub clearable: bool,
    original: String,
    choice: usize,
    caret: usize,
    clipped_rows: usize,
}
impl Field {
    pub fn new(label: &'static str, kind: FieldKind) -> Self {
        Self {
            label,
            kind,
            value: String::new(),
            original: String::new(),
            error: None,
            clear: false,
            clearable: false,
            choice: 0,
            caret: 0,
            clipped_rows: 0,
        }
    }
    pub fn preset(mut self, v: impl ToString) -> Self {
        self.value = v.to_string();
        self.caret = self.value.len();
        self.original = self.value.clone();
        self
    }
    fn clearable(mut self) -> Self {
        self.clearable = true;
        self
    }
    fn index(&self) -> usize {
        match self.kind {
            FieldKind::Select { selected, .. } => selected,
            _ => self.choice,
        }
    }
    fn checked(&self) -> bool {
        matches!(self.kind, FieldKind::Checkbox(true))
    }
    fn optional(&self) -> Option<String> {
        (!self.value.is_empty()).then(|| self.value.clone())
    }
    fn number(&self) -> f64 {
        self.value.parse().unwrap_or_default()
    }
    fn change<T>(&self, value: T) -> PropChange<T> {
        if self.clear {
            PropChange::Clear
        } else if self.value == self.original || self.value.is_empty() {
            PropChange::Keep
        } else {
            PropChange::Set(value)
        }
    }
    fn choice_change<T: Copy>(&self, values: &[T]) -> PropChange<T> {
        if self.clear {
            PropChange::Clear
        } else if self.index() == 0 {
            PropChange::Keep
        } else {
            PropChange::Set(values[self.index() - 1])
        }
    }
    fn tri(&self) -> Option<bool> {
        match self.index() {
            1 => Some(true),
            2 => Some(false),
            _ => None,
        }
    }
    fn color(&self) -> PropChange<String> {
        self.change(valid_hex(&self.value).unwrap_or_default())
    }
    fn height(&self) -> u16 {
        let h = match self.kind {
            FieldKind::MultilineText => 4,
            FieldKind::Grid { .. } => 6,
            _ => 1,
        };
        h + 1 + u16::from(self.error.is_some())
    }
    fn text_mut(&mut self) -> Option<&mut String> {
        match &mut self.kind {
            FieldKind::Grid {
                headers,
                rows,
                cur_row,
                cur_col,
            } => {
                if *cur_row == 0 {
                    headers.get_mut(*cur_col)
                } else {
                    rows.get_mut(*cur_row - 1)?.get_mut(*cur_col)
                }
            }
            FieldKind::Text
            | FieldKind::MultilineText
            | FieldKind::ColorHex
            | FieldKind::Number { .. } => Some(&mut self.value),
            _ => None,
        }
    }
    fn validate(&self) -> Option<String> {
        if self.clear || self.clearable && self.value.is_empty() {
            return None;
        }
        match self.kind {
            FieldKind::Number {
                min,
                max,
                step,
                unit,
                ..
            } => {
                let ok = self.value.parse::<f64>().is_ok_and(|v| {
                    (min..=max).contains(&v) && ((v / step).round() - v / step).abs() < 1e-6
                });
                (!ok).then(|| match unit {
                    "mm" => format!("Use mm ≥ {min:.2}, step {step}"),
                    "" if step == 1. => format!("Enter an integer from {min} to {max}"),
                    _ => format!("{min}–{max} {unit}, step {step}"),
                })
            }
            FieldKind::ColorHex if !self.value.is_empty() && valid_hex(&self.value).is_none() => {
                Some("Use #RRGGBB".into())
            }
            _ => None,
        }
    }
}

fn text(label: &'static str) -> Field {
    Field::new(label, FieldKind::Text)
}
fn multi(label: &'static str) -> Field {
    Field::new(label, FieldKind::MultilineText)
}
fn color(label: &'static str) -> Field {
    Field::new(label, FieldKind::ColorHex)
}
fn check(label: &'static str, v: bool) -> Field {
    Field::new(label, FieldKind::Checkbox(v))
}
fn select(label: &'static str, opts: &[&str]) -> Field {
    Field::new(
        label,
        FieldKind::Select {
            options: opts.iter().map(|&s| s.into()).collect(),
            selected: 0,
        },
    )
}
fn tri(label: &'static str) -> Field {
    select(label, &["Keep", "Yes", "No"])
}
fn number(
    label: &'static str,
    min: f64,
    max: f64,
    step: f64,
    decimals: usize,
    unit: &'static str,
) -> Field {
    Field::new(
        label,
        FieldKind::Number {
            min,
            max,
            step,
            decimals,
            unit,
        },
    )
}
fn integer(label: &'static str, min: i32) -> Field {
    number(label, min as f64, i32::MAX as f64, 1., 0, "").preset(1)
}
const MM_PER_TWIP: f64 = 25.4 / 1440.;
fn length(label: &'static str, min: f64) -> Field {
    number(label, min, u32::MAX as f64 * MM_PER_TWIP, 0.01, 2, "mm")
}
fn mm(label: &'static str, v: f64) -> Field {
    length(label, 0.).preset(v)
}
const SIDES: [&str; 4] = ["Top", "Right", "Bottom", "Left"];
const ALIGN: [ParagraphAlign; 4] = [
    ParagraphAlign::Left,
    ParagraphAlign::Center,
    ParagraphAlign::Right,
    ParagraphAlign::Justify,
];
const PROTECTION: [Option<ProtectionKind>; 5] = [
    Some(ProtectionKind::ReadOnly),
    Some(ProtectionKind::Comments),
    Some(ProtectionKind::TrackedChanges),
    Some(ProtectionKind::Forms),
    None,
];
const CHIPS: [&str; 5] = [
    r"\frac{}{}",
    r"\sqrt{}",
    "^{}",
    "_{}",
    r"\begin{matrix}a&b\\c&d\end{matrix}",
];
const PROPERTIES: [(&str, &str); 11] = [
    ("Title", "title"),
    ("Author", "creator"),
    ("Subject", "subject"),
    ("Keywords", "keywords"),
    ("Description", "description"),
    ("Last modified by", "last_modified_by"),
    ("Category", "category"),
    ("Status", "content_status"),
    ("Created", "created"),
    ("Modified", "modified"),
    ("Revision", "revision"),
];

impl DialogKind {
    fn schema(self) -> (&'static str, Vec<Field>) {
        use DialogKind::*;
        let scope = || select("Scope", &["Section", "All sections"]);
        let section = || integer("Section", 1);
        let size = || [mm("Width", 80.), mm("Height", 40.)];
        let align = || select("Alignment", &["Keep", "Left", "Center", "Right", "Justify"]);
        let grid = || FieldKind::Grid {
            headers: vec!["Category".into(), "Series 1".into()],
            rows: vec![vec![String::new(); 2]],
            cur_row: 1,
            cur_col: 0,
        };
        match self {
            Story => (
                "Header / Footer",
                vec![
                    section(),
                    select("Story", &["Header", "Footer"]),
                    select("Slot", &["Default", "First", "Even"]),
                    multi("Text"),
                ],
            ),
            Literal(title) => (title, vec![text("Text")]),
            Indents => (
                "Paragraph indents",
                vec![
                    mm("Left", 0.),
                    mm("Right", 0.),
                    mm("First line", 0.),
                    mm("Hanging", 0.),
                ],
            ),
            DeleteObject => ("Delete object?", vec![text("Target")]),
            Output(cmd) => {
                let mut fields = vec![];
                if matches!(
                    cmd,
                    Cmd::ImportMarkdown | Cmd::NewFromTemplate | Cmd::Merge | Cmd::Fill
                ) {
                    fields.push(text("Input file"));
                }
                if !matches!(cmd, Cmd::Print | Cmd::PrintPreview) {
                    fields.push(text("Output"));
                }
                if matches!(cmd, Cmd::ExportPdf | Cmd::Print | Cmd::PrintPreview) {
                    fields.extend([
                        text("Pages"),
                        select("Markup", &["None", "Simple", "All", "Original"]),
                    ]);
                }
                (super::ribbon::command_meta(cmd, false).label, fields)
            }
            DocumentProperties => (
                "Document properties",
                PROPERTIES
                    .map(|(name, _)| {
                        if name == "Description" {
                            multi(name)
                        } else {
                            text(name)
                        }
                        .clearable()
                    })
                    .into(),
            ),
            Protection => (
                "Protection",
                vec![
                    select(
                        "Restriction",
                        &[
                            "Read only",
                            "Comments",
                            "Tracked changes",
                            "Forms",
                            "Remove",
                        ],
                    ),
                    check("Replace existing protection and password", false),
                ],
            ),
            SignedSave => (
                "Editing removes the digital signature",
                vec![Field::new(
                    "Save",
                    FieldKind::ChoiceButtons(
                        ["Save Unsigned Copy", "Overwrite Original", "Cancel"]
                            .map(String::from)
                            .into(),
                    ),
                )],
            ),
            PageSetup => {
                let mut fields = vec![
                    scope(),
                    section(),
                    select("Paper", &Paper::ALL.map(Paper::name)),
                    select("Orientation", &["Portrait", "Landscape"]),
                ];
                fields.extend(SIDES.map(|label| mm(label, 25.4)));
                fields.extend([
                    mm("Gutter", 0.),
                    mm("Header", 12.7),
                    mm("Footer", 12.7),
                    number("Columns", 1., u16::MAX as f64, 1., 0, "").preset(1),
                    mm("Gap", 12.7),
                    check("Column separator", false),
                    select("Vertical alignment", &["Top", "Center", "Both", "Bottom"]),
                    check("Line numbers", false),
                    integer("Count by", 1),
                    select(
                        "Page number format",
                        &[
                            "Keep",
                            "decimal",
                            "upperRoman",
                            "lowerRoman",
                            "upperLetter",
                            "lowerLetter",
                        ],
                    )
                    .clearable(),
                    integer("Start page", 0).preset("").clearable(),
                    color("Borders").clearable(),
                    color("Page background").clearable(),
                    check("Different first page", false),
                ]);
                ("Page setup", fields)
            }
            TableProps | CellProps => {
                let (title, mut fields) = if self == TableProps {
                    (
                        "Table properties",
                        vec![
                            select("Alignment", &["Keep", "Left", "Center", "Right"]).clearable(),
                            number(
                                "Indent",
                                i32::MIN as f64 * MM_PER_TWIP,
                                i32::MAX as f64 * MM_PER_TWIP,
                                0.01,
                                2,
                                "mm",
                            )
                            .clearable(),
                            length("Width", 0.01).clearable(),
                            tri("Fixed layout"),
                        ],
                    )
                } else {
                    (
                        "Cell properties",
                        vec![
                            select("Vertical alignment", &["Keep", "Top", "Center", "Bottom"])
                                .clearable(),
                            select(
                                "Direction",
                                &["Keep", "Horizontal", "Vertical down", "Vertical up"],
                            )
                            .clearable(),
                            tri("No wrap"),
                        ],
                    )
                };
                fields.extend([color("Borders").clearable(), color("Shading").clearable()]);
                fields.extend(SIDES.map(|l| length(l, 0.).clearable()));
                (title, fields)
            }
            RowProps => (
                "Row properties",
                vec![
                    length("Height", 0.).clearable(),
                    select("Rule", &["Auto", "At least", "Exact"]),
                    tri("Repeat header"),
                    tri("Allow split"),
                ],
            ),
            Watermark => (
                "Watermark",
                vec![
                    text("Text"),
                    text("Font"),
                    color("Color"),
                    check("Diagonal", true),
                    check("Semitransparent", true),
                    scope(),
                    section(),
                    check("Remove", false),
                ],
            ),
            StyleEditor | DocDefaults => {
                let style = self == StyleEditor;
                let mut fields = if style {
                    vec![
                        text("ID"),
                        text("Name"),
                        select("Kind", &["Paragraph", "Character"]),
                        text("Based on"),
                        text("Next"),
                        tri("Default"),
                        tri("Gallery"),
                        tri("Bold"),
                        tri("Italic"),
                        tri("Underline"),
                    ]
                } else {
                    vec![]
                };
                fields.extend([
                    text("Font"),
                    text("East Asia"),
                    number("Size", 1., 1600., 0.5, 1, "pt"),
                    color("Color"),
                    align(),
                    number("Line", 1., u32::MAX as f64, 1., 0, "240 = single"),
                ]);
                (
                    if style {
                        "Edit style"
                    } else {
                        "Document defaults"
                    },
                    fields,
                )
            }
            ChartData => (
                "Chart data",
                vec![
                    text("Title"),
                    Field::new("Data", grid()),
                    text("Workbook"),
                    select("Update", &["Cache only", "Replace workbook"]),
                ],
            ),
            Equation => ("Equation", vec![text("LaTeX"), check("Display", false)]),
            Hyperlink => (
                "Hyperlink",
                vec![
                    text("Display"),
                    select("Kind", &["URL", "mailto", "#bookmark"]),
                    text("Target"),
                    check("Remove", false),
                ],
            ),
            Bookmark => ("Bookmark", vec![text("Name")]),
            InsertField => (
                "Insert field",
                vec![
                    select(
                        "Field",
                        &[
                            "DATE",
                            "REF",
                            "PAGE",
                            "NUMPAGES",
                            "SECTIONPAGES",
                            "Custom",
                            "TITLE",
                            "AUTHOR",
                            "SUBJECT",
                            "KEYWORDS",
                        ],
                    ),
                    text("Bookmark"),
                    text("Instruction"),
                    text("Cached text"),
                ],
            ),
            Textbox => {
                let mut fields = vec![
                    multi("Text"),
                    select(
                        "Wrap",
                        &[
                            "None",
                            "Square",
                            "Tight",
                            "Through",
                            "Top and bottom",
                            "Behind text",
                        ],
                    ),
                ];
                fields.extend(size());
                ("Text box", fields)
            }
            InsertImage | ResizeImage => {
                let mut fields = Vec::new();
                if self == InsertImage {
                    fields.push(text("Path"));
                    fields.push(text("Alt text"));
                }
                fields.extend(size());
                fields.push(check("Lock aspect", true));
                (
                    if self == InsertImage {
                        "Insert image"
                    } else {
                        "Resize image"
                    },
                    fields,
                )
            }
            Comment => ("Comment", vec![multi("Text"), text("Author")]),
            Note => (
                "Note",
                vec![
                    multi("Text"),
                    select("Kind", &["Footnote", "Endnote"]),
                    check("Rich story", false),
                ],
            ),
            ContentControl => (
                "Content control",
                vec![
                    select(
                        "Kind",
                        &[
                            "Plain text",
                            "Rich text",
                            "Checkbox",
                            "Dropdown",
                            "Combo box",
                            "Date",
                        ],
                    ),
                    text("Alias"),
                    text("Tag"),
                    text("Placeholder"),
                    select("Lock", &["Unlocked", "Content", "Control", "Both"]),
                    multi("Items (one per line)"),
                    text("Value"),
                    check("Checked", false),
                ],
            ),
            RestartList => ("Restart list", vec![integer("Start", 0)]),
            LetterSpacing => (
                "Letter spacing",
                vec![
                    number("Spacing", i32::MIN as f64, i32::MAX as f64, 1., 0, "twips").clearable(),
                ],
            ),
            GoTo => (
                "Go to",
                vec![
                    select("Kind", &["Page", "Section", "Bookmark"]),
                    integer("Number", 1),
                    text("Bookmark"),
                ],
            ),
            Preferences => (
                "Preferences",
                vec![
                    text("Theme ID").preset("editorial-dark"),
                    check("Dark paper", false),
                    select("Ruler", &["cm", "in"]),
                    check("Show mini-bar", true),
                    check("Ctrl+= for subscript", false),
                ],
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogHit {
    Field(usize),
    Clear(usize),
    Choice(usize),
    Cell(usize, usize),
    Chip(usize),
    Cancel,
    Apply,
}

pub struct FormDialog {
    pub kind: DialogKind,
    pub title: &'static str,
    pub fields: Vec<Field>,
    pub focus: usize,
    pub editor: Editor,
    pub hits: HitMap<DialogHit>,
    pub rect: Rect,
    pub scroll: u16,
    reveal: bool,
    max_scroll: u16,
    chart_series: Option<usize>,
    last_axis: Option<&'static str>,
}
use DialogOutcome::{Cancelled, Pending, Submitted};

impl FormDialog {
    pub fn new(kind: DialogKind) -> Self {
        let (title, fields) = kind.schema();
        let editor = Editor {
            caret: fields[0].caret,
            ..Editor::default()
        };
        Self {
            kind,
            title,
            fields,
            focus: 0,
            editor,
            hits: HitMap::new(),
            rect: Rect::ZERO,
            scroll: 0,
            reveal: true,
            max_scroll: 0,
            chart_series: None,
            last_axis: None,
        }
    }

    pub(super) fn for_command(kind: DialogKind, cmd: Cmd) -> Self {
        let mut form = Self::new(kind);
        if matches!(cmd, Cmd::EditTextbox | Cmd::EditEquation) {
            form.fields.truncate(1);
        }
        form
    }
    pub(super) fn height_drives(&self) -> bool {
        let changed = |label| {
            let f = self.field(label);
            f.value != f.original
        };
        changed("Height") && (!changed("Width") || self.last_axis == Some("Height"))
    }
    pub fn chart(chart: &ChartSummary) -> Self {
        let mut d = Self::new(DialogKind::ChartData);
        d.preset(
            "Title",
            &sanitize_terminal_inline(chart.title.as_deref().unwrap_or_default()),
        );
        if !chart.series.is_empty() {
            d.chart_series = Some(chart.series.len());
            let mut headers = vec!["Category".into()];
            headers.extend(chart.series.iter().map(|s| {
                sanitize_terminal_inline(s.name.as_deref().unwrap_or_default()).into_owned()
            }));
            let count = chart
                .series
                .iter()
                .map(|s| s.values.len())
                .max()
                .unwrap_or_default()
                .max(chart.categories.len())
                .max(1);
            let rows = (0..count)
                .map(|i| {
                    let mut row = vec![chart
                        .categories
                        .get(i)
                        .map(|s| sanitize_terminal_inline(s).into_owned())
                        .unwrap_or_default()];
                    row.extend(chart.series.iter().map(|s| {
                        s.values
                            .get(i)
                            .map(|v| sanitize_terminal_inline(v).into_owned())
                            .unwrap_or_default()
                    }));
                    row
                })
                .collect();
            d.field_mut("Data").kind = FieldKind::Grid {
                headers,
                rows,
                cur_row: 1,
                cur_col: 0,
            };
        }
        d
    }

    pub fn properties(v: &CoreProperties) -> Self {
        let mut d = Self::new(DialogKind::DocumentProperties);
        for (i, value) in [
            &v.title,
            &v.creator,
            &v.subject,
            &v.keywords,
            &v.description,
            &v.last_modified_by,
            &v.category,
            &v.content_status,
            &v.created,
            &v.modified,
            &v.revision,
        ]
        .into_iter()
        .enumerate()
        {
            if let Some(value) = value {
                d.preset(PROPERTIES[i].0, &sanitize_terminal_inline(value))
            }
        }
        d
    }
    pub fn field(&self, label: &str) -> &Field {
        self.fields
            .iter()
            .find(|f| f.label == label)
            .expect("field in dialog schema")
    }
    pub fn field_mut(&mut self, label: &str) -> &mut Field {
        self.fields
            .iter_mut()
            .find(|f| f.label == label)
            .expect("field in dialog schema")
    }
    pub fn preset(&mut self, label: &str, value: &str) {
        let Some(f) = self.fields.iter_mut().find(|f| f.label == label) else {
            return;
        };
        f.original = value.into();
        f.value = value.into();
        f.caret = value.len();
        if self.fields[self.focus].label == label {
            self.editor.flush();
            self.editor.caret = value.len()
        }
    }
    pub fn bookmarks(&mut self, options: Vec<String>) {
        if !options.is_empty() {
            self.field_mut("Bookmark").kind = FieldKind::Select {
                options,
                selected: 0,
            }
        }
    }
    fn disabled(&self, label: &str) -> bool {
        use DialogKind::*;
        match (self.kind, label) {
            (ContentControl, "Checked") => self.field("Kind").index() != 2,
            (ContentControl, "Value") => self.field("Kind").index() == 2,
            (ContentControl, "Items (one per line)") => {
                !matches!(self.field("Kind").index(), 3 | 4)
            }
            (StyleEditor, "Next" | "Alignment" | "Line") => self.field("Kind").index() == 1,
            (PageSetup | Watermark, "Section") => self.field("Scope").index() == 1,
            (GoTo, "Bookmark") => self.field("Kind").index() != 2,
            (GoTo, "Number") => self.field("Kind").index() == 2,
            (InsertField, "Bookmark") => self.field("Field").index() != 1,
            (InsertField, "Instruction") => self.field("Field").index() != 5,
            (Watermark | Hyperlink, l) if l != "Remove" => self.field("Remove").checked(),
            _ => false,
        }
    }
    fn result(&self) -> Result<DialogResult, (&'static str, String)> {
        use DialogKind::*;
        use DialogResult as R;
        let f = |label: &str| self.field(label);
        let v = |label: &str| f(label).value.clone();
        let num = |label: &str| f(label).number();
        let idx = |label: &str| f(label).index();
        let yes = |label: &str| f(label).checked();
        let required = |label: &'static str| {
            let value = match &f(label).kind {
                FieldKind::Select { options, selected } => options[*selected].clone(),
                _ => v(label),
            };
            if value.trim().is_empty() {
                Err((label, format!("Enter {label}")))
            } else {
                Ok(value)
            }
        };
        let margins = || SIDES.map(|l| f(l).change(num(l)));
        let section = || (num("Section") as usize).saturating_sub(1);
        let width = || num("Width");
        let height = || num("Height");
        if self.fields.len() > 1 && matches!(self.kind, Textbox | InsertImage | ResizeImage) {
            for l in ["Width", "Height"] {
                if num(l) <= 0. {
                    return Err((l, "Use a positive size in mm".into()));
                }
            }
        }
        Ok(match self.kind {
            Story => R::Story {
                section: section(),
                footer: idx("Story") == 1,
                slot: idx("Slot"),
                text: v("Text"),
            },
            Literal(_) => R::Literal(required("Text")?),
            Indents => {
                if num("First line") > 0. && num("Hanging") > 0. {
                    return Err((
                        "Hanging",
                        "Use either a first line or hanging indent".into(),
                    ));
                }
                let v = |s| (num(s) / MM_PER_TWIP).round() as u32;
                R::Indents(bitefoundry_docx::ParagraphIndent {
                    left_twips: Some(v("Left") as i32),
                    right_twips: Some(v("Right") as i32),
                    first_line_twips: Some(v("First line")),
                    hanging_twips: Some(v("Hanging")),
                })
            }
            DeleteObject => R::DeleteObject,
            Output(command) => {
                let has = |name| self.fields.iter().any(|f| f.label == name);
                R::Output(crate::ops::DraftOutput {
                    command,
                    output: if has("Output") {
                        required("Output")?
                    } else {
                        String::new()
                    },
                    input: has("Input file")
                        .then(|| required("Input file"))
                        .transpose()?,
                    pages: has("Pages")
                        .then(|| v("Pages"))
                        .filter(|s| !s.trim().is_empty()),
                    markup: if has("Markup") {
                        [
                            MarkupView::NoMarkup,
                            MarkupView::Simple,
                            MarkupView::All,
                            MarkupView::Original,
                        ][idx("Markup")]
                    } else {
                        MarkupView::NoMarkup
                    },
                })
            }
            DocumentProperties => R::Properties(
                PROPERTIES
                    .into_iter()
                    .map(|(l, key)| (key, f(l).change(v(l))))
                    .collect(),
            ),
            Protection => R::Protection {
                kind: PROTECTION[idx("Restriction")],
                force_unprotect: yes("Replace existing protection and password"),
            },
            SignedSave => R::SignedSave(
                [
                    SignedSaveChoice::SaveUnsignedCopy,
                    SignedSaveChoice::OverwriteOriginal,
                    SignedSaveChoice::Cancel,
                ][idx("Save")],
            ),
            PageSetup => {
                let (w, h) = self.page_mm();
                if num("Left") + num("Right") + num("Gutter") + num("Gap") * (num("Columns") - 1.)
                    >= w
                {
                    return Err(("Left", "Margins and columns exceed paper width".into()));
                }
                if num("Top") + num("Bottom") >= h {
                    return Err(("Top", "Margins exceed paper height".into()));
                }
                R::PageSetup {
                    scope_all: idx("Scope") == 1,
                    section_index: section(),
                    paper: Paper::ALL[idx("Paper")],
                    landscape: idx("Orientation") == 1,
                    margins_mm: SIDES.map(num),
                    gutter_mm: num("Gutter"),
                    hdr_mm: num("Header"),
                    ftr_mm: num("Footer"),
                    columns: num("Columns") as u16,
                    gap_mm: num("Gap"),
                    col_sep: yes("Column separator"),
                    v_align: [
                        PageVerticalAlign::Top,
                        PageVerticalAlign::Center,
                        PageVerticalAlign::Both,
                        PageVerticalAlign::Bottom,
                    ][idx("Vertical alignment")],
                    line_numbers: yes("Line numbers"),
                    line_interval: num("Count by") as u16,
                    page_num_fmt: match f("Page number format").choice_change(&[
                        "decimal",
                        "upperRoman",
                        "lowerRoman",
                        "upperLetter",
                        "lowerLetter",
                    ]) {
                        PropChange::Keep => PropChange::Keep,
                        PropChange::Clear => PropChange::Clear,
                        PropChange::Set(v) => PropChange::Set(v.into()),
                    },
                    page_num_start: f("Start page").change(num("Start page") as u32),
                    borders: f("Borders").color(),
                    page_bg: f("Page background").color(),
                    different_first: yes("Different first page"),
                }
            }
            TableProps => R::TableProps {
                align: f("Alignment").choice_change(&ALIGN),
                indent_mm: f("Indent").change(num("Indent")),
                width_mm: f("Width").change(width()),
                fixed: f("Fixed layout").tri(),
                borders: f("Borders").color(),
                shading: f("Shading").color(),
                margins_mm: margins(),
            },
            RowProps => R::RowProps {
                height_mm: f("Height").change(height()),
                rule: [
                    RowHeightRule::Auto,
                    RowHeightRule::AtLeast,
                    RowHeightRule::Exact,
                ][idx("Rule")],
                repeat: f("Repeat header").tri(),
                allow_split: f("Allow split").tri(),
            },
            CellProps => R::CellProps {
                margins_mm: margins(),
                v_align: f("Vertical alignment").choice_change(&[
                    CellVAlign::Top,
                    CellVAlign::Center,
                    CellVAlign::Bottom,
                ]),
                direction: f("Direction").choice_change(&[
                    TextDirection::LrTb,
                    TextDirection::TbRl,
                    TextDirection::BtLr,
                ]),
                no_wrap: f("No wrap").tri(),
                shading: f("Shading").color(),
                borders: f("Borders").color(),
            },
            Watermark => R::Watermark {
                section_index: (idx("Scope") == 0).then(section),
                text: if yes("Remove") {
                    v("Text")
                } else {
                    required("Text")?
                },
                font: f("Font").optional(),
                color: valid_hex(&v("Color")),
                diagonal: yes("Diagonal"),
                semitransparent: yes("Semitransparent"),
                clear: yes("Remove"),
            },
            StyleEditor | DocDefaults => {
                let is_character = self.kind == StyleEditor && idx("Kind") == 1;
                let settings = StyleSettings {
                    font: f("Font").optional(),
                    east_asia_font: f("East Asia").optional(),
                    font_size_half_pt: f("Size").optional().map(|_| (num("Size") * 2.) as u16),
                    color: valid_hex(&v("Color")),
                    align: if is_character || idx("Alignment") == 0 {
                        None
                    } else {
                        Some(ALIGN[idx("Alignment") - 1])
                    },
                    line: (!is_character && !v("Line").is_empty()).then(|| num("Line") as u32),
                };
                if self.kind == DocDefaults {
                    R::SetDocDefaults(settings)
                } else {
                    R::UpsertStyle {
                        style_id: required("ID")?,
                        name: f("Name").optional(),
                        is_character,
                        based_on: f("Based on").optional(),
                        next: if is_character {
                            None
                        } else {
                            f("Next").optional()
                        },
                        is_default: f("Default").tri(),
                        quick_format: f("Gallery").tri(),
                        bold: f("Bold").tri(),
                        italic: f("Italic").tri(),
                        underline: f("Underline").tri(),
                        settings,
                    }
                }
            }
            ChartData => {
                let FieldKind::Grid { headers, rows, .. } = &f("Data").kind else {
                    unreachable!()
                };
                let mut categories = vec![];
                let mut series: Vec<_> = headers
                    .iter()
                    .skip(1)
                    .map(|name| ChartSeriesInput {
                        name: (!name.is_empty()).then(|| name.clone()),
                        values: vec![],
                    })
                    .collect();
                for (i, r) in rows.iter().enumerate() {
                    categories.push(r[0].clone());
                    for (j, column) in series.iter_mut().enumerate() {
                        let value = r[j + 1].trim();
                        if !value.is_empty() && !value.parse::<f64>().is_ok_and(f64::is_finite) {
                            return Err((
                                "Data",
                                format!("Row {}, series {} needs a number or blank", i + 1, j + 1),
                            ));
                        }
                        // The engine accepts the original decimal spelling and "" for a gap.
                        column.values.push(value.to_string());
                    }
                }
                if rows.iter().flatten().all(String::is_empty) {
                    return Err(("Data", "Enter a category and series data".into()));
                }
                let replace_workbook = idx("Update") == 1;
                if replace_workbook {
                    required("Workbook")?;
                }
                R::ChartData {
                    title: v("Title"),
                    categories,
                    series,
                    workbook: f("Workbook").optional(),
                    replace_workbook,
                }
            }
            Equation => {
                let latex = required("LaTeX")?;
                bitefoundry_docx::parse_latex(&latex).map_err(|e| ("LaTeX", e.to_string()))?;
                if self.fields.len() == 1 {
                    return Ok(R::EditEquation(latex));
                }
                R::Equation {
                    latex,
                    display: yes("Display"),
                }
            }
            Hyperlink => {
                let remove = yes("Remove");
                let mut target = if remove {
                    String::new()
                } else {
                    required("Target")?
                };
                let prefix = ["", "mailto:", "#"][idx("Kind")];
                if !remove && !target.starts_with(prefix) {
                    target.insert_str(0, prefix)
                }
                R::Hyperlink {
                    display: v("Display"),
                    target,
                    remove,
                }
            }
            Bookmark => R::Bookmark(required("Name")?),
            InsertField => R::InsertField {
                instruction: match idx("Field") {
                    1 => format!("REF {}", required("Bookmark")?),
                    5 => required("Instruction")?,
                    _ => required("Field")?,
                },
                cached: v("Cached text"),
            },
            Textbox if self.fields.len() == 1 => R::EditTextbox(v("Text")),
            Textbox => {
                let side = WrapSide::BothSides;
                R::Textbox {
                    text: v("Text"),
                    wrap: match idx("Wrap") {
                        1 => FloatingWrap::Square { side },
                        2 => FloatingWrap::Tight { side },
                        3 => FloatingWrap::Through { side },
                        4 => FloatingWrap::TopAndBottom,
                        5 => FloatingWrap::BehindText,
                        _ => FloatingWrap::None,
                    },
                    width_mm: width(),
                    height_mm: height(),
                }
            }
            InsertImage => R::InsertImage {
                path: required("Path")?,
                alt: v("Alt text"),
                width_mm: width(),
                height_mm: height(),
                lock_aspect: yes("Lock aspect"),
            },
            ResizeImage => R::ResizeImage {
                width_mm: width(),
                height_mm: height(),
                lock_aspect: yes("Lock aspect"),
            },
            Comment => R::Comment {
                text: required("Text")?,
                author: v("Author"),
            },
            Note => R::Note {
                kind: [NoteKind::Footnote, NoteKind::Endnote][idx("Kind")],
                rich_story: yes("Rich story"),
                text: v("Text"),
            },
            ContentControl => {
                let kind = match idx("Kind") {
                    1 => SdtInsertKind::RichText,
                    2 => SdtInsertKind::Checkbox,
                    3 | 4 => SdtInsertKind::Dropdown {
                        combo_box: idx("Kind") == 4,
                        options: required("Items (one per line)")?
                            .lines()
                            .filter(|x| !x.is_empty())
                            .map(|s| SdtOption {
                                display_text: s.into(),
                                value: s.into(),
                            })
                            .collect(),
                    },
                    5 => SdtInsertKind::Date { format: None },
                    _ => SdtInsertKind::PlainText,
                };
                let value = match &kind {
                    SdtInsertKind::Checkbox => Some(SdtValue::Checkbox(yes("Checked"))),
                    SdtInsertKind::Date { .. } => {
                        f("Value").optional().map(|full_date| SdtValue::Date {
                            full_date,
                            display_text: None,
                        })
                    }
                    SdtInsertKind::Dropdown { .. } => f("Value").optional().map(SdtValue::Dropdown),
                    _ => f("Value").optional().map(SdtValue::Text),
                };
                R::InsertSdt {
                    kind,
                    alias: f("Alias").optional(),
                    tag: f("Tag").optional(),
                    placeholder: f("Placeholder").optional(),
                    lock: [
                        SdtLock::Unlocked,
                        SdtLock::ContentLocked,
                        SdtLock::SdtLocked,
                        SdtLock::SdtContentLocked,
                    ][idx("Lock")],
                    value,
                }
            }
            RestartList => R::RestartList {
                start: num("Start") as i32,
            },
            LetterSpacing => R::LetterSpacing(f("Spacing").change(num("Spacing") as i32)),
            GoTo => R::GoTo(match idx("Kind") {
                0 => Destination::Page(num("Number") as usize),
                1 => Destination::Section(num("Number") as usize - 1),
                _ => Destination::Bookmark(required("Bookmark")?),
            }),
            Preferences => R::Preferences {
                theme_id: required("Theme ID")?,
                dark_paper: yes("Dark paper"),
                ruler_unit: [RulerUnit::Cm, RulerUnit::Inch][idx("Ruler")],
                show_mini_bar: yes("Show mini-bar"),
                legacy_ctrl_equals_subscript: yes("Ctrl+= for subscript"),
            },
        })
    }

    pub fn focus_field(&mut self, index: usize) {
        if self.disabled(self.fields[index].label) {
            return;
        }
        self.editor.flush();
        self.fields[self.focus].caret = self.editor.caret;
        self.focus = index;
        self.editor.caret = self.fields[index].caret;
        self.reveal = true;
    }
    fn cycle(&mut self, back: bool) {
        let n = self.fields.len();
        let mut i = self.focus;
        loop {
            i = (i + if back { n - 1 } else { 1 }) % n;
            if !self.disabled(self.fields[i].label) {
                break;
            }
        }
        self.focus_field(i);
    }
    pub fn set_error(&mut self, label: &str, error: impl Into<String>) {
        let Some(index) = self.fields.iter().position(|f| f.label == label) else {
            return;
        };
        self.fields[index].error = Some(error.into());
        self.focus_field(index)
    }
    pub fn submit(&mut self) -> DialogOutcome {
        self.editor.flush();
        for i in 0..self.fields.len() {
            let field = &self.fields[i];
            let optional = matches!(self.kind, DialogKind::StyleEditor | DialogKind::DocDefaults)
                && field.value.is_empty();
            self.fields[i].error = if self.disabled(field.label) || optional {
                None
            } else {
                field.validate()
            };
        }
        if let Some(i) = self.fields.iter().position(|f| f.error.is_some()) {
            self.focus_field(i);
            return Pending;
        }
        match self.result() {
            Ok(v) => Submitted(Box::new(v)),
            Err((label, error)) => {
                self.set_error(label, error);
                Pending
            }
        }
    }

    /// In a grid row zero edits the series titles. Data rows start at one.
    pub fn handle_paste(&mut self, value: &str) {
        self.editor.flush();
        self.reveal = true;
        let field = &mut self.fields[self.focus];
        field.error = None;
        field.clear = false;
        if let FieldKind::Grid {
            headers,
            rows,
            cur_row,
            cur_col,
        } = &mut field.kind
        {
            let paste = value.replace("\r\n", "\n").replace('\r', "\n");
            if let Some(count) = self.chart_series {
                if paste
                    .lines()
                    .any(|line| *cur_col + line.split('\t').count() > headers.len())
                {
                    field.error = Some(format!(
                        "This chart has {count} series. Paste fewer columns."
                    ));
                    return;
                }
            }
            for (offset, line) in paste.split_terminator('\n').enumerate() {
                let r = *cur_row + offset;
                let cells: Vec<_> = line.split('\t').collect();
                let cols = *cur_col + cells.len();
                if cols > headers.len() {
                    headers.extend((headers.len()..cols).map(|n| format!("Series {n}")));
                    for row in &mut *rows {
                        row.resize(cols, String::new());
                    }
                }
                rows.resize_with(rows.len().max(r), || vec![String::new(); headers.len()]);
                let row = if r == 0 {
                    &mut *headers
                } else {
                    &mut rows[r - 1]
                };
                for (cell, value) in row[*cur_col..].iter_mut().zip(cells) {
                    *cell = value.into();
                }
            }
            self.editor.caret = field.text_mut().map_or(0, |s| s.len());
        } else {
            let multiline = matches!(field.kind, FieldKind::MultilineText);
            if let Some(s) = field.text_mut() {
                self.editor.paste(s, value, multiline);
                if matches!(field.label, "Width" | "Height") {
                    self.last_axis = Some(field.label);
                }
            }
        }
    }

    fn step(&mut self, key: KeyCode) -> bool {
        use KeyCode::*;
        let next = matches!(key, Right | Down);
        let rotate = |index: usize, n: usize| (index + if next { 1 } else { n - 1 }) % n;
        let f = &mut self.fields[self.focus];
        match &mut f.kind {
            FieldKind::Select { options, selected } => *selected = rotate(*selected, options.len()),
            FieldKind::ChoiceButtons(opts) => f.choice = rotate(f.choice, opts.len()),
            FieldKind::Grid {
                headers,
                rows,
                cur_row,
                cur_col,
            } => {
                match key {
                    Left => *cur_col = cur_col.saturating_sub(1),
                    Right => *cur_col = (*cur_col + 1).min(headers.len() - 1),
                    Up => *cur_row = cur_row.saturating_sub(1),
                    Down => {
                        if *cur_row == rows.len() {
                            rows.push(vec![String::new(); headers.len()])
                        }
                        *cur_row += 1;
                    }
                    _ => unreachable!(),
                }
                self.editor.caret = f.text_mut().map_or(0, |s| s.len());
            }
            FieldKind::MultilineText if matches!(key, Up | Down) => {
                self.editor.vertical(&f.value, next)
            }
            FieldKind::Number {
                min,
                max,
                step,
                decimals,
                ..
            } if matches!(key, Up | Down) => {
                let current = f.value.parse::<f64>().unwrap_or_default();
                let value = (current + if key == Up { *step } else { -*step }).clamp(*min, *max);
                f.value = format!("{value:.prec$}", prec = *decimals);
                self.editor.caret = f.value.len();
                self.last_axis = Some(f.label);
            }
            _ => return false,
        }
        self.editor.flush();
        f.clear = false;
        f.error = None;
        true
    }
    fn toggle_clear(&mut self) {
        let f = &mut self.fields[self.focus];
        if f.clearable {
            self.editor.flush();
            f.clear ^= true;
            f.error = None
        }
    }
    pub fn handle_key(&mut self, key: KeyEvent) -> DialogOutcome {
        use KeyCode::*;
        if !is_actionable_key(key) || self.editor.toggle(key) {
            return Pending;
        }
        self.reveal = true;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let multi = matches!(self.fields[self.focus].kind, FieldKind::MultilineText);
        match key.code {
            Esc => return Cancelled,
            Tab | BackTab => {
                self.cycle(key.code == BackTab || key.modifiers.contains(KeyModifiers::SHIFT))
            }
            Enter if multi && !ctrl => self.handle_paste("\n"),
            Enter => return self.submit(),
            Delete if ctrl => self.toggle_clear(),
            Left | Right | Up | Down if self.step(key.code) => {}
            _ => {
                let f = &mut self.fields[self.focus];
                let ime = matches!(
                    f.kind,
                    FieldKind::Text | FieldKind::MultilineText | FieldKind::Grid { .. }
                ) && !matches!(f.label, "LaTeX" | "Target" | "Instruction");
                if let FieldKind::Checkbox(v) = &mut f.kind {
                    if key.code == Char(' ') {
                        *v ^= true;
                        f.error = None;
                    }
                } else if let Some(s) = f.text_mut() {
                    if self.editor.edit(s, key, ime) {
                        if matches!(f.label, "Width" | "Height") {
                            self.last_axis = Some(f.label);
                        }
                        f.clear = false;
                        f.error = None;
                    }
                }
            }
        }
        Pending
    }
    pub fn handle_mouse(&mut self, event: MouseEvent) -> DialogOutcome {
        use DialogHit::*;
        let (x, y) = (event.column, event.row);
        if !self.rect.contains((x, y).into()) {
            return Pending;
        }
        match event.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                self.scroll = self
                    .scroll
                    .saturating_add_signed(if event.kind == MouseEventKind::ScrollUp {
                        -2
                    } else {
                        2
                    })
                    .min(self.max_scroll);
                self.reveal = false;
                return Pending;
            }
            MouseEventKind::Down(MouseButton::Left) => {}
            _ => return Pending,
        }
        let Some(hit) = self.hits.hit(x, y) else {
            return Pending;
        };
        let rect = self.hits.find_rect(|v| *v == hit).unwrap();
        match hit {
            Cancel => return Cancelled,
            Apply => return self.submit(),
            Choice(i) => {
                self.fields[0].choice = i;
                return self.submit();
            }
            Chip(i) => {
                self.focus_field(0);
                self.handle_paste(CHIPS[i]);
                self.editor.caret -= match i {
                    0 => 3,
                    4 => 0,
                    _ => 1,
                };
            }
            Clear(i) => {
                self.focus_field(i);
                self.toggle_clear()
            }
            Field(i) => {
                let switched = i != self.focus;
                self.focus_field(i);
                // Unfocused fields show their beginning, even if a saved caret is off screen.
                if switched {
                    self.editor.caret = 0
                }
                let f = &mut self.fields[i];
                self.editor.clipped_rows = f.clipped_rows;
                match &mut f.kind {
                    FieldKind::Checkbox(v) => *v ^= true,
                    FieldKind::Select { .. } => {
                        self.step(KeyCode::Right);
                    }
                    _ => self.editor.click(
                        &f.value,
                        rect,
                        x,
                        y,
                        matches!(f.kind, FieldKind::MultilineText),
                    ),
                }
            }
            Cell(r, c) => {
                self.focus_field(
                    self.fields
                        .iter()
                        .position(|f| matches!(f.kind, FieldKind::Grid { .. }))
                        .unwrap(),
                );
                let f = &mut self.fields[self.focus];
                if let FieldKind::Grid {
                    cur_row, cur_col, ..
                } = &mut f.kind
                {
                    if (*cur_row, *cur_col) != (r, c) {
                        self.editor.caret = 0
                    }
                    *cur_row = r;
                    *cur_col = c;
                }
                if let Some(s) = f.text_mut() {
                    self.editor.click(s, rect, x, y, false)
                }
            }
        }
        Pending
    }

    fn page_mm(&self) -> (f64, f64) {
        let (w, h) = Paper::ALL[self.field("Paper").index()].mm();
        if self.field("Orientation").index() == 1 {
            (h, w)
        } else {
            (w, h)
        }
    }
    pub fn page_preview(&self) -> Vec<String> {
        let (w, h) = self.page_mm();
        let (cols, lines) = if w > h { (18, 5) } else { (12, 8) };
        let border = format!("+{}+", "-".repeat(cols));
        let mut preview = vec![border.clone()];
        let num = |l| self.field(l).number();
        let columns = num("Columns").clamp(1., cols as f64);
        let left = num("Left") + num("Gutter");
        let width = w - left - num("Right");
        let (top, bottom) = (num("Top"), h - num("Bottom"));
        let gap = num("Gap");
        let step = (width + gap) / columns;
        let separator = if self.field("Column separator").checked() {
            '|'
        } else {
            ' '
        };
        for y in 0..lines {
            let mut line = "|".to_string();
            let py = h * (y as f64 + 0.5) / lines as f64;
            for x in 0..cols {
                let px = w * (x as f64 + 0.5) / cols as f64 - left;
                line.push(if py < top || py >= bottom || px < 0. || px >= width {
                    ' '
                } else if px % step >= step - gap
                    || px > 0. && (px % step) < w / cols as f64 && px >= step
                {
                    separator
                } else {
                    ':'
                });
            }
            line.push('|');
            preview.push(line)
        }
        preview.push(border);
        preview
    }

    pub fn columns(&self, width: u16) -> usize {
        if width <= 80
            || matches!(
                self.kind,
                DialogKind::ChartData | DialogKind::SignedSave | DialogKind::Equation
            )
            || self.fields.len() < 2
        {
            1
        } else {
            2
        }
    }
    pub fn render(&mut self, buf: &mut Buffer, area: Rect, s: &FrameStyles) -> Rect {
        let area = area.intersection(buf.area);
        self.hits.clear();
        self.editor.cursor = None;
        let cols = self.columns(area.width);
        let signed = self.kind == DialogKind::SignedSave;
        let preview = self.kind == DialogKind::PageSetup && area.width >= 55;
        let chips = self.kind == DialogKind::Equation;
        let mut positions = vec![];
        let mut height = 0u16;
        for fields in self.fields.chunks(cols) {
            let h = fields.iter().map(Field::height).max().unwrap();
            for _ in fields {
                positions.push((height, h))
            }
            height += h + 1;
        }
        let width = area.width.min(if cols == 2 {
            106
        } else if signed || preview {
            74
        } else {
            62
        });
        let h = area
            .height
            .min((height + 3 + u16::from(chips)).max(if preview { 13 } else { 5 }));
        self.rect = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - h) / 2,
            width,
            h,
        );
        let r = self.rect;
        let mut body = draw_elevated_card(buf, r, self.title, None, s);
        if body.height < 2 || body.width < 4 {
            self.rect = Rect::ZERO;
            return self.rect;
        }
        let mut footer = row(body, body.bottom() - 1);
        body.height -= 1;
        if signed {
            let FieldKind::ChoiceButtons(options) = &self.fields[0].kind else {
                unreachable!()
            };
            let mut area = footer;
            for (i, option) in options.iter().enumerate() {
                let width =
                    (option.width() as u16 + 3).min(area.width / (options.len() - i) as u16);
                let button = take(&mut area, width);
                paint(
                    buf,
                    button,
                    &format!("[{option}]"),
                    if self.fields[0].choice == i {
                        s.active_pill
                    } else {
                        s.pill
                    },
                );
                self.hits.push(button, DialogHit::Choice(i));
            }
            paint(
                buf,
                row(body, body.y),
                "Save an unsigned copy or overwrite the signed file?",
                s.body,
            );
            return r;
        }
        let pad = footer.width.saturating_sub(17);
        let hint = take(&mut footer, pad);
        paint(
            buf,
            hint,
            if self.editor.hangul {
                "한  F2 · Tab"
            } else {
                "F2 · Tab"
            },
            s.muted,
        );
        let cancel = take(&mut footer, 9);
        paint(buf, cancel, "[Cancel]", s.pill);
        paint(buf, footer, "[Apply]", s.active_pill);
        self.hits.push(cancel, DialogHit::Cancel);
        self.hits.push(footer, DialogHit::Apply);
        if chips {
            let mut line = take_top(&mut body);
            for (i, label) in [r"[\frac]", r"[\sqrt]", "[^]", "[_]", "[matrix]"]
                .into_iter()
                .enumerate()
            {
                let chip = take(&mut line, label.width() as u16 + 1);
                paint(buf, chip, label, s.pill);
                self.hits.push(chip, DialogHit::Chip(i))
            }
        }
        if preview {
            let w = body.width - 21;
            let form = take(&mut body, w);
            for line in self.page_preview() {
                if body.is_empty() {
                    break;
                }
                paint(buf, take_top(&mut body), &line, s.accent);
            }
            body = form;
        }
        self.max_scroll = height.saturating_sub(body.height);
        let (start, h) = positions[self.focus];
        if self.reveal {
            self.scroll = self
                .scroll
                .max((start + h).saturating_sub(body.height))
                .min(start);
        }
        self.scroll = self.scroll.min(self.max_scroll);
        let w = body.width / cols as u16;
        for (i, (top, _)) in positions.into_iter().enumerate() {
            let skip = self.scroll.saturating_sub(top);
            let height = self.fields[i].height();
            if skip >= height || top.saturating_sub(self.scroll) >= body.height {
                continue;
            }
            let x = body.x + (i % cols) as u16 * w;
            let y = body.y + top.saturating_sub(self.scroll);
            let field = Rect::new(x, y, w - 1, height - skip).intersection(body);
            self.render_field(i, field, skip, buf, s);
        }
        r
    }
    fn render_field(
        &mut self,
        i: usize,
        mut area: Rect,
        skip: u16,
        buf: &mut Buffer,
        s: &FrameStyles,
    ) {
        use DialogHit::*;
        self.fields[i].clipped_rows = skip.saturating_sub(1) as usize;
        self.editor.clipped_rows = self.fields[i].clipped_rows;
        let f = &self.fields[i];
        let focused = i == self.focus;
        let disabled = self.disabled(f.label);
        let mut head = if skip == 0 {
            take_top(&mut area)
        } else {
            Rect::ZERO
        };
        let label = if let FieldKind::Number { unit, .. } = f.kind {
            format!("{}  {unit}", f.label)
        } else {
            f.label.to_string()
        };
        paint(
            buf,
            head,
            &label,
            if disabled {
                s.muted
            } else if focused {
                s.accent
            } else {
                s.body
            },
        );
        if disabled || area.is_empty() {
            return;
        }
        if f.clearable && skip == 0 {
            let pad = head.width.saturating_sub(8);
            take(&mut head, pad);
            paint(
                buf,
                head,
                if f.clear { "[Undo]" } else { "[Clear]" },
                if f.clear { s.active_pill } else { s.pill },
            );
            self.hits.push(head, Clear(i));
        }
        if let Some(error) = &f.error {
            if skip.max(1) + area.height == f.height() {
                paint(buf, row(area, area.bottom() - 1), error, s.accent);
                area.height -= 1;
            }
        }
        if area.is_empty() {
            return;
        }
        let style = if focused { s.selected } else { s.pill };
        self.hits.push(area, Field(i));
        if f.clear {
            paint(buf, area, "(clear)", s.muted);
            return;
        }
        match &f.kind {
            FieldKind::Checkbox(value) => {
                paint(buf, area, if *value { "[x] Yes" } else { "[ ] No" }, style)
            }
            FieldKind::Select { options, selected } => {
                paint(buf, area, &format!("‹ {} ›", options[*selected]), style)
            }
            FieldKind::Grid {
                headers,
                rows,
                cur_row,
                cur_col,
            } => {
                let count = headers.len().min((area.width / 10).max(1) as usize);
                let width = area.width / count as u16;
                let left = (*cur_col + 1).saturating_sub(count);
                let top = (*cur_row + 1).saturating_sub(if self.reveal {
                    area.height as usize
                } else {
                    6
                }) + skip.saturating_sub(1) as usize;
                for (r, cells) in std::iter::once(headers)
                    .chain(rows)
                    .enumerate()
                    .skip(top)
                    .take(area.height as usize)
                {
                    let mut line = row(area, area.y + (r - top) as u16);
                    for (c, cell) in cells.iter().enumerate().skip(left).take(count) {
                        let mut rect = take(&mut line, width);
                        rect.width = rect.width.saturating_sub(1);
                        self.editor.draw(
                            buf,
                            rect,
                            cell,
                            s,
                            focused && r == *cur_row && c == *cur_col,
                            false,
                        );
                        self.hits.push(rect, Cell(r, c));
                    }
                }
            }
            _ => self.editor.draw(
                buf,
                area,
                &f.value,
                s,
                focused,
                matches!(f.kind, FieldKind::MultilineText),
            ),
        }
    }
}
fn take_top(area: &mut Rect) -> Rect {
    let line = row(*area, area.y);
    area.y += 1;
    area.height -= 1;
    line
}
