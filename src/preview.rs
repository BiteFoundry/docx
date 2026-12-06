//! Real-font A4 page SVG builder for terminal Sixel / Kitty / iTerm2 / Halfblock preview.
//!
//! Renders a [`DocxDocument`] onto an A4-proportioned vector sheet using [`bitefoundry_media`]
//! (`resvg` + system `fontdb`) so users can inspect headings, tables, redlines, and comments in
//! real desktop fonts (`Display Sans` / `Editorial Serif` / `Mono Display`).

use std::fmt::Write as _;

use anyhow::Result;
use bitefoundry_docx::{BodyBlock, DocxDocument, InlineSegment, ParagraphData, TableData};
use bitefoundry_media::{
    decode_and_render_for_protocol, FitBox, FontRole, RenderedTerminalImage, TerminalGraphicsCaps,
};
use unicode_width::UnicodeWidthChar;

/// Desktop font roles selectable inside the document visual preview (`←`/`→` or `f`).
pub const PREVIEW_FONTS: [FontRole<'static>; 3] = [
    FontRole::DisplaySans,
    FontRole::EditorialSerif,
    FontRole::MonoDisplay,
];

const VB_WIDTH: f32 = 1000.0;
const SVG_PIXEL_WIDTH: u32 = 1600;
const PAPER_X: f32 = 32.0;
const PAPER_Y: f32 = 24.0;
const PAPER_W: f32 = VB_WIDTH - PAPER_X * 2.0;
const CONTENT_X: f32 = PAPER_X + 64.0;
const CONTENT_W: f32 = PAPER_W - 128.0;
const MIN_VB_HEIGHT: f32 = 1280.0;
const MAX_VB_HEIGHT: f32 = 3800.0;

#[derive(Clone)]
struct StyledRun {
    text: String,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    fill: &'static str,
    size_scale: f32,
}

impl StyledRun {
    fn plain(text: String, fill: &'static str, bold: bool) -> Self {
        Self {
            text,
            bold,
            italic: false,
            underline: false,
            strike: false,
            fill,
            size_scale: 1.0,
        }
    }
}

