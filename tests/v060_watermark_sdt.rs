//! v0.6.0 watermarks and content controls end to end: the watermark and the controls read and
//! set the same over CLI, MCP and HTTP with `--read-only` and `--root` enforced, the watermark
//! painted behind the pages of the canvas and of the PDF, and the controls of a form filled in
//! on the canvas while its text stays locked.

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
use bitefoundry_docx::{DocxDocument, OpcConfig, SdtKind};
use bitefoundry_mcp::handle_json_line;
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use bitefoundry_serve::{harden_router, HardenedServeConfig, ServeOptions};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use docx_cli::{
    canvas::{layout::Focus, CanvasApp, CanvasLaunch, Prompt},
    mcp::{self, DocxMcp},
    ops::{self, PathScope, WatermarkParams},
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

const CONTRACT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/contract_kr.docx"
);

// ------------------------------------------------------------------ fixtures

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;
const W14: &str = r#"xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml""#;
const DRAW: &str = r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture""#;
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const WML: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
const PAGE: &str = r#"<w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>"#;
const HEADER: &str = "word/header1.xml";
const LOGO: &str = "word/media/logo.png";
const PNG: [u8; 67] = [
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];
/// A logo and a line of text, as a letterhead holds them.
const HEADER_INNER: &str = r#"<w:p><w:r><w:drawing><wp:inline distT="0" distB="0" distL="0" distR="0"><wp:extent cx="952500" cy="317500"/><wp:docPr id="1" name="logo"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:nvPicPr><pic:cNvPr id="1" name="logo.png"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed="rId1"/></pic:blipFill><pic:spPr/></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r><w:r><w:t xml:space="preserve"> 사내 문서</w:t></w:r></w:p>"#;

