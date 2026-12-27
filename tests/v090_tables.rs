//! v0.9.0 tables: a table as wide as its file says, rows that split between lines at a page end,
//! cantSplit, split rows whose text is in the PDF once, and set-widths / row-props the same over
//! CLI, MCP, HTTP and batch.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command as Process, Output},
};

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
    Router,
};
use bitefoundry_docx::{DocxDocument, OpcConfig, TableWidth};
use bitefoundry_mcp::handle_json_line;
use bitefoundry_serve::{harden_router, HardenedServeConfig, ServeOptions};
use cosmic_text::FontSystem;
use docx_cli::canvas::layout::{CanvasDoc, MarkupView};
use docx_cli::canvas::paginate::{paginate, PageLayout, PageSheet, PageSliceKind, TableRowSlice};
use docx_cli::{
    mcp::{self, DocxMcp},
    ops::{self, PathScope},
    serve,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

#[path = "support/mcp.rs"]
mod mcp_support;
use mcp_support::mcp_request;

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;
const R: &str = r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const CT: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
/// A4 with one inch margins: 794 x 1123 px, of which 602 x 931 px hold the body.
const A4: &str = r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/></w:sectPr>"#;
const BORDERS: &str = r#"<w:tblBorders><w:top w:val="single" w:sz="8" w:color="000000"/><w:left w:val="single" w:sz="8" w:color="000000"/><w:bottom w:val="single" w:sz="8" w:color="000000"/><w:right w:val="single" w:sz="8" w:color="000000"/></w:tblBorders>"#;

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

/// A document with `body` and the footnotes `notes`, as the bytes of an uncompressed zip.
fn docx_bytes(body: &str, notes: &[&str]) -> Vec<u8> {
    let (mut overrides, mut rels, mut footnotes) = (String::new(), String::new(), String::new());
    if !notes.is_empty() {
        overrides = format!(
            r#"<Override PartName="/word/footnotes.xml" ContentType="{CT}.footnotes+xml"/>"#
        );
        rels =
            format!(r#"<Relationship Id="rId1" Type="{REL}/footnotes" Target="footnotes.xml"/>"#);
        for (kind, id) in [("separator", -1), ("continuationSeparator", 0)] {
            footnotes += &format!(
                r#"<w:footnote w:type="{kind}" w:id="{id}"><w:p><w:r><w:{kind}/></w:r></w:p></w:footnote>"#
            );
        }
        for (i, text) in notes.iter().enumerate() {
            footnotes += &format!(
                r#"<w:footnote w:id="{}"><w:p><w:r><w:footnoteRef/></w:r><w:r><w:t xml:space="preserve"> {text}</w:t></w:r></w:p></w:footnote>"#,
                i + 1
            );
        }
    }
    let mut parts: Vec<(&str, String)> = vec![
        (
            "[Content_Types].xml",
            format!(
                r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="{CT}.document.main+xml"/>{overrides}</Types>"#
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
            format!(r#"{HEAD}<Relationships xmlns="{RELS_NS}">{rels}</Relationships>"#),
        ),
        (
            "word/document.xml",
            format!("{HEAD}<w:document {W} {R}><w:body>{body}{A4}</w:body></w:document>"),
        ),
    ];
    if !notes.is_empty() {
        parts.push((
            "word/footnotes.xml",
            format!("{HEAD}<w:footnotes {W}>{footnotes}</w:footnotes>"),
        ));
    }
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

/// One paragraph of several lines, each ended by a line break, at `half_pt` half-points.
fn lines(texts: &[String], half_pt: u32) -> String {
    let runs: Vec<String> = texts
        .iter()
        .map(|t| format!(r#"<w:r><w:rPr><w:sz w:val="{half_pt}"/></w:rPr><w:t>{t}</w:t></w:r>"#))
        .collect();
    let breaks = format!(r#"<w:r><w:rPr><w:sz w:val="{half_pt}"/></w:rPr><w:br/></w:r>"#);
    format!("<w:p>{}</w:p>", runs.join(&breaks))
}

fn cell(inner: &str, props: &str) -> String {
    format!("<w:tc><w:tcPr>{props}</w:tcPr>{inner}</w:tc>")
}

fn row(props: &str, cells: &[String]) -> String {
    format!("<w:tr><w:trPr>{props}</w:trPr>{}</w:tr>", cells.concat())
}

/// A table with `cols` equal columns and the table properties `props`.
fn table(props: &str, cols: usize, rows: &str) -> String {
    let grid = r#"<w:gridCol w:w="3000"/>"#.repeat(cols);
    format!("<w:tbl><w:tblPr>{props}</w:tblPr><w:tblGrid>{grid}</w:tblGrid>{rows}</w:tbl>")
}

fn paged(bytes: &[u8], text_w: f32) -> (CanvasDoc, PageLayout) {
    let docx = DocxDocument::from_bytes(bytes.to_vec(), OpcConfig::default()).unwrap();
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &docx, text_w);
    let layout = paginate(&mut doc.fonts, &doc.blocks, &docx, MarkupView::NoMarkup);
    (doc, layout)
}

fn table_rows(page: &PageSheet) -> &[TableRowSlice] {
    let found = page.slices.iter().find_map(|s| match &s.kind {
        PageSliceKind::Table { rows, .. } => Some(rows.as_slice()),
        PageSliceKind::Paragraph { .. } => None,
    });
    found.unwrap_or_default()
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
/// Every x of the paths drawn in `contents`, in points.
fn path_xs(contents: &str) -> Vec<f32> {
    let tokens: Vec<&str> = contents.split_whitespace().collect();
    let at = |i: usize| matches!(tokens[i], "m" | "l") && i >= 2;
    let xs = (0..tokens.len()).filter(|&i| at(i));
    xs.filter_map(|i| tokens[i - 2].parse().ok()).collect()
}

fn export(doc: &Path) -> String {
    let pdf = doc.with_extension("pdf");
    ops::export_pdf(doc, &pdf).unwrap();
    page_contents(&fs::read(&pdf).unwrap())
}

fn docx(args: &[&str]) -> Output {
    Process::new(env!("CARGO_BIN_EXE_docx"))
        .args(args)
        .output()
        .unwrap()
}

fn ok(args: &[&str]) -> String {
    let out = docx(args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// The error a failing command prints.
fn err(args: &[&str]) -> String {
    let out = docx(args);
    assert!(!out.status.success(), "{args:?} succeeded");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn s(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// A new document with a 2 x 2 table that `docx table insert` made.
fn sample(dir: &Path, name: &str) -> PathBuf {
    let doc = dir.join(name);
    ok(&["new", s(&doc), "--no-open"]);
    ok(&["table", s(&doc), "insert", "--rows", "2", "--cols", "2"]);
    doc
}

/// Width, column widths and the `(cantSplit, tblHeader)` of each row of the first table.
type TableProps = (Option<TableWidth>, Vec<u32>, Vec<(bool, bool)>);

fn table_props(doc: &Path) -> TableProps {
    let docx = ops::open(doc).unwrap();
    let table = docx.blocks().iter().find_map(|b| match b {
        bitefoundry_docx::BodyBlock::Table(t) => Some(t),
        bitefoundry_docx::BodyBlock::Paragraph(_) => None,
    });
    let t = table.unwrap();
    let rows = t.rows.iter().map(|r| (r.cant_split, r.tbl_header));
    (t.width, t.grid_cols_dxa.clone(), rows.collect())
}

async fn mcp_call(handler: &DocxMcp, name: &str, args: Value) -> Value {
    let line = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": mcp_request(name, args)
    })
    .to_string();
    let reply = handle_json_line(&line, &mcp::config(false), handler)
        .await
        .unwrap();
    serde_json::from_str(&reply).unwrap()
}

fn tool_failed(reply: &Value) -> bool {
    reply["error"].is_object() || reply["result"]["isError"] == true
}

async fn post(app: &Router, token: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::HOST, "127.0.0.1:8788")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

fn hardened(root: &Path) -> (Router, String) {
    let (_addr, config) = HardenedServeConfig::from_options(&ServeOptions::loopback(8788)).unwrap();
    let token = config.auth.auth.token().unwrap().to_string();
    let scope = PathScope::new(Some(root)).unwrap();
    (
        harden_router(serve::build_router(scope, false), &config),
        token,
    )
}

// ------------------------------------------------------------------ width

#[test]
fn a_table_is_as_wide_as_its_file_says_in_the_paged_view_the_png_and_the_pdf() {
    let dir = tempfile::tempdir().unwrap();
    let red = r#"<w:shd w:val="clear" w:fill="FF0000"/>"#;
    // 100 mm is 5669 twentieths of a point, 378 px; half of the 602 px text width is 301 px.
    let widths = [
        (r#"<w:tblW w:w="5669" w:type="dxa"/>"#, 378),
        (r#"<w:tblW w:w="2500" w:type="pct"/>"#, 301),
        (r#"<w:tblW w:w="0" w:type="auto"/>"#, 602),
        ("", 602),
    ];
    for (i, (width, px)) in widths.into_iter().enumerate() {
        let cells = [cell(&para("a"), red), cell(&para("b"), red)];
        let body = table(&format!("{width}{BORDERS}"), 2, &row("", &cells));
        let bytes = docx_bytes(&body, &[]);

        let (_, layout) = paged(&bytes, 600.0);
        let t = &layout.tables[&0];
        assert_eq!(t.col_xs[1] + t.col_ws[1], px, "{width}");
        assert_eq!(layout.pages[0].slices[0].x_px, 96);

        let doc = dir.path().join(format!("w{i}.docx"));
        fs::write(&doc, bytes).unwrap();
        let xs = path_xs(&export(&doc));
        let (left, right) = xs
            .iter()
            .fold((f32::MAX, 0f32), |(a, b), &x| (a.min(x), b.max(x)));
        assert_eq!((left, right), (72.0, (96 + px) as f32 * 0.75), "{width}");

        let out = dir.path().join(format!("png{i}"));
        ops::render_pages(&doc, &out, None, MarkupView::NoMarkup).unwrap();
        let image = image::open(out.join("page-001.png")).unwrap().to_rgba8();
        let reds = image
            .enumerate_pixels()
            .filter(|(.., p)| p.0 == [0xFF, 0, 0, 0xFF]);
        let reds: Vec<u32> = reds.map(|(x, ..)| x).collect();
        let (left, right) = (*reds.iter().min().unwrap(), *reds.iter().max().unwrap());
        // The fill lies between the border lines at the table's two edges.
        assert!((96..=98).contains(&left), "{width}: {left}");
        assert!(
            (96 + px as u32 - 2..=96 + px as u32).contains(&right),
            "{width}: {right}"
        );
    }
}

#[test]
fn a_table_that_docx_inserted_fills_the_canvas_at_any_width_and_the_page() {
    let dir = tempfile::tempdir().unwrap();
    let doc = sample(dir.path(), "made.docx");
    assert_eq!(table_props(&doc).0, Some(TableWidth::Dxa(9026)));
    let bytes = fs::read(&doc).unwrap();
    for text_w in [792, 400] {
        let (canvas, _) = paged(&bytes, text_w as f32);
        let block = (0..canvas.blocks.len()).find(|&i| canvas.table(i).is_some());
        let t = canvas.table(block.unwrap()).unwrap();
        assert_eq!(t.col_ws.iter().sum::<i32>(), text_w);
    }
    let (_, layout) = paged(&bytes, 792.0);
    assert_eq!(layout.pages[0].content_rect_px.2, 602);
    let t = layout.tables.values().next().unwrap();
    assert_eq!(t.col_ws.iter().sum::<i32>(), 602);

    // The fixture's table is 100% wide: it fills the canvas as it did.
    let contract = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/contract_kr.docx"
    );
    assert_eq!(
        table_props(Path::new(contract)).0,
        Some(TableWidth::Pct(5000))
    );
    let (canvas, _) = paged(&fs::read(contract).unwrap(), 652.0);
    let block = (0..canvas.blocks.len()).find(|&i| canvas.table(i).is_some());
    let t = canvas.table(block.unwrap()).unwrap();
    assert_eq!(t.col_ws.iter().sum::<i32>(), 652);
}

// ------------------------------------------------------------------ rows across pages

/// A paragraph that leaves about `room` px of an A4 page below it.
fn filler(room: i32) -> String {
    let before = (931 - room - 40) * 15;
    format!(
        r#"<w:p><w:pPr><w:spacing w:before="{before}" w:after="0" w:line="600" w:lineRule="exact"/></w:pPr><w:r><w:t>top</w:t></w:r></w:p>"#
    )
}

fn numbered(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("line{i}")).collect()
}

/// The parts of row `r` of table block 1 as `(page, clip start, clip end)`.
fn parts(layout: &PageLayout, r: usize) -> Vec<(usize, i32, i32)> {
    let on = |(i, page): (usize, &PageSheet)| {
        let rows = table_rows(page).iter().filter(move |s| s.row_idx == r);
        rows.map(move |s| (i, s.clip_y_start, s.clip_y_end))
            .collect::<Vec<_>>()
    };
    layout.pages.iter().enumerate().flat_map(on).collect()
}

/// Text-showing operators in the page contents: one per line of plain text.
fn shown_lines(contents: &str) -> usize {
    contents.matches("BT ").count()
}

#[test]
fn a_row_splits_between_lines_and_each_line_is_in_the_pdf_once() {
    let dir = tempfile::tempdir().unwrap();
    let cells = [cell(&lines(&numbered(12), 22), ""), cell(&para("side"), "")];
    let body = filler(120) + &table("", 2, &row("", &cells));
    let bytes = docx_bytes(&body, &[]);
    let (_, layout) = paged(&bytes, 600.0);
    assert_eq!(layout.pages.len(), 2);
    let t = &layout.tables[&1];
    let split = parts(&layout, 0);
    let [(0, 0, cut), (1, from, end)] = split[..] else {
        panic!("{split:?}");
    };
    assert_eq!((from, end), (cut, t.row_hs[0]));
    // The cut is the bottom of a line, and every line is whole in one of the two parts.
    let boxes: Vec<(i32, i32)> = t.cells[0][0][0].lines(t.row_ys[0]).collect();
    assert_eq!(boxes.len(), 12);
    let above = boxes.iter().filter(|b| b.1 <= cut).count();
    let below = boxes.iter().filter(|b| b.0 >= cut).count();
    assert!(
        above >= 1 && below >= 1 && above + below == 12,
        "{above} {below}"
    );
    assert!(boxes.iter().any(|b| b.1 == cut));
    // As many lines as fit went on the first page.
    let page = &layout.pages[0];
    let bottom = page.content_rect_px.1 + page.content_rect_px.3;
    let slice = page.slices.last().unwrap();
    let left = bottom - (slice.y_px + slice.h_px);
    assert!((0..boxes[above].1 - cut).contains(&left), "{left}");

    // With room for every line but not for the padding below them, the last line still goes
    // over: no part of a row is left without a line.
    let room = 120 + boxes[11].1 + 2 - (bottom - slice.y_px);
    let fits = filler(room) + &table("", 2, &row("", &cells));
    let (_, full) = paged(&docx_bytes(&fits, &[]), 600.0);
    assert_eq!(parts(&full, 0), [(0, 0, boxes[11].1)]);
    let margin = r#"<w:tblCellMar><w:bottom w:w="75" w:type="dxa"/></w:tblCellMar>"#;
    let body = filler(room) + &table(margin, 2, &row("", &cells));
    let (_, tight) = paged(&docx_bytes(&body, &[]), 600.0);
    let [(0, 0, cut), (1, ..)] = parts(&tight, 0)[..] else {
        panic!("{:?}", parts(&tight, 0));
    };
    assert_eq!(cut, boxes[10].1);

    // "top", "side" and the twelve lines, none of them twice.
    let doc = dir.path().join("split.docx");
    fs::write(&doc, bytes).unwrap();
    let pdf = doc.with_extension("pdf");
    assert_eq!(ops::export_pdf(&doc, &pdf).unwrap().pages, 2);
    assert_eq!(shown_lines(&page_contents(&fs::read(&pdf).unwrap())), 14);
}

#[test]
fn rows_that_must_not_or_cannot_split_between_lines_move_whole() {
    let tall = || cell(&lines(&numbered(12), 22), "");
    let side = || cell(&para("side"), "");
    let merged = |inner: String, v_merge: &str| cell(&inner, v_merge);
    let cases = [
        ("cantSplit", row("<w:cantSplit/>", &[tall(), side()])),
        (
            "header",
            row("<w:tblHeader/>", &[tall(), side()]) + &row("", &[side(), side()]),
        ),
        (
            "vMerge",
            row(
                "",
                &[tall(), merged(para("m"), r#"<w:vMerge w:val="restart"/>"#)],
            ) + &row("", &[side(), merged(para(""), "<w:vMerge/>")]),
        ),
        (
            // One line as tall as the room on the page: no line of the other cell ends clear of it.
            "line heights",
            row("", &[tall(), cell(&lines(&numbered(1), 240), "")]),
        ),
    ];
    for (name, rows) in cases {
        let bytes = docx_bytes(&(filler(120) + &table("", 2, &rows)), &[]);
        let (_, layout) = paged(&bytes, 600.0);
        let t = &layout.tables[&1];
        assert_eq!(parts(&layout, 0), [(1, 0, t.row_hs[0])], "{name}");
        assert!(t.row_hs[0] > 120, "{name}");
    }
    // With cantSplit switched off the row splits again.
    let rows = row(r#"<w:cantSplit w:val="0"/>"#, &[tall(), side()]);
    let (_, layout) = paged(
        &docx_bytes(&(filler(120) + &table("", 2, &rows)), &[]),
        600.0,
    );
    assert_eq!(parts(&layout, 0).len(), 2);
}

#[test]
fn a_split_row_keeps_its_body_and_its_footnotes_inside_the_page() {
    let noted = format!(
        r#"<w:p><w:r><w:t>noted</w:t></w:r><w:r><w:footnoteReference w:id="1"/></w:r><w:r><w:footnoteReference w:id="2"/></w:r></w:p>{}"#,
        lines(&numbered(12), 22)
    );
    let rows = row("", &[cell(&noted, ""), cell(&para("side"), "")]);
    let body = filler(220) + &table("", 2, &rows);
    let (_, layout) = paged(&docx_bytes(&body, &["first note", "second note"]), 600.0);
    assert_eq!(layout.pages.len(), 2);
    let split = parts(&layout, 0);
    assert_eq!(split.iter().map(|p| p.0).collect::<Vec<_>>(), [0, 1]);
    let page = &layout.pages[0];
    assert_eq!(page.footnotes.len(), 2);
    let slice = page.slices.last().unwrap();
    assert!(slice.y_px + slice.h_px <= page.footnote_rule_y_px.unwrap());
    let bottom = page.content_rect_px.1 + page.content_rect_px.3;
    assert!(page
        .footnotes
        .iter()
        .all(|n| n.rect_px.1 + n.rect_px.3 <= bottom));
    assert!(layout.pages[1].footnotes.is_empty());
}

// ------------------------------------------------------------------ interfaces

#[tokio::test]
async fn set_widths_and_row_props_are_the_same_on_cli_mcp_http_and_batch() {
    let dir = tempfile::tempdir().unwrap();
    let [cli, by_mcp, by_http, by_batch] =
        ["cli.docx", "mcp.docx", "http.docx", "batch.docx"].map(|n| sample(dir.path(), n));
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let (app, token) = hardened(dir.path());
    let table = "/body/tbl[1]";
    let steps = [
        json!({ "action": "set_widths", "target": table, "width_mm": 100 }),
        json!({ "action": "set_widths", "target": table, "width_pct": 50, "col_widths_mm": [40, 60] }),
        json!({ "action": "row_props", "target": table, "row": 1, "cant_split": true, "repeat_header": true }),
        json!({ "action": "row_props", "target": table, "row": 2, "cant_split": true }),
        json!({ "action": "row_props", "target": table, "row": 2, "cant_split": false }),
    ];
    let flags: [&[&str]; 5] = [
        &["set-widths", "--width-mm", "100"],
        &[
            "set-widths",
            "--width-pct",
            "50",
            "--col-widths-mm",
            "40,60",
        ],
        &[
            "row-props",
            "--row",
            "1",
            "--cant-split",
            "--repeat-header",
            "true",
        ],
        &["row-props", "--row", "2", "--cant-split"],
        &["row-props", "--row", "2", "--cant-split", "false"],
    ];
    for (i, flags) in flags.into_iter().enumerate() {
        ok(&[&["table", s(&cli), table], flags].concat());
        if i == 0 {
            assert_eq!(table_props(&cli).0, Some(TableWidth::Dxa(5669)));
        }
    }
    let with = |path: &str, mut args: Value| {
        args["path"] = json!(path);
        args
    };
    let mut ops = Vec::new();
    for step in steps {
        let reply = mcp_call(&handler, "edit/table", with("mcp.docx", step.clone())).await;
        assert!(!tool_failed(&reply), "{reply}");
        let (status, reply) =
            post(&app, &token, "/api/table", with("http.docx", step.clone())).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        let mut op = step;
        op["op"] = json!("table");
        ops.push(op);
    }
    ok(&[
        "batch",
        s(&by_batch),
        "--ops",
        &Value::Array(ops).to_string(),
    ]);

    let want: TableProps = (
        Some(TableWidth::Pct(2500)),
        vec![2268, 3402],
        vec![(true, true), (false, false)],
    );
    for doc in [&cli, &by_mcp, &by_http, &by_batch] {
        assert_eq!(table_props(doc), want, "{}", doc.display());
    }
    // The row that must stay whole and repeat does so in the layout.
    let (canvas, _) = paged(&fs::read(&cli).unwrap(), 600.0);
    let block = (0..canvas.blocks.len()).find(|&i| canvas.table(i).is_some());
    let t = canvas.table(block.unwrap()).unwrap();
    assert!(t.rows[0].cant_split && t.rows[0].tbl_header && !t.rows[1].cant_split);
    assert_eq!(t.col_ws.iter().sum::<i32>(), 300);
}

#[tokio::test]
async fn set_widths_refuses_two_widths_a_bad_percentage_and_an_unknown_mcp_field() {
    let dir = tempfile::tempdir().unwrap();
    let doc = sample(dir.path(), "doc.docx");
    let before = fs::read(&doc).unwrap();
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let (app, token) = hardened(dir.path());
    let table = "/body/tbl[1]";

    let both = ["--width-mm", "100", "--width-pct", "50"];
    let said = err(&[&["table", s(&doc), table, "set-widths"], &both[..]].concat());
    assert!(said.contains("width_mm or width_pct, not both"), "{said}");
    let both = json!({ "path": "doc.docx", "action": "set_widths", "target": table, "width_mm": 100, "width_pct": 50 });
    let reply = mcp_call(&handler, "edit/table", both.clone()).await;
    assert!(
        tool_failed(&reply) && reply.to_string().contains("not both"),
        "{reply}"
    );
    let (status, reply) = post(&app, &token, "/api/table", both).await;
    assert!(
        status.is_client_error() && reply.to_string().contains("not both"),
        "{reply}"
    );

    for pct in ["0", "101"] {
        let said = err(&["table", s(&doc), table, "set-widths", "--width-pct", pct]);
        assert!(
            said.contains("width_pct must be above 0 and at most 100"),
            "{said}"
        );
    }
    let said = err(&[
        "table",
        s(&doc),
        table,
        "set-widths",
        "--col-widths-mm",
        "40",
    ]);
    assert!(said.contains("2 column widths"), "{said}");
    let said = err(&[
        "table",
        s(&doc),
        table,
        "row-props",
        "--row",
        "3",
        "--cant-split",
    ]);
    assert!(said.contains("no row 3"), "{said}");

    let unknown =
        json!({ "path": "doc.docx", "action": "set_widths", "target": table, "auto_width": true });
    let reply = mcp_call(&handler, "edit/table", unknown).await;
    assert!(
        tool_failed(&reply) && reply.to_string().contains("auto_width"),
        "{reply}"
    );
    assert_eq!(fs::read(&doc).unwrap(), before);
}
