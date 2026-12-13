//! v0.12.0 pending-deleted table rows: an export without markup prints as if the deletion was
//! accepted, and the review views mark the row.

use std::{
    fs,
    path::{Path, PathBuf},
};

use cosmic_text::{FontSystem, SwashCache};
use docx_cli::{
    canvas::{
        layout::{CanvasDoc, MarkupView},
        paginate::paginate,
        render::{paint_canvas, ViewportTransform},
    },
    ops,
    pdf::export_docx_to_pdf_with_markup,
    render_png::render_pages,
    toc_update::insert_toc,
};

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;
const R: &str = r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const CT: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
const A4: &str = r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/></w:sectPr>"#;
const STYLES: &str = r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style><w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/><w:pPr><w:outlineLvl w:val="1"/></w:pPr></w:style><w:style w:type="paragraph" w:styleId="Heading3"><w:name w:val="heading 3"/><w:pPr><w:outlineLvl w:val="2"/></w:pPr></w:style>"#;
const CORE: &str = r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Supply Agreement</dc:title><dc:creator>Kim Legal</dc:creator><dc:subject>Annual terms</dc:subject><dc:description>Not the subject</dc:description><cp:keywords>supply, terms</cp:keywords></cp:coreProperties>"#;
const REVISION_BAR: [u8; 4] = [0xB9, 0x1C, 0x1C, 0xFF];
/// The wash of a deleted row on white paper.
const WASH: [u8; 4] = [241, 212, 212, 0xFF];
/// The fill of the bar and of the wash in a PDF.
const CRIMSON: &str = "0.7254902 0.10980392 0.10980392 rg";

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

/// The text `pdf` shows: each string of its pages read with the character map of every font,
/// one line a string.
fn pdf_text(pdf: &[u8]) -> String {
    let (mut maps, mut rest) = (Vec::new(), pdf);
    while let Some(at) = find(rest, b"stream\n") {
        let body = &rest[at + 7..];
        let end = find(body, b"endstream").unwrap();
        let dict = rest[..at].rsplit(|&b| b == b'\n').nth(1).unwrap();
        if find(dict, b"/Type/CMap").is_some() {
            let text = String::from_utf8_lossy(&inflate(&body[..end])).into_owned();
            if text.contains("beginbfchar") {
                let pair = |line: &str| {
                    let (code, to) = line.strip_prefix('<')?.split_once("> <")?;
                    let hex = |s: &str| u32::from_str_radix(s, 16).ok();
                    Some((hex(code)?, char::from_u32(hex(to.strip_suffix('>')?)?)?))
                };
                maps.push(text.lines().filter_map(pair).collect::<Vec<_>>());
            }
        }
        rest = &body[end + 9..];
    }
    // The bytes of each `(...)` string of the pages, their escapes resolved.
    let (contents, mut strings) = (page_contents(pdf).into_bytes(), Vec::new());
    let mut i = 0;
    while i < contents.len() {
        if contents[i] != b'(' {
            i += 1;
            continue;
        }
        let mut bytes = Vec::new();
        i += 1;
        while contents[i] != b')' {
            if contents[i] != b'\\' {
                bytes.push(contents[i]);
                i += 1;
                continue;
            }
            let octal = contents[i + 1..].iter().take(3);
            let octal = octal.take_while(|b| (b'0'..b'8').contains(b)).count();
            if octal > 0 {
                let digits = std::str::from_utf8(&contents[i + 1..=i + octal]).unwrap();
                bytes.push(u8::from_str_radix(digits, 8).unwrap());
                i += 1 + octal;
                continue;
            }
            bytes.push(match contents[i + 1] {
                b'n' => b'\n',
                b'r' => b'\r',
                b't' => b'\t',
                b'b' => 8,
                b'f' => 12,
                other => other,
            });
            i += 2;
        }
        strings.push(bytes);
    }
    let mut out = String::new();
    for map in &maps {
        for bytes in &strings {
            let codes = bytes
                .chunks(2)
                .map(|c| u32::from(c[0]) << 8 | u32::from(c[c.len() - 1]));
            let chars = codes.filter_map(|code| map.iter().find(|(c, _)| *c == code));
            out.extend(chars.map(|(_, ch)| ch));
        }
        out.push('\n');
    }
    out
}

const DEL: &str = r#"<w:del w:id="12" w:author="Mira" w:date="2026-01-01T00:00:00Z"/>"#;

fn cell(props: &str, inner: &str) -> String {
    format!("<w:tc><w:tcPr>{props}</w:tcPr>{inner}</w:tc>")
}

