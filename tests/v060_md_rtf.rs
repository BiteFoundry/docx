//! v0.6.0 Markdown and RTF end to end: Korean GFM in through `import-md`, clean GFM and RTF
//! out, each the same over CLI, MCP and HTTP, the exports that return text allowed by
//! `--read-only`, everything that writes refused by it, and every path kept inside `--root`.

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
use bitefoundry_docx::{DocxDocument, MdBlock, MdInline, ParagraphAlign};
use bitefoundry_mcp::handle_json_line;
use bitefoundry_serve::{harden_router, HardenedServeConfig, ServeOptions};
use docx_cli::{
    mcp::{self, DocxMcp},
    md_import::parse_markdown,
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

const KO_MD: &str = "# 계약서 개요

가나다 **굵게** *기울임* ~~취소선~~ 그리고 `code` 와 [링크](https://example.com/ko)를 담는다.[^주]

## 목록

- 첫째
  - 안쪽 하나
  - 안쪽 둘
- 둘째

3. 셋
4. 넷

> 인용문 한 줄

```rust
fn main() {}
```

| 이름 | 가운데 | 금액 |
|:-----|:------:|-----:|
| 홍길동 | 가 | 100 |
| 김철수 | 나 | 200 |

[^주]: 각주 내용입니다.
";

/// What `KO_MD` comes back as: the same GFM, with the footnote numbered.
const KO_PARTS: [&str; 14] = [
    "# 계약서 개요",
    "가나다 **굵게** *기울임* ~~취소선~~ 그리고 `code` 와 [링크](https://example.com/ko)를 담는다.[^1]",
    "## 목록",
    "- 첫째\n  - 안쪽 하나\n  - 안쪽 둘\n- 둘째",
    "3. 셋\n4. 넷",
    "> 인용문 한 줄",
    "fn main() {}",
    "| 이름 | 가운데 | 금액 |",
    "| --- | :---: | ---: |",
    "| 홍길동 | 가 | 100 |",
    "| 김철수 | 나 | 200 |",
    "[^1]: 각주 내용입니다.",
    "```\n",
    "\n\n",
];

fn docx(args: &[&str]) -> Output {
    Process::new(env!("CARGO_BIN_EXE_docx"))
        .args(args)
        .output()
        .unwrap()
}

/// Standard output of a run that must succeed.
fn stdout(args: &[&str]) -> String {
    let out = docx(args);
    let text = String::from_utf8(out.stdout).unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {text} {err}");
    text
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

/// The structured result of a call that must succeed.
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

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

/// A root directory holding `ko.md` and the contract fixture as `contract.docx`.
fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("ko.md"), KO_MD).unwrap();
    fs::copy(CONTRACT, dir.path().join("contract.docx")).unwrap();
    dir
}

// ------------------------------------------------------------------ parser

#[test]
fn parser_builds_the_engine_tree_from_gfm() {
    let doc = parse_markdown(KO_MD);
    let text = |t: &str| MdInline::Text(t.to_string());
    assert_eq!(
        doc.blocks[0],
        MdBlock::Heading {
            level: 1,
            inlines: vec![text("계약서 개요")]
        }
    );
    let MdBlock::Paragraph(inlines) = &doc.blocks[1] else {
        panic!("{:?}", doc.blocks[1]);
    };
    assert!(inlines.contains(&MdInline::Bold(vec![text("굵게")])));
    assert!(inlines.contains(&MdInline::Italic(vec![text("기울임")])));
    assert!(inlines.contains(&MdInline::Strike(vec![text("취소선")])));
    assert!(inlines.contains(&MdInline::Code("code".to_string())));
    assert!(inlines.contains(&MdInline::Link {
        url: "https://example.com/ko".to_string(),
        children: vec![text("링크")]
    }));
    assert_eq!(
        inlines.last(),
        Some(&MdInline::FootnoteRef("주".to_string()))
    );

    // a tight item is a paragraph, and the nested list is a block of its item
    let MdBlock::List {
        ordered: false,
        items,
        ..
    } = &doc.blocks[3]
    else {
        panic!("{:?}", doc.blocks[3]);
    };
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].blocks[0], MdBlock::Paragraph(vec![text("첫째")]));
    let MdBlock::List { items: inner, .. } = &items[0].blocks[1] else {
        panic!("{:?}", items[0].blocks);
    };
    assert_eq!(inner.len(), 2);
    assert_eq!(items[1].blocks, [MdBlock::Paragraph(vec![text("둘째")])]);
    assert!(matches!(
        &doc.blocks[4],
        MdBlock::List { ordered: true, start: 3, items } if items.len() == 2
    ));
    assert_eq!(
        doc.blocks[5],
        MdBlock::BlockQuote(vec![MdBlock::Paragraph(vec![text("인용문 한 줄")])])
    );
    assert_eq!(
        doc.blocks[6],
        MdBlock::CodeBlock {
            lang: Some("rust".to_string()),
            text: "fn main() {}\n".to_string()
        }
    );
    let MdBlock::Table {
        headers,
        aligns,
        rows,
    } = &doc.blocks[7]
    else {
        panic!("{:?}", doc.blocks[7]);
    };
    assert_eq!(
        headers,
        &[vec![text("이름")], vec![text("가운데")], vec![text("금액")]]
    );
    assert_eq!(
        aligns,
        &[
            ParagraphAlign::Left,
            ParagraphAlign::Center,
            ParagraphAlign::Right
        ]
    );
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1][2], [text("200")]);
    assert_eq!(doc.blocks.len(), 8);
    assert_eq!(doc.footnotes.len(), 1);
    assert_eq!(doc.footnotes[0].label, "주");
    assert_eq!(
        doc.footnotes[0].blocks,
        [MdBlock::Paragraph(vec![text("각주 내용입니다.")])]
    );
}

