//! v0.4.0 PDF export: pages, paper sizes, the searchable subset font, images, links, what a table
//! prints, signed sources, and the output file being replaced whole or not at all.

use std::{
    fs,
    path::{Path, PathBuf},
};

use bitefoundry_docx::{HeaderFooterKind, HeaderFooterSlot, PageNumberStyle};
use docx_cli::ops::{self, HeaderFooterParams, InsertImageParams, NoteEditParams};

const SIGNED: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/signed_doc.docx"
);
const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;
const R: &str = r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const CT: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
const MARGINS: &str = r#"<w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>"#;
/// A table style with a full grid and a shaded cell background.
const STYLES: &str = r#"<w:style w:type="table" w:styleId="Grid"><w:name w:val="Grid"/><w:tblPr><w:tblBorders><w:top w:val="single" w:sz="8" w:color="1F4E79"/><w:left w:val="single" w:sz="8" w:color="1F4E79"/><w:bottom w:val="single" w:sz="8" w:color="1F4E79"/><w:right w:val="single" w:sz="8" w:color="1F4E79"/><w:insideH w:val="single" w:sz="4" w:color="1F4E79"/><w:insideV w:val="single" w:sz="4" w:color="1F4E79"/></w:tblBorders></w:tblPr><w:tcPr><w:shd w:val="clear" w:fill="DDEBF7"/></w:tcPr></w:style>"#;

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

