//! The fonts text is drawn with: those of the host and of `--font-dir`, and the report of the
//! text that none of them has a glyph for.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::OnceLock;

use anyhow::{bail, ensure, Result};
use bitefoundry_docx::StyledRunInput;
use cosmic_text::{fontdb, Attrs, Buffer, Cursor, FontSystem, Metrics, Shaping};
use serde::Serialize;
use unicode_script::{Script, UnicodeScript};

use crate::canvas::chart_render::ChartFigure;
use crate::canvas::layout::{
    offset_of, watermark_buffer, CanvasBlock, InstalledFonts, OffsetMap, ParaBlock,
};
use crate::canvas::math_layout::{missing_clusters, MathBox, MathDraw};
use crate::canvas::paginate::{
    PageHeaderFooter, PageLayout, PageSheet, PageSliceKind, PaginatedTable, ResolvedStoryPara,
    StoryBlock,
};
use crate::canvas::table::TableBlock;

pub const FONT_DIR_ENV: &str = "BITEFOUNDRY_FONT_DIR";
/// How many different characters a warning quotes.
const SAMPLE_CHARS: usize = 20;

static FONT_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Adds the fonts of `dir`, else of the directory `BITEFOUNDRY_FONT_DIR` names, to those of the
/// host. Called once at startup, before the fonts are first read.
pub fn set_font_dir(dir: Option<PathBuf>) -> Result<()> {
    let env = || std::env::var_os(FONT_DIR_ENV).filter(|dir| !dir.is_empty());
    if let Some(dir) = dir.or_else(|| env().map(PathBuf::from)) {
        ensure!(dir.is_dir(), "font directory {} not found", dir.display());
        let _ = FONT_DIR.set(dir);
    }
    Ok(())
}

pub(crate) fn load_font_dir(db: &mut fontdb::Database) {
    if let Some(dir) = FONT_DIR.get() {
        db.load_fonts_dir(dir);
    }
}

/// [`crate::canvas::layout::shared_font_system`], or why no text can be drawn at all.
pub fn font_system() -> Result<FontSystem> {
    let fonts = crate::canvas::layout::shared_font_system();
    if fonts.db().is_empty() {
        bail!(
            "no usable fonts found: install a font package (such as fonts-dejavu or \
             fonts-noto-cjk), or name a directory of font files with --font-dir <DIR> or \
             {FONT_DIR_ENV}"
        );
    }
    Ok(fonts)
}

/// The text of an output that no font has a glyph for: it is drawn as empty boxes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MissingGlyphs {
    pub code: &'static str,
    /// Clusters without a glyph, each counted once for every place the output draws it.
    pub count: usize,
    pub scripts: Vec<String>,
    /// The fonts the document names for that text.
    pub requested_fonts: Vec<String>,
    pub sample_chars: String,
    pub hint: String,
}

impl std::fmt::Display for MissingGlyphs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let scripts = self.scripts.join(", ");
        write!(
            f,
            "{} characters have no font ({scripts}: {})",
            self.count, self.sample_chars
        )
    }
}

#[derive(Default)]
struct Tally {
    count: usize,
    chars: BTreeMap<char, usize>,
    requested: BTreeSet<String>,
    /// The lines counted, by buffer: a row on two pages is visited on both.
    seen: HashSet<(usize, usize)>,
}

/// The font `runs` name for the character at byte `at` of their text.
fn requested(runs: &[StyledRunInput], mut at: usize, east_asian: bool) -> Option<&str> {
    let run = runs.iter().find(|run| {
        let inside = at < run.text.len();
        if !inside {
            at -= run.text.len();
        }
        inside
    })?;
    let own = run.east_asia_font.as_deref().filter(|_| east_asian);
    own.or(run.font.as_deref())
}

fn east_asian(c: char) -> bool {
    use Script::{Bopomofo, Han, Hangul, Hiragana, Katakana};
    matches!(c.script(), Bopomofo | Han | Hangul | Hiragana | Katakana)
}

