//! Searchable pickers: the OS fonts of the canvas `FontSystem`'s own font database, and the
//! paragraph styles of the document.

use std::collections::BTreeSet;

use bitefoundry_docx::StyleSummary;
use cosmic_text::fontdb::Database;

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