/// Builds a self-contained UTF-8 SVG sheet representing `doc` rendered with `role`.
pub fn build_document_svg(name: &str, doc: &DocxDocument, role: FontRole<'static>) -> Vec<u8> {
    let sample_text = first_text_sample(doc);
    let font_stack = xml_escape(role.effective_css_stack(&sample_text));
    let ui_stack = xml_escape(FontRole::UiSans.effective_css_stack(name));

    let mut body = String::with_capacity(8192);
    let mut y = PAPER_Y + 52.0;

    // Document masthead inside the A4 paper.
    let o = doc.outline();
    let stats = format!(
        "{} · {}p · {}tbl · {}rev · {}cmt",
        role.label(),
        o.paragraph_count,
        o.table_count,
        o.revision_count,
        o.comment_count
    );
    let _ = writeln!(
        body,
        r##"<text x="{CONTENT_X}" y="{y}" font-family="{ui_stack}" font-size="14" font-weight="700" fill="#0f172a">{}</text>"##,
        xml_escape(name)
    );
    let right_x = CONTENT_X + CONTENT_W;
    let _ = writeln!(
        body,
        r##"<text x="{right_x}" y="{y}" text-anchor="end" font-family="{ui_stack}" font-size="12" fill="#64748b">{}</text>"##,
        xml_escape(&stats)
    );
    y += 14.0;
    let _ = writeln!(
        body,
        r##"<line x1="{CONTENT_X}" y1="{y}" x2="{right_x}" y2="{y}" stroke="#cbd5e1" stroke-width="1"/>"##
    );
    y += 34.0;

    let mut truncated = false;
    for block in doc.blocks() {
        if y > MAX_VB_HEIGHT - 160.0 {
            truncated = true;
            break;
        }
        match block {
            BodyBlock::Paragraph(p) => {
                y = render_paragraph(&mut body, p, CONTENT_X, y, CONTENT_W, &font_stack);
                y += 14.0;
            }
            BodyBlock::Table(t) => {
                y = render_table(&mut body, t, CONTENT_X, y, CONTENT_W, &font_stack);
                y += 20.0;
            }
        }
    }

    if truncated {
        let _ = writeln!(
            body,
            r##"<text x="{CONTENT_X}" y="{y}" font-family="{ui_stack}" font-size="13" fill="#64748b">… (preview truncated at page height limit; use TUI view for full scroll)</text>"##
        );
        y += 24.0;
    }

    if !doc.comments().is_empty() && y < MAX_VB_HEIGHT - 100.0 {
        y += 8.0;
        let _ = writeln!(
            body,
            r##"<line x1="{CONTENT_X}" y1="{y}" x2="{right_x}" y2="{y}" stroke="#fde68a" stroke-width="1.5"/>"##
        );
        y += 26.0;
        let _ = writeln!(
            body,
            r##"<text x="{CONTENT_X}" y="{y}" font-family="{ui_stack}" font-size="13" font-weight="700" fill="#b45309">Comments ({})</text>"##,
            doc.comments().len()
        );
        y += 18.0;
        for c in doc.comments() {
            if y > MAX_VB_HEIGHT - 64.0 {
                break;
            }
            let author = c.author.as_deref().unwrap_or("-");
            let anchor = c.anchor_path.as_deref().unwrap_or("");
            let prefix = if anchor.is_empty() {
                format!("#{} {author}: ", c.id)
            } else {
                format!("#{} {author} ({anchor}): ", c.id)
            };
            let runs = vec![
                StyledRun::plain(prefix, "#b45309", true),
                StyledRun::plain(c.text.clone(), "#451a03", false),
            ];
            let lines = wrap_runs(&runs, 13.5, CONTENT_W - 28.0);
            let card_h = (lines.len().max(1) as f32) * 20.0 + 16.0;
            let _ = writeln!(
                body,
                r##"<rect x="{CONTENT_X}" y="{y}" width="{CONTENT_W}" height="{card_h}" rx="6" fill="#fffbeb" stroke="#fde68a" stroke-width="1"/>"##
            );
            let mut cy = y + 21.0;
            for line in &lines {
                emit_text_line(&mut body, line, CONTENT_X + 14.0, cy, 13.5, &font_stack);
                cy += 20.0;
            }
            y += card_h + 10.0;
        }
    }

    let vb_h = (y + 56.0).clamp(MIN_VB_HEIGHT, MAX_VB_HEIGHT);
    let paper_h = vb_h - PAPER_Y * 2.0;
    let px_h = ((vb_h / VB_WIDTH) * SVG_PIXEL_WIDTH as f32).round() as u32;

    let mut svg = String::with_capacity(body.len() + 512);
    let _ = writeln!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{SVG_PIXEL_WIDTH}" height="{px_h}" viewBox="0 0 {VB_WIDTH} {vb_h}">"#
    );
    let _ = writeln!(
        svg,
        r##"<rect x="0" y="0" width="{VB_WIDTH}" height="{vb_h}" fill="#e2e8f0"/>"##
    );
    let _ = writeln!(
        svg,
        r##"<rect x="{}" y="{}" width="{PAPER_W}" height="{paper_h}" rx="4" fill="#cbd5e1"/>"##,
        PAPER_X + 4.0,
        PAPER_Y + 5.0
    );
    let _ = writeln!(
        svg,
        r##"<rect x="{PAPER_X}" y="{PAPER_Y}" width="{PAPER_W}" height="{paper_h}" rx="4" fill="#ffffff" stroke="#cbd5e1" stroke-width="1"/>"##
    );
    svg.push_str(&body);
    svg.push_str("</svg>");
    svg.into_bytes()
}

/// Renders `doc` with desktop font `role` into a terminal-ready image (Sixel / Kitty / iTerm2 / Halfblock).
pub fn render_document_preview(
    name: &str,
    doc: &DocxDocument,
    role: FontRole<'static>,
    fit: FitBox,
    bg_rgb: (u8, u8, u8),
    caps: TerminalGraphicsCaps,
) -> Result<RenderedTerminalImage> {
    let svg = build_document_svg(name, doc, role);
    decode_and_render_for_protocol(&svg, fit, bg_rgb, caps)
}

fn first_text_sample(doc: &DocxDocument) -> String {
    let mut sample = String::new();
    for block in doc.blocks() {
        if sample.len() >= 120 {
            break;
        }
        match block {
            BodyBlock::Paragraph(p) => {
                sample.push_str(&p.text);
                sample.push(' ');
            }
            BodyBlock::Table(t) => {
                for cell in t.rows.iter().flat_map(|r| &r.cells) {
                    for b in &cell.blocks {
                        if let BodyBlock::Paragraph(p) = b {
                            sample.push_str(&p.text);
                            sample.push(' ');
                        }
                    }
                }
            }
        }
    }
    sample
}