#[test]
fn parser_keeps_images_html_and_odd_input_as_text_and_links() {
    let doc = parse_markdown("앞 ![그림](pic.png) 뒤 ![](only.png)\n\n---\n\n<div>\n표\n</div>\n");
    let MdBlock::Paragraph(inlines) = &doc.blocks[0] else {
        panic!("{:?}", doc.blocks[0]);
    };
    let link = |url: &str, label: &str| MdInline::Link {
        url: url.to_string(),
        children: vec![MdInline::Text(label.to_string())],
    };
    assert_eq!(inlines[1], link("pic.png", "그림"));
    assert_eq!(inlines[3], link("only.png", "only.png"));
    assert_eq!(doc.blocks[1], MdBlock::ThematicBreak);
    assert_eq!(
        doc.blocks[2],
        MdBlock::Paragraph(vec![MdInline::Text("<div>\n표\n</div>\n".to_string())])
    );

    // every input gives a document the engine can build, however odd or deeply nested
    let quotes = format!("{} 깊은 인용", ">".repeat(20_000));
    let lists = format!("{}깊은 목록", "- ".repeat(5_000));
    let emphasis = format!("{}가{}", "*_".repeat(3_000), "_*".repeat(3_000));
    for input in [
        "",
        "\u{0}",
        "| a |\n|--",
        "[^없음] [빈]() *닫히지 않음",
        "- [ ] 할 일\n1) 하나\n   > 인용\n\n       코드",
        &quotes,
        &lists,
        &emphasis,
    ] {
        let doc = parse_markdown(input);
        let bytes = DocxDocument::from_markdown_doc_bytes(&doc).unwrap();
        assert!(
            bytes.starts_with(b"PK"),
            "{:?}",
            &input[..input.len().min(40)]
        );
    }
}

// ------------------------------------------------------------------ round trip

