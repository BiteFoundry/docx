//! v0.3.0 interfaces end to end: annotated Markdown, diff / compare, tracked-change review, comment
//! edits, property-only `set` and table cell styling / merging, over CLI, MCP and HTTP.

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

const CONTRACT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/contract_kr.docx"
);

/// A served directory holding `contract.docx` (the original) and `new.docx` (paragraph 1 reworded).
struct Site {
    dir: tempfile::TempDir,
    doc: PathBuf,
    new: PathBuf,
}

impl Site {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let doc = dir.path().join("contract.docx");
        let new = dir.path().join("new.docx");
        fs::copy(CONTRACT, &doc).unwrap();
        let reworded = ops::SetParagraphParams {
            target: "/body/p[1]".to_string(),
            text: Some("본 계약은 갱신되었습니다.".to_string()),
            ..ops::SetParagraphParams::default()
        };
        ops::set_paragraph(&doc, Some(&new), reworded).unwrap();
        Self { dir, doc, new }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Fresh copy of the original fixture under `name`.
    fn copy(&self, name: &str) -> PathBuf {
        let path = self.path(name);
        fs::copy(CONTRACT, &path).unwrap();
        path
    }

    fn mcp(&self) -> DocxMcp {
        DocxMcp::new(PathScope::new(Some(self.dir.path())).unwrap())
    }

    fn http(&self, read_only: bool) -> Http {
        let (_addr, config) =
            HardenedServeConfig::from_options(&ServeOptions::loopback(8788)).unwrap();
        let token = config.auth.auth.token().unwrap().to_string();
        let scope = PathScope::new(Some(self.dir.path())).unwrap();
        Http {
            app: harden_router(serve::build_router(scope, read_only), &config),
            token,
        }
    }

    fn unchanged(&self) -> bool {
        fs::read(&self.doc).unwrap() == fs::read(CONTRACT).unwrap()
    }
}

/// Hardened router rooted at a [`Site`], with the bearer token it accepts.
struct Http {
    app: Router,
    token: String,
}

fn docx(args: &[&str]) -> Output {
    Process::new(env!("CARGO_BIN_EXE_docx"))
        .args(args)
        .output()
        .unwrap()
}

/// Runs the CLI with `--json` and returns its parsed stdout; panics unless it exits `code`.
fn docx_json(code: i32, args: &[&str]) -> Value {
    let out = docx(&[args, &["--json"]].concat());
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(code), "{args:?}: {text}");
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"))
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

/// Calls a tool that must succeed and returns its structured result.
async fn mcp_ok(handler: &DocxMcp, name: &str, args: Value) -> Value {
    let reply = mcp_call(handler, false, name, args).await;
    assert!(!tool_failed(&reply), "{name}: {reply}");
    reply["result"]["structuredContent"].clone()
}

fn tool_failed(reply: &Value) -> bool {
    reply["error"].is_object() || reply["result"]["isError"] == true
}

/// Sends one request; returns status, content type and body text.
async fn send(
    http: &Http,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, String, String) {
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
    let content_type = response.headers().get(header::CONTENT_TYPE);
    let content_type = content_type.map_or("", |v| v.to_str().unwrap()).to_string();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        content_type,
        String::from_utf8(bytes.to_vec()).unwrap(),
    )
}

/// `POST`s JSON and returns the status with the parsed JSON reply.
async fn post(http: &Http, uri: &str, body: Value) -> (StatusCode, Value) {
    let (status, _, text) = send(http, "POST", uri, Some(body)).await;
    (status, serde_json::from_str(&text).unwrap_or_default())
}

fn get(doc: &Path, target: &str) -> Value {
    serde_json::to_value(ops::get(doc, Some(target)).unwrap()).unwrap()
}

fn comments(doc: &Path) -> Value {
    serde_json::to_value(ops::comments(doc).unwrap()).unwrap()
}

/// The comment whose text is `text`.
fn comment(doc: &Path, text: &str) -> Value {
    let all = comments(doc);
    let found = all.as_array().unwrap().iter().find(|c| c["text"] == text);
    found
        .unwrap_or_else(|| panic!("no comment {text:?} in {all}"))
        .clone()
}

fn revision_count(doc: &Path) -> usize {
    ops::revisions(doc).unwrap().len()
}

// ---------------------------------------------------------------- annotated Markdown

