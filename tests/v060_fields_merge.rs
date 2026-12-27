//! v0.6.0 fields, mail merge and TOC update end to end: the field list, per-record merge from
//! CSV and JSON with safe output names, and a table of contents whose page numbers are the pages
//! of the saved document, each the same over CLI, MCP and HTTP, with `--read-only` and
//! `--root` enforced.

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    process::{Command as Process, Output},
};

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
    Router,
};
use bitefoundry_docx::{BodyBlock, DocxDocument, FieldKind, OpcConfig};
use bitefoundry_mcp::handle_json_line;
use bitefoundry_serve::{harden_router, HardenedServeConfig, ServeOptions};
use cosmic_text::FontSystem;
use docx_cli::{
    canvas::{
        layout::{CanvasDoc, MarkupView},
        paginate::{paginate, PageSliceKind},
    },
    mcp::{self, DocxMcp},
    merge_cli::{self, MergeParams},
    ops::{self, PathScope},
    serve,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

#[path = "support/mcp.rs"]
mod mcp_support;
use mcp_support::mcp_request;

const CONTRACT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/contract_kr.docx"
);

// ------------------------------------------------------------------ fixtures

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const BEGIN: &str = r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#;
const SEP: &str = r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#;
const END: &str = r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#;
const PAGE: &str = r#"<w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>"#;
const STYLES: &str = r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style><w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>"#;
const TOC_SWITCHES: &str = r#"\o "1-3" \h \z \u"#;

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
fn zip(parts: &[(&str, String)]) -> Vec<u8> {
    let (mut out, mut dir) = (Vec::new(), Vec::new());
    for (name, data) in parts {
        let offset = out.len() as u32;
        // version, flags, method (stored), time, date, crc, sizes, name length, extra length
        let mut entry = Vec::new();
        for field in [20u16, 0, 0, 0, 0x21] {
            entry.extend(field.to_le_bytes());
        }
        entry.extend(crc32(data.as_bytes()).to_le_bytes());
        entry.extend((data.len() as u32).to_le_bytes());
        entry.extend((data.len() as u32).to_le_bytes());
        entry.extend((name.len() as u16).to_le_bytes());
        entry.extend(0u16.to_le_bytes());
        out.extend(b"PK\x03\x04");
        out.extend(&entry);
        out.extend(name.as_bytes());
        out.extend(data.as_bytes());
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

/// A document with the given body (its `<w:sectPr>` included), heading styles and, when given,
/// a header related as `rId11`.
fn package(body: &str, header: Option<&str>) -> Vec<u8> {
    let types = format!(
        r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#
    );
    let root = format!(
        r#"{HEAD}<Relationships xmlns="{RELS_NS}"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="word/document.xml"/></Relationships>"#
    );
    let rels = format!(
        r#"{HEAD}<Relationships xmlns="{RELS_NS}"><Relationship Id="rId10" Type="{REL}/styles" Target="styles.xml"/><Relationship Id="rId11" Type="{REL}/header" Target="header1.xml"/></Relationships>"#
    );
    let main =
        format!(r#"{HEAD}<w:document {W} xmlns:r="{REL}"><w:body>{body}</w:body></w:document>"#);
    zip(&[
        ("[Content_Types].xml", types),
        ("_rels/.rels", root),
        ("word/_rels/document.xml.rels", rels),
        ("word/document.xml", main),
        (
            "word/styles.xml",
            format!("{HEAD}<w:styles {W}>{STYLES}</w:styles>"),
        ),
        (
            "word/header1.xml",
            format!("{HEAD}<w:hdr {W}>{}</w:hdr>", header.unwrap_or_default()),
        ),
    ])
}

fn p(inner: &str) -> String {
    format!("<w:p>{inner}</w:p>")
}

fn t(text: &str) -> String {
    format!(r#"<w:r><w:t xml:space="preserve">{text}</w:t></w:r>"#)
}

fn instr(text: &str) -> String {
    format!(r#"<w:r><w:instrText xml:space="preserve"> {text} </w:instrText></w:r>"#)
}

fn heading(text: &str, page_break: bool) -> String {
    let brk = if page_break {
        "<w:pageBreakBefore/>"
    } else {
        ""
    };
    p(&format!(
        r#"<w:pPr><w:pStyle w:val="Heading1"/>{brk}</w:pPr>{}"#,
        t(text)
    ))
}

/// A TOC field whose cached result is the one entry `stale`, inside a content control when
/// `wrapped`.
fn toc_field(stale: &str, wrapped: bool) -> String {
    let open = p(&[
        BEGIN,
        &instr(&format!("TOC {TOC_SWITCHES}")),
        SEP,
        &t(stale),
    ]
    .concat());
    let field = format!("{open}{}", p(END));
    if !wrapped {
        return field;
    }
    format!(
        r#"<w:sdt><w:sdtPr><w:docPartObj><w:docPartGallery w:val="Table of Contents"/><w:docPartUnique/></w:docPartObj></w:sdtPr><w:sdtContent>{field}</w:sdtContent></w:sdt>"#
    )
}

/// The mail-merge template: a MERGEFIELD in the header, a placeholder split over two runs in
/// the body, and a placeholder and a MERGEFIELD in a table.
fn merge_template() -> Vec<u8> {
    let header = p(&[
        BEGIN,
        &instr("MERGEFIELD company"),
        SEP,
        &t("«company»"),
        END,
    ]
    .concat());
    let table = format!(
        r#"<w:tbl><w:tr><w:tc>{}</w:tc><w:tc>{}</w:tc></w:tr></w:tbl>"#,
        p(&t("{{city}}")),
        p(&format!(
            r#"<w:fldSimple w:instr=" MERGEFIELD city ">{}</w:fldSimple>"#,
            t("«city»")
        ))
    );
    let body = [
        p(&[t("To: {{na"), t("me}} / end")].concat()),
        table,
        format!(r#"<w:sectPr><w:headerReference w:type="default" r:id="rId11"/>{PAGE}</w:sectPr>"#),
    ]
    .concat();
    package(&body, Some(&header))
}

/// A report whose first heading follows `filler` one-line paragraphs after the TOC, with
/// `headings` headings in all.
fn crossing_report(filler: usize, headings: usize) -> Vec<u8> {
    let mut body = toc_field("Stale entry", false);
    body.push_str(&p(&t("x")).repeat(filler));
    for i in 1..=headings {
        body.push_str(&heading(&format!("Part {i}"), false));
        body.push_str(&p(&t("text")));
    }
    package(&format!("{body}<w:sectPr>{PAGE}</w:sectPr>"), None)
}

/// A report with the TOC on its first page and each of `headings` headings on a page of its own.
fn paged_report(headings: usize, numbering: &str, wrapped: bool) -> Vec<u8> {
    let mut body = toc_field("Chapter 9\t9", wrapped);
    for i in 1..=headings {
        body.push_str(&heading(&format!("Chapter {i}"), true));
    }
    package(
        &format!("{body}<w:sectPr>{PAGE}{numbering}</w:sectPr>"),
        None,
    )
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

fn texts(blocks: &[BodyBlock]) -> Vec<String> {
    let mut out = Vec::new();
    for block in blocks {
        match block {
            BodyBlock::Paragraph(para) => out.push(para.text.clone()),
            BodyBlock::Table(table) => {
                for cell in table.rows.iter().flat_map(|r| &r.cells) {
                    out.extend(texts(&cell.blocks));
                }
            }
        }
    }
    out
}

/// Header text, then the text of every body paragraph and table cell.
fn merged_texts(path: &Path) -> Vec<String> {
    let doc = DocxDocument::open(path).unwrap();
    let mut out = texts(&doc.sections()[0].header_refs[0].blocks);
    out.extend(texts(doc.blocks()));
    out
}

/// File names in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// A root holding the merge template, its records as BOM CSV and as JSON, and a report.
fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("letter.docx"), merge_template()).unwrap();
    fs::write(
        dir.path().join("people.csv"),
        "\u{feff}name,company,city\r\n김철수,바이트파운드리,서울\r\n\"Lee, Ann\",Acme,Busan\r\n",
    )
    .unwrap();
    let people = json!([
        { "name": "김철수", "company": "바이트파운드리", "city": "서울" },
        { "name": "Lee, Ann", "company": "Acme", "city": "Busan" }
    ]);
    fs::write(dir.path().join("people.json"), people.to_string()).unwrap();
    fs::write(dir.path().join("report.docx"), paged_report(11, "", false)).unwrap();
    fs::copy(CONTRACT, dir.path().join("contract.docx")).unwrap();
    dir
}

const KIM: [&str; 4] = ["바이트파운드리", "To: 김철수 / end", "서울", "서울"];
const LEE: [&str; 4] = ["Acme", "To: Lee, Ann / end", "Busan", "Busan"];

fn assert_merged(dir: &Path) {
    assert_eq!(names(dir), ["0001.docx", "0002.docx"]);
    assert_eq!(merged_texts(&dir.join("0001.docx")), KIM);
    assert_eq!(merged_texts(&dir.join("0002.docx")), LEE);
}

fn record(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// The page label each Heading 1 of `path` starts on, from a pagination of the saved file.
fn heading_pages(bytes: Vec<u8>, fonts: FontSystem) -> (Vec<String>, FontSystem) {
    let doc = DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap();
    let (mut canvas, _) = CanvasDoc::from_docx(fonts, &doc, 602.0);
    let layout = paginate(
        &mut canvas.fonts,
        &canvas.blocks,
        &doc,
        MarkupView::NoMarkup,
    );
    let mut labels = Vec::new();
    for (at, block) in doc.blocks().iter().enumerate() {
        let BodyBlock::Paragraph(para) = block else {
            continue;
        };
        if para.heading_level.is_none() {
            continue;
        }
        let first = |kind: &PageSliceKind| matches!(kind, PageSliceKind::Paragraph { block_idx, is_first: true, .. } if *block_idx == at);
        let sheet = layout
            .pages
            .iter()
            .find(|sheet| sheet.slices.iter().any(|slice| first(&slice.kind)))
            .unwrap();
        let fmt = doc.sections()[sheet.section_index].page_num_fmt.as_deref();
        labels.push(DocxDocument::format_page_number(
            sheet.display_page_num,
            fmt,
        ));
    }
    (labels, canvas.fonts)
}

/// The page numbers the table of contents of `path` shows, entry by entry.
fn toc_pages(path: &Path) -> Vec<String> {
    let fields = ops::fields(path).unwrap().fields;
    let page_refs = fields
        .iter()
        .filter(|f| matches!(f.kind, FieldKind::PageRef { .. }));
    page_refs.map(|f| f.cached_result.clone()).collect()
}

// ------------------------------------------------------------------ fields

#[tokio::test]
async fn fields_are_listed_the_same_over_cli_mcp_and_http() {
    let dir = workspace();
    let letter = dir.path().join("letter.docx");
    let direct = serde_json::to_value(ops::fields(&letter).unwrap()).unwrap();
    let listed = direct["fields"].as_array().unwrap();
    assert_eq!(listed.len(), 2, "{direct}");
    assert_eq!(listed[0]["story"], "word/document.xml");
    assert_eq!(listed[0]["kind"]["merge_field"]["name"], "city");
    assert_eq!(listed[0]["cached_result"], "«city»");
    assert_eq!(listed[1]["story"], "word/header1.xml");
    assert_eq!(listed[1]["start_path"], "/hdr/p[1]");
    assert_eq!(direct["toc"], Value::Null);

    assert_eq!(cli_json(&["fields", s(&letter), "--json"]), direct);
    let plain = String::from_utf8(docx(&["fields", s(&letter)]).stdout).unwrap();
    assert!(
        plain.contains("word/header1.xml\t/hdr/p[1]\tMERGEFIELD\t«company»"),
        "{plain}"
    );

    // a read, so --read-only serves it over MCP and HTTP alike
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let reply = mcp_call(
        &handler,
        true,
        "inspect/list_fields",
        json!({ "path": "letter.docx" }),
    )
    .await;
    assert!(!tool_failed(&reply), "{reply}");
    assert_eq!(reply["result"]["structuredContent"], direct);
    let (app, token) = hardened(dir.path(), true);
    let (status, body) = get(&app, &token, "/api/fields?path=letter.docx").await;
    assert_eq!((status, body), (StatusCode::OK, direct));

    let report = mcp_ok(
        &handler,
        "inspect/list_fields",
        json!({ "path": "report.docx" }),
    )
    .await;
    assert_eq!(report["toc"]["switches"], TOC_SWITCHES);
    assert_eq!(report["toc"]["sdt_wrapped"], false);
    assert_eq!(report["toc"]["existing_entries"], 1);
    assert_eq!(
        (
            report["toc"]["min_level"].as_u64(),
            report["toc"]["max_level"].as_u64()
        ),
        (Some(1), Some(3))
    );

    let escaped = mcp_call(
        &handler,
        false,
        "inspect/list_fields",
        json!({ "path": "../x.docx" }),
    )
    .await;
    assert!(escaped.to_string().contains("outside --root"), "{escaped}");
    let (status, _) = get(&app, &token, "/api/fields?path=..%2Fx.docx").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = get(&app, &token, "/api/fields?path=missing.docx").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// ------------------------------------------------------------------ merge

#[test]
fn records_load_from_bom_csv_and_json_and_refuse_bad_data() {
    let dir = workspace();
    let csv = merge_cli::load_records(&dir.path().join("people.csv")).unwrap();
    let json = merge_cli::load_records(&dir.path().join("people.json")).unwrap();
    assert_eq!(csv, json);
    // the byte order mark is not part of the first column name
    assert_eq!(csv[0]["name"], "김철수");
    assert_eq!(csv[1]["name"], "Lee, Ann");

    let scalars = dir.path().join("scalars.JSON");
    fs::write(
        &scalars,
        r#"[{"n": 3, "ok": true, "none": null, "s": "x"}]"#,
    )
    .unwrap();
    let loaded = merge_cli::load_records(&scalars).unwrap();
    assert_eq!(
        loaded,
        [record(&[
            ("n", "3"),
            ("ok", "true"),
            ("none", ""),
            ("s", "x")
        ])]
    );

    let cases = [
        ("empty.csv", "name,city\r\n", "no records"),
        ("dup.csv", "name,name\r\na,b\r\n", "repeated"),
        ("blank.csv", "name,\r\na,b\r\n", "empty or repeated"),
        ("ragged.csv", "name,city\r\na\r\n", "CSV"),
        ("object.json", r#"{"name": "a"}"#, "array of objects"),
        ("none.json", "[]", "array of objects"),
        ("nested.json", r#"[{"name": ["a"]}]"#, "must be a string"),
        ("rows.json", r#"["a"]"#, "not a JSON object"),
        ("broken.json", "[{", "not valid JSON"),
    ];
    for (name, body, expected) in cases {
        let path = dir.path().join(name);
        fs::write(&path, body).unwrap();
        let err = format!("{:#}", merge_cli::load_records(&path).unwrap_err());
        assert!(err.contains(expected), "{name}: {err}");
    }
    assert!(merge_cli::load_records(&dir.path().join("absent.csv")).is_err());
}

#[test]
fn output_names_are_safe_and_never_collide() {
    let ids = [
        "../CON",
        "CON",
        "Alpha",
        "alpha",
        "",
        " a/b:c ",
        ".hidden",
        "com1.txt",
        "nul",
        "..",
        "ALPHA",
        "LPT10",
        "한글 이름",
    ];
    let records: Vec<_> = ids.iter().map(|id| record(&[("id", id)])).collect();
    let named = merge_cli::resolve_merge_output_names(&records, Some("id"), "docx").unwrap();
    assert_eq!(
        named,
        [
            "_CON.docx",
            "_CON_2.docx",
            "Alpha.docx",
            "alpha_2.docx",
            "0005.docx",
            "a_b_c.docx",
            "hidden.docx",
            "_com1.txt.docx",
            "_nul.docx",
            "0010.docx",
            "ALPHA_3.docx",
            "LPT10.docx",
            "한글 이름.docx",
        ]
    );
    for name in &named {
        assert_eq!(Path::new(name).components().count(), 1, "{name}");
    }
    let plain = merge_cli::resolve_merge_output_names(&records[..2], None, "docm").unwrap();
    assert_eq!(plain, ["0001.docm", "0002.docm"]);
    let err = merge_cli::resolve_merge_output_names(&records, Some("absent"), "docx").unwrap_err();
    assert!(err.to_string().contains("no \"absent\" column"), "{err}");
}

#[tokio::test]
async fn merge_writes_one_document_per_record_over_cli_mcp_and_http() {
    let dir = workspace();
    let root = dir.path();
    let (letter, csv) = (root.join("letter.docx"), root.join("people.csv"));

    let cli = cli_json(&[
        "merge",
        s(&letter),
        "--data",
        s(&csv),
        "--out-dir",
        s(&root.join("cli")),
        "--json",
    ]);
    assert_merged(&root.join("cli"));
    assert_eq!(cli["outputs"].as_array().unwrap().len(), 2);
    // per record: {{name}} and {{city}}, and the company and city fields
    assert_eq!(
        (
            cli["total_placeholders"].as_u64(),
            cli["total_mergefields"].as_u64()
        ),
        (Some(4), Some(4))
    );
    let touched = &cli["outputs"][0]["touched_parts"];
    assert_eq!(touched, &json!(["word/document.xml", "word/header1.xml"]));
    let plain = docx(&[
        "merge",
        s(&letter),
        "--data",
        s(&root.join("people.json")),
        "--out-dir",
        s(&root.join("cli-json")),
    ]);
    assert!(String::from_utf8_lossy(&plain.stdout).contains("Merged 2 documents"));
    assert_merged(&root.join("cli-json"));

    let handler = DocxMcp::new(PathScope::new(Some(root)).unwrap());
    let totals = |v: &Value| {
        (
            v["total_placeholders"].clone(),
            v["total_mergefields"].clone(),
        )
    };
    let from_file = mcp_ok(
        &handler,
        "edit/merge",
        json!({ "path": "letter.docx", "data_path": "people.json", "out_dir": "mcp" }),
    )
    .await;
    assert_merged(&root.join("mcp"));
    assert_eq!(totals(&from_file), totals(&cli));
    let people: Value =
        serde_json::from_str(&fs::read_to_string(root.join("people.json")).unwrap()).unwrap();
    let inline = json!({ "path": "letter.docx", "records": people, "out_dir": "inline" });
    assert_eq!(
        totals(&mcp_ok(&handler, "edit/merge", inline.clone()).await),
        totals(&cli)
    );
    assert_merged(&root.join("inline"));

    let (app, token) = hardened(root, false);
    let body = json!({ "path": "letter.docx", "data_path": "people.csv", "out_dir": "http" });
    let (status, reply) = post(&app, &token, "/api/merge", body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(totals(&reply), totals(&cli));
    assert_merged(&root.join("http"));
    let mut again = inline.clone();
    again["out_dir"] = json!("http-inline");
    assert_eq!(
        post(&app, &token, "/api/merge", again).await.0,
        StatusCode::OK
    );
    assert_merged(&root.join("http-inline"));

    // both a data file and inline records, or neither
    let mut both = inline.clone();
    both["data_path"] = json!("people.csv");
    both["out_dir"] = json!("both");
    let neither = json!({ "path": "letter.docx", "out_dir": "both" });
    for args in [both, neither] {
        let reply = mcp_call(&handler, false, "edit/merge", args.clone()).await;
        assert!(
            reply
                .to_string()
                .contains("exactly one of data_path and records"),
            "{reply}"
        );
        let (status, _) = post(&app, &token, "/api/merge", args).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    assert!(!root.join("both").exists());
    assert_eq!(fs::read(&letter).unwrap(), merge_template());
}

#[test]
fn merge_names_files_after_a_column_safely_inside_the_output_directory() {
    let dir = workspace();
    let root = dir.path().join("work");
    fs::create_dir(&root).unwrap();
    let letter = dir.path().join("letter.docx");
    let data = root.join("ids.csv");
    fs::write(
        &data,
        "name,company,city\r\n../CON,A,a\r\nAlpha,B,b\r\nalpha,C,c\r\n..\\..\\evil,D,d\r\n",
    )
    .unwrap();
    let out = root.join("out");
    let result = cli_json(&[
        "merge",
        s(&letter),
        "--data",
        s(&data),
        "--out-dir",
        s(&out),
        "--name-field",
        "name",
        "--json",
    ]);
    let expected = ["Alpha.docx", "_CON.docx", "_.._evil.docx", "alpha_2.docx"];
    let mut sorted = names(&out);
    sorted.sort();
    let mut wanted = expected.map(str::to_string);
    wanted.sort();
    assert_eq!(sorted, wanted);
    // nothing beside the output directory, and every record kept its own values
    assert_eq!(names(&root), ["ids.csv", "out"]);
    assert_eq!(
        names(dir.path())
            .iter()
            .filter(|n| n.contains("evil") || n.contains("CON"))
            .count(),
        0
    );
    assert_eq!(merged_texts(&out.join("_CON.docx"))[0], "A");
    assert_eq!(merged_texts(&out.join("Alpha.docx"))[0], "B");
    assert_eq!(merged_texts(&out.join("alpha_2.docx"))[0], "C");
    assert_eq!(merged_texts(&out.join("_.._evil.docx"))[0], "D");
    for output in result["outputs"].as_array().unwrap() {
        let path = Path::new(output["output"].as_str().unwrap());
        assert_eq!(path.parent(), Some(out.as_path()), "{output}");
    }
}

#[test]
fn merge_checks_every_record_before_writing_any_file() {
    let dir = workspace();
    let root = dir.path();
    let letter = root.join("letter.docx");
    let out = root.join("out");
    let run = |data: &Path, extra: &[&str]| {
        let mut args = vec![
            "merge",
            s(&letter),
            "--data",
            s(data),
            "--out-dir",
            s(&out),
            "--json",
        ];
        args.extend(extra);
        docx(&args)
    };

    // the second record has no city: nothing is written, not even the first record
    let partial = root.join("partial.json");
    fs::write(
        &partial,
        r#"[{"name": "a", "company": "b", "city": "c"}, {"name": "d", "company": "e"}]"#,
    )
    .unwrap();
    let failed = run(&partial, &[]);
    assert!(!failed.status.success());
    let message = String::from_utf8_lossy(&failed.stdout).into_owned();
    assert!(
        message.contains("record 2") && message.contains("city"),
        "{message}"
    );
    assert!(!out.exists());

    let failed = run(&root.join("people.csv"), &["--name-field", "absent"]);
    assert!(!failed.status.success());
    assert!(!out.exists());

    // --allow-missing merges it, emptying the field no record value fills
    assert!(run(&partial, &["--allow-missing"]).status.success());
    assert_eq!(
        merged_texts(&out.join("0001.docx")),
        ["b", "To: a / end", "c", "c"]
    );
    assert_eq!(
        merged_texts(&out.join("0002.docx")),
        ["e", "To: d / end", "{{city}}", ""]
    );

    // an output that would replace the template or the data file
    let own = root.join("own");
    fs::create_dir(&own).unwrap();
    let template = own.join("0001.docx");
    fs::write(&template, merge_template()).unwrap();
    let params = MergeParams::default();
    let people = root.join("people.csv");
    let err = ops::merge(&template, Some(&people), None, &own, &params).unwrap_err();
    assert!(
        format!("{err:#}").contains("template or the data file"),
        "{err:#}"
    );
    let data = own.join("0002.docx");
    fs::copy(&people, &data).unwrap();
    let err = ops::merge(&letter, Some(&data), None, &own, &params).unwrap_err();
    assert!(
        format!("{err:#}").contains("template or the data file"),
        "{err:#}"
    );
    assert_eq!(names(&own), ["0001.docx", "0002.docx"]);
    assert_eq!(fs::read(&template).unwrap(), merge_template());
    assert_eq!(fs::read(&data).unwrap(), fs::read(&people).unwrap());
}

// ------------------------------------------------------------------ toc

#[tokio::test]
async fn toc_update_converges_when_its_entries_push_a_heading_to_the_next_page() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // as many filler lines as still leave the first heading on page 1 beside the stale TOC
    let mut fonts = FontSystem::new();
    let mut filler = 20;
    loop {
        let (pages, kept) = heading_pages(crossing_report(filler + 1, 8), fonts);
        fonts = kept;
        if pages[0] != "1" {
            break;
        }
        filler += 1;
        assert!(filler < 200, "the first heading never left page 1");
    }
    let source = crossing_report(filler, 8);
    let (before, fonts) = heading_pages(source.clone(), fonts);
    assert_eq!(before[0], "1");
    let report = root.join("report.docx");
    fs::write(&report, &source).unwrap();

    let cli_out = root.join("cli.docx");
    let cli = cli_json(&["toc", "update", s(&report), "-o", s(&cli_out), "--json"]);
    assert_eq!(cli["converged"], true);
    assert_eq!(cli["entries"], 8);
    // the first pass assumed page 1 everywhere; the seven new lines moved the first heading
    assert!(cli["iterations"].as_u64().unwrap() >= 2, "{cli}");
    assert_eq!(fs::read(&report).unwrap(), source);

    let (after, _) = heading_pages(fs::read(&cli_out).unwrap(), fonts);
    assert_eq!(after[0], "2");
    assert_eq!(toc_pages(&cli_out), after);
    let listed = ops::fields(&cli_out).unwrap().toc.unwrap();
    assert_eq!(listed.switches, TOC_SWITCHES);
    assert_eq!(listed.existing_entries, 8);

    let same = |v: &Value| {
        (
            v["entries"].clone(),
            v["iterations"].clone(),
            v["converged"].clone(),
        )
    };
    let handler = DocxMcp::new(PathScope::new(Some(root)).unwrap());
    let args = json!({ "path": "report.docx", "output_path": "mcp.docx" });
    assert_eq!(
        same(&mcp_ok(&handler, "edit/toc_update", args).await["results"][0]),
        same(&cli)
    );
    assert_eq!(toc_pages(&root.join("mcp.docx")), after);
    let (app, token) = hardened(root, false);
    let body = json!({ "path": "report.docx", "output_path": "http.docx" });
    let (status, reply) = post(&app, &token, "/api/toc/update", body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(same(&reply), same(&cli));
    assert_eq!(toc_pages(&root.join("http.docx")), after);

    // updating the updated document in place changes no page number
    let again = cli_json(&["toc", "update", s(&cli_out), "--json"]);
    assert_eq!(again["converged"], true);
    assert_eq!(toc_pages(&cli_out), after);
}

#[test]
fn toc_update_writes_two_digit_and_formatted_page_numbers() {
    let dir = workspace();
    let report = dir.path().join("report.docx");
    assert_eq!(
        ops::fields(&report).unwrap().fields[0].cached_result,
        "Chapter 9\t9"
    );
    let result = ops::toc_update(&report, None, false, false).unwrap();
    assert!(result.converged);
    assert_eq!(result.entries, 11);
    // the TOC is page 1, so chapter 9 is on page 10 where the stale entry said 9
    let pages = toc_pages(&report);
    assert_eq!(pages[7..], ["9", "10", "11", "12"]);
    let (laid_out, _) = heading_pages(fs::read(&report).unwrap(), FontSystem::new());
    assert_eq!(pages, laid_out);
    let entries = ops::fields(&report).unwrap().fields[0]
        .cached_result
        .clone();
    assert!(entries.contains("Chapter 9\t10"), "{entries}");

    // the section's number format and restart are what the entries show
    let roman = dir.path().join("roman.docx");
    let numbering = r#"<w:pgNumType w:fmt="lowerRoman" w:start="3"/>"#;
    fs::write(&roman, paged_report(3, numbering, false)).unwrap();
    assert!(
        ops::toc_update(&roman, None, false, false)
            .unwrap()
            .converged
    );
    assert_eq!(toc_pages(&roman), ["iv", "v", "vi"]);

    // a content control around the field stays, with the switches as written
    let wrapped = dir.path().join("wrapped.docx");
    fs::write(&wrapped, paged_report(3, "", true)).unwrap();
    assert!(
        ops::toc_update(&wrapped, None, false, false)
            .unwrap()
            .converged
    );
    let toc = ops::fields(&wrapped).unwrap().toc.unwrap();
    assert!(toc.sdt_wrapped);
    assert_eq!(
        (toc.switches.as_str(), toc.existing_entries),
        (TOC_SWITCHES, 3)
    );
    assert_eq!(toc_pages(&wrapped), ["2", "3", "4"]);
}

#[tokio::test]
async fn toc_update_refuses_a_document_without_a_toc_and_leaves_files_alone() {
    let dir = workspace();
    let root = dir.path();
    let contract = root.join("contract.docx");
    let original = fs::read(&contract).unwrap();
    let out = root.join("out.docx");

    let failed = docx(&["toc", "update", s(&contract), "-o", s(&out), "--json"]);
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stdout).contains("no existing TOC field"));
    let handler = DocxMcp::new(PathScope::new(Some(root)).unwrap());
    let reply = mcp_call(
        &handler,
        false,
        "edit/toc_update",
        json!({ "path": "contract.docx" }),
    )
    .await;
    assert!(
        tool_failed(&reply) && reply.to_string().contains("no existing TOC field"),
        "{reply}"
    );
    let (app, token) = hardened(root, false);
    let body = json!({ "path": "contract.docx", "output_path": "out.docx" });
    let (status, reply) = post(&app, &token, "/api/toc/update", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    assert!(!out.exists());
    assert_eq!(fs::read(&contract).unwrap(), original);
    assert_eq!(
        names(root).iter().filter(|n| n.ends_with(".tmp")).count(),
        0
    );
}

// ------------------------------------------------------------------ read-only and root

#[tokio::test]
async fn read_only_refuses_merge_and_toc_update_and_root_keeps_every_path_inside() {
    let dir = workspace();
    let root = dir.path().join("root");
    fs::create_dir(&root).unwrap();
    for name in ["letter.docx", "people.csv", "report.docx"] {
        fs::copy(dir.path().join(name), root.join(name)).unwrap();
    }
    let report = fs::read(root.join("report.docx")).unwrap();
    let merge = json!({ "path": "letter.docx", "data_path": "people.csv", "out_dir": "out" });
    let toc = json!({ "path": "report.docx" });

    let handler = DocxMcp::new(PathScope::new(Some(&root)).unwrap());
    let (app, token) = hardened(&root, true);
    for (tool, route, args) in [
        ("edit/merge", "/api/merge", &merge),
        ("edit/toc_update", "/api/toc/update", &toc),
    ] {
        let blocked = mcp_call(&handler, true, tool, args.clone()).await;
        assert!(tool_failed(&blocked), "{tool}: {blocked}");
        let (status, body) = post(&app, &token, route, args.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route}");
        assert!(body.to_string().contains("--read-only"), "{body}");
    }
    assert!(!root.join("out").exists());
    assert_eq!(fs::read(root.join("report.docx")).unwrap(), report);

    let (app, token) = hardened(&root, false);
    let escapes = [
        (
            "edit/merge",
            "/api/merge",
            json!({ "path": "../letter.docx", "data_path": "people.csv", "out_dir": "out" }),
        ),
        (
            "edit/merge",
            "/api/merge",
            json!({ "path": "letter.docx", "data_path": "../people.csv", "out_dir": "out" }),
        ),
        (
            "edit/merge",
            "/api/merge",
            json!({ "path": "letter.docx", "data_path": "people.csv", "out_dir": "../out" }),
        ),
        (
            "edit/merge",
            "/api/merge",
            json!({ "path": "letter.docx", "data_path": "people.csv", "out_dir": dir.path().join("abs") }),
        ),
        (
            "edit/toc_update",
            "/api/toc/update",
            json!({ "path": "../report.docx" }),
        ),
        (
            "edit/toc_update",
            "/api/toc/update",
            json!({ "path": "report.docx", "output_path": "../out.docx" }),
        ),
    ];
    for (tool, route, args) in escapes {
        let escaped = mcp_call(&handler, false, tool, args.clone()).await;
        assert!(
            escaped.to_string().contains("outside --root"),
            "{tool} {args}: {escaped}"
        );
        let (status, body) = post(&app, &token, route, args.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route} {args}: {body}");
    }
    assert!(!root.join("out").exists() && !dir.path().join("out").exists());
    assert!(!dir.path().join("abs").exists() && !dir.path().join("out.docx").exists());
    assert_eq!(fs::read(root.join("report.docx")).unwrap(), report);

    // unknown arguments are refused, as the schemas say
    let extra = json!({ "path": "report.docx", "pages": 3 });
    assert!(tool_failed(
        &mcp_call(&handler, false, "edit/toc_update", extra).await
    ));
}
