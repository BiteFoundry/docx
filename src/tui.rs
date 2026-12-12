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
    detect_graphics_caps_auto, probe_terminal_graphics_caps, ImageProtocolPreference,
};
use bitefoundry_runtime::{sanitize_terminal_inline, watch::FileStamp};
use bitefoundry_theme::{builtin_theme, editorial_dark, SemanticStyles};
use bitefoundry_tui_chrome::{
    fill_surface, is_actionable_key, normalize_ime_key, open_resilient_stdout,
    paint_vertical_divider, printable_text_char, render_help_modal, render_responsive_keycap_hints,
    render_section_header, selection_offset, truncate_width, ActionDescriptor, ActionRegistry,
    FrameStyles, HangulComposer, HelpModalConfig, TerminalGuard, TerminalOptions,
};
use bitefoundry_tui_mouse::HitMap;
use ratatui::{
    buffer::Buffer,
    crossterm::event::{
        self, Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    },
    layout::{Constraint, Layout, Rect},
    Frame,
};
use unicode_width::UnicodeWidthChar;

use crate::{
    canvas::{
        self,
        layout::runs_from_paragraph,
        picker::{open_confirmation, FilePicker, FilePickerMode},
        CanvasExit, CanvasLaunch,
    },
    index::DocIndex,
    ops,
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

static ACTIONS: [ActionDescriptor<u8, ()>; 24] = [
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
    ("d", "delete"),
    ("^S", "save"),
    ("F10", "reload"),
    ("v", "revisions"),
    ("/", "search"),
    ("?", "help"),
    ("q", "quit"),
];
const HINTS_SHORT: &[(&str, &str)] = &[("?", "help"), ("q", "quit")];
const HINTS_FULL_CANVAS: &[(&str, &str)] = &[
    ("F6", "canvas"),
    ("e", "edit"),
    ("i", "insert"),
    ("d", "delete"),
    ("^S", "save"),
    ("F10", "reload"),
    ("v", "revisions"),
    ("/", "search"),
    ("?", "help"),
    ("q", "quit"),
];
const HINTS_SHORT_CANVAS: &[(&str, &str)] = &[("F6", "canvas"), ("?", "help"), ("q", "quit")];

const UNTITLED: &str = "untitled";

const DRAWER_WIDTH: u16 = 36;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drawer {
    Files,
    Outline,
    Comments,
    Revisions,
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
}

/// One-line footer input for editing and saving.
struct Prompt {
    kind: PromptKind,
    text: Vec<char>,
    caret: usize,
}

/// Every paragraph of `blocks` in document order, table cells and nested tables included.
fn paragraphs<'a>(blocks: &'a [BodyBlock], out: &mut Vec<&'a ParagraphData>) {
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
    name: String,
    doc: DocxDocument,
    pub state: DocViewState,
    pub revision_mode: RevisionViewMode,
    pub drawer: Option<Drawer>,
    file_picker: Option<FilePicker>,
    index: Option<DocIndex>,
    bar_open_hit: Option<Rect>,
    pub(crate) doc_replaced: bool,
    /// Selected heading, comment or revision.
    pub selected: usize,
    drawer_offset: usize,
    /// Query being typed after `/`; `None` when not typing.
    pub search_input: Option<String>,
    pub help: bool,
    drawer_hits: HitMap<usize>,
    styles: SemanticStyles,
    pub quit: bool,
    /// `F6` returns to the WYSIWYG canvas; false on terminals without pixel graphics.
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
    prompt: Option<Prompt>,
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
            path: None,
            author: ops::default_author(),
            cursor_path,
            prompt: None,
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
            name,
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
        if let Some(view) = view {
            if let Some(cp) = view.cursor_path.as_deref() {
                self.select_at(cp);
            }
            self.track_all_changes = view.track_all_changes;
            (self.disk_stamp, self.external_change) = (view.disk_stamp, view.external_change);
        } else {
            self.disk_stamp = self.path.as_deref().and_then(FileStamp::capture);
            self.external_change = false;
        }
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

    /// Puts the cursor on the paragraph at `path`, or the first one inside it.
    fn select_at(&mut self, path: &str) {
        let inside = format!("{path}/");
        let found = |p: &&ParagraphData| p.path == path || p.path.starts_with(&inside);
        if let Some(idx) = self.paras().iter().position(found) {
            self.set_cursor(idx);
        }
    }

    /// Applies `edit` as one undo step. When the engine refuses it (a protected document, a
    /// stale path), nothing changes and the footer says why.
    fn apply(&mut self, edit: DocEdit) -> Option<EditOutcome> {
        let opts = edit_options(&self.author, self.effective_track_changes());
        let applied = self
            .doc
            .apply_edits_bytes(&[edit], &opts)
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
            PromptKind::SaveAs => self.save_to(PathBuf::from(text.trim())),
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
                self.doc = doc;
                self.path = Some(path.to_owned());
                self.name = file_name(path);
                self.state = DocViewState::new();
                self.set_cursor(0);
                self.disk_stamp = FileStamp::capture(path);
                self.undo.clear();
                self.redo.clear();
                self.dirty = false;
                self.external_change = false;
                self.doc_replaced = true;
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
        match ops::write_replacing(&path, self.doc.source_bytes()) {
            Ok(()) => {
                self.dirty = false;
                self.disk_stamp = FileStamp::capture(&path);
                self.external_change = false;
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
        if self.external_change {
            return false;
        }
        let Some(now) = self.path.as_deref().and_then(FileStamp::capture) else {
            return false;
        };
        if Some(now) != self.disk_stamp {
            self.disk_stamp = Some(now);
            self.external_change = true;
            self.status = Some("File changed on disk — F10 reloads".into());
            return true;
        }
        false
    }

    fn reload(&mut self, confirmed: bool) {
        let Some(path) = &self.path else {
            self.status = Some("Nothing to reload: the document has no file yet".into());
            return;
        };
        if self.dirty && !confirmed {
            self.confirm = Some(Confirm::ReloadConfirm);
            return;
        }
        match ops::open(path) {
            Ok(doc) => {
                self.disk_stamp = FileStamp::capture(path);
                self.status = Some(format!("Reloaded {}", ops::shown(path)));
                let idx = self.cursor_index().unwrap_or(0);
                self.doc = doc;
                self.set_cursor(self.cursor_index().unwrap_or(idx));
                self.clamp_drawer();
                self.undo.clear();
                self.redo.clear();
                self.dirty = false;
                self.external_change = false;
            }
            Err(err) => self.status = Some(format!("Reload failed: {err:#}")),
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
            Some(Drawer::Outline) => self.doc.outline().headings.len(),
            Some(Drawer::Comments) => self.doc.comments().len(),
            Some(Drawer::Revisions) => self.doc.revisions().len(),
            None => 0,
        }
    }

    fn clamp_drawer(&mut self) {
        self.selected = self.selected.min(self.drawer_len().saturating_sub(1));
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
                (Confirm::ReloadConfirm, KeyCode::Char('y' | 'Y')) => self.reload(true),
                (Confirm::OverwriteExternal, KeyCode::Char('o' | 'O')) => {
                    if let Some(path) = self.path.clone() {
                        self.save_to(path);
                    }
                }
                (Confirm::OverwriteExternal, KeyCode::F(10)) => self.reload(false),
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
        match key.code {
            KeyCode::Char('s') if ctrl => match self.path.clone() {
                Some(path) => {
                    self.check_external_change();
                    if self.external_change {
                        self.confirm = Some(Confirm::OverwriteExternal);
                    } else {
                        self.save_to(path);
                    }
                }
                None => self.open_prompt(PromptKind::SaveAs),
            },
            KeyCode::Char('z') if ctrl => self.undo_redo(true),
            KeyCode::Char('y') if ctrl => self.undo_redo(false),
            KeyCode::Char(_) if ctrl => {}
            // Unsaved edits are lost on quit, so the first `q` only asks and `Esc` never quits.
            KeyCode::Char('q') if self.dirty && !quit_armed => self.quit_armed = true,
            KeyCode::Esc if self.dirty => {}
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::F(6) if self.can_switch_canvas => self.switch_to_canvas = true,
            KeyCode::F(10) => self.reload(false),
            KeyCode::Char('?') => self.help = true,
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
            KeyCode::Char(ch @ ('a' | 'r' | 'x' | 'd' | 'A' | 'X'))
                if in_drawer && self.read_only.is_none() =>
            {
                self.drawer_action(ch)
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
            KeyCode::PageDown => self.state.page_down(),
            KeyCode::PageUp => self.state.page_up(),
            KeyCode::Home | KeyCode::Char('g') => self.state.scroll = 0,
            KeyCode::End | KeyCode::Char('G') => self.state.scroll_down(usize::MAX),
            _ => {}
        }
    }

    /// Pasted text goes into the search query or the footer prompt while typing one. Paragraph
    /// text keeps its tabs and line breaks; a file name is the first line.
    pub fn paste(&mut self, text: &str) {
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
        if self.help
            || self.search_input.is_some()
            || self.prompt.is_some()
            || self.confirm.is_some()
        {
            return;
        }
        match m.kind {
            MouseEventKind::ScrollDown => self.state.scroll_down(3),
            MouseEventKind::ScrollUp => self.state.scroll_up(3),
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
                    Some(DocHit::Hyperlink(target)) => {
                        if let Some(name) = target.strip_prefix('#') {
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
                        } else {
                            self.status = Some(target);
                        }
                    }
                    Some(DocHit::BlockPath(path)) => self.select_at(&path),
                    None => {}
                }
            }
            _ => {}
        }
    }

    pub fn draw(&mut self, frame: &mut Frame<'_>) {
        let area = frame.area();
        self.bar_open_hit = None;
        self.drawer_hits.clear();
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
            DocViewer::from_document(&self.doc, self.styles.tokens())
                .selected_path(self.cursor_path.as_deref())
                .revision_mode(self.revision_mode),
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
        paint_vertical_divider(buf, divider_x, area.y, area.height, false, fs);
        let inner = Rect {
            width: area.width.saturating_sub(1),
            ..area
        };
        let items: Vec<String> = match drawer {
            Drawer::Files => self
                .file_picker
                .iter()
                .flat_map(|p| p.matches())
                .map(|e| e.name.clone())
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
                    " Unsaved edits — press y to reload from disk, any other key to keep".into()
                }
                Confirm::OverwriteExternal => {
                    " File changed on disk — o overwrite, F10 reload, Esc cancel".into()
                }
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
        if let Some(status) = self.status.as_ref().or(self.read_only.as_ref()) {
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
            if self.drawer == Some(Drawer::Files) {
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
                &[HINTS_FULL_CANVAS, HINTS_SHORT_CANVAS]
            } else {
                &[HINTS_FULL, HINTS_SHORT]
            },
            fs.keycap,
            fs.muted,
            fs.rule,
        );
        None
    }
}

/// Runs the text editor until quit or `F6`.
fn run_text(app: &mut App) -> Result<()> {
    let _guard = TerminalGuard::enter_with_options(TerminalOptions::default())?;
    let mut terminal = open_resilient_stdout()?;
    let mut needs_draw = true;
    while !app.quit && !app.switch_to_canvas {
        needs_draw |= app.poll_file_scan();
        if needs_draw {
            terminal.draw(|frame| app.draw(frame))?;
        }
        let timeout = Duration::from_millis(if app.file_scan_active() { 100 } else { 1000 });
        if !event::poll(timeout)? {
            needs_draw = app.check_external_change();
            continue;
        }
        needs_draw = true;
        match event::read()? {
            Event::Key(key) => app.handle_key(key),
            Event::Mouse(mouse) => app.handle_mouse(mouse),
            Event::Paste(text) => app.paste(&text),
            _ => {}
        }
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
    if app.doc_replaced {
        vs.focus = canvas::Focus::Paragraph(0);
        vs.caret = 0;
        vs.scroll_x_px = 0;
        vs.scroll_y_px = 0;
    }
    vs.track_all_changes = app.track_all_changes;
    (vs.disk_stamp, vs.external_change) = (app.disk_stamp, app.external_change);
    vs.cursor_path.clone_from(&app.cursor_path);
}

/// Opens `path` (or a blank untitled document) in the WYSIWYG canvas when the terminal draws
/// pixel graphics, otherwise in the text viewer. `F6` switches between the two and carries the
/// document and its unsaved edits across.
pub fn run_interactive(
    path: Option<&Path>,
    force_text_ui: bool,
    author: String,
    mut hangul_mode: bool,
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
    let caps = if force_text_ui {
        detect_graphics_caps_auto()
    } else {
        // The probe reads terminal replies, which needs raw mode and no mouse reports.
        let _guard = TerminalGuard::enter_with_options(TerminalOptions {
            mouse: false,
            ..TerminalOptions::default()
        })?;
        probe_terminal_graphics_caps(ImageProtocolPreference::Auto)
    };
    let can_canvas = !force_text_ui && caps.protocol.is_pixel();
    let theme = builtin_theme("editorial-auto").unwrap_or_else(editorial_dark);

    let mut in_canvas = can_canvas;
    let mut pending_edits = Vec::new();
    let mut dirty = false;
    let mut view_state: Option<canvas::CanvasViewState> = None;
    // Why the canvas edits could not be applied for the text editor, when they could not.
    let mut text_refused = None;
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
            match canvas::run_canvas_with_index(doc, launch, index.clone())? {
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
                    if !pending_edits.is_empty() {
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
            app.set_index(index.clone());
            app.author.clone_from(&author);
            app.hangul_mode = hangul_mode;
            app.apply_view_state(path, view_state.as_ref());
            if let Some(err) = text_refused.take() {
                app.set_read_only(&err);
            }
            run_text(&mut app)?;
            if !app.switch_to_canvas {
                return Ok(());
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