#[tokio::test]
async fn korean_markdown_imports_and_exports_the_same_over_cli_mcp_and_http() {
    let dir = workspace();
    let at = |name: &str| dir.path().join(name);
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let (app, token) = hardened(dir.path(), false);

    // import: a file over CLI, MCP and HTTP, and the text itself over MCP and HTTP
    let said = stdout(&["import-md", s(&at("ko.md")), "-o", s(&at("cli.docx"))]);
    assert!(said.starts_with("Imported Markdown: "), "{said}");
    let said = stdout(&[
        "import-md",
        s(&at("ko.md")),
        "--output",
        s(&at("cli_json.docx")),
        "--json",
    ]);
    let said: Value = serde_json::from_str(&said).unwrap();
    assert!(said["output"].as_str().unwrap().ends_with("cli_json.docx"));
    for (output, source) in [
        ("mcp_file.docx", json!({ "markdown_path": "ko.md" })),
        ("mcp_text.docx", json!({ "markdown": KO_MD })),
    ] {
        let mut args = source.clone();
        args["output_path"] = json!(output);
        let made = mcp_ok(&handler, "new", args).await;
        assert!(made["output"].as_str().unwrap().ends_with(output), "{made}");

        let mut body = source;
        body["output_path"] = json!(output.replace("mcp", "http"));
        let (status, made) = post(&app, &token, "/api/import/md", body).await;
        assert_eq!(status, StatusCode::OK, "{made}");
    }

    let markdown = ops::export_md(&at("cli.docx"), Default::default(), None)
        .unwrap()
        .content
        .unwrap();
    let mut rest = markdown.clone();
    for part in KO_PARTS {
        assert!(rest.contains(part), "missing {part:?} in:\n{markdown}");
        rest = rest.replace(part, "");
    }
    assert_eq!(rest.trim(), "", "more than the Markdown that went in");
    assert!(!markdown.contains("<!--"));
    for name in [
        "cli_json.docx",
        "mcp_file.docx",
        "mcp_text.docx",
        "http_file.docx",
        "http_text.docx",
    ] {
        let outline = ops::outline(&at(name)).unwrap();
        assert_eq!(outline.headings.len(), 2, "{name}");
        let same = ops::export_md(&at(name), Default::default(), None).unwrap();
        assert_eq!(same.content.as_deref(), Some(markdown.as_str()), "{name}");
        assert_eq!(same.bytes, markdown.len());
    }

    // export-md: printed, as JSON and to a file
    let doc = s(&at("cli.docx")).to_string();
    assert_eq!(stdout(&["export-md", &doc]), markdown);
    let as_json: Value = serde_json::from_str(&stdout(&["export-md", &doc, "--json"])).unwrap();
    assert_eq!(
        as_json,
        json!({ "content": markdown, "bytes": markdown.len() })
    );
    let said = stdout(&["export-md", &doc, "-o", s(&at("cli.md"))]);
    assert!(said.starts_with("Exported Markdown: "), "{said}");
    assert!(said.trim_end().ends_with("cli.md"), "{said}");
    let inline = json!({ "markdown": markdown, "bytes": markdown.len() });
    let args = json!({ "path": "cli.docx" });
    assert_eq!(mcp_ok(&handler, "inspect/export_md", args).await, inline);
    let (status, body) = get(&app, &token, "/api/export/md?path=cli.docx").await;
    assert_eq!((status, body), (StatusCode::OK, inline));
    let args = json!({ "path": "cli.docx", "output_path": "mcp.md" });
    let wrote = mcp_ok(&handler, "export/md", args).await;
    assert_eq!(wrote["bytes"], markdown.len());
    assert!(wrote["output"].as_str().unwrap().ends_with("mcp.md"));
    assert!(wrote.get("content").is_none() && wrote.get("markdown").is_none());
    let body = json!({ "path": "cli.docx", "output_path": "http.md" });
    let (status, wrote) = post(&app, &token, "/api/export/md", body).await;
    assert_eq!(status, StatusCode::OK, "{wrote}");
    assert_eq!(wrote["bytes"], markdown.len());
    for name in ["cli.md", "mcp.md", "http.md"] {
        assert_eq!(read(&at(name)), markdown, "{name}");
    }

    // what came out goes back in as the same document
    stdout(&["import-md", s(&at("cli.md")), "-o", s(&at("again.docx"))]);
    assert_eq!(stdout(&["export-md", s(&at("again.docx"))]), markdown);

    // export-rtf: Korean as signed 16-bit Unicode escapes under code page 949
    let rtf = stdout(&["export-rtf", &doc]);
    for part in [
        r"{\rtf1\ansi\ansicpg949",
        r"\uc1",
        r"\u-21504?",
        "HYPERLINK",
    ] {
        assert!(rtf.contains(part), "missing {part:?}");
    }
    assert!(rtf.is_ascii() && rtf.trim_end().ends_with('}'));
    let as_json: Value = serde_json::from_str(&stdout(&["export-rtf", &doc, "--json"])).unwrap();
    assert_eq!(as_json, json!({ "content": rtf, "bytes": rtf.len() }));
    let said = stdout(&["export-rtf", &doc, "--output", s(&at("cli.rtf"))]);
    assert!(said.starts_with("Exported RTF: "), "{said}");
    let inline = json!({ "rtf": rtf, "bytes": rtf.len() });
    let args = json!({ "path": "cli.docx" });
    assert_eq!(mcp_ok(&handler, "inspect/export_rtf", args).await, inline);
    let (status, body) = get(&app, &token, "/api/export/rtf?path=cli.docx").await;
    assert_eq!((status, body), (StatusCode::OK, inline));
    let args = json!({ "path": "cli.docx", "output_path": "mcp.rtf" });
    let wrote = mcp_ok(&handler, "export/rtf", args).await;
    assert_eq!(wrote["bytes"], rtf.len());
    let body = json!({ "path": "cli.docx", "output_path": "http.rtf" });
    let (status, wrote) = post(&app, &token, "/api/export/rtf", body).await;
    assert_eq!(status, StatusCode::OK, "{wrote}");
    assert_eq!(wrote["bytes"], rtf.len());
    assert!(wrote["output"].as_str().unwrap().ends_with("http.rtf"));
    for name in ["cli.rtf", "mcp.rtf", "http.rtf"] {
        assert_eq!(read(&at(name)), rtf, "{name}");
    }
    // nothing but what was asked for is left behind
    let left = fs::read_dir(dir.path()).unwrap().count();
    assert_eq!(
        left,
        2 + 6 + 3 + 1 + 3,
        "{:?}",
        fs::read_dir(dir.path()).unwrap().collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn revision_views_agree_over_cli_mcp_and_http() {
    let dir = workspace();
    let doc = dir.path().join("contract.docx");
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let (app, token) = hardened(dir.path(), false);

    for (view, line) in [
        ("accepted", "지급 기한은 15일 이내입니다."),
        ("original", "지급 기한은 30일 이내입니다."),
        ("marked", "지급 기한은 ~~30일~~{++15일++} 이내입니다."),
    ] {
        let cli = stdout(&["export-md", s(&doc), "--revisions", view]);
        assert!(cli.lines().any(|l| l == line), "{view}:\n{cli}");
        assert!(!cli.contains("<!--"), "{view}");

        let args = json!({ "path": "contract.docx", "revisions": view });
        let reply = mcp_ok(&handler, "inspect/export_md", args).await;
        assert_eq!(reply["markdown"], cli.as_str(), "{view}");
        let uri = format!("/api/export/md?path=contract.docx&revisions={view}");
        let (status, body) = get(&app, &token, &uri).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["markdown"], cli.as_str(), "{view}");

        let out = format!("{view}.md");
        let args = json!({ "path": "contract.docx", "output_path": out, "revisions": view });
        mcp_ok(&handler, "export/md", args.clone()).await;
        assert_eq!(read(&dir.path().join(&out)), cli, "{view}");
        fs::remove_file(dir.path().join(&out)).unwrap();
        let (status, body) = post(&app, &token, "/api/export/md", args).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(read(&dir.path().join(&out)), cli, "{view}");
    }
    // without one, the accepted view
    let accepted = stdout(&["export-md", s(&doc), "--revisions", "accepted"]);
    assert_eq!(stdout(&["export-md", s(&doc)]), accepted);
    let reply = mcp_ok(
        &handler,
        "inspect/export_md",
        json!({ "path": "contract.docx" }),
    )
    .await;
    assert_eq!(reply["markdown"], accepted.as_str());

    let bad = docx(&["export-md", s(&doc), "--revisions", "latest"]);
    assert!(!bad.status.success() && bad.stdout.is_empty());
    let args = json!({ "path": "contract.docx", "revisions": "latest" });
    let bad = mcp_call(&handler, false, "inspect/export_md", args).await;
    assert!(tool_failed(&bad), "{bad}");
    let uri = "/api/export/md?path=contract.docx&revisions=latest";
    assert_eq!(get(&app, &token, uri).await.0, StatusCode::BAD_REQUEST);
    let body = json!({ "path": "contract.docx", "output_path": "bad.md", "revisions": "latest" });
    let (status, _) = post(&app, &token, "/api/export/md", body).await;
    assert!(status.is_client_error(), "{status}");
    assert!(!dir.path().join("bad.md").exists());
}

#[tokio::test]
async fn docx_new_ends_with_the_table_that_ends_the_markdown() {
    let dir = workspace();
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let (app, token) = hardened(dir.path(), false);
    let markdown = "# 합계\n\n| 항목 | 값 |\n|---|---|\n| 가 | 1 |\n";
    fs::write(dir.path().join("table.md"), markdown).unwrap();
    let last = |name: &str| {
        let body = serde_json::to_value(ops::get(&dir.path().join(name), None).unwrap()).unwrap();
        body["blocks"].as_array().unwrap().last().unwrap()["kind"].clone()
    };
    for (name, source) in [
        ("text.docx", json!({ "markdown": markdown })),
        ("file.docx", json!({ "markdown_path": "table.md" })),
    ] {
        let mut args = source;
        args["output_path"] = json!(name);
        mcp_ok(&handler, "new", args.clone()).await;
        assert_eq!(last(name), "table", "{name}");

        // An existing file is refused and kept.
        let kept = fs::read(dir.path().join(name)).unwrap();
        let again = mcp_call(&handler, false, "new", args.clone()).await;
        assert!(again.to_string().contains("cannot create"), "{again}");
        assert_eq!(fs::read(dir.path().join(name)).unwrap(), kept);

        // `/api/import/md` still replaces it and still ends with an empty paragraph.
        let (status, body) = post(&app, &token, "/api/import/md", args).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(last(name), "paragraph", "{name}");
    }
}

// ------------------------------------------------------------------ read-only, root, bad input

/// Every call that writes, as (MCP tool, HTTP route, arguments); `src` is the document they read.
fn writes(src: &str, out: &str) -> [(&'static str, &'static str, Value); 4] {
    let md = format!("{out}.md");
    [
        (
            "new",
            "/api/import/md",
            json!({ "output_path": format!("{out}.docx"), "markdown": "# 제목" }),
        ),
        (
            "new",
            "/api/import/md",
            json!({ "output_path": format!("{out}2.docx"), "markdown_path": "ko.md" }),
        ),
        (
            "export/md",
            "/api/export/md",
            json!({ "path": src, "output_path": md }),
        ),
        (
            "export/rtf",
            "/api/export/rtf",
            json!({ "path": src, "output_path": format!("{out}.rtf") }),
        ),
    ]
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn read_only_allows_the_exports_that_return_text_and_refuses_every_write() {
    let dir = workspace();
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let (app, token) = hardened(dir.path(), true);

    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string();
    let listed = handle_json_line(&list, &mcp::config(true), &handler)
        .await
        .unwrap();
    for tool in ["\"export_md\"", "\"export_rtf\""] {
        assert!(listed.contains(tool), "{tool} is hidden by --read-only");
    }
    for tool in ["docx_new", "docx_edit", "docx_export"] {
        let name = format!("\"name\":\"{tool}\"");
        assert!(!listed.contains(&name), "{tool} is listed with --read-only");
    }

    let args = json!({ "path": "contract.docx", "revisions": "marked" });
    let reply = mcp_call(&handler, true, "inspect/export_md", args).await;
    assert!(!tool_failed(&reply), "{reply}");
    let markdown = &reply["result"]["structuredContent"]["markdown"];
    assert!(markdown.as_str().unwrap().contains("{++15일++}"), "{reply}");
    let args = json!({ "path": "contract.docx" });
    let reply = mcp_call(&handler, true, "inspect/export_rtf", args).await;
    assert!(!tool_failed(&reply), "{reply}");
    let rtf = &reply["result"]["structuredContent"]["rtf"];
    assert!(rtf.as_str().unwrap().starts_with(r"{\rtf1\ansi\ansicpg949"));

    let uri = "/api/export/md?path=contract.docx&revisions=marked";
    let (status, body) = get(&app, &token, uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(&body["markdown"], markdown);
    let (status, body) = get(&app, &token, "/api/export/rtf?path=contract.docx").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(&body["rtf"], rtf);

    for (tool, route, args) in writes("contract.docx", "out") {
        let refused = mcp_call(&handler, true, tool, args.clone()).await;
        assert!(tool_failed(&refused), "{tool}: {refused}");
        let (status, body) = post(&app, &token, route, args).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route}: {body}");
        assert!(body.to_string().contains("--read-only"), "{body}");
    }
    assert_eq!(names(dir.path()), ["contract.docx", "ko.md"]);
    assert_eq!(
        fs::read(dir.path().join("contract.docx")).unwrap(),
        fs::read(CONTRACT).unwrap()
    );
}

#[tokio::test]
async fn root_keeps_every_input_and_output_inside() {
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("root");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("ko.md"), KO_MD).unwrap();
    fs::copy(CONTRACT, root.join("contract.docx")).unwrap();
    // what a call that escapes would read
    fs::write(outer.path().join("ko.md"), KO_MD).unwrap();
    fs::copy(CONTRACT, outer.path().join("contract.docx")).unwrap();
    let handler = DocxMcp::new(PathScope::new(Some(&root)).unwrap());
    let (app, token) = hardened(&root, false);

    for (tool, route) in [("inspect/export_md", "md"), ("inspect/export_rtf", "rtf")] {
        let escaped = mcp_call(&handler, false, tool, json!({ "path": "../contract.docx" })).await;
        assert!(tool_failed(&escaped), "{tool}");
        assert!(escaped.to_string().contains("outside --root"), "{escaped}");
        let uri = format!("/api/export/{route}?path=..%2Fcontract.docx");
        let (status, body) = get(&app, &token, &uri).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route}: {body}");
        let uri = format!("/api/export/{route}?path=missing.docx");
        assert_eq!(get(&app, &token, &uri).await.0, StatusCode::NOT_FOUND);
    }

    let absolute = outer.path().join("abs.docx");
    let escapes = writes("contract.docx", "../out")
        .into_iter()
        .chain(writes("../contract.docx", "out").into_iter().skip(2))
        .chain([
            (
                "new",
                "/api/import/md",
                json!({ "output_path": "in.docx", "markdown_path": "../ko.md" }),
            ),
            (
                "new",
                "/api/import/md",
                json!({ "output_path": absolute, "markdown": "# 제목" }),
            ),
        ]);
    for (tool, route, args) in escapes {
        let escaped = mcp_call(&handler, false, tool, args.clone()).await;
        assert!(tool_failed(&escaped), "{tool} {args}");
        assert!(escaped.to_string().contains("outside --root"), "{escaped}");
        let (status, body) = post(&app, &token, route, args.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route} {args}: {body}");
    }
    assert_eq!(names(&root), ["contract.docx", "ko.md"]);
    assert_eq!(names(outer.path()), ["contract.docx", "ko.md", "root"]);

    // inside the root the same calls write
    for (tool, _, args) in writes("contract.docx", "mcp") {
        mcp_ok(&handler, tool, args).await;
    }
    for (_, route, args) in writes("contract.docx", "http") {
        let (status, body) = post(&app, &token, route, args).await;
        assert_eq!(status, StatusCode::OK, "{route}: {body}");
    }
    assert_eq!(names(&root).len(), 2 + 8);
}