impl Tally {
    /// Counts the lines of `buffer` that `shown` takes; `font` names the font asked for at a
    /// byte of the text of the buffer.
    fn buffer<'a>(
        &mut self,
        buffer: &Buffer,
        shown: impl Fn(usize) -> bool,
        font: impl Fn(usize, bool) -> Option<&'a str>,
    ) {
        let id = std::ptr::from_ref(buffer) as usize;
        for (i, run) in buffer.layout_runs().enumerate().filter(|(i, _)| shown(*i)) {
            let absent = missing_clusters(&run);
            if absent.is_empty() || !self.seen.insert((id, i)) {
                continue;
            }
            self.count += absent.len();
            for (start, end) in absent {
                let text = &run.text[start..end];
                for c in text.chars().filter(|c| !c.is_whitespace()) {
                    *self.chars.entry(c).or_default() += 1;
                }
                let at = offset_of(buffer, Cursor::new(run.line_i, start));
                let name = font(at, text.chars().any(east_asian));
                self.requested.extend(name.map(str::to_owned));
            }
        }
    }

    /// Counts `text`, which its painter shapes only when it draws it.
    fn label(&mut self, fonts: &mut FontSystem, text: &str, font: Option<&str>) {
        if text.is_ascii() {
            return;
        }
        let mut buffer = Buffer::new(fonts, Metrics::new(16., 20.));
        let attrs = Attrs::new().family(InstalledFonts::of(fonts).family(font));
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(fonts, false);
        self.buffer(&buffer, |_| true, |_, _| font);
        // The next label may be shaped at the same address.
        self.seen.remove(&(std::ptr::from_ref(&buffer) as usize, 0));
    }

    fn para(
        &mut self,
        fonts: &mut FontSystem,
        src: &ParaBlock,
        (buffer, offsets): (&Buffer, &OffsetMap),
        shown: impl Fn(usize) -> bool,
    ) {
        if let Some(list) = src.list.as_ref().filter(|_| shown(0)) {
            self.label(fonts, &list.marker, src.font_at(0));
        }
        self.buffer(buffer, shown, |at, east| {
            requested(&src.runs, offsets.edited(at), east)
        });
    }

    fn table(
        &mut self,
        fonts: &mut FontSystem,
        (table, src): (&PaginatedTable, &TableBlock),
        (from, to): (i32, i32),
    ) {
        table.visit_band(src, (0, 0), from..to, &mut |p, para, _, y, clip| {
            let shown: Vec<bool> = para
                .lines(para.y_offset_px - y)
                .map(|(a, b)| a < clip.end && b > clip.start)
                .collect();
            let first = para.visible_lines.start;
            let shown = |i: usize| i >= first && shown.get(i - first) == Some(&true);
            self.para(fonts, p, (&para.buffer, &para.offsets), shown);
            for chart in &para.charts {
                let top = y + chart.rect.1;
                if top < clip.end && top + chart.rect.3 > clip.start {
                    self.chart(fonts, chart.figure.as_ref(), &chart.paras);
                }
            }
        });
    }

    fn story(&mut self, paras: &[ResolvedStoryPara]) {
        for p in paras {
            self.buffer(&p.buffer, |_| true, |at, east| requested(&p.runs, at, east));
        }
    }

    fn header_footer(&mut self, fonts: &mut FontSystem, story: &PageHeaderFooter) {
        for block in &story.blocks {
            match block {
                StoryBlock::Paragraph(p) => self.story(std::slice::from_ref(p)),
                StoryBlock::Table { shaped, source, .. } => {
                    self.table(fonts, (shaped, source), (0, shaped.total_h_px));
                }
            }
        }
    }

    fn sheet(
        &mut self,
        fonts: &mut FontSystem,
        layout: &PageLayout,
        blocks: &[CanvasBlock],
        sheet: &PageSheet,
    ) {
        for slice in &sheet.slices {
            match (&slice.kind, &blocks[slice.kind.block_idx()]) {
                (
                    PageSliceKind::Paragraph {
                        block_idx,
                        line_start,
                        line_end,
                        ..
                    },
                    CanvasBlock::Paragraph(src),
                ) => {
                    let para = &layout.paras[block_idx];
                    let shown = |i: usize| (*line_start..*line_end).contains(&i);
                    self.para(fonts, src, (&para.buffer, &para.offsets), shown);
                }
                (
                    PageSliceKind::Table {
                        block_idx,
                        repeated_header_rows,
                        rows,
                    },
                    CanvasBlock::Table(src),
                ) => {
                    let table = &layout.tables[block_idx];
                    for (from, to, _) in table.content_bands(repeated_header_rows, rows) {
                        self.table(fonts, (table, src), (from, to));
                    }
                }
                _ => {}
            }
        }
        for story in [&sheet.header, &sheet.footer].into_iter().flatten() {
            self.header_footer(fonts, story);
        }
        if let Some(mark) = &sheet.watermark {
            let size = (sheet.width_px as f32, sheet.height_px as f32);
            let (buffer, ..) = watermark_buffer(fonts, mark, size);
            self.buffer(&buffer, |_| true, |_, _| mark.font.as_deref());
            self.seen.remove(&(std::ptr::from_ref(&buffer) as usize, 0));
        }
        sheet
            .footnotes
            .iter()
            .for_each(|n| self.story(&n.paragraphs));
        sheet
            .floats
            .iter()
            .for_each(|f| self.story(&f.textbox_paras));
        for equation in &sheet.equations {
            self.math(fonts, &equation.math_box);
        }
        for chart in &sheet.charts {
            self.chart(fonts, chart.figure.as_ref(), &chart.paras);
        }
    }

    fn math(&mut self, fonts: &mut FontSystem, math: &MathBox) {
        for item in &math.items {
            if let MathDraw::Text { text, .. } = item {
                self.label(fonts, text, None);
            }
        }
    }

    fn chart(
        &mut self,
        fonts: &mut FontSystem,
        figure: Option<&ChartFigure>,
        card: &[ResolvedStoryPara],
    ) {
        self.story(card);
        if let Some(figure) = figure {
            self.math(fonts, &figure.text);
        }
    }

    fn finish(self) -> Option<MissingGlyphs> {
        if self.count == 0 {
            return None;
        }
        let mut chars: Vec<_> = self.chars.into_iter().collect();
        chars.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let scripts: BTreeSet<String> = chars
            .iter()
            .map(|(c, _)| c.script().full_name().replace('_', " "))
            .collect();
        let scripts: Vec<String> = scripts.into_iter().collect();
        Some(MissingGlyphs {
            code: "missing_glyphs",
            count: self.count,
            hint: format!(
                "install fonts that cover {}, or start docx with --font-dir <DIR> or \
                 {FONT_DIR_ENV} naming a directory that holds them",
                scripts.join(", ")
            ),
            scripts,
            requested_fonts: self.requested.into_iter().collect(),
            sample_chars: chars.iter().take(SAMPLE_CHARS).map(|(c, _)| c).collect(),
        })
    }
}

