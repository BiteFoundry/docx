//! Quality checks of a document before it goes out: what a reader would notice on the pages and
//! what would break when it is edited further. Nothing is changed.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use bitefoundry_docx::{
    BodyBlock, ChartDetails, DocxDocument, EditOptions, FieldItem, FieldKind, InlineSegment,
    LayoutFieldValues, ParagraphData,
};
use serde::Serialize;

use crate::{
    canvas::{
        chart_render::is_drawn,
        layout::{page_field_kind, runs_from_segments, CanvasBlock, MarkupView},
        paginate::{PageLayout, PageSheet, PageSliceKind},
    },
    field_refresh, fonts, render_png,
};

#[derive(Debug, Serialize)]
pub struct Finding {
    pub code: &'static str,
    /// The part of a finding outside the body, such as `word/header1.xml`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub story: Option<String>,
    /// Path of the paragraph, or id of the style, it is about.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub message: String,
}

/// How far down the text area the content of a page reaches, from 0 to 1.
#[derive(Debug, Serialize)]
pub struct PageFill {
    pub cover: f64,
    pub last_page: f64,
}

#[derive(Debug, Serialize)]
pub struct AuditReport {
    pub pages: usize,
    pub page_fill: PageFill,
    pub findings: Vec<Finding>,
}

struct Audit<'a> {
    doc: &'a DocxDocument,
    findings: Vec<Finding>,
}

/// Runs every check on `doc`.
pub fn audit(doc: &DocxDocument) -> Result<AuditReport> {
    let mut audit = Audit {
        doc,
        findings: Vec::new(),
    };
    let charts = doc.chart_details()?;
    audit.empty_paragraphs(doc.blocks(), &charts);
    audit.placeholders();
    audit.headings();
    audit.styles()?;
    audit.images()?;
    audit.fields();
    for chart in charts.iter().filter(|c| !is_drawn(c)) {
        let kinds: Vec<&str> = chart.plots.iter().map(|p| p.kind.as_str()).collect();
        audit.add(
            "fallback_element",
            Some(chart.target.as_ref().unwrap_or(&chart.para_path)),
            format!(
                "chart ({}) shows as a summary card, not drawn",
                kinds.join("+")
            ),
        );
    }
    let (mut canvas, layout) = render_png::printed(doc, MarkupView::NoMarkup)?;
    let missing =
        fonts::missing_glyphs(&mut canvas.fonts, &layout, &canvas.blocks, &layout.pages).pop();
    if let Some(missing) = missing {
        audit.add(missing.code, None, missing.to_string());
    }
    let fill = |page: Option<&PageSheet>| page.map_or(0., |p| fill(p, &layout, &canvas.blocks));
    Ok(AuditReport {
        pages: layout.pages.len(),
        page_fill: PageFill {
            cover: fill(layout.pages.first()),
            last_page: fill(layout.pages.last()),
        },
        findings: audit.findings,
    })
}

fn text_of(p: &ParagraphData) -> String {
    let runs = runs_from_segments(&p.segments);
    runs.into_iter().map(|run| run.text).collect()
}

/// `p` holds white space at most: no picture, note, field or break either.
fn blank(p: &ParagraphData) -> bool {
    p.segments.iter().all(|s| match s {
        InlineSegment::Text { text, .. } => text.trim().is_empty(),
        InlineSegment::Tab | InlineSegment::LineBreak => true,
        _ => false,
    })
}

/// Calls `visit` with each paragraph of `blocks`, those in tables included.
fn paragraphs<'a>(blocks: &'a [BodyBlock], visit: &mut impl FnMut(&'a ParagraphData)) {
    for block in blocks {
        match block {
            BodyBlock::Paragraph(p) => visit(p),
            BodyBlock::Table(t) => {
                let cells = t.rows.iter().flat_map(|row| &row.cells);
                cells.for_each(|cell| paragraphs(&cell.blocks, visit));
            }
        }
    }
}

