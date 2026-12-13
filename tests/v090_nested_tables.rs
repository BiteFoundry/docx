//! v0.9.0 nested tables: a table inside a table cell is laid out between the cell's paragraphs
//! and drawn in the continuous canvas, the paged canvas, the PNG and the PDF; it survives undo
//! and a save, and a row that splits between pages never cuts through one of its lines.

use std::{fs, path::Path};

use bitefoundry_docx::{DocxDocument, OpcConfig};
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use cosmic_text::{FontSystem, SwashCache};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use docx_cli::canvas::layout::{CanvasDoc, Focus, MarkupView};
use docx_cli::canvas::paginate::{paginate, PageLayout, PageSliceKind};
use docx_cli::canvas::render::{paint_canvas, paint_page_rgba};
use docx_cli::canvas::table::{CellChild, TableBlock, CELL_PAD_X, CELL_PAD_Y};
use docx_cli::canvas::{CanvasApp, CanvasLaunch};
use docx_cli::ops;

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const CT: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
/// A4 with one inch margins: 794 x 1123 px, of which 602 x 931 px hold the body.
const A4: &str = r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/></w:sectPr>"#;
const BORDERS: &str = r#"<w:tblBorders><w:top w:val="single" w:sz="8" w:color="000000"/><w:left w:val="single" w:sz="8" w:color="000000"/><w:bottom w:val="single" w:sz="8" w:color="000000"/><w:right w:val="single" w:sz="8" w:color="000000"/></w:tblBorders>"#;
const GREEN_FILL: &str = r#"<w:shd w:val="clear" w:fill="00B050"/>"#;
const GREEN: [u8; 4] = [0x00, 0xB0, 0x50, 0xFF];
const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;

// ------------------------------------------------------------------ helpers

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