/// A row of plain cells with the texts `cells`.
fn row(props: &str, cells: &[&str]) -> String {
    let cells: String = cells.iter().map(|text| cell("", &para(text))).collect();
    format!("<w:tr><w:trPr>{props}</w:trPr>{cells}</w:tr>")
}

fn table(rows: &str) -> String {
    let borders = ["top", "left", "bottom", "right", "insideH", "insideV"]
        .map(|side| format!(r#"<w:{side} w:val="single" w:sz="4" w:color="000000"/>"#))
        .concat();
    format!(
        r#"<w:tbl><w:tblPr><w:tblW w:w="5000" w:type="pct"/><w:tblBorders>{borders}</w:tblBorders></w:tblPr><w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="4000"/></w:tblGrid>{rows}</w:tbl>"#
    )
}

/// `n` plain rows, numbered from `from`.
fn rows(from: usize, n: usize) -> String {
    (from..from + n)
        .map(|i| row("", &[&format!("row {i}"), "value"]))
        .collect()
}

/// What a document prints: the pixels of each page of `docx render`, and the page contents and
/// the text of the PDF.
struct Printed {
    pages: Vec<Vec<u8>>,
    pdf: String,
    text: String,
}

fn print(doc: &Path, markup: MarkupView) -> Printed {
    let dir = tempfile::tempdir().unwrap();
    let docx = ops::open(doc).unwrap();
    let pdf = dir.path().join("out.pdf");
    export_docx_to_pdf_with_markup(&docx, Some(doc), &pdf, markup).unwrap();
    let pdf = fs::read(&pdf).unwrap();
    let rendered = render_pages(&docx, &dir.path().join("png"), None, markup).unwrap();
    let pixels = |page: &docx_cli::render_png::RenderedPageInfo| {
        image::open(&page.path).unwrap().to_rgba8().into_raw()
    };
    Printed {
        pages: rendered.pages.iter().map(pixels).collect(),
        pdf: page_contents(&pdf),
        text: pdf_text(&pdf),
    }
}

/// Writes `body` as `name` in `dir`.
fn doc(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    write_docx(&path, body);
    path
}

fn count_of(image: &[u8], color: [u8; 4]) -> usize {
    let pixels = image.as_chunks::<4>().0.iter();
    pixels.filter(|px| **px == color).count()
}

fn changed(a: &[u8], b: &[u8]) -> usize {
    let pairs = a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0);
    pairs.filter(|(a, b)| a != b).count()
}

/// Without markup `with`, which has rows with a pending deletion, prints as `without`, the same
/// document with those rows taken out of the file: the same pixels and the same PDF pages.
fn prints_as_accepted(with: &Path, without: &Path) -> Printed {
    let (printed, accepted) = (
        print(with, MarkupView::NoMarkup),
        print(without, MarkupView::NoMarkup),
    );
    assert_eq!(printed.pages.len(), accepted.pages.len());
    for (page, (a, b)) in printed.pages.iter().zip(&accepted.pages).enumerate() {
        assert_eq!(changed(a, b), 0, "page {}", page + 1);
        assert_eq!(count_of(a, REVISION_BAR) + count_of(a, WASH), 0);
    }
    assert_eq!(printed.pdf, accepted.pdf);
    assert!(!printed.pdf.contains(CRIMSON));
    printed
}

#[test]
fn the_review_fixture_prints_its_deleted_row_only_with_markup() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fidelity/fixture_01_review_comments.docx");
    let none = print(&fixture, MarkupView::NoMarkup);
    for kept in ["Measure", "Result"] {
        assert!(none.text.contains(kept), "{kept}: {}", none.text);
    }
    for gone in ["Old rate", "Retired"] {
        assert!(!none.text.contains(gone), "{gone}: {}", none.text);
    }
    assert_eq!(count_of(&none.pages[0], REVISION_BAR), 0);

    let all = print(&fixture, MarkupView::All);
    for shown in ["Measure", "Result", "Old rate", "Retired"] {
        assert!(all.text.contains(shown), "{shown}: {}", all.text);
    }
    // The wash over the row is the only fill of the page that is not opaque.
    assert_eq!(all.pdf.matches(" gs ").count(), 1);
    assert!(all.pdf.contains(&format!("gs {CRIMSON}")));
    assert!(count_of(&all.pages[0], WASH) > 1000);
}