/// The template tokens and filler text left in `text`.
fn placeholders(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("{{") {
        let Some(len) = rest[at..].find("}}") else {
            break;
        };
        out.push(&rest[at..at + len + 2]);
        rest = &rest[at + len + 2..];
    }
    // ASCII lower case keeps every byte where it is.
    let lower = text.to_ascii_lowercase();
    for filler in ["<todo>", "lorem ipsum"] {
        let found = lower.match_indices(filler);
        out.extend(found.map(|(at, _)| &text[at..at + filler.len()]));
    }
    out
}

/// Fields that show nothing, or need not, when nothing is stored for them.
fn may_be_empty(field: &FieldItem) -> bool {
    let FieldKind::Other(keyword) = &field.kind else {
        return false;
    };
    let hidden = field.raw_instr.split_whitespace().any(|w| w == "\\h");
    let silent = [
        "ADVANCE",
        "ASK",
        "EMBED",
        "FORMCHECKBOX",
        "FORMDROPDOWN",
        "FORMTEXT",
        "HYPERLINK",
        "INCLUDEPICTURE",
        "PRIVATE",
        "RD",
        "SET",
        "SHAPE",
        "TA",
        "TC",
        "XE",
    ];
    silent.contains(&keyword.as_str()) || (keyword == "SEQ" && hidden)
}

/// For work on a copy that is never saved, whatever protects the document.
fn in_memory() -> EditOptions {
    EditOptions {
        strip_signatures: true,
        force_unprotect: true,
        ..EditOptions::default()
    }
}

/// The fields of `doc` without those inside a table of contents, which is compared as a whole.
fn outer_fields(doc: &DocxDocument) -> Vec<&FieldItem> {
    let all = doc.fields();
    let is_toc = |f: &FieldItem| matches!(f.kind, FieldKind::Toc { .. });
    if !all.iter().any(is_toc) {
        return all.iter().collect();
    }
    let mut order = HashMap::new();
    paragraphs(doc.blocks(), &mut |p| {
        order.insert(p.path.as_str(), order.len());
    });
    let at = |path: &str| order.get(path).copied();
    // A refresh leaves the page numbers inside a table of contents alone, so other values for
    // all of them tell which are behind its end in the paragraph it ends in.
    let numbers = |f: &FieldItem| {
        page_field_kind(&f.kind).is_some() || matches!(f.kind, FieldKind::PageRef { .. })
    };
    let mut trial = LayoutFieldValues::default();
    for (i, field) in all.iter().enumerate().filter(|(_, f)| numbers(f)) {
        trial.fields.insert(i, format!("{}+", field.cached_result));
    }
    let tried = doc.refresh_layout_fields_in_memory(&trial, &in_memory());
    let tried = tried.ok().map(|(doc, _)| doc);
    let kept = |i: usize| {
        let now = tried.as_ref().and_then(|doc| doc.fields().get(i));
        now.is_none_or(|now| now.cached_result == all[i].cached_result)
    };
    let mut out = Vec::new();
    let mut next = 0;
    while let Some(field) = all.get(next) {
        out.push(field);
        next += 1;
        if !is_toc(field) {
            continue;
        }
        let end = at(&field.end_path);
        let near = |f: &&FieldItem| f.story == field.story && at(&f.start_path) <= end;
        let near = all[next..].iter().take_while(near).count();
        let inside = |i: &usize| {
            let f = &all[*i];
            let before = at(&f.start_path).zip(end).is_some_and(|(at, end)| at < end);
            before || (numbers(f) && !f.locked && kept(*i))
        };
        next = (next..next + near).rfind(inside).map_or(next, |i| i + 1);
    }
    out
}

