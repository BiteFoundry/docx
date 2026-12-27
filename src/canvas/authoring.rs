//! Canvas commands without keyboard shortcuts. Inputs use the same line editor as Alt+E.
use super::*;
use anyhow::Context;
use bitefoundry_docx::types::{BodyBlock, InlineSegment, ParagraphData};
use layout::BlockId;
use std::cell::Ref;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

/// For each block of the file as a save would write it, whether it is a table and its 1-based
/// number among the blocks of its kind, with the [`CanvasApp::structure`] it was worked out for.
type Numbers = HashMap<BlockId, (bool, usize)>;
pub(super) type PathNumbers = (u64, Numbers);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Story {
    Header(Option<usize>, HeaderFooterKind, HeaderFooterSlot),
    Note(NoteKind, i32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Choice {
    target: String,
    summary: String,
    run: usize,
}

/// A line prompt with an optional list of document targets, navigated using Up/Down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunPicker {
    story: Story,
    hint: &'static str,
    choices: Vec<Choice>,
    selected: usize,
    pub(super) text: String,
}

impl RunPicker {
    pub(super) fn step(&mut self, down: bool) {
        self.selected = self
            .selected
            .saturating_add_signed(if down { 1 } else { -1 })
            .min(self.choices.len().saturating_sub(1));
    }

    pub(super) fn label(&self) -> String {
        let target = self
            .choices
            .get(self.selected)
            .map_or(String::new(), |item| {
                format!(
                    "↑↓ {}/{} {} {} · ",
                    self.selected + 1,
                    self.choices.len(),
                    item.target,
                    item.summary
                )
            });
        if self.text.is_empty() {
            format!(" {target}{}_  (Enter · Esc)", self.hint)
        } else {
            format!(" {}_  · {target}{}", self.text, self.hint)
        }
    }
}

// The diff inserts at the cursor after the preceding surviving ID. Under tracking,
// a removed ID still occupies a physical slot. Cell diffs reuse the first slot
// for a new leading paragraph instead of inserting before the old one.
fn physical_index(
    saved: impl Iterator<Item = BlockId>,
    current: impl Iterator<Item = BlockId>,
    cell: bool,
) -> usize {
    let mut positions: std::collections::HashMap<_, _> =
        saved.enumerate().map(|(i, id)| (id, i)).collect();
    let (mut cursor, mut added) = (0, 0);
    for (i, id) in current.enumerate() {
        if cell && i == 0 && !positions.contains_key(&id) {
            positions.insert(id, 0);
        }
        if let Some(j) = positions.get(&id) {
            cursor = j + added + 1;
        } else {
            added += 1;
            cursor += 1;
        }
    }
    cursor
}

impl CanvasApp {
    pub(super) fn live_path(&self, at: Focus) -> String {
        self.path_in(at, &self.path_numbers().1)
    }

    /// A picture brought back by undo after save can have its own new paragraph.
    fn own_number<'a>(&self, at: Focus, numbers: &'a Numbers) -> Option<&'a (bool, usize)> {
        let Focus::Image { image_idx, .. } = at else {
            return None;
        };
        let image = self.doc.para(at.block())?.images.get(image_idx)?;
        numbers.get(&image.id)
    }

    fn path_in(&self, at: Focus, numbers: &Numbers) -> String {
        let Some(block) = self.doc.blocks.get(at.block()) else {
            return String::new();
        };
        let own = self.own_number(at, numbers);
        let &(table, n) = own.or_else(|| numbers.get(&block.id())).unwrap();
        let path = format!("/body/{}[{n}]", if table { "tbl" } else { "p" });
        let (CanvasBlock::Table(table), Focus::Cell { row, col, para, .. }) = (block, at) else {
            return path;
        };
        let (mut r, mut p) = (row + 1, para + 1);
        if self.track_all_changes {
            if let Some(old) = self
                .baseline
                .blocks
                .iter()
                .find(|b| b.id == table.id)
                .and_then(|b| b.table.as_ref())
            {
                r = physical_index(
                    old.rows.iter().map(|r| r.id),
                    table.rows[..=row].iter().map(|r| r.id),
                    false,
                );
                let cell = &table.rows[row].cells[col];
                if let Some(saved) = old
                    .rows
                    .iter()
                    .flat_map(|r| &r.cells)
                    .find(|c| c.id == cell.id)
                {
                    p = physical_index(
                        saved.paras.iter().map(|p| p.id),
                        cell.paras[..=para].iter().map(|p| p.id),
                        true,
                    );
                }
            }
        }
        format!("{path}/tr[{r}]/tc[{}]/p[{p}]", col + 1)
    }

    /// What the order of the blocks in a save depends on: the blocks and pictures there are, in
    /// the file and in the draft, but not their text or format.
    fn structure(&self) -> u64 {
        let mut hash = DefaultHasher::new();
        (self.track_all_changes, self.baseline.blocks.len()).hash(&mut hash);
        for block in &self.baseline.blocks {
            block.id.hash(&mut hash);
            for image in block.para.iter().flat_map(|p| &p.images) {
                image.0.hash(&mut hash);
            }
        }
        for block in &self.doc.blocks {
            block.id().hash(&mut hash);
            if let CanvasBlock::Paragraph(p) = block {
                p.images.iter().for_each(|image| image.id.hash(&mut hash));
            }
        }
        hash.finish()
    }

    /// The numbers in the paths of the blocks. Comparing the whole draft with the file for them
    /// is slow, so they are kept until a block or a picture comes or goes.
    fn path_numbers(&self) -> Ref<'_, PathNumbers> {
        let structure = self.structure();
        if self.path_numbers.borrow().0 != structure || self.path_numbers.borrow().1.is_empty() {
            let (_, order) =
                layout::diff_and_order(&self.baseline, &self.doc, self.track_all_changes);
            let (mut numbers, mut seen) = (HashMap::with_capacity(order.len()), [0, 0]);
            for (id, table) in order {
                seen[usize::from(table)] += 1;
                numbers
                    .entry(id)
                    .or_insert((table, seen[usize::from(table)]));
            }
            *self.path_numbers.borrow_mut() = (structure, numbers);
        }
        self.path_numbers.borrow()
    }

    /// Whether the text or format of the paragraph with the caret differs from the file, as that
    /// of a paragraph which is not in the file does.
    pub(super) fn para_edited(&self) -> bool {
        let Some(p) = self.para() else {
            return false;
        };
        let mut saved = self.baseline.blocks.iter();
        let Some(block) = saved.find(|b| b.id == self.doc.blocks[self.active].id()) else {
            return true;
        };
        let cells = block.table.iter().flat_map(|t| &t.rows);
        let cells = cells.flat_map(|row| &row.cells).flat_map(|c| &c.paras);
        let mut cells = cells.filter(|old| old.id == p.id).map(|old| &old.runs);
        let old = block.para.as_ref().map(|old| &old.runs);
        old.or_else(|| cells.next())
            .is_none_or(|old| *old != p.runs)
    }

    // Drawing indexes include non-picture drawings. Subtract only drawings the
    // pending DeleteImage edits actually remove before this image.
    pub(super) fn live_drawing(&self, block: usize, index: usize) -> usize {
        let p = self.doc.para(block).unwrap();
        let Some(saved) = self
            .baseline
            .blocks
            .iter()
            .find(|b| b.id == p.id)
            .and_then(|b| b.para.as_ref())
        else {
            return 0;
        };
        let Some(&(_, drawing)) = saved
            .images
            .iter()
            .find(|(id, _)| *id == p.images[index].id)
        else {
            return 0;
        };
        let removed = saved
            .images
            .iter()
            .filter(|(id, i)| *i < drawing && !p.images.iter().any(|img| img.id == *id))
            .count();
        drawing - removed
    }

    pub(super) fn at_char(&self, at: Focus, byte: usize) -> usize {
        self.doc.para_at(at).map_or(0, |p| {
            let text = p.text();
            text[..text.floor_char_boundary(byte)].chars().count()
        })
    }

    /// The selection as character ranges of paragraphs, or the caret as an empty range.
    pub(super) fn selection_ranges(&self) -> serde_json::Value {
        let none = |reason: &str| serde_json::json!({ "kind": "none", "reason": reason });
        if self.editing_story.is_some() {
            return none("editing_story");
        }
        if self.doc.blocks.is_empty() {
            return none("empty_document");
        }
        let mut slices = self.selected_slices();
        if slices.is_empty() {
            slices.push((self.focus(), self.caret(), self.caret()));
        }
        let numbers = &self.path_numbers().1;
        let mut paras = Vec::new();
        crate::tui::paragraphs(self.docx.blocks(), &mut paras);
        let ids = paras.into_iter();
        let ids = ids.filter_map(|p| Some((p.path.as_str(), p.para_id.as_ref()?)));
        let ids: HashMap<_, _> = ids.collect();
        let id_of = |at| {
            let saved = self.doc.para_at(at)?.orig_path.as_deref()?;
            ids.get(saved)
                .filter(|_| self.own_number(at, numbers).is_none())
        };
        let (mut ranges, mut preview) = (Vec::new(), Vec::new());
        for (at, start, end) in slices {
            let mut range = serde_json::json!({
                "target": self.path_in(at, numbers),
                "start_char": self.at_char(at, start),
                "end_char": self.at_char(at, end),
            });
            if let Some(id) = id_of(at) {
                range["para_id"] = serde_json::json!(id);
            }
            ranges.push(range);
            let text = self.doc.para_at(at).map(|p| p.text());
            preview.push(text.and_then(|t| Some(t.get(start..end)?.to_owned())));
        }
        let preview: Vec<String> = preview.into_iter().flatten().collect();
        serde_json::json!({
            "kind": "docx_range", "ranges": ranges, "text_preview": preview.join("\n")
        })
    }

    pub(super) fn live_doc(&self) -> Result<DocxDocument> {
        let diff = diff_to_edits_with(&self.baseline, &self.doc, self.track_all_changes);
        let opts = self.edit_options();
        Ok(self.docx.apply_edits_in_memory(&diff, &opts)?.0)
    }

    pub(super) fn refresh_fields(&mut self) -> Result<()> {
        anyhow::ensure!(!self.reading, "Exit Read Mode to edit");
        let live = self.live_doc()?;
        let (doc, count) = crate::ops::update_fields_draft_in_memory(&live, &self.edit_options())?;
        if count > 0 {
            self.commit_draft(doc, None, false);
        }
        self.status = format!("Fields refreshed: {count}");
        Ok(())
    }

    // None is "keep" on an existing run in the engine. A persisted character
    // style needs an explicit reset to the document's default character style.
    fn saved_character_style(&self, at: Focus) -> bool {
        let Some(p) = self.doc.para_at(at) else {
            return false;
        };
        let styled = |runs: &[StyledRunInput]| runs.iter().any(|r| r.char_style.is_some());
        self.baseline.blocks.iter().any(|b| {
            b.id == p.id && b.para.as_ref().is_some_and(|old| styled(&old.runs))
                || b.table
                    .iter()
                    .flat_map(|t| &t.rows)
                    .flat_map(|r| &r.cells)
                    .flat_map(|c| &c.paras)
                    .any(|old| old.id == p.id && styled(&old.runs))
        })
    }

    fn reset_character_style(&mut self, slices: &[(Focus, usize, usize)]) -> Result<()> {
        let mut edits = diff_to_edits_with(&self.baseline, &self.doc, self.track_all_changes);
        let styles = self.docx.char_styles();
        let default = styles
            .iter()
            .find(|s| s.is_default)
            .or_else(|| styles.iter().find(|s| s.id == "DefaultParagraphFont"));
        let id = match default {
            Some(style) => style.id.as_str(),
            None => {
                // The blank template has no character styles. A neutral style
                // inherits from its paragraph without changing any other run.
                edits.push(DocEdit::UpsertStyle {
                    style_id: "DefaultParagraphFont".into(),
                    name: Some("Default Paragraph Font".into()),
                    is_character: true,
                    run_props: None,
                    based_on: None,
                    next: None,
                    is_default: None,
                    quick_format: None,
                    para_props: None,
                });
                "DefaultParagraphFont"
            }
        };
        for &(at, start, end) in slices {
            let p = self.doc.para_at(at).unwrap();
            let mut runs = p.runs_in(0, start);
            let mut middle = p.runs_in(start, end);
            for r in &mut middle {
                if r.char_style.is_some() {
                    r.char_style = Some(id.into());
                }
            }
            runs.extend(middle);
            runs.extend(p.runs_in(end, p.text().len()));
            edits.push(set_runs(self.live_path(at), runs));
        }
        let opts = self.edit_options();
        let (doc, _) = self.docx.apply_edits_in_memory(&edits, &opts)?;
        self.commit_draft(doc, None, false);
        Ok(())
    }

    pub(super) fn character_style(&mut self, id: Option<String>) {
        let mut slices = self.selected_slices();
        let selected = !slices.is_empty();
        if !selected {
            if let Some((start, end)) = self.para().and_then(|p| p.run_span(p.caret())) {
                slices.push((self.focus(), start, end));
            }
        }
        if id.is_none()
            && slices.iter().any(|&(at, start, end)| {
                self.saved_character_style(at)
                    && self.doc.para_at(at).is_some_and(|p| {
                        p.runs_in(start, end).iter().any(|r| r.char_style.is_some())
                    })
            })
        {
            if let Err(e) = self.reset_character_style(&slices) {
                self.status = format!("Clear style failed: {e}");
            }
            return;
        }
        let change = |run: &mut StyledRunInput| run.char_style = id.clone();
        if selected {
            return self.apply_style(change);
        }
        change(&mut self.style);
        let caret = self.caret();
        if let Some(&(at, start, end)) = slices.first() {
            self.begin_edit(false);
            self.doc.restyle(at, start, end, change);
            if let Some(p) = self.para_mut() {
                p.editor.set_selection(Selection::None);
                p.set_caret(caret);
            }
        }
    }

    pub(super) fn rich_note(&mut self, kind: NoteKind, id: i32) {
        self.rich_prompt(Story::Note(kind, id));
    }

    fn story_blocks(&self, story: Story) -> (&[BodyBlock], &str) {
        match story {
            Story::Header(index, kind, slot) => {
                let sections = self.docx.sections();
                sections
                    .iter()
                    .take(index.map_or(sections.len(), |i| i + 1))
                    .rev()
                    .flat_map(|section| match kind {
                        HeaderFooterKind::Header => &section.header_refs,
                        HeaderFooterKind::Footer => &section.footer_refs,
                    })
                    .find(|r| r.slot == slot)
                    .map_or((&[][..], ""), |r| (&r.blocks[..], r.part_path.as_str()))
            }
            Story::Note(kind, id) => self
                .docx
                .notes()
                .iter()
                .find(|n| n.kind == kind && n.id == id)
                .map_or((&[][..], ""), |n| (&n.blocks[..], "")),
        }
    }

    // The display model substitutes PageField for its cache. SetParagraph needs
    // the cached characters in place to retain the protected field boundaries.
    fn story_runs(&self, p: &ParagraphData, part: &str) -> (Vec<StyledRunInput>, Vec<usize>) {
        use bitefoundry_docx::FieldKind;
        let mut fields = self.docx.fields().iter().filter(|f| {
            f.story == part
                && f.start_path == p.path
                && matches!(
                    f.kind,
                    FieldKind::Page | FieldKind::NumPages | FieldKind::SectionPages
                )
        });
        let mut runs = Vec::new();
        let mut editable = Vec::new();
        for segment in &p.segments {
            if matches!(segment, InlineSegment::PageField { .. }) {
                if let Some(field) = fields.next() {
                    runs.push(StyledRunInput {
                        text: field.cached_result.clone(),
                        ..Default::default()
                    });
                }
            } else {
                for run in layout::runs_from_segments(std::slice::from_ref(segment)) {
                    if matches!(
                        segment,
                        InlineSegment::Text { .. } | InlineSegment::Inserted { .. }
                    ) {
                        editable.push(runs.len());
                    }
                    runs.push(run);
                }
            }
        }
        if editable.is_empty() {
            editable.push(runs.len());
            runs.push(StyledRunInput::default());
        }
        (runs, editable)
    }

    fn rich_prompt(&mut self, story: Story) {
        self.end_composition();
        let mut choices = Vec::new();
        let (blocks, part) = self.story_blocks(story);
        for block in blocks {
            let BodyBlock::Paragraph(p) = block else {
                continue;
            };
            let (runs, editable) = self.story_runs(p, part);
            for run in editable {
                let text = &runs[run].text;
                choices.push(Choice {
                    target: p.path.clone(),
                    summary: format!("run {} [{text}]", run + 1),
                    run,
                });
            }
        }
        if choices.is_empty() {
            self.status = "This story has no paragraph to edit".into();
            return;
        }
        self.prompt = Some(Prompt::Run(Box::new(RunPicker {
            story,
            choices,
            selected: 0,
            hint: "Replace run",
            text: String::new(),
        })));
    }

    fn story_edit(&self, story: Story, choice: &Choice, text: String) -> Result<DocEdit> {
        let (blocks, part) = self.story_blocks(story);
        let p = blocks
            .iter()
            .find_map(|b| match b {
                BodyBlock::Paragraph(p) if p.path == choice.target => Some(p),
                _ => None,
            })
            .context("Select a story paragraph")?;
        let (mut runs, _) = self.story_runs(p, part);
        runs[choice.run].text = text;
        let edits = vec![set_runs(p.path.clone(), runs)];
        Ok(match story {
            Story::Header(section_index, kind, slot) => DocEdit::EditHeaderFooter {
                section_index,
                kind,
                slot,
                edits,
            },
            Story::Note(kind, id) => DocEdit::EditNoteStory { kind, id, edits },
        })
    }

    pub(super) fn submit_run(&mut self, p: RunPicker) {
        match self.story_edit(p.story, &p.choices[p.selected], p.text) {
            Ok(edit) => {
                self.review_edit(edit, "Updated".into(), "Note");
            }
            Err(e) => self.status = e.to_string(),
        }
    }
}