const AGREE: &str = r#"<w:sdt><w:sdtPr><w:tag w:val="agree"/><w:id w:val="101"/><w14:checkbox><w14:checked w14:val="0"/><w14:checkedState w14:val="2612" w14:font="MS Gothic"/><w14:uncheckedState w14:val="2610" w14:font="MS Gothic"/></w14:checkbox></w:sdtPr><w:sdtContent><w:r><w:t>☐</w:t></w:r></w:sdtContent></w:sdt>"#;
const GRADE: &str = r#"<w:sdt><w:sdtPr><w:tag w:val="grade"/><w:id w:val="102"/><w:dropDownList><w:listItem w:displayText="Gold" w:value="gold"/><w:listItem w:displayText="Silver" w:value="silver"/></w:dropDownList></w:sdtPr><w:sdtContent><w:r><w:t>Silver</w:t></w:r></w:sdtContent></w:sdt>"#;
const SIGNED: &str = r#"<w:sdt><w:sdtPr><w:tag w:val="signed"/><w:id w:val="103"/><w:date w:fullDate="2026-01-02T00:00:00Z"><w:dateFormat w:val="yyyy-MM-dd"/><w:lid w:val="ko-KR"/><w:storeMappedDataAs w:val="dateTime"/><w:calendar w:val="gregorian"/></w:date></w:sdtPr><w:sdtContent><w:p><w:r><w:t>2026-01-02</w:t></w:r></w:p></w:sdtContent></w:sdt>"#;
const CUSTOMER: &str = r#"<w:sdt><w:sdtPr><w:alias w:val="고객명"/><w:tag w:val="customer"/><w:id w:val="104"/><w:text/></w:sdtPr><w:sdtContent><w:p><w:r><w:t>이름</w:t></w:r></w:p></w:sdtContent></w:sdt>"#;
const LOCKED: &str = r#"<w:sdt><w:sdtPr><w:tag w:val="locked"/><w:id w:val="105"/><w:lock w:val="contentLocked"/><w:text/></w:sdtPr><w:sdtContent><w:p><w:r><w:t>fixed</w:t></w:r></w:p></w:sdtContent></w:sdt>"#;
const BOUND: &str = r#"<w:sdt><w:sdtPr><w:tag w:val="bound"/><w:id w:val="106"/><w:dataBinding w:xpath="/root/name" w:storeItemID="{11111111-2222-3333-4444-555555555555}"/><w:text/></w:sdtPr><w:sdtContent><w:p><w:r><w:t>linked</w:t></w:r></w:p></w:sdtContent></w:sdt>"#;
const TARGETS: [&str; 6] = [
    "/body/p[2]/sdt[1]",
    "/body/p[3]/sdt[1]",
    "/body/sdt[1]",
    "/body/sdt[2]",
    "/body/sdt[3]",
    "/body/sdt[4]",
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

fn t(text: &str) -> String {
    format!(r#"<w:r><w:t xml:space="preserve">{text}</w:t></w:r>"#)
}

/// A two-page form under a letterhead: a checkbox and a list inside paragraphs, then a date, a
/// text, a locked and a data-bound control between them. `protection` goes into the settings.
fn form(protection: &str) -> Vec<u8> {
    form_in(protection, false)
}

/// [`form`], with `ascii` in ASCII alone: what a host without a Hangul font can still draw.
fn form_in(protection: &str, ascii: bool) -> Vec<u8> {
    let drawn = |xml: String| {
        if !ascii {
            return xml;
        }
        let xml = xml
            .replace(" 사내 문서", " Company Doc")
            .replace('☐', "[ ]");
        let xml = xml.replace("고객명", "Customer").replace("이름", "Name");
        assert!(xml.is_ascii(), "{xml}");
        xml
    };
    let body = [
        format!("<w:p>{}</w:p>", t("Form title")),
        format!("<w:p>{}{AGREE}</w:p>", t("Agree: ")),
        format!("<w:p>{}{GRADE}</w:p>", t("Grade: ")),
        [SIGNED, CUSTOMER, LOCKED, BOUND].concat(),
        format!(
            "<w:p><w:pPr><w:pageBreakBefore/></w:pPr>{}</w:p>",
            t("Second page")
        ),
        format!(r#"<w:sectPr><w:headerReference w:type="default" r:id="rId11"/>{PAGE}</w:sectPr>"#),
    ]
    .concat();
    let rels =
        |inner: &str| format!(r#"{HEAD}<Relationships xmlns="{RELS_NS}">{inner}</Relationships>"#);
    let rel = |id: &str, kind: &str, target: &str| {
        format!(r#"<Relationship Id="{id}" Type="{REL}/{kind}" Target="{target}"/>"#)
    };
    let types = format!(
        r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Override PartName="/word/document.xml" ContentType="{WML}.document.main+xml"/><Override PartName="/word/settings.xml" ContentType="{WML}.settings+xml"/><Override PartName="/word/header1.xml" ContentType="{WML}.header+xml"/></Types>"#
    );
    let main = drawn(format!(
        r#"{HEAD}<w:document {W} {W14} xmlns:r="{REL}"><w:body>{body}</w:body></w:document>"#
    ));
    let text = |s: String| s.into_bytes();
    zip(&[
        ("[Content_Types].xml", text(types)),
        (
            "_rels/.rels",
            text(rels(&rel("rId1", "officeDocument", "word/document.xml"))),
        ),
        (
            "word/_rels/document.xml.rels",
            text(rels(
                &[
                    rel("rId10", "settings", "settings.xml"),
                    rel("rId11", "header", "header1.xml"),
                ]
                .concat(),
            )),
        ),
        ("word/document.xml", text(main)),
        (
            "word/settings.xml",
            text(format!("{HEAD}<w:settings {W}>{protection}</w:settings>")),
        ),
        (
            HEADER,
            text(drawn(format!(
                r#"{HEAD}<w:hdr {W} xmlns:r="{REL}" {DRAW}>{HEADER_INNER}</w:hdr>"#
            ))),
        ),
        (
            "word/_rels/header1.xml.rels",
            text(rels(&rel("rId1", "image", "media/logo.png"))),
        ),
        (LOGO, PNG.to_vec()),
    ])
}

const FORMS: &str = r#"<w:documentProtection w:edit="forms" w:enforcement="1"/>"#;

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

/// A root holding `name`, an unprotected form.
fn root_with(names: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in names {
        fs::write(dir.path().join(name), form("")).unwrap();
    }
    dir
}

fn part(path: &Path, name: &str) -> Vec<u8> {
    DocxDocument::open(path)
        .unwrap()
        .read_part_bytes(name)
        .unwrap()
}

/// The letterhead is in the header as it was written, and the logo is the same picture.
fn assert_letterhead(path: &Path) {
    let header = String::from_utf8(part(path, HEADER)).unwrap();
    assert!(header.contains(HEADER_INNER), "{header}");
    assert_eq!(part(path, LOGO), PNG);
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

fn open_form(protection: &str) -> CanvasApp {
    launch(DocxDocument::from_bytes(form(protection), OpcConfig::default()).unwrap())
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

fn title(app: &CanvasApp) -> String {
    app.doc.para_at(Focus::Paragraph(0)).unwrap().text()
}

fn checked(doc: &DocxDocument) -> bool {
    matches!(doc.sdts()[0].kind, SdtKind::Checkbox { checked: true, .. })
}

fn mark_text(app: &CanvasApp) -> Option<&str> {
    app.docx().watermark().map(|mark| mark.text.as_str())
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

/// The PDF of the form once `mark` is its watermark: the raw file and its page contents. The
/// form is the ASCII one, so that every glyph is there whatever fonts the host has.
fn pdf_with(mark: Option<WatermarkParams>) -> (Vec<u8>, Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    let (doc, pdf) = (dir.path().join("form.docx"), dir.path().join("form.pdf"));
    fs::write(&doc, form_in("", true)).unwrap();
    if let Some(mark) = mark {
        ops::set_watermark(&doc, None, mark).unwrap();
    }
    assert_eq!(ops::export_pdf(&doc, &pdf).unwrap().pages, 2);
    let bytes = fs::read(&pdf).unwrap();
    let pages = streams(&bytes).into_iter().filter(|s| s.starts_with("q "));
    let pages = pages.collect();
    (bytes, pages)
}

/// The matrix of the first `cm` of a page: what is painted first is placed by it.
fn first_matrix(page: &str) -> Vec<f32> {
    let numbers = page[2..page.find(" cm").unwrap()].split(' ');
    numbers.map(|n| n.parse().unwrap()).collect()
}

// ------------------------------------------------------------------ watermark

#[tokio::test]
async fn a_watermark_is_set_replaced_and_cleared_the_same_over_cli_mcp_and_http() {
    let dir = root_with(&COPIES);
    let get = || {
        read_all(
            dir.path(),
            &["watermark", "get"],
            "inspect/get_watermark",
            "/api/watermark",
        )
    };
    assert_eq!(get().await, json!({ "watermark": null }));

    let set = ["watermark", "set", "CONFIDENTIAL"];
    let args = json!({ "text": "CONFIDENTIAL" });
    assert!(
        write_all(
            dir.path(),
            &set,
            "edit/watermark_set",
            "/api/watermark",
            args
        )
        .await
    );
    let mark = get().await["watermark"].clone();
    assert_eq!(mark["text"], "CONFIDENTIAL");
    assert_eq!(mark["color"], "C0C0C0");
    assert_eq!(
        (&mark["diagonal"], &mark["semitransparent"]),
        (&json!(true), &json!(true))
    );
    for name in COPIES {
        assert_letterhead(&dir.path().join(name));
    }

    // a second watermark replaces the first: there is one, level, opaque and blue
    let set = [
        "watermark",
        "set",
        "DRAFT",
        "--color",
        "#1f4e79",
        "--horizontal",
        "--opaque",
    ];
    let args =
        json!({ "text": "DRAFT", "color": "#1f4e79", "diagonal": false, "semitransparent": false });
    assert!(
        write_all(
            dir.path(),
            &set,
            "edit/watermark_set",
            "/api/watermark",
            args
        )
        .await
    );
    let mark = get().await["watermark"].clone();
    assert_eq!(mark["text"], "DRAFT");
    assert_eq!(mark["color"], "1F4E79");
    assert_eq!(
        (&mark["diagonal"], &mark["semitransparent"]),
        (&json!(false), &json!(false))
    );
    for name in COPIES {
        let header = String::from_utf8(part(&dir.path().join(name), HEADER)).unwrap();
        assert!(!header.contains("CONFIDENTIAL"), "{header}");
        assert_letterhead(&dir.path().join(name));
    }

    // neither text nor clear, both of them, an empty text and a colour that is none are refused
    let before = fs::read(dir.path().join("cli.docx")).unwrap();
    for (cli, args) in [
        (vec!["watermark", "set", " "], json!({ "text": " " })),
        (
            vec!["watermark", "set", "X", "--color", "blue"],
            json!({ "text": "X", "color": "blue" }),
        ),
        (
            vec!["watermark", "set", "X", "--section", "7"],
            json!({ "text": "X", "section_index": 7 }),
        ),
    ] {
        assert!(
            !write_all(
                dir.path(),
                &cli,
                "edit/watermark_set",
                "/api/watermark",
                args
            )
            .await
        );
    }
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    for args in [
        json!({ "path": "mcp.docx" }),
        json!({ "path": "mcp.docx", "text": "X", "clear": true }),
        json!({ "path": "mcp.docx", "text": "X", "angle": 30 }),
    ] {
        let reply = mcp_call(&handler, false, "edit/watermark_set", args).await;
        assert!(tool_failed(&reply), "{reply}");
    }
    assert_eq!(fs::read(dir.path().join("cli.docx")).unwrap(), before);

    let clear = ["watermark", "clear"];
    let args = json!({ "clear": true });
    assert!(
        write_all(
            dir.path(),
            &clear,
            "edit/watermark_set",
            "/api/watermark",
            args
        )
        .await
    );
    assert_eq!(get().await, json!({ "watermark": null }));
    for name in COPIES {
        assert_letterhead(&dir.path().join(name));
    }
}

#[test]
fn alt_2_sets_and_clears_the_watermark_with_undo_and_paints_it_on_the_sheet() {
    let mut app = open_form("");
    assert!(app.page_view().is_some());
    let plain = app.paint().to_vec();
    let place = (app.focus(), app.caret());

    press(&mut app, KeyCode::Char('2'), ALT);
    assert_eq!(app.prompt, Some(Prompt::Watermark(String::new())));
    type_str(&mut app, "CONFIDENTIAL");
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(app.prompt, None);
    assert_eq!(app.status, "Watermark set: CONFIDENTIAL");
    assert_eq!(mark_text(&app), Some("CONFIDENTIAL"));
    assert!(app.dirty());
    assert_eq!(
        (app.focus(), app.caret()),
        place,
        "the watermark moves nothing"
    );

    // the sheet has the pale letters on it, and nothing else of it changed size
    let marked = app.paint().to_vec();
    assert_eq!(marked.len(), plain.len());
    let changed = |a: &[u8], b: &[u8]| a.chunks(4).zip(b.chunks(4)).filter(|(a, b)| a != b).count();
    assert!(
        changed(&marked, &plain) > 500,
        "{}",
        changed(&marked, &plain)
    );

    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(mark_text(&app), None);
    assert_eq!(
        changed(app.paint(), &plain),
        0,
        "undo takes the letters off the sheet"
    );
    press(&mut app, KeyCode::Char('y'), CTRL);
    assert_eq!(mark_text(&app), Some("CONFIDENTIAL"));
    assert_eq!(changed(app.paint(), &marked), 0);

    // a level, opaque, red one is other pixels
    press(&mut app, KeyCode::Char('2'), ALT);
    assert_eq!(
        app.prompt,
        Some(Prompt::Watermark("CONFIDENTIAL".to_string()))
    );
    type_str(&mut app, " #B91C1C horizontal opaque");
    press(&mut app, KeyCode::Enter, NONE);
    let mark = app.docx().watermark().unwrap();
    assert_eq!(
        (mark.text.as_str(), mark.color.as_deref()),
        ("CONFIDENTIAL", Some("B91C1C"))
    );
    assert!(!mark.diagonal && !mark.semitransparent);
    assert!(changed(app.paint(), &marked) > 500);

    // saved with the letterhead as it was
    let dir = tempfile::tempdir().unwrap();
    let saved = dir.path().join("marked.docx");
    app.save(saved.clone());
    assert!(app.status.starts_with("Saved"), "{}", app.status);
    let reopened = DocxDocument::open(&saved).unwrap();
    assert_eq!(reopened.watermark().unwrap().text, "CONFIDENTIAL");
    assert_letterhead(&saved);

    press(&mut app, KeyCode::Char('2'), ALT);
    for _ in 0.."CONFIDENTIAL #B91C1C horizontal opaque".len() {
        press(&mut app, KeyCode::Backspace, NONE);
    }
    type_str(&mut app, "clear");
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(app.status, "Watermark cleared");
    assert_eq!(mark_text(&app), None);
    assert_eq!(changed(app.paint(), &plain), 0);
}

#[test]
fn the_pdf_paints_the_watermark_first_on_every_page_turned_and_translucent() {
    let (plain, plain_pages) = pdf_with(None);
    assert_eq!(plain_pages.len(), 2);
    assert!(!find(&plain, b"/ca 0.45").is_some());

    let (pdf, pages) = pdf_with(Some(WatermarkParams {
        text: Some("CONFIDENTIAL".to_string()),
        ..WatermarkParams::default()
    }));
    assert_eq!(pages.len(), 2);
    assert!(find(&pdf, b"/ca 0.45").is_some(), "no translucent fill");
    for (page, before) in pages.iter().zip(&plain_pages) {
        // turned 45 degrees about the middle of an A4 page, in the grey of the watermark
        let matrix = first_matrix(page);
        let near = |a: f32, b: f32| (a - b).abs() < 0.01;
        let half = std::f32::consts::FRAC_1_SQRT_2;
        let turn = [half, half, half, -half, 297.65, 420.95];
        assert!(
            matrix.iter().zip(turn).all(|(a, b)| near(*a, b)),
            "{matrix:?}"
        );
        let first = &page[..page.find("\nQ\n").unwrap()];
        assert!(
            first.contains(" gs 0.7529412 0.7529412 0.7529412 rg"),
            "{first}"
        );
        // and everything the page had follows it unchanged in place
        let rest = &page[first.len() + 3..];
        let moved = |s: &str| s.matches(" Tm").count();
        assert_eq!(moved(rest), moved(before));
        assert_eq!(first_matrix(rest), first_matrix(before));
    }
    // the letters are in a font of the file and map back to their text, so it can be found
    let letters: String = "CONFIDETAL"
        .chars()
        .zip(1..)
        .map(|(ch, glyph)| format!("<{glyph:04X}> <{:04X}>\n", ch as u32))
        .collect();
    let maps = streams(&pdf);
    assert!(maps.iter().any(|map| map.contains(&letters)), "{letters}");
    assert!(!streams(&plain).iter().any(|map| map.contains(&letters)));

    let (pdf, pages) = pdf_with(Some(WatermarkParams {
        text: Some("CONFIDENTIAL".to_string()),
        color: Some("B91C1C".to_string()),
        diagonal: Some(false),
        semitransparent: Some(false),
        ..WatermarkParams::default()
    }));
    assert!(!find(&pdf, b"/ca 0.45").is_some());
    for page in &pages {
        let matrix = first_matrix(page);
        assert_eq!(matrix[..4], [1.0, 0.0, 0.0, -1.0], "{page}");
        assert!(
            page[..page.find("\nQ\n").unwrap()].contains(" rg"),
            "{page}"
        );
    }
}

// ------------------------------------------------------------------ content controls

#[tokio::test]
async fn controls_are_listed_and_set_the_same_over_cli_mcp_and_http() {
    let dir = root_with(&COPIES);
    let list = || read_all(dir.path(), &["sdt", "list"], "inspect/list_sdt", "/api/sdt");
    let listed = list().await;
    let targets: Vec<&str> = listed["sdts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["target"].as_str().unwrap())
        .collect();
    assert_eq!(targets, TARGETS);

    let sets = [
        (
            vec!["sdt", "set", TARGETS[0], "--checked", "true"],
            json!({ "selector": TARGETS[0], "checked": true }),
        ),
        (
            vec!["sdt", "set", "tag:grade", "--dropdown", "gold"],
            json!({ "selector": "tag:grade", "dropdown": "gold" }),
        ),
        (
            vec!["sdt", "set", "id:103", "--date", "2026-12-07"],
            json!({ "selector": "id:103", "date": "2026-12-07" }),
        ),
        (
            vec!["sdt", "set", "tag:customer", "--text", "홍길동"],
            json!({ "selector": "tag:customer", "text": "홍길동" }),
        ),
    ];
    for (cli, args) in sets {
        assert!(
            write_all(dir.path(), &cli, "edit/sdt_set", "/api/sdt", args).await,
            "{cli:?}"
        );
    }
    let listed = list().await;
    assert_ne!(listed, Value::Null);
    for name in COPIES {
        let doc = DocxDocument::open(dir.path().join(name)).unwrap();
        let shown: Vec<&str> = doc.sdts().iter().map(|c| c.text.as_str()).collect();
        assert_eq!(
            shown,
            ["☒", "Gold", "2026-12-07", "홍길동", "fixed", "linked"],
            "{name}"
        );
        assert!(checked(&doc));
        assert_letterhead(&dir.path().join(name));
    }

    // a locked control, a data-bound one, an item the list has not, a value of the wrong kind,
    // two values at once and a control that is not there: refused, and nothing is written
    let before: Vec<Vec<u8>> = COPIES
        .iter()
        .map(|n| fs::read(dir.path().join(n)).unwrap())
        .collect();
    let refused = [
        (
            vec!["sdt", "set", "tag:locked", "--text", "x"],
            json!({ "selector": "tag:locked", "text": "x" }),
        ),
        (
            vec!["sdt", "set", "tag:bound", "--text", "x"],
            json!({ "selector": "tag:bound", "text": "x" }),
        ),
        (
            vec!["sdt", "set", "tag:grade", "--dropdown", "bronze"],
            json!({ "selector": "tag:grade", "dropdown": "bronze" }),
        ),
        (
            vec!["sdt", "set", "tag:agree", "--text", "x"],
            json!({ "selector": "tag:agree", "text": "x" }),
        ),
        (
            vec![
                "sdt",
                "set",
                "tag:agree",
                "--checked",
                "true",
                "--text",
                "x",
            ],
            json!({ "selector": "tag:agree", "checked": true, "text": "x" }),
        ),
        (
            vec!["sdt", "set", "tag:nobody", "--text", "x"],
            json!({ "selector": "tag:nobody", "text": "x" }),
        ),
    ];
    for (cli, args) in refused {
        assert!(
            !write_all(dir.path(), &cli, "edit/sdt_set", "/api/sdt", args).await,
            "{cli:?}"
        );
    }
    let after: Vec<Vec<u8>> = COPIES
        .iter()
        .map(|n| fs::read(dir.path().join(n)).unwrap())
        .collect();
    assert!(after == before, "a refused value changed a file");
}

#[test]
fn a_form_takes_its_controls_from_the_keyboard_and_keeps_its_text_locked() {
    let mut app = open_form(FORMS);
    assert!(app.ribbon_snapshot().lock_badge.as_deref() == Some("LOCK:FORM"));
    let blocked = "Protected document (forms): editing blocked";
    type_str(&mut app, "x ");
    assert_eq!(app.status, blocked);
    press(&mut app, KeyCode::Char('2'), ALT);
    assert_eq!((app.status.as_str(), &app.prompt), (blocked, &None));
    assert_eq!(title(&app), "Form title");
    assert!(!app.dirty() && app.control_focus().is_none());

    // Alt+4 gives the first control the keyboard: Space turns the checkbox, and types nothing
    press(&mut app, KeyCode::Char('4'), ALT);
    assert_eq!(app.control_focus(), Some(0));
    assert!(
        app.status.starts_with("Control 1/6: checkbox \"agree\""),
        "{}",
        app.status
    );
    press(&mut app, KeyCode::Char(' '), NONE);
    assert!(checked(app.docx()) && app.dirty(), "{}", app.status);
    type_str(&mut app, "x");
    assert_eq!(title(&app), "Form title");
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert!(!checked(app.docx()));
    press(&mut app, KeyCode::Enter, NONE);
    assert!(checked(app.docx()));

    // Down and Tab go on: the list takes its next item, the date and the text ask for theirs
    press(&mut app, KeyCode::Down, NONE);
    assert_eq!(app.control_focus(), Some(1));
    press(&mut app, KeyCode::Char(' '), NONE);
    assert_eq!(app.docx().sdts()[1].text, "Gold");
    press(&mut app, KeyCode::Tab, NONE);
    press(&mut app, KeyCode::Enter, NONE);
    let asked = Prompt::SdtValue {
        selector: TARGETS[2].to_string(),
        value: "2026-01-02".to_string(),
    };
    assert_eq!(app.prompt, Some(asked));
    for _ in 0..2 {
        press(&mut app, KeyCode::Backspace, NONE);
    }
    type_str(&mut app, "09");
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(app.docx().sdts()[2].text, "2026-01-09");
    press(&mut app, KeyCode::Up, NONE);
    press(&mut app, KeyCode::Up, NONE);
    assert_eq!(app.control_focus(), Some(0));

    // saved, the form is still a form
    let dir = tempfile::tempdir().unwrap();
    let saved = dir.path().join("filled.docx");
    app.save(saved.clone());
    assert!(app.status.starts_with("Saved"), "{}", app.status);
    let reopened = DocxDocument::open(&saved).unwrap();
    assert!(checked(&reopened));
    let settings = String::from_utf8(part(&saved, "word/settings.xml")).unwrap();
    assert!(settings.contains(FORMS), "{settings}");
    assert!(launch(reopened).ribbon_snapshot().lock_badge.as_deref() == Some("LOCK:FORM"));

    // Esc gives the keyboard back to the text, which is as locked as it was
    press(&mut app, KeyCode::Esc, NONE);
    assert_eq!(app.control_focus(), None);
    type_str(&mut app, " ");
    assert_eq!(app.status, blocked);
    assert_eq!(title(&app), "Form title");
}

#[test]
fn space_types_a_space_wherever_no_control_has_the_keyboard() {
    let mut app = open_form("");
    press(&mut app, KeyCode::End, NONE);
    type_str(&mut app, " a");
    assert_eq!(title(&app), "Form title a");
    press(&mut app, KeyCode::Char('4'), ALT);
    assert_eq!(app.control_focus(), Some(0));
    press(&mut app, KeyCode::Char(' '), NONE);
    assert!(checked(app.docx()));
    press(&mut app, KeyCode::Esc, NONE);
    assert_eq!(app.control_focus(), None);
    type_str(&mut app, " b");
    assert_eq!(
        app.doc
            .para_at(app.focus())
            .unwrap()
            .text()
            .matches(" b")
            .count(),
        1
    );
    assert!(
        checked(app.docx()),
        "the space went to the text, not to the checkbox"
    );

    let mut app = launch(DocxDocument::open(CONTRACT).unwrap());
    press(&mut app, KeyCode::Char('4'), ALT);
    assert_eq!(app.status, "No content controls in document");
    assert_eq!(app.control_focus(), None);
}

// ------------------------------------------------------------------ read-only and root

#[tokio::test]
async fn read_only_reads_and_refuses_writes_and_root_keeps_every_path_inside() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    fs::create_dir(&root).unwrap();
    for at in [dir.path(), root.as_path()] {
        fs::write(at.join("form.docx"), form("")).unwrap();
    }
    let original = fs::read(root.join("form.docx")).unwrap();
    let handler = DocxMcp::new(PathScope::new(Some(&root)).unwrap());
    let reads = [
        ("inspect/list_sdt", "/api/sdt"),
        ("inspect/get_watermark", "/api/watermark"),
    ];
    let writes = [
        (
            "edit/sdt_set",
            "/api/sdt",
            json!({ "selector": "tag:agree", "checked": true }),
        ),
        (
            "edit/watermark_set",
            "/api/watermark",
            json!({ "text": "CONFIDENTIAL" }),
        ),
    ];
    let at = |args: &Value, key: &str, path: &str| {
        let mut args = args.clone();
        args[key] = json!(path);
        args
    };

    let (app, token) = hardened(&root, true);
    for (tool, route) in reads {
        let reply = mcp_call(&handler, true, tool, json!({ "path": "form.docx" })).await;
        assert!(!tool_failed(&reply), "{tool}: {reply}");
        let (status, body) = get(&app, &token, &format!("{route}?path=form.docx")).await;
        assert_eq!(status, StatusCode::OK, "{route}: {body}");
    }
    for (tool, route, args) in &writes {
        let args = at(args, "path", "form.docx");
        let blocked = mcp_call(&handler, true, tool, args.clone()).await;
        assert!(tool_failed(&blocked), "{tool}: {blocked}");
        let (status, body) = post(&app, &token, route, args).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route}");
        assert!(body.to_string().contains("--read-only"), "{body}");
    }

    let (app, token) = hardened(&root, false);
    let outside = dir.path().join("form.docx");
    for (tool, route) in reads {
        for path in ["../form.docx", s(&outside)] {
            let escaped = mcp_call(&handler, false, tool, json!({ "path": path })).await;
            assert!(
                escaped.to_string().contains("outside --root"),
                "{tool}: {escaped}"
            );
            let uri = format!("{route}?path={}", path.replace('\\', "/"));
            let (status, body) = get(&app, &token, &uri).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {body}");
        }
        let extra = json!({ "path": "form.docx", "all": true });
        assert!(tool_failed(&mcp_call(&handler, false, tool, extra).await));
    }
    for (tool, route, args) in &writes {
        let escapes = [
            at(args, "path", "../form.docx"),
            at(&at(args, "path", "form.docx"), "output_path", "../out.docx"),
            at(
                &at(args, "path", "form.docx"),
                "output_path",
                s(&dir.path().join("abs.docx")),
            ),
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
    }
    assert!(!dir.path().join("out.docx").exists() && !dir.path().join("abs.docx").exists());
    for at in [dir.path(), root.as_path()] {
        assert_eq!(fs::read(at.join("form.docx")).unwrap(), original);
    }

    // inside the root both write, to the file or beside it
    let (tool, route, args) = &writes[0];
    let beside = at(&at(args, "path", "form.docx"), "output_path", "filled.docx");
    assert!(!tool_failed(&mcp_call(&handler, false, tool, beside).await));
    assert!(checked(
        &DocxDocument::open(root.join("filled.docx")).unwrap()
    ));
    let (status, body) = post(&app, &token, route, at(args, "path", "form.docx")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(checked(
        &DocxDocument::open(root.join("form.docx")).unwrap()
    ));
}
