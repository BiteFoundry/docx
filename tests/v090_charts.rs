//! v0.9.0 charts: the charts of a document listed the same over CLI, MCP and HTTP with
//! `--read-only` and `--root` enforced, and the summary card of each 3D chart of a body
//! paragraph on the pages of the print view, the PNG and the PDF. The charts are ASCII, so every
//! glyph is there whatever fonts the host has.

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
use bitefoundry_docx::DocxDocument;
use bitefoundry_mcp::{handle_json_line, McpHandler};
use bitefoundry_serve::{harden_router, HardenedServeConfig, ServeOptions};
use cosmic_text::FontSystem;
use docx_cli::{
    canvas::{
        layout::{CanvasDoc, MarkupView},
        paginate::{paginate, PageLayout, PageSliceKind, CHART_FILL_RGB},
    },
    mcp::{self, DocxMcp},
    ops::PathScope,
    serve,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

#[path = "support/mcp.rs"]
mod mcp_support;
use mcp_support::mcp_request;

// ------------------------------------------------------------------ fixtures

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const NS: &str = concat!(
    r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
    r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
    r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" "#,
    r#"xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" "#,
    r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#,
);
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const WML: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
const A4: &str = r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/></w:sectPr>"#;
/// The lines of the card of [sales].
const SALES_CARD: [&str; 4] = [
    "Chart (column): Quarterly Sales",
    "Categories: Q1, Q2, Q3, Q4",
    "North: 120, 135, 150, 165",
    "South: 80, 95, 110, 125",
];

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

/// A ZIP archive of uncompressed entries.
fn zip(parts: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let (mut out, mut dir) = (Vec::new(), Vec::new());
    for (name, data) in parts {
        let offset = out.len() as u32;
        // version, flags, method (stored), time, date, crc, sizes, name length, extra length
        let mut entry = Vec::new();
        for field in [20u16, 0, 0, 0, 0x21] {
            entry.extend(field.to_le_bytes());
        }
        entry.extend(crc32(data).to_le_bytes());
        entry.extend((data.len() as u32).to_le_bytes());
        entry.extend((data.len() as u32).to_le_bytes());
        entry.extend((name.len() as u16).to_le_bytes());
        entry.extend(0u16.to_le_bytes());
        out.extend(b"PK\x03\x04");
        out.extend(&entry);
        out.extend(name.as_bytes());
        out.extend(data);
        dir.extend(b"PK\x01\x02");
        dir.extend(20u16.to_le_bytes());
        dir.extend(&entry);
        dir.extend([0u8; 10]);
        dir.extend(offset.to_le_bytes());
        dir.extend(name.as_bytes());
    }
    let (start, count) = (out.len() as u32, parts.len() as u16);
    out.extend(&dir);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend(count.to_le_bytes());
    out.extend(count.to_le_bytes());
    out.extend((dir.len() as u32).to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}
// ------------------------------------------------------------------ helpers

fn docx(args: &[&str]) -> Output {
    Process::new(env!("CARGO_BIN_EXE_docx"))
        .args(args)
        .output()
        .unwrap()
}

/// The `--json` output of a run that must succeed.
fn cli_json(args: &[&str]) -> Value {
    let out = docx(args);
    let text = String::from_utf8(out.stdout).unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {text} {err}");
    serde_json::from_str(&text).unwrap()
}

fn s(path: &Path) -> &str {
    path.to_str().unwrap()
}

async fn mcp_call(handler: &DocxMcp, read_only: bool, name: &str, args: Value) -> Value {
    let line = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": mcp_request(name, args)
    })
    .to_string();
    let reply = handle_json_line(&line, &mcp::config(read_only), handler)
        .await
        .unwrap();
    serde_json::from_str(&reply).unwrap()
}

async fn mcp_ok(handler: &DocxMcp, name: &str, args: Value) -> Value {
    let reply = mcp_call(handler, false, name, args).await;
    assert!(!tool_failed(&reply), "{name}: {reply}");
    reply["result"]["structuredContent"].clone()
}

fn tool_failed(reply: &Value) -> bool {
    reply["error"].is_object() || reply["result"]["isError"] == true
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

fn request(method: &str, uri: &str, token: &str, body: Option<Value>) -> Request<Body> {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "127.0.0.1:8788")
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    match body {
        Some(body) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => builder.body(Body::empty()),
    }
    .unwrap()
}