/// What the pages `sheets` of `layout` print without a glyph, as the one warning about it.
pub fn missing_glyphs<'a>(
    fonts: &mut FontSystem,
    layout: &PageLayout,
    blocks: &[CanvasBlock],
    sheets: impl IntoIterator<Item = &'a PageSheet>,
) -> Vec<MissingGlyphs> {
    let mut tally = Tally::default();
    for sheet in sheets {
        tally.sheet(fonts, layout, blocks, sheet);
    }
    tally.finish().into_iter().collect()
}

/// The same for the continuous view of `blocks`.
pub fn missing_in_blocks(fonts: &mut FontSystem, blocks: &[CanvasBlock]) -> Option<MissingGlyphs> {
    fn table(tally: &mut Tally, fonts: &mut FontSystem, t: &TableBlock) {
        for cell in t.rows.iter().flat_map(|row| &row.cells) {
            cell.paras.iter().for_each(|p| para(tally, fonts, p));
            let nested = cell.nested_tables.iter();
            nested.for_each(|t| table(tally, fonts, t));
        }
    }
    fn para(tally: &mut Tally, fonts: &mut FontSystem, p: &ParaBlock) {
        use cosmic_text::Edit;
        let font = |at, east| requested(&p.runs, at, east);
        p.editor.with_buffer(|b| tally.buffer(b, |_| true, font));
        for object in &p.web_objects {
            tally.chart(fonts, object.figure.as_ref(), &object.paras);
        }
    }
    let mut tally = Tally::default();
    for block in blocks {
        match block {
            CanvasBlock::Paragraph(p) => para(&mut tally, fonts, p),
            CanvasBlock::Table(t) => table(&mut tally, fonts, t),
        }
    }
    tally.finish()
}
