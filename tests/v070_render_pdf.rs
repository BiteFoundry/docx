//! v0.7.0 page rendering and PDF upgrades: `docx render` writes each page as a PNG, and a PDF
//! carries bookmarks for its headings, the document's properties and, when asked, its tracked
//! changes.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command as Process, Output},
};

use bitefoundry_docx::NoteKind;
use cosmic_text::{FontSystem, SwashCache};
use docx_cli::{
    canvas::{
        layout::{CanvasDoc, MarkupView},
        paginate::paginate,
        render::paint_page_rgba,
    },
    ops::{
        self, CommentAction, CommentEditParams, EquationAction, EquationEditParams, NoteEditParams,
        WatermarkParams,
    },
};
use serde_json::Value;

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;
const R: &str = r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const CT: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
const A4: &str = r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/></w:sectPr>"#;
const STYLES: &str = r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style><w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/><w:pPr><w:outlineLvl w:val="1"/></w:pPr></w:style><w:style w:type="paragraph" w:styleId="Heading3"><w:name w:val="heading 3"/><w:pPr><w:outlineLvl w:val="2"/></w:pPr></w:style>"#;
const CORE: &str = r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Supply Agreement</dc:title><dc:creator>Kim Legal</dc:creator><dc:subject>Annual terms</dc:subject><dc:description>Not the subject</dc:description><cp:keywords>supply, terms</cp:keywords></cp:coreProperties>"#;
const TRACKED: &str = r#"w:id="7" w:author="Reviewer" w:date="2026-01-02T00:00:00Z""#;
const COMMENT_MARK: [u8; 4] = [0xF5, 0x9E, 0x0B, 0xFF];
const REVISION_BAR: [u8; 4] = [0xB9, 0x1C, 0x1C, 0xFF];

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

