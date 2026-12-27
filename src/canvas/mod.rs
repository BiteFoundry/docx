//! WYSIWYG Sixel / Kitty / iTerm2 pixel canvas document editor (Milestone 2A + 2B).

mod authoring;
type StoryTarget = (usize, HeaderFooterKind, HeaderFooterSlot);
pub use authoring::RunPicker;
pub mod chart_render;
pub mod chrome_contract;
pub mod clipboard;
pub mod dialog;
pub mod image;
pub mod layout;
pub mod popover;
pub mod rail;
pub mod ribbon;
pub mod ruler;

pub mod math_layout;
pub mod paginate;
pub mod picker;
pub mod pixel_compositor;
pub mod pixel_icons;
pub mod pixel_popovers;
pub mod pixel_rail_ruler;
pub mod pixel_top_status;
pub mod pixel_ui;
pub mod render;
pub mod table;
pub mod undo;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::Hash;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::tui::{self, ShellMenu, OPEN_APP, PRINT};
use anyhow::Result;
use bitefoundry_docx::{
    BorderSpec, CellVAlign, CommentItem, DocEdit, DocStats, DocxDocument, DocxSnapshot,
    EditOptions, EditOutcome, HeaderFooterAction, HeaderFooterKind, HeaderFooterSlot, ListKind,
    NoteKind, PageNumberStyle, ParagraphAlign, ParagraphBorders, PropChange, ProtectionKind,
    RevisionKind, SdtKind, SdtValue, StyledRunInput, TabAlign, TabLeader, TabStop, VertAlign,
    WatermarkAction, WatermarkSpec,
};
use bitefoundry_media::{
    flush_kitty_cleanup_if_used, kitty_cleanup_sequence, PixelLayerTracker, TerminalGraphicsCaps,
    TerminalImageProtocol,
};
use bitefoundry_pixel_ui::TextShapeCache;
use bitefoundry_runtime::{sanitize_terminal_inline, watch::FileStamp};
use bitefoundry_theme::{editorial_light, SemanticStyles};
use bitefoundry_tui_chrome::{
    edit_line, is_actionable_key, printable_text_char, ContextMenuItem, ContextMenuOutcome,
    HangulComposer, SyncGuard, TerminalGuard, TerminalOptions,
};
use bitefoundry_tui_mouse::{
    ClickKind, ClickTracker, HitMap, HorizontalScrollbarGeom, HoverState, ScrollbarDrag,
    ScrollbarGeom,
};
use cosmic_text::{Action, Edit, Motion, Selection, SwashCache};
use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{buffer::Buffer, layout::Rect};
use unicode_width::UnicodeWidthStr;

use crate::index::DocIndex;
use crate::studio_collab::{self, DiskTracker, LiveStudio, Studio};
use bitefoundry_theme::{ThemePickerOutcome, ThemePickerState};
use bitefoundry_tui_chrome::{
    frame, render_confirm_modal_with_layout, terminal, ConfirmModalLayout, ConfirmSpec,
};
use bitefoundry_tui_mouse::PaneDividerDrag;
pub use chrome_contract::{CanvasLayoutRects, CanvasProjection, ToolbarMode, ZoomMode};
use chrome_contract::{ChromeHit, RailItem, RibbonCommand as Cmd, RulerUnit};
use clipboard::{RichClip, RichClipboard};
use dialog::{DialogKind, DialogOutcome, DialogResult, FormDialog};
use layout::{
    diff_to_edits, diff_to_edits_with, CanvasBlock, CanvasDoc, CanvasList, ParaBlock,
    SavedBaseline, DEFAULT_HALF_PT,
};
pub use layout::{Focus, MarkupView, RestoreDelta};
use paginate::PageLayout;
use picker::{
    filter_families, font_families, palette_matches, FilePicker, FilePickerMode, FontPicker,
    PalettePicker, StylePicker,
};
use pixel_compositor::{PixelCompositor, RegionId};
use pixel_popovers as cards;
use pixel_rail_ruler as side;
use pixel_top_status as bars;
use pixel_ui::{DrawCtx, StudioPalette};
use popover::{
    FindAction, FindBar, Popover, PopoverChoice, PopoverKind, PopoverOutcome, SelectionMiniBar,
};
use render::{CanvasLook, PageMarks, PageView, ViewportTransform};
use ribbon::{FocusContext, RibbonSnapshot, RibbonState, TriState};
use undo::{UndoSnapshot, UndoStack};

/// Canvas viewing mode: scrolling continuous sheet (`Continuous`) or physical
/// A4/Letter/section print pages (`Paginated`, toggled by `Alt+V`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ViewMode {
    Continuous,
    #[default]
    Paginated,
}

/// View & cursor state preserved across `F6` Canvas <-> Text Viewer round-trips.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasViewState {
    pub focus: Focus,
    pub cursor_path: Option<String>,
    pub caret: usize,
    pub view_mode: ViewMode,
    pub zoom_mode: ZoomMode,
    pub show_ruler: bool,
    pub ribbon_expanded: bool,
    pub drawer_width: Option<u16>,
    pub fit_page_anchor: usize,
    pub legacy_ctrl_equals_subscript: bool,
    pub scroll_x_px: i32,
    pub scroll_y_px: i32,
    pub relative_y: Option<(i32, u32)>,
    pub web_width: Option<(u16, i32)>,
    pub selection_anchor: Option<(usize, usize)>,
    pub markup: MarkupView,
    pub drawer: Option<Panel>,
    pub hangul_mode: bool,
    pub originally_signed: bool,
    /// `Alt+D` and `F8`.
    pub theme_id: String,
    pub toolbar_mode: ToolbarMode,
    pub dark_paper: bool,
    pub show_invisibles: bool,
    /// `Alt+T` in the canvas, `t` in the text editor.
    pub track_all_changes: bool,
    /// The file as last read or written, and whether it changed on disk since; carried so an
    /// `F6` round-trip does not measure the file again and lose the warning.
    pub disk_stamp: Option<FileStamp>,
    pub external_change: bool,
    pub disk: DiskTracker,
}

impl Default for CanvasViewState {
    fn default() -> Self {
        Self {
            focus: Focus::Paragraph(0),
            cursor_path: None,
            caret: 0,
            view_mode: ViewMode::default(),
            zoom_mode: ZoomMode::default(),
            show_ruler: true,
            ribbon_expanded: true,
            drawer_width: None,
            fit_page_anchor: 0,
            legacy_ctrl_equals_subscript: false,
            scroll_x_px: 0,
            scroll_y_px: 0,
            relative_y: None,
            web_width: None,
            selection_anchor: None,
            markup: MarkupView::default(),
            drawer: None,
            hangul_mode: false,
            originally_signed: false,
            theme_id: "editorial-light".into(),
            toolbar_mode: ToolbarMode::Compact,
            dark_paper: false,
            show_invisibles: false,
            track_all_changes: false,
            disk_stamp: None,
            external_change: false,
            disk: DiskTracker::default(),
        }
    }
}

/// The character formatting that `Alt+F` picked up. It holds no text and no link, so painting
/// it changes how text looks and nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatSample(StyledRunInput);

impl FormatSample {
    fn of(run: &StyledRunInput) -> Self {
        Self(StyledRunInput {
            text: String::new(),
            hyperlink: None,
            ..run.clone()
        })
    }

    /// Formats `run` as the sample; its text and its link stay its own.
    fn apply(&self, run: &mut StyledRunInput) {
        *run = StyledRunInput {
            text: std::mem::take(&mut run.text),
            hyperlink: run.hyperlink.take(),
            ..self.0.clone()
        };
    }
}

/// Launch configuration handed from the app shell into the WYSIWYG canvas editor.
#[derive(Debug, Clone)]
pub struct CanvasLaunch {
    pub path: Option<PathBuf>,
    pub author: String,
    pub caps: TerminalGraphicsCaps,
    /// Optional unsaved edits preserved when toggling `F6` Text Viewer -> Canvas.
    pub pending_edits: Vec<DocEdit>,
    /// Start in built-in 2-beolsik Hangul composition mode (`--ko`).
    pub hangul_mode: bool,
    /// Preserves unsaved semantic-edit state across `F6` Text Viewer <-> Canvas switches.
    pub dirty: bool,
    /// Optional focus, caret, view mode, zoom and scroll preserved across `F6` round-trips.
    pub view_state: Option<CanvasViewState>,
}

/// Outcome returned when the WYSIWYG canvas session yields control back to the shell.
// The variant layout is the locked shell contract; one value exists per session.
#[allow(clippy::large_enum_variant)]
pub enum CanvasExit {
    Quit,
    /// User pressed `F6` to switch to the text `DocViewer`, preserving in-memory state.
    SwitchToText {
        doc: DocxDocument,
        path: Option<PathBuf>,
        pending_edits: Vec<DocEdit>,
        dirty: bool,
        view_state: CanvasViewState,
    },
}

/// Text colours cycled by `Alt+K`: ink, navy, crimson, emerald, slate.
pub const PALETTE: [&str; 5] = ["1E293B", "1F4E79", "B91C1C", "047857", "64748B"];

/// Highlights cycled by `Alt+H`, after which the highlight goes again.
const HIGHLIGHT_CYCLE: [&str; 4] = ["yellow", "green", "cyan", "magenta"];
/// Line spacings cycled by `Alt+L`, in 240ths of a line: 1.0x, 1.15x, 1.5x, 2.0x.
const LINE_SPACINGS: [u32; 4] = [240, 276, 360, 480];
/// Cell fills cycled by `H` in the table menu, after which the fill goes again.
const SHADINGS: [&str; 4] = ["E2E8F0", "FEF9C3", "DCFCE7", "DBEAFE"];
/// Zoom levels of the print view, in percent, stepped by `Alt+=` and `Alt+-`.
const ZOOM_STOPS: [u16; 10] = [50, 67, 75, 90, 100, 110, 125, 150, 175, 200];
/// How long the terminal size stays put before the size of a cell in pixels is asked again.
const RESIZE_PROBE_DELAY: Duration = Duration::from_millis(150);

const KEYMAP: [&str; 65] = [
    "Ctrl+O        open / search files",
    "Ctrl+Shift+P  command palette (F9)",
    "Ctrl+S        save",
    "Ctrl+Shift+S  save as",
    "Ctrl+Z / Y    undo / redo",
    "Ctrl+B I U    bold italic underline",
    "Ctrl+Shift+X  strikethrough (Alt+S)",
    "Ctrl+L E R J  align / justify",
    "Ctrl+] / [    larger / smaller",
    "Alt+, / .     subscript / superscript",
    "Ctrl+=/-/0    zoom +/-/100%",
    "Ctrl+Space    clear formatting",
    "F5            font picker",
    "F7            paragraph style",
    "Alt+K         text colour",
    "Ctrl+Shift+C  text colour",
    "Alt+F         format painter",
    "Alt+H         highlight",
    "Alt+[ / ]     indent less / more",
    "Alt+L         line spacing",
    "Alt+B         paragraph box / tabs",
    "Alt+U / Alt+1 bullet / numbered list",
    "Ctrl+K        link (Ctrl+Click follows)",
    "Ctrl+Enter    page break before (Alt+P)",
    "Alt+T         table: rows, columns, cells",
    "Tab / S-Tab   next / previous table cell",
    "Alt+I         insert image",
    "Ctrl+C X V    copy cut paste",
    "Ctrl+Shift+V  paste as plain text",
    "Ctrl+A        select all",
    "Ctrl+←/→      word left / right",
    "Ctrl+←/→ (image) resize ±10%",
    "Shift+arrows  select (Ctrl: by word)",
    "Ctrl+Bksp/Del delete word",
    "Ctrl+F / H    find / replace",
    "Ctrl+Shift+G  statistics (Alt+W)",
    "Ctrl+Shift+E  track changes",
    "Alt+O         outline",
    "Alt+C         comments",
    "Alt+Shift+C   add comment",
    "Alt+R         revisions",
    "Alt+Shift+A/R accept / reject revision",
    "Alt+Shift+Y/X accept / reject all revisions",
    "Alt+M         markup: simple, all, none",
    "Alt+V         print view (pages)",
    "Alt+=/-/0     zoom +/-/100%",
    "Alt+D         dark paper",
    "F8            show invisibles",
    "Alt+G         page setup",
    "Alt+E         header / footer",
    "Click header  edit it (print view)",
    "Alt+2         watermark",
    "Alt+Q         insert equation (LaTeX)",
    "Alt+4         content controls (Tab next)",
    "Space / Enter (control) toggle, pick, edit",
    "Alt+N / S-N   footnote / notes panel",
    "Ctrl+P        export PDF",
    "Alt+Shift+P   print draft",
    "Right-click   context menu",
    "F2 / S-Space  Hangul 2-beolsik",
    "F6            text viewer",
    "F10           reload from disk",
    "F1            this help",
    "Esc           close panel",
    "Ctrl+Q        quit",
];

const TOOLBAR: ((u8, u8, u8), (u8, u8, u8)) = ((15, 23, 42), (241, 245, 249));

/// Docked left panel. Searchable pickers take over the keyboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Panel {
    Files,
    Outline,
    Comments,
    Revisions,
    Notes,
    Bookmarks,
    Fonts(FontPicker),
    Styles(StylePicker),
    Palette(PalettePicker),
    Help,
    Stats,
}

/// One-line prompt shown in the status bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prompt {
    Run(Box<RunPicker>),
    SaveAs(String),
    Quit,
    /// Size of the table to insert, as `rows x cols`.
    Table(String),
    /// One-key menu for the table that has the focus.
    TableAction,
    /// Path of the image file to insert.
    Image(String),
    /// URL or `#bookmark` the selected text links to; empty removes the link.
    Hyperlink(String),
    /// Text of a new comment on what was selected when the prompt opened.
    Comment(String),
    /// Edit the selected comment or reply by its own ID.
    EditComment {
        id: String,
        text: String,
    },
    /// Text of a reply in the thread of comment `parent_id`.
    CommentReply {
        parent_id: String,
        text: String,
    },
    /// Paper, orientation and margins, such as `a4 landscape 20mm`.
    PageSetup(String),
    /// `header <text>`, `footer page`, `header first <text>`, `footer clear`, ...
    /// Text of a new footnote or endnote at the caret.
    Footnote(String),
    Endnote(String),
    /// New text of the note picked in the notes panel.
    EditNote {
        kind: NoteKind,
        id: i32,
        text: String,
    },
    /// Path of the PDF file to export the draft to.
    ExportPdf(String),
    /// Box of the active paragraph: `box 1F4E79`, `shade F1F5F9`, `tab 120 right dot`, `clear`.
    ParagraphBox(String),
    /// Text of the watermark, then `#RRGGBB`, `horizontal` or `opaque`; empty or `clear`
    /// removes it.
    Watermark(String),
    /// LaTeX of an equation to add to the active paragraph; a leading `display ` sets it on a
    /// line of its own.
    Equation(String),
    /// New text or date of the content control `selector`.
    SdtValue {
        selector: String,
        value: String,
    },
    /// `F10` with unsaved edits: `y` drops them and reads the file again.
    ReloadConfirm,
    OpenConfirm(PathBuf),
    /// `Ctrl+S` after the file changed on disk: `o` overwrites it, `F10` reads it again.
    OverwriteExternal,
    /// Save As onto another file that exists: `y` replaces it.
    OverwriteSaveAs(PathBuf),
}

impl Prompt {
    fn field_label(&self) -> String {
        match self {
            Self::Run(p) => {
                let mut hint = p.clone();
                hint.text.clear();
                return hint.label();
            }
            Self::SaveAs(_) => "Save as",
            Self::Table(_) => "Table (rows x cols, default 2x3)",
            Self::Image(_) => "Insert image path",
            Self::Hyperlink(_) => "Link (URL or #bookmark; empty removes)",
            Self::Comment(_) => "Comment",
            Self::EditComment { .. } => "Edit comment",
            Self::CommentReply { .. } => "Reply",
            Self::PageSetup(_) => "Page setup (a4 landscape 20mm)",
            Self::Footnote(_) => "Footnote",
            Self::Endnote(_) => "Endnote",
            Self::EditNote { .. } => "Note",
            Self::ExportPdf(_) => "Export PDF to",
            Self::ParagraphBox(_) => "Box (box / shade / tab / clear)",
            Self::Watermark(_) => "Watermark (text / image / clear)",
            Self::Equation(_) => "Equation ([display] LaTeX)",
            Self::SdtValue { .. } => "Control value",
            _ => "",
        }
        .into()
    }

    /// The line of text that typing and pasting change; `None` for a one-key menu.
    fn field(&mut self) -> Option<&mut String> {
        match self {
            Self::Run(prompt) => Some(&mut prompt.text),
            Self::SaveAs(text)
            | Self::Table(text)
            | Self::Image(text)
            | Self::Hyperlink(text)
            | Self::Comment(text)
            | Self::EditComment { text, .. }
            | Self::CommentReply { text, .. }
            | Self::PageSetup(text)
            | Self::Footnote(text)
            | Self::Endnote(text)
            | Self::EditNote { text, .. }
            | Self::ExportPdf(text)
            | Self::ParagraphBox(text)
            | Self::Watermark(text)
            | Self::Equation(text)
            | Self::SdtValue { value: text, .. } => Some(text),
            Self::Quit
            | Self::TableAction
            | Self::OpenConfirm(_)
            | Self::ReloadConfirm
            | Self::OverwriteExternal
            | Self::OverwriteSaveAs(_) => None,
        }
    }
}

/// What an action changes, which decides whether an enforced `<w:documentProtection>` lets it
/// run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    /// Text: typing, deleting, pasting, splitting and joining paragraphs.
    Text,
    /// Direct formatting that is saved with the text of its paragraph.
    Format,
    /// Paragraph style, box, tabs and lists, which are saved on their own, never tracked.
    Style,
    /// Page setup, headers, notes, tables and images.
    Structure,
    Comment,
    /// Accepting and rejecting revisions.
    Review,
    Control,
}

/// What `Alt+B` changes: borders, shading and tab stops, as `CanvasDoc::set_active_para_box`
/// takes them.
type BoxChange = (
    Option<Option<ParagraphBorders>>,
    Option<Option<String>>,
    Option<Vec<TabStop>>,
);

const BOX_USAGE: &str = "Paragraph box: box [RRGGBB] · shade RRGGBB · tab MM \
                         [left|center|right|decimal] [none|dot|hyphen|underscore] · clear \
                         [borders|shade|tabs]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitRequest {
    Quit,
    SwitchToText,
}

enum CanvasTarget {
    Text(Focus, usize),
    Selection,
    Image(Focus),
    Sidebar { index: usize, jump: Option<Focus> },
    File(PathBuf, bool),
}

struct SidebarItem {
    label: String,
    /// Paragraph the canvas jumps to when the item is clicked.
    target: Option<Focus>,
}

#[derive(Default)]
struct FrameStats {
    render_ms: f32,
    encode_ms: f32,
}

/// Layout and labels from the last pixel pass, in absolute terminal cells.
#[derive(Default)]
pub struct ChromeSummary {
    pub bars: bars::TopStatusSummary,
    pub drawer: side::DrawerPaintResult,
    pub drawer_title: String,
    pub drawer_query: Option<String>,
    pub popover: Option<cards::PopoverPaintResult>,
    pub palette: Option<cards::CommandPalettePaintResult>,
    pub menu: Option<cards::ContextMenuPaintResult>,
    pub find: Option<cards::FindBarPaintResult>,
    pub cursor: Option<(u16, u16)>,
    pub toast: Option<String>,
}

/// The canvas editor without a terminal attached: events in, frames out.
pub struct CanvasApp {
    desktop_enabled: bool,
    print_files: Vec<tempfile::TempPath>,
    menu: Option<ShellMenu<CanvasTarget>>,
    scroll_drag: ScrollbarDrag,
    docx: DocxDocument,
    working_doc: Option<Arc<DocxSnapshot>>,
    baseline_arc: Option<Arc<SavedBaseline>>,
    working_epoch: u64,
    saved_epoch: u64,
    next_epoch: u64,
    saved_parent: Option<u64>,
    originally_signed: bool,
    pub path: Option<PathBuf>,
    /// Modification time and length of the file at `path` when it was last read or saved.
    disk_stamp: Option<FileStamp>,
    /// The file changed on disk since then; the status bar says so until a reload or a save.
    pub external_change: bool,
    disk: DiskTracker,
    author: String,
    caps: TerminalGraphicsCaps,
    swash: SwashCache,
    swash_scale: u32,
    ui_swash: SwashCache,
    /// Shaped fixed chrome labels; `ui_font_gen` changes with the UI font sizes.
    ui_text_cache: TextShapeCache,
    ui_font_gen: u64,
    pub doc: CanvasDoc,
    pub baseline: SavedBaseline,
    /// Index of the block that has the focus.
    pub active: usize,
    /// `(row, column, paragraph)` of the focused cell while the active block is a table.
    pub cell: (usize, usize, usize),
    /// Index of the selected image in the active paragraph.
    pub image: Option<usize>,
    /// `(block, byte offset)` where a selection of body text started, once it is extended with
    /// Shift, a drag or `Ctrl+A`; the selection runs from there to the caret.
    pub doc_anchor: Option<(usize, usize)>,
    /// Style that the next typed character gets.
    pub style: StyledRunInput,
    undo: UndoStack,
    /// The last edit was plain typing, so the next typed character joins its undo step.
    typing: bool,
    pub hangul_mode: bool,
    composer: HangulComposer,
    /// Composes the last character of the prompt or font picker text.
    prompt_composer: HangulComposer,
    /// Caret and syllable of the line a prompt types into, fresh for each prompt opened.
    prompt_editor: dialog::Editor,
    prompt_kind: Option<std::mem::Discriminant<Prompt>>,
    /// The tip about `F2` was shown once after the OS IME sent a Hangul syllable.
    ime_hint_shown: bool,
    /// Every edit of the next save is written as a tracked change.
    pub track_all_changes: bool,
    pub vt: ViewportTransform,
    pub layout: CanvasLayoutRects,
    pub view_mode: ViewMode,
    pub zoom_mode: ZoomMode,
    pub show_ruler: bool,
    pub ribbon_expanded: bool,
    pub drawer_width: Option<u16>,
    pub fit_page_anchor: usize,
    pub legacy_ctrl_equals_subscript: bool,
    pub scroll_x_px: i32,
    /// `Alt+D`: the canvas shows light ink on dark paper. Only the canvas: a PDF prints as ever.
    pub dark_paper: bool,
    /// `F8`: spaces, tabs, line breaks and paragraph ends are marked on the canvas.
    pub show_invisibles: bool,
    /// The formatting that `Alt+F` picked up, until the next click or drag paints it.
    pub format_painter: Option<FormatSample>,
    /// Section of the header or footer that was clicked to open the header and footer prompt;
    /// `None` for `Alt+E`, which sets those of the last section.
    pub editing_story: Option<StoryTarget>,
    story_highlight: Option<StoryTarget>,
    story_return: Option<(ViewMode, i32, i32, Focus, usize)>,
    story_run: usize,
    story_byte: usize,
    story_typing: bool,
    snippet: Option<RichClip>,
    hide_resolved: bool,
    revision_filter: Option<String>,
    reading: bool,
    object: Option<layout::RenderedObjectHit>,
    lock_aspect: bool,
    /// The pages of the print view; `None` until it is next shown after a change.
    paginated: Option<PageLayout>,
    /// Whether the draft differs from the file, and its live counts, as of the last change;
    /// [`Self::touch`] forgets both.
    dirty_cache: Cell<Option<bool>>,
    stats_cache: Cell<Option<DocStats>>,
    pub panel: Option<Panel>,
    // The centered palette temporarily owns input without displacing a docked panel.
    palette_backdrop: Option<Panel>,
    file_picker: Option<FilePicker>,
    index: Option<DocIndex>,
    /// First row shown of a panel that has no picked row, which the wheel and `PageUp` and
    /// `PageDown` move.
    sidebar_scroll: usize,
    pub prompt: Option<Prompt>,
    quit_after_save: bool,
    pub families: Vec<String>,
    /// Revision and comment picked in their panels.
    rev_selected: usize,
    comment_selected: usize,
    note_selected: usize,
    /// The content control that has the keyboard instead of the text, as an index into
    /// `docx.sdts()`: `Alt+4` gives it, `Esc` or a click takes it back.
    sdt: Option<usize>,
    /// Path of the paragraph, and character in it, where the open note prompt adds its note.
    note_anchor: (String, usize),
    /// Start path, start, end path and end of the text that the open comment prompt is about.
    comment_anchor: (String, Option<usize>, Option<String>, Option<usize>),
    clipboard: RichClipboard,
    osc52: Option<String>,
    pub status: String,
    pixels: PixelCompositor,
    summary: ChromeSummary,
    /// What the top bar in `pixels` was drawn from, and where it can be clicked.
    top_drawn: (String, Vec<(Rect, ChromeHit)>),
    pub toolbar_mode: ToolbarMode,
    theme_entry_dark: bool,
    zoom_drag: Option<Rect>,
    force_full: bool,
    tracker: PixelLayerTracker,
    stats: FrameStats,
    clicks: ClickTracker,
    hover: HoverState,
    pub hits: HitMap<ChromeHit>,
    pub ribbon: RibbonState,
    pub ruler_unit: RulerUnit,
    pub active_tab_align: TabAlign,
    pub ruler_hits: Option<ruler::RulerHits>,
    divider: PaneDividerDrag,
    bookmark_selected: usize,
    pub theme: SemanticStyles,
    pub theme_id: String,
    theme_picker: Option<ThemePickerState>,
    theme_rect: Rect,
    /// The filter row of the theme picker, which a click starts typing into.
    theme_filter_rect: Rect,
    pub popover: Option<Popover>,
    pub form_dialog: Option<FormDialog>,
    dialog_command: Cmd,
    mini_bar: SelectionMiniBar,
    show_mini_bar: bool,
    mini_rect: Rect,
    pub find_bar: Option<FindBar>,
    find_focused: bool,
    bookmark_focused: bool,
    copy_toast: bool,
    /// Said while the status line has nothing else to say: the text no font has a glyph for.
    glyph_banner: Option<String>,
    /// The notice of a changed file has taken the place of `glyph_banner`.
    banner_hidden: bool,
    path_numbers: RefCell<authoring::PathNumbers>,
    last_text_color: Option<String>,
    focus_restore: Option<(bool, bool)>,
    find_rect: Rect,
    confirm_modal: Option<ConfirmModalLayout>,
    last_overlay_rects: Vec<Rect>,
    overlay_dirty: bool,
    anchor: Rect,
    chrome_dirty: bool,
    doc_dirty: bool,
    paint_count: u64,
    chrome: Buffer,

    direct: Option<(DirectDrag, [f64; 2])>,
    pointer_event: Option<MouseEvent>,
    /// When the size of a cell in pixels is asked again, once a run of resizes has settled.
    resize_probe_due: Option<Instant>,
    table_hover: Option<Affordance>,
    cells: Option<CellRange>,
    gridlines: bool,
    dragging: bool,
    strip_drag: bool,
    pub exit: Option<ExitRequest>,
}

fn trim_swash(cache: &mut SwashCache, rgba_bytes: usize) {
    let bytes: usize = cache
        .image_cache
        .values()
        .flatten()
        .map(|image| image.data.len())
        .sum();
    if bytes > rgba_bytes {
        *cache = SwashCache::new();
    }
}

/// Composites `draw` over `area`, after dimming the whole screen with `scrim` when given. False
/// when the compositor skipped the card, as one over its RGBA limit.
fn paint_overlay(
    px: &mut PixelCompositor,
    protocol: TerminalImageProtocol,
    area: Rect,
    scrim: Option<pixel_ui::Rgba>,
    draw: impl FnOnce(pixel_ui::PixelSurface<'_>),
) -> bool {
    let mut bands = Vec::new();
    if protocol == TerminalImageProtocol::Sixel {
        for id in RegionId::ALL {
            let r = px.region(id);
            let clip = area.intersection(r.rect);
            if clip.is_empty() || clip.bottom() != r.rect.bottom() {
                continue;
            }
            let (cw, ch) = (i32::from(r.cell.0), i32::from(r.cell.1));
            let y = (i32::from(r.rect.y) - i32::from(area.y)) * ch;
            let safe = y + r.safe_height(protocol) as i32;
            let end = y + i32::from(r.rect.height) * ch;
            if safe < end {
                let x = i32::from(clip.x - area.x) * cw;
                bands.push((x, x + i32::from(clip.width) * cw, safe, end));
            }
        }
    }
    let draw = |mut surface: pixel_ui::PixelSurface<'_>| {
        surface.set_tail_bands(bands);
        draw(surface);
    };
    match scrim {
        Some(scrim) => px.composite_overlay_scrim(area, scrim, draw),
        None => px.composite_overlay(area, draw),
    }
}

fn viewport(
    term: (u16, u16),
    caps: TerminalGraphicsCaps,
    rect: Rect,
    scroll: i32,
    web_width: Option<(u16, i32)>,
) -> ViewportTransform {
    let mut vt = ViewportTransform::from_rect(term, caps.cell_px, rect, scroll);
    if caps.protocol == TerminalImageProtocol::Sixel {
        vt.paint_h =
            bitefoundry_media::compute_sixel_safe_pixel_height(vt.canvas_rows, vt.cell_h as u16)
                as i32;
    }
    // Continuous layout depends on column count. DPI changes only move the paper.
    if let Some((_, width)) = web_width.filter(|&(cols, _)| cols == vt.canvas_cols) {
        let pad = 44.min(width / 8);
        vt.paper_w = width;
        vt.paper_x = ((vt.px_w as i32 - width) / 2).max(0);
        vt.text_x = vt.paper_x + pad;
        vt.text_w = (width - 2 * pad) as f32;
    }
    vt
}

impl CanvasApp {
    pub fn new(docx: DocxDocument, launch: CanvasLaunch, term: (u16, u16)) -> Self {
        Self::replacing(None, docx, launch, term)
    }

    /// As [`Self::new`] in place of `old`, whose fonts, glyphs and shaped text it takes over.
    fn replacing(
        mut old: Option<&mut Self>,
        docx: DocxDocument,
        launch: CanvasLaunch,
        term: (u16, u16),
    ) -> Self {
        let vs = launch.view_state.as_ref();
        let layout = CanvasLayoutRects::compute_pixel(
            term.0,
            term.1,
            vs.is_none_or(|v| v.ribbon_expanded),
            vs.is_none_or(|v| v.show_ruler),
            vs.is_some_and(|v| v.drawer.is_some()),
            vs.and_then(|v| v.drawer_width),
        );
        let width = vs.and_then(|v| v.web_width);
        let vt = viewport(term, launch.caps, layout.doc, 0, width);
        let pages = old.as_mut().and_then(|old| old.paginated.take());
        let mut shaped = match (&old, pages) {
            (Some(old), Some(pages)) => pages.plain_paras(&old.doc.blocks),
            _ => HashMap::new(),
        };
        let (mut doc, baseline, taken) = match &mut old {
            // The pages below are laid out with the markup of the new view.
            Some(old) => {
                let markup = vs.map(|v| v.markup).unwrap_or_default();
                CanvasDoc::replacing(&mut old.doc, &docx, vt.text_w, markup)
            }
            None => {
                let fonts = layout::shared_font_system();
                let (doc, baseline) = CanvasDoc::from_docx(fonts, &docx, vt.text_w);
                (doc, baseline, Vec::new())
            }
        };
        // The edits of a tracked session count the deletions they leave in the file.
        let track = vs.is_some_and(|v| v.track_all_changes)
            || docx
                .protection()
                .is_some_and(|p| p.enforced && matches!(p.kind, ProtectionKind::TrackedChanges));
        if !launch.pending_edits.is_empty() {
            doc.apply_edits_with(&launch.pending_edits, track);
        }
        let (families, swash, swash_scale) = match old {
            Some(old) => (
                std::mem::take(&mut old.families),
                std::mem::replace(&mut old.swash, SwashCache::new()),
                old.swash_scale,
            ),
            None => (font_families(doc.fonts.db()), SwashCache::new(), 0),
        };
        let active = (0..doc.blocks.len())
            .find(|&i| doc.para(i).is_some())
            .unwrap_or(0);
        let originally_signed = docx.outline().digitally_signed;
        let (disk_stamp, external_change) = match &launch.view_state {
            Some(vs) if vs.disk_stamp.is_some() || vs.external_change => {
                (vs.disk_stamp, vs.external_change)
            }
            _ => (launch.path.as_deref().and_then(FileStamp::capture), false),
        };
        let carried = launch.view_state.as_ref().map(|vs| &vs.disk);
        let unsaved = launch.dirty || !launch.pending_edits.is_empty();
        let disk = DiskTracker::carried(carried, launch.path.as_deref(), &docx, unsaved);
        let mut app = Self {
            desktop_enabled: false,
            print_files: Vec::new(),
            menu: None,
            scroll_drag: ScrollbarDrag::new(),
            docx,
            working_doc: None,
            baseline_arc: None,
            working_epoch: u64::from(launch.dirty),
            saved_epoch: 0,
            next_epoch: u64::from(launch.dirty) + 1,
            saved_parent: None,
            originally_signed,
            disk_stamp,
            external_change,
            disk,
            path: launch.path,
            author: launch.author,
            caps: launch.caps,
            swash,
            swash_scale,
            ui_swash: SwashCache::new(),
            ui_text_cache: TextShapeCache::new(),
            ui_font_gen: 0,
            doc,
            baseline,
            active,
            cell: (0, 0, 0),
            image: None,
            doc_anchor: None,
            style: StyledRunInput::default(),
            undo: UndoStack::default(),
            typing: false,
            hangul_mode: launch.hangul_mode,
            composer: HangulComposer::default(),
            prompt_composer: HangulComposer::default(),
            prompt_editor: fresh_prompt_editor(),
            prompt_kind: None,
            ime_hint_shown: false,
            track_all_changes: false,
            vt,
            view_mode: ViewMode::default(),
            zoom_mode: ZoomMode::default(),
            show_ruler: true,
            ribbon_expanded: true,
            drawer_width: None,
            fit_page_anchor: 0,
            legacy_ctrl_equals_subscript: false,
            scroll_x_px: 0,
            dark_paper: false,
            show_invisibles: false,
            format_painter: None,
            editing_story: None,
            story_highlight: None,
            story_return: None,
            story_run: 0,
            story_byte: 0,
            story_typing: false,
            snippet: None,
            hide_resolved: false,
            revision_filter: None,
            reading: false,
            object: None,
            lock_aspect: true,
            paginated: None,
            dirty_cache: Cell::new(None),
            stats_cache: Cell::new(None),
            panel: None,
            palette_backdrop: None,
            file_picker: None,
            index: None,
            sidebar_scroll: 0,
            prompt: None,
            quit_after_save: false,
            families,
            rev_selected: 0,
            comment_selected: 0,
            note_selected: 0,
            sdt: None,
            note_anchor: Default::default(),
            comment_anchor: Default::default(),
            clipboard: RichClipboard::new_headless(),
            osc52: None,
            status: "F1 help".to_string(),
            pixels: PixelCompositor::default(),
            summary: ChromeSummary::default(),
            top_drawn: Default::default(),
            toolbar_mode: ToolbarMode::Compact,
            theme_entry_dark: false,
            zoom_drag: None,
            force_full: true,
            tracker: PixelLayerTracker::new(),
            stats: FrameStats::default(),
            clicks: ClickTracker::default(),
            hover: HoverState::default(),
            hits: HitMap::default(),
            ribbon: RibbonState::default(),
            ruler_unit: chrome_contract::RulerUnit::Cm,
            active_tab_align: TabAlign::Left,
            ruler_hits: None,
            divider: PaneDividerDrag::new(),
            bookmark_selected: 0,
            theme: Self::modal_theme("editorial-light", editorial_light()),
            theme_id: "editorial-light".into(),
            theme_picker: None,
            theme_rect: Rect::ZERO,
            theme_filter_rect: Rect::ZERO,
            popover: None,
            form_dialog: None,
            dialog_command: Cmd::Properties,
            mini_bar: SelectionMiniBar::default(),
            show_mini_bar: true,
            mini_rect: Rect::ZERO,
            find_bar: None,
            find_focused: false,
            bookmark_focused: false,
            copy_toast: false,
            glyph_banner: None,
            banner_hidden: external_change,
            path_numbers: RefCell::default(),
            last_text_color: None,
            focus_restore: None,
            find_rect: Rect::ZERO,
            confirm_modal: None,
            last_overlay_rects: vec![],
            overlay_dirty: true,
            anchor: Rect::ZERO,
            chrome_dirty: true,
            doc_dirty: true,
            paint_count: 0,
            chrome: Buffer::empty(Rect::ZERO),

            layout,
            direct: None,
            pointer_event: None,
            resize_probe_due: None,
            table_hover: None,
            cells: None,
            gridlines: false,
            dragging: false,
            strip_drag: false,
            exit: None,
        };
        if !taken.is_empty() && !shaped.is_empty() {
            let ready = taken.iter();
            let ready = ready.filter_map(|(now, was)| Some((*now, shaped.remove(was)?)));
            app.paginate(ready.collect());
        }
        if let Some(vs) = launch.view_state {
            app.toolbar_mode = vs.toolbar_mode;
            app.apply_theme(vs.theme_id, Some(vs.dark_paper));
            app.view_mode = vs.view_mode;
            app.zoom_mode = vs.zoom_mode;
            app.legacy_ctrl_equals_subscript = vs.legacy_ctrl_equals_subscript;
            app.drawer_width = vs.drawer_width;
            app.show_ruler = vs.show_ruler;
            app.ribbon_expanded = vs.ribbon_expanded;
            app.ribbon.set_pinned(vs.ribbon_expanded);
            app.fit_page_anchor = vs.fit_page_anchor;
            app.originally_signed |= vs.originally_signed;
            app.hangul_mode = vs.hangul_mode;
            if app.doc.markup != vs.markup {
                app.doc.set_markup(vs.markup);
                app.paginated = None;
            }
            app.panel = vs.drawer;
            if app.panel == Some(Panel::Files) {
                app.set_panel(Some(Panel::Files));
            }
            app.relayout(term);
            app.scroll_x_px = vs.scroll_x_px.max(0);
            app.show_invisibles = vs.show_invisibles;
            app.place(vs.focus);
            app.clamp_focus();
            if let Some((block, offset)) = vs.selection_anchor.filter(|_| app.focus() == vs.focus) {
                if block != app.active {
                    app.doc_anchor = Some((block, offset));
                }
                app.reselect(vs.caret, Some((offset, vs.caret)));
            } else if let Some(p) = app.para_mut() {
                p.set_caret(vs.caret);
            }
            app.vt.scroll_y_px = vs.scroll_y_px.max(0);
            app.clamp_scroll();
            if let Some(target) = vs
                .cursor_path
                .as_deref()
                .filter(|&path| path != app.live_path(app.focus()))
                .and_then(|path| app.focus_of_orig_path_or_outer_cell(path))
            {
                app.jump_to_focus(target);
            }
            if vs
                .relative_y
                .is_some_and(|(_, height)| height != app.vt.px_h)
                || app.focus() != vs.focus
            {
                if app.zoom_mode == ZoomMode::FitPage {
                    app.center_sheet();
                } else {
                    app.restore_y(vs.relative_y);
                }
            }
        } else {
            app.ensure_paginated();
            if CanvasProjection::density(app.cell_px()) * app.projection().doc_size[0] + 32.
                > f64::from(app.vt.px_w)
            {
                app.zoom_mode = ZoomMode::FitWidth;
            }
            app.scroll_to_caret();
        }
        if let Some(error) = &app.doc.table_format_error {
            app.status = format!("Table formatting unavailable: {error}");
        }
        app.sync_style();
        app.track_all_changes = track;
        app.check_glyphs();
        app
    }

    /// Looks for text without a font, once for each opening and save.
    fn check_glyphs(&mut self) {
        self.ensure_paginated();
        let doc = &mut self.doc;
        let missing = match &self.paginated {
            Some(pages) => {
                crate::fonts::missing_glyphs(&mut doc.fonts, pages, &doc.blocks, &pages.pages).pop()
            }
            None => crate::fonts::missing_in_blocks(&mut doc.fonts, &doc.blocks),
        };
        self.glyph_banner = missing.map(|m| format!("{m} · start docx with --font-dir <DIR>"));
        self.banner_hidden = self.external_change;
        self.relayout((self.vt.term_w, self.vt.term_h));
    }

    /// The notice of the row under the bars. A file that changed on disk goes first.
    fn banner(&self) -> Option<&str> {
        let glyphs = self.glyph_banner.as_deref();
        glyphs.filter(|_| !self.banner_hidden)
    }

    /// Gives the banner row up to the notice of a changed file, or takes it back; `true` when it
    /// did. The row moves the page and so ends a drag: an action under way goes first.
    fn follow_banner(&mut self) -> bool {
        if self.banner_hidden == self.external_change || self.has_active_interaction() {
            return false;
        }
        self.banner_hidden = self.external_change;
        self.relayout((self.vt.term_w, self.vt.term_h));
        true
    }

    // ---- document protection ------------------------------------------------------------------

    /// Kind, toolbar badge and `w:edit` name of the protection the document enforces; `None`
    /// for a document that is free to edit.
    fn lock(&self) -> Option<(ProtectionKind, &'static str, &'static str)> {
        let p = self.docx.protection().filter(|p| p.enforced)?;
        let (badge, name) = match p.kind {
            ProtectionKind::ReadOnly => ("LOCK:RO", "readOnly"),
            ProtectionKind::Comments => ("LOCK:CMT", "comments"),
            ProtectionKind::TrackedChanges => ("LOCK:TRK", "trackedChanges"),
            ProtectionKind::Forms => ("LOCK:FORM", "forms"),
            ProtectionKind::None if p.formatting => ("LOCK:FMT", "formatting"),
            ProtectionKind::None => return None,
        };
        Some((p.kind, badge, name))
    }

    /// Whether the protection of the document refuses `change`. Every action asks before it
    /// touches the draft; when refused the status says why and nothing changes.
    fn locked(&mut self, change: Change) -> bool {
        if let Some(reason) = self.refusal(change) {
            self.status = reason;
            true
        } else {
            false
        }
    }
    fn refusal(&self, change: Change) -> Option<String> {
        if self.reading {
            return Some("Exit Read Mode to edit".into());
        }
        let (kind, _, name) = self.lock()?;
        let path = String::new();
        let probe = match change {
            Change::Text => DocEdit::DeleteParagraph { path },
            Change::Format => DocEdit::SetParagraphStyle {
                path,
                style_id: String::new(),
            },
            Change::Style => DocEdit::SetDocDefaults {
                font: None,
                east_asia_font: None,
                font_size_half_pt: None,
                color: None,
                align: None,
                spacing: None,
            },
            Change::Structure | Change::Review => DocEdit::AcceptAllRevisions,
            Change::Comment => DocEdit::DeleteComment { id: path },
            Change::Control => DocEdit::SetSdtValue {
                selector: path,
                value: SdtValue::Text(String::new()),
            },
        };
        let refused = bitefoundry_docx::protection::check_edits_allowed(
            self.docx.protection(),
            &[probe],
            &self.edit_options(),
        )
        .is_err();
        let what = match kind {
            ProtectionKind::TrackedChanges => "untracked changes",
            ProtectionKind::None => "formatting",
            _ => "editing",
        };
        refused.then(|| format!("Protected document ({name}): {what} blocked"))
    }
    fn edit_active(&mut self, change: impl FnOnce(&mut CanvasDoc) -> bool) -> bool {
        self.end_composition();
        let before = self.snapshot();
        self.doc.active = self.focus();
        if !change(&mut self.doc) {
            return false;
        }
        self.undo.record(before);
        self.typing = false;
        self.touch();
        self.sync_style();
        self.scroll_to_caret();
        true
    }

    fn view_state(&self) -> CanvasViewState {
        CanvasViewState {
            focus: self.focus(),
            cursor_path: (self.focus() != Focus::Paragraph(0))
                .then(|| self.live_path(self.focus())),
            caret: self.caret(),
            view_mode: self.view_mode,
            zoom_mode: self.zoom_mode,
            show_ruler: self.show_ruler,
            ribbon_expanded: self.ribbon_expanded,
            drawer_width: self.drawer_width,
            hangul_mode: self.hangul_mode,
            legacy_ctrl_equals_subscript: self.legacy_ctrl_equals_subscript,
            drawer: self
                .panel
                .clone()
                .filter(|p| !matches!(p, Panel::Palette(_))),
            toolbar_mode: self.toolbar_mode,
            theme_id: self.theme_id.clone(),
            markup: self.doc.markup,
            fit_page_anchor: self.fit_page_anchor,
            originally_signed: self.originally_signed,
            web_width: (self.view_mode == ViewMode::Continuous)
                .then_some((self.vt.canvas_cols, self.vt.paper_w)),
            selection_anchor: self
                .doc_anchor
                .or_else(|| self.para()?.selection().map(|_| self.anchor_here())),
            relative_y: if self.vt.scroll_y_px == 0
                && self.caret() == 0
                && self.focus() == Focus::Paragraph(0)
            {
                None
            } else {
                self.relative_y()
            },
            scroll_x_px: self.scroll_x_px,
            scroll_y_px: self.vt.scroll_y_px,
            dark_paper: self.dark_paper,
            show_invisibles: self.show_invisibles,
            track_all_changes: self.track_all_changes,
            disk_stamp: self.disk_stamp,
            external_change: self.external_change,
            disk: self.disk.clone(),
        }
    }

    /// Hands the session back to the shell once [`Self::exit`] is set.
    pub fn into_exit(self) -> CanvasExit {
        match self.exit {
            Some(ExitRequest::SwitchToText) => {
                // The text viewer applies them as a save does, tracked when the session tracks.
                let view_state = self.view_state();
                let track = view_state.track_all_changes;
                let pending_edits = diff_to_edits_with(&self.baseline, &self.doc, track);
                let dirty = !pending_edits.is_empty() || self.working_epoch != self.saved_epoch;
                CanvasExit::SwitchToText {
                    doc: self.docx,
                    path: self.path,
                    dirty,
                    pending_edits,
                    view_state,
                }
            }
            _ => CanvasExit::Quit,
        }
    }

    /// Copies to and pastes from the clipboard of the OS; without this call both stay in the
    /// session.
    pub fn enable_os_clipboard(&mut self) {
        self.clipboard = RichClipboard::new();
    }

    pub fn set_clipboard(&mut self, clipboard: RichClipboard) {
        self.clipboard = clipboard;
    }

    pub fn docx(&self) -> &DocxDocument {
        &self.docx
    }

    pub fn dirty(&self) -> bool {
        let fresh = || {
            self.working_epoch != self.saved_epoch
                || self.para_edited()
                || !diff_to_edits(&self.baseline, &self.doc).is_empty()
        };
        let dirty = self.dirty_cache.get().unwrap_or_else(fresh);
        debug_assert_eq!(dirty, fresh(), "a change left the dirty flag stale");
        self.dirty_cache.set(Some(dirty));
        dirty
    }

    /// The live counts of the draft.
    fn doc_stats(&self) -> DocStats {
        let stats = self.stats_cache.get().unwrap_or_else(|| self.doc.stats());
        debug_assert_eq!(stats, self.doc.stats(), "a change left the counts stale");
        self.stats_cache.set(Some(stats));
        stats
    }

    /// The draft or the file under it is about to change or just did: the pages of the print
    /// view, the dirty flag and the counts are worked out again when next asked for.
    fn touch(&mut self) {
        self.doc_dirty = true;
        self.paginated = None;
        self.dirty_cache.set(None);
        self.stats_cache.set(None);
    }

    /// As [`Self::touch`], keeping `self.paginated` until [`Self::finish_para_text_edit`] checks
    /// whether the edited paragraph stayed the same height and line count.
    fn touch_text(&mut self) {
        self.doc_dirty = true;
        self.dirty_cache.set(None);
        self.stats_cache.set(None);
    }

    /// Re-shapes `focus` in place inside `self.paginated` when it stayed a single unchanged-height
    /// body or cell paragraph; drops `self.paginated` otherwise so the next print frame
    /// re-paginates.
    fn finish_para_text_edit(&mut self, focus: Focus) {
        let Some(layout) = self.paginated.as_mut() else {
            return;
        };
        let (fonts, markup) = (&mut self.doc.fonts, self.doc.markup);
        let kept = match (focus, self.doc.blocks.get(focus.block())) {
            (Focus::Paragraph(idx), Some(CanvasBlock::Paragraph(p))) => {
                layout.try_update_para(fonts, idx, p, markup)
            }
            (
                Focus::Cell {
                    block,
                    row,
                    col,
                    para,
                },
                Some(CanvasBlock::Table(t)),
            ) => layout.try_update_cell(fonts, block, t, (row, col, para), markup),
            _ => false,
        };
        if !kept {
            self.paginated = None;
        }
    }

    /// What the keyboard acts on: the active paragraph, the focused cell of the active table,
    /// or the selected image of the active paragraph.
    pub fn focus(&self) -> Focus {
        let block = self.active;
        match (self.doc.table(block), self.image) {
            (Some(t), _)
                if t.rows
                    .get(self.cell.0)
                    .and_then(|r| r.cells.get(self.cell.1))
                    .is_some() =>
            {
                Focus::Cell {
                    block,
                    row: self.cell.0,
                    col: self.cell.1,
                    para: self.cell.2,
                }
            }
            (None, Some(image_idx)) => Focus::Image { block, image_idx },
            _ => Focus::Paragraph(block),
        }
    }

    fn place(&mut self, to: Focus) {
        self.object = None;
        self.active = to.block();
        self.cell = match to {
            Focus::Cell { row, col, para, .. } => (row, col, para),
            _ => (0, 0, 0),
        };
        self.image = match to {
            Focus::Image { image_idx, .. } => Some(image_idx),
            _ => None,
        };
    }

    /// Brings the focus back inside the document after blocks, rows, columns or images went.
    fn clamp_focus(&mut self) {
        self.active = self.active.min(self.doc.blocks.len().saturating_sub(1));
        if let Some(table) = self.doc.table(self.active) {
            let row = self.cell.0.min(table.rows.len().saturating_sub(1));
            let Some(row) = table
                .rows
                .iter()
                .enumerate()
                .filter(|(_, r)| !r.cells.is_empty())
                .min_by_key(|(i, _)| i.abs_diff(row))
                .map(|(i, _)| i)
            else {
                return;
            };
            let cells = table.rows.get(row).map_or(0, |r| r.cells.len());
            let (row, col) = table.master(row, self.cell.1.min(cells.saturating_sub(1)));
            let paras = table.rows.get(row).and_then(|r| r.cells.get(col));
            let paras = paras.map_or(0, |cell| cell.paras.len());
            self.cell = (row, col, self.cell.2.min(paras.saturating_sub(1)));
        }
        let images = self.doc.para(self.active).map_or(0, |p| p.images.len());
        self.image = self.image.filter(|&idx| idx < images);
    }

    /// The paragraph being edited: a body paragraph or the focused paragraph of a cell.
    fn para(&self) -> Option<&ParaBlock> {
        self.doc.para_at(self.focus())
    }

    fn para_mut(&mut self) -> Option<&mut ParaBlock> {
        let at = self.focus();
        self.doc.para_at_mut(at)
    }

    pub fn caret(&self) -> usize {
        self.para().map_or(0, ParaBlock::caret)
    }

    /// Terminal cell under the caret, where the hardware cursor goes so the OS IME composes
    /// there; `None` while the caret is scrolled out of view.
    pub fn caret_cell(&self) -> Option<(u16, u16)> {
        let [x, y] = self.caret_center()?;
        if y >= f64::from(self.vt.paint_h) {
            return None;
        }
        self.vt.canvas_to_cell(x, y)
    }

    fn caret_center(&self) -> Option<[f64; 2]> {
        let (point, height) = self.caret_logical()?;
        Some(self.projection().screen([point[0], point[1] + height / 2.]))
    }

    // Keep the source viewport height so an unchanged F6 round-trip can
    // restore the original pixel scroll without any rounding.
    fn relative_y(&self) -> Option<(i32, u32)> {
        self.caret_center()
            .map(|p| (p[1].round() as i32, self.vt.px_h.max(1)))
    }
    fn restore_y(&mut self, relative: Option<(i32, u32)>) {
        if let (Some((value, height)), Some([_, y])) = (relative, self.caret_center()) {
            self.vt.scroll_y_px +=
                (y - f64::from(value) * f64::from(self.vt.px_h) / f64::from(height)).round() as i32;
            self.clamp_scroll();
        }
    }

    fn caret_logical(&self) -> Option<([f64; 2], f64)> {
        if self.editing_story.is_some() {
            return self.story_caret();
        }
        if self.view_mode == ViewMode::Paginated {
            let layout = self.paginated.as_ref()?;
            let caret = layout.caret_in_pages(self.focus(), self.caret(), &self.doc.blocks)?;
            let sheet = &layout.pages[caret.page_index];
            let centred = (layout.max_page_w_px - sheet.width_px) / 2;
            return Some((
                [(centred + caret.sheet_x_px).into(), caret.doc_y_px.into()],
                caret.height_px.into(),
            ));
        }
        let p = self.para()?;
        let (x, y, h) = p.caret_rect();
        Some((self.vt.web_point(p.x_left + x, p.y_top + y), h.into()))
    }

    fn modal(&self) -> bool {
        self.menu.is_some()
            || self.prompt.is_some()
            || self.picker_open()
            || self.form_dialog.is_some()
            || self.theme_picker.is_some()
            || self.popover.is_some()
    }

    fn picker_open(&self) -> bool {
        matches!(
            self.panel,
            Some(Panel::Files | Panel::Fonts(_) | Panel::Styles(_) | Panel::Palette(_))
        )
    }

    // ---- undo -------------------------------------------------------------------------------

    fn snapshot(&mut self) -> UndoSnapshot {
        self.working_doc
            .get_or_insert_with(|| Arc::new(self.docx.snapshot()));
        self.baseline_arc
            .get_or_insert_with(|| Arc::new(self.baseline.clone()));
        UndoSnapshot {
            blocks: self.doc.snapshot(),
            caret: (
                self.para().map_or(layout::BlockId(0), |p| p.id),
                self.caret(),
            ),
            working_doc: self.working_doc.clone(),
            working_epoch: self.working_epoch,
            baseline: self.baseline_arc.clone(),
        }
    }

    /// Records an undo step before an edit. Consecutive typing shares one step.
    fn begin_edit(&mut self, typing: bool) {
        self.begin_text_edit(typing);
        self.paginated = None;
    }

    /// As [`Self::begin_edit`], deferring `paginated` invalidation to [`Self::finish_para_text_edit`].
    fn begin_text_edit(&mut self, typing: bool) {
        if !(typing && self.typing) {
            let before = self.snapshot();
            self.undo.record(before);
        }
        if self.doc.markup == MarkupView::Original {
            self.doc.set_markup(MarkupView::Simple);
            self.paginated = None;
            self.status = "Markup: Simple (switched for editing)".into();
        }
        self.typing = typing;
        self.image = None;
        self.touch_text();
    }

    /// Flushes any pending canvas diff together with one semantic `DocEdit` (comment, revision
    /// accept/reject, table style/merge/split, ...) into a validated in-memory `DocxDocument`
    /// transaction. On failure nothing changes; on success it records one undoable epoch step.
    pub fn apply_semantic_edit(&mut self, edit: DocEdit) -> Result<EditOutcome, String> {
        self.apply_edits_with_options(&[edit], self.edit_options())
    }

    fn edit_options(&self) -> EditOptions {
        EditOptions {
            author: self.author.clone(),
            timestamp_utc: None,
            strip_signatures: true,
            force_unprotect: false,
            track_all_changes: self.track_all_changes,
        }
    }

    pub fn apply_edits_with_options(
        &mut self,
        batch: &[DocEdit],
        opts: EditOptions,
    ) -> Result<EditOutcome, String> {
        self.end_composition();
        self.story_typing &= matches!(batch, [DocEdit::EditHeaderFooter { .. }]);
        if self.reading {
            return Err("Exit Read Mode to edit".into());
        }
        let prev_image = self.image.filter(|_| {
            matches!(
                batch,
                [DocEdit::ResizeImage { .. } | DocEdit::ReplaceImage { .. }]
                    | [DocEdit::ReplaceImage { .. }, DocEdit::ResizeImage { .. }]
            )
        });
        let mut edits = diff_to_edits_with(&self.baseline, &self.doc, self.track_all_changes);
        let body_saved = edits.is_empty();
        edits.extend_from_slice(batch);
        if !opts.force_unprotect {
            bitefoundry_docx::protection::check_edits_allowed(
                self.docx.protection(),
                &edits,
                &opts,
            )
            .map_err(|e| e.to_string())?;
        }
        let (new_docx, outcome, hf_only) = self
            .docx
            .apply_edits_in_memory_detail(&edits, &opts)
            .map_err(|err| err.to_string())?;
        // Edits that changed only header and footer parts leave the body the canvas holds.
        // Stripping a signature reloads the whole package, so it never takes this path.
        let stories_only = hf_only && body_saved && !outcome.signature_stripped;
        self.commit_draft(new_docx, prev_image, stories_only);
        Ok(outcome)
    }

    /// Makes `new_docx` the draft. With `stories_only` its body is the one the canvas
    /// holds, which then keeps its blocks and baseline.
    fn commit_draft(
        &mut self,
        new_docx: DocxDocument,
        prev_image: Option<usize>,
        stories_only: bool,
    ) {
        if !self.story_typing {
            let before = self.snapshot();
            self.undo.record(before);
        }

        let scalar = self.at_char(self.focus(), self.caret());
        if stories_only {
            self.doc.sync_stories(&new_docx);
        } else {
            let physical = self.track_all_changes.then(|| self.live_path(self.focus()));
            let (baseline, kept) = self.doc.rebase(&new_docx);
            if !kept {
                if let Some(at) = physical
                    .as_deref()
                    .and_then(|path| self.focus_of_orig_path(path))
                {
                    self.place(at);
                }
            }
            self.baseline = baseline;
            self.baseline_arc = Some(Arc::new(self.baseline.clone()));
        }
        self.cells = None;
        self.table_hover = None;
        self.object = None;
        self.docx = new_docx;
        self.working_doc = Some(Arc::new(self.docx.snapshot()));
        self.advance_epoch();
        self.touch();
        self.typing = false;
        self.doc_anchor = None;
        self.image = prev_image;
        self.clamp_focus();
        self.clamp_review();
        self.place_scalar(scalar);
        self.after_move();
    }

    fn advance_epoch(&mut self) {
        self.working_epoch = self.next_epoch;
        self.next_epoch += 1;
    }

    fn place_scalar(&mut self, scalar: usize) {
        if let Some(p) = self.para_mut() {
            // A refreshed field may replace ASCII cache text with multibyte text.
            let text = p.text();
            let caret = text
                .char_indices()
                .nth(scalar)
                .map_or(text.len(), |(i, _)| i);
            p.set_caret(caret);
        }
    }

    /// Keeps the picked revision and comment inside their lists.
    fn clamp_review(&mut self) {
        let last = |len: usize| len.saturating_sub(1);
        self.rev_selected = self.rev_selected.min(last(self.revisions().len()));
        self.note_selected = self.note_selected.min(last(self.docx.notes().len()));
        self.sdt = self.sdt.filter(|idx| *idx < self.docx.sdts().len());
        self.comment_selected = self.comment_selected.min(last(self.docx.comments().len()));
    }

    fn restore(&mut self, snapshot: &UndoSnapshot) -> Result<(), String> {
        let same_epoch = snapshot.working_epoch == self.working_epoch;
        if !same_epoch {
            let snap = snapshot
                .working_doc
                .as_ref()
                .ok_or("Missing undo package")?;
            let baseline = snapshot.baseline.as_ref().ok_or("Missing undo baseline")?;
            // Local undo after an ID-preserving save remains a delta against the saved file.
            if self.working_epoch != self.saved_epoch
                || self.saved_parent != Some(snapshot.working_epoch)
            {
                self.docx = DocxDocument::from_snapshot(snap).map_err(|e| e.to_string())?;
                self.working_doc = Some(Arc::clone(snap));
                self.working_epoch = snapshot.working_epoch;
                self.baseline = (**baseline).clone();
                self.baseline_arc = Some(Arc::clone(baseline));
                self.doc.sync_saved(&self.docx, &self.baseline);
            }
        }
        self.cells = None;
        self.object = None;
        self.table_hover = None;
        self.story_typing = false;
        self.doc_anchor = None;
        let (blocks, resynced) = (&snapshot.blocks, !same_epoch);
        match self
            .doc
            .restore_with(blocks, &self.baseline, &self.docx, resynced)
        {
            // The pages keep their breaks when the paragraph keeps its lines.
            RestoreDelta::Single(focus) => {
                self.touch_text();
                self.finish_para_text_edit(focus);
            }
            RestoreDelta::Full => self.touch(),
        }
        let to = self.doc.focus_of(snapshot.caret.0);
        self.place(to.unwrap_or(Focus::Paragraph(0)));
        self.clamp_focus();
        self.clamp_review();
        if let Some(p) = self.para_mut() {
            p.set_caret(snapshot.caret.1);
        }
        self.typing = false;
        self.after_move();
        if self.editing_story.is_some() {
            self.story_status();
        }
        Ok(())
    }

    fn undo(&mut self) {
        self.end_composition();
        if !self.undo.can_undo() {
            return;
        }
        let current = self.snapshot();
        if let Some(previous) = self.undo.undo(current) {
            if let Err(e) = self.restore(&previous) {
                self.undo.redo(previous);
                self.status = format!("Undo failed: {e}");
            }
        }
    }

    fn redo(&mut self) {
        self.end_composition();
        if !self.undo.can_redo() {
            return;
        }
        let current = self.snapshot();
        if let Some(next) = self.undo.redo(current) {
            if let Err(e) = self.restore(&next) {
                self.undo.undo(next);
                self.status = format!("Redo failed: {e}");
            }
        }
    }

    // ---- selection across paragraphs --------------------------------------------------------

    /// Both ends of a selection that spans more than one body paragraph, in document order.
    fn multi_range(&self) -> Option<((usize, usize), (usize, usize))> {
        let (anchor, head) = (self.doc_anchor?, (self.active, self.caret()));
        (anchor.0 != head.0).then(|| (anchor.min(head), anchor.max(head)))
    }

    /// The selected text as `(paragraph, start, end)` in document order; empty without a
    /// selection.
    fn selected_slices(&self) -> Vec<(Focus, usize, usize)> {
        if self.cells.is_some() {
            return self.selected_cell_text();
        }
        let Some((lo, hi)) = self.multi_range() else {
            return self
                .para()
                .and_then(|p| {
                    p.selection()
                        .map(|(a, b)| Self::text_slice(self.focus(), p, a, b))
                })
                .into_iter()
                .collect();
        };
        (lo.0..=hi.0.min(self.doc.blocks.len().saturating_sub(1)))
            .filter_map(|idx| {
                let p = self.doc.para(idx)?;
                Some(Self::text_slice(
                    Focus::Paragraph(idx),
                    p,
                    if idx == lo.0 { lo.1 } else { 0 },
                    if idx == hi.0 { hi.1 } else { usize::MAX },
                ))
            })
            .collect()
    }
    fn text_slice(at: Focus, p: &ParaBlock, a: usize, b: usize) -> (Focus, usize, usize) {
        let text = p.text();
        (at, text.floor_char_boundary(a), text.floor_char_boundary(b))
    }

    fn has_selection(&self) -> bool {
        self.cells.is_some()
            || self.multi_range().is_some()
            || self.para().and_then(ParaBlock::selection).is_some()
    }

    /// Where the selection of the active paragraph started; the caret when nothing is selected.
    fn anchor_here(&self) -> (usize, usize) {
        let caret = self.caret();
        let (start, end) = self
            .para()
            .and_then(ParaBlock::selection)
            .unwrap_or((caret, caret));
        (self.active, if caret == start { end } else { start })
    }

    /// Selects, in every body paragraph, its part between `doc_anchor` and the caret.
    fn sync_multi_selection(&mut self) {
        let Some(anchor) = self.doc_anchor else {
            return;
        };
        let head = (self.active, self.caret());
        let (lo, hi) = (anchor.min(head), anchor.max(head));
        for idx in 0..self.doc.blocks.len() {
            let Some(p) = self.doc.para_mut(idx) else {
                continue;
            };
            if idx < lo.0 || idx > hi.0 {
                p.editor.set_selection(Selection::None);
                continue;
            }
            let start = if idx == lo.0 { lo.1 } else { 0 };
            let end = if idx == hi.0 { hi.1 } else { p.text().len() };
            // The caret of the active paragraph stays at the moving end.
            if head == lo {
                p.select(end, start);
            } else {
                p.select(start, end);
            }
        }
    }

    /// Drops a selection that spans paragraphs.
    fn clear_multi(&mut self) {
        self.cells = None;
        if self.doc_anchor.take().is_some() {
            for idx in 0..self.doc.blocks.len() {
                if let Some(p) = self.doc.para_mut(idx) {
                    p.editor.set_selection(Selection::None);
                }
            }
        }
    }

    /// Puts the caret back at `caret` and the selection back on, after an edit re-laid the
    /// selected paragraphs out.
    fn reselect(&mut self, caret: usize, selection: Option<(usize, usize)>) {
        let multi = self.doc_anchor.is_some();
        if let Some(p) = self.para_mut() {
            match selection.filter(|_| !multi) {
                Some((start, end)) => p.select(start, end),
                None => p.set_caret(caret),
            }
        }
        self.sync_multi_selection();
    }

    /// The first or the last body paragraph.
    fn body_edge(&self, last: bool) -> Option<usize> {
        let mut body = (0..self.doc.blocks.len()).filter(|&idx| self.doc.para(idx).is_some());
        if last {
            body.next_back()
        } else {
            body.next()
        }
    }

    /// Extends the selection of body text from where it started to `offset` in paragraph `block`.
    fn extend_to(&mut self, block: usize, offset: usize) {
        self.end_composition();
        if self.doc.para(self.active).is_none() || self.doc.para(block).is_none() {
            return;
        }
        let anchor = self.anchor_here();
        self.doc_anchor.get_or_insert(anchor);
        self.place(Focus::Paragraph(block));
        if let Some(p) = self.para_mut() {
            p.set_caret(offset);
        }
        self.sync_multi_selection();
        self.after_move();
    }

    fn hold_cursor(&self) -> HeldCursor {
        let selected = self.para().and_then(ParaBlock::selection).is_some();
        HeldCursor {
            focus: self.focus(),
            caret: self.caret(),
            anchor: selected.then(|| self.anchor_here().1),
            doc_anchor: self.doc_anchor,
            cells: self.cells,
        }
    }

    /// Puts the cursor and the selection back as `held` has them, `by` blocks and table rows
    /// further down.
    fn put_cursor(&mut self, held: &HeldCursor, by: (isize, isize)) {
        let Some(focus) = moved_by(held.focus, by) else {
            return;
        };
        self.set_focus(focus);
        self.doc_anchor = held
            .doc_anchor
            .and_then(|(block, at)| Some((block.checked_add_signed(by.0)?, at)));
        self.cells = held.cells.map(|cells| CellRange {
            from: (cells.from.0.saturating_add_signed(by.1), cells.from.1),
            to: (cells.to.0.saturating_add_signed(by.1), cells.to.1),
            ..cells
        });
        self.reselect(held.caret, held.anchor.map(|anchor| (anchor, held.caret)));
        self.sync_style();
    }

    // ---- editing ----------------------------------------------------------------------------

    /// Deletes the selected text. Across paragraphs the paragraphs in between go, and the first
    /// and the last join when both are plain; one with tracked changes only loses its text.
    fn delete_selection(&mut self) {
        if self.cells.is_some() {
            let ranges = self.selected_cell_text();
            self.cells = None;
            for (focus, start, end) in ranges {
                self.doc.delete(focus, start, end);
            }
            return;
        }
        let (range, one) = (
            self.multi_range(),
            self.para().and_then(ParaBlock::selection),
        );
        self.clear_multi();
        let Some((lo, hi)) = range else {
            if let Some((start, end)) = one {
                self.doc.delete(self.focus(), start, end);
            }
            return;
        };
        self.doc.delete(Focus::Paragraph(hi.0), 0, hi.1);
        let mut last = hi.0;
        for idx in (lo.0 + 1..hi.0).rev() {
            match self
                .doc
                .para(idx)
                .map(|p| (p.has_revisions, p.text().len()))
            {
                Some((false, _)) => {
                    self.doc.blocks.remove(idx);
                    last -= 1;
                }
                Some((true, len)) => self.doc.delete(Focus::Paragraph(idx), 0, len),
                None => {}
            }
        }
        self.place(Focus::Paragraph(lo.0));
        let len = self.para().map_or(0, |p| p.text().len());
        self.doc.delete(Focus::Paragraph(lo.0), lo.1, len);
        if last == lo.0 + 1 {
            self.doc.merge_with_prev(last);
        }
    }

    fn insert(&mut self, text: &str) {
        self.delete_selection();
        let (at, style) = (self.caret(), self.style.clone());
        self.doc.insert(self.focus(), at, text, &style);
    }

    fn type_text(&mut self, text: &str) {
        if self.locked(Change::Text) {
            return;
        }
        self.end_composition();
        let multi = self.multi_range().is_some();
        self.begin_text_edit(!text.contains(char::is_whitespace));
        self.insert(text);
        if multi || text.contains('\n') {
            self.paginated = None;
        } else {
            self.finish_para_text_edit(self.focus());
        }
        self.scroll_to_caret();
    }

    fn split_at_caret(&mut self) {
        self.delete_selection();
        let (focus, at) = (self.focus(), self.caret());
        if self.para().is_some() {
            self.doc.split(focus, at);
            // In a table cell the new paragraph is the next one of the cell.
            match focus {
                Focus::Cell { .. } => self.cell.2 += 1,
                _ => self.active += 1,
            }
        }
    }

    fn paste_document(&mut self, text: &str) {
        if text.contains('\t') && self.paste_grid(&RichClip::from_plain(text)) {
            return;
        }
        if self.locked(Change::Text) {
            return;
        }
        self.end_composition();
        self.begin_edit(false);
        for (i, line) in text.replace("\r\n", "\n").split('\n').enumerate() {
            if i > 0 {
                self.split_at_caret();
            }
            if !line.is_empty() {
                self.insert(line);
            }
        }
        self.scroll_to_caret();
    }

    /// `Ctrl+V` pastes the clipboard with its formatting, `Ctrl+Shift+V` (`plain`) its text in
    /// the typing style. Either way the selection goes first, all in one undo step.
    fn paste_clipboard(&mut self, plain: bool) {
        if self.locked(Change::Text) {
            return;
        }
        let Some(clip) = self.clipboard.paste(plain) else {
            return;
        };
        self.paste_clip(clip, plain);
    }
    fn paste_clip(&mut self, clip: RichClip, plain: bool) {
        if self.locked(Change::Text) {
            return;
        }
        if self.editing_story.is_some() {
            return self.story_type(&clip.to_plain(), false);
        }
        if self.paste_grid(&clip) {
            return;
        }
        if plain {
            return self.paste(&clip.to_plain());
        }
        self.end_composition();
        self.begin_edit(false);
        self.delete_selection();
        for (i, runs) in clip.paras.iter().enumerate() {
            if i > 0 {
                self.split_at_caret();
            }
            for run in runs {
                self.doc.insert(self.focus(), self.caret(), &run.text, run);
            }
        }
        self.after_move();
    }

    /// Removes the selected image; `false` when no image is selected.
    fn delete_selected_image(&mut self) -> bool {
        let Focus::Image { block, image_idx } = self.focus() else {
            return false;
        };
        self.end_composition();
        self.begin_edit(false);
        self.doc.remove_image(block, image_idx);
        self.clear_multi();
        self.table_hover = None;
        self.place(Focus::Paragraph(block));
        self.status = "Image deleted".to_string();
        true
    }

    fn backspace(&mut self) {
        if self.locked(Change::Text) {
            return;
        }
        if self.delete_selected_image() {
            return;
        }
        if self.hangul_mode && self.composer.backspace() {
            let syllable = self.composer.current_char();
            self.replace_preedit("", syllable);
            return;
        }
        self.end_composition();
        let at = self.caret();
        // A delete inside one paragraph keeps the pages when its lines stay.
        let within = !self.has_selection() && at > 0;
        if within {
            self.begin_text_edit(false);
        } else {
            self.begin_edit(false);
        }
        if self.has_selection() {
            self.delete_selection();
        } else if within {
            let text = self.para().map(ParaBlock::text).unwrap_or_default();
            let prev = text[..at].char_indices().last().map_or(0, |(i, _)| i);
            let focus = self.focus();
            self.doc.delete(focus, prev, at);
            self.finish_para_text_edit(focus);
        } else if self.doc.merge_cell_para(self.focus()).is_some() {
            self.cell.2 -= 1;
        } else if self.doc.merge_with_prev(self.active).is_some() {
            self.active -= 1;
        }
        self.scroll_to_caret();
    }

    fn delete_forward(&mut self) {
        if self.locked(Change::Text) {
            return;
        }
        if self.delete_selected_image() {
            return;
        }
        self.end_composition();
        let at = self.caret();
        let text = self.para().map(ParaBlock::text).unwrap_or_default();
        let next = text[at..].chars().next().filter(|_| !self.has_selection());
        if next.is_some() {
            self.begin_text_edit(false);
        } else {
            self.begin_edit(false);
        }
        if self.has_selection() {
            self.delete_selection();
        } else if let Some(ch) = next {
            let focus = self.focus();
            self.doc.delete(focus, at, at + ch.len_utf8());
            self.finish_para_text_edit(focus);
        } else if let Focus::Cell {
            block,
            row,
            col,
            para,
        } = self.focus()
        {
            let para = para + 1;
            self.doc.merge_cell_para(Focus::Cell {
                block,
                row,
                col,
                para,
            });
        } else {
            self.doc.merge_with_prev(self.active + 1);
        }
    }

    /// `Ctrl+Backspace` and `Ctrl+Delete`: deletes the selection, or else from the caret to the
    /// word boundary that `motion` reaches.
    fn delete_word(&mut self, motion: Motion) {
        if self.locked(Change::Text) {
            return;
        }
        if !self.has_selection() {
            self.motion(motion, true);
        }
        self.backspace();
    }

    /// Changes the typing style and, when text is selected, that text; the selection stays.
    fn apply_style(&mut self, change: impl Fn(&mut StyledRunInput)) {
        if self.locked(Change::Format) {
            return;
        }
        self.end_composition();
        if self.editing_story.is_some() {
            return self.update_story_run(change);
        }
        change(&mut self.style);
        let slices = self.selected_slices();
        if slices.is_empty() {
            return;
        }
        let caret = self.caret();
        self.begin_edit(false);
        for (at, start, end) in slices {
            self.doc.restyle(at, start, end, &change);
        }
        if self.doc_anchor.is_some() {
            self.reselect(caret, None);
        }
    }

    /// Turns a style flag off when all of the selected text has it and on otherwise, as Word
    /// does; without a selection it flips the typing style.
    fn selected_runs(&self) -> Vec<&StyledRunInput> {
        let mut selected = Vec::new();
        for (at, start, end) in self.selected_slices() {
            let mut from = 0;
            for run in self.doc.para_at(at).map_or(&[][..], |p| &p.runs) {
                let to = from + run.text.len();
                if from < end && to > start {
                    selected.push(run);
                }
                from = to;
            }
        }
        selected
    }

    fn toggle_style(
        &mut self,
        has: impl Fn(&StyledRunInput) -> bool,
        set: impl Fn(&mut StyledRunInput, bool),
    ) {
        let selected = self.selected_runs();
        let on = if selected.is_empty() {
            !has(&self.style)
        } else {
            !selected.into_iter().all(has)
        };
        self.apply_style(|run| set(run, on));
    }

    /// Aligns every paragraph the selection touches, or else the active paragraph or cell.
    fn set_align(&mut self, align: ParagraphAlign) {
        if let Some((path, runs, _)) = self.active_run() {
            let mut edit = authoring::set_runs(path, runs);
            if let DocEdit::SetParagraph { align: a, .. } = &mut edit {
                *a = Some(align);
            }
            if let Err(e) = self.story_apply(vec![edit]) {
                self.status = e;
            }
            return;
        }
        if self.locked(Change::Format) {
            return;
        }
        self.end_composition();
        let (caret, selection) = (self.caret(), self.para().and_then(ParaBlock::selection));
        let mut targets: Vec<Focus> = self.selected_slices().iter().map(|s| s.0).collect();
        if targets.is_empty() {
            targets.push(self.focus());
        }
        self.begin_edit(false);
        for at in targets {
            self.doc.set_align(at, align);
        }
        self.reselect(caret, selection);
        self.scroll_to_caret();
    }

    fn resize_font(&mut self, delta_half_pt: i16) {
        let size = self.style.font_size_half_pt.unwrap_or(DEFAULT_HALF_PT);
        // 8pt..72pt in half-points.
        let size = size.saturating_add_signed(delta_half_pt).clamp(16, 144);
        self.apply_style(|run| run.font_size_half_pt = Some(size));
    }

    fn cycle_color(&mut self) {
        let current = self.style.color.as_deref().unwrap_or(PALETTE[0]);
        let next = PALETTE
            .iter()
            .position(|c| c.eq_ignore_ascii_case(current))
            .map_or(0, |i| (i + 1) % PALETTE.len());
        self.last_text_color = Some(PALETTE[next].into());
        self.apply_style(|run| run.color = Some(PALETTE[next].to_string()));
    }

    fn cycle_highlight(&mut self) {
        let at = HIGHLIGHT_CYCLE
            .iter()
            .position(|h| Some(*h) == self.style.highlight.as_deref());
        let next = HIGHLIGHT_CYCLE.get(at.map_or(0, |i| i + 1));
        self.apply_style(|run| run.highlight = next.map(|h| (*h).to_string()));
    }

    /// `Alt+F`: picks up the character formatting at the caret, or at the start of the
    /// selection, for the next click or drag to paint. Pressed again it lets go.
    fn toggle_format_painter(&mut self) {
        if self.locked(Change::Format) {
            return;
        }
        self.end_composition();
        if self.format_painter.take().is_some() {
            self.status = "Format painter off".into();
            return;
        }
        let picked = self.selected_slices().first().and_then(|&(at, start, _)| {
            let p = self.doc.para_at(at)?;
            Some(p.style_at(start + 1))
        });
        let picked = picked.unwrap_or_else(|| self.style.clone());
        self.format_painter = Some(FormatSample::of(&picked));
        self.status = "Format painter: click a word or drag over text (Esc cancels)".into();
    }

    /// The end of a click or a drag while `Alt+F` is armed: the dragged selection, or else the
    /// word that was clicked, gets the picked-up formatting as one undo step, and the painter
    /// lets go.
    fn paint_format(&mut self) {
        let Some(sample) = self.format_painter.take() else {
            return;
        };
        let caret = self.caret();
        let mut slices = self.selected_slices();
        let word = slices.is_empty();
        if word {
            let span = self.para().and_then(|p| word_span(&p.text(), caret));
            slices.extend(span.map(|(start, end)| (self.focus(), start, end)));
        }
        if slices.is_empty() {
            self.status = "Format painter: no text there".into();
            return;
        }
        self.begin_edit(false);
        for (at, start, end) in slices {
            self.doc.restyle(at, start, end, |run| sample.apply(run));
        }
        if word {
            if let Some(p) = self.para_mut() {
                p.editor.set_selection(Selection::None);
                p.set_caret(caret);
            }
        } else if self.doc_anchor.is_some() {
            self.reselect(caret, None);
        }
        self.sync_style();
        self.status = "Format painted".into();
    }

    fn toggle_vert_align(&mut self, align: VertAlign) {
        self.toggle_style(
            |run| run.vert_align == Some(align),
            |run, on| run.vert_align = on.then_some(align),
        );
    }

    /// Changes the spacing or indent of the active body paragraph as one undo step.
    fn format_active(&mut self, change: impl FnOnce(&mut ParaBlock)) {
        if self.doc.para(self.active).is_none() {
            return;
        }
        self.end_composition();
        self.begin_edit(false);
        self.doc.format_para(self.active, change);
        self.scroll_to_caret();
    }

    fn indent_by(&mut self, delta_twips: i32) {
        if self.locked(Change::Format) {
            return;
        }
        self.format_active(|p| {
            let indent = p.indent.get_or_insert_default();
            indent.left_twips = Some((indent.left_twips.unwrap_or(0) + delta_twips).max(0));
        });
    }

    fn cycle_line_spacing(&mut self) {
        if self.locked(Change::Format) {
            return;
        }
        let current = self.para().and_then(|p| p.spacing.as_ref()?.line);
        let at = LINE_SPACINGS.iter().position(|s| Some(*s) == current);
        let line = LINE_SPACINGS[at.map_or(1, |i| (i + 1) % LINE_SPACINGS.len())];
        self.format_active(|p| {
            let spacing = p.spacing.get_or_insert_default();
            spacing.line = Some(line);
            spacing.line_rule = Some("auto".to_string());
        });
        self.status = format!("Line spacing {}x", f64::from(line) / 240.0);
    }

    // ---- lists, links, page breaks ------------------------------------------------------------

    fn list_kind(&self) -> Option<ListKind> {
        Some(self.doc.para(self.active)?.list.as_ref()?.kind)
    }

    /// Puts every body paragraph the selection touches, or else the active one, in a `kind`
    /// list; `None` takes them out of their list.
    /// A restart allocates one new group for the whole selection.
    pub fn set_list(&mut self, kind: Option<ListKind>, start_override: Option<i32>) {
        if self.locked(Change::Style) {
            return;
        }
        let mut targets: Vec<usize> = self.selected_slices().iter().map(|s| s.0.block()).collect();
        if targets.is_empty() {
            targets.push(self.active);
        }
        targets.retain(|&idx| self.doc.para(idx).is_some());
        let (Some(&first), Some(&last)) = (targets.first(), targets.last()) else {
            return;
        };
        self.end_composition();
        let (caret, selection) = (self.caret(), self.para().and_then(ParaBlock::selection));
        self.begin_edit(false);
        let num_id = kind.map(|kind| {
            if start_override.is_some() {
                self.doc.fresh_list_group()
            } else {
                self.doc.list_group(first, last, kind)
            }
        });
        for idx in targets {
            self.doc.format_para(idx, |p| {
                let level = p.list.as_ref().map_or(0, |l| l.level);
                p.list = kind.map(|kind| CanvasList {
                    kind,
                    level,
                    num_id,
                    start_override: if idx == first { start_override } else { None },
                    marker: String::new(),
                });
            });
        }
        self.reselect(caret, selection);
        self.scroll_to_caret();
    }

    /// `Alt+U` or the toolbar bullet: a bullet list, or no list when it is one already.
    fn toggle_bullets(&mut self) {
        let on = self.list_kind() != Some(ListKind::Bullet);
        self.set_list(on.then_some(ListKind::Bullet), None);
    }

    /// `Alt+1` or the toolbar number: `1.`, then `가.`, then no list.
    fn cycle_numbering(&mut self) {
        self.set_list(
            match self.list_kind() {
                Some(ListKind::Decimal) => Some(ListKind::Ganada),
                Some(ListKind::Ganada) => None,
                _ => Some(ListKind::Decimal),
            },
            None,
        );
    }

    /// `Tab` / `Shift+Tab` in a list item: one level deeper or back; back from the first level
    /// leaves the list.
    fn list_level(&mut self, deeper: bool) {
        if self.locked(Change::Style) {
            return;
        }
        self.format_active(|p| match &mut p.list {
            Some(list) if deeper => list.level = (list.level + 1).min(8),
            Some(list) if list.level > 0 => list.level -= 1,
            _ => p.list = None,
        });
    }

    fn toggle_page_break(&mut self) {
        if self.locked(Change::Format) {
            return;
        }
        let Some(on) = self.doc.para(self.active).map(|p| !p.page_break_before) else {
            return;
        };
        self.format_active(|p| p.page_break_before = on);
        self.status = format!("Page break before: {}", if on { "ON" } else { "OFF" });
    }

    /// Links the selected text to `url`, or unlinks it when `url` is blank. Without a selection
    /// that is the run under the caret, and in an empty paragraph the text typed next.
    fn set_hyperlink(&mut self, url: &str) {
        let url = (!url.trim().is_empty()).then(|| url.trim().to_string());
        let caret = self.caret();
        let run = match self.para() {
            Some(p) if !self.has_selection() => p.run_span(caret),
            _ => None,
        };
        if let (Some((start, end)), Some(p)) = (run, self.para_mut()) {
            p.select(start, end);
        }
        self.apply_style(|run| run.hyperlink.clone_from(&url));
        self.ensure_paginated();
        if let (Some(_), Some(p)) = (run, self.para_mut()) {
            p.editor.set_selection(Selection::None);
            p.set_caret(caret);
        }
        self.status = url.map_or("Link removed".to_string(), |url| format!("Link: {url}"));
    }

    /// `Ctrl+Click`: jumps to the bookmark that the link under the caret names, or shows where
    /// the link goes.
    fn open_link(&mut self, target: String) {
        if !target.starts_with('#') {
            self.status = tui::open_url(self.desktop_enabled, &target);
            return;
        }
        let named = |idx: &usize| {
            let names = self.doc.para(*idx).map_or(&[][..], |p| &p.bookmarks);
            target
                .strip_prefix('#')
                .is_some_and(|name| names.iter().any(|n| n == name))
        };
        match (0..self.doc.blocks.len()).find(named) {
            Some(idx) => {
                self.jump_to_focus(Focus::Paragraph(idx));
                self.status = format!("Jumped to {target}");
            }
            None => self.status = format!("Link: {target}"),
        }
    }

    // ---- 2-beolsik Hangul ---------------------------------------------------------------------

    /// Replaces the syllable being composed with `committed` followed by the new `syllable`.
    fn replace_preedit(&mut self, committed: &str, syllable: Option<char>) {
        let multi = self.multi_range().is_some();
        let old = match self.para().and_then(|p| p.preedit) {
            Some(old) => {
                self.touch_text();
                old
            }
            None => {
                self.begin_text_edit(false);
                self.delete_selection();
                (self.caret(), self.caret())
            }
        };
        let mut text = committed.to_string();
        text.extend(syllable);
        let composing = syllable.map(|ch| {
            let from = old.0 + committed.len();
            (from, from + ch.len_utf8())
        });
        let style = self.style.clone();
        let focus = self.focus();
        self.doc
            .replace_preedit(focus, old, &text, &style, composing);
        if multi {
            self.paginated = None;
        } else {
            self.finish_para_text_edit(focus);
        }
        self.scroll_to_caret();
    }

    /// Finishes the syllable being composed; it is already in the text, only its mark goes.
    fn end_composition(&mut self) {
        self.composer.flush();
        if self.para().is_some_and(|p| p.preedit.is_some()) {
            let focus = self.focus();
            self.doc.set_preedit(focus, None);
            self.finish_para_text_edit(focus);
        }
    }

    /// `F2`, `Shift+Space` or a click on the toolbar indicator: Hangul or English input.
    fn toggle_hangul(&mut self) {
        self.end_composition();
        self.prompt_composer.flush();
        self.prompt_editor.flush();
        self.hangul_mode = !self.hangul_mode;
    }

    // ---- review: markup, revisions, comments --------------------------------------------------

    /// `Alt+M`: simple markup, all markup, no markup, original.
    fn cycle_markup(&mut self) {
        let (next, name) = match self.doc.markup {
            MarkupView::Simple => (MarkupView::All, "All"),
            MarkupView::All => (MarkupView::NoMarkup, "No Markup"),
            MarkupView::NoMarkup => (MarkupView::Original, "Original"),
            MarkupView::Original => (MarkupView::Simple, "Simple"),
        };
        self.doc.set_markup(next);
        self.paginated = None;
        self.status = format!("Markup: {name}");
        self.scroll_to_caret();
    }

    /// The paragraph, in the body or in a table cell, that is at `path` in the open file.
    fn focus_of_orig_path(&self, path: &str) -> Option<Focus> {
        self.doc.find_para(|p| p.orig_path.as_deref() == Some(path))
    }

    fn focus_of_orig_path_or_outer_cell(&self, path: &str) -> Option<Focus> {
        self.focus_of_orig_path(path).or_else(|| {
            let (outer, _) = path.strip_prefix("/body/")?.split_once("/tbl[")?;
            self.focus_of_orig_path(&format!("/body/{outer}/p[1]"))
        })
    }

    /// Applies a review or comment `edit` and says `done`, or why `what` failed.
    fn review_edit(&mut self, edit: DocEdit, done: String, what: &str) -> Option<EditOutcome> {
        match self.apply_semantic_edit(edit) {
            Ok(outcome) => {
                self.status = done;
                Some(outcome)
            }
            Err(err) => {
                self.status = format!("{what} failed: {err}");
                None
            }
        }
    }

    /// Accepts or rejects one revision, or `all` of them. The one is the revision picked in the
    /// open revisions panel, else the first in the active paragraph, else the first in the file.
    fn review(&mut self, accept: bool, all: bool, advance: bool) {
        if self.locked(Change::Review) {
            return;
        }
        let (verb, past) = if accept {
            ("Accept", "Accepted")
        } else {
            ("Reject", "Rejected")
        };
        if all {
            let edit = if accept {
                DocEdit::AcceptAllRevisions
            } else {
                DocEdit::RejectAllRevisions
            };
            let outcome = self.review_edit(edit, format!("{past} all revisions"), verb);
            if let Some(left) = outcome.map(|o| o.skipped_revisions).filter(|&n| n > 0) {
                self.status = format!("{past} all revisions but {left} of an unsupported kind");
            }
            return;
        }
        let revisions = self.revisions();
        let here = match self.para().and_then(|p| p.orig_path.clone()) {
            Some(path) => path,
            None => self.live_path(self.focus()),
        };
        let picked = revisions
            .get(self.rev_selected)
            .filter(|_| self.panel == Some(Panel::Revisions));
        let target = picked
            .or_else(|| revisions.iter().find(|r| r.path == here))
            .or(revisions.first());
        let Some(id) = target.map(|r| r.id.clone()) else {
            self.status = "No revisions".to_string();
            return;
        };
        let next = revisions.iter().position(|r| r.id == id).unwrap_or(0);
        let done = format!("{past} revision #{id}");
        let edit = if accept {
            DocEdit::AcceptRevision { id }
        } else {
            DocEdit::RejectRevision { id }
        };
        if self.review_edit(edit, done, verb).is_some() && advance && !self.revisions().is_empty() {
            self.set_panel(Some(Panel::Revisions));
            self.sidebar_click(next % self.revisions().len());
        }
    }

    /// The comments in thread order: each top-level comment, then its replies.
    fn threads(&self) -> Vec<&CommentItem> {
        thread_order(self.docx.comments())
            .into_iter()
            .filter(|c| !self.hide_resolved || !c.resolved)
            .collect()
    }
    fn revisions(&self) -> Vec<&bitefoundry_docx::RevisionItem> {
        self.docx
            .revisions()
            .iter()
            .filter(|r| {
                self.revision_filter
                    .as_ref()
                    .is_none_or(|name| r.author.as_ref() == Some(name))
            })
            .collect()
    }

    /// `Alt+Shift+C` or `[+Add]`: asks for the text of a comment on the selection, or else on
    /// the whole active paragraph or cell. The file counts the range in characters.
    fn begin_comment(&mut self) {
        if self.locked(Change::Comment) {
            return;
        }
        self.end_composition();
        let chars = |at: Focus, to: usize| {
            let text = self.doc.para_at(at)?.text();
            Some(text[..to].chars().count())
        };
        let slices = self.selected_slices();
        self.comment_anchor = match (slices.first(), slices.last()) {
            (Some(&(first, start, _)), Some(&(last, _, end))) => {
                let end_path = (slices.len() > 1).then(|| self.live_path(last));
                let start_path = self.live_path(first);
                (start_path, chars(first, start), end_path, chars(last, end))
            }
            _ => (self.live_path(self.focus()), None, None, None),
        };
        self.prompt = Some(Prompt::Comment(String::new()));
    }

    /// A button of the comments panel, acting on the picked comment.
    fn comment_action(&mut self, button: &str) {
        if self.locked(Change::Comment) {
            return;
        }
        if button == "[+Add]" {
            return self.begin_comment();
        }
        let threads = self.threads();
        let Some(picked) = threads.get(self.comment_selected) else {
            self.status = "No comments".to_string();
            return;
        };
        let id = picked.id.clone();
        let root = picked.parent_id.clone().unwrap_or_else(|| id.clone());
        let resolved = button == "[Resolve]"
            || (button == "[Toggle]" && !threads.iter().any(|c| c.id == root && c.resolved));
        match button {
            "[Reply]" => {
                self.end_composition();
                self.prompt = Some(Prompt::CommentReply {
                    parent_id: root,
                    text: String::new(),
                });
            }
            "[Resolve]" | "[Reopen]" | "[Toggle]" => {
                let done = if resolved { "resolved" } else { "reopened" };
                let edit = DocEdit::ResolveComment { id: root, resolved };
                self.review_edit(edit, format!("Comment {done}"), "Resolve");
            }
            "[Edit]" => {
                let text = picked.text.clone();
                self.end_composition();
                self.prompt = Some(Prompt::EditComment { id, text });
            }
            "[Del]" => {
                let edit = DocEdit::DeleteComment { id };
                self.review_edit(edit, "Comment deleted".to_string(), "Delete");
            }
            _ => {}
        }
    }

    fn toggle_track_changes(&mut self) {
        let forced = matches!(self.lock(), Some((ProtectionKind::TrackedChanges, ..)));
        if forced && self.track_all_changes {
            self.status = "Protected (trackedChanges): tracking cannot be disabled".to_string();
            return;
        }
        self.track_all_changes = !self.track_all_changes;
        let state = if self.track_all_changes { "ON" } else { "OFF" };
        self.status = format!("Track Changes: {state}");
    }

    // ---- caret and viewport -------------------------------------------------------------------

    fn sync_style(&mut self) {
        if let Some(p) = self.para() {
            self.style = p.style_at(p.caret());
        }
    }

    fn after_move(&mut self) {
        self.sync_style();
        self.scroll_to_caret();
    }

    fn clamp_scroll(&mut self) {
        self.ensure_paginated();
        let projection = self.projection();
        self.scroll_x_px = projection.scroll[0].ceil() as i32;
        self.vt.scroll_y_px = projection.scroll[1].ceil() as i32;
        self.vt.web = (self.view_mode == ViewMode::Continuous).then_some(projection);
    }

    fn scroll_to_caret(&mut self) {
        self.clamp_scroll();
        let Some((mut point, mut height)) = self.caret_logical() else {
            return;
        };
        if self.view_mode == ViewMode::Continuous {
            if let Some((p, image)) = self
                .para()
                .and_then(|p| Some((p, p.images.get(self.image?)?)))
            {
                point = self
                    .vt
                    .web_point(p.x_left + image.rect.0, p.y_top + image.rect.1);
                height = image.rect.3.into();
            }
        }
        let projection = self.vt.paint_projection(self.projection());
        let [x, y] = projection.screen(point);
        let [w, h] = projection.viewport_px;
        let bottom = y + height * projection.scale;
        if y < 0. {
            self.vt.scroll_y_px += y.floor() as i32 - 8;
        } else if bottom > h {
            self.vt.scroll_y_px += (bottom - h).ceil() as i32 + 8;
        }
        if x < 0. {
            self.scroll_x_px += x.floor() as i32 - 24;
        } else if x >= w {
            self.scroll_x_px += (x - w).ceil() as i32 + 24;
        }
        self.clamp_scroll();
    }

    /// Moves the focus to `to`, dropping any selection left in the paragraph it leaves.
    fn set_focus(&mut self, to: Focus) {
        self.end_composition();
        self.clear_multi();
        if to != self.focus() {
            if let Some(p) = self.para_mut() {
                p.editor.set_selection(Selection::None);
            }
            self.place(to);
        }
        self.typing = false;
    }

    fn act(&mut self, action: Action) {
        let at = self.focus();
        self.doc.act(at, action);
    }

    /// Where the caret goes when it leaves its paragraph in direction `step` (`-1` or `1`):
    /// the neighbouring paragraph of the cell, then the neighbouring cell while inside a table,
    /// else the neighbouring block. Up and Down (`vertical`) move by table row, Left and Right
    /// by cell. `by_cell` (Tab) goes straight to the first paragraph of the neighbouring cell.
    fn neighbor(&self, step: isize, vertical: bool, by_cell: bool) -> Option<Focus> {
        let last = |cells: usize| cells.saturating_sub(1);
        // A cell is entered at its first paragraph going forward and at its last going back.
        let enter = |table: &table::TableBlock, block, row: usize, col: usize| Focus::Cell {
            block,
            row,
            col,
            para: if step > 0 || by_cell {
                0
            } else {
                last(table.rows[row].cells[col].paras.len())
            },
        };
        if let Focus::Cell {
            block,
            row,
            col,
            para,
        } = self.focus()
        {
            let table = self.doc.table(block)?;
            let cells = |row: usize| table.rows[row].cells.len();
            let paras = table.rows[row].cells[col].paras.len();
            let within = para.checked_add_signed(step).filter(|&p| p < paras);
            if let Some(para) = within.filter(|_| !by_cell) {
                return Some(Focus::Cell {
                    block,
                    row,
                    col,
                    para,
                });
            }
            let (mut row, mut col) = (row, col);
            loop {
                let next_row = row
                    .checked_add_signed(step)
                    .filter(|&r| r < table.rows.len());
                let inside = if vertical {
                    next_row.map(|r| (r, col.min(last(cells(r)))))
                } else {
                    match col.checked_add_signed(step).filter(|&c| c < cells(row)) {
                        Some(c) => Some((row, c)),
                        None if step > 0 => next_row.map(|r| (r, 0)),
                        None => next_row.map(|r| (r, last(cells(r)))),
                    }
                };
                match inside {
                    // A cell that continues a vertical merge is passed over.
                    Some(at) if cells(at.0) == 0 || table.master(at.0, at.1) != at => {
                        (row, col) = at
                    }
                    Some((row, col)) => return Some(enter(table, block, row, col)),
                    None => break,
                }
            }
        }
        let block = self.active.checked_add_signed(step)?;
        match self.doc.blocks.get(block)? {
            CanvasBlock::Paragraph(_) => Some(Focus::Paragraph(block)),
            // A table is entered at its first cell from above and at its last from below.
            CanvasBlock::Table(table) => {
                let row = if step > 0 {
                    table.rows.iter().position(|r| !r.cells.is_empty())?
                } else {
                    table.rows.iter().rposition(|r| !r.cells.is_empty())?
                };
                let cells = table.rows.get(row).map_or(0, |r| r.cells.len());
                let col = if step > 0 { 0 } else { last(cells) };
                let (row, col) = table.master(row, col);
                Some(enter(table, block, row, col))
            }
        }
    }

    /// `Tab` / `Shift+Tab` in a table: the next or previous cell. `Tab` in the last cell adds
    /// a row and moves into it.
    fn cell_tab(&mut self, forward: bool) {
        let here @ Focus::Cell { block, row, .. } = self.focus() else {
            return;
        };
        let step = if forward { 1 } else { -1 };
        let next = match self.neighbor(step, false, true) {
            Some(next @ Focus::Cell { block: b, .. }) if b == block => next,
            _ if forward => {
                if self.locked(Change::Structure) {
                    return;
                }
                self.end_composition();
                self.begin_edit(false);
                self.doc.table_add_row(block, row + 1);
                Focus::Cell {
                    block,
                    row: row + 1,
                    col: 0,
                    para: 0,
                }
            }
            _ => here,
        };
        self.set_focus(next);
        self.after_move();
    }

    fn motion(&mut self, motion: Motion, extend: bool) {
        self.end_composition();
        self.typing = false;
        self.image = None;
        if !extend {
            self.clear_multi();
        }
        let Some(p) = self.para_mut() else { return };
        match (extend, p.editor.selection()) {
            (true, Selection::None) => {
                let anchor = p.editor.cursor();
                p.editor.set_selection(Selection::Normal(anchor));
            }
            (false, _) => p.editor.set_selection(Selection::None),
            _ => {}
        }
        let (before, len) = (p.caret(), p.text().len());
        let (x, y, _) = p.caret_rect();
        self.act(Action::Motion(motion));
        let stayed_on_line = self.para().is_some_and(|p| p.caret_rect().1 == y);
        // At the edge of a paragraph the caret carries on into the neighbouring one.
        let step = match motion {
            Motion::Up if stayed_on_line => -1,
            Motion::Left | Motion::PreviousWord if before == 0 => -1,
            Motion::Down if stayed_on_line => 1,
            Motion::Right | Motion::NextWord if before == len => 1,
            _ => 0,
        };
        let next = if step == 0 {
            None
        } else if extend {
            // A selection grows across body paragraphs only, passing over tables.
            let body = self.doc.para(self.active).is_some();
            let next = self.doc.adjacent_para(self.active, step).filter(|_| body);
            next.map(Focus::Paragraph)
        } else {
            self.neighbor(step, matches!(motion, Motion::Up | Motion::Down), false)
        };
        if let Some(next) = next {
            if extend {
                let anchor = self.anchor_here();
                self.doc_anchor.get_or_insert(anchor);
                self.place(next);
            } else {
                self.set_focus(next);
            }
            let height = self.para().map_or(1, ParaBlock::text_height);
            match motion {
                Motion::Up => self.act(Action::Click { x, y: height - 1 }),
                Motion::Down => self.act(Action::Click { x, y: 0 }),
                Motion::Left | Motion::PreviousWord => self.act(Action::Motion(Motion::BufferEnd)),
                _ => self.act(Action::Motion(Motion::BufferStart)),
            }
        }
        self.sync_multi_selection();
        self.after_move();
    }

    /// Mouse press or drag at document point `(x, y)`.
    fn point_at(&mut self, mut x: i32, mut y: i32, press: bool) {
        if self.view_mode == ViewMode::Paginated {
            return self.page_point(x, y, press);
        }
        if press {
            if y < 0 {
                x = 0;
                y = 0;
            }
            if y >= self.doc.height {
                x = self.vt.paper_w;
                y = (self.doc.height - 1).max(0);
            }
            let Some(idx) = self.doc.block_at_y(y) else {
                return;
            };
            let to = self.doc.focus_at(idx, x, y);
            self.set_focus(to);
        }
        // A click on an image selects it; the caret stays where it was.
        if self.image.is_some() {
            return;
        }
        // A drag out of a body paragraph carries the selection into the paragraph under it.
        if !press && self.doc.table(self.active).is_some() {
            let to = self.doc.focus_at(self.active, x, y);
            if let Some(p) = self.doc.para_at(to) {
                let end = p
                    .editor
                    .with_buffer(|b| layout::glyph_at(b, x - p.x_left, y - p.y_top))
                    .unwrap_or_else(|| p.text().len());
                if self.cell_drag(to, end) {
                    return;
                }
            }
        }
        let over = self.doc.block_at_y(y).filter(|&idx| {
            let body = self.doc.para(self.active).is_some() && self.doc.para(idx).is_some();
            !press && body && (idx != self.active || self.doc_anchor.is_some())
        });
        if let Some(idx) = over {
            let anchor = self.anchor_here();
            self.doc_anchor.get_or_insert(anchor);
            self.place(Focus::Paragraph(idx));
        }
        let Some((left, top)) = self.para().map(|p| (p.x_left, p.y_top)) else {
            return;
        };
        let (x, y) = (x - left, y - top);
        self.act(if !press && over.is_none() {
            Action::Drag { x, y }
        } else {
            Action::Click { x, y }
        });
        self.sync_multi_selection();
        self.sync_style();
    }

    fn page(&mut self, direction: i32) {
        self.end_composition();
        let by = direction * (self.vt.px_h as i32 - self.vt.cell_h as i32);
        if self.print_view().is_some() {
            // The caret goes to the text now shown where it was on the screen.
            let caret = self.page_caret();
            self.vt.scroll_y_px += by;
            self.clamp_scroll();
            if let (Some((x, y, h)), Some(view)) = (caret, self.print_view()) {
                let (x, y) = view.to_doc(x, y + h / 2);
                self.page_point(x, y, true);
            }
            return;
        }
        let Some(p) = self.para() else { return };
        let (x, y, h) = p.caret_rect();
        let on_screen = self.vt.doc_to_canvas(p.x_left + x, p.y_top + y + h / 2);
        self.vt.scroll_y_px += by;
        self.clamp_scroll();
        let (x, y) = self.vt.canvas_to_doc(on_screen.0, on_screen.1);
        self.point_at(x, y.clamp(0, (self.doc.height - 1).max(0)), true);
    }

    /// Scrolls the paragraph at `to` to the top of the view and puts the caret at its start;
    /// `false` when there is no such paragraph.
    fn jump_to_focus(&mut self, to: Focus) -> bool {
        let Some(top) = self.doc.para_at(to).map(|p| p.y_top) else {
            return false;
        };
        self.set_focus(to);
        if let Some(p) = self.para_mut() {
            p.editor.set_selection(Selection::None);
            p.set_caret(0);
        }
        if self.zoom_mode == ZoomMode::FitPage {
            self.sync_style();
            self.set_zoom_mode(ZoomMode::FitPage);
        } else if self.view_mode == ViewMode::Paginated {
            self.after_move();
        } else {
            self.vt.scroll_y_px = (f64::from(top) * self.projection().scale).round() as i32;
            self.clamp_scroll();
            self.sync_style();
        }
        self.focus() == to
    }

    /// Whether the paragraph at `at` is drawn: a cell that continues a vertical merge is not, only
    /// the first one is.
    fn drawn(&self, at: Focus) -> bool {
        let (Some(table), Focus::Cell { row, col, .. }) = (self.doc.table(at.block()), at) else {
            return true;
        };
        table.master(row, col) == (row, col)
    }

    // ---- print view ---------------------------------------------------------------------------

    fn ensure_paginated(&mut self) {
        let shown = self.view_mode == ViewMode::Paginated || self.zoom_mode == ZoomMode::FitPage;
        if shown && self.paginated.is_none() {
            self.paginate(HashMap::new());
        }
    }

    /// Lays the pages out, with the paragraphs `ready` shaped, by block.
    fn paginate(&mut self, ready: HashMap<usize, paginate::PaginatedPara>) {
        let Self { doc, docx, .. } = self;
        let docx = (&*docx, &doc.charts);
        let pages = paginate::paginate_with(&mut doc.fonts, &doc.blocks, docx, doc.markup, ready);
        self.paginated = Some(pages);
    }

    fn print_view(&mut self) -> Option<PageView> {
        self.ensure_paginated();
        self.page_view().map(|(_, v)| v)
    }

    fn cell_px(&self) -> (u16, u16) {
        (self.vt.cell_w as u16, self.vt.cell_h as u16)
    }

    pub fn projection(&self) -> CanvasProjection {
        let viewport = self.vt.viewport_px();
        let size = match (&self.paginated, self.view_mode) {
            (Some(pages), ViewMode::Paginated) => {
                [pages.max_page_w_px.into(), pages.total_height_px.into()]
            }
            _ => self.vt.web_size(self.doc.height),
        };
        let scale = match self.zoom_mode {
            ZoomMode::Manual(pct) => CanvasProjection::manual_scale(pct, self.cell_px()),
            ZoomMode::FitWidth => CanvasProjection::fit_width_scale(viewport, size[0]),
            ZoomMode::FitPage => {
                let page = self
                    .fit_sheet()
                    .map_or(size, |p| [p.width_px.into(), p.height_px.into()]);
                CanvasProjection::fit_page_scale(viewport, page)
            }
        };
        CanvasProjection::new(
            viewport,
            size,
            scale,
            [self.scroll_x_px.into(), self.vt.scroll_y_px.into()],
        )
    }

    fn fit_sheet(&self) -> Option<&paginate::PageSheet> {
        let pages = &self.paginated.as_ref()?.pages;
        pages.get(self.fit_page_anchor).or_else(|| pages.last())
    }

    pub fn zoom_pct(&self) -> u16 {
        match self.zoom_mode {
            ZoomMode::Manual(pct) => pct,
            _ => CanvasProjection::display_pct(self.fit_zoom()),
        }
    }

    fn horizontal_bar(&self) -> HorizontalScrollbarGeom {
        let w = self.vt.px_w as usize;
        HorizontalScrollbarGeom::new(
            Rect {
                width: self.layout.h_scroll.width.saturating_sub(u16::from(
                    self.projection().limit[1] > 0. && !self.layout.corner.is_empty(),
                )),
                ..self.layout.h_scroll
            },
            w + self.projection().limit[0].ceil() as usize,
            w,
            self.scroll_x_px as usize,
        )
    }

    fn vertical_bar(&self) -> ScrollbarGeom {
        let h = self.vt.px_h as usize;
        ScrollbarGeom::new(
            Rect {
                height: self.layout.v_scroll.height.saturating_sub(u16::from(
                    self.projection().limit[0] > 0. && !self.layout.corner.is_empty(),
                )),
                ..self.layout.v_scroll
            },
            h + self.projection().limit[1].ceil() as usize,
            h,
            self.vt.scroll_y_px as usize,
        )
    }

    fn cancel_pan(&mut self) {
        self.direct = None;
        self.pointer_event = None;
        self.table_hover = None;
        self.scroll_drag.cancel();
        self.dragging = false;
        self.clicks.reset();
        self.zoom_drag = None;
        self.overlay_dirty = true;
    }

    pub fn page_view(&self) -> Option<(&PageLayout, PageView)> {
        let layout = self
            .paginated
            .as_ref()
            .filter(|_| self.view_mode == ViewMode::Paginated)?;
        Some((layout, PageView::project(self.vt, self.projection())))
    }

    fn page_caret(&self) -> Option<(i32, i32, i32)> {
        let (point, h) = self.caret_logical()?;
        let view = self.projection();
        let [x, y] = view.screen(point);
        Some((
            x.round() as i32,
            y.round() as i32,
            (h * view.scale).round() as i32,
        ))
    }

    /// Point under terminal cell `(col, row)`: of the document in the continuous view, of the
    /// stacked pages in the print view.
    fn cell_point(&mut self, col: u16, row: u16) -> Option<(i32, i32)> {
        match self.print_view() {
            Some(view) => {
                let (x, y) = self.vt.cell_to_canvas(col, row)?;
                Some(view.to_doc(x, y))
            }
            None => self.vt.cell_to_doc(col, row),
        }
    }

    /// A nearest-slice result alone never authorizes a link or word hit.
    fn glyph_at(&self, x: i32, y: i32) -> Option<usize> {
        let band = ((f64::from(self.vt.cell_h) / self.projection().scale.max(0.1)) * 0.5)
            .ceil()
            .max(0.0) as i32;
        if let Some((layout, _)) = self.page_view() {
            let hit = layout.hit_test_body(x, y, &self.doc.blocks)?;
            let page = &layout.pages[hit.page_index];
            if !page.slices.iter().any(|s| {
                let sy = y - page.sheet_y_px;
                s.y_px + s.h_px > sy - band && s.y_px < sy + band
            }) {
                return None;
            }
            let (buffer, offsets) = match hit.focus {
                Focus::Paragraph(i) => {
                    let p = layout.paras.get(&i)?;
                    (&p.buffer, &p.offsets)
                }
                Focus::Cell {
                    block,
                    row,
                    col,
                    para,
                } => {
                    let p = &layout.tables.get(&block)?.cells[row][col][para];
                    (&p.buffer, &p.offsets)
                }
                _ => return None,
            };
            return Some(offsets.edited(layout::glyph_at_band(
                buffer,
                hit.local_x_px,
                hit.local_y_px,
                band,
            )?));
        }
        let idx = self.doc.block_at_y(y)?;
        let focus = self.doc.focus_at(idx, x, y);
        let p = self.doc.para_at(focus)?;
        let (x, y) = (x - p.x_left, y - p.y_top);
        match p.shown_markup() {
            Some(shown) => Some(shown.offsets.edited(layout::glyph_at_band(
                &shown.buffer,
                x,
                y,
                band,
            )?)),
            None => p
                .editor
                .with_buffer(|b| layout::glyph_at_band(b, x, y, band)),
        }
    }

    fn select_click(&mut self, kind: ClickKind, at: Option<usize>) {
        if kind == ClickKind::Single || self.image.is_some() {
            return;
        }
        let Some(p) = self.para_mut() else { return };
        let text = p.text();
        let (start, end) = if kind == ClickKind::Triple {
            (0, text.len())
        } else {
            let Some(at) = at else { return };
            let Some(ch) = text.get(at..).and_then(|v| v.chars().next()) else {
                return;
            };
            let same = |c: char| {
                if ch.is_whitespace() {
                    c.is_whitespace()
                } else if ch.is_alphanumeric() {
                    c.is_alphanumeric()
                } else {
                    c == ch
                }
            };
            let start = text[..at].trim_end_matches(same).len();
            let end = text.len() - text[at..].trim_start_matches(same).len();
            (start, end)
        };
        p.select(start, end);
    }

    /// Keep strict page hit testing separate from caret placement on blank paper.
    fn page_point(&mut self, x: i32, y: i32, press: bool) {
        let Some(layout) = &self.paginated else {
            return;
        };
        let Some(page) = layout.pages.get(layout.page_at_y(y)) else {
            return;
        };
        let left = (layout.max_page_w_px - page.width_px) / 2;
        let (px, py) = (x - left, y - page.sheet_y_px);
        if !(0..page.width_px).contains(&px) || !(0..page.height_px).contains(&py) {
            return;
        }
        let (l, t, w, h) = page.content_rect_px;
        let bottom = page.footnote_rule_y_px.unwrap_or(t + h);
        let cy = py.clamp(t, (bottom - 1).max(t));
        let cx = px.clamp(l, (l + w - 1).max(l));
        let nearest = page.slices.iter().min_by_key(|s| {
            let dx = (s.x_px - cx).max(cx - s.x_px - s.w_px + 1).max(0);
            let dy = (s.y_px - cy).max(cy - s.y_px - s.h_px + 1).max(0);
            (dx, dy)
        });
        let Some(slice) = nearest else { return };
        let above = py < slice.y_px;
        let below = py >= slice.y_px + slice.h_px;
        let sx = if above {
            slice.x_px
        } else if below {
            slice.x_px + slice.w_px - 1
        } else {
            // The first line can hang outside the nominal paragraph rectangle.
            cx
        };
        let Some(mut hit) = layout.hit_test_body(left + sx, page.sheet_y_px + cy, &self.doc.blocks)
        else {
            return;
        };
        if (above || below || px != cx) && hit.image_idx.is_some() {
            hit.focus = Focus::Paragraph(hit.focus.block());
            hit.image_idx = None;
        }
        let offset = layout.hit_to_caret_offset(hit, &self.doc.blocks);
        if !press && self.cell_drag(hit.focus, offset.unwrap_or_default()) {
            return;
        }
        if press {
            self.set_focus(hit.focus);
        }
        // A click on an image selects it; the caret stays where it was.
        let Some(offset) = offset.filter(|_| hit.image_idx.is_none()) else {
            return;
        };
        match hit.focus {
            _ if press => {
                if let Some(p) = self.para_mut() {
                    p.editor.set_selection(Selection::None);
                    p.set_caret(offset);
                }
            }
            // A drag in the body carries the selection into the paragraph under it.
            Focus::Paragraph(block) if self.doc.para(self.active).is_some() => {
                return self.extend_to(block, offset);
            }
            to if to == self.focus() => {
                let from = self.anchor_here().1;
                if let Some(p) = self.para_mut() {
                    p.select(from, offset);
                }
            }
            _ => {}
        }
        self.sync_style();
    }

    /// `Alt+V`: the continuous sheet or the printed pages.
    fn toggle_view(&mut self) {
        self.cancel_pan();
        self.end_composition();
        let relative = self.relative_y();
        self.view_mode = match self.view_mode {
            ViewMode::Continuous => ViewMode::Paginated,
            ViewMode::Paginated => ViewMode::Continuous,
        };
        self.sync_doc_width();
        self.clamp_scroll();
        self.restore_y(relative);
        let pages = self.page_view().map(|(layout, _)| layout.pages.len());
        self.status = match pages {
            Some(pages) => format!("View: Paginated ({pages} pages)"),
            None => "View: Continuous".to_string(),
        };
    }

    pub fn set_zoom_mode(&mut self, mode: ZoomMode) {
        let anchor = self
            .caret_center()
            .filter(|[x, y]| self.vt.canvas_to_cell(*x, *y).is_some())
            .unwrap_or_else(|| self.vt.viewport_px().map(|v| v / 2.));
        self.zoom_at(mode, anchor);
    }

    fn zoom_at(&mut self, mode: ZoomMode, anchor: [f64; 2]) {
        self.doc_dirty |= self.zoom_mode != mode;
        let old = self.projection();
        self.cancel_pan();
        self.zoom_mode = match mode {
            ZoomMode::Manual(pct) => ZoomMode::Manual(pct.clamp(50, 200)),
            _ => mode,
        };
        self.ensure_paginated();
        if mode == ZoomMode::FitPage {
            if let Some(layout) = &self.paginated {
                self.fit_page_anchor = layout
                    .caret_in_pages(self.focus(), self.caret(), &self.doc.blocks)
                    .map_or(0, |c| c.page_index);
            }
        }
        let next = old.zoom_preserving_anchor(self.projection().scale, anchor);
        self.scroll_x_px = if mode == ZoomMode::Manual(100) {
            0
        } else {
            next.scroll[0].round() as i32
        };
        self.vt.scroll_y_px = next.scroll[1].round() as i32;
        self.clamp_scroll();
        if mode == ZoomMode::FitPage {
            self.center_sheet();
        }
        self.status = format!("Zoom: {}%", self.zoom_pct());
    }

    fn center_sheet(&mut self) {
        let Some(page) = self.fit_sheet() else { return };
        let projection = self.projection();
        let center = if self.view_mode == ViewMode::Paginated {
            [
                projection.doc_size[0] / 2.,
                f64::from(page.sheet_y_px) + f64::from(page.height_px) / 2.,
            ]
        } else {
            [
                projection.doc_size[0] / 2.,
                self.caret_logical().map_or(0., |c| c.0[1]),
            ]
        };
        let [x, y] = projection.screen(center);
        self.scroll_x_px += (x - projection.viewport_px[0] / 2.).round() as i32;
        self.vt.scroll_y_px += (y - projection.viewport_px[1] / 2.).round() as i32;
        self.clamp_scroll();
    }

    fn set_zoom(&mut self, pct: u16) {
        self.set_zoom_mode(ZoomMode::Manual(pct));
    }
    fn fit_zoom(&self) -> f64 {
        self.projection().scale / CanvasProjection::density(self.cell_px())
    }

    fn next_zoom(&self, step: isize) -> u16 {
        let compare = |p: &u16| match self.zoom_mode {
            ZoomMode::Manual(pct) => p.cmp(&pct),
            _ => (f64::from(*p) / 100.).total_cmp(&self.fit_zoom()),
        };
        if step > 0 {
            ZOOM_STOPS
                .into_iter()
                .find(|p| compare(p).is_gt())
                .unwrap_or(200)
        } else {
            ZOOM_STOPS
                .into_iter()
                .rev()
                .find(|p| compare(p).is_lt())
                .unwrap_or(50)
        }
    }
    fn zoom(&mut self, step: isize) {
        self.set_zoom(self.next_zoom(step));
    }

    // ---- page setup, headers, notes, PDF ------------------------------------------------------

    /// `Alt+G`: paper (`a4`, `a5`, `letter`, `legal`), `portrait` or `landscape`, and one margin
    /// for all four sides in millimetres (`20mm`, `margins 25`), in any order.
    fn set_page_setup(&mut self, spec: &str) {
        let now = self.docx.page_setup();
        let (mut paper, mut landscape, mut margin) = (None, now.landscape, None);
        for word in spec.to_ascii_lowercase().split_whitespace() {
            match (word, word.trim_end_matches("mm").parse::<f32>()) {
                ("a4", _) => paper = Some((11906, 16838)),
                ("a5", _) => paper = Some((8391, 11906)),
                ("letter", _) => paper = Some((12240, 15840)),
                ("legal", _) => paper = Some((12240, 20160)),
                ("portrait" | "landscape", _) => landscape = word == "landscape",
                ("margin" | "margins", _) => {}
                // 1440 twips are one inch, 25.4 mm.
                (_, Ok(mm)) if mm.is_finite() && mm >= 0.0 => {
                    margin = Some((mm * 1440.0 / 25.4).round() as u32)
                }
                _ => {
                    self.status = format!("Page setup \"{word}\" is not such as a4 landscape 20mm");
                    return;
                }
            }
        }
        let (short, long) = paper.unwrap_or((
            now.width_twips.min(now.height_twips),
            now.width_twips.max(now.height_twips),
        ));
        let (width, height) = if landscape {
            (long, short)
        } else {
            (short, long)
        };
        let edit = DocEdit::SetPageSetup {
            section_index: None,
            width_twips: Some(width),
            height_twips: Some(height),
            landscape: Some(landscape),
            margin_top_twips: margin.map(|m| m as i32),
            margin_bottom_twips: margin.map(|m| m as i32),
            margin_left_twips: margin,
            margin_right_twips: margin,
            margin_header_twips: None,
            margin_footer_twips: None,
            margin_gutter_twips: None,
            different_first_page: None,
            page_num_start: PropChange::Keep,
            page_num_fmt: PropChange::Keep,
        };
        self.review_edit(edit, "Page setup updated".to_string(), "Page setup");
    }

    // ---- watermark and content controls -------------------------------------------------------

    /// `Alt+2`: asks for the watermark, starting from the one the document has.
    fn begin_watermark(&mut self) {
        if self.locked(Change::Structure) {
            return;
        }
        self.end_composition();
        let now = self.docx.watermark().map_or_else(String::new, |mark| {
            let mut spec = mark.text.clone();
            let color = mark.color.as_deref();
            if let Some(color) = color.filter(|c| !c.eq_ignore_ascii_case("C0C0C0")) {
                spec.push_str(&format!(" #{color}"));
            }
            if !mark.diagonal {
                spec.push_str(" horizontal");
            }
            if !mark.semitransparent {
                spec.push_str(" opaque");
            }
            spec
        });
        self.prompt = Some(Prompt::Watermark(now));
    }

    fn set_watermark(&mut self, spec: &str) {
        let action = parse_watermark(spec);
        let done = match &action {
            WatermarkAction::Set(mark) => format!("Watermark set: {}", mark.text),
            WatermarkAction::Clear if self.docx.watermark().is_none() => {
                self.status = "No watermark to clear".into();
                return;
            }
            WatermarkAction::Clear => "Watermark cleared".to_string(),
        };
        let edit = DocEdit::SetWatermark {
            section_index: None,
            action,
        };
        self.review_edit(edit, done, "Watermark");
    }

    /// `Alt+Q`: asks for the LaTeX of an equation to add to the active paragraph.
    fn begin_equation(&mut self) {
        if self.locked(Change::Structure) {
            return;
        }
        self.end_composition();
        self.prompt = Some(Prompt::Equation(String::new()));
    }

    /// Adds the equation `spec` to the paragraph that has the focus: in line with its text, or
    /// after a leading `display ` on a line of its own.
    fn insert_equation(&mut self, spec: &str) {
        let spec = spec.trim();
        let rest = spec.get(..8).filter(|p| p.eq_ignore_ascii_case("display "));
        let (latex, display) = match rest {
            Some(_) => (spec[8..].trim(), true),
            None => (spec, false),
        };
        if latex.is_empty() {
            self.status = "Equation: enter LaTeX (e.g. \\frac{a}{b})".into();
            return;
        }
        let edit = DocEdit::InsertEquation {
            path: self.live_path(self.focus()),
            latex: latex.to_string(),
            display,
        };
        self.review_edit(edit, format!("Equation added: {latex}"), "Equation");
    }

    /// The content control that has the keyboard, as an index into `docx().sdts()`; `None`
    /// while the text has it.
    pub fn control_focus(&self) -> Option<usize> {
        self.sdt
    }

    /// Whether the content control that has the keyboard is marked on paragraph `focus`: the
    /// one that holds it, or the one with the focus when the control's paragraph is not known.
    fn control_shown(&self, focus: Focus) -> bool {
        self.sdt
            .is_some_and(|idx| self.sdt_host(idx).is_none_or(|host| host == focus))
    }

    /// What the page raster shows of the focus: a selected image or a focused cell, and the
    /// marked content control with the caret it draws. A caret in plain text is drawn over it.
    fn painted_focus(&self) -> (Option<Focus>, Option<(Focus, usize)>) {
        let focus = self.focus();
        let shown = (!matches!(focus, Focus::Paragraph(_))).then_some(focus);
        (
            shown,
            self.control_shown(focus).then(|| (focus, self.caret())),
        )
    }

    /// The paragraph that holds content control `idx`: the one a control in the text is in,
    /// else the first one inside a control around blocks, else the first one of the cell that
    /// holds the control.
    fn sdt_host(&self, idx: usize) -> Option<Focus> {
        let target = self.docx.sdts().get(idx)?.target.as_str();
        let (host, _) = target.split_once("/sdt[")?;
        let under = |p: &ParaBlock, of: &str| {
            let rest = p
                .orig_path
                .as_deref()
                .and_then(|path| path.strip_prefix(of));
            rest.is_some_and(|rest| rest.starts_with('/'))
        };
        self.focus_of_orig_path(host)
            .or_else(|| self.doc.find_para(|p| under(p, target)))
            .or_else(|| self.doc.find_para(|p| host != "/body" && under(p, host)))
    }

    /// Whether the protection of the document refuses a new value for a content control. A
    /// document protected for forms lets that through, and nothing else.
    fn sdt_locked(&mut self) -> bool {
        self.locked(Change::Control)
    }

    /// What the status bar says of content control `idx`.
    fn sdt_label(&self, idx: usize) -> String {
        let all = self.docx.sdts();
        let Some(control) = all.get(idx) else {
            return String::new();
        };
        let (kind, keys) = match &control.kind {
            SdtKind::Checkbox { .. } => ("checkbox", "Space toggles"),
            SdtKind::Dropdown { .. } => ("list", "Space picks the next item"),
            SdtKind::Date { .. } => ("date", "Enter edits"),
            SdtKind::PlainText | SdtKind::RichText => ("text", "Enter edits"),
            SdtKind::Other(_) => ("control", "cannot be changed here"),
        };
        let name = control.alias.as_ref().or(control.tag.as_ref());
        let name = name.map_or_else(String::new, |name| format!(" \"{name}\""));
        let (nth, text) = (idx + 1, &control.text);
        let count = all.len();
        format!("Control {nth}/{count}: {kind}{name} [{text}] ({keys} · Tab next · Esc back)")
    }

    /// Gives content control `idx` the keyboard and brings its paragraph into view.
    fn focus_sdt(&mut self, idx: usize) {
        self.end_composition();
        self.sdt = Some(idx);
        if let Some(host) = self.sdt_host(idx) {
            self.jump_to_focus(host);
        }
        self.status = self.sdt_label(idx);
    }

    /// `Alt+4`: the first content control, or from one the next.
    fn next_sdt(&mut self, step: usize) {
        let count = self.docx.sdts().len();
        if count == 0 {
            self.status = "No content controls in document".into();
            return;
        }
        self.focus_sdt(self.sdt.map_or(0, |idx| (idx + step) % count));
    }

    /// A key while content control `idx` has the keyboard. `false` for a key that is not the
    /// control's: saving, undoing, panels and the other `Alt` and function keys work as ever.
    /// No other key reaches the text.
    fn sdt_key(&mut self, idx: usize, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let count = self.docx.sdts().len();
        match key.code {
            _ if key.modifiers.contains(KeyModifiers::ALT) => return false,
            KeyCode::F(_) => return false,
            KeyCode::Char(ch) if ctrl => {
                return !matches!(ch.to_ascii_lowercase(), 's' | 'z' | 'y' | 'q' | 'p');
            }
            KeyCode::Esc => {
                self.sdt = None;
                self.status = "Back in the text".into();
            }
            KeyCode::Up | KeyCode::BackTab => self.next_sdt(count - 1),
            KeyCode::Tab if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.next_sdt(count - 1);
            }
            KeyCode::Down | KeyCode::Tab => self.next_sdt(1),
            KeyCode::Char(' ') | KeyCode::Enter => {
                self.activate_sdt(idx, key.code == KeyCode::Enter);
            }
            _ => self.status = self.sdt_label(idx),
        }
        true
    }

    /// `Space` or `Enter` on content control `idx`: a checkbox turns, a list goes to its next
    /// item, and `Enter` asks for the text or the date of the others.
    fn activate_sdt(&mut self, idx: usize, enter: bool) {
        let Some(control) = self.docx.sdts().get(idx).cloned() else {
            return;
        };
        if self.sdt_locked() {
            return;
        }
        let shown = || match control.showing_placeholder {
            true => String::new(),
            false => control.text.clone(),
        };
        let value = match &control.kind {
            SdtKind::Checkbox { checked, .. } => SdtValue::Checkbox(!checked),
            SdtKind::Dropdown {
                options,
                selected_value,
            } => {
                let picked = |o: &bitefoundry_docx::SdtOption| match selected_value {
                    Some(value) => o.value == *value,
                    None => o.display_text == control.text,
                };
                let next = options.iter().position(picked).map_or(0, |at| at + 1);
                match options.get(next % options.len().max(1)) {
                    Some(item) => SdtValue::Dropdown(item.value.clone()),
                    None => {
                        self.status = "The list has no items".into();
                        return;
                    }
                }
            }
            SdtKind::Date { full_date, .. } if enter => {
                let day = full_date.as_deref().and_then(|date| date.get(..10));
                self.prompt = Some(Prompt::SdtValue {
                    selector: control.target,
                    value: day.unwrap_or_default().to_string(),
                });
                return;
            }
            SdtKind::PlainText | SdtKind::RichText if enter => {
                self.prompt = Some(Prompt::SdtValue {
                    value: shown(),
                    selector: control.target,
                });
                return;
            }
            _ => {
                self.status = self.sdt_label(idx);
                return;
            }
        };
        self.set_sdt_value(control.target, value);
    }

    /// Sets the value of content control `selector` as one undo step.
    fn set_sdt_value(&mut self, selector: String, value: SdtValue) {
        if self.sdt_locked() {
            return;
        }
        let edit = DocEdit::SetSdtValue { selector, value };
        if self
            .review_edit(edit, String::new(), "Content control")
            .is_some()
        {
            self.status = self.sdt.map_or_else(String::new, |idx| self.sdt_label(idx));
        }
    }

    /// `Enter` in the prompt of a text or date control.
    fn set_sdt_text(&mut self, selector: String, text: String) {
        let control = self.docx.sdts().iter().find(|c| c.target == selector);
        let value = match control.map(|c| &c.kind) {
            Some(SdtKind::Date { .. }) => SdtValue::Date {
                full_date: text.trim().to_string(),
                display_text: None,
            },
            _ => SdtValue::Text(text),
        };
        self.set_sdt_value(selector, value);
    }

    /// `Alt+E`: `header` or `footer` (a header when neither), then `first` or `even` for that
    /// slot, then the text, or `page`, `page-of-total`, `clear` or `inherit`.
    fn begin_note(&mut self, kind: NoteKind) {
        if self.locked(Change::Structure) {
            return;
        }
        self.end_composition();
        let chars = |p: &ParaBlock| p.text()[..p.caret()].chars().count();
        self.note_anchor = (self.live_path(self.focus()), self.para().map_or(0, chars));
        self.prompt = Some(match kind {
            NoteKind::Footnote => Prompt::Footnote(String::new()),
            NoteKind::Endnote => Prompt::Endnote(String::new()),
        });
    }

    fn add_note(&mut self, kind: NoteKind, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        let (path, at_char) = self.note_anchor.clone();
        let name = match kind {
            NoteKind::Footnote => "Footnote",
            NoteKind::Endnote => "Endnote",
        };
        let edit = DocEdit::AddNote {
            kind,
            path,
            at_char: Some(at_char),
            text: text.trim().to_string(),
        };
        self.review_edit(edit, format!("{name} added"), name);
    }

    /// A button of the notes panel; `[Edit]` and `[Del]` act on the picked note.
    fn note_action(&mut self, button: &str) {
        if self.locked(Change::Structure) {
            return;
        }
        let picked = self.docx.notes().get(self.note_selected);
        let picked = picked.map(|n| (n.kind, n.id, n.text.clone()));
        match (button, picked) {
            ("[+Fn]", _) => self.begin_note(NoteKind::Footnote),
            ("[+En]", _) => self.begin_note(NoteKind::Endnote),
            (_, None) => self.status = "No notes".to_string(),
            ("[Edit]", Some((kind, id, text))) => {
                self.end_composition();
                self.prompt = Some(Prompt::EditNote { kind, id, text });
            }
            ("[Rich]", Some((kind, id, _))) => self.rich_note(kind, id),
            ("[Del]", Some((kind, id, _))) => {
                let edit = DocEdit::DeleteNote { kind, id };
                self.review_edit(edit, "Note deleted".to_string(), "Delete");
            }
            _ => {}
        }
    }

    fn print(&mut self) {
        self.end_composition();
        self.status = tui::print_draft(
            self.desktop_enabled
                .then_some(bitefoundry_runtime::desktop::print_pdf),
            &mut self.print_files,
            &mut self.menu,
            |file| {
                crate::pdf::export_canvas_draft_to_pdf(
                    &mut self.doc.fonts,
                    &self.doc.blocks,
                    &self.docx,
                    self.path.as_deref(),
                    file,
                )
                .map(|_| ())
            },
        );
        if self.menu.is_some() {
            self.overlay_dirty = true;
        }
    }

    /// `Ctrl+P`: writes the document as it is on the canvas, unsaved edits included, to the PDF
    /// file `out`. The document itself and its undo history stay as they are.
    fn export_pdf(&mut self, out: &str) {
        let out = Path::new(out.trim().trim_matches('"'));
        let (doc, source) = (&mut self.doc, self.path.as_deref());
        let exported = crate::pdf::export_canvas_draft_to_pdf(
            &mut doc.fonts,
            &doc.blocks,
            &self.docx,
            source,
            out,
        );
        self.status = match exported {
            Ok(done) => format!("Exported PDF: {} ({} pages)", done.output, done.pages),
            Err(err) => format!("PDF export failed: {err}"),
        };
    }

    pub fn set_index(&mut self, index: Option<DocIndex>) {
        self.index = index;
    }

    pub fn file_scan_active(&self) -> bool {
        self.file_picker
            .as_ref()
            .is_some_and(FilePicker::is_scanning)
    }

    pub fn poll_file_scan(&mut self) -> bool {
        if let Some(status) = self.file_picker.as_mut().and_then(FilePicker::poll_scan) {
            self.status = status;
            return true;
        }
        false
    }

    fn set_panel(&mut self, panel: Option<Panel>) {
        self.bookmark_focused = panel == Some(Panel::Bookmarks);
        if panel.is_some() {
            self.find_focused = false;
        }
        self.mini_bar.dismiss();
        self.cancel_pan();
        let was_open = self.has_drawer();
        self.prompt_composer.flush();
        if matches!(panel, Some(Panel::Palette(_))) && !self.picker_open() {
            self.palette_backdrop = self.panel.take();
            self.panel = panel;
            return;
        }
        if matches!(self.panel, Some(Panel::Palette(_))) && panel.is_none() {
            self.panel = self.palette_backdrop.take();
            return;
        }
        self.palette_backdrop = None;
        self.file_picker = (panel == Some(Panel::Files))
            .then(|| FilePicker::for_path_with_index(self.path.as_deref(), self.index.clone()));
        self.panel = panel;
        self.sidebar_scroll = 0;
        if was_open != self.has_drawer() {
            self.relayout((self.vt.term_w, self.vt.term_h));
        }
    }

    fn toggle_panel(&mut self, panel: Panel) {
        self.end_composition();
        let same =
            self.panel.as_ref().map(std::mem::discriminant) == Some(std::mem::discriminant(&panel));
        self.set_panel((!same).then_some(panel));
    }

    fn drawer(&self) -> Option<&Panel> {
        match self.panel.as_ref() {
            Some(Panel::Palette(_)) => self.palette_backdrop.as_ref(),
            other => other,
        }
    }

    fn has_drawer(&self) -> bool {
        self.drawer().is_some()
    }

    fn relayout(&mut self, term: (u16, u16)) {
        let scroll = self.vt.scroll_y_px;
        let mut layout = CanvasLayoutRects::compute_pixel(
            term.0,
            term.1,
            self.ribbon_expanded,
            self.show_ruler,
            self.has_drawer(),
            self.drawer_width,
        );
        if self.banner().is_some() {
            layout = layout.with_banner();
        }
        let width = Some((self.vt.canvas_cols, self.vt.paper_w));
        let vt = viewport(term, self.caps, layout.doc, scroll, width);
        let cell_changed = (vt.cell_w, vt.cell_h) != (self.vt.cell_w, self.vt.cell_h);
        // The same screen keeps its hit targets and the frame it has.
        if layout == self.layout && !cell_changed {
            return;
        }
        self.anchor = Rect::ZERO;
        self.hits.clear();
        if let Some(pop) = &mut self.popover {
            pop.anchor = Rect::ZERO;
        }
        let old = std::mem::replace(&mut self.layout, layout).doc;
        self.chrome_dirty = true;
        self.overlay_dirty = true;
        if old == self.layout.doc && !cell_changed {
            self.vt.sidebar_w = self.layout.drawer.width;
            return;
        }
        self.doc_dirty = true;
        let relative = cell_changed.then(|| self.relative_y()).flatten();
        if cell_changed {
            self.ui_swash = SwashCache::new();
            self.ui_font_gen += 1;
        }
        // Pages take their widths from the sections; the text is wrapped again on the way back
        // to the continuous view.
        if vt.canvas_cols != self.vt.canvas_cols && self.view_mode == ViewMode::Continuous {
            self.doc.set_width(vt.text_w);
        }
        self.vt = vt;
        self.vt.sidebar_w = self.layout.drawer.width;
        self.clamp_scroll();
        if self.zoom_mode == ZoomMode::FitPage {
            self.center_sheet();
        } else if relative.is_some() {
            self.restore_y(relative);
        }
        self.cancel_pan();
    }

    /// Wraps the continuous text to the width of the view when a resize in the paginated view
    /// left it at another one.
    fn sync_doc_width(&mut self) {
        if self.view_mode == ViewMode::Continuous && self.doc.text_w != self.vt.text_w {
            self.doc.set_width(self.vt.text_w);
            self.doc_dirty = true;
        }
    }

    pub fn resize(&mut self, term_w: u16, term_h: u16) {
        if (term_w, term_h) != (self.vt.term_w, self.vt.term_h) {
            self.divider.cancel();
        }
        self.relayout((term_w, term_h));
    }

    // ---- sidebar ------------------------------------------------------------------------------

    fn sidebar(&self) -> (String, Vec<SidebarItem>, Option<usize>) {
        match self.drawer() {
            Some(Panel::Files) => {
                let Some(picker) = &self.file_picker else {
                    return Default::default();
                };
                let items = picker
                    .matches()
                    .into_iter()
                    .map(|entry| SidebarItem {
                        label: sanitize_terminal_inline(&entry.name).into_owned(),
                        target: None,
                    })
                    .collect();
                let title = match picker.mode {
                    FilePickerMode::Search => "Search [Tab:Dir]",
                    FilePickerMode::Browse if self.index.is_some() => "Open [Tab:Search]",
                    FilePickerMode::Browse => "Files",
                }
                .into();
                (title, items, Some(picker.selected))
            }
            Some(Panel::Bookmarks) => {
                let rows = self
                    .docx
                    .bookmarks()
                    .iter()
                    .map(|b| SidebarItem {
                        label: b.name.clone(),
                        target: b
                            .start_path
                            .as_deref()
                            .and_then(|path| self.focus_of_orig_path_or_outer_cell(path)),
                    })
                    .collect();
                ("Bookmarks".into(), rows, Some(self.bookmark_selected))
            }
            Some(Panel::Outline) => {
                // Bookmarks come after the headings; Word's own hidden ones (`_Toc..`) do not.
                let bookmarks = self.doc.blocks.iter().enumerate().flat_map(|(idx, block)| {
                    let names = match block {
                        CanvasBlock::Paragraph(p) => p.bookmarks.as_slice(),
                        CanvasBlock::Table(_) => &[],
                    };
                    let shown = names.iter().filter(|name| !name.starts_with('_'));
                    shown.map(move |name| SidebarItem {
                        label: format!("  #{name}"),
                        target: Some(Focus::Paragraph(idx)),
                    })
                });
                let items = self
                    .doc
                    .blocks
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, block)| match block {
                        CanvasBlock::Paragraph(p) => p.heading_level.map(|level| SidebarItem {
                            label: format!(
                                "{}{}",
                                "  ".repeat(usize::from(level.saturating_sub(1))),
                                p.text()
                            ),
                            target: Some(Focus::Paragraph(idx)),
                        }),
                        CanvasBlock::Table(_) => None,
                    })
                    .chain(bookmarks)
                    .collect();
                (" Outline".to_string(), items, None)
            }
            Some(Panel::Comments) => {
                let rows = self.threads().into_iter().map(|c| SidebarItem {
                    label: format!(
                        "{}{}{}: {}",
                        if c.parent_id.is_some() { "  ↳ " } else { "" },
                        if c.resolved { "[✓] " } else { "" },
                        c.author.as_deref().unwrap_or("?"),
                        c.text
                    ),
                    target: c
                        .anchor_path
                        .as_deref()
                        .and_then(|at| self.focus_of_orig_path(at)),
                });
                (
                    format!(" Comments ({})", self.docx.comments().len()),
                    rows.collect(),
                    Some(self.comment_selected),
                )
            }
            Some(Panel::Revisions) => {
                let revisions = self.revisions();
                let rows = revisions.iter().map(|r| {
                    let sign = match r.kind {
                        RevisionKind::Insert | RevisionKind::ParagraphMarkInsert => "+",
                        RevisionKind::Delete | RevisionKind::ParagraphMarkDelete => "-",
                        RevisionKind::MoveFrom => "←",
                        RevisionKind::MoveTo => "→",
                        RevisionKind::RunPropsChange => "~",
                        RevisionKind::ParagraphPropsChange => "¶~",
                        RevisionKind::TableRowInsert => "⊞+",
                        RevisionKind::TableRowDelete => "⊞-",
                        RevisionKind::TablePropsChange
                        | RevisionKind::TableGridChange
                        | RevisionKind::TablePropsExChange
                        | RevisionKind::TableRowPropsChange
                        | RevisionKind::TableCellPropsChange => "⊞~",
                        RevisionKind::SectionPropsChange => "§~",
                    };
                    let author = r.author.as_deref().unwrap_or("?");
                    // A revision of a whole row is at the row's first cell paragraph.
                    let in_row = |p: &ParaBlock| {
                        let rest = p.orig_path.as_deref()?.strip_prefix(r.path.as_str())?;
                        Some(rest.starts_with("/tc["))
                    };
                    let target = self
                        .focus_of_orig_path(&r.path)
                        .or_else(|| self.doc.find_para(|p| in_row(p) == Some(true)));
                    SidebarItem {
                        label: format!("#{} {sign} {author}: {}", r.id, r.text),
                        target,
                    }
                });
                (
                    format!(" Revisions ({})", revisions.len()),
                    rows.collect(),
                    Some(self.rev_selected),
                )
            }
            Some(Panel::Notes) => {
                let notes = self.docx.notes();
                let rows = notes.iter().map(|n| SidebarItem {
                    label: format!(
                        "[{}{}] {}",
                        if n.kind == NoteKind::Footnote {
                            "fn"
                        } else {
                            "en"
                        },
                        n.display_mark,
                        n.text
                    ),
                    target: n
                        .anchor_path
                        .as_deref()
                        .and_then(|at| self.focus_of_orig_path(at)),
                });
                (
                    format!(" Notes ({})", notes.len()),
                    rows.collect(),
                    Some(self.note_selected),
                )
            }
            Some(Panel::Fonts(picker)) => {
                let items = filter_families(&self.families, &picker.query)
                    .into_iter()
                    .map(|name| SidebarItem {
                        label: name.to_string(),
                        target: None,
                    })
                    .collect();
                ("Font".into(), items, Some(picker.selected))
            }
            Some(Panel::Styles(picker)) => {
                let items = picker
                    .matches()
                    .into_iter()
                    .map(|entry| SidebarItem {
                        label: entry.label(),
                        target: None,
                    })
                    .collect();
                ("Style".into(), items, Some(picker.selected))
            }
            Some(Panel::Palette(_)) => Default::default(),
            Some(Panel::Help) => {
                let items = KEYMAP
                    .iter()
                    .map(|line| SidebarItem {
                        label: if self.legacy_ctrl_equals_subscript && line.starts_with("Ctrl+=") {
                            "Ctrl+=        subscript".into()
                        } else {
                            (*line).to_string()
                        },
                        target: None,
                    })
                    .collect();
                (" Keys".to_string(), items, None)
            }
            Some(Panel::Stats) => {
                let stats = self.doc_stats();
                let items = [
                    ("Chars (incl. spaces):", stats.chars_with_spaces),
                    ("Chars (no spaces):   ", stats.chars_without_spaces),
                    ("Hangul chars:        ", stats.hangul_chars),
                    ("Words:               ", stats.words),
                    ("Paragraphs:          ", stats.paragraphs),
                    ("Tables:              ", stats.tables),
                ]
                .iter()
                .map(|(name, count)| SidebarItem {
                    label: format!("{name} {count}"),
                    target: None,
                })
                .collect();
                (" Stats".to_string(), items, None)
            }
            None => (String::new(), Vec::new(), None),
        }
    }

    /// The wheel over the panel, `Alt+PageUp` or `Alt+PageDown`: moves the picked row of a
    /// panel that has one by `by` rows and scrolls the rows of the others.
    fn sidebar_move(&mut self, by: isize) {
        if let Some(Panel::Palette(p)) = &mut self.panel {
            p.selected = p
                .selected
                .saturating_add_signed(by)
                .min(palette_matches(&p.query).len().saturating_sub(1));
            return;
        }
        let (_, items, _) = self.sidebar();
        let visible = usize::from(self.layout.drawer.height.saturating_sub(1));
        let last = items.len().saturating_sub(1);
        // The review panels pick a row below their buttons.
        let (row, max) = match &mut self.panel {
            Some(
                Panel::Fonts(FontPicker { selected, .. })
                | Panel::Styles(StylePicker { selected, .. }),
            ) => (selected, last),
            Some(Panel::Files) => match &mut self.file_picker {
                Some(picker) => (&mut picker.selected, last),
                None => return,
            },
            Some(Panel::Revisions) => (&mut self.rev_selected, last),
            Some(Panel::Comments) => (&mut self.comment_selected, last),
            Some(Panel::Notes) => (&mut self.note_selected, last),
            Some(Panel::Bookmarks) => (&mut self.bookmark_selected, last),
            _ => (
                &mut self.sidebar_scroll,
                items.len().saturating_sub(visible),
            ),
        };
        *row = row.saturating_add_signed(by).min(max);
    }

    fn sidebar_click(&mut self, item: usize) {
        let (_, items, _) = self.sidebar();
        if item >= items.len() {
            return;
        }
        match &mut self.panel {
            Some(Panel::Files) => return self.activate_file(item),
            Some(Panel::Fonts(picker)) => {
                picker.selected = item;
                return self.pick_font();
            }
            Some(Panel::Styles(picker)) => {
                picker.selected = item;
                return self.pick_style();
            }
            Some(Panel::Palette(picker)) => {
                picker.selected = item;
                return self.pick_command();
            }
            Some(Panel::Notes) => self.note_selected = item,
            Some(Panel::Comments) => self.comment_selected = item,
            Some(Panel::Revisions) => self.rev_selected = item,
            Some(Panel::Bookmarks) => self.bookmark_selected = item,
            _ => {}
        }
        if let Some(target) = items[item].target {
            self.jump_to_focus(target);
        }
    }

    fn activate_file(&mut self, idx: usize) {
        self.prompt_composer.flush();
        if let Some(path) = self.file_picker.as_mut().and_then(|p| p.activate(idx)) {
            self.request_open(path);
        }
    }

    fn request_open(&mut self, path: PathBuf) {
        self.set_panel(None);
        if self.dirty() {
            self.prompt = Some(Prompt::OpenConfirm(path));
        } else {
            self.open_file(path);
        }
    }

    fn open_file(&mut self, path: PathBuf) {
        match crate::ops::open(&path) {
            Ok(docx) => {
                let view = CanvasViewState {
                    view_mode: self.view_mode,
                    zoom_mode: self.zoom_mode,
                    show_ruler: self.show_ruler,
                    ribbon_expanded: self.ribbon_expanded,
                    drawer_width: self.drawer_width,
                    hangul_mode: self.hangul_mode,
                    legacy_ctrl_equals_subscript: self.legacy_ctrl_equals_subscript,
                    theme_id: self.theme_id.clone(),
                    toolbar_mode: self.toolbar_mode,
                    dark_paper: self.dark_paper,
                    show_invisibles: self.show_invisibles,
                    track_all_changes: self.track_all_changes,
                    ..CanvasViewState::default()
                };
                let status = format!(
                    "Opened {}",
                    sanitize_terminal_inline(&crate::ops::shown(&path))
                );
                if let Some(index) = &self.index {
                    let _ = index.record_open(&path);
                }
                self.replace_document(docx, path, view, status);
                self.disk.reopened = true;
            }
            Err(err) => {
                self.status =
                    sanitize_terminal_inline(&format!("Open failed: {err:#}")).into_owned()
            }
        }
    }

    // ---- font picker --------------------------------------------------------------------------

    /// `F5` or `Ctrl+Shift+F`: the installed fonts.
    fn toggle_fonts(&mut self) {
        if !self.locked(Change::Format) {
            self.toggle_panel(Panel::Fonts(FontPicker::default()));
        }
    }

    fn pick_font(&mut self) {
        let Some(Panel::Fonts(picker)) = &self.panel else {
            return;
        };
        let chosen = filter_families(&self.families, &picker.query)
            .get(picker.selected)
            .map(|name| (*name).to_string());
        self.set_panel(None);
        if let Some(name) = chosen {
            self.status = format!("Font: {name}");
            self.apply_style(|run| run.font = Some(name.clone()));
        }
    }

    /// `F7`: the styles of the document, with that of the paragraph in focus picked.
    fn toggle_styles(&mut self) {
        if self.locked(Change::Style) {
            return;
        }
        self.doc.active = self.focus();
        let picker = StylePicker::new(
            self.docx.styles(),
            self.docx.char_styles(),
            self.doc.active_style_id(),
        );
        self.toggle_panel(Panel::Styles(picker));
    }

    /// Apply a paragraph style or restyle the chosen character range.
    fn pick_style(&mut self) {
        let Some(Panel::Styles(picker)) = &self.panel else {
            return;
        };
        let chosen = picker.matches().get(picker.selected).copied().cloned();
        self.set_panel(None);
        let Some(entry) = chosen else {
            return;
        };
        self.apply_entry(entry);
    }

    fn apply_entry(&mut self, entry: picker::StyleEntry) {
        self.status = format!("Style: {}", entry.name);
        if entry.character {
            self.character_style((!entry.id.is_empty()).then_some(entry.id));
        } else {
            self.edit_active(|doc| doc.set_active_style_id(entry.id, entry.heading_level));
        }
    }

    /// `Ctrl+Shift+P` or `F9`: every command of the canvas, to search by name.
    fn toggle_palette(&mut self) {
        self.toggle_panel(Panel::Palette(PalettePicker::default()));
    }

    /// Closes the palette before dispatching, so a command may open its own prompt.
    fn pick_command(&mut self) {
        let Some(Panel::Palette(picker)) = &self.panel else {
            return;
        };
        let chosen = palette_matches(&picker.query).get(picker.selected).copied();
        self.set_panel(None);
        if let Some(entry) = chosen {
            self.dispatch_command(entry.ribbon_command());
        }
    }

    /// Each picker edits a filter and highlights one of its matches.
    fn picker_key(&mut self, key: KeyEvent) {
        let (close, len, query, selected) = match &mut self.panel {
            Some(Panel::Files) => {
                let Some(p) = &mut self.file_picker else {
                    return;
                };
                if key.code == KeyCode::Tab {
                    self.prompt_composer.flush();
                    return p.toggle_mode();
                }
                if matches!(key.code, KeyCode::Char('r' | 'R'))
                    && key.modifiers.contains(KeyModifiers::CONTROL)
                {
                    return p.trigger_index_dir();
                }
                if key.code == KeyCode::Backspace
                    && p.query.is_empty()
                    && p.mode == FilePickerMode::Browse
                {
                    self.prompt_composer.flush();
                    return p.up();
                }
                if key.code == KeyCode::Enter {
                    let idx = p.selected;
                    return self.activate_file(idx);
                }
                let close = matches!(key.code, KeyCode::Char('o' | 'O'))
                    && key.modifiers.contains(KeyModifiers::CONTROL);
                (close, p.matches().len(), &mut p.query, &mut p.selected)
            }
            Some(Panel::Fonts(p)) => (
                key.code == KeyCode::F(5),
                filter_families(&self.families, &p.query).len(),
                &mut p.query,
                &mut p.selected,
            ),
            Some(Panel::Styles(p)) => (
                key.code == KeyCode::F(7),
                p.matches().len(),
                &mut p.query,
                &mut p.selected,
            ),
            Some(Panel::Palette(p)) => (
                key.code == KeyCode::F(9),
                palette_matches(&p.query).len(),
                &mut p.query,
                &mut p.selected,
            ),
            _ => return,
        };
        match key.code {
            KeyCode::Esc => self.set_panel(None),
            _ if close => self.set_panel(None),
            KeyCode::Enter => match self.panel {
                Some(Panel::Styles(_)) => self.pick_style(),
                Some(Panel::Palette(_)) => self.pick_command(),
                _ => self.pick_font(),
            },
            KeyCode::Up => *selected = selected.saturating_sub(1),
            KeyCode::Down => *selected = (*selected + 1).min(len.saturating_sub(1)),
            _ => {
                if !edit_line(
                    query,
                    key,
                    self.hangul_mode.then_some(&mut self.prompt_composer),
                ) {
                    return;
                }
                *selected = 0;
                if let Some(picker) = &mut self.file_picker {
                    picker.refresh_search();
                }
            }
        }
    }

    /// `Alt+B`: gives the paragraph in focus the borders, shading or tab stop that `spec` asks
    /// for, or takes them off, as one undo step.
    fn set_para_box(&mut self, spec: &str) {
        let tabs = self.para().map(|p| p.tabs.clone()).unwrap_or_default();
        let Some((borders, shading, tabs)) = parse_para_box(spec, tabs) else {
            self.status = BOX_USAGE.to_string();
            return;
        };
        let changed = self.edit_active(|doc| doc.set_active_para_box(borders, shading, tabs));
        self.status = if changed {
            "Paragraph box updated".to_string()
        } else {
            "Paragraph box unchanged".to_string()
        };
    }

    // ---- prompts, find, save ------------------------------------------------------------------

    fn prompt_key(&mut self, key: KeyEvent) {
        // Only typing and Backspace carry on with the syllable being composed.
        if !matches!(key.code, KeyCode::Char(_) | KeyCode::Backspace) {
            self.prompt_editor.flush();
        }
        match (self.prompt.take(), key.code) {
            (Some(Prompt::Quit), KeyCode::Char('s' | 'S')) => match self.path.clone() {
                Some(path) => {
                    self.quit_after_save = true;
                    self.save_in_place(path);
                }
                None => {
                    self.quit_after_save = true;
                    self.prompt = Some(Prompt::SaveAs(String::new()));
                }
            },
            (Some(Prompt::Quit), KeyCode::Char('d' | 'D')) => self.exit = Some(ExitRequest::Quit),
            (Some(Prompt::Quit), KeyCode::Esc) => {}
            (Some(Prompt::Quit), _) => self.prompt = Some(Prompt::Quit),
            (Some(_), KeyCode::Esc) => self.cancel_save(),
            (Some(Prompt::OpenConfirm(path)), KeyCode::Char('y' | 'Y'))
                if (key.modifiers - KeyModifiers::SHIFT).is_empty() =>
            {
                self.open_file(path)
            }
            (Some(Prompt::OpenConfirm(_)), _) => {}
            (Some(Prompt::ReloadConfirm), KeyCode::Char('y' | 'Y')) => {
                self.reload();
            }
            (Some(Prompt::ReloadConfirm), KeyCode::Char('r' | 'R')) if self.external_change => {
                self.reload();
            }
            (Some(Prompt::ReloadConfirm), KeyCode::Char('k' | 'K')) if self.external_change => {
                self.disk.keep_my_edits();
                self.external_change = false;
                self.follow_banner();
                self.status = studio_collab::KEPT.into();
            }
            (Some(Prompt::OverwriteExternal), KeyCode::Char('o' | 'O')) => {
                if let Some(path) = self.path.clone() {
                    self.save(path);
                    if self.form_dialog.is_none() {
                        self.quit_if_saved();
                    }
                }
            }
            (Some(Prompt::OverwriteExternal), KeyCode::F(10)) => {
                self.cancel_save();
                self.reload_from_disk();
            }
            (Some(Prompt::OverwriteSaveAs(path)), KeyCode::Char('y' | 'Y')) => {
                self.write_document(path, false);
                self.quit_if_saved();
            }
            (
                Some(
                    Prompt::ReloadConfirm | Prompt::OverwriteExternal | Prompt::OverwriteSaveAs(_),
                ),
                _,
            ) => self.cancel_save(),
            (Some(Prompt::SaveAs(name)), KeyCode::Enter) => {
                if name.trim().is_empty() {
                    self.prompt = Some(Prompt::SaveAs(name));
                    return;
                }
                self.save_as(name.trim());
            }
            (Some(Prompt::Table(size)), KeyCode::Enter) => self.insert_table(&size),
            (Some(Prompt::Image(path)), KeyCode::Enter) => self.insert_image(&path),
            (Some(Prompt::Hyperlink(url)), KeyCode::Enter) => self.set_hyperlink(&url),
            (Some(Prompt::Comment(text)), KeyCode::Enter) => {
                if !text.trim().is_empty() {
                    let (start_path, start_char, end_path, end_char) = self.comment_anchor.clone();
                    let edit = DocEdit::AddComment {
                        start_path,
                        start_char,
                        end_path,
                        end_char,
                        text: text.trim().to_string(),
                    };
                    self.review_edit(edit, "Comment added".to_string(), "Comment");
                }
            }
            (Some(Prompt::EditComment { id, text }), KeyCode::Enter) => {
                self.review_edit(
                    DocEdit::EditComment { id, text },
                    "Comment updated".into(),
                    "Edit",
                );
            }
            (Some(Prompt::CommentReply { parent_id, text }), KeyCode::Enter) => {
                if !text.trim().is_empty() {
                    let text = text.trim().to_string();
                    let edit = DocEdit::ReplyComment { parent_id, text };
                    self.review_edit(edit, "Reply added".to_string(), "Reply");
                }
            }
            (Some(Prompt::Run(p)), KeyCode::Enter) => self.submit_run(*p),
            (Some(Prompt::Run(mut p)), KeyCode::Up | KeyCode::Down) => {
                p.step(key.code == KeyCode::Down);
                self.prompt = Some(Prompt::Run(p));
                self.prompt_editor = fresh_prompt_editor();
            }
            (Some(Prompt::PageSetup(spec)), KeyCode::Enter) => self.set_page_setup(&spec),
            (Some(Prompt::Footnote(text)), KeyCode::Enter) => {
                self.add_note(NoteKind::Footnote, &text);
            }
            (Some(Prompt::Endnote(text)), KeyCode::Enter) => {
                self.add_note(NoteKind::Endnote, &text);
            }
            (Some(Prompt::EditNote { kind, id, text }), KeyCode::Enter) => {
                let text = text.trim().to_string();
                let edit = DocEdit::EditNote { kind, id, text };
                self.review_edit(edit, "Note updated".to_string(), "Note");
            }
            (Some(Prompt::ExportPdf(path)), KeyCode::Enter) => self.export_pdf(&path),
            (Some(Prompt::ParagraphBox(spec)), KeyCode::Enter) => self.set_para_box(&spec),
            (Some(Prompt::Watermark(spec)), KeyCode::Enter) => self.set_watermark(&spec),
            (Some(Prompt::Equation(spec)), KeyCode::Enter) => self.insert_equation(&spec),
            (Some(Prompt::SdtValue { selector, value }), KeyCode::Enter) => {
                self.set_sdt_text(selector, value);
            }
            (Some(Prompt::TableAction), KeyCode::Char(ch)) => {
                self.table_action(ch.to_ascii_lowercase());
            }
            (Some(mut prompt), _) => {
                // A table size is digits and an `x`, a link is a URL, a page setup is paper
                // names and a paragraph box is keywords: never Hangul.
                let latin = matches!(
                    prompt,
                    Prompt::Table(_)
                        | Prompt::Hyperlink(_)
                        | Prompt::PageSetup(_)
                        | Prompt::ParagraphBox(_)
                        | Prompt::Equation(_)
                );
                if let Some(text) = prompt.field() {
                    self.prompt_editor.hangul = self.hangul_mode && !latin;
                    self.prompt_editor.edit(text, key, true);
                }
                self.prompt = Some(prompt);
            }
            (None, _) => {}
        }
    }

    // ---- tables and images --------------------------------------------------------------------

    /// Inserts an empty table of `size` (`rows x cols`; `2x3` when blank) after the active
    /// block and moves into its first cell.
    fn insert_table(&mut self, size: &str) {
        let size = if size.trim().is_empty() {
            "2x3"
        } else {
            size.trim()
        };
        let count = |text: &str| text.trim().parse::<usize>().ok().filter(|&n| n > 0);
        let parsed = size.split_once(['x', 'X']);
        let Some((rows, cols)) = parsed.and_then(|(r, c)| count(r).zip(count(c))) else {
            self.status = format!("Table size \"{size}\" is not rows x cols, such as 2x3");
            return;
        };
        if cols > 63 || rows.saturating_mul(cols) > 50_000 {
            self.status = "Table limit is 63 columns and 50,000 cells".into();
            return;
        }
        if let Some((path, _)) = self.story_position() {
            let edit = DocEdit::InsertTable {
                after_path: Some(path),
                rows,
                cols,
            };
            if let Err(e) = self.story_apply(vec![edit]) {
                self.status = e;
            }
            return;
        }
        self.begin_edit(false);
        let at = (self.active + 1).min(self.doc.blocks.len());
        self.doc.insert_table(at, rows, cols);
        self.clear_multi();
        self.table_hover = None;
        self.place(Focus::Cell {
            block: at,
            row: 0,
            col: 0,
            para: 0,
        });
        self.status = format!("Inserted a {rows}x{cols} table");
        self.after_move();
    }

    /// One key of the `Alt+T` menu, acting on the focused cell's row, column or table.
    fn table_action(&mut self, key: char) {
        let Focus::Cell {
            block, row, col, ..
        } = self.focus()
        else {
            return;
        };
        let merged = self.doc.table(block).is_some_and(|t| t.has_merged_cells);
        match key {
            'c' | 'x' | 'r' | 'd' if merged || self.cells.is_some() => {
                return self.table_command(match key {
                    'c' => Cmd::ColumnRight,
                    'x' => Cmd::DeleteColumn,
                    'r' => Cmd::RowBelow,
                    _ => Cmd::DeleteRow,
                })
            }
            'n' => {
                self.prompt = Some(Prompt::Table(String::new()));
                return;
            }
            'h' | 'v' | 'm' | 'p' => return self.cell_action(key, block, row, col),
            'd' | 'x' if self.deletes_images(key, block, row, col) => {
                return self.delete_in_file(key, block, row, col);
            }
            'r' | 'd' | 'c' | 'x' => self.begin_edit(false),
            _ => {
                self.prompt = Some(Prompt::TableAction);
                return;
            }
        }
        match key {
            'r' => {
                self.doc.table_add_row(block, row + 1);
                self.cell = (row + 1, col, 0);
            }
            'd' => self.doc.table_delete_row(block, row),
            'c' => {
                self.doc.table_add_col(block, col + 1);
                self.cell = (row, col + 1, 0);
            }
            _ => self.doc.table_delete_col(block, col),
        }
        self.clear_multi();
        self.table_hover = None;
        self.clamp_focus();
        self.after_move();
    }

    /// Whether `D` or `X` of the `Alt+T` menu at cell `(row, col)` deletes a row or a column
    /// that shows an image, in a cell or in a table nested in one.
    fn deletes_images(&self, key: char, block: usize, row: usize, col: usize) -> bool {
        let Some(table) = self.doc.table(block) else {
            return false;
        };
        let mut cells = table.rows.iter().enumerate().flat_map(|(r, cells)| {
            let cells = cells.cells.iter().enumerate();
            cells.filter(move |(c, _)| if key == 'd' { r == row } else { *c == col })
        });
        cells.any(|(_, cell)| cell.has_images())
    }

    /// `D` or `X` of the `Alt+T` menu on a row or a column that shows an image: deleted in the
    /// file itself as one undo step, which keeps the file as it was and so its drawings.
    fn delete_in_file(&mut self, key: char, block: usize, row: usize, col: usize) {
        let Some(table) = self.doc.table(block) else {
            return;
        };
        let is_table = |b: &&CanvasBlock| matches!(b, CanvasBlock::Table(_));
        let nth = self.doc.blocks[..=block].iter().filter(is_table).count();
        let table_path = format!("/body/tbl[{nth}]");
        let left = if key == 'd' {
            table.rows.len()
        } else {
            table.col_ids.len()
        };
        let edit = match (left, key) {
            (1, _) => DocEdit::DeleteTable { path: table_path },
            (_, 'd') => DocEdit::TableDeleteRow {
                table_path,
                row: row + 1,
            },
            _ => DocEdit::TableDeleteCol {
                table_path,
                col: col + 1,
            },
        };
        if let Err(err) = self.apply_semantic_edit(edit) {
            self.status = format!("Table not changed: {err}");
        }
    }

    /// `H`, `V`, `M` and `P` of the `Alt+T` menu: shades, aligns, merges or splits the focused
    /// cell in the file itself, as one undo step.
    fn cell_action(&mut self, key: char, block: usize, row: usize, col: usize) {
        let Some(table) = self.doc.table(block) else {
            return;
        };
        let is_table = |b: &&CanvasBlock| matches!(b, CanvasBlock::Table(_));
        let nth = self.doc.blocks[..=block].iter().filter(is_table).count();
        let table_path = format!("/body/tbl[{nth}]");
        let cell_path = format!("{table_path}/tr[{}]/tc[{}]", row + 1, col + 1);
        let (f, cell) = (table.footprint(row, col), &table.rows[row].cells[col]);
        let (edit, done) = match key {
            'h' => {
                let at = SHADINGS.iter().position(|s| {
                    cell.shading
                        .as_deref()
                        .is_some_and(|c| c.eq_ignore_ascii_case(s))
                });
                let next = SHADINGS.get(at.map_or(0, |i| i + 1));
                let edit = DocEdit::TableStyleCell {
                    margins: None,
                    text_direction: None,
                    no_wrap: None,
                    cell_path,
                    shading: next.map_or(PropChange::Clear, |s| PropChange::Set((*s).to_string())),
                    v_align: PropChange::Keep,
                    borders: None,
                };
                (edit, format!("Cell shading: {}", next.unwrap_or(&"none")))
            }
            'v' => {
                let (next, name) = match cell.v_align {
                    Some(CellVAlign::Center) => (CellVAlign::Bottom, "bottom"),
                    Some(CellVAlign::Bottom) => (CellVAlign::Top, "top"),
                    _ => (CellVAlign::Center, "center"),
                };
                let edit = DocEdit::TableStyleCell {
                    margins: None,
                    text_direction: None,
                    no_wrap: None,
                    cell_path,
                    shading: PropChange::Keep,
                    v_align: PropChange::Set(next),
                    borders: None,
                };
                (edit, format!("Cell aligned: {name}"))
            }
            'm' => {
                if col + 1 >= table.rows[row].cells.len() {
                    self.status = "No cell to the right to merge with".into();
                    return;
                }
                let right = table.footprint(row, col + 1);
                let edit = DocEdit::TableMergeCells {
                    table_path,
                    start_row: f.row_start + 1,
                    start_col: f.col_start + 1,
                    end_row: f.row_start + f.row_span,
                    end_col: right.col_start + right.col_span,
                };
                (edit, "Cells merged".to_string())
            }
            _ => {
                let edit = DocEdit::TableSplitCell {
                    table_path,
                    row: f.row_start + 1,
                    col: f.col_start + 1,
                };
                (edit, "Cell split".to_string())
            }
        };
        self.status =
            match self.apply_edits_with_options(&self.expand_cells(edit), self.edit_options()) {
                Ok(_) => done,
                Err(err) => format!("Table not changed: {err}"),
            };
    }

    /// `Ctrl+Right` / `Ctrl+Left` on a selected image: scales it by `factor` in the file itself,
    /// keeping its proportions, as one undo step. The image stays selected.
    fn select_object(&mut self, o: layout::RenderedObjectHit) {
        let block = o.block_idx;
        if let Some(d) = o.drawing_index {
            if let Some(image_idx) = self
                .doc
                .para(block)
                .and_then(|p| p.images.iter().position(|i| i.drawing_index == d))
            {
                self.set_focus(Focus::Image { block, image_idx });
                self.object = Some(o);
            } else if let Some(f) = self.focus_of_orig_path(&o.orig_para_path) {
                self.set_focus(f);
            }
        } else {
            self.set_focus(
                self.focus_of_orig_path(&o.orig_para_path)
                    .unwrap_or(Focus::Paragraph(block)),
            );
            self.status = o.engine_target.clone();
            self.object = Some(o);
        }
        self.ribbon
            .sync_focus_context(self.ribbon_snapshot().focus_context, true);
        self.sync_ribbon();
    }
    fn resize_image(&mut self, (width_emu, height_emu): (u64, u64)) {
        if let Focus::Image { block, image_idx } = self.focus() {
            let edit = DocEdit::ResizeImage {
                path: self.live_path(self.focus()),
                drawing_index: self.live_drawing(block, image_idx),
                width_emu,
                height_emu,
            };
            self.review_edit(edit, "Image resized".into(), "Image");
        }
    }

    fn resize_selected_image(&mut self, factor: f64) {
        if self.locked(Change::Structure) {
            return;
        }
        let Focus::Image { block, image_idx } = self.focus() else {
            return;
        };
        let Some(img) = self.doc.para(block).and_then(|p| p.images.get(image_idx)) else {
            return;
        };
        let width_emu = ((img.width_emu as f64) * factor).round().max(1.0) as u64;
        let height = u128::from(width_emu) * u128::from(img.height_emu);
        let height_emu = (height / u128::from(img.width_emu.max(1))).max(1) as u64;
        let edit = DocEdit::ResizeImage {
            path: self.live_path(self.focus()),
            drawing_index: self.live_drawing(block, image_idx),
            width_emu,
            height_emu,
        };
        // 36,000 EMU are one millimetre.
        let mm = |emu: u64| (emu as f64 / 36_000.0).round();
        self.status = match self.apply_semantic_edit(edit) {
            Ok(_) => format!("Image resized: {}x{} mm", mm(width_emu), mm(height_emu)),
            Err(err) => format!("Image not resized: {err}"),
        };
    }

    fn read_image(raw: &str) -> Result<(PathBuf, Vec<u8>, Option<String>)> {
        let path = crate::ops::PathScope::default().resolve(raw.trim().trim_matches('"'))?;
        let name = path.file_stem().map(|s| s.to_string_lossy().into_owned());
        let bytes = std::fs::read(&path)?;
        Ok((path, bytes, name))
    }

    /// Insert a picture in a paragraph of its own after the active block.
    fn insert_image(&mut self, path: &str) {
        let (path, bytes, name) = match Self::read_image(path) {
            Ok(image) => image,
            Err(err) => {
                self.status = format!("Image not inserted: {err}");
                return;
            }
        };
        self.status = match self.add_picture(bytes, name, None) {
            Ok(()) => format!("Inserted image {}", path.display()),
            Err(err) => format!("Image not inserted: {err}"),
        };
    }

    fn add_picture(
        &mut self,
        bytes: Vec<u8>,
        name: Option<String>,
        size: Option<(u64, u64)>,
    ) -> Result<(), String> {
        let before = self.snapshot();
        let at = (self.active + 1).min(self.doc.blocks.len());
        self.doc.insert_image(at, bytes, name, size)?;
        self.clear_multi();
        self.table_hover = None;
        self.undo.record(before);
        self.touch();
        self.typing = false;
        self.place(Focus::Image {
            block: at,
            image_idx: 0,
        });
        self.after_move();
        Ok(())
    }

    /// Selects the next (or previous) occurrence of `query` in the body paragraphs and table
    /// cells, ignoring ASCII case, wrapping round.
    fn matches_in(&self, text: &str) -> Vec<usize> {
        let Some(bar) = &self.find_bar else {
            return vec![];
        };
        if bar.query.is_empty() {
            return vec![];
        }
        let (mut text, mut query) = (text.to_owned(), bar.query.clone());
        if !bar.case_sensitive {
            text.make_ascii_lowercase();
            query.make_ascii_lowercase();
        }
        let word = |c: char| c.is_alphanumeric() || c == '_';
        text.match_indices(&query)
            .filter_map(|(i, _)| {
                (!bar.whole_word
                    || !(text[..i].chars().next_back().is_some_and(word)
                        || text[i + query.len()..].chars().next().is_some_and(word)))
                .then_some(i)
            })
            .collect()
    }

    fn find_action(&mut self, action: FindAction) {
        use FindAction::*;
        match action {
            Close => {
                self.find_bar = None;
                self.find_focused = false;
                return;
            }
            Pending => return,
            Replace | ReplaceAll if self.locked(Change::Text) => return,
            _ => {}
        }
        let bar = self.find_bar.as_ref().unwrap();
        let (query, replacement) = (bar.query.clone(), bar.replacement.clone());
        if action == ReplaceAll {
            self.replace_all(&query, &replacement);
        }
        if action == Replace
            && self.para().is_some_and(|p| {
                p.selection().is_some_and(|(a, b)| {
                    b - a == query.len() && self.matches_in(&p.text()).contains(&a)
                })
            })
        {
            self.begin_edit(false);
            self.insert(&replacement);
        }
        let places = self.doc.para_focuses();
        let mut hits = vec![];
        for (i, &at) in places.iter().enumerate() {
            if let Some(p) = self.doc.para_at(at) {
                hits.extend(self.matches_in(&p.text()).into_iter().map(|j| (i, j)));
            }
        }
        let bar = self.find_bar.as_mut().unwrap();
        bar.total = hits.len();
        bar.current = 0;
        if matches!(action, Changed | ReplaceAll) || query.is_empty() {
            return;
        }
        let forward = action != Previous;
        let focus = match self.focus() {
            Focus::Image { block, .. } => Focus::Paragraph(block),
            at => at,
        };
        let selection = self.para().and_then(ParaBlock::selection);
        let here = (
            places.iter().position(|&at| at == focus).unwrap_or(0),
            selection.map_or(self.caret(), |s| s.0),
        );
        // A match that starts at the bare caret is the next one; a selected match is passed.
        let ahead = |h: &&(usize, usize)| **h > here || (selection.is_none() && **h == here);
        let hit = if forward {
            hits.iter().find(ahead).or(hits.first())
        } else {
            hits.iter().rev().find(|&&h| h < here).or(hits.last())
        };
        match hit.copied() {
            Some((i, at)) => {
                self.find_bar.as_mut().unwrap().current = hits.binary_search(&(i, at)).unwrap() + 1;
                self.set_focus(places[i]);
                if let Some(p) = self.para_mut() {
                    p.select(at, at + query.len());
                }
                self.after_move();
                self.status = format!("{} matches", hits.len());
            }
            None => self.status = format!("No match for \"{query}\""),
        }
    }

    /// Replaces every match of `find` in the body paragraphs and table cells as one undo step.
    fn replace_all(&mut self, find: &str, replace: &str) {
        if find.is_empty() {
            return;
        }

        let mut count = 0;
        for at in self.doc.para_focuses() {
            let text = self
                .doc
                .para_at(at)
                .map(ParaBlock::text)
                .unwrap_or_default();
            let hits = self.matches_in(&text);
            // Back to front, so the offsets still to come stay valid.
            for &start in hits.iter().rev() {
                if count == 0 {
                    self.end_composition();
                    self.begin_edit(false);
                }
                count += 1;
                let style = self.doc.para_at(at).map(|p| p.style_at(start + 1));
                self.doc.delete(at, start, start + find.len());
                self.doc
                    .insert(at, start, replace, &style.unwrap_or_default());
            }
        }
        if count > 0 {
            self.clear_multi();
            self.table_hover = None;
        }
        self.status = match count {
            0 => format!("No match for \"{find}\""),
            n => format!("Replaced {n} occurrences"),
        };
        self.after_move();
    }

    /// Writes the document to `dst`, then continues from the saved file. A failed save changes
    /// nothing: the edits and the previous baseline stay.
    pub fn save(&mut self, dst: PathBuf) {
        let dst = match crate::ops::PathScope::default().resolve(&dst.to_string_lossy()) {
            Ok(p) => p,
            Err(e) => {
                self.status = e.to_string();
                return;
            }
        };
        if self.originally_signed
            && self
                .path
                .as_deref()
                .is_some_and(|p| crate::ops::same_file(p, &dst))
        {
            if !self.dirty() {
                self.disk.saving_as = false;
                self.status = "Signed original unchanged".into();
                return;
            }
            self.open_dialog(DialogKind::SignedSave);
            return;
        }
        self.write_document(dst, false);
    }

    /// Save As: a link or anything but a regular file is refused, the document's own file is
    /// saved in place, and another file that exists is replaced only after asking.
    fn save_as(&mut self, raw: &str) {
        let dst = match crate::ops::PathScope::default().resolve_write(raw) {
            Ok(dst) => dst,
            Err(e) => {
                self.status = e.to_string();
                self.quit_after_save = false;
                return;
            }
        };
        if let Some(path) = self.path.clone().filter(|p| crate::ops::same_file(p, &dst)) {
            self.disk.saving_as = true;
            return self.save_in_place(path);
        }
        if std::fs::symlink_metadata(&dst).is_ok() {
            self.end_composition();
            self.prompt = Some(Prompt::OverwriteSaveAs(dst));
            return;
        }
        self.write_document(dst, true);
        self.quit_if_saved();
    }

    /// Writes the document to `dst`; with `new_file`, only when nothing is there yet.
    fn write_document(&mut self, dst: PathBuf, new_file: bool) {
        let saving_as = std::mem::take(&mut self.disk.saving_as);
        self.end_composition();
        let edits = diff_to_edits_with(&self.baseline, &self.doc, self.track_all_changes);
        let opts = self.edit_options();
        let was_overlaid = self.docx.has_overlay();
        // The saved document is the one the written bytes hold; the file is not read back.
        let saved = (|| -> anyhow::Result<_> {
            let (saved, bytes, outcome, patch_empty) =
                self.docx.prepare_saved_edits(&dst, &edits, &opts)?;
            // Saving makes no folders, as the engine's own save did not.
            let folder = dst.parent().filter(|p| !p.as_os_str().is_empty());
            if let Some(folder) = folder.filter(|p| !p.is_dir()) {
                anyhow::bail!("no folder {}", folder.display());
            }
            if new_file {
                crate::ops::write_new(&dst, &bytes)?;
            } else {
                crate::ops::write_replacing(&dst, &bytes)?;
            }
            Ok((saved, bytes, outcome, patch_empty))
        })();
        match saved {
            Ok((saved, bytes, outcome, patch_empty)) => {
                let stripped = outcome.signature_stripped
                    || (self.originally_signed && !self.docx.outline().digitally_signed);
                let scalar = self.at_char(self.focus(), self.caret());
                // An empty patch leaves the body, so the blocks and their baseline, as they are.
                let new_package = !patch_empty || outcome.signature_stripped;
                let ids_kept = !new_package || {
                    let (baseline, kept) = self.doc.rebase(&saved);
                    if !kept {
                        self.undo.clear();
                    }
                    self.baseline = baseline;
                    kept
                };
                self.docx = saved;
                if new_package {
                    self.touch();
                    self.saved_parent =
                        (ids_kept && !self.track_all_changes).then_some(self.working_epoch);
                    self.advance_epoch();
                } else {
                    self.dirty_cache.set(None);
                }
                if new_package || was_overlaid {
                    self.working_doc = Some(Arc::new(self.docx.snapshot()));
                    self.baseline_arc = Some(Arc::new(self.baseline.clone()));
                }
                self.saved_epoch = self.working_epoch;
                self.originally_signed = self.docx.outline().digitally_signed;
                if let Some(index) = &self.index {
                    let _ = index.upsert_file(&dst);
                }
                self.path = Some(dst);
                self.disk_stamp = self.path.as_deref().and_then(FileStamp::capture);
                self.disk.saving_as = saving_as;
                self.disk.track(self.path.as_deref(), &bytes);
                self.external_change = false;
                self.clamp_focus();
                self.place_scalar(scalar);
                self.clear_multi();
                self.table_hover = None;
                self.typing = false;
                self.check_glyphs();
                self.clamp_scroll();
                self.status = if stripped {
                    "Saved (removed digital signature)".to_string()
                } else {
                    "Saved".to_string()
                };
            }
            Err(err) => self.status = format!("Save failed: {err}"),
        }
    }

    /// Whether the file changed on disk since it was read or saved, as of this call: `true`
    /// once for each change, which also raises [`Self::external_change`]. A file that cannot be
    /// read right now, as in the middle of another program's save, counts as unchanged.
    pub fn disk_changed(&mut self) -> bool {
        let news = self.look_at_disk(false);
        if news {
            self.follow_banner();
        }
        news
    }

    fn look_at_disk(&mut self, forced: bool) -> bool {
        let path = self.path.as_deref();
        let Some(changed) = self.disk.check(path, &mut self.disk_stamp, forced) else {
            return false;
        };
        std::mem::replace(&mut self.external_change, changed) || changed
    }

    /// `Ctrl+S`: saves to the file of the document, after asking when another program changed
    /// that file, since the save would write over that change.
    fn save_in_place(&mut self, path: PathBuf) {
        self.disk_changed();
        if self.external_change || self.disk.save_conflicts() {
            self.end_composition();
            self.prompt = Some(Prompt::OverwriteExternal);
        } else {
            self.save(path);
            if self.form_dialog.is_none() {
                self.quit_if_saved();
            }
        }
    }

    /// The question before a save was answered with no: nothing waits for that save any more.
    fn cancel_save(&mut self) {
        (self.quit_after_save, self.disk.saving_as) = (false, false);
    }

    /// Quits when the save that `S` of the quit prompt asked for went through.
    fn quit_if_saved(&mut self) {
        if std::mem::take(&mut self.quit_after_save) && !self.dirty() {
            self.exit = Some(ExitRequest::Quit);
        }
    }

    /// `F10`: reads the file again, after asking when that drops unsaved edits.
    fn reload_from_disk(&mut self) {
        self.end_composition();
        if self.dirty() {
            self.prompt = Some(Prompt::ReloadConfirm);
        } else {
            self.reload();
        }
    }

    /// Starts over from the file on disk with the view, the caret and the clipboard kept. A
    /// file that does not open leaves the document as it is and returns `false`.
    fn reload(&mut self) -> bool {
        let Some(path) = self.path.clone() else {
            self.status = "Nothing to reload: the document has no file yet".to_string();
            return false;
        };
        let docx = match DocxDocument::open(&path) {
            Ok(docx) => docx,
            Err(err) => {
                self.status = format!("Reload failed: {err}");
                return false;
            }
        };
        // Without the notice the view has the size it will have again.
        self.external_change = false;
        self.banner_hidden = false;
        self.relayout((self.vt.term_w, self.vt.term_h));
        let reading = self.reading;
        let scalar = self.at_char(self.focus(), self.caret());
        let text = |app: &Self, at: Option<Focus>| Some(app.doc.para_at(at?)?.text());
        let selected = self.selected_slices().into_iter();
        let selected: Vec<_> = selected
            .map(|(at, ..)| (at, text(self, Some(at))))
            .collect();
        let held = (!selected.is_empty()).then(|| (self.hold_cursor(), block_texts(&self.doc)));
        let view = CanvasViewState {
            disk_stamp: None,
            external_change: false,
            disk: self.disk.emptied(),
            cursor_path: None,
            caret: 0,
            selection_anchor: None,
            originally_signed: docx.outline().digitally_signed,
            ..self.view_state()
        };
        let old = self.replace_document(docx, path, view, "Reloaded from disk".into());
        // The screen still shows the old frame: the next one sends only what differs from it.
        self.pixels = old.pixels;
        self.top_drawn = old.top_drawn;
        self.summary = old.summary;
        self.chrome = old.chrome;
        self.last_overlay_rects = old.last_overlay_rects;
        self.force_full = old.force_full;
        self.ui_swash = old.ui_swash;
        (self.ui_text_cache, self.ui_font_gen) = (old.ui_text_cache, old.ui_font_gen);
        self.reading = reading;
        self.place_scalar(scalar);
        // A selection stays on its paragraphs, also when others came or went above them, and goes
        // when they were changed, also when others read the same.
        if let Some((held, was)) = held {
            let by = held.moved(&was, &block_texts(&self.doc)).filter(|by| {
                let same = |(at, was): &(Focus, _)| text(self, moved_by(*at, *by)) == *was;
                selected.iter().all(same)
            });
            if let Some(by) = by {
                self.put_cursor(&held, by);
            }
        }
        self.sync_style();
        true
    }

    fn replace_document(
        &mut self,
        docx: DocxDocument,
        path: PathBuf,
        view: CanvasViewState,
        status: String,
    ) -> Self {
        let launch = CanvasLaunch {
            path: Some(path),
            author: self.author.clone(),
            caps: self.caps,
            pending_edits: Vec::new(),
            hangul_mode: self.hangul_mode,
            dirty: false,
            view_state: Some(view),
        };
        let term = (self.vt.term_w, self.vt.term_h);
        let mut app = Self::replacing(Some(self), docx, launch, term);
        app.desktop_enabled = self.desktop_enabled;
        app.show_mini_bar = self.show_mini_bar;
        app.ruler_unit = self.ruler_unit;
        app.index = self.index.take();
        app.resize_probe_due = self.resize_probe_due;
        app.set_tmux_passthrough(self.pixels.tmux_passthrough());
        std::mem::swap(&mut app.clipboard, &mut self.clipboard);
        // The tracker knows which Kitty images are up; the first frame clears and resends them.
        std::mem::swap(&mut app.tracker, &mut self.tracker);
        if app.doc.table_format_error.is_none() {
            app.status = status;
        }
        std::mem::replace(self, app)
    }

    /// Copies the selected text with its formatting, one clipboard paragraph per paragraph.
    fn copy(&mut self) {
        if self.editing_story.is_some() {
            self.copy_toast = true;
            self.status = "Copied story text".into();
            self.osc52 = self.clipboard.copy(RichClip::from_plain(&self.style.text));
            return;
        }
        let clip = self.selection_clip();
        if !clip.is_empty() {
            self.copy_toast = true;
            self.status = format!("Copied {} characters", clip.to_plain().chars().count());
            self.osc52 = self.clipboard.copy(clip);
        }
    }
    fn selection_clip(&self) -> RichClip {
        if self.cells.is_some() {
            return self.cell_clip();
        }
        let slices = self.selected_slices();
        let runs = |&(at, start, end): &(Focus, usize, usize)| {
            Some(self.doc.para_at(at)?.runs_in(start, end))
        };
        RichClip {
            paras: slices.iter().filter_map(runs).collect(),
        }
    }
    fn focus_gained(&mut self, passive: TerminalGraphicsCaps) {
        if passive.cell_px_exact && self.caps.cell_px != passive.cell_px {
            self.caps.cell_px = passive.cell_px;
            self.caps.cell_px_exact = true;
            self.resize(self.vt.term_w, self.vt.term_h);
        }
    }

    pub fn handle_event(&mut self, event: Event) {
        match event {
            Event::FocusLost => {
                self.cancel_pan();
                self.hover.clear();
                self.divider.cancel();
            }
            Event::Key(key) => self.handle_key(key),
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            Event::Paste(text) => self.paste(&text),
            Event::Resize(w, h) => {
                self.resize_probe_due = Some(Instant::now() + RESIZE_PROBE_DELAY);
                self.resize(w, h);
            }
            // Passive window_size only. An active probe can consume keys on ConPTY.
            Event::FocusGained => self.focus_gained(bitefoundry_media::detect_graphics_caps_auto()),
        }
    }

    /// Whether typing goes into a line of text: a prompt, a dialog, a picker's query or the
    /// find bar. The body of the document is left out, since it types as fast as it reads.
    fn typing_into_field(&mut self) -> bool {
        self.menu.is_none()
            && self.ribbon.keytips.is_none()
            && (self.prompt.as_mut().is_some_and(|p| p.field().is_some())
                || self.form_dialog.is_some()
                || self.theme_picker.as_ref().is_some_and(|t| t.filter_active)
                || self.picker_open()
                || self.file_picker.is_some()
                || (self.find_focused && self.find_bar.is_some()))
    }

    /// Feeds input that has no bracketed-paste framing one event at a time; `None` ends a
    /// burst after a quiet interval. Keys typed fast into a field wait in `burst`, which then
    /// goes in as one paste when it holds a line break, else key by key.
    pub fn dispatch_unframed(
        &mut self,
        burst: &mut terminal::PasteBurstDetector,
        event: Option<Event>,
    ) {
        if let Some(Event::Key(mut key)) = event {
            if !is_actionable_key(key) {
                // ConPTY can interleave key releases with the characters of one paste.
                return self.handle_key(key);
            }
            if self.typing_into_field() {
                if key.code == KeyCode::Tab && key.modifiers.is_empty() {
                    key.code = KeyCode::Char('\t');
                } else if !terminal::PasteBurstDetector::is_candidate_key(&key) {
                    self.flush_burst(burst);
                    return self.handle_key(key);
                }
                return burst.push(key);
            }
        }
        self.flush_burst(burst);
        if let Some(event) = event {
            self.handle_event(event);
        }
    }

    fn flush_burst(&mut self, burst: &mut terminal::PasteBurstDetector) {
        match std::mem::take(burst).into_paste_or_keys() {
            Ok(text) => self.paste(&text),
            Err(keys) => {
                for mut key in keys {
                    if key.code == KeyCode::Char('\t') {
                        key.code = KeyCode::Tab;
                    }
                    self.handle_key(key);
                }
            }
        }
    }

    /// A paste from the terminal goes where typing would: its first line into the open prompt
    /// or picker, else all of it into the text. A content control that has the keyboard takes
    /// none of it.
    pub fn paste(&mut self, text: &str) {
        self.overlay_dirty = true;
        self.sync_prompt_editor();
        if self.confirm_spec().is_some() {
            return;
        }
        if let Some(d) = &mut self.form_dialog {
            return d.handle_paste(text);
        }
        if let Some(t) = &mut self.theme_picker {
            let out = t.handle_paste(text);
            return self.theme_result(out);
        }
        if let Some(pop) = &mut self.popover {
            return pop.handle_paste(text);
        }
        if self.find_focused && self.menu.is_none() && self.prompt.is_none() {
            if let Some(bar) = &mut self.find_bar {
                let action = bar.handle_paste(text);
                return self.find_action(action);
            }
        }
        self.mini_bar.dismiss();
        if self.menu.is_some() {
            return;
        }
        let line = text.split(['\r', '\n']).next().unwrap_or_default();
        if let Some(prompt) = &mut self.prompt {
            if let Some(field) = prompt.field() {
                self.prompt_editor.paste(field, line, false);
            }
        } else if let Some(picker) = &mut self.file_picker {
            self.prompt_composer.flush();
            picker.query.push_str(line);
            picker.selected = 0;
            picker.refresh_search();
        } else if let Some(
            Panel::Fonts(FontPicker { query, selected })
            | Panel::Styles(StylePicker {
                query, selected, ..
            })
            | Panel::Palette(PalettePicker { query, selected }),
        ) = &mut self.panel
        {
            self.prompt_composer.flush();
            query.push_str(line);
            *selected = 0;
        } else if self.sdt.is_none() {
            if self.editing_story.is_some() {
                return self.story_type(text, false);
            }
            self.paste_document(text);
        }
    }

    // Compare document-visible input effects, including clamped scrolling. Edits
    // independently invalidate the raster through touch / touch_text.
    fn input(&mut self, event: impl FnOnce(&mut Self)) {
        let visible = |app: &Self| {
            (
                (
                    app.painted_focus(),
                    app.para().and_then(|p| p.selection()),
                    app.doc_anchor,
                    app.cells,
                ),
                (
                    app.scroll_x_px,
                    app.vt.scroll_y_px,
                    app.view_mode,
                    app.doc.markup,
                    app.gridlines,
                ),
                (
                    app.sdt,
                    app.editing_story,
                    app.story_highlight,
                    app.show_invisibles,
                ),
            )
        };
        let before = visible(self);
        self.sync_prompt_editor();
        event(self);
        self.sync_prompt_editor();
        self.doc_dirty |= before != visible(self);
    }

    /// A prompt that opens, or opens again, starts with its caret at the end of its text.
    fn sync_prompt_editor(&mut self) {
        let kind = self.prompt.as_ref().map(std::mem::discriminant);
        if kind != self.prompt_kind {
            self.prompt_kind = kind;
            self.prompt_editor = fresh_prompt_editor();
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        // A release or repeat the editor ignores leaves the screen and the typing run alone.
        if !is_actionable_key(key) {
            return;
        }
        self.input(|app| app.dispatch_key(key));
        self.ensure_paginated();
        if key.modifiers.contains(KeyModifiers::SHIFT)
            && matches!(
                key.code,
                KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::Home
                    | KeyCode::End
            )
        {
            self.show_selection();
        }
    }

    fn dispatch_key(&mut self, key: KeyEvent) {
        let prev_dirty = (self.chrome_dirty, self.overlay_dirty);
        let quiet = self.anchor.is_empty()
            && self.ribbon.keytips.is_none()
            && self.mini_bar.selection().is_none()
            && self.para().is_none_or(|p| p.preedit.is_none());
        self.anchor = Rect::ZERO;
        self.chrome_dirty = true;
        self.overlay_dirty = true;
        self.clicks.reset();
        if printable_text_char(key).is_none() {
            self.story_typing = false;
        }
        if key.code == KeyCode::Esc {
            self.zoom_drag = None;
            self.direct = None;
            self.pointer_event = None;
            self.dragging = false;
            self.scroll_drag.cancel();
            self.divider.cancel();
        }
        if !is_actionable_key(key) {
            return;
        }
        if let Some(spec) = self.confirm_spec() {
            let code = match spec.handle_key(key) {
                bitefoundry_tui_chrome::ConfirmOutcome::Confirmed => self.confirm_key(),
                bitefoundry_tui_chrome::ConfirmOutcome::Cancelled => KeyCode::Esc,
                _ => return self.prompt_key(key),
            };
            return self.prompt_key(KeyEvent::from(code));
        }
        if let Some(d) = &mut self.form_dialog {
            let out = d.handle_key(key);
            return self.dialog_result(out);
        }
        if let Some(t) = &mut self.theme_picker {
            let out = t.handle_key(key);
            return self.theme_result(out);
        }
        if let Some(pop) = &mut self.popover {
            let out = pop.handle_key(key);
            return self.popover_result(out);
        }
        if let Some(menu) = &mut self.menu {
            let outcome = menu.state.handle_key(key);
            return self.menu_result(outcome);
        }
        if self.prompt.is_none() {
            if self.find_bar.is_some() && key.modifiers.contains(KeyModifiers::CONTROL) {
                match key.code {
                    KeyCode::Char('f' | 'F') => return self.dispatch_command(Cmd::Find),
                    KeyCode::Char('h' | 'H') => return self.dispatch_command(Cmd::Replace),
                    KeyCode::Char('v' | 'V') if self.find_focused => {
                        if let Some(clip) = self.clipboard.paste(true) {
                            self.paste(&clip.to_plain());
                        }
                        return;
                    }
                    _ => {}
                }
            }
            let global = matches!(key.code, KeyCode::F(6 | 9))
                || (key.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(
                        key.code,
                        KeyCode::Char('s' | 'S' | 'z' | 'Z' | 'y' | 'Y' | 'q' | 'Q')
                    ));
            if let Some(bar) = self
                .find_bar
                .as_mut()
                .filter(|_| self.find_focused && !global)
            {
                let action = bar.handle_key(key);
                self.hangul_mode = bar.editor.hangul;
                return self.find_action(action);
            }
            // Ctrl and Alt shortcuts close KeyTips and still run; only a bare F12 opens them.
            let keytip_mod = key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
            if keytip_mod && self.ribbon.keytips.is_some() {
                self.ribbon.keytips = None;
            } else if self.ribbon.keytips.is_some()
                || (key.code == KeyCode::F(12) && key.modifiers.is_empty())
            {
                use ribbon::KeyTipOutcome::*;
                let outcome = self.ribbon.handle_keytip(key, &self.ribbon_snapshot());
                return match outcome {
                    Execute(cmd) if key.code == KeyCode::Down => self.split_arrow(cmd),
                    Execute(cmd) => self.dispatch_command(cmd),
                    OpenFileMenu => self.dispatch_command(Cmd::FileMenu),
                    OpenOverflow => self.dispatch_command(Cmd::Overflow),
                    _ => self.sync_ribbon(),
                };
            }
            if self.bookmark_focused && self.panel == Some(Panel::Bookmarks) {
                match key.code {
                    KeyCode::Enter => return self.dispatch_command(Cmd::GoToBookmark),
                    KeyCode::Up | KeyCode::Down => {
                        return self.sidebar_move(if key.code == KeyCode::Up { -1 } else { 1 })
                    }
                    _ => {}
                }
            }
            self.mini_bar.handle_key(key);
            if key.code == KeyCode::Esc && self.ribbon.transient_open {
                self.ribbon.close_transient();
                return self.sync_ribbon();
            }
        }
        let shift_space = key.code == KeyCode::Char(' ') && key.modifiers == KeyModifiers::SHIFT;
        if shift_space || key.code == KeyCode::F(2) {
            return self.toggle_hangul();
        }
        if self.prompt.is_some() {
            return self.prompt_key(key);
        }
        if self.picker_open() {
            return self.picker_key(key);
        }
        // A content control that has the keyboard takes Space and Enter before the text does.
        if self.editing_story.is_some() && self.story_key(key) {
            return;
        }
        if let Some(idx) = self.sdt {
            if self.sdt_key(idx, key) {
                return;
            }
        }
        if let Some(ch) = printable_text_char(key) {
            if self.locked(Change::Text) {
                return;
            }
            let from_os_ime = ('\u{AC00}'..='\u{D7A3}').contains(&ch);
            if from_os_ime && !self.hangul_mode && !self.ime_hint_shown {
                self.ime_hint_shown = true;
                self.status = "Tip: F2 or Shift+Space for instant Hangul preview".into();
            }
            if self.hangul_mode && ch.is_ascii_alphabetic() {
                if let Some(composed) = self.composer.push_ascii(ch) {
                    return self.replace_preedit(&composed.committed, composed.preedit);
                }
            }
            return self.type_text(ch.encode_utf8(&mut [0; 4]));
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            // The Kitty keyboard protocol reports `Ctrl+Shift+P` as `P` without Shift. On
            // Windows Caps Lock gives `P` as well, so only Unix reads the case.
            KeyCode::Char(ch) if ctrl => {
                let shift = shift || (cfg!(unix) && ch.is_ascii_uppercase());
                let ch = ch.to_ascii_lowercase();
                let empty_history = match (ch, shift) {
                    ('z', false) => !self.undo.can_undo(),
                    ('y', _) | ('z', true) => !self.undo.can_redo(),
                    _ => false,
                };
                self.ctrl_key(ch, shift);
                if quiet && empty_history {
                    (self.chrome_dirty, self.overlay_dirty) = prev_dirty;
                }
            }
            KeyCode::Char('o' | 'O') if alt => self.toggle_panel(Panel::Outline),
            KeyCode::Char('c' | 'C') if alt && shift => self.begin_comment(),
            KeyCode::Char('c' | 'C') if alt => self.toggle_panel(Panel::Comments),
            KeyCode::Char('a' | 'A') if alt && shift => self.review(true, false, false),
            KeyCode::Char('r' | 'R') if alt && shift => self.review(false, false, false),
            KeyCode::Char('y' | 'Y') if alt && shift => self.review(true, true, false),
            KeyCode::Char('x' | 'X') if alt && shift => self.review(false, true, false),
            KeyCode::Char('r' | 'R') if alt => self.toggle_panel(Panel::Revisions),
            KeyCode::Char('m' | 'M') if alt => self.cycle_markup(),
            KeyCode::Char('v' | 'V') if alt => self.toggle_view(),
            // With Shift held some keyboards send `+` for `=`.
            KeyCode::Char('=' | '+') if alt => self.zoom(1),
            KeyCode::Char('-') if alt => self.zoom(-1),
            KeyCode::Char('0') if alt => self.set_zoom(100),
            KeyCode::Char('n' | 'N') if alt && shift => self.toggle_panel(Panel::Notes),
            KeyCode::Char('n' | 'N') if alt => self.begin_note(NoteKind::Footnote),
            KeyCode::Char('g' | 'G') if alt => {
                if self.locked(Change::Structure) {
                    return;
                }
                self.end_composition();
                self.prompt = Some(Prompt::PageSetup(String::new()));
            }
            KeyCode::Char('e' | 'E') if alt => {
                if self.locked(Change::Structure) {
                    return;
                }
                self.end_composition();
                self.dispatch_command(Cmd::SwitchStory);
            }
            KeyCode::Char('d' | 'D') if alt => {
                self.apply_theme(self.theme_id.clone(), Some(!self.dark_paper));
                self.repaint_all();
                self.status = format!("Dark paper: {}", on_off(self.dark_paper));
            }
            KeyCode::F(8) => {
                self.show_invisibles = !self.show_invisibles;
                self.repaint_all();
                self.status = format!("Invisibles: {}", on_off(self.show_invisibles));
            }
            KeyCode::Char('f' | 'F') if alt => self.toggle_format_painter(),
            KeyCode::Char('k' | 'K') if alt => self.cycle_color(),
            KeyCode::Char('h' | 'H') if alt => self.cycle_highlight(),
            KeyCode::Char('s' | 'S') if alt => self.ctrl_key('x', true),
            KeyCode::Char('.') if alt => self.toggle_vert_align(VertAlign::Superscript),
            KeyCode::Char(',') if alt => self.toggle_vert_align(VertAlign::Subscript),
            KeyCode::Char(']') if alt => self.indent_by(360),
            KeyCode::Char('[') if alt => self.indent_by(-360),
            KeyCode::Char('l' | 'L') if alt => self.cycle_line_spacing(),
            KeyCode::Char('u' | 'U') if alt => self.toggle_bullets(),
            KeyCode::Char('1') if alt => self.cycle_numbering(),
            KeyCode::Char('2') if alt => self.begin_watermark(),
            KeyCode::Char('q' | 'Q') if alt => self.begin_equation(),
            KeyCode::Char('4') if alt => self.next_sdt(1),
            KeyCode::Char('p' | 'P')
                if key.modifiers == KeyModifiers::ALT | KeyModifiers::SHIFT =>
            {
                self.print()
            }
            KeyCode::Char('p' | 'P') if alt => self.toggle_page_break(),
            KeyCode::Char('w' | 'W') if alt => self.toggle_panel(Panel::Stats),
            KeyCode::Char('b' | 'B') if alt => {
                if self.locked(Change::Style) {
                    return;
                }
                self.end_composition();
                self.prompt = Some(Prompt::ParagraphBox(String::new()));
            }
            KeyCode::Char('t' | 'T') if alt => {
                if self.locked(Change::Structure) {
                    return;
                }
                self.end_composition();
                self.prompt = Some(match self.focus() {
                    Focus::Cell { .. } => Prompt::TableAction,
                    _ => Prompt::Table(String::new()),
                });
            }
            KeyCode::Char('i' | 'I') if alt => {
                if self.locked(Change::Structure) {
                    return;
                }
                self.end_composition();
                self.prompt = Some(Prompt::Image(String::new()));
            }
            KeyCode::F(1) => self.toggle_panel(Panel::Help),
            KeyCode::F(3) => self.resize_font(-2),
            KeyCode::F(4) => self.resize_font(2),
            KeyCode::F(5) => self.toggle_fonts(),
            KeyCode::F(7) => self.toggle_styles(),
            KeyCode::F(9) => self.dispatch_command(Cmd::CommandPalette),
            KeyCode::F(10) => self.reload_from_disk(),
            KeyCode::F(6) => {
                if self.editing_story.is_some() {
                    self.close_story();
                }
                self.cancel_pan();
                self.end_composition();
                self.format_painter = None;
                self.exit = Some(ExitRequest::SwitchToText);
            }
            KeyCode::Esc if self.format_painter.take().is_some() => {
                self.status = "Format painter off".into();
            }
            KeyCode::Esc => {
                self.end_composition();
                // The first Esc closes the panel and leaves what is selected as it is.
                if self.panel.is_some() {
                    return self.set_panel(None);
                }
                if let Some(p) = self.para_mut() {
                    p.editor.set_selection(Selection::None);
                }
                self.clear_multi();
                self.image = None;
                self.object = None;
            }
            KeyCode::Enter if ctrl => self.toggle_page_break(),
            KeyCode::Enter => {
                if self.locked(Change::Text) {
                    return;
                }
                self.end_composition();
                let empty_item = matches!(self.focus(), Focus::Paragraph(_))
                    && self.list_kind().is_some()
                    && self.para().is_some_and(|p| p.runs.is_empty());
                if empty_item {
                    // Enter in an empty list item ends the list.
                    if self.locked(Change::Style) {
                        return;
                    }
                    return self.format_active(|p| p.list = None);
                }
                self.begin_edit(false);
                self.split_at_caret();
                self.scroll_to_caret();
            }
            // Some terminals report `Ctrl+I` as `Ctrl+Tab`.
            KeyCode::Tab if ctrl => self.ctrl_key('i', shift),
            KeyCode::Tab | KeyCode::BackTab if matches!(self.focus(), Focus::Cell { .. }) => {
                self.cell_tab(key.code == KeyCode::Tab && !shift);
            }
            KeyCode::Tab | KeyCode::BackTab if self.list_kind().is_some() => {
                self.list_level(key.code == KeyCode::Tab && !shift);
            }
            KeyCode::Tab => self.type_text("\t"),
            KeyCode::Backspace if ctrl => self.delete_word(Motion::PreviousWord),
            KeyCode::Delete if ctrl => self.delete_word(Motion::NextWord),
            KeyCode::Delete | KeyCode::Backspace if self.object.is_some() => {
                self.dispatch_command(Cmd::DeleteObject)
            }
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete_forward(),
            KeyCode::Left | KeyCode::Right if ctrl && !shift && self.image.is_some() => {
                self.resize_selected_image(if key.code == KeyCode::Right { 1.1 } else { 0.9 });
            }
            // A zoomed page that is wider than the view pans sideways.
            KeyCode::Left | KeyCode::Right if alt => {
                let step = 4 * self.vt.cell_w as i32;
                self.scroll_x_px += if key.code == KeyCode::Right {
                    step
                } else {
                    -step
                };
                self.clamp_scroll();
            }
            KeyCode::Left if ctrl => self.motion(Motion::PreviousWord, shift),
            KeyCode::Right if ctrl => self.motion(Motion::NextWord, shift),
            KeyCode::Left => self.motion(Motion::Left, shift),
            KeyCode::Right => self.motion(Motion::Right, shift),
            KeyCode::Up => self.motion(Motion::Up, shift),
            KeyCode::Down => self.motion(Motion::Down, shift),
            KeyCode::Home | KeyCode::End if ctrl && shift => {
                let end = key.code == KeyCode::End;
                if let Some(block) = self.body_edge(end) {
                    self.extend_to(block, if end { usize::MAX } else { 0 });
                }
            }
            KeyCode::Home if ctrl => {
                if let Some(first) = self.body_edge(false) {
                    self.jump_to_focus(Focus::Paragraph(first));
                }
            }
            KeyCode::End if ctrl => {
                if let Some(last) = self.doc.adjacent_para(self.doc.blocks.len(), -1) {
                    self.set_focus(Focus::Paragraph(last));
                    self.motion(Motion::BufferEnd, false);
                }
            }
            KeyCode::Home => self.motion(Motion::Home, shift),
            KeyCode::End => self.motion(Motion::End, shift),
            KeyCode::PageUp | KeyCode::PageDown if alt && self.panel.is_some() => {
                let rows = self.layout.drawer.height.saturating_sub(2).max(1) as isize;
                self.sidebar_move(if key.code == KeyCode::PageDown {
                    rows
                } else {
                    -rows
                });
            }
            KeyCode::PageUp => self.page(-1),
            KeyCode::PageDown => self.page(1),
            _ => {}
        }
    }

    fn ctrl_key(&mut self, ch: char, shift: bool) {
        match (ch, shift) {
            ('o', _) => self.toggle_panel(Panel::Files),
            ('q', _) => {
                self.end_composition();
                if self.dirty() {
                    self.prompt = Some(Prompt::Quit);
                } else {
                    self.exit = Some(ExitRequest::Quit);
                }
            }
            ('s', false) if self.path.is_some() => {
                if let Some(path) = self.path.clone() {
                    self.save_in_place(path);
                }
            }
            ('s', _) => {
                let name = self.path.as_ref().map(|p| p.display().to_string());
                self.prompt = Some(Prompt::SaveAs(name.unwrap_or_default()));
            }
            ('f', true) => self.toggle_fonts(),
            ('f', false) => self.dispatch_command(Cmd::Find),
            ('h', _) => self.dispatch_command(Cmd::Replace),
            ('g', true) => self.toggle_panel(Panel::Stats),
            ('p', true) => self.dispatch_command(Cmd::CommandPalette),
            ('p', false) => {
                self.end_composition();
                let pdf = self.path.as_ref().map(|p| p.with_extension("pdf"));
                let pdf = pdf.map_or("document.pdf".to_string(), |p| p.display().to_string());
                self.prompt = Some(Prompt::ExportPdf(pdf));
            }
            ('k', _) => {
                if self.locked(Change::Text) || self.locked(Change::Format) {
                    return;
                }
                self.end_composition();
                let link = match self.para().and_then(|p| Some((p, p.selection()?))) {
                    Some((p, (start, _))) => p.style_at(start + 1).hyperlink,
                    None => self.style.hyperlink.clone(),
                };
                self.prompt = Some(Prompt::Hyperlink(link.unwrap_or_default()));
            }
            ('e', true) => self.toggle_track_changes(),
            ('l', _) => self.set_align(ParagraphAlign::Left),
            ('e', false) => self.set_align(ParagraphAlign::Center),
            ('r', _) => self.set_align(ParagraphAlign::Right),
            ('j', _) => self.set_align(ParagraphAlign::Justify),
            // With Shift held some terminals send the shifted symbol.
            (']', _) | ('.' | '>', true) => self.resize_font(2),
            ('[', _) | (',' | '<', true) => self.resize_font(-2),
            ('=', false) if self.legacy_ctrl_equals_subscript => {
                self.toggle_vert_align(VertAlign::Subscript)
            }
            ('=', false) => self.zoom(1),
            ('-', _) => self.zoom(-1),
            ('0', _) => self.set_zoom(100),
            ('=' | '+', _) => self.toggle_vert_align(VertAlign::Superscript),
            (' ', _) => self.apply_style(|run| {
                let text = std::mem::take(&mut run.text);
                *run = StyledRunInput {
                    text,
                    ..StyledRunInput::default()
                };
            }),
            ('b', _) => self.toggle_style(|run| run.bold, |run, on| run.bold = on),
            ('i', _) => self.toggle_style(|run| run.italic, |run, on| run.italic = on),
            ('u', _) => self.toggle_style(
                |run| run.underline,
                |run, on| {
                    run.underline = on;
                    if run.underline_style.is_some() {
                        run.underline_style = Some(if on { "single" } else { "none" }.into());
                    }
                },
            ),
            ('x', true) => self.toggle_style(|run| run.strike, |run, on| run.strike = on),
            ('c', true) => self.cycle_color(),
            ('c', false) => self.copy(),
            ('x', false) => {
                if self.locked(Change::Text) {
                    return;
                }
                self.end_composition();
                self.copy();
                if self.editing_story.is_some() {
                    self.story_byte = usize::MAX;
                    return self.story_type("", false);
                }
                self.begin_edit(false);
                self.delete_selection();
            }
            ('v', plain) => self.paste_clipboard(plain),
            ('a', _) => {
                self.end_composition();
                match (self.body_edge(false), self.body_edge(true)) {
                    (Some(first), Some(last)) if self.doc.para(self.active).is_some() => {
                        self.clear_multi();
                        self.doc_anchor = Some((first, 0));
                        self.extend_to(last, usize::MAX);
                    }
                    _ => {
                        if let Some(p) = self.para_mut() {
                            p.select(0, p.text().len());
                        }
                    }
                }
                self.show_selection();
            }
            ('z', false) => self.undo(),
            ('y', _) | ('z', true) => self.redo(),
            _ => {}
        }
    }

    fn menu_area(&self) -> Rect {
        Rect::new(0, 0, self.vt.term_w, self.vt.term_h)
    }

    fn canvas_target(&mut self, mouse: MouseEvent) -> Option<CanvasTarget> {
        let (x, y) = self.cell_point(mouse.column, mouse.row)?;
        let (focus, offset) = if let Some((layout, _)) = self.page_view() {
            let hit = layout.hit_test_body(x, y, &self.doc.blocks)?;
            (hit.focus, layout.hit_to_caret_offset(hit, &self.doc.blocks))
        } else {
            let block = self.doc.block_at_y(y)?;
            let focus = self.doc.focus_at(block, x, y);
            if matches!(focus, Focus::Image { .. }) {
                return Some(CanvasTarget::Image(focus));
            }
            // Use the editor's tracked-markup mapping without moving the real selection.
            let p = self.doc.para_at(focus)?;
            let (editor, active) = (p.editor.clone(), self.doc.active);
            let (x, y) = (x - p.x_left, y - p.y_top);
            self.doc.act(focus, Action::Click { x, y });
            self.doc.active = active;
            let p = self.doc.para_at_mut(focus)?;
            let offset = p.caret();
            p.editor = editor;
            (focus, Some(offset))
        };
        if matches!(focus, Focus::Image { .. }) {
            return Some(CanvasTarget::Image(focus));
        }
        let offset = offset?;
        let selected = self
            .selected_slices()
            .into_iter()
            .any(|(at, start, end)| at == focus && (start..=end).contains(&offset));
        Some(if selected {
            CanvasTarget::Selection
        } else {
            CanvasTarget::Text(focus, offset)
        })
    }

    fn sidebar_target(&self, index: usize) -> Option<CanvasTarget> {
        let (_, items, _) = self.sidebar();
        let item = items.get(index)?;
        if let Some(picker) = &self.file_picker {
            let entries = picker.matches();
            let entry = entries.get(index)?;
            return Some(CanvasTarget::File(entry.path.clone(), entry.is_dir));
        }
        Some(CanvasTarget::Sidebar {
            index,
            jump: item.target,
        })
    }

    fn context_menu(&mut self, mouse: MouseEvent, sidebar: bool) {
        let target = if sidebar {
            match self.hits.hit_ref(mouse.column, mouse.row) {
                Some(ChromeHit::DrawerItem(i)) => self.sidebar_target(*i),
                _ => None,
            }
        } else {
            self.canvas_target(mouse)
        };
        let Some(target) = target else {
            return;
        };
        let write = |label| {
            let change = match label {
                "Reply" | "Edit comment" | "Resolve / reopen" | "Delete comment"
                | "Add comment" => Change::Comment,
                "Paste" | "Cut" => Change::Text,
                _ => Change::Structure,
            };
            ContextMenuItem::new(label, None).with_enabled(self.refusal(change).is_none())
        };
        let (title, items) = match target {
            CanvasTarget::File(..) => ("File", vec![ContextMenuItem::new("Open", None)]),
            CanvasTarget::Sidebar { jump, .. } => {
                let mut items =
                    vec![ContextMenuItem::new("Go to", None).with_enabled(jump.is_some())];
                match self.panel {
                    Some(Panel::Comments) => items.extend([
                        write("Reply"),
                        write("Edit comment"),
                        write("Resolve / reopen"),
                        write("Delete comment"),
                    ]),
                    Some(Panel::Revisions) => items.extend([write("Accept"), write("Reject")]),
                    Some(Panel::Notes) => items.extend([write("Edit note"), write("Delete note")]),
                    Some(Panel::Fonts(_) | Panel::Styles(_) | Panel::Palette(_)) => {
                        items.push(ContextMenuItem::new("Choose", None))
                    }
                    _ => {}
                }
                ("Sidebar", items)
            }
            CanvasTarget::Image(_) => (
                "Image",
                vec![write("Enlarge"), write("Shrink"), write("Delete image")],
            ),
            CanvasTarget::Selection | CanvasTarget::Text(..) => {
                let selected = matches!(target, CanvasTarget::Selection);
                let focus = match target {
                    CanvasTarget::Text(at, _) => at,
                    _ => self.focus(),
                };
                let mut items = vec![
                    ContextMenuItem::new("Copy", Some("Ctrl+C")).with_enabled(selected),
                    ContextMenuItem::new("Cut", Some("Ctrl+X"))
                        .with_enabled(selected && self.refusal(Change::Text).is_none()),
                    write("Paste"),
                    ContextMenuItem::new("Select all", Some("Ctrl+A")),
                    ContextMenuItem::separator(),
                    write("Add comment"),
                ];
                if matches!(focus, Focus::Cell { .. }) {
                    items.push(write("Table actions"));
                    ("Table cell", items)
                } else {
                    ("Body text", items)
                }
            }
        };
        self.dragging = false;
        self.cancel_pan();
        self.menu = Some(ShellMenu::new(
            target,
            title,
            mouse,
            items,
            self.path.is_some(),
        ));
    }

    fn menu_result(&mut self, outcome: ContextMenuOutcome) {
        if outcome == ContextMenuOutcome::Handled {
            return;
        }
        self.overlay_dirty = true;
        let (ContextMenuOutcome::Selected(i), Some(menu)) = (outcome, self.menu.take()) else {
            return;
        };
        let item = &menu.state.items[i];
        if !item.enabled {
            return;
        }
        let action = item.label.as_str();
        match action {
            PRINT => return self.print(),
            OPEN_APP => {
                if let Some(status) = menu.open(
                    self.desktop_enabled,
                    self.path.as_deref(),
                    &self.print_files,
                ) {
                    self.status = status;
                }
                return;
            }
            _ => {}
        }
        match menu.target {
            None => return,
            Some(CanvasTarget::File(path, is_dir)) => {
                if is_dir {
                    if let Some(p) = &mut self.file_picker {
                        p.enter_dir(path);
                    }
                } else {
                    self.request_open(path);
                }
                return;
            }
            Some(CanvasTarget::Sidebar { index, jump }) => {
                match &mut self.panel {
                    Some(Panel::Comments) => self.comment_selected = index,
                    Some(Panel::Notes) => self.note_selected = index,
                    Some(Panel::Revisions) => self.rev_selected = index,
                    Some(Panel::Fonts(p)) => {
                        p.selected = index;
                        return self.pick_font();
                    }
                    Some(Panel::Styles(p)) => {
                        p.selected = index;
                        return self.pick_style();
                    }
                    Some(Panel::Palette(p)) => {
                        p.selected = index;
                        return self.pick_command();
                    }
                    _ => {}
                }
                return match action {
                    "Go to" => {
                        if let Some(to) = jump {
                            self.jump_to_focus(to);
                        }
                    }
                    "Reply" => self.dispatch_command(Cmd::ReplyComment),
                    "Edit comment" => self.dispatch_command(Cmd::EditComment),
                    "Resolve / reopen" => self.comment_action("[Toggle]"),
                    "Delete comment" => self.dispatch_command(Cmd::DeleteComment),
                    "Edit note" => self.dispatch_command(Cmd::EditNote),
                    "Delete note" => self.dispatch_command(Cmd::DeleteNote),
                    "Accept" => self.dispatch_command(Cmd::Accept),
                    "Reject" => self.dispatch_command(Cmd::Reject),
                    _ => {}
                };
            }
            Some(CanvasTarget::Image(at)) => self.set_focus(at),
            Some(CanvasTarget::Text(at, offset)) => {
                self.set_focus(at);
                if let Some(p) = self.para_mut() {
                    p.editor.set_selection(Selection::None);
                    p.set_caret(offset);
                }
                self.sync_style();
            }
            Some(CanvasTarget::Selection) => {}
        }
        self.sdt = None;
        match action {
            "Copy" => self.dispatch_command(Cmd::Copy),
            "Cut" => self.dispatch_command(Cmd::Cut),
            "Paste" => self.dispatch_command(Cmd::Paste),
            "Select all" => self.dispatch_command(Cmd::SelectAll),
            "Add comment" => self.dispatch_command(Cmd::AddComment),
            "Table actions" => {
                self.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT))
            }
            "Enlarge" => self.resize_selected_image(1.1),
            "Shrink" => self.resize_selected_image(1.0 / 1.1),
            "Delete image" => self.dispatch_command(Cmd::DeleteImage),
            _ => {}
        }
    }

    fn drawer_action(&mut self, label: &str) {
        use Cmd::*;
        let cmd = match (&self.panel, label) {
            (Some(Panel::Bookmarks), "+Add") => AddBookmark,
            (Some(Panel::Bookmarks), "Del") => DeleteBookmark,
            (_, "Jump") => GoToBookmark,
            (Some(Panel::Notes), "Edit") => EditNote,
            (Some(Panel::Notes), "Del") => DeleteNote,
            (_, "Rich") => return self.note_action("[Rich]"),
            (_, "+Fn") => Footnote,
            (_, "+En") => Endnote,
            (_, "Acc") => Accept,
            (_, "Rej") => Reject,
            (_, "All✓") => AcceptAll,
            (_, "All✗") => RejectAll,
            (_, "+Add") => AddComment,
            (_, "Reply") => ReplyComment,
            (_, "Resolve") => return self.comment_action("[Toggle]"),
            (_, "Edit") => EditComment,
            (_, "Del") => DeleteComment,
            _ => return,
        };
        self.dispatch_command(cmd);
    }

    fn split_arrow(&mut self, cmd: Cmd) {
        use Cmd::*;
        let (title, commands) = match cmd {
            DeleteRow => ("Delete", [DeleteRow, DeleteColumn, DeleteTable]),
            Accept => ("Accept", [Accept, AcceptNext, AcceptAll]),
            Reject => ("Reject", [Reject, RejectNext, RejectAll]),
            Underline => return self.dispatch_command(UnderlineStyle),
            Bullets | Numbering => return self.dispatch_command(ListPicker),
            Paste => return self.open_pop(popover::QuickMenu::PasteSpecial.menu()),
            _ => return self.dispatch_command(cmd),
        };
        self.dialog_command = cmd;
        let snap = self.ribbon_snapshot();
        self.open_pop(PopoverKind::Menu {
            title: title.into(),
            entries: commands.map(|c| snap.entry(c)).into(),
            selected: 0,
            scroll: 0,
        });
    }
    fn open_pop(&mut self, kind: PopoverKind) {
        if self.anchor.is_empty() {
            self.anchor = self
                .hits
                .find_rect(|h| ribbon::hover_command(h) == Some(self.dialog_command))
                .unwrap_or_default();
        }
        let mut pop = Popover::new(self.anchor, kind);
        pop.editor.hangul = self.hangul_mode;
        self.popover = Some(pop);
    }

    pub fn dispatch_command(&mut self, cmd: Cmd) {
        self.input(|app| app.run_command(cmd));
    }

    fn run_command(&mut self, cmd: Cmd) {
        self.story_typing = false;
        use dialog::DialogKind as D;
        use popover::{ColorTarget, FontTarget, PopoverKind as P, QuickMenu as Q};
        use Cmd::*;
        self.chrome_dirty = true;
        self.overlay_dirty = true;
        self.end_composition();
        let snap = self.ribbon_snapshot();
        if let Some(reason) = snap.disabled_reason(cmd) {
            if !(matches!(cmd, DrawerClose | DrawerWidth) && self.panel.is_some()) {
                self.status = reason.into();
                return;
            }
        }
        let menu = |title: &str, entries| P::Menu {
            title: title.into(),
            entries,
            selected: 0,
            scroll: 0,
        };
        self.dialog_command = cmd;
        match cmd {
            FileMenu => self.open_pop(menu("File", ribbon::file_menu_entries(&snap))),
            Title => self.open_pop(menu("Document", ribbon::title_menu_entries(&snap))),
            Overflow => self.open_pop(menu("More", self.ribbon.overflow.clone())),
            SelectTab(tab) => self.ribbon.select_tab(tab),
            CollapseToggle => self.ribbon.set_pinned(false),
            PinToggle => self.ribbon.set_pinned(!self.ribbon.pinned),
            KeyTips => {
                self.ribbon
                    .handle_keytip(KeyEvent::from(KeyCode::F(12)), &snap);
            }
            CommandPalette => self.toggle_palette(),
            OpenFile | Files => self.toggle_panel(Panel::Files),
            BrowseFiles | RecentFiles | SearchFiles | ParentFolder => {
                if self.file_picker.is_none() {
                    self.set_panel(Some(Panel::Files));
                }
                if let Some(p) = &mut self.file_picker {
                    if cmd == ParentFolder {
                        p.mode = FilePickerMode::Browse;
                        p.up();
                    } else if (cmd == SearchFiles) != (p.mode == FilePickerMode::Search) {
                        p.toggle_mode();
                    }
                }
            }
            CopyPath => {
                if let Some(path) = &self.path {
                    self.osc52 = self
                        .clipboard
                        .copy(RichClip::from_plain(&path.display().to_string()));
                    self.status = "Copied file path".into();
                    self.copy_toast = true;
                }
            }
            NewDocument if !self.dirty() => match DocxDocument::create_blank() {
                Ok(doc) => {
                    self.replace_document(
                        doc,
                        PathBuf::new(),
                        CanvasViewState {
                            theme_id: self.theme_id.clone(),
                            dark_paper: self.dark_paper,
                            zoom_mode: self.zoom_mode,
                            show_ruler: self.show_ruler,
                            ..Default::default()
                        },
                        "New document".into(),
                    );
                    self.path = None;
                }
                Err(e) => self.status = e.to_string(),
            },
            NewDocument => {
                self.status = "Save the current draft before starting a new document".into()
            }
            Save => self.ctrl_key('s', false),
            // Copy/export of live draft bytes needs the next ops integration.
            SaveAs => self.ctrl_key('s', true),
            SaveCopy | ExportMarkdown | ExportRtf | Merge | Sanitize | Fill | ImportMarkdown
            | NewFromTemplate | ExportPdf | Print | PrintPreview => {
                self.open_dialog(D::Output(cmd))
            }
            Quit | Close => self.ctrl_key('q', false),
            Reload => self.reload_from_disk(),
            TextViewer => self.dispatch_key(KeyEvent::from(KeyCode::F(6))),
            Help => self.toggle_panel(Panel::Help),
            Undo => self.undo(),
            Redo => self.redo(),
            Paste => self.paste_clipboard(false),
            PasteText | PasteMatchDestination => self.paste_clipboard(true),
            Cut => self.ctrl_key('x', false),
            Copy => self.copy(),
            SelectAll if self.editing_story.is_some() => self.story_byte = usize::MAX,
            SelectAll => self.ctrl_key('a', false),
            FormatPainter => self.toggle_format_painter(),
            FontPicker | EastAsianFont => self.open_pop(P::Font {
                query: String::new(),
                target: if cmd == FontPicker {
                    FontTarget::Latin
                } else {
                    FontTarget::EastAsia
                },
                recent: vec![],
                installed: self.families.clone(),
                current: if cmd == FontPicker {
                    self.style.font.clone()
                } else {
                    self.style.east_asia_font.clone()
                },
                selected: 0,
                scroll: 0,
            }),
            FontSize => self.open_pop(P::FontSize {
                current_half_pt: Some(snap.font_size_half_pt),
                custom: String::new(),
                selected: 0,
            }),
            GrowFont => self.resize_font(2),
            ShrinkFont => self.resize_font(-2),
            Bold => self.ctrl_key('b', false),
            Italic => self.ctrl_key('i', false),
            Underline => self.ctrl_key('u', false),
            Strikethrough => self.ctrl_key('x', true),
            DoubleStrike => self.toggle_style(
                |r| r.double_strike == Some(true),
                |r, v| r.double_strike = Some(v),
            ),
            Subscript => self.toggle_vert_align(VertAlign::Subscript),
            Superscript => self.toggle_vert_align(VertAlign::Superscript),
            UnderlineStyle => self.open_pop(P::UnderlineStyle {
                current: snap.underline_style,
                selected: 0,
            }),
            TextColor | TextShading | PageColor => {
                // The swatch marks the colour of what it changes.
                let (target, current_hex) = match cmd {
                    PageColor => (
                        ColorTarget::PageBg,
                        self.docx.page_background().map(str::to_owned),
                    ),
                    TextShading => (ColorTarget::Shading, self.style.shading.clone()),
                    _ => (ColorTarget::Text, snap.text_color),
                };
                self.open_pop(P::ColorSwatch {
                    target,
                    current_hex,
                    recent: vec![],
                    custom_hex: String::new(),
                    selected: 0,
                })
            }
            Highlight => self.open_pop(P::HighlightSwatch {
                current: snap.highlight,
                selected: 0,
            }),
            ClearHighlight => self.apply_style(|r| r.highlight = Some("none".into())),
            AllCaps => self.toggle_style(|r| r.caps, |r, on| r.caps = on),
            SmallCaps => self.toggle_style(|r| r.small_caps, |r, on| r.small_caps = on),
            ClearFormatting => self.ctrl_key(' ', false),
            AlignLeft => self.set_align(ParagraphAlign::Left),
            AlignCenter => self.set_align(ParagraphAlign::Center),
            AlignRight => self.set_align(ParagraphAlign::Right),
            Justify => self.set_align(ParagraphAlign::Justify),
            Bullets => self.toggle_bullets(),
            Numbering => self.cycle_numbering(),
            ListPicker => self.open_pop(P::ListGallery {
                current: self.list_kind(),
                selected: 0,
            }),
            ListLevel => self.list_level(true),
            ContinueList => self.set_list(self.list_kind(), None),
            Indent => self.indent_by(360),
            Outdent => self.indent_by(-360),
            LineSpacing | ParagraphSpacing => self.open_pop(Q::LineSpacing.menu()),
            ParagraphBox | ParagraphBorders | ParagraphShading | Tabs => {
                if !self.locked(Change::Style) {
                    self.prompt = Some(Prompt::ParagraphBox(String::new()));
                }
            }
            StylePicker => {
                if !self.locked(Change::Style) {
                    let picker = picker::StylePicker::new(
                        self.docx.styles(),
                        self.docx.char_styles(),
                        self.para().and_then(|p| p.style_id.as_deref()),
                    );
                    self.open_pop(P::Styles {
                        tab: popover::StyleGalleryTab::Paragraph,
                        query: String::new(),
                        entries: picker.entries,
                        selected: picker.selected,
                        scroll: 0,
                    });
                }
            }
            Find | Replace => {
                if cmd == Replace && self.locked(Change::Text) {
                    return;
                }
                self.find_focused = true;
                let bar = self.find_bar.get_or_insert_default();
                bar.editor.hangul = self.hangul_mode;
                bar.editor.flush();
                bar.editor.caret = bar.query.len();
                bar.show_replace = cmd == Replace;
                bar.in_replace = false;
                self.mini_bar.dismiss();
            }
            PageBreak => self.toggle_page_break(),
            InsertTable => self.open_pop(P::table()),
            RemoveLink => self.set_hyperlink(""),
            RefreshFields | UpdateToc => {
                if let Err(e) = self.refresh_fields() {
                    self.status = format!("Refresh failed: {e}")
                }
            }
            InsertToc => {
                if self.locked(Change::Structure) {
                    return;
                }
                self.review_edit(
                    DocEdit::InsertToc {
                        after_path: Some(self.live_path(self.focus())),
                        min_level: 1,
                        max_level: 3,
                        use_hyperlinks: true,
                    },
                    "Contents inserted".into(),
                    "Contents",
                );
            }
            HeaderFooter | Header | Footer | SwitchStory | PreviousSection | NextSection
            | DefaultSlot | FirstSlot | EvenSlot | DifferentFirst | DifferentEven
            | LinkPrevious | UnlinkPrevious | RemoveStory | PageCount | StoryDate
            | StoryProperty | StoryImage | StoryTable | StoryPosition | CloseStory => {
                self.story_command(cmd)
            }
            PageNumber => self.open_pop(Q::PageNumber.menu()),
            Notes => self.toggle_panel(Panel::Notes),
            EditNote => self.note_action("[Edit]"),
            DeleteNote => self.note_action("[Del]"),
            SetSdtValue if self.sdt.is_some() => self.activate_sdt(self.sdt.unwrap(), true),
            SetSdtValue | NextControl => self.next_sdt(1),
            Margins => self.open_pop(Q::Margins.menu()),
            PaperSize => self.open_pop(Q::Paper.menu()),
            Orientation => self.open_pop(Q::Orientation.menu()),
            Columns => self.open_pop(Q::Columns.menu()),
            InsertSection => self.open_pop(Q::Breaks.menu()),
            DeleteSection => {
                self.review_edit(
                    DocEdit::DeleteSectionBreak {
                        section_index: self
                            .section()
                            .min(self.docx.sections().len().saturating_sub(2)),
                    },
                    "Section break deleted".into(),
                    "Section",
                );
            }
            Comments => self.toggle_panel(Panel::Comments),
            ReplyComment => self.comment_action("[Reply]"),
            EditComment => self.comment_action("[Edit]"),
            ResolveComment => self.comment_action("[Resolve]"),
            ReopenComment => self.comment_action("[Reopen]"),
            DeleteComment => self.comment_action("[Del]"),
            NextComment | PreviousComment | PreviousRevision | NextRevision => {
                let comment = matches!(cmd, NextComment | PreviousComment);
                self.set_panel(Some(if comment {
                    Panel::Comments
                } else {
                    Panel::Revisions
                }));
                self.sidebar_move(if matches!(cmd, NextComment | NextRevision) {
                    1
                } else {
                    -1
                });
                self.sidebar_click(if comment {
                    self.comment_selected
                } else {
                    self.rev_selected
                });
            }
            TrackChanges => self.toggle_track_changes(),
            TrackFile => {
                self.review_edit(
                    DocEdit::SetTrackRevisions {
                        enabled: !self.docx.track_revisions(),
                    },
                    "File tracking updated".into(),
                    "Tracking",
                );
            }
            Revisions => self.toggle_panel(Panel::Revisions),
            Accept | AcceptNext | AcceptAll | Reject | RejectNext | RejectAll => self.review(
                matches!(cmd, Accept | AcceptNext | AcceptAll),
                matches!(cmd, AcceptAll | RejectAll),
                matches!(cmd, AcceptNext | RejectNext),
            ),
            MarkupMenu => self.open_pop(P::MarkupMenu {
                current: self.doc.markup,
                selected: 0,
            }),
            SimpleMarkup | AllMarkup | NoMarkup | OriginalMarkup => self.set_markup(match cmd {
                SimpleMarkup => MarkupView::Simple,
                AllMarkup => MarkupView::All,
                NoMarkup => MarkupView::NoMarkup,
                _ => MarkupView::Original,
            }),
            Stats | Inspect => self.toggle_panel(Panel::Stats),
            Protection => self.open_pop(Q::Protection.menu()),
            ToggleView => self.toggle_view(),
            ViewPaginated | ViewContinuous => {
                if snap.paginated == (cmd == ViewContinuous) {
                    self.toggle_view();
                }
            }
            NextPage => self.page(1),
            PreviousPage => self.page(-1),
            HangulToggle => self.toggle_hangul(),
            ZoomIn => self.zoom(1),
            ZoomOut => self.zoom(-1),
            ZoomReset => self.set_zoom(100),
            ZoomMenu => self.open_pop(P::ZoomMenu {
                mode: self.zoom_mode,
                current_pct: self.zoom_pct(),
                custom: String::new(),
                selected: 0,
            }),
            FitWidth => self.set_zoom_mode(ZoomMode::FitWidth),
            FitPage => self.set_zoom_mode(ZoomMode::FitPage),
            RepeatFit => self.set_zoom_mode(self.zoom_mode),
            RulerUnit => {
                self.ruler_unit = if self.ruler_unit == chrome_contract::RulerUnit::Cm {
                    chrome_contract::RulerUnit::Inch
                } else {
                    chrome_contract::RulerUnit::Cm
                }
            }
            ShowRuler => {
                self.show_ruler = !self.show_ruler;
                self.resize(self.vt.term_w, self.vt.term_h);
            }
            MiniBar => {
                self.show_mini_bar = !self.show_mini_bar;
                self.show_selection();
            }
            ShowInvisibles => self.dispatch_key(KeyEvent::from(KeyCode::F(8))),
            DarkPaper => self.dispatch_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT)),
            CompactToolbar => {
                self.toolbar_mode = match self.toolbar_mode {
                    ToolbarMode::Compact => ToolbarMode::FullRibbon,
                    ToolbarMode::FullRibbon => ToolbarMode::Compact,
                }
            }
            Theme => {
                self.theme_entry_dark = self.dark_paper;
                self.theme_picker = Some(ThemePickerState::new(
                    bitefoundry_theme::ThemeCatalog {
                        entries: bitefoundry_theme::builtin_entries(),
                    },
                    &self.theme_id,
                ))
            }
            Outline => self.toggle_panel(Panel::Outline),
            Bookmarks => self.toggle_panel(Panel::Bookmarks),
            GoToBookmark => {
                if self.panel == Some(Panel::Bookmarks) {
                    self.sidebar_click(self.bookmark_selected);
                } else {
                    self.set_panel(Some(Panel::Bookmarks));
                }
            }
            DeleteBookmark if self.panel == Some(Panel::Bookmarks) => {
                if self.locked(Change::Structure) {
                    return;
                }
                if let Some(b) = self.docx.bookmarks().get(self.bookmark_selected) {
                    self.review_edit(
                        DocEdit::DeleteBookmark {
                            name: b.name.clone(),
                        },
                        "Bookmark deleted".into(),
                        "Bookmark",
                    );
                    self.bookmark_selected = self
                        .bookmark_selected
                        .min(self.docx.bookmarks().len().saturating_sub(1));
                }
            }
            DeleteBookmark => self.set_panel(Some(Panel::Bookmarks)),
            DrawerWidth => {
                self.drawer_width = Some(chrome_contract::default_drawer_width(self.vt.term_w));
                self.resize(self.vt.term_w, self.vt.term_h);
            }
            DrawerClose => self.set_panel(None),
            ScrollHome => {
                self.scroll_x_px = 0;
                self.vt.scroll_y_px = 0;
                self.clamp_scroll();
            }
            Gridlines => {
                self.gridlines = !self.gridlines;
            }
            SelectCell | SelectRow | SelectColumn | SelectTable | RowAbove | RowBelow
            | ColumnLeft | ColumnRight | DeleteTable | DeleteRow | DeleteColumn | MergeCells
            | SplitCells | CellAlign | CellFill | DistributeColumns | DistributeRows
            | FixedWidth | AutoFitContents | AutoFitWindow | TableStyle | FirstRow | LastRow
            | FirstColumn | LastColumn | BandedRows | BandedColumns | BorderEraser | SortTable
            | TableToText => self.table_command(cmd),
            DeleteImage => {
                if !self.locked(Change::Structure) {
                    self.delete_selected_image();
                }
            }
            SelectObject => {
                let items = self
                    .doc
                    .rendered_objects()
                    .into_iter()
                    .filter(|o| o.block_idx == self.active)
                    .collect::<Vec<_>>();
                let next = self
                    .object
                    .as_ref()
                    .and_then(|o| {
                        items.iter().position(|i| {
                            i.engine_target == o.engine_target
                                && i.drawing_index == o.drawing_index
                                && i.kind == o.kind
                        })
                    })
                    .map_or(0, |i| (i + 1) % items.len());
                if let Some(o) = items.get(next) {
                    self.select_object(o.clone());
                }
            }
            LockAspect => {
                self.lock_aspect = !self.lock_aspect;
                self.status = format!("Lock aspect: {}", on_off(self.lock_aspect));
            }
            ResetImageSize => {
                if let Some(p) = self
                    .doc
                    .para(self.active)
                    .and_then(|p| p.images.get(self.image?))
                    .and_then(|i| i.pixels.as_ref())
                {
                    self.resize_image((
                        p.width as u64 * image::EMU_PER_PX,
                        p.height as u64 * image::EMU_PER_PX,
                    ));
                }
            }
            DeleteObject if self.image.is_some() => self.dispatch_command(DeleteImage),
            DeleteObject | DeleteChart | DeleteTextbox | DeleteEquation => {
                self.open_dialog(D::DeleteObject)
            }
            ReplaceImage => self.open_dialog(D::InsertImage),
            EditTextbox => self.open_dialog(D::Textbox),
            Properties => self.open_dialog(D::DocumentProperties),
            Unprotect | RestrictEditing => self.open_dialog(D::Protection),
            Preferences => self.open_dialog(D::Preferences),
            LetterSpacing => self.open_dialog(D::LetterSpacing),
            RestartList => self.open_dialog(D::RestartList),
            NewStyle | UpsertStyle => self.open_dialog(D::StyleEditor),
            Defaults => self.open_dialog(D::DocDefaults),
            PageJump | GoTo | PageList => self.open_dialog(D::GoTo),
            InsertImage | InlineImage => self.open_dialog(D::InsertImage),
            ImageSize => self.open_dialog(D::ResizeImage),
            InsertTextbox => self.open_dialog(D::Textbox),
            UpdateChart | ChartTitle | ChartSource => self.open_dialog(D::ChartData),
            InsertEquation | EditEquation => self.open_dialog(D::Equation),
            Hyperlink => self.open_dialog(D::Hyperlink),
            AddBookmark => self.open_dialog(D::Bookmark),
            InsertField | DateTime | CrossReference => self.open_dialog(D::InsertField),
            Footnote | Endnote => self.open_dialog(D::Note),
            InsertSdt => self.open_dialog(D::ContentControl),
            AddComment => self.open_dialog(D::Comment),
            PageSetup | PageDecorations | LineNumbers | VerticalAlign | PageBorders
            | PageNumberFormat => self.open_dialog(D::PageSetup),
            Watermark => self.open_dialog(D::Watermark),
            TableProperties | ColumnWidth => self.open_dialog(D::TableProps),
            RowHeight | RepeatHeader | AllowRowSplit => self.open_dialog(D::RowProps),
            CellMargins | CellNoWrap | CellDirection | CellBorders | BorderPen => {
                self.open_dialog(D::CellProps)
            }

            Symbol => self.open_dialog(D::Literal("Insert symbol")),
            Caption => self.open_dialog(D::Literal("Caption")),
            CoverPage => self.open_dialog(D::Literal("Cover title")),
            PasteImage => {
                if !self.locked(Change::Structure) {
                    if let Some(path) = self.clipboard.image_file() {
                        self.insert_image(&path.to_string_lossy());
                    } else {
                        self.status = "Copy an image file first".into();
                    }
                }
            }
            ScrollVertical => {
                self.vt.scroll_y_px += self.vt.cell_h as i32 * 3;
                self.clamp_scroll();
            }
            ScrollHorizontal => {
                self.scroll_x_px += self.vt.cell_w as i32 * 3;
                self.clamp_scroll();
            }
            ReturnToReference => {
                self.set_panel(Some(Panel::Notes));
                self.sidebar_click(self.note_selected);
            }
            FirstLine if !self.locked(Change::Format) => self.format_active(|p| {
                let i = p.indent.get_or_insert_default();
                i.hanging_twips = None;
                i.first_line_twips = Some(if i.first_line_twips.unwrap_or(0) > 0 {
                    0
                } else {
                    360
                });
            }),
            FirstLine => {}
            Indents => self.open_dialog(D::Indents),
            DocumentDesign => self.dispatch_command(StylePicker),
            ParagraphFlow => self.paragraph_props(None, None, true),
            FocusMode => {
                let (pin, ruler) = self.focus_restore.take().unwrap_or_else(|| {
                    self.focus_restore = Some((self.ribbon.pinned, self.show_ruler));
                    self.set_panel(None);
                    (false, false)
                });
                self.ribbon.set_pinned(pin);
                self.show_ruler = ruler;
                self.resize(self.vt.term_w, self.vt.term_h);
            }
            ReadMode => {
                self.reading = !self.reading;
                self.status = format!("Read mode {}", on_off(self.reading));
            }
            ShowResolved => {
                self.hide_resolved = !self.hide_resolved;
                self.comment_selected = 0;
                self.set_panel(Some(Panel::Comments));
            }
            FilterRevisions => {
                let authors = self
                    .docx
                    .revisions()
                    .iter()
                    .filter_map(|r| r.author.clone())
                    .collect::<std::collections::BTreeSet<_>>();
                self.revision_filter = authors
                    .into_iter()
                    .find(|s| self.revision_filter.as_ref().is_none_or(|prev| s > prev));
                self.rev_selected = 0;
                self.set_panel(Some(Panel::Revisions));
                self.status = self
                    .revision_filter
                    .clone()
                    .unwrap_or_else(|| "All authors".into());
            }
            SaveSnippet => self.snippet = Some(self.selection_clip()),
            InsertSnippet => {
                if let Some(clip) = self.snippet.clone() {
                    self.paste_clip(clip, false);
                }
            }
            ChangeCase | TextToTable | Sort => self.transform_selection(cmd),
            BlankPage if !self.locked(Change::Structure) => {
                self.begin_edit(false);
                self.split_at_caret();
                self.doc
                    .format_para(self.active, |p| p.page_break_before = true);
                self.split_at_caret();
                self.doc
                    .format_para(self.active, |p| p.page_break_before = true);
                self.after_move();
            }
            BlankPage | InsertChart | Compare | Combine | ObjectPosition | WrapText
            | BringForward | SendBackward | AlignObjects | GroupObjects | CollapseHeading
            | MoveHeading => {}
        }
        if !matches!(cmd, SelectTab(_) | PinToggle | CollapseToggle | KeyTips) {
            self.ribbon.close_transient();
        }
        self.sync_ribbon();
        self.ensure_paginated();
    }

    fn set_markup(&mut self, view: MarkupView) {
        self.doc.set_markup(view);
        self.paginated = None;
        self.scroll_to_caret();
    }

    fn popover_result(&mut self, out: PopoverOutcome) {
        use popover::{ColorTarget, FontTarget, Ink};
        use PopoverChoice::*;
        if out == PopoverOutcome::Pending {
            return;
        }
        if let Some(pop) = self.popover.take() {
            self.hangul_mode = pop.editor.hangul;
        }
        let PopoverOutcome::Selected(choice) = out else {
            return;
        };
        if matches!(
            choice,
            Margins(_)
                | Paper(_)
                | Landscape(_)
                | Columns(_)
                | Section(_)
                | PageNumber(_)
                | Slot(_)
        ) && self.locked(Change::Structure)
        {
            return;
        }
        match choice {
            Command(cmd) => self.dispatch_command(cmd),
            Font { family: None, .. } => {
                let defaults = self.docx.doc_defaults();
                let font = defaults
                    .east_asia_font
                    .clone()
                    .or_else(|| defaults.font.clone());
                self.apply_style(|r| {
                    r.east_asia_font = None;
                    if font.is_some() {
                        r.font.clone_from(&font);
                    }
                });
            }
            Font { target, family } => self.apply_style(|r| {
                if target != FontTarget::EastAsia {
                    r.font.clone_from(&family);
                }
                if target != FontTarget::Latin {
                    r.east_asia_font.clone_from(&family);
                }
            }),
            FontSize(v) => self.apply_style(|r| r.font_size_half_pt = Some(v)),
            Style(entry) => self.apply_entry(entry),
            EditStyle(entry) => {
                self.open_dialog(DialogKind::StyleEditor);
                if let Some(d) = &mut self.form_dialog {
                    d.preset("ID", &entry.id);
                    d.preset("Name", &entry.name);
                    select_field(d, "Kind", entry.character as usize);
                    if let Some(p) = self.docx.style_own_run_props(&entry.id, entry.character) {
                        let mut tri = |label, value| {
                            if let Some(on) = value {
                                select_field(d, label, if on { 1 } else { 2 });
                            }
                        };
                        tri("Bold", p.bold);
                        tri("Italic", p.italic);
                        tri("Underline", p.underline);
                        d.preset("Font", p.font.as_deref().unwrap_or_default());
                        d.preset("East Asia", p.east_asia_font.as_deref().unwrap_or_default());
                        d.preset("Color", p.color.as_deref().unwrap_or_default());
                        if let Some(size) = p.font_size_half_pt {
                            d.preset("Size", &(f32::from(size) / 2.).to_string());
                        }
                    }
                }
            }
            Color(target, ink) => {
                let hex = match ink {
                    Ink::Rgb(s) => Some(s),
                    _ => None,
                };
                match target {
                    ColorTarget::Text => {
                        self.last_text_color = hex.clone();
                        self.apply_style(|r| r.color.clone_from(&hex));
                    }
                    ColorTarget::Shading => self.apply_style(|r| r.shading.clone_from(&hex)),
                    ColorTarget::PageBg | ColorTarget::Border => {
                        if self.locked(Change::Structure) {
                            return;
                        }
                        let edit = DocEdit::SetPageDecorations {
                            section_index: None,
                            page_borders: PropChange::Keep,
                            page_background: hex.map_or(PropChange::Clear, PropChange::Set),
                            vertical_align: PropChange::Keep,
                            line_numbering: PropChange::Keep,
                        };
                        self.review_edit(edit, "Page color updated".into(), "Page color");
                    }
                }
            }
            Highlight(v) => self.apply_style(|r| r.highlight = Some(v.clone())),
            Underline(v) => self.apply_style(|r| {
                r.underline = v != "none";
                r.underline_style = Some(v.clone());
            }),
            List(kind) => self.set_list(kind, None),
            InsertTable { rows, cols } => {
                if !self.locked(Change::Structure) {
                    self.insert_table(&format!("{rows}x{cols}"));
                }
            }
            Zoom(mode) => self.set_zoom_mode(mode),
            Markup(view) => self.set_markup(view),
            Margins(_) | Paper(_) | Landscape(_) | Columns(_) => {
                let now = self.docx.page_setup();
                let landscape = if let Landscape(l) = choice {
                    l
                } else {
                    now.landscape
                };
                let (w, h) = if let Paper(p) = choice {
                    let (w, h) = p.mm();
                    (twips(w), twips(h))
                } else {
                    (
                        now.width_twips.min(now.height_twips),
                        now.width_twips.max(now.height_twips),
                    )
                };
                let (w, h) = if landscape { (h, w) } else { (w, h) };
                let [top, right, bottom, left] = if let Margins(m) = choice {
                    m.map(|v| Some(twips(v)))
                } else {
                    [None; 4]
                };
                let edit = if let Columns(num) = choice {
                    DocEdit::SetSectionColumns {
                        section_index: None,
                        columns: bitefoundry_docx::SectionColumns {
                            num,
                            equal_width: true,
                            cols: vec![],
                            ..now.columns.clone()
                        },
                    }
                } else {
                    DocEdit::SetPageSetup {
                        section_index: None,
                        width_twips: Some(w),
                        height_twips: Some(h),
                        landscape: Some(landscape),
                        margin_top_twips: top.map(|v| v as i32),
                        margin_right_twips: right,
                        margin_bottom_twips: bottom.map(|v| v as i32),
                        margin_left_twips: left,
                        margin_header_twips: None,
                        margin_footer_twips: None,
                        margin_gutter_twips: None,
                        different_first_page: None,
                        page_num_start: PropChange::Keep,
                        page_num_fmt: PropChange::Keep,
                    }
                };
                self.review_edit(edit, "Page setup updated".into(), "Page setup");
            }
            Section(break_type) => {
                self.review_edit(
                    DocEdit::InsertSectionBreak {
                        after_path: self.live_path(self.focus()),
                        break_type,
                    },
                    "Break inserted".into(),
                    "Section",
                );
            }
            LineSpacing(line) => {
                if !self.locked(Change::Format) {
                    self.format_active(|p| {
                        let s = p.spacing.get_or_insert_default();
                        s.line = Some(line);
                        s.line_rule = Some("auto".into());
                    });
                }
            }
            PageNumber(style) => {
                if self.editing_story.is_none() {
                    self.story_command(Cmd::Footer);
                }
                if style == PageNumberStyle::PageOfTotal {
                    if let Err(e) = self.page_total() {
                        self.status = e;
                    }
                } else {
                    self.story_field("PAGE");
                }
            }
            Slot(slot) => self.begin_story(
                self.docx.sections().len().saturating_sub(1),
                if self.dialog_command == Cmd::Footer {
                    HeaderFooterKind::Footer
                } else {
                    HeaderFooterKind::Header
                },
                slot,
            ),
            Protection(kind) => {
                self.open_dialog(DialogKind::Protection);
                if let Some(d) = &mut self.form_dialog {
                    select_field(
                        d,
                        "Restriction",
                        match kind {
                            Some(ProtectionKind::ReadOnly) => 0,
                            Some(ProtectionKind::Comments) => 1,
                            Some(ProtectionKind::TrackedChanges) => 2,
                            Some(ProtectionKind::Forms) => 3,
                            _ => 4,
                        },
                    );
                }
            }
            Tab(align) => self.active_tab_align = align,
        }
    }

    fn open_dialog(&mut self, kind: DialogKind) {
        use DialogKind::*;
        let change = match kind {
            Output(_) | GoTo | Preferences | Protection | SignedSave => None,
            Comment => Some(Change::Comment),
            StyleEditor | DocDefaults => Some(Change::Style),
            LetterSpacing | Hyperlink => Some(Change::Format),
            _ => Some(Change::Structure),
        };
        if change.is_some_and(|c| self.locked(c)) {
            return;
        }
        let mut d = FormDialog::for_command(kind, self.dialog_command);
        let cmd = self.dialog_command;
        if let Some(o) = &self.object {
            self.status =
                o.engine_target
                    .replacen(&o.orig_para_path, &self.live_path(self.focus()), 1);
        }
        let path = self
            .para()
            .and_then(|p| p.orig_path.as_deref())
            .unwrap_or_default();
        let chosen = |anchor: &str, target: &str| {
            self.object
                .as_ref()
                .map_or(anchor == path, |o| o.engine_target == target)
        };
        match kind {
            DeleteObject | Textbox if cmd != Cmd::InsertTextbox => {
                let entry = self
                    .docx
                    .textboxes()
                    .iter()
                    .find(|b| chosen(&b.anchor_path, &b.target));
                let target = self
                    .object
                    .as_ref()
                    .map(|o| o.engine_target.as_str())
                    .or_else(|| match cmd {
                        Cmd::DeleteChart => self
                            .docx
                            .charts()
                            .iter()
                            .find(|c| c.para_path == path)
                            .map(|c| c.target.as_str()),
                        Cmd::DeleteEquation => self
                            .docx
                            .equations()
                            .iter()
                            .find(|e| e.para_path == path)
                            .map(|e| e.target.as_str()),
                        _ => entry.map(|b| b.target.as_str()),
                    });
                if kind == DeleteObject {
                    d.preset("Target", target.unwrap_or_default());
                } else if let Some(b) = entry {
                    d.preset("Text", &b.paragraphs.join("\n"));
                }
            }
            DocumentProperties => d = FormDialog::properties(&self.docx.core_properties()),
            Protection if cmd == Cmd::Unprotect => select_field(&mut d, "Restriction", 4),
            Preferences => {
                d.preset("Theme ID", &self.theme_id);
                select_field(
                    &mut d,
                    "Ruler",
                    (self.ruler_unit == RulerUnit::Inch) as usize,
                );
                for (name, value) in [
                    ("Dark paper", self.dark_paper),
                    ("Show mini-bar", self.show_mini_bar),
                    ("Ctrl+= for subscript", self.legacy_ctrl_equals_subscript),
                ] {
                    d.field_mut(name).kind = dialog::FieldKind::Checkbox(value);
                }
            }
            Watermark => {
                if let Some(mark) = self.docx.watermark() {
                    d.preset("Text", &mark.text);
                    d.preset("Font", mark.font.as_deref().unwrap_or_default());
                    d.preset("Color", mark.color.as_deref().unwrap_or_default());
                    d.field_mut("Diagonal").kind = dialog::FieldKind::Checkbox(mark.diagonal);
                    d.field_mut("Semitransparent").kind =
                        dialog::FieldKind::Checkbox(mark.semitransparent);
                }
            }
            PageSetup => preset_page(&mut d, &self.docx, self.section()),
            ChartData => {
                if let Some(chart) = self
                    .docx
                    .charts()
                    .iter()
                    .find(|c| chosen(&c.para_path, &c.target))
                {
                    d = FormDialog::chart(chart);
                } else {
                    self.status = "Select a paragraph containing a chart to edit its data".into();
                    return;
                }
            }
            Equation if cmd == Cmd::EditEquation => {
                if let Some(e) = self
                    .docx
                    .equations()
                    .iter()
                    .find(|e| chosen(&e.para_path, &e.target))
                {
                    d.preset("LaTeX", &e.latex);
                }
            }
            ResizeImage | InsertImage if matches!(cmd, Cmd::ImageSize | Cmd::ReplaceImage) => {
                if let Some(img) = self
                    .doc
                    .para(self.active)
                    .and_then(|p| p.images.get(self.image?))
                {
                    d.preset("Width", &format!("{:.2}", img.width_emu as f64 / 36000.));
                    d.preset("Height", &format!("{:.2}", img.height_emu as f64 / 36000.));
                    if cmd == Cmd::ReplaceImage {
                        d.preset("Alt text", img.name.as_deref().unwrap_or_default());
                    }
                    d.field_mut("Lock aspect").kind = dialog::FieldKind::Checkbox(self.lock_aspect);
                }
            }
            Comment => {
                if self.locked(Change::Comment) {
                    return;
                }
                d.preset("Author", &self.author);
            }
            Note => select_field(&mut d, "Kind", (cmd == Cmd::Endnote) as usize),
            Hyperlink => {
                if let Some(target) = &self.style.hyperlink {
                    d.preset("Target", target);
                }
            }
            Indents => {
                if let Some(i) = self.para().and_then(|p| p.indent.as_ref()) {
                    for (name, v) in [
                        ("Left", i.left_twips.unwrap_or_default()),
                        ("Right", i.right_twips.unwrap_or_default()),
                        ("First line", i.first_line_twips.unwrap_or_default() as i32),
                        ("Hanging", i.hanging_twips.unwrap_or_default() as i32),
                    ] {
                        d.preset(name, &format!("{:.2}", v as f64 * 25.4 / 1440.));
                    }
                }
            }
            InsertField | GoTo => {
                if cmd == Cmd::PageJump {
                    d.focus_field(1);
                }
                d.bookmarks(
                    self.docx
                        .bookmarks()
                        .iter()
                        .map(|b| b.name.clone())
                        .collect(),
                );
                if cmd == Cmd::StoryProperty {
                    select_field(&mut d, "Field", 6);
                } else if cmd == Cmd::CrossReference {
                    select_field(&mut d, "Field", 1);
                }
            }
            _ => {}
        }
        d.editor.hangul = self.hangul_mode;
        self.form_dialog = Some(d);
    }

    fn dialog_result(&mut self, out: DialogOutcome) {
        match out {
            DialogOutcome::Pending => return,
            DialogOutcome::Cancelled => self.cancel_save(),
            DialogOutcome::Submitted(result) => {
                if let Err(e) = self.apply_form(*result) {
                    self.status = e.clone();
                    if let Some(d) = self.form_dialog.as_mut() {
                        d.set_error(d.fields[d.focus].label, e);
                    }
                    return;
                }
            }
        }
        if let Some(d) = self.form_dialog.take() {
            self.hangul_mode = d.editor.hangul;
        }
    }

    fn apply_form(&mut self, result: DialogResult) -> Result<(), String> {
        use bitefoundry_docx::{
            ParagraphSpacing, RowHeight, StyleParaProps, StyleRunPatch, TableWidth,
        };
        use DialogResult::*;
        use PropChange::{Clear, Keep, Set};
        let mut opts = self.edit_options();
        let focus = self.focus();
        let (path, at_char) = if let Some(position) = self.story_position() {
            position
        } else {
            (
                self.live_path(focus),
                Some(self.at_char(focus, self.caret())),
            )
        };
        let table = || {
            path.split_once("/tr[")
                .map(|(p, _)| p.to_string())
                .ok_or("Select a table cell")
        };
        let emu = |mm: f64| (mm * 36000.).round() as u64;
        let image_size =
            |w: f64, h: f64, lock: bool, x: u64, y: u64| -> Result<(u64, u64), String> {
                if !lock {
                    return Ok((emu(w), emu(h)));
                }
                if x == 0 || y == 0 {
                    return Err("Image has no usable aspect ratio".into());
                }
                let ratio = y as f64 / x as f64;
                Ok(
                    if self
                        .form_dialog
                        .as_ref()
                        .is_some_and(FormDialog::height_drives)
                    {
                        (emu(h / ratio).max(1), emu(h))
                    } else {
                        (emu(w), emu(w * ratio).max(1))
                    },
                )
            };
        let spacing = |line: Option<u32>| {
            line.map(|line| ParagraphSpacing {
                line: Some(line),
                line_rule: Some("auto".into()),
                ..Default::default()
            })
        };
        let original = self
            .para()
            .and_then(|p| p.orig_path.as_deref())
            .unwrap_or_default();
        let chosen = |anchor: &str, target: &str| {
            self.object
                .as_ref()
                .map_or(anchor == original, |o| o.engine_target == target)
        };
        let live = |target: &str| target.replacen(original, &path, 1);
        let mut batch = Vec::new();
        let global_style = matches!(result, UpsertStyle { .. });
        let edit = match result {
            Indents(i) => {
                self.paragraph_props(Some(i), None, false);
                return Ok(());
            }
            Literal(text) if self.dialog_command == Cmd::CoverPage => {
                if self.locked(Change::Structure) {
                    return Err(self.status.clone());
                }
                self.begin_edit(false);
                self.set_focus(Focus::Paragraph(0));
                let p = self.para_mut().unwrap();
                p.editor.set_selection(Selection::None);
                p.set_caret(0);
                self.doc.insert(
                    self.focus(),
                    0,
                    &text,
                    &StyledRunInput {
                        bold: true,
                        font_size_half_pt: Some(56),
                        ..Default::default()
                    },
                );
                self.split_at_caret();
                self.doc.format_para(1, |p| p.page_break_before = true);
                self.after_move();
                return Ok(());
            }
            Literal(text) if self.dialog_command == Cmd::Symbol => {
                if self.editing_story.is_some() {
                    self.story_type(&text, false);
                } else {
                    self.paste_document(&text);
                }
                return Ok(());
            }
            Literal(text) => DocEdit::InsertParagraphAfter {
                after_path: Some(path.split("/tr[").next().unwrap().into()),
                runs: vec![StyledRunInput {
                    text,
                    ..Default::default()
                }],
                heading_level: None,
                align: None,
                style_id: None,
                list: None,
            },
            DeleteObject => match self.dialog_command {
                Cmd::DeleteChart | Cmd::DeleteObject
                    if self.ribbon_snapshot().focus_context == FocusContext::Chart =>
                {
                    DocEdit::DeleteChart {
                        target: live(
                            &self
                                .docx
                                .charts()
                                .iter()
                                .find(|c| chosen(&c.para_path, &c.target))
                                .ok_or("Select chart")?
                                .target,
                        ),
                    }
                }
                Cmd::DeleteEquation | Cmd::DeleteObject
                    if self.ribbon_snapshot().focus_context == FocusContext::Equation =>
                {
                    DocEdit::DeleteEquation {
                        target: live(
                            &self
                                .docx
                                .equations()
                                .iter()
                                .find(|c| chosen(&c.para_path, &c.target))
                                .ok_or("Select equation")?
                                .target,
                        ),
                    }
                }
                _ => DocEdit::DeleteTextbox {
                    target: live(
                        &self
                            .docx
                            .textboxes()
                            .iter()
                            .find(|c| chosen(&c.anchor_path, &c.target))
                            .ok_or("Select text box")?
                            .target,
                    ),
                },
            },
            EditTextbox(text) => DocEdit::SetTextboxText {
                target: live(
                    &self
                        .docx
                        .textboxes()
                        .iter()
                        .find(|c| chosen(&c.anchor_path, &c.target))
                        .ok_or("Select text box")?
                        .target,
                ),
                paragraphs: text.lines().map(String::from).collect(),
            },
            result @ (Story { .. } | Properties(_) | Protection { .. } | PageSetup { .. }) => {
                let batch = document_edits(&self.docx, result, &mut opts)?;
                self.apply_edits_with_options(&batch, opts)?;
                self.status = "Applied".into();
                return Ok(());
            }
            SignedSave(choice) => {
                let path = self.path.clone().ok_or("Choose Save As")?;
                match choice {
                    dialog::SignedSaveChoice::OverwriteOriginal => {
                        self.write_document(path, false);
                        self.quit_if_saved();
                    }
                    dialog::SignedSaveChoice::SaveUnsignedCopy => {
                        self.status = crate::ops::save_unsigned(
                            &self.live_doc().map_err(|e| e.to_string())?,
                            &path,
                        )
                        .map_err(|e| e.to_string())?;
                        self.cancel_save();
                    }
                    dialog::SignedSaveChoice::Cancel => self.cancel_save(),
                }
                return Ok(());
            }
            Output(request) => {
                let doc = self.live_doc().map_err(|e| e.to_string())?;
                self.status = tui::output_draft(
                    request,
                    &doc,
                    self.path.as_deref(),
                    self.desktop_enabled,
                    &mut self.print_files,
                    &mut self.menu,
                )?;
                return Ok(());
            }
            TableProps {
                align,
                indent_mm,
                width_mm,
                fixed,
                borders,
                shading,
                margins_mm,
            } => {
                let table_path = table()?;
                if self.dialog_command == Cmd::ColumnWidth {
                    let Set(mm) = width_mm else {
                        return Err("Enter a column width".into());
                    };
                    let mut widths = self.widths(self.active);
                    for (r, c) in self.command_cells() {
                        let f = self.doc.table(self.active).unwrap().footprint(r, c);
                        *widths.get_mut(f.col_start).ok_or("Column outside table")? = twips(mm);
                    }
                    batch.push(DocEdit::SetTableLayout {
                        table_path: table_path.clone(),
                        width: Some(TableWidth::Dxa(
                            widths.iter().copied().fold(0, u32::saturating_add),
                        )),
                        col_widths_dxa: Some(widths),
                    });
                } else if !width_mm.is_keep() {
                    batch.push(DocEdit::SetTableLayout {
                        table_path: table_path.clone(),
                        width: match width_mm {
                            Set(mm) => Some(TableWidth::Dxa(twips(mm))),
                            _ => None,
                        },
                        col_widths_dxa: None,
                    });
                }
                DocEdit::SetTableProps {
                    table_path,
                    tbl_style: None,
                    tbl_look: None,
                    borders: Some(map_change(borders, cell_borders)),
                    shading: Some(shading),
                    align: Some(align),
                    indent_dxa: Some(map_change(indent_mm, |v| (v * 1440. / 25.4).round() as i32)),
                    cell_margins: cell_margins(margins_mm),
                    layout_fixed: fixed,
                }
            }
            RowProps {
                height_mm,
                rule,
                repeat,
                allow_split,
            } => DocEdit::SetTableRowProps {
                table_path: table()?,
                row: self.cell.0 + 1,
                height: Some(map_change(height_mm, |v| RowHeight {
                    val_twips: twips(v),
                    rule,
                })),
                cant_split: allow_split.map(|b| !b),
                tbl_header: repeat,
            },
            CellProps {
                margins_mm,
                v_align,
                direction,
                no_wrap,
                shading,
                borders,
            } => DocEdit::TableStyleCell {
                cell_path: path
                    .rsplit_once("/p[")
                    .ok_or("Select a cell")?
                    .0
                    .to_string(),
                shading,
                v_align,
                borders: match borders {
                    Keep => None,
                    Clear => Some(Default::default()),
                    Set(v) => Some(cell_borders(v)),
                },
                margins: cell_margins(margins_mm),
                text_direction: Some(direction),
                no_wrap,
            },
            Watermark {
                section_index,
                text,
                font,
                color,
                diagonal,
                semitransparent,
                clear,
            } => DocEdit::SetWatermark {
                section_index,
                action: if clear {
                    WatermarkAction::Clear
                } else {
                    WatermarkAction::Set(WatermarkSpec {
                        text,
                        font,
                        color,
                        diagonal,
                        semitransparent,
                    })
                },
            },
            UpsertStyle {
                style_id,
                name,
                is_character,
                based_on,
                next,
                is_default,
                quick_format,
                bold,
                italic,
                underline,
                settings: v,
            } => {
                let upsert = DocEdit::UpsertStyle {
                    style_id: style_id.clone(),
                    name,
                    is_character,
                    based_on,
                    next,
                    is_default,
                    quick_format,
                    para_props: (!is_character).then(|| {
                        Box::new(StyleParaProps {
                            align: v.align,
                            spacing: spacing(v.line),
                            ..Default::default()
                        })
                    }),
                    run_props: None,
                };
                // Presets can be lossy (for example, double underline is shown as Yes).
                fn changed<T: PartialEq>(value: Option<T>, old: Option<T>) -> Option<T> {
                    value.filter(|v| Some(v) != old.as_ref())
                }
                let old = self
                    .docx
                    .style_own_run_props(&style_id, is_character)
                    .unwrap_or_default();
                let patch = StyleRunPatch {
                    bold: changed(bold, old.bold),
                    italic: changed(italic, old.italic),
                    underline: changed(underline, old.underline),
                    font: changed(v.font, old.font),
                    east_asia_font: changed(v.east_asia_font, old.east_asia_font),
                    font_size_half_pt: changed(v.font_size_half_pt, old.font_size_half_pt),
                    color: changed(v.color, old.color),
                    ..Default::default()
                };
                if patch == StyleRunPatch::default() {
                    upsert
                } else {
                    batch.push(upsert);
                    DocEdit::PatchStyleRun {
                        style_id,
                        is_character,
                        props: Box::new(patch),
                    }
                }
            }
            SetDocDefaults(v) => DocEdit::SetDocDefaults {
                font: v.font,
                east_asia_font: v.east_asia_font,
                font_size_half_pt: v.font_size_half_pt,
                color: v.color,
                align: v.align,
                spacing: spacing(v.line),
            },
            ChartData {
                title,
                categories,
                series,
                workbook,
                replace_workbook,
            } => {
                let chart = self
                    .docx
                    .charts()
                    .iter()
                    .find(|c| chosen(&c.para_path, &c.target))
                    .ok_or("Select a chart")?;
                let bytes = if replace_workbook {
                    Some(
                        std::fs::read(
                            crate::ops::PathScope::default()
                                .resolve(&workbook.ok_or("Choose a workbook")?)
                                .map_err(|e| e.to_string())?,
                        )
                        .map_err(|e| e.to_string())?,
                    )
                } else {
                    None
                };
                DocEdit::UpdateChart {
                    target: live(&chart.target),
                    title: Some(title),
                    categories: Some(categories),
                    series: Some(series),
                    embedded_xlsx_bytes: bytes,
                }
            }
            Equation { latex, display } => DocEdit::InsertEquation {
                path,
                latex,
                display,
            },
            EditEquation(latex) => DocEdit::SetEquation {
                target: live(
                    &self
                        .docx
                        .equations()
                        .iter()
                        .find(|e| chosen(&e.para_path, &e.target))
                        .ok_or("Select equation")?
                        .target,
                ),
                latex,
            },
            Hyperlink {
                display,
                target,
                remove,
            } => {
                if self.locked(Change::Text) {
                    return Err(self.status.clone());
                }
                if !display.is_empty() && !remove {
                    self.begin_edit(false);
                    let old = self.style.hyperlink.replace(target);
                    self.insert(&display);
                    self.style.hyperlink = old;
                } else {
                    self.set_hyperlink(if remove { "" } else { &target });
                }
                return Ok(());
            }
            Bookmark(name) => {
                let slices = self.selected_slices();
                let (start_path, start_char, end_path, end_char) =
                    match (slices.first(), slices.last()) {
                        (Some(&(a, start, _)), Some(&(b, _, end))) => (
                            self.live_path(a),
                            Some(self.at_char(a, start)),
                            (a != b).then(|| self.live_path(b)),
                            Some(self.at_char(b, end)),
                        ),
                        _ => (path, at_char, None, at_char),
                    };
                DocEdit::AddBookmark {
                    name,
                    start_path,
                    start_char,
                    end_path,
                    end_char,
                }
            }
            InsertField {
                instruction,
                cached,
            } => DocEdit::InsertField {
                path,
                at_char,
                instruction,
                cached_result: (!cached.is_empty()).then_some(cached),
            },
            Textbox {
                text,
                wrap,
                width_mm,
                height_mm,
            } => DocEdit::InsertTextbox {
                path,
                paragraphs: text.lines().map(String::from).collect(),
                width_emu: emu(width_mm),
                height_emu: emu(height_mm),
                x_emu: 0,
                y_emu: 0,
                wrap,
                fill_color: None,
                border_color: None,
            },
            InsertImage {
                path: file,
                alt,
                width_mm,
                height_mm,
                lock_aspect,
            } => {
                let (_, image_bytes, name) = Self::read_image(&file).map_err(|e| e.to_string())?;
                let (img, ext) = image::decode(&image_bytes)?;
                let (width_emu, height_emu) = image_size(
                    width_mm,
                    height_mm,
                    lock_aspect,
                    img.width as u64,
                    img.height as u64,
                )?;
                let alt_name = if alt.is_empty() { name } else { Some(alt) };
                if self.dialog_command == Cmd::ReplaceImage {
                    let Focus::Image { block, image_idx } = focus else {
                        return Err("Select image".into());
                    };
                    let drawing_index = self.live_drawing(block, image_idx);
                    self.apply_edits_with_options(
                        &[
                            DocEdit::ReplaceImage {
                                path: path.clone(),
                                drawing_index,
                                image_bytes,
                                extension: ext.into(),
                                alt_name,
                            },
                            DocEdit::ResizeImage {
                                path,
                                drawing_index,
                                width_emu,
                                height_emu,
                            },
                        ],
                        opts,
                    )?;
                    self.status = "Image replaced".into();
                    return Ok(());
                }
                if self.dialog_command == Cmd::InsertImage && self.editing_story.is_none() {
                    return self.add_picture(image_bytes, alt_name, Some((width_emu, height_emu)));
                }
                DocEdit::InsertInlineImage {
                    path,
                    at_char,
                    image_bytes,
                    extension: ext.into(),
                    width_emu: Some(width_emu),
                    height_emu: Some(height_emu),
                    alt_name,
                }
            }
            ResizeImage {
                width_mm,
                height_mm,
                lock_aspect,
            } => {
                let Focus::Image { block, image_idx } = focus else {
                    return Err("Select a picture".into());
                };
                let img = self
                    .doc
                    .para(block)
                    .and_then(|p| p.images.get(image_idx))
                    .ok_or("Select a picture")?;
                let (width_emu, height_emu) = image_size(
                    width_mm,
                    height_mm,
                    lock_aspect,
                    img.width_emu,
                    img.height_emu,
                )?;
                DocEdit::ResizeImage {
                    path,
                    drawing_index: self.live_drawing(block, image_idx),
                    width_emu,
                    height_emu,
                }
            }
            Comment { author, text } => {
                self.begin_comment();
                self.prompt = None;
                opts.author = author;
                let (start_path, start_char, end_path, end_char) = self.comment_anchor.clone();
                DocEdit::AddComment {
                    start_path,
                    start_char,
                    end_path,
                    end_char,
                    text,
                }
            }
            Note {
                kind,
                text,
                rich_story,
            } => {
                let old: Vec<_> = self
                    .docx
                    .notes()
                    .iter()
                    .filter(|n| n.kind == kind)
                    .map(|n| n.id)
                    .collect();
                self.apply_semantic_edit(DocEdit::AddNote {
                    kind,
                    path,
                    at_char,
                    text,
                })?;
                self.status = format!("{kind:?} added");
                if rich_story {
                    if let Some(n) = self
                        .docx
                        .notes()
                        .iter()
                        .find(|n| n.kind == kind && !old.contains(&n.id))
                    {
                        self.rich_note(kind, n.id);
                    }
                }
                return Ok(());
            }
            InsertSdt {
                kind,
                alias,
                tag,
                placeholder,
                lock,
                value,
            } => DocEdit::InsertSdt {
                after_path: None,
                in_paragraph: Some(path),
                at_char,
                kind,
                alias,
                tag,
                placeholder,
                lock,
                value,
            },
            RestartList { start } => {
                self.set_list(self.list_kind(), Some(start));
                return Ok(());
            }
            LetterSpacing(v) => {
                self.apply_style(|r| match v {
                    Set(n) => r.letter_spacing_twips = Some(n),
                    Clear => r.letter_spacing_twips = Some(0),
                    Keep => {}
                });
                return Ok(());
            }
            GoTo(dialog::Destination::Bookmark(name)) => {
                let b = self
                    .docx
                    .bookmarks()
                    .iter()
                    .find(|b| b.name == name)
                    .and_then(|b| b.start_path.as_deref())
                    .and_then(|p| self.focus_of_orig_path_or_outer_cell(p))
                    .ok_or("Bookmark not found")?;
                self.jump_to_focus(b);
                return Ok(());
            }
            GoTo(dest) => {
                if self.view_mode != ViewMode::Paginated {
                    self.toggle_view();
                }
                self.ensure_paginated();
                let layout = self.paginated.as_ref().ok_or("No pages")?;
                let page = match dest {
                    dialog::Destination::Page(n) => layout.pages.get(n.saturating_sub(1)),
                    dialog::Destination::Section(n) => {
                        layout.pages.iter().find(|p| p.section_index == n)
                    }
                    _ => None,
                }
                .ok_or("Destination not found")?;
                use paginate::PageSliceKind::*;
                let target = page.slices.iter().find_map(|s| match &s.kind {
                    Paragraph {
                        block_idx,
                        line_start,
                        ..
                    } => {
                        let p = layout.paras.get(block_idx)?;
                        Some((
                            Focus::Paragraph(*block_idx),
                            p.lines
                                .get(*line_start)
                                .map_or(0, |l| p.offsets.edited(l.byte_start)),
                        ))
                    }
                    Table {
                        block_idx, rows, ..
                    } => {
                        let t = self.doc.table(*block_idx)?;
                        let row = rows
                            .iter()
                            .map(|r| r.row_idx)
                            .find(|&r| !t.rows[r].cells.is_empty())?;
                        let (row, col) = t.master(row, 0);
                        Some((
                            Focus::Cell {
                                block: *block_idx,
                                row,
                                col,
                                para: 0,
                            },
                            0,
                        ))
                    }
                });
                self.fit_page_anchor = page.page_index;
                self.vt.scroll_y_px = (f64::from(page.sheet_y_px) * self.projection().scale) as i32;
                if let Some((at, byte)) = target {
                    self.set_focus(at);
                    if let Some(p) = self.para_mut() {
                        p.editor.set_selection(Selection::None);
                        p.set_caret(byte);
                    }
                    self.sync_style();
                }
                self.clamp_scroll();
                return Ok(());
            }
            Preferences {
                theme_id,
                dark_paper,
                ruler_unit,
                show_mini_bar,
                legacy_ctrl_equals_subscript,
            } => {
                if !self.apply_theme(theme_id, Some(dark_paper)) {
                    return Err("Unknown theme ID".into());
                }
                self.ruler_unit = ruler_unit;
                self.show_mini_bar = show_mini_bar;
                self.legacy_ctrl_equals_subscript = legacy_ctrl_equals_subscript;
                self.resize(self.vt.term_w, self.vt.term_h);
                return Ok(());
            }
        };
        if self.editing_story.is_some() && !global_style {
            return self.story_apply(vec![edit]);
        }
        batch.extend(self.expand_cells(edit));
        self.apply_edits_with_options(&batch, opts)?;
        self.object = None;
        self.status = match self.dialog_command {
            Cmd::AddComment => "Comment added",
            _ => "Applied",
        }
        .into();
        Ok(())
    }

    fn confirm_key(&self) -> KeyCode {
        KeyCode::Char(if matches!(self.prompt, Some(Prompt::OverwriteExternal)) {
            'o'
        } else {
            'y'
        })
    }

    fn show_selection(&mut self) {
        if self.show_mini_bar && self.has_selection() && !self.modal() && self.find_bar.is_none() {
            if let Some((x, y)) = self.caret_cell() {
                self.mini_bar.show(Rect::new(x, y, 1, 1));
            }
        } else {
            self.mini_bar.dismiss();
        }
    }

    fn sync_ribbon(&mut self) {
        if self.ribbon_expanded != self.ribbon.expanded {
            self.ribbon_expanded = self.ribbon.expanded;
            self.resize(self.vt.term_w, self.vt.term_h);
        }
    }

    pub fn studio_palette(&self) -> StudioPalette {
        match self.theme_id.as_str() {
            "editorial-light" => StudioPalette::LIGHT,
            "editorial-dark" => StudioPalette::DARK,
            _ => StudioPalette::from_semantic(&self.theme, self.dark_paper),
        }
    }

    // Use the same opaque Studio tokens in the few remaining cell dialogs.
    fn modal_theme(id: &str, mut tokens: bitefoundry_theme::ThemeTokens) -> SemanticStyles {
        let palette = match id {
            "editorial-light" => StudioPalette::LIGHT,
            "editorial-dark" => StudioPalette::DARK,
            _ => return SemanticStyles::new(tokens),
        };
        let rgb = |[r, g, b, _]: pixel_ui::Rgba| ratatui::style::Color::Rgb(r, g, b);
        tokens.bg_canvas = rgb(palette.chrome_bg);
        tokens.bg_header = rgb(palette.chrome_bar);
        tokens.bg_elevated = rgb(palette.surface_elevated);
        tokens.bg_card = rgb(palette.surface_elevated);
        tokens.fg_primary = rgb(palette.ink);
        tokens.fg_secondary = rgb(palette.ink_soft);
        tokens.fg_muted = rgb(palette.muted);
        tokens.border = rgb(palette.border);
        tokens.border_focus = rgb(palette.border_strong);
        tokens.accent = rgb(palette.accent);
        SemanticStyles::new(tokens)
    }

    fn apply_theme(&mut self, mut id: String, paper: Option<bool>) -> bool {
        if let Some(dark) = paper {
            if matches!(id.as_str(), "editorial-light" | "editorial-dark") {
                id = if dark {
                    "editorial-dark"
                } else {
                    "editorial-light"
                }
                .into();
            }
        }
        let Some(tokens) = bitefoundry_theme::builtin_theme(&id) else {
            return false;
        };
        let dark = paper.unwrap_or(!tokens.is_light);
        self.doc_dirty |= self.theme_id != id || self.dark_paper != dark;
        self.dark_paper = dark;
        self.theme = Self::modal_theme(&id, tokens);
        self.theme_id = id;
        true
    }

    fn theme_result(&mut self, out: ThemePickerOutcome) {
        use ThemePickerOutcome::*;
        let (id, paper) = match out {
            Confirmed(id) => {
                self.theme_picker = Option::None;
                (id, Option::None)
            }
            Cancelled { revert_to } => {
                self.theme_picker = Option::None;
                (revert_to, Some(self.theme_entry_dark))
            }
            PreviewChanged(id) => (id, Option::None),
            _ => return,
        };
        self.apply_theme(id, paper);
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) {
        self.input(|app| app.dispatch_mouse(mouse));
    }

    fn dispatch_mouse(&mut self, mouse: MouseEvent) {
        use MouseButton::{Left, Right};
        use MouseEventKind::*;
        let pos = (mouse.column, mouse.row).into();
        if self.direct.is_some() && matches!(mouse.kind, Drag(Left) | Up(Left)) {
            self.overlay_dirty = true;
            self.pointer_event = Some(mouse);
            if mouse.kind == Up(Left) {
                self.finish_direct(mouse);
            }
            return;
        }
        if let Some(track) = self.zoom_drag {
            if matches!(mouse.kind, Drag(Left) | Up(Left)) {
                self.overlay_dirty = true;
                self.set_zoom_mode(ZoomMode::Manual(bars::zoom_at(track, mouse.column)));
                self.zoom_drag = (mouse.kind == Drag(Left)).then_some(track);
                return;
            }
        }
        if mouse.kind == Moved {
            let hover = if self.layout.doc.contains(pos)
                && !self.modal()
                && !self.layout.drawer.contains(pos)
                && !self.mini_rect.contains(pos)
                && !self.find_rect.contains(pos)
                && !(self.layout.v_scroll.contains(pos) && self.vertical_bar().is_scrollable())
                && !(self.layout.h_scroll.contains(pos) && self.horizontal_bar().is_scrollable())
            {
                self.cell_point(mouse.column, mouse.row)
                    .and_then(|(x, y)| self.table_hit(x, y))
            } else {
                None
            };
            if hover != self.table_hover {
                self.table_hover = hover;
                self.overlay_dirty = true;
            }
            let in_bar = |p| {
                self.layout.tab_bar.contains(p)
                    || self.layout.ribbon.contains(p)
                    || self.layout.status.contains(p)
            };
            let bars_only = in_bar(pos)
                && self.hover.pos.is_none_or(in_bar)
                && !self.modal()
                && self.find_bar.is_none()
                && !self.layout.drawer_overlay
                && self.mini_rect.is_empty()
                && self.summary.toast.is_none();
            if self
                .hover
                .set_pos_changed_target(Some((mouse.column, mouse.row)), &self.hits)
            {
                self.chrome_dirty = true;
                self.overlay_dirty |= !bars_only;
                if let Some(pop) = &mut self.popover {
                    pop.handle_mouse(mouse);
                }
            }
            return;
        }
        if matches!(mouse.kind, Down(_)) && self.needs_frame() {
            self.build_chrome();
        }
        self.overlay_dirty = true;
        let hit = self.hits.hit_ref(mouse.column, mouse.row).cloned();
        // A text drag ends here, before any dialog can take the release: one that opened under
        // the drag lets go of the text and the format painter paints nothing.
        if self.dragging && matches!(mouse.kind, Drag(Left) | Up(Left)) {
            // The pickers in the sidebar are not dialogs: the text takes the mouse beside them.
            let dialog = self.confirm_modal.is_some()
                || self.form_dialog.is_some()
                || self.theme_picker.is_some()
                || self.popover.is_some()
                || self.menu.is_some()
                || self.prompt.is_some()
                || matches!(self.panel, Some(Panel::Palette(_)));
            if dialog {
                self.dragging = false;
                self.pointer_event = None;
            } else if mouse.kind == Drag(Left) {
                self.pointer_event = Some(mouse);
                self.drag_text(mouse);
            } else {
                self.dragging = false;
                self.pointer_event = None;
                self.paint_format();
                self.show_selection();
            }
            return;
        }
        if let Some(c) = &self.confirm_modal {
            if mouse.kind == Down(Left) {
                if c.ok_button.contains(pos) {
                    self.prompt_key(KeyEvent::from(self.confirm_key()));
                } else if c.cancel_button.contains(pos) {
                    self.prompt_key(KeyEvent::from(KeyCode::Esc));
                }
            }
            return;
        }
        if let Some(d) = &mut self.form_dialog {
            let out = d.handle_mouse(mouse);
            return self.dialog_result(out);
        }
        if let Some(t) = &mut self.theme_picker {
            let key = match mouse.kind {
                // Outside the card a click cancels at once, a typed filter and all.
                Down(Left) if !self.theme_rect.contains(pos) => {
                    let out = t.cancel();
                    return self.theme_result(out);
                }
                Down(Left) if self.theme_filter_rect.contains(pos) => {
                    t.filter_active = true;
                    return;
                }
                Down(Left) => {
                    if let Some(ChromeHit::PopoverItem(i)) = hit {
                        t.select_filtered(i);
                        KeyCode::Enter
                    } else {
                        return;
                    }
                }
                ScrollUp => KeyCode::Up,
                ScrollDown => KeyCode::Down,
                _ => return,
            };
            let out = t.handle_key(KeyEvent::from(key));
            return self.theme_result(out);
        }
        if let Some(pop) = &mut self.popover {
            let out = pop.handle_mouse(mouse);
            return self.popover_result(out);
        }
        if self.menu.is_some() {
            if let Some(menu) = &self.summary.menu {
                if matches!(mouse.kind, Down(_)) && !menu.rect.contains(pos) {
                    self.menu_result(ContextMenuOutcome::Closed);
                } else if mouse.kind == Down(Left) {
                    if let Some(&(_, i)) = menu.item_hits.iter().find(|(r, _)| r.contains(pos)) {
                        self.menu_result(ContextMenuOutcome::Selected(i));
                    }
                }
            }
            return;
        }
        if self.prompt.is_some() {
            return;
        }
        if let Some(Panel::Palette(picker)) = &mut self.panel {
            if let Some(card) = &self.summary.palette {
                if matches!(mouse.kind, Down(_)) && card.dismisses(mouse.column, mouse.row) {
                    self.set_panel(None);
                } else if mouse.kind == Down(Left) {
                    if let Some(&(_, i)) = card.item_hits.iter().find(|(r, _)| r.contains(pos)) {
                        picker.selected = i;
                        self.pick_command();
                    }
                } else if matches!(mouse.kind, ScrollUp | ScrollDown) {
                    self.sidebar_move(if mouse.kind == ScrollUp { -1 } else { 1 });
                }
            }
            return;
        }
        if self.find_rect.contains(pos) {
            if mouse.kind == Down(Left) {
                self.find_focused = true;
            }
            if let (Down(Left), Some(ChromeHit::FindControl(name)), Some(bar)) =
                (mouse.kind, hit, &mut self.find_bar)
            {
                bar.editor.hangul = self.hangul_mode;
                let action = bar.click(name, mouse.column, mouse.row);
                self.find_action(action);
            }
            return;
        }
        if matches!(mouse.kind, ScrollUp | ScrollDown | ScrollLeft | ScrollRight) {
            self.mini_bar.dismiss();
        }
        if self.divider.is_dragging() {
            match mouse.kind {
                Drag(Left) => {
                    self.drawer_width = self.divider.update(
                        mouse.column,
                        16,
                        self.vt
                            .term_w
                            .saturating_sub(self.layout.rail.width + 53)
                            .max(16),
                    );
                    self.resize(self.vt.term_w, self.vt.term_h);
                }
                Up(Left) => {
                    self.divider.end();
                }
                _ => {}
            }
            return;
        }
        if self.scroll_drag.is_dragging() {
            match mouse.kind {
                MouseEventKind::Drag(MouseButton::Left) => {
                    let vertical = self.scroll_drag.active_id() == Some(1);
                    if let Some(x) =
                        self.scroll_drag
                            .update(if vertical { mouse.row } else { mouse.column })
                    {
                        if vertical {
                            self.vt.scroll_y_px = x as i32;
                        } else {
                            self.scroll_x_px = x as i32;
                        }
                        self.clamp_scroll();
                    }
                    return;
                }
                MouseEventKind::Up(MouseButton::Left) => {
                    self.scroll_drag.end();
                    return;
                }
                _ => {}
            }
        }
        let in_sidebar = self.layout.drawer.contains(pos);
        if matches!(mouse.kind, Down(_)) {
            self.ribbon.keytips = None;
            if self.mini_rect.contains(pos) && !matches!(hit, Some(ChromeHit::MiniBar(_))) {
                return;
            }
            if in_sidebar && self.panel == Some(Panel::Bookmarks) {
                self.bookmark_focused = true;
            }
            if self.layout.drawer_overlay
                && !in_sidebar
                && self.layout.doc.contains(pos)
                && !self.mini_rect.contains(pos)
            {
                return self.set_panel(None);
            }
            if !in_sidebar
                && self.layout.doc.contains(pos)
                && !self.mini_rect.contains(pos)
                && hit.is_none()
            {
                self.bookmark_focused = false;
                self.find_focused = false;
                if let Some(bar) = &mut self.find_bar {
                    bar.editor.flush();
                }
                if self.picker_open() {
                    self.set_panel(None);
                }
            }
            if let Some(ref h) = hit {
                if self.picker_open()
                    && !in_sidebar
                    && !matches!(
                        h,
                        ChromeHit::Title | ChromeHit::Qat(Cmd::OpenFile) | ChromeHit::Rail(_)
                    )
                {
                    return;
                }
                if *h == ChromeHit::Title && mouse.kind == Down(Left) {
                    return self.dispatch_command(Cmd::OpenFile);
                }
                self.anchor = self.hits.find_rect(|i| i == h).unwrap_or_default();
                if mouse.kind == Down(Right) && *h == ChromeHit::Title {
                    return self.dispatch_command(Cmd::Title);
                }
                if mouse.kind == Down(Left) {
                    use ChromeHit::*;
                    match h {
                        DrawerItem(i) => return self.sidebar_click(*i),
                        DrawerAction(a) => return self.drawer_action(a),
                        DrawerDivider => {
                            if self.clicks.record(pos) == ClickKind::Double {
                                return self.dispatch_command(Cmd::DrawerWidth);
                            }
                            return rail::start_drawer_resize(
                                &mut self.divider,
                                &self.layout,
                                mouse.column,
                            );
                        }
                        RulerTrack => {
                            if self.editing_story.is_some() {
                                return;
                            }
                            let x = self.pointer(mouse)[0];
                            let r = self.ruler_snapshot(self.ribbon_snapshot().page_cur - 1);
                            let v = self.projection();
                            if let Some((_, Some(marker))) = self
                                .ruler_hits
                                .as_ref()
                                .and_then(|h| h.hit(mouse.column, mouse.row))
                            {
                                self.capture(
                                    DirectDrag::Ruler(r.drag(marker, x, &v, false)),
                                    mouse,
                                );
                            } else if let ruler::RulerCommit::Tabs(t) =
                                r.add_tab(&v, x, mouse.modifiers.contains(KeyModifiers::ALT))
                            {
                                self.set_tabs(t);
                            }
                            return;
                        }
                        RulerUnitToggle => return self.dispatch_command(Cmd::RulerUnit),
                        RulerTabAlign => {
                            self.active_tab_align = match self.active_tab_align {
                                TabAlign::Left => TabAlign::Center,
                                TabAlign::Center => TabAlign::Right,
                                TabAlign::Right => TabAlign::Decimal,
                                _ => TabAlign::Left,
                            };
                            return;
                        }
                        ToolbarModeToggle => return self.dispatch_command(Cmd::CompactToolbar),
                        Status(chrome_contract::StatusControl::ZoomSlider) => {
                            if let Some(track) = self.summary.bars.status.zoom_slider_rect {
                                self.set_zoom_mode(ZoomMode::Manual(bars::zoom_at(
                                    track,
                                    mouse.column,
                                )));
                                self.zoom_drag = Some(track);
                            }
                            return;
                        }
                        Button(Cmd::TextColor | Cmd::Highlight) => {
                            let cmd = ribbon::hover_command(h).unwrap();
                            let snap = self.ribbon_snapshot();
                            if let Some(reason) = snap.disabled_reason(cmd) {
                                self.status = reason.into();
                                return;
                            }
                            self.end_composition();
                            let choice = if cmd == Cmd::TextColor {
                                // Until a colour is picked, the button opens the swatch.
                                let Some(color) = self.last_text_color.clone() else {
                                    return self.dispatch_command(Cmd::TextColor);
                                };
                                PopoverChoice::Color(
                                    popover::ColorTarget::Text,
                                    popover::Ink::Rgb(color),
                                )
                            } else {
                                let active = snap.highlight.as_deref().is_some_and(|v| v != "none");
                                PopoverChoice::Highlight(
                                    if active {
                                        "none"
                                    } else {
                                        layout::HIGHLIGHTS[0].0
                                    }
                                    .into(),
                                )
                            };
                            return self.popover_result(PopoverOutcome::Selected(choice));
                        }
                        ScrollCorner => return self.dispatch_command(Cmd::ScrollHome),
                        Tab(_) if self.clicks.record(pos) == ClickKind::Double => {
                            return self.dispatch_command(Cmd::PinToggle)
                        }
                        SplitArrow(cmd) => return self.split_arrow(*cmd),
                        _ => {
                            if let Some(cmd) = ribbon::hover_command(h) {
                                return self.dispatch_command(cmd);
                            }
                        }
                    }
                }
            }
            if self.layout.doc.contains(pos) && !in_sidebar {
                self.mini_bar.dismiss();
                self.ribbon.close_transient();
                self.sync_ribbon();
            }
        }
        if !self.modal() || (in_sidebar && self.prompt.is_none()) {
            if mouse.kind == MouseEventKind::Down(MouseButton::Right) {
                if self.editing_story.is_some() {
                    return;
                }
                return self.context_menu(mouse, in_sidebar);
            }
            if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                let vertical =
                    self.layout.v_scroll.contains(pos) && self.vertical_bar().is_scrollable();
                if vertical
                    || (self.layout.h_scroll.contains(pos) && self.horizontal_bar().is_scrollable())
                {
                    self.dragging = false;
                    self.pointer_event = None;
                    let (geom, at) = if vertical {
                        (self.vertical_bar(), mouse.row)
                    } else {
                        (self.horizontal_bar().as_transposed(), mouse.column)
                    };
                    if let Some(offset) = self.scroll_drag.handle_action(
                        u8::from(vertical),
                        geom,
                        geom.click_action(at),
                        geom.viewport_len,
                    ) {
                        if vertical {
                            self.vt.scroll_y_px = offset as i32;
                        } else {
                            self.scroll_x_px = offset as i32;
                        }
                        self.clamp_scroll();
                    }
                    return;
                }
            }
        }
        match mouse.kind {
            MouseEventKind::ScrollDown
            | MouseEventKind::ScrollUp
            | MouseEventKind::ScrollLeft
            | MouseEventKind::ScrollRight => {
                let direction = if matches!(
                    mouse.kind,
                    MouseEventKind::ScrollDown | MouseEventKind::ScrollRight
                ) {
                    1
                } else {
                    -1
                };
                if in_sidebar {
                    return self.sidebar_move(direction * 3);
                }
                if self.modal() {
                    return;
                }
                let horizontal = matches!(
                    mouse.kind,
                    MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight
                );
                if let Some((x, y)) = self.vt.cell_to_canvas(mouse.column, mouse.row) {
                    if mouse.modifiers.contains(KeyModifiers::CONTROL) && !horizontal {
                        return self.zoom_at(ZoomMode::Manual(self.next_zoom(-direction)), [x, y]);
                    }
                } else {
                    return;
                }
                if horizontal
                    || mouse.modifiers.contains(KeyModifiers::SHIFT)
                    || (self.layout.h_scroll.contains(pos) && self.horizontal_bar().is_scrollable())
                {
                    if !self.horizontal_bar().is_scrollable() {
                        return;
                    }
                    self.scroll_x_px += direction as i32 * 3 * self.vt.cell_w as i32;
                } else {
                    if !self.vertical_bar().is_scrollable() {
                        return;
                    }
                    self.vt.scroll_y_px += direction as i32 * 3 * self.vt.cell_h as i32;
                }
                self.clamp_scroll();
            }
            // A prompt or a picker has the keyboard: a click goes to the list of the picker
            // and nowhere else.
            MouseEventKind::Down(MouseButton::Left)
                if self.modal() && !(in_sidebar && self.prompt.is_none()) => {}
            MouseEventKind::Down(MouseButton::Left) => {
                if in_sidebar {
                    return;
                }
                if let Some((x, y)) = self.cell_point(mouse.column, mouse.row) {
                    // A header or footer of the print view is edited in its prompt; the caret
                    // and the selection of the body stay as they are.
                    if self.editing_story.is_none() && self.start_direct(x, y, mouse) {
                        return;
                    }
                    let pages = self.page_view().map(|(layout, _)| layout);
                    if let Some(b) = pages
                        .filter(|_| !mouse.modifiers.contains(KeyModifiers::CONTROL))
                        .and_then(|layout| layout.header_footer_band_at(x, y))
                    {
                        let target = (b.section_index, b.kind, b.slot);
                        if self.story_highlight == Some(target) || self.editing_story.is_some() {
                            let pos = self.story_hit(x, y, target);
                            self.begin_story(b.section_index, b.kind, b.slot);
                            if let Some((run, at)) = pos {
                                self.story_run = run;
                                self.story_byte = at;
                                self.story_status();
                            }
                        } else {
                            self.story_highlight = Some(target);
                            self.status = "Click again to edit".into();
                        }
                        return;
                    }
                    let paper = match pages {
                        Some(layout) => layout.pages.get(layout.page_at_y(y)).is_some_and(|page| {
                            let left = (layout.max_page_w_px - page.width_px) / 2;
                            (left..left + page.width_px).contains(&x)
                                && (page.sheet_y_px..page.sheet_y_px + page.height_px).contains(&y)
                        }),
                        None => {
                            let [px, py] = self.vt.web_point(x, y);
                            (0.0..f64::from(self.vt.paper_w)).contains(&px) && py >= 0.
                        }
                    };
                    if !paper {
                        self.clicks.reset();
                        return;
                    }
                    self.story_highlight = None;
                    if self.editing_story.is_some() {
                        return self.close_story();
                    }
                    self.object = None;
                    let object = match self.page_view().map(|v| v.0) {
                        Some(p) => {
                            p.hit_test_object(x, y, mouse.modifiers.contains(KeyModifiers::ALT))
                        }
                        None => self.doc.hit_test_object(
                            x,
                            y,
                            mouse.modifiers.contains(KeyModifiers::ALT),
                        ),
                    };
                    if let Some(o) = object {
                        if self.format_painter.take().is_some() {
                            self.status = "Format painter off".into();
                        }
                        return self.select_object(o);
                    }
                    let glyph = self.glyph_at(x, y);
                    let on_text = glyph.is_some();
                    let click = if mouse.modifiers.contains(KeyModifiers::CONTROL) {
                        self.clicks.reset();
                        ClickKind::Single
                    } else {
                        self.clicks.record(pos)
                    };
                    self.dragging = true;
                    self.strip_drag = false;
                    self.sdt = None;
                    self.point_at(x, y, true);
                    if let Focus::Cell {
                        block, row, col, ..
                    } = self.focus()
                    {
                        let foot = self.doc.table(block).unwrap().footprint(row, col);
                        if self.grids().iter().any(|g| {
                            g.block_idx == block
                                && g.edges
                                    .get(foot.col_start)
                                    .is_some_and(|l| (0..table::CELL_PAD_X).contains(&(x - l)))
                        }) {
                            self.strip_drag = true;
                        }
                    }
                    self.select_click(click, glyph);
                    self.ribbon
                        .sync_focus_context(self.ribbon_snapshot().focus_context, true);
                    self.sync_ribbon();
                    if self.format_painter.is_some() && self.image.is_some() {
                        // The painter formats text: on an image it lets go and changes nothing.
                        self.format_painter = None;
                        self.status = "Format painter off".into();
                    } else if self.format_painter.is_some() && !on_text {
                        // A press beside the text paints nothing and keeps the painter armed.
                        self.dragging = false;
                        self.pointer_event = None;
                    }
                    if on_text
                        && self.image.is_none()
                        && mouse.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        if let Some(target) =
                            self.para().and_then(|p| p.style_at(glyph? + 1).hyperlink)
                        {
                            self.open_link(target);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // ---- frame --------------------------------------------------------------------------------

    pub fn status_text(&self) -> String {
        if self.prompt.is_none() && !self.external_change {
            if matches!(self.panel, Some(Panel::Palette(_))) {
                return "Enter · Run    Esc · Close".into();
            }
            if let Some(picker) = &self.file_picker {
                return picker
                    .selected_preview()
                    .unwrap_or_else(|| "No matching files".into());
            }
        }
        let line = match &self.prompt {
            Some(Prompt::OpenConfirm(path)) => picker::open_confirmation(path),
            Some(Prompt::SaveAs(name)) => format!(" Save as: {name}_   (Enter save · Esc cancel)"),
            Some(Prompt::Quit) => " Unsaved changes: Save (S) / Discard (D) / Cancel (Esc)".into(),
            Some(Prompt::Table(size)) => {
                format!(" Table (rows x cols, default 2x3): {size}_   (Enter insert · Esc cancel)")
            }
            Some(Prompt::TableAction) => " Table: (R) row below · (D) delete row · (C) column \
                                          right · (X) delete column · (H) shade · (V) align · \
                                          (M) merge · (P) split · (N) new table · Esc"
                .into(),
            Some(Prompt::Hyperlink(url)) => {
                format!(
                    " Link (URL or #bookmark; empty removes): {url}_   (Enter set · Esc cancel)"
                )
            }
            Some(Prompt::Image(path)) => {
                format!(" Insert image path: {path}_   (Enter insert · Esc cancel)")
            }
            Some(Prompt::Comment(text)) => {
                format!(" Comment: {text}_   (Enter add · Esc cancel)")
            }
            Some(Prompt::EditComment { text, .. }) => {
                format!(" Edit comment: {text}_   (Enter save · Esc cancel)")
            }
            Some(Prompt::CommentReply { text, .. }) => {
                format!(" Reply: {text}_   (Enter add · Esc cancel)")
            }
            Some(Prompt::Run(p)) => p.label(),
            Some(Prompt::PageSetup(spec)) => {
                format!(" Page setup (a4 landscape 20mm): {spec}_   (Enter set · Esc cancel)")
            }
            Some(Prompt::Footnote(text)) => {
                format!(" Footnote: {text}_   (Enter add · Esc cancel)")
            }
            Some(Prompt::Endnote(text)) => format!(" Endnote: {text}_   (Enter add · Esc cancel)"),
            Some(Prompt::EditNote { text, .. }) => {
                format!(" Note: {text}_   (Enter set · Esc cancel)")
            }
            Some(Prompt::ExportPdf(path)) => {
                format!(" Export PDF to: {path}_   (Enter export · Esc cancel)")
            }
            Some(Prompt::ParagraphBox(spec)) => format!(
                " Box: {spec}_  (box [RRGGBB] | shade RRGGBB | tab MM [right] [dot] | clear \
                 [borders|shade|tabs] · Enter set · Esc)"
            ),
            Some(Prompt::Watermark(spec)) => format!(
                " Watermark: {spec}_  (text [#RRGGBB] [horizontal] [opaque] | clear · Enter set \
                 · Esc)"
            ),
            Some(Prompt::Equation(spec)) => {
                format!(" Equation: {spec}_  ([display] LaTeX · Enter add · Esc cancel)")
            }
            Some(Prompt::SdtValue { value, .. }) => {
                format!(" Control value: {value}_   (Enter set · Esc cancel)")
            }
            Some(Prompt::ReloadConfirm) => {
                studio_collab::reload_question(self.external_change).into()
            }
            Some(Prompt::OverwriteExternal) => {
                " File changed on disk — o overwrite, F10 reload, Esc cancel".into()
            }
            Some(Prompt::OverwriteSaveAs(path)) => {
                format!(
                    " {} exists — y replaces it, Esc cancel",
                    crate::ops::shown(path)
                )
            }
            None if self.external_change && self.dirty() => format!(
                "File changed on disk — F10, then [R] Reload or [K] Keep my edits │ {}",
                self.status
            ),
            None if self.external_change => {
                format!("File changed on disk — F10 reload │ {}", self.status)
            }
            None => self.status.clone(),
        };
        match sanitize_terminal_inline(&line) {
            std::borrow::Cow::Borrowed(_) => line,
            std::borrow::Cow::Owned(clean) => clean,
        }
    }

    /// Re-rasterize the page when the paper or formatting marks change.
    fn repaint_all(&mut self) {
        self.doc_dirty = true;
    }

    /// Paints the canvas as it is now, in the view and on the paper that are on, and returns
    /// its pixels: `vt.px_w` x `vt.px_h` of RGBA.
    pub fn paint(&mut self) -> &[u8] {
        self.paint_count += 1;
        if self.layout.doc.is_empty() {
            self.pixels.region_mut(RegionId::Doc).base_rgba.clear();
            return &self.pixels.region(RegionId::Doc).base_rgba;
        }
        self.clamp_scroll();
        let view = self.print_view();
        let scale = (self.projection().scale as f32).to_bits();
        if scale != self.swash_scale {
            self.swash = SwashCache::new();
            self.swash_scale = scale;
        }
        let vt = self.vt;
        let focus = self.focus();
        let look = CanvasLook {
            editing_story: self.editing_story.or(self.story_highlight),
            dark_paper: self.dark_paper,
            show_invisibles: self.show_invisibles,
        };
        let control = self.control_shown(focus);

        match (view, &self.paginated) {
            (Some(view), Some(layout)) => render::paint_paginated_canvas(
                layout,
                &mut self.doc,
                &mut self.swash,
                &view,
                (focus, control),
                (
                    look,
                    PageMarks {
                        watermark: None,
                        control,
                    },
                ),
                &mut self.pixels.region_mut(RegionId::Doc).base_rgba,
            ),
            _ => {
                let rgba = &mut self.pixels.region_mut(RegionId::Doc).base_rgba;
                render::paint_canvas_as(
                    &mut self.doc,
                    &mut self.swash,
                    &vt,
                    focus,
                    false,
                    look,
                    rgba,
                );
                if control {
                    render::paint_control_mark(&self.doc, &vt, focus, rgba);
                }
            }
        }
        let rgba = &self.pixels.region(RegionId::Doc).base_rgba;
        trim_swash(&mut self.swash, rgba.len());
        rgba
    }

    fn needs_frame(&self) -> bool {
        self.chrome_dirty
            || self.overlay_dirty
            || self.doc_dirty
            || self.force_full
            || self.osc52.is_some()
    }

    pub fn ribbon_snapshot(&self) -> RibbonSnapshot {
        let run = &self.style;
        let p = self.para();
        let stats = self.doc_stats();
        let (page_cur, page_total) = self.page_view().map_or((1, 1), |(l, v)| {
            (
                l.page_at_y(v.to_doc(0, self.vt.px_h as i32 / 2).1) + 1,
                l.pages.len(),
            )
        });
        let in_table = matches!(self.focus(), Focus::Cell { .. });
        let here = self.para().and_then(|p| p.orig_path.as_deref());
        let focus_context = if self.editing_story.is_some() {
            FocusContext::HeaderFooter
        } else if let Some(o) = &self.object {
            match o.kind {
                layout::ObjectKind::Chart => FocusContext::Chart,
                layout::ObjectKind::Textbox => FocusContext::Textbox,
                layout::ObjectKind::Equation => FocusContext::Equation,
                _ => FocusContext::Picture,
            }
        } else if self.image.is_some() {
            FocusContext::Picture
        } else if in_table {
            FocusContext::Table
        } else if self
            .docx
            .charts()
            .iter()
            .any(|c| Some(c.para_path.as_str()) == here)
        {
            FocusContext::Chart
        } else if self
            .docx
            .textboxes()
            .iter()
            .any(|b| Some(b.anchor_path.as_str()) == here)
        {
            FocusContext::Textbox
        } else if self
            .docx
            .equations()
            .iter()
            .any(|e| Some(e.para_path.as_str()) == here)
        {
            FocusContext::Equation
        } else {
            FocusContext::Body
        };
        let active_rail = match self.drawer() {
            Some(Panel::Files) => Some(RailItem::Files),
            Some(Panel::Outline) => Some(RailItem::Outline),
            Some(Panel::Notes) => Some(RailItem::Notes),
            Some(Panel::Comments) => Some(RailItem::Comments),
            Some(Panel::Revisions) => Some(RailItem::Revisions),
            Some(Panel::Bookmarks) => Some(RailItem::Bookmarks),
            Some(Panel::Stats) => Some(RailItem::Stats),
            _ => None,
        };
        let selected = self.selected_runs();
        let tri = |flag: fn(&StyledRunInput) -> bool| {
            let mut values = selected.iter().map(|r| flag(r));
            let first = values.next().unwrap_or_else(|| flag(run));
            if values.any(|v| v != first) {
                TriState::Mixed
            } else if first {
                TriState::On
            } else {
                TriState::Off
            }
        };
        let mut disabled_commands = vec![];
        use Cmd::*;
        for &(change, commands) in &[
            (Change::Text, &[Cut, Paste, PasteText, ChangeCase][..]),
            (
                Change::Format,
                &[
                    Bold,
                    Italic,
                    Underline,
                    Strikethrough,
                    AlignLeft,
                    AlignCenter,
                    AlignRight,
                    Justify,
                ],
            ),
            (
                Change::Structure,
                &[
                    InsertTable,
                    InsertImage,
                    DeleteImage,
                    DeleteObject,
                    PageSetup,
                    DeleteColumn,
                    MergeCells,
                ],
            ),
            (
                Change::Comment,
                &[
                    AddComment,
                    ReplyComment,
                    EditComment,
                    ResolveComment,
                    ReopenComment,
                ],
            ),
            (Change::Control, &[SetSdtValue]),
            (Change::Text, &[RowAbove, RowBelow, DeleteRow, DeleteTable]),
        ] {
            if let Some(reason) = self.refusal(change) {
                disabled_commands.extend(commands.iter().map(|&cmd| (cmd, reason.clone())));
            }
        }
        if self.editing_story.is_some() {
            for &cmd in ribbon::CATALOG {
                if !matches!(
                    cmd,
                    HeaderFooter
                        | Header
                        | Footer
                        | SwitchStory
                        | PreviousSection
                        | NextSection
                        | DefaultSlot
                        | FirstSlot
                        | EvenSlot
                        | DifferentFirst
                        | DifferentEven
                        | LinkPrevious
                        | UnlinkPrevious
                        | RemoveStory
                        | PageCount
                        | PageNumber
                        | PageNumberFormat
                        | StoryDate
                        | StoryProperty
                        | StoryImage
                        | StoryTable
                        | StoryPosition
                        | CloseStory
                        | PageSetup
                        | InsertField
                        | InsertTable
                        | InlineImage
                        | InsertImage
                        | DateTime
                        | Bold
                        | Italic
                        | Underline
                        | DoubleStrike
                        | UnderlineStyle
                        | Strikethrough
                        | Subscript
                        | Superscript
                        | FontPicker
                        | FontSize
                        | EastAsianFont
                        | GrowFont
                        | ShrinkFont
                        | TextColor
                        | Highlight
                        | ClearHighlight
                        | TextShading
                        | AllCaps
                        | SmallCaps
                        | ClearFormatting
                        | Undo
                        | Redo
                        | Save
                        | SaveAs
                        | SaveCopy
                        | FileMenu
                        | PinToggle
                        | CollapseToggle
                        | KeyTips
                        | Overflow
                        | ZoomIn
                        | ZoomOut
                        | HangulToggle
                        | Paste
                        | PasteText
                        | PasteMatchDestination
                        | Copy
                        | Cut
                        | SelectAll
                        | AlignLeft
                        | AlignRight
                        | AlignCenter
                        | Justify
                        | Symbol
                ) {
                    disabled_commands.push((cmd, "Close the header or footer first".into()));
                }
            }
        } else {
            for cmd in [PageCount, StoryDate] {
                disabled_commands.push((cmd, "Open a header or footer first".into()));
            }
        }
        for &cmd in ribbon::CATALOG {
            let why = match cmd {
                ObjectPosition | WrapText | BringForward | SendBackward | AlignObjects
                | GroupObjects => "Existing object anchors cannot be changed",
                InsertChart => "Only existing chart data can be edited",
                Compare | Combine => "Revision comparison requires a second document",
                CollapseHeading | MoveHeading => "Outline supports navigation only",
                PasteImage if self.reading => "Exit Read Mode to edit",
                CoverPage if self.doc.para(0).is_none() => {
                    "Start the document with a paragraph first"
                }
                BlankPage if self.doc.para(self.active).is_none() => {
                    "Select a body paragraph first"
                }
                InsertSnippet if self.snippet.is_none() => "Save a snippet first",
                _ => continue,
            };
            disabled_commands.push((cmd, why.into()));
        }

        if self.image.is_none() {
            for cmd in [Cmd::ImageSize, Cmd::DeleteImage, Cmd::ReplaceImage] {
                disabled_commands.push((cmd, "Select a picture".into()));
            }
        }
        RibbonSnapshot {
            title: self.path.as_ref().and_then(|p| p.file_name()).map_or_else(
                || "Untitled".into(),
                |n| sanitize_terminal_inline(&n.to_string_lossy()).into_owned(),
            ),
            dirty: self.dirty(),
            untitled: self.path.is_none(),
            can_undo: self.undo.can_undo(),
            can_redo: self.undo.can_redo(),
            // print_draft runs synchronously and returns before the next frame.
            printing: false,
            has_selection: self.has_selection(),
            in_table,
            show_resolved: !self.hide_resolved,
            focus_mode: self.focus_restore.is_some(),
            focus_context,
            active_style: p
                .and_then(|p| p.style_id.clone())
                .unwrap_or_else(|| "Normal".into()),
            font_name: run
                .font
                .clone()
                .unwrap_or_else(|| layout::DEFAULT_FONT.into()),
            font_size_half_pt: run.font_size_half_pt.unwrap_or(DEFAULT_HALF_PT),
            bold: tri(|r| r.bold),
            italic: tri(|r| r.italic),
            underline: tri(|r| r.underline),
            strike: tri(|r| r.strike),
            double_strike: tri(|r| r.double_strike == Some(true)),
            subscript: tri(|r| r.vert_align == Some(VertAlign::Subscript)),
            superscript: tri(|r| r.vert_align == Some(VertAlign::Superscript)),
            underline_style: run.underline_style.clone(),
            text_color: run.color.clone(),
            highlight: run.highlight.clone(),
            align: p.map(|p| p.align),
            list_kind: self.list_kind(),
            line_spacing: p
                .and_then(|p| p.spacing.as_ref()?.line)
                .map(|v| format!("{}", v as f32 / 240.)),
            format_painter: self.format_painter.is_some(),
            markup: self.doc.markup,
            track_session: self.track_all_changes,
            track_file: self.docx.track_revisions(),
            hangul: self.hangul_mode,
            paginated: self.view_mode == ViewMode::Paginated,
            zoom_mode: self.zoom_mode,
            zoom_pct: self.zoom_pct(),
            page_cur,
            page_total,
            words: stats.words,
            chars: stats.chars_with_spaces,
            show_ruler: self.show_ruler,
            show_invisibles: self.show_invisibles,
            compact_toolbar: self.toolbar_mode == ToolbarMode::Compact,
            dark_paper: self.dark_paper,
            lock_badge: self.lock().map(|(_, badge, _)| badge.into()),
            disabled_commands,
            active_rail,
            legacy_ctrl_equals_subscript: self.legacy_ctrl_equals_subscript,
            status_notice: if self.external_change
                || self.editing_story.is_some()
                || self.sdt.is_some()
            {
                Some(self.status_text())
            } else if self.format_painter.is_some() && self.status.starts_with("Format painter:") {
                Some("PAINT".into())
            } else {
                (!self.status.is_empty()
                    && self.status != "F1 help"
                    && !self.status.starts_with("Dark paper:"))
                .then(|| sanitize_terminal_inline(&self.status).into_owned())
            },
            banner: self.banner().map(str::to_owned),
            unread_comments: self.docx.comments().iter().filter(|c| !c.resolved).count(),
            unread_revisions: self.docx.revisions().len(),
        }
    }

    fn ruler_snapshot(&self, page: usize) -> ruler::RulerSnapshot {
        let p = self.para();
        let indent = p
            .and_then(|p| p.indent.as_ref())
            .cloned()
            .unwrap_or_default();
        let left = indent.left_twips.unwrap_or_default() as f64 / 15.;
        let mut r = ruler::RulerSnapshot {
            unit: self.ruler_unit,
            active_tab_align: self.active_tab_align,
            page_left_doc_x: 0.,
            page_right_doc_x: self.vt.paper_w.into(),
            text_left_doc_x: self.vt.web_point(0, 0)[0],
            text_right_doc_x: self.vt.web_point(0, 0)[0] + self.vt.text_w as f64,
            first_line_px: left
                + (indent.first_line_twips.unwrap_or_default() as f64
                    - indent.hanging_twips.unwrap_or_default() as f64)
                    / 15.,
            left_indent_px: left,
            right_indent_px: indent.right_twips.unwrap_or_default() as f64 / 15.,
            tabs: p.map(|p| p.tabs.clone()).unwrap_or_default(),
            is_paginated: self.view_mode == ViewMode::Paginated,
        };
        if let Some((layout, _)) = self.page_view() {
            if let Some(sheet) = layout.pages.get(page) {
                r.page_left_doc_x = ((layout.max_page_w_px - sheet.width_px) / 2).into();
                r.page_right_doc_x = r.page_left_doc_x + sheet.width_px as f64;
                r.text_left_doc_x = r.page_left_doc_x + sheet.content_rect_px.0 as f64;
                r.text_right_doc_x = r.text_left_doc_x + sheet.content_rect_px.2 as f64;
            }
        }
        r
    }

    fn confirm_spec(&self) -> Option<ConfirmSpec> {
        let title = match self.prompt {
            Some(Prompt::ReloadConfirm | Prompt::OpenConfirm(_)) => "Discard unsaved edits?",
            Some(Prompt::OverwriteExternal) => "Overwrite changed file?",
            Some(Prompt::OverwriteSaveAs(_)) => "Replace existing file?",
            _ => return None,
        };
        Some(ConfirmSpec::standard(title, self.status_text()))
    }

    pub fn chrome_summary(&self) -> &ChromeSummary {
        &self.summary
    }

    pub fn set_tmux_passthrough(&mut self, enabled: bool) {
        self.pixels.set_tmux_passthrough(enabled);
    }

    pub fn pixels(&self) -> &PixelCompositor {
        &self.pixels
    }

    fn build_chrome(&mut self) -> (Option<Buffer>, Vec<Rect>) {
        let result = self.paint_chrome();
        let bytes = RegionId::ALL
            .into_iter()
            .map(|id| self.pixels.region(id).base_rgba.len())
            .sum();
        trim_swash(&mut self.ui_swash, bytes);
        result
    }

    /// The text cells drawn over the pixels, allocated only for a dialog drawn in them, and the
    /// rectangles they cover.
    fn paint_chrome(&mut self) -> (Option<Buffer>, Vec<Rect>) {
        use RegionId::*;
        let l = self.layout;
        let area = self.menu_area();
        let mut buf: Option<Buffer> = None;
        let mut cuts = Vec::new();
        let cell = self.cell_px();
        let palette = self.studio_palette();
        // Hovering between the bars cannot change the page, ruler, rail or
        // drawer. Keep their composed surfaces and their hit targets intact.
        let bars_only = self.chrome_dirty
            && !self.overlay_dirty
            && !self.doc_dirty
            && !self.force_full
            && !self.copy_toast
            && self.osc52.is_none();
        // Forgotten unless the top bar is drawn: another layout may clear its pixels.
        let (drawn, drawn_hits) = std::mem::take(&mut self.top_drawn);
        let top = std::mem::take(&mut self.summary.bars.top);
        if !bars_only && !self.pixels.layout(&l, cell, &palette) {
            return (buf, cuts);
        }
        let hover = self
            .hover
            .pos
            .and_then(|p| self.hits.hit_ref(p.x, p.y))
            .cloned();
        let hover = hover.as_ref();
        if bars_only {
            let old = std::mem::take(&mut self.hits);
            for (r, h) in old.entries() {
                if !l.tab_bar.intersects(*r) && !l.ribbon.intersects(*r) && !l.status.intersects(*r)
                {
                    self.hits.push(*r, h.clone());
                }
            }
        } else {
            self.hits.clear();
            self.summary = ChromeSummary::default();
        }
        if area.is_empty() {
            return (buf, cuts);
        }
        let snap = self.ribbon_snapshot();
        self.ribbon.sync_focus_context(snap.focus_context, false);
        if !snap.has_selection {
            self.mini_bar.dismiss();
        }
        let notice = self.status_text();
        let composing = if self.prompt.is_some() {
            self.prompt_editor.composing()
        } else {
            self.prompt_composer.is_composing()
        };
        let protocol = self.caps.protocol;
        let prompting = self.prompt.is_some();
        // DrawCtx borrows its surface and font caches only for this paint call.
        macro_rules! ctx {
            ($surface:expr) => {
                &mut DrawCtx {
                    surf: &mut $surface,
                    palette: &palette,
                    fonts: &mut self.doc.fonts,
                    swash: &mut self.ui_swash,
                }
            };
        }
        // The cursor of the prompt in the status bar, when there is one.
        let mut prompt_cursor = None;
        {
            let px = &mut self.pixels;
            let hits = &mut self.hits;
            let result = &mut self.summary;
            let safe_height = px.region(Top).safe_height(protocol);
            // All that the top bar shows. It stays as it is drawn while that is the same.
            let shown = RibbonSnapshot {
                words: 0,
                chars: 0,
                ..snap.clone()
            };
            let state = RibbonState {
                overflow: Vec::new(),
                ..self.ribbon.clone()
            };
            let look = (cell, safe_height, self.ui_font_gen, self.toolbar_mode);
            let shown = format!("{:?}", (l, palette, look, hover, shown, state));
            if drawn == shown {
                result.bars.top = top;
                self.ribbon.overflow.clone_from(&result.bars.top.overflow);
                for (rect, hit) in &drawn_hits {
                    hits.push(*rect, hit.clone());
                }
                self.top_drawn = (drawn, drawn_hits);
            } else if !l.tab_bar.is_empty() {
                let from = hits.len();
                result.bars.top = bars::paint_top_with(
                    ctx!(px.region_mut(Top).surface()),
                    (&mut self.ui_text_cache, self.ui_font_gen),
                    hits,
                    bars::TopChromeInput {
                        layout: l,
                        cell,
                        safe_height,
                        snapshot: &snap,
                        state: &self.ribbon,
                        mode: self.toolbar_mode,
                        hover,
                    },
                );
                self.ribbon.overflow.clone_from(&result.bars.top.overflow);
                self.top_drawn = (shown, hits.entries()[from..].to_vec());
            }
            let safe_height = px.region(Status).safe_height(protocol);
            if !l.status.is_empty() {
                let mut editor = dialog::Editor::default();
                let label = self
                    .prompt
                    .as_ref()
                    .map(Prompt::field_label)
                    .unwrap_or_default();
                // The caret of the prompt's own editor, placed in the text as it is shown.
                let caret = self.prompt_editor.caret;
                let text = self.prompt.as_mut().and_then(Prompt::field).map(|s| {
                    let head = &s[..s.floor_char_boundary(caret)];
                    editor.caret = sanitize_terminal_inline(head).len();
                    sanitize_terminal_inline(s)
                });
                let prompt = text.as_deref().map(|text| bars::StatusPrompt {
                    label: &label,
                    text,
                    editor: &mut editor,
                });
                let alert = (text.is_none()
                    && (prompting || self.file_picker.is_some() || self.external_change))
                    .then_some(notice.as_str());
                result.bars.status = bars::paint_status_with(
                    ctx!(px.region_mut(Status).surface()),
                    (&mut self.ui_text_cache, self.ui_font_gen),
                    hits,
                    bars::StatusBarInput {
                        area: l.status,
                        cell,
                        safe_height,
                        snapshot: &snap,
                        hover,
                        prompt,
                        alert,
                    },
                );
                if prompting {
                    prompt_cursor = Some(result.bars.status.prompt_cursor);
                }
            }
        }
        if bars_only {
            if let Some(cursor) = prompt_cursor {
                self.summary.cursor = cursor.filter(|p| area.contains((*p).into()));
            }
            return (buf, cuts);
        }
        let ruler = self.ruler_snapshot(snap.page_cur - 1);
        let proj = self.projection();
        let preview = match (&self.direct, self.pointer_event) {
            (Some((DirectDrag::Ruler(d), _)), Some(m)) => Some(side::RulerDragPreview {
                marker: d.marker,
                screen_x: d
                    .preview(
                        &proj,
                        self.pointer(m)[0],
                        m.modifiers.contains(KeyModifiers::ALT),
                        m.row >= l.ruler.bottom(),
                    )
                    .0,
            }),
            _ => None,
        };
        let (h_geom, v_geom) = (self.horizontal_bar(), self.vertical_bar());
        let confirm = self.confirm_spec();
        let sidebar = self.sidebar();

        let show_caret =
            !self.modal() && !self.find_focused && self.sdt.is_none() && self.image.is_none();
        let caret = show_caret.then(|| self.caret_logical()).flatten();
        let mut cursor =
            prompt_cursor.unwrap_or_else(|| show_caret.then(|| self.caret_cell()).flatten());
        let toast = std::mem::take(&mut self.copy_toast) && !self.modal();
        if !l.doc.is_empty()
            && (self.gridlines
                || self.cells.is_some()
                || self.table_hover.is_some()
                || self.direct.is_some())
        {
            self.direct_overlay();
        }
        let px = &mut self.pixels;
        let hits = &mut self.hits;
        let result = &mut self.summary;
        let safe_height = px.region(Ruler).safe_height(protocol);
        self.ruler_hits = (!l.ruler.is_empty()).then(|| {
            side::paint_pixel_ruler(
                ctx!(px.region_mut(Ruler).surface()),
                side::RulerInput {
                    area: l.ruler,
                    cell,
                    safe_height,
                    snapshot: &ruler,
                    view: &proj,
                    preview,
                    hover,
                },
                hits,
            )
        });
        let safe_height = px.region(Left).safe_height(protocol);
        let tooltip = if !l.rail.is_empty() {
            side::paint_pixel_rail(
                ctx!(px.region_mut(Left).surface()),
                side::RailInput {
                    layout: &l,
                    cell,
                    safe_height,
                    snapshot: &snap,
                    hover,
                },
                hits,
            )
        } else {
            None
        };
        let (v, h) = (v_geom.is_scrollable(), h_geom.is_scrollable());
        if v {
            hits.push(v_geom.track, ChromeHit::VScroll);
        }
        if h {
            hits.push(h_geom.track, ChromeHit::HScroll);
        }
        if v && h {
            hits.push(l.corner, ChromeHit::ScrollCorner);
        }
        let drag = self.scroll_drag.active_id().map(|id| {
            if id == 1 {
                ChromeHit::VScroll
            } else {
                ChromeHit::HScroll
            }
        });
        if !l.doc.is_empty() && (v || h || caret.is_some()) {
            let safe_height = px.region(Doc).safe_height(protocol);
            let mut surf = pixel_ui::PixelSurface::new(
                px.region_mut(Doc).overlay_bytes(),
                self.vt.px_w,
                self.vt.px_h,
            );
            if let Some((point, height)) = caret {
                let view = self.vt.paint_projection(proj);
                render::live_caret(&mut surf, view, point, height, self.dark_paper);
            }
            side::paint_overlay_scrollbars(
                ctx!(surf),
                side::OverlayScrollInput {
                    doc: l.doc,
                    cell,
                    safe_height,
                    v_geom,
                    h_geom,
                    hover,
                    drag: drag.as_ref(),
                },
            );
        }
        if !l.drawer.is_empty() {
            let drawer = self.palette_backdrop.as_ref().or(self.panel.as_ref());
            let actions: &[&str] = match drawer {
                Some(Panel::Bookmarks) => &["Jump", "+Add", "Del"],
                Some(Panel::Comments) => &["+Add", "Reply", "Resolve", "Del", "Edit"],
                Some(Panel::Notes) => &["+Fn", "+En", "Edit", "Del", "Rich"],
                Some(Panel::Revisions) => &["Acc", "Rej", "All✓", "All✗"],
                _ => &[],
            };
            let files = self
                .file_picker
                .as_ref()
                .map(|p| p.matches())
                .unwrap_or_default();
            result.drawer_title = sidebar.0;
            result.drawer_query = match drawer {
                Some(Panel::Files) => self.file_picker.as_ref().map(|p| &p.query),
                Some(Panel::Fonts(p)) => Some(&p.query),
                Some(Panel::Styles(p)) => Some(&p.query),
                _ => None,
            }
            .map(|q| sanitize_terminal_inline(q).into_owned());
            let view = rail::DrawerView {
                title: &result.drawer_title,
                query: result.drawer_query.as_deref(),
                actions,
                items: &sidebar.1.into_iter().map(|i| i.label).collect::<Vec<_>>(),
                selected: sidebar.2,
                offset: self.sidebar_scroll,
                empty_message: "No items",
                dragging: self.divider.is_dragging(),
                ..Default::default()
            };
            let input = side::DrawerPaintInput {
                layout: &l,
                cell,
                safe_height,
                view: &view,
                files: &files,
                composing,
                hover,
            };
            if l.drawer_overlay {
                // A drawer it cannot draw leaves the page as it was.
                let _ = paint_overlay(px, protocol, input.surface_area(), None, |surface| {
                    let mut surf = surface;
                    result.drawer = side::paint_pixel_drawer(ctx!(surf), input, hits);
                });
            } else {
                result.drawer =
                    side::paint_pixel_drawer(ctx!(px.region_mut(Left).surface()), input, hits);
            }
            self.sidebar_scroll = result.drawer.offset;
            if view.query.is_some() {
                cursor = result.drawer.cursor;
            } else if cursor.is_some_and(|p| l.drawer.contains(p.into())) {
                cursor = None;
            }
        }
        if let Some(t) = tooltip {
            let _ = paint_overlay(px, protocol, t.area, None, |surface| {
                let mut surf = surface;
                side::paint_rail_tooltip(ctx!(surf), &t)
            });
            if cursor.is_some_and(|p| t.area.contains(p.into())) {
                cursor = None;
            }
        }
        // Shadows extend beyond the hit rect. Never allocate a zero-sized surface.
        let padded = |r: Rect| bitefoundry_pixel_ui::shadow_pad_rect(r, area, cell);
        // A card the compositor skipped, named in the status line.
        let mut skipped = None;
        if toast {
            let rect = cards::plan_toast_rect(l.doc, &notice);
            let origin = padded(rect);
            // A toast it cannot draw leaves its notice in the status line.
            let shown = paint_overlay(px, protocol, origin, None, |surface| {
                let mut surf = surface;
                cards::paint_pixel_toast(ctx!(surf), origin, cell, l.doc, &notice);
            });
            if shown {
                result.toast = Some(notice);
                if cursor.is_some_and(|p| rect.contains(p.into())) {
                    cursor = None;
                }
            }
        }
        self.mini_rect = cards::plan_minibar_rect(l.doc, &self.mini_bar, &[l.drawer]);
        if !self.mini_rect.is_empty() {
            let origin = padded(self.mini_rect);
            let _ = paint_overlay(px, protocol, origin, None, |surface| {
                let mut surf = surface;
                cards::paint_pixel_minibar(ctx!(surf), origin, cell, self.mini_rect, hits);
            });
            if cursor.is_some_and(|p| self.mini_rect.contains(p.into())) {
                cursor = None;
            }
        }
        self.find_rect = Rect::ZERO;
        if let Some(bar) = &mut self.find_bar {
            let origin = padded(cards::plan_find_bar_rect(l.doc, bar));
            let _ = paint_overlay(px, protocol, origin, None, |surface| {
                let mut surf = surface;
                let mut find =
                    cards::paint_pixel_find_bar(ctx!(surf), origin, cell, l.doc, bar, hits);
                self.find_rect = find.rect;
                if self.find_focused {
                    cursor = find.cursor;
                } else {
                    bar.editor.cursor = None;
                    find.cursor = None;
                }
                result.find = Some(find);
            });
        }
        if let Some(menu) = &self.menu {
            let origin = padded(cards::plan_context_menu_rect(area, &menu.state));
            let shown = paint_overlay(px, protocol, origin, None, |surface| {
                let mut surf = surface;
                let menu =
                    cards::paint_pixel_context_menu(ctx!(surf), origin, cell, area, &menu.state);
                for &(r, i) in &menu.item_hits {
                    hits.push(r, ChromeHit::PopoverItem(i));
                }
                result.menu = Some(menu);
            });
            if !shown {
                skipped = Some("menu");
            }
            cursor = None;
        }
        if let Some(pop) = &mut self.popover {
            if pop.anchor.is_empty() {
                pop.anchor = hits
                    .find_rect(|h| ribbon::hover_command(h) == Some(self.dialog_command))
                    .unwrap_or_default();
            }
            let rect = cards::plan_popover_rect(area, cell, pop);
            let origin = padded(rect);
            let _ = paint_overlay(px, protocol, origin, None, |surface| {
                let mut surf = surface;
                let shapes = Some((&mut self.ui_text_cache, self.ui_font_gen));
                let card = cards::paint_pixel_popover_with(
                    ctx!(surf),
                    shapes,
                    origin,
                    cell,
                    rect,
                    pop,
                    hits,
                );
                cursor = card.cursor;
                result.popover = Some(card);
            });
        }
        if let Some(Panel::Palette(picker)) = &self.panel {
            // Only the card's own cells are composited; the scrim dims the rest in place.
            let origin = padded(cards::plan_command_palette_rect(area, cell));
            let scrim = Some(cards::COMMAND_PALETTE_SCRIM);
            let shown = paint_overlay(px, protocol, origin, scrim, |surface| {
                let mut surf = surface;
                let card = cards::paint_pixel_command_palette_card(
                    ctx!(surf),
                    origin,
                    area,
                    cell,
                    picker,
                    composing,
                );
                for &(r, i) in &card.item_hits {
                    hits.push(r, ChromeHit::PopoverItem(i));
                }
                cursor = Some(card.cursor);
                result.palette = Some(card);
            });
            if !shown {
                skipped = Some("command palette");
            }
        }
        let styles = &frame::FrameStyles::from_semantic(&self.theme);
        if let Some(t) = &mut self.theme_picker {
            let hover_filtered = match hover {
                Some(&ChromeHit::PopoverItem(i)) => Some(i),
                _ => None,
            };
            let labels = bitefoundry_pixel_ui::ThemePickerLabels {
                title: "Theme",
                filter_placeholder: "/ filter",
                footer: "↑↓ preview · Enter apply · Esc cancel",
                light_tag: "Light",
                dark_tag: "Dark",
            };
            let mut card = None;
            let rect = bitefoundry_pixel_ui::theme_picker_card_rect(area, t.filtered.len());
            if !rect.is_empty() {
                let origin = padded(rect);
                let scrim = Some(bitefoundry_pixel_ui::THEME_PICKER_SCRIM);
                let _ = paint_overlay(px, protocol, origin, scrim, |surface| {
                    let mut surf = surface;
                    card = Some(bitefoundry_pixel_ui::paint_theme_picker_card_pixel(
                        ctx!(surf),
                        origin,
                        area,
                        cell,
                        t,
                        hover_filtered,
                        &labels,
                    ));
                });
            }
            // A card the compositor skipped is drawn in text cells instead.
            if let Some((layout, filter)) = card {
                for &(i, row) in &layout.row_rects {
                    hits.push(row, ChromeHit::PopoverItem(i));
                }
                t.scroll = layout.row_rects.first().map_or(t.scroll, |&(top, _)| top);
                self.theme_rect = layout.modal_area;
                self.theme_filter_rect = layout.filter_area;
                cursor = filter;
            } else {
                let cells = buf.get_or_insert_with(|| Buffer::empty(area));
                let (r, filter_row, filter) = draw_theme(t, area, cells, styles, |row, i| {
                    hits.push(row, ChromeHit::PopoverItem(i))
                });
                self.theme_rect = r;
                self.theme_filter_rect = filter_row;
                cuts.push(r);
                cursor = filter;
            }
        }
        if let Some(d) = &mut self.form_dialog {
            cuts.push(d.render(buf.get_or_insert_with(|| Buffer::empty(area)), area, styles));
            cursor = d.editor.cursor;
        }
        self.confirm_modal = confirm.map(|spec| {
            let cells = buf.get_or_insert_with(|| Buffer::empty(area));
            render_confirm_modal_with_layout(cells, area, &spec, &self.theme)
        });
        if let Some(c) = &self.confirm_modal {
            cuts.push(c.modal);
            cursor = None;
        }
        result.cursor = cursor.filter(|p| area.contains((*p).into()));
        if let Some(card) = skipped {
            self.status = format!("The {card} does not fit in pixels at this window size");
        }
        cuts.retain(|r| !r.is_empty());
        (buf, cuts)
    }

    pub fn paint_count(&self) -> u64 {
        self.paint_count
    }

    pub fn chrome(&mut self) -> Buffer {
        self.build_chrome()
            .0
            .unwrap_or_else(|| Buffer::empty(self.menu_area()))
    }

    pub fn emit_frame<W: Write>(&mut self, out: &mut W) -> Result<()> {
        if !self.needs_frame() {
            return Ok(());
        }
        if self.force_full {
            if self.tracker.was_kitty_used() {
                if self.pixels.tmux_passthrough() {
                    self.pixels.delete_all_kitty(out)?;
                } else {
                    out.write_all(kitty_cleanup_sequence())?;
                }
            }
            out.write_all(b"\x1b[2J")?;
        }
        if self.doc_dirty || self.force_full {
            let started = Instant::now();
            if !self
                .pixels
                .layout(&self.layout, self.cell_px(), &self.studio_palette())
            {
                self.top_drawn = Default::default();
                return Ok(());
            }
            self.paint();
            self.stats.render_ms = started.elapsed().as_secs_f32() * 1000.;
        }
        let (buf, cuts) = self.build_chrome();
        let area = self.menu_area();
        let moved =
            cuts != self.last_overlay_rects || (!cuts.is_empty() && self.chrome.area != area);
        if moved {
            for rect in &self.last_overlay_rects {
                for row in rect.intersection(area).rows() {
                    write!(out, "\x1b[{};{}H\x1b[{}X", row.y + 1, row.x + 1, row.width)?;
                }
            }
        }
        let started = Instant::now();
        self.pixels
            .emit(out, self.caps.protocol, &mut self.tracker, &cuts)?;
        self.stats.encode_ms = started.elapsed().as_secs_f32() * 1000.;
        if let (false, Some(buf)) = (cuts.is_empty(), &buf) {
            write_chrome(out, buf, (!moved).then_some(&self.chrome))?;
        }
        if let Some(text) = &self.osc52 {
            out.write_all(bitefoundry_tui_mouse::encode_osc52(text).as_bytes())?;
            self.osc52 = None;
        }
        match self.summary.cursor {
            Some((col, row)) => write!(out, "\x1b[{};{}H\x1b[?25h", row + 1, col + 1)?,
            None => out.write_all(b"\x1b[?25l")?,
        }
        self.overlay_dirty = false;
        self.last_overlay_rects = cuts;
        self.chrome = buf.unwrap_or_default();
        self.force_full = false;
        self.chrome_dirty = false;
        self.doc_dirty = false;
        Ok(())
    }

    /// Removes Kitty image placements before the terminal goes back to the shell or text viewer.
    pub fn leave<W: Write>(&mut self, out: &mut W) -> io::Result<()> {
        if self.pixels.tmux_passthrough() {
            if self.tracker.was_kitty_used() {
                self.pixels.delete_all_kitty(out)?;
            }
            return bitefoundry_media::cleanup_kitty_graphics_with_passthrough(out, true);
        }
        flush_kitty_cleanup_if_used(out, self.tracker.was_kitty_used())?;
        out.flush()
    }
}

pub(crate) fn document_edits(
    doc: &DocxDocument,
    result: DialogResult,
    opts: &mut EditOptions,
) -> Result<Vec<DocEdit>, String> {
    use bitefoundry_docx::{DocumentProtection, LineNumbering, PageBorders, SectionColumns};
    use DialogResult::*;
    use PropChange::{Clear, Keep, Set};
    let mut batch = vec![];
    let edit = match result {
        Story {
            section,
            footer,
            slot,
            text,
        } => {
            let kind = if footer {
                HeaderFooterKind::Footer
            } else {
                HeaderFooterKind::Header
            };
            let slot = [
                HeaderFooterSlot::Default,
                HeaderFooterSlot::First,
                HeaderFooterSlot::Even,
            ][slot];
            let path = if footer { "/ftr/p[1]" } else { "/hdr/p[1]" };
            DocEdit::EditHeaderFooter {
                section_index: Some(section),
                kind,
                slot,
                edits: vec![authoring::set_runs(
                    path.into(),
                    vec![StyledRunInput {
                        text,
                        ..Default::default()
                    }],
                )],
            }
        }
        Properties(changes) => {
            let mut p = doc.core_properties();
            for (key, change) in changes {
                let field = match key {
                    "title" => &mut p.title,
                    "creator" => &mut p.creator,
                    "subject" => &mut p.subject,
                    "keywords" => &mut p.keywords,
                    "description" => &mut p.description,
                    "last_modified_by" => &mut p.last_modified_by,
                    "category" => &mut p.category,
                    "content_status" => &mut p.content_status,
                    "created" => &mut p.created,
                    "modified" => &mut p.modified,
                    "revision" => &mut p.revision,
                    _ => continue,
                };
                match change {
                    Keep => {}
                    Set(v) => *field = Some(v),
                    Clear => *field = None,
                }
            }
            DocEdit::SetCoreProperties(p)
        }
        Protection {
            kind,
            force_unprotect,
        } => {
            if doc.protection().is_some() && !force_unprotect {
                return Err("Confirm replacement of existing protection (force_unprotect)".into());
            }
            opts.force_unprotect = force_unprotect;
            DocEdit::SetDocumentProtection {
                protection: kind.map(|kind| DocumentProtection {
                    kind,
                    enforced: true,
                    formatting: false,
                }),
            }
        }

        PageSetup {
            scope_all,
            section_index,
            paper,
            landscape,
            margins_mm,
            gutter_mm,
            hdr_mm,
            ftr_mm,
            columns,
            gap_mm,
            col_sep,
            v_align,
            line_numbers,
            line_interval,
            page_num_fmt,
            page_num_start,
            borders,
            page_bg,
            different_first,
        } => {
            let (w, h) = paper.mm();
            let (w, h) = if landscape { (h, w) } else { (w, h) };
            let [top, right, bottom, left] = margins_mm.map(twips);
            let sections = if scope_all {
                0..doc.sections().len().max(1)
            } else {
                section_index..section_index + 1
            };
            for i in sections {
                let section_index = Some(i);
                batch.push(DocEdit::SetPageSetup {
                    section_index,
                    width_twips: Some(twips(w)),
                    height_twips: Some(twips(h)),
                    landscape: Some(landscape),
                    margin_top_twips: Some(top as i32),
                    margin_right_twips: Some(right),
                    margin_bottom_twips: Some(bottom as i32),
                    margin_left_twips: Some(left),
                    margin_header_twips: Some(twips(hdr_mm)),
                    margin_footer_twips: Some(twips(ftr_mm)),
                    margin_gutter_twips: Some(twips(gutter_mm)),
                    different_first_page: Some(different_first),
                    page_num_start: page_num_start.clone(),
                    page_num_fmt: page_num_fmt.clone(),
                });
                batch.push(DocEdit::SetSectionColumns {
                    section_index,
                    columns: SectionColumns {
                        num: columns,
                        equal_width: true,
                        space_twips: twips(gap_mm),
                        sep: col_sep,
                        cols: vec![],
                    },
                });
                let page_borders = map_change(borders.clone(), |color| {
                    let side = Some(border(color));
                    PageBorders {
                        top: side.clone(),
                        right: side.clone(),
                        bottom: side.clone(),
                        left: side,
                        ..Default::default()
                    }
                });
                batch.push(DocEdit::SetPageDecorations {
                    section_index,
                    page_borders,
                    page_background: page_bg.clone(),
                    vertical_align: Set(v_align),
                    line_numbering: if line_numbers {
                        Set(LineNumbering {
                            count_by: Some(line_interval),
                            ..Default::default()
                        })
                    } else {
                        Clear
                    },
                });
            }

            return Ok(batch);
        }
        _ => return Err("Choose document settings".into()),
    };
    Ok(vec![edit])
}

pub(crate) fn draw_theme(
    t: &mut ThemePickerState,
    area: Rect,
    buf: &mut Buffer,
    styles: &bitefoundry_tui_chrome::FrameStyles,
    mut hit: impl FnMut(Rect, usize),
) -> (Rect, Rect, Option<(u16, u16)>) {
    let w = area.width.min(44);
    let h = area.height.min(20);
    let r = Rect::new((area.width - w) / 2, (area.height - h) / 2, w, h);

    let inner = frame::draw_elevated_card(buf, r, "Theme", None, styles);
    let mut rows = inner.rows();
    let mut cursor = None;
    let mut filter_row = Rect::ZERO;
    if let Some(row) = rows.next() {
        filter_row = row;
        let query = sanitize_terminal_inline(&t.query);
        let mut tail = query.as_ref();
        let room = row.width.saturating_sub(3) as usize;
        while tail.width() > room {
            tail = &tail[tail.chars().next().unwrap().len_utf8()..];
        }
        let width = tail.width();
        buf.set_stringn(
            row.x,
            row.y,
            format!("/ {tail}"),
            row.width as usize,
            styles.pill,
        );
        if t.filter_active {
            cursor = Some(((row.x + 2 + width as u16).min(row.right() - 1), row.y));
        }
    }
    t.scroll = bitefoundry_tui_chrome::selection_offset(
        t.selected,
        t.filtered.len(),
        inner.height.saturating_sub(1) as usize,
        t.scroll,
    );
    for (row, (i, &index)) in rows.zip(t.filtered.iter().enumerate().skip(t.scroll)) {
        let style = if i == t.selected {
            styles.selected
        } else {
            styles.body
        };
        frame::fill_surface(buf, row, style);
        buf.set_stringn(
            row.x,
            row.y,
            &t.entries[index].label,
            row.width as usize,
            style,
        );
        hit(row, i);
    }
    if t.filtered.is_empty() {
        if let Some(row) = inner.rows().nth(1) {
            buf.set_stringn(
                row.x,
                row.y,
                "No matching themes",
                row.width as usize,
                styles.muted,
            );
        }
    }
    (r, filter_row, cursor)
}
pub(crate) fn preset_page(d: &mut FormDialog, doc: &DocxDocument, section: usize) {
    let now = doc
        .sections()
        .get(section)
        .unwrap_or_else(|| doc.page_setup());
    if let Some(n) = now.line_numbering.as_ref().and_then(|l| l.count_by) {
        d.preset("Count by", &n.to_string());
    }
    if let Some(n) = now.page_num_start {
        d.preset("Start page", &n.to_string());
    }
    let m = &now.margins;
    d.preset("Section", &(section + 1).to_string());
    for (label, v) in [
        ("Top", m.top_twips.max(0) as u32),
        ("Right", m.right_twips),
        ("Bottom", m.bottom_twips.max(0) as u32),
        ("Left", m.left_twips),
        ("Header", m.header_twips),
        ("Footer", m.footer_twips),
        ("Gutter", m.gutter_twips),
        ("Gap", now.columns.space_twips),
    ] {
        d.preset(label, &format!("{:.2}", v as f64 * 25.4 / 1440.));
    }
    d.preset("Columns", &now.columns.num.max(1).to_string());
    let paper = dialog::Paper::ALL
        .iter()
        .position(|p| {
            twips(p.mm().0).abs_diff(now.width_twips.min(now.height_twips)) <= 1
                && twips(p.mm().1).abs_diff(now.width_twips.max(now.height_twips)) <= 1
        })
        .unwrap_or_default();
    select_field(d, "Paper", paper);
    select_field(d, "Orientation", now.landscape as usize);
    select_field(
        d,
        "Vertical alignment",
        now.vertical_align
            .unwrap_or(bitefoundry_docx::PageVerticalAlign::Top) as usize,
    );
    for (label, b) in [
        ("Column separator", now.columns.sep),
        ("Line numbers", now.line_numbering.is_some()),
        ("Different first page", now.different_first_page),
    ] {
        d.field_mut(label).kind = dialog::FieldKind::Checkbox(b);
    }
}

fn select_field(d: &mut FormDialog, label: &str, value: usize) {
    if let dialog::FieldKind::Select { selected, .. } = &mut d.field_mut(label).kind {
        *selected = value;
    }
}
fn twips(mm: f64) -> u32 {
    (mm * 1440. / 25.4).round() as u32
}
fn map_change<T, U>(v: PropChange<T>, f: impl FnOnce(T) -> U) -> PropChange<U> {
    match v {
        PropChange::Keep => PropChange::Keep,
        PropChange::Clear => PropChange::Clear,
        PropChange::Set(v) => PropChange::Set(f(v)),
    }
}
fn border(color: String) -> BorderSpec {
    BorderSpec {
        style: "single".into(),
        size_eighths_pt: Some(8),
        color: Some(color),
    }
}
fn cell_borders(color: String) -> Box<bitefoundry_docx::CellBorders> {
    let side = Some(border(color));
    Box::new(bitefoundry_docx::CellBorders {
        top: side.clone(),
        right: side.clone(),
        bottom: side.clone(),
        left: side,
        ..Default::default()
    })
}
fn cell_margins(values: [PropChange<f64>; 4]) -> Option<PropChange<bitefoundry_docx::CellMargins>> {
    if values.iter().all(PropChange::is_keep) {
        return None;
    }
    let [top, right, bottom, left] = values.map(|v| {
        if let PropChange::Set(mm) = v {
            Some(twips(mm))
        } else {
            None
        }
    });
    Some(PropChange::Set(bitefoundry_docx::CellMargins {
        top,
        right,
        bottom,
        left,
    }))
}

pub fn write_chrome(out: &mut impl Write, buf: &Buffer, prev: Option<&Buffer>) -> io::Result<()> {
    // Default cells are transparent over the pixel layers on the first frame.
    let blank;
    let prev = match prev.filter(|old| old.area == buf.area) {
        Some(old) => old,
        None => {
            blank = Buffer::empty(buf.area);
            &blank
        }
    };
    bitefoundry_tui_chrome::write_chrome(
        out,
        buf,
        Some(prev),
        TOOLBAR.0,
        TOOLBAR.1,
        bitefoundry_media::color_to_rgb,
        sanitize_terminal_inline,
    )
}

/// What an `Alt+B` command changes on a paragraph that has the tab stops `tabs`; `None` for a
/// command that is not one. Keywords ignore case; a tab stop is given in millimetres.
fn parse_para_box(spec: &str, mut tabs: Vec<TabStop>) -> Option<BoxChange> {
    let spec = spec.to_ascii_lowercase();
    let words: Vec<&str> = spec.split_whitespace().collect();
    let hex = |word: &str| {
        let is_rgb = word.len() == 6 && word.bytes().all(|b| b.is_ascii_hexdigit());
        is_rgb.then(|| word.to_ascii_uppercase())
    };
    Some(match words.as_slice() {
        ["box", color @ ..] if color.len() <= 1 => {
            let line = Some(BorderSpec {
                style: "single".to_string(),
                size_eighths_pt: Some(6),
                color: Some(hex(color.first().copied().unwrap_or("1F4E79"))?),
            });
            let borders = ParagraphBorders {
                top: line.clone(),
                bottom: line.clone(),
                left: line.clone(),
                right: line.clone(),
                between: line,
            };
            (Some(Some(borders)), None, None)
        }
        ["shade", color] => (None, Some(Some(hex(color)?)), None),
        ["tab", pos, rest @ ..] if rest.len() <= 2 => {
            let mm = pos.trim_end_matches("mm").parse::<f32>().ok()?;
            let (mut align, mut leader) = (TabAlign::Left, TabLeader::None);
            for word in rest {
                match *word {
                    "left" => align = TabAlign::Left,
                    "center" => align = TabAlign::Center,
                    "right" => align = TabAlign::Right,
                    "decimal" => align = TabAlign::Decimal,
                    "none" => leader = TabLeader::None,
                    "dot" => leader = TabLeader::Dot,
                    "hyphen" => leader = TabLeader::Hyphen,
                    "underscore" => leader = TabLeader::Underscore,
                    _ => return None,
                }
            }
            if !(mm > 0.0 && mm <= 558.0) {
                return None;
            }
            // 1440 twips are one inch, 25.4 mm.
            let pos_twips = (mm * 1440.0 / 25.4).round() as i32;
            tabs.retain(|tab| tab.pos_twips != pos_twips);
            tabs.push(TabStop {
                pos_twips,
                align,
                leader,
            });
            tabs.sort_by_key(|tab| tab.pos_twips);
            (None, None, Some(tabs))
        }
        ["clear"] => (Some(None), Some(None), Some(Vec::new())),
        ["clear", "borders" | "border" | "box"] => (Some(None), None, None),
        ["clear", "shade" | "shading"] => (None, Some(None), None),
        ["clear", "tabs" | "tab"] => (None, None, Some(Vec::new())),
        _ => return None,
    })
}

/// What the `Alt+2` prompt asks for: the text of the watermark, then any of `#RRGGBB`,
/// `horizontal` and `opaque`. Nothing, or `clear`, removes the watermark.
fn parse_watermark(spec: &str) -> WatermarkAction {
    let mut mark = WatermarkSpec::default();
    let mut words: Vec<&str> = spec.split_whitespace().collect();
    while let [_, .., last] = words[..] {
        let hex = last.strip_prefix('#');
        let hex = hex.filter(|h| h.len() == 6 && h.chars().all(|c| c.is_ascii_hexdigit()));
        match (last.to_ascii_lowercase().as_str(), hex) {
            ("horizontal", _) => mark.diagonal = false,
            ("opaque", _) => mark.semitransparent = false,
            (_, Some(hex)) => mark.color = Some(hex.to_ascii_uppercase()),
            _ => break,
        }
        words.pop();
    }
    mark.text = words.join(" ");
    if mark.text.is_empty() || mark.text.eq_ignore_ascii_case("clear") {
        return WatermarkAction::Clear;
    }
    WatermarkAction::Set(mark)
}

fn on_off(on: bool) -> &'static str {
    if on {
        "on"
    } else {
        "off"
    }
}

/// Byte range of the word of `text` that `caret` is in or at an end of.
fn word_span(text: &str, caret: usize) -> Option<(usize, usize)> {
    let caret = caret.min(text.len());
    let before = text[..caret].char_indices().rev();
    let start = before
        .take_while(|(_, ch)| !ch.is_whitespace())
        .last()
        .map_or(caret, |(at, _)| at);
    let end = text[caret..].find(char::is_whitespace);
    let end = end.map_or(text.len(), |at| caret + at);
    (start < end).then_some((start, end))
}

/// `all` in thread order: each thread's first comment, then every reply under it however deep.
/// A reply whose parent is not in `all`, or whose parent links loop, starts a thread itself.
pub fn thread_order(all: &[CommentItem]) -> Vec<&CommentItem> {
    fn root<'a>(all: &'a [CommentItem], c: &'a CommentItem) -> &'a str {
        let mut at = c;
        for _ in 0..all.len() {
            let parent = at.parent_id.as_deref();
            match parent.and_then(|id| all.iter().find(|p| p.id == id)) {
                Some(parent) => at = parent,
                None => return &at.id,
            }
        }
        &c.id
    }
    let roots: Vec<&str> = all.iter().map(|c| root(all, c)).collect();
    let mut threads = Vec::with_capacity(all.len());
    for (first, _) in all.iter().zip(&roots).filter(|(c, root)| c.id == **root) {
        threads.push(first);
        let replies = all.iter().zip(&roots);
        let replies = replies.filter(|(c, root)| c.id != first.id && **root == first.id);
        threads.extend(replies.map(|(c, _)| c));
    }
    threads
}

impl Studio for CanvasApp {
    fn file(&self) -> Option<&Path> {
        self.path.as_deref()
    }
    fn unsaved(&self) -> bool {
        // Asked after every key: a known answer is not checked again.
        self.dirty_cache.get().unwrap_or_else(|| self.dirty())
    }
    fn busy(&self) -> Option<&'static str> {
        if self.editing_story.is_some() {
            Some("editing_story")
        } else if self.unsaved() {
            Some("dirty")
        } else {
            self.has_active_interaction()
                .then_some("active_interaction")
        }
    }
    fn selection(&self) -> serde_json::Value {
        self.selection_ranges()
    }
    fn check_file(&mut self) -> bool {
        self.look_at_disk(true)
    }
    fn changed_on_disk(&self) -> bool {
        self.external_change
    }
    fn disk(&mut self) -> &mut DiskTracker {
        &mut self.disk
    }
    fn reload_file(&mut self) -> bool {
        self.reload()
    }
    fn go_to(&mut self, target: &str) -> Result<String, &'static str> {
        let path = studio_collab::resolve_target(&self.docx, target)?;
        // A paragraph of a nested table is drawn but takes no caret.
        let to = self.focus_of_orig_path(&path).ok_or("not_found")?;
        let held = (self.hold_cursor(), self.object.clone());
        let scroll = (self.scroll_x_px, self.vt.scroll_y_px, self.fit_page_anchor);
        let mut went = Ok(path);
        self.input(|app| {
            let there = app.jump_to_focus(to) && went.as_ref() == Ok(&app.live_path(to));
            if there && app.drawn(to) {
                app.ensure_paginated();
                if app.caret_cell().is_none() {
                    app.scroll_to_caret();
                }
                if app.caret_cell().is_some() {
                    return;
                }
            }
            went = Err(if there { "not_visible" } else { "not_found" });
            app.put_cursor(&held.0, (0, 0));
            app.object = held.1;
            (app.scroll_x_px, app.vt.scroll_y_px, app.fit_page_anchor) = scroll;
            app.clamp_scroll();
        });
        if went.is_ok() {
            self.mini_bar.dismiss();
        }
        went
    }
    fn say(&mut self, status: String) {
        self.status = status;
    }
    fn refresh(&mut self) {
        (self.chrome_dirty, self.overlay_dirty) = (true, true);
    }
    fn settle(&mut self) -> bool {
        self.follow_banner()
    }
}

/// Runs the interactive WYSIWYG pixel canvas editor until quit or `F6` mode switch.
pub fn run_canvas(doc: DocxDocument, launch: CanvasLaunch) -> Result<CanvasExit> {
    run_canvas_with_index(doc, launch, None)
}

pub fn run_canvas_with_index(
    doc: DocxDocument,
    launch: CanvasLaunch,
    index: Option<DocIndex>,
) -> Result<CanvasExit> {
    let guard = TerminalGuard::enter_with_options(TerminalOptions {
        focus_change: true,
        ..Default::default()
    })?;
    run_canvas_with_guard(
        doc,
        launch,
        index,
        &guard,
        false,
        &mut LiveStudio::new(false),
    )
}

pub fn run_canvas_with_guard(
    doc: DocxDocument,
    launch: CanvasLaunch,
    index: Option<DocIndex>,
    guard: &TerminalGuard,
    tmux_passthrough: bool,
    live: &mut LiveStudio,
) -> Result<CanvasExit> {
    crate::fonts::font_system()?;
    let mut app = CanvasApp::new(doc, launch, crossterm::terminal::size()?);
    app.set_tmux_passthrough(tmux_passthrough);
    app.set_index(index);
    app.desktop_enabled = true;
    app.enable_os_clipboard();
    let mut out = BufWriter::with_capacity(256 * 1024, io::stdout());
    let mut pending = None;
    // Without bracketed paste, a paste arrives as keys: those typed into a field are gathered.
    let unframed = !guard.bracketed_paste_enabled();
    let mut burst = terminal::PasteBurstDetector::new();
    live.enter();
    while app.exit.is_none() {
        if app.needs_frame() {
            let sync = SyncGuard::begin()?;
            app.emit_frame(&mut out)?;
            out.flush()?;
            sync.finish()?;
        }
        // An idle loop follows the file on disk and paints only when something has changed.
        let changed = loop {
            if app.poll_file_scan() {
                break true;
            }
            let quiet = pending.is_none() && burst.is_empty();
            if quiet && !event::poll(Duration::ZERO)? && live.tick(&mut app) {
                break true;
            }
            if app
                .resize_probe_due
                .is_some_and(|due| due <= Instant::now())
            {
                app.dispatch_unframed(&mut burst, None);
                app.resize_probe_due = None;
                let had_mouse = guard.mouse_capture_enabled();
                if had_mouse {
                    guard.set_mouse_capture(false)?;
                }
                bitefoundry_media::refresh_cell_pixel_size_with_passthrough(
                    &mut app.caps,
                    tmux_passthrough,
                );
                if had_mouse {
                    guard.set_mouse_capture(true)?;
                }
                app.resize(app.vt.term_w, app.vt.term_h);
                break false;
            }
            let mut timeout = Duration::from_millis(if !burst.is_empty() {
                16
            } else if app.pointer_event.is_some() {
                33
            } else {
                studio_collab::IDLE_POLL_MS
            });
            if let Some(due) = app.resize_probe_due {
                timeout = timeout.min(due.saturating_duration_since(Instant::now()));
            }
            let ready = if quiet {
                live.wait(timeout, event::poll)?
            } else {
                pending.is_some() || event::poll(timeout)?
            };
            if ready {
                break false;
            }
            if !burst.is_empty() {
                // The keys stopped coming: what they type is drawn on the next frame.
                app.dispatch_unframed(&mut burst, None);
                break false;
            }
            if app.edge_tick() {
                break true;
            }
        };
        if changed {
            app.overlay_dirty = true;
            continue;
        }
        let ready = || event::poll(Duration::ZERO)?.then(event::read).transpose();
        for ev in read_events(app.is_drag_active(), &mut pending, ready)? {
            live.observe(&ev);
            if unframed {
                app.dispatch_unframed(&mut burst, Some(ev));
            } else {
                app.handle_event(ev);
            }
            if app.exit.is_some() {
                break;
            }
        }
    }
    app.leave(&mut out)?;
    Ok(app.into_exit())
}

fn fresh_prompt_editor() -> dialog::Editor {
    let mut editor = dialog::Editor::default();
    // Past the end: the caret stays at the end of the text the prompt opens with.
    editor.caret = usize::MAX;
    editor
}

/// Reads the ready input, at most [`terminal::BATCH_EVENT_CAP`] events within
/// [`terminal::BATCH_TIME_CAP`], collapsing runs of `Moved`, `Resize` and active `Drag`. It stops
/// after an event the screen is redrawn for before the next pointer event, after a button
/// release, and after a first `Drag` so the drag it starts is active. A run of wheel scrolls
/// (`Ctrl` zoom aside) is read in one go; the event that ends it, or a `Resize` run, waits in
/// `pending`.
fn read_events(
    drag_active: bool,
    pending: &mut Option<Event>,
    mut ready: impl FnMut() -> io::Result<Option<Event>>,
) -> io::Result<Vec<Event>> {
    let started = Instant::now();
    let mut batch = Vec::new();
    let mut received = 0;
    while received < terminal::BATCH_EVENT_CAP && started.elapsed() < terminal::BATCH_TIME_CAP {
        let Some(ev) = pending.take().map_or_else(&mut ready, |ev| Ok(Some(ev)))? else {
            break;
        };
        received += 1;
        let resize = matches!(ev, Event::Resize(..));
        let scroll = plain_scroll(&ev);
        let run_ends = match batch.last() {
            Some(Event::Resize(..)) => !resize,
            Some(last) => plain_scroll(last) && !scroll,
            None => false,
        };
        if run_ends {
            *pending = Some(ev);
            break;
        }
        let first_drag = !drag_active
            && matches!(&ev, Event::Mouse(m) if matches!(m.kind, MouseEventKind::Drag(_)));
        let up = matches!(&ev, Event::Mouse(m) if matches!(m.kind, MouseEventKind::Up(_)));
        let stop =
            first_drag || up || !resize && !scroll && terminal::event_invalidates_hitmap(&ev);
        terminal::coalesce_pushed_event_interactive(&mut batch, ev, drag_active);
        if stop {
            break;
        }
    }
    Ok(batch)
}

fn plain_scroll(ev: &Event) -> bool {
    use MouseEventKind::*;
    matches!(ev, Event::Mouse(m) if matches!(m.kind, ScrollUp | ScrollDown | ScrollLeft | ScrollRight)
        && !m.modifiers.contains(KeyModifiers::CONTROL))
}

#[cfg(test)]
mod v0172_p0;
#[cfg(test)]
mod w2a_ux;

#[cfg(test)]
mod shell_ux {
    use super::*;
    use bitefoundry_docx::OpcConfig;
    use bitefoundry_media::TerminalImageProtocol::{ITerm2, Kitty, Sixel};
    use MouseButton::{Left, Right};
    use MouseEventKind::{Down, Drag, Up};

    fn app() -> CanvasApp {
        CanvasApp::new(
            DocxDocument::create_blank().unwrap(),
            CanvasLaunch {
                path: None,
                author: "tester".into(),
                caps: TerminalGraphicsCaps {
                    protocol: Kitty,
                    cell_px: (8, 16),
                    cell_px_exact: true,
                },
                pending_edits: vec![],
                hangul_mode: false,
                dirty: false,
                view_state: None,
            },
            (80, 28),
        )
    }

    fn mouse(kind: MouseEventKind, (column, row): (u16, u16)) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn choose(app: &mut CanvasApp, label: &str) {
        let menu = &app.menu.as_ref().unwrap().state;
        let (r, _) = menu
            .item_hit_rects(app.menu_area())
            .into_iter()
            .find(|(_, i)| menu.items[*i].label == label)
            .unwrap();
        app.handle_mouse(mouse(Down(Left), (r.x, r.y)));
    }

    fn frame(app: &mut CanvasApp) -> String {
        let mut bytes = vec![];
        app.emit_frame(&mut bytes).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn invalid_undo_package_keeps_both_stacks_and_selection() {
        let mut a = app();
        a.paste("한글");
        a.ctrl_key('a', false);
        let original = a.snapshot();
        let mut bad = original.clone();
        bad.working_epoch = 100;
        bad.working_doc = None;
        a.undo.record(bad.clone());
        a.undo();
        assert!(a.status.starts_with("Undo failed"));
        assert_eq!((a.undo.len(), a.undo.redo_len()), (2, 0));
        assert_eq!(a.snapshot(), original);
        assert!(a.has_selection());
        a.undo.undo(bad);
        a.redo();
        assert!(a.status.starts_with("Redo failed"));
        assert_eq!((a.undo.len(), a.undo.redo_len()), (1, 1));
        assert_eq!(a.snapshot(), original);
        assert!(a.has_selection());
    }

    #[test]
    fn chrome_labels_keep_their_shapes_until_the_cell_size_changes() {
        let mut a = app();
        frame(&mut a);
        let bars = a.ui_text_cache.len();
        a.run_command(Cmd::FontPicker);
        frame(&mut a);
        let (shaped, font_gen) = (a.ui_text_cache.len(), a.ui_font_gen);
        assert!(bars > 0 && a.popover.is_some() && shaped > bars);
        a.chrome_dirty = true;
        a.overlay_dirty = true;
        frame(&mut a);
        assert_eq!(a.ui_text_cache.len(), shaped);
        a.caps.cell_px = (10, 20);
        a.resize(80, 28);
        assert_eq!(a.ui_font_gen, font_gen + 1);
    }

    #[test]
    fn only_bare_f12_opens_keytips_and_shortcuts_close_them() {
        let mut a = app();
        let f12 = |mods| KeyEvent::new(KeyCode::F(12), mods);
        let focused = |a: &CanvasApp| a.ribbon.keytips.as_ref().map(|t| t.focused);
        for mods in [
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
            KeyModifiers::SHIFT,
        ] {
            a.handle_key(f12(mods));
            assert_eq!(focused(&a), None, "{mods:?}");
        }
        a.handle_key(f12(KeyModifiers::NONE));
        let opened = focused(&a).unwrap();
        a.handle_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        assert!(focused(&a).is_some_and(|f| f != opened));
        a.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert_eq!(focused(&a), None);
        assert!(matches!(a.prompt, Some(Prompt::SaveAs(_))));
        a.handle_key(KeyCode::Esc.into());
        a.paste("x");
        a.handle_key(f12(KeyModifiers::NONE));
        assert!(focused(&a).is_some());
        a.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));
        assert_eq!(focused(&a), None);
        assert!(matches!(a.prompt, Some(Prompt::Quit)) && a.exit.is_none());
    }

    #[test]
    fn theme_card_stays_in_pixels_over_the_full_screen_pixel_limit() {
        let mut a = app();
        a.run_command(Cmd::Theme);
        let popover_items = |a: &CanvasApp| {
            a.hits
                .entries()
                .iter()
                .filter(|(_, h)| matches!(h, ChromeHit::PopoverItem(_)))
                .map(|(r, _)| *r)
                .collect::<Vec<_>>()
        };
        // Every region fits, but one overlay surface over the whole area does not. The scrim
        // dims the regions in place, so only the card and its shadow are composited.
        a.resize(1030, 256);
        let (buf, cuts) = a.build_chrome();
        let area = a.menu_area();
        let (cw, ch) = a.cell_px();
        let bytes = usize::from(area.width * cw) * usize::from(area.height * ch) * 4;
        assert!(bytes > bitefoundry_pixel_ui::MAX_SURFACE_RGBA_BYTES);
        assert!(!a.pixels.region(RegionId::Doc).base_rgba.is_empty());
        let card = a.theme_rect;
        assert!(buf.is_none() && cuts.is_empty() && !card.is_empty());
        let rows = popover_items(&a);
        assert_eq!(rows.len(), 14);
        assert!(rows.iter().all(|r| card.contains(r.as_position())));
        a.resize(80, 28);
        let (_, cuts) = a.build_chrome();
        assert!(cuts.is_empty() && !a.theme_rect.is_empty() && a.theme_rect != card);
        let rows = popover_items(&a);
        assert_eq!(rows.len(), 14);
        assert!(rows.iter().all(|r| a.theme_rect.contains(r.as_position())));
    }

    #[test]
    fn resize_runs_collapse_and_draw_before_the_next_event() {
        let resize = |w| Event::Resize(w, 28);
        let moved = |x| Event::Mouse(mouse(MouseEventKind::Moved, (x, 5)));
        let drag = |x| Event::Mouse(mouse(Drag(Left), (x, 5)));
        let down = Event::Mouse(mouse(Down(Left), (5, 5)));
        let key = Event::Key(KeyCode::Char('x').into());
        for (input, frames) in [
            (
                vec![resize(90), resize(100), down.clone()],
                vec![vec![resize(100)], vec![down.clone()]],
            ),
            (
                vec![resize(90), key.clone(), resize(100)],
                vec![vec![resize(90)], vec![key.clone(), resize(100)]],
            ),
            (
                vec![moved(1), moved(2), down.clone(), moved(3)],
                vec![vec![moved(2), down.clone()], vec![moved(3)]],
            ),
        ] {
            let mut queue = std::collections::VecDeque::from(input);
            let mut pending = None;
            let mut drawn = vec![];
            while !queue.is_empty() || pending.is_some() {
                drawn.push(read_events(false, &mut pending, || Ok(queue.pop_front())).unwrap());
            }
            assert_eq!(drawn, frames);
        }
        // The first Drag is handled alone; once its drag is active the rest collapse.
        let mut queue = std::collections::VecDeque::from([drag(1), drag(2), drag(3)]);
        let mut next = || io::Result::Ok(queue.pop_front());
        assert_eq!(read_events(false, &mut None, &mut next).unwrap(), [drag(1)]);
        assert_eq!(read_events(true, &mut None, &mut next).unwrap(), [drag(3)]);
    }

    #[test]
    fn wheel_runs_are_read_together_and_draw_before_a_click() {
        let wheel = |kind| Event::Mouse(mouse(kind, (5, 5)));
        let mut zoom = mouse(MouseEventKind::ScrollUp, (5, 5));
        zoom.modifiers = KeyModifiers::CONTROL;
        let (up, down) = (
            wheel(MouseEventKind::ScrollUp),
            wheel(MouseEventKind::ScrollDown),
        );
        let click = Event::Mouse(mouse(Down(Left), (5, 5)));
        let release = Event::Mouse(mouse(Up(Left), (5, 5)));
        let key = Event::Key(KeyCode::Char('x').into());
        for (input, frames) in [
            (
                vec![down.clone(), down.clone(), up.clone(), click.clone()],
                vec![
                    vec![down.clone(), down.clone(), up.clone()],
                    vec![click.clone()],
                ],
            ),
            (
                vec![key.clone(), down.clone(), key.clone()],
                vec![vec![key.clone(), down.clone()], vec![key.clone()]],
            ),
            (
                vec![Event::Mouse(zoom), down.clone()],
                vec![vec![Event::Mouse(zoom)], vec![down.clone()]],
            ),
            (
                vec![release.clone(), key.clone()],
                vec![vec![release.clone()], vec![key.clone()]],
            ),
        ] {
            let mut queue = std::collections::VecDeque::from(input);
            let mut pending = None;
            let mut drawn = vec![];
            while !queue.is_empty() || pending.is_some() {
                drawn.push(read_events(false, &mut pending, || Ok(queue.pop_front())).unwrap());
            }
            assert_eq!(drawn, frames);
        }
    }

    #[test]
    fn save_only_advances_epoch_for_new_package() {
        let mut a = app();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.docx");
        a.paste("안녕");
        let epoch = a.next_epoch;
        a.save(dir.path().to_owned());
        assert!(a.dirty());
        assert_eq!(a.next_epoch, epoch);
        a.save(path.clone());
        a.save(path.clone());
        assert_eq!(
            (a.saved_epoch, a.working_epoch, a.next_epoch),
            (epoch, epoch, epoch + 1)
        );
        // A save of semantic edits alone keeps the epoch and drops the in-memory package.
        a.apply_semantic_edit(DocEdit::SetTrackRevisions { enabled: true })
            .unwrap();
        assert!(a.docx().has_overlay() && a.dirty());
        a.save(path);
        assert!(!a.dirty() && !a.docx().has_overlay() && a.docx().track_revisions());
        assert_eq!(a.next_epoch, epoch + 2);
        assert_eq!(a.working_doc.as_deref(), Some(&a.docx().snapshot()));
    }

    #[test]
    fn cell_refresh_and_cache() {
        let mut a = app();
        let small = TerminalGraphicsCaps {
            cell_px: (10, 20),
            ..a.caps
        };
        let large = TerminalGraphicsCaps {
            cell_px: (15, 30),
            ..small
        };
        a.caps = small;
        a.resize(120, 36);
        a.toggle_view();
        // With the drawer open the sheet is narrower than the 880 px cap.
        a.set_panel(Some(Panel::Outline));
        a.set_zoom(100);
        // Keep the font explicit when the text editor materializes the pending edit.
        a.style.font = Some(layout::DEFAULT_FONT.into());
        a.type_text(&"one two three four five ".repeat(48));
        a.para_mut().unwrap().select(7, 2);
        a.scroll_to_caret();
        let lines = |a: &CanvasApp| {
            a.para().unwrap().editor.with_buffer(|b| {
                b.layout_runs()
                    .map(|run| run.glyphs.first().unwrap().start)
                    .collect::<Vec<_>>()
            })
        };
        let breaks = lines(&a);
        let width = (a.vt.paper_w, a.vt.text_w);
        assert!(width.0 < 880 && breaks.len() > 1);
        let check = |a: &mut CanvasApp, caps: TerminalGraphicsCaps, moved: bool| {
            assert_eq!(a.cell_px(), caps.cell_px);
            assert_eq!((a.vt.paper_w, a.vt.text_w), width);
            assert_eq!(lines(a), breaks);
            assert_eq!(a.para().unwrap().selection(), Some((2, 7)));
            assert_eq!((a.caret(), a.zoom_pct(), a.next_zoom(1)), (2, 100, 110));
            assert_eq!(a.projection().scale, if caps == small { 1. } else { 1.5 });
            assert!(a.doc_dirty && a.chrome_dirty && a.overlay_dirty);
            assert!(a.ui_swash.image_cache.is_empty());
            let out = frame(a);
            assert!(!a.ui_swash.image_cache.is_empty());
            for id in RegionId::ALL {
                let r = a.pixels.region(id);
                assert_eq!(r.cell, caps.cell_px);
                let w = usize::from(r.rect.width) * usize::from(r.cell.0);
                let h = usize::from(r.rect.height) * usize::from(r.cell.1);
                assert_eq!(r.present_rgba().len(), w * h * 4);
                if moved {
                    let delete = format!("a=d,d=I,i={},", id.kitty_base());
                    assert!(out.find(&delete).unwrap() < out.find("a=T").unwrap());
                }
            }
            let (x, y) = a.caret_cell().unwrap();
            assert!(out.ends_with(&format!("\x1b[{};{}H\x1b[?25h", y + 1, x + 1)));
        };
        frame(&mut a);
        a.caps = large;
        a.handle_event(Event::Resize(120, 36));
        check(&mut a, large, true);
        a.focus_gained(small);
        check(&mut a, small, true);

        a.handle_key(KeyCode::F(6).into());
        let CanvasExit::SwitchToText {
            doc,
            view_state,
            pending_edits,
            dirty,
            ..
        } = a.into_exit()
        else {
            panic!()
        };
        let doc = tui::materialize_for_text(&doc, &pending_edits, "tester", false).unwrap();
        let mut text = tui::App::from_doc(
            "test.docx".into(),
            doc,
            SemanticStyles::new(editorial_light()),
            true,
            dirty,
        );
        text.apply_view_state(None, Some(&view_state));
        text.handle_key(KeyCode::F(6).into());
        assert!(text.switch_to_canvas);
        let mut launch = CanvasLaunch {
            path: None,
            author: "tester".into(),
            caps: large,
            pending_edits: vec![],
            hangul_mode: false,
            dirty,
            view_state: Some(view_state),
        };
        tui::apply_text_return_to_view_state(&mut launch.view_state, &text);
        let doc =
            DocxDocument::from_bytes(text.doc().source_bytes().to_vec(), OpcConfig::default())
                .unwrap();
        let mut a = CanvasApp::new(doc, launch, (120, 36));
        check(&mut a, large, false);

        a.toggle_view();
        assert_eq!(a.projection().scale, 1.5);
        a.set_zoom_mode(ZoomMode::FitWidth);
        let mut old = *a.swash.image_cache.keys().next().unwrap();
        for cols in [108, 115, 120] {
            a.resize(cols, 36);
            a.paint();
            assert!(!a.swash.image_cache.contains_key(&old));
            assert!(!a.ui_swash.image_cache.is_empty());
            assert_eq!(
                a.zoom_pct(),
                (100. * a.projection().scale / 1.5).floor() as u16
            );
            old = *a.swash.image_cache.keys().next().unwrap();
            // A sentinel distinguishes actual reuse from rebuilding identical keys.
            let mut marker = old;
            marker.font_size_bits = 0;
            a.swash.image_cache.insert(marker, None);
            a.paint();
            assert!(a.swash.image_cache.contains_key(&marker));
            assert!(a.swash.image_cache.contains_key(&old));
        }
        let bytes: usize = a
            .swash
            .image_cache
            .values()
            .flatten()
            .map(|image| image.data.len())
            .sum();
        trim_swash(&mut a.swash, bytes);
        assert!(!a.swash.image_cache.is_empty());
        trim_swash(&mut a.swash, bytes - 1);
        assert!(a.swash.image_cache.is_empty());
    }

    #[test]
    fn sixel_caret_scrolls_out_of_the_unsent_tail() {
        let mut a = app();
        a.caps.protocol = Sixel;
        a.resize(80, 20);
        a.set_zoom(100);
        a.type_text(&"line of text ".repeat(180));
        let safe = a.vt.paint_h;
        assert_eq!(safe, a.vt.px_h as i32 / 6 * 6);
        assert!(safe + 1 < a.vt.px_h as i32);
        a.vt.scroll_y_px += a.caret_center().unwrap()[1].round() as i32 - safe - 1;
        assert!(a.caret_cell().is_none());
        a.scroll_to_caret();
        assert!(a.caret_cell().is_some());
        let (point, height) = a.caret_logical().unwrap();
        let v = a.projection();
        assert!(v.screen(point)[1] + height * v.scale <= f64::from(safe));
    }

    #[test]
    fn print_chord_and_document_replacement_keep_desktop_opt_in() {
        let mut a = app();
        assert!(!a.desktop_enabled);
        a.paste("unsaved draft");
        a.set_hyperlink("https://example.org/");
        a.open_link(a.para().unwrap().style_at(a.caret()).hyperlink.unwrap());
        assert_eq!(a.status, "Link: https://example.org/");
        a.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        assert!(matches!(a.prompt, Some(Prompt::ExportPdf(_))));
        a.handle_key(KeyEvent::from(KeyCode::Esc));
        for ch in ['P', 'p'] {
            let before = a.para().unwrap().page_break_before;
            a.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::ALT));
            assert_ne!(a.para().unwrap().page_break_before, before);
        }
        assert!(a.print_files.is_empty());
        a.handle_mouse(mouse(Down(Right), a.caret_cell().unwrap()));
        choose(&mut a, OPEN_APP);
        assert!(a.menu.is_some());
        choose(&mut a, PRINT);
        assert_eq!(a.print_files.len(), 1);
        let pdf = a.print_files[0].to_path_buf();
        assert!(std::fs::read(&pdf).unwrap().starts_with(b"%PDF"));
        assert!(a.dirty());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("saved.docx");
        a.save(path.clone());
        a.handle_mouse(mouse(Down(Right), a.caret_cell().unwrap()));
        choose(&mut a, OPEN_APP);
        assert!(a.status.contains("saved.docx"));
        a.desktop_enabled = true;
        a.open_file(path.clone());
        assert!(a.desktop_enabled && !pdf.exists());
        a.desktop_enabled = false;
        for ch in ['p', 'P'] {
            a.handle_key(KeyEvent::new(
                KeyCode::Char(ch),
                KeyModifiers::ALT | KeyModifiers::SHIFT,
            ));
        }
        assert_eq!(a.print_files.len(), 2);
        let files: Vec<_> = a.print_files.iter().map(|p| p.to_path_buf()).collect();
        a.desktop_enabled = true;
        a.handle_key(KeyEvent::from(KeyCode::F(10)));
        assert!(a.desktop_enabled && files.iter().all(|p| !p.exists()));
        a.desktop_enabled = false;
        a.print();
        let last = a.print_files[0].to_path_buf();
        drop(a);
        assert!(!last.exists());
    }

    #[test]
    fn paginated_margin_does_not_launch_the_link_under_the_old_caret() {
        let mut a = app();
        a.paste("link");
        a.set_hyperlink("https://example.org/");
        let (x, y) = a.caret_cell().unwrap();
        a.status.clear();
        let mut exact = mouse(Down(Left), (x - 1, y));
        exact.modifiers = KeyModifiers::CONTROL;
        a.handle_mouse(exact);
        assert_eq!(a.status, "Link: https://example.org/");
        a.status.clear();
        let mut click = mouse(Down(Left), (6, y));
        click.modifiers = KeyModifiers::CONTROL;
        a.handle_mouse(click);
        assert_eq!(a.caret(), 0);
        assert!(a.status.is_empty());
    }

    #[test]
    fn first_chrome_frame_leaves_pixel_cells_untouched_and_sanitizes_text() {
        let mut buf = Buffer::empty(Rect::new(2, 3, 4, 1));
        buf[(3, 3)].set_symbol("\x1b[31mX");
        let old = Buffer::empty(Rect::new(0, 0, 4, 1));
        for prev in [None, Some(&old)] {
            let mut out = Vec::new();
            write_chrome(&mut out, &buf, prev).unwrap();
            assert_eq!(
                out,
                b"\x1b[4;4H\x1b[48;2;15;23;42m\x1b[38;2;241;245;249mX\x1b[0m"
            );
        }
    }

    #[test]
    fn popup_preserves_selection_consumes_input_and_repaints_every_protocol() {
        for (protocol, signature) in [
            (Kitty, "\x1b_Gf=100"),
            (Sixel, "\x1bP"),
            (ITerm2, "\x1b]1337;"),
        ] {
            let mut a = app();
            a.toggle_view();
            a.caps.protocol = protocol;
            a.paste("select these words");
            a.ctrl_key('a', false);
            let ranges = a.selected_slices();
            let p = a.para().unwrap();
            let point = a.vt.doc_to_cell(p.x_left + 20, p.y_top + 8).unwrap();
            assert!(frame(&mut a).contains(signature));
            let mut right = mouse(Down(Right), point);
            right.modifiers = KeyModifiers::CONTROL;
            a.handle_mouse(right);
            assert!(
                !a.force_full && !a.dragging && a.clicks.record(point.into()) == ClickKind::Single
            );
            assert_eq!(a.selected_slices(), ranges);
            let popup = a.menu.as_ref().unwrap().state.popup_rect(a.menu_area());
            let canvas = a.layout.doc;
            assert_eq!(canvas, Rect::new(4, 5, 76, 22));
            let pieces = bitefoundry_pixel_ui::outside_popup(canvas, popup);
            assert!(pieces.iter().all(|r| r.intersection(popup).is_empty()));
            assert_eq!(
                pieces.iter().map(|r| r.area()).sum::<u32>() + popup.intersection(canvas).area(),
                canvas.area()
            );
            let paints = a.paint_count();
            let open = frame(&mut a);
            assert!(open.contains(signature) && !open.contains("\x1b[2J"));
            assert_eq!(a.paint_count(), paints);
            assert!(
                !open.contains("i=14300,")
                    && !open
                        .as_bytes()
                        .windows(kitty_cleanup_sequence().len())
                        .any(|s| s == kitty_cleanup_sequence())
            );
            let displayed = a.chrome_summary().menu.as_ref().unwrap();
            assert_eq!(displayed.rect, popup);
            let state = &a.menu.as_ref().unwrap().state;
            for label in ["Copy", OPEN_APP] {
                let idx = state.items.iter().position(|i| i.label == label).unwrap();
                assert!(state
                    .item_hit_rects(a.menu_area())
                    .iter()
                    .any(|(r, i)| *i == idx && popup.contains((r.x, r.y).into())));
                assert_eq!(
                    displayed.item_hits.iter().any(|(_, i)| *i == idx),
                    state.items[idx].enabled
                );
            }
            a.handle_event(Event::Paste("ignored".into()));
            a.handle_key(KeyEvent::from(KeyCode::F(6)));
            a.handle_mouse(mouse(Drag(Left), (0, 15)));
            a.handle_mouse(mouse(MouseEventKind::ScrollDown, (0, 10)));
            assert_eq!(a.selected_slices(), ranges);
            assert!(a.exit.is_none() && a.menu.is_some());
            assert!(!frame(&mut a).contains(signature));
            a.resize(45, 16);
            assert!(a.doc_dirty);
            assert!(frame(&mut a).contains(signature));
            assert!(a.chrome_summary().menu.is_some());
            a.handle_key(KeyEvent::from(KeyCode::Esc));
            assert!(!a.force_full && a.menu.is_none());
            let restored = frame(&mut a);
            assert!(
                restored.contains(signature)
                    && !restored.contains("\x1b[2J")
                    && !restored.contains(OPEN_APP)
            );
            a.handle_mouse(right);
            a.handle_mouse(mouse(Down(Left), (0, 0)));
            assert!(a.menu.is_none() && !a.force_full && a.panel.is_none());
            a.handle_mouse(right);
            choose(&mut a, "Copy");
            assert!(a.status.starts_with("Copied"));
        }
    }

    #[test]
    fn right_click_freezes_table_and_image_without_selecting_them() {
        let mut a = app();
        a.toggle_view();
        a.apply_semantic_edit(DocEdit::InsertTable {
            after_path: Some("/body/p[1]".into()),
            rows: 2,
            cols: 2,
        })
        .unwrap();
        let table = a.doc.table(1).unwrap();
        let (x, w) = table.cell_span(1, 1);
        let y = table.y_top + table.row_ys[1] + table.row_hs[1] / 2;
        let point = a.vt.doc_to_cell(x + w / 2, y).unwrap();
        let before = a.focus();
        a.handle_mouse(mouse(Down(Right), point));
        assert_eq!(a.focus(), before);
        choose(&mut a, "Table actions");
        assert!(matches!(a.focus(), Focus::Cell { row: 1, col: 1, .. }));
        assert_eq!(a.prompt, Some(Prompt::TableAction));
        let mut a = app();
        a.toggle_view();
        a.apply_semantic_edit(DocEdit::InsertImage {
            after_path: Some("/body/p[1]".into()),
            image_bytes: bitefoundry_media::encode_png_rgba_fast(&[255; 16], 2, 2).unwrap(),
            extension: "png".into(),
            width_emu: Some(600000),
            height_emu: Some(400000),
            alt_name: None,
        })
        .unwrap();
        let p = a.doc.para(1).unwrap();
        let (x, y, w, h) = p.images[0].rect;
        let point =
            a.vt.doc_to_cell(p.x_left + x + w / 2, p.y_top + y + h / 2)
                .unwrap();
        a.handle_mouse(mouse(Down(Right), point));
        assert!(a.image.is_none());
        assert!(matches!(
            a.menu.as_ref().unwrap().target,
            Some(CanvasTarget::Image(_))
        ));
        a.handle_key(KeyEvent::from(KeyCode::Esc));
        assert_eq!(a.doc.para(1).unwrap().images.len(), 1);
    }

    #[test]
    fn sidebar_menu_edits_the_reply_and_unknown_buttons_never_delete() {
        let mut a = app();
        a.paste("thread");
        a.apply_semantic_edit(DocEdit::AddComment {
            start_path: "/body/p[1]".into(),
            start_char: None,
            end_path: None,
            end_char: None,
            text: "question".into(),
        })
        .unwrap();
        let root = a.docx.comments()[0].id.clone();
        a.apply_semantic_edit(DocEdit::ReplyComment {
            parent_id: root,
            text: "response".into(),
        })
        .unwrap();
        let reply = a.threads()[1].id.clone();
        a.set_panel(Some(Panel::Comments));
        a.comment_selected = 0;
        a.chrome();
        let r = a
            .hits
            .find_rect(|h| *h == ChromeHit::DrawerItem(1))
            .unwrap();
        a.handle_mouse(mouse(Down(Right), (r.x, r.y)));
        a.handle_mouse(mouse(MouseEventKind::ScrollDown, (5, 5)));
        assert_eq!(a.comment_selected, 0);
        choose(&mut a, "Edit comment");
        assert!(matches!(&a.prompt,Some(Prompt::EditComment{id,..}) if *id==reply));
        a.paste(" updated");
        a.handle_key(KeyEvent::from(KeyCode::Enter));
        assert_eq!(a.threads()[1].text, "response updated");
        a.build_chrome();
        let r = a
            .hits
            .find_rect(|h| *h == ChromeHit::DrawerAction("Edit".into()))
            .unwrap();
        a.handle_mouse(mouse(Down(Left), (r.x, r.y)));
        assert!(matches!(&a.prompt,Some(Prompt::EditComment{id,..}) if *id==reply));
        a.handle_key(KeyEvent::from(KeyCode::Esc));
        a.comment_action("[unknown]");
        assert_eq!(a.docx.comments().len(), 2);
        a.apply_semantic_edit(DocEdit::AddNote {
            kind: NoteKind::Footnote,
            path: "/body/p[1]".into(),
            at_char: Some(2),
            text: "kept".into(),
        })
        .unwrap();
        a.note_action("[unknown]");
        assert_eq!(a.docx.notes().len(), 1);
    }

    #[test]
    fn chrome_motion_never_rasterizes_or_discards_pending_edits() {
        for protocol in [Kitty, Sixel, ITerm2] {
            let mut a = app();
            a.caps.protocol = protocol;
            frame(&mut a);
            let paints = a.paint_count;
            assert_eq!(a.hits.hit_ref(1, 0).cloned(), Some(ChromeHit::FileMenu));
            assert_eq!(a.hits.hit_ref(2, 0).cloned(), Some(ChromeHit::FileMenu));
            assert!(matches!(
                a.hits.hit_ref(2, 27).cloned(),
                Some(ChromeHit::Status(_))
            ));
            for pos in [(1, 0), (2, 0), (2, 27)] {
                a.handle_mouse(mouse(MouseEventKind::Moved, pos));
                assert_eq!(frame(&mut a).is_empty(), pos == (2, 0));
                assert_eq!(a.paint_count, paints);
            }
            a.paste("한글");
            a.handle_mouse(mouse(MouseEventKind::Moved, (2, 27)));
            assert!(a.needs_frame());
            frame(&mut a);
            assert_eq!(a.paint_count, paints + 1);
            a.set_zoom(150);
            grab(&mut a);
            a.handle_event(Event::FocusLost);
            assert!(!a.scroll_drag.is_dragging() && !a.dragging && a.hover.pos.is_none());
        }
    }

    fn grab(a: &mut CanvasApp) {
        let bar = a.horizontal_bar();
        a.handle_mouse(mouse(Down(Left), (bar.thumb_left, bar.track.y)));
        assert!(a.scroll_drag.is_dragging());
    }

    #[test]
    fn paginated_bar_overlays_last_row_and_cancels_on_geometry_or_shell_changes() {
        let mut a = app();
        let full = a.vt;
        assert!(!a.horizontal_bar().is_scrollable());
        a.set_zoom(100);
        assert!(a.page_view().unwrap().1.max_scroll_x > 0);
        assert_eq!((a.vt.canvas_rows, a.vt.px_h), (22, 352));
        assert!(a.horizontal_bar().is_scrollable());
        a.set_zoom(150);
        let bar = a.horizontal_bar();
        assert_eq!((a.vt.canvas_rows, a.vt.px_h), (22, 352));
        assert_eq!(a.page_view().unwrap().1.vt, a.vt);
        assert_eq!(a.paint().len(), 608 * 352 * 4);
        frame(&mut a);
        let doc = a.pixels().region(RegionId::Doc);
        assert_ne!(
            doc.present_rgba()[doc.base_rgba.len() - 608 * 16 * 4..],
            doc.base_rgba[doc.base_rgba.len() - 608 * 16 * 4..]
        );
        assert!(a.vt.cell_to_canvas(bar.track.x, bar.track.y).is_some());
        assert_eq!(
            a.hits.hit_ref(bar.track.x, bar.track.y).cloned(),
            Some(ChromeHit::HScroll)
        );
        assert_eq!(
            a.hits.hit_ref(79, bar.track.y).cloned(),
            Some(ChromeHit::ScrollCorner)
        );
        a.handle_mouse(mouse(Down(Left), (78, bar.track.y)));
        let moved = a.scroll_x_px;
        assert!(moved > 0 && !a.dragging);
        a.handle_mouse(mouse(MouseEventKind::ScrollLeft, (6, 6)));
        assert!(a.scroll_x_px < moved);
        a.handle_mouse(mouse(MouseEventKind::ScrollRight, (6, 6)));
        assert_eq!(a.scroll_x_px, moved);
        grab(&mut a);
        a.handle_mouse(mouse(Drag(Left), (0, bar.track.y)));
        a.handle_mouse(mouse(Up(Left), (0, bar.track.y)));
        assert_eq!(a.scroll_x_px, 0);
        assert!(!a.scroll_drag.is_dragging());
        grab(&mut a);
        a.set_zoom(125);
        assert!(!a.scroll_drag.is_dragging() && a.needs_frame());
        grab(&mut a);
        a.resize(200, 28);
        assert!(!a.scroll_drag.is_dragging() && !a.horizontal_bar().is_scrollable());
        assert_eq!(a.vt.px_h, full.px_h);
        a.resize(80, 28);
        grab(&mut a);
        a.set_panel(Some(Panel::Notes));
        assert!(!a.scroll_drag.is_dragging());
        a.set_panel(None);
        grab(&mut a);
        a.toggle_view();
        assert!(a.horizontal_bar().is_scrollable() && !a.scroll_drag.is_dragging());
        assert_eq!(a.vt.px_h, full.px_h);
        a.toggle_view();
        grab(&mut a);
        a.handle_key(KeyEvent::from(KeyCode::F(6)));
        assert!(!a.scroll_drag.is_dragging() && a.needs_frame());
    }
}

use table::TableAffordance as Affordance;
#[derive(Clone)]
enum DirectDrag {
    Ruler(ruler::RulerDragState),
    Picture(render::ImageResizeAnchor, render::ResizeHandle),
    Column(usize, usize, Vec<u32>),
    Row(usize, usize, i32),
}

pub fn edge_speed(at: u16, start: u16, end: u16) -> i32 {
    let dist = |a, b| (i32::from(a) - i32::from(b) + 2).clamp(0, 3);
    dist(at, end.saturating_sub(1)) - dist(start, at)
}

impl CanvasApp {
    fn pointer(&self, m: MouseEvent) -> [f64; 2] {
        [
            (m.column as f64 - self.layout.doc.x as f64 + 0.5) * self.vt.cell_w as f64,
            (m.row as f64 - self.layout.doc.y as f64 + 0.5) * self.vt.cell_h as f64,
        ]
    }
    fn object_view(&self) -> CanvasProjection {
        if self.view_mode == ViewMode::Paginated {
            self.projection()
        } else {
            self.vt.text_projection()
        }
    }
    fn image_anchor(&self) -> Option<render::ImageResizeAnchor> {
        let img = self.doc.para(self.active)?.images.get(self.image?)?;
        let find = |o: &&layout::RenderedObjectHit| {
            o.block_idx == self.active && o.drawing_index == Some(img.drawing_index)
        };
        let rect = if let Some((l, _)) = self.page_view() {
            l.pages
                .iter()
                .flat_map(|p| &p.objects)
                .find(find)?
                .rect_doc_px
        } else {
            self.doc.rendered_objects().iter().find(find)?.rect_doc_px
        };
        Some(render::ImageResizeAnchor::new(img, rect))
    }
    fn grids(&self) -> Vec<table::TableGeometry> {
        if let Some((l, _)) = self.page_view() {
            return l.table_geometries(&self.doc.blocks);
        }
        self.doc
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(i, _)| Some(self.doc.table(i)?.geometry(i)))
            .collect()
    }
    fn table_hit(&self, x: i32, y: i32) -> Option<Affordance> {
        let scale = self.projection().scale;
        let tx = (self.vt.cell_w as f64 * 0.55 / scale).ceil() as i32;
        let ty = (self.vt.cell_h as f64 * 0.55 / scale).ceil() as i32;
        self.grids()
            .iter()
            .find_map(|g| g.hit_with_y_tolerance(x, y, tx, ty))
    }
    fn capture(&mut self, drag: DirectDrag, m: MouseEvent) {
        self.direct = Some((drag, self.pointer(m)));
        self.pointer_event = Some(m);
    }
    /// Whether the next key or the mouse release belongs to something begun here: a prompt or
    /// picker, a focused field, control or panel, or a drag. Open side panels alone do not count.
    pub fn has_active_interaction(&self) -> bool {
        self.modal()
            || (self.find_focused && self.find_bar.is_some())
            || self.editing_story.is_some()
            || self.control_focus().is_some()
            || (self.bookmark_focused && self.panel == Some(Panel::Bookmarks))
            || self.ribbon.keytips.is_some()
            || self.format_painter.is_some()
            || self.is_drag_active()
            || self.dragging
            || self.zoom_drag.is_some()
            || self.scroll_drag.is_dragging()
            || self.divider.is_dragging()
    }

    /// A direct manipulation or text drag under way; zoom, divider and scrollbar drags keep every step.
    fn is_drag_active(&self) -> bool {
        self.direct.is_some()
            || matches!(self.pointer_event, Some(m) if matches!(m.kind, MouseEventKind::Drag(_)))
    }
    fn start_direct(&mut self, x: i32, y: i32, m: MouseEvent) -> bool {
        if m.modifiers.contains(KeyModifiers::CONTROL) {
            return false;
        }
        let view = self.object_view();
        if let Some(anchor) = self.image_anchor() {
            let (x, y, w, h) = anchor.orig_rect_doc_px;
            let [l, t] = view.screen([x as f64, y as f64]);
            if let Some(handle) = render::image_handle_hit(
                (l, t, w as f64 * view.scale, h as f64 * view.scale),
                self.pointer(m),
                (self.vt.cell_w.into(), self.vt.cell_h.into()),
            ) {
                self.capture(DirectDrag::Picture(anchor, handle), m);
                return true;
            }
        }
        use Affordance::*;
        let Some(hit) = self.table_hit(x, y) else {
            return false;
        };
        if matches!(hit, SelectCol { .. } | AddCol { .. } | SelectTable { .. })
            && self.glyph_at(x, y).is_some()
        {
            return false;
        }
        let (block, row, col, cmd) = match hit {
            ColBorder {
                block_idx: b,
                grid_col: g,
                ..
            } => {
                let widths = self.widths(b);
                self.capture(DirectDrag::Column(b, g, widths), m);
                return true;
            }
            AddCol {
                block_idx: b,
                insert_before_col,
                ..
            } => {
                let table_path = self.table_path(b);
                self.review_edit(
                    DocEdit::TableAddCol {
                        table_path,
                        at_col: insert_before_col,
                    },
                    "Column added".into(),
                    "Column",
                );
                return true;
            }
            AddRow {
                block_idx: b,
                after_row,
            } => {
                let table_path = self.table_path(b);
                let at_row = Some(after_row.map_or(1, |r| r + 2))
                    .filter(|i| *i <= self.doc.table(b).unwrap().rows.len());
                self.review_edit(
                    DocEdit::TableAddRow {
                        table_path,
                        at_row,
                        cells: vec![],
                    },
                    "Row added".into(),
                    "Row",
                );
                return true;
            }
            SelectTable { block_idx: b } => (b, 0, 0, Cmd::SelectTable),
            SelectRow {
                block_idx: b,
                orig_row: r,
            } => (b, r, 0, Cmd::SelectRow),
            SelectCol {
                block_idx: b,
                grid_col: g,
            } => (
                b,
                0,
                self.doc
                    .table(b)
                    .unwrap()
                    .footprints
                    .iter()
                    .find(|f| f.col_start <= g && g < f.col_start + f.col_span)
                    .map_or(0, |f| f.physical_col),
                Cmd::SelectColumn,
            ),
            RowBorder {
                block_idx: b,
                orig_row: r,
                y_px,
            } => {
                if let Some(table) = self.doc.table(b) {
                    if let Some(&height) = table.row_hs.get(r) {
                        // A short row's text above or below can occupy the same terminal cell.
                        let half = self.vt.cell_h as f64 / (2. * view.scale);
                        let near_above = (f64::from(y_px) - f64::from(height) * 0.5 - f64::from(y))
                            .abs()
                            <= half;
                        let near_below = table
                            .row_hs
                            .get(r + 1..)
                            .and_then(|rest| rest.iter().copied().find(|&h| h > 0))
                            .is_some_and(|next_h| {
                                (f64::from(y_px) + f64::from(next_h) * 0.5 - f64::from(y)).abs()
                                    <= half
                            });
                        if self.format_painter.is_some() || near_above || near_below {
                            return false;
                        }
                        self.capture(DirectDrag::Row(b, r, height), m);
                    }
                }
                return true;
            }
        };
        self.set_focus(Focus::Cell {
            block,
            row,
            col,
            para: 0,
        });
        self.dispatch_command(cmd);
        true
    }
    fn widths(&self, b: usize) -> Vec<u32> {
        let t = self.doc.table(b).unwrap();
        if t.grid_cols_dxa.len() == t.col_ws.len() {
            t.grid_cols_dxa.clone()
        } else {
            t.col_ws
                .iter()
                .map(|&w| (w.max(1) as u32).saturating_mul(15))
                .collect()
        }
    }
    fn table_path(&self, b: usize) -> String {
        let p = self.live_path(Focus::Cell {
            block: b,
            row: 0,
            col: 0,
            para: 0,
        });
        p.split("/tr[").next().unwrap().into()
    }
    fn finish_direct(&mut self, m: MouseEvent) {
        use ruler::RulerCommit::*;
        let (drag, start) = self.direct.take().unwrap();
        let end = self.pointer(m);
        let view = self.projection();
        let delta = [end[0] - start[0], end[1] - start[1]];
        self.pointer_event = None;
        if start == end {
            if matches!(drag, DirectDrag::Row(..)) {
                if let Some((x, y)) = self.cell_point(m.column, m.row) {
                    self.point_at(x, y, true);
                }
            }
            return;
        }
        match drag {
            DirectDrag::Ruler(r) => {
                let (_, edit) = r.preview(
                    &view,
                    end[0],
                    m.modifiers.contains(KeyModifiers::ALT),
                    m.row >= self.layout.ruler.bottom(),
                );
                match edit {
                    Margins {
                        left_twips,
                        right_twips,
                    } => {
                        let edit = DocEdit::SetPageSetup {
                            section_index: Some(self.section()),
                            width_twips: None,
                            height_twips: None,
                            landscape: None,
                            margin_top_twips: None,
                            margin_bottom_twips: None,
                            margin_right_twips: Some(right_twips),
                            margin_left_twips: Some(left_twips),
                            margin_gutter_twips: None,
                            margin_header_twips: None,
                            margin_footer_twips: None,
                            different_first_page: None,
                            page_num_fmt: PropChange::Keep,
                            page_num_start: PropChange::Keep,
                        };
                        self.review_edit(edit, "Margins changed".into(), "Page");
                    }
                    Indent(i) => self.paragraph_props(Some(i), None, false),
                    Tabs(t) => self.set_tabs(t),
                    OpenPageSetup => self.dispatch_command(Cmd::PageSetup),
                }
            }
            DirectDrag::Picture(a, h) => self.resize_image(render::compute_resized_emu(
                &a,
                h,
                delta,
                view.scale,
                self.lock_aspect && !m.modifiers.contains(KeyModifiers::SHIFT),
            )),
            DirectDrag::Row(b, r, h) => {
                if delta[1] != 0. {
                    self.table_batch(vec![DocEdit::SetTableRowProps {
                        table_path: self.table_path(b),
                        row: r + 1,
                        height: Some(PropChange::Set(table::resized_row(
                            f64::from(h),
                            delta[1] / view.scale,
                        ))),
                        cant_split: None,
                        tbl_header: None,
                    }]);
                }
            }
            DirectDrag::Column(b, g, w) => {
                self.column_widths(b, table::resized_columns(&w, g, delta[0] / view.scale))
            }
        }
    }
    fn set_tabs(&mut self, tabs: Vec<TabStop>) {
        self.paragraph_props(None, Some(tabs), false);
    }
    fn paragraph_props(
        &mut self,
        indent: Option<bitefoundry_docx::ParagraphIndent>,
        tabs: Option<Vec<TabStop>>,
        flow: bool,
    ) {
        let edit = DocEdit::SetParagraphProps {
            path: self.live_path(self.focus()),
            align: None,
            spacing: None,
            indent,
            page_break_before: None,
            keep_next: flow.then(|| !self.para().is_some_and(|p| p.flow.keep_next)),
            keep_lines: None,
            widow_control: None,
            tabs: tabs.map_or(PropChange::Keep, PropChange::Set),
            borders: PropChange::Keep,
            shading: PropChange::Keep,
        };
        self.review_edit(edit, "Paragraph updated".into(), "Paragraph");
    }
    fn column_widths(&mut self, b: usize, widths: Vec<u32>) {
        self.review_edit(
            DocEdit::SetTableLayout {
                table_path: self.table_path(b),
                width: Some(bitefoundry_docx::TableWidth::Dxa(
                    widths.iter().copied().fold(0, u32::saturating_add),
                )),
                col_widths_dxa: Some(widths),
            },
            "Column widths changed".into(),
            "Table",
        );
    }
    fn direct_overlay(&mut self) {
        let view = self.object_view();
        let ruler_view = self.projection();
        let grids = if self.gridlines || self.table_hover.is_some() || self.cells.is_some() {
            self.grids()
        } else {
            vec![]
        };
        let pointer = self.pointer_event.map(|m| (m, self.pointer(m)));
        let selected = self
            .cells
            .and_then(|_| self.doc.table(self.active))
            .map(|t| {
                self.cells()
                    .into_iter()
                    .map(|(r, c)| t.footprint(r, c))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut overlay = render::DirectOverlay {
            rgba: self.pixels.region_mut(RegionId::Doc).overlay_bytes(),
            fonts: &mut self.doc.fonts,
            swash: &mut self.ui_swash,
            view,
        };
        for grid in grids {
            use Affordance::*;
            let hover = self.table_hover.filter(|v| match v {
                AddCol { block_idx, .. }
                | AddRow { block_idx, .. }
                | ColBorder { block_idx, .. }
                | RowBorder { block_idx, .. }
                | SelectTable { block_idx }
                | SelectRow { block_idx, .. }
                | SelectCol { block_idx, .. } => *block_idx == grid.block_idx,
            });
            overlay.table(&grid, hover, self.gridlines);
            if grid.block_idx == self.active {
                for f in &selected {
                    for &(row, top, bottom) in &grid.rows {
                        if (f.row_start..f.row_start + f.row_span).contains(&row) {
                            overlay.selection(
                                grid.edges[f.col_start],
                                top,
                                grid.edges[f.col_start + f.col_span],
                                bottom,
                            );
                        }
                    }
                }
            }
        }
        if let (Some((drag, start)), Some((m, [x, y]))) = (&self.direct, pointer) {
            match drag {
                DirectDrag::Ruler(r) => overlay.guide(
                    true,
                    r.preview(
                        &ruler_view,
                        x,
                        m.modifiers.contains(KeyModifiers::ALT),
                        m.row >= self.layout.ruler.bottom(),
                    )
                    .0,
                ),
                DirectDrag::Column(..) => overlay.guide(true, x),
                DirectDrag::Row(..) => overlay.guide(false, y),
                DirectDrag::Picture(a, h) => {
                    let size = render::compute_resized_emu(
                        a,
                        *h,
                        [x - start[0], y - start[1]],
                        view.scale,
                        self.lock_aspect && !m.modifiers.contains(KeyModifiers::SHIFT),
                    );
                    overlay.image(a.preview_rect(*h, size), Some(size));
                }
            }
        }
    }
    pub fn edge_tick(&mut self) -> bool {
        let Some(m) = self
            .pointer_event
            .filter(|_| self.dragging || self.direct.is_some())
        else {
            return false;
        };
        let d = self.layout.doc;
        let old = (self.scroll_x_px, self.vt.scroll_y_px);
        self.scroll_x_px += edge_speed(m.column, d.x, d.right()) * self.vt.cell_w as i32;
        if !matches!(self.direct, Some((DirectDrag::Ruler(_), _))) {
            self.vt.scroll_y_px += edge_speed(m.row, d.y, d.bottom()) * self.vt.cell_h as i32;
        }
        self.clamp_scroll();
        if old == (self.scroll_x_px, self.vt.scroll_y_px) {
            return false;
        }
        if self.dragging {
            self.drag_text(m);
        }
        self.doc_dirty = true;
        true
    }
    fn drag_text(&mut self, m: MouseEvent) {
        if std::mem::take(&mut self.strip_drag) {
            self.table_command(Cmd::SelectCell);
        }
        let d = self.layout.doc;
        let col = m.column.clamp(d.x, d.right() - 1);
        let row = m.row.clamp(d.y, d.bottom() - 1);
        if let Some((x, y)) = self.cell_point(col, row) {
            self.clicks.reset();
            self.point_at(x, y, false);
        }
    }
}

/// The cursor and the selection, to put them back where they were.
struct HeldCursor {
    focus: Focus,
    caret: usize,
    /// Where the selection in the focused paragraph started.
    anchor: Option<usize>,
    doc_anchor: Option<(usize, usize)>,
    cells: Option<CellRange>,
}

impl HeldCursor {
    /// How many blocks and table rows further down the selection is, from the texts of the
    /// blocks before and after a reload; `None` when it did not stay in one piece.
    fn moved(&self, was: &[BlockText], now: &[BlockText]) -> Option<(isize, isize)> {
        let at = self.focus.block();
        let from = self.doc_anchor.map_or(at, |(block, _)| block);
        let by = moved_together(&align(was, now, block_cost).1, from, at)?;
        let Focus::Cell { row, .. } = self.focus else {
            return Some((by, 0));
        };
        let (from, to) = self.cells.map_or((row, row), |c| (c.from.0, c.to.0));
        let rows = &now[at.checked_add_signed(by)?].rows;
        let rows = align(&was[at].rows, rows, row_cost).1;
        Some((by, moved_together(&rows, from, to)?))
    }
}

/// The text of each cell of a table row.
type RowText = Vec<String>;

/// What tells a block from the others: its paragraph style, and the text of its rows. A
/// paragraph is one row of one cell.
#[derive(PartialEq, Eq, Hash)]
struct BlockText {
    table: bool,
    style: Option<String>,
    rows: Vec<RowText>,
}

fn block_texts(doc: &CanvasDoc) -> Vec<BlockText> {
    let cell = |c: &table::TableCellBlock| {
        let paras: Vec<String> = c.paras.iter().map(|p| p.text()).collect();
        paras.join("\n")
    };
    let row = |r: &table::TableRowBlock| r.cells.iter().map(cell).collect::<RowText>();
    let texts = doc.blocks.iter().map(|block| match block {
        CanvasBlock::Paragraph(p) => BlockText {
            table: false,
            // The style of a paragraph that names none.
            style: p.style_id.clone().filter(|style| style != "Normal"),
            rows: vec![vec![p.text()]],
        },
        CanvasBlock::Table(t) => BlockText {
            table: true,
            style: None,
            rows: t.rows.iter().map(row).collect(),
        },
    });
    texts.collect()
}

/// What it costs that a block or a table row changed, and that one came or went: two changes in
/// place cost less than one that went and one that came.
const CHANGED: u64 = 1_000_000_000_000;
const CAME_OR_WENT: u64 = 1_010_000_000_000;

/// What it costs that `a` became `b`, and whether it is still the same one.
type Cost<T> = fn(&T, &T) -> (u64, bool);

/// A row stays the same one while a cell of it reads the same. One with letters names the row, and
/// counts as three with only numbers. Between rows that count alike a word names it more than a
/// single letter does, and then the first such column does. A blank cell tells nothing.
fn row_cost(a: &RowText, b: &RowText) -> (u64, bool) {
    if a == b {
        return (0, true);
    }
    let same = |(a, b): &(&String, &String)| a == b && !a.trim().is_empty();
    let Some(first) = a.iter().zip(b).position(|cells| same(&cells)) else {
        return (CHANGED, false);
    };
    // None, one, or a word of them.
    let letters = |cell: &String| cell.chars().filter(|c| c.is_alphabetic()).take(2).count() as u64;
    let cells = a.iter().zip(b).filter(same).map(|(cell, _)| letters(cell));
    let (points, letters) = cells.fold((0, 0), |(points, letters), n| {
        (points + if n > 0 { 3 } else { 1 }, letters + n)
    });
    let of = a.len().max(b.len()) as u64;
    let first = (of - first as u64).min(999);
    let alike = 300_000_000_000 * points / of + 100_000 * letters + 100 * first;
    (CHANGED - alike, true)
}

/// A paragraph stays the same one while its text does, also in another style. Any two tables may
/// be the same one, the likelier the less their rows changed.
fn block_cost(a: &BlockText, b: &BlockText) -> (u64, bool) {
    if a == b {
        (0, true)
    } else if a.table && b.table {
        let rows = (a.rows.len() + b.rows.len()) as u64;
        (align(&a.rows, &b.rows, row_cost).0 / (2 * rows), true)
    } else if a.table || b.table {
        (2 * CAME_OR_WENT, false)
    } else {
        (CHANGED, a.rows == b.rows)
    }
}

/// The items that `a` and `b` each have once, as many as kept their order. One with other text
/// between it and those next to it is left out: another item may only have taken its text.
fn anchors<T: Eq + Hash>(a: &[T], b: &[T]) -> Vec<(usize, usize)> {
    // How often each item is in `a` and in `b`, and where in `b`.
    let mut seen: HashMap<&T, (usize, usize, usize)> = HashMap::new();
    for item in a {
        seen.entry(item).or_default().0 += 1;
    }
    for (at, item) in b.iter().enumerate() {
        let known = seen.entry(item).or_default();
        (known.1, known.2) = (known.1 + 1, at);
    }
    let once = a.iter().enumerate().map(|(i, item)| (i, seen[item]));
    let once = once.filter(|(_, (mine, theirs, _))| (*mine, *theirs) == (1, 1));
    let once: Vec<(usize, usize)> = once.map(|(i, (.., at))| (i, at)).collect();
    let (mut ends, mut before) = (Vec::<usize>::new(), Vec::new());
    for (i, &(_, at)) in once.iter().enumerate() {
        let len = ends.partition_point(|&end| once[end].1 < at);
        before.push(len.checked_sub(1).map(|shorter| ends[shorter]));
        match ends.get_mut(len) {
            Some(end) => *end = i,
            None => ends.push(i),
        }
    }
    let run = std::iter::successors(ends.last().copied(), |&i| before[i]);
    let mut run: Vec<(usize, usize)> = run.map(|i| once[i]).collect();
    run.reverse();
    let alike = |x: usize, y: usize| a[run[x].0..run[y].0] == b[run[x].1..run[y].1];
    let kept = (0..run.len())
        .filter(|&n| (n > 0 && alike(n - 1, n)) || (n + 1 < run.len() && alike(n, n + 1)));
    kept.map(|n| run[n]).collect()
}

/// The cheapest way from `old` to `new`: its cost, and where each item of `old` is in `new`.
/// Of ways that cost the same, the one that changes items in place. As many items on both sides
/// were all changed in place.
fn align<T: Eq + Hash>(old: &[T], new: &[T], cost: Cost<T>) -> (u64, Vec<Option<usize>>) {
    let same = |(a, b): &(&T, &T)| a == b;
    let head = old.iter().zip(new).take_while(same).count();
    let ends = old[head..].iter().rev().zip(new[head..].iter().rev());
    let tail = ends.take_while(same).count();
    let (a, b) = (&old[head..old.len() - tail], &new[head..new.len() - tail]);
    let mut to: Vec<_> = (0..head).map(Some).collect();
    let mut total = (a.len() + b.len()) as u64 * CAME_OR_WENT;
    if a.len() == b.len() {
        let costs = a.iter().zip(b).map(|(a, b)| cost(a, b));
        let (costs, same): (Vec<u64>, Vec<bool>) = costs.unzip();
        total = costs.iter().sum();
        to.extend((head..).zip(same).map(|(at, same)| same.then_some(at)));
    } else if a.len() * b.len() > 250_000 {
        // Too many to compare each with each: only those between the ones that stayed. With none
        // of these, everything was rewritten.
        let run = anchors(a, b);
        if !run.is_empty() {
            total = 0;
            let (mut i, mut j) = (0, 0);
            for (next, at) in run.into_iter().chain([(a.len(), b.len())]) {
                let (cost, between) = align(&a[i..next], &b[j..at], cost);
                total += cost;
                to.extend(between.into_iter().map(|to| Some(head + j + to?)));
                to.extend((next < a.len()).then_some(Some(head + at)));
                (i, j) = (next + 1, at + 1);
            }
        }
    } else {
        let width = b.len() + 1;
        // The least cost of what is left from each item of `a` and of `b` on.
        let mut left = vec![0; (a.len() + 1) * width];
        for at in (0..left.len() - 1).rev() {
            let (i, j) = (at / width, at % width);
            let went = (i < a.len()).then(|| left[at + width] + CAME_OR_WENT);
            let came = (j < b.len()).then(|| left[at + 1] + CAME_OR_WENT);
            let both = went.and(came);
            let stayed = both.map(|_| left[at + width + 1] + cost(&a[i], &b[j]).0);
            left[at] = [went, came, stayed].into_iter().flatten().min().unwrap();
        }
        total = left[0];
        let (mut i, mut j) = (0, 0);
        while i < a.len() && j < b.len() {
            let at = i * width + j;
            let (changed, is_same) = cost(&a[i], &b[j]);
            if left[at] == left[at + width + 1] + changed {
                to.push(is_same.then_some(head + j));
                (i, j) = (i + 1, j + 1);
            } else if left[at] == left[at + width] + CAME_OR_WENT {
                to.push(None);
                i += 1;
            } else {
                j += 1;
            }
        }
    }
    to.resize(head + a.len(), None);
    to.extend((new.len() - tail..new.len()).map(Some));
    (total, to)
}

/// How far the items from `a` to `b` moved, when that is the same for all.
fn moved_together(places: &[Option<usize>], a: usize, b: usize) -> Option<isize> {
    let by = |i: usize| Some((*places.get(i)?)? as isize - i as isize);
    let first = by(a)?;
    let mut all = a.min(b)..=a.max(b);
    all.all(|i| by(i) == Some(first)).then_some(first)
}

/// `at` in the block `by.0` blocks further down, in a table `by.1` rows further down.
fn moved_by(mut at: Focus, by: (isize, isize)) -> Option<Focus> {
    if let Focus::Cell { row, .. } = &mut at {
        *row = row.checked_add_signed(by.1)?;
    }
    let (Focus::Paragraph(block) | Focus::Cell { block, .. } | Focus::Image { block, .. }) =
        &mut at;
    *block = block.checked_add_signed(by.0)?;
    Some(at)
}

type CellPos = (usize, usize);
#[derive(Clone, Copy, PartialEq)]
struct CellRange {
    first_para: usize,
    last_para: usize,
    from: CellPos,
    to: CellPos,
    rect: bool,
    start: usize,
    end: usize,
}

impl CanvasApp {
    // Cell commands expand an endpoint rectangle. Text copy/cut follows reading order.
    fn command_cells(&self) -> Vec<CellPos> {
        match (self.doc.table(self.active), self.cells) {
            (Some(t), Some(s)) => t.selection_masters(s.from, s.to),
            _ => self.cells(),
        }
    }
    fn cells(&self) -> Vec<CellPos> {
        let Some(t) = self.doc.table(self.active) else {
            return vec![];
        };
        let Some(sel) = self.cells else {
            return self
                .para()
                .map(|_| (self.cell.0, self.cell.1))
                .into_iter()
                .collect();
        };
        if sel.rect {
            return t.selection_masters(sel.from, sel.to);
        }
        let range = sel.from.min(sel.to)..=sel.from.max(sel.to);
        t.footprints
            .iter()
            .map(|f| (f.physical_row, f.physical_col))
            .filter(|p| range.contains(p))
            .collect()
    }
    fn selected_cell_text(&self) -> Vec<(Focus, usize, usize)> {
        let Some(table) = self.doc.table(self.active) else {
            return vec![];
        };
        let mut ranges = vec![];
        for (row, col) in self.cells() {
            let Some(cell) = table.rows.get(row).and_then(|r| r.cells.get(col)) else {
                continue;
            };
            for (para, p) in cell.paras.iter().enumerate() {
                let at = Focus::Cell {
                    block: self.active,
                    row,
                    col,
                    para,
                };
                let (mut a, mut b) = (0, p.text().len());
                if let Some(s) = self.cells.filter(|s| !s.rect) {
                    let lo = (s.from, s.first_para, s.start);
                    let hi = (s.to, s.last_para, s.end);
                    let (lo, hi) = (lo.min(hi), lo.max(hi));
                    let key = ((row, col), para);
                    if key < (lo.0, lo.1) || key > (hi.0, hi.1) {
                        continue;
                    }
                    if key == (lo.0, lo.1) {
                        a = lo.2;
                    }
                    if key == (hi.0, hi.1) {
                        b = hi.2;
                    }
                }
                ranges.push(Self::text_slice(at, p, a, b));
            }
        }
        ranges
    }
    fn cell_clip(&self) -> RichClip {
        let mut clip = RichClip::default();
        let mut prev = None;
        for (at, a, b) in self.selected_cell_text() {
            let Focus::Cell { row, col, .. } = at else {
                continue;
            };
            if prev.is_none_or(|(r, _)| r != row) {
                clip.paras.push(vec![]);
            }
            let line = clip.paras.last_mut().unwrap();
            if !line.is_empty() || prev.is_some_and(|(r, _)| r == row) {
                line.push(StyledRunInput {
                    text: if prev == Some((row, col)) { "\n" } else { "\t" }.into(),
                    ..Default::default()
                });
            }
            prev = Some((row, col));
            line.extend(self.doc.para_at(at).unwrap().runs_in(a, b));
        }
        clip
    }
    fn paste_grid(&mut self, clip: &RichClip) -> bool {
        let Focus::Cell {
            block, row, col, ..
        } = self.focus()
        else {
            return false;
        };
        if !clip.is_grid() {
            return false;
        }
        let mut edits = vec![];
        for (r, line) in clip.grid().into_iter().enumerate() {
            for (c, runs) in line.into_iter().enumerate() {
                let pos = Focus::Cell {
                    block,
                    row: row + r,
                    col: col + c,
                    para: 0,
                };
                if self.doc.para_at(pos).is_none() {
                    self.status = "Paste needs more cells".into();
                    return true;
                }
                edits.push(authoring::set_runs(self.live_path(pos), runs));
            }
        }
        self.table_batch(edits);
        true
    }
    fn cell_drag(&mut self, focus: Focus, end: usize) -> bool {
        let Focus::Cell {
            block, row, col, ..
        } = focus
        else {
            return false;
        };
        if block != self.active
            || ((row, col) == (self.cell.0, self.cell.1) && self.cells.is_none())
        {
            return false;
        }
        let sel = self.cells.get_or_insert(CellRange {
            from: (self.cell.0, self.cell.1),
            to: (row, col),
            rect: false,
            first_para: self.cell.2,
            last_para: 0,
            start: self.anchor_here().1,
            end,
        });
        sel.to = (row, col);
        sel.end = end;
        if let Focus::Cell { para, .. } = focus {
            sel.last_para = para;
        }
        self.status = format!("{} cells selected", self.cells().len());
        true
    }
    fn table_batch(&mut self, edits: Vec<DocEdit>) {
        self.status = match self.apply_edits_with_options(&edits, self.edit_options()) {
            Ok(_) => "Table updated".into(),
            Err(e) => format!("Table not changed: {e}"),
        };
    }
    fn expand_cells(&self, edit: DocEdit) -> Vec<DocEdit> {
        if !matches!(edit, DocEdit::TableStyleCell { .. }) || self.cells.is_none() {
            return vec![edit];
        }
        self.command_cells()
            .into_iter()
            .map(|(row, col)| {
                let mut edit = edit.clone();
                if let DocEdit::TableStyleCell { cell_path, .. } = &mut edit {
                    let path = self.live_path(Focus::Cell {
                        block: self.active,
                        row,
                        col,
                        para: 0,
                    });
                    *cell_path = path.rsplit_once("/p[").unwrap().0.into();
                }
                edit
            })
            .collect()
    }
    fn table_command(&mut self, cmd: Cmd) {
        use Cmd::*;
        let Focus::Cell {
            block: b,
            row: r,
            col: c,
            ..
        } = self.focus()
        else {
            self.status = "Select a table cell".into();
            return;
        };
        let t = self.doc.table(b).unwrap();
        let f = t.footprint(r, c);
        let n = t.col_ws.len();
        let rows = t.rows.len();
        let table_path = self.table_path(b);
        let selected = self.command_cells();
        let feet = selected
            .iter()
            .map(|&(r, c)| t.footprint(r, c))
            .collect::<Vec<_>>();
        let left = feet
            .iter()
            .map(|f| f.col_start)
            .min()
            .unwrap_or(f.col_start);
        let right = feet
            .iter()
            .map(|f| f.col_start + f.col_span)
            .max()
            .unwrap_or(left + 1);
        let start = feet.iter().map(|f| f.row_start).min().unwrap_or(r);
        let end = feet
            .iter()
            .map(|f| f.row_start + f.row_span)
            .max()
            .unwrap_or(r + 1);
        let edit = match cmd {
            SelectCell | SelectRow | SelectColumn | SelectTable => {
                let all_rows = matches!(cmd, SelectTable | SelectColumn);
                let all_cols = matches!(cmd, SelectTable | SelectRow);
                let corner = |last: bool| {
                    let row = if all_rows {
                        if last {
                            rows - 1
                        } else {
                            0
                        }
                    } else {
                        r
                    };
                    let col = if all_cols {
                        if last {
                            t.rows[row].cells.len().saturating_sub(1)
                        } else {
                            0
                        }
                    } else {
                        t.footprints
                            .iter()
                            .find(|p| {
                                p.row_start == row
                                    && p.col_start <= f.col_start
                                    && p.col_start + p.col_span > f.col_start
                            })
                            .map_or(0, |p| p.physical_col)
                    };
                    if t.rows[row].cells.is_empty() {
                        return (r, c);
                    }
                    t.master(row, col)
                };
                self.cells = Some(CellRange {
                    from: corner(false),
                    to: corner(true),
                    rect: true,
                    first_para: 0,
                    last_para: 0,
                    start: 0,
                    end: 0,
                });
                self.status = format!("{} cells selected", self.cells().len());
                return;
            }
            RowAbove | RowBelow => DocEdit::TableAddRow {
                table_path,
                at_row: if cmd == RowAbove {
                    Some(start + 1)
                } else {
                    (end < rows).then_some(end + 1)
                },
                cells: vec![],
            },
            ColumnLeft | ColumnRight => {
                let boundary = if cmd == ColumnLeft { left } else { right };
                DocEdit::TableAddCol {
                    table_path,
                    at_col: (boundary < n).then_some(boundary + 1),
                }
            }
            DeleteColumn if right - left < n || (self.cells.is_none() && n > 1) => {
                let right = if self.cells.is_none() {
                    left + 1
                } else {
                    right
                };
                return self.table_batch(
                    (left..right)
                        .rev()
                        .map(|g| DocEdit::TableDeleteCol {
                            table_path: table_path.clone(),
                            col: g + 1,
                        })
                        .collect(),
                );
            }
            DeleteRow if end - start < rows => {
                return self.table_batch(
                    (start..end)
                        .rev()
                        .map(|g| DocEdit::TableDeleteRow {
                            table_path: table_path.clone(),
                            row: g + 1,
                        })
                        .collect(),
                )
            }
            DeleteTable | DeleteColumn | DeleteRow => DocEdit::DeleteTable { path: table_path },
            MergeCells if selected.len() > 1 => DocEdit::TableMergeCells {
                table_path,
                start_row: start + 1,
                start_col: left + 1,
                end_row: end,
                end_col: right,
            },
            MergeCells | SplitCells | CellAlign | CellFill => {
                return self.cell_action(
                    match cmd {
                        MergeCells => 'm',
                        SplitCells => 'p',
                        CellAlign => 'v',
                        _ => 'h',
                    },
                    b,
                    r,
                    c,
                )
            }
            DistributeColumns if n > 0 => {
                return self.column_widths(
                    b,
                    vec![self.widths(b).iter().copied().fold(0, u32::saturating_add) / n as u32; n],
                )
            }
            DistributeRows => {
                let h = t.row_hs.iter().sum::<i32>() as f64 / rows as f64;
                return self.table_batch(
                    (1..=rows)
                        .map(|row| DocEdit::SetTableRowProps {
                            table_path: table_path.clone(),
                            row,
                            height: Some(PropChange::Set(table::resized_row(h, 0.))),
                            cant_split: None,
                            tbl_header: None,
                        })
                        .collect(),
                );
            }
            AutoFitWindow => DocEdit::SetTableLayout {
                table_path,
                width: Some(bitefoundry_docx::TableWidth::Pct(5000)),
                col_widths_dxa: None,
            },
            BorderEraser => DocEdit::TableStyleCell {
                cell_path: format!("{table_path}/tr[{}]/tc[{}]", r + 1, c + 1),
                borders: Some(Default::default()),
                shading: PropChange::Keep,
                v_align: PropChange::Keep,
                margins: None,
                text_direction: None,
                no_wrap: None,
            },
            SortTable | TableToText => {
                if t.has_merged_cells
                    || t.rows.iter().any(|r| {
                        r.cells.len() != n
                            || r.cells.iter().any(|cell| {
                                cell.paras.len() != 1
                                    || !cell.nested_tables.is_empty()
                                    || cell.paras.iter().any(|p| {
                                        !p.images.is_empty()
                                            || p.has_revisions
                                            || !p.bookmarks.is_empty()
                                            || !p.comment_ids.is_empty()
                                    })
                            })
                    })
                {
                    self.status = "Table not changed: select a simple text table".into();
                    return;
                }
                let mut lines = t
                    .rows
                    .iter()
                    .map(|r| r.cells.iter().map(|c| &c.paras[0]).collect::<Vec<_>>())
                    .collect::<Vec<_>>();
                if cmd == SortTable {
                    lines.sort_by_cached_key(|a| a[c].text());
                    let mut edits = vec![];
                    for (row, cells) in lines.into_iter().enumerate() {
                        for (col, p) in cells.into_iter().enumerate() {
                            let pos = Focus::Cell {
                                block: b,
                                row,
                                col,
                                para: 0,
                            };
                            edits.push(authoring::set_runs(self.live_path(pos), p.runs.clone()));
                        }
                    }
                    return self.table_batch(edits);
                }
                let mut edits: Vec<_> = lines
                    .into_iter()
                    .rev()
                    .map(|row| DocEdit::InsertParagraphAfter {
                        after_path: Some(table_path.clone()),
                        runs: vec![StyledRunInput {
                            text: row.iter().map(|p| p.text()).collect::<Vec<_>>().join("\t"),
                            ..Default::default()
                        }],
                        heading_level: None,
                        align: None,
                        style_id: None,
                        list: None,
                    })
                    .collect();
                edits.push(DocEdit::DeleteTable { path: table_path });
                return self.table_batch(edits);
            }
            _ => {
                let mut look = t.format.look.unwrap_or_default();
                match cmd {
                    FirstRow => look.first_row ^= true,
                    LastRow => look.last_row ^= true,
                    FirstColumn => look.first_column ^= true,
                    LastColumn => look.last_column ^= true,
                    BandedRows => look.no_h_band ^= true,
                    BandedColumns => look.no_v_band ^= true,
                    _ => {}
                }
                DocEdit::SetTableProps {
                    table_path,
                    tbl_style: (cmd == TableStyle).then(|| PropChange::Set("TableGrid".into())),
                    tbl_look: Some(look),
                    borders: None,
                    shading: None,
                    align: None,
                    indent_dxa: None,
                    cell_margins: None,
                    layout_fixed: matches!(cmd, FixedWidth | AutoFitContents)
                        .then_some(cmd == FixedWidth),
                }
            }
        };
        let edits = self.expand_cells(edit);
        self.table_batch(edits);
    }
}
