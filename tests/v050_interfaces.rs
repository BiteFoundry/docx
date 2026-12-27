//! v0.5.0 interfaces end to end: document protection and `force_unprotect`, paragraph styles
//! and boxes, template instantiation and sanitize, each the same over CLI, MCP and HTTP, kept
//! inside `--root` and refused by `--read-only`.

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
use bitefoundry_docx::{DocxDocument, ProtectionKind};
use bitefoundry_mcp::handle_json_line;
use bitefoundry_serve::{harden_router, HardenedServeConfig, ServeOptions};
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

// ------------------------------------------------------------------ fixtures

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const PKG_REL: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const WML: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
const BY: &str = r#"w:author="법무팀" w:date="2026-11-30T09:00:00Z""#;
const VBA: &str = "word/vbaProject.bin";
const HEADER_TEXT: &str = "BiteFoundry 비밀문서";
const MINUTES: &str = "회의록 양식";

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

/// A ZIP archive of the parts, stored without compression.
fn zip(parts: &[(String, Vec<u8>)]) -> Vec<u8> {
    let (mut out, mut directory) = (Vec::new(), Vec::new());
    for (name, data) in parts {
        let offset = out.len() as u32;
        // version, flags, method, time, date, crc, sizes, name length, extra length
        let mut entry = Vec::new();
        for field in [20u16, 0, 0, 0, 0x21] {
            entry.extend(field.to_le_bytes());
        }
        for field in [crc32(data), data.len() as u32, data.len() as u32] {
            entry.extend(field.to_le_bytes());
        }
        entry.extend((name.len() as u16).to_le_bytes());
        entry.extend(0u16.to_le_bytes());

        out.extend(0x0403_4b50u32.to_le_bytes());
        out.extend(&entry);
        out.extend(name.as_bytes());
        out.extend(data);

        directory.extend(0x0201_4b50u32.to_le_bytes());
        directory.extend(20u16.to_le_bytes());
        directory.extend(&entry);
        // comment length, disk, internal and external attributes
        directory.extend([0u8; 10]);
        directory.extend(offset.to_le_bytes());
        directory.extend(name.as_bytes());
    }
    let (start, count) = (out.len() as u32, parts.len() as u16);
    out.extend(&directory);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0u8; 4]);
    out.extend(count.to_le_bytes());
    out.extend(count.to_le_bytes());
    out.extend((directory.len() as u32).to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

/// What a fixture package holds besides its main part, styles and settings.
#[derive(Default)]
struct Pack<'a> {
    body: &'a str,
    /// comment-only document protection
    protected: bool,
    /// a header, one comment and the core properties, which `body` then refers to
    reviewed: bool,
    template: bool,
    vba: bool,
}