#[tokio::test]
async fn annotated_markdown_is_the_same_over_cli_mcp_and_http() {
    let site = Site::new();
    let expected = ops::get_annotated_markdown(&site.doc, None).unwrap();
    assert!(expected.contains("<!-- /body/p[2] -->"), "{expected}");
    assert!(expected.contains("[^c30]: 박PM"), "{expected}");

    for flag in ["--annotated-md", "--md"] {
        let out = docx(&["get", s(&site.doc), flag]);
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), expected);
    }
    let cell = docx(&["get", s(&site.doc), "/body/tbl[1]/tr[1]/tc[1]", "--md"]);
    assert!(String::from_utf8_lossy(&cell.stdout).contains("대표자"));
    for other in ["--json", "--text"] {
        assert!(!docx(&["get", s(&site.doc), "--md", other]).status.success());
    }

    let handler = site.mcp();
    let reply = mcp_call(
        &handler,
        true,
        "get",
        json!({ "path": "contract.docx", "format": "annotated_md" }),
    )
    .await;
    assert_eq!(reply["result"]["content"][0]["text"], expected);
    let as_json = mcp_ok(
        &handler,
        "get",
        json!({ "path": "contract.docx", "format": "json" }),
    )
    .await;
    assert_eq!(as_json, get(&site.doc, "/body"));
    let bad = json!({ "path": "contract.docx", "format": "html" });
    assert!(tool_failed(&mcp_call(&handler, false, "get", bad).await));

    let app = site.http(true);
    let uri = "/api/get?path=contract.docx&target=%2Fbody&format=annotated_md";
    let (status, content_type, body) = send(&app, "GET", uri, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type, "text/markdown; charset=utf-8");
    assert_eq!(body, expected);
    for uri in [
        "/api/get?path=contract.docx",
        "/api/get?path=contract.docx&format=json",
    ] {
        let (status, content_type, body) = send(&app, "GET", uri, None).await;
        assert_eq!(
            (status, content_type.as_str()),
            (StatusCode::OK, "application/json")
        );
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            get(&site.doc, "/body")
        );
    }
    let uri = "/api/get?path=contract.docx&format=html";
    assert_eq!(
        send(&app, "GET", uri, None).await.0,
        StatusCode::BAD_REQUEST
    );
    let uri = "/api/get?path=..%2Fcontract.docx&format=annotated_md";
    assert_eq!(send(&app, "GET", uri, None).await.0, StatusCode::FORBIDDEN);
}

// ---------------------------------------------------------------- diff + compare