pub(super) fn set_runs(path: String, runs: Vec<StyledRunInput>) -> DocEdit {
    DocEdit::SetParagraph {
        path,
        runs,
        align: None,
        spacing: None,
        indent: None,
        page_break_before: None,
        edit_hyperlinks: false,
        preserve_base_style: true,
    }
}

impl CanvasApp {
    pub(super) fn section(&self) -> usize {
        self.editing_story
            .map(|v| v.0)
            .or_else(|| {
                let layout = self.paginated.as_ref()?;
                let page = layout
                    .caret_in_pages(self.focus(), self.caret(), &self.doc.blocks)?
                    .page_index;
                Some(layout.pages[page].section_index)
            })
            .unwrap_or_default()
    }

    pub(super) fn begin_story(
        &mut self,
        section: usize,
        kind: HeaderFooterKind,
        slot: HeaderFooterSlot,
    ) {
        self.end_composition();
        self.story_return.get_or_insert((
            self.view_mode,
            self.scroll_x_px,
            self.vt.scroll_y_px,
            self.focus(),
            self.caret(),
        ));
        self.view_mode = ViewMode::Paginated;
        self.ensure_paginated();
        let target = (section, kind, slot);
        self.editing_story = Some(target);
        self.story_highlight = None;
        self.story_typing = false;
        self.sdt = None;
        self.story_run = 0;
        self.story_byte = 0;
        self.ribbon
            .sync_focus_context(FocusContext::HeaderFooter, true);
        self.sync_ribbon();
        self.story_status();
        self.reveal_story();
    }