/// Writes a document whose body is `body` (an A4 section is added) to `path`, with heading styles,
/// core properties and the external link `rId2`, as an uncompressed zip.
fn write_docx(path: &Path, body: &str) {
    let parts: [(&str, String); 6] = [
        (
            "[Content_Types].xml",
            format!(
                r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="{CT}.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="{CT}.styles+xml"/><Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/></Types>"#
            ),
        ),
        (
            "_rels/.rels",
            format!(
                r#"{HEAD}<Relationships xmlns="{RELS_NS}"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="word/document.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/></Relationships>"#
            ),
        ),
        (
            "word/_rels/document.xml.rels",
            format!(
                r#"{HEAD}<Relationships xmlns="{RELS_NS}"><Relationship Id="rId1" Type="{REL}/styles" Target="styles.xml"/><Relationship Id="rId2" Type="{REL}/hyperlink" Target="https://example.com/terms" TargetMode="External"/></Relationships>"#
            ),
        ),
        (
            "word/document.xml",
            format!("{HEAD}<w:document {W} {R}><w:body>{body}{A4}</w:body></w:document>"),
        ),
        (
            "word/styles.xml",
            format!("{HEAD}<w:styles {W}>{STYLES}</w:styles>"),
        ),
        ("docProps/core.xml", format!("{HEAD}{CORE}")),
    ];
    let (mut zip, mut central) = (Vec::new(), Vec::new());
    for (name, data) in &parts {
        let (offset, data) = (zip.len() as u32, data.as_bytes());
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
    fs::write(path, zip).unwrap();
}

fn run(text: &str) -> String {
    format!(r#"<w:r><w:t xml:space="preserve">{text}</w:t></w:r>"#)
}

fn para(text: &str) -> String {
    format!("<w:p>{}</w:p>", run(text))
}

fn heading(level: u8, text: &str) -> String {
    format!(
        r#"<w:p><w:pPr><w:pStyle w:val="Heading{level}"/></w:pPr>{}</w:p>"#,
        run(text)
    )
}

fn docx(args: &[&str]) -> Output {
    Process::new(env!("CARGO_BIN_EXE_docx"))
        .args(args)
        .output()
        .unwrap()
}

fn s(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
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

/// The page content streams of `pdf`, inflated, as text.
fn page_contents(pdf: &[u8]) -> String {
    let mut contents = String::new();
    let mut rest = pdf;
    while let Some(at) = find(rest, b"stream\n") {
        let (dict, body) = (&rest[..at], &rest[at + 7..]);
        let end = find(body, b"endstream").unwrap();
        let dict = dict.rsplit(|&b| b == b'\n').nth(1).unwrap();
        if find(dict, b"FlateDecode").is_some() && find(dict, b"/Type").is_none() {
            let text = String::from_utf8_lossy(&inflate(&body[..end])).into_owned();
            if text.starts_with("q ") {
                contents += &text;
            }
        }
        rest = &body[end + 9..];
    }
    contents
}

fn host_has_hangul_font() -> bool {
    let mut fonts = FontSystem::new();
    let mut buf = cosmic_text::Buffer::new(&mut fonts, cosmic_text::Metrics::new(16.0, 22.0));
    buf.set_text(
        "한",
        &cosmic_text::Attrs::new().family(cosmic_text::Family::SansSerif),
        cosmic_text::Shaping::Advanced,
        None,
    );
    buf.shape_until_scroll(&mut fonts, false);
    buf.layout_runs()
        .any(|run| run.glyphs.iter().any(|g| g.glyph_id != 0))
}

/// A paragraph with a tracked deletion and a tracked insertion.
fn tracked_para() -> String {
    format!(
        r#"<w:p>{}<w:del {TRACKED}><w:r><w:delText xml:space="preserve">thirty </w:delText></w:r></w:del><w:ins {TRACKED}>{}</w:ins>{}</w:p>"#,
        run("Payment is due in "),
        run("sixty "),
        run("days."),
    )
}

/// Three A4 pages: on the first a heading, Korean text with a comment and an equation, a table
/// and a paragraph with tracked changes; a watermark behind every page when `watermark`.
fn rich_doc(dir: &Path, watermark: bool) -> PathBuf {
    let doc = dir.join(if watermark { "rich.docx" } else { "plain.docx" });
    let korean = if host_has_hangul_font() {
        "제1조 대금은 60일 안에 지급한다."
    } else {
        "Clause 1: the price is paid within 60 days."
    };
    let cell = |text: &str| format!("<w:tc><w:tcPr/>{}</w:tc>", para(text));
    let table = format!(
        r#"<w:tbl><w:tblPr/><w:tblGrid><w:gridCol w:w="4500"/><w:gridCol w:w="4500"/></w:tblGrid><w:tr>{}{}</w:tr><w:tr>{}{}</w:tr></w:tbl>"#,
        cell("Item"),
        cell("Price"),
        cell("Widget"),
        cell("1,000"),
    );
    let page_break = r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#;
    let body = [
        heading(1, "Contract"),
        para(korean),
        table,
        tracked_para(),
        page_break.to_string(),
        para("Second page"),
        page_break.to_string(),
        para("Third page"),
    ]
    .concat();
    write_docx(&doc, &body);
    let comment = CommentEditParams {
        action: CommentAction::Add,
        target: Some("/body/p[2]".to_string()),
        text: Some("Confirm the deadline".to_string()),
        start_char: None,
        end_target: None,
        end_char: None,
        parent_id: None,
        id: None,
        resolved: None,
        author: None,
        strip_signatures: false,
        force_unprotect: false,
    };
    ops::edit_comments(&doc, None, comment).unwrap();
    let equation = EquationEditParams {
        action: EquationAction::Insert,
        target: "/body/p[2]".to_string(),
        latex: Some(r"x = \frac{a}{b}".to_string()),
        display: true,
        ..EquationEditParams::default()
    };
    ops::edit_equation(&doc, None, equation).unwrap();
    if watermark {
        let mark = WatermarkParams {
            text: Some("DRAFT".to_string()),
            ..WatermarkParams::default()
        };
        ops::set_watermark(&doc, None, mark).unwrap();
    }
    doc
}

/// Renders `doc` with `extra` arguments into a new directory `name` beside it; the JSON result and
/// the directory.
fn render(doc: &Path, name: &str, extra: &[&str]) -> (Value, PathBuf) {
    let out_dir = doc.with_file_name(name);
    let mut args = vec!["render", s(doc), "--out-dir", s(&out_dir), "--json"];
    args.extend(extra);
    let out = docx(&args);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    (serde_json::from_slice(&out.stdout).unwrap(), out_dir)
}

fn pixels(png: &Path) -> image::RgbaImage {
    image::open(png).unwrap().to_rgba8()
}

fn count_of(image: &[u8], color: [u8; 4]) -> usize {
    image
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| **px == color)
        .count()
}

fn files(dir: &Path) -> Vec<String> {
    let names = fs::read_dir(dir).unwrap();
    let mut names: Vec<String> = names
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn render_writes_each_page_as_an_a4_png_and_selects_pages() {
    let dir = tempfile::tempdir().unwrap();
    let doc = rich_doc(dir.path(), true);

    let (result, out_dir) = render(&doc, "all-pages", &[]);
    assert_eq!(result["total_pages"], 3, "{result}");
    assert_eq!(
        files(&out_dir),
        ["page-001.png", "page-002.png", "page-003.png"]
    );
    for (i, page) in result["pages"].as_array().unwrap().iter().enumerate() {
        let path = out_dir.join(format!("page-{:03}.png", i + 1));
        assert_eq!(page["page"], i + 1);
        assert_eq!(
            (page["width_px"].clone(), page["height_px"].clone()),
            (794.into(), 1123.into())
        );
        assert_eq!(page["bytes_written"], fs::metadata(&path).unwrap().len());
        assert_eq!(Path::new(page["path"].as_str().unwrap()), path);
        let image = pixels(&path);
        assert_eq!(image.dimensions(), (794, 1123));
        // White paper to the corners: no desk, no page shadow, no neighbouring page.
        for (x, y) in [(0, 0), (793, 0), (0, 1122), (793, 1122)] {
            assert_eq!(
                image.get_pixel(x, y).0,
                [0xFF; 4],
                "corner {x},{y} of page {}",
                i + 1
            );
        }
        assert!(
            count_of(&image, [0xFF; 4]) < 794 * 1123,
            "page {} is blank",
            i + 1
        );
    }
    // The watermark is behind every page: the page that holds one line differs without it.
    let plain = rich_doc(dir.path(), false);
    let (_, plain_dir) = render(&plain, "plain-pages", &["--pages", "3"]);
    assert_ne!(
        pixels(&out_dir.join("page-003.png")).into_raw(),
        pixels(&plain_dir.join("page-003.png")).into_raw()
    );

    // A selection is written in page order, each page once, and only those pages.
    let (result, out_dir) = render(&doc, "some", &["--pages", "3,1-2,1"]);
    let numbers: Vec<_> = result["pages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["page"].clone())
        .collect();
    assert_eq!(numbers, [1, 2, 3]);
    assert_eq!(files(&out_dir).len(), 3);
    let (result, out_dir) = render(&doc, "one", &["--pages", "2"]);
    assert_eq!(result["total_pages"], 3);
    assert_eq!(files(&out_dir), ["page-002.png"]);

    // A page the document does not have fails by name and writes nothing.
    for (spec, message) in [
        ("4", "page 4 is out of range (document has 3 pages)"),
        ("0", "page 0 is out of range (document has 3 pages)"),
        ("2-9", "page 9 is out of range (document has 3 pages)"),
        ("two", "is not a list of pages"),
    ] {
        let out_dir = dir.path().join("refused");
        let out = docx(&["render", s(&doc), "--out-dir", s(&out_dir), "--pages", spec]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && stderr.contains(message),
            "{spec}: {stderr}"
        );
        assert!(!out_dir.exists());
    }
    let out = docx(&[
        "render",
        s(&doc),
        "--out-dir",
        s(dir.path()),
        "--markup",
        "red",
    ]);
    assert!(!out.status.success());
}

#[test]
fn rendered_pages_print_no_comment_mark_and_show_tracked_changes_only_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let doc = rich_doc(dir.path(), true);
    let page = |name: &str, extra: &[&str]| {
        let (_, out_dir) = render(&doc, name, &[&["--pages", "1"], extra].concat());
        pixels(&out_dir.join("page-001.png")).into_raw()
    };

    // The canvas marks the commented paragraph on this page; the rendered page does not.
    let opened = ops::open(&doc).unwrap();
    let (mut canvas, _) = CanvasDoc::from_docx(FontSystem::new(), &opened, 600.0);
    let layout = paginate(
        &mut canvas.fonts,
        &canvas.blocks,
        &opened,
        MarkupView::Simple,
    );
    let (w, h, on_canvas) = paint_page_rgba(&layout, 0, &mut canvas, &mut SwashCache::new(), None);
    assert_eq!((w, h), (794, 1123));
    assert_eq!(count_of(&on_canvas, COMMENT_MARK), 64);

    // Without --markup the page is as if every change was accepted: no bar, no deleted text.
    let none = page("none", &[]);
    assert_eq!(count_of(&none, COMMENT_MARK), 0);
    assert_eq!(count_of(&none, REVISION_BAR), 0);
    assert_eq!(none, page("none-named", &["--markup", "none"]));

    // simple adds the 3 px bar beside the changed paragraph and nothing else.
    let simple = page("simple", &["--markup", "simple"]);
    let bar = count_of(&simple, REVISION_BAR);
    assert!(bar > 0 && bar.is_multiple_of(3), "{bar}");
    assert_eq!(count_of(&simple, COMMENT_MARK), 0);
    let changed = |a: &[u8], b: &[u8]| {
        a.as_chunks::<4>()
            .0
            .iter()
            .zip(b.as_chunks::<4>().0)
            .filter(|(a, b)| a != b)
            .count()
    };
    assert_eq!(changed(&none, &simple), bar);

    // all also draws the deleted words, struck through in the colour of the bar.
    let all = page("all", &["--markup", "all"]);
    assert_eq!(count_of(&all, COMMENT_MARK), 0);
    assert!(count_of(&all, REVISION_BAR) > bar);
    assert!(changed(&simple, &all) > 100);
}

/// The outline items of `pdf`: title, object number, parent and whether it has children.
fn bookmarks(pdf: &str) -> Vec<(String, String, String, bool)> {
    let mut out = Vec::new();
    let lines: Vec<&str> = pdf.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        let (Some(title), Some(parent)) =
            (line.split("/Title(").nth(1), line.split("/Parent ").nth(1))
        else {
            continue;
        };
        let title = title.split(')').next().unwrap().to_string();
        let parent = parent.split(' ').next().unwrap().to_string();
        let id = lines[i - 1].split(' ').next().unwrap().to_string();
        out.push((title, id, parent, line.contains("/First ")));
    }
    out
}

#[test]
fn a_pdf_has_bookmarks_for_its_headings_and_the_properties_of_the_document() {
    let dir = tempfile::tempdir().unwrap();
    let (doc, pdf) = (dir.path().join("book.docx"), dir.path().join("book.pdf"));
    let page_break = r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#;
    let body = [
        heading(1, "Alpha"),
        para("Body text is no bookmark"),
        heading(3, "Beta"),
        heading(2, "   "),
        heading(2, "Gamma"),
        page_break.to_string(),
        heading(1, "Delta"),
    ]
    .concat();
    write_docx(&doc, &body);
    let out = docx(&["export", s(&doc), "-o", s(&pdf), "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let bytes = fs::read(&pdf).unwrap();
    let text = String::from_utf8_lossy(&bytes);

    // Alpha holds Beta (two levels down) and Gamma; Delta is beside Alpha; the blank heading
    // has no entry.
    let marks = bookmarks(&text);
    let titles: Vec<&str> = marks.iter().map(|m| m.0.as_str()).collect();
    assert_eq!(titles, ["Beta", "Gamma", "Alpha", "Delta"], "{text}");
    let of = |title: &str| marks.iter().find(|m| m.0 == title).unwrap();
    let (alpha, delta) = (of("Alpha"), of("Delta"));
    assert_eq!((&of("Beta").2, &of("Gamma").2), (&alpha.1, &alpha.1));
    assert_eq!(alpha.2, delta.2);
    assert_eq!((alpha.3, delta.3, of("Beta").3), (true, false, false));
    let root = format!("/Outlines {} 0 R", alpha.2);
    assert!(text.contains(&root), "catalog does not name the outline");
    assert!(text.contains("/Type/Outlines/First"));
    // Each goes to the top of its heading: three on the first page, Delta on the second.
    let dests: Vec<&str> = text.lines().filter(|l| l.contains("/XYZ 0 ")).collect();
    assert_eq!(dests.len(), 4, "{dests:?}");
    let pages: std::collections::BTreeSet<&str> =
        dests.iter().map(|d| d.split(' ').next().unwrap()).collect();
    assert_eq!(pages.len(), 2);

    // Title, author, subject (not the description, which only stands in for it) and keywords.
    for entry in [
        "/Title(Supply Agreement)",
        "/Author(Kim Legal)",
        "/Subject(Annual terms)",
        "/Keywords(supply, terms)",
        "/Creator(BiteFoundry docx)",
    ] {
        assert!(text.contains(entry), "{entry} missing");
    }

    // A document without headings has no outline.
    write_docx(&doc, &para("No headings here"));
    ops::export_pdf(&doc, &pdf).unwrap();
    let bytes = fs::read(&pdf).unwrap();
    assert!(find(&bytes, b"/Outlines").is_none());
    assert!(find(&bytes, b"/Title(Supply Agreement)").is_some());
}

/// Left and right edge in points of the one link of `pdf`.
fn link_rect(pdf: &[u8]) -> (f32, f32) {
    let text = String::from_utf8_lossy(pdf);
    assert_eq!(text.matches("/Subtype/Link").count(), 1);
    let rect = text.split("/Subtype/Link/Rect[").nth(1).unwrap();
    let edges: Vec<f32> = rect
        .split(']')
        .next()
        .unwrap()
        .split(' ')
        .map(|v| v.parse().unwrap())
        .collect();
    (edges[0], edges[2])
}

/// Left edge in points of each run of text that `contents` draws with the operator `op`.
fn text_xs(contents: &str, op: &str) -> Vec<f32> {
    let drawn = contents.lines().filter(|l| l.ends_with(op));
    let x = |line: &str| {
        let before = line.split(" Tm").next().unwrap();
        before.rsplit(' ').nth(1).unwrap().parse().unwrap()
    };
    drawn.map(x).collect()
}

#[test]
fn a_redline_pdf_marks_tracked_changes_and_keeps_links_and_note_marks_in_place() {
    const CRIMSON: &str = "0.7254902 0.10980392 0.10980392 rg";
    let dir = tempfile::tempdir().unwrap();
    let doc = dir.path().join("redline.docx");
    // The deleted words repeat the text of the link that follows them, and the note mark
    // stands right after the link.
    let linked = format!(
        r#"<w:p>{}<w:del {TRACKED}><w:r><w:delText xml:space="preserve">Terms of old </w:delText></w:r></w:del><w:hyperlink r:id="rId2">{}</w:hyperlink><w:ins {TRACKED}>{}</w:ins>{}</w:p>"#,
        run("Start "),
        run("Terms"),
        run(" newly added"),
        run(" and the rest"),
    );
    let cell = format!(
        r#"<w:tbl><w:tblPr/><w:tblGrid><w:gridCol w:w="9000"/></w:tblGrid><w:tr><w:tc><w:tcPr/><w:p>{}<w:ins {TRACKED}>{}</w:ins></w:p></w:tc></w:tr></w:tbl>"#,
        run("Cell "),
        run("added"),
    );
    write_docx(&doc, &[linked, cell, para("Unchanged")].concat());
    let note = NoteEditParams {
        edits: None,
        action: "add".to_string(),
        kind: NoteKind::Footnote,
        target: Some("/body/p[1]".to_string()),
        at_char: Some("Start Terms".len()),
        id: None,
        text: Some("Footnote".to_string()),
        author: None,
        strip_signatures: false,
    };
    ops::notes_edit(&doc, None, note).unwrap();
    let export = |markup: &str| {
        let pdf = dir.path().join(format!("{markup}.pdf"));
        let out = docx(&["export", s(&doc), "-o", s(&pdf), "--markup", markup]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let bytes = fs::read(&pdf).unwrap();
        let contents = page_contents(&bytes);
        (bytes, contents)
    };
    let (none, none_page) = export("none");
    let (_, simple_page) = export("simple");
    let (all, all_page) = export("all");

    // No mark without --markup, and that is what a plain export writes.
    assert_eq!(none_page.matches(CRIMSON).count(), 0);
    let plain = dir.path().join("plain.pdf");
    ops::export_pdf(&doc, &plain).unwrap();
    assert_eq!(page_contents(&fs::read(&plain).unwrap()), none_page);

    // simple: a bar 3 px wide, 12 px left of the body paragraph and 3 px inside the cell.
    assert_eq!(simple_page.matches(CRIMSON).count(), 2, "{simple_page}");
    let bars: Vec<&str> = simple_page.split(CRIMSON).skip(1).collect();
    assert!(
        bars[0].starts_with(" 63 ") && bars[0].contains(" l 65.25 "),
        "{}",
        bars[0]
    );
    let cell_bar: f32 = bars[1].split(' ').nth(1).unwrap().parse().unwrap();
    assert!(cell_bar > 63.0 && cell_bar < 90.0, "{}", bars[1]);
    assert_eq!(text_xs(&simple_page, "TJ"), text_xs(&none_page, "TJ"));

    // all: the two bars, and the deleted words in crimson with a line through them.
    assert_eq!(all_page.matches(CRIMSON).count(), 4, "{all_page}");
    let deleted = all_page.split(CRIMSON).nth(2).unwrap();
    assert!(deleted.trim_start().starts_with("BT"), "{deleted}");
    assert!(text_xs(&all_page, "TJ").len() > text_xs(&none_page, "TJ").len());

    // The link is as wide as without markup and starts where the deleted words end, and the
    // note mark stands at its right end, in both.
    let (left, right) = link_rect(&none);
    let (all_left, all_right) = link_rect(&all);
    assert!(
        all_left > right,
        "link at {all_left}, deleted words from {left}"
    );
    assert!(((all_right - all_left) - (right - left)).abs() < 0.01);
    let deleted_from: f32 = text_xs(deleted, "TJ")[0];
    assert!(
        (deleted_from - left).abs() < 0.01,
        "{deleted_from} / {left}"
    );
    for (page, link_end) in [(&none_page, right), (&all_page, all_right)] {
        let mark = text_xs(page, "Tj")[0];
        assert!(
            (mark - link_end).abs() < 0.01,
            "mark at {mark}, link ends at {link_end}"
        );
    }
}
