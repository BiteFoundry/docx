//! Pickers for local documents, installed fonts, paragraph styles and Canvas commands.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use super::{chrome_contract::RibbonCommand, ribbon};
use crate::index::{DocIndex, ScanStats};
use bitefoundry_docx::StyleSummary;
use bitefoundry_runtime::sanitize_terminal_inline;
use cosmic_text::fontdb::Database;
use crossterm::event::{KeyCode, KeyModifiers};

#[derive(Debug)]
pub struct FileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub subtitle: Option<String>,
    pub snippet: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilePickerMode {
    #[default]
    Browse,
    Search,
}

#[derive(Default)]
pub struct FilePicker {
    pub mode: FilePickerMode,
    index: Option<DocIndex>,
    search_entries: Vec<FileEntry>,
    scan_rx: Option<mpsc::Receiver<Result<ScanStats, String>>>,
    scanning: bool,
    pub dir: PathBuf,
    pub entries: Vec<FileEntry>,
    pub query: String,
    pub selected: usize,
    pub error: Option<String>,
}

impl FilePicker {
    pub fn for_path(current_file: Option<&Path>) -> Self {
        Self::for_path_with_index(current_file, None)
    }

    pub fn for_path_with_index(current_file: Option<&Path>, index: Option<DocIndex>) -> Self {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let dir = current_file
            .and_then(Path::parent)
            .filter(|d| !d.as_os_str().is_empty())
            .map_or_else(|| cwd.clone(), |d| cwd.join(d));
        let mut picker = Self {
            index,
            ..Self::default()
        };
        picker.enter_dir(dir);
        if let Some(index) = &picker.index {
            if index.status().is_ok_and(|s| s.doc_count > 0) {
                picker.toggle_mode();
            }
            picker.trigger_index_dir();
        }
        picker
    }

    pub fn toggle_mode(&mut self) {
        self.mode = match self.mode {
            FilePickerMode::Search => FilePickerMode::Browse,
            FilePickerMode::Browse if self.index.is_some() => FilePickerMode::Search,
            FilePickerMode::Browse => {
                self.error = Some("Local document index is unavailable".into());
                return;
            }
        };
        if self.mode == FilePickerMode::Browse {
            self.read_dir();
        } else {
            self.refresh_search();
        }
    }

    pub fn refresh_search(&mut self) {
        if self.mode != FilePickerMode::Search {
            return;
        }
        let Some(index) = &self.index else { return };
        self.search_entries.clear();
        self.error = match index.search(&self.query, None, 50) {
            Ok(hits) => {
                self.search_entries.extend(hits.into_iter().map(|hit| {
                    FileEntry {
                        subtitle: hit.path.parent().map(crate::ops::shown),
                        snippet: (!hit.snippet.is_empty())
                            .then_some(hit.snippet)
                            .or_else(|| (!hit.title.is_empty()).then_some(hit.title)),
                        name: hit.file_name,
                        path: hit.path,
                        is_dir: false,
                    }
                }));
                None
            }
            Err(err) => Some(err.to_string()),
        };
        self.clamp_selected();
    }

    pub fn trigger_index_dir(&mut self) {
        if self.scanning {
            return;
        }
        let Some(index) = self.index.clone() else {
            self.error = Some("Local document index is unavailable".into());
            return;
        };
        let dir = self.dir.clone();
        let (tx, rx) = mpsc::channel();
        self.scan_rx = Some(rx);
        self.scanning = true;
        std::thread::spawn(move || {
            let _ = tx.send(
                index
                    .scan_root(&dir, Some(6))
                    .map_err(|err| err.to_string()),
            );
        });
    }

    pub fn is_scanning(&self) -> bool {
        self.scanning
    }