fn package(pack: &Pack) -> Vec<u8> {
    let main_ct = match (pack.template, pack.vba) {
        (true, true) => "application/vnd.ms-word.template.macroEnabledTemplate.main+xml".into(),
        (true, false) => format!("{WML}.template.main+xml"),
        (false, _) => format!("{WML}.document.main+xml"),
    };
    let mut types = format!(
        r#"<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="{main_ct}"/><Override PartName="/word/styles.xml" ContentType="{WML}.styles+xml"/><Override PartName="/word/settings.xml" ContentType="{WML}.settings+xml"/>"#
    );
    let mut root_rels = format!(
        r#"<Relationship Id="rId1" Type="{REL}/officeDocument" Target="word/document.xml"/>"#
    );
    let mut main_rels = format!(
        r#"<Relationship Id="rId1" Type="{REL}/styles" Target="styles.xml"/><Relationship Id="rId2" Type="{REL}/settings" Target="settings.xml"/>"#
    );
    let protection = match pack.protected {
        true => r#"<w:documentProtection w:edit="comments" w:enforcement="1"/>"#,
        false => "",
    };
    let styles = r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style><w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:basedOn w:val="Normal"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr><w:rPr><w:b/><w:sz w:val="32"/></w:rPr></w:style>"#;
    let mut parts = vec![
        (
            "word/document.xml".to_string(),
            format!(
                "{HEAD}<w:document {W}><w:body>{}</w:body></w:document>",
                pack.body
            ),
        ),
        (
            "word/styles.xml".to_string(),
            format!("{HEAD}<w:styles {W}>{styles}</w:styles>"),
        ),
        (
            "word/settings.xml".to_string(),
            format!(r#"{HEAD}<w:settings {W}><w:zoom w:percent="100"/>{protection}</w:settings>"#),
        ),
    ];
    if pack.reviewed {
        types += &format!(
            r#"<Override PartName="/word/header1.xml" ContentType="{WML}.header+xml"/><Override PartName="/word/comments.xml" ContentType="{WML}.comments+xml"/><Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>"#
        );
        main_rels += &format!(
            r#"<Relationship Id="rId10" Type="{REL}/header" Target="header1.xml"/><Relationship Id="rId11" Type="{REL}/comments" Target="comments.xml"/>"#
        );
        root_rels += &format!(
            r#"<Relationship Id="rId2" Type="{PKG_REL}/metadata/core-properties" Target="docProps/core.xml"/>"#
        );
        parts.push((
            "word/header1.xml".to_string(),
            format!("{HEAD}<w:hdr {W}><w:p><w:r><w:t>{HEADER_TEXT}</w:t></w:r></w:p></w:hdr>"),
        ));
        parts.push((
            "word/comments.xml".to_string(),
            format!(
                r#"{HEAD}<w:comments {W}><w:comment w:id="0" w:author="김변호사" w:initials="김" w:date="2026-11-30T09:00:00Z"><w:p><w:r><w:t>단가 확인 필요</w:t></w:r></w:p></w:comment></w:comments>"#
            ),
        ));
        parts.push((
            "docProps/core.xml".to_string(),
            format!(
                r#"{HEAD}<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:creator>홍길동</dc:creator></cp:coreProperties>"#
            ),
        ));
    }
    let mut parts: Vec<(String, Vec<u8>)> = parts
        .into_iter()
        .map(|(name, xml)| (name, xml.into_bytes()))
        .collect();
    if pack.vba {
        types += r#"<Default Extension="bin" ContentType="application/vnd.ms-office.vbaProject"/>"#;
        main_rels += r#"<Relationship Id="rId20" Type="http://schemas.microsoft.com/office/2006/relationships/vbaProject" Target="vbaProject.bin"/>"#;
        parts.push((VBA.to_string(), vec![0xD0, 0xCF, 0x11, 0xE0, 1, 2, 3]));
    }
    let rels =
        |list: String| format!(r#"{HEAD}<Relationships xmlns="{PKG_REL}">{list}</Relationships>"#);
    for (name, xml) in [
        (
            "[Content_Types].xml",
            format!(
                r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">{types}</Types>"#
            ),
        ),
        ("_rels/.rels", rels(root_rels)),
        ("word/_rels/document.xml.rels", rels(main_rels)),
    ] {
        parts.push((name.to_string(), xml.into_bytes()));
    }
    zip(&parts)
}

fn text(text: &str) -> String {
    format!("<w:p><w:r><w:t>{text}</w:t></w:r></w:p>")
}

/// The comment-only Korean contract of the Rev 2 acceptance case: a commented article, an
/// article with hidden text, a plain article, a table whose second row is a tracked deletion
/// and a header.
fn contract() -> Vec<u8> {
    let row = |trpr: &str, cell: &str| format!("<w:tr>{trpr}<w:tc>{}</w:tc></w:tr>", text(cell));
    let body = [
        r#"<w:p><w:commentRangeStart w:id="0"/><w:r><w:t>제1조 (목적) 본 계약은 갑과 을의 권리와 의무를 정한다.</w:t></w:r><w:commentRangeEnd w:id="0"/><w:r><w:commentReference w:id="0"/></w:r></w:p>"#.to_string(),
        "<w:p><w:r><w:t>제2조 (비밀유지) </w:t></w:r><w:r><w:rPr><w:vanish/></w:rPr><w:t>내부 메모: 단가 재협상</w:t></w:r></w:p>".to_string(),
        text("제3조 (기간) 계약 기간은 체결일로부터 1년으로 한다."),
        format!(
            r#"<w:tbl><w:tblGrid><w:gridCol w:w="9000"/></w:tblGrid>{}{}</w:tbl>"#,
            row("", "납품 단가 1,000원"),
            row(&format!(r#"<w:trPr><w:del w:id="7" {BY}/></w:trPr>"#), "위약금 조항"),
        ),
        r#"<w:sectPr><w:headerReference w:type="default" r:id="rId10"/><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>"#.to_string(),
    ]
    .concat();
    package(&Pack {
        body: &body,
        protected: true,
        reviewed: true,
        ..Pack::default()
    })
}

/// A heading and two paragraphs, as a document or as a template with or without macros.
fn minutes(template: bool, vba: bool) -> Vec<u8> {
    let body = format!(
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>{MINUTES}</w:t></w:r></w:p>{}{}"#,
        text("일시: 2026-12-07"),
        text("안건: 계약 검토")
    );
    package(&Pack {
        body: &body,
        template,
        vba,
        ..Pack::default()
    })
}

// ------------------------------------------------------------------- harness

/// The three interfaces; a [`Site::copies`] document of each is `cli.docx`, `mcp.docx`, `http.docx`.
const FACES: [&str; 3] = ["cli", "mcp", "http"];

fn doc(face: &str) -> String {
    format!("{face}.docx")
}

/// A served directory.
struct Site {
    dir: tempfile::TempDir,
    handler: DocxMcp,
    http: Http,
}

/// Hardened router rooted at a directory, with the bearer token it accepts.
struct Http {
    app: Router,
    token: String,
}

impl Site {
    fn new(files: &[(&str, Vec<u8>)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for (name, bytes) in files {
            fs::write(dir.path().join(name), bytes).unwrap();
        }
        let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
        let http = http(dir.path(), false);
        Self { dir, handler, http }
    }

    /// One copy of the document per interface.
    fn copies(bytes: &[u8]) -> Self {
        let files = FACES.map(|face| (face, bytes.to_vec()));
        let site = Self::new(&[]);
        for (face, bytes) in files {
            fs::write(site.path(&doc(face)), bytes).unwrap();
        }
        site
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Does one thing over each interface: `docx <cli> --json` (`{dir}` in `cli` stands for the
    /// served directory), the MCP `tool` and a `POST` to `route`, both with what `args` gives for
    /// `mcp` and `http`. Returns whether every one succeeded; panics if they disagree.
    async fn all(
        &self,
        cli: &[&str],
        tool: &str,
        route: &str,
        args: impl Fn(&str) -> Value,
    ) -> bool {
        let dir = s(self.dir.path());
        let cli: Vec<String> = cli.iter().map(|a| a.replace("{dir}", dir)).collect();
        let cli: Vec<&str> = cli.iter().map(String::as_str).chain(["--json"]).collect();
        let ok = [
            docx(&cli).status.success(),
            !tool_failed(&mcp_call(&self.handler, false, tool, args("mcp")).await),
            post(&self.http, route, args("http")).await.0 == StatusCode::OK,
        ];
        assert!(ok.iter().all(|o| *o == ok[0]), "{tool}: {ok:?}");
        ok[0]
    }

    /// What `read` finds in each interface's file; panics unless the three are the same.
    fn same<T: PartialEq + std::fmt::Debug>(
        &self,
        name: impl Fn(&str) -> String,
        read: impl Fn(&Path) -> T,
    ) -> T {
        let [cli, mcp, http] = FACES.map(|face| read(&self.path(&name(face))));
        assert_eq!(cli, mcp);
        assert_eq!(cli, http);
        cli
    }

    fn bytes(&self) -> [Vec<u8>; 3] {
        FACES.map(|face| fs::read(self.path(&doc(face))).unwrap())
    }
}

fn http(root: &Path, read_only: bool) -> Http {
    let (_addr, config) = HardenedServeConfig::from_options(&ServeOptions::loopback(8788)).unwrap();
    let token = config.auth.auth.token().unwrap().to_string();
    let scope = PathScope::new(Some(root)).unwrap();
    Http {
        app: harden_router(serve::build_router(scope, read_only), &config),
        token,
    }
}

fn docx(args: &[&str]) -> Output {
    Process::new(env!("CARGO_BIN_EXE_docx"))
        .args(args)
        .output()
        .unwrap()
}

fn stdout_json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{e}: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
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

fn tool_failed(reply: &Value) -> bool {
    reply["error"].is_object() || reply["result"]["isError"] == true
}

fn structured(reply: &Value) -> Value {
    assert!(!tool_failed(reply), "{reply}");
    reply["result"]["structuredContent"].clone()
}

/// Sends one request; returns the status with the parsed JSON reply.
async fn send(http: &Http, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "127.0.0.1:8788")
        .header(header::AUTHORIZATION, format!("Bearer {}", http.token));
    let request = match body {
        Some(body) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => builder.body(Body::empty()),
    }
    .unwrap();
    let response = http.app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

async fn post(http: &Http, uri: &str, body: Value) -> (StatusCode, Value) {
    send(http, "POST", uri, Some(body)).await
}

fn open(doc: &Path) -> DocxDocument {
    DocxDocument::open(doc).unwrap()
}

/// The first `key` of the value, nearest the top.
fn field(value: &Value, key: &str) -> Value {
    let inner = |values: &mut dyn Iterator<Item = &Value>| {
        values
            .map(|v| field(v, key))
            .find(|found| !found.is_null())
            .unwrap_or(Value::Null)
    };
    match value {
        Value::Object(map) => match map.get(key) {
            Some(found) => found.clone(),
            None => inner(&mut map.values()),
        },
        Value::Array(items) => inner(&mut items.iter()),
        _ => Value::Null,
    }
}

/// `key` of the paragraph at `target`.
fn para(doc: &Path, target: &str, key: &str) -> Value {
    let paragraph = serde_json::to_value(ops::get(doc, Some(target)).unwrap()).unwrap();
    field(&paragraph, key)
}

// ---------------------------------------------------------------- protection

#[tokio::test]
async fn first_rev_2_acceptance_case_over_cli_mcp_and_http() {
    let site = Site::copies(&contract());
    let (cli_doc, target) = ("{dir}/cli.docx", "/body/p[3]");

    // 1. every interface reports the protection
    let file = site.path("cli.docx");
    let shown = docx(&["outline", s(&file)]);
    let shown = String::from_utf8_lossy(&shown.stdout).into_owned();
    assert!(shown.contains("protection: comments only"), "{shown}");
    let args = json!({ "path": "mcp.docx" });
    let outlines = [
        stdout_json(&docx(&["outline", s(&file), "--json"])),
        structured(&mcp_call(&site.handler, true, "inspect/outline", args).await),
        send(&site.http, "GET", "/api/outline?path=http.docx", None)
            .await
            .1,
    ];
    for outline in &outlines {
        assert_eq!(
            outline["protection"],
            json!({ "kind": "comments", "enforced": true, "formatting": false }),
            "{outline}"
        );
        assert_eq!(outline["comment_count"], 1);
        assert_eq!(outline["revision_count"], 1);
    }

    // 2. a comment is allowed and leaves the protection in place
    let comment = "기간 재검토";
    let added = site
        .all(
            &["comments", cli_doc, "add", target, "--text", comment],
            "edit/comments_edit",
            "/api/comments/edit",
            |face| json!({ "path": doc(face), "action": "add", "target": target, "text": comment }),
        )
        .await;
    assert!(added);
    let state = site.same(doc, |p| {
        let doc = open(p);
        (doc.comments().len(), doc.protection().map(|p| p.kind))
    });
    assert_eq!(state, (2, Some(ProtectionKind::Comments)));
    let commented = site.bytes();

    // 3. a text edit is refused and changes nothing
    let term = "계약 기간은 10년으로 한다.";
    let set = |face: &str| json!({ "path": doc(face), "target": target, "text": term });
    let edited = site
        .all(
            &["set", cli_doc, target, "--text", term],
            "edit/set_paragraph",
            "/api/set",
            set,
        )
        .await;
    assert!(!edited);
    assert_eq!(site.bytes(), commented);

    // 4. sanitizing needs the protection lifted, and then leaves the source alone
    let clean = |face: &str| format!("clean-{face}.docx");
    let sanitize = |force: bool| move |face: &str| json!({ "path": doc(face), "output_path": clean(face), "force_unprotect": force });
    let cli = [
        "sanitize",
        cli_doc,
        "-o",
        "{dir}/clean-cli.docx",
        "--force-unprotect",
    ];
    let (tool, route) = ("edit/sanitize", "/api/sanitize");
    assert!(!site.all(&cli[..4], tool, route, sanitize(false)).await);
    for face in FACES {
        assert!(!site.path(&clean(face)).exists(), "{face}");
    }
    assert!(site.all(&cli, tool, route, sanitize(true)).await);
    assert_eq!(site.bytes(), commented);
    let cleaned = site.same(clean, |p| {
        let doc = open(p);
        let header = serde_json::to_value(doc.sections()).unwrap().to_string();
        let body = serde_json::to_value(ops::get(p, None).unwrap()).unwrap();
        (
            doc.comments().len(),
            doc.revisions().len(),
            doc.protection().is_none(),
            header.contains(HEADER_TEXT),
            body.to_string().contains("내부 메모"),
        )
    });
    assert_eq!(cleaned, (0, 0, true, true, false));

    // 5. the same text edit goes through when forced, and the protection is gone
    let forced = site
        .all(
            &["set", cli_doc, target, "--text", term, "--force-unprotect"],
            "edit/set_paragraph",
            "/api/set",
            |face| {
                let mut args = set(face);
                args["force_unprotect"] = json!(true);
                args
            },
        )
        .await;
    assert!(forced);
    assert!(site.same(doc, |p| open(p).protection().is_none()));
}

// -------------------------------------------------------------------- styles

#[tokio::test]
async fn styles_are_listed_and_a_style_box_and_tabs_are_set_over_cli_mcp_and_http() {
    let site = Site::copies(&minutes(false, false));
    let cli_doc = "{dir}/cli.docx";
    let (tool, route) = ("edit/set_paragraph", "/api/set");

    // the list
    let file = site.path("cli.docx");
    let expected = serde_json::to_value(ops::styles_list(&file).unwrap()).unwrap();
    let ids: Vec<&str> = expected
        .as_array()
        .unwrap()
        .iter()
        .map(|style| style["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["Normal", "Heading1"]);
    assert_eq!(expected[0]["is_default"], true);
    assert_eq!(expected[1]["heading_level"], 1);
    assert_eq!(expected[1]["font_size_half_pt"], 32);
    assert_eq!(expected[1]["bold"], true);
    let args = json!({ "path": "mcp.docx" });
    let listed = structured(&mcp_call(&site.handler, true, "inspect/list_styles", args).await);
    let served = send(&site.http, "GET", "/api/styles?path=http.docx", None).await;
    assert_eq!(
        stdout_json(&docx(&["styles", s(&file), "--json"])),
        expected
    );
    assert_eq!(listed["styles"], expected);
    assert_eq!(served, (StatusCode::OK, expected.clone()));
    let shown = docx(&["styles", s(&file)]);
    let shown = String::from_utf8_lossy(&shown.stdout).into_owned();
    assert!(shown.contains("Heading1\theading 1\th1\t"), "{shown}");
    assert!(
        shown.contains("16pt") && shown.contains("default"),
        "{shown}"
    );

    // a style alone changes the style and nothing else
    let quoted = site
        .all(
            &["set", cli_doc, "/body/p[2]", "--style", "Quote"],
            tool,
            route,
            |face| json!({ "path": doc(face), "target": "/body/p[2]", "style": "Quote" }),
        )
        .await;
    assert!(quoted);
    let look = site.same(doc, |p| {
        let has_quote = ops::styles_list(p).unwrap().iter().any(|s| s.id == "Quote");
        (
            para(p, "/body/p[2]", "style"),
            para(p, "/body/p[2]", "text"),
            has_quote,
        )
    });
    assert_eq!(look, (json!("Quote"), json!("일시: 2026-12-07"), true));

    // fill, borders and tab stops, set and then cleared
    let target = "/body/p[3]";
    let boxed = site
        .all(
            &[
                "set",
                cli_doc,
                target,
                "--shading",
                "FFF2CC",
                "--border-box",
                "single:6:1F4E79",
                "--tab",
                "80:right:dot",
            ],
            tool,
            route,
            |face| {
                json!({
                    "path": doc(face), "target": target,
                    "shading": "FFF2CC", "border_box": "single:6:1F4E79",
                    "tabs": [{ "pos_twips": 4535, "align": "right", "leader": "dot" }]
                })
            },
        )
        .await;
    assert!(boxed);
    let read = |p: &Path| ["shading", "borders", "tabs", "text"].map(|key| para(p, target, key));
    let edge = json!({ "style": "single", "size_eighths_pt": 6, "color": "1F4E79" });
    let [shading, borders, tabs, kept] = site.same(doc, read);
    assert_eq!(shading, "FFF2CC");
    for side in ["top", "bottom", "left", "right"] {
        assert_eq!(borders[side], edge, "{side}: {borders}");
    }
    assert_eq!(
        tabs,
        json!([{ "pos_twips": 4535, "align": "right", "leader": "dot" }])
    );
    assert_eq!(kept, "안건: 계약 검토");

    let cleared = site
        .all(
            &[
                "set",
                cli_doc,
                target,
                "--shading",
                "clear",
                "--border-box",
                "clear",
                "--clear-tabs",
            ],
            tool,
            route,
            |face| {
                json!({
                    "path": doc(face), "target": target,
                    "clear_shading": true, "clear_borders": true, "clear_tabs": true
                })
            },
        )
        .await;
    assert!(cleared);
    let [shading, borders, tabs, kept] = site.same(doc, read);
    assert_eq!(
        (shading, borders, tabs),
        (Value::Null, Value::Null, Value::Null)
    );
    assert_eq!(kept, "안건: 계약 검토");
}

// ----------------------------------------------------------------- templates

/// `new` from the template over one interface; whether it succeeded.
async fn create(site: &Site, face: &str, from: &str, out: &str) -> bool {
    let args = json!({ "output_path": out, "from_template": from });
    match face {
        "cli" => {
            let (out, from) = (site.path(out), site.path(from));
            docx(&["new", s(&out), "--from", s(&from), "--json"])
                .status
                .success()
        }
        "mcp" => {
            let mut args = args;
            if from.ends_with(".dotm") && !out.ends_with(".docm") {
                let refused = mcp_call(&site.handler, false, "new", args.clone()).await;
                assert!(
                    refused.to_string().contains("allow_macro_loss"),
                    "{refused}"
                );
                args["allow_macro_loss"] = json!(true);
            }
            !tool_failed(&mcp_call(&site.handler, false, "new", args).await)
        }
        _ => post(&site.http, "/api/new", args).await.0 == StatusCode::OK,
    }
}

fn has_macros(bytes: &[u8]) -> bool {
    bytes.windows(VBA.len()).any(|w| w == VBA.as_bytes())
}

#[tokio::test]
async fn a_document_is_made_from_a_dotx_and_a_dotm_over_cli_mcp_and_http() {
    let site = Site::new(&[
        ("minutes.dotx", minutes(true, false)),
        ("minutes.dotm", minutes(true, true)),
    ]);
    for face in FACES {
        for (from, to, macros) in [
            ("minutes.dotx", "plain.docx", false),
            ("minutes.dotm", "stripped.docx", false),
            ("minutes.dotm", "macros.docm", true),
        ] {
            let name = format!("{face}-{to}");
            assert!(create(&site, face, from, &name).await, "{name}");
            let made = site.path(&name);
            assert_eq!(has_macros(&fs::read(&made).unwrap()), macros, "{name}");
            assert_eq!(para(&made, "/body/p[1]", "text"), MINUTES, "{name}");
            assert_eq!(para(&made, "/body/p[1]", "style"), "Heading1", "{name}");
        }
        // an existing destination is refused and kept
        let name = format!("{face}-plain.docx");
        let kept = fs::read(site.path(&name)).unwrap();
        assert!(!create(&site, face, "minutes.dotm", &name).await, "{name}");
        assert_eq!(fs::read(site.path(&name)).unwrap(), kept);
    }
    for template in ["minutes.dotx", "minutes.dotm"] {
        let vba = template.ends_with('m');
        assert_eq!(fs::read(site.path(template)).unwrap(), minutes(true, vba));
    }
}

#[tokio::test]
async fn mcp_keeps_template_protection_and_asks_before_a_merge_drops_macros() {
    let site = Site::new(&[
        ("minutes.dotx", minutes(true, false)),
        ("minutes.dotm", minutes(true, true)),
    ]);
    let call = |tool, args| mcp_call(&site.handler, false, tool, args);
    let protect = json!({ "path": "minutes.dotx", "kind": "forms" });
    let protected = call("edit/protection_set", protect).await;
    assert!(!tool_failed(&protected), "{protected}");
    for (output, force, kind) in [
        ("kept.docx", false, json!("forms")),
        ("free.docx", true, Value::Null),
    ] {
        let args = json!({ "output_path": output, "from_template": "minutes.dotx", "force_unprotect": force });
        let made = call("new", args).await;
        assert!(!tool_failed(&made), "{made}");
        let outline = json!(ops::outline(&site.path(output)).unwrap());
        assert_eq!(outline["protection"]["kind"], kind, "{output}");
    }

    let mut merge =
        json!({ "path": "minutes.dotm", "out_dir": "merged", "records": [{ "a": "b" }] });
    let refused = call("edit/merge", merge.clone()).await;
    assert!(
        refused.to_string().contains("allow_macro_loss"),
        "{refused}"
    );
    assert!(!site.path("merged").exists());
    merge["allow_macro_loss"] = json!(true);
    let merged = call("edit/merge", merge).await;
    assert!(!tool_failed(&merged), "{merged}");
    assert!(!has_macros(
        &fs::read(site.path("merged/0001.docx")).unwrap()
    ));
}

// ------------------------------------------------------- read-only and root

/// `docx_sanitize` and `docx_new` from a template, writing `clean.docx` and `made.docx`.
fn writes() -> [(&'static str, &'static str, Value); 2] {
    [
        (
            "edit/sanitize",
            "/api/sanitize",
            json!({ "path": "doc.docx", "output_path": "clean.docx" }),
        ),
        (
            "new",
            "/api/new",
            json!({ "output_path": "made.docx", "from_template": "minutes.dotx" }),
        ),
    ]
}

#[tokio::test]
async fn read_only_refuses_sanitize_and_new_from_a_template_and_keeps_the_styles_list() {
    let site = Site::new(&[
        ("doc.docx", minutes(false, false)),
        ("minutes.dotx", minutes(true, false)),
    ]);
    let read_only = http(site.dir.path(), true);
    for (tool, route, args) in writes() {
        let reply = mcp_call(&site.handler, true, tool, args.clone()).await;
        assert!(tool_failed(&reply), "{tool}: {reply}");
        let (status, body) = post(&read_only, route, args).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route}: {body}");
    }
    for left in ["clean.docx", "made.docx"] {
        assert!(!site.path(left).exists(), "{left}");
    }
    assert_eq!(
        fs::read(site.path("doc.docx")).unwrap(),
        minutes(false, false)
    );

    let args = json!({ "path": "doc.docx" });
    let reply = mcp_call(&site.handler, true, "inspect/list_styles", args).await;
    assert_eq!(structured(&reply)["styles"][0]["id"], "Normal");
    let (status, styles) = send(&read_only, "GET", "/api/styles?path=doc.docx", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(styles[0]["id"], "Normal");
}

#[tokio::test]
async fn styles_sanitize_and_templates_stay_inside_the_root() {
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("root");
    fs::create_dir(&root).unwrap();
    for (name, bytes) in [
        ("root/doc.docx", minutes(false, false)),
        ("root/minutes.dotx", minutes(true, false)),
        ("secret.docx", minutes(false, false)),
        ("secret.dotx", minutes(true, false)),
    ] {
        fs::write(outer.path().join(name), bytes).unwrap();
    }
    let handler = DocxMcp::new(PathScope::new(Some(&root)).unwrap());
    let app = http(&root, false);
    let escaped = outer.path().join("escaped.docx");

    let refused = |reply: &Value| reply.to_string().contains("outside --root");
    for (tool, route, args) in writes() {
        // What is read outside, then what is written outside.
        let (mut read, mut write) = (args.clone(), args);
        match tool {
            "edit/sanitize" => read["path"] = json!("../secret.docx"),
            _ => read["from_template"] = json!("../secret.dotx"),
        }
        write["output_path"] = json!(s(&escaped));
        for args in [read, write] {
            let reply = mcp_call(&handler, false, tool, args.clone()).await;
            assert!(tool_failed(&reply) && refused(&reply), "{tool}: {reply}");
            let (status, body) = post(&app, route, args).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{route}: {body}");
            assert!(refused(&body), "{route}: {body}");
        }
    }
    let args = json!({ "path": s(&outer.path().join("secret.docx")) });
    let reply = mcp_call(&handler, false, "inspect/list_styles", args).await;
    assert!(tool_failed(&reply) && refused(&reply), "{reply}");
    let uri = "/api/styles?path=..%2Fsecret.docx";
    assert_eq!(send(&app, "GET", uri, None).await.0, StatusCode::FORBIDDEN);

    for left in [escaped, root.join("clean.docx"), root.join("made.docx")] {
        assert!(!left.exists(), "{}", left.display());
    }
}
