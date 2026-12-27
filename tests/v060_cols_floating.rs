//! v0.6.0 text columns and floating drawings end to end: the columns of a section laid out side
//! by side with their column breaks, their balancing and the line between them, a click told
//! apart by its column, floating pictures and text boxes behind, over and beside the text on
//! the canvas and in the PDF, and the columns and text boxes set the same over CLI, MCP and
//! HTTP with `--read-only` and `--root` enforced.

use std::{
    fs,
    io::Cursor,
    path::Path,
    process::{Command as Process, Output},
};

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
    Router,
};
use bitefoundry_docx::{DocxDocument, OpcConfig};
use bitefoundry_mcp::handle_json_line;
use bitefoundry_serve::{harden_router, HardenedServeConfig, ServeOptions};
use cosmic_text::{FontSystem, SwashCache};
use docx_cli::{
    canvas::{
        layout::{CanvasBlock, CanvasDoc, Focus, MarkupView},
        paginate::{paginate, PageLayout, PageSlice, PageSliceKind},
        render::{paint_paginated_canvas, CanvasLook, PageMarks, PageView, ViewportTransform},
    },
    mcp::{self, DocxMcp},
    ops::PathScope,
    pdf::export_canvas_draft_to_pdf,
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
const NS: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture" xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape" xmlns:v="urn:schemas-microsoft-com:vml""#;
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const WML: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
/// A4 with one inch margins: the text starts at (96, 96) and is 602 px wide.
const PAGE: &str = r#"<w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>"#;
const TWO: &str = r#"<w:cols w:num="2" w:space="720"/>"#;
const TWO_RULED: &str = r#"<w:cols w:num="2" w:space="720" w:sep="1"/>"#;
const UNEVEN: &str = r#"<w:cols w:num="2" w:equalWidth="0"><w:col w:w="3000" w:space="600"/><w:col w:w="5000"/></w:cols>"#;
const NO_BALANCE: &str = "<w:compat><w:noColumnBalance/></w:compat>";
const COLUMN_BREAK: &str = r#"<w:r><w:br w:type="column"/></w:r>"#;
const RED: [u8; 4] = [200, 30, 30, 255];
const BOX_TARGET: &str = "/body/p[2]/txbx[1]";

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

fn run(text: &str) -> String {
    format!(r#"<w:r><w:t xml:space="preserve">{text}</w:t></w:r>"#)
}

fn para(inner: &str) -> String {
    format!("<w:p>{inner}</w:p>")
}

fn sect(cols: &str) -> String {
    format!("<w:sectPr>{PAGE}{cols}</w:sectPr>")
}

/// A document whose body is `body`, with `settings` inside its settings part and a red picture
/// as `rId5`.
fn package(body: &str, settings: &str) -> Vec<u8> {
    let mut png = Cursor::new(Vec::new());
    image::RgbImage::from_pixel(8, 4, image::Rgb([RED[0], RED[1], RED[2]]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let rel = |id: &str, kind: &str, target: &str| {
        format!(r#"<Relationship Id="{id}" Type="{REL}/{kind}" Target="{target}"/>"#)
    };
    let rels = |inner: String| {
        format!(r#"{HEAD}<Relationships xmlns="{RELS_NS}">{inner}</Relationships>"#)
    };
    let types = format!(
        r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Override PartName="/word/document.xml" ContentType="{WML}.document.main+xml"/><Override PartName="/word/settings.xml" ContentType="{WML}.settings+xml"/></Types>"#
    );
    let main = format!("{HEAD}<w:document {NS}><w:body>{body}</w:body></w:document>");
    let settings = format!(
        r#"{HEAD}<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">{settings}</w:settings>"#
    );
    let own = [
        rel("rId1", "settings", "settings.xml"),
        rel("rId5", "image", "media/image1.png"),
    ];
    zip(&[
        ("[Content_Types].xml", types.into_bytes()),
        (
            "_rels/.rels",
            rels(rel("rId1", "officeDocument", "word/document.xml")).into_bytes(),
        ),
        (
            "word/_rels/document.xml.rels",
            rels(own.concat()).into_bytes(),
        ),
        ("word/document.xml", main.into_bytes()),
        ("word/settings.xml", settings.into_bytes()),
        ("word/media/image1.png", png.into_inner()),
    ])
}

/// A floating picture 96 x 48 px at the left of its column and the top of its paragraph.
fn picture(attrs: &str, wrap: &str) -> String {
    format!(
        r#"<w:r><w:drawing><wp:anchor {attrs}><wp:simplePos x="0" y="0"/><wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH><wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV><wp:extent cx="914400" cy="457200"/>{wrap}<wp:docPr id="1" name="Picture 1"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:blipFill><a:blip r:embed="rId5"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:anchor></w:drawing></w:r>"#
    )
}

fn box_content(text: &str) -> String {
    format!("<w:txbxContent><w:p><w:r><w:t>{text}</w:t></w:r></w:p></w:txbxContent>")
}

/// A yellow text box with a blue outline, 247 x 147 px at the left margin and the top of the
/// page, over the text.
fn dml_box(text: &str) -> String {
    format!(
        r#"<w:drawing><wp:anchor distT="0" distB="0" distL="0" distR="0" behindDoc="0"><wp:positionH relativeFrom="margin"><wp:posOffset>0</wp:posOffset></wp:positionH><wp:positionV relativeFrom="page"><wp:posOffset>0</wp:posOffset></wp:positionV><wp:extent cx="2360930" cy="1404620"/><wp:wrapNone/><wp:docPr id="7" name="Text Box 2"/><a:graphic><a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><wps:wsp><wps:cNvSpPr txBox="1"/><wps:spPr><a:prstGeom prst="rect"/><a:solidFill><a:srgbClr val="FFFF00"/></a:solidFill><a:ln w="9525"><a:solidFill><a:srgbClr val="0000FF"/></a:solidFill></a:ln></wps:spPr><wps:txbx>{}</wps:txbx><wps:bodyPr/></wps:wsp></a:graphicData></a:graphic></wp:anchor></w:drawing>"#,
        box_content(text)
    )
}

/// The same text box as Word writes it: DrawingML with its VML fallback.
fn paired_box(choice: &str, fallback: &str) -> String {
    format!(
        r##"<mc:AlternateContent><mc:Choice Requires="wps">{}</mc:Choice><mc:Fallback><w:pict><v:shape id="Text Box 2" type="#_x0000_t202" style="position:absolute;width:185.9pt" fillcolor="#0f0" strokecolor="black"><v:textbox>{}</v:textbox></v:shape></w:pict></mc:Fallback></mc:AlternateContent>"##,
        dml_box(choice),
        box_content(fallback)
    )
}

/// An intro, then a paragraph that holds a paired text box.
fn boxed() -> Vec<u8> {
    let host = format!(
        "{}<w:r>{}</w:r>",
        run("host"),
        paired_box("Choice text", "Fallback text")
    );
    package(&[para(&run("intro")), para(&host), sect("")].concat(), "")
}

// ------------------------------------------------------------------ helpers

/// The document, its canvas blocks and its pages.
fn open(bytes: Vec<u8>) -> (DocxDocument, CanvasDoc, PageLayout) {
    let docx = DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap();
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &docx, 600.0);
    let layout = paginate(&mut doc.fonts, &doc.blocks, &docx, MarkupView::NoMarkup);
    (docx, doc, layout)
}

fn laid(body: &[String], settings: &str) -> (DocxDocument, CanvasDoc, PageLayout) {
    open(package(&body.concat(), settings))
}

/// Block of a paragraph slice.
fn block(slice: &PageSlice) -> usize {
    match &slice.kind {
        PageSliceKind::Paragraph { block_idx, .. } => *block_idx,
        PageSliceKind::Table { .. } => panic!("a table slice"),
    }
}

fn bottom(slice: &PageSlice) -> i32 {
    slice.y_px + slice.h_px
}

/// The first page painted at 100%, and the canvas pixel of its top-left corner.
struct Painted {
    rgba: Vec<u8>,
    width: i32,
    origin: (i32, i32),
}

impl Painted {
    /// The pixel at `(x, y)` of the sheet.
    fn at(&self, x: i32, y: i32) -> [u8; 4] {
        let at = (((self.origin.1 + y) * self.width + self.origin.0 + x) * 4) as usize;
        self.rgba[at..at + 4].try_into().unwrap()
    }

    /// How many pixels of the rectangle `(x, y, w, h)` of the sheet `is` holds for.
    fn count(&self, (x, y, w, h): (i32, i32, i32, i32), is: impl Fn([u8; 4]) -> bool) -> usize {
        let points = (y..y + h).flat_map(|py| (x..x + w).map(move |px| (px, py)));
        points.filter(|&(px, py)| is(self.at(px, py))).count()
    }
}

fn paint(doc: &mut CanvasDoc, layout: &PageLayout) -> Painted {
    let vt = ViewportTransform::new((120, 80), (10, 20), false, 0);
    let view = PageView::new(&vt, layout, 100, 0);
    let mut rgba = Vec::new();
    paint_paginated_canvas(
        layout,
        doc,
        &mut SwashCache::new(),
        &view,
        (Focus::Paragraph(0), false),
        (CanvasLook::default(), PageMarks::default()),
        &mut rgba,
    );
    assert_eq!(rgba.len(), (vt.px_w * vt.px_h * 4) as usize);
    Painted {
        rgba,
        width: vt.px_w as i32,
        origin: view.to_canvas(0, 0),
    }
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

/// The contents of the first page of the PDF of the document.
fn pdf_page(doc: &mut CanvasDoc, docx: &DocxDocument) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.pdf");
    export_canvas_draft_to_pdf(&mut doc.fonts, &doc.blocks, docx, None, &path).unwrap();
    let all = streams(&fs::read(&path).unwrap());
    let mut pages = all.into_iter().filter(|s| s.starts_with("q "));
    pages.next().unwrap()
}

/// How many paths `contents` fills or strokes: rules, boxes and outlines, never text.
fn painted_paths(contents: &str) -> usize {
    let painted = |op: &&str| matches!(*op, "S" | "f" | "f*" | "B" | "B*");
    contents.split_whitespace().filter(painted).count()
}

/// How many times `contents` shows text.
fn shown_texts(contents: &str) -> usize {
    contents.matches("]TJ").count() + contents.matches(")Tj").count()
}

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

async fn post(app: &Router, token: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    send(app, request("POST", uri, token, Some(body))).await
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

/// A root holding a copy of the document with the text box under each of `names`.
fn root_with(names: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in names {
        fs::write(dir.path().join(name), boxed()).unwrap();
    }
    dir
}

fn main_xml(path: &Path) -> String {
    let doc = DocxDocument::open(path).unwrap();
    String::from_utf8(doc.read_part_bytes("word/document.xml").unwrap()).unwrap()
}

/// Runs one write over each interface on its own copy: `cli` are the arguments after the
/// file, `args` the fields MCP and HTTP take beside `path`. `true` when all three wrote,
/// `false` when all three refused.
async fn write_all(dir: &Path, cli: &[&str], tool: &str, route: &str, args: Value) -> bool {
    let handler = DocxMcp::new(PathScope::new(Some(dir)).unwrap());
    let (app, token) = hardened(dir, false);
    let with_path = |name: &str| {
        let mut args = args.clone();
        args["path"] = json!(name);
        args
    };
    let file = dir.join("cli.docx");
    let mut line = vec![cli[0], s(&file)];
    line.extend(&cli[1..]);
    let by_cli = docx(&line).status.success();
    let by_mcp = !tool_failed(&mcp_call(&handler, false, tool, with_path("mcp.docx")).await);
    let (status, body) = post(&app, &token, route, with_path("http.docx")).await;
    assert_eq!(by_cli, by_mcp, "{tool} {args}");
    assert_eq!(
        by_cli,
        status.is_success(),
        "{route} {args}: {status} {body}"
    );
    by_cli
}

const COPIES: [&str; 3] = ["cli.docx", "mcp.docx", "http.docx"];

// ------------------------------------------------------------------ columns

#[test]
fn two_columns_fill_left_then_right_with_a_break_a_rule_and_a_click_in_each() {
    let body = |cols: &str| {
        let split = [run("beta"), COLUMN_BREAK.to_string(), run("gamma")].concat();
        [
            para(&run("alpha one")),
            para(&split),
            para(&run("delta")),
            sect(cols),
        ]
    };
    let (docx, mut doc, layout) = laid(&body(TWO_RULED), "");
    assert_eq!(layout.pages.len(), 1);
    let page = &layout.pages[0];
    let (left, top, width, _) = page.content_rect_px;
    assert_eq!((left, top, width), (96, 96, 602));

    // alpha and beta on the left; the break takes gamma to the top of the right column
    let slices = &page.slices;
    assert_eq!(slices.iter().map(block).collect::<Vec<_>>(), [0, 1, 1, 2]);
    let [alpha, beta, gamma, delta] = &slices[..] else {
        panic!("four slices");
    };
    assert_eq!((alpha.x_px, alpha.y_px, beta.x_px), (left, top, left));
    assert!(beta.y_px >= bottom(alpha));
    assert_eq!((gamma.y_px, delta.x_px), (top, gamma.x_px));
    assert!(delta.y_px >= bottom(gamma));
    let [first, second] = page.column_bands[..] else {
        panic!("two columns: {:?}", page.column_bands);
    };
    assert_eq!((first.0, second.0), (left, gamma.x_px));
    assert_eq!(first.1, second.1, "columns of equal width");
    assert_eq!(alpha.w_px, first.1);
    assert!(first.0 + first.1 < second.0 && second.0 + second.1 <= left + width);

    // the line between them is in the middle of the gap, as tall as the taller column
    let tallest = slices.iter().map(bottom).max().unwrap();
    let [(rule_x, rule_top, rule_bottom)] = page.column_separators[..] else {
        panic!("one line: {:?}", page.column_separators);
    };
    assert_eq!((rule_top, rule_bottom), (top, tallest));
    assert_eq!(rule_x, (first.0 + first.1 + second.0) / 2);

    // the same height in each column is another paragraph
    let hit = |x: i32, y: i32| layout.hit_test_body(x, y, &doc.blocks).unwrap();
    let y = top + 4;
    let (on_left, on_right) = (hit(first.0 + 10, y), hit(second.0 + 10, y));
    assert_eq!(on_left.focus, Focus::Paragraph(0));
    assert_eq!(on_right.focus, Focus::Paragraph(1));
    let caret = layout.hit_to_caret_offset(on_right, &doc.blocks).unwrap();
    assert!(caret >= "beta\n".len(), "in gamma: {caret}");
    let caret = layout.hit_to_caret_offset(on_left, &doc.blocks).unwrap();
    assert!(caret < "alpha".len(), "in alpha: {caret}");
    let edge = layout.hit_to_caret_offset(hit(first.0, y), &doc.blocks);
    assert_eq!(edge, Some(0));
    // under the last line of a column the click goes to that column, and in the gap to a
    // paragraph rather than nowhere
    assert_eq!(hit(second.0 + 10, tallest - 1).focus, Focus::Paragraph(2));
    assert_eq!(hit(first.0 + 10, tallest - 1).focus, Focus::Paragraph(1));
    assert!(layout
        .hit_test_body(rule_x, y, &doc.blocks)
        .is_some_and(|h| h.page_index == 0));
    assert_eq!(layout.hit_test_body(left - 20, y, &doc.blocks), None);

    // the canvas and the PDF draw that line, and nothing else differs without it
    let ruled = paint(&mut doc, &layout);
    let ruled_pdf = pdf_page(&mut doc, &docx);
    let (plain_docx, mut plain_doc, plain_layout) = laid(&body(TWO), "");
    assert!(plain_layout.pages[0].column_separators.is_empty());
    assert_eq!(plain_layout.pages[0].slices, layout.pages[0].slices);
    let plain = paint(&mut plain_doc, &plain_layout);
    let differs = |x: i32, y: i32| ruled.at(x, y) != plain.at(x, y);
    for y in 0..page.height_px {
        for x in 0..page.width_px {
            let on_rule = x == rule_x && (rule_top..rule_bottom).contains(&y);
            assert_eq!(differs(x, y), on_rule, "({x}, {y})");
        }
    }
    let plain_pdf = pdf_page(&mut plain_doc, &plain_docx);
    assert_eq!(painted_paths(&plain_pdf), 0, "{plain_pdf}");
    assert_eq!(painted_paths(&ruled_pdf), 1, "{ruled_pdf}");
    assert_eq!(shown_texts(&ruled_pdf), shown_texts(&plain_pdf));
}

#[test]
fn columns_of_unequal_width_shape_each_paragraph_for_its_own_column() {
    let ends_column = [run("two"), COLUMN_BREAK.to_string()].concat();
    let body = [
        para(&run("one")),
        para(&ends_column),
        para(&run("three")),
        sect(UNEVEN),
    ];
    let (_, _, layout) = laid(&body, "");
    let page = &layout.pages[0];
    let left = page.content_rect_px.0;
    let columns: Vec<(i32, i32)> = page.column_bands.iter().map(|b| (b.0, b.1)).collect();
    assert_eq!(columns, [(left, 200), (left + 240, 333)]);
    assert!(page.column_separators.is_empty());
    let (one, three) = (&page.slices[0], page.slices.last().unwrap());
    assert_eq!((block(one), one.x_px, one.w_px), (0, left, 200));
    assert_eq!((block(three), three.x_px, three.w_px), (2, left + 240, 333));
}

#[test]
fn the_last_page_of_a_section_is_balanced_unless_the_document_says_not_to() {
    let lines: Vec<String> = (1..=6).map(|n| para(&run(&format!("line {n}")))).collect();
    let body = [lines.concat(), sect(TWO)];

    let (_, _, layout) = laid(&body, "");
    let page = &layout.pages[0];
    let (left, top, ..) = page.content_rect_px;
    let right = page.column_bands[1].0;
    let xs: Vec<i32> = page.slices.iter().map(|s| s.x_px).collect();
    assert_eq!(xs, [left, left, left, right, right, right]);
    assert_eq!(
        page.slices.iter().map(block).collect::<Vec<_>>(),
        [0, 1, 2, 3, 4, 5]
    );
    assert_eq!((page.slices[0].y_px, page.slices[3].y_px), (top, top));
    assert_eq!(bottom(&page.slices[2]), bottom(&page.slices[5]));
    assert_eq!(page.column_bands[0].3, bottom(&page.slices[2]));

    // <w:noColumnBalance/> leaves them in the first column
    let (docx, _, packed) = laid(&body, NO_BALANCE);
    assert!(docx.no_column_balance());
    let page = &packed.pages[0];
    assert!(page.slices.iter().all(|s| s.x_px == left));
    assert_eq!(page.slices.len(), 6);
    assert_eq!(page.column_bands[1].3, bottom(&page.slices[5]));
    assert!(bottom(&page.slices[5]) > bottom(&layout.pages[0].slices[5]));

    // one long paragraph is split between the columns by its lines
    let words = "balance these words across both columns ".repeat(12);
    let (_, doc, layout) = laid(&[para(&run(words.trim())), sect(TWO)], "");
    let page = &layout.pages[0];
    let [head, tail] = &page.slices[..] else {
        panic!("two slices: {:?}", page.slices);
    };
    let lines = layout.paras[&0].lines.len();
    assert!(lines >= 4, "{lines} lines");
    let ranges = |s: &PageSlice| match s.kind {
        PageSliceKind::Paragraph {
            line_start,
            line_end,
            is_first,
            ..
        } => (line_start, line_end, is_first),
        PageSliceKind::Table { .. } => panic!("a table slice"),
    };
    assert_eq!(ranges(head), (0, lines.div_ceil(2), true));
    assert_eq!(ranges(tail), (lines.div_ceil(2), lines, false));
    assert_eq!((head.x_px, tail.x_px, tail.y_px), (left, right, top));
    let line_h = layout.paras[&0].lines[0].height_px;
    assert!((head.h_px - tail.h_px).abs() <= line_h);
    // the caret at the end of the text is in the right column, and a click there finds it
    let CanvasBlock::Paragraph(p) = &doc.blocks[0] else {
        panic!("a paragraph");
    };
    let end = p.text().len();
    let caret = layout
        .caret_in_pages(Focus::Paragraph(0), end, &doc.blocks)
        .unwrap();
    assert!(caret.sheet_x_px >= right, "{caret:?}");
    let hit = layout
        .hit_test_body(right + 4, top + 4, &doc.blocks)
        .unwrap();
    let at = layout.hit_to_caret_offset(hit, &doc.blocks).unwrap();
    assert!(at > end / 3 && at < end, "{at} of {end}");

    // the same paragraph is not split when the document says not to balance
    let (_, _, packed) = laid(&[para(&run(words.trim())), sect(TWO)], NO_BALANCE);
    assert_eq!(packed.pages[0].slices.len(), 1);
}

// ------------------------------------------------------------------ floating drawings

const BARE: &str = r#"distT="0" distB="0" distL="0" distR="0""#;
const SPACED: &str = r#"distT="0" distB="95250" distL="0" distR="95250""#;

#[test]
fn a_picture_behind_the_text_is_under_it_and_one_in_front_is_over_it() {
    let body = |behind: &str| {
        let attrs = format!(r#"{BARE} behindDoc="{behind}""#);
        let host = [
            picture(&attrs, "<wp:wrapNone/>"),
            run("WWWWWWWWWWWW over the picture"),
        ];
        [para(&host.concat()), para(&run("next")), sect("")]
    };
    let (docx, mut doc, layout) = laid(&body("1"), "");
    let page = &layout.pages[0];
    let (left, top, width, _) = page.content_rect_px;
    let [float] = &page.floats[..] else {
        panic!("one float");
    };
    let rect = (left, top, 96, 48);
    assert_eq!(float.rect_px, rect);
    assert!(float.behind_doc && float.image.is_some() && !float.textbox);
    assert_eq!(
        float.image_part_path.as_deref(),
        Some("word/media/image1.png")
    );
    // the text is where it would be without the picture, which takes no line of its own
    let [host, next] = &page.slices[..] else {
        panic!("two slices");
    };
    assert_eq!((host.x_px, host.y_px, host.w_px), (left, top, width));
    assert_eq!(next.y_px, bottom(host));
    assert!(bottom(host) < top + 48);
    assert_eq!(layout.paras[&0].image_rects, [(0, host.h_px, 0, 0)]);

    let red = |px: [u8; 4]| px == RED;
    let under = paint(&mut doc, &layout);
    let inked = 96 * 48 - under.count(rect, red);
    assert!(inked > 40, "the text is painted on the picture: {inked}");
    assert!(under.count(rect, red) > 96 * 48 / 2);
    let under_pdf = pdf_page(&mut doc, &docx);

    let (docx, mut doc, layout) = laid(&body("0"), "");
    assert!(!layout.pages[0].floats[0].behind_doc);
    assert_eq!(layout.pages[0].slices, page.slices);
    let over = paint(&mut doc, &layout);
    assert_eq!(
        over.count(rect, red),
        96 * 48,
        "the picture covers the text"
    );
    let over_pdf = pdf_page(&mut doc, &docx);

    // the PDF draws the picture before the text, or after it
    let order = |pdf: &str| (pdf.find(" Do").unwrap(), pdf.find("BT").unwrap());
    let (image, text) = order(&under_pdf);
    assert!(image < text, "{under_pdf}");
    let (image, text) = order(&over_pdf);
    assert!(text < image, "{over_pdf}");
    assert_eq!(under_pdf.matches(" Do").count(), 1);
}

#[test]
fn text_goes_below_a_top_and_bottom_picture_and_beside_a_square_one() {
    let body = |wrap: &str| {
        let host = [
            picture(&format!(r#"{SPACED} behindDoc="0""#), wrap),
            run("host"),
        ];
        let mut body = vec![para(&host.concat())];
        body.extend((1..=4).map(|n| para(&run(&format!("after {n}")))));
        body.push(sect(""));
        body
    };
    let placed = |wrap: &str| {
        let (_, _, layout) = laid(&body(wrap), "");
        let page = &layout.pages[0];
        assert_eq!(page.floats[0].rect_px, (96, 96, 96, 48));
        let at = |s: &PageSlice| (s.x_px, s.y_px, s.w_px);
        page.slices.iter().map(at).collect::<Vec<_>>()
    };

    // nothing is beside it: every line is under the picture and the room it keeps
    let below = placed("<wp:wrapTopAndBottom/>");
    assert_eq!((below[0].0, below[0].2), (96, 602));
    assert_eq!(below[0].1, 96 + 48 + 10);
    assert!(below.windows(2).all(|pair| pair[0].1 < pair[1].1));

    // the lines that meet it are narrowed to its right; the ones under it are not
    let beside = placed(r#"<wp:wrapSquare wrapText="bothSides"/>"#);
    assert_eq!(beside[0], (96 + 96 + 10, 96, 602 - 106));
    assert_eq!((beside[1].0, beside[1].2), (96 + 96 + 10, 602 - 106));
    assert!(beside[1].1 < 96 + 48);
    let last = beside.last().unwrap();
    assert_eq!((last.0, last.2), (96, 602));
    assert!(last.1 >= 96 + 48 + 10, "{beside:?}");

    // text that may only pass on the left, where there is no room, starts under it
    let left_only = placed(r#"<wp:wrapSquare wrapText="left"/>"#);
    assert_eq!(left_only[0], (96, 96 + 48 + 10, 602));
    for wrap in ["wrapTight", "wrapThrough"] {
        let polygon = format!(
            r#"<wp:{wrap} wrapText="bothSides"><wp:wrapPolygon edited="0"><wp:start x="0" y="0"/><wp:lineTo x="21600" y="0"/></wp:wrapPolygon></wp:{wrap}>"#,
        );
        assert_eq!(placed(&polygon)[0], (202, 96, 496));
        assert_eq!(placed(&polygon.replace("bothSides", "left")), left_only);
    }
}

#[test]
fn a_text_box_written_twice_shows_its_text_once_on_the_canvas_and_in_the_pdf() {
    let with = |boxed: &str| {
        let host = format!("{}<w:r>{boxed}</w:r>", run("host"));
        [para(&host), sect("")]
    };
    let (docx, mut doc, layout) = laid(&with(&paired_box("Boxed words", "Fallback words")), "");
    let [float] = &layout.pages[0].floats[..] else {
        panic!("one float");
    };
    let rect = (96, 0, 247, 147);
    assert_eq!(float.rect_px, rect);
    assert!(float.textbox && float.image.is_none() && !float.behind_doc);
    assert_eq!(float.textbox_lines, ["Boxed words"]);
    assert_eq!(float.textbox_paras.len(), 1);
    assert_eq!(
        (float.fill_rgb, float.border_rgb),
        (Some([255, 255, 0]), Some([0, 0, 255]))
    );
    // the text of the box is no body text
    let CanvasBlock::Paragraph(host) = &doc.blocks[0] else {
        panic!("a paragraph");
    };
    assert_eq!(host.text(), "host");
    assert_eq!(layout.pages[0].slices.len(), 1);

    // the canvas: the outline, the fill, and the words once inside it
    let paired = paint(&mut doc, &layout);
    let paired_pdf = pdf_page(&mut doc, &docx);
    assert_eq!(paired.at(96, 0), [0, 0, 255, 255]);
    assert_eq!(paired.at(96 + 246, 146), [0, 0, 255, 255]);
    assert_eq!(paired.at(96 + 3, 3), [255, 255, 0, 255]);
    let inside = (97, 1, 245, 145);
    let ink = paired.count(inside, |px| px != [255, 255, 0, 255]);
    assert!(ink > 40, "{ink}");
    assert_eq!(
        paired.count((97, 60, 245, 86), |px| px != [255, 255, 0, 255]),
        0
    );

    // exactly what the box written once paints
    let (docx, mut doc, layout) = laid(&with(&dml_box("Boxed words")), "");
    assert_eq!(layout.pages[0].floats[0].textbox_lines, ["Boxed words"]);
    let single = paint(&mut doc, &layout);
    assert!(single.rgba == paired.rgba);
    let single_pdf = pdf_page(&mut doc, &docx);
    assert_eq!(shown_texts(&paired_pdf), shown_texts(&single_pdf));
    assert_eq!(painted_paths(&paired_pdf), painted_paths(&single_pdf));

    // and more than the page without it: one fill, four edges and the words
    let (docx, mut doc, layout) = laid(&with(""), "");
    assert!(layout.pages[0].floats.is_empty());
    let bare = paint(&mut doc, &layout);
    // above the line of the host paragraph, which the box covered, the sheet is blank
    let above = (97, 1, 245, 90);
    assert_eq!(bare.count(above, |px| px == [255, 255, 255, 255]), 245 * 90);
    assert!(bare.count(inside, |px| px != [255, 255, 255, 255]) > 20);
    let bare_pdf = pdf_page(&mut doc, &docx);
    assert_eq!(painted_paths(&bare_pdf), 0);
    assert_eq!(painted_paths(&paired_pdf), 5, "{paired_pdf}");
    assert!(shown_texts(&paired_pdf) > shown_texts(&bare_pdf));
}

// ------------------------------------------------------------------ interfaces

#[tokio::test]
async fn columns_are_set_the_same_over_cli_mcp_and_http() {
    let dir = root_with(&COPIES);
    let columns = |name: &str| {
        let doc = DocxDocument::open(dir.path().join(name)).unwrap();
        doc.page_setup().columns.clone()
    };
    let all = || {
        let [cli, mcp, http] = COPIES.map(columns);
        assert_eq!(cli, mcp);
        assert_eq!(cli, http);
        cli
    };
    assert!(all().is_default());

    let cli = ["columns", "--num", "2", "--sep", "--space-mm", "10"];
    let args = json!({ "num": 2, "sep": true, "space_twips": 567 });
    assert!(write_all(dir.path(), &cli, "edit/columns_set", "/api/columns", args).await);
    let two = all();
    assert_eq!(
        (two.num, two.equal_width, two.space_twips, two.sep),
        (2, true, 567, true)
    );
    for name in COPIES {
        assert!(main_xml(&dir.path().join(name)).contains(r#"<w:cols w:num="2""#));
    }

    let cli = [
        "columns",
        "--num",
        "2",
        "--widths-mm",
        "50,100",
        "--section",
        "0",
    ];
    let args = json!({ "num": 2, "widths_twips": [2835, 5669], "section_index": 0 });
    assert!(write_all(dir.path(), &cli, "edit/columns_set", "/api/columns", args).await);
    let uneven = all();
    assert!(!uneven.equal_width && !uneven.sep);
    let widths: Vec<(u32, u32)> = uneven
        .cols
        .iter()
        .map(|c| (c.width_twips, c.space_twips))
        .collect();
    assert_eq!(widths, [(2835, 720), (5669, 0)]);

    // refused alike, and nothing is written
    let before = COPIES.map(|name| fs::read(dir.path().join(name)).unwrap());
    let refused = [
        (vec!["columns", "--num", "13"], json!({ "num": 13 })),
        (vec!["columns", "--num", "0"], json!({ "num": 0 })),
        (
            vec!["columns", "--num", "3", "--widths-mm", "50,100"],
            json!({ "num": 3, "widths_twips": [2835, 5669] }),
        ),
        (
            vec!["columns", "--num", "2", "--section", "7"],
            json!({ "num": 2, "section_index": 7 }),
        ),
    ];
    for (cli, args) in refused {
        assert!(!write_all(dir.path(), &cli, "edit/columns_set", "/api/columns", args).await);
    }
    assert_eq!(
        COPIES.map(|name| fs::read(dir.path().join(name)).unwrap()),
        before
    );

    // back to one column, to another file
    let out = dir.path().join("one.docx");
    let result = cli_json(&[
        "columns",
        s(&dir.path().join("cli.docx")),
        "--num",
        "1",
        "-o",
        s(&out),
        "--json",
    ]);
    assert!(result["output"].as_str().unwrap().ends_with("one.docx"));
    assert_eq!(
        DocxDocument::open(&out).unwrap().page_setup().columns.num,
        1
    );
    assert_eq!(columns("cli.docx"), uneven);
}

#[tokio::test]
async fn text_boxes_are_listed_and_set_the_same_over_cli_mcp_and_http() {
    let dir = root_with(&COPIES);
    let list = || async {
        let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
        let (app, token) = hardened(dir.path(), false);
        let file = dir.path().join("cli.docx");
        let from_cli = cli_json(&["textbox", s(&file), "list", "--json"]);
        let from_mcp = mcp_ok(
            &handler,
            "inspect/list_textboxes",
            json!({ "path": "mcp.docx" }),
        )
        .await;
        let (status, from_http) = get(&app, &token, "/api/textboxes?path=http.docx").await;
        assert_eq!(status, StatusCode::OK, "{from_http}");
        assert_eq!(from_cli, from_mcp);
        assert_eq!(from_cli, from_http);
        from_cli
    };
    let listed = list().await;
    let boxes = listed["textboxes"].as_array().unwrap();
    assert_eq!(boxes.len(), 1);
    let b = &boxes[0];
    assert_eq!(
        (&b["target"], &b["anchor_path"]),
        (&json!(BOX_TARGET), &json!("/body/p[2]"))
    );
    assert_eq!(
        (&b["has_choice"], &b["has_fallback"]),
        (&json!(true), &json!(true))
    );
    assert_eq!(b["paragraphs"], json!(["Choice text"]));
    assert_eq!(b["fill_color"], json!("FFFF00"));
    let plain = docx(&["textbox", s(&dir.path().join("cli.docx")), "list"]);
    let plain = String::from_utf8(plain.stdout).unwrap();
    assert_eq!(
        plain.trim_end(),
        format!("{BOX_TARGET}\tdrawingml+vml\tChoice text")
    );

    let cli = [
        "textbox", "set", BOX_TARGET, "--text", "New one", "--text", "New two",
    ];
    let args = json!({ "target": BOX_TARGET, "paragraphs": ["New one", "New two"] });
    assert!(write_all(dir.path(), &cli, "edit/textbox_set", "/api/textbox", args).await);
    assert_eq!(
        list().await["textboxes"][0]["paragraphs"],
        json!(["New one", "New two"])
    );
    // the DrawingML and the VML copy both hold the new text, and neither the old one
    for name in COPIES {
        let xml = main_xml(&dir.path().join(name));
        assert_eq!(xml.matches("New one").count(), 2, "{name}: {xml}");
        assert_eq!(xml.matches("New two").count(), 2, "{name}");
        assert!(!xml.contains("Choice text") && !xml.contains("Fallback text"));
        assert!(xml.contains("<mc:Choice") && xml.contains("<mc:Fallback>"));
        assert!(xml.contains("host") && xml.contains("intro"));
    }

    // refused alike: a target that is no text box, and no text at all over the CLI
    let before = COPIES.map(|name| fs::read(dir.path().join(name)).unwrap());
    let cli = ["textbox", "set", "/body/p[1]/txbx[1]", "--text", "x"];
    let args = json!({ "target": "/body/p[1]/txbx[1]", "paragraphs": ["x"] });
    assert!(!write_all(dir.path(), &cli, "edit/textbox_set", "/api/textbox", args).await);
    let bare = docx(&[
        "textbox",
        s(&dir.path().join("cli.docx")),
        "set",
        BOX_TARGET,
    ]);
    assert!(!bare.status.success());
    assert_eq!(
        COPIES.map(|name| fs::read(dir.path().join(name)).unwrap()),
        before
    );

    // the pages of the saved document show the new text in the one box
    let (_, _, layout) = open(fs::read(dir.path().join("cli.docx")).unwrap());
    let floats = &layout.pages[0].floats;
    assert_eq!(floats.len(), 1);
    assert_eq!(floats[0].textbox_lines, ["New one", "New two"]);
}

#[tokio::test]
async fn read_only_reads_and_refuses_writes_and_root_keeps_every_path_inside() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    fs::create_dir(&root).unwrap();
    for at in [dir.path(), root.as_path()] {
        fs::write(at.join("doc.docx"), boxed()).unwrap();
    }
    let original = fs::read(root.join("doc.docx")).unwrap();
    let handler = DocxMcp::new(PathScope::new(Some(&root)).unwrap());
    let (read_tool, read_route) = ("inspect/list_textboxes", "/api/textboxes");
    let writes = [
        ("edit/columns_set", "/api/columns", json!({ "num": 2 })),
        (
            "edit/textbox_set",
            "/api/textbox",
            json!({ "target": BOX_TARGET, "paragraphs": ["changed"] }),
        ),
    ];
    let at = |args: &Value, key: &str, path: &str| {
        let mut args = args.clone();
        args[key] = json!(path);
        args
    };

    // read-only: the list is served, the write tools are hidden and refused
    let (app, token) = hardened(&root, true);
    let reply = mcp_call(&handler, true, read_tool, json!({ "path": "doc.docx" })).await;
    assert!(!tool_failed(&reply), "{reply}");
    let (status, body) = get(&app, &token, &format!("{read_route}?path=doc.docx")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} });
    let listed = handle_json_line(&list.to_string(), &mcp::config(true), &handler)
        .await
        .unwrap();
    let listed: Value = serde_json::from_str(&listed).unwrap();
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(names, ["docx_help", "docx_get", "docx_inspect"]);
    for (tool, route, args) in &writes {
        let args = at(args, "path", "doc.docx");
        let blocked = mcp_call(&handler, true, tool, args.clone()).await;
        assert!(tool_failed(&blocked), "{tool}: {blocked}");
        let (status, body) = post(&app, &token, route, args).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route}");
        assert!(body.to_string().contains("--read-only"), "{body}");
    }

    // a root: no path leaves it, for reading or for writing
    let (app, token) = hardened(&root, false);
    let outside = dir.path().join("doc.docx");
    for path in ["../doc.docx", s(&outside)] {
        let escaped = mcp_call(&handler, false, read_tool, json!({ "path": path })).await;
        assert!(escaped.to_string().contains("outside --root"), "{escaped}");
        let uri = format!("{read_route}?path={}", path.replace('\\', "/"));
        let (status, body) = get(&app, &token, &uri).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {body}");
    }
    let extra = json!({ "path": "doc.docx", "all": true });
    assert!(tool_failed(
        &mcp_call(&handler, false, read_tool, extra).await
    ));
    for (tool, route, args) in &writes {
        let inside = at(args, "path", "doc.docx");
        let escapes = [
            at(args, "path", "../doc.docx"),
            at(&inside, "output_path", "../out.docx"),
            at(&inside, "output_path", s(&dir.path().join("abs.docx"))),
        ];
        for args in escapes {
            let escaped = mcp_call(&handler, false, tool, args.clone()).await;
            assert!(
                escaped.to_string().contains("outside --root"),
                "{tool} {args}: {escaped}"
            );
            let (status, body) = post(&app, &token, route, args.clone()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{route} {args}: {body}");
        }
        let unknown = at(&inside, "extra", "x");
        assert!(tool_failed(&mcp_call(&handler, false, tool, unknown).await));
    }
    assert!(!dir.path().join("out.docx").exists() && !dir.path().join("abs.docx").exists());
    for at in [dir.path(), root.as_path()] {
        assert_eq!(fs::read(at.join("doc.docx")).unwrap(), original);
    }

    // inside the root both write, beside the file or to it
    let (tool, _, args) = &writes[0];
    let beside = at(&at(args, "path", "doc.docx"), "output_path", "two.docx");
    assert!(!tool_failed(&mcp_call(&handler, false, tool, beside).await));
    let two = DocxDocument::open(root.join("two.docx")).unwrap();
    assert_eq!(two.page_setup().columns.num, 2);
    let (_, route, args) = &writes[1];
    let (status, body) = post(&app, &token, route, at(args, "path", "doc.docx")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        main_xml(&root.join("doc.docx")).matches("changed").count(),
        2
    );
}
