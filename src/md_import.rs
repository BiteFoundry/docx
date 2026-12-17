//! UTF-8 Markdown text (CommonMark with GFM tables, footnotes, strikethrough and task lists,
//! `$` math, `^superscript^` and `~subscript~`) as the [`MarkdownDoc`] tree the engine builds a
//! `.docx` from.

use std::iter::Peekable;

use bitefoundry_docx::{MarkdownDoc, MdBlock, MdFootnote, MdInline, MdListItem, ParagraphAlign};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, Options, Parser, Tag};

/// Containers nested deeper than this are read flat, as part of the one around them, so that
/// neither this reader nor the engine's builder recurses without bound on `>>>>...` input.
const MAX_DEPTH: usize = 64;

/// Reads the picture of an image link, as its bytes and extension.
type ImageReader<'a> = &'a dyn Fn(&str) -> Option<(Vec<u8>, String)>;

struct Reader<'a> {
    events: Peekable<Parser<'a>>,
    footnotes: Vec<MdFootnote>,
    depth: usize,
    image: ImageReader<'a>,
    /// The task list marker of the list item being read.
    task: Option<bool>,
}

/// Reads Markdown into the engine's tree. Every input gives a document: what Markdown does not
/// recognise is text, raw HTML is kept as text and an image becomes a link to its file.
pub fn parse_markdown(input: &str) -> MarkdownDoc {
    parse_markdown_with(input, &|_| None)
}

/// [`parse_markdown`] where an image `image` reads is a picture; one it cannot read stays a
/// link to its file.
pub fn parse_markdown_with(input: &str, image: ImageReader<'_>) -> MarkdownDoc {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_MATH
        | Options::ENABLE_SUPERSCRIPT
        | Options::ENABLE_SUBSCRIPT;
    let mut reader = Reader {
        events: Parser::new_ext(input, options).peekable(),
        footnotes: Vec::new(),
        depth: 0,
        image,
        task: None,
    };
    let blocks = reader.blocks();
    MarkdownDoc {
        blocks,
        footnotes: reader.footnotes,
    }
}

fn is_inline(tag: &Tag) -> bool {
    matches!(
        tag,
        Tag::Emphasis
            | Tag::Strong
            | Tag::Strikethrough
            | Tag::Superscript
            | Tag::Subscript
            | Tag::Link { .. }
            | Tag::Image { .. }
    )
}

/// The text of `inlines` without their formatting, as an image's alternative text.
fn plain_text(inlines: &[MdInline], out: &mut String) {
    for inline in inlines {
        match inline {
            MdInline::Text(text) | MdInline::Code(text) => out.push_str(text),
            MdInline::Bold(children)
            | MdInline::Italic(children)
            | MdInline::Strike(children)
            | MdInline::Superscript(children)
            | MdInline::Subscript(children)
            | MdInline::Link { children, .. } => plain_text(children, out),
            MdInline::SoftBreak | MdInline::HardBreak => out.push(' '),
            _ => {}
        }
    }
}

/// Adds text to the run of text before it, so one run of words is one `Text`.
fn push_text(out: &mut Vec<MdInline>, text: &str) {
    match out.last_mut() {
        Some(MdInline::Text(last)) => last.push_str(text),
        _ => out.push(MdInline::Text(text.to_string())),
    }
}