/// A document with `body`, as the bytes of an uncompressed zip.
fn docx_bytes(body: &str) -> Vec<u8> {
    let parts: [(&str, String); 4] = [
        (
            "[Content_Types].xml",
            format!(
                r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="{CT}.document.main+xml"/></Types>"#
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
            format!(r#"{HEAD}<Relationships xmlns="{RELS_NS}"></Relationships>"#),
        ),
        (
            "word/document.xml",
            format!("{HEAD}<w:document {W}><w:body>{body}{A4}</w:body></w:document>"),
        ),
    ];
    let (mut zip, mut central) = (Vec::new(), Vec::new());
    for (name, data) in &parts {
        let (data, offset) = (data.as_bytes(), zip.len() as u32);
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

fn para(text: &str) -> String {
    format!(r#"<w:p><w:r><w:t xml:space="preserve">{text}</w:t></w:r></w:p>"#)
}

/// One paragraph of `n` numbered lines, each ended by a line break.
fn lines(n: usize) -> String {
    let runs: Vec<String> = (0..n)
        .map(|i| format!("<w:r><w:t>line{i}</w:t></w:r>"))
        .collect();
    format!("<w:p>{}</w:p>", runs.join("<w:r><w:br/></w:r>"))
}

fn cell(inner: &str, props: &str) -> String {
    format!("<w:tc><w:tcPr>{props}</w:tcPr>{inner}</w:tc>")
}

/// A table of one row with the table properties `props`.
fn table(props: &str, cells: &[String]) -> String {
    let grid = r#"<w:gridCol w:w="3000"/>"#.repeat(cells.len());
    let cells = cells.concat();
    format!("<w:tbl><w:tblPr>{props}</w:tblPr><w:tblGrid>{grid}</w:tblGrid><w:tr>{cells}</w:tr></w:tbl>")
}

/// A nested table of two cells, "in-a" and "in-b", with the cell properties `cell_props`.
fn inner(table_props: &str, cell_props: &str) -> String {
    let cells = [
        cell(&para("in-a"), cell_props),
        cell(&para("in-b"), cell_props),
    ];
    table(table_props, &cells)
}

/// A cell that holds a paragraph, the table `nested` and another paragraph.
fn holder(nested: &str, props: &str) -> String {
    cell(
        &[para("above"), nested.to_string(), para("below")].concat(),
        props,
    )
}

/// A paragraph that leaves about `room` px of an A4 page below it.
fn filler(room: i32) -> String {
    let before = (931 - room - 40) * 15;
    format!(
        r#"<w:p><w:pPr><w:spacing w:before="{before}" w:after="0"/></w:pPr><w:r><w:t>top</w:t></w:r></w:p>"#
    )
}

fn open(bytes: &[u8]) -> DocxDocument {
    DocxDocument::from_bytes(bytes.to_vec(), OpcConfig::default()).unwrap()
}

fn paged(bytes: &[u8]) -> (CanvasDoc, PageLayout) {
    let docx = open(bytes);
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &docx, 600.0);
    let layout = paginate(&mut doc.fonts, &doc.blocks, &docx, MarkupView::NoMarkup);
    (doc, layout)
}

fn first_table(doc: &CanvasDoc) -> &TableBlock {
    let block = (0..doc.blocks.len()).find(|&i| doc.table(i).is_some());
    doc.table(block.unwrap()).unwrap()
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
fn export(dir: &Path, name: &str, bytes: &[u8]) -> (usize, Vec<u8>) {
    let (doc, pdf) = (dir.join(name), dir.join(name).with_extension("pdf"));
    fs::write(&doc, bytes).unwrap();
    let pages = ops::export_pdf(&doc, &pdf).unwrap().pages;
    (pages, fs::read(&pdf).unwrap())
}

/// Text-showing operators in the page contents: one per line of plain text.
fn shown_lines(contents: &str) -> usize {
    contents.matches("BT ").count()
}

fn painted_paths(contents: &str) -> usize {
    let painted = |op: &&str| matches!(*op, "S" | "f" | "f*" | "B" | "B*");
    contents.split_whitespace().filter(painted).count()
}

/// Pixels of the nested cells' fill in `rgba`, and whether text is drawn on them: a dark
/// pixel inside the box the fill covers.
fn green(rgba: &[u8], width: usize) -> (usize, bool) {
    let pixels = rgba.as_chunks::<4>().0;
    let filled: Vec<usize> = (0..pixels.len()).filter(|&i| pixels[i] == GREEN).collect();
    let (Some(first), Some(last)) = (filled.first(), filled.last()) else {
        return (0, false);
    };
    let xs = filled.iter().map(|i| i % width);
    let (left, right) = (xs.clone().min().unwrap(), xs.max().unwrap());
    let inside = (*first..*last).filter(|i| (left..=right).contains(&(i % width)));
    let dark = |i: usize| pixels[i][..3].iter().all(|&c| c < 0x60);
    (filled.len(), inside.into_iter().any(dark))
}

fn launch(dir: &Path, bytes: &[u8]) -> CanvasApp {
    let path = dir.join("doc.docx");
    fs::write(&path, bytes).unwrap();
    let launch = CanvasLaunch {
        path: Some(path.clone()),
        author: "tester".to_string(),
        caps: TerminalGraphicsCaps {
            protocol: TerminalImageProtocol::Sixel,
            cell_px: (10, 20),
            cell_px_exact: true,
        },
        pending_edits: Vec::new(),
        hangul_mode: false,
        dirty: false,
        view_state: Some(docx_cli::canvas::CanvasViewState {
            view_mode: docx_cli::canvas::ViewMode::Continuous,
            ..Default::default()
        }),
    };
    CanvasApp::new(DocxDocument::open(&path).unwrap(), launch, (110, 32))
}

fn press(app: &mut CanvasApp, code: KeyCode, mods: KeyModifiers) {
    app.handle_key(KeyEvent::new(code, mods));
}

/// Green pixels of the continuous canvas, painted without a caret.
fn canvas_green(app: &mut CanvasApp) -> (usize, bool) {
    let (vt, focus) = (app.vt, app.focus());
    let (mut swash, mut rgba) = (SwashCache::new(), Vec::new());
    paint_canvas(&mut app.doc, &mut swash, &vt, focus, false, &mut rgba);
    green(&rgba, vt.px_w as usize)
}

// ------------------------------------------------------------------ layout

#[test]
fn a_cell_stacks_paragraph_nested_table_and_paragraph_in_order_at_each_alignment() {
    let aligns = [
        "",
        r#"<w:vAlign w:val="center"/>"#,
        r#"<w:vAlign w:val="bottom"/>"#,
    ];
    for (i, align) in aligns.into_iter().enumerate() {
        // The cell beside it is taller, so the stack has room to move down.
        let cells = [holder(&inner("", ""), align), cell(&lines(12), "")];
        let (doc, layout) = paged(&docx_bytes(&table("", &cells)));
        let t = first_table(&doc);
        let held = &t.rows[0].cells[0];
        let [above, below] = &held.paras[..] else {
            panic!("{} paragraphs", held.paras.len());
        };
        let [nested] = &held.nested_tables[..] else {
            panic!("{} nested tables", held.nested_tables.len());
        };
        let want = [CellChild::Para(0), CellChild::Table(0), CellChild::Para(1)];
        assert_eq!((&held.order[..], held.stack()), (&want[..], want.to_vec()));
        assert_eq!(
            (above.text(), below.text()),
            ("above".into(), "below".into())
        );
        assert_eq!(nested.rows[0].cells[1].paras[0].text(), "in-b");

        // One below the other, the nested table as wide as the text of the cell.
        assert_eq!(above.y_top + above.height, nested.y_top, "{align}");
        assert_eq!(nested.y_top + nested.height, below.y_top, "{align}");
        let (x, width) = t.cell_span(0, 0);
        assert_eq!(nested.col_ws.iter().sum::<i32>(), width - 230 / 15);
        assert_eq!(nested.rows[0].cells[0].paras[0].x_left, x + 2 * CELL_PAD_X);
        let stack = below.y_top + below.height - above.y_top;
        assert_eq!(stack, above.height + nested.height + below.height);
        assert_eq!(CELL_PAD_Y, 0);
        let free = t.row_hs[0] - stack - 2 * CELL_PAD_Y;
        assert!(free > 20, "{free}");
        let down = above.y_top - t.y_top - CELL_PAD_Y;
        assert_eq!(down, [0, free / 2, free][i], "{align}");

        // The pages place it the same way: below the first paragraph, above the second.
        let shaped = &layout.tables[&0];
        let (top, shaped_nested) = &shaped.nested_tables[0][0][0];
        let paras = &shaped.cells[0][0];
        assert_eq!(paras[0].y_offset_px + paras[0].height_px, *top);
        assert_eq!(top + shaped_nested.total_h_px, paras[1].y_offset_px);
    }

    // Alone on its row, the cell is as tall as its three parts.
    let (doc, _) = paged(&docx_bytes(&table("", &[holder(&inner("", ""), "")])));
    let t = first_table(&doc);
    let held = &t.rows[0].cells[0];
    let (above, below) = (&held.paras[0], &held.paras[1]);
    let stack = below.y_top + below.height - above.y_top;
    assert_eq!(t.row_hs[0], stack + 2 * CELL_PAD_Y);
    assert_eq!(
        t.row_hs[0],
        held.nested_tables[0].height + above.height + below.height
    );
}

// ------------------------------------------------------------------ painters

#[test]
fn a_nested_table_is_in_the_pdf_text_with_only_the_borders_the_document_gives_it() {
    let dir = tempfile::tempdir().unwrap();
    let plain = docx_bytes(&table("", &[holder(&inner("", ""), "")]));
    let (pages, pdf) = export(dir.path(), "plain.docx", &plain);
    assert_eq!(pages, 1);
    assert!(
        find(&pdf, b"/ToUnicode").is_some(),
        "text is not searchable"
    );
    let contents = page_contents(&pdf);
    // "above", "in-a", "in-b" and "below"; no border anywhere, so nothing else is painted.
    assert_eq!(shown_lines(&contents), 4, "{contents}");
    assert_eq!(painted_paths(&contents), 0, "{contents}");

    let bordered = docx_bytes(&table("", &[holder(&inner(BORDERS, ""), "")]));
    let (_, pdf) = export(dir.path(), "bordered.docx", &bordered);
    let contents = page_contents(&pdf);
    assert_eq!(shown_lines(&contents), 4, "{contents}");
    // The outer edges of the two nested cells: top, bottom and one side each.
    assert_eq!(painted_paths(&contents), 6, "{contents}");
}

#[test]
fn nested_cells_are_painted_in_the_canvas_the_paged_canvas_and_the_png() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = docx_bytes(&table("", &[holder(&inner("", GREEN_FILL), "")]));

    let mut app = launch(dir.path(), &bytes);
    let (pixels, text) = canvas_green(&mut app);
    assert!(pixels > 500 && text, "continuous canvas: {pixels} {text}");

    let (mut doc, layout) = paged(&bytes);
    let mut swash = SwashCache::new();
    let (width, _, rgba) = paint_page_rgba(&layout, 0, &mut doc, &mut swash, None);
    let (pixels, text) = green(&rgba, width as usize);
    assert!(pixels > 500 && text, "paged canvas: {pixels} {text}");

    let out = dir.path().join("png");
    ops::render_pages(
        &dir.path().join("doc.docx"),
        &out,
        None,
        MarkupView::NoMarkup,
    )
    .unwrap();
    let image = image::open(out.join("page-001.png")).unwrap().to_rgba8();
    let (pixels, text) = green(image.as_raw(), image.width() as usize);
    assert!(pixels > 500 && text, "png: {pixels} {text}");
}

// ------------------------------------------------------------------ undo and save

#[test]
fn a_nested_table_survives_undo_of_typing_and_of_a_deleted_row_and_a_save() {
    let dir = tempfile::tempdir().unwrap();
    let nested = inner(BORDERS, GREEN_FILL);
    let bytes = docx_bytes(&table("", &[holder(&nested, ""), cell(&para("side"), "")]));
    let mut app = launch(dir.path(), &bytes);
    let before = canvas_green(&mut app);
    assert!(before.0 > 500 && before.1, "{before:?}");

    // Into the first paragraph of the cell that holds the nested table.
    let block = (0..app.doc.blocks.len()).find(|&i| app.doc.table(i).is_some());
    let at = Focus::Cell {
        block: block.unwrap(),
        row: 0,
        col: 0,
        para: 0,
    };
    let p = app.doc.para_at(at).unwrap();
    let (column, row) = app.vt.doc_to_cell(p.x_left, p.y_top + 3).unwrap();
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: NONE,
        });
    }
    assert_eq!(app.focus(), at);

    press(&mut app, KeyCode::Char('x'), NONE);
    assert!(app.dirty());
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(app.doc.para_at(at).unwrap().text(), "above");
    assert_eq!(canvas_green(&mut app), before);

    // The row is deleted, and the table with its only row; undo brings both back.
    press(&mut app, KeyCode::Char('t'), KeyModifiers::ALT);
    press(&mut app, KeyCode::Char('d'), NONE);
    assert_eq!(canvas_green(&mut app).0, 0);
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(canvas_green(&mut app), before);
    let held = &app.doc.table(block.unwrap()).unwrap().rows[0].cells[0];
    assert_eq!(held.nested_tables.len(), 1);
    assert_eq!(held.stack()[1], CellChild::Table(0));

    // A save of the edited cell writes the nested table as it was, byte for byte.
    press(&mut app, KeyCode::Char('y'), NONE);
    press(&mut app, KeyCode::Char('s'), CTRL);
    assert_eq!(app.status, "Saved");
    let saved = DocxDocument::open(dir.path().join("doc.docx")).unwrap();
    let xml = String::from_utf8(saved.read_part_bytes("word/document.xml").unwrap()).unwrap();
    assert!(xml.contains("above"), "{xml}");
    assert!(xml.contains('y') && xml.contains(&nested), "{xml}");
    assert_eq!(canvas_green(&mut app), before);
}

// ------------------------------------------------------------------ rows across pages

#[test]
fn a_row_never_splits_through_a_nested_line_and_each_line_is_in_the_pdf_once() {
    let dir = tempfile::tempdir().unwrap();
    let nested = table(BORDERS, &[cell(&lines(12), "")]);
    let cells = [
        cell(&[nested, para("below")].concat(), ""),
        cell(&para("side"), ""),
    ];
    let bytes = docx_bytes(&(filler(160) + &table("", &cells)));
    let (_, layout) = paged(&bytes);
    assert_eq!(layout.pages.len(), 2);
    let t = &layout.tables[&1];
    let parts: Vec<(usize, i32, i32)> = (layout.pages.iter().enumerate())
        .flat_map(|(i, page)| page.slices.iter().map(move |s| (i, s)))
        .filter_map(|(i, s)| match &s.kind {
            PageSliceKind::Table { rows, .. } => Some((i, rows)),
            PageSliceKind::Paragraph { .. } => None,
        })
        .flat_map(|(i, rows)| rows.iter().map(move |r| (i, r.clip_y_start, r.clip_y_end)))
        .collect();
    let [(0, 0, cut), (1, from, end)] = parts[..] else {
        panic!("{parts:?}");
    };
    assert_eq!((from, end), (cut, t.row_hs[0]));
    // Every line of the nested cell is whole in one of the two parts, some in each.
    let (top, shaped) = &t.nested_tables[0][0][0];
    assert_eq!(*top, 0);
    let below_para = &t.cells[0][0][0];
    assert_eq!(below_para.y_offset_px, shaped.total_h_px);
    assert_eq!(end, shaped.total_h_px + below_para.height_px);
    let boxes: Vec<(i32, i32)> = shaped.cells[0][0][0].lines(-top).collect();
    assert_eq!(boxes.len(), 12);
    let above = boxes.iter().filter(|b| b.1 <= cut).count();
    let below = boxes.iter().filter(|b| b.0 >= cut).count();
    assert!(
        above >= 1 && below >= 1 && above + below == 12,
        "{above} {below} {cut}"
    );

    // "top", "side", "below" and the twelve nested lines, none of them twice.
    let (pages, pdf) = export(dir.path(), "split.docx", &bytes);
    assert_eq!(pages, 2);
    assert_eq!(shown_lines(&page_contents(&pdf)), 15);
}