async fn get(app: &Router, token: &str, uri: &str) -> (StatusCode, Value) {
    send(app, request("GET", uri, token, None)).await
}

fn hardened(root: &Path, read_only: bool) -> (Router, String) {
    let (_addr, config) = HardenedServeConfig::from_options(&ServeOptions::loopback(8788)).unwrap();
    let token = config.auth.auth.token().unwrap().to_string();
    let scope = PathScope::new(Some(root)).unwrap();
    (
        harden_router(serve::build_router(scope, read_only), &config),
        token,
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

/// The deflated page contents and character maps of `pdf`, inflated, as text.
fn streams(pdf: &[u8]) -> Vec<String> {
    let (mut out, mut rest) = (Vec::new(), pdf);
    while let Some(at) = find(rest, b"stream\n") {
        let (dict, body) = (&rest[..at], &rest[at + 7..]);
        let end = find(body, b"endstream").unwrap();
        let dict = dict.rsplit(|&b| b == b'\n').nth(1).unwrap();
        if find(dict, b"FlateDecode").is_some()
            && (find(dict, b"/Type").is_none() || find(dict, b"/Type/CMap").is_some())
        {
            out.push(String::from_utf8_lossy(&inflate(&body[..end])).into_owned());
        }
        rest = &body[end + 9..];
    }
    out
}

/// The characters the fonts of `pdf` map their glyphs back to: the text that can be found in it.
fn pdf_chars(pdf: &[u8]) -> String {
    assert!(pdf.starts_with(b"%PDF-"));
    let maps = streams(pdf);
    let maps = maps.iter().filter(|map| map.contains("beginbfchar"));
    let pairs = maps.flat_map(|map| map.lines()).filter_map(|line| {
        let code = line.strip_prefix('<')?.split_once("> <")?.1;
        char::from_u32(u32::from_str_radix(code.strip_suffix('>')?, 16).ok()?)
    });
    pairs.collect()
}
/// A document whose body is `body`; `charts[i]` is the part `word/charts/chart{i+1}.xml`, which
/// `rId{i+1}` points to.
fn document(body: &str, charts: &[String]) -> Vec<u8> {
    let rels = |inner: String| {
        format!(r#"{HEAD}<Relationships xmlns="{RELS_NS}">{inner}</Relationships>"#)
    };
    let rel = |n: usize| {
        format!(r#"<Relationship Id="rId{n}" Type="{REL}/chart" Target="charts/chart{n}.xml"/>"#)
    };
    let types = format!(
        r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="{WML}.document.main+xml"/></Types>"#
    );
    let root = rels(format!(
        r#"<Relationship Id="rId1" Type="{REL}/officeDocument" Target="word/document.xml"/>"#
    ));
    let main = format!("{HEAD}<w:document {NS}><w:body>{body}{A4}</w:body></w:document>");
    let names: Vec<String> = (1..=charts.len())
        .map(|n| format!("word/charts/chart{n}.xml"))
        .collect();
    let mut parts = vec![
        ("[Content_Types].xml", types.into_bytes()),
        ("_rels/.rels", root.into_bytes()),
        (
            "word/_rels/document.xml.rels",
            rels((1..=charts.len()).map(rel).collect()).into_bytes(),
        ),
        ("word/document.xml", main.into_bytes()),
    ];
    for (name, xml) in names.iter().zip(charts) {
        parts.push((name, xml.clone().into_bytes()));
    }
    zip(&parts)
}

fn para(text: &str) -> String {
    format!("<w:p><w:r><w:t>{text}</w:t></w:r></w:p>")
}

/// A paragraph holding `text` and an inline chart 4 inches wide for relationship `rId{n}`.
fn chart_para(text: &str, n: usize) -> String {
    format!(
        r#"<w:p><w:r><w:t>{text}</w:t></w:r><w:r><w:drawing><wp:inline><wp:extent cx="3657600" cy="2743200"/><wp:docPr id="{n}" name="Chart {n}"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/chart"><c:chart r:id="rId{n}"/></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#
    )
}

fn cache(values: &[String]) -> String {
    let point = |(i, v): (usize, &String)| format!(r#"<c:pt idx="{i}"><c:v>{v}</c:v></c:pt>"#);
    let points: String = values.iter().enumerate().map(point).collect();
    format!(r#"<c:ptCount val="{}"/>{points}"#, values.len())
}

/// A column chart part with `title`, `categories` and `series` of a name and values.
fn chart_xml(title: &str, categories: &[&str], series: &[(String, Vec<String>)]) -> String {
    let owned = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let cats = cache(&owned(categories));
    let ser = |(name, values): &(String, Vec<String>)| {
        format!(
            "<c:ser><c:tx><c:strRef><c:strCache>{}</c:strCache></c:strRef></c:tx><c:cat><c:strRef><c:strCache>{cats}</c:strCache></c:strRef></c:cat><c:val><c:numRef><c:numCache><c:formatCode>General</c:formatCode>{}</c:numCache></c:numRef></c:val></c:ser>",
            cache(std::slice::from_ref(name)),
            cache(values)
        )
    };
    let series: String = series.iter().map(ser).collect();
    let title = match title {
        "" => String::new(),
        t => format!(
            "<c:title><c:tx><c:rich><a:p><a:r><a:t>{t}</a:t></a:r></a:p></c:rich></c:tx></c:title>"
        ),
    };
    format!(
        r#"{HEAD}<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><c:chart>{title}<c:plotArea><c:barChart><c:barDir val="col"/>{series}</c:barChart></c:plotArea></c:chart></c:chartSpace>"#
    )
}

fn series(name: &str, values: &[u32]) -> (String, Vec<String>) {
    let values = values.iter().map(u32::to_string).collect();
    (name.to_string(), values)
}

/// The chart "Quarterly Sales": two series over four quarters.
fn sales() -> String {
    let north = series("North", &[120, 135, 150, 165]);
    let south = series("South", &[80, 95, 110, 125]);
    chart_xml(
        "Quarterly Sales",
        &["Q1", "Q2", "Q3", "Q4"],
        &[north, south],
    )
}

/// `xml` as a 3D chart, which shows as a card.
fn solid(xml: String) -> String {
    xml.replace("barChart", "bar3DChart")
}

/// "intro", a paragraph "figure" holding the 3D sales chart, and "tail".
fn solid_report() -> Vec<u8> {
    let body = [para("intro"), chart_para("figure", 1), para("tail")].concat();
    document(&body, &[solid(sales())])
}

/// "intro", a paragraph "figure" holding the sales chart, and "tail", written into `dir`.
fn report(dir: &Path, name: &str) -> PathBuf {
    let body = [para("intro"), chart_para("figure", 1), para("tail")].concat();
    let path = dir.join(name);
    fs::write(&path, document(&body, &[sales()])).unwrap();
    path
}

fn pages(bytes: Vec<u8>) -> PageLayout {
    let docx = DocxDocument::from_bytes(bytes, Default::default()).unwrap();
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &docx, 600.0);
    paginate(&mut doc.fonts, &doc.blocks, &docx, MarkupView::NoMarkup)
}

/// The text of each line of each chart card of `layout`, by page.
fn cards(layout: &PageLayout) -> Vec<Vec<Vec<String>>> {
    let lines = |paras: &[docx_cli::canvas::paginate::ResolvedStoryPara]| {
        let text = |p: &docx_cli::canvas::paginate::ResolvedStoryPara| {
            p.runs.iter().map(|r| r.text.as_str()).collect::<String>()
        };
        paras.iter().map(text).collect::<Vec<_>>()
    };
    let of_page = |p: &docx_cli::canvas::paginate::PageSheet| {
        p.charts.iter().map(|c| lines(&c.paras)).collect::<Vec<_>>()
    };
    layout.pages.iter().map(of_page).collect()
}

// ------------------------------------------------------------------ list

#[tokio::test]
async fn charts_are_listed_the_same_over_cli_mcp_and_http() {
    let dir = tempfile::tempdir().unwrap();
    let file = report(dir.path(), "report.docx");
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let (app, token) = hardened(dir.path(), false);

    let from_cli = cli_json(&["charts", s(&file), "--json"]);
    let from_mcp = mcp_ok(
        &handler,
        "inspect/list_charts",
        json!({ "path": "report.docx" }),
    )
    .await;
    let (status, from_http) = get(&app, &token, "/api/charts?path=report.docx").await;
    assert_eq!(status, StatusCode::OK, "{from_http}");
    assert_eq!(from_cli, from_mcp);
    assert_eq!(from_cli, from_http);
    let expected = json!({ "charts": [{
        "target": "/body/p[2]/chart[1]",
        "para_path": "/body/p[2]",
        "part_path": "word/charts/chart1.xml",
        "chart_type": "column",
        "title": "Quarterly Sales",
        "width_emu": 3_657_600,
        "height_emu": 2_743_200,
        "categories": ["Q1", "Q2", "Q3", "Q4"],
        "series": [
            { "name": "North", "values": ["120", "135", "150", "165"] },
            { "name": "South", "values": ["80", "95", "110", "125"] },
        ],
    }] });
    assert_eq!(from_cli, expected);

    let out = docx(&["charts", s(&file)]);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap().trim_end(),
        "/body/p[2]/chart[1]\tcolumn\tQuarterly Sales\t2\tNorth: 120, 135, 150, 165"
    );
}

#[tokio::test]
async fn the_chart_list_is_read_only_and_held_to_the_root() {
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("root");
    fs::create_dir(&root).unwrap();
    report(&root, "report.docx");
    report(outer.path(), "outside.docx");
    let handler = DocxMcp::new(PathScope::new(Some(&root)).unwrap());
    let (app, token) = hardened(&root, true);
    let titled = |v: &Value| v["charts"][0]["title"] == "Quarterly Sales";

    // Under --read-only the tool is listed and both interfaces answer.
    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string();
    let listed = handle_json_line(&list, &mcp::config(true), &handler)
        .await
        .unwrap();
    assert!(listed.contains("list_charts"), "{listed}");
    let args = json!({ "path": "report.docx" });
    let reply = mcp_call(&handler, true, "inspect/list_charts", args).await;
    assert!(!tool_failed(&reply), "{reply}");
    assert!(titled(&reply["result"]["structuredContent"]), "{reply}");
    let (status, body) = get(&app, &token, "/api/charts?path=report.docx").await;
    assert_eq!(status, StatusCode::OK);
    assert!(titled(&body), "{body}");

    // A path outside the root is refused, and so is a field the tool does not take.
    let args = json!({ "path": "../outside.docx" });
    let reply = mcp_call(&handler, false, "inspect/list_charts", args).await;
    assert!(tool_failed(&reply), "{reply}");
    let (status, body) = get(&app, &token, "/api/charts?path=../outside.docx").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let args = json!({ "path": "report.docx", "limit": 1 });
    let reply = mcp_call(&handler, false, "inspect/list_charts", args).await;
    assert!(tool_failed(&reply), "{reply}");
    let tool = handler.tools().iter().find(|t| t.name == "docx_inspect");
    let schema = serde_json::to_value(&tool.unwrap().input_schema).unwrap();
    assert_eq!(schema["additionalProperties"], false, "{schema}");
}

// ------------------------------------------------------------------ card

#[test]
fn a_chart_has_a_card_below_its_paragraph_as_wide_as_the_chart() {
    let layout = pages(solid_report());
    assert_eq!(cards(&layout), [[SALES_CARD.map(str::to_string).to_vec()]]);
    let page = &layout.pages[0];
    let (x, y, w, h) = page.charts[0].rect_px;
    // 3657600 EMU is 384 px, at the left edge of the text.
    assert_eq!((x, w), (page.content_rect_px.0, 384));
    let spans: Vec<(i32, i32)> = page
        .slices
        .iter()
        .filter(|s| matches!(s.kind, PageSliceKind::Paragraph { .. }))
        .map(|s| (s.y_px, s.y_px + s.h_px))
        .collect();
    // Below the text of "figure" and inside its slice; "tail" starts below the card.
    assert_eq!(spans.len(), 3);
    assert!(spans[1].0 < y && y + h <= spans[1].1, "{spans:?} {y} {h}");
    assert!(spans[2].0 >= y + h, "{spans:?} {y} {h}");
}

#[test]
fn a_card_lists_six_series_and_eight_values_and_counts_the_rest() {
    let values: Vec<u32> = (1..=10).collect();
    let many: Vec<_> = (1..=8).map(|n| series(&format!("S{n}"), &values)).collect();
    let cats = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"];
    // Three 320px cards cannot share a 931px body even with a short paragraph mark.
    let body = [chart_para("", 1), chart_para("", 2), chart_para("", 3)]
        .concat()
        .replace("2743200", "3048000");
    // The third part is not a chart part at all: a chart that cannot be read.
    let parts = [
        solid(chart_xml("Many", &cats, &many)),
        solid(chart_xml("", &[], &[])),
        String::new(),
    ];
    let bytes = document(&body, &parts);
    let cards = cards(&pages(bytes));
    let many = &cards[0][0];
    assert_eq!(many[0], "Chart (column): Many");
    assert_eq!(many[1], "Categories: a, b, c, d, e, f, g, h (+2 more)");
    assert_eq!(many[2], "S1: 1, 2, 3, 4, 5, 6, 7, 8 (+2 more)");
    assert_eq!(many[7], "S6: 1, 2, 3, 4, 5, 6, 7, 8 (+2 more)");
    assert_eq!(many[8], "+2 more series");
    assert_eq!(many.len(), 9);
    assert_eq!(cards[0][1], ["Chart (column)"]);
    assert_eq!(cards.iter().map(Vec::len).collect::<Vec<_>>(), [2, 1]);
    assert_eq!(cards[1][0], ["Chart"]);
}

#[test]
fn a_card_that_does_not_fit_the_page_starts_on_the_next() {
    // More and more lines above the chart until its card no longer fits below its paragraph.
    let moved = (1..80).find_map(|n| {
        let mut body: String = (0..n).map(|i| para(&format!("line {i}"))).collect();
        body += &chart_para("figure", 1);
        let layout = pages(document(&body, &[solid(sales())]));
        let held = |p: &docx_cli::canvas::paginate::PageSheet| {
            let figure = |s: &docx_cli::canvas::paginate::PageSlice| {
                matches!(s.kind, PageSliceKind::Paragraph { block_idx, .. } if block_idx == n)
            };
            p.slices.iter().any(figure)
        };
        let para_page = layout.pages.iter().position(held).unwrap();
        let card_page = layout.pages.iter().position(|p| !p.charts.is_empty()).unwrap();
        (card_page != para_page).then_some((layout, para_page, card_page))
    });
    let (layout, para_page, card_page) = moved.expect("a card pushed to the next page");
    assert_eq!((para_page, card_page), (0, 1));
    assert_eq!(cards(&layout)[1], [SALES_CARD.map(str::to_string).to_vec()]);
    let page = &layout.pages[1];
    // It is the first thing on its page, and the whole of it is inside the text area.
    let (_, top, _, content_h) = page.content_rect_px;
    let (_, y, _, h) = page.charts[0].rect_px;
    assert_eq!(y, top);
    assert!(h <= content_h);
    assert!(page.slices.is_empty());
}

#[test]
fn a_chart_in_a_table_cell_is_listed_and_takes_room_there() {
    let cell = format!(
        "<w:tbl><w:tr><w:tc>{}</w:tc></w:tr></w:tbl>",
        chart_para("in a cell", 1)
    );
    let body = [para("intro"), cell, para("tail")].concat();
    for chart in [sales(), solid(sales())] {
        let bytes = document(&body, &[chart]);
        let docx = DocxDocument::from_bytes(bytes.clone(), Default::default()).unwrap();
        assert_eq!(docx.charts().len(), 1);
        let layout = pages(bytes);
        assert_eq!(cards(&layout), [Vec::<Vec<String>>::new()]);
        let page = &layout.pages[0];
        let [hit] = &page.objects[..] else {
            panic!("one chart on the page")
        };
        assert_eq!(hit.engine_target, docx.charts()[0].target);
        let (_, y, w, h) = hit.rect_doc_px;
        let table = &page.slices[1];
        assert!(w == 384 && y > table.y_px && y + h <= table.y_px + table.h_px);
    }
}

#[test]
fn the_card_is_painted_in_the_png_and_its_text_is_in_the_pdf() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("report.docx");
    fs::write(&file, solid_report()).unwrap();
    let layout = pages(solid_report());
    let (x, y, w, h) = layout.pages[0].charts[0].rect_px;

    let out_dir = dir.path().join("png");
    let out = docx(&["render", s(&file), "--out-dir", s(&out_dir)]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let png = image::open(out_dir.join("page-001.png"))
        .unwrap()
        .to_rgba8();
    let [r, g, b] = CHART_FILL_RGB;
    let inside = (y + 1..y + h - 1).flat_map(|py| (x + 1..x + w - 1).map(move |px| (px, py)));
    let (mut tint, mut ink) = (0, 0);
    for (px, py) in inside {
        let pixel = png.get_pixel(px as u32, py as u32).0;
        tint += usize::from(pixel == [r, g, b, 0xFF]);
        ink += usize::from(pixel[0] < 0x60 && pixel[1] < 0x60 && pixel[2] < 0x60);
    }
    // Mostly the tint of the card, with the dark pixels of four lines of text on it.
    assert!(tint > (w * h / 2) as usize, "{tint} of {}", w * h);
    assert!(ink > 200, "{ink}");
    // The outline: the pixel on the edge is neither the tint nor the paper.
    let edge = png.get_pixel(x as u32, (y + h / 2) as u32).0;
    assert!(edge != [r, g, b, 0xFF] && edge != [0xFF; 4], "{edge:?}");

    let pdf = dir.path().join("report.pdf");
    assert!(docx(&["export", s(&file), "-o", s(&pdf)]).status.success());
    let chars = pdf_chars(&fs::read(&pdf).unwrap());
    for line in SALES_CARD {
        let missing: String = line
            .chars()
            .filter(|&c| c != ' ' && !chars.contains(c))
            .collect();
        assert!(missing.is_empty(), "{line}: {missing} not in {chars}");
    }
    // Without the chart, the same document has none of the letters only the card holds.
    let plain = dir.path().join("plain.docx");
    let body = [para("intro"), para("figure"), para("tail")].concat();
    fs::write(&plain, document(&body, &[])).unwrap();
    let plain_pdf = dir.path().join("plain.pdf");
    assert!(docx(&["export", s(&plain), "-o", s(&plain_pdf)])
        .status
        .success());
    let plain_chars = pdf_chars(&fs::read(&plain_pdf).unwrap());
    assert!(
        !plain_chars.contains(['Q', 'S', '1', ':', '(']),
        "{plain_chars}"
    );
}

#[test]
fn canvas_updates_the_second_chart_in_a_paragraph_then_deletes_the_first() {
    use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
    use crossterm::event::{KeyCode, KeyEvent};
    use docx_cli::canvas::{CanvasApp, CanvasLaunch};

    let body = (chart_para("figure", 1) + &chart_para("", 2)).replace("</w:p><w:p>", "");
    let bytes = document(&body, &[sales(), sales()]);
    let doc = DocxDocument::from_bytes(bytes, Default::default()).unwrap();
    let mut app = CanvasApp::new(
        doc,
        CanvasLaunch {
            path: None,
            author: "editor".into(),
            caps: TerminalGraphicsCaps {
                protocol: TerminalImageProtocol::Sixel,
                cell_px: (10, 20),
                cell_px_exact: true,
            },
            pending_edits: vec![],
            hangul_mode: false,
            dirty: false,
            view_state: None,
        },
        (120, 35),
    );
    let command = |app: &mut CanvasApp, name: &str| {
        app.handle_key(KeyEvent::from(KeyCode::F(9)));
        app.paste(name);
        app.handle_key(KeyEvent::from(KeyCode::Enter));
    };
    use docx_cli::canvas::chrome_contract::RibbonCommand::SelectObject;
    app.dispatch_command(SelectObject);
    app.dispatch_command(SelectObject);
    assert!(
        app.status_text().contains("/body/p[1]/chart[2]"),
        "{}",
        app.status_text()
    );
    command(&mut app, "Update Chart");
    assert_eq!(
        app.form_dialog.as_ref().unwrap().field("Title").value,
        "Quarterly Sales"
    );
    chart(&mut app, "Updated", &["A", "B", "C", "D"]);
    assert_eq!(
        app.docx().charts()[1].title.as_deref(),
        Some("Updated"),
        "{}",
        app.status
    );
    assert_eq!(app.docx().charts()[1].categories[0], "A");
    assert_eq!(
        app.docx().charts()[0].title.as_deref(),
        Some("Quarterly Sales")
    );
    command(&mut app, "Delete Chart");
    app.handle_key(KeyEvent::from(KeyCode::Esc));
    assert_eq!(app.docx().charts().len(), 2);
    command(&mut app, "Delete Chart");
    app.handle_key(KeyEvent::from(KeyCode::Enter));
    assert_eq!(app.docx().charts().len(), 1, "{}", app.status);
    assert_eq!(app.docx().charts()[0].title.as_deref(), Some("Updated"));
}

#[path = "support/forms.rs"]
mod forms;

include!("support/chart.rs");