/// How far down its text area the content of `page` reaches, empty paragraphs aside.
fn fill(page: &PageSheet, layout: &PageLayout, blocks: &[CanvasBlock]) -> f64 {
    let (_, top, _, height) = page.content_rect_px;
    let filled = |kind: &PageSliceKind| match &blocks[kind.block_idx()] {
        // The text as laid out has the results of the page fields too.
        CanvasBlock::Paragraph(p) => {
            let shown = &layout.paras[&kind.block_idx()].text;
            !shown.trim().is_empty() || !p.images.is_empty() || p.list.is_some()
        }
        CanvasBlock::Table(_) => true,
    };
    let slices = page.slices.iter().filter(|s| filled(&s.kind));
    let bottom = slices
        .map(|s| s.y_px + s.h_px)
        .chain(page.equations.iter().map(|e| e.rect_px.1 + e.rect_px.3))
        .chain(page.charts.iter().map(|c| c.rect_px.1 + c.rect_px.3))
        .chain(page.floats.iter().map(|f| f.rect_px.1 + f.rect_px.3))
        .max()
        .unwrap_or(top);
    let part = f64::from(bottom - top) / f64::from(height.max(1));
    (part.clamp(0., 1.) * 1000.).round() / 1000.
}

impl Audit<'_> {
    fn add(&mut self, code: &'static str, target: Option<&String>, message: String) {
        self.findings.push(Finding {
            code,
            story: None,
            target: target.cloned(),
            message,
        });
    }

    fn add_in(&mut self, story: &str, code: &'static str, target: &String, message: String) {
        self.add(code, Some(target), message);
        if let Some(finding) = self.findings.last_mut() {
            finding.story = (story != self.doc.main_part()).then(|| story.to_string());
        }
    }

    /// Rows of empty paragraphs that stand in for spacing or a page break.
    fn empty_paragraphs(&mut self, blocks: &[BodyBlock], charts: &[ChartDetails]) {
        let doc = self.doc;
        let holds = |path: &String| {
            let ends_section =
                |s: &bitefoundry_docx::SectionSetup| s.end_para_path.as_ref() == Some(path);
            doc.sections().iter().any(ends_section)
                || charts.iter().any(|c| c.para_path == *path)
                || doc.equations().iter().any(|e| e.para_path == *path)
                || doc.textboxes().iter().any(|b| b.anchor_path == *path)
                || doc
                    .floating_anchors()
                    .iter()
                    .any(|a| a.anchor_path == *path)
        };
        let mut row: Vec<&String> = Vec::new();
        let mut close = |row: &mut Vec<&String>| {
            if let [first, _, ..] = row[..] {
                let message = format!("{} empty paragraphs in a row", row.len());
                self.add("consecutive_empty_paragraphs", Some(first), message);
            }
            row.clear();
        };
        for block in blocks {
            match block {
                BodyBlock::Paragraph(p) if blank(p) && !holds(&p.path) => row.push(&p.path),
                _ => close(&mut row),
            }
        }
        close(&mut row);
        for block in blocks {
            if let BodyBlock::Table(t) = block {
                for cell in t.rows.iter().flat_map(|row| &row.cells) {
                    self.empty_paragraphs(&cell.blocks, charts);
                }
            }
        }
    }

    fn placeholders(&mut self) {
        let doc = self.doc;
        let mut stories = vec![(doc.main_part(), doc.blocks())];
        let mut seen = HashSet::new();
        for section in doc.sections() {
            for part in section.header_refs.iter().chain(&section.footer_refs) {
                if seen.insert(&part.part_path) {
                    stories.push((&part.part_path, &part.blocks));
                }
            }
        }
        let mut texts = Vec::new();
        for (story, blocks) in stories {
            paragraphs(blocks, &mut |p| texts.push((story, &p.path, text_of(p))));
        }
        for shape in doc.textboxes() {
            texts.push((doc.main_part(), &shape.target, shape.paragraphs.join("\n")));
        }
        for note in doc.notes() {
            if let Some(anchor) = &note.anchor_path {
                texts.push((doc.main_part(), anchor, note.text.clone()));
            }
        }
        for (story, path, text) in texts {
            for token in placeholders(&text) {
                let message = format!("{token} was not filled in");
                self.add_in(story, "unresolved_placeholder", path, message);
            }
        }
    }

    fn headings(&mut self) {
        let headings = &self.doc.outline().headings;
        for (above, heading) in headings.iter().zip(headings.iter().skip(1)) {
            if heading.level > above.level + 1 {
                let message = format!(
                    "heading level {} follows level {}: {}",
                    heading.level, above.level, heading.text
                );
                self.add("skipped_heading_level", Some(&heading.path), message);
            }
        }
    }

    fn styles(&mut self) -> Result<()> {
        let styles = self.doc.style_graph()?;
        let bases: HashMap<&str, Option<&str>> = styles
            .iter()
            .map(|s| (s.style_id.as_str(), s.based_on.as_deref()))
            .collect();
        for style in &styles {
            let Some(base) = &style.based_on else {
                continue;
            };
            if !bases.contains_key(base.as_str()) {
                let message = format!("is based on {base}, which does not exist");
                self.add("style_base_missing", Some(&style.style_id), message);
                continue;
            }
            let mut seen = HashSet::new();
            let mut at = Some(base.as_str());
            while let Some(id) = at.filter(|id| *id != style.style_id && seen.insert(*id)) {
                at = bases.get(id).copied().flatten();
            }
            if at == Some(&style.style_id) {
                let message = "is based on itself through its base styles".to_string();
                self.add("style_base_cycle", Some(&style.style_id), message);
            }
        }
        Ok(())
    }

    fn images(&mut self) -> Result<()> {
        for image in self.doc.raw_images()? {
            let (path, nth) = (&image.para_path, image.drawing_index);
            let line = image
                .line
                .filter(|_| image.line_rule.as_deref() == Some("exact"));
            // 635 EMU make a twip.
            if let Some(line) = line.filter(|l| u64::from(*l) * 635 < image.height_emu) {
                if image.is_inline {
                    let message = format!(
                        "drawing {nth} is {:.1} pt high in lines of exactly {:.1} pt",
                        image.height_emu as f64 / 12700.,
                        f64::from(line) / 20.
                    );
                    let code = "picture_clipped_by_line_spacing";
                    self.add_in(&image.story, code, path, message);
                }
            }
            if image.descr.as_deref().is_none_or(|d| d.trim().is_empty()) {
                let message = format!("drawing {nth} has no alternative text");
                self.add_in(&image.story, "image_without_alt_text", path, message);
            }
        }
        Ok(())
    }

    /// Compares what the fields store with what `docx refresh` would write.
    fn fields(&mut self) {
        let fields = outer_fields(self.doc);
        if fields.is_empty() {
            return;
        }
        let fresh = match field_refresh::refreshed(self.doc, &in_memory()) {
            Ok((doc, _)) => Some(doc),
            Err(err) => {
                let message = format!("the fields cannot be compared: {err}");
                self.add("field_not_evaluated", None, message);
                None
            }
        };
        let fresh: Vec<&str> = fresh
            .iter()
            .flat_map(outer_fields)
            .map(|f| f.cached_result.as_str())
            .collect();
        for (i, field) in fields.into_iter().enumerate() {
            let instruction = field.raw_instr.trim();
            let (code, message) = if field.cached_result.trim().is_empty() {
                if may_be_empty(field) {
                    continue;
                }
                let message = format!("{instruction} has no stored result");
                ("field_not_evaluated", message)
            } else {
                let Some(now) = fresh.get(i).filter(|now| **now != field.cached_result) else {
                    continue;
                };
                let message = match field.kind {
                    FieldKind::Toc { .. } => {
                        format!("{instruction} no longer matches the headings and their pages")
                    }
                    _ => format!("{instruction} stores {}, now {now}", field.cached_result),
                };
                ("field_cache_stale", message)
            };
            self.add_in(&field.story, code, &field.start_path, message);
        }
    }
}

/// The report as lines for a terminal: code, target and message of each finding.
impl std::fmt::Display for AuditReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for finding in &self.findings {
            let place = [&finding.story, &finding.target].map(|p| p.as_deref());
            let place: Vec<&str> = place.into_iter().flatten().collect();
            let place = if place.is_empty() {
                "-".into()
            } else {
                place.join(" ")
            };
            writeln!(f, "{}\t{place}\t{}", finding.code, finding.message)?;
        }
        write!(
            f,
            "{} finding(s), {} page(s); cover {:.0}% full, last page {:.0}% full",
            self.findings.len(),
            self.pages,
            self.page_fill.cover * 100.,
            self.page_fill.last_page * 100.
        )
    }
}