fn paragraph_runs(p: &ParagraphData) -> Vec<StyledRun> {
    let heading = p.heading_level.is_some();
    let default_fill = if heading { "#0f172a" } else { "#1e293b" };
    let mut out = Vec::new();
    for seg in &p.segments {
        match seg {
            InlineSegment::Text {
                text,
                bold,
                italic,
                underline,
                strike,
            } => {
                if !text.is_empty() {
                    out.push(StyledRun {
                        text: text.clone(),
                        bold: *bold || heading,
                        italic: *italic,
                        underline: *underline,
                        strike: *strike,
                        fill: default_fill,
                        size_scale: 1.0,
                    });
                }
            }
            InlineSegment::Inserted { author, text, .. } => {
                let tag = author
                    .as_deref()
                    .map_or_else(|| "[+]".to_string(), |a| format!("[+{a}] "));
                out.push(StyledRun {
                    text: tag,
                    bold: true,
                    italic: false,
                    underline: false,
                    strike: false,
                    fill: "#059669",
                    size_scale: 0.78,
                });
                out.push(StyledRun {
                    text: text.clone(),
                    bold: heading,
                    italic: false,
                    underline: true,
                    strike: false,
                    fill: "#047857",
                    size_scale: 1.0,
                });
            }
            InlineSegment::Deleted { author, text, .. } => {
                let tag = author
                    .as_deref()
                    .map_or_else(|| "[-]".to_string(), |a| format!("[-{a}] "));
                out.push(StyledRun {
                    text: tag,
                    bold: true,
                    italic: false,
                    underline: false,
                    strike: false,
                    fill: "#dc2626",
                    size_scale: 0.78,
                });
                out.push(StyledRun {
                    text: text.clone(),
                    bold: heading,
                    italic: false,
                    underline: false,
                    strike: true,
                    fill: "#b91c1c",
                    size_scale: 1.0,
                });
            }
            InlineSegment::Tab => {
                out.push(StyledRun::plain("    ".to_string(), default_fill, heading));
            }
            InlineSegment::LineBreak => {
                out.push(StyledRun::plain("\n".to_string(), default_fill, heading));
            }
        }
    }
    if out.is_empty() && !p.text.is_empty() {
        out.push(StyledRun::plain(p.text.clone(), default_fill, heading));
    }
    for id in &p.comment_ids {
        out.push(StyledRun {
            text: format!(" [#{id}]"),
            bold: true,
            italic: false,
            underline: false,
            strike: false,
            fill: "#b45309",
            size_scale: 0.82,
        });
    }
    out
}

fn render_paragraph(
    out: &mut String,
    p: &ParagraphData,
    x: f32,
    mut y: f32,
    max_w: f32,
    font_stack: &str,
) -> f32 {
    let font_size: f32 = match p.heading_level {
        Some(1) => 27.0,
        Some(2) => 22.0,
        Some(3) => 19.0,
        Some(_) => 17.0,
        None => 16.0,
    };
    let line_h = font_size * 1.58;
    if p.heading_level.is_some() {
        y += 6.0;
    }
    let runs = paragraph_runs(p);
    let lines = wrap_runs(&runs, font_size, max_w);
    if lines.is_empty() {
        return y + line_h * 0.6;
    }
    for line in &lines {
        emit_text_line(out, line, x, y, font_size, font_stack);
        y += line_h;
    }
    if matches!(p.heading_level, Some(1 | 2)) {
        let rule_y = y - line_h * 0.45;
        let _ = writeln!(
            out,
            r##"<line x1="{x}" y1="{rule_y}" x2="{}" y2="{rule_y}" stroke="#e2e8f0" stroke-width="1"/>"##,
            x + max_w
        );
    }
    y
}

fn render_table(
    out: &mut String,
    t: &TableData,
    x: f32,
    mut y: f32,
    max_w: f32,
    font_stack: &str,
) -> f32 {
    let cols = t.rows.iter().map(|r| r.cells.len()).max().unwrap_or(0);
    if cols == 0 {
        return y;
    }
    let col_w = max_w / cols as f32;
    let font_size = 14.5_f32;
    let line_h = 21.5_f32;
    let pad_x = 12.0_f32;
    let pad_y = 10.0_f32;

    for (r_idx, row) in t.rows.iter().enumerate() {
        if y > MAX_VB_HEIGHT - 120.0 {
            break;
        }
        let mut cell_lines: Vec<Vec<Vec<StyledRun>>> = Vec::with_capacity(cols);
        let mut max_lines = 1usize;
        for c_idx in 0..cols {
            let mut runs = Vec::new();
            if let Some(cell) = row.cells.get(c_idx) {
                collect_cell_runs(&cell.blocks, &mut runs);
            }
            let wrapped = wrap_runs(&runs, font_size, (col_w - pad_x * 2.0).max(32.0));
            max_lines = max_lines.max(wrapped.len());
            cell_lines.push(wrapped);
        }
        let row_h = max_lines as f32 * line_h + pad_y * 2.0;
        let fill = if r_idx == 0 { "#f1f5f9" } else { "#ffffff" };
        for (c_idx, lines) in cell_lines.iter().enumerate() {
            let cx = x + c_idx as f32 * col_w;
            let _ = writeln!(
                out,
                r##"<rect x="{cx}" y="{y}" width="{col_w}" height="{row_h}" fill="{fill}" stroke="#cbd5e1" stroke-width="1"/>"##
            );
            let mut ty = y + pad_y + font_size;
            for line in lines {
                emit_text_line(out, line, cx + pad_x, ty, font_size, font_stack);
                ty += line_h;
            }
        }
        y += row_h;
    }
    y
}