#[test]
fn a_deleted_header_row_does_not_repeat_and_a_merge_starts_below_its_deleted_first_row() {
    let dir = tempfile::tempdir().unwrap();
    let merged =
        |kind: &str, text: &str| cell(&format!(r#"<w:vMerge w:val="{kind}"/>"#), &para(text));
    let side = |text: &str| cell("", &para(text));
    let tr = |props: &str, cells: String| format!("<w:tr><w:trPr>{props}</w:trPr>{cells}</w:tr>");
    let head = row(&format!("<w:tblHeader/>{DEL}"), &["HEADQ", "repeats"]);
    // Two merges, one right below the other in the first column. The lower one starts on a
    // deleted row: what is left of it is a merge of its own, not more of the upper one.
    let upper = tr("", merged("restart", "upper") + &side("upper one"))
        + &tr("", merged("continue", "") + &side("upper two"));
    let first = tr(DEL, merged("restart", "GONEZ") + &side("lost"));
    let second = |kind: &str| tr("", merged(kind, "lower") + &side("kept one"));
    let third = tr("", merged("continue", "") + &side("kept two"));
    // What follows the table: a page break before, and two paragraphs that share a box.
    let sides = ["top", "left", "bottom", "right"]
        .map(|side| format!(r#"<w:{side} w:val="single" w:sz="8" w:color="000000"/>"#))
        .concat();
    let boxed = |text: &str| {
        format!(
            "<w:p><w:pPr><w:pBdr>{sides}</w:pBdr></w:pPr>{}</w:p>",
            run(text)
        )
    };
    let tail = format!(
        "<w:p><w:pPr><w:pageBreakBefore/></w:pPr>{}</w:p>",
        run("Fresh page")
    ) + &boxed("box one")
        + &boxed("box two");
    let with = [
        head,
        upper.clone(),
        first,
        second("continue"),
        third.clone(),
        rows(1, 60),
    ];
    let without = [upper, second("restart"), third, rows(1, 60)];
    let body = |rows: &[String]| para("Before") + &table(&rows.concat()) + &tail;
    let with = doc(dir.path(), "with.docx", &body(&with));
    let without = doc(dir.path(), "without.docx", &body(&without));

    let none = prints_as_accepted(&with, &without);
    assert!(none.pages.len() >= 3, "{}", none.pages.len());
    for gone in ["HEADQ", "GONEZ", "lost"] {
        assert!(!none.text.contains(gone), "{gone}");
    }
    for kept in [
        "upper two",
        "lower",
        "kept one",
        "kept two",
        "row 60",
        "box two",
    ] {
        assert!(none.text.contains(kept), "{kept}");
    }
    // With markup the header row is there and repeats on every page of the table.
    let all = print(&with, MarkupView::All);
    assert_eq!(all.text.matches("HEADQ").count(), all.pages.len() - 1);
    assert!(all.text.contains("GONEZ"));
}

/// The text of each paragraph of the body, tabs as spaces.
fn texts(doc: &Path) -> Vec<String> {
    let body = serde_json::to_value(ops::get(doc, None).unwrap()).unwrap();
    let blocks = body["blocks"].as_array().unwrap().iter();
    let text = |b: &serde_json::Value| b["text"].as_str().map(|t| t.replace('\t', " "));
    blocks.filter_map(text).collect()
}

#[test]
fn a_table_with_every_row_deleted_takes_no_room_and_keeps_the_page_of_the_heading_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let body = |table: &str| heading(1, "Intro") + &para("Text") + table + &heading(1, "After");
    // A heading in the table is still listed, on the page of what follows the table.
    let inside = cell("", &heading(1, "Inside")) + &cell("", &para("gone"));
    let deleted: String = (0..60).map(|_| row(DEL, &["ZAP", "gone"])).collect();
    let deleted = format!("<w:tr><w:trPr>{DEL}</w:trPr>{inside}</w:tr>{deleted}");
    let with = doc(dir.path(), "with.docx", &body(&table(&deleted)));
    let without = doc(dir.path(), "without.docx", &body(""));
    let live = doc(dir.path(), "live.docx", &body(&table(&rows(1, 60))));

    let none = prints_as_accepted(&with, &without);
    assert_eq!(none.pages.len(), 1);
    assert!(!none.text.contains("ZAP") && none.text.contains("After"));
    assert!(print(&with, MarkupView::All).text.contains("ZAP"));

    // The table of contents gives `After` the page it prints on: the first, where it is
    // without the table, and not the second, where a table that is there pushes it.
    let toc = |doc: &Path| {
        insert_toc(doc, doc, None, 1, 3, true, &Default::default()).unwrap();
        let listed = |text: &String| text.starts_with("After ") || text.starts_with("Inside ");
        texts(doc).into_iter().filter(listed).collect::<Vec<_>>()
    };
    assert_eq!(toc(&live), ["After 2"]);
    assert_eq!(toc(&without), ["After 1"]);
    assert_eq!(toc(&with), ["Inside 1", "After 1"]);
}

#[test]
fn a_deleted_row_of_a_nested_table_is_not_printed_without_markup() {
    let dir = tempfile::tempdir().unwrap();
    let body = |inner: &str| {
        let nested = para("outer") + &table(inner) + &para("");
        let outer = format!(
            "<w:tr>{}{}</w:tr>",
            cell("", &nested),
            cell("", &para("beside"))
        );
        para("Before") + &table(&outer) + &para("After")
    };
    let keep = row("", &["inner keep", "value"]);
    let with = body(&(keep.clone() + &row(DEL, &["INNERQ", "gone"])));
    let with = doc(dir.path(), "with.docx", &with);
    let without = doc(dir.path(), "without.docx", &body(&keep));

    let none = prints_as_accepted(&with, &without);
    assert!(!none.text.contains("INNERQ") && none.text.contains("inner keep"));
    // With markup the nested row is there, with its bar and, with all of it, its wash.
    let (simple, all) = (
        print(&with, MarkupView::Simple),
        print(&with, MarkupView::All),
    );
    assert!(simple.text.contains("INNERQ") && all.text.contains("INNERQ"));
    let bar = count_of(&simple.pages[0], REVISION_BAR);
    assert!(bar > 0 && bar.is_multiple_of(3), "{bar}");
    assert_eq!(count_of(&simple.pages[0], WASH), 0);
    assert!(count_of(&all.pages[0], WASH) > 500);
    assert_eq!(simple.pdf.matches(CRIMSON).count(), 1);
    assert_eq!(all.pdf.matches(CRIMSON).count(), 2);
}

#[test]
fn simple_markup_draws_a_bar_beside_a_deleted_row_and_all_markup_a_wash_over_it() {
    let dir = tempfile::tempdir().unwrap();
    let body = |props: &str| {
        let rows = row("", &["keep", "value"]) + &row(props, &["DOOMED", "gone"]);
        para("Before") + &table(&rows) + &para("After")
    };
    let with = doc(dir.path(), "with.docx", &body(DEL));
    let live = doc(dir.path(), "live.docx", &body(""));

    // Simple: the row as it is without the deletion, and the 3 px bar left of it.
    let (simple, plain) = (
        print(&with, MarkupView::Simple),
        print(&live, MarkupView::Simple),
    );
    let bar = count_of(&simple.pages[0], REVISION_BAR);
    let docx = ops::open(&with).unwrap();
    let (mut canvas, _) = CanvasDoc::from_docx(FontSystem::new(), &docx, 602.);
    let pages = paginate(&mut canvas.fonts, &canvas.blocks, &docx, MarkupView::Simple);
    let row_h = pages.tables[&1].row_hs[1] as usize;
    assert_eq!(bar, 3 * row_h);
    assert_eq!(changed(&simple.pages[0], &plain.pages[0]), bar);
    assert!(simple.text.contains("DOOMED"));
    assert_eq!(simple.pdf.matches(CRIMSON).count(), 1);
    assert!(!simple.pdf.contains(" gs "));

    // All: the same bar, and the wash over the whole row.
    let all = print(&with, MarkupView::All);
    assert_eq!(count_of(&all.pages[0], REVISION_BAR), bar);
    assert!(count_of(&all.pages[0], WASH) > row_h * 400);
    assert!(all.text.contains("DOOMED"));
    assert_eq!(all.pdf.matches(CRIMSON).count(), 2);
    assert!(all.pdf.contains(&format!("gs {CRIMSON}")));

    // The canvas keeps the row in every view, and marks it in the views that show markup.
    let painted = |markup: MarkupView| {
        let vt = ViewportTransform::new((110, 40), (10, 20), false, 0);
        let (mut canvas, _) = CanvasDoc::from_docx(FontSystem::new(), &docx, vt.text_w);
        canvas.markup = markup;
        canvas.layout();
        assert_eq!(canvas.table(1).unwrap().rows.len(), 2);
        let mut rgba = Vec::new();
        paint_canvas(
            &mut canvas,
            &mut SwashCache::new(),
            &vt,
            0,
            false,
            &mut rgba,
        );
        let h = canvas.table(1).unwrap().row_hs[1] as usize;
        (count_of(&rgba, REVISION_BAR), count_of(&rgba, WASH), h)
    };
    assert_eq!(painted(MarkupView::NoMarkup), (0, 0, 0));
    let (bar, wash, h) = painted(MarkupView::Simple);
    assert_eq!((bar, wash), (3 * h, 0));
    let (bar_all, wash, h_all) = painted(MarkupView::All);
    assert_eq!((bar_all, h_all), (bar, h));
    assert!(wash > h_all * 400, "{bar_all} {wash}");
}
