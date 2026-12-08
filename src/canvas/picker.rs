//! Searchable pickers: the OS fonts of the canvas `FontSystem`'s own font database, the
//! paragraph styles of the document, and the commands of the canvas.

use std::collections::BTreeSet;

use bitefoundry_docx::StyleSummary;
use cosmic_text::fontdb::Database;
use crossterm::event::{KeyCode, KeyModifiers};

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

/// One paragraph style the style picker offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyleEntry {
    pub id: String,
    pub name: String,
    pub heading_level: Option<u8>,
}

impl StyleEntry {
    /// The name of the style, with its id when that is another word.
    pub fn label(&self) -> String {
        if self.name == self.id {
            self.name.clone()
        } else {
            format!("{} ({})", self.name, self.id)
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
    pub fn new(styles: &[StyleSummary], current: Option<&str>) -> Self {
        let key = |s: &str| s.to_ascii_lowercase().replace(' ', "");
        let mut entries: Vec<StyleEntry> = styles
            .iter()
            .map(|s| StyleEntry {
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
                    id: id.to_string(),
                    name: id.to_string(),
                    heading_level: id.strip_prefix("Heading").and_then(|n| n.parse().ok()),
                });
            }
        }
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

/// One command of the palette. Picking it replays `key`, so it does what its shortcut does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaletteEntry {
    pub title: &'static str,
    /// Further words to find it by, English and Korean.
    pub keywords: &'static str,
    pub shortcut: &'static str,
    pub key: (KeyCode, KeyModifiers),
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
        key: (code, modifiers),
    }
}

const N: KeyModifiers = KeyModifiers::NONE;
const C: KeyModifiers = KeyModifiers::CONTROL;
const A: KeyModifiers = KeyModifiers::ALT;
const CS: KeyModifiers = C.union(KeyModifiers::SHIFT);
const AS: KeyModifiers = A.union(KeyModifiers::SHIFT);

#[rustfmt::skip]
pub const COMMANDS: [PaletteEntry; 53] = [
    cmd("Save", "저장 write", "Ctrl+S", KeyCode::Char('s'), C),
    cmd("Save As", "다른이름으로저장 다른 이름 copy", "Ctrl+Shift+S", KeyCode::Char('s'), CS),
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
