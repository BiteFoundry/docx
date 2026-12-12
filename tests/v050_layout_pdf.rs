//! v0.5.0 layout and PDF: custom tab stops and leaders, paragraph borders with the `between`
//! rule, paragraph and run shading, capitals that are only drawn, and the paragraph style as an
//! edit of its own.

use bitefoundry_docx::{
    BorderSpec, DocEdit, DocxDocument, EditOptions, OpcConfig, ParagraphBorders, PropChange,
    TabAlign, TabLeader, TabStop,
};
use cosmic_text::{Action, Edit, FontSystem, SwashCache};
use docx_cli::canvas::layout::{
    diff_to_edits, glyph_highlight, glyph_shading, leader_spans, CanvasBlock, CanvasDoc, Focus,
    MarkupView, ParaBlock, HIGHLIGHTS, META_BOLD,
};
use docx_cli::canvas::paginate::{paginate, PageLayout, PageSliceKind};
use docx_cli::canvas::render::{paint_canvas_as, CanvasLook, ViewportTransform};
use docx_cli::pdf::export_canvas_draft_to_pdf;

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const NS: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;
/// A4 with one inch margins: 602 px of text.
const A4: &str = r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/></w:sectPr>"#;
const TEXT_W: f32 = 602.0;
const BOX: &str = r#"<w:pBdr><w:top w:val="single" w:sz="8" w:color="1F4E79"/><w:left w:val="single" w:sz="8" w:color="1F4E79"/><w:bottom w:val="single" w:sz="8" w:color="1F4E79"/><w:right w:val="single" w:sz="8" w:color="1F4E79"/><w:between w:val="single" w:sz="4" w:color="B91C1C"/></w:pBdr>"#;

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

/// The blank document with `table_styles` added to its styles and its body replaced by `body`,
/// which ends in its own `<w:sectPr>`. It is written as an uncompressed zip: the canvas crate
/// has no access to the package writer.
fn raw_doc(table_styles: &str, body: &str) -> DocxDocument {
    let blank = DocxDocument::create_blank().unwrap();
    let part = |name: &str| blank.read_part_bytes(name).unwrap();
    let styles = String::from_utf8(part("word/styles.xml")).unwrap();
    let styles = styles.replace("</w:styles>", &format!("{table_styles}</w:styles>"));
    let document = format!("{HEAD}<w:document {NS}><w:body>{body}</w:body></w:document>");
    let kept = [
        "[Content_Types].xml",
        "_rels/.rels",
        "word/_rels/document.xml.rels",
    ];
    let mut parts: Vec<(&str, Vec<u8>)> = kept.iter().map(|&name| (name, part(name))).collect();
    parts.push(("word/styles.xml", styles.into_bytes()));
    parts.push(("word/document.xml", document.into_bytes()));

    let (mut zip, mut central) = (Vec::new(), Vec::new());
    for (name, data) in &parts {
        let offset = zip.len() as u32;
        // Version 2.0, no flags, stored, 1980-01-01, then checksum, sizes and name length.
        let mut fields: Vec<u8> = [20u16, 0, 0, 0, 0x21]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        for v in [crc32(data), data.len() as u32, data.len() as u32] {
            fields.extend(v.to_le_bytes());
        }
        fields.extend((name.len() as u16).to_le_bytes());
        fields.extend([0, 0]);
        zip.extend(b"PK\x03\x04");
        zip.extend(&fields);
        zip.extend(name.as_bytes());
        zip.extend(data);
        central.extend(b"PK\x01\x02\x14\x00");
        central.extend(&fields);
        central.extend([0; 10]);
        central.extend(offset.to_le_bytes());
        central.extend(name.as_bytes());
    }
    let (count, directory) = (parts.len() as u16, zip.len() as u32);
    zip.extend(&central);
    zip.extend(b"PK\x05\x06\x00\x00\x00\x00");
    zip.extend([count.to_le_bytes(), count.to_le_bytes()].concat());
    zip.extend((central.len() as u32).to_le_bytes());
    zip.extend(directory.to_le_bytes());
    zip.extend([0, 0]);
    DocxDocument::from_bytes(zip, OpcConfig::default()).unwrap()
}

