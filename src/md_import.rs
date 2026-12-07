//! UTF-8 Markdown text (CommonMark with GFM tables, footnotes and strikethrough) as the
//! [`MarkdownDoc`] tree the engine builds a `.docx` from.

use std::iter::Peekable;

use bitefoundry_docx::{MarkdownDoc, MdBlock, MdFootnote, MdInline, MdListItem, ParagraphAlign};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, Options, Parser, Tag};

/// Containers nested deeper than this are read flat, as part of the one around them, so that
/// neither this reader nor the engine's builder recurses without bound on `>>>>...` input.
const MAX_DEPTH: usize = 64;

struct Reader<'a> {
    events: Peekable<Parser<'a>>,
    footnotes: Vec<MdFootnote>,
    depth: usize,
}

/// Reads Markdown into the engine's tree. Every input gives a document: what Markdown does not
/// recognise is text, raw HTML is kept as text and an image becomes a link to its file.
pub fn parse_markdown(input: &str) -> MarkdownDoc {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_FOOTNOTES | Options::ENABLE_STRIKETHROUGH;
    let mut reader = Reader {
        events: Parser::new_ext(input, options).peekable(),
        footnotes: Vec::new(),
        depth: 0,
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
                Some(
                    Event::Text(text)
                    | Event::Html(text)
                    | Event::InlineHtml(text)
                    | Event::InlineMath(text)
                    | Event::DisplayMath(text),
                ) => push_text(&mut out, &text),
                Some(Event::Code(code)) => out.push(MdInline::Code(code.to_string())),
                Some(Event::SoftBreak) => out.push(MdInline::SoftBreak),
                Some(Event::HardBreak) => out.push(MdInline::HardBreak),
                Some(Event::FootnoteReference(label)) => {
                    out.push(MdInline::FootnoteRef(label.to_string()));
                }
                Some(Event::Start(_)) if self.depth >= MAX_DEPTH => flattened += 1,
                Some(Event::Start(tag)) => {
                    let children = self.closed_inlines();
                    match tag {
                        Tag::Strong => out.push(MdInline::Bold(children)),
                        Tag::Emphasis => out.push(MdInline::Italic(children)),
                        Tag::Strikethrough => out.push(MdInline::Strike(children)),
                        // the tree has no image: its alternative text links to the picture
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
            items.push(MdListItem {
                blocks: self.blocks(),
            });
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
