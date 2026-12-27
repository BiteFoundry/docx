//! Interactive shell: switches between the WYSIWYG canvas and the text editor on `F6`.
//! The text editor has review drawers, a searchable `DocViewer` and one-line footer input.

use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Result};
use bitefoundry_docx::{
    tui::{DocHit, DocViewState, DocViewer, RevisionViewMode},
    BodyBlock, DocEdit, DocxDocument, EditOptions, EditOutcome, OpcConfig, ParagraphData,
    ProtectionKind, RevisionKind, StyledRunInput,
};
use bitefoundry_media::{
    detect_graphics_caps, effective_cli_protocol_preference,
    probe_terminal_graphics_caps_cli_with_passthrough, refresh_cell_pixel_size_with_passthrough,
    ImageProtocolPreference, TerminalImageProtocol,
};
use bitefoundry_runtime::{desktop, sanitize_terminal_inline, watch::FileStamp};
use bitefoundry_theme::{builtin_theme, editorial_dark, SemanticStyles};
use bitefoundry_tui_chrome::{
    fill_surface, is_actionable_key, normalize_ime_key, open_resilient_stdout,
    paint_horizontal_divider, paint_vertical_divider, printable_text_char, render_context_menu,
    render_help_modal, render_responsive_keycap_hints, render_section_header, selection_offset,
    truncate_width, ActionDescriptor, ActionRegistry, ContextMenuItem, ContextMenuOutcome,
    ContextMenuState, FrameStyles, HangulComposer, HelpModalConfig, TerminalGuard, TerminalOptions,
};
use bitefoundry_tui_chrome::{terminal::PasteBurstDetector, wrap_plain_text};
use bitefoundry_tui_mouse::{
    divider_hit_rect, horizontal_divider_hit_rect, HitMap, PaneDividerDrag,
};
use ratatui::{
    buffer::Buffer,
    crossterm::event::{
        self, Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    },
    layout::{Constraint, Layout, Rect},
    widgets::StatefulWidget,
    Frame,
};
use unicode_width::UnicodeWidthChar;

use bitefoundry_theme::{ThemePickerOutcome, ThemePickerState};
use canvas::{
    chrome_contract::RibbonCommand as Cmd,
    dialog::{DialogKind as D, DialogOutcome, DialogResult, FormDialog, SignedSaveChoice},
};

const CHANGED: &str = "File changed on disk — F10 reloads · [R] Reload · [K] Keep my edits";

const ACTION_MENU: &[(Cmd, &str)] = &[
    (Cmd::SaveCopy, "Save Copy"),
    (Cmd::ExportMarkdown, "Export Markdown"),
    (Cmd::ExportRtf, "Export RTF"),
    (Cmd::Sanitize, "Sanitize"),
    (Cmd::ExportPdf, "Export PDF"),
    (Cmd::PrintPreview, "Print Preview"),
    (Cmd::Print, "Print range"),
    (Cmd::Properties, "Properties"),
    (Cmd::Protection, "Protection"),
    (Cmd::PageSetup, "Page setup"),
    (Cmd::HeaderFooter, "Header / Footer"),
    (Cmd::Bookmarks, "Bookmarks"),
    (Cmd::Theme, "Theme"),
    (Cmd::Fill, "Fill template"),
    (Cmd::Merge, "Mail merge"),
    (Cmd::ImportMarkdown, "Import Markdown"),
];
use crate::{
    canvas::{
        self,
        layout::runs_from_paragraph,
        picker::{open_confirmation, FilePicker, FilePickerMode},
        CanvasExit, CanvasLaunch,
    },
    index::DocIndex,
    ops,
    studio_collab::{self, DiskTracker, LiveStudio, Studio},
};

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

static ACTIONS: [ActionDescriptor<u8, ()>; 29] = [
    action(&["F9"], "File, export, layout and themes", "Document"),
    action(&["b"], "Bookmarks", "Drawer"),
    action(
        &["Ctrl+O"],
        "Open / search files (click filename or Ctrl+O)",
        "Drawer",
    ),
    action(&["j k", "↑ ↓"], "Previous / next paragraph", "Navigate"),
    action(&["PgUp", "PgDn", "wheel"], "Scroll", "Navigate"),
    action(&["Home g", "End G"], "Top / bottom", "Navigate"),
    action(&["o"], "Outline drawer (press again to close)", "Drawer"),
    action(&["c"], "Comments drawer (press again to close)", "Drawer"),
    action(&["v"], "Revisions drawer (press again to close)", "Drawer"),
    action(
        &["a/r/x/d"],
        "Comment: add / reply / resolve or reopen / delete",
        "Drawer",
    ),
    action(
        &["a/x", "A/X"],
        "Revision: accept / reject one or all",
        "Drawer",
    ),
    action(
        &["↑ ↓", "Enter", "click"],
        "Pick an entry and jump to it",
        "Drawer",
    ),
    action(&["e", "Enter"], "Edit the paragraph (Esc cancels)", "Edit"),
    action(&["Shift+I"], "Inspect notes or comment thread", "View"),
    action(&["Right click"], "Context menu", "View"),
    action(&["Alt+Shift+P"], "Print draft", "View"),
    action(&["i"], "Insert a paragraph after it", "Edit"),
    action(&["d"], "Delete the paragraph", "Edit"),
    action(&["u Ctrl+Z", "Ctrl+Y"], "Undo / redo", "Edit"),
    action(&["t"], "Track changes on / off", "Edit"),
    action(&["F2", "Shift+Space"], "Hangul input while typing", "Edit"),
    action(&["Ctrl+S"], "Save", "Edit"),
    action(&["F10"], "Reload from disk", "Edit"),
    action(&["/"], "Search (Enter jumps, Esc clears)", "Search"),
    action(&["n", "N"], "Next / previous match", "Search"),
    action(
        &["m"],
        "Cycle revisions: all markup / final / original",
        "View",
    ),
    action(&["F6"], "WYSIWYG canvas (pixel terminals)", "View"),
    action(&["?"], "Toggle this help", "View"),
    action(&["q", "Esc"], "Quit", "View"),
];
const KEYMAP: ActionRegistry<u8, ()> = ActionRegistry::new(&ACTIONS);

const HINTS_FULL: &[(&str, &str)] = &[
    ("e", "edit"),
    ("i", "insert"),
    ("Shift+I", "inspect"),
    ("d", "delete"),
    ("^S", "save"),
    ("F10", "reload"),
    ("v", "revisions"),
    ("/", "search"),
    ("F9", "menu"),
    ("?", "help"),
    ("q", "quit"),
];
const HINTS_SHORT: &[(&str, &str)] = &[("?", "help"), ("q", "quit")];
const HINTS_FULL_CANVAS: &[(&str, &str)] = &[
    ("F6", "canvas"),
    ("e", "edit"),
    ("i", "insert"),
    ("Shift+I", "inspect"),
    ("d", "delete"),
    ("^S", "save"),
    ("F10", "reload"),
    ("v", "revisions"),
    ("/", "search"),
    ("F9", "menu"),
    ("?", "help"),
    ("q", "quit"),
];
const HINTS_SHORT_CANVAS: &[(&str, &str)] = &[("F6", "canvas"), ("?", "help"), ("q", "quit")];

const UNTITLED: &str = "untitled";

const DRAWER_WIDTH: u16 = 36;

pub(crate) const OPEN_APP: &str = "Open in Default App";
pub(crate) const PRINT: &str = "Print";

pub(crate) fn open_url(enabled: bool, target: &str) -> String {
    if enabled && !target.starts_with('#') {
        if let Err(err) = desktop::open_external_url(target) {
            return err.to_string();
        }
    }
    format!("Link: {target}")
}

fn open_saved(enabled: bool, path: &Path) -> String {
    if !enabled {
        return format!("{OPEN_APP}: {}", path.display());
    }
    match desktop::open_local_file(path) {
        Ok(()) => format!("Opened {}", path.display()),
        Err(err) => err.to_string(),
    }
}

pub(crate) struct ShellMenu<T> {
    pub state: ContextMenuState,
    // A print fallback opens the same session-owned PDF instead of the document.
    pub target: Option<T>,
}

impl<T> ShellMenu<T> {
    pub fn new(
        target: T,
        title: &str,
        mouse: MouseEvent,
        mut items: Vec<ContextMenuItem>,
        saved: bool,
    ) -> Self {
        items.extend([
            ContextMenuItem::separator(),
            ContextMenuItem::new(OPEN_APP, None).with_enabled(saved),
            ContextMenuItem::new(PRINT, Some("Alt+Shift+P")),
        ]);
        Self {
            state: ContextMenuState::new(
                format!("{title} · Esc closes"),
                (mouse.column, mouse.row),
                items,
            ),
            target: Some(target),
        }
    }

    pub fn open(
        &self,
        enabled: bool,
        saved: Option<&Path>,
        files: &[tempfile::TempPath],
    ) -> Option<String> {
        let path = if self.target.is_some() {
            saved?
        } else {
            files.last()?.as_ref()
        };
        Some(open_saved(enabled, path))
    }

    pub fn mouse(&self, area: Rect, m: MouseEvent) -> ContextMenuOutcome {
        let point = (m.column, m.row).into();
        if matches!(m.kind, MouseEventKind::Down(_)) && !self.state.popup_rect(area).contains(point)
        {
            return ContextMenuOutcome::Closed;
        }
        if m.kind == MouseEventKind::Down(MouseButton::Left) {
            for (rect, i) in self.state.item_hit_rects(area) {
                if rect.contains(point) && self.state.items[i].enabled {
                    return ContextMenuOutcome::Selected(i);
                }
            }
        }
        ContextMenuOutcome::Handled
    }
}

pub(crate) fn output_draft<T>(
    request: ops::DraftOutput,
    doc: &DocxDocument,
    path: Option<&Path>,
    desktop_enabled: bool,
    files: &mut Vec<tempfile::TempPath>,
    menu: &mut Option<ShellMenu<T>>,
) -> Result<String, String> {
    use canvas::chrome_contract::RibbonCommand::{Print, PrintPreview};
    if matches!(request.command, Print | PrintPreview) {
        let status = print_draft(
            (desktop_enabled && request.command == Print).then_some(desktop::print_pdf),
            files,
            menu,
            |file| {
                crate::pdf::export_pdf_range_as(
                    doc,
                    path,
                    file,
                    request.markup,
                    request.pages.as_deref(),
                )
                .map(|_| ())
            },
        );
        if desktop_enabled && request.command == PrintPreview && status.starts_with("Print PDF: ") {
            return Ok(open_saved(true, files.last().unwrap()));
        }
        return Ok(status);
    }
    request
        .write(doc, path, &ops::PathScope::default())
        .map_err(|e| e.to_string())
}

type PrintPdf = fn(&Path) -> Result<(), desktop::DesktopError>;

