//! v0.12.0 review surfaces: durable comment ranges, tracked paragraph formatting and tracked
//! row / whole-table deletion read and written the same over CLI, MCP, HTTP and `batch`.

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

fn err(args: &[&str]) -> String {
    let out = docx(args);
    assert!(!out.status.success(), "{args:?} succeeded");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn s(path: &Path) -> &str {
    path.to_str().unwrap()
}

const LONG: &str = "The quick brown fox jumps over the lazy dog near the river bank";

/// The paragraphs `one two three`, [`LONG`] and a 3 x 2 table holding `a`..`f`.
fn sample(dir: &Path, name: &str) -> PathBuf {
    let doc = dir.join(name);
    ok(&["new", s(&doc), "--no-open"]);
    ok(&["set", s(&doc), "/body/p[1]", "--text", "one two three"]);
    ok(&["insert", s(&doc), "--after", "/body/p[1]", "--text", LONG]);
    let table = ["--rows", "3", "--cols", "2", "--after", "/body/p[2]"];
    ok(&[&["table", s(&doc), "insert"], &table[..]].concat());
    for (i, text) in ["a", "b", "c", "d", "e", "f"].iter().enumerate() {
        let cell = format!("/body/tbl[1]/tr[{}]/tc[{}]/p[1]", i / 2 + 1, i % 2 + 1);
        ok(&["set", s(&doc), &cell, "--text", text]);
    }
    doc
}

fn tool_failed(reply: &Value) -> bool {
    reply["error"].is_object() || reply["result"]["isError"] == true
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

async fn mcp_ok(handler: &DocxMcp, name: &str, args: Value) -> Value {
    let reply = mcp_call(handler, name, args).await;
    assert!(!tool_failed(&reply), "{name}: {reply}");
    reply["result"]["structuredContent"].clone()
}

async fn send(app: &Router, token: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(if body.is_some() { "POST" } else { "GET" })
        .uri(uri)
        .header(header::HOST, "127.0.0.1:8788")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

async fn post_ok(app: &Router, token: &str, uri: &str, body: Value) -> Value {
    let (status, reply) = send(app, token, uri, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {reply}");
    reply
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

/// The pending revisions as `(kind, path)`.
fn revisions(doc: &Path) -> Vec<(String, String)> {
    let listed = serde_json::to_value(ops::revisions(doc).unwrap()).unwrap();
    let pair = |r: &Value| (text_of(&r["kind"]), text_of(&r["path"]));
    listed.as_array().unwrap().iter().map(pair).collect()
}

fn text_of(value: &Value) -> String {
    value.as_str().unwrap().to_string()
}

fn revision_ids(doc: &Path) -> Vec<String> {
    let ids = ops::revisions(doc).unwrap();
    ids.into_iter().map(|r| r.id).collect()
}

fn paragraph(doc: &Path, target: &str) -> Value {
    serde_json::to_value(ops::get(doc, Some(target)).unwrap()).unwrap()
}

/// Which rows of the body's table are pending deletions, or `None` when the table is gone.
fn deleted_rows(doc: &Path) -> Option<Vec<bool>> {
    let body = serde_json::to_value(ops::get(doc, None).unwrap()).unwrap();
    let blocks = body["blocks"].as_array().unwrap();
    let table = blocks.iter().find(|b| b["kind"] == "table")?;
    let rows = table["rows"].as_array().unwrap();
    Some(rows.iter().map(|r| r["deleted"] == true).collect())
}

/// The table's accepted text: the lines of `get --text` that hold cells.
fn table_text(doc: &Path) -> Vec<String> {
    let text = ok(&["get", s(doc), "--text"]);
    let cells = text.lines().filter(|line| line.contains(" | "));
    cells.map(str::to_string).collect()
}

fn part(doc: &Path, name: &str) -> Vec<u8> {
    ops::open(doc).unwrap().read_part_bytes(name).unwrap()
}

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

/// A stored ZIP of a document whose body is `body` and whose settings hold `settings`.
fn package(body: &str, settings: &str) -> Vec<u8> {
    const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
    const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;
    const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    const PKG: &str = "http://schemas.openxmlformats.org/package/2006";
    const WML: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
    let parts = [
        (
            "[Content_Types].xml",
            format!(
                r#"{HEAD}<Types xmlns="{PKG}/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="{WML}.document.main+xml"/><Override PartName="/word/settings.xml" ContentType="{WML}.settings+xml"/></Types>"#
            ),
        ),
        (
            "_rels/.rels",
            format!(
                r#"{HEAD}<Relationships xmlns="{PKG}/relationships"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="word/document.xml"/></Relationships>"#
            ),
        ),
        (
            "word/_rels/document.xml.rels",
            format!(
                r#"{HEAD}<Relationships xmlns="{PKG}/relationships"><Relationship Id="rId1" Type="{REL}/settings" Target="settings.xml"/></Relationships>"#
            ),
        ),
        (
            "word/document.xml",
            format!("{HEAD}<w:document {W}><w:body>{body}</w:body></w:document>"),
        ),
        (
            "word/settings.xml",
            format!("{HEAD}<w:settings {W}>{settings}</w:settings>"),
        ),
    ];
    let (mut out, mut directory) = (Vec::new(), Vec::new());
    for (name, xml) in &parts {
        let (offset, data) = (out.len() as u32, xml.as_bytes());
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

// ------------------------------------------------------------------ comments

#[tokio::test]
async fn a_comment_range_reads_back_the_same_on_cli_mcp_and_http() {
    let dir = tempfile::tempdir().unwrap();
    let [by_cli, _, _] = ["cli.docx", "mcp.docx", "http.docx"].map(|n| sample(dir.path(), n));
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let (app, token) = hardened(dir.path());

    // p[1] from "two" into the first six characters of p[2]
    let range = [
        "--start-char",
        "4",
        "--end-target",
        "/body/p[2]",
        "--end-char",
        "6",
    ];
    let said = ["--text", "Check\tthis", "--author", "Kim"];
    ok(&[
        &["comments", s(&by_cli), "add", "/body/p[1]"],
        &range[..],
        &said[..],
    ]
    .concat());
    let add = json!({
        "action": "add", "target": "/body/p[1]", "start_char": 4, "end_target": "/body/p[2]",
        "end_char": 6, "text": "Check\tthis", "author": "Kim"
    });
    let with = |name: &str, mut args: Value| {
        args["path"] = json!(name);
        args
    };
    mcp_ok(
        &handler,
        "edit/comments_edit",
        with("mcp.docx", add.clone()),
    )
    .await;
    post_ok(&app, &token, "/api/comments/edit", with("http.docx", add)).await;

    let listed = [
        serde_json::from_str(&ok(&["comments", s(&by_cli), "list", "--json"])).unwrap(),
        mcp_ok(
            &handler,
            "inspect/list_comments",
            json!({ "path": "mcp.docx" }),
        )
        .await["comments"]
            .clone(),
        send(&app, &token, "/api/comments?path=http.docx", None)
            .await
            .1,
    ];
    for mut comments in listed {
        let comment = comments[0].as_object_mut().unwrap();
        assert!(comment.remove("date").is_some());
        let durable = text_of(&comment.remove("durable_id").unwrap());
        assert!(
            durable.len() == 8 && durable.chars().all(|c| c.is_ascii_hexdigit()),
            "{durable}"
        );
        assert_eq!(
            comments,
            json!([{
                "id": "0", "author": "Kim", "initials": "K", "text": "Check\tthis",
                "anchor_path": "/body/p[1]", "resolved": false,
                "quoted_text": "two three\nThe qu", "start_char": 4, "end_path": "/body/p[2]",
                "end_char": 6, "para_id": "00000001"
            }])
        );
    }

    // reply, resolve and delete leave the parts they do not own byte for byte
    let kept = ["word/styles.xml", "_rels/.rels"].map(|name| (name, part(&by_cli, name)));
    ok(&[
        "comments",
        s(&by_cli),
        "add",
        "/body/p[2]",
        "--text",
        "long",
        "--author",
        "Kim",
    ]);
    ok(&[
        "comments",
        s(&by_cli),
        "reply",
        "0",
        "--text",
        "Agreed",
        "--author",
        "Lee",
    ]);
    ok(&["comments", s(&by_cli), "resolve", "0"]);
    // the four leading columns as before, then what applies to the comment
    assert_eq!(
        ok(&["comments", s(&by_cli), "list"])
            .lines()
            .collect::<Vec<_>>(),
        [
            "#0\tKim\t/body/p[1]\tCheck this\tresolved\tquote:\"two three The qu\"",
            "#1\tKim\t/body/p[2]\tlong\tquote:\"The quick brown fox jumps over the lazy…\"",
            "#2\tLee\t/body/p[2]\tAgreed\treply-to:#0",
        ]
    );
    ok(&["comments", s(&by_cli), "delete", "0"]);
    let left = ok(&["comments", s(&by_cli), "list"]);
    assert_eq!(left.lines().count(), 1, "{left}");
    for (name, before) in kept {
        assert_eq!(part(&by_cli, name), before, "{name}");
    }
}

// ------------------------------------------------------------------ tracked formatting

#[tokio::test]
async fn tracked_formatting_is_one_revision_that_accept_and_reject_settle() {
    let dir = tempfile::tempdir().unwrap();
    let [doc, by_mcp, by_http] =
        ["cli.docx", "mcp.docx", "http.docx"].map(|n| sample(dir.path(), n));
    let p1 = "/body/p[1]";
    let set = |extra: &[&str]| {
        let args = [&["set", s(&doc), p1], extra, &["--track-changes", "--json"]].concat();
        let result: Value = serde_json::from_str(&ok(&args)).unwrap();
        result["tracked_revisions_added"].as_u64().unwrap()
    };
    ok(&["set", s(&doc), p1, "--align", "right"]);
    let original = paragraph(&doc, p1);

    // the alignment it already has records nothing; three property edits share one pPrChange
    assert_eq!(set(&["--align", "right"]), 0);
    assert!(revisions(&doc).is_empty());
    assert_eq!(set(&["--align", "center"]), 1);
    assert_eq!(set(&["--style", "Quote"]), 0);
    assert_eq!(set(&["--list", "bullet"]), 0);
    let pending = [("paragraph_props_change".to_string(), p1.to_string())];
    assert_eq!(revisions(&doc), pending);
    let changed = paragraph(&doc, p1);
    assert_eq!(
        (&changed["align"], &changed["style"]),
        (&json!("center"), &json!("Quote"))
    );

    // the same edit over MCP and HTTP
    let edit = |name: &str| json!({ "path": name, "target": p1, "align": "center", "track_changes": true });
    mcp_ok(&handler(dir.path()), "edit/set_paragraph", edit("mcp.docx")).await;
    let (app, token) = hardened(dir.path());
    post_ok(&app, &token, "/api/set", edit("http.docx")).await;
    assert_eq!(revisions(&by_mcp), pending);
    assert_eq!(revisions(&by_http), pending);

    // rejecting that one id restores the paragraph
    ok(&["revisions", s(&doc), "reject", &revision_ids(&doc)[0]]);
    assert_eq!(paragraph(&doc, p1), original);
    assert!(revisions(&doc).is_empty());

    // bold on the same text is an rPrChange beside the pPrChange
    assert_eq!(
        set(&["--text", "one two three", "--bold", "--align", "center"]),
        2
    );
    let kinds: Vec<String> = revisions(&doc).into_iter().map(|r| r.0).collect();
    assert_eq!(kinds, ["paragraph_props_change", "run_props_change"]);
    ok(&["revisions", s(&doc), "accept", &revision_ids(&doc)[0]]);
    ok(&["revisions", s(&doc), "reject-all"]);
    let settled = paragraph(&doc, p1);
    assert_eq!(
        (&settled["align"], &settled["segments"][0]["bold"]),
        (&json!("center"), &json!(false))
    );
    assert_eq!(set(&["--text", "one two three", "--bold"]), 1);
    ok(&["revisions", s(&doc), "accept-all"]);
    assert_eq!(paragraph(&doc, p1)["segments"][0]["bold"], true);
    assert!(revisions(&doc).is_empty());
}

fn handler(root: &Path) -> DocxMcp {
    DocxMcp::new(PathScope::new(Some(root)).unwrap())
}

#[test]
fn a_tracked_format_edit_keeps_tracked_changes_protection() {
    let dir = tempfile::tempdir().unwrap();
    let doc = dir.path().join("protected.docx");
    let protection = r#"<w:documentProtection w:edit="trackedChanges" w:enforcement="1"/>"#;
    let body = "<w:p><w:r><w:t>Locked</w:t></w:r></w:p>";
    fs::write(&doc, package(body, protection)).unwrap();
    let settings = part(&doc, "word/settings.xml");

    ok(&[
        "set",
        s(&doc),
        "/body/p[1]",
        "--align",
        "right",
        "--track-changes",
    ]);
    assert_eq!(
        revisions(&doc),
        [(
            "paragraph_props_change".to_string(),
            "/body/p[1]".to_string()
        )]
    );
    assert_eq!(part(&doc, "word/settings.xml"), settings);
    assert!(String::from_utf8(settings).unwrap().contains(protection));
}

// ------------------------------------------------------------------ tracked table deletion

#[tokio::test]
async fn tracked_row_and_table_deletion_match_on_cli_mcp_http_and_batch() {
    let dir = tempfile::tempdir().unwrap();
    let [by_cli, by_mcp, by_http, by_batch] =
        ["cli.docx", "mcp.docx", "http.docx", "batch.docx"].map(|n| sample(dir.path(), n));
    let handler = handler(dir.path());
    let (app, token) = hardened(dir.path());
    let tbl = "/body/tbl[1]";

    // every other table action is refused with tracking, and nothing is written
    let before = fs::read(&by_cli).unwrap();
    let refusal = "tracked changes on table edits currently support delete_row only";
    let said = err(&["table", s(&by_cli), tbl, "del-col", "1", "--track-changes"]);
    assert!(said.contains(refusal), "{said}");
    let del_col = |name: &str| json!({ "path": name, "action": "delete_col", "target": tbl, "at": 1, "track_changes": true });
    let reply = mcp_call(&handler, "edit/table", del_col("cli.docx")).await;
    assert!(
        tool_failed(&reply) && reply.to_string().contains("tracked changes on table edits"),
        "{reply}"
    );
    let (status, reply) = send(&app, &token, "/api/table", Some(del_col("cli.docx"))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    assert!(reply.to_string().contains(refusal), "{reply}");
    assert_eq!(fs::read(&by_cli).unwrap(), before);

    // row 2 becomes a pending deletion; in the batch the second op finds it still at row 2
    ok(&["table", s(&by_cli), tbl, "del-row", "2", "--track-changes"]);
    let del_row = |name: &str| json!({ "path": name, "action": "delete_row", "target": tbl, "at": 2, "track_changes": true });
    mcp_ok(&handler, "edit/table", del_row("mcp.docx")).await;
    post_ok(&app, &token, "/api/table", del_row("http.docx")).await;
    let step = json!({ "op": "table", "action": "delete_row", "target": tbl, "at": 2 });
    let twice = json!([step, step]).to_string();
    let batch = ["--ops", &twice, "--track-changes", "--json"];
    let result: Value =
        serde_json::from_str(&ok(&[&["batch", s(&by_batch)], &batch[..]].concat())).unwrap();
    assert_eq!(result["tracked_revisions_added"], 1);
    for doc in [&by_cli, &by_mcp, &by_http, &by_batch] {
        assert_eq!(
            revisions(doc),
            [("table_row_delete".to_string(), format!("{tbl}/tr[2]"))]
        );
        // the row keeps its place in the blocks and leaves the accepted text
        assert_eq!(deleted_rows(doc).unwrap(), [false, true, false]);
        assert_eq!(table_text(doc), ["a | b", "e | f"]);
        let markdown = ok(&["export-md", s(doc)]);
        assert!(
            markdown.contains("| e | f |") && !markdown.contains("| c | d |"),
            "{markdown}"
        );
    }

    // reject restores the row, accept removes it
    ok(&["revisions", s(&by_cli), "reject", &revision_ids(&by_cli)[0]]);
    assert_eq!(deleted_rows(&by_cli).unwrap(), [false; 3]);
    assert_eq!(table_text(&by_cli), ["a | b", "c | d", "e | f"]);
    let accept = json!({ "path": "mcp.docx", "action": "accept", "id": revision_ids(&by_mcp)[0] });
    mcp_ok(&handler, "edit/revisions_review", accept).await;
    assert_eq!(deleted_rows(&by_mcp).unwrap(), [false; 2]);

    // the whole table: every row not yet deleted becomes a pending deletion
    ok(&["delete", s(&by_cli), tbl, "--track-changes"]);
    let delete = |name: &str| json!({ "path": name, "target": tbl, "track_changes": true });
    mcp_ok(&handler, "edit/delete_block", delete("mcp.docx")).await;
    post_ok(&app, &token, "/api/delete", delete("http.docx")).await;
    let ops = json!([{ "op": "delete_block", "target": tbl }]).to_string();
    ok(&["batch", s(&by_batch), "--ops", &ops, "--track-changes"]);
    for (doc, rows) in [(&by_cli, 3), (&by_mcp, 2), (&by_http, 3), (&by_batch, 3)] {
        assert_eq!(deleted_rows(doc).unwrap(), vec![true; rows]);
        assert_eq!(revisions(doc).len(), rows);
        assert!(table_text(doc).is_empty());
    }

    // accepting removes the table, rejecting brings every row back
    ok(&["revisions", s(&by_cli), "accept-all"]);
    assert_eq!(deleted_rows(&by_cli), None);
    let reject = json!({ "path": "http.docx", "action": "reject_all" });
    post_ok(&app, &token, "/api/revisions/review", reject).await;
    assert_eq!(deleted_rows(&by_http).unwrap(), [false; 3]);
    assert_eq!(table_text(&by_http), ["a | b", "c | d", "e | f"]);
    assert!(revisions(&by_http).is_empty());
}

// ------------------------------------------------------------------ revision list

#[test]
fn revisions_list_marks_grid_and_row_level_table_property_changes() {
    let dir = tempfile::tempdir().unwrap();
    let doc = dir.path().join("grid.docx");
    let by = r#"w:author="Mira" w:date="2026-01-01T00:00:00Z""#;
    let body = format!(
        r#"<w:tbl><w:tblPr/><w:tblGrid><w:gridCol w:w="2000"/><w:tblGridChange w:id="5"><w:tblGrid><w:gridCol w:w="3000"/></w:tblGrid></w:tblGridChange></w:tblGrid><w:tr><w:tblPrEx><w:jc w:val="center"/><w:tblPrExChange w:id="6" {by}><w:tblPrEx/></w:tblPrExChange></w:tblPrEx><w:tc><w:p><w:r><w:t>cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p/>"#
    );
    fs::write(&doc, package(&body, "")).unwrap();

    let listed = ok(&["revisions", s(&doc), "list"]);
    let signs: Vec<&str> = listed
        .lines()
        .map(|l| l.split('\t').nth(1).unwrap())
        .collect();
    assert_eq!(signs, ["grid~", "row-tbl~"], "{listed}");
}