    pub(super) fn story_caret(&self) -> Option<([f64; 2], f64)> {
        let (i, kind, slot) = self.editing_story?;
        let (layout, v) = self.page_view()?;
        let page = layout
            .pages
            .iter()
            .filter(|p| p.section_index == i)
            .min_by_key(|p| {
                (
                    p.story_slot != slot,
                    (p.sheet_y_px - v.to_doc(0, 0).1).abs(),
                )
            })?;
        let (_, y, _, _) = page.story_band(kind).rect_px;
        let story = if kind == HeaderFooterKind::Header {
            &page.header
        } else {
            &page.footer
        };
        let (x, y) = story
            .as_ref()
            .filter(|s| s.slot == slot)
            .map_or((page.content_rect_px.0, y + 12), |s| {
                (s.rect_px.0, s.rect_px.1)
            });
        let origin = [
            (layout.max_page_w_px - page.width_px) / 2 + x,
            page.sheet_y_px + y,
        ];
        let (path, _, run) = self.active_run()?;
        let index = path
            .rsplit_once("/p[")?
            .1
            .trim_end_matches(']')
            .parse::<usize>()
            .ok()?
            - 1;
        if let Some(p) = story
            .as_ref()
            .filter(|s| s.slot == slot)
            .and_then(|s| s.paragraphs().nth(index))
        {
            let byte = p.runs.iter().take(run).map(|r| r.text.len()).sum::<usize>()
                + p.runs.get(run).map_or(0, |r| {
                    r.text
                        .chars()
                        .take(self.story_byte)
                        .map(char::len_utf8)
                        .sum()
                });
            let (dx, dy, h) = layout::cursor_rect(&p.buffer, layout::cursor_at(&p.buffer, byte));
            return Some((
                [
                    (origin[0] + dx).into(),
                    (origin[1] + dy + p.y_offset_px).into(),
                ],
                h.into(),
            ));
        }
        Some((origin.map(f64::from), 18.))
    }
    fn reveal_story(&mut self) {
        let Some((i, kind, slot)) = self.editing_story else {
            return;
        };
        self.ensure_paginated();
        if let Some((l, v)) = self.page_view() {
            if let Some(page) = l
                .pages
                .iter()
                .filter(|p| p.section_index == i)
                .min_by_key(|p| {
                    (
                        p.story_slot != slot,
                        (p.sheet_y_px - v.to_doc(0, 0).1).abs(),
                    )
                })
            {
                let (_, y, _, h) = page.story_band(kind).rect_px;
                let top = v.to_canvas(0, page.sheet_y_px + y).1;
                self.vt.scroll_y_px += top.min(0).max(-self.vt.scroll_y_px)
                    + (top + (h as f64 * v.projection.scale) as i32 - self.vt.px_h as i32).max(0);
                self.clamp_scroll();
            }
        }
    }
    pub(super) fn close_story(&mut self) {
        self.story_typing = false;
        self.prompt_composer.flush();
        self.editing_story = None;
        self.story_highlight = None;
        if let Some((mode, x, y, focus, caret)) = self.story_return.take() {
            self.view_mode = mode;
            self.sync_doc_width();
            self.place(focus);
            self.clamp_focus();
            if let Some(p) = self.para_mut() {
                p.set_caret(caret);
            }
            self.sync_style();
            self.sync_ribbon();
            self.scroll_x_px = x;
            self.vt.scroll_y_px = y;
            self.status = "Body".into();
        }
    }