fn collect_cell_runs(blocks: &[BodyBlock], out: &mut Vec<StyledRun>) {
    for (idx, block) in blocks.iter().enumerate() {
        if idx > 0 {
            out.push(StyledRun::plain("\n".to_string(), "#1e293b", false));
        }
        match block {
            BodyBlock::Paragraph(p) => out.extend(paragraph_runs(p)),
            BodyBlock::Table(nested) => {
                for row in &nested.rows {
                    let row_text: Vec<String> = row
                        .cells
                        .iter()
                        .map(|c| {
                            c.blocks
                                .iter()
                                .filter_map(|b| match b {
                                    BodyBlock::Paragraph(p) => Some(p.text.as_str()),
                                    BodyBlock::Table(_) => None,
                                })
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .collect();
                    out.push(StyledRun::plain(row_text.join(" | "), "#334155", false));
                    out.push(StyledRun::plain("\n".to_string(), "#334155", false));
                }
            }
        }
    }
}

fn char_advance(ch: char, font_size: f32) -> f32 {
    match ch.width().unwrap_or(0) {
        0 => 0.0,
        1 => font_size * 0.56,
        _ => font_size * 1.03,
    }
}

fn wrap_runs(runs: &[StyledRun], base_size: f32, max_w: f32) -> Vec<Vec<StyledRun>> {
    let mut lines: Vec<Vec<StyledRun>> = Vec::new();
    let mut cur_line: Vec<StyledRun> = Vec::new();
    let mut cur_w = 0.0_f32;

    for run in runs {
        let eff_size = base_size * run.size_scale;
        let mut buf = String::new();
        for ch in run.text.chars() {
            if ch == '\n' {
                if !buf.is_empty() {
                    cur_line.push(StyledRun {
                        text: std::mem::take(&mut buf),
                        ..run.clone()
                    });
                }
                lines.push(std::mem::take(&mut cur_line));
                cur_w = 0.0;
                continue;
            }
            let adv = char_advance(ch, eff_size);
            if cur_w + adv > max_w && (!cur_line.is_empty() || !buf.is_empty()) {
                if !buf.is_empty() {
                    cur_line.push(StyledRun {
                        text: std::mem::take(&mut buf),
                        ..run.clone()
                    });
                }
                lines.push(std::mem::take(&mut cur_line));
                cur_w = 0.0;
                if ch == ' ' {
                    continue;
                }
            }
            buf.push(ch);
            cur_w += adv;
        }
        if !buf.is_empty() {
            cur_line.push(StyledRun {
                text: buf,
                ..run.clone()
            });
        }
    }
    if !cur_line.is_empty() {
        lines.push(cur_line);
    }
    lines
}

fn emit_text_line(
    out: &mut String,
    runs: &[StyledRun],
    x: f32,
    y: f32,
    base_size: f32,
    font_stack: &str,
) {
    let _ = write!(
        out,
        r#"<text x="{x}" y="{y}" font-family="{font_stack}" font-size="{base_size}" xml:space="preserve">"#
    );
    for run in runs {
        let _ = write!(out, r#"<tspan fill="{}""#, run.fill);
        if (run.size_scale - 1.0).abs() > 0.01 {
            let _ = write!(out, r#" font-size="{:.1}""#, base_size * run.size_scale);
        }
        if run.bold {
            out.push_str(r#" font-weight="700""#);
        }
        if run.italic {
            out.push_str(r#" font-style="italic""#);
        }
        match (run.underline, run.strike) {
            (true, true) => out.push_str(r#" text-decoration="underline line-through""#),
            (true, false) => out.push_str(r#" text-decoration="underline""#),
            (false, true) => out.push_str(r#" text-decoration="line-through""#),
            (false, false) => {}
        }
        out.push('>');
        out.push_str(&xml_escape(&run.text));
        out.push_str("</tspan>");
    }
    out.push_str("</text>\n");
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}
