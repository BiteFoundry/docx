//! Writing the page numbers of the laid-out document into its fields: `PAGE`, `NUMPAGES`,
//! `SECTIONPAGES`, `PAGEREF` and the table of contents, repeated until what is stored is what the
//! stored document paginates to.

use std::collections::HashMap;

use anyhow::{bail, Result};
use bitefoundry_docx::{
    DocxDocument, EditOptions, FieldItem, FieldKind, LayoutFieldValues, LayoutRefreshOutcome,
    PageFieldKind,
};
use serde::Serialize;

use crate::{
    canvas::{
        layout::{page_field_kind, CanvasBlock},
        paginate::{resolve_slot_refs, PageLayout},
    },
    fonts::font_system,
    toc_update::{lay_out, page_label, page_of, TocPlan, MAX_PASSES},
};

#[derive(Debug, Serialize)]
pub struct RefreshOutcome {
    #[serde(flatten)]
    pub fields: LayoutRefreshOutcome,
    pub iterations: usize,
}

/// The number format of a `\*` switch, which goes before that of the section.
fn own_format(field: &FieldItem) -> Option<&'static str> {
    let mut words = field.raw_instr.split_whitespace();
    let formats = std::iter::from_fn(|| {
        words.find(|w| w.starts_with("\\*")).map(|w| match &w[2..] {
            "" => words.next().unwrap_or_default(),
            joined => joined,
        })
    });
    let mut formats = formats.filter_map(|f| {
        Some(match f {
            "roman" => "lowerRoman",
            "ROMAN" => "upperRoman",
            "alphabetic" => "lowerLetter",
            "ALPHABETIC" => "upperLetter",
            f if f.eq_ignore_ascii_case("arabic") => "decimal",
            _ => return None,
        })
    });
    formats.next()
}

/// Index of the first page that shows each header and footer part.
fn story_pages<'a>(doc: &'a DocxDocument, layout: &PageLayout) -> HashMap<&'a str, usize> {
    let mut out = HashMap::new();
    if doc.sections().is_empty() {
        return out;
    }
    for (nth, page) in layout.pages.iter().enumerate() {
        let (_, header, footer) = resolve_slot_refs(
            doc.sections(),
            page.section_index,
            page.first_in_section,
            page.display_page_num,
            doc.even_and_odd_headers(),
        );
        for part in header.into_iter().chain(footer) {
            out.entry(part.part_path.as_str()).or_insert(nth);
        }
    }
    out
}

/// What the fields of `doc` show on the pages of `candidate`, by their index in `doc`.
fn values_on(
    doc: &DocxDocument,
    candidate: &DocxDocument,
    (blocks, layout): (&[CanvasBlock], &PageLayout),
) -> LayoutFieldValues {
    // A rewritten table of contents changes how many fields there are, but not the page fields
    // of the body or their order.
    let in_body = |doc: &DocxDocument| -> Vec<usize> {
        let fields = doc.fields().iter().enumerate();
        let own = |f: &FieldItem| f.story == doc.main_part() && page_field_kind(&f.kind).is_some();
        fields.filter(|(_, f)| own(f)).map(|(i, _)| i).collect()
    };
    let twins: HashMap<usize, usize> = in_body(doc).into_iter().zip(in_body(candidate)).collect();
    let (shown, stories) = (layout.field_pages(blocks), story_pages(candidate, layout));
    let mut values = LayoutFieldValues::default();
    for (i, field) in doc.fields().iter().enumerate() {
        let own = own_format(field);
        let page = match (&field.kind, twins.get(&i)) {
            (FieldKind::PageRef { bookmark, .. }, _) => {
                layout.bookmark_targets.get(bookmark).map(|t| t.0)
            }
            (_, Some(twin)) => {
                let shown = shown.get(twin).copied();
                shown.or_else(|| page_of(candidate, layout, &field.start_path))
            }
            _ => stories.get(field.story.as_str()).copied(),
        };
        let count = |n: usize| DocxDocument::format_page_number(n as u32, own);
        let value = match (page_field_kind(&field.kind), page) {
            (Some(PageFieldKind::NumPages), _) => Some(count(layout.pages.len())),
            (Some(PageFieldKind::SectionPages), Some(page)) => {
                Some(count(layout.pages[page].section_page_count as usize))
            }
            (Some(PageFieldKind::Page), Some(page)) => {
                Some(page_label(candidate, layout, page, own))
            }
            (None, Some(page)) if matches!(field.kind, FieldKind::PageRef { .. }) => {
                Some(page_label(candidate, layout, page, own))
            }
            _ => None,
        };
        values.fields.extend(value.map(|value| (i, value)));
    }
    values
}

/// `doc` with its fields refreshed: `SEQ`, `DATE` and `REF` first, then the page numbers and the
/// table of contents if it has one. Fails on page numbers that do not settle.
pub fn refreshed(doc: &DocxDocument, opts: &EditOptions) -> Result<(DocxDocument, RefreshOutcome)> {
    let mut values = LayoutFieldValues::default();
    let mut fonts = font_system()?;
    for iterations in 1..=MAX_PASSES {
        let (candidate, fields) = doc.refresh_layout_fields_in_memory(&values, opts)?;
        let (canvas, layout) = lay_out(&candidate, fonts);
        let mut next = values_on(doc, &candidate, (&canvas.blocks, &layout));
        // The headings read as the refreshed fields in them leave them. A rewritten table of
        // contents moves them, so they are taken from `doc` with everything else refreshed.
        let titled = match values.toc_entries {
            Some(_) => {
                let mut others = values.clone();
                others.toc_entries = None;
                Some(doc.refresh_layout_fields_in_memory(&others, opts)?.0)
            }
            None => None,
        };
        if let Some(toc) = TocPlan::of(titled.as_ref().unwrap_or(&candidate)) {
            next.toc_entries = Some(toc.entries_on(&candidate, &layout)?);
        }
        if next == values {
            return Ok((candidate, RefreshOutcome { fields, iterations }));
        }
        (values, fonts) = (next, canvas.fonts);
    }
    bail!("page numbers did not settle in {MAX_PASSES} passes; nothing written")
}