    pub fn poll_scan(&mut self) -> Option<String> {
        let result = match self.scan_rx.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(err) => Err(err.to_string()),
        };
        self.scan_rx = None;
        self.scanning = false;
        match self.mode {
            FilePickerMode::Browse => self.read_dir(),
            FilePickerMode::Search => self.refresh_search(),
        }
        Some(match result {
            Ok(stats) => format!(
                "Indexed {} docs ({} unchanged)",
                stats.indexed, stats.unchanged
            ),
            Err(err) => {
                let status = format!("Index failed: {}", sanitize_terminal_inline(&err));
                self.error = Some(status.clone());
                status
            }
        })
    }

    pub fn selected_preview(&self) -> Option<String> {
        let text = if self.mode == FilePickerMode::Browse || self.error.is_some() {
            self.location()
        } else {
            let entry = self.search_entries.get(self.selected)?;
            let parent = entry.subtitle.as_deref().unwrap_or_default();
            entry
                .snippet
                .as_ref()
                .map_or_else(|| parent.to_owned(), |s| format!("{s} · {parent}"))
        };
        Some(sanitize_terminal_inline(&text).into_owned())
    }

    pub fn read_dir(&mut self) {
        self.entries.clear();
        self.error = None;
        let entry = |name, path, is_dir| FileEntry {
            name,
            path,
            is_dir,
            subtitle: None,
            snippet: None,
        };
        if let Some(parent) = self.dir.parent() {
            self.entries
                .push(entry("../".into(), parent.to_owned(), true));
        }
        let start = self.entries.len();
        match std::fs::read_dir(&self.dir) {
            Ok(contents) => {
                for item in contents.flatten() {
                    let name = item.file_name().to_string_lossy().into_owned();
                    if name.starts_with('.') || name.starts_with("~$") {
                        continue;
                    }
                    let path = item.path();
                    if path.is_dir() {
                        self.entries.push(entry(format!("{name}/"), path, true));
                    } else if path.extension().is_some_and(|e| {
                        e.eq_ignore_ascii_case("docx") || e.eq_ignore_ascii_case("docm")
                    }) && path.is_file()
                    {
                        self.entries.push(entry(name, path, false));
                    }
                }
                self.entries[start..]
                    .sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase(), e.name.clone()));
            }
            Err(err) => self.error = Some(err.to_string()),
        }
        self.clamp_selected();
    }

    pub fn matches(&self) -> Vec<&FileEntry> {
        if self.mode == FilePickerMode::Search {
            return self.search_entries.iter().collect();
        }
        let needle = self.query.to_lowercase();
        self.entries
            .iter()
            .filter(|e| {
                needle.is_empty() || (e.name != "../" && e.name.to_lowercase().contains(&needle))
            })
            .collect()
    }

    pub fn enter_dir(&mut self, dir: PathBuf) {
        self.dir = dir;
        self.query.clear();
        self.selected = 0;
        self.read_dir();
    }

    pub fn up(&mut self) {
        if let Some(parent) = self.dir.parent() {
            self.enter_dir(parent.to_owned());
        } else {
            self.selected = 0;
        }
    }

    pub fn clamp_selected(&mut self) {
        self.selected = self.selected.min(self.matches().len().saturating_sub(1));
    }

    pub(crate) fn location(&self) -> String {
        let dir = crate::ops::shown(&self.dir);
        match &self.error {
            Some(error) => format!("{error} · {dir}"),
            None => dir,
        }
    }

    /// Navigate within the picker, or hand the selected file to the editor.
    pub fn activate(&mut self, idx: usize) -> Option<PathBuf> {
        let entries = self.matches();
        let entry = entries.get(idx)?;
        let path = entry.path.clone();
        if entry.is_dir {
            self.enter_dir(path);
            None
        } else {
            Some(path)
        }
    }
}

pub(crate) fn open_confirmation(path: &Path) -> String {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    format!(
        " Unsaved edits — press y to open {}, any other key to keep",
        bitefoundry_runtime::sanitize_terminal_inline(&name)
    )
}

