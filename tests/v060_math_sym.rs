//! v0.6.0 equations and symbol characters end to end: the two-dimensional layout of an
//! equation, the equations of a paragraph on the pages of the print view and of the PDF,
//! `Alt+Q` on the canvas, `<w:sym>` characters as the text they show, and the equations listed,
//! inserted and set the same over CLI, MCP and HTTP with `--read-only` and `--root` enforced.

use std::{
    fs,
    path::Path,
    process::{Command as Process, Output},
};

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
    Router,
};
use bitefoundry_docx::{parse_latex, DocxDocument, OpcConfig};
use bitefoundry_mcp::handle_json_line;
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use bitefoundry_serve::{harden_router, HardenedServeConfig, ServeOptions};
use cosmic_text::FontSystem;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use docx_cli::{
    canvas::{
        layout::{CanvasBlock, CanvasDoc, Focus, MarkupView},
        math_layout::{glyph_safe_text, layout_equation, MathBox, MathDraw},
        paginate::{paginate, PageSheet, PageSliceKind},
        CanvasApp, CanvasLaunch, Prompt,
    },
    mcp::{self, DocxMcp},
    ops::{self, EquationAction, EquationEditParams, PathScope},
    serve,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

#[path = "support/mcp.rs"]
mod mcp_support;
use mcp_support::mcp_request;

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

// ------------------------------------------------------------------ fixtures

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;
const M: &str = r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math""#;
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const WML: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
const PAGE: &str = r#"<w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>"#;
/// a over b on a line of its own.
const FRACTION: &str = "<m:oMathPara><m:oMath><m:f><m:num><m:r><m:t>a</m:t></m:r></m:num><m:den><m:r><m:t>b</m:t></m:r></m:den></m:f></m:oMath></m:oMathPara>";
const EQUATION: &str = "/body/p[3]/math[1]";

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

fn t(text: &str) -> String {
    format!(r#"<w:r><w:t xml:space="preserve">{text}</w:t></w:r>"#)
}

fn sym(font: &str, code: &str) -> String {
    format!(r#"<w:r><w:sym w:font="{font}" w:char="{code}"/></w:r>"#)
}

/// A title, a line with a plus-minus and a times sign of the Symbol font and, with `wingdings`,
/// a check mark of Wingdings, a display fraction, and a last line. `protection` goes into the
/// settings.
fn memo(protection: &str, wingdings: bool) -> Vec<u8> {
    let check = match wingdings {
        true => sym("Wingdings", "F0FC"),
        false => String::new(),
    };
    let body = [
        format!("<w:p>{}</w:p>", t("Title")),
        format!(
            "<w:p>{}{}{}{}{}{check}</w:p>",
            t("Area 5 "),
            sym("Symbol", "F0B1"),
            t(" 2 by 3 "),
            sym("symbol", "B4"),
            t(" 4 ")
        ),
        format!("<w:p>{FRACTION}</w:p>"),
        format!("<w:p>{}</w:p>", t("Tail")),
        format!("<w:sectPr>{PAGE}</w:sectPr>"),
    ]
    .concat();
    let rels =
        |inner: &str| format!(r#"{HEAD}<Relationships xmlns="{RELS_NS}">{inner}</Relationships>"#);
    let rel = |id: &str, kind: &str, target: &str| {
        format!(r#"<Relationship Id="{id}" Type="{REL}/{kind}" Target="{target}"/>"#)
    };
    let types = format!(
        r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="{WML}.document.main+xml"/><Override PartName="/word/settings.xml" ContentType="{WML}.settings+xml"/></Types>"#
    );
    let main = format!(r#"{HEAD}<w:document {W} {M}><w:body>{body}</w:body></w:document>"#);
    let text = |s: String| s.into_bytes();
    zip(&[
        ("[Content_Types].xml", text(types)),
        (
            "_rels/.rels",
            text(rels(&rel("rId1", "officeDocument", "word/document.xml"))),
        ),
        (
            "word/_rels/document.xml.rels",
            text(rels(&rel("rId10", "settings", "settings.xml"))),
        ),
        ("word/document.xml", text(main)),
        (
            "word/settings.xml",
            text(format!("{HEAD}<w:settings {W}>{protection}</w:settings>")),
        ),
    ])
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

/// A root holding each of `names`, an unprotected memo.
fn root_with(names: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in names {
        fs::write(dir.path().join(name), memo("", true)).unwrap();
    }
    dir
}

/// What the three interfaces say of the same thing in the three copies, which must agree.
async fn read_all(dir: &Path, cli: &[&str], tool: &str, route: &str) -> Value {
    let handler = DocxMcp::new(PathScope::new(Some(dir)).unwrap());
    let (app, token) = hardened(dir, false);
    let file = dir.join("cli.docx");
    let from_cli = cli_json(&[cli[0], s(&file), cli[1], "--json"]);
    let from_mcp = mcp_ok(&handler, tool, json!({ "path": "mcp.docx" })).await;
    let (status, from_http) = get(&app, &token, &format!("{route}?path=http.docx")).await;
    assert_eq!(status, StatusCode::OK, "{route}: {from_http}");
    assert_eq!(from_cli, from_mcp, "{tool}");
    assert_eq!(from_cli, from_http, "{route}");
    from_cli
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

fn launch(doc: DocxDocument) -> CanvasApp {
    let launch = CanvasLaunch {
        path: None,
        author: "tester".to_string(),
        caps: TerminalGraphicsCaps {
            protocol: TerminalImageProtocol::Sixel,
            cell_px: (10, 20),
            cell_px_exact: true,
        },
        dirty: false,
        pending_edits: Vec::new(),
        hangul_mode: false,
        view_state: None,
    };
    CanvasApp::new(doc, launch, (110, 32))
}

fn open_memo(protection: &str) -> CanvasApp {
    launch(DocxDocument::from_bytes(memo(protection, true), OpcConfig::default()).unwrap())
}

fn press(app: &mut CanvasApp, code: KeyCode, mods: KeyModifiers) {
    app.handle_key(KeyEvent::new(code, mods));
}

fn type_str(app: &mut CanvasApp, text: &str) {
    for ch in text.chars() {
        let mods = if ch.is_uppercase() { SHIFT } else { NONE };
        press(app, KeyCode::Char(ch), mods);
    }
}

/// Opens the `Alt+Q` prompt, types `spec` and confirms it.
fn alt_q(app: &mut CanvasApp, spec: &str) {
    press(app, KeyCode::Char('q'), ALT);
    assert_eq!(app.prompt, Some(Prompt::Equation(String::new())));
    type_str(app, spec);
    press(app, KeyCode::Enter, NONE);
    assert_eq!(app.prompt, None);
}

/// `(display, latex)` of each equation of the document, in order.
fn equations(doc: &DocxDocument) -> Vec<(bool, &str)> {
    let all = doc.equations().iter();
    all.map(|e| (e.display, e.latex.as_str())).collect()
}

fn insert(path: &Path, target: &str, latex: &str, display: bool) {
    let params = EquationEditParams {
        action: EquationAction::Insert,
        target: target.to_string(),
        latex: Some(latex.to_string()),
        display,
        ..EquationEditParams::default()
    };
    ops::edit_equation(path, None, params).unwrap();
}

/// `(text, x, baseline, font size)` of each run of glyphs of `math`.
fn texts(math: &MathBox) -> Vec<(&str, f32, f32, f32)> {
    let mut out = Vec::new();
    for item in &math.items {
        if let MathDraw::Text {
            x,
            y_baseline,
            font_size_px,
            text,
        } = item
        {
            out.push((text.as_str(), *x, *y_baseline, *font_size_px));
        }
    }
    out
}

/// `(x0, y0, x1, y1)` of each rule of `math`.
fn rules(math: &MathBox) -> Vec<(f32, f32, f32, f32)> {
    let rule = |item: &MathDraw| match item {
        MathDraw::Line { x0, y0, x1, y1, .. } => Some((*x0, *y0, *x1, *y1)),
        MathDraw::Text { .. } => None,
    };
    math.items.iter().filter_map(rule).collect()
}

/// The run of glyphs of `math` that holds `needle`.
fn text_of<'a>(math: &'a MathBox, needle: &str) -> (&'a str, f32, f32, f32) {
    let found = texts(math).into_iter().find(|t| t.0.contains(needle));
    found.unwrap_or_else(|| panic!("no {needle} in {math:?}"))
}

fn laid_out(fonts: &mut FontSystem, latex: &str) -> MathBox {
    let math = layout_equation(fonts, &parse_latex(latex).unwrap(), 20.0);
    assert!(math.width_px > 0.0 && math.ascent_px > 0.0 && math.descent_px > 0.0);
    for (text, x, y, _) in texts(&math) {
        let inside = (-0.01..=math.width_px).contains(&x)
            && (-math.ascent_px..=math.descent_px).contains(&y);
        assert!(inside, "{latex}: {text} at {x}, {y} of {math:?}");
    }
    math
}

/// The first page of the document at `path` with the vertical extent, in sheet px, of the
/// slices of each of its body paragraphs.
fn first_page(path: &Path) -> (PageSheet, Vec<(i32, i32)>) {
    let docx = DocxDocument::open(path).unwrap();
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &docx, 600.0);
    let mut layout = paginate(&mut doc.fonts, &doc.blocks, &docx, MarkupView::NoMarkup);
    let page = layout.pages.remove(0);
    let mut spans = vec![(i32::MAX, i32::MIN); doc.blocks.len()];
    for slice in &page.slices {
        if let PageSliceKind::Paragraph { block_idx, .. } = slice.kind {
            let span = &mut spans[block_idx];
            *span = (span.0.min(slice.y_px), span.1.max(slice.y_px + slice.h_px));
        }
    }
    (page, spans)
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

/// The PDF of the document at `path`: the number of strokes its one page paints, and its
/// character maps in capitals.
fn pdf_of(path: &Path) -> (usize, String) {
    let pdf = path.with_extension("pdf");
    assert_eq!(ops::export_pdf(path, &pdf).unwrap().pages, 1);
    let all = streams(&fs::read(&pdf).unwrap());
    let page = all.iter().find(|s| s.starts_with("q ")).unwrap();
    let strokes = page.split_whitespace().filter(|op| *op == "S").count();
    (strokes, all.concat().to_ascii_uppercase())
}

// ------------------------------------------------------------------ layout

#[test]
fn a_fraction_scripts_a_root_and_a_matrix_are_laid_out_in_two_dimensions() {
    let mut fonts = FontSystem::new();

    // the bar of a fraction lies between its numerator and its denominator, and spans both
    let math = laid_out(&mut fonts, r"x = \frac{a + b}{c}");
    let (x, num, den) = (
        text_of(&math, "x"),
        text_of(&math, "a"),
        text_of(&math, "c"),
    );
    let bars = rules(&math);
    assert_eq!(bars.len(), 1, "{math:?}");
    let (x0, y0, x1, y1) = bars[0];
    assert_eq!(y0, y1, "the bar is level");
    assert!(num.2 < y0 && y0 < den.2, "{num:?} {y0} {den:?}");
    assert!(y0 < x.2, "the bar is above the baseline of the line");
    assert!(x0 <= num.1 && x0 <= den.1 && den.1 < x1 && num.1 < x1);
    assert!(x.1 < x0, "the fraction follows what is before it");
    assert_eq!((num.3, den.3, x.3), (17.0, 17.0, 20.0));
    assert!(math.ascent_px > 20.0 && math.descent_px > 10.0, "{math:?}");

    // a superscript is above the baseline and a subscript below it, both right of the base
    let math = laid_out(&mut fonts, "x_i^2");
    let (base, sub, sup) = (
        text_of(&math, "x"),
        text_of(&math, "i"),
        text_of(&math, "2"),
    );
    assert!(sup.2 < base.2 && base.2 < sub.2, "{sup:?} {base:?} {sub:?}");
    assert!(sup.1 > base.1 && sub.1 > base.1 && sup.1 == sub.1);
    assert_eq!((sup.3, sub.3), (14.0, 14.0));
    assert!(rules(&math).is_empty());

    // a radical is a hook of three strokes that runs into a rule over its body
    let math = laid_out(&mut fonts, r"\sqrt{x}");
    let (body, strokes) = (text_of(&math, "x"), rules(&math));
    assert_eq!(strokes.len(), 4, "{math:?}");
    for pair in strokes.windows(2) {
        assert_eq!(
            (pair[0].2, pair[0].3),
            (pair[1].0, pair[1].1),
            "{strokes:?}"
        );
    }
    let over = strokes[3];
    assert_eq!(over.1, over.3, "the overline is level");
    assert!(over.1 < body.2 - 0.7 * body.3, "{over:?} above {body:?}");
    assert!(over.0 < body.1 && body.1 + 0.4 * body.3 < over.2);
    assert!(strokes[..3].iter().all(|s| s.1 != s.3), "{strokes:?}");
    // the degree of a root is small, in the crook of the hook
    let cube = laid_out(&mut fonts, r"\sqrt[3]{x}");
    let (degree, body) = (text_of(&cube, "3"), text_of(&cube, "x"));
    assert!(degree.1 < body.1 && degree.2 < body.2 && degree.3 == 12.0);

    // the cells of a matrix stand in rows and columns between its delimiters
    let math = laid_out(&mut fonts, r"\begin{pmatrix} 1 & 2 \\ 3 & 4 \end{pmatrix}");
    let cell = |digit: &str| text_of(&math, digit);
    let (a, b, c, d) = (cell("1"), cell("2"), cell("3"), cell("4"));
    assert!(a.2 == b.2 && c.2 == d.2 && a.2 < c.2, "rows: {math:?}");
    assert!((a.1 - c.1).abs() < 5.0 && (b.1 - d.1).abs() < 5.0);
    assert!(a.1 + 10.0 < b.1 && c.1 + 10.0 < d.1, "columns: {math:?}");
    let (open, close) = (text_of(&math, "("), text_of(&math, ")"));
    assert!(open.1 < a.1.min(c.1) && close.1 > b.1.max(d.1));
    assert!(open.3 > 30.0 && open.3 == close.3, "as tall as the rows");

    // a sum is set large, with its limits at its right, above and below
    let math = laid_out(&mut fonts, r"\sum_{i=1}^{n} i");
    let (sub, sup) = (text_of(&math, "1"), text_of(&math, "n"));
    let sign = texts(&math)[0];
    assert!(sign.0 == "∑" || sign.0 == "Sum", "{sign:?}");
    assert_eq!(sign.3, 27.0);
    assert!(sup.2 < sub.2 && sign.1 < sub.1 && sub.1 == sup.1);
}

#[test]
fn a_character_no_font_has_is_spelled_in_ascii() {
    let ascii = |c: char| c.is_ascii();
    assert_eq!(glyph_safe_text("a∑b ≤ c", ascii), "aSumb <= c");
    assert_eq!(glyph_safe_text("∫∏±×≥≠", ascii), "IntProd+/-x>=!=");
    assert_eq!(glyph_safe_text("α", ascii), "?");
    assert_eq!(glyph_safe_text("a∑b ≤ c", |_| true), "a∑b ≤ c");
}

#[test]
fn the_equations_of_a_paragraph_are_on_its_page_below_its_text() {
    let dir = root_with(&["memo.docx"]);
    let path = dir.path().join("memo.docx");
    insert(&path, "/body/p[1]", "x^2", false);
    insert(&path, "/body/p[1]", r"\frac{1}{2}", true);
    let (page, spans) = first_page(&path);
    let (left, _, width, _) = page.content_rect_px;
    let [inline, display, fraction] = &page.equations[..] else {
        panic!("{} equations", page.equations.len());
    };
    assert_eq!(
        (inline.latex.as_str(), display.latex.as_str()),
        ("x^2", r"\frac{1}{2}")
    );
    assert!(!inline.display && display.display && fraction.display);
    for eq in &page.equations {
        let (x, _, w, h) = eq.rect_px;
        assert!(w > 0 && h > 0 && x >= left && x + w <= left + width);
        assert!(!eq.math_box.items.is_empty());
    }
    // an inline one starts at the left of its paragraph; a display one is centred
    assert_eq!(inline.rect_px.0, left);
    for eq in [display, fraction] {
        let centre = eq.rect_px.0 * 2 + eq.rect_px.2;
        assert!((centre - (left * 2 + width)).abs() <= 2, "{:?}", eq.rect_px);
    }
    // below the title, one after the other, inside the room the title takes
    let bottom = |eq: &docx_cli::canvas::paginate::PageEquation| eq.rect_px.1 + eq.rect_px.3;
    assert!(spans[0].0 < inline.rect_px.1 && bottom(inline) <= display.rect_px.1);
    assert_eq!(bottom(display), spans[0].1);
    assert!(spans[0].1 <= spans[1].0, "{spans:?}");
    // the fraction of the paragraph that holds nothing else is on the line of that paragraph
    assert_eq!(fraction.rect_px.1, spans[2].0);
    assert!(spans[1].1 <= fraction.rect_px.1 && bottom(fraction) <= spans[3].0);
    assert_eq!(bottom(fraction), spans[2].1);
}

// ------------------------------------------------------------------ canvas

#[test]
fn alt_q_adds_inline_and_display_equations_with_undo_and_saves_them() {
    let mut app = open_memo("");
    assert!(app.page_view().is_some());
    let plain = app.paint().to_vec();
    assert_eq!(equations(app.docx()), [(true, r"\frac{a}{b}")]);

    alt_q(&mut app, "x^2");
    assert_eq!(app.status, "Equation added: x^2");
    assert!(app.dirty());
    let one = [(false, "x^2"), (true, r"\frac{a}{b}")];
    assert_eq!(equations(app.docx()), one);
    assert_eq!(app.docx().equations()[0].para_path, "/body/p[1]");
    let changed = |a: &[u8], b: &[u8]| a.chunks(4).zip(b.chunks(4)).filter(|(a, b)| a != b).count();
    let with_one = app.paint().to_vec();
    assert!(changed(&with_one, &plain) > 20, "the sheet shows it");

    alt_q(&mut app, r"Display \sqrt{y}");
    let two = [(false, "x^2"), (true, r"\sqrt{y}"), (true, r"\frac{a}{b}")];
    assert_eq!(equations(app.docx()), two);
    assert!(changed(app.paint(), &with_one) > 20);

    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(equations(app.docx()), one);
    assert_eq!(changed(app.paint(), &with_one), 0);
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(equations(app.docx()), [(true, r"\frac{a}{b}")]);
    assert_eq!(changed(app.paint(), &plain), 0);
    press(&mut app, KeyCode::Char('y'), CTRL);
    press(&mut app, KeyCode::Char('y'), CTRL);
    assert_eq!(equations(app.docx()), two);

    // LaTeX that does not parse changes nothing, and neither does an empty prompt
    alt_q(&mut app, r"\frac{a");
    assert!(
        app.status.starts_with("Equation failed: "),
        "{}",
        app.status
    );
    assert_eq!(equations(app.docx()), two);
    alt_q(&mut app, "  ");
    assert_eq!(equations(app.docx()), two);

    let dir = tempfile::tempdir().unwrap();
    let saved = dir.path().join("math.docx");
    app.save(saved.clone());
    assert!(app.status.starts_with("Saved"), "{}", app.status);
    let reopened = DocxDocument::open(&saved).unwrap();
    assert_eq!(equations(&reopened), two);
    let xml = String::from_utf8(reopened.read_part_bytes("word/document.xml").unwrap()).unwrap();
    assert_eq!(xml.matches("<m:oMath>").count(), 3, "{xml}");
    assert_eq!(xml.matches("<m:oMathPara>").count(), 2);
    assert!(xml.contains("<m:rad>") && xml.contains("<m:sSup>") && xml.contains(FRACTION));
}

#[test]
fn alt_q_is_refused_by_every_protection_that_locks_the_text() {
    for edit in ["readOnly", "comments", "trackedChanges", "forms"] {
        let lock = format!(r#"<w:documentProtection w:edit="{edit}" w:enforcement="1"/>"#);
        let mut app = open_memo(&lock);
        press(&mut app, KeyCode::Char('q'), ALT);
        assert_eq!(app.prompt, None, "{edit}");
        assert!(
            app.status.starts_with("Protected document"),
            "{}",
            app.status
        );
        assert_eq!(equations(app.docx()), [(true, r"\frac{a}{b}")]);
        assert!(!app.dirty());
    }
}

#[test]
fn symbol_font_characters_read_as_the_characters_they_show() {
    let app = open_memo("");
    let line = app.doc.para_at(Focus::Paragraph(1)).unwrap().text();
    assert_eq!(line, "Area 5 ± 2 by 3 × 4 ✓");
    let shown: Vec<Option<char>> = app.docx().symbols().iter().map(|s| s.unicode).collect();
    assert_eq!(shown, [Some('±'), Some('×'), Some('✓')]);
    assert!(matches!(app.doc.blocks[1], CanvasBlock::Paragraph(_)));
}

// ------------------------------------------------------------------ PDF

#[test]
fn the_pdf_draws_the_rules_of_an_equation_and_keeps_its_text_and_the_symbols_readable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memo.docx");
    // no check mark: every character of this memo is in the fonts of a bare host
    fs::write(&path, memo("", false)).unwrap();
    let (bar, maps) = pdf_of(&path);
    assert_eq!(bar, 1, "the bar of the fraction");
    assert!(maps.contains("BEGINBF"), "no ToUnicode map");
    // the plus-minus and the times sign of the Symbol font are text a reader can copy
    for code in ["<00B1>", "<00D7>", "<0061>", "<0062>"] {
        assert!(maps.contains(code), "{code}");
    }
    assert!(!maps.contains("<0071>") && !maps.contains("<007A>"));

    insert(&path, "/body/p[1]", r"q = \frac{k + 7}{z}", true);
    insert(&path, "/body/p[4]", r"\sqrt{9}", false);
    // an operator that a host may have no glyph for never fails the export
    insert(
        &path,
        "/body/p[4]",
        r"\sum_{i=1}^{n} i \leq \int_0^1 f \neq \prod p",
        true,
    );
    let (strokes, maps) = pdf_of(&path);
    assert_eq!(
        strokes,
        1 + 1 + 4,
        "a bar more and the four strokes of the radical"
    );
    for code in ["<0071>", "<006B>", "<0037>", "<007A>", "<0039>"] {
        assert!(maps.contains(code), "{code}");
    }
}

// ------------------------------------------------------------------ interfaces

#[tokio::test]
async fn equations_are_listed_inserted_and_set_the_same_over_cli_mcp_and_http() {
    let dir = root_with(&COPIES);
    let (list, tool, route) = (
        ["equation", "list"],
        "inspect/list_equations",
        "/api/equations",
    );
    let (edit, post_to) = ("edit/equation_edit", "/api/equation");
    let listed = read_all(dir.path(), &list, tool, route).await;
    assert_eq!(
        listed,
        json!({ "equations": [{
            "target": EQUATION,
            "para_path": "/body/p[3]",
            "index": 0,
            "display": true,
            "latex": "\\frac{a}{b}",
            "nodes": [{ "frac": { "num": [{ "run": "a" }], "den": [{ "run": "b" }] } }]
        }] })
    );

    let cli = ["equation", "insert", "/body/p[1]", "--latex", "x^2"];
    let args = json!({ "action": "insert", "target": "/body/p[1]", "latex": "x^2" });
    assert!(write_all(dir.path(), &cli, edit, post_to, args).await);
    let cli = [
        "equation",
        "insert",
        "/body/p[4]",
        "--latex",
        "-b",
        "--display",
    ];
    let args =
        json!({ "action": "insert", "target": "/body/p[4]", "latex": "-b", "display": true });
    assert!(write_all(dir.path(), &cli, edit, post_to, args).await);
    let cli = ["equation", "set", EQUATION, "--latex", r"\sqrt{2}"];
    let args = json!({ "action": "set", "target": EQUATION, "latex": r"\sqrt{2}" });
    assert!(write_all(dir.path(), &cli, edit, post_to, args).await);

    let listed = read_all(dir.path(), &list, tool, route).await;
    let seen: Vec<(&str, bool, &str)> = listed["equations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            let text = |key: &str| e[key].as_str().unwrap();
            (text("target"), e["display"] == true, text("latex"))
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("/body/p[1]/math[1]", false, "x^2"),
            (EQUATION, true, r"\sqrt{2}"),
            ("/body/p[4]/math[1]", true, "-b"),
        ]
    );

    // LaTeX that does not parse, a paragraph and an equation that are not there
    let refused = [
        (
            ["equation", "insert", "/body/p[1]", "--latex", r"\frac{a"],
            "insert",
            "/body/p[1]",
            r"\frac{a",
        ),
        (
            ["equation", "insert", "/body/p[9]", "--latex", "x"],
            "insert",
            "/body/p[9]",
            "x",
        ),
        (
            ["equation", "set", "/body/p[1]/math[5]", "--latex", "x"],
            "set",
            "/body/p[1]/math[5]",
            "x",
        ),
    ];
    for (cli, action, target, latex) in refused {
        let args = json!({ "action": action, "target": target, "latex": latex });
        assert!(!write_all(dir.path(), &cli, edit, post_to, args).await);
    }
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    for args in [
        json!({ "path": "mcp.docx", "action": "set", "target": EQUATION, "latex": "x", "display": true }),
        json!({ "path": "mcp.docx", "action": "move", "target": EQUATION, "latex": "x" }),
        json!({ "path": "mcp.docx", "action": "set", "target": EQUATION }),
    ] {
        let reply = mcp_call(&handler, false, edit, args.clone()).await;
        assert!(tool_failed(&reply), "{args}: {reply}");
    }
    assert_eq!(read_all(dir.path(), &list, tool, route).await, listed);

    // -o writes beside the file, which stays as it was; without --json the list is lines
    let (file, out) = (dir.path().join("cli.docx"), dir.path().join("out.docx"));
    let before = fs::read(&file).unwrap();
    let line = [
        "equation",
        s(&file),
        "insert",
        "/body/p[2]",
        "--latex",
        "y_1",
        "-o",
        s(&out),
        "--json",
    ];
    assert_eq!(cli_json(&line)["output"], json!(s(&out)));
    assert_eq!(fs::read(&file).unwrap(), before);
    assert_eq!(DocxDocument::open(&out).unwrap().equations().len(), 4);
    let lines = docx(&["equation", s(&out), "list"]);
    let lines = String::from_utf8(lines.stdout).unwrap();
    assert_eq!(
        lines.lines().collect::<Vec<_>>(),
        [
            "/body/p[1]/math[1]\tinline\tx^2",
            "/body/p[2]/math[1]\tinline\ty_1",
            "/body/p[3]/math[1]\tdisplay\t\\sqrt{2}",
            "/body/p[4]/math[1]\tdisplay\t-b",
        ]
    );
}

#[tokio::test]
async fn read_only_lists_and_refuses_edits_and_root_keeps_every_path_inside() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    fs::create_dir(&root).unwrap();
    for at in [dir.path(), root.as_path()] {
        fs::write(at.join("memo.docx"), memo("", true)).unwrap();
    }
    let original = fs::read(root.join("memo.docx")).unwrap();
    let handler = DocxMcp::new(PathScope::new(Some(&root)).unwrap());
    let (tool, route) = ("inspect/list_equations", "/api/equations");
    let (edit, post_to) = ("edit/equation_edit", "/api/equation");
    let args = json!({ "action": "insert", "target": "/body/p[1]", "latex": "x^2" });
    let at = |args: &Value, key: &str, path: &str| {
        let mut args = args.clone();
        args[key] = json!(path);
        args
    };

    let (app, token) = hardened(&root, true);
    let reply = mcp_call(&handler, true, tool, json!({ "path": "memo.docx" })).await;
    assert!(!tool_failed(&reply), "{reply}");
    let (status, body) = get(&app, &token, &format!("{route}?path=memo.docx")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let inside = at(&args, "path", "memo.docx");
    let blocked = mcp_call(&handler, true, edit, inside.clone()).await;
    assert!(tool_failed(&blocked), "{blocked}");
    let (status, body) = post(&app, &token, post_to, inside.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.to_string().contains("--read-only"), "{body}");

    let (app, token) = hardened(&root, false);
    let outside = dir.path().join("memo.docx");
    for path in ["../memo.docx", s(&outside)] {
        let escaped = mcp_call(&handler, false, tool, json!({ "path": path })).await;
        assert!(escaped.to_string().contains("outside --root"), "{escaped}");
        let uri = format!("{route}?path={}", path.replace('\\', "/"));
        let (status, body) = get(&app, &token, &uri).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {body}");
    }
    let extra = json!({ "path": "memo.docx", "all": true });
    assert!(tool_failed(&mcp_call(&handler, false, tool, extra).await));
    let extra = at(&inside, "where", "end");
    assert!(tool_failed(&mcp_call(&handler, false, edit, extra).await));
    let escapes = [
        at(&args, "path", "../memo.docx"),
        at(&inside, "output_path", "../out.docx"),
        at(&inside, "output_path", s(&dir.path().join("abs.docx"))),
    ];
    for args in escapes {
        let escaped = mcp_call(&handler, false, edit, args.clone()).await;
        assert!(
            escaped.to_string().contains("outside --root"),
            "{args}: {escaped}"
        );
        let (status, body) = post(&app, &token, post_to, args.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{args}: {body}");
    }
    assert!(!dir.path().join("out.docx").exists() && !dir.path().join("abs.docx").exists());
    for at in [dir.path(), root.as_path()] {
        assert_eq!(fs::read(at.join("memo.docx")).unwrap(), original);
    }

    // inside the root both write, beside the file or to it
    let beside = at(&inside, "output_path", "math.docx");
    assert!(!tool_failed(&mcp_call(&handler, false, edit, beside).await));
    assert_eq!(
        DocxDocument::open(root.join("math.docx"))
            .unwrap()
            .equations()
            .len(),
        2
    );
    let (status, body) = post(&app, &token, post_to, inside).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        DocxDocument::open(root.join("memo.docx"))
            .unwrap()
            .equations()
            .len(),
        2
    );
}

#[tokio::test]
async fn replacing_password_protection_requires_explicit_force_even_when_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("memo.docx");
    let original = memo(
        r#"<w:documentProtection w:edit="readOnly" w:enforcement="0" w:hash="YWJjZA==" w:salt="ZGVmZw=="/>"#,
        false,
    );
    fs::write(&file, &original).unwrap();
    let scope = PathScope::new(Some(dir.path())).unwrap();
    let handler = DocxMcp::new(scope);
    let (app, token) = hardened(dir.path(), false);
    let args = json!({"path":"memo.docx","kind":"comments"});
    let reply = mcp_call(&handler, false, "edit/protection_set", args.clone()).await;
    assert!(
        tool_failed(&reply) && reply.to_string().contains("force_unprotect"),
        "{reply}"
    );
    let (status, body) = post(&app, &token, "/api/protection", args.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(fs::read(&file).unwrap(), original);
    let mut forced = args;
    forced["force_unprotect"] = json!(true);
    mcp_ok(&handler, "edit/protection_set", forced).await;
    assert_eq!(
        ops::properties(&file).unwrap()["protection"]["kind"],
        "comments"
    );
}