impl Reader<'_> {
    /// The blocks up to the end of the container just entered (its `End` is consumed) or of the
    /// input. Text directly inside the container, as in a tight list item, is a paragraph.
    fn blocks(&mut self) -> Vec<MdBlock> {
        self.depth += 1;
        let mut out = Vec::new();
        let mut flattened = 0usize;
        while let Some(event) = self.events.peek() {
            let inline = match event {
                Event::End(_) | Event::Rule => false,
                Event::Start(tag) => is_inline(tag),
                _ => true,
            };
            if inline {
                out.push(MdBlock::Paragraph(self.inlines()));
                continue;
            }
            match self.events.next() {
                Some(Event::Start(tag)) => match tag {
                    Tag::Paragraph => out.push(MdBlock::Paragraph(self.closed_inlines())),
                    Tag::Heading { level, .. } => out.push(MdBlock::Heading {
                        level: level as u8,
                        inlines: self.closed_inlines(),
                    }),
                    Tag::CodeBlock(kind) => out.push(self.code_block(kind)),
                    Tag::Table(aligns) => out.push(self.table(&aligns)),
                    _ if self.depth >= MAX_DEPTH => flattened += 1,
                    Tag::BlockQuote(_) => out.push(MdBlock::BlockQuote(self.blocks())),
                    Tag::List(start) => out.push(self.list(start)),
                    Tag::FootnoteDefinition(label) => {
                        let blocks = self.blocks();
                        self.footnotes.push(MdFootnote {
                            label: label.to_string(),
                            blocks,
                        });
                    }
                    // an HTML block and the like: its text, as paragraphs
                    _ => out.extend(self.blocks()),
                },
                Some(Event::Rule) => out.push(MdBlock::ThematicBreak),
                Some(Event::End(_)) if flattened > 0 => flattened -= 1,
                _ => break,
            }
        }
        self.depth -= 1;
        out
    }

    /// The inlines up to the next `End` or block, neither of which is consumed.
    fn inlines(&mut self) -> Vec<MdInline> {
        self.depth += 1;
        let mut out = Vec::new();
        let mut flattened = 0usize;
        loop {
            match self.events.peek() {
                Some(Event::End(_)) if flattened > 0 => {
                    flattened -= 1;
                    self.events.next();
                    continue;
                }
                None | Some(Event::End(_) | Event::Rule) => break,
                Some(Event::Start(tag)) if !is_inline(tag) => break,
                Some(_) => {}
            }
            match self.events.next() {
                Some(Event::Text(text) | Event::Html(text) | Event::InlineHtml(text)) => {
                    push_text(&mut out, &text);
                }
                Some(Event::InlineMath(latex)) => out.push(MdInline::Math {
                    latex: latex.to_string(),
                    display: false,
                }),
                Some(Event::DisplayMath(latex)) => out.push(MdInline::Math {
                    latex: latex.to_string(),
                    display: true,
                }),
                Some(Event::TaskListMarker(checked)) => self.task = Some(checked),
                Some(Event::Code(code)) => out.push(MdInline::Code(code.to_string())),
                Some(Event::SoftBreak) => out.push(MdInline::SoftBreak),
                Some(Event::HardBreak) => out.push(MdInline::HardBreak),
                Some(Event::FootnoteReference(label)) => {
                    out.push(MdInline::FootnoteRef(label.to_string()));
                }
                Some(Event::Start(_)) if self.depth >= MAX_DEPTH => flattened += 1,
                Some(Event::Start(tag)) => {
                    let children = self.closed_inlines();
                    let picture = match &tag {
                        Tag::Image { dest_url, .. } => (self.image)(dest_url),
                        _ => None,
                    };
                    if let Some((data, ext)) = picture {
                        let mut alt = String::new();
                        plain_text(&children, &mut alt);
                        out.push(MdInline::Image { alt, data, ext });
                        continue;
                    }
                    match tag {
                        Tag::Strong => out.push(MdInline::Bold(children)),
                        Tag::Emphasis => out.push(MdInline::Italic(children)),
                        Tag::Strikethrough => out.push(MdInline::Strike(children)),
                        Tag::Superscript => out.push(MdInline::Superscript(children)),
                        Tag::Subscript => out.push(MdInline::Subscript(children)),
                        // an image not read: its alternative text links to the picture
                        Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }
                            if !dest_url.is_empty() =>
                        {
                            let children = match children.is_empty() {
                                true => vec![MdInline::Text(dest_url.to_string())],
                                false => children,
                            };
                            out.push(MdInline::Link {
                                url: dest_url.to_string(),
                                children,
                            });
                        }
                        _ => out.extend(children),
                    }
                }
                _ => {}
            }
        }
        self.depth -= 1;
        out
    }

    /// [`Self::inlines`] of an element that ends where they end, with its `End`.
    fn closed_inlines(&mut self) -> Vec<MdInline> {
        let inlines = self.inlines();
        self.events.next();
        inlines
    }

    fn code_block(&mut self, kind: CodeBlockKind) -> MdBlock {
        let lang = match &kind {
            CodeBlockKind::Fenced(info) => info.split_whitespace().next().map(str::to_string),
            CodeBlockKind::Indented => None,
        };
        let mut text = String::new();
        for event in self.events.by_ref() {
            match event {
                Event::Text(line) => text.push_str(&line),
                _ => break,
            }
        }
        MdBlock::CodeBlock { lang, text }
    }

    fn list(&mut self, start: Option<u64>) -> MdBlock {
        let mut items = Vec::new();
        while matches!(self.events.peek(), Some(Event::Start(Tag::Item))) {
            self.events.next();
            // the item's marker is read among its first inlines; an item inside keeps its own
            let outer = self.task.take();
            let blocks = self.blocks();
            let checked = std::mem::replace(&mut self.task, outer);
            items.push(MdListItem { blocks, checked });
        }
        self.events.next();
        MdBlock::List {
            ordered: start.is_some(),
            start: start.unwrap_or(1),
            items,
        }
    }

    fn table(&mut self, aligns: &[Alignment]) -> MdBlock {
        let aligns = aligns.iter().map(|align| match align {
            Alignment::None | Alignment::Left => ParagraphAlign::Left,
            Alignment::Center => ParagraphAlign::Center,
            Alignment::Right => ParagraphAlign::Right,
        });
        // the head is a row without a `TableRow` around its cells
        self.events.next();
        let headers = self.row();
        let mut rows = Vec::new();
        while matches!(self.events.peek(), Some(Event::Start(Tag::TableRow))) {
            self.events.next();
            rows.push(self.row());
        }
        self.events.next();
        MdBlock::Table {
            headers,
            aligns: aligns.collect(),
            rows,
        }
    }

    /// The cells up to the end of the row, which is consumed.
    fn row(&mut self) -> Vec<Vec<MdInline>> {
        let mut cells = Vec::new();
        while matches!(self.events.peek(), Some(Event::Start(Tag::TableCell))) {
            self.events.next();
            cells.push(self.closed_inlines());
        }
        self.events.next();
        cells
    }
}