pub(crate) fn print_draft<T>(
    printer: Option<PrintPdf>,
    files: &mut Vec<tempfile::TempPath>,
    menu: &mut Option<ShellMenu<T>>,
    export: impl FnOnce(&Path) -> Result<()>,
) -> String {
    // Close the handle before the exporter replaces its output, retaining ownership by path.
    let file = match tempfile::Builder::new()
        .prefix("docx-print-")
        .suffix(".pdf")
        .tempfile()
    {
        Ok(file) => file.into_temp_path(),
        Err(err) => return format!("Cannot create print PDF: {err}"),
    };
    if let Err(err) = export(&file) {
        return format!("PDF export failed: {err}");
    }
    let Some(print) = printer else {
        let status = format!("Print PDF: {}", file.display());
        files.push(file);
        return status;
    };
    match print(&file) {
        Ok(()) => {
            if cfg!(windows) {
                files.push(file);
            }
            "Sent PDF to printer".into()
        }
        Err(err @ desktop::DesktopError::NoPrintAssociation(_)) => {
            files.push(file);
            *menu = Some(ShellMenu {
                state: ContextMenuState::new(
                    "Print PDF in viewer",
                    (1, 1),
                    vec![
                        ContextMenuItem::new(OPEN_APP, None),
                        ContextMenuItem::new("Cancel", Some("Esc")),
                    ],
                ),
                target: None,
            });
            err.to_string()
        }
        Err(err) => err.to_string(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Divider {
    Drawer,
    Inspector,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drawer {
    Bookmarks,
    Files,
    Outline,
    Comments,
    Revisions,
}

enum ScrollTarget {
    FirstVisible,
    LastVisible,
}

#[derive(PartialEq, Eq)]
enum PromptKind {
    FileSearch,
    Edit,
    Insert,
    SaveAs,
    Comment,
    Reply(String),
}

#[expect(
    clippy::enum_variant_names,
    reason = "OpenConfirm and ReloadConfirm mirror the Canvas prompts"
)]
enum Confirm {
    OpenConfirm(PathBuf),
    ReloadConfirm,
    OverwriteExternal,
    /// Save As onto another file that exists: `y` replaces it.
    OverwriteSaveAs(PathBuf),
}

/// One-line footer input for editing and saving.
struct Prompt {
    kind: PromptKind,
    text: Vec<char>,
    caret: usize,
}

/// Every paragraph of `blocks` in document order, table cells and nested tables included.
pub(crate) fn paragraphs<'a>(blocks: &'a [BodyBlock], out: &mut Vec<&'a ParagraphData>) {
    for block in blocks {
        match block {
            BodyBlock::Paragraph(p) => out.push(p),
            BodyBlock::Table(table) => {
                for cell in table.rows.iter().flat_map(|row| &row.cells) {
                    paragraphs(&cell.blocks, out);
                }
            }
        }
    }
}

/// `runs` with their text changed to `new`: only the part between the common prefix and suffix
/// is replaced, inside the run that ends there, so every other run keeps its text and
/// formatting. `None` when the text is the same.
fn splice_runs(mut runs: Vec<StyledRunInput>, new: &str) -> Option<Vec<StyledRunInput>> {
    let old: String = runs.iter().map(|r| r.text.as_str()).collect();
    if old == new {
        return None;
    }
    fn same(a: impl Iterator<Item = char>, b: impl Iterator<Item = char>) -> usize {
        let pairs = a.zip(b).take_while(|(x, y)| x == y);
        pairs.map(|(x, _)| x.len_utf8()).sum()
    }
    let prefix = same(old.chars(), new.chars());
    let suffix = same(old[prefix..].chars().rev(), new[prefix..].chars().rev());
    let (cut_end, middle) = (old.len() - suffix, &new[prefix..new.len() - suffix]);
    if runs.is_empty() {
        runs.push(StyledRunInput::default());
    }
    let (mut start, mut placed) = (0, false);
    for run in &mut runs {
        let end = start + run.text.len();
        let here = !placed && prefix <= end;
        placed |= here;
        let cut = prefix.clamp(start, end) - start..cut_end.clamp(start, end) - start;
        run.text.replace_range(cut, if here { middle } else { "" });
        start = end;
    }
    runs.retain(|r| !r.text.is_empty());
    Some(runs)
}

fn edit_options(author: &str, track_all_changes: bool) -> EditOptions {
    EditOptions {
        author: author.to_string(),
        strip_signatures: true,
        force_unprotect: false,
        track_all_changes,
        ..EditOptions::default()
    }
}

/// `doc` with the unsaved canvas edits `pending` applied, for the text editor to continue from.
/// On `Err` nothing changed: the caller keeps `doc` and `pending` and opens the text view
/// read-only.
pub fn materialize_for_text(
    doc: &DocxDocument,
    pending: &[DocEdit],
    author: &str,
    track_all_changes: bool,
) -> Result<DocxDocument, String> {
    let (bytes, _) = doc
        .apply_edits_bytes(pending, &edit_options(author, track_all_changes))
        .map_err(|err| err.to_string())?;
    DocxDocument::from_bytes(bytes, OpcConfig::default()).map_err(|err| err.to_string())
}

pub struct App {
    desktop_enabled: bool,
    print_files: Vec<tempfile::TempPath>,
    menu: Option<ShellMenu<DocHit>>,
    last_area: Rect,
    divider: PaneDividerDrag<Divider>,
    drawer_width: Option<u16>,
    drawer_hit: Rect,
    drawer_area: Rect,
    inspector: Option<DocHit>,
    inspector_hit: Rect,
    inspector_height: u16,
    inspector_scroll: usize,
    name: String,
    doc: DocxDocument,
    pub state: DocViewState,
    pub revision_mode: RevisionViewMode,
    pub drawer: Option<Drawer>,
    file_picker: Option<FilePicker>,
    index: Option<DocIndex>,
    bar_open_hit: Option<Rect>,
    pub(crate) doc_replaced: bool,
    originally_signed: bool,
    /// Selected heading, comment or revision.
    pub selected: usize,
    drawer_offset: usize,
    /// Query being typed after `/`; `None` when not typing.
    pub search_input: Option<String>,
    pub help: bool,
    drawer_hits: HitMap<usize>,
    styles: SemanticStyles,
    pub quit: bool,
    /// F6 can retry pixel detection unless text mode was explicitly requested.
    can_switch_canvas: bool,
    /// Set by `F6`; the shell then hands the document back to the canvas.
    pub switch_to_canvas: bool,
    /// The canvas holds edits that are not saved yet.
    dirty: bool,
    /// `q` was pressed once with unsaved edits; a second `q` quits.
    quit_armed: bool,
    /// Where `Ctrl+S` writes; `None` for an untitled document.
    path: Option<PathBuf>,
    author: String,
    /// The paragraph that `e`, `i` and `d` act on.
    cursor_path: Option<String>,
    scroll_target: Option<ScrollTarget>,
    prompt: Option<Prompt>,
    pub form_dialog: Option<FormDialog>,
    pub theme_picker: Option<ThemePickerState>,
    theme_id: String,
    theme_hits: HitMap<usize>,
    /// The theme picker's card and filter row on the last frame.
    theme_card: Rect,
    theme_filter: Rect,
    confirm: Option<Confirm>,
    hangul_mode: bool,
    composer: HangulComposer,
    /// Result of the last action, shown in the footer until the next key.
    status: Option<String>,
    /// Document bytes before each edit, and the ones undone.
    undo: Vec<Vec<u8>>,
    redo: Vec<Vec<u8>>,
    track_all_changes: bool,
    /// Why this visit cannot edit: the canvas edits could not be applied to the document.
    read_only: Option<String>,
    /// The file as last read or written, carried across `F6` with the canvas view state.
    disk_stamp: Option<FileStamp>,
    external_change: bool,
    disk: DiskTracker,
    /// Where the document was last drawn.
    canvas_area: Rect,
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

impl App {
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
            self.status = Some(status);
            self.drawer_hits.clear();
            return true;
        }
        false
    }

    pub fn open(path: &Path, styles: SemanticStyles) -> Result<Self> {
        let mut app = Self::from_doc(file_name(path), ops::open(path)?, styles, false, false);
        app.apply_view_state(Some(path.to_path_buf()), None);
        Ok(app)
    }

    pub fn from_doc(
        name: String,
        doc: DocxDocument,
        styles: SemanticStyles,
        can_switch_canvas: bool,
        dirty: bool,
    ) -> Self {
        let mut first = Vec::new();
        paragraphs(doc.blocks(), &mut first);
        let cursor_path = first.first().map(|p| p.path.clone());
        Self {
            desktop_enabled: false,
            print_files: Vec::new(),
            menu: None,
            last_area: Rect::ZERO,
            divider: PaneDividerDrag::new(),
            drawer_width: None,
            drawer_hit: Rect::ZERO,
            drawer_area: Rect::ZERO,
            inspector: None,
            inspector_hit: Rect::ZERO,
            inspector_height: 6,
            inspector_scroll: 0,
            path: None,
            author: ops::default_author(),
            cursor_path,
            scroll_target: None,
            prompt: None,
            form_dialog: None,
            theme_picker: None,
            theme_id: "editorial-dark".into(),
            theme_hits: HitMap::default(),
            theme_card: Rect::ZERO,
            theme_filter: Rect::ZERO,
            confirm: None,
            hangul_mode: false,
            composer: HangulComposer::default(),
            status: None,
            undo: Vec::new(),
            redo: Vec::new(),
            track_all_changes: false,
            read_only: None,
            disk_stamp: None,
            external_change: false,
            disk: DiskTracker::default(),
            canvas_area: Rect::ZERO,
            name,
            originally_signed: doc.outline().digitally_signed,
            doc,
            state: DocViewState::new(),
            revision_mode: RevisionViewMode::AllMarkup,
            drawer: None,
            file_picker: None,
            index: None,
            bar_open_hit: None,
            doc_replaced: false,
            selected: 0,
            drawer_offset: 0,
            search_input: None,
            help: false,
            drawer_hits: HitMap::new(),
            styles,
            quit: false,
            can_switch_canvas,
            switch_to_canvas: false,
            dirty,
            quit_armed: false,
        }
    }

    pub fn doc(&self) -> &DocxDocument {
        &self.doc
    }

    /// Continue with the canvas's last known file state, or measure it on first entry.
    pub fn apply_view_state(
        &mut self,
        path: Option<PathBuf>,
        view: Option<&canvas::CanvasViewState>,
    ) {
        self.path = path;
        let carried = view.map(|view| &view.disk);
        self.disk = DiskTracker::carried(carried, self.path.as_deref(), &self.doc, self.dirty);
        if let Some(view) = view {
            if let Some(tokens) = builtin_theme(&view.theme_id) {
                self.theme_id.clone_from(&view.theme_id);
                self.styles = SemanticStyles::new(tokens);
            }
            if let Some(cp) = view.cursor_path.as_deref() {
                self.select_at(cp);
            }
            self.track_all_changes = view.track_all_changes;
            self.hangul_mode = view.hangul_mode;
            self.originally_signed |= view.originally_signed;
            (self.disk_stamp, self.external_change) = (view.disk_stamp, view.external_change);
        } else {
            self.disk_stamp = self.path.as_deref().and_then(FileStamp::capture);
            self.external_change = false;
        }
    }

    fn pixel_notice(&mut self) {
        let set = |name| std::env::var_os(name).is_some_and(|v| !v.is_empty());
        let hint = if set("TMUX") {
            "enable tmux allow-passthrough"
        } else if set("STY") {
            "run outside GNU screen, which passes no pixel graphics"
        } else {
            "try --protocol"
        };
        self.status = Some(format!(
            "No pixel graphics detected. F6 to retry or {hint}."
        ));
    }

    /// Consume an F6 request without rebuilding the text editor on probe failure.
    pub fn retry_canvas(&mut self, probe: impl FnOnce() -> TerminalImageProtocol) -> bool {
        self.switch_to_canvas = false;
        let available = probe().is_pixel();
        if !available {
            self.pixel_notice();
        }
        available
    }

    pub fn cursor_path(&self) -> Option<&str> {
        self.cursor_path.as_deref()
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Text in the footer prompt while one is open.
    pub fn prompt_text(&self) -> Option<String> {
        self.prompt.as_ref().map(|p| p.text.iter().collect())
    }

    /// Turns editing off for this visit and keeps `reason` in the footer.
    pub fn set_read_only(&mut self, reason: &str) {
        self.read_only = Some(format!("Read-only, F6 returns to canvas: {reason}"));
    }

    /// Edits are recorded as tracked changes: toggled with `t`, or enforced by the document.
    pub fn effective_track_changes(&self) -> bool {
        self.track_all_changes || self.track_enforced()
    }

    fn track_enforced(&self) -> bool {
        let p = self.doc.protection();
        p.is_some_and(|p| p.enforced && p.kind == ProtectionKind::TrackedChanges)
    }

    fn paras(&self) -> Vec<&ParagraphData> {
        let mut out = Vec::new();
        paragraphs(self.doc.blocks(), &mut out);
        out
    }

    /// After a search jump the cursor is the paragraph of the match, or none when that one
    /// cannot be edited, so `e` and `d` act on what the jump showed.
    fn follow_match(&mut self, jumped: bool) {
        if jumped {
            let path = self.state.active_match_path();
            let editable = path.filter(|path| self.paras().iter().any(|p| p.path == *path));
            self.cursor_path = editable.map(str::to_owned);
        }
    }

    fn cursor_index(&self) -> Option<usize> {
        let cursor = self.cursor_path.as_deref()?;
        self.paras().iter().position(|p| p.path == cursor)
    }

    /// Puts the cursor on paragraph `idx`, or the last one when there are fewer.
    fn set_cursor(&mut self, idx: usize) {
        let paras = self.paras();
        let last = paras.len().saturating_sub(1);
        self.cursor_path = paras.get(idx.min(last)).map(|p| p.path.clone());
        self.state.reveal_selected();
    }

    /// Puts the cursor on the paragraph at `path`, or the first one inside it; `false` when there
    /// is none.
    fn select_at(&mut self, path: &str) -> bool {
        let inside = format!("{path}/");
        let found = |p: &&ParagraphData| p.path == path || p.path.starts_with(&inside);
        let idx = self.paras().iter().position(found);
        if let Some(idx) = idx {
            self.set_cursor(idx);
        }
        idx.is_some()
    }

    /// Whether the cursor would show on the paragraph at `path` in the view as it is now, which
    /// leaves out deleted rows without markup and columns that do not fit.
    fn can_show(&self, path: &str) -> bool {
        let area = match self.canvas_area {
            // Not drawn yet, or in a terminal too small to show any of the document.
            area if area.is_empty() && self.last_area == Rect::ZERO => Rect::new(0, 0, 80, 24),
            area if area.is_empty() => return false,
            area => area,
        };
        let mut state = self.state.clone();
        state.reveal_selected();
        let mut drawn = |cursor| {
            let mut buf = Buffer::empty(area);
            DocViewer::from_document(&self.doc, self.styles.tokens())
                .selected_path(cursor)
                .revision_mode(self.revision_mode)
                .render(area, &mut buf, &mut state);
            buf
        };
        drawn(Some(path)) != drawn(None)
    }

    /// Applies `edit` as one undo step. When the engine refuses it (a protected document, a
    /// stale path), nothing changes and the footer says why.
    fn apply(&mut self, edit: DocEdit) -> Option<EditOutcome> {
        self.apply_batch(
            &[edit],
            edit_options(&self.author, self.effective_track_changes()),
        )
    }
    fn apply_batch(&mut self, edits: &[DocEdit], opts: EditOptions) -> Option<EditOutcome> {
        let applied =
            bitefoundry_docx::protection::check_edits_allowed(self.doc.protection(), edits, &opts)
                .and_then(|_| self.doc.apply_edits_bytes(edits, &opts))
                .and_then(|(bytes, outcome)| {
                    Ok((
                        DocxDocument::from_bytes(bytes, OpcConfig::default())?,
                        outcome,
                    ))
                });
        match applied {
            Ok((doc, outcome)) => {
                let before = std::mem::replace(&mut self.doc, doc);
                self.undo.push(before.source_bytes().to_vec());
                self.redo.clear();
                self.dirty = true;
                if outcome.signature_stripped {
                    self.status = Some("Edited (removed digital signature)".to_string());
                }
                Some(outcome)
            }
            Err(err) => {
                self.status = Some(err.to_string());
                None
            }
        }
    }

    fn undo_redo(&mut self, undo: bool) {
        let (from, to) = match undo {
            true => (&mut self.undo, &mut self.redo),
            false => (&mut self.redo, &mut self.undo),
        };
        let Some(bytes) = from.pop() else {
            let what = if undo { "undo" } else { "redo" };
            self.status = Some(format!("Nothing to {what}"));
            return;
        };
        match DocxDocument::from_bytes(bytes, OpcConfig::default()) {
            Ok(doc) => {
                to.push(self.doc.source_bytes().to_vec());
                let idx = self.cursor_index().unwrap_or(0);
                self.doc = doc;
                self.clamp_drawer();
                self.dirty = true;
                if self.cursor_index().is_none() {
                    self.set_cursor(idx);
                }
                self.state.reveal_selected();
            }
            Err(err) => self.status = Some(err.to_string()),
        }
    }

    fn open_prompt(&mut self, kind: PromptKind) {
        let mut text = Vec::new();
        if kind == PromptKind::Edit {
            let Some(idx) = self.cursor_index() else {
                return;
            };
            let runs = runs_from_paragraph(self.paras()[idx]);
            text = runs.iter().flat_map(|r| r.text.chars()).collect();
        } else if kind == PromptKind::FileSearch {
            if let Some(picker) = &self.file_picker {
                text.extend(picker.query.chars());
            }
        }
        self.prompt = Some(Prompt {
            kind,
            caret: text.len(),
            text,
        });
    }

    fn commit_prompt(&mut self, prompt: Prompt) {
        let text: String = prompt.text.iter().collect();
        match prompt.kind {
            PromptKind::FileSearch => {}
            PromptKind::Edit => {
                let Some(idx) = self.cursor_index() else {
                    return;
                };
                let para = self.paras()[idx];
                let path = para.path.clone();
                if let Some(runs) = splice_runs(runs_from_paragraph(para), &text) {
                    self.apply(DocEdit::SetParagraph {
                        path,
                        edit_hyperlinks: runs.iter().any(|r| r.hyperlink.is_some()),
                        runs,
                        align: None,
                        spacing: None,
                        indent: None,
                        page_break_before: None,
                        preserve_base_style: true,
                    });
                }
            }
            PromptKind::Insert => {
                let run = StyledRunInput {
                    text,
                    ..StyledRunInput::default()
                };
                let outcome = self.apply(DocEdit::InsertParagraphAfter {
                    after_path: self.cursor_path.clone(),
                    runs: vec![run],
                    heading_level: None,
                    align: None,
                    style_id: None,
                    list: None,
                });
                if let Some(path) = outcome.and_then(|o| o.created_paths.into_iter().next()) {
                    self.cursor_path = Some(path);
                    self.state.reveal_selected();
                }
            }
            _ if text.trim().is_empty() => {}
            PromptKind::Comment => {
                if let Some(start_path) = self.cursor_path.clone() {
                    self.apply(DocEdit::AddComment {
                        start_path,
                        start_char: None,
                        end_path: None,
                        end_char: None,
                        text,
                    });
                }
            }
            PromptKind::Reply(parent_id) => {
                self.apply(DocEdit::ReplyComment { parent_id, text });
            }
            PromptKind::SaveAs => self.save_as(text.trim()),
        }
    }

    fn delete(&mut self) {
        let (Some(idx), Some(path)) = (self.cursor_index(), self.cursor_path.clone()) else {
            return;
        };
        if self.apply(DocEdit::DeleteParagraph { path }).is_some() {
            self.set_cursor(idx);
        }
    }

    fn activate_file(&mut self, idx: usize) {
        let path = self.file_picker.as_mut().and_then(|p| p.activate(idx));
        self.drawer_hits.clear();
        self.drawer_offset = 0;
        if let Some(path) = path {
            self.toggle(Drawer::Files);
            if self.dirty {
                self.confirm = Some(Confirm::OpenConfirm(path));
            } else {
                self.open_file(&path);
            }
        }
    }

    fn open_file(&mut self, path: &Path) {
        match ops::open(path) {
            Ok(doc) => {
                self.print_files.clear();
                self.inspect(None);
                self.doc = doc;
                self.path = Some(path.to_owned());
                self.name = file_name(path);
                self.state = DocViewState::new();
                self.set_cursor(0);
                self.disk_stamp = FileStamp::capture(path);
                self.disk = DiskTracker::new(Some(path), self.doc.source_bytes());
                self.disk.reopened = true;
                self.undo.clear();
                self.redo.clear();
                self.dirty = false;
                self.external_change = false;
                self.doc_replaced = true;
                self.originally_signed = self.doc.outline().digitally_signed;
                if let Some(index) = &self.index {
                    let _ = index.record_open(path);
                }
                self.status = Some(format!(
                    "Opened {}",
                    sanitize_terminal_inline(&ops::shown(path))
                ));
            }
            Err(err) => {
                self.status =
                    Some(sanitize_terminal_inline(&format!("Open failed: {err:#}")).into_owned())
            }
        }
    }

    fn save_to(&mut self, path: PathBuf) {
        if self.originally_signed && self.path.as_ref().is_some_and(|p| ops::same_file(p, &path)) {
            if self.dirty {
                self.form_dialog = Some(FormDialog::new(D::SignedSave));
            } else {
                self.status = Some("Signed original unchanged".into());
            }
            return;
        }
        self.write_document(path, false);
    }

    /// `Ctrl+S`: saves to the document's file, after asking when another program changed it.
    fn save_in_place(&mut self) {
        let Some(path) = self.path.clone() else {
            return self.open_prompt(PromptKind::SaveAs);
        };
        self.check_external_change();
        if self.external_change || self.disk.save_conflicts() {
            self.confirm = Some(Confirm::OverwriteExternal);
        } else {
            self.save_to(path);
        }
    }

    /// Save As: a link or anything but a regular file is refused, the document's own file is
    /// saved in place, and another file that exists is replaced only after asking.
    fn save_as(&mut self, raw: &str) {
        let dst = match ops::PathScope::default().resolve_write(raw) {
            Ok(dst) => dst,
            Err(e) => {
                self.status = Some(e.to_string());
                return;
            }
        };
        if self
            .path
            .as_deref()
            .is_some_and(|p| ops::same_file(p, &dst))
        {
            self.disk.saving_as = true;
            return self.save_in_place();
        }
        if std::fs::symlink_metadata(&dst).is_ok() {
            self.confirm = Some(Confirm::OverwriteSaveAs(dst));
            return;
        }
        self.write_document(dst, true);
    }

    /// Writes the document to `path`; with `new_file`, only when nothing is there yet.
    fn write_document(&mut self, path: PathBuf, new_file: bool) {
        let path = match ops::PathScope::default().resolve_write(&path.to_string_lossy()) {
            Ok(p) => p,
            Err(e) => {
                self.status = Some(format!("{e:#}"));
                return;
            }
        };
        let written = if new_file {
            ops::write_new(&path, self.doc.source_bytes())
        } else {
            ops::write_replacing(&path, self.doc.source_bytes())
        };
        match written {
            Ok(()) => {
                self.dirty = false;
                self.disk_stamp = FileStamp::capture(&path);
                self.disk.track(Some(&path), self.doc.source_bytes());
                self.external_change = false;
                self.originally_signed = self.doc.outline().digitally_signed;
                self.name = file_name(&path);
                self.status = Some(format!("Saved {}", ops::shown(&path)));
                if let Some(index) = &self.index {
                    let _ = index.upsert_file(&path);
                }
                self.path = Some(path);
            }
            Err(err) => self.status = Some(format!("Save failed: {err:#}")),
        }
    }

    /// Report the first change since the document was opened, saved or reloaded.
    pub fn check_external_change(&mut self) -> bool {
        self.look_at_disk(false)
    }

    fn look_at_disk(&mut self, forced: bool) -> bool {
        let path = self.path.as_deref();
        let Some(changed) = self.disk.check(path, &mut self.disk_stamp, forced) else {
            return false;
        };
        if changed {
            self.status = Some(CHANGED.into());
        }
        std::mem::replace(&mut self.external_change, changed) || changed
    }

    fn keep_my_edits(&mut self) {
        self.disk.keep_my_edits();
        self.external_change = false;
        self.status = Some(studio_collab::KEPT.into());
    }

    /// Whether the next key or the mouse release belongs to something begun here: a prompt, a
    /// menu or dialog, the help, the file list or a drag. The other drawers do not count.
    pub fn has_active_interaction(&self) -> bool {
        self.prompt.is_some()
            || self.confirm.is_some()
            || self.search_input.is_some()
            || self.help
            || self.file_picker.is_some()
            || self.menu.is_some()
            || self.form_dialog.is_some()
            || self.theme_picker.is_some()
            || self.divider.is_dragging()
    }

    /// Reads the file again with the scroll position and the cursor kept. A file that does not
    /// open leaves the document as it is; `false` when nothing was reloaded.
    fn reload(&mut self, confirmed: bool) -> bool {
        let Some(path) = &self.path else {
            self.status = Some("Nothing to reload: the document has no file yet".into());
            return false;
        };
        if self.dirty && !confirmed {
            self.confirm = Some(Confirm::ReloadConfirm);
            return false;
        }
        match ops::open(path) {
            Ok(doc) => {
                self.disk_stamp = FileStamp::capture(path);
                self.disk.track(Some(path), doc.source_bytes());
                self.status = Some(format!("Reloaded {}", ops::shown(path)));
                let idx = self.cursor_index().unwrap_or(0);
                self.print_files.clear();
                self.inspect(None);
                self.originally_signed = doc.outline().digitally_signed;
                self.doc = doc;
                if self.cursor_index().is_none() {
                    let paras = self.paras();
                    let at = idx.min(paras.len().saturating_sub(1));
                    self.cursor_path = paras.get(at).map(|p| p.path.clone());
                }
                self.clamp_drawer();
                self.undo.clear();
                self.redo.clear();
                self.dirty = false;
                self.external_change = false;
                true
            }
            Err(err) => {
                self.status = Some(format!("Reload failed: {err:#}"));
                false
            }
        }
    }

    /// One key of the footer prompt. With Hangul input on, letters compose 2-beolsik syllables
    /// and the one being composed is the character before the caret.
    fn prompt_key(&mut self, key: KeyEvent) {
        let Some(mut p) = self.prompt.take() else {
            return;
        };
        let shift_space = key.code == KeyCode::Char(' ') && key.modifiers == KeyModifiers::SHIFT;
        let typed = printable_text_char(key).filter(|_| !shift_space);
        if typed.is_none() && key.code != KeyCode::Backspace {
            self.composer.flush();
        }
        let insert = |p: &mut Prompt, ch: char| {
            p.text.insert(p.caret, ch);
            p.caret += 1;
        };
        match key.code {
            KeyCode::Enter => return self.commit_prompt(p),
            KeyCode::Esc => return,
            KeyCode::F(2) => self.hangul_mode = !self.hangul_mode,
            _ if shift_space => self.hangul_mode = !self.hangul_mode,
            KeyCode::Left => p.caret = p.caret.saturating_sub(1),
            KeyCode::Right => p.caret = (p.caret + 1).min(p.text.len()),
            KeyCode::Home => p.caret = 0,
            KeyCode::End => p.caret = p.text.len(),
            KeyCode::Delete if p.caret < p.text.len() => {
                p.text.remove(p.caret);
            }
            KeyCode::Tab if !matches!(p.kind, PromptKind::SaveAs | PromptKind::FileSearch) => {
                insert(&mut p, '\t')
            }
            KeyCode::Backspace if p.caret > 0 => {
                p.caret -= 1;
                p.text.remove(p.caret);
                if self.composer.backspace() {
                    if let Some(ch) = self.composer.current_char() {
                        insert(&mut p, ch);
                    }
                }
            }
            _ => {
                if let Some(ch) = typed {
                    let composing = self.composer.is_composing();
                    let hangul = self.hangul_mode && ch.is_ascii_alphabetic();
                    match hangul.then(|| self.composer.push_ascii(ch)).flatten() {
                        Some(composed) => {
                            if composing {
                                p.caret -= 1;
                                p.text.remove(p.caret);
                            }
                            for ch in composed.committed.chars().chain(composed.preedit) {
                                insert(&mut p, ch);
                            }
                        }
                        None => {
                            self.composer.flush();
                            insert(&mut p, ch);
                        }
                    }
                }
            }
        }
        self.prompt = Some(p);
        self.update_file_query();
    }

    fn update_file_query(&mut self) {
        if let (Some(p), Some(picker)) = (&self.prompt, &mut self.file_picker) {
            if p.kind == PromptKind::FileSearch && !picker.query.chars().eq(p.text.iter().copied())
            {
                picker.query = p.text.iter().collect();
                picker.selected = 0;
                picker.refresh_search();
                self.drawer_offset = 0;
                self.drawer_hits.clear();
                self.status = None;
            }
        }
    }

    fn drawer_len(&self) -> usize {
        match self.drawer {
            Some(Drawer::Files) => self.file_picker.as_ref().map_or(0, |p| p.matches().len()),
            Some(Drawer::Bookmarks) => self.doc.bookmarks().len(),
            Some(Drawer::Outline) => self.doc.outline().headings.len(),
            Some(Drawer::Comments) => self.doc.comments().len(),
            Some(Drawer::Revisions) => self.doc.revisions().len(),
            None => 0,
        }
    }

    fn clamp_drawer(&mut self) {
        self.selected = self.selected.min(self.drawer_len().saturating_sub(1));
    }

    fn move_drawer(&mut self, delta: isize) {
        let last = self.drawer_len().saturating_sub(1);
        let selected = self
            .file_picker
            .as_mut()
            .map_or(&mut self.selected, |p| &mut p.selected);
        *selected = selected.saturating_add_signed(delta).min(last);
    }

    fn drawer_action(&mut self, ch: char) {
        let edit = match self.drawer {
            Some(Drawer::Comments) => {
                if ch == 'a' && self.cursor_path.is_some() {
                    return self.open_prompt(PromptKind::Comment);
                }
                let Some(c) = self.doc.comments().get(self.selected) else {
                    return;
                };
                let id = c.id.clone();
                match ch {
                    'r' => return self.open_prompt(PromptKind::Reply(id)),
                    'x' => DocEdit::ResolveComment {
                        id,
                        resolved: !c.resolved,
                    },
                    'd' => DocEdit::DeleteComment { id },
                    _ => return,
                }
            }
            Some(Drawer::Revisions) => {
                let Some(r) = self.doc.revisions().get(self.selected) else {
                    return;
                };
                match ch {
                    'a' => DocEdit::AcceptRevision { id: r.id.clone() },
                    'x' => DocEdit::RejectRevision { id: r.id.clone() },
                    'A' => DocEdit::AcceptAllRevisions,
                    'X' => DocEdit::RejectAllRevisions,
                    _ => return,
                }
            }
            _ => return,
        };
        let idx = self.cursor_index().unwrap_or(0);
        if self.apply(edit).is_some() {
            self.clamp_drawer();
            if self.cursor_index().is_none() {
                self.set_cursor(idx);
            }
        }
    }

    fn toggle(&mut self, drawer: Drawer) {
        if drawer == Drawer::Files && self.read_only.is_some() {
            return;
        }
        self.quit_armed = false;
        self.reset_dividers();
        self.drawer = (self.drawer != Some(drawer)).then_some(drawer);
        self.file_picker = (self.drawer == Some(Drawer::Files))
            .then(|| FilePicker::for_path_with_index(self.path.as_deref(), self.index.clone()));
        self.drawer_hits.clear();
        self.selected = 0;
        self.drawer_offset = 0;
    }

    /// Selects drawer entry `idx` and scrolls the canvas to it.
    fn jump(&mut self, idx: usize) {
        self.selected = idx;
        let path = match self.drawer {
            Some(Drawer::Files) => return self.activate_file(idx),
            Some(Drawer::Bookmarks) => self
                .doc
                .bookmarks()
                .get(idx)
                .and_then(|b| b.start_path.clone()),
            Some(Drawer::Outline) => self.doc.outline().headings.get(idx).map(|h| h.path.clone()),
            Some(Drawer::Comments) => self
                .doc
                .comments()
                .get(idx)
                .and_then(|c| c.anchor_path.clone()),
            Some(Drawer::Revisions) => self.doc.revisions().get(idx).map(|r| r.path.clone()),
            None => None,
        };
        if let Some(path) = path {
            self.select_at(&path);
            if !self.state.jump_to_path(&path) && self.drawer == Some(Drawer::Outline) {
                self.state.jump_to_heading(idx);
            }
        }
    }

    fn print(&mut self) {
        self.status = Some(print_draft(
            self.desktop_enabled.then_some(desktop::print_pdf),
            &mut self.print_files,
            &mut self.menu,
            |file| {
                crate::pdf::export_docx_to_pdf(&self.doc, self.path.as_deref(), file).map(|_| ())
            },
        ));
    }

    fn follow_link(&mut self, target: &str) {
        let Some(name) = target.strip_prefix('#') else {
            self.status = Some(open_url(self.desktop_enabled, target));
            return;
        };
        if let Some(idx) = self
            .paras()
            .iter()
            .position(|p| p.bookmark_names.iter().any(|b| b == name))
        {
            self.set_cursor(idx);
            self.status = Some(format!("Jumped to {target}"));
        } else {
            self.status = Some(format!("Bookmark not found: {target}"));
        }
    }

    fn drawer_target(&self, idx: usize) -> Option<DocHit> {
        match self.drawer? {
            Drawer::Comments => Some(DocHit::Comment(self.doc.comments().get(idx)?.id.clone())),
            Drawer::Revisions => Some(DocHit::Revision(self.doc.revisions().get(idx)?.id.clone())),
            Drawer::Bookmarks => Some(DocHit::BlockPath(
                self.doc.bookmarks().get(idx)?.start_path.clone()?,
            )),
            Drawer::Outline => Some(DocHit::BlockPath(
                self.doc.outline().headings.get(idx)?.path.clone(),
            )),
            Drawer::Files => None,
        }
    }

    fn context_menu(&mut self, mouse: MouseEvent) {
        let (x, y) = (mouse.column, mouse.row);
        let hit = self
            .drawer_hits
            .hit(x, y)
            .and_then(|idx| self.drawer_target(idx))
            .or_else(|| self.state.hit_test(x, y).cloned());
        let Some(target) = hit else { return };
        let edit = |name| ContextMenuItem::new(name, None).with_enabled(self.read_only.is_none());
        let inspect = ContextMenuItem::new("Inspect", Some("Shift+I"));
        let (title, items) = match target {
            DocHit::BlockPath(_) => (
                "Paragraph",
                vec![
                    inspect,
                    edit("Edit"),
                    edit("Insert after"),
                    edit("Delete paragraph"),
                ],
            ),
            DocHit::Comment(_) => (
                "Comment",
                vec![
                    inspect,
                    edit("Reply"),
                    edit("Resolve / reopen"),
                    edit("Delete comment"),
                ],
            ),
            DocHit::Revision(_) => (
                "Revision",
                vec![
                    ContextMenuItem::new("Go to revision", None),
                    edit("Accept"),
                    edit("Reject"),
                ],
            ),
            DocHit::Hyperlink(_) => ("Hyperlink", vec![ContextMenuItem::new("Follow link", None)]),
            DocHit::Note { .. } => ("Note", vec![inspect]),
        };
        self.divider.cancel();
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
        let (ContextMenuOutcome::Selected(i), Some(menu)) = (outcome, self.menu.take()) else {
            return;
        };
        let item = &menu.state.items[i];
        if !item.enabled {
            return;
        }
        let action = item.label.as_str();
        if let Some(&(cmd, _)) = ACTION_MENU.iter().find(|(_, label)| *label == action) {
            return self.dispatch_command(cmd);
        }
        match action {
            PRINT => return self.print(),
            OPEN_APP => {
                self.status = menu.open(
                    self.desktop_enabled,
                    self.path.as_deref(),
                    &self.print_files,
                );
                return;
            }
            "Inspect" => return self.inspect(menu.target),
            _ => {}
        }
        let (drawer, idx) = match menu.target {
            Some(DocHit::BlockPath(path)) => {
                self.select_at(&path);
                return match action {
                    "Edit" => self.open_prompt(PromptKind::Edit),
                    "Insert after" => self.open_prompt(PromptKind::Insert),
                    "Delete paragraph" => self.delete(),
                    _ => {}
                };
            }
            Some(DocHit::Hyperlink(url)) => return self.follow_link(&url),
            Some(DocHit::Comment(id)) => (
                Drawer::Comments,
                self.doc.comments().iter().position(|c| c.id == id),
            ),
            Some(DocHit::Revision(id)) => (
                Drawer::Revisions,
                self.doc
                    .revisions()
                    .iter()
                    .position(|r| r.id == id || r.path == id),
            ),
            _ => return,
        };
        if let Some(idx) = idx {
            self.drawer = Some(drawer);
            self.selected = idx;
            match action {
                "Go to revision" => self.jump(idx),
                "Accept" => self.drawer_action('a'),
                "Reply" => self.drawer_action('r'),
                "Reject" | "Resolve / reopen" => self.drawer_action('x'),
                "Delete comment" => self.drawer_action('d'),
                _ => {}
            }
        }
    }

    fn reset_dividers(&mut self) {
        self.divider.cancel();
        self.inspector_hit = Rect::ZERO;
        self.drawer_hit = Rect::ZERO;
    }

    fn inspect(&mut self, target: Option<DocHit>) {
        self.reset_dividers();
        self.inspector = target;
        self.inspector_scroll = 0;
    }

    fn toggle_inspector(&mut self) {
        let target = self.inspector.is_none().then(|| {
            self.drawer_target(self.selected)
                .unwrap_or_else(|| DocHit::BlockPath(self.cursor_path.clone().unwrap_or_default()))
        });
        self.inspect(target);
    }

    pub fn dispatch_command(&mut self, cmd: Cmd) {
        if cmd == Cmd::Bookmarks {
            return self.toggle(Drawer::Bookmarks);
        }
        if cmd == Cmd::Theme {
            self.theme_picker = Some(ThemePickerState::new(
                bitefoundry_theme::ThemeCatalog {
                    entries: bitefoundry_theme::builtin_entries(),
                },
                &self.theme_id,
            ));
            return;
        }
        if self.read_only.is_some() {
            return;
        }
        let mut d = match cmd {
            Cmd::Properties => FormDialog::properties(&self.doc.core_properties()),
            Cmd::Protection => FormDialog::new(D::Protection),
            Cmd::PageSetup => {
                let mut d = FormDialog::new(D::PageSetup);
                canvas::preset_page(
                    &mut d,
                    &self.doc,
                    self.doc.sections().len().saturating_sub(1),
                );
                d
            }
            Cmd::HeaderFooter => FormDialog::new(D::Story),
            _ if ACTION_MENU.iter().any(|a| a.0 == cmd) => FormDialog::new(D::Output(cmd)),
            _ => return,
        };
        d.editor.hangul = self.hangul_mode;
        self.form_dialog = Some(d);
    }

    fn submitted(&mut self, out: DialogOutcome) {
        let result = match out {
            DialogOutcome::Pending => return,
            DialogOutcome::Cancelled => {
                self.form_dialog = None;
                return;
            }
            DialogOutcome::Submitted(result) => *result,
        };
        let status = match result {
            DialogResult::SignedSave(choice) => {
                self.form_dialog = None;
                let Some(path) = self.path.clone() else {
                    return;
                };
                match choice {
                    SignedSaveChoice::Cancel => return,
                    SignedSaveChoice::OverwriteOriginal => return self.write_document(path, false),
                    SignedSaveChoice::SaveUnsignedCopy => {
                        ops::save_unsigned(&self.doc, &path).map_err(|e| e.to_string())
                    }
                }
            }
            DialogResult::Output(req) => output_draft(
                req,
                &self.doc,
                self.path.as_deref(),
                self.desktop_enabled,
                &mut self.print_files,
                &mut self.menu,
            ),
            result => {
                let mut opts = edit_options(&self.author, self.effective_track_changes());
                canvas::document_edits(&self.doc, result, &mut opts).and_then(|batch| {
                    match self.apply_batch(&batch, opts) {
                        Some(_) => Ok("Applied".into()),
                        None => Err(self.status.clone().unwrap_or_default()),
                    }
                })
            }
        };
        // A refused form stays open with the reason beside the field, so nothing typed is lost.
        match status {
            Ok(status) => {
                self.form_dialog = None;
                self.status = Some(status);
            }
            Err(e) => {
                if let Some(d) = self.form_dialog.as_mut() {
                    d.set_error(d.fields[d.focus].label, e.clone());
                }
                self.status = Some(e);
            }
        }
    }

    fn theme_outcome(&mut self, out: ThemePickerOutcome) {
        let id = match out {
            ThemePickerOutcome::Confirmed(id) => {
                self.theme_picker = None;
                id
            }
            ThemePickerOutcome::Cancelled { revert_to } => {
                self.theme_picker = None;
                revert_to
            }
            ThemePickerOutcome::PreviewChanged(id) => id,
            _ => return,
        };
        if let Some(tokens) = builtin_theme(&id) {
            self.styles = SemanticStyles::new(tokens);
            self.theme_id = id;
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if !is_actionable_key(key) {
            return;
        }
        if let Some(d) = &mut self.form_dialog {
            let out = d.handle_key(key);
            return self.submitted(out);
        }
        if let Some(t) = &mut self.theme_picker {
            let out = t.handle_key(key);
            return self.theme_outcome(out);
        }
        if let Some(menu) = &mut self.menu {
            let result = menu.state.handle_key(key);
            return self.menu_result(result);
        }
        if !is_actionable_key(key) {
            return;
        }
        if let Some(query) = &mut self.search_input {
            match key.code {
                KeyCode::Enter => {
                    self.search_input = None;
                    let jumped = self.state.jump_to_next_match();
                    self.follow_match(jumped);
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
        if self.prompt.is_some() {
            return self.prompt_key(key);
        }
        let key = normalize_ime_key(key);
        if let Some(confirm) = self.confirm.take() {
            if !(key.modifiers - KeyModifiers::SHIFT).is_empty() {
                return;
            }
            match (confirm, key.code) {
                (Confirm::OpenConfirm(path), KeyCode::Char('y' | 'Y')) => self.open_file(&path),
                (Confirm::ReloadConfirm, KeyCode::Char('y' | 'Y')) => {
                    self.reload(true);
                }
                (Confirm::ReloadConfirm, KeyCode::Char('r' | 'R')) if self.external_change => {
                    self.reload(true);
                }
                (Confirm::ReloadConfirm, KeyCode::Char('k' | 'K')) if self.external_change => {
                    self.keep_my_edits();
                }
                (Confirm::OverwriteExternal, KeyCode::Char('o' | 'O')) => {
                    if let Some(path) = self.path.clone() {
                        self.save_to(path);
                    }
                }
                (Confirm::OverwriteExternal, KeyCode::F(10)) => {
                    self.reload(false);
                }
                (Confirm::OverwriteSaveAs(path), KeyCode::Char('y' | 'Y')) => {
                    self.write_document(path, false)
                }
                _ => {}
            }
            return;
        }
        if self.help {
            if matches!(key.code, KeyCode::Char('?' | 'q') | KeyCode::Esc) {
                self.help = false;
            }
            return;
        }
        let in_drawer = self.drawer.is_some();
        let quit_armed = std::mem::take(&mut self.quit_armed);
        self.status = None;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if matches!(key.code, KeyCode::Char('o' | 'O')) && ctrl {
            return self.toggle(Drawer::Files);
        }
        if in_drawer && !ctrl {
            let page = self.drawer_area.height.saturating_sub(1).max(1) as isize;
            match key.code {
                KeyCode::PageDown => return self.move_drawer(page),
                KeyCode::PageUp => return self.move_drawer(-page),
                KeyCode::Home | KeyCode::Char('g') => return self.move_drawer(isize::MIN),
                KeyCode::End | KeyCode::Char('G') => return self.move_drawer(isize::MAX),
                _ => {}
            }
        }
        if let Some(picker) = &mut self.file_picker {
            match key.code {
                KeyCode::Esc => self.toggle(Drawer::Files),
                KeyCode::Tab => {
                    picker.toggle_mode();
                    self.drawer_offset = 0;
                    self.drawer_hits.clear();
                }
                KeyCode::Char('/') => {
                    if picker.mode == FilePickerMode::Browse {
                        picker.toggle_mode();
                    }
                    self.open_prompt(PromptKind::FileSearch);
                }
                KeyCode::Char('r' | 'R') => picker.trigger_index_dir(),
                KeyCode::Backspace if picker.mode == FilePickerMode::Browse => {
                    picker.up();
                    self.drawer_offset = 0;
                    self.drawer_hits.clear();
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    picker.selected = picker.selected.saturating_sub(1)
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    picker.selected += 1;
                    picker.clamp_selected();
                }
                KeyCode::Enter => {
                    let idx = picker.selected;
                    self.activate_file(idx);
                }
                _ => {}
            }
            return;
        }
        if key.modifiers == KeyModifiers::ALT | KeyModifiers::SHIFT
            && matches!(key.code, KeyCode::Char('P' | 'p'))
        {
            return self.print();
        }
        if key.code == KeyCode::Char('I') && (key.modifiers - KeyModifiers::SHIFT).is_empty() {
            return self.toggle_inspector();
        }
        if self.inspector.is_some() {
            match key.code {
                KeyCode::Esc => return self.inspect(None),
                KeyCode::Up => {
                    self.inspector_scroll = self.inspector_scroll.saturating_sub(1);
                    return;
                }
                KeyCode::Down => {
                    self.inspector_scroll += 1;
                    return;
                }
                _ => {}
            }
        }
        let edits = match key.code {
            KeyCode::Char('s' | 'z' | 'y') if ctrl => true,
            KeyCode::Char('e' | 'i' | 'd') | KeyCode::Enter => !in_drawer && !ctrl,
            KeyCode::F(10) => true,
            KeyCode::Char('u' | 't') => !ctrl,
            _ => false,
        };
        if edits && self.read_only.is_some() {
            return;
        }
        // Capitals only: `r` replies in the comments and `k` moves the cursor. A drag goes first.
        let conflict = self.external_change && !self.has_active_interaction();
        if conflict && self.read_only.is_none() && !ctrl {
            match key.code {
                KeyCode::Char('R') => {
                    self.reload(false);
                    return;
                }
                KeyCode::Char('K') => return self.keep_my_edits(),
                _ => {}
            }
        }
        match key.code {
            KeyCode::Char('s') if ctrl => self.save_in_place(),
            KeyCode::Char('z') if ctrl => self.undo_redo(true),
            KeyCode::Char('y') if ctrl => self.undo_redo(false),
            KeyCode::Char(_) if ctrl => {}
            // Unsaved edits are lost on quit, so the first `q` only asks and `Esc` never quits.
            KeyCode::Char('q') if self.dirty && !quit_armed => self.quit_armed = true,
            KeyCode::Esc if self.dirty => {
                self.status = Some("Unsaved edits: Ctrl+S saves, press q twice to discard".into());
            }
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::F(6) if self.can_switch_canvas => self.switch_to_canvas = true,
            KeyCode::F(10) => {
                self.reload(false);
            }
            KeyCode::Char('?') => self.help = true,
            KeyCode::F(9) => {
                self.menu = Some(ShellMenu {
                    target: None,
                    state: ContextMenuState::new(
                        "Document",
                        (1, 1),
                        ACTION_MENU
                            .iter()
                            .map(|(cmd, l)| {
                                // Read-only, only the commands that change nothing still run.
                                let runs = self.read_only.is_none()
                                    || matches!(cmd, Cmd::Bookmarks | Cmd::Theme);
                                ContextMenuItem::new(*l, None).with_enabled(runs)
                            })
                            .collect(),
                    ),
                })
            }
            KeyCode::Char('b') => self.toggle(Drawer::Bookmarks),
            KeyCode::Char('o') => self.toggle(Drawer::Outline),
            KeyCode::Char('c') => self.toggle(Drawer::Comments),
            KeyCode::Char('v') => self.toggle(Drawer::Revisions),
            KeyCode::Char('m') => {
                self.revision_mode = match self.revision_mode {
                    RevisionViewMode::AllMarkup => RevisionViewMode::Final,
                    RevisionViewMode::Final => RevisionViewMode::Original,
                    RevisionViewMode::Original => RevisionViewMode::AllMarkup,
                };
                self.status = Some(format!("Revisions: {}", self.revision_label()));
            }
            KeyCode::Char('/') => self.search_input = Some(String::new()),
            KeyCode::Char('n') => {
                let jumped = self.state.jump_to_next_match();
                self.follow_match(jumped);
            }
            KeyCode::Char('N') => {
                let jumped = self.state.jump_to_prev_match();
                self.follow_match(jumped);
            }
            KeyCode::Up if in_drawer => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down if in_drawer => {
                self.selected = (self.selected + 1).min(self.drawer_len().saturating_sub(1));
            }
            KeyCode::Enter if in_drawer => self.jump(self.selected),
            KeyCode::Char(ch @ ('a' | 'r' | 'x' | 'd' | 'A' | 'X'))
                if in_drawer && self.read_only.is_none() =>
            {
                self.drawer_action(ch)
            }
            KeyCode::Enter | KeyCode::Char('e' | 'd')
                if !in_drawer && self.cursor_path.is_none() =>
            {
                self.status = Some("No editable paragraph in view".into());
            }
            KeyCode::Enter | KeyCode::Char('e') if !in_drawer => self.open_prompt(PromptKind::Edit),
            KeyCode::Char('i') if !in_drawer => self.open_prompt(PromptKind::Insert),
            KeyCode::Char('d') if !in_drawer => self.delete(),
            KeyCode::Char('u') => self.undo_redo(true),
            KeyCode::Char('t') if self.track_enforced() => {
                self.status = Some("Track changes: enforced by document protection".to_string());
            }
            KeyCode::Char('t') => {
                self.track_all_changes = !self.track_all_changes;
                let state = if self.track_all_changes { "ON" } else { "OFF" };
                self.status = Some(format!("Track changes: {state}"));
            }
            KeyCode::Down | KeyCode::Char('j') if !in_drawer => {
                self.set_cursor(self.cursor_index().map_or(0, |i| i + 1));
            }
            KeyCode::Up | KeyCode::Char('k') if !in_drawer => {
                self.set_cursor(self.cursor_index().map_or(0, |i| i.saturating_sub(1)));
            }
            KeyCode::Down | KeyCode::Char('j') => self.state.scroll_down(1),
            KeyCode::Up | KeyCode::Char('k') => self.state.scroll_up(1),
            KeyCode::PageDown
            | KeyCode::PageUp
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::Char('g' | 'G')
                if !in_drawer =>
            {
                self.cursor_path = None;
                self.scroll_target = Some(ScrollTarget::FirstVisible);
                match key.code {
                    KeyCode::PageDown => self.state.page_down(),
                    KeyCode::PageUp => self.state.page_up(),
                    KeyCode::Home | KeyCode::Char('g') => self.state.scroll = 0,
                    _ => {
                        self.state.scroll = usize::MAX;
                        self.scroll_target = Some(ScrollTarget::LastVisible);
                    }
                }
            }
            _ => {}
        }
    }

    /// Feed unframed input one event at a time. None ends a burst after a quiet interval.
    pub fn dispatch_unframed(&mut self, burst: &mut PasteBurstDetector, event: Option<Event>) {
        if let Some(Event::Key(mut key)) = event {
            if !is_actionable_key(key) {
                // ConPTY can interleave key releases with the characters of one paste.
                return self.handle_key(key);
            }
            if self.prompt.is_some() || self.search_input.is_some() || self.form_dialog.is_some() {
                if key.code == KeyCode::Tab && key.modifiers.is_empty() {
                    key.code = KeyCode::Char('\t');
                } else if !PasteBurstDetector::is_candidate_key(&key) {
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

    fn flush_burst(&mut self, burst: &mut PasteBurstDetector) {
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

    fn handle_event(&mut self, event: Event) {
        match event {
            Event::Key(key) => self.handle_key(key),
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            Event::Paste(text) => self.paste(&text),
            Event::Resize(..) => self.reset_dividers(),
            // The release of a drag is not reported to a terminal without the focus.
            Event::FocusLost => self.divider.cancel(),
            _ => {}
        }
    }

    /// Pasted text goes into the search query or the footer prompt while typing one. Paragraph
    /// text keeps its tabs and line breaks; a file name is the first line.
    pub fn paste(&mut self, text: &str) {
        if let Some(d) = &mut self.form_dialog {
            return d.handle_paste(text);
        }
        if let Some(t) = &mut self.theme_picker {
            let out = t.handle_paste(text);
            return self.theme_outcome(out);
        }
        if self.menu.is_some() {
            return;
        }
        if let Some(query) = &mut self.search_input {
            query.push_str(text.lines().next().unwrap_or_default());
            self.state.set_search_query(query.as_str());
        } else if let Some(p) = &mut self.prompt {
            self.composer.flush();
            let text = match p.kind {
                PromptKind::SaveAs => text.lines().next().unwrap_or_default(),
                PromptKind::FileSearch => text.split(['\r', '\n']).next().unwrap_or_default(),
                _ => text.trim_end_matches(['\r', '\n']),
            };
            let keep = |c: &char| {
                !c.is_control() || (p.kind != PromptKind::FileSearch && matches!(c, '\t' | '\n'))
            };
            let pasted: Vec<char> = text.chars().filter(keep).collect();
            p.caret += pasted.len();
            p.text
                .splice(p.caret - pasted.len()..p.caret - pasted.len(), pasted);
            self.update_file_query();
        }
    }

    pub fn handle_mouse(&mut self, m: MouseEvent) {
        if let Some(d) = &mut self.form_dialog {
            let out = d.handle_mouse(m);
            return self.submitted(out);
        }
        if let Some(t) = &mut self.theme_picker {
            let point = (m.column, m.row).into();
            let out = match m.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    match self.theme_hits.hit(m.column, m.row) {
                        Some(i) => {
                            t.select_filtered(i);
                            t.handle_key(KeyCode::Enter.into())
                        }
                        None if self.theme_filter.contains(point) => {
                            t.filter_active = true;
                            return;
                        }
                        None if self.theme_card.contains(point) => return,
                        // Outside the card a click cancels at once, a typed filter and all.
                        None => t.cancel(),
                    }
                }
                MouseEventKind::ScrollUp => t.handle_key(KeyCode::Up.into()),
                MouseEventKind::ScrollDown => t.handle_key(KeyCode::Down.into()),
                _ => return,
            };
            return self.theme_outcome(out);
        }
        if let Some(menu) = &self.menu {
            return self.menu_result(menu.mouse(self.last_area, m));
        }
        if self.help
            || self.search_input.is_some()
            || self.prompt.is_some()
            || self.confirm.is_some()
        {
            return;
        }
        let point = (m.column, m.row).into();
        match m.kind {
            MouseEventKind::Down(MouseButton::Right) if self.file_picker.is_none() => {
                self.context_menu(m)
            }
            MouseEventKind::Down(MouseButton::Left) if self.drawer_hit.contains(point) => {
                self.divider.start(
                    Divider::Drawer,
                    m.column,
                    self.drawer_hit.x + 1 - self.last_area.x,
                );
            }
            MouseEventKind::Down(MouseButton::Left) if self.inspector_hit.contains(point) => {
                self.divider.start(
                    Divider::Inspector,
                    m.row,
                    self.last_area.bottom() - self.inspector_hit.y - 2,
                );
            }
            MouseEventKind::Drag(MouseButton::Left) => match self.divider.active_id() {
                Some(Divider::Drawer) => {
                    self.drawer_width =
                        self.divider
                            .update(m.column, 4, self.last_area.width.saturating_sub(4))
                }
                Some(Divider::Inspector) => {
                    self.inspector_height = self
                        .divider
                        .update_reversed(m.row, 2, self.last_area.height.saturating_sub(4))
                        .unwrap()
                }
                None => {}
            },
            MouseEventKind::Up(MouseButton::Left) => {
                self.divider.end();
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                if self.inspector_hit.height > 0 && m.row > self.inspector_hit.y =>
            {
                self.inspector_scroll = self.inspector_scroll.saturating_add_signed(
                    if m.kind == MouseEventKind::ScrollDown {
                        3
                    } else {
                        -3
                    },
                );
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                if self.drawer.is_some() && self.drawer_area.contains(point) =>
            {
                self.move_drawer(if m.kind == MouseEventKind::ScrollDown {
                    3
                } else {
                    -3
                });
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let before = self.state.scroll;
                if m.kind == MouseEventKind::ScrollDown {
                    self.state.scroll_down(3);
                } else {
                    self.state.scroll_up(3);
                }
                // The cursor follows the view, so no edit lands on a paragraph scrolled away.
                if self.state.scroll != before {
                    self.cursor_path = None;
                    self.scroll_target = Some(ScrollTarget::FirstVisible);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if self
                    .bar_open_hit
                    .is_some_and(|r| r.contains((m.column, m.row).into()))
                {
                    return self.toggle(Drawer::Files);
                }
                if let Some(idx) = self.drawer_hits.hit(m.column, m.row) {
                    return self.jump(idx);
                }
                if self.drawer == Some(Drawer::Files) {
                    return;
                }
                match self.state.hit_test(m.column, m.row).cloned() {
                    // A comment marker on the canvas opens the Comments drawer at that comment.
                    Some(DocHit::Comment(id)) => {
                        if let Some(idx) = self.doc.comments().iter().position(|c| c.id == id) {
                            self.drawer = Some(Drawer::Comments);
                            self.selected = idx;
                        }
                    }
                    Some(DocHit::Revision(target)) => {
                        if let Some(idx) = self
                            .doc
                            .revisions()
                            .iter()
                            .position(|r| r.id == target || r.path == target)
                        {
                            self.drawer = Some(Drawer::Revisions);
                            self.jump(idx);
                        }
                    }
                    Some(DocHit::Note { kind, id }) => {
                        self.inspect(Some(DocHit::Note { kind, id }));
                        if let Some(note) = self
                            .doc
                            .notes()
                            .iter()
                            .find(|n| n.kind == kind && n.id == id)
                        {
                            if let Some(path) = note.anchor_path.clone() {
                                self.select_at(&path);
                            } else {
                                self.status = Some(note.text.clone());
                            }
                        }
                    }
                    Some(DocHit::Hyperlink(target)) => self.follow_link(&target),
                    Some(DocHit::BlockPath(path)) => {
                        self.select_at(&path);
                    }
                    None => {}
                }
            }
            _ => {}
        }
    }

    fn draw_inspector(&mut self, buf: &mut Buffer, mut body: Rect, fs: &FrameStyles) -> Rect {
        let Some(hit) = &self.inspector else {
            return body;
        };
        if body.height < 4 {
            return body;
        }
        let height = self.inspector_height.min(body.height - 2);
        body.height -= height + 1;
        let y = body.bottom();
        self.inspector_hit = horizontal_divider_hit_rect(body.x, y, body.width, 0);
        paint_horizontal_divider(
            buf,
            body.x,
            y,
            body.width,
            self.divider.active_id() == Some(Divider::Inspector),
            fs,
        );
        let pane = Rect::new(body.x, y + 1, body.width, height);
        fill_surface(buf, pane, fs.sidebar);

        let mut lines = Vec::new();
        let mut add = |text: String| {
            lines.extend(wrap_plain_text(
                &sanitize_terminal_inline(&text),
                usize::from(body.width - 2),
            ))
        };
        let comments = self.doc.comments();
        let thread = match hit {
            DocHit::Comment(id) => comments.iter().find(|c| c.id == *id),
            DocHit::BlockPath(path) => comments
                .iter()
                .find(|c| c.anchor_path.as_ref() == Some(path)),
            _ => None,
        };
        let title = if let Some(c) = thread {
            let root = c.parent_id.as_ref().unwrap_or(&c.id);
            for entry in comments
                .iter()
                .filter(|c| c.id == *root || c.parent_id.as_ref() == Some(root))
            {
                add(format!(
                    "{}: {}",
                    entry.author.as_deref().unwrap_or("-"),
                    entry.text
                ));
            }
            "Comment thread"
        } else {
            for note in self.doc.notes() {
                if let DocHit::Note { kind, id } = hit {
                    if (*kind, *id) != (note.kind, note.id) {
                        continue;
                    }
                }
                add(format!(
                    "{:?} {}  {}",
                    note.kind, note.display_mark, note.text
                ));
            }
            "Notes"
        };
        render_section_header(buf, Rect { height: 1, ..pane }, title, true, fs);
        if lines.is_empty() {
            lines.push("No notes or comments".into());
        }
        self.inspector_scroll = self
            .inspector_scroll
            .min(lines.len().saturating_sub(usize::from(height - 1)));
        for (row, line) in (pane.y + 1..pane.bottom()).zip(lines.iter().skip(self.inspector_scroll))
        {
            buf.set_stringn(pane.x + 1, row, line, usize::from(pane.width - 2), fs.body);
        }
        body
    }

    pub fn draw(&mut self, frame: &mut Frame<'_>) {
        let area = frame.area();
        if self.last_area != area {
            self.reset_dividers();
            self.last_area = area;
        }
        self.drawer_hit = Rect::ZERO;
        self.drawer_area = Rect::ZERO;
        self.inspector_hit = Rect::ZERO;
        self.bar_open_hit = None;
        self.drawer_hits.clear();
        self.canvas_area = Rect::ZERO;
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

        let body = self.draw_inspector(frame.buffer_mut(), body, &fs);
        let canvas = match self.drawer {
            Some(drawer) => {
                let [side, canvas] = Layout::horizontal([
                    Constraint::Length(
                        self.drawer_width
                            .unwrap_or_else(|| DRAWER_WIDTH.min(body.width / 2))
                            .min(body.width.saturating_sub(4)),
                    ),
                    Constraint::Min(1),
                ])
                .areas(body);
                self.draw_drawer(frame.buffer_mut(), side, drawer, &fs);
                canvas
            }
            None => body,
        };
        self.canvas_area = canvas;
        let mut render = |app: &mut Self| {
            frame.render_stateful_widget(
                DocViewer::from_document(&app.doc, app.styles.tokens())
                    .selected_path(app.cursor_path.as_deref())
                    .revision_mode(app.revision_mode),
                canvas,
                &mut app.state,
            );
        };
        render(self);
        if let Some(target) = self.scroll_target.take() {
            // Use actual wrapped lines, including partially visible paragraphs in table cells.
            let paras = self.paras();
            let mut visible = canvas
                .rows()
                .flat_map(|row| row.columns())
                .filter_map(|cell| {
                    let DocHit::BlockPath(path) = self.state.hit_test(cell.x, cell.y)? else {
                        return None;
                    };
                    paras.iter().any(|p| p.path == *path).then_some(path)
                });
            self.cursor_path = match target {
                ScrollTarget::FirstVisible => visible.next(),
                ScrollTarget::LastVisible => visible.next_back(),
            }
            .cloned();
            if self.cursor_path.is_some() {
                render(self);
            } else {
                self.status = Some("No editable paragraph in view".into());
            }
        }

        if let Some(x) = self.draw_footer(frame.buffer_mut(), footer, &fs) {
            frame.set_cursor_position((x, footer.y));
        }
        if let Some(d) = &mut self.form_dialog {
            d.render(frame.buffer_mut(), area, &fs);
        }
        if let Some(t) = &mut self.theme_picker {
            self.theme_hits.clear();
            let (card, filter, cursor) =
                canvas::draw_theme(t, area, frame.buffer_mut(), &fs, |r, i| {
                    self.theme_hits.push(r, i)
                });
            (self.theme_card, self.theme_filter) = (card, filter);
            if let Some(at) = cursor {
                frame.set_cursor_position(at);
            }
        }
        if self.help {
            let cfg = HelpModalConfig {
                title: "docx keys",
                ..HelpModalConfig::default()
            };
            render_help_modal(frame.buffer_mut(), area, &KEYMAP, &cfg, &self.styles);
        }
        if let Some(menu) = &self.menu {
            render_context_menu(frame.buffer_mut(), area, &menu.state, &self.styles);
        }
    }

    fn revision_label(&self) -> &'static str {
        match self.revision_mode {
            RevisionViewMode::AllMarkup => "all markup",
            RevisionViewMode::Final => "final",
            RevisionViewMode::Original => "original",
        }
    }

    /// File name, `[modified]`, `[track]`, `[signed]`, `[protected: ...]`, then paragraph / table / revision / comment
    /// counts.
    fn draw_bar(&mut self, buf: &mut Buffer, bar: Rect, fs: &FrameStyles) {
        fill_surface(buf, bar, fs.bar);
        let o = self.doc.outline();
        let room = |x: u16| usize::from(bar.right().saturating_sub(x));
        let name = format!(" {} ", sanitize_terminal_inline(&self.name));
        let (mut x, _) = buf.set_stringn(bar.x, bar.y, &name, room(bar.x), fs.active_pill);
        self.bar_open_hit = Some(Rect::new(bar.x, bar.y, x - bar.x, 1));
        if self.dirty {
            x = buf
                .set_stringn(x + 1, bar.y, "[modified]", room(x + 1), fs.accent)
                .0;
        }
        if self.effective_track_changes() {
            x = buf
                .set_stringn(x + 1, bar.y, "[track]", room(x + 1), fs.accent)
                .0;
        }
        if self.revision_mode != RevisionViewMode::AllMarkup {
            let badge = format!("[{}]", self.revision_label());
            x = buf
                .set_stringn(x + 1, bar.y, badge, room(x + 1), fs.accent)
                .0;
        }
        if o.digitally_signed {
            x = buf
                .set_stringn(x + 1, bar.y, "[signed]", room(x + 1), fs.accent)
                .0;
        }
        if let Some(protection) = &o.protection {
            let badge = format!("[protected: {}]", ops::protection_label(protection));
            x = buf
                .set_stringn(x + 1, bar.y, &badge, room(x + 1), fs.accent)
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
        self.drawer_hit = divider_hit_rect(divider_x, area.y, area.height, 0);
        paint_vertical_divider(
            buf,
            divider_x,
            area.y,
            area.height,
            self.divider.active_id() == Some(Divider::Drawer),
            fs,
        );
        let inner = Rect {
            width: area.width.saturating_sub(1),
            ..area
        };
        self.drawer_area = inner;
        let items: Vec<String> = match drawer {
            Drawer::Files => self
                .file_picker
                .iter()
                .flat_map(|p| p.matches())
                .map(|e| e.name.clone())
                .collect(),
            Drawer::Bookmarks => self
                .doc
                .bookmarks()
                .iter()
                .map(|b| format!("{}  {}", b.name, b.text))
                .collect(),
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
                    let indent = if c.parent_id.is_some() { "  " } else { "" };
                    let state = if c.resolved { "[resolved] " } else { "" };
                    format!("{indent}{state}#{} {author}: {}", c.id, c.text)
                })
                .collect(),
            Drawer::Revisions => self
                .doc
                .revisions()
                .iter()
                .map(|r| {
                    use RevisionKind::*;
                    let kind = match r.kind {
                        Insert | ParagraphMarkInsert | TableRowInsert => "ins",
                        Delete | ParagraphMarkDelete | TableRowDelete => "del",
                        MoveFrom | MoveTo => "move",
                        _ => "fmt",
                    };
                    format!("{kind} {}: {}", r.author.as_deref().unwrap_or("-"), r.text)
                })
                .collect(),
        };
        let title = match drawer {
            Drawer::Files
                if self
                    .file_picker
                    .as_ref()
                    .is_some_and(|p| p.mode == FilePickerMode::Search) =>
            {
                format!("Search {}", items.len())
            }
            Drawer::Files => format!("Files {}", items.len()),
            Drawer::Bookmarks => format!("Bookmarks {}", items.len()),
            Drawer::Outline => format!("Outline {}", items.len()),
            Drawer::Comments => format!("Comments {}", items.len()),
            Drawer::Revisions => format!("Revisions {}", items.len()),
        };
        render_section_header(buf, Rect { height: 1, ..inner }, &title, true, fs);

        let rows = usize::from(inner.height.saturating_sub(1));
        let selected = self
            .file_picker
            .as_ref()
            .map_or(self.selected, |p| p.selected);
        self.drawer_offset = selection_offset(selected, items.len(), rows, self.drawer_offset);
        let width = usize::from(inner.width.saturating_sub(2));
        let visible = items.iter().enumerate().skip(self.drawer_offset);
        for (y, (idx, item)) in (inner.y + 1..inner.bottom()).zip(visible) {
            let row = Rect::new(inner.x, y, inner.width, 1);
            let style = if idx == selected {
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

    /// The footer prompt: a label, then the window of the text that keeps the caret in view. A
    /// tab and a line break each show as one cell. Returns the caret column.
    fn draw_prompt(&self, p: &Prompt, buf: &mut Buffer, footer: Rect, fs: &FrameStyles) -> u16 {
        let what = match p.kind {
            PromptKind::FileSearch => "file search",
            PromptKind::Edit => "edit",
            PromptKind::Insert => "new paragraph",
            PromptKind::SaveAs => "save as",
            PromptKind::Comment => "comment",
            PromptKind::Reply(_) => "reply",
        };
        let ime = if self.hangul_mode { "한 " } else { "" };
        let label = format!(" {ime}{what}: ");
        let width = usize::from(footer.width);
        let (x0, _) = buf.set_stringn(footer.x, footer.y, &label, width, fs.accent);
        let shown = |c: char| match c {
            '\t' => '→',
            '\n' => '↵',
            c if c.is_control()
                || (p.kind == PromptKind::FileSearch
                    && sanitize_terminal_inline(c.encode_utf8(&mut [0; 4])).is_empty()) =>
            {
                '·'
            }
            c => c,
        };
        let cells = |c: char| shown(c).width().unwrap_or(0) as u16;
        // One cell stays free for the caret after the last character.
        let room = footer.right().saturating_sub(x0 + 1);
        let (mut start, mut used) = (p.caret, 0);
        while start > 0 && used + cells(p.text[start - 1]) <= room {
            start -= 1;
            used += cells(p.text[start]);
        }
        let (mut x, mut caret_x) = (x0, x0);
        for (i, &c) in p.text.iter().enumerate().skip(start) {
            if x + cells(c) > footer.right() {
                break;
            }
            if i == p.caret {
                caret_x = x;
            }
            buf.set_string(x, footer.y, shown(c).to_string(), fs.body);
            x += cells(c);
        }
        if p.caret == p.text.len() {
            caret_x = x;
        }
        caret_x.min(footer.right().saturating_sub(1))
    }

    /// Search input, prompt, last status or the active query on the left, key hints on the
    /// right. Returns the caret column while something is being typed.
    fn draw_footer(&self, buf: &mut Buffer, footer: Rect, fs: &FrameStyles) -> Option<u16> {
        fill_surface(buf, footer, fs.bar);
        let width = usize::from(footer.width);
        if let Some(query) = &self.search_input {
            let text = format!(" /{}", sanitize_terminal_inline(query));
            let (x, _) = buf.set_stringn(footer.x, footer.y, &text, width, fs.body);
            return Some(x.min(footer.right().saturating_sub(1)));
        }
        if let Some(prompt) = &self.prompt {
            return Some(self.draw_prompt(prompt, buf, footer, fs));
        }
        if let Some(confirm) = &self.confirm {
            let text = match confirm {
                Confirm::OpenConfirm(path) => open_confirmation(path),
                Confirm::ReloadConfirm => {
                    studio_collab::reload_question(self.external_change).into()
                }
                Confirm::OverwriteExternal => {
                    " File changed on disk — o overwrite, F10 reload, Esc cancel".into()
                }
                Confirm::OverwriteSaveAs(path) => format!(
                    " {} exists — y replaces it, any other key keeps it",
                    sanitize_terminal_inline(&ops::shown(path))
                ),
            };
            buf.set_stringn(footer.x, footer.y, text, width, fs.accent);
            return None;
        }
        if self.quit_armed {
            let text = match self.read_only {
                Some(_) => " Unsaved edits: F6 returns to canvas to save, q again discards them",
                None => " Unsaved edits: Ctrl+S saves, q again discards them",
            };
            buf.set_stringn(footer.x, footer.y, text, width, fs.accent);
            return None;
        }
        let mut x = footer.x;
        let notice = self.status.as_deref().or(self.read_only.as_deref());
        if let Some(status) = notice.or(self.external_change.then_some(CHANGED)) {
            let text = format!(" {}", sanitize_terminal_inline(status));
            x = buf
                .set_stringn(footer.x, footer.y, &text, width, fs.accent)
                .0;
        } else if let Some(picker) = &self.file_picker {
            let preview = picker
                .selected_preview()
                .unwrap_or_else(|| "No matching files".into());
            x = buf
                .set_stringn(
                    footer.x,
                    footer.y,
                    preview,
                    width.saturating_sub(54).max(width / 3),
                    fs.muted,
                )
                .0;
        } else if !self.state.search_query.is_empty() {
            let total = self.state.total_matches;
            let count = match self.state.active_match {
                Some(i) => format!("{}/{total}", i + 1),
                None => total.to_string(),
            };
            let text = format!(
                " /{}  {count} matches",
                sanitize_terminal_inline(&self.state.search_query)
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
            if self.inspector.is_some() {
                &[
                    &[("↑ ↓", "scroll"), ("Esc", "close inspector")],
                    &[("Esc", "close")],
                ]
            } else if self.drawer == Some(Drawer::Files) {
                &[
                    &[
                        ("Tab", "mode"),
                        ("/", "search"),
                        ("r", "index"),
                        ("Enter", "open"),
                        ("Esc", "close"),
                    ],
                    &[("/", "search"), ("Esc", "close")],
                    &[("Esc", "close")],
                ]
            } else if self.drawer == Some(Drawer::Comments) {
                &[
                    &[
                        ("a", "add"),
                        ("r", "reply"),
                        ("x", "resolve/reopen"),
                        ("d", "delete"),
                    ],
                    HINTS_SHORT,
                ]
            } else if self.drawer == Some(Drawer::Revisions) {
                &[&[("a/x", "accept/reject"), ("A/X", "all")], HINTS_SHORT]
            } else if self.can_switch_canvas {
                &[
                    HINTS_FULL_CANVAS,
                    &[
                        ("F6", "canvas"),
                        ("Shift+I", "inspect"),
                        ("?", "help"),
                        ("q", "quit"),
                    ],
                    HINTS_SHORT_CANVAS,
                ]
            } else {
                &[
                    HINTS_FULL,
                    &[("Shift+I", "inspect"), ("?", "help"), ("q", "quit")],
                    HINTS_SHORT,
                ]
            },
            fs.keycap,
            fs.muted,
            fs.rule,
        );
        None
    }
}

impl Studio for App {
    fn file(&self) -> Option<&Path> {
        self.path.as_deref()
    }
    fn unsaved(&self) -> bool {
        self.dirty
    }
    fn busy(&self) -> Option<&'static str> {
        if self.dirty {
            Some("dirty")
        } else {
            self.has_active_interaction()
                .then_some("active_interaction")
        }
    }
    /// The paragraph with the cursor.
    fn selection(&self) -> serde_json::Value {
        let paras = self.paras();
        match self.cursor_index().and_then(|idx| paras.get(idx)) {
            Some(p) => {
                let mut range = serde_json::json!({
                    "target": p.path, "start_char": 0, "end_char": p.text.chars().count()
                });
                if let Some(id) = &p.para_id {
                    range["para_id"] = serde_json::json!(id);
                }
                serde_json::json!({
                    "kind": "docx_range", "ranges": [range], "text_preview": p.text
                })
            }
            None => serde_json::json!({ "kind": "none", "reason": "no_cursor" }),
        }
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
        self.reload(false)
    }
    fn go_to(&mut self, target: &str) -> Result<String, &'static str> {
        let path = studio_collab::resolve_target(&self.doc, target)?;
        let moved = self.can_show(&path) && self.select_at(&path);
        moved.then_some(path).ok_or("not_found")
    }
    fn say(&mut self, status: String) {
        self.status = Some(status);
    }
}

/// Runs the text editor until quit or `F6`.
fn run_text(app: &mut App, _guard: &TerminalGuard, live: &mut LiveStudio) -> Result<()> {
    let mut terminal = open_resilient_stdout()?;
    terminal.clear()?;
    let mut burst = PasteBurstDetector::new();
    let mut needs_draw = true;
    live.enter();
    while !app.quit && !app.switch_to_canvas {
        needs_draw |= app.poll_file_scan();
        if needs_draw {
            terminal.draw(|frame| app.draw(frame))?;
        }
        // Keys that have arrived act on the document they were typed for.
        if burst.is_empty() && !event::poll(Duration::ZERO)? && live.tick(app) {
            needs_draw = true;
            continue;
        }
        // Without framing, a d arriving after the Enter timeout is indistinguishable from a command.
        let ready = if burst.is_empty() {
            live.wait(
                Duration::from_millis(studio_collab::IDLE_POLL_MS),
                event::poll,
            )?
        } else {
            event::poll(Duration::from_millis(16))?
        };
        let event = ready.then(event::read).transpose()?;
        if event.is_none() && burst.is_empty() {
            needs_draw = false;
            continue;
        }
        if let Some(event) = &event {
            live.observe(event);
        }
        if cfg!(windows) {
            app.dispatch_unframed(&mut burst, event);
        } else if let Some(event) = event {
            app.handle_event(event);
        }
        needs_draw = burst.is_empty();
    }
    Ok(())
}

/// Restore the text cursor on F6, keeping the outgoing Canvas state for a read-only visit.
pub fn apply_text_return_to_view_state(
    view_state: &mut Option<canvas::CanvasViewState>,
    app: &App,
) {
    if app.read_only.is_some() {
        return;
    }
    let vs = view_state.get_or_insert_with(canvas::CanvasViewState::default);
    if vs.theme_id != app.theme_id {
        vs.theme_id.clone_from(&app.theme_id);
        vs.dark_paper = !app.styles.tokens().is_light;
    }
    if app.doc_replaced || !app.undo.is_empty() || vs.disk_stamp != app.disk_stamp {
        vs.selection_anchor = None;
    }
    if app.doc_replaced {
        vs.focus = canvas::Focus::Paragraph(0);
        vs.caret = 0;
        vs.scroll_x_px = 0;
        vs.scroll_y_px = 0;
        vs.fit_page_anchor = 0;
        vs.relative_y = None;
    }
    vs.hangul_mode = app.hangul_mode;
    vs.originally_signed = app.originally_signed;
    vs.track_all_changes = app.track_all_changes;
    (vs.disk_stamp, vs.external_change) = (app.disk_stamp, app.external_change);
    vs.disk.clone_from(&app.disk);
    vs.cursor_path.clone_from(&app.cursor_path);
}

/// Opens `path` (or a blank untitled document) in the WYSIWYG canvas when the terminal draws
/// pixel graphics, otherwise in the text viewer. `F6` switches between the two and carries the
/// document and its unsaved edits across.
pub fn run_interactive(
    path: Option<&Path>,
    force_text_ui: bool,
    author: String,
    hangul_mode: bool,
) -> Result<()> {
    let protocol = Default::default();
    run_interactive_with_protocol(path, force_text_ui, author, hangul_mode, protocol, true)
}

pub fn run_interactive_with_protocol(
    path: Option<&Path>,
    force_text_ui: bool,
    author: String,
    mut hangul_mode: bool,
    protocol: ImageProtocolPreference,
    agent_bridge: bool,
) -> Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        bail!(
            "interactive editor requires a terminal (TTY); use subcommands such as `docx get`, \
             `docx outline`, or pass `--no-open` to `docx new`"
        );
    }
    let mut doc = match path {
        Some(path) => ops::open(path)?,
        None => DocxDocument::create_blank()?,
    };
    let index = DocIndex::open_default().ok();
    if let (Some(index), Some(path)) = (&index, path) {
        let _ = index.record_open(path);
    }
    let mut path = path.map(Path::to_path_buf);
    // Terminal replies need raw mode and no mouse reports (mouse starts off until after probe).
    let guard = TerminalGuard::enter_with_options(TerminalOptions {
        mouse: false,
        focus_change: true,
        ..TerminalOptions::default()
    })?;
    // An explicit --protocol wins over the protocol environment variables, which win over Auto.
    let protocol = effective_cli_protocol_preference(protocol);
    let can_canvas = !force_text_ui && protocol != ImageProtocolPreference::Halfblock;
    let (mut caps, mut tmux) = if can_canvas {
        probe_terminal_graphics_caps_cli_with_passthrough(protocol)
    } else {
        (detect_graphics_caps(protocol), false)
    };
    guard.set_mouse_capture(true)?;
    let theme = builtin_theme("editorial-auto").unwrap_or_else(editorial_dark);

    let mut in_canvas = can_canvas && caps.protocol.is_pixel();
    let mut pending_edits = Vec::new();
    let mut dirty = false;
    let mut view_state: Option<canvas::CanvasViewState> = None;
    // Why the canvas edits could not be applied for the text editor, when they could not.
    let mut text_refused = None;
    let mut live = LiveStudio::new(agent_bridge);
    loop {
        if in_canvas {
            let launch = CanvasLaunch {
                path: path.clone(),
                author: author.clone(),
                caps,
                pending_edits,
                hangul_mode,
                dirty,
                view_state: view_state.take(),
            };
            let index = index.clone();
            match canvas::run_canvas_with_guard(doc, launch, index, &guard, tmux, &mut live)? {
                CanvasExit::Quit => return Ok(()),
                CanvasExit::SwitchToText {
                    doc: returned,
                    path: saved_path,
                    pending_edits: edits,
                    dirty: unsaved,
                    view_state: saved_view,
                } => {
                    doc = returned;
                    path = saved_path;
                    pending_edits = edits;
                    dirty = unsaved;
                    if !pending_edits.is_empty() || doc.has_overlay() {
                        let track = saved_view.track_all_changes;
                        match materialize_for_text(&doc, &pending_edits, &author, track) {
                            Ok(applied) => {
                                doc = applied;
                                pending_edits.clear();
                            }
                            Err(err) => text_refused = Some(err),
                        }
                    }
                    view_state = Some(saved_view);
                    in_canvas = false;
                }
            }
        } else {
            let name = path
                .as_deref()
                .map_or_else(|| UNTITLED.to_string(), file_name);
            let styles = SemanticStyles::new(theme.clone());
            let mut app = App::from_doc(name, doc, styles, can_canvas, dirty);
            app.desktop_enabled = true;
            app.set_index(index.clone());
            app.author.clone_from(&author);
            app.hangul_mode = hangul_mode;
            app.apply_view_state(path, view_state.as_ref());
            if let Some(err) = text_refused.take() {
                app.set_read_only(&err);
            }
            if can_canvas && protocol == ImageProtocolPreference::Auto && !caps.protocol.is_pixel()
            {
                app.pixel_notice();
            }
            loop {
                run_text(&mut app, &guard, &mut live)?;
                if !app.switch_to_canvas {
                    return Ok(());
                }
                let had_mouse = guard.mouse_capture_enabled();
                if had_mouse {
                    guard.set_mouse_capture(false)?;
                }
                let ready = app.retry_canvas(|| {
                    if caps.protocol.is_pixel() {
                        refresh_cell_pixel_size_with_passthrough(&mut caps, tmux);
                    } else {
                        (caps, tmux) = probe_terminal_graphics_caps_cli_with_passthrough(protocol);
                    }
                    caps.protocol
                });
                if had_mouse {
                    guard.set_mouse_capture(true)?;
                }
                if ready {
                    break;
                }
            }
            apply_text_return_to_view_state(&mut view_state, &app);
            (doc, path, dirty, hangul_mode) = (app.doc, app.path, app.dirty, app.hangul_mode);
            in_canvas = true;
        }
    }
}

pub fn run(path: &Path) -> Result<()> {
    run_interactive(Some(path), false, ops::default_author(), false)
}

#[cfg(test)]
mod shell_ux {
    use super::*;
    use bitefoundry_docx::NoteKind;
    use ratatui::{backend::TestBackend, Terminal};

    fn app() -> App {
        let mut app = App::from_doc(
            "test".into(),
            DocxDocument::create_blank().unwrap(),
            SemanticStyles::new(editorial_dark()),
            true,
            false,
        );
        app.handle_key(KeyEvent::from(KeyCode::Char('e')));
        app.paste("first paragraph");
        app.handle_key(KeyEvent::from(KeyCode::Enter));
        app
    }

    fn draw(app: &mut App, width: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(width, 24)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        term.backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect()
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn at(app: &App, hit: DocHit, button: MouseButton) -> MouseEvent {
        let (x, y) = (1..23)
            .flat_map(|y| (0..app.last_area.width).map(move |x| (x, y)))
            .find(|&(x, y)| app.state.hit_test(x, y) == Some(&hit))
            .unwrap();
        mouse(MouseEventKind::Down(button), x, y)
    }

    fn item(app: &App, label: &str) -> MouseEvent {
        let menu = &app.menu.as_ref().unwrap().state;
        let (r, _) = menu
            .item_hit_rects(app.last_area)
            .into_iter()
            .find(|(_, i)| menu.items[*i].label == label)
            .unwrap();
        mouse(MouseEventKind::Down(MouseButton::Left), r.x, r.y)
    }

    #[test]
    fn text_print_uses_the_draft_and_cleans_up_on_open_reload_and_exit() {
        let mut app = app();
        assert!(!app.desktop_enabled);
        let print = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT | KeyModifiers::SHIFT);
        app.handle_key(print);
        let pdf = app.print_files[0].to_path_buf();
        assert!(std::fs::read(&pdf).unwrap().starts_with(b"%PDF"));
        assert!(app.dirty);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.docx");
        std::fs::write(&path, app.doc.source_bytes()).unwrap();
        app.open_file(&path);
        assert!(!pdf.exists());
        app.handle_key(print);
        let pdf = app.print_files[0].to_path_buf();
        app.desktop_enabled = true;
        app.handle_key(KeyEvent::from(KeyCode::F(10)));
        assert!(app.desktop_enabled && !pdf.exists());
        app.open_file(&path);
        assert!(app.desktop_enabled);
        app.desktop_enabled = false;
        app.handle_key(print);
        let pdf = app.print_files[0].to_path_buf();
        drop(app);
        assert!(!pdf.exists());
    }

    #[test]
    fn no_print_handler_offers_the_original_pdf_and_handoff_uses_platform_lifetime() {
        let mut app = app();
        let mut path = PathBuf::new();
        let status = print_draft(
            Some(|p| Err(desktop::DesktopError::NoPrintAssociation(p.to_owned()))),
            &mut app.print_files,
            &mut app.menu,
            |p| {
                path = p.to_owned();
                Ok(())
            },
        );
        assert!(path.exists() && status.contains("No print handler"));
        draw(&mut app, 100);
        app.handle_mouse(item(&app, OPEN_APP));
        assert!(app.status.unwrap().contains(path.to_str().unwrap()));
        let mut handed_off = PathBuf::new();
        print_draft(Some(|_| Ok(())), &mut app.print_files, &mut app.menu, |p| {
            handed_off = p.to_owned();
            Ok(())
        });
        assert_eq!(handed_off.exists(), cfg!(windows));
        drop(app.print_files);
        assert!(!handed_off.exists() && !path.exists());
    }

    #[test]
    fn failed_export_drops_the_temp_path_immediately() {
        let mut file = PathBuf::new();
        let mut files = Vec::new();
        let status = print_draft::<DocHit>(None, &mut files, &mut None, |path| {
            assert!(path.exists());
            assert!(path
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("docx-print-"));
            file = path.to_owned();
            bail!("export error")
        });
        assert!(status.contains("export error") && files.is_empty() && !file.exists());
    }

    #[test]
    fn text_menu_freezes_paragraph_and_blocks_disabled_actions_and_input() {
        let mut app = app();
        app.handle_key(KeyEvent::from(KeyCode::Char('i')));
        assert!(matches!(
            app.prompt.as_ref().unwrap().kind,
            PromptKind::Insert
        ));
        app.paste("second");
        app.handle_key(KeyEvent::from(KeyCode::Enter));
        app.set_cursor(1);
        draw(&mut app, 100);
        let right = at(
            &app,
            DocHit::BlockPath("/body/p[1]".into()),
            MouseButton::Right,
        );
        app.handle_mouse(right);
        assert_eq!(app.cursor_path(), Some("/body/p[2]"));
        assert!(draw(&mut app, 100).contains(OPEN_APP));
        app.handle_mouse(item(&app, OPEN_APP));
        let scroll = app.state.scroll;
        app.handle_key(KeyEvent::from(KeyCode::F(6)));
        app.paste("ignored");
        app.handle_mouse(mouse(MouseEventKind::ScrollDown, 0, 2));
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 0, 3));
        assert_eq!(app.state.scroll, scroll);
        assert!(!app.switch_to_canvas);
        app.handle_mouse(item(&app, "Edit"));
        assert_eq!(app.prompt_text().as_deref(), Some("first paragraph"));
        app.handle_key(KeyEvent::from(KeyCode::Esc));
        app.set_read_only("read only");
        app.handle_mouse(right);
        for label in ["Edit", "Insert after", "Delete paragraph"] {
            app.handle_mouse(item(&app, label));
            assert!(app.menu.is_some() && app.prompt.is_none());
        }
        app.handle_key(KeyEvent::from(KeyCode::Esc));
        assert!(app.menu.is_none() && !app.quit);
        app.handle_mouse(right);
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 0));
        assert!(app.menu.is_none() && app.drawer.is_none());
        app.handle_mouse(right);
        app.handle_mouse(item(&app, "Inspect"));
        assert!(app.inspector.is_some());
    }

    #[test]
    fn text_link_and_revision_actions_wait_for_the_menu_choice() {
        let mut app = app();
        let url = "https://example.org/";
        app.apply(DocEdit::InsertParagraphAfter {
            after_path: Some("/body/p[1]".into()),
            runs: vec![StyledRunInput {
                text: "link".into(),
                hyperlink: Some(url.into()),
                ..Default::default()
            }],
            heading_level: None,
            align: None,
            style_id: None,
            list: None,
        })
        .unwrap();
        draw(&mut app, 100);
        app.status = None;
        app.handle_mouse(at(&app, DocHit::Hyperlink(url.into()), MouseButton::Right));
        assert!(app.status.is_none());
        app.handle_mouse(item(&app, "Follow link"));
        assert!(app.status.as_deref().unwrap().contains(url));
        app.track_all_changes = true;
        app.set_cursor(0);
        app.handle_key(KeyEvent::from(KeyCode::Char('e')));
        app.paste(" change");
        app.handle_key(KeyEvent::from(KeyCode::Enter));
        draw(&mut app, 100);
        let id = app.doc.revisions()[0].id.clone();
        let right = at(&app, DocHit::Revision(id.clone()), MouseButton::Right);
        app.handle_mouse(right);
        assert_eq!(app.drawer, None);
        app.handle_mouse(item(&app, "Accept"));
        assert!(app.doc.revisions().iter().all(|r| r.id != id));
    }

    #[test]
    fn divider_drag_and_inspector_focus_follow_size_and_escape() {
        let mut app = app();
        app.toggle(Drawer::Outline);
        draw(&mut app, 100);
        let x = app.drawer_hit.x;
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x, 5));
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), x + 7, 5));
        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), x + 7, 5));
        draw(&mut app, 100);
        assert_eq!(app.drawer_hit.x, x + 7);
        app.handle_key(KeyEvent::new(KeyCode::Char('I'), KeyModifiers::SHIFT));
        draw(&mut app, 100);
        let y = app.inspector_hit.y;
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 10, y));
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 10, y - 3));
        draw(&mut app, 100);
        assert_eq!(app.inspector_hit.y, y - 3);
        draw(&mut app, 90);
        assert!(!app.divider.is_dragging());
        app.handle_key(KeyEvent::from(KeyCode::Esc));
        assert!(app.inspector.is_none() && app.inspector_hit.is_empty() && !app.quit);
        app.handle_key(KeyEvent::from(KeyCode::Char('I')));
        assert!(app.inspector.is_some());
        app.handle_key(KeyEvent::from(KeyCode::Char('I')));
        assert!(app.inspector.is_none());
    }

    #[test]
    fn note_click_and_comment_menu_inspect_the_picked_thread() {
        let mut app = app();
        app.apply(DocEdit::AddNote {
            kind: NoteKind::Footnote,
            path: "/body/p[1]".into(),
            at_char: Some(2),
            text: "Note text".into(),
        })
        .unwrap();
        draw(&mut app, 110);
        let note = DocHit::Note {
            kind: NoteKind::Footnote,
            id: app.doc.notes()[0].id,
        };
        app.handle_mouse(at(&app, note.clone(), MouseButton::Left));
        assert_eq!(app.inspector, Some(note));
        assert!(draw(&mut app, 110).contains("Note text"));
        app.handle_key(KeyEvent::from(KeyCode::Esc));
        app.apply(DocEdit::AddComment {
            start_path: "/body/p[1]".into(),
            start_char: None,
            end_path: None,
            end_char: None,
            text: "Question".into(),
        })
        .unwrap();
        let id = app.doc.comments()[0].id.clone();
        app.apply(DocEdit::ReplyComment {
            parent_id: id,
            text: "Answer".into(),
        })
        .unwrap();
        app.toggle(Drawer::Comments);
        draw(&mut app, 110);
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Right), 4, 3));
        assert_eq!(app.selected, 0);
        app.handle_mouse(item(&app, "Inspect"));
        let text = draw(&mut app, 110);
        assert!(text.matches("Question").count() >= 2 && text.matches("Answer").count() >= 2);
    }

    #[test]
    fn theme_picker_takes_paste_clicks_on_its_filter_and_closes_on_a_backdrop_click() {
        let mut app = app();
        let initial = app.theme_id.clone();
        app.dispatch_command(Cmd::Theme);
        draw(&mut app, 100);
        app.handle_mouse(mouse(MouseEventKind::ScrollDown, 50, 12));
        assert_ne!(app.theme_id, initial);
        let filter = app.theme_filter;
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            filter.x + 1,
            filter.y,
        ));
        assert!(app.theme_picker.as_ref().unwrap().filter_active);
        app.paste("zzzz");
        assert!(draw(&mut app, 100).contains("No matching themes"));
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 0));
        assert!(app.theme_picker.is_none() && app.theme_id == initial);
    }

    #[test]
    fn a_refused_form_stays_open_and_a_read_only_menu_offers_only_what_runs() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app();
        app.dispatch_command(Cmd::ExportMarkdown);
        let d = app.form_dialog.as_mut().unwrap();
        d.preset("Output", &dir.path().display().to_string());
        let out = d.submit();
        app.submitted(out);
        let d = app.form_dialog.as_ref().expect("the form stays open");
        let error = d.fields[d.focus].error.as_deref().unwrap_or_default();
        assert!(error.contains("refusing invalid output"), "{error}");
        app.handle_key(KeyEvent::from(KeyCode::Esc));
        assert!(app.form_dialog.is_none());
        app.set_read_only("test");
        app.handle_key(KeyEvent::from(KeyCode::F(9)));
        let items = &app.menu.as_ref().unwrap().state.items;
        let enabled: Vec<_> = items
            .iter()
            .filter(|i| i.enabled)
            .map(|i| &*i.label)
            .collect();
        assert_eq!(enabled, ["Bookmarks", "Theme"]);
    }

    #[test]
    fn save_as_asks_before_replacing_another_file_and_refuses_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app();
        let new = dir.path().join("new.docx");
        app.save_as(&new.display().to_string());
        assert!(new.is_file() && app.confirm.is_none());
        let other = dir.path().join("other.docx");
        std::fs::write(&other, b"keep").unwrap();
        app.save_as(&other.display().to_string());
        assert!(matches!(app.confirm, Some(Confirm::OverwriteSaveAs(_))));
        app.handle_key(KeyEvent::from(KeyCode::Char('y')));
        assert!(app.confirm.is_none() && std::fs::read(&other).unwrap() != b"keep");
        app.save_as(&dir.path().display().to_string());
        let status = app.status.clone().unwrap_or_default();
        assert!(
            app.confirm.is_none() && status.contains("refusing invalid output"),
            "{status}"
        );
    }
}
