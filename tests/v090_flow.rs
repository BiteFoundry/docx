//! v0.9.0 paragraph flow: keepNext, keepLines and widowControl decide where pages and columns
//! break, on a canvas paragraph as on a loaded one, and `docx set`, MCP, HTTP and batch write
//! the three.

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
use bitefoundry_docx::{BodyBlock, DocxDocument, EditOptions, OpcConfig, StyledRunInput};
use bitefoundry_mcp::handle_json_line;
use bitefoundry_serve::{harden_router, HardenedServeConfig, ServeOptions};
use cosmic_text::FontSystem;
use docx_cli::{
    canvas::{
        layout::{diff_to_edits, CanvasDoc, Focus, MarkupView, ParaFlow, SavedBaseline},
        paginate::{paginate, PageLayout, PageSliceKind},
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
const NS: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture""#;
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const WML: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
/// A4 with one inch margins.
const PAGE: &str = r#"<w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>"#;
const TWO: &str = r#"<w:cols w:num="2" w:space="720"/>"#;
const KEEP_NEXT: &str = "<w:keepNext/>";
const KEEP_LINES: &str = "<w:keepLines/>";
const NO_WIDOW: &str = r#"<w:widowControl w:val="0"/>"#;
/// A floating picture over the text, 96 x 48 px at the top left of its paragraph.
const PICTURE: &str = r#"<w:r><w:drawing><wp:anchor distT="0" distB="0" distL="0" distR="0" behindDoc="0"><wp:simplePos x="0" y="0"/><wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH><wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV><wp:extent cx="914400" cy="457200"/><wp:wrapNone/><wp:docPr id="1" name="Picture 1"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:blipFill><a:blip r:embed="rId5"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:anchor></w:drawing></w:r>"#;
const BOOKMARK: &str = r#"<w:bookmarkStart w:id="1" w:name="mark"/><w:bookmarkEnd w:id="1"/>"#;
const TABLE: &str = r#"<w:tbl><w:tblGrid><w:gridCol w:w="9000"/></w:tblGrid><w:tr><w:tc><w:p><w:r><w:t>cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#;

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

/// A document whose body is `body` and then an A4 section with `cols`, with a picture as `rId5`.
fn package(body: &str, cols: &str) -> Vec<u8> {
    let mut png = Cursor::new(Vec::new());
    image::RgbImage::from_pixel(8, 4, image::Rgb([200, 30, 30]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let rels = |id: &str, kind: &str, target: &str| {
        format!(
            r#"{HEAD}<Relationships xmlns="{RELS_NS}"><Relationship Id="{id}" Type="{REL}/{kind}" Target="{target}"/></Relationships>"#
        )
    };
    let types = format!(
        r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Override PartName="/word/document.xml" ContentType="{WML}.document.main+xml"/></Types>"#
    );
    let main = format!(
        "{HEAD}<w:document {NS}><w:body>{body}<w:sectPr>{PAGE}{cols}</w:sectPr></w:body></w:document>"
    );
    zip(&[
        ("[Content_Types].xml", types.into_bytes()),
        (
            "_rels/.rels",
            rels("rId1", "officeDocument", "word/document.xml").into_bytes(),
        ),
        (
            "word/_rels/document.xml.rels",
            rels("rId5", "image", "media/image1.png").into_bytes(),
        ),
        ("word/document.xml", main.into_bytes()),
        ("word/media/image1.png", png.into_inner()),
    ])
}

/// A paragraph of `n` lines with the properties `ppr` and `inner` before its text.
fn lines_with(ppr: &str, inner: &str, n: usize) -> String {
    let text = vec!["<w:t>line</w:t>"; n].join("<w:br/>");
    format!("<w:p><w:pPr>{ppr}</w:pPr>{inner}<w:r>{text}</w:r></w:p>")
}

fn lines(ppr: &str, n: usize) -> String {
    lines_with(ppr, "", n)
}

/// `n` paragraphs of one line.
fn fill(n: usize) -> String {
    lines("", 1).repeat(n)
}

fn laid(docx: &DocxDocument) -> (CanvasDoc, SavedBaseline, PageLayout) {
    let (mut doc, baseline) = CanvasDoc::from_docx(FontSystem::new(), docx, 600.0);
    let layout = paginate(&mut doc.fonts, &doc.blocks, docx, MarkupView::NoMarkup);
    (doc, baseline, layout)
}

fn open(body: &str) -> (DocxDocument, PageLayout) {
    let docx = DocxDocument::from_bytes(package(body, ""), OpcConfig::default()).unwrap();
    let layout = laid(&docx).2;
    (docx, layout)
}

/// `(page, first line, line after the last)` of each slice of paragraph `block`.
fn parts(layout: &PageLayout, block: usize) -> Vec<(usize, usize, usize)> {
    let mut out = Vec::new();
    for page in &layout.pages {
        for slice in &page.slices {
            match &slice.kind {
                PageSliceKind::Paragraph {
                    block_idx,
                    line_start,
                    line_end,
                    ..
                } if *block_idx == block => out.push((page.page_index, *line_start, *line_end)),
                _ => {}
            }
        }
    }
    out
}

/// Page of the first slice of table `block`.
fn table_page(layout: &PageLayout, block: usize) -> usize {
    let has = |kind: &PageSliceKind| matches!(kind, PageSliceKind::Table { block_idx, .. } if *block_idx == block);
    let page = layout
        .pages
        .iter()
        .find(|p| p.slices.iter().any(|s| has(&s.kind)));
    page.expect("the table is on a page").page_index
}

/// How many one-line paragraphs a page holds.
fn per_page() -> usize {
    let (_, layout) = open(&fill(100));
    assert!(layout.pages.len() > 1);
    layout.pages[0].slices.len()
}

/// The parts of the paragraph after `before` one-line paragraphs, and the pages.
fn after(before: usize, rest: &str) -> (Vec<(usize, usize, usize)>, PageLayout) {
    let (_, layout) = open(&[fill(before), rest.to_string()].concat());
    (parts(&layout, before), layout)
}

// ------------------------------------------------------------------ pages

#[test]
fn keep_next_moves_a_heading_at_a_page_end_on_with_the_start_of_what_follows() {
    let k = per_page();
    let heading = lines(KEEP_NEXT, 1);
    let with = |follower: &str| [heading.as_str(), follower].concat();

    // two lines of a four-line follower fit below the heading: it stays, and they split 2 + 2
    let (at, layout) = after(k - 3, &with(&lines("", 4)));
    assert_eq!(at, [(0, 0, 1)]);
    assert_eq!(parts(&layout, k - 2), [(0, 0, 2), (1, 2, 4)]);
    // one line fits: the heading goes on with the follower
    let (at, layout) = after(k - 2, &with(&lines("", 4)));
    assert_eq!(at, [(1, 0, 1)]);
    assert_eq!(layout.pages[0].slices.len(), k - 2);
    assert_eq!(parts(&layout, k - 1), [(1, 0, 4)]);
    // without keepNext the heading is left alone at the page end
    let (at, _) = after(k - 2, &[lines("", 1), lines("", 4)].concat());
    assert_eq!(at, [(0, 0, 1)]);

    // a three-line follower is wanted whole
    assert_eq!(after(k - 3, &with(&lines("", 3))).0, [(1, 0, 1)]);
    assert_eq!(after(k - 4, &with(&lines("", 3))).0, [(0, 0, 1)]);

    // a table: its first row
    let (at, layout) = after(k - 1, &with(TABLE));
    assert_eq!((at, table_page(&layout, k)), (vec![(1, 0, 1)], 1));
    let (at, layout) = after(k - 4, &with(TABLE));
    assert_eq!((at, table_page(&layout, k - 3)), (vec![(0, 0, 1)], 0));

    // a chain of headings moves together
    let chain = [heading.as_str(), heading.as_str(), &lines("", 4)].concat();
    let (at, layout) = after(k - 3, &chain);
    assert_eq!(at, [(1, 0, 1)]);
    assert_eq!(parts(&layout, k - 2), [(1, 0, 1)]);
}

#[test]
fn keep_lines_moves_a_paragraph_whole_unless_it_is_taller_than_a_page() {
    let k = per_page();
    assert_eq!(after(k - 2, &lines(KEEP_LINES, 5)).0, [(1, 0, 5)]);
    assert_eq!(after(k - 2, &lines("", 5)).0, [(0, 0, 2), (1, 2, 5)]);
    assert_eq!(after(k - 5, &lines(KEEP_LINES, 5)).0, [(0, 0, 5)]);

    // taller than a page: it starts where it is and fills the pages
    let tall = after(k - 2, &lines(KEEP_LINES, k + 5)).0;
    assert_eq!(tall, [(0, 0, 2), (1, 2, k + 2), (2, k + 2, k + 5)]);
}

#[test]
fn widow_control_leaves_no_line_alone_and_false_splits_as_before() {
    let k = per_page();
    // one line of four fits: none stays behind
    assert_eq!(after(k - 1, &lines("", 4)).0, [(1, 0, 4)]);
    // all but the last fit: the line before the last goes on with it
    assert_eq!(after(k - 3, &lines("", 4)).0, [(0, 0, 2), (1, 2, 4)]);
    assert_eq!(after(k - 4, &lines("", 5)).0, [(0, 0, 3), (1, 3, 5)]);
    // what fits is left alone
    assert_eq!(after(k - 4, &lines("", 4)).0, [(0, 0, 4)]);
    assert_eq!(after(k - 3, &lines("", 5)).0, [(0, 0, 3), (1, 3, 5)]);
    // in the file
    assert_eq!(after(k - 1, &lines(NO_WIDOW, 4)).0, [(0, 0, 1), (1, 1, 4)]);

    // --widow-control false: the paragraph splits wherever the page ends
    let dir = tempfile::tempdir().unwrap();
    for (before, split) in [(k - 1, 1), (k - 3, 3)] {
        let file = dir.path().join(format!("{before}.docx"));
        let body = [fill(before), lines("", 4)].concat();
        fs::write(&file, package(&body, "")).unwrap();
        let target = format!("/body/p[{}]", before + 1);
        ok(&["set", s(&file), &target, "--widow-control", "false"]);
        let layout = laid(&DocxDocument::open(&file).unwrap()).2;
        assert_eq!(parts(&layout, before), [(0, 0, split), (1, split, 4)]);
    }
}

#[test]
fn a_paragraph_that_moves_takes_its_floating_drawing_and_its_bookmark() {
    let k = per_page();
    let host = lines_with("", &[BOOKMARK, PICTURE].concat(), 4);
    let (at, layout) = after(k - 1, &host);
    assert_eq!(at, [(1, 0, 4)]);
    assert!(layout.pages[0].floats.is_empty());
    let [float] = &layout.pages[1].floats[..] else {
        panic!("one float on the second page");
    };
    let (left, top, ..) = layout.pages[1].content_rect_px;
    assert_eq!(float.rect_px, (left, top, 96, 48));
    assert_eq!(layout.bookmark_targets["mark"].0, 1);

    // where it fits it stays, drawing and bookmark with it
    let (at, layout) = after(k - 4, &host);
    assert_eq!(at, [(0, 0, 4)]);
    assert_eq!(layout.pages[0].floats.len(), 1);
    assert_eq!(layout.bookmark_targets["mark"].0, 0);
}

#[test]
fn a_typed_paragraph_breaks_the_same_before_saving_and_after_reloading() {
    let k = per_page();
    let docx = DocxDocument::from_bytes(package(&fill(k - 1), ""), OpcConfig::default()).unwrap();
    let (mut doc, baseline, _) = laid(&docx);
    let (last, typed) = (k - 2, k - 1);
    let end = doc.para(last).unwrap().text().len();
    doc.split(last, end);
    let words = "typed words that wrap over the lines of a page ".repeat(8);
    doc.insert(
        Focus::Paragraph(typed),
        0,
        words.trim(),
        &StyledRunInput::default(),
    );
    let before = paginate(&mut doc.fonts, &doc.blocks, &docx, MarkupView::NoMarkup);
    let at = parts(&before, typed);
    // one line was free at the page end: under widow control the paragraph did not start there
    let [(1, 0, lines)] = at[..] else {
        panic!("whole on the second page: {at:?}");
    };
    assert!(lines >= 4, "{lines}");

    let edits = diff_to_edits(&baseline, &doc);
    let (bytes, _) = docx
        .apply_edits_bytes(&edits, &EditOptions::default())
        .unwrap();
    let saved = DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap();
    assert_eq!(parts(&laid(&saved).2, typed), at);
}

#[test]
fn the_flags_of_a_loaded_paragraph_survive_undo() {
    let all = [KEEP_NEXT, KEEP_LINES, NO_WIDOW].concat();
    let body = [lines(&all, 1), lines("", 1)].concat();
    let docx = DocxDocument::from_bytes(package(&body, ""), OpcConfig::default()).unwrap();
    let (mut doc, baseline, _) = laid(&docx);
    let loaded = ParaFlow {
        keep_next: true,
        keep_lines: true,
        widow_control: false,
    };
    let plain = ParaFlow {
        keep_next: false,
        keep_lines: false,
        widow_control: true,
    };
    assert_eq!(doc.para(0).unwrap().flow, loaded);
    assert_eq!(doc.para(1).unwrap().flow, plain);

    let snapshot = doc.snapshot();
    doc.blocks.remove(0);
    assert_eq!(doc.para(0).unwrap().flow, plain);
    doc.restore(&snapshot, &baseline, &docx);
    assert_eq!(doc.para(0).unwrap().flow, loaded);
    assert_eq!(doc.para(1).unwrap().flow, plain);
    assert!(diff_to_edits(&baseline, &doc).is_empty());
}

#[test]
fn evened_out_columns_keep_the_same_lines_together() {
    /// Whether each slice of the first page is in the left column, and its lines.
    fn columns(body: &str) -> Vec<(bool, usize, usize)> {
        let docx = DocxDocument::from_bytes(package(body, TWO), OpcConfig::default()).unwrap();
        let layout = laid(&docx).2;
        let page = &layout.pages[0];
        let left = page.content_rect_px.0;
        let slices = page.slices.iter().map(|s| match &s.kind {
            PageSliceKind::Paragraph {
                line_start,
                line_end,
                ..
            } => (s.x_px == left, *line_start, *line_end),
            PageSliceKind::Table { .. } => panic!("a table slice"),
        });
        slices.collect()
    }
    let sides = |body: &str| -> Vec<bool> { columns(body).iter().map(|c| c.0).collect() };

    // six lines are dealt three and three; keepNext on the third keeps the fourth beside it
    assert_eq!(sides(&fill(6)), [true, true, true, false, false, false]);
    let kept = [fill(2), lines(KEEP_NEXT, 1), fill(3)].concat();
    assert_eq!(sides(&kept), [true, true, true, true, false, false]);

    // three lines stay together under widow control, four split 2 + 2, five never 4 + 1
    assert_eq!(columns(&lines("", 3)), [(true, 0, 3)]);
    assert_eq!(columns(&lines(NO_WIDOW, 3)), [(true, 0, 2), (false, 2, 3)]);
    assert_eq!(columns(&lines("", 4)), [(true, 0, 2), (false, 2, 4)]);
    assert_eq!(columns(&lines("", 5)), [(true, 0, 3), (false, 3, 5)]);
    // keepLines: the lines are not dealt out
    assert_eq!(columns(&lines(KEEP_LINES, 4)), [(true, 0, 4)]);
}

// ------------------------------------------------------------------ interfaces

fn docx(args: &[&str]) -> Output {
    Process::new(env!("CARGO_BIN_EXE_docx"))
        .args(args)
        .output()
        .unwrap()
}

fn ok(args: &[&str]) -> String {
    let out = docx(args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {err}");
    String::from_utf8(out.stdout).unwrap()
}

fn s(path: &Path) -> &str {
    path.to_str().unwrap()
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

/// The main part of the file, and keepNext, keepLines and widowControl of its first paragraph.
fn first(path: &Path) -> (String, [bool; 3]) {
    let doc = DocxDocument::open(path).unwrap();
    let xml = String::from_utf8(doc.read_part_bytes("word/document.xml").unwrap()).unwrap();
    let Some(BodyBlock::Paragraph(p)) = doc.blocks().first() else {
        panic!("a paragraph first");
    };
    (xml, [p.keep_next, p.keep_lines, p.widow_control])
}

const COPIES: [&str; 5] = [
    "cli.docx",
    "mcp.docx",
    "http.docx",
    "batch.docx",
    "batch_cli.docx",
];

/// Sets `flags`, the fields MCP, HTTP and a batch op take, on the first paragraph of each copy
/// under `root` over its own interface, `cli` being the same as arguments of `docx set`.
/// Returns what every copy then holds.
async fn set_all(root: &Path, cli: &[&str], flags: Value) -> (String, [bool; 3]) {
    let handler = DocxMcp::new(PathScope::new(Some(root)).unwrap());
    let (app, token) = hardened(root);
    let target = "/body/p[1]";
    let with = |path: &str| {
        let mut args = flags.clone();
        args["path"] = json!(path);
        args["target"] = json!(target);
        args
    };
    let batch = |path: &str| {
        let mut op = flags.clone();
        op["op"] = json!("set_paragraph");
        op["target"] = json!(target);
        json!({ "path": path, "ops": [op] })
    };
    ok(&[&["set", s(&root.join("cli.docx")), target], cli].concat());
    let reply = mcp_call(&handler, "edit/set_paragraph", with("mcp.docx")).await;
    assert!(!tool_failed(&reply), "{reply}");
    let (status, body) = post(&app, &token, "/api/set", with("http.docx")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let reply = mcp_call(&handler, "edit/batch", batch("batch.docx")).await;
    assert!(!tool_failed(&reply), "{reply}");
    let ops = batch("")["ops"].to_string();
    ok(&["batch", s(&root.join("batch_cli.docx")), "--ops", &ops]);
    let [cli, others @ ..] = COPIES.map(|name| first(&root.join(name)));
    for other in others {
        assert_eq!(cli, other);
    }
    cli
}

#[tokio::test]
async fn the_three_flags_are_set_the_same_over_cli_mcp_http_and_batch() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for name in COPIES {
        fs::write(root.join(name), package(&fill(2), "")).unwrap();
    }
    assert_eq!(first(&root.join("cli.docx")).1, [false, false, true]);

    let cli = ["--keep-next", "--keep-lines", "--widow-control", "false"];
    let flags = json!({ "keep_next": true, "keep_lines": true, "widow_control": false });
    let (xml, read) = set_all(root, &cli, flags).await;
    assert_eq!(read, [true, true, false]);
    let written = r#"<w:keepNext/><w:keepLines/><w:widowControl w:val="0"/>"#;
    assert!(xml.contains(written), "{xml}");

    // false and true put each one back, and a flag that is not named stays
    let cli = ["--keep-next", "false", "--widow-control"];
    let flags = json!({ "keep_next": false, "widow_control": true });
    let (xml, read) = set_all(root, &cli, flags).await;
    assert_eq!(read, [false, true, true]);
    let written = r#"<w:keepNext w:val="0"/><w:keepLines/><w:widowControl/>"#;
    assert!(xml.contains(written), "{xml}");

    // an unknown MCP field is refused and nothing is written
    let handler = DocxMcp::new(PathScope::new(Some(root)).unwrap());
    let before = fs::read(root.join("mcp.docx")).unwrap();
    let args = json!({ "path": "mcp.docx", "target": "/body/p[1]", "keep_with_next": true });
    let reply = mcp_call(&handler, "edit/set_paragraph", args).await;
    assert!(tool_failed(&reply), "{reply}");
    assert_eq!(fs::read(root.join("mcp.docx")).unwrap(), before);
}