#[tokio::test]
async fn diff_reads_and_compare_writes_a_redline_over_cli_mcp_and_http() {
    let site = Site::new();
    let (doc, new) = (s(&site.doc), s(&site.new));
    let new_bytes = fs::read(&site.new).unwrap();

    let diff = docx_json(0, &["diff", doc, new]);
    let entries = diff["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{diff}");
    assert_eq!(entries[0]["kind"], "modified");
    assert_eq!(entries[0]["new_path"], "/body/p[1]");
    assert_eq!(entries[0]["new_text"], "본 계약은 갱신되었습니다.");
    let human = docx(&["diff", doc, new]);
    let human = String::from_utf8_lossy(&human.stdout);
    assert!(human.starts_with("~ /body/p[1]: "), "{human}");
    assert!(human.contains("→ 본 계약은 갱신되었습니다."), "{human}");
    assert_eq!(docx_json(0, &["diff", doc, doc])["entries"], json!([]));

    let handler = site.mcp();
    let names = json!({ "old_path": "contract.docx", "new_path": "new.docx" });
    // Read-only servers keep `docx_diff`.
    let reply = mcp_call(&handler, true, "inspect/diff", names.clone()).await;
    assert_eq!(reply["result"]["structuredContent"], diff);
    let reader = site.http(true);
    let uri = "/api/diff?old=contract.docx&new=new.docx";
    let (status, _, body) = send(&reader, "GET", uri, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), diff);
    for (uri, expected) in [
        (
            "/api/diff?old=..%2Fa.docx&new=new.docx",
            StatusCode::FORBIDDEN,
        ),
        (
            "/api/diff?old=contract.docx&new=..%2Fa.docx",
            StatusCode::FORBIDDEN,
        ),
        (
            "/api/diff?old=missing.docx&new=new.docx",
            StatusCode::NOT_FOUND,
        ),
        (
            "/api/diff?old=contract.docx&new=missing.docx",
            StatusCode::NOT_FOUND,
        ),
    ] {
        assert_eq!(send(&reader, "GET", uri, None).await.0, expected, "{uri}");
    }
    for args in [
        json!({ "old_path": "../a.docx", "new_path": "new.docx" }),
        json!({ "old_path": "contract.docx", "new_path": "../a.docx" }),
    ] {
        let escaped = mcp_call(&handler, false, "inspect/diff", args).await;
        assert!(escaped.to_string().contains("outside --root"), "{escaped}");
    }

    // compare: the redline holds the old and the new wording as tracked changes by the author.
    let red = site.path("red-cli.docx");
    let result = docx_json(
        0,
        &["compare", doc, new, "-o", s(&red), "--author", "검토자"],
    );
    assert_eq!(result["modified_paragraphs"], 1, "{result}");
    let added = ops::revisions(&red).unwrap();
    assert_eq!(added.len(), 2, "{added:?}");
    assert!(added.iter().all(|r| r.author.as_deref() == Some("검토자")));
    let text = docx(&[
        "compare",
        doc,
        new,
        "--output",
        s(&site.path("red-text.docx")),
    ]);
    assert!(String::from_utf8_lossy(&text.stdout).starts_with("compared: "));
    // Neither input may be the output.
    for output in [doc, new] {
        let refused = docx_json(1, &["compare", doc, new, "-o", output]);
        assert_eq!(refused["ok"], false);
    }
    assert!(docx(&["compare", doc, new]).status.code() == Some(1));

    let mut args = names.clone();
    args["output_path"] = json!("red-mcp.docx");
    let via_mcp = mcp_ok(&handler, "edit/compare", args.clone()).await;
    assert_eq!(via_mcp["modified_paragraphs"], 1);
    assert_eq!(revision_count(&site.path("red-mcp.docx")), added.len());

    let writer = site.http(false);
    args["output_path"] = json!("red-http.docx");
    args["author"] = json!("검토자");
    let (status, body) = post(&writer, "/api/compare", args.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["insertions"], result["insertions"]);
    assert_eq!(revision_count(&site.path("red-http.docx")), added.len());

    // --read-only and --root hold for every path of compare.
    args["output_path"] = json!("blocked.docx");
    let (status, body) = post(&reader, "/api/compare", args.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.to_string().contains("--read-only"), "{body}");
    assert!(tool_failed(
        &mcp_call(&handler, true, "edit/compare", args.clone()).await
    ));
    assert!(!site.path("blocked.docx").exists());
    for key in ["old_path", "new_path", "output_path"] {
        let mut escaping = names.clone();
        escaping["output_path"] = json!("escaped.docx");
        escaping[key] = json!("../escaped.docx");
        let (status, body) = post(&writer, "/api/compare", escaping.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{key}: {body}");
        let reply = mcp_call(&handler, false, "edit/compare", escaping).await;
        assert!(
            reply.to_string().contains("outside --root"),
            "{key}: {reply}"
        );
    }
    assert!(!site.path("escaped.docx").exists());
    let mut missing = names.clone();
    missing["output_path"] = json!("out.docx");
    missing["new_path"] = json!("missing.docx");
    let (status, _) = post(&writer, "/api/compare", missing).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    assert!(site.unchanged());
    assert_eq!(fs::read(&site.new).unwrap(), new_bytes);
}

// ---------------------------------------------------------------- revisions