/// Korean / English staples listed first when installed.
pub const STAPLES: [&str; 10] = [
    "Malgun Gothic",
    "Batang",
    "Gulim",
    "NanumGothic",
    "Pretendard",
    "Segoe UI",
    "Georgia",
    "Times New Roman",
    "Consolas",
    "D2Coding",
];

/// Installed families, deduplicated: staples in their pinned order, then the rest sorted.
pub fn font_families(db: &Database) -> Vec<String> {
    let all: BTreeSet<&str> = db
        .faces()
        .flat_map(|face| face.families.iter().map(|(name, _)| name.as_str()))
        .collect();
    let pinned = STAPLES.iter().copied().filter(|s| all.contains(s));
    let rest = all.iter().copied().filter(|name| !STAPLES.contains(name));
    pinned.chain(rest).map(str::to_string).collect()
}

/// Families whose name contains `query`, ignoring case.
pub fn filter_families<'a>(families: &'a [String], query: &str) -> Vec<&'a str> {
    let needle = query.to_lowercase();
    families
        .iter()
        .map(String::as_str)
        .filter(|name| name.to_lowercase().contains(&needle))
        .collect()
}

/// Font picker modal state: the typed filter and the highlighted row within the filtered list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FontPicker {
    pub query: String,
    pub selected: usize,
}

/// Paragraph styles the engine adds to a document that lacks them when a paragraph takes one.
pub const BUILT_IN_STYLES: [&str; 10] = [
    "Normal", "Heading1", "Heading2", "Heading3", "Heading4", "Heading5", "Heading6", "Title",
    "Subtitle", "Quote",
];

/// One paragraph or character style the style picker offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyleEntry {
    pub character: bool,
    pub id: String,
    pub name: String,
    pub heading_level: Option<u8>,
}

impl StyleEntry {
    /// The name of the style, with its id when that is another word.
    pub fn label(&self) -> String {
        let kind = if self.character { "C" } else { "P" };
        if self.name == self.id || self.id.is_empty() {
            format!("[{kind}] {}", self.name)
        } else {
            format!("[{kind}] {} ({})", self.name, self.id)
        }
    }
}

/// Style picker modal state: the styles on offer, the typed filter and the highlighted row
/// within the filtered list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StylePicker {
    pub query: String,
    pub selected: usize,
    pub entries: Vec<StyleEntry>,
}

impl StylePicker {
    /// The styles of the document under their own names, then the built-in ones it lacks, with
    /// `current` (or else the default style) highlighted.
    pub fn new(styles: &[StyleSummary], chars: &[StyleSummary], current: Option<&str>) -> Self {
        let key = |s: &str| s.to_ascii_lowercase().replace(' ', "");
        let mut entries: Vec<StyleEntry> = styles
            .iter()
            .map(|s| StyleEntry {
                character: false,
                id: s.id.clone(),
                name: s.name.clone(),
                heading_level: s.heading_level,
            })
            .collect();
        for id in BUILT_IN_STYLES {
            // A localized document keeps `heading 1` under an id of its own.
            let known = |e: &StyleEntry| key(&e.id) == key(id) || key(&e.name) == key(id);
            if !entries.iter().any(known) {
                entries.push(StyleEntry {
                    character: false,
                    id: id.to_string(),
                    name: id.to_string(),
                    heading_level: id.strip_prefix("Heading").and_then(|n| n.parse().ok()),
                });
            }
        }
        entries.extend(chars.iter().map(|s| StyleEntry {
            character: true,
            id: s.id.clone(),
            name: s.name.clone(),
            heading_level: None,
        }));
        entries.push(StyleEntry {
            character: true,
            id: String::new(),
            name: "Clear character style".into(),
            heading_level: None,
        });
        let default = styles.iter().find(|s| s.is_default).map(|s| s.id.as_str());
        let current = current.or(default);
        let selected = current.and_then(|id| entries.iter().position(|e| e.id == id));
        Self {
            query: String::new(),
            selected: selected.unwrap_or(0),
            entries,
        }
    }