fn para(props: &str, runs: &str) -> String {
    format!("<w:p><w:pPr>{props}</w:pPr>{runs}</w:p>")
}

fn run(props: &str, text: &str) -> String {
    let text = text.replace('\t', r#"</w:t><w:tab/><w:t xml:space="preserve">"#);
    format!(r#"<w:r><w:rPr>{props}</w:rPr><w:t xml:space="preserve">{text}</w:t></w:r>"#)
}

fn doc(body: &str) -> DocxDocument {
    raw_doc("", &format!("{body}{A4}"))
}

fn canvas(docx: &DocxDocument) -> CanvasDoc {
    CanvasDoc::from_docx(FontSystem::new(), docx, TEXT_W).0
}

fn body_para(doc: &CanvasDoc, idx: usize) -> &ParaBlock {
    doc.para(idx).unwrap()
}

/// Left edge, right edge and glyph tag of each glyph of the first line, by its byte offset.
fn glyphs(p: &ParaBlock) -> Vec<(usize, f32, f32, usize)> {
    p.editor.with_buffer(|buffer| {
        let run = buffer.layout_runs().next().unwrap();
        let glyph = |g: &cosmic_text::LayoutGlyph| (g.start, g.x, g.x + g.w, g.metadata);
        let mut glyphs: Vec<_> = run.glyphs.iter().map(glyph).collect();
        glyphs.sort_by_key(|g| g.0);
        glyphs
    })
}

fn shown(p: &ParaBlock) -> String {
    p.editor.with_buffer(|buffer| {
        let lines: Vec<&str> = buffer.lines.iter().map(|line| line.text()).collect();
        lines.join("\n")
    })
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() <= 1.0
}

struct Huffman {
    count: [u16; 16],
    symbols: Vec<u16>,
}

fn huffman(lengths: &[u8]) -> Huffman {
    let mut count = [0u16; 16];
    for &len in lengths {
        count[usize::from(len)] += 1;
    }
    count[0] = 0;
    let mut symbols: Vec<u16> = (0..lengths.len() as u16).collect();
    symbols.retain(|&s| lengths[usize::from(s)] != 0);
    symbols.sort_by_key(|&s| lengths[usize::from(s)]);
    Huffman { count, symbols }
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn take(&mut self, n: usize) -> usize {
        let mut value = 0;
        for i in 0..n {
            value |= usize::from(self.data[self.pos / 8] >> (self.pos % 8) & 1) << i;
            self.pos += 1;
        }
        value
    }

    fn symbol(&mut self, codes: &Huffman) -> usize {
        let (mut code, mut first, mut index) = (0, 0, 0);
        for len in 1..16 {
            code |= self.take(1);
            let count = usize::from(codes.count[len]);
            if code < first + count {
                return usize::from(codes.symbols[index + code - first]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        panic!("not a Huffman code");
    }
}

/// Inflates a zlib stream (RFC 1950 / 1951): the tests have no decompressor to call.
fn inflate(zlib: &[u8]) -> Vec<u8> {
    const LENGTHS: [usize; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const DISTANCES: [usize; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let mut bits = Bits {
        data: &zlib[2..],
        pos: 0,
    };
    let mut out = Vec::new();
    loop {
        let last = bits.take(1) == 1;
        let (literals, distances) = match bits.take(2) {
            0 => {
                let at = bits.pos.div_ceil(8);
                let len = usize::from(u16::from_le_bytes([bits.data[at], bits.data[at + 1]]));
                out.extend(&bits.data[at + 4..at + 4 + len]);
                bits.pos = (at + 4 + len) * 8;
                if last {
                    return out;
                }
                continue;
            }
            1 => {
                let mut fixed = [8u8; 288];
                fixed[144..256].fill(9);
                fixed[256..280].fill(7);
                (huffman(&fixed), huffman(&[5; 30]))
            }
            _ => {
                let (literals, distances) = (bits.take(5) + 257, bits.take(5) + 1);
                let mut lengths = [0u8; 19];
                for &at in &ORDER[..bits.take(4) + 4] {
                    lengths[at] = bits.take(3) as u8;
                }
                let codes = huffman(&lengths);
                let mut lengths = Vec::new();
                while lengths.len() < literals + distances {
                    let (len, times) = match bits.symbol(&codes) {
                        16 => (*lengths.last().unwrap(), 3 + bits.take(2)),
                        17 => (0, 3 + bits.take(3)),
                        18 => (0, 11 + bits.take(7)),
                        len => (len as u8, 1),
                    };
                    lengths.extend(vec![len; times]);
                }
                (huffman(&lengths[..literals]), huffman(&lengths[literals..]))
            }
        };
        loop {
            match bits.symbol(&literals) {
                256 => break,
                byte if byte < 256 => out.push(byte as u8),
                symbol => {
                    let symbol = symbol - 257;
                    let extra = if symbol < 8 || symbol == 28 {
                        0
                    } else {
                        (symbol - 4) / 4
                    };
                    let len = LENGTHS[symbol] + bits.take(extra);
                    let symbol = bits.symbol(&distances);
                    let extra = if symbol < 4 { 0 } else { (symbol - 2) / 2 };
                    let from = out.len() - DISTANCES[symbol] - bits.take(extra);
                    for i in 0..len {
                        out.push(out[from + i]);
                    }
                }
            }
        }
        if last {
            return out;
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Every deflated stream of `pdf`, inflated, as text.
fn streams(pdf: &[u8]) -> Vec<String> {
    let (mut out, mut rest) = (Vec::new(), pdf);
    while let Some(at) = find(rest, b"stream\n") {
        let (dict, body) = (&rest[..at], &rest[at + 7..]);
        let end = find(body, b"endstream").unwrap();
        let dict = &dict[dict.len().saturating_sub(200)..];
        if find(dict, b"FlateDecode").is_some() {
            out.push(String::from_utf8_lossy(&inflate(&body[..end])).into_owned());
        }
        rest = &body[end + 9..];
    }
    out
}

/// The page content streams of the PDF that `doc` prints as.
fn pdf_pages(doc: &mut CanvasDoc, docx: &DocxDocument) -> (Vec<String>, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.pdf");
    export_canvas_draft_to_pdf(&mut doc.fonts, &doc.blocks, docx, None, &path).unwrap();
    let all = streams(&std::fs::read(&path).unwrap());
    let pages = all.iter().filter(|s| s.starts_with("q "));
    (pages.cloned().collect(), all.concat())
}

/// How many paths `contents` fills or strokes: shading, rules and leaders, never text.
fn painted_paths(contents: &str) -> usize {
    let painted = |op: &&str| matches!(*op, "S" | "f" | "f*" | "B" | "B*");
    contents.split_whitespace().filter(painted).count()
}

fn paged(doc: &mut CanvasDoc, docx: &DocxDocument) -> PageLayout {
    paginate(&mut doc.fonts, &doc.blocks, docx, MarkupView::NoMarkup)
}

#[test]
fn tabs_go_to_their_stops_with_leaders_on_the_canvas_the_pages_and_the_pdf() {
    let tabs = r#"<w:tabs><w:tab w:val="left" w:pos="1440"/><w:tab w:val="center" w:pos="3600"/><w:tab w:val="right" w:pos="6000" w:leader="dot"/><w:tab w:val="decimal" w:pos="7500" w:leader="hyphen"/></w:tabs>"#;
    let rule = r#"<w:tabs><w:tab w:val="right" w:pos="3000" w:leader="underscore"/></w:tabs>"#;
    let docx = doc(&[
        para(tabs, &run("", "a\tbb\tcc\tdd\t12.5")),
        para("", &run("", "x\ty")),
        para(rule, &run("", "k\tz")),
    ]
    .concat());
    let mut doc = canvas(&docx);
    let p = body_para(&doc, 0);
    // The text that is edited keeps its tabs; the stops are 96, 240, 400 and 500 px.
    assert_eq!(p.text(), "a\tbb\tcc\tdd\t12.5");
    assert_eq!(p.tabs.len(), 4);
    let g = glyphs(p);
    let at = |byte: usize| *g.iter().find(|g| g.0 == byte).unwrap();
    assert!(near(at(2).1, 96.0), "left: {:?}", at(2));
    assert!(near((at(5).1 + at(6).2) / 2.0, 240.0), "centre: {g:?}");
    assert!(near(at(9).2, 400.0), "right: {:?}", at(9));
    assert!(near(at(13).1, 500.0), "decimal point: {:?}", at(13));
    // A leader fills its tab, from the text before it to the text after it.
    let leaders = p.editor.with_buffer(leader_spans);
    let kinds: Vec<TabLeader> = leaders.iter().map(|l| l.leader).collect();
    assert_eq!(kinds, [TabLeader::Dot, TabLeader::Hyphen]);
    assert!(near(leaders[0].x0_px, at(6).2) && near(leaders[0].x1_px, at(8).1));
    assert!(near(leaders[1].x0_px, at(9).2) && near(leaders[1].x1_px, at(11).1));
    assert!(leaders.iter().all(|l| l.marks().len() > 3));
    // A click on either half of a tab puts the caret on that side of it.
    let (tab_x0, tab_x1) = (at(1).1 as i32, at(1).2 as i32);
    let focus = Focus::Paragraph(0);
    for (x, caret) in [(tab_x0 + 3, 1), (tab_x1 - 3, 2), (at(9).2 as i32 + 3, 10)] {
        doc.act(focus, Action::Click { x, y: 6 });
        assert_eq!(body_para(&doc, 0).caret(), caret, "click at {x}");
    }
    // Without stops of its own a tab goes to the next automatic one, and a hanging-free rule
    // leader is one line.
    assert!(near(glyphs(body_para(&doc, 1))[2].1, 48.0));
    let rule = body_para(&doc, 2).editor.with_buffer(leader_spans);
    assert_eq!(rule[0].leader, TabLeader::Underscore);
    assert_eq!(rule[0].marks().len(), 1);
    assert!(near(glyphs(body_para(&doc, 2))[2].2, 200.0));
    doc.default_tab_stop_twips = 1440;
    doc.layout();
    assert!(near(glyphs(body_para(&doc, 1))[2].1, 96.0));
    doc.default_tab_stop_twips = 720;
    doc.layout();

    // The pages have the same stops, for the caret and for a click.
    let layout = paged(&mut doc, &docx);
    let left = layout.pages[0].content_rect_px.0;
    let caret = |byte| layout.caret_in_pages(focus, byte, &doc.blocks).unwrap();
    assert!((caret(2).sheet_x_px - (left + 96)).abs() <= 1);
    assert!((caret(10).sheet_x_px - (left + 400)).abs() <= 1);
    let y = layout.pages[0].sheet_y_px + caret(2).sheet_y_px + 6;
    for (x, byte) in [(tab_x0 + 3, 1), (tab_x1 - 3, 2)] {
        let hit = layout.hit_test_body(left + x, y, &doc.blocks).unwrap();
        assert_eq!(layout.hit_to_caret_offset(hit, &doc.blocks), Some(byte));
    }
    // The PDF paints the text and exactly the marks of the leaders.
    let marks = |idx: usize| {
        let spans = leader_spans(&layout.paras[&idx].buffer);
        spans.iter().map(|l| l.marks().len()).sum::<usize>()
    };
    let (pages, _) = pdf_pages(&mut doc, &docx);
    assert_eq!(pages.len(), 1);
    assert!(pages[0].contains("BT"));
    assert_eq!(painted_paths(&pages[0]), marks(0) + marks(1) + marks(2));
    assert!(marks(0) > 6 && marks(2) == 1);
}

#[test]
fn paragraphs_with_the_same_borders_share_a_box_until_a_page_parts_them() {
    let boxed = |text: &str| para(BOX, &run("", text));
    let docx = doc(&[
        boxed("one"),
        boxed("two"),
        boxed("three"),
        para("", &run("", "plain")),
    ]
    .concat());
    let doc = canvas(&docx);
    // Horizontal lines of each box: top and between, between alone, then the bottom.
    let across = |idx: usize| {
        let lines = body_para(&doc, idx).doc_box().lines;
        let across = lines.into_iter().filter(|(rect, _)| rect.2 > rect.3);
        across
            .map(|(rect, color)| (rect.1, color.unwrap()))
            .collect::<Vec<_>>()
    };
    let (navy, red) = ([0x1F, 0x4E, 0x79, 0xFF], [0xB9, 0x1C, 0x1C, 0xFF]);
    let (one, two, three) = (body_para(&doc, 0), body_para(&doc, 1), body_para(&doc, 2));
    assert_eq!(one.borders, two.borders);
    assert!(one.join.below.is_some() && two.join.above && three.join.below.is_none());
    let between = |up: &ParaBlock, down: &ParaBlock| {
        let y = across(doc.index_of(up.id).unwrap())[up.join.above as usize ^ 1].0;
        assert!(y >= up.y_top + up.height && y < down.y_top, "{y}");
    };
    assert_eq!(across(0).len(), 2);
    assert_eq!((across(0)[0], across(0)[1].1), ((one.y_top, navy), red));
    assert_eq!(across(1).iter().map(|l| l.1).collect::<Vec<_>>(), [red]);
    between(one, two);
    assert_eq!(across(2).iter().map(|l| l.1).collect::<Vec<_>>(), [navy]);
    assert_eq!(across(2)[0].0, three.y_top + three.height - 1);
    assert!(body_para(&doc, 3).doc_box().lines.is_empty());
    // The sides run through the gap to the next paragraph of the box.
    let side = one
        .doc_box()
        .lines
        .into_iter()
        .find(|(rect, _)| rect.3 > rect.2)
        .unwrap();
    assert_eq!(side.0 .3, two.y_top - one.y_top);

    // Sixty of them take more than one page: each page closes its box and opens the next.
    let many: String = (0..60).map(|i| boxed(&format!("line {i}"))).collect();
    let docx = self::doc(&many);
    let mut doc = canvas(&docx);
    let layout = paged(&mut doc, &docx);
    assert!(layout.pages.len() > 1);
    let mut painted = Vec::new();
    for sheet in &layout.pages {
        let boxes: Vec<_> = (0..sheet.slices.len())
            .map(|i| layout.para_box(sheet, i, &doc.blocks).unwrap())
            .collect();
        let across = |i: usize| {
            let lines = boxes[i].lines.iter().filter(|(rect, _)| rect.2 > rect.3);
            lines.map(|(_, color)| color.unwrap()).collect::<Vec<_>>()
        };
        let last = boxes.len() - 1;
        assert_eq!(across(0), [navy, red], "a page opens with the top border");
        assert_eq!(across(last), [navy], "and closes with the bottom border");
        assert!((1..last).all(|i| across(i) == [red]));
        painted.push(boxes.iter().map(|b| b.lines.len()).sum::<usize>());
    }
    let (pages, _) = pdf_pages(&mut doc, &docx);
    let paths: Vec<usize> = pages.iter().map(|page| painted_paths(page)).collect();
    assert_eq!(paths, painted);
}

#[test]
fn paragraph_shading_run_shading_and_highlight_are_three_fills() {
    let shd = |fill: &str| format!(r#"<w:shd w:val="clear" w:color="auto" w:fill="{fill}"/>"#);
    let runs = [
        run("", "aa "),
        run(&shd("C6E0B4"), "bb"),
        run(
            &format!(r#"<w:highlight w:val="yellow"/>{}"#, shd("C6E0B4")),
            "cc",
        ),
    ]
    .concat();
    let docx = doc(&[para("", &run("", "above")), para(&shd("FFF2CC"), &runs)].concat());
    let vt = ViewportTransform::new((110, 32), (10, 20), false, 0);
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &docx, vt.text_w);
    let p = body_para(&doc, 1);
    assert_eq!(p.shading.as_deref(), Some("FFF2CC"));
    assert_eq!(p.runs[1].shading.as_deref(), Some("C6E0B4"));
    assert_eq!(p.runs[2].highlight.as_deref(), Some("yellow"));
    let (paper, green, yellow) = (
        [0xFF, 0xF2, 0xCC, 0xFF],
        [0xC6, 0xE0, 0xB4, 0xFF],
        HIGHLIGHTS[0].1,
    );
    let g = glyphs(p);
    assert_eq!(glyph_shading(g[3].3), Some(green));
    assert_eq!(
        (glyph_shading(g[5].3), glyph_highlight(g[5].3)),
        (Some(green), Some(yellow))
    );
    assert_eq!(
        (glyph_shading(g[0].3), glyph_highlight(g[3].3)),
        (None, None)
    );
    // The top pixel row of the line shows what is behind each run.
    let spots: Vec<(i32, i32)> = [0, 3, 5]
        .iter()
        .map(|&i| vt.doc_to_canvas(p.x_left + g[i].1 as i32 + 1, p.y_top + 1))
        .collect();
    let above = vt.doc_to_canvas(p.x_left + 1, body_para(&doc, 0).y_top + 1);
    for dark_paper in [false, true] {
        let look = CanvasLook {
            editing_story: None,
            dark_paper,
            show_invisibles: false,
        };
        let mut rgba = Vec::new();
        let mut swash = SwashCache::new();
        paint_canvas_as(
            &mut doc,
            &mut swash,
            &vt,
            Focus::Paragraph(0),
            false,
            look,
            &mut rgba,
        );
        let pixel = |(x, y): (i32, i32)| {
            let at = (y as usize * vt.px_w as usize + x as usize) * 4;
            [rgba[at], rgba[at + 1], rgba[at + 2], rgba[at + 3]]
        };
        let seen: Vec<[u8; 4]> = spots.iter().map(|&at| pixel(at)).collect();
        assert_eq!(seen, [paper, green, yellow], "dark paper: {dark_paper}");
        assert!(!seen.contains(&pixel(above)));
    }
    // In the PDF: the paragraph, two shaded glyphs, and two glyphs shaded and highlighted.
    let (pages, _) = pdf_pages(&mut doc, &docx);
    assert_eq!(painted_paths(&pages[0]), 1 + 2 + 4);
}

#[test]
fn capitals_are_drawn_and_the_text_keeps_its_letters() {
    let runs = [
        run("<w:caps/>", "stra\u{df}e ab"),
        run("<w:smallCaps/>", "Small"),
    ]
    .concat();
    let docx = doc(&para("", &runs));
    let mut doc = canvas(&docx);
    let source = "stra\u{df}e abSmall";
    let p = body_para(&doc, 0);
    assert_eq!(p.text(), source);
    assert!(p.runs[0].caps && p.runs[1].small_caps);
    // A letter whose capital is longer stays, so every offset is the same in both texts.
    assert_eq!(shown(p), "STRA\u{df}E ABSMALL");
    let sizes = p.editor.with_buffer(|buffer| {
        let run = buffer.layout_runs().next().unwrap();
        let mut sizes: Vec<(usize, f32)> =
            run.glyphs.iter().map(|g| (g.start, g.font_size)).collect();
        sizes.sort_by_key(|g| g.0);
        sizes
    });
    let size = |byte: usize| sizes.iter().find(|g| g.0 == byte).unwrap().1;
    assert_eq!(
        size(10),
        size(0),
        "a capital of small capitals is full size"
    );
    assert!(
        near(size(11) * 10.0, size(0) * 8.0),
        "{} {}",
        size(11),
        size(0)
    );
    // The caret walks the letters as typed, left to right.
    let mut last = -1;
    for (at, _) in source.char_indices().chain([(source.len(), ' ')]) {
        let p = doc.para_mut(0).unwrap();
        p.set_caret(at);
        assert_eq!(p.caret(), at);
        let x = p.caret_rect().0;
        assert!(x > last, "caret {at} at {x} after {last}");
        last = x;
    }
    // A click lands between two letters of the text, and typing there adds what was typed.
    let focus = Focus::Paragraph(0);
    doc.act(focus, Action::Click { x: last / 2, y: 6 });
    let at = body_para(&doc, 0).caret();
    assert!(at > 0 && at < source.len() && source.is_char_boundary(at));
    let style = body_para(&doc, 0).style_at(1);
    doc.insert(focus, 1, "q", &style);
    assert_eq!(body_para(&doc, 0).text(), "sqtra\u{df}e abSmall");
    assert_eq!(shown(body_para(&doc, 0)), "SQTRA\u{df}E ABSMALL");
    let layout = paged(&mut doc, &docx);
    assert_eq!(layout.paras[&0].text, "SQTRA\u{df}E ABSMALL");

    // The PDF holds the capitals: its fonts map their glyphs to A and Z, never to a or z.
    let docx = self::doc(&para("", &run("<w:caps/>", "aza")));
    let mut doc = canvas(&docx);
    let (pages, all) = pdf_pages(&mut doc, &docx);
    assert_eq!(pages.len(), 1);
    let maps = all.to_ascii_uppercase();
    assert!(maps.contains("BEGINBF"), "no ToUnicode map");
    assert!(maps.contains("<0041>") && maps.contains("<005A>"));
    assert!(!maps.contains("<0061>") && !maps.contains("<007A>"));
}

fn opts() -> EditOptions {
    EditOptions {
        author: "tester".to_string(),
        timestamp_utc: None,
        strip_signatures: true,
        force_unprotect: false,
        track_all_changes: false,
    }
}

#[test]
fn a_paragraph_style_is_an_edit_of_its_own_through_replay_undo_and_save() {
    let bold = run("<w:b/>", "Bold ");
    let italic = run(r#"<w:i/><w:color w:val="B91C1C"/>"#, "italic");
    let cell = format!(
        "<w:tc><w:tcPr><w:tcW w:w=\"4500\" w:type=\"dxa\"/></w:tcPr>{}</w:tc>",
        para("", &run("", "cell"))
    );
    let table = format!(
        r#"<w:tbl><w:tblPr/><w:tblGrid><w:gridCol w:w="4500"/></w:tblGrid><w:tr>{cell}</w:tr></w:tbl>"#
    );
    let docx = doc(&[para("", &[bold.clone(), italic.clone()].concat()), table].concat());
    let (mut doc, baseline) = CanvasDoc::from_docx(FontSystem::new(), &docx, TEXT_W);
    let style = |path: &str| DocEdit::SetParagraphStyle {
        path: path.to_string(),
        style_id: "Heading1".to_string(),
    };
    doc.active = Focus::Paragraph(0);
    assert_eq!(doc.active_style_id(), None);
    let before = doc.snapshot();
    assert!(doc.set_active_style_id("Heading1".to_string(), Some(1)));
    assert!(!doc.set_active_style_id("Heading1".to_string(), Some(1)));
    assert_eq!(doc.active_style_id(), Some("Heading1"));
    // A heading the canvas made is bold; its runs are not rewritten.
    assert!(glyphs(body_para(&doc, 0))
        .iter()
        .all(|g| g.3 & META_BOLD != 0));
    let edits = diff_to_edits(&baseline, &doc);
    assert_eq!(edits, [style("/body/p[1]")]);

    // F6: the edit replays onto the document as loaded, and is still the only one.
    let (mut again, base) = CanvasDoc::from_docx(FontSystem::new(), &docx, TEXT_W);
    again.apply_edits(&edits);
    assert_eq!(body_para(&again, 0).heading_level, Some(1));
    assert_eq!(diff_to_edits(&base, &again), edits);

    // Undo takes the style off, redo puts it back.
    let after = doc.snapshot();
    doc.restore(&before, &baseline, &docx);
    assert_eq!(
        (doc.active_style_id(), diff_to_edits(&baseline, &doc)),
        (None, Vec::new())
    );
    doc.restore(&after, &baseline, &docx);
    assert_eq!(doc.active_style_id(), Some("Heading1"));
    assert_eq!(diff_to_edits(&baseline, &doc), edits);

    // A cell paragraph takes a style the same way.
    doc.active = Focus::Cell {
        block: 1,
        row: 0,
        col: 0,
        para: 0,
    };
    assert!(doc.set_active_style_id("Heading1".to_string(), Some(1)));
    let edits = diff_to_edits(&baseline, &doc);
    assert_eq!(
        edits,
        [style("/body/p[1]"), style("/body/tbl[1]/tr[1]/tc[1]/p[1]")]
    );

    // Saved, the runs are byte for byte what they were.
    let (bytes, _) = docx.apply_edits_bytes(&edits, &opts()).unwrap();
    let saved = DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap();
    let xml = String::from_utf8(saved.read_part_bytes("word/document.xml").unwrap()).unwrap();
    assert!(xml.contains(&bold) && xml.contains(&italic), "{xml}");
    let (mut doc, baseline) = CanvasDoc::from_docx(FontSystem::new(), &saved, TEXT_W);
    assert_eq!(body_para(&doc, 0).style_id.as_deref(), Some("Heading1"));
    assert!(diff_to_edits(&baseline, &doc).is_empty());

    // The box of the active paragraph changes field by field.
    doc.active = Focus::Paragraph(0);
    let line = BorderSpec {
        style: "single".to_string(),
        size_eighths_pt: Some(8),
        color: Some("1F4E79".to_string()),
    };
    let borders = ParagraphBorders {
        top: Some(line.clone()),
        bottom: Some(line),
        ..ParagraphBorders::default()
    };
    let stop = TabStop {
        pos_twips: 3000,
        align: TabAlign::Right,
        leader: TabLeader::Dot,
    };
    assert!(doc.set_active_para_box(None, Some(Some("EEEEEE".to_string())), None));
    let props = |edits: Vec<DocEdit>| match &edits[..] {
        [DocEdit::SetParagraphProps {
            path,
            align: None,
            spacing: None,
            indent: None,
            page_break_before: None,
            keep_next: None,
            keep_lines: None,
            widow_control: None,
            tabs,
            borders,
            shading,
        }] if path == "/body/p[1]" => (tabs.clone(), borders.clone(), shading.clone()),
        other => panic!("{other:?}"),
    };
    let shaded = PropChange::Set("EEEEEE".to_string());
    assert_eq!(
        props(diff_to_edits(&baseline, &doc)),
        (PropChange::Keep, PropChange::Keep, shaded.clone())
    );
    assert!(doc.set_active_para_box(Some(Some(borders.clone())), None, Some(vec![stop.clone()])));
    assert!(!doc.set_active_para_box(Some(Some(borders.clone())), None, None));
    let edits = diff_to_edits(&baseline, &doc);
    let all = (
        PropChange::Set(vec![stop]),
        PropChange::Set(Box::new(borders)),
        shaded,
    );
    assert_eq!(props(edits.clone()), all);
    let (mut again, base) = CanvasDoc::from_docx(FontSystem::new(), &saved, TEXT_W);
    again.apply_edits(&edits);
    assert_eq!(diff_to_edits(&base, &again), edits);
    assert!(doc.set_active_para_box(Some(None), Some(None), Some(Vec::new())));
    assert!(diff_to_edits(&baseline, &doc).is_empty());
}

#[test]
fn a_heading_whose_style_is_not_bold_is_not_drawn_bold() {
    let thin = r#"<w:style w:type="paragraph" w:styleId="Thin"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr><w:rPr><w:b w:val="0"/><w:sz w:val="40"/></w:rPr></w:style>"#;
    let body = [
        para(r#"<w:pStyle w:val="Thin"/>"#, &run("", "Thin heading")),
        para("", &run("", "body")),
    ]
    .concat();
    let docx = raw_doc(thin, &format!("{body}{A4}"));
    let mut doc = canvas(&docx);
    let p = body_para(&doc, 0);
    assert_eq!(
        (p.style_id.as_deref(), p.heading_level),
        (Some("Thin"), Some(1))
    );
    assert!(glyphs(p).iter().all(|g| g.3 & META_BOLD == 0));
    // Split in the middle, both halves are the heading the file has.
    doc.split(Focus::Paragraph(0), 4);
    assert!(
        matches!(&doc.blocks[1], CanvasBlock::Paragraph(p) if p.style_id.as_deref() == Some("Thin"))
    );
    assert!(glyphs(body_para(&doc, 1))
        .iter()
        .all(|g| g.3 & META_BOLD == 0));
    let slices = paged(&mut doc, &docx).pages[0].slices.len();
    assert_eq!(slices, 3);
    assert!(matches!(
        paged(&mut doc, &docx).pages[0].slices[0].kind,
        PageSliceKind::Paragraph { .. }
    ));
}
