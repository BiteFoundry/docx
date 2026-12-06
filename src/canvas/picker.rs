//! Searchable OS font picker fed by the canvas `FontSystem`'s own font database.

use std::collections::BTreeSet;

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