    pub(super) fn active_run(&self) -> Option<(String, Vec<StyledRunInput>, usize)> {
        let (i, k, s) = self.editing_story?;
        let (blocks, part) = self.story_blocks(Story::Header(Some(i), k, s));
        let mut n = self.story_run;
        let mut last = None;
        for b in blocks {
            if let BodyBlock::Paragraph(p) = b {
                let (runs, indices) = self.story_runs(p, part);
                let idx = indices[n.min(indices.len() - 1)];
                last = Some((p.path.clone(), runs, idx));
                if n < indices.len() {
                    break;
                }
                n -= indices.len();
            }
        }
        Some(last.unwrap_or_else(|| {
            (
                (if k == HeaderFooterKind::Header {
                    "/hdr/p[1]"
                } else {
                    "/ftr/p[1]"
                })
                .into(),
                vec![StyledRunInput::default()],
                0,
            )
        }))
    }
    pub(super) fn story_position(&self) -> Option<(String, Option<usize>)> {
        let (path, runs, i) = self.active_run()?;
        Some((
            path,
            Some(
                runs[..i]
                    .iter()
                    .map(|r| r.text.chars().count())
                    .sum::<usize>()
                    + self.story_byte.min(runs[i].text.chars().count()),
            ),
        ))
    }
    pub(super) fn story_hit(
        &self,
        x: i32,
        y: i32,
        (section, kind, slot): StoryTarget,
    ) -> Option<(usize, usize)> {
        let (l, _) = self.page_view()?;
        let page = l.pages.get(l.page_at_y(y))?;
        let area = if kind == HeaderFooterKind::Header {
            page.header.as_ref()?
        } else {
            page.footer.as_ref()?
        };
        let x = x - (l.max_page_w_px - page.width_px) / 2 - area.rect_px.0;
        let y = y - page.sheet_y_px - area.rect_px.1;
        let (blocks, part) = self.story_blocks(Story::Header(Some(section), kind, slot));
        let mut index = 0;
        for (p, shaped) in blocks
            .iter()
            .filter_map(|b| match b {
                BodyBlock::Paragraph(p) => Some(p),
                _ => None,
            })
            .zip(area.paragraphs())
        {
            let (runs, editable) = self.story_runs(p, part);
            let dy = y - shaped.y_offset_px;
            if (0..shaped.height_px).contains(&dy) {
                let hit = shaped.buffer.hit(x as f32, dy as f32)?;
                let mut byte = layout::offset_of(&shaped.buffer, hit);
                for (i, r) in shaped.runs.iter().enumerate() {
                    if let Some(j) = editable.iter().position(|k| *k == i) {
                        if byte <= r.text.len() || j + 1 == editable.len() {
                            return Some((
                                index + j,
                                r.text.get(..byte).unwrap_or(&r.text).chars().count(),
                            ));
                        }
                    }
                    byte = byte.saturating_sub(r.text.len());
                }
                if editable.last() == Some(&runs.len().saturating_sub(1)) {
                    return Some((index + editable.len() - 1, 0));
                }
            }
            index += editable.len();
        }
        None
    }
    fn story_run_end(&self, all: bool) -> usize {
        let Some((i, k, s)) = self.editing_story else {
            return 0;
        };
        let (blocks, part) = self.story_blocks(Story::Header(Some(i), k, s));
        let mut end = 0;
        for b in blocks {
            if let BodyBlock::Paragraph(p) = b {
                end += self.story_runs(p, part).1.len();
                if !all && end > self.story_run {
                    break;
                }
            }
        }
        end.max(1)
    }
    pub(super) fn story_status(&mut self) {
        self.story_run = self.story_run.min(self.story_run_end(true) - 1);
        let Some((path, runs, i)) = self.active_run() else {
            return;
        };
        if self.story_byte != usize::MAX {
            self.story_byte = self.story_byte.min(runs[i].text.chars().count());
        }
        self.style = runs[i].clone();
        self.status = format!(
            "{} · run {} [{}] · ↑↓ runs · Esc close",
            path,
            i + 1,
            self.style.text
        );
    }
    pub(super) fn story_apply(&mut self, edits: Vec<DocEdit>) -> Result<(), String> {
        let (i, kind, slot) = self.editing_story.ok_or("Open a header or footer first")?;
        self.apply_semantic_edit(DocEdit::EditHeaderFooter {
            section_index: Some(i),
            kind,
            slot,
            edits,
        })?;
        self.story_status();
        self.reveal_story();
        Ok(())
    }
    pub(super) fn update_story_run(&mut self, f: impl FnOnce(&mut StyledRunInput)) {
        let Some((path, mut runs, i)) = self.active_run() else {
            return;
        };
        f(&mut runs[i]);
        if let Err(e) = self.story_apply(vec![set_runs(path, runs)]) {
            self.status = e;
        }
    }
    pub(super) fn story_type(&mut self, text: &str, back: bool) {
        let mut pos = self.story_byte;
        if pos == 0 && back && text.is_empty() {
            return;
        }
        let self_select = pos == usize::MAX;
        self.update_story_run(|r| {
            let mut chars: Vec<_> = r.text.chars().collect();
            pos = pos.min(chars.len());
            let start = if self_select {
                0
            } else {
                pos.saturating_sub(usize::from(back))
            };
            chars.splice(start..pos, text.chars());
            r.text = chars.into_iter().collect();
            pos = start + text.chars().count();
        });
        self.story_byte = pos;
    }
    pub(super) fn story_key(&mut self, key: KeyEvent) -> bool {
        use KeyCode::*;
        if let Some(ch) = printable_text_char(key) {
            if self.hangul_mode && ch.is_ascii_alphabetic() {
                let back = self.prompt_composer.current_char().is_some();
                if let Some(part) = self.prompt_composer.push_ascii(ch) {
                    let mut s = part.committed.to_string();
                    s.extend(part.preedit);
                    self.story_type(&s, back);
                    self.story_typing = true;
                    return true;
                }
            }
            self.story_type(&ch.to_string(), false);
            self.story_typing = true;
            return true;
        }
        self.prompt_composer.flush();
        let n = self.style.text.chars().count();
        if let Char(c) = key.code {
            if key.modifiers.contains(KeyModifiers::CONTROL) {
                let c = c.to_ascii_lowercase();
                match c {
                    'a' => self.story_byte = usize::MAX,
                    'v' | 'c' | 'x' | 's' | 'z' | 'y' | 'b' | 'i' | 'u' | 'p' | 'q' | 'l' | 'e'
                    | 'r' | 'j' | ' ' => self.ctrl_key(
                        c,
                        matches!(c, 's' | 'z' | 'v') && key.modifiers.contains(KeyModifiers::SHIFT),
                    ),
                    _ => {}
                }
                return true;
            }
        }
        match key.code {
            Esc => self.close_story(),
            Up | Down | Tab | BackTab => {
                self.story_run =
                    self.story_run
                        .saturating_add_signed(if matches!(key.code, Up | BackTab) {
                            -1
                        } else {
                            1
                        });
                self.story_byte = 0;
                self.story_status();
            }
            Home => self.story_byte = 0,
            End => self.story_byte = n,
            Left => self.story_byte = self.story_byte.min(n).saturating_sub(1),
            Right => self.story_byte = self.story_byte.saturating_add(1).min(n),
            Backspace => self.story_type("", true),
            Delete if self.story_byte == usize::MAX => self.story_type("", false),
            Delete if self.story_byte < n => {
                self.story_byte += 1;
                self.story_type("", true);
            }
            Enter => {
                let Some((path, _)) = self.story_position() else {
                    return true;
                };
                let next = self.story_run_end(false);
                let edit = DocEdit::InsertParagraphAfter {
                    after_path: Some(path),
                    runs: vec![],
                    heading_level: None,
                    align: None,
                    style_id: None,
                    list: None,
                };
                match self.story_apply(vec![edit]) {
                    Ok(()) => {
                        self.story_run = next;
                        self.story_byte = 0;
                        self.story_status();
                    }
                    Err(e) => self.status = e,
                }
            }
            Char('e' | 'E') if key.modifiers.contains(KeyModifiers::ALT) => {
                self.story_command(Cmd::SwitchStory)
            }
            F(1 | 3 | 4 | 5 | 6 | 9 | 12) => return false,
            _ => {}
        }
        true
    }
    pub(super) fn story_field(&mut self, name: &str) {
        let Some((path, at_char)) = self.story_position() else {
            self.status = "Open a header or footer first".into();
            return;
        };
        let edit = DocEdit::InsertField {
            path,
            at_char,
            instruction: name.into(),
            cached_result: None,
        };
        if let Err(e) = self.story_apply(vec![edit]) {
            self.status = e;
        }
    }
    pub(super) fn page_total(&mut self) -> Result<(), String> {
        let (i, kind, slot) = self.editing_story.ok_or("Open a header or footer first")?;
        let (blocks, _) = self.story_blocks(Story::Header(Some(i), kind, slot));
        let paths: Vec<_> = blocks
            .iter()
            .filter_map(|b| {
                if let BodyBlock::Paragraph(p) = b {
                    Some(p.path.clone())
                } else {
                    None
                }
            })
            .collect();
        if blocks.is_empty() {
            self.apply_semantic_edit(DocEdit::SetHeaderFooter {
                section_index: Some(i),
                kind,
                slot,
                action: HeaderFooterAction::Set {
                    text_runs: vec![],
                    align: None,
                    page_numbers: Some(PageNumberStyle::PageOfTotal),
                },
            })?;
            self.story_status();
            self.reveal_story();
            return Ok(());
        }
        let part = if kind == HeaderFooterKind::Footer {
            "ftr"
        } else {
            "hdr"
        };
        let field = |name: &str, at| DocEdit::InsertField {
            path: format!("/{part}/p[{}]", paths.len() + 1),
            at_char: Some(at),
            instruction: name.into(),
            cached_result: None,
        };
        let para = DocEdit::InsertParagraphAfter {
            after_path: paths.last().cloned(),
            runs: vec![StyledRunInput {
                text: "Page  of ".into(),
                ..Default::default()
            }],
            heading_level: None,
            align: None,
            style_id: None,
            list: None,
        };
        self.story_apply(vec![para, field("NUMPAGES", 9), field("PAGE", 5)])
    }
    pub(super) fn story_command(&mut self, cmd: Cmd) {
        use Cmd::*;
        use HeaderFooterSlot::*;
        let (mut sec, mut kind, mut slot) = self
            .editing_story
            .or(self.story_highlight)
            .unwrap_or((self.section(), HeaderFooterKind::Header, Default));
        match cmd {
            CloseStory => return self.close_story(),
            Header => kind = HeaderFooterKind::Header,
            Footer => kind = HeaderFooterKind::Footer,
            SwitchStory if self.editing_story.is_some() => {
                kind = if kind == HeaderFooterKind::Header {
                    HeaderFooterKind::Footer
                } else {
                    HeaderFooterKind::Header
                }
            }
            PreviousSection => sec = sec.saturating_sub(1),
            NextSection => sec = (sec + 1).min(self.docx.sections().len().saturating_sub(1)),
            FirstSlot | DifferentFirst => slot = First,
            EvenSlot | DifferentEven => slot = Even,
            DefaultSlot => slot = Default,
            RemoveStory | LinkPrevious => {
                let action = if cmd == RemoveStory {
                    HeaderFooterAction::Clear
                } else {
                    HeaderFooterAction::Inherit
                };
                self.review_edit(
                    DocEdit::SetHeaderFooter {
                        section_index: Some(sec),
                        kind,
                        slot,
                        action,
                    },
                    "Story updated".into(),
                    "Story",
                );
                return;
            }
            StoryImage => return self.dispatch_command(InlineImage),
            StoryTable => return self.dispatch_command(InsertTable),
            StoryPosition => return self.dispatch_command(PageSetup),
            StoryDate => return self.story_field("DATE"),
            PageCount => return self.story_field("NUMPAGES"),
            StoryProperty => return self.open_dialog(DialogKind::InsertField),
            _ => {}
        }
        self.begin_story(sec, kind, slot);
        if matches!(cmd, UnlinkPrevious | DifferentEven | DifferentFirst) {
            self.update_story_run(|_| {});
        }
    }
}

