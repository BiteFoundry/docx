//! v0.11.2 F2.3b: the tables of a header or footer, in the order the story has them with its
//! paragraphs, their page fields expanded, painted on the PNG and in the PDF by the painters of a
//! body table, and counted in the room each page keeps for its header and footer.

use std::{fs, path::Path, process::Command};

use bitefoundry_docx::{DocxDocument, HeaderFooterSlot, OpcConfig};
use cosmic_text::FontSystem;
use docx_cli::canvas::layout::{runs_text, CanvasDoc, MarkupView};
use docx_cli::canvas::paginate::{
    paginate, PageHeaderFooter, PageLayout, PageSheet, PaginatedTable, StoryBlock,
};
use docx_cli::canvas::table::TableBlock;
use docx_cli::ops;

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const NS: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const CT: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
/// A4 with one inch margins: 794 x 1123 px, of which 602 x 931 px from (96, 96) hold the body.
const A4: &str = r#"<w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>"#;
const BODY: (i32, i32, i32, i32) = (96, 96, 602, 931);
const WHITE: [u8; 4] = [255, 255, 255, 255];
const RED: [u8; 4] = [255, 0, 0, 255];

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

/// A document whose body is `body` (its last `<w:sectPr>` included), with the header parts
/// `headers` of `word/`, each related to the main part as `rId{10 + index}`. Written as an
/// uncompressed zip.
fn package(body: &str, headers: &[String]) -> Vec<u8> {
    let (mut overrides, mut rels) = (String::new(), String::new());
    for i in 0..headers.len() {
        let (name, id) = (format!("header{}.xml", i + 1), i + 10);
        overrides +=
            &format!(r#"<Override PartName="/word/{name}" ContentType="{CT}.header+xml"/>"#);
        rels += &format!(r#"<Relationship Id="rId{id}" Type="{REL}/header" Target="{name}"/>"#);
    }
    let types = format!(
        r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="{CT}.document.main+xml"/>{overrides}</Types>"#
    );
    let root = format!(
        r#"{HEAD}<Relationships xmlns="{RELS_NS}"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="word/document.xml"/></Relationships>"#
    );
    let rels = format!(r#"{HEAD}<Relationships xmlns="{RELS_NS}">{rels}</Relationships>"#);
    let main = format!("{HEAD}<w:document {NS}><w:body>{body}</w:body></w:document>");
    let mut parts: Vec<(String, Vec<u8>)> = vec![
        ("[Content_Types].xml".to_string(), types.into_bytes()),
        ("_rels/.rels".to_string(), root.into_bytes()),
        (
            "word/_rels/document.xml.rels".to_string(),
            rels.into_bytes(),
        ),
        ("word/document.xml".to_string(), main.into_bytes()),
    ];
    for (i, xml) in headers.iter().enumerate() {
        let part = format!("{HEAD}<w:hdr {NS}>{xml}</w:hdr>");
        parts.push((format!("word/header{}.xml", i + 1), part.into_bytes()));
    }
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
    zip
}

fn run(text: &str) -> String {
    format!(r#"<w:r><w:t xml:space="preserve">{text}</w:t></w:r>"#)
}

fn para(inner: &str) -> String {
    format!("<w:p>{inner}</w:p>")
}

fn field(name: &str) -> String {
    format!(r#"<w:fldSimple w:instr=" {name} "><w:r><w:t>0</w:t></w:r></w:fldSimple>"#)
}

/// A cell of `inner`, filled with the colour `fill` when it has one.
fn cell(fill: Option<&str>, inner: &str) -> String {
    let shd =
        |fill| format!(r#"<w:tcPr><w:shd w:val="clear" w:color="auto" w:fill="{fill}"/></w:tcPr>"#);
    format!("<w:tc>{}{inner}</w:tc>", fill.map(shd).unwrap_or_default())
}

/// A table as wide as the text with two equal columns, blue borders and the rows `rows`, each
/// the XML of its two cells.
fn table(rows: &[String]) -> String {
    let edge =
        |side: &str| format!(r#"<w:{side} w:val="single" w:sz="8" w:space="0" w:color="0000FF"/>"#);
    let borders: String = ["top", "left", "bottom", "right", "insideH", "insideV"]
        .iter()
        .map(|side| edge(side))
        .collect();
    let rows: String = rows
        .iter()
        .map(|row| format!("<w:tr>{row}</w:tr>"))
        .collect();
    format!(
        r#"<w:tbl><w:tblPr><w:tblW w:w="5000" w:type="pct"/><w:tblBorders>{borders}</w:tblBorders></w:tblPr><w:tblGrid><w:gridCol w:w="4513"/><w:gridCol w:w="4513"/></w:tblGrid>{rows}</w:tbl>"#
    )
}

/// References to the headers `rId{id}` of a section, as `(slot, id)`.
fn refs(all: &[(&str, usize)]) -> String {
    let one = |(slot, id): &(&str, usize)| {
        format!(r#"<w:headerReference w:type="{slot}" r:id="rId{id}"/>"#)
    };
    all.iter().map(one).collect()
}

fn paged(docx: &DocxDocument) -> PageLayout {
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), docx, 600.0);
    paginate(&mut doc.fonts, &doc.blocks, docx, MarkupView::NoMarkup)
}

fn open(package: &[u8]) -> DocxDocument {
    DocxDocument::from_bytes(package.to_vec(), OpcConfig::default()).unwrap()
}

/// The tables of `story`, each with its top below the top of the story.
fn tables(story: &PageHeaderFooter) -> Vec<(i32, &PaginatedTable, &TableBlock)> {
    let mut out = Vec::new();
    for block in &story.blocks {
        if let StoryBlock::Table {
            y_offset_px,
            shaped,
            source,
        } = block
        {
            out.push((*y_offset_px, shaped, source));
        }
    }
    out
}

/// The text of the cell paragraphs of `t`, row by row.
fn cell_texts(t: &TableBlock) -> Vec<String> {
    let cells = t.rows.iter().flat_map(|row| &row.cells);
    let paras = cells.flat_map(|cell| &cell.paras);
    paras.map(|p| runs_text(&p.runs)).collect()
}

/// Top of the first body slice of `page` and bottom of its last.
fn body_span(page: &PageSheet) -> (i32, i32) {
    let tops = page.slices.iter().map(|s| s.y_px);
    let bottoms = page.slices.iter().map(|s| s.y_px + s.h_px);
    (tops.min().unwrap(), bottoms.max().unwrap())
}

/// The text of each page of `pdf` as `pdftotext` reads it; `None` where it is not installed.
fn pdf_pages(pdf: &Path) -> Option<Vec<String>> {
    let mut read = Command::new("pdftotext");
    let out = read
        .args(["-enc", "UTF-8"])
        .arg(pdf)
        .arg("-")
        .output()
        .ok()?;
    assert!(
        out.status.success(),
        "pdftotext failed on {}",
        pdf.display()
    );
    let text = String::from_utf8(out.stdout).unwrap();
    Some(text.split('\x0C').map(str::to_string).collect())
}

/// The first page of `pdf` rasterized at 96 DPI by `pdftoppm`; `None` where it is not installed.
fn pdf_first_page_rgba(pdf: &Path, prefix: &Path) -> Option<image::RgbaImage> {
    let out = Command::new("pdftoppm")
        .args(["-png", "-r", "96", "-f", "1", "-l", "1", "-singlefile"])
        .arg(pdf)
        .arg(prefix)
        .output()
        .ok()?;
    assert!(out.status.success(), "pdftoppm failed on {}", pdf.display());
    let png = prefix.with_extension("png");
    Some(image::open(png).unwrap().to_rgba8())
}

fn count_rgb_near(
    img: &image::RgbaImage,
    rect: (i32, i32, i32, i32),
    target: [u8; 3],
    tol: u8,
) -> usize {
    let (w, h) = (img.width() as i32, img.height() as i32);
    let x0 = rect.0.clamp(0, w);
    let y0 = rect.1.clamp(0, h);
    let x1 = (rect.0 + rect.2).clamp(0, w);
    let y1 = (rect.1 + rect.3).clamp(0, h);
    let mut count = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            let [r, g, b, _] = img.get_pixel(x as u32, y as u32).0;
            if r.abs_diff(target[0]) <= tol
                && g.abs_diff(target[1]) <= tol
                && b.abs_diff(target[2]) <= tol
            {
                count += 1;
            }
        }
    }
    count
}

#[test]
fn the_letterhead_table_of_fixture_02_holds_its_logo_and_prints_its_text() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fidelity/fixture_02_letterhead_table_cjk_emoji.docx");
    let docx = ops::open(&path).unwrap();
    let layout = paged(&docx);
    let header = layout.pages[0].header.as_ref().unwrap();
    assert!(matches!(header.blocks[0], StoryBlock::Table { .. }));
    let (top, shaped, source) = tables(header)[0];
    assert_eq!((top, shaped.cells[0].len()), (0, 2));
    // The left cell holds the header part's own rId1, media/logo.png, not the body's mark.
    let logo = &source.rows[0].cells[0].paras[0].images[0];
    assert_eq!(logo.name.as_deref(), Some("Foundry logo"));
    let bytes = docx.read_part_bytes("word/media/logo.png").unwrap();
    assert_eq!(logo.source.as_ref().unwrap().0.as_slice(), &bytes[..]);
    assert!(logo.pixels.is_some());
    assert_eq!(cell_texts(source), ["", "Foundry Instruments"]);
    // The body starts below the table.
    assert!(header.rect_px.3 >= shaped.total_h_px);
    assert!(layout.pages[0].content_rect_px.1 >= header.rect_px.1 + header.rect_px.3);

    const LOGO_BLUE: [u8; 3] = [36, 88, 112];
    const MARK_ORANGE: [u8; 3] = [184, 74, 36];

    let dir = tempfile::tempdir().unwrap();
    let pages_dir = dir.path().join("pages");
    let rendered = ops::render_pages(&path, &pages_dir, None, MarkupView::NoMarkup);
    assert_eq!(rendered.unwrap().pages.len(), layout.pages.len());

    // Native PNG: header left cell paints blue logo (no orange); body paints orange mark.
    let png = image::open(pages_dir.join("page-001.png"))
        .unwrap()
        .to_rgba8();
    let header_left_cell = (
        header.rect_px.0,
        header.rect_px.1 + top,
        shaped.edge(1),
        shaped.total_h_px,
    );
    let body_top = layout.pages[0].content_rect_px.1;
    let body_band = (
        0,
        body_top,
        png.width() as i32,
        png.height() as i32 - body_top,
    );
    let png_logo_px = count_rgb_near(&png, header_left_cell, LOGO_BLUE, 16);
    let png_header_orange_px = count_rgb_near(&png, header_left_cell, MARK_ORANGE, 16);
    let png_body_mark_px = count_rgb_near(&png, body_band, MARK_ORANGE, 16);
    assert!(
        png_logo_px >= 200,
        "expected blue header logo pixels in native PNG header cell, got {png_logo_px}"
    );
    assert_eq!(
        png_header_orange_px, 0,
        "header cell must not render body rId1 orange mark"
    );
    assert!(
        png_body_mark_px >= 200,
        "expected orange body mark pixels in native PNG body, got {png_body_mark_px}"
    );

    let pdf = dir.path().join("letterhead.pdf");
    ops::export_pdf(&path, &pdf).unwrap();
    if let Some(pages) = pdf_pages(&pdf) {
        for text in ["Foundry Instruments", "NEIGHBOR_CELL_OK", "검토 완료"] {
            assert!(pages[0].contains(text), "{text:?} is not in {:?}", pages[0]);
        }
    }
    if let Some(pdf_png) = pdf_first_page_rgba(&pdf, &dir.path().join("pdf-page")) {
        let (pw, ph) = (pdf_png.width() as i32, pdf_png.height() as i32);
        let split_y = body_top * ph / layout.pages[0].height_px.max(1);
        let pdf_header_band = (0, 0, pw, split_y);
        let pdf_body_band = (0, split_y, pw, ph - split_y);
        let pdf_logo_px = count_rgb_near(&pdf_png, pdf_header_band, LOGO_BLUE, 20);
        let pdf_header_orange_px = count_rgb_near(&pdf_png, pdf_header_band, MARK_ORANGE, 20);
        let pdf_body_mark_px = count_rgb_near(&pdf_png, pdf_body_band, MARK_ORANGE, 20);
        assert!(
            pdf_logo_px >= 200,
            "expected blue header logo pixels in rasterized PDF header, got {pdf_logo_px}"
        );
        assert_eq!(
            pdf_header_orange_px, 0,
            "rasterized PDF header must not render body rId1 orange mark"
        );
        assert!(
            pdf_body_mark_px >= 200,
            "expected orange body mark pixels in rasterized PDF body, got {pdf_body_mark_px}"
        );
    }
}

/// A header table whose first row counts the pages and whose second row is filled: black under
/// a paragraph that is itself shaded black, and red.
fn counted() -> Vec<u8> {
    let count = [run("Page "), field("PAGE"), run(" of "), field("NUMPAGES")].concat();
    let dark = format!(
        r#"<w:p><w:pPr><w:shd w:val="clear" w:color="auto" w:fill="000000"/></w:pPr>{}</w:p>"#,
        run("dark")
    );
    let rows = [
        cell(None, &para(&count)) + &cell(None, &para("")),
        cell(Some("000000"), &dark) + &cell(Some("FF0000"), &para("")),
    ];
    let header = table(&rows) + &para("");
    let body = format!(
        "{}<w:p><w:pPr><w:pageBreakBefore/></w:pPr>{}</w:p><w:sectPr>{}{A4}</w:sectPr>",
        para(&run("Body one")),
        run("Body two"),
        refs(&[("default", 10)])
    );
    package(&body, &[header])
}

#[test]
fn a_header_table_counts_the_pages_and_keeps_its_fill_and_its_ink_to_itself() {
    let dir = tempfile::tempdir().unwrap();
    let doc = dir.path().join("counted.docx");
    fs::write(&doc, counted()).unwrap();
    let layout = paged(&open(&counted()));
    assert_eq!(layout.pages.len(), 2);
    let out = dir.path().join("pages");
    ops::render_pages(&doc, &out, None, MarkupView::NoMarkup).unwrap();
    for (nth, page) in layout.pages.iter().enumerate() {
        let header = page.header.as_ref().unwrap();
        let (top, shaped, source) = tables(header)[0];
        let count = format!("Page {} of 2", nth + 1);
        assert_eq!(cell_texts(source), [count.as_str(), "", "dark", ""]);

        let shot = image::open(out.join(format!("page-{:03}.png", nth + 1))).unwrap();
        let shot = shot.to_rgba8();
        let pixel = |x: i32, y: i32| shot.get_pixel(x as u32, y as u32).0;
        let (x, y) = (header.rect_px.0, header.rect_px.1 + top);
        // Near the bottom right corner of a cell, clear of its text and its borders.
        let corner = |row: usize, col: usize| {
            let bottom = y + shaped.row_ys[row] + shaped.row_hs[row];
            pixel(x + shaped.edge(col + 1) - 4, bottom - 3)
        };
        assert_eq!(corner(1, 1), RED);
        assert_eq!(corner(1, 0), [0, 0, 0, 255]);
        // A printed page gives the first row no fill of its own.
        assert_eq!((corner(0, 0), corner(0, 1)), (WHITE, WHITE));
        // The borders the story gives the table: around it and between its cells.
        let blue = |[r, g, b, _]: [u8; 4]| b > 200 && r < 80 && g < 80;
        let middle = y + shaped.row_ys[1] + shaped.row_hs[1] / 2;
        assert!(blue(pixel(x, middle)), "{:?}", pixel(x, middle));
        let inner = x + shaped.edge(1);
        assert!(blue(pixel(inner, y + 3)), "{:?}", pixel(inner, y + 3));
        // The light ink of the text on the black paragraph stays in its cell: the body is dark.
        let slice = &page.slices[0];
        let (xs, ys) = (
            slice.x_px..slice.x_px + 60,
            slice.y_px..slice.y_px + slice.h_px,
        );
        let dark = |(x, y): (i32, i32)| pixel(x, y)[..3].iter().all(|c| *c < 96);
        let inked = xs
            .flat_map(|x| ys.clone().map(move |y| (x, y)))
            .filter(|at| dark(*at));
        assert!(inked.count() > 20, "page {}", nth + 1);
        assert!(slice.y_px >= header.rect_px.1 + header.rect_px.3);
    }

    let pdf = dir.path().join("counted.pdf");
    ops::export_pdf(&doc, &pdf).unwrap();
    if let Some(pages) = pdf_pages(&pdf) {
        assert!(
            pages[0].contains("Page 1 of 2") && pages[0].contains("Body one"),
            "{pages:?}"
        );
        assert!(
            pages[1].contains("Page 2 of 2") && pages[1].contains("Body two"),
            "{pages:?}"
        );
    }
}

#[test]
fn a_tall_first_page_letterhead_table_takes_room_on_its_own_page_alone() {
    let row = |i: usize| cell(None, &para(&run(&format!("row {i}")))) + &cell(None, &para(""));
    let rows: Vec<String> = (0..8).map(row).collect();
    let headers = [table(&rows) + &para(""), para(&run("short"))];
    let lines: String = (0..120).map(|i| para(&run(&format!("line {i}")))).collect();
    let slots = refs(&[("first", 10), ("default", 11)]);
    let body = format!("{lines}<w:sectPr>{slots}<w:titlePg/>{A4}</w:sectPr>");
    let layout = paged(&open(&package(&body, &headers)));
    assert!(layout.pages.len() >= 3);

    let page = &layout.pages[0];
    let header = page.header.as_ref().unwrap();
    assert_eq!(header.slot, HeaderFooterSlot::First);
    let (_, shaped, _) = tables(header)[0];
    assert_eq!(shaped.row_hs.len(), 8);
    // The table and the paragraph after it are the header: the body starts right below them.
    let after = header.paragraphs().next().unwrap();
    assert_eq!(after.y_offset_px, shaped.total_h_px);
    assert_eq!(header.rect_px.3, shaped.total_h_px + after.height_px);
    let top = header.rect_px.1 + header.rect_px.3;
    assert!(top > 96 + 60, "{top}");
    assert_eq!(page.content_rect_px, (96, top, 602, 1123 - top - 96));
    let (from, to) = body_span(page);
    assert_eq!(from, top);
    assert!(to <= 1027, "{to}");
    // The pages after it show the short header and have the whole body box again.
    for page in &layout.pages[1..3] {
        let header = page.header.as_ref().unwrap();
        assert_eq!(header.slot, HeaderFooterSlot::Default);
        assert!(tables(header).is_empty());
        assert_eq!(page.content_rect_px, BODY);
        assert_eq!(body_span(page).0, 96);
    }
    // A line each: the first page holds fewer of them, the second is full.
    let lines: Vec<usize> = layout.pages[..2].iter().map(|p| p.slices.len()).collect();
    assert!(lines[0] + 3 < lines[1], "{lines:?}");
    assert!((1027 - 40..=1027).contains(&body_span(&layout.pages[1]).1));
}

#[test]
fn paragraphs_and_a_table_of_a_header_keep_the_order_of_the_story() {
    let row = cell(None, &para(&run("BETA"))) + &cell(None, &para(&run("GAMMA")));
    let header = [para(&run("ALPHA")), table(&[row]), para(&run("OMEGA"))].concat();
    let body = format!(
        "{}<w:sectPr>{}{A4}</w:sectPr>",
        para(&run("BODY")),
        refs(&[("default", 10)])
    );
    let bytes = package(&body, &[header]);
    let layout = paged(&open(&bytes));
    let page = &layout.pages[0];
    let header = page.header.as_ref().unwrap();
    // What each block shows, its top and its height.
    let seen: Vec<(String, i32, i32)> = header
        .blocks
        .iter()
        .map(|block| match block {
            StoryBlock::Paragraph(p) => (runs_text(&p.runs), p.y_offset_px, p.height_px),
            StoryBlock::Table {
                y_offset_px,
                shaped,
                source,
            } => (
                cell_texts(source).join("+"),
                *y_offset_px,
                shaped.total_h_px,
            ),
        })
        .collect();
    let texts: Vec<&str> = seen.iter().map(|s| s.0.as_str()).collect();
    assert_eq!(texts, ["ALPHA", "BETA+GAMMA", "OMEGA"]);
    // Each starts where the one above it ends, and the body below them all.
    assert_eq!(seen[0].1, 0);
    for pair in seen.windows(2) {
        assert!(pair[0].2 > 0);
        assert_eq!(pair[1].1, pair[0].1 + pair[0].2, "{seen:?}");
    }
    assert_eq!(header.rect_px.3, seen[2].1 + seen[2].2);
    assert_eq!(body_span(page).0, header.rect_px.1 + header.rect_px.3);

    let dir = tempfile::tempdir().unwrap();
    let doc = dir.path().join("mixed.docx");
    fs::write(&doc, &bytes).unwrap();
    // On the PNG, between the rows of ink of the two paragraphs there is the table.
    let out = dir.path().join("pages");
    ops::render_pages(&doc, &out, None, MarkupView::NoMarkup).unwrap();
    let shot = image::open(out.join("page-001.png")).unwrap().to_rgba8();
    let (x, y) = (header.rect_px.0, header.rect_px.1);
    let inked = |top: i32, h: i32| {
        let at = (x..x + 200).flat_map(|px| (top..top + h).map(move |py| (px, py)));
        at.filter(|&(px, py)| shot.get_pixel(px as u32, py as u32).0 != WHITE)
            .count()
    };
    for (text, top, h) in &seen {
        assert!(inked(y + top, *h) > 20, "{text} is not painted");
    }
    let pdf = dir.path().join("mixed.pdf");
    ops::export_pdf(&doc, &pdf).unwrap();
    if let Some(pages) = pdf_pages(&pdf) {
        let at = |text: &str| {
            pages[0]
                .find(text)
                .unwrap_or_else(|| panic!("{text}: {pages:?}"))
        };
        let order = ["ALPHA", "BETA", "OMEGA", "BODY"].map(at);
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?}");
    }
}