fn host_has_hangul_font() -> bool {
    let mut fonts = cosmic_text::FontSystem::new();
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

fn label<'a>(kr: &'a str, en: &'a str) -> &'a str {
    if host_has_hangul_font() {
        kr
    } else {
        en
    }
}

/// Writes a document whose body is `body` (its last `<w:sectPr>` included) to `path`, with
/// `word/styles.xml` and the external link `rId2`, as an uncompressed zip.
fn write_docx(path: &Path, body: &str) {
    write_docx_parts(path, body, &[]);
}

fn write_docx_parts(path: &Path, body: &str, extra: &[(&str, &str)]) {
    let mut parts: Vec<(&str, String)> = vec![
        (
            "[Content_Types].xml",
            format!(
                r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="{CT}.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="{CT}.styles+xml"/></Types>"#
            ),
        ),
        (
            "_rels/.rels",
            format!(
                r#"{HEAD}<Relationships xmlns="{RELS_NS}"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="word/document.xml"/></Relationships>"#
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
            format!("{HEAD}<w:document {W} {R}><w:body>{body}</w:body></w:document>"),
        ),
        (
            "word/styles.xml",
            format!("{HEAD}<w:styles {W}>{STYLES}</w:styles>"),
        ),
    ];
    for &(name, data) in extra {
        parts.push((name, data.to_string()));
    }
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

fn para(text: &str) -> String {
    format!(r#"<w:p><w:r><w:t xml:space="preserve">{text}</w:t></w:r></w:p>"#)
}

/// A 2×2 table with the table properties `props`; its first cell has the cell properties `first`.
fn table(props: &str, first: &str) -> String {
    let cell =
        |props: &str, text: &str| format!("<w:tc><w:tcPr>{props}</w:tcPr>{}</w:tc>", para(text));
    format!(
        r#"<w:tbl><w:tblPr>{props}</w:tblPr><w:tblGrid><w:gridCol w:w="4500"/><w:gridCol w:w="4500"/></w:tblGrid><w:tr>{}{}</w:tr><w:tr>{}{}</w:tr></w:tbl>"#,
        cell(first, label("항목 Item", "Item")),
        cell("", label("금액 Amount", "Amount")),
        cell("", label("용역 Service", "Service")),
        cell("", label("1,000,000원", "1,000,000 KRW")),
    )
}

const LETTER: &str = r#"<w:sectPr><w:pgSz w:w="12240" w:h="15840"/>"#;

/// An A4 section with two links, a styled and a borderless table, then a Letter section that
/// holds the bookmark the internal link goes to.
fn rich_body() -> String {
    let links = format!(
        r##"<w:p><w:r><w:t xml:space="preserve">{}</w:t></w:r><w:hyperlink r:id="rId2"><w:r><w:t>{}</w:t></w:r></w:hyperlink><w:r><w:t xml:space="preserve"> / </w:t></w:r><w:hyperlink w:anchor="clause"><w:r><w:t>{}</w:t></w:r></w:hyperlink></w:p>"##,
        label("계약서 Contract 제1조 ", "Contract Clause 1 "),
        label("약관 Terms", "Terms"),
        label("제2조로 이동", "Jump to Clause 2"),
    );
    let direct = r#"<w:tcBorders><w:top w:val="double" w:sz="12" w:color="C00000"/></w:tcBorders><w:shd w:val="clear" w:fill="FFE699"/>"#;
    let a4 = format!(
        r#"<w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/>{MARGINS}</w:sectPr></w:pPr><w:r><w:t>{}</w:t></w:r></w:p>"#,
        label("첫 구역 끝", "End of Section 1"),
    );
    let clause = format!(
        r#"<w:p><w:bookmarkStart w:id="1" w:name="clause"/><w:bookmarkEnd w:id="1"/><w:r><w:t>{}</w:t></w:r></w:p>"#,
        label("제2조 Clause two", "Clause two"),
    );
    [
        links.as_str(),
        &table(r#"<w:tblStyle w:val="Grid"/>"#, direct),
        &para(label("표 사이 Between the tables", "Between the tables")),
        &table("", ""),
        &a4,
        &clause,
        &format!("{LETTER}{MARGINS}</w:sectPr>"),
    ]
    .concat()
}

fn export(doc: &Path, pdf: &Path) -> Vec<u8> {
    let outcome = ops::export_pdf(doc, pdf).unwrap();
    let bytes = fs::read(pdf).unwrap();
    assert!(bytes.starts_with(b"%PDF-"));
    assert_eq!(outcome.bytes_written, bytes.len());
    assert_eq!(outcome.pages, pages(&bytes), "{outcome:?}");
    bytes
}

fn pages(pdf: &[u8]) -> usize {
    count(pdf, "/Type/Page") - count(pdf, "/Type/Pages")
}

fn count(pdf: &[u8], needle: &str) -> usize {
    String::from_utf8_lossy(pdf).matches(needle).count()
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

/// The page content streams of `pdf`, inflated, as text: the streams that paint text.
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

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// How many paths `contents` strokes or fills (`S`, `f`, `f*`, `B`), i.e. rules, borders and
/// shading: text is painted with text operators.
fn painted_paths(contents: &str) -> usize {
    let painted = |op: &&str| matches!(*op, "S" | "f" | "f*" | "B" | "B*");
    contents.split_whitespace().filter(painted).count()
}

fn header_footer(kind: HeaderFooterKind, section: usize) -> HeaderFooterParams {
    HeaderFooterParams {
        edits: None,
        section_index: Some(section),
        kind,
        slot: HeaderFooterSlot::Default,
        text: None,
        align: None,
        page_numbers: None,
        clear: false,
        inherit: false,
        author: None,
        strip_signatures: false,
    }
}

/// `rich_body` saved in `dir` with a header, "Page N of M" footers and a footnote.
fn rich_doc(dir: &Path) -> PathBuf {
    let doc = dir.join("rich.docx");
    write_docx(&doc, &rich_body());
    let header = HeaderFooterParams {
        text: Some(label("머리글 Header", "Header").to_string()),
        ..header_footer(HeaderFooterKind::Header, 0)
    };
    ops::header_footer(&doc, None, header).unwrap();
    for section in 0..2 {
        let footer = HeaderFooterParams {
            page_numbers: Some(PageNumberStyle::PageOfTotal),
            ..header_footer(HeaderFooterKind::Footer, section)
        };
        ops::header_footer(&doc, None, footer).unwrap();
    }
    let note = NoteEditParams {
        edits: None,
        action: "add".to_string(),
        kind: bitefoundry_docx::NoteKind::Footnote,
        target: Some("/body/p[1]".to_string()),
        at_char: None,
        id: None,
        text: Some(label("각주 Footnote", "Footnote").to_string()),
        author: None,
        strip_signatures: false,
    };
    ops::notes_edit(&doc, None, note).unwrap();
    doc
}

#[test]
fn a_rich_document_exports_its_pages_fonts_links_and_images() {
    let dir = tempfile::tempdir().unwrap();
    let doc = rich_doc(dir.path());
    let pdf_path = dir.path().join("rich.pdf");

    // Text, tables and links: one A4 and one Letter page, a small subset font, both links.
    let pdf = export(&doc, &pdf_path);
    let text = String::from_utf8_lossy(&pdf);
    assert_eq!(pages(&pdf), 2);
    assert_eq!(count(&pdf, "/MediaBox[0 0 595.3 841.9]"), 1, "A4 page");
    assert_eq!(count(&pdf, "/MediaBox[0 0 612 792]"), 1, "Letter page");
    assert!(text.contains("/ToUnicode"), "text is not searchable");
    assert!(pdf.len() < 500_000, "font not subsetted: {}", pdf.len());
    assert!(text.contains("https://example.com/terms"));
    assert!(text.contains("/XYZ"), "no link to the bookmark");
    assert_eq!(count(&pdf, "/Subtype/Link"), 2);
    assert_eq!(count(&pdf, "/Subtype/Image"), 0);
    // The header, the footnote and its rule and "Page 1 of 2" are painted on the first page.
    let contents = page_contents(&pdf);
    assert!(painted_paths(&contents) > 0, "{contents}");

    // A PNG and a BMP are embedded; the export replaces the PDF and leaves nothing beside it.
    let pixels = image::RgbaImage::from_pixel(8, 6, image::Rgba([0x1F, 0x4E, 0x79, 0x80]));
    for name in ["dot.png", "dot.bmp"] {
        let picture = dir.path().join(name);
        pixels.save(&picture).unwrap();
        let params = InsertImageParams {
            after: Some("/body/p[1]".to_string()),
            width_mm: Some(20.0),
            ..InsertImageParams::default()
        };
        ops::insert_image(&doc, &picture, None, params).unwrap();
    }
    let with_images = export(&doc, &pdf_path);
    assert_ne!(with_images, pdf);
    assert!(count(&with_images, "/Subtype/Image") >= 2);
    let left: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_table_prints_only_the_borders_and_shading_the_document_gives_it() {
    let dir = tempfile::tempdir().unwrap();
    let section = format!("{LETTER}{MARGINS}</w:sectPr>");
    let (plain, styled) = (
        dir.path().join("plain.docx"),
        dir.path().join("styled.docx"),
    );
    write_docx(&plain, &[table("", ""), section.clone()].concat());
    write_docx(
        &styled,
        &[table(r#"<w:tblStyle w:val="Grid"/>"#, ""), section].concat(),
    );

    // An unstyled table without borders is text alone: no grid, no header tint.
    let contents = page_contents(&export(&plain, &dir.path().join("plain.pdf")));
    assert!(contents.contains("TJ"), "{contents}");
    assert_eq!(painted_paths(&contents), 0, "{contents}");
    // The same table with a style: four shaded cells and their borders.
    let contents = page_contents(&export(&styled, &dir.path().join("styled.pdf")));
    assert!(painted_paths(&contents) >= 4 + 4, "{contents}");
}

#[test]
fn a_signed_document_exports_and_stays_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let doc = dir.path().join("signed.docx");
    if host_has_hangul_font() {
        fs::copy(SIGNED, &doc).unwrap();
    } else {
        let body = format!(
            "{}{LETTER}{MARGINS}</w:sectPr>",
            para("Signed contract text")
        );
        write_docx_parts(&doc, &body, &[("_xmlsignatures/origin.sigs", "")]);
    }
    let before = fs::read(&doc).unwrap();
    assert!(ops::outline(&doc).unwrap().digitally_signed);
    export(&doc, &dir.path().join("signed.pdf"));
    assert_eq!(fs::read(&doc).unwrap(), before);
}

#[test]
fn an_export_never_overwrites_its_source_and_a_failed_one_keeps_the_earlier_pdf() {
    let dir = tempfile::tempdir().unwrap();
    let doc = rich_doc(dir.path());
    let before = fs::read(&doc).unwrap();

    // The source under its own name, and under another spelling of it.
    let respelled = dir.path().join(".").join("rich.docx");
    for output in [&doc, &respelled] {
        let refused = ops::export_pdf(&doc, output).unwrap_err();
        assert!(refused.to_string().contains("refusing"), "{refused}");
        assert_eq!(fs::read(&doc).unwrap(), before);
    }

    // An export that fails leaves the PDF written before it.
    let pdf_path = dir.path().join("out.pdf");
    let earlier = export(&doc, &pdf_path);
    let broken = dir.path().join("broken.docx");
    fs::write(&broken, b"not a document").unwrap();
    assert!(ops::export_pdf(&broken, &pdf_path).is_err());
    assert!(ops::export_pdf(&dir.path().join("missing.docx"), &pdf_path).is_err());
    assert_eq!(fs::read(&pdf_path).unwrap(), earlier);
}
