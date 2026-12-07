//! v0.4.0 interfaces end to end: page setup, headers and footers, footnotes and endnotes, image
//! resize and PDF export, each the same over CLI, MCP and HTTP, kept inside `--root` and refused
//! by `--read-only`.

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

const CONTRACT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/contract_kr.docx"
);

/// A served directory with one copy of the fixture per interface: `cli.docx`, `mcp.docx` and
/// `http.docx`.
struct Site {
    dir: tempfile::TempDir,
    handler: DocxMcp,
    http: Http,
}

/// Hardened router rooted at a [`Site`], with the bearer token it accepts.
struct Http {
    app: Router,
    token: String,
}

const COPIES: [&str; 3] = ["cli.docx", "mcp.docx", "http.docx"];

impl Site {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for name in COPIES {
            fs::copy(CONTRACT, dir.path().join(name)).unwrap();
        }
        let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
        let http = http(dir.path(), false);
        Self { dir, handler, http }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Makes one edit over each interface: `docx <cli> --json` on `cli.docx` (`{}` in `cli`
    /// stands for the file), the MCP `tool` on `mcp.docx` and a `POST` to `route` on `http.docx`,
    /// both with `args`. Returns whether every one succeeded; panics if they disagree.
    async fn edit(&self, cli: &[&str], tool: &str, route: &str, args: Value) -> bool {
        let file = self.path("cli.docx");
        let cli: Vec<&str> = cli
            .iter()
            .map(|a| if *a == "{}" { s(&file) } else { a })
            .collect();
        let with = |name: &str| {
            let mut args = args.clone();
            args["path"] = json!(name);
            args
        };
        let ok = [
            docx(&[&cli[..], &["--json"]].concat()).status.success(),
            !tool_failed(&mcp_call(&self.handler, false, tool, with("mcp.docx")).await),
            post(&self.http, route, with("http.docx")).await.0 == StatusCode::OK,
        ];
        assert!(ok.iter().all(|o| *o == ok[0]), "{tool} {args}: {ok:?}");
        ok[0]
    }

    /// What `read` finds in each copy; panics unless the three are the same.
    fn same<T: PartialEq + std::fmt::Debug>(&self, read: impl Fn(&Path) -> T) -> T {
        let [cli, mcp, http] = COPIES.map(|name| read(&self.path(name)));
        assert_eq!(cli, mcp);
        assert_eq!(cli, http);
        cli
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

fn s(path: &Path) -> &str {
    path.to_str().unwrap()
}

async fn mcp_call(handler: &DocxMcp, read_only: bool, name: &str, args: Value) -> Value {
    let line = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": name, "arguments": args }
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

fn sections(doc: &Path) -> Value {
    serde_json::to_value(DocxDocument::open(doc).unwrap().sections()).unwrap()
}

fn notes(doc: &Path) -> Value {
    serde_json::to_value(ops::notes_list(doc).unwrap()).unwrap()
}

// ---------------------------------------------------------------- page setup

#[tokio::test]
async fn page_setup_is_the_same_over_cli_mcp_and_http() {
    let site = Site::new();
    let cli = [
        "page-setup",
        "{}",
        "--paper",
        "letter",
        "--landscape",
        "--margin-top-mm",
        "20",
        "--margin-left-mm",
        "12.7",
        "--page-num-start",
        "3",
        "--different-first-page",
        "true",
    ];
    let args = json!({
        "paper": "letter", "landscape": true, "margin_top_mm": 20, "margin_left_mm": 12.7,
        "page_num_start": 3, "different_first_page": true
    });
    assert!(
        site.edit(&cli, "docx_page_setup", "/api/page-setup", args)
            .await
    );
    let section = site.same(sections)[0].clone();
    assert_eq!(
        (&section["width_twips"], &section["height_twips"]),
        (&json!(15840), &json!(12240))
    );
    assert_eq!(section["landscape"], true);
    assert_eq!(section["margins"]["top_twips"], 1134);
    assert_eq!(section["margins"]["left_twips"], 720);
    assert_eq!(section["page_num_start"], 3);
    assert_eq!(section["different_first_page"], true);

    // Back upright on A5, with the page number left to follow on.
    let cli = [
        "page-setup",
        "{}",
        "--paper",
        "a5",
        "--portrait",
        "--clear-page-num-start",
    ];
    let args = json!({ "paper": "a5", "landscape": false, "clear_page_num_start": true });
    assert!(
        site.edit(&cli, "docx_page_setup", "/api/page-setup", args)
            .await
    );
    let section = site.same(sections)[0].clone();
    assert_eq!(section["width_twips"], 8391);
    assert_eq!(section["height_twips"], 11906);
    assert!(section["page_num_start"].is_null(), "{section}");

    // An unknown paper, a margin that is no length and a section the document lacks are refused.
    let before = site.same(|doc| fs::read(doc).unwrap());
    for (cli, args) in [
        (["--paper", "b5"], json!({ "paper": "b5" })),
        (["--margin-left-mm", "-1"], json!({ "margin_left_mm": -1 })),
        (
            ["--section", "9"],
            json!({ "section_index": 9, "paper": "a4" }),
        ),
    ] {
        let cli = ["page-setup", "{}", cli[0], cli[1], "--landscape"];
        let ok = site.edit(&cli, "docx_page_setup", "/api/page-setup", args.clone());
        assert!(!ok.await, "{args}");
    }
    assert_eq!(site.same(|doc| fs::read(doc).unwrap()), before);
}

// ---------------------------------------------------------------- headers and footers

/// The text of the header or footer `kind` of the first section.
fn story(doc: &Path, kind: &str) -> Option<String> {
    let section = sections(doc)[0].clone();
    let refs = section[format!("{kind}_refs")].as_array().unwrap().clone();
    let found = refs.iter().find(|r| r["slot"] == "default")?;
    Some(found["blocks"].to_string())
}

#[tokio::test]
async fn headers_and_footers_are_set_cleared_and_inherited_over_cli_mcp_and_http() {
    let site = Site::new();
    let route = "/api/header-footer";
    let cli = [
        "header",
        "{}",
        "--text",
        "머리글 Header",
        "--align",
        "right",
    ];
    let args = json!({ "kind": "header", "text": "머리글 Header", "align": "right" });
    assert!(site.edit(&cli, "docx_header_footer", route, args).await);
    let cli = ["footer", "{}", "--page-numbers", "page-of-total"];
    let args = json!({ "kind": "footer", "page_numbers": "page_of_total" });
    assert!(site.edit(&cli, "docx_header_footer", route, args).await);
    site.same(sections);
    let header = site.same(|doc| story(doc, "header")).unwrap();
    assert!(header.contains("머리글 Header"), "{header}");
    let footer = site.same(|doc| story(doc, "footer")).unwrap();
    assert!(
        footer.contains("NUMPAGES") || footer.contains("Page"),
        "{footer}"
    );
    assert!(!footer.contains("머리글"), "{footer}");

    // A first-page header leaves the default one alone.
    let cli = ["header", "{}", "--slot", "first", "--text", "표지 Cover"];
    let args = json!({ "kind": "header", "slot": "first", "text": "표지 Cover" });
    assert!(site.edit(&cli, "docx_header_footer", route, args).await);
    assert_eq!(site.same(|doc| story(doc, "header")).unwrap(), header);
    assert!(site.same(sections).to_string().contains("표지 Cover"));

    // Cleared it shows nothing; inherited it is gone from the section.
    let cli = ["header", "{}", "--clear"];
    let args = json!({ "kind": "header", "clear": true });
    assert!(site.edit(&cli, "docx_header_footer", route, args).await);
    let blank = site.same(|doc| story(doc, "header"));
    assert!(blank.is_none_or(|b| !b.contains("머리글")));
    let cli = ["footer", "{}", "--inherit"];
    let args = json!({ "kind": "footer", "inherit": true });
    assert!(site.edit(&cli, "docx_header_footer", route, args).await);
    assert_eq!(site.same(|doc| story(doc, "footer")), None);

    // Two actions at once, and none, are refused.
    let before = site.same(|doc| fs::read(doc).unwrap());
    let cli = ["header", "{}", "--text", "x", "--clear"];
    let args = json!({ "kind": "header", "text": "x", "clear": true });
    assert!(!site.edit(&cli, "docx_header_footer", route, args).await);
    let args = json!({ "kind": "footer" });
    assert!(
        !site
            .edit(&["footer", "{}"], "docx_header_footer", route, args)
            .await
    );
    assert_eq!(site.same(|doc| fs::read(doc).unwrap()), before);
}

// ---------------------------------------------------------------- notes

#[tokio::test]
async fn notes_are_listed_added_edited_and_deleted_over_cli_mcp_and_http() {
    let site = Site::new();
    let route = "/api/notes/edit";
    let cli = ["notes", "{}", "add", "/body/p[2]", "각주 Footnote"];
    let args = json!({ "action": "add", "target": "/body/p[2]", "text": "각주 Footnote" });
    assert!(site.edit(&cli, "docx_notes_edit", route, args).await);
    let cli = [
        "notes",
        "{}",
        "add",
        "/body/p[1]",
        "미주 Endnote",
        "--kind",
        "endnote",
        "--at-char",
        "2",
    ];
    let args = json!({
        "action": "add", "kind": "endnote", "target": "/body/p[1]", "at_char": 2,
        "text": "미주 Endnote"
    });
    assert!(site.edit(&cli, "docx_notes_edit", route, args).await);
    let listed = site.same(notes);
    let listed = listed.as_array().unwrap();
    assert_eq!(listed.len(), 2, "{listed:?}");
    // Listed as the body refers to them: the endnote of paragraph 1 first.
    let (end, foot) = (&listed[0], &listed[1]);
    assert_eq!(
        (&foot["kind"], &foot["text"], &foot["anchor_path"]),
        (
            &json!("footnote"),
            &json!("각주 Footnote"),
            &json!("/body/p[2]")
        )
    );
    assert_eq!(
        (&end["kind"], &end["text"], &end["anchor_path"]),
        (
            &json!("endnote"),
            &json!("미주 Endnote"),
            &json!("/body/p[1]")
        )
    );

    // The list reads the same from each interface.
    let expected = notes(&site.path("cli.docx"));
    let out = docx(&["notes", s(&site.path("cli.docx")), "list", "--json"]);
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        expected
    );
    let reply = mcp_call(
        &site.handler,
        true,
        "docx_notes_list",
        json!({ "path": "cli.docx" }),
    );
    assert_eq!(
        reply.await["result"]["structuredContent"]["notes"],
        expected
    );
    let read_only = http(site.dir.path(), true);
    let (status, body) = send(&read_only, "GET", "/api/notes?path=cli.docx", None).await;
    assert_eq!((status, body), (StatusCode::OK, expected));

    // Edit the footnote, delete the endnote.
    let (foot, end) = (foot["id"].to_string(), end["id"].to_string());
    let cli = ["notes", "{}", "edit", &foot, "고친 각주"];
    let args = json!({ "action": "edit", "id": foot.parse::<i32>().unwrap(), "text": "고친 각주" });
    assert!(site.edit(&cli, "docx_notes_edit", route, args).await);
    let cli = ["notes", "{}", "delete", &end, "--kind", "endnote"];
    let args = json!({ "action": "delete", "kind": "endnote", "id": end.parse::<i32>().unwrap() });
    assert!(site.edit(&cli, "docx_notes_edit", route, args).await);
    let listed = site.same(notes);
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
    assert_eq!(listed[0]["text"], "고친 각주");

    // A note that is not there cannot be edited.
    let cli = ["notes", "{}", "edit", "99", "x"];
    let args = json!({ "action": "edit", "id": 99, "text": "x" });
    assert!(!site.edit(&cli, "docx_notes_edit", route, args).await);
    assert_eq!(site.same(notes), listed);
}

// ---------------------------------------------------------------- image resize

/// Width and height in EMU of the first image of `/body/p[2]`.
fn image_size(doc: &Path) -> (u64, u64) {
    let para = serde_json::to_value(ops::get(doc, Some("/body/p[2]")).unwrap()).unwrap();
    let text = para.to_string();
    let field = |name: &str| {
        let at = text
            .find(name)
            .unwrap_or_else(|| panic!("no {name} in {text}"));
        let digits = text[at + name.len()..].split(|c: char| !c.is_ascii_digit());
        digits.clone().next().unwrap().parse().unwrap()
    };
    (field("\"width_emu\":"), field("\"height_emu\":"))
}

#[tokio::test]
async fn an_image_is_resized_over_cli_mcp_and_http() {
    let site = Site::new();
    let picture = site.path("dot.png");
    image::RgbaImage::from_pixel(8, 6, image::Rgba([0x1F, 0x4E, 0x79, 0xFF]))
        .save(&picture)
        .unwrap();
    for name in COPIES {
        let params = ops::InsertImageParams {
            after: Some("/body/p[1]".to_string()),
            width_mm: Some(40.0),
            ..ops::InsertImageParams::default()
        };
        ops::insert_image(&site.path(name), &picture, None, params).unwrap();
    }
    assert_eq!(site.same(image_size), (1_440_000, 1_080_000));

    // One side: the other keeps the 4:3 shape. Both: exactly those, however large.
    let cli = ["image", "{}", "resize", "/body/p[2]", "--width-mm", "20"];
    let args = json!({ "action": "resize", "target": "/body/p[2]", "width_mm": 20 });
    assert!(
        site.edit(&cli, "docx_image_insert", "/api/image", args)
            .await
    );
    assert_eq!(site.same(image_size), (720_000, 540_000));
    let cli = [
        "image",
        "{}",
        "resize",
        "/body/p[2]",
        "--height-mm",
        "30",
        "--index",
        "0",
    ];
    let args = json!({
        "action": "resize", "target": "/body/p[2]", "drawing_index": 0, "height_mm": 30
    });
    assert!(
        site.edit(&cli, "docx_image_insert", "/api/image", args)
            .await
    );
    assert_eq!(site.same(image_size), (1_440_000, 1_080_000));
    let cli = [
        "image",
        "{}",
        "resize",
        "/body/p[2]",
        "--width-mm",
        "5000",
        "--height-mm",
        "0.5",
    ];
    let args = json!({
        "action": "resize", "target": "/body/p[2]", "width_mm": 5000, "height_mm": 0.5
    });
    assert!(
        site.edit(&cli, "docx_image_insert", "/api/image", args)
            .await
    );
    assert_eq!(site.same(image_size), (180_000_000, 18_000));

    // No size, a size of nothing, and a paragraph without an image are refused.
    for (cli, args) in [
        (vec!["/body/p[2]"], json!({ "target": "/body/p[2]" })),
        (
            vec!["/body/p[2]", "--width-mm", "0"],
            json!({ "target": "/body/p[2]", "width_mm": 0 }),
        ),
        (
            vec!["/body/p[1]", "--width-mm", "20"],
            json!({ "target": "/body/p[1]", "width_mm": 20 }),
        ),
    ] {
        let cli = [vec!["image", "{}", "resize"], cli].concat();
        let mut args = args;
        args["action"] = json!("resize");
        let ok = site.edit(&cli, "docx_image_insert", "/api/image", args.clone());
        assert!(!ok.await, "{args}");
    }
    assert_eq!(site.same(image_size), (180_000_000, 18_000));

    // Without an action the route and the tool still insert.
    let args = json!({ "path": "mcp.docx", "image_path": "dot.png", "after": "/body/p[2]" });
    let reply = mcp_call(&site.handler, false, "docx_image_insert", args.clone()).await;
    assert!(!tool_failed(&reply), "{reply}");
    let (status, body) = post(&site.http, "/api/image", args).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

// ---------------------------------------------------------------- PDF export

fn host_has_hangul_font() -> bool {
    let mut fonts = cosmic_text::FontSystem::new();
    let mut buf = cosmic_text::Buffer::new(&mut fonts, cosmic_text::Metrics::new(16.0, 22.0));
    buf.set_text(
        "한",
        &cosmic_text::Attrs::new().family(cosmic_text::Family::SansSerif),
        cosmic_text::Shaping::Advanced,
        None,
    );
    buf.shape_until_scroll(&mut fonts, false);
    buf.layout_runs()
        .any(|run| run.glyphs.iter().any(|g| g.glyph_id != 0))
}

#[tokio::test]
async fn a_pdf_is_exported_over_cli_mcp_and_http() {
    let site = Site::new();
    if !host_has_hangul_font() {
        let english = site.path("en_seed.docx");
        ops::create_new(&english).unwrap();
        ops::set_paragraph(
            &english,
            None,
            ops::SetParagraphParams {
                target: "/body/p[1]".to_string(),
                text: Some("Contract Clause 1".to_string()),
                ..ops::SetParagraphParams::default()
            },
        )
        .unwrap();
        for name in COPIES {
            fs::copy(&english, site.path(name)).unwrap();
        }
    }
    let expected_source = fs::read(site.path("cli.docx")).unwrap();
    let pdf = site.path("cli.pdf");
    let out = docx(&["export", s(&site.path("cli.docx")), "-o", s(&pdf), "--json"]);
    assert!(out.status.success(), "{out:?}");
    let cli: Value = serde_json::from_slice(&out.stdout).unwrap();
    let args = json!({ "path": "mcp.docx", "output_path": "mcp.pdf" });
    let reply = mcp_call(&site.handler, false, "docx_export_pdf", args).await;
    assert!(!tool_failed(&reply), "{reply}");
    let mcp = &reply["result"]["structuredContent"];
    let args = json!({ "path": "http.docx", "output_path": "http.pdf" });
    let (status, http) = post(&site.http, "/api/export/pdf", args).await;
    assert_eq!(status, StatusCode::OK, "{http}");

    let bytes = fs::read(&pdf).unwrap();
    assert!(bytes.starts_with(b"%PDF-"));
    assert_eq!(cli["pages"], 1);
    for (reply, name) in [(&cli, "cli.pdf"), (mcp, "mcp.pdf"), (&http, "http.pdf")] {
        assert_eq!(reply["pages"], cli["pages"], "{name}");
        assert_eq!(reply["bytes_written"], bytes.len(), "{name}");
        assert!(reply["output"].as_str().unwrap().ends_with(name), "{reply}");
        assert_eq!(fs::read(site.path(name)).unwrap().len(), bytes.len());
    }

    // The document is never the output.
    let doc = site.path("cli.docx");
    assert!(!docx(&["export", s(&doc), "-o", s(&doc)]).status.success());
    let args = json!({ "path": "mcp.docx", "output_path": "mcp.docx" });
    assert!(tool_failed(
        &mcp_call(&site.handler, false, "docx_export_pdf", args).await
    ));
    let args = json!({ "path": "http.docx", "output_path": "http.docx" });
    let (status, _) = post(&site.http, "/api/export/pdf", args).await;
    assert!(status.is_client_error(), "{status}");
    site.same(|doc| assert_eq!(fs::read(doc).unwrap(), expected_source));
}

// ---------------------------------------------------------------- --read-only and --root

/// Every new write: its MCP tool, its route and arguments that would succeed on `doc.docx`.
fn writes() -> [(&'static str, &'static str, Value); 5] {
    [
        (
            "docx_page_setup",
            "/api/page-setup",
            json!({ "paper": "letter" }),
        ),
        (
            "docx_header_footer",
            "/api/header-footer",
            json!({ "kind": "header", "text": "x" }),
        ),
        (
            "docx_notes_edit",
            "/api/notes/edit",
            json!({ "action": "add", "target": "/body/p[1]", "text": "x" }),
        ),
        (
            "docx_image_insert",
            "/api/image",
            json!({ "action": "resize", "target": "/body/p[1]", "width_mm": 20 }),
        ),
        (
            "docx_export_pdf",
            "/api/export/pdf",
            json!({ "output_path": "out.pdf" }),
        ),
    ]
}

#[tokio::test]
async fn read_only_refuses_every_new_write_and_keeps_the_notes_list() {
    let dir = tempfile::tempdir().unwrap();
    let doc = dir.path().join("doc.docx");
    fs::copy(CONTRACT, &doc).unwrap();
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let read_only = http(dir.path(), true);
    for (tool, route, mut args) in writes() {
        args["path"] = json!("doc.docx");
        let reply = mcp_call(&handler, true, tool, args.clone()).await;
        assert!(tool_failed(&reply), "{tool}: {reply}");
        let (status, body) = post(&read_only, route, args).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route}: {body}");
    }
    assert_eq!(fs::read(&doc).unwrap(), fs::read(CONTRACT).unwrap());
    assert!(!dir.path().join("out.pdf").exists());

    let reply = mcp_call(
        &handler,
        true,
        "docx_notes_list",
        json!({ "path": "doc.docx" }),
    )
    .await;
    assert!(!tool_failed(&reply), "{reply}");
    let (status, _) = send(&read_only, "GET", "/api/notes?path=doc.docx", None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn nothing_new_reads_or_writes_outside_the_root() {
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("root");
    fs::create_dir(&root).unwrap();
    let (inside, outside) = (root.join("doc.docx"), outer.path().join("secret.docx"));
    fs::copy(CONTRACT, &inside).unwrap();
    fs::copy(CONTRACT, &outside).unwrap();
    let handler = DocxMcp::new(PathScope::new(Some(&root)).unwrap());
    let app = http(&root, false);

    let refused = |reply: &Value| reply.to_string().contains("outside --root");
    for (tool, route, args) in writes() {
        // The document outside, then the output outside.
        let mut read = args.clone();
        read["path"] = json!("../secret.docx");
        let mut write = args;
        write["path"] = json!("doc.docx");
        write["output_path"] = json!(s(&outer.path().join("escaped.out")));
        for args in [read, write] {
            let reply = mcp_call(&handler, false, tool, args.clone()).await;
            assert!(tool_failed(&reply) && refused(&reply), "{tool}: {reply}");
            let (status, body) = post(&app, route, args).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{route}: {body}");
            assert!(refused(&body), "{route}: {body}");
        }
    }
    let args = json!({ "path": s(&outside) });
    let reply = mcp_call(&handler, false, "docx_notes_list", args).await;
    assert!(tool_failed(&reply) && refused(&reply), "{reply}");
    let uri = "/api/notes?path=..%2Fsecret.docx";
    assert_eq!(send(&app, "GET", uri, None).await.0, StatusCode::FORBIDDEN);

    for doc in [&inside, &outside] {
        assert_eq!(fs::read(doc).unwrap(), fs::read(CONTRACT).unwrap());
    }
    assert!(!outer.path().join("escaped.out").exists());
}