#[tokio::test]
async fn bad_arguments_and_same_file_outputs_fail_without_writing() {
    let dir = workspace();
    let at = |name: &str| dir.path().join(name);
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let (app, token) = hardened(dir.path(), false);
    let original = fs::read(CONTRACT).unwrap();

    // exactly one Markdown source
    for args in [
        json!({ "output_path": "out.docx" }),
        json!({ "output_path": "out.docx", "markdown_path": "ko.md", "markdown": "# 제목" }),
    ] {
        // without a source `docx_new` makes a blank document
        if args.get("markdown").is_some() {
            let bad = mcp_call(&handler, false, "new", args.clone()).await;
            assert!(tool_failed(&bad), "{bad}");
            assert!(bad.to_string().contains("at most one of"), "{bad}");
        }
        let (status, body) = post(&app, &token, "/api/import/md", args).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.to_string().contains("exactly one of"), "{body}");
    }
    let missing = json!({ "output_path": "out.docx", "markdown_path": "missing.md" });
    let bad = mcp_call(&handler, false, "new", missing.clone()).await;
    assert!(tool_failed(&bad), "{bad}");
    let (status, _) = post(&app, &token, "/api/import/md", missing).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    fs::write(at("latin1.md"), b"caf\xe9").unwrap();
    let not_utf8 = json!({ "output_path": "out.docx", "markdown_path": "latin1.md" });
    let bad = mcp_call(&handler, false, "new", not_utf8).await;
    assert!(bad.to_string().contains("UTF-8"), "{bad}");
    assert!(!at("out.docx").exists());

    // unknown and missing arguments
    for (tool, args) in [
        (
            "inspect/export_md",
            json!({ "path": "contract.docx", "output_path": "x.md" }),
        ),
        (
            "inspect/export_rtf",
            json!({ "path": "contract.docx", "revisions": "marked" }),
        ),
        ("export/rtf", json!({ "path": "contract.docx" })),
        ("export/md", json!({ "output_path": "x.md" })),
        ("new", json!({ "output_path": "x.docx", "markdown": 3 })),
        ("new", json!({ "markdown": "# 제목" })),
    ] {
        let bad = mcp_call(&handler, false, tool, args).await;
        assert!(tool_failed(&bad), "{tool}: {bad}");
    }
    assert!(!at("x.md").exists() && !at("x.docx").exists());

    // an output that is the input
    let same = json!({ "path": "contract.docx", "output_path": "contract.docx" });
    for (tool, route) in [
        ("export/md", "/api/export/md"),
        ("export/rtf", "/api/export/rtf"),
    ] {
        let bad = mcp_call(&handler, false, tool, same.clone()).await;
        assert!(tool_failed(&bad), "{tool}: {bad}");
        let (status, body) = post(&app, &token, route, same.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{route}: {body}");
    }
    let doc = at("contract.docx");
    for command in ["export-md", "export-rtf"] {
        let bad = docx(&[command, s(&doc), "-o", s(&doc)]);
        assert_eq!(bad.status.code(), Some(1), "{command}");
    }
    assert_eq!(fs::read(&doc).unwrap(), original);
    let same = json!({ "output_path": "ko.md", "markdown_path": "ko.md" });
    let bad = mcp_call(&handler, false, "new", same.clone()).await;
    assert!(tool_failed(&bad), "{bad}");
    let (status, _) = post(&app, &token, "/api/import/md", same).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let bad = docx(&[
        "import-md",
        s(&at("ko.md")),
        "-o",
        s(&at("ko.md")),
        "--json",
    ]);
    assert_eq!(bad.status.code(), Some(1));
    let envelope: Value = serde_json::from_slice(&bad.stdout).unwrap();
    assert_eq!(envelope["ok"], false, "{envelope}");
    assert_eq!(read(&at("ko.md")), KO_MD);
    assert_eq!(names(dir.path()), ["contract.docx", "ko.md", "latin1.md"]);

    // a Markdown file saved with a byte order mark still starts with its heading
    fs::write(at("bom.md"), format!("\u{feff}{KO_MD}")).unwrap();
    stdout(&["import-md", s(&at("bom.md")), "-o", s(&at("bom.docx"))]);
    assert_eq!(ops::outline(&at("bom.docx")).unwrap().headings.len(), 2);
}