impl CanvasApp {
    pub(super) fn transform_selection(&mut self, cmd: Cmd) {
        let slices = self.selected_slices();
        if slices.is_empty() {
            self.status = "Select paragraphs first".into();
            return;
        }
        let mut paras = self.selection_clip().paras;
        let upper = paras
            .iter()
            .flatten()
            .any(|r| r.text.chars().any(char::is_lowercase));
        let mut batch = vec![];
        if cmd != Cmd::ChangeCase
            && slices.iter().any(|&(at, a, b)| {
                !matches!(at, Focus::Paragraph(_))
                    || a != 0
                    || self
                        .doc
                        .para_at(at)
                        .is_none_or(|p| p.text().len() != b || !p.images.is_empty())
            })
        {
            self.status = "Select whole text paragraphs".into();
            return;
        }
        if cmd == Cmd::TextToTable {
            let clip = RichClip { paras };
            let grid = clip.grid();
            let cols = grid[0].len();
            let at = slices.last().unwrap().0;
            let (_, order) =
                layout::diff_and_order(&self.baseline, &self.doc, self.track_all_changes);
            let n = order
                .iter()
                .take_while(|v| v.0 != self.doc.blocks[at.block()].id())
                .filter(|v| v.1)
                .count()
                + 1;
            batch.push(DocEdit::InsertTable {
                after_path: Some(self.live_path(at)),
                rows: grid.len(),
                cols,
            });
            for (i, row) in grid.into_iter().enumerate() {
                if row.len() != cols {
                    self.status = "Use equal numbers of tab-separated columns".into();
                    return;
                }
                for (j, runs) in row.into_iter().enumerate() {
                    batch.push(set_runs(
                        format!("/body/tbl[{n}]/tr[{}]/tc[{}]/p[1]", i + 1, j + 1),
                        runs,
                    ));
                }
            }
            batch.extend(slices.iter().rev().map(|s| DocEdit::DeleteParagraph {
                path: self.live_path(s.0),
            }));
        } else {
            if cmd == Cmd::Sort {
                paras.sort_by_cached_key(|runs| {
                    runs.iter().map(|r| r.text.as_str()).collect::<String>()
                });
            }
            for (i, (at, a, b)) in slices.into_iter().enumerate() {
                let p = self.doc.para_at(at).unwrap();
                let runs = if cmd == Cmd::Sort {
                    paras[i].clone()
                } else {
                    let mut runs = p.runs_in(0, a);
                    let mut mid = p.runs_in(a, b);
                    for r in &mut mid {
                        r.text = if upper {
                            r.text.to_uppercase()
                        } else {
                            r.text.to_lowercase()
                        };
                    }
                    runs.extend(mid);
                    runs.extend(p.runs_in(b, p.text().len()));
                    runs
                };
                batch.push(set_runs(self.live_path(at), runs));
            }
        }
        if let Err(e) = self.apply_edits_with_options(&batch, self.edit_options()) {
            self.status = e;
        }
    }
}
