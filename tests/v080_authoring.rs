//! v0.8.0 authoring: `set --runs` writes a paragraph as several formatted runs, `insert` adds a
//! paragraph, `delete` removes a paragraph or a whole table and `batch` saves several of those
//! and table edits together or not at all, the same over CLI, MCP and HTTP, with `--read-only`
//! and `--root` enforced.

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
    ops::{self, DeleteBlockParams, InsertParagraphParams, PathScope},
    serve,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

#[path = "support/mcp.rs"]
mod mcp_support;
use mcp_support::mcp_request;

// ------------------------------------------------------------------ helpers

fn docx(args: &[&str]) -> Output {
    Process::new(env!("CARGO_BIN_EXE_docx"))
        .args(args)
        .output()
        .unwrap()
}

fn ok(args: &[&str]) -> String {
    let out = docx(args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// The error a failing command prints.
fn err(args: &[&str]) -> String {
    let out = docx(args);
    assert!(!out.status.success(), "{args:?} succeeded");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn s(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// A new document with the paragraphs `one`, `two`, `three` and a 2 x 2 table after them.
fn sample(dir: &Path, name: &str) -> PathBuf {
    let doc = dir.join(name);
    ok(&["new", s(&doc), "--no-open"]);
    ok(&["set", s(&doc), "/body/p[1]", "--text", "one"]);
    for (after, text) in [("/body/p[1]", "two"), ("/body/p[2]", "three")] {
        ok(&["insert", s(&doc), "--after", after, "--text", text]);
    }
    let table = ["--rows", "2", "--cols", "2", "--after", "/body/p[3]"];
    ok(&[&["table", s(&doc), "insert"], &table[..]].concat());
    doc
}

/// The body as `docx get --json` gives it.
fn body(doc: &Path) -> Value {
    serde_json::to_value(ops::get(doc, None).unwrap()).unwrap()
}

/// The body's blocks as `p:text` and `tbl`.
fn blocks(doc: &Path) -> Vec<String> {
    body(doc)["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| match b["kind"].as_str() {
            Some("paragraph") => format!("p:{}", b["text"].as_str().unwrap()),
            _ => "tbl".to_string(),
        })
        .collect()
}

fn paragraph(doc: &Path, target: &str) -> Value {
    serde_json::to_value(ops::get(doc, Some(target)).unwrap()).unwrap()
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

fn hardened(root: &Path, read_only: bool) -> (Router, String) {
    let (_addr, config) = HardenedServeConfig::from_options(&ServeOptions::loopback(8788)).unwrap();
    let token = config.auth.auth.token().unwrap().to_string();
    let scope = PathScope::new(Some(root)).unwrap();
    (
        harden_router(serve::build_router(scope, read_only), &config),
        token,
    )
}

const RUNS: &str = r#"[
    {"text": "Total: "},
    {"text": "42", "bold": true, "color": "C00000", "size_pt": 14},
    {"text": " see ", "italic": true},
    {"text": "the site", "hyperlink": "https://example.com"},
    {"text": " marked", "shading": "FFFF00"}
]"#;

// ------------------------------------------------------------------ set --runs

#[test]
fn set_runs_writes_each_run_with_its_own_formatting_from_a_file_or_inline_json() {
    let dir = tempfile::tempdir().unwrap();
    let doc = sample(dir.path(), "a.docx");
    // as Windows PowerShell writes it: with a byte order mark
    let file = dir.path().join("runs.json");
    fs::write(&file, format!("\u{feff}{RUNS}")).unwrap();

    ok(&[
        "set",
        s(&doc),
        "/body/p[2]",
        "--runs",
        &format!("@{}", s(&file)),
    ]);
    let para = paragraph(&doc, "/body/p[2]");
    assert_eq!(para["text"], "Total: 42 see the site marked");
    let runs = para["segments"].as_array().unwrap();
    assert_eq!(runs.len(), 5, "{para}");
    assert_eq!(
        (&runs[0]["bold"], &runs[0]["color"]),
        (&json!(false), &Value::Null)
    );
    assert_eq!(
        (
            &runs[1]["bold"],
            &runs[1]["color"],
            &runs[1]["font_size_half_pt"]
        ),
        (&json!(true), &json!("C00000"), &json!(28))
    );
    assert_eq!(runs[2]["italic"], true);
    assert_eq!(runs[3]["hyperlink"], "https://example.com");
    assert_eq!(runs[4]["shading"], "FFFF00");
    assert_eq!(runs[3]["shading"], Value::Null);

    // inline JSON, together with a paragraph property
    let inline = r#"[{"text":"a","underline":true},{"text":"b","strike":true}]"#;
    ok(&[
        "set",
        s(&doc),
        "/body/p[3]",
        "--runs",
        inline,
        "--align",
        "center",
    ]);
    let para = paragraph(&doc, "/body/p[3]");
    assert_eq!(
        (&para["text"], &para["align"]),
        (&json!("ab"), &json!("center"))
    );
    assert_eq!(para["segments"][0]["underline"], true);
    assert_eq!(para["segments"][1]["strike"], true);
    assert_eq!(
        blocks(&doc),
        ["p:one", "p:Total: 42 see the site marked", "p:ab", "tbl"]
    );
}

#[test]
fn set_runs_refuses_text_single_run_flags_and_unknown_fields_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let doc = sample(dir.path(), "a.docx");
    let before = fs::read(&doc).unwrap();
    let set = |extra: &[&str]| err(&[&["set", s(&doc), "/body/p[1]"], extra].concat());

    let both = set(&["--text", "x", "--runs", r#"[{"text":"a"}]"#]);
    assert!(both.contains("pass text or runs, not both"), "{both}");
    for flag in [&["--bold"][..], &["--color", "FF0000"], &["--size", "12"]] {
        let mixed = set(&[&["--runs", r#"[{"text":"a"}]"#], flag].concat());
        assert!(
            mixed.contains("with runs, put bold, font and color on each run"),
            "{mixed}"
        );
    }
    let typo = set(&["--runs", r#"[{"text":"a","bolt":true}]"#]);
    assert!(typo.contains("unknown field `bolt`"), "{typo}");
    let size = set(&["--runs", r#"[{"text":"a","size_pt":5000}]"#]);
    assert!(
        size.contains("font size 5000 is outside 1..=1600 pt"),
        "{size}"
    );
    let missing = set(&["--runs", "@no-such-runs.json"]);
    assert!(
        missing.contains("cannot read no-such-runs.json"),
        "{missing}"
    );
    assert_eq!(fs::read(&doc).unwrap(), before);
}

// ------------------------------------------------------------------ insert

#[test]
fn insert_puts_a_styled_list_heading_or_runs_paragraph_where_asked() {
    let dir = tempfile::tempdir().unwrap();
    let doc = sample(dir.path(), "a.docx");
    let insert = |extra: &[&str]| -> Value {
        let out = ok(&[&["insert", s(&doc), "--json"], extra].concat());
        serde_json::from_str(&out).unwrap()
    };

    let quote = insert(&[
        "--after",
        "/body/p[1]",
        "--text",
        "quoted",
        "--style",
        "Quote",
    ]);
    assert_eq!(quote["created_paths"], json!(["/body/p[2]"]));
    assert_eq!(paragraph(&doc, "/body/p[2]")["style"], "Quote");

    let item = insert(&[
        "--after",
        "/body/p[2]",
        "--text",
        "item",
        "--list",
        "decimal",
    ]);
    assert_eq!(item["created_paths"], json!(["/body/p[3]"]));
    let first = paragraph(&doc, "/body/p[3]")["list"].clone();
    assert_eq!(first["ordered"], true, "{first}");
    let num_id = first["num_id"].to_string();
    let next = [
        "--text",
        "next",
        "--list",
        "decimal",
        "--list-num-id",
        &num_id,
    ];
    insert(&[&["--after", "/body/p[3]", "--list-level", "1"], &next[..]].concat());
    let second = paragraph(&doc, "/body/p[4]")["list"].clone();
    assert_eq!(
        (&second["num_id"], &second["ilvl"]),
        (&first["num_id"], &json!(1))
    );

    // without --after: the start of the body
    let title = insert(&["--text", "Title", "--heading", "2", "--align", "center"]);
    assert_eq!(title["created_paths"], json!(["/body/p[1]"]));
    let para = paragraph(&doc, "/body/p[1]");
    assert_eq!(
        (&para["heading_level"], &para["align"]),
        (&json!(2), &json!("center"))
    );

    // after a table and inside a cell, as runs and as an empty paragraph
    let tail = insert(&["--after", "/body/tbl[1]", "--runs", RUNS]);
    assert_eq!(tail["created_paths"], json!(["/body/p[8]"]));
    let para = paragraph(&doc, "/body/p[8]");
    assert_eq!(para["segments"][1]["color"], "C00000");
    assert_eq!(para["segments"][3]["hyperlink"], "https://example.com");
    let cell = insert(&["--after", "/body/tbl[1]/tr[1]/tc[1]/p[1]"]);
    assert_eq!(
        cell["created_paths"],
        json!(["/body/tbl[1]/tr[1]/tc[1]/p[2]"])
    );
    assert_eq!(
        blocks(&doc),
        [
            "p:Title",
            "p:one",
            "p:quoted",
            "p:item",
            "p:next",
            "p:two",
            "p:three",
            "tbl",
            "p:Total: 42 see the site marked"
        ]
    );

    let tracked = insert(&[
        "--after",
        "/body/p[1]",
        "--text",
        "proposed",
        "--track-changes",
        "--author",
        "Kim",
    ]);
    assert!(tracked["tracked_revisions_added"].as_u64().unwrap() > 0);
    let segment = paragraph(&doc, "/body/p[2]")["segments"][0].clone();
    assert_eq!(
        (&segment["kind"], &segment["author"]),
        (&json!("inserted"), &json!("Kim"))
    );
}

#[test]
fn insert_refuses_bad_input_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let doc = sample(dir.path(), "a.docx");
    let before = fs::read(&doc).unwrap();
    let insert = |extra: &[&str]| err(&[&["insert", s(&doc)], extra].concat());

    let both = insert(&["--text", "x", "--runs", r#"[{"text":"a"}]"#]);
    assert!(both.contains("pass text or runs, not both"), "{both}");
    let missing = insert(&["--after", "/body/p[9]", "--text", "x"]);
    assert!(missing.contains("/body/p[9]"), "{missing}");
    let level = insert(&["--text", "x", "--heading", "10"]);
    assert!(level.contains("10 is not in 1..=9"), "{level}");
    let list = insert(&["--text", "x", "--list-level", "1"]);
    assert!(
        list.contains("list_level and list_num_id need list"),
        "{list}"
    );
    // the flags of "docx set" that insert leaves to it
    for flag in ["--border-box", "--space-before-pt", "--tab"] {
        assert!(insert(&["--text", "x", flag, "1"]).contains("unexpected argument"));
    }
    assert_eq!(fs::read(&doc).unwrap(), before);

    let params = |heading_level, bold| InsertParagraphParams {
        heading_level,
        bold,
        ..InsertParagraphParams::default()
    };
    let level = ops::insert_paragraph(&doc, None, params(Some(0), false)).unwrap_err();
    assert_eq!(level.to_string(), "heading level is 1..=9");
    let style = ops::insert_paragraph(&doc, None, params(None, true)).unwrap_err();
    assert_eq!(
        style.to_string(),
        "font, color and other text formatting need text"
    );
    assert_eq!(fs::read(&doc).unwrap(), before);
}

// ------------------------------------------------------------------ delete

#[test]
fn delete_removes_a_paragraph_or_a_whole_table_and_tracks_either() {
    let dir = tempfile::tempdir().unwrap();
    let doc = sample(dir.path(), "a.docx");

    ok(&["delete", s(&doc), "/body/p[2]"]);
    assert_eq!(blocks(&doc), ["p:one", "p:three", "tbl"]);

    // a tracked table removal keeps the table until it is accepted, and reject restores it
    let before = fs::read(&doc).unwrap();
    let gone = dir.path().join("table.docx");
    ok(&[
        "delete",
        s(&doc),
        "/body/tbl[1]",
        "--track-changes",
        "-o",
        s(&gone),
    ]);
    assert_eq!(blocks(&gone), ["p:one", "p:three", "tbl"]);
    assert_eq!(ops::revisions(&gone).unwrap().len(), 2);
    let kept = dir.path().join("kept.docx");
    ok(&["revisions", s(&gone), "reject-all", "-o", s(&kept)]);
    assert_eq!(body(&kept), body(&doc));
    ok(&["revisions", s(&gone), "accept-all"]);
    assert_eq!(blocks(&gone), ["p:one", "p:three"]);
    for target in ["/body/tbl[1]/tr[1]/tc[1]", "/body"] {
        let not_a_block = err(&["delete", s(&doc), target]);
        assert!(
            not_a_block.contains("is not a paragraph or a table")
                && not_a_block.contains("docx table del-row / del-col"),
            "{not_a_block}"
        );
    }
    assert!(err(&["delete", s(&doc), "/body/p[9]"]).contains("/body/p[9]"));
    assert_eq!(fs::read(&doc).unwrap(), before);

    // a tracked removal keeps the paragraph until the change is accepted
    let out = dir.path().join("tracked.docx");
    let tracked = [
        "--track-changes",
        "--author",
        "Kim",
        "--json",
        "-o",
        s(&out),
    ];
    let result: Value =
        serde_json::from_str(&ok(
            &[&["delete", s(&doc), "/body/p[2]"], &tracked[..]].concat()
        ))
        .unwrap();
    assert!(result["tracked_revisions_added"].as_u64().unwrap() > 0);
    assert_eq!(fs::read(&doc).unwrap(), before);
    let segment = paragraph(&out, "/body/p[2]")["segments"][0].clone();
    assert_eq!(
        (&segment["kind"], &segment["author"], &segment["text"]),
        (&json!("deleted"), &json!("Kim"), &json!("three"))
    );

    // a cell's paragraph, then the table itself
    ok(&[
        "insert",
        s(&doc),
        "--after",
        "/body/tbl[1]/tr[1]/tc[1]/p[1]",
        "--text",
        "in cell",
    ]);
    ok(&["delete", s(&doc), "/body/tbl[1]/tr[1]/tc[1]/p[1]"]);
    assert_eq!(
        paragraph(&doc, "/body/tbl[1]/tr[1]/tc[1]/p[1]")["text"],
        "in cell"
    );
    let said = ok(&["delete", s(&doc), "/body/tbl[1]"]);
    assert!(said.starts_with("Updated "), "{said}");
    assert_eq!(blocks(&doc), ["p:one", "p:three"]);
}

// ------------------------------------------------------------------ surfaces

#[tokio::test]
async fn set_runs_insert_and_delete_are_the_same_on_cli_mcp_and_http() {
    let dir = tempfile::tempdir().unwrap();
    let [cli, by_mcp, by_http] =
        ["cli.docx", "mcp.docx", "http.docx"].map(|n| sample(dir.path(), n));
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let (app, token) = hardened(dir.path(), false);
    let with = |path: &str, mut args: Value| {
        args["path"] = json!(path);
        args
    };
    let runs: Value = serde_json::from_str(RUNS).unwrap();

    // set with runs
    ok(&["set", s(&cli), "/body/p[1]", "--runs", RUNS]);
    let set = json!({ "target": "/body/p[1]", "runs": runs });
    mcp_ok(
        &handler,
        "edit/set_paragraph",
        with("mcp.docx", set.clone()),
    )
    .await;
    let (status, reply) = post(&app, &token, "/api/set", with("http.docx", set)).await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    // insert: a styled list item made of runs
    ok(&[
        "insert",
        s(&cli),
        "--after",
        "/body/p[1]",
        "--runs",
        RUNS,
        "--style",
        "Quote",
        "--list",
        "bullet",
        "--align",
        "right",
    ]);
    let insert = json!({
        "after": "/body/p[1]", "runs": runs, "style": "Quote", "list": "bullet", "align": "right"
    });
    let made = mcp_ok(
        &handler,
        "edit/insert_paragraph",
        with("mcp.docx", insert.clone()),
    )
    .await;
    assert_eq!(made["created_paths"], json!(["/body/p[2]"]));
    let (status, made) = post(&app, &token, "/api/insert", with("http.docx", insert)).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    assert_eq!(made["created_paths"], json!(["/body/p[2]"]));

    // insert: one run from text and the single-run properties, which the CLI takes as --runs
    ok(&[
        "insert",
        s(&cli),
        "--after",
        "/body/tbl[1]",
        "--heading",
        "3",
        "--runs",
        r#"[{"text":"End","bold":true,"shading":"DDEEFF","caps":true}]"#,
    ]);
    let insert = json!({
        "after": "/body/tbl[1]", "heading_level": 3,
        "text": "End", "bold": true, "run_shading": "DDEEFF", "caps": true
    });
    mcp_ok(
        &handler,
        "edit/insert_paragraph",
        with("mcp.docx", insert.clone()),
    )
    .await;
    let (status, reply) = post(&app, &token, "/api/insert", with("http.docx", insert)).await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    // delete: a paragraph, then the table
    for target in ["/body/p[3]", "/body/tbl[1]"] {
        ok(&["delete", s(&cli), target]);
        let delete = json!({ "target": target });
        mcp_ok(
            &handler,
            "edit/delete_block",
            with("mcp.docx", delete.clone()),
        )
        .await;
        let (status, reply) = post(&app, &token, "/api/delete", with("http.docx", delete)).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
    }

    assert_eq!(
        blocks(&cli),
        [
            "p:Total: 42 see the site marked",
            "p:Total: 42 see the site marked",
            "p:three",
            "p:End"
        ]
    );
    let made = paragraph(&cli, "/body/p[2]");
    assert_eq!(
        (&made["style"], &made["align"]),
        (&json!("Quote"), &json!("right"))
    );
    assert_eq!(made["list"]["ordered"], false);
    let end = paragraph(&cli, "/body/p[4]")["segments"][0].clone();
    assert_eq!(
        (&end["bold"], &end["shading"], &end["caps"]),
        (&json!(true), &json!("DDEEFF"), &json!(true))
    );
    assert_eq!(body(&cli), body(&by_mcp));
    assert_eq!(body(&cli), body(&by_http));

    // the same refusals
    let before = fs::read(&by_mcp).unwrap();
    for (tool, route, args, expected) in [
        (
            "edit/delete_block",
            "/api/delete",
            json!({ "target": "/body/p[1]/x" }),
            "/body/p[1]/x",
        ),
        (
            "edit/insert_paragraph",
            "/api/insert",
            json!({ "text": "x", "runs": [{ "text": "a" }] }),
            "pass text or runs, not both",
        ),
        (
            "edit/insert_paragraph",
            "/api/insert",
            json!({ "runs": [{ "text": "a", "bolt": true }] }),
            "unknown field `bolt`",
        ),
        (
            "edit/set_paragraph",
            "/api/set",
            json!({ "target": "/body/p[1]", "bold": true, "runs": [{ "text": "a" }] }),
            "with runs, put bold, font and color on each run",
        ),
    ] {
        let reply = mcp_call(&handler, false, tool, with("mcp.docx", args.clone())).await;
        assert!(tool_failed(&reply), "{tool}: {reply}");
        // The schema of the op refuses an unknown key before the document layer does.
        let said = expected.replace("unknown field `bolt`", "unknown key 'bolt'");
        assert!(reply.to_string().contains(&said), "{tool}: {reply}");
        let (status, reply) = post(&app, &token, route, with("mcp.docx", args)).await;
        assert!(status.is_client_error(), "{route}: {status}");
        assert!(reply.to_string().contains(expected), "{route}: {reply}");
    }
    for (tool, args) in [
        (
            "edit/insert_paragraph",
            json!({ "text": "x", "border_box": "single" }),
        ),
        (
            "edit/delete_block",
            json!({ "target": "/body/p[1]", "after": "/body/p[1]" }),
        ),
    ] {
        let reply = mcp_call(&handler, false, tool, with("mcp.docx", args)).await;
        assert!(tool_failed(&reply), "{tool}: {reply}");
    }
    assert_eq!(fs::read(&by_mcp).unwrap(), before);

    // the direct call tracks a table removal like the CLI does
    let tracked = DeleteBlockParams {
        target: "/body/tbl[1]".to_string(),
        track_changes: true,
        ..DeleteBlockParams::default()
    };
    let direct = sample(dir.path(), "t.docx");
    let result = ops::delete_block(&direct, None, tracked).unwrap();
    assert_eq!(result.outcome.tracked_revisions_added, 2);
    assert_eq!(blocks(&direct), ["p:one", "p:two", "p:three", "tbl"]);
    ok(&["revisions", s(&direct), "accept-all"]);
    assert_eq!(blocks(&direct), ["p:one", "p:two", "p:three"]);
}

#[tokio::test]
async fn insert_and_delete_respect_read_only_and_root() {
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("root");
    fs::create_dir(&root).unwrap();
    let doc = sample(&root, "a.docx");
    let outside = sample(outer.path(), "outside.docx");
    let (before, before_outside) = (fs::read(&doc).unwrap(), fs::read(&outside).unwrap());
    let handler = DocxMcp::new(PathScope::new(Some(&root)).unwrap());
    let calls = [
        (
            "edit/insert_paragraph",
            "/api/insert",
            json!({ "text": "x" }),
        ),
        (
            "edit/delete_block",
            "/api/delete",
            json!({ "target": "/body/p[1]" }),
        ),
        (
            "edit/batch",
            "/api/batch",
            json!({ "ops": [{ "op": "delete_block", "target": "/body/p[1]" }] }),
        ),
    ];

    let (read_only, token) = hardened(&root, true);
    for (tool, route, args) in &calls {
        let mut args = args.clone();
        args["path"] = json!("a.docx");
        let (status, reply) = post(&read_only, &token, route, args.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route}");
        assert!(reply.to_string().contains("--read-only"), "{reply}");
        assert!(
            tool_failed(&mcp_call(&handler, true, tool, args).await),
            "{tool}"
        );
    }

    let (app, token) = hardened(&root, false);
    for (tool, route, args) in &calls {
        for (path, output) in [("../outside.docx", None), ("a.docx", Some("../out.docx"))] {
            let mut args = args.clone();
            args["path"] = json!(path);
            if let Some(output) = output {
                args["output_path"] = json!(output);
            }
            let (status, reply) = post(&app, &token, route, args.clone()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{route}: {reply}");
            let reply = mcp_call(&handler, false, tool, args).await;
            assert!(tool_failed(&reply), "{tool}");
            assert!(reply.to_string().contains("outside --root"), "{reply}");
        }
        let mut missing = args.clone();
        missing["path"] = json!("missing.docx");
        let (status, _) = post(&app, &token, route, missing).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{route}");
    }
    assert_eq!(fs::read(&doc).unwrap(), before);
    assert_eq!(fs::read(&outside).unwrap(), before_outside);
    assert!(!outer.path().join("out.docx").exists());
}

// ------------------------------------------------------------------ batch

/// A styled list item, a paragraph rewritten as runs, a second table with one more row, and a
/// removed paragraph; each path is that of the document as the ops before it left it.
const OPS: &str = r#"[
    {"op": "insert_paragraph", "after": "/body/p[1]", "text": "item", "style": "Quote", "list": "bullet"},
    {"op": "set_paragraph", "target": "/body/p[3]", "runs": [{"text": "Total: "}, {"text": "42", "bold": true}]},
    {"op": "table", "action": "insert_table", "after": "/body/tbl[1]", "rows": 1, "cols": 2},
    {"op": "table", "action": "add_row", "target": "/body/tbl[2]", "cells": ["a", "b"]},
    {"op": "delete_block", "target": "/body/p[4]"}
]"#;

fn batch(doc: &Path, args: Value) -> anyhow::Result<ops::EditResult> {
    ops::batch(doc, None, serde_json::from_value(args).unwrap())
}

#[tokio::test]
async fn batch_applies_every_op_in_one_save_the_same_on_cli_mcp_and_http() {
    let dir = tempfile::tempdir().unwrap();
    let [inline, from_file, by_mcp, by_http] =
        ["inline.docx", "file.docx", "mcp.docx", "http.docx"].map(|n| sample(dir.path(), n));
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let (app, token) = hardened(dir.path(), false);
    let ops_file = dir.path().join("ops.json");
    fs::write(&ops_file, format!("\u{feff}{OPS}")).unwrap();
    let ops: Value = serde_json::from_str(OPS).unwrap();

    let said = ok(&["batch", s(&inline), "--ops", OPS]);
    assert!(said.starts_with("Updated "), "{said}");
    let at_file = format!("@{}", s(&ops_file));
    let result: Value =
        serde_json::from_str(&ok(&["batch", s(&from_file), "--ops", &at_file, "--json"])).unwrap();
    assert_eq!(
        result["created_paths"],
        json!(["/body/p[2]", "/body/tbl[2]"])
    );
    assert_eq!(result["applied"], 5);
    let made = mcp_ok(
        &handler,
        "edit/batch",
        json!({ "path": "mcp.docx", "ops": ops }),
    )
    .await;
    assert_eq!(made["created_paths"], result["created_paths"]);
    assert_eq!(made["applied"], 5);
    let request = json!({ "path": "http.docx", "ops": ops });
    let (status, made) = post(&app, &token, "/api/batch", request).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    assert_eq!(made["created_paths"], result["created_paths"]);

    assert_eq!(
        blocks(&inline),
        ["p:one", "p:item", "p:Total: 42", "tbl", "tbl"]
    );
    let item = paragraph(&inline, "/body/p[2]");
    assert_eq!(item["style"], "Quote");
    assert_eq!(item["list"]["ordered"], false);
    assert_eq!(
        paragraph(&inline, "/body/p[3]")["segments"][1]["bold"],
        true
    );
    for (cell, text) in [("tc[1]", "a"), ("tc[2]", "b")] {
        let target = format!("/body/tbl[2]/tr[2]/{cell}/p[1]");
        assert_eq!(paragraph(&inline, &target)["text"], text);
    }
    for other in [&from_file, &by_mcp, &by_http] {
        assert_eq!(body(&inline), body(other));
    }

    // the same refusals, and nothing written
    let before = fs::read(&by_mcp).unwrap();
    for (args, expected, index, said) in [
        (
            json!({ "ops": [{ "op": "delete_block", "target": "/body/p[1]" }, { "op": "delete_block", "target": "/body/p[1]/x" }] }),
            "ops[1]: ",
            1,
            "invalid document path",
        ),
        (
            json!({ "ops": [{ "op": "delete_block", "target": "/body/p[1]", "track_changes": true }] }),
            "ops[0]: track_changes is set once for the whole batch, beside ops",
            0,
            "unknown key 'track_changes'",
        ),
        (
            json!({ "ops": [{ "op": "misspelled_image", "image_path": "a.png" }] }),
            "ops[0]: unknown variant `misspelled_image`",
            0,
            "unknown op 'misspelled_image'",
        ),
    ] {
        let mut args = args;
        args["path"] = json!("mcp.docx");
        let reply = mcp_call(&handler, false, "edit/batch", args.clone()).await;
        assert!(tool_failed(&reply), "{reply}");
        let error = &reply["result"]["structuredContent"]["error"];
        assert_eq!(error["op_index"], index, "{reply}");
        assert!(error["message"].as_str().unwrap().contains(said), "{reply}");
        let (status, reply) = post(&app, &token, "/api/batch", args).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
        assert!(reply.to_string().contains(expected), "{reply}");
    }
    let unknown = json!({ "path": "mcp.docx", "ops": [], "after": "/body/p[1]" });
    assert!(tool_failed(
        &mcp_call(&handler, false, "edit/batch", unknown).await
    ));
    assert_eq!(fs::read(&by_mcp).unwrap(), before);

    // a tracked batch marks the whole table deleted, the same on both, and reject restores it
    let args = json!({ "path": "mcp.docx", "track_changes": true, "ops": [{ "op": "delete_block", "target": "/body/tbl[1]" }] });
    let result = mcp_ok(&handler, "edit/batch", args.clone()).await;
    assert_eq!(result["tracked_revisions_added"], 2);
    let mut args = args;
    args["path"] = json!("http.docx");
    let (status, made) = post(&app, &token, "/api/batch", args).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    assert_eq!(made["tracked_revisions_added"], 2);
    assert_eq!(body(&by_mcp), body(&by_http));
    assert_eq!(blocks(&by_mcp).len(), 5);
    ok(&["revisions", s(&by_mcp), "reject-all"]);
    assert_eq!(body(&by_mcp), body(&inline));
    ok(&["revisions", s(&by_http), "accept-all"]);
    assert_eq!(blocks(&by_http), ["p:one", "p:item", "p:Total: 42", "tbl"]);
}

#[test]
fn batch_writes_nothing_when_one_op_fails_and_names_that_op() {
    let dir = tempfile::tempdir().unwrap();
    let doc = sample(dir.path(), "a.docx");
    let before = fs::read(&doc).unwrap();
    let insert = json!({ "op": "insert_paragraph", "text": "new" });

    // a second op that cannot be read, one that names no block, and one the document lacks
    for (second, expected) in [
        (
            json!({ "op": "delete_block", "target": "/body/p[1]/x" }),
            "/body/p[1]/x",
        ),
        (
            json!({ "op": "delete_block", "target": "/body" }),
            "is not a paragraph or a table",
        ),
        (
            json!({ "op": "table", "action": "add_row" }),
            "needs a target table",
        ),
        (
            json!({ "op": "set_paragraph", "target": "/body/p[1]", "text": "x", "runs": [] }),
            "pass text or runs, not both",
        ),
        (json!({ "op": "delete_block" }), "missing field `target`"),
        (json!({ "target": "/body/p[1]" }), "missing field `op`"),
    ] {
        let ops = json!([insert, second]).to_string();
        let said = err(&["batch", s(&doc), "--ops", &ops]);
        assert!(said.starts_with("error: ops[1]: "), "{said}");
        assert!(said.contains(expected), "{said}");
    }
    let missing = json!([insert, { "op": "delete_block", "target": "/body/p[9]" }]).to_string();
    assert!(err(&["batch", s(&doc), "--ops", &missing]).contains("/body/p[9]"));

    // a tracked batch that removes the table still writes nothing when a later op fails
    let delete = |target: &str| json!({ "op": "delete_block", "target": target });
    let failing = batch(
        &doc,
        json!({ "track_changes": true, "ops": [delete("/body/tbl[1]"), delete("/body/p[999]")] }),
    )
    .unwrap_err();
    assert!(
        format!("{failing:#}").contains("/body/p[999]"),
        "{failing:#}"
    );
    assert_eq!(fs::read(&doc).unwrap(), before);
    // without the failing op the same batch tracks the table's removal
    let out = dir.path().join("tracked.docx");
    let tracked = json!({ "track_changes": true, "ops": [insert, delete("/body/tbl[1]")] });
    let result = ops::batch(&doc, Some(&out), serde_json::from_value(tracked).unwrap()).unwrap();
    // the insertion and the table's two rows
    assert!(result.outcome.tracked_revisions_added >= 3);
    ok(&["revisions", s(&out), "accept-all"]);
    assert_eq!(blocks(&out), ["p:new", "p:one", "p:two", "p:three"]);

    // what is set once for the batch is refused inside an op
    for (key, value) in [
        ("track_changes", json!(true)),
        ("author", json!("Kim")),
        ("strip_signatures", json!(false)),
        ("force_unprotect", json!(true)),
        ("path", json!("b.docx")),
        ("output_path", json!("b.docx")),
    ] {
        let mut second = json!({ "op": "set_paragraph", "target": "/body/p[1]", "text": "x" });
        second[key] = value;
        let refused = batch(&doc, json!({ "ops": [insert, second] })).unwrap_err();
        assert_eq!(
            refused.to_string(),
            format!("ops[1]: {key} is set once for the whole batch, beside ops")
        );
    }
    assert!(err(&["batch", s(&doc), "--ops", "{}"]).contains("--ops is a JSON array of edits"));
    assert_eq!(fs::read(&doc).unwrap(), before);
    assert!(!dir.path().join("b.docx").exists());
}

#[test]
fn batch_takes_no_ops_and_tracks_every_op_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let doc = sample(dir.path(), "a.docx");
    let before = blocks(&doc);

    let copy = dir.path().join("copy.docx");
    let none: Value = serde_json::from_str(&ok(&[
        "batch",
        s(&doc),
        "--ops",
        "[]",
        "-o",
        s(&copy),
        "--json",
    ]))
    .unwrap();
    assert_eq!(none["applied"], 0);
    assert_eq!(blocks(&copy), before);
    assert_eq!(
        batch(&doc, json!({ "ops": [] })).unwrap().outcome.applied,
        0
    );
    assert_eq!(blocks(&doc), before);

    let ops = json!([
        { "op": "insert_paragraph", "after": "/body/p[1]", "text": "added" },
        { "op": "delete_block", "target": "/body/p[3]" }
    ])
    .to_string();
    let tracked = ["--track-changes", "--author", "Kim", "--json"];
    let result: Value =
        serde_json::from_str(&ok(
            &[&["batch", s(&doc), "--ops", &ops], &tracked[..]].concat()
        ))
        .unwrap();
    assert!(result["tracked_revisions_added"].as_u64().unwrap() >= 2);
    let kinds = ["/body/p[2]", "/body/p[3]"].map(|target| {
        let segment = paragraph(&doc, target)["segments"][0].clone();
        (segment["kind"].clone(), segment["author"].clone())
    });
    assert_eq!(
        kinds,
        [
            (json!("inserted"), json!("Kim")),
            (json!("deleted"), json!("Kim"))
        ]
    );
}