    /// Styles whose name or id contains the filter, ignoring case.
    pub fn matches(&self) -> Vec<&StyleEntry> {
        let needle = self.query.to_lowercase();
        let hit = |e: &&StyleEntry| {
            e.name.to_lowercase().contains(&needle) || e.id.to_lowercase().contains(&needle)
        };
        self.entries.iter().filter(hit).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteAction {
    DoubleStrike,
    UnderlineStyle,
    ClearHighlight,
    LetterSpacing,
    EastAsianFont,
    UpsertStyle,
    Defaults,
    List,
    Restart,
    Table,
    Row,
    Cell,
    Properties,
    Protection,
    TrackFile,
    InsertSection,
    DeleteSection,
    Decorations,
    AddBookmark,
    DeleteBookmark,
    Field,
    Refresh,
    InlineImage,
    ReplaceImage,
    InsertTextbox,
    EditTextbox,
    DeleteTextbox,
    DeleteEquation,
    UpdateChart,
    DeleteChart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteDispatch {
    Ribbon(RibbonCommand),
    Key(KeyCode, KeyModifiers),
    Action(PaletteAction),
}

const fn action(
    title: &'static str,
    keywords: &'static str,
    action: PaletteAction,
) -> PaletteEntry {
    PaletteEntry {
        title,
        keywords,
        shortcut: "",
        dispatch: PaletteDispatch::Action(action),
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaletteEntry {
    pub title: &'static str,
    /// Further words to find it by, English and Korean.
    pub keywords: &'static str,
    pub shortcut: &'static str,
    pub dispatch: PaletteDispatch,
}

const fn cmd(
    title: &'static str,
    keywords: &'static str,
    shortcut: &'static str,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> PaletteEntry {
    PaletteEntry {
        title,
        keywords,
        shortcut,
        dispatch: PaletteDispatch::Key(code, modifiers),
    }
}

const N: KeyModifiers = KeyModifiers::NONE;
const C: KeyModifiers = KeyModifiers::CONTROL;
const A: KeyModifiers = KeyModifiers::ALT;
const CS: KeyModifiers = C.union(KeyModifiers::SHIFT);
const AS: KeyModifiers = A.union(KeyModifiers::SHIFT);

#[rustfmt::skip]
pub const COMMANDS: [PaletteEntry; 84] = [
    cmd("Save", "저장 write", "Ctrl+S", KeyCode::Char('s'), C),
    cmd("Save As", "다른이름으로저장 다른 이름 copy", "Ctrl+Shift+S", KeyCode::Char('s'), CS),
    cmd("Open File", "열기 파일 검색 open browse search", "Ctrl+O", KeyCode::Char('o'), C),
    cmd("Export PDF", "내보내기 인쇄 print", "Ctrl+P", KeyCode::Char('p'), C),
    cmd("Reload from disk", "다시불러오기 새로고침 revert refresh", "F10", KeyCode::F(10), N),
    cmd("Find", "찾기 검색 search", "Ctrl+F", KeyCode::Char('f'), C),
    cmd("Find & Replace", "바꾸기 치환 substitute", "Ctrl+H", KeyCode::Char('h'), C),
    cmd("Undo", "실행취소 되돌리기", "Ctrl+Z", KeyCode::Char('z'), C),
    cmd("Redo", "다시실행", "Ctrl+Y", KeyCode::Char('y'), C),
    cmd("Bold", "굵게 볼드", "Ctrl+B", KeyCode::Char('b'), C),
    cmd("Italic", "기울임 이탤릭", "Ctrl+I", KeyCode::Char('i'), C),
    cmd("Underline", "밑줄", "Ctrl+U", KeyCode::Char('u'), C),
    cmd("Strikethrough", "취소선", "Ctrl+Shift+X", KeyCode::Char('x'), CS),
    cmd("Align Left", "왼쪽 정렬", "Ctrl+L", KeyCode::Char('l'), C),
    cmd("Align Center", "가운데 정렬", "Ctrl+E", KeyCode::Char('e'), C),
    cmd("Align Right", "오른쪽 정렬", "Ctrl+R", KeyCode::Char('r'), C),
    cmd("Justify", "양쪽 정렬 맞춤 align", "Ctrl+J", KeyCode::Char('j'), C),
    cmd("Clear Formatting", "서식 지우기 초기화", "Ctrl+Space", KeyCode::Char(' '), C),
    cmd("Style Picker", "스타일 문단 제목 heading", "F7", KeyCode::F(7), N),
    cmd("Font Picker", "글꼴 폰트", "F5", KeyCode::F(5), N),
    cmd("Format Painter", "서식 복사", "Alt+F", KeyCode::Char('f'), A),
    cmd("Text Color", "글자색 색상 colour", "Alt+K", KeyCode::Char('k'), A),
    cmd("Highlight", "형광펜 강조", "Alt+H", KeyCode::Char('h'), A),
    cmd("Line Spacing", "줄간격 줄 간격", "Alt+L", KeyCode::Char('l'), A),
    cmd("Paragraph Box / Tabs", "문단 테두리 음영 탭 border shade", "Alt+B", KeyCode::Char('b'), A),
    cmd("Bullets", "글머리 기호 목록 list", "Alt+U", KeyCode::Char('u'), A),
    cmd("Numbering", "번호 매기기 목록 list", "Alt+1", KeyCode::Char('1'), A),
    cmd("Table", "표 행 열 rows columns cells", "Alt+T", KeyCode::Char('t'), A),
    cmd("Image", "그림 이미지 사진 picture", "Alt+I", KeyCode::Char('i'), A),
    cmd("Hyperlink", "링크 하이퍼링크 url", "Ctrl+K", KeyCode::Char('k'), C),
    cmd("Page Break", "페이지 나누기 쪽", "Ctrl+Enter", KeyCode::Enter, C),
    cmd("Dark Paper", "다크 어두운 야간 night theme", "Alt+D", KeyCode::Char('d'), A),
    cmd("Print View", "인쇄 보기 쪽 페이지 pages", "Alt+V", KeyCode::Char('v'), A),
    cmd("Zoom In", "확대", "Alt+=", KeyCode::Char('='), A),
    cmd("Zoom Out", "축소", "Alt+-", KeyCode::Char('-'), A),
    cmd("Zoom 100%", "배율 원래 크기 reset", "Alt+0", KeyCode::Char('0'), A),
    cmd("Show Invisibles", "조판 부호 숨김 문자 whitespace marks", "F8", KeyCode::F(8), N),
    cmd("Page Setup", "페이지 설정 용지 여백 paper margins", "Alt+G", KeyCode::Char('g'), A),
    cmd("Header / Footer", "머리글 바닥글", "Alt+E", KeyCode::Char('e'), A),
    cmd("Footnote", "각주", "Alt+N", KeyCode::Char('n'), A),
    cmd("Notes", "각주 미주 패널 endnotes", "Alt+Shift+N", KeyCode::Char('n'), AS),
    cmd("Watermark", "워터마크", "Alt+2", KeyCode::Char('2'), A),
    cmd("Equation", "수식 latex math", "Alt+Q", KeyCode::Char('q'), A),
    cmd("Content Controls", "콘텐츠 컨트롤 양식 form", "Alt+4", KeyCode::Char('4'), A),
    cmd("Track Changes", "변경 내용 추적", "Ctrl+Shift+E", KeyCode::Char('e'), CS),
    cmd("Revisions", "변경 내용 검토 accept reject", "Alt+R", KeyCode::Char('r'), A),
    cmd("Markup View", "마크업 simple all none", "Alt+M", KeyCode::Char('m'), A),
    cmd("Outline", "개요 목차 headings", "Alt+O", KeyCode::Char('o'), A),
    cmd("Comments", "메모 댓글", "Alt+C", KeyCode::Char('c'), A),
    cmd("Add Comment", "메모 추가 댓글", "Alt+Shift+C", KeyCode::Char('c'), AS),
    cmd("Stats", "통계 글자수 단어수 word count", "Alt+W", KeyCode::Char('w'), A),
    cmd("Hangul 2-beolsik", "한글 두벌식 korean ime", "F2", KeyCode::F(2), N),
    cmd("Text Viewer", "텍스트 뷰어", "F6", KeyCode::F(6), N),
    cmd("Help", "도움말 단축키 keys", "F1", KeyCode::F(1), N),
    action("Double Strikethrough", "이중 취소선", PaletteAction::DoubleStrike),
    action("Underline Style", "밑줄 종류", PaletteAction::UnderlineStyle),
    action("Clear Highlight", "형광펜 지우기", PaletteAction::ClearHighlight),
    action("Letter Spacing", "자간 글자 간격", PaletteAction::LetterSpacing),
    action("East Asian Font", "동아시아 글꼴 한글", PaletteAction::EastAsianFont),
    action("Upsert Style", "스타일 추가 수정", PaletteAction::UpsertStyle),
    action("Set Document Defaults", "문서 기본값", PaletteAction::Defaults),
    action("List Picker", "목록 종류 번호", PaletteAction::List),
    action("Restart List Numbering", "번호 다시 시작", PaletteAction::Restart),
    action("Table Properties", "표 속성", PaletteAction::Table),
    action("Row Height", "행 높이", PaletteAction::Row),
    action("Cell Margins / NoWrap", "셀 여백 줄 바꿈", PaletteAction::Cell),
    action("Document Properties", "문서 속성 제목 작성자", PaletteAction::Properties),
    action("Set / Clear Protection", "문서 보호 해제", PaletteAction::Protection),
    action("Toggle File Track Revisions", "파일 변경 추적 trackRevisions", PaletteAction::TrackFile),
    action("Insert Section Break", "구역 나누기", PaletteAction::InsertSection),
    action("Delete Section Break", "구역 삭제", PaletteAction::DeleteSection),
    action("Page Decorations", "페이지 장식 배경 테두리 줄 번호", PaletteAction::Decorations),
    action("Add Bookmark", "책갈피 추가", PaletteAction::AddBookmark),
    action("Delete Bookmark", "책갈피 삭제", PaletteAction::DeleteBookmark),
    action("Insert Field", "필드 삽입", PaletteAction::Field),
    action("Refresh Fields", "필드 새로고침 업데이트", PaletteAction::Refresh),
    action("Insert Inline Image", "인라인 그림 삽입", PaletteAction::InlineImage),
    action("Replace Selected Image", "선택 그림 교체", PaletteAction::ReplaceImage),
    action("Insert Textbox", "글상자 삽입 텍스트 상자", PaletteAction::InsertTextbox),
    action("Edit Textbox", "글상자 편집 텍스트 상자", PaletteAction::EditTextbox),
    action("Delete Textbox", "글상자 삭제 텍스트 상자", PaletteAction::DeleteTextbox),
    action("Delete Equation", "산식 삭제 방정식", PaletteAction::DeleteEquation),
    action("Update Chart", "차트 수정", PaletteAction::UpdateChart),
    action("Delete Chart", "차트 삭제", PaletteAction::DeleteChart),
];

/// Commands whose title, keywords and shortcut together contain every word of `query`,
/// ignoring case.
pub fn filter_commands(query: &str) -> Vec<&'static PaletteEntry> {
    let query = query.to_lowercase();
    let hit = |e: &&PaletteEntry| {
        let hay = format!("{} {} {}", e.title, e.keywords, e.shortcut).to_lowercase();
        query.split_whitespace().all(|token| hay.contains(token))
    };
    COMMANDS.iter().filter(hit).collect()
}

/// Command palette state: the typed filter and the highlighted row within the filtered list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PalettePicker {
    pub query: String,
    pub selected: usize,
}

impl PaletteEntry {
    pub fn ribbon_command(&self) -> RibbonCommand {
        use PaletteDispatch::*;
        use RibbonCommand::*;
        match self.dispatch {
            Ribbon(cmd) => cmd,
            Key(KeyCode::Char('s'), C) => Save,
            Key(KeyCode::Char('s'), CS) => SaveAs,
            Key(KeyCode::Char('o'), C) => OpenFile,
            Key(KeyCode::Char('p'), C) => ExportPdf,
            Key(KeyCode::F(10), N) => Reload,
            Key(KeyCode::Char('f'), C) => Find,
            Key(KeyCode::Char('h'), C) => Replace,
            Key(KeyCode::Char('z'), C) => Undo,
            Key(KeyCode::Char('y'), C) => Redo,
            Key(KeyCode::Char('b'), C) => Bold,
            Key(KeyCode::Char('i'), C) => Italic,
            Key(KeyCode::Char('u'), C) => Underline,
            Key(KeyCode::Char('x'), CS) => Strikethrough,
            Key(KeyCode::Char('l'), C) => AlignLeft,
            Key(KeyCode::Char('e'), C) => AlignCenter,
            Key(KeyCode::Char('r'), C) => AlignRight,
            Key(KeyCode::Char('j'), C) => Justify,
            Key(KeyCode::Char(' '), C) => ClearFormatting,
            Key(KeyCode::F(7), N) => StylePicker,
            Key(KeyCode::F(5), N) => FontPicker,
            Key(KeyCode::Char('f'), A) => FormatPainter,
            Key(KeyCode::Char('k'), A) => TextColor,
            Key(KeyCode::Char('h'), A) => Highlight,
            Key(KeyCode::Char('l'), A) => LineSpacing,
            Key(KeyCode::Char('b'), A) => ParagraphBox,
            Key(KeyCode::Char('u'), A) => Bullets,
            Key(KeyCode::Char('1'), A) => Numbering,
            Key(KeyCode::Char('t'), A) => InsertTable,
            Key(KeyCode::Char('i'), A) => InsertImage,
            Key(KeyCode::Char('k'), C) => Hyperlink,
            Key(KeyCode::Enter, C) => PageBreak,
            Key(KeyCode::Char('d'), A) => DarkPaper,
            Key(KeyCode::Char('v'), A) => ToggleView,
            Key(KeyCode::Char('='), A) => ZoomIn,
            Key(KeyCode::Char('-'), A) => ZoomOut,
            Key(KeyCode::Char('0'), A) => ZoomReset,
            Key(KeyCode::F(8), N) => ShowInvisibles,
            Key(KeyCode::Char('g'), A) => PageSetup,
            Key(KeyCode::Char('e'), A) => HeaderFooter,
            Key(KeyCode::Char('n'), A) => Footnote,
            Key(KeyCode::Char('n'), AS) => Notes,
            Key(KeyCode::Char('2'), A) => Watermark,
            Key(KeyCode::Char('q'), A) => InsertEquation,
            Key(KeyCode::Char('4'), A) => SetSdtValue,
            Key(KeyCode::Char('e'), CS) => TrackChanges,
            Key(KeyCode::Char('r'), A) => Revisions,
            Key(KeyCode::Char('m'), A) => MarkupMenu,
            Key(KeyCode::Char('o'), A) => Outline,
            Key(KeyCode::Char('c'), A) => Comments,
            Key(KeyCode::Char('c'), AS) => AddComment,
            Key(KeyCode::Char('w'), A) => Stats,
            Key(KeyCode::F(2), N) => HangulToggle,
            Key(KeyCode::F(6), N) => TextViewer,
            Key(KeyCode::F(1), N) => Help,
            Action(PaletteAction::DoubleStrike) => DoubleStrike,
            Action(PaletteAction::UnderlineStyle) => UnderlineStyle,
            Action(PaletteAction::ClearHighlight) => ClearHighlight,
            Action(PaletteAction::LetterSpacing) => LetterSpacing,
            Action(PaletteAction::EastAsianFont) => EastAsianFont,
            Action(PaletteAction::UpsertStyle) => UpsertStyle,
            Action(PaletteAction::Defaults) => Defaults,
            Action(PaletteAction::List) => ListPicker,
            Action(PaletteAction::Restart) => RestartList,
            Action(PaletteAction::Table) => TableProperties,
            Action(PaletteAction::Row) => RowHeight,
            Action(PaletteAction::Cell) => CellMargins,
            Action(PaletteAction::Properties) => Properties,
            Action(PaletteAction::Protection) => Protection,
            Action(PaletteAction::TrackFile) => TrackFile,
            Action(PaletteAction::InsertSection) => InsertSection,
            Action(PaletteAction::DeleteSection) => DeleteSection,
            Action(PaletteAction::Decorations) => PageDecorations,
            Action(PaletteAction::AddBookmark) => AddBookmark,
            Action(PaletteAction::DeleteBookmark) => DeleteBookmark,
            Action(PaletteAction::Field) => InsertField,
            Action(PaletteAction::Refresh) => RefreshFields,
            Action(PaletteAction::InlineImage) => InlineImage,
            Action(PaletteAction::ReplaceImage) => ReplaceImage,
            Action(PaletteAction::InsertTextbox) => InsertTextbox,
            Action(PaletteAction::EditTextbox) => EditTextbox,
            Action(PaletteAction::DeleteTextbox) => DeleteTextbox,
            Action(PaletteAction::DeleteEquation) => DeleteEquation,
            Action(PaletteAction::UpdateChart) => UpdateChart,
            Action(PaletteAction::DeleteChart) => DeleteChart,
            Key(..) => unreachable!("shortcut missing from the canvas palette"),
        }
    }
}

/// Keep legacy search terms and ranking while including the entire ribbon catalog.
pub fn palette_matches(query: &str) -> Vec<PaletteEntry> {
    use RibbonCommand::*;
    let mut matches: Vec<_> = filter_commands(query).into_iter().copied().collect();
    let query = query.trim().to_lowercase();
    let legacy_prefix = matches
        .iter()
        .any(|e| e.title.to_lowercase().starts_with(&query));
    for &command in ribbon::CATALOG {
        let legacy = COMMANDS.iter().find(|e| e.ribbon_command() == command);
        if legacy.is_some_and(|e| matches.iter().any(|m| m.title == e.title)) {
            continue;
        }
        let meta = ribbon::command_meta(command, false);
        let korean = match command {
            CompactToolbar => "간편 도구 모음 리본",
            Theme => "테마",
            ShowRuler | RulerUnit => "눈금자",
            GoTo | PageJump => "이동",
            FitPage => "한 페이지",
            FitWidth => "너비 맞춤",
            ZoomMenu => "확대 축소 배율",
            Bookmarks => "책갈피",
            Preferences => "환경 설정",
            FontSize => "글자 크기",
            InsertSdt => "양식 삽입",
            InsertChart => "차트 삽입",
            Margins => "여백",
            PaperSize => "용지",
            Columns => "단",
            Orientation => "방향",
            Subscript => "아래 첨자",
            Superscript => "위 첨자",
            _ => "",
        };
        let hay = format!(
            "{} {} {} {} {} {}",
            meta.label, meta.group, meta.description, meta.shortcut, meta.code, korean
        )
        .to_lowercase();
        if query.split_whitespace().all(|token| hay.contains(token)) {
            matches.push(legacy.copied().unwrap_or(PaletteEntry {
                title: meta.label,
                keywords: korean,
                shortcut: meta.shortcut,
                dispatch: PaletteDispatch::Ribbon(command),
            }));
        }
    }
    if !legacy_prefix {
        matches.sort_by_key(|entry| !entry.title.eq_ignore_ascii_case(query.trim()));
    }
    matches
}