#[tokio::test]
async fn revisions_are_accepted_and_rejected_over_cli_mcp_and_http() {
    let site = Site::new();
    // The fixture has insertion #20 "15일", deletion #21 "30일" and insertion #22.
    assert_eq!(revision_count(&site.doc), 3);
    let listed = docx_json(0, &["revisions", s(&site.doc), "list"]);
    assert_eq!(listed.as_array().unwrap().len(), 3);

    let one = site.copy("one.docx");
    let result = docx_json(0, &["revisions", s(&one), "accept", "20"]);
    assert_eq!(result["applied"], 1);
    assert_eq!(revision_count(&one), 2);
    let out = site.path("one-out.docx");
    docx_json(0, &["revisions", s(&one), "reject", "21", "-o", s(&out)]);
    assert_eq!((revision_count(&one), revision_count(&out)), (2, 1));
    assert_eq!(
        get(&out, "/body/p[2]")["text"],
        "지급 기한은 30일15일 이내입니다."
    );
    let unknown = docx_json(1, &["revisions", s(&one), "accept", "999"]);
    assert_eq!(unknown["ok"], false);
    assert_eq!(revision_count(&one), 2);

    let accepted = site.copy("accepted.docx");
    let human = docx(&["revisions", s(&accepted), "accept-all"]);
    assert!(String::from_utf8_lossy(&human.stdout).starts_with("Updated "));
    assert_eq!(revision_count(&accepted), 0);
    assert_eq!(
        get(&accepted, "/body/p[2]")["text"],
        "지급 기한은 15일 이내입니다."
    );
    let rejected = site.copy("rejected.docx");
    docx_json(0, &["revisions", s(&rejected), "reject-all"]);
    assert_eq!(revision_count(&rejected), 0);
    assert_eq!(
        get(&rejected, "/body/p[2]")["text"],
        "지급 기한은 30일 이내입니다."
    );

    let handler = site.mcp();
    let via_mcp = mcp_ok(
        &handler,
        "edit/revisions_review",
        json!({ "path": "contract.docx", "action": "reject", "id": "22", "output_path": "mcp.docx" }),
    )
    .await;
    assert!(via_mcp["output"].as_str().unwrap().ends_with("mcp.docx"));
    assert_eq!(revision_count(&site.path("mcp.docx")), 2);
    for bad in [
        json!({ "path": "contract.docx", "action": "accept" }),
        json!({ "path": "contract.docx", "action": "undo" }),
        json!({ "path": "contract.docx", "action": "accept_all", "output_path": "../x.docx" }),
        json!({ "path": "../contract.docx", "action": "accept_all" }),
    ] {
        let reply = mcp_call(&handler, false, "edit/revisions_review", bad.clone()).await;
        assert!(tool_failed(&reply), "{bad}: {reply}");
    }

    let writer = site.http(false);
    let uri = "/api/revisions/review";
    let body =
        json!({ "path": "contract.docx", "action": "accept_all", "output_path": "http.docx" });
    let (status, reply) = post(&writer, uri, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(revision_count(&site.path("http.docx")), 0);
    let reader = site.http(true);
    let (status, reply) = post(&reader, uri, body).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(reply.to_string().contains("--read-only"), "{reply}");
    for (body, expected) in [
        (
            json!({ "path": "../contract.docx", "action": "accept_all" }),
            StatusCode::FORBIDDEN,
        ),
        (
            json!({ "path": "contract.docx", "action": "accept_all", "output_path": "../x.docx" }),
            StatusCode::FORBIDDEN,
        ),
        (
            json!({ "path": "missing.docx", "action": "accept_all" }),
            StatusCode::NOT_FOUND,
        ),
        (
            json!({ "path": "contract.docx", "action": "accept" }),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (status, reply) = post(&writer, uri, body.clone()).await;
        assert_eq!(status, expected, "{body}: {reply}");
    }
    assert!(site.unchanged());
}

// ---------------------------------------------------------------- comments

#[tokio::test]
async fn comments_are_added_replied_resolved_and_deleted_over_cli_mcp_and_http() {
    let site = Site::new();
    let doc = site.copy("comments.docx");
    let file = s(&doc);
    assert_eq!(docx_json(0, &["comments", file, "list"]), comments(&doc));

    // CLI: add on a character range, reply, resolve, reopen, delete.
    let add = ["comments", file, "add", "/body/p[1]", "--text", "용어 확인"];
    let range = ["--start-char", "0", "--end-char", "4", "--author", "검토자"];
    docx_json(0, &[&add[..], &range[..]].concat());
    let added = comment(&doc, "용어 확인");
    assert_eq!(added["anchor_path"], "/body/p[1]");
    assert_eq!(added["quoted_text"], "본 계약");
    assert_eq!(added["author"], "검토자");
    let id = added["id"].as_str().unwrap();

    docx_json(
        0,
        &["comments", file, "reply", "30", "--text", "확인했습니다"],
    );
    assert_eq!(comment(&doc, "확인했습니다")["parent_id"], "30");
    docx_json(0, &["comments", file, "resolve", "30"]);
    assert_eq!(comment(&doc, "재무팀 승인 완료")["resolved"], true);
    docx_json(0, &["comments", file, "resolve", "30", "--reopen"]);
    assert_eq!(comment(&doc, "재무팀 승인 완료")["resolved"], false);
    let copy = site.path("deleted.docx");
    docx_json(0, &["comments", file, "delete", id, "-o", s(&copy)]);
    assert_eq!(comments(&copy).as_array().unwrap().len(), 2);
    assert_eq!(comments(&doc).as_array().unwrap().len(), 3);
    assert_eq!(
        docx_json(1, &["comments", file, "delete", "999"])["ok"],
        false
    );
    assert!(!docx(&["comments", file, "add", "/body/p[1]"])
        .status
        .success());

    // MCP
    let handler = site.mcp();
    let edit = |extra: Value| {
        let mut args = json!({ "path": "comments.docx" });
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        args
    };
    let call = "edit/comments_edit";
    mcp_ok(
        &handler,
        call,
        edit(json!({ "action": "add", "target": "/body/p[3]", "text": "MCP 메모" })),
    )
    .await;
    let mcp_id = comment(&doc, "MCP 메모")["id"].clone();
    mcp_ok(
        &handler,
        call,
        edit(json!({ "action": "reply", "parent_id": mcp_id, "text": "MCP 답글" })),
    )
    .await;
    assert_eq!(comment(&doc, "MCP 답글")["parent_id"], mcp_id);
    mcp_ok(
        &handler,
        call,
        edit(json!({ "action": "resolve", "id": mcp_id })),
    )
    .await;
    assert_eq!(comment(&doc, "MCP 메모")["resolved"], true);
    mcp_ok(
        &handler,
        call,
        edit(json!({ "action": "resolve", "id": mcp_id, "resolved": false })),
    )
    .await;
    assert_eq!(comment(&doc, "MCP 메모")["resolved"], false);
    mcp_ok(
        &handler,
        call,
        edit(json!({ "action": "delete", "id": mcp_id })),
    )
    .await;
    assert_eq!(comments(&doc).as_array().unwrap().len(), 3);
    let before = fs::read(&doc).unwrap();
    for bad in [
        json!({ "action": "add", "target": "/body/p[1]" }),
        json!({ "action": "reply", "text": "x" }),
        json!({ "action": "delete" }),
        json!({ "action": "add", "target": "/body/p[1]", "text": "x", "output_path": "../x.docx" }),
        json!({ "action": "add", "target": "/body/p[1]", "text": "x", "colour": "red" }),
    ] {
        let reply = mcp_call(&handler, false, call, edit(bad.clone())).await;
        assert!(tool_failed(&reply), "{bad}: {reply}");
    }
    let blocked = edit(json!({ "action": "delete", "id": "30" }));
    assert!(tool_failed(
        &mcp_call(&handler, true, call, blocked.clone()).await
    ));

    // HTTP
    let writer = site.http(false);
    let uri = "/api/comments/edit";
    let reader = site.http(true);
    let (status, reply) = post(&reader, uri, blocked.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(reply.to_string().contains("--read-only"), "{reply}");
    for (body, expected) in [
        (
            json!({ "path": "../comments.docx", "action": "delete", "id": "30" }),
            StatusCode::FORBIDDEN,
        ),
        (
            edit(json!({ "action": "delete", "id": "30", "output_path": "../x.docx" })),
            StatusCode::FORBIDDEN,
        ),
        (
            json!({ "path": "missing.docx", "action": "delete", "id": "30" }),
            StatusCode::NOT_FOUND,
        ),
        (
            edit(json!({ "action": "reply", "text": "x" })),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (status, reply) = post(&writer, uri, body.clone()).await;
        assert_eq!(status, expected, "{body}: {reply}");
    }
    assert_eq!(fs::read(&doc).unwrap(), before);

    let body = edit(
        json!({ "action": "add", "target": "/body/p[2]", "text": "HTTP 메모", "author": "웹" }),
    );
    let (status, reply) = post(&writer, uri, body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(comment(&doc, "HTTP 메모")["author"], "웹");
    let (status, _) = post(&writer, uri, blocked).await;
    assert_eq!(status, StatusCode::OK);
    // Deleting #30 takes its reply with it.
    let left = comments(&doc);
    let texts: Vec<&str> = left
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts.len(), 2, "{left}");
    assert!(
        texts.contains(&"용어 확인") && texts.contains(&"HTTP 메모"),
        "{left}"
    );
    assert!(site.unchanged());
}

// ---------------------------------------------------------------- set

#[tokio::test]
async fn set_without_text_changes_properties_and_keeps_formatted_runs() {
    let site = Site::new();
    let doc = site.copy("set.docx");
    let file = s(&doc);
    // Paragraph 1 of the fixture mixes plain, bold and italic runs.
    let runs = get(&doc, "/body/p[1]")["segments"].clone();
    let styled = |key: &str| runs.as_array().unwrap().iter().any(|r| r[key] == true);
    assert!(styled("bold") && styled("italic"), "{runs}");

    let result = docx_json(
        0,
        &[
            "set",
            file,
            "/body/p[1]",
            "--list",
            "bullet",
            "--align",
            "center",
        ],
    );
    assert_eq!(result["applied"], 2, "{result}");
    let p = get(&doc, "/body/p[1]");
    assert_eq!(p["segments"], runs);
    assert_eq!(p["align"], "center");
    assert_eq!(p["list"]["ordered"], false, "{p}");
    let num_id = p["list"]["num_id"].as_i64().unwrap();

    // MCP: continue that list one level down on the next paragraph, then take paragraph 1 out.
    let handler = site.mcp();
    let set = "edit/set_paragraph";
    mcp_ok(
        &handler,
        set,
        json!({ "path": "set.docx", "target": "/body/p[2]", "list": "bullet", "list_level": 1, "list_num_id": num_id }),
    )
    .await;
    let next = get(&doc, "/body/p[2]");
    assert_eq!(
        (&next["list"]["num_id"], &next["list"]["ilvl"]),
        (&json!(num_id), &json!(1))
    );
    mcp_ok(
        &handler,
        set,
        json!({ "path": "set.docx", "target": "/body/p[1]", "list": "none" }),
    )
    .await;
    assert!(get(&doc, "/body/p[1]")["list"].is_null());

    // HTTP: paragraph properties alone.
    let writer = site.http(false);
    let body = json!({
        "path": "set.docx", "target": "/body/p[1]",
        "page_break_before": true, "align": "justify", "space_after_pt": 12, "indent_left_pt": 18
    });
    let (status, reply) = post(&writer, "/api/set", body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let p = get(&doc, "/body/p[1]");
    assert_eq!(p["segments"], runs);
    assert_eq!(
        (&p["page_break_before"], &p["align"]),
        (&json!(true), &json!("justify"))
    );
    assert_eq!(p["spacing"]["after_twips"], 240);
    assert_eq!(p["indent"]["left_twips"], 360);
    docx_json(
        0,
        &["set", file, "/body/p[1]", "--page-break-before", "false"],
    );
    assert_eq!(get(&doc, "/body/p[1]")["page_break_before"], false);

    // With text: the new run flags and the paragraph properties go in together.
    docx_json(
        0,
        &[
            "set",
            file,
            "/body/p[4]",
            "--text",
            "약관 보기",
            "--strike",
            "--hyperlink",
            "https://example.com/terms",
            "--align",
            "right",
            "--list",
            "ganada",
        ],
    );
    let p = get(&doc, "/body/p[4]");
    assert_eq!(p["text"], "약관 보기");
    assert_eq!(p["segments"][0]["strike"], true, "{p}");
    assert_eq!(p["segments"][0]["hyperlink"], "https://example.com/terms");
    assert_eq!(
        (&p["align"], &p["list"]["ordered"]),
        (&json!("right"), &json!(true))
    );

    // Nothing to do, formatting without text, and bad list arguments fail without writing.
    let before = fs::read(&doc).unwrap();
    for args in [
        vec![],
        vec!["--bold"],
        vec!["--align", "center", "--color", "FF0000"],
        vec!["--list-level", "1"],
        vec!["--list", "roman"],
    ] {
        let failed = docx_json(1, &[&["set", file, "/body/p[1]"][..], &args[..]].concat());
        assert_eq!(failed["ok"], false, "{args:?}");
    }
    assert!(!docx(&["set", file, "/body/p[1]", "--align", "middle"])
        .status
        .success());
    let bad = json!({ "path": "set.docx", "target": "/body/p[1]" });
    assert!(tool_failed(
        &mcp_call(&handler, false, set, bad.clone()).await
    ));
    let (status, _) = post(&writer, "/api/set", bad).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(fs::read(&doc).unwrap(), before);
}

// ---------------------------------------------------------------- table

#[tokio::test]
async fn table_cells_are_styled_merged_and_split_over_cli_mcp_and_http() {
    let site = Site::new();
    let doc = site.copy("table.docx");
    let file = s(&doc);
    let cell = "/body/tbl[1]/tr[1]/tc[1]";

    let style = [
        "table",
        file,
        "style-cell",
        cell,
        "--shading",
        "FFEE00",
        "--valign",
        "center",
    ];
    let borders = ["--border-color", "FF0000", "--border-style", "double"];
    docx_json(0, &[&style[..], &borders[..]].concat());
    let styled = get(&doc, cell);
    assert_eq!(
        (&styled["shading"], &styled["v_align"]),
        (&json!("FFEE00"), &json!("center"))
    );
    for edge in ["top", "bottom", "left", "right"] {
        let border = &styled["borders"][edge];
        assert_eq!(
            (&border["style"], &border["color"]),
            (&json!("double"), &json!("FF0000"))
        );
    }
    assert_eq!(styled["blocks"][0]["text"], "대표자");

    // MCP clears one property and sets another; `target` may name the cell.
    let handler = site.mcp();
    let edit = "edit/table";
    mcp_ok(
        &handler,
        edit,
        json!({ "path": "table.docx", "action": "style_cell", "target": cell, "clear_shading": true, "v_align": "bottom" }),
    )
    .await;
    let styled = get(&doc, cell);
    assert!(styled["shading"].is_null(), "{styled}");
    assert_eq!(styled["v_align"], "bottom");
    // HTTP clears the alignment.
    let writer = site.http(false);
    let body = json!({ "path": "table.docx", "action": "style_cell", "cell_path": cell, "clear_v_align": true });
    let (status, reply) = post(&writer, "/api/table", body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(get(&doc, cell)["v_align"].is_null());

    // A 3x3 table: merge 2x2 over the CLI, split it over MCP, merge a row over HTTP.
    let inserted = docx_json(0, &["table", file, "insert", "--rows", "3", "--cols", "3"]);
    let table = inserted["created_paths"][0].as_str().unwrap().to_string();
    let spans = |row: usize| -> Vec<u64> {
        let cells = get(&doc, &table)["rows"][row]["cells"].clone();
        cells
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["grid_span"].as_u64().unwrap())
            .collect()
    };
    let merge = [
        "table",
        file,
        &table,
        "merge",
        "--start-row",
        "1",
        "--start-col",
        "1",
    ];
    docx_json(
        0,
        &[&merge[..], &["--end-row", "2", "--end-col", "2"]].concat(),
    );
    assert_eq!(spans(0), [2, 1]);
    assert_eq!(
        get(&doc, &table)["rows"][0]["cells"][0]["v_merge"],
        "restart"
    );
    docx_json(
        0,
        &["table", file, &table, "split", "--row", "2", "--col", "2"],
    );
    assert_eq!((spans(0), spans(1)), (vec![1, 1, 1], vec![1, 1, 1]));

    mcp_ok(
        &handler,
        edit,
        json!({
            "path": "table.docx", "action": "merge", "target": table,
            "start_row": 3, "start_col": 1, "end_row": 3, "end_col": 3
        }),
    )
    .await;
    assert_eq!(spans(2), [3]);
    let body =
        json!({ "path": "table.docx", "action": "split", "target": table, "row": 3, "col": 2 });
    let (status, reply) = post(&writer, "/api/table", body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(spans(2), [1, 1, 1]);

    // Missing arguments, bad colors and the guards fail without writing.
    let before = fs::read(&doc).unwrap();
    assert!(!docx(&["table", file, &table, "merge", "--start-row", "1"])
        .status
        .success());
    assert!(
        !docx(&["table", file, "style-cell", cell, "--valign", "middle"])
            .status
            .success()
    );
    assert_eq!(
        docx_json(
            1,
            &["table", file, "style-cell", cell, "--shading", "yellow"]
        )["ok"],
        false
    );
    assert_eq!(
        docx_json(1, &["table", file, "split", "--row", "1", "--col", "1"])["ok"],
        false
    );
    for bad in [
        json!({ "path": "table.docx", "action": "merge", "target": table, "start_row": 1 }),
        json!({ "path": "table.docx", "action": "split", "target": table }),
        json!({ "path": "table.docx", "action": "style_cell", "shading": "FFEE00" }),
    ] {
        assert!(
            tool_failed(&mcp_call(&handler, false, edit, bad.clone()).await),
            "{bad}"
        );
        let (status, reply) = post(&writer, "/api/table", bad.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {reply}");
    }
    let reader = site.http(true);
    let (status, _) = post(&reader, "/api/table", body.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(tool_failed(&mcp_call(&handler, true, edit, body).await));
    assert_eq!(fs::read(&doc).unwrap(), before);
}
