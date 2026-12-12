//! Canvas commands without keyboard shortcuts. Inputs use the same line editor as Alt+E.
use super::*;
use anyhow::{bail, Context};
use bitefoundry_docx::types::{
    BodyBlock, CellMargins, DocumentProtection, InlineSegment, LineNumbering, PageBorders,
    PageVerticalAlign, ParagraphData, ParagraphSpacing, RowHeight, RowHeightRule, SectionBreakType,
    TableLook,
};
use layout::BlockId;
use picker::PaletteAction as Action;

const LISTS: [ListKind; 10] = [
    ListKind::Bullet,
    ListKind::Decimal,
    ListKind::Ganada,
    ListKind::LowerLetter,
    ListKind::UpperLetter,
    ListKind::LowerRoman,
    ListKind::UpperRoman,
    ListKind::Chosung,
    ListKind::KoreanCounting,
    ListKind::DecimalEnclosedCircle,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Story {
    Header(Option<usize>, HeaderFooterKind, HeaderFooterSlot),
    Note(NoteKind, i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    Palette(Action),
    Rich(Story),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Choice {
    target: String,
    summary: String,
    run: usize,
}

/// A line prompt with an optional list of document targets, navigated using Up/Down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorPrompt {
    command: Command,
    hint: &'static str,
    choices: Vec<Choice>,
    selected: usize,
    pub(super) text: String,
}

impl AuthorPrompt {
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
        let (_, order) = layout::diff_and_order(&self.baseline, &self.doc, self.track_all_changes);
        self.path_in_order(at, &order)
    }

    fn path_in_order(&self, at: Focus, order: &[(BlockId, bool)]) -> String {
        let Some(block) = self.doc.blocks.get(at.block()) else {
            return String::new();
        };
        let position = |id| order.iter().position(|(b, _)| *b == id);
        // A picture brought back by undo after save can have its own new paragraph.
        let own = match at {
            Focus::Image { image_idx, .. } => self
                .doc
                .para(at.block())
                .and_then(|p| p.images.get(image_idx))
                .and_then(|i| position(i.id)),
            _ => None,
        };
        let idx = own.or_else(|| position(block.id())).unwrap();
        let path = layout::live_path(order, idx);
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
        self.doc
            .para_at(at)
            .map_or(0, |p| p.text()[..byte].chars().count())
    }

    fn live_doc(&self) -> Result<DocxDocument> {
        let diff = diff_to_edits_with(&self.baseline, &self.doc, self.track_all_changes);
        let (bytes, _) = self.docx.apply_edits_bytes(&diff, &self.edit_options())?;
        Ok(DocxDocument::from_bytes(bytes, OpcConfig::default())?)
    }

    fn refresh_fields(&mut self) -> Result<()> {
        let live = self.live_doc()?;
        let (bytes, count) = crate::ops::update_fields_draft_bytes(&live, &self.edit_options())?;
        self.commit_draft(bytes, None).map_err(anyhow::Error::msg)?;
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
        let (mut edits, order) =
            layout::diff_and_order(&self.baseline, &self.doc, self.track_all_changes);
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
                edits.push(upsert_style(
                    "DefaultParagraphFont; Default Paragraph Font; character",
                )?);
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
            edits.push(set_runs(self.path_in_order(at, &order), runs));
        }
        let (bytes, _) = self.docx.apply_edits_bytes(&edits, &self.edit_options())?;
        self.commit_draft(bytes, None).map_err(anyhow::Error::msg)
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

    fn cycle_underline(&mut self) {
        if self.locked(Change::Format) {
            return;
        }
        let styles = [
            "single", "double", "dotted", "dash", "wave", "thick", "words", "none",
        ];
        let current = self
            .style
            .underline_style
            .as_deref()
            .or(self.style.underline.then_some("single"));
        let i = styles
            .iter()
            .position(|s| Some(*s) == current)
            .map_or(0, |n| (n + 1) % styles.len());
        self.apply_style(|run| {
            run.underline = styles[i] != "none";
            run.underline_style = Some(styles[i].into());
        });
        self.status = format!("Underline: {}", styles[i]);
    }

    pub(super) fn start_authoring(&mut self, action: Action) {
        if let Err(error) = self.start_action(action) {
            self.status = format!("{error:#}");
        }
    }

    fn start_action(&mut self, action: Action) -> Result<()> {
        use Action::*;
        let mut choices = Vec::new();
        let mut selected = None;
        let hint = match action {
            DoubleStrike => {
                self.toggle_style(
                    |r| r.double_strike == Some(true),
                    |r, on| r.double_strike = Some(on),
                );
                return Ok(());
            }
            UnderlineStyle => {
                self.cycle_underline();
                return Ok(());
            }
            ClearHighlight => {
                self.apply_style(|r| r.highlight = Some("none".into()));
                return Ok(());
            }
            Refresh => return self.refresh_fields(),
            TrackFile => {
                let enabled = !self.docx.track_revisions();
                self.apply_semantic_edit(DocEdit::SetTrackRevisions { enabled })
                    .map_err(anyhow::Error::msg)?;
                self.status = format!(
                    "File trackRevisions: {} (session TRK unchanged)",
                    if enabled { "on" } else { "off" }
                );
                return Ok(());
            }
            LetterSpacing => "Letter spacing (twips or clear)",
            EastAsianFont => "East Asian font (name or clear)",
            UpsertStyle => "Style: id; name; paragraph|character; bold italic color=RRGGBB size=24",
            Defaults => "Defaults: font=Arial; ea=Gulim; size=24 (half pt); line=240",
            List => {
                choices = LISTS
                    .iter()
                    .enumerate()
                    .map(|(i, k)| Choice {
                        target: (i + 1).to_string(),
                        summary: format!("{k:?}"),
                        run: 0,
                    })
                    .collect();
                "List (↑↓ or 1–10)"
            }
            Restart => "Restart list at (0 or higher)",
            Table | Row | Cell if !matches!(self.focus(), Focus::Cell { .. }) => {
                bail!("Select a table cell first")
            }
            Table => "Table: align=center; indent=0; look=first_row; margins=80; shading=EEEEEE",
            Row => "Row height: auto | at_least 360 | exact 360 (twips)",
            Cell => "Cell: margins=top,right,bottom,left; nowrap=true|false",
            Properties => "Properties: title=...; creator=...; clear subject",
            Protection => "Protection: readonly|forms|comments|tracked|clear [force_unprotect]",
            InsertSection => "Break: next_page|continuous|odd_page|even_page|next_column",
            DeleteSection => {
                choices = self
                    .docx
                    .sections()
                    .iter()
                    .enumerate()
                    .filter_map(|(i, s)| {
                        Some(Choice {
                            target: (i + 1).to_string(),
                            summary: s.end_para_path.clone()?,
                            run: 0,
                        })
                    })
                    .collect();
                if choices.is_empty() {
                    bail!("No section break")
                };
                "Delete break after section (↑↓ or number)"
            }
            Decorations => "Page: background=hex; border=hex; align=center; lines=1; section=1",
            AddBookmark => "Bookmark name",
            DeleteBookmark => {
                choices = self
                    .docx
                    .bookmarks()
                    .iter()
                    .map(|b| Choice {
                        target: b.name.clone(),
                        summary: b.text.clone(),
                        run: 0,
                    })
                    .collect();
                "Delete bookmark (↑↓ or name)"
            }
            Field => "Field: DATE | PAGE | NUMPAGES | REF name [; cached text]",
            InlineImage => "Insert image at caret (PNG/JPEG/BMP/WebP/GIF path)",
            ReplaceImage => {
                if self.image.is_none() {
                    bail!("Select an image first")
                }
                "Replace image (PNG/JPEG/BMP/WebP/GIF path)"
            }
            InsertTextbox => "Textbox text (| separates paragraphs)",
            EditTextbox | DeleteTextbox | DeleteEquation | UpdateChart | DeleteChart => {
                // Re-read engine targets after the local diff. A paragraph may contain
                // multiple charts, equations or boxes, each with its own ordinal.
                let doc = self.live_doc()?;
                let focus = self.live_path(self.focus());
                let mut add = |path: &str, target: &str, summary: String| {
                    if path == focus {
                        selected.get_or_insert(choices.len());
                    }
                    choices.push(Choice {
                        target: target.into(),
                        summary,
                        run: 0,
                    });
                };
                let hint = match action {
                    EditTextbox | DeleteTextbox => {
                        for b in doc.textboxes() {
                            add(&b.anchor_path, &b.target, b.paragraphs.join("|"));
                        }
                        if action == EditTextbox {
                            "New text (| separates paragraphs)"
                        } else {
                            "Delete textbox"
                        }
                    }
                    DeleteEquation => {
                        for e in doc.equations() {
                            add(&e.para_path, &e.target, e.latex.clone());
                        }
                        "Delete equation"
                    }
                    _ => {
                        for c in doc.charts() {
                            add(
                                &c.para_path,
                                &c.target,
                                format!(
                                    "{} {} ({} series)",
                                    c.chart_type,
                                    c.title.as_deref().unwrap_or_default(),
                                    c.series.len()
                                ),
                            );
                        }
                        if action == UpdateChart {
                            "New title or JSON (title/categories/series)"
                        } else {
                            "Delete chart"
                        }
                    }
                };
                if choices.is_empty() {
                    bail!("No matching object in document")
                }
                hint
            }
        };
        self.prompt = Some(Prompt::Author(Box::new(AuthorPrompt {
            command: Command::Palette(action),
            hint,
            choices,
            selected: selected.unwrap_or(0),
            text: String::new(),
        })));
        Ok(())
    }

    pub(super) fn rich_header(&mut self, kind: HeaderFooterKind, slot: HeaderFooterSlot) {
        let section = self.story_section.take();
        self.rich_prompt(Story::Header(section, kind, slot));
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
        self.prompt = Some(Prompt::Author(Box::new(AuthorPrompt {
            command: Command::Rich(story),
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

    pub(super) fn submit_authoring(&mut self, prompt: AuthorPrompt) {
        if let Err(err) = self.submit(prompt) {
            self.status = format!("Edit failed: {err:#}");
        }
    }

    fn submit(&mut self, prompt: AuthorPrompt) -> Result<()> {
        use Action::*;
        let choice = prompt.choices.get(prompt.selected);
        let target = || {
            choice
                .context("Select a target")
                .map(|item| item.target.clone())
        };
        let typed = prompt.text.trim();
        let selected = || {
            if typed.is_empty() {
                target()
            } else {
                Ok(typed.to_string())
            }
        };
        let path = || self.live_path(self.focus());
        let at_char = Some(self.at_char(self.focus(), self.caret()));
        let mut opts = self.edit_options();
        let edit = match prompt.command {
            Command::Rich(story) => self.story_edit(story, choice.unwrap(), prompt.text)?,
            Command::Palette(action) => match action {
                LetterSpacing => {
                    let spacing = if typed == "clear" { 0 } else { typed.parse()? };
                    self.apply_style(|r| r.letter_spacing_twips = Some(spacing));
                    return Ok(());
                }
                EastAsianFont => {
                    if typed.is_empty() || typed == "clear" {
                        let defaults = self.docx.doc_defaults();
                        let base = defaults
                            .east_asia_font
                            .clone()
                            .or_else(|| defaults.font.clone());
                        self.apply_style(|r| {
                            r.east_asia_font = base
                                .clone()
                                .or_else(|| r.font.clone())
                                .filter(|f| Some(f) != r.font.as_ref());
                        });
                    } else {
                        self.apply_style(|r| r.east_asia_font = Some(typed.into()));
                    }
                    return Ok(());
                }
                UpsertStyle => upsert_style(typed)?,
                Defaults => defaults(typed)?,
                List => {
                    let pick = selected()?;
                    let kind = LISTS
                        .iter()
                        .enumerate()
                        .find(|(i, k)| {
                            pick == (i + 1).to_string()
                                || format!("{k:?}").eq_ignore_ascii_case(&pick.replace('_', ""))
                        })
                        .context("Choose a list from 1 to 10")?
                        .1;
                    self.set_list(Some(*kind), None);
                    return Ok(());
                }
                Restart => {
                    let start: i32 = typed.parse()?;
                    if start < 0 {
                        bail!("Enter 0 or a positive list number")
                    }
                    let kind = self.list_kind().context("Select a numbered list")?;
                    self.set_list(Some(kind), Some(start));
                    return Ok(());
                }
                Table | Row | Cell => table_edit(action, &path(), typed)?,
                Properties => {
                    let mut props = self.docx.core_properties();
                    for entry in entries(typed)? {
                        let (name, value) = if let Some(name) = entry.strip_prefix("clear ") {
                            (name.trim(), None)
                        } else {
                            let (name, value) = pair(entry)?;
                            (name, Some(value.to_string()))
                        };
                        let field = match name {
                            "title" => &mut props.title,
                            "creator" | "author" => &mut props.creator,
                            "subject" => &mut props.subject,
                            "description" => &mut props.description,
                            "keywords" => &mut props.keywords,
                            "last_modified_by" => &mut props.last_modified_by,
                            "category" => &mut props.category,
                            "content_status" => &mut props.content_status,
                            "created" => &mut props.created,
                            "modified" => &mut props.modified,
                            "revision" => &mut props.revision,
                            _ => bail!("Unknown property {name}"),
                        };
                        *field = value;
                    }
                    DocEdit::SetCoreProperties(props)
                }
                Protection => {
                    let (kind, force) = typed
                        .strip_suffix(" force_unprotect")
                        .map_or((typed, false), |k| (k.trim(), true));
                    if self.docx.protection().is_some() && !force {
                        bail!("Changing existing protection requires explicit force_unprotect")
                    }
                    opts.force_unprotect = force;
                    let protection = match kind {
                        "clear" => None,
                        _ => Some(DocumentProtection {
                            kind: match kind {
                                "readonly" | "read_only" => ProtectionKind::ReadOnly,
                                "comments" => ProtectionKind::Comments,
                                "forms" => ProtectionKind::Forms,
                                "tracked" | "tracked_changes" => ProtectionKind::TrackedChanges,
                                _ => bail!("Enter readonly, forms, comments, tracked or clear"),
                            },
                            enforced: true,
                            formatting: false,
                        }),
                    };
                    DocEdit::SetDocumentProtection { protection }
                }
                InsertSection => DocEdit::InsertSectionBreak {
                    after_path: path(),
                    break_type: match typed {
                        "" | "next_page" => SectionBreakType::NextPage,
                        "continuous" => SectionBreakType::Continuous,
                        "odd_page" => SectionBreakType::OddPage,
                        "even_page" => SectionBreakType::EvenPage,
                        "next_column" => SectionBreakType::NextColumn,
                        _ => bail!("Unknown section break {typed}"),
                    },
                },
                DeleteSection => DocEdit::DeleteSectionBreak {
                    section_index: section_number(&selected()?)?,
                },
                Decorations => decorations(typed)?,
                AddBookmark => {
                    let slices = self.selected_slices();
                    let (start_path, start_char, end_path, end_char) =
                        match (slices.first(), slices.last()) {
                            (Some(&(first, from, _)), Some(&(last, _, to))) => (
                                self.live_path(first),
                                Some(self.at_char(first, from)),
                                (last != first).then(|| self.live_path(last)),
                                Some(self.at_char(last, to)),
                            ),
                            _ => (path(), at_char, None, at_char),
                        };
                    DocEdit::AddBookmark {
                        name: typed.into(),
                        start_path,
                        start_char,
                        end_path,
                        end_char,
                    }
                }
                DeleteBookmark => DocEdit::DeleteBookmark { name: selected()? },
                Field => {
                    let (instruction, cached_result) =
                        typed.split_once(';').map_or((typed, None), |(a, b)| {
                            (a.trim(), Some(b.trim().to_string()))
                        });
                    DocEdit::InsertField {
                        path: path(),
                        at_char,
                        instruction: instruction.into(),
                        cached_result,
                    }
                }
                InlineImage | ReplaceImage => {
                    let (_, image_bytes, alt_name) = Self::read_image(typed)?;
                    let extension = image::decode(&image_bytes)
                        .map_err(anyhow::Error::msg)?
                        .1
                        .to_string();
                    if action == InlineImage {
                        DocEdit::InsertInlineImage {
                            path: path(),
                            at_char,
                            image_bytes,
                            extension,
                            width_emu: None,
                            height_emu: None,
                            alt_name,
                        }
                    } else {
                        let Focus::Image { block, image_idx } = self.focus() else {
                            bail!("Select an image first")
                        };
                        DocEdit::ReplaceImage {
                            path: path(),
                            drawing_index: self.live_drawing(block, image_idx),
                            image_bytes,
                            extension,
                            alt_name,
                        }
                    }
                }
                InsertTextbox | EditTextbox => {
                    let paragraphs = prompt.text.split('|').map(str::to_string).collect();
                    if action == InsertTextbox {
                        DocEdit::InsertTextbox {
                            path: path(),
                            paragraphs,
                            width_emu: 3_600_000,
                            height_emu: 1_080_000,
                            x_emu: 0,
                            y_emu: 0,
                            wrap: Default::default(),
                            fill_color: None,
                            border_color: None,
                        }
                    } else {
                        DocEdit::SetTextboxText {
                            target: target()?,
                            paragraphs,
                        }
                    }
                }
                DeleteTextbox => DocEdit::DeleteTextbox { target: target()? },
                DeleteEquation => DocEdit::DeleteEquation { target: target()? },
                DeleteChart => DocEdit::DeleteChart { target: target()? },
                UpdateChart => {
                    #[derive(serde::Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct Data {
                        title: Option<String>,
                        categories: Option<Vec<String>>,
                        series: Option<Vec<bitefoundry_docx::ChartSeriesInput>>,
                    }
                    let data = if typed.starts_with('{') {
                        serde_json::from_str(typed)?
                    } else {
                        Data {
                            title: Some(typed.into()),
                            categories: None,
                            series: None,
                        }
                    };
                    DocEdit::UpdateChart {
                        target: target()?,
                        title: data.title,
                        categories: data.categories,
                        series: data.series,
                        embedded_xlsx_bytes: None,
                    }
                }
                TrackFile | DoubleStrike | UnderlineStyle | ClearHighlight | Refresh => {
                    unreachable!("immediate action")
                }
            },
        };
        self.apply_with_options(edit, opts)
            .map_err(anyhow::Error::msg)?;
        self.status = "Document updated".into();
        Ok(())
    }
}

fn set_runs(path: String, runs: Vec<StyledRunInput>) -> DocEdit {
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

fn entries(input: &str) -> Result<impl Iterator<Item = &str>> {
    if input.is_empty() {
        bail!("Enter a property and value")
    }
    Ok(input.split(';').map(str::trim))
}

fn pair(entry: &str) -> Result<(&str, &str)> {
    let (key, value) = entry.split_once('=').context("Use name=value")?;
    if value.trim().is_empty() {
        bail!("Supply a value for {key} or use clear")
    }
    Ok((key.trim(), value.trim()))
}

fn defaults(input: &str) -> Result<DocEdit> {
    let (mut font, mut east_asia_font, mut font_size_half_pt, mut spacing, mut color) =
        (None, None, None, None, None);
    for entry in entries(input)? {
        let (key, v) = pair(entry)?;
        match key {
            "font" => font = Some(v.into()),
            "ea" | "east_asia_font" => east_asia_font = Some(v.into()),
            "size" => font_size_half_pt = Some(v.parse()?),
            "color" => color = Some(v.trim_start_matches('#').into()),
            "line" => {
                spacing = Some(ParagraphSpacing {
                    line: Some(v.parse()?),
                    line_rule: Some("auto".into()),
                    ..Default::default()
                })
            }
            _ => bail!("Unknown default {key}"),
        }
    }
    Ok(DocEdit::SetDocDefaults {
        font,
        east_asia_font,
        font_size_half_pt,
        color,
        spacing,
        align: None,
    })
}

fn upsert_style(input: &str) -> Result<DocEdit> {
    let mut fields = entries(input)?;
    let style_id = fields.next().unwrap().into();
    let name = fields.next().filter(|s| !s.is_empty()).map(str::to_string);
    let is_character = match fields.next() {
        Some("character" | "char") => true,
        Some("paragraph" | "para") => false,
        _ => bail!("Use id; name; paragraph|character; bold italic"),
    };
    let mut run_props = None;
    for attr in fields.flat_map(str::split_whitespace) {
        let r = run_props.get_or_insert_with(|| Box::new(StyledRunInput::default()));
        match attr {
            "bold" => r.bold = true,
            "italic" => r.italic = true,
            "underline" => r.underline = true,
            _ => match pair(attr)? {
                ("color", v) => r.color = Some(v.trim_start_matches('#').into()),
                ("size", v) => r.font_size_half_pt = Some(v.parse()?),
                ("font", v) => r.font = Some(v.into()),
                _ => bail!("Unknown style attribute {attr}"),
            },
        }
    }
    Ok(DocEdit::UpsertStyle {
        style_id,
        name,
        is_character,
        run_props,
        based_on: None,
        next: None,
        is_default: None,
        quick_format: None,
        para_props: None,
    })
}

fn change<T>(value: &str, parse: impl FnOnce(&str) -> Result<T>) -> Result<PropChange<T>> {
    if value == "clear" {
        Ok(PropChange::Clear)
    } else {
        Ok(PropChange::Set(parse(value)?))
    }
}

fn color(value: &str) -> Result<String> {
    let hex = value.trim_start_matches('#');
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("Use a six-digit RGB color")
    }
    Ok(hex.to_string())
}

fn margins(input: &str) -> Result<CellMargins> {
    let values = input
        .split(',')
        .map(|s| s.trim().parse::<u32>())
        .collect::<Result<Vec<_>, _>>()?;
    let (top, right, bottom, left) = match *values.as_slice() {
        [x] => (x, x, x, x),
        [t, r, b, l] => (t, r, b, l),
        _ => bail!("Margins: one value or top,right,bottom,left in twips"),
    };
    Ok(CellMargins {
        top: Some(top),
        right: Some(right),
        bottom: Some(bottom),
        left: Some(left),
    })
}

fn table_edit(action: Action, path: &str, input: &str) -> Result<DocEdit> {
    let (cell, _) = path.rsplit_once("/p[").context("Select a cell")?;
    let (table, tail) = cell.split_once("/tr[").context("Select a table")?;
    let table_path = table.into();
    if action == Action::Row {
        let row = tail.split(']').next().unwrap().parse()?;
        let height = change(input, |s| {
            let (rule, val_twips) = match s.split_whitespace().collect::<Vec<_>>().as_slice() {
                ["auto"] => (RowHeightRule::Auto, 0),
                ["at_least" | "atleast", v] => (RowHeightRule::AtLeast, v.parse()?),
                ["exact", v] => (RowHeightRule::Exact, v.parse()?),
                _ => bail!("Use auto, at_least N or exact N"),
            };
            Ok(RowHeight { val_twips, rule })
        })?;
        return Ok(DocEdit::SetTableRowProps {
            table_path,
            row,
            height: Some(height),
            cant_split: None,
            tbl_header: None,
        });
    }
    let (mut align, mut indent_dxa, mut tbl_look, mut shading, mut cell_margins, mut no_wrap) =
        (None, None, None, None, None, None);
    for entry in entries(input)? {
        let (key, v) = pair(entry)?;
        match (action, key) {
            (_, "margins") => cell_margins = Some(change(v, margins)?),
            (Action::Cell, "nowrap" | "no_wrap") => no_wrap = Some(v.parse()?),
            (Action::Table, "align") => {
                align = Some(change(v, |s| {
                    Ok(match s {
                        "left" => ParagraphAlign::Left,
                        "center" => ParagraphAlign::Center,
                        "right" => ParagraphAlign::Right,
                        _ => bail!("Choose left, center or right"),
                    })
                })?)
            }
            (Action::Table, "indent") => indent_dxa = Some(change(v, |s| Ok(s.parse()?))?),
            (Action::Table, "shading") => shading = Some(change(v, color)?),
            (Action::Table, "look") => {
                let mut look = TableLook::default();
                for flag in v.split(',').map(str::trim) {
                    match flag {
                        "first_row" => look.first_row = true,
                        "last_row" => look.last_row = true,
                        "first_column" => look.first_column = true,
                        "last_column" => look.last_column = true,
                        "no_h_band" => look.no_h_band = true,
                        "no_v_band" => look.no_v_band = true,
                        "none" => {}
                        _ => bail!("Unknown table look {flag}"),
                    }
                }
                tbl_look = Some(look);
            }
            _ => bail!("Unknown property {key}"),
        }
    }
    Ok(if action == Action::Cell {
        DocEdit::TableStyleCell {
            cell_path: cell.into(),
            margins: cell_margins,
            no_wrap,
            shading: PropChange::Keep,
            v_align: PropChange::Keep,
            borders: None,
            text_direction: None,
        }
    } else {
        DocEdit::SetTableProps {
            table_path,
            align,
            indent_dxa,
            tbl_look,
            shading,
            cell_margins,
            borders: None,
            tbl_style: None,
            layout_fixed: None,
        }
    })
}

fn section_number(input: &str) -> Result<usize> {
    input
        .parse::<usize>()?
        .checked_sub(1)
        .context("Sections start at 1")
}

fn decorations(input: &str) -> Result<DocEdit> {
    let mut section_index = None;
    let mut page_borders = PropChange::Keep;
    let mut page_background = PropChange::Keep;
    let mut vertical_align = PropChange::Keep;
    let mut line_numbering = PropChange::Keep;
    for entry in entries(input)? {
        let (key, v) = pair(entry)?;
        match key {
            "section" => section_index = Some(section_number(v)?),
            "background" => page_background = change(v, color)?,
            "border" => {
                page_borders = change(v, |s| {
                    let side = Some(BorderSpec {
                        style: "single".into(),
                        size_eighths_pt: Some(8),
                        color: Some(color(s)?),
                    });
                    Ok(PageBorders {
                        top: side.clone(),
                        bottom: side.clone(),
                        left: side.clone(),
                        right: side,
                        ..Default::default()
                    })
                })?
            }
            "align" => {
                vertical_align = change(v, |s| {
                    Ok(match s {
                        "top" => PageVerticalAlign::Top,
                        "center" => PageVerticalAlign::Center,
                        "bottom" => PageVerticalAlign::Bottom,
                        "both" => PageVerticalAlign::Both,
                        _ => bail!("Choose top, center, bottom or both"),
                    })
                })?
            }
            "lines" => {
                line_numbering = change(v, |s| {
                    Ok(LineNumbering {
                        count_by: Some(s.parse()?),
                        ..Default::default()
                    })
                })?
            }
            _ => bail!("Unknown decoration {key}"),
        }
    }
    Ok(DocEdit::SetPageDecorations {
        section_index,
        page_borders,
        page_background,
        vertical_align,
        line_numbering,
    })
}
