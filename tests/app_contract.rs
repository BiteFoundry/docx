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
use bitefoundry_mcp::{handle_json_line, validate_schema_additional_properties, McpHandler};
use bitefoundry_serve::{harden_router, HardenedServeConfig, ServeOptions};
use bitefoundry_theme::{editorial_dark, SemanticStyles};
use clap::Parser;
use docx_cli::{
    cli::{Cli, Command},
    mcp::{self, DocxMcp},
    ops::{self, PathScope},
    serve,
    tui::{App, Drawer},
};
use http_body_util::BodyExt;
use ratatui::{
    backend::TestBackend,
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind},
    Terminal,
};
use serde_json::{json, Value};
use tower::ServiceExt;

const CONTRACT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/contract_kr.docx"
);
const SIGNED: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/signed_doc.docx"
);

fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
    Cli::try_parse_from(std::iter::once("docx").chain(args.iter().copied()))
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

/// Copies a fixture into a fresh directory as `contract.docx`; returns (dir guard, path).
fn fixture(src: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("contract.docx");
    fs::copy(src, &path).unwrap();
    (dir, path)
}

fn write_vars(dir: &Path, vars: Value) -> PathBuf {
    let path = dir.join("vars.json");
    fs::write(&path, vars.to_string()).unwrap();
    path
}

fn rpc(id: u32, method: &str, params: Value) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string()
}

async fn mcp_call(handler: &DocxMcp, read_only: bool, name: &str, args: Value) -> Value {
    let line = rpc(1, "tools/call", json!({ "name": name, "arguments": args }));
    let reply = handle_json_line(&line, &mcp::config(read_only), handler)
        .await
        .unwrap();
    serde_json::from_str(&reply).unwrap()
}

fn tool_names(list: &Value) -> Vec<&str> {
    list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect()
}

fn tool_failed(reply: &Value) -> bool {
    reply["error"].is_object() || reply["result"]["isError"] == true
}

const READ_TOOLS: [&str; 4] = [
    "docx_outline",
    "docx_get",
    "docx_revisions_list",
    "docx_comments_list",
];

// ---------------------------------------------------------------- CLI parsing

#[test]
fn cli_parses_the_v010_command_set() {
    let bare = parse(&["contract.docx"]).unwrap();
    assert_eq!(bare.file.as_deref(), Some(Path::new("contract.docx")));
    assert!(bare.command.is_none());

    assert!(matches!(
        parse(&["open", "c.docx"]).unwrap().command,
        Some(Command::Open { .. })
    ));

    let outline = parse(&["outline", "c.docx", "--json"]).unwrap();
    assert!(outline.wants_json());
    assert!(!parse(&["outline", "c.docx"]).unwrap().wants_json());

    match parse(&["get", "c.docx"]).unwrap().command {
        Some(Command::Get {
            path,
            text: false,
            json: false,
            ..
        }) => assert_eq!(path, "/body"),
        other => panic!("unexpected {other:?}"),
    }
    match parse(&["get", "c.docx", "/body/tbl[1]/tr[1]/tc[2]", "--text"])
        .unwrap()
        .command
    {
        Some(Command::Get {
            path, text: true, ..
        }) => assert_eq!(path, "/body/tbl[1]/tr[1]/tc[2]"),
        other => panic!("unexpected {other:?}"),
    }
    let conflict = parse(&["get", "c.docx", "--text", "--json"]).unwrap_err();
    assert_eq!(conflict.kind(), clap::error::ErrorKind::ArgumentConflict);

    let revisions = parse(&["revisions", "c.docx", "list", "--json"]).unwrap();
    assert!(revisions.wants_json());
    assert!(matches!(
        revisions.command,
        Some(Command::Revisions { json: true, .. })
    ));
    assert!(matches!(
        parse(&["comments", "c.docx", "list"]).unwrap().command,
        Some(Command::Comments { json: false, .. })
    ));
    assert!(parse(&["revisions", "c.docx"]).is_err());
    assert!(parse(&["comments", "c.docx", "accept"]).is_err());

    match parse(&[
        "fill",
        "t.docx",
        "--data",
        "vars.json",
        "-o",
        "out.docx",
        "--json",
    ])
    .unwrap()
    .command
    {
        Some(Command::Fill {
            template,
            data,
            output,
            json: true,
        }) => {
            assert_eq!(template, Path::new("t.docx"));
            assert_eq!(data, Path::new("vars.json"));
            assert_eq!(output, Path::new("out.docx"));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(parse(&["fill", "t.docx", "--output", "out.docx"]).is_err());
    assert!(parse(&["fill", "t.docx", "--data", "vars.json"]).is_err());

    match parse(&["mcp", "--read-only", "--root", "docs"])
        .unwrap()
        .command
    {
        Some(Command::Mcp { read_only, root }) => {
            assert!(read_only);
            assert_eq!(root.as_deref(), Some(Path::new("docs")));
        }
        other => panic!("unexpected {other:?}"),
    }
    match parse(&["serve"]).unwrap().command {
        Some(Command::Serve {
            host,
            port,
            read_only,
            root,
        }) => {
            assert_eq!((host.as_str(), port, read_only), ("127.0.0.1", 0, false));
            assert!(root.is_none());
        }
        other => panic!("unexpected {other:?}"),
    }

    assert!(parse(&[]).is_err());
    assert!(parse(&["accept", "c.docx"]).is_err());
}

#[test]
fn cli_reports_json_error_envelope_and_exit_code_1() {
    let out = docx(&["outline", "does-not-exist.docx", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let err = stdout_json(&out);
    assert_eq!(err["ok"], false);
    assert_eq!(err["error"]["code"], "command_error");

    let usage = docx(&["get", "c.docx", "--text", "--json"]);
    assert_eq!(usage.status.code(), Some(1));
}

// ---------------------------------------------------------------- --root and --data

#[test]
fn path_scope_keeps_paths_inside_root() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(root.path().join("doc.docx"), b"x").unwrap();
    fs::create_dir(root.path().join("sub")).unwrap();
    fs::write(outside.path().join("other.docx"), b"x").unwrap();
    let canon_root = fs::canonicalize(root.path()).unwrap();

    let scope = PathScope::new(Some(root.path())).unwrap();
    assert!(scope.resolve("doc.docx").unwrap().starts_with(&canon_root));
    assert!(scope
        .resolve("sub/new.docx")
        .unwrap()
        .starts_with(&canon_root));
    let absolute_inside = root.path().join("doc.docx");
    assert!(scope.resolve(absolute_inside.to_str().unwrap()).is_ok());

    for escape in [
        "../doc.docx".to_string(),
        "sub/../../doc.docx".to_string(),
        "missing/../../x.docx".to_string(),
        outside.path().join("other.docx").display().to_string(),
    ] {
        let err = scope.resolve(&escape).unwrap_err();
        assert!(err.to_string().contains("outside --root"), "{escape}");
    }

    let open = PathScope::new(None).unwrap();
    assert_eq!(
        open.resolve("../x.docx").unwrap(),
        PathBuf::from("../x.docx")
    );
    assert!(PathScope::new(Some(&root.path().join("nope"))).is_err());
}

#[test]
fn load_vars_file_accepts_only_an_object_of_strings() {
    let dir = tempfile::tempdir().unwrap();
    let ok = write_vars(
        dir.path(),
        json!({ "회사명": "바이트파운드리", "빈값": "" }),
    );
    let vars = ops::load_vars_file(&ok).unwrap();
    assert_eq!(vars["회사명"], "바이트파운드리");
    assert_eq!(vars["빈값"], "");

    let cases = [
        ("array.json", "[\"a\"]", "JSON object"),
        ("number.json", "{\"회사명\": 3}", "must be a string"),
        ("broken.json", "{\"회사명\": ", "not valid JSON"),
    ];
    for (name, body, expected) in cases {
        let path = dir.path().join(name);
        fs::write(&path, body).unwrap();
        let err = format!("{:#}", ops::load_vars_file(&path).unwrap_err());
        assert!(err.contains(expected), "{name}: {err}");
    }
    assert!(ops::load_vars_file(&dir.path().join("missing.json")).is_err());
}

// ---------------------------------------------------------------- MCP

#[tokio::test]
async fn mcp_exposes_five_tools_and_read_only_hides_and_refuses_fill() {
    let handler = DocxMcp::new(PathScope::default());
    let names: Vec<&str> = handler.tools().iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names[..4], READ_TOOLS);
    assert_eq!(names[4], "docx_fill");
    for tool in handler.tools() {
        validate_schema_additional_properties(&tool.input_schema).unwrap();
    }

    let list = rpc(1, "tools/list", json!({}));
    let rw: Value = serde_json::from_str(
        &handle_json_line(&list, &mcp::config(false), &handler)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(tool_names(&rw).len(), 5);
    let ro: Value = serde_json::from_str(
        &handle_json_line(&list, &mcp::config(true), &handler)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(tool_names(&ro), READ_TOOLS);

    let (dir, doc) = fixture(CONTRACT);
    let out = dir.path().join("out.docx");
    let blocked = mcp_call(
        &handler,
        true,
        "docx_fill",
        json!({ "path": doc, "output_path": out, "vars": { "회사명": "x" } }),
    )
    .await;
    assert!(tool_failed(&blocked), "{blocked}");
    assert!(!out.exists());
    assert_eq!(fs::read(&doc).unwrap(), fs::read(CONTRACT).unwrap());
}

#[tokio::test]
async fn mcp_rejects_paths_outside_root_and_bad_arguments() {
    let root = tempfile::tempdir().unwrap();
    let handler = DocxMcp::new(PathScope::new(Some(root.path())).unwrap());

    for tool in READ_TOOLS {
        let escaped = mcp_call(&handler, false, tool, json!({ "path": "../x.docx" })).await;
        assert!(tool_failed(&escaped), "{tool}");
        assert!(escaped.to_string().contains("outside --root"), "{escaped}");
    }

    let fill = |path: &str, output: &str| json!({ "path": path, "output_path": output, "vars": { "회사명": "x" } });
    for args in [
        fill("../in.docx", "out.docx"),
        fill("in.docx", "../out.docx"),
    ] {
        let escaped = mcp_call(&handler, false, "docx_fill", args).await;
        assert!(escaped.to_string().contains("outside --root"), "{escaped}");
    }

    let bad_vars = mcp_call(
        &handler,
        false,
        "docx_fill",
        json!({ "path": "in.docx", "output_path": "out.docx", "vars": { "회사명": 3 } }),
    )
    .await;
    assert!(
        bad_vars.to_string().contains("must be a string"),
        "{bad_vars}"
    );

    let unknown_arg = mcp_call(
        &handler,
        false,
        "docx_outline",
        json!({ "path": "in.docx", "dry_run": true }),
    )
    .await;
    assert!(tool_failed(&unknown_arg));
}

// ---------------------------------------------------------------- HTTP

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

fn request(method: &str, uri: &str, token: Option<&str>, body: Option<Value>) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "127.0.0.1:8788");
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    match body {
        Some(body) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => builder.body(Body::empty()),
    }
    .unwrap()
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

fn fill_body(path: &str, output: &str) -> Value {
    json!({
        "path": path,
        "output_path": output,
        "vars": { "회사명": "바이트파운드리", "대표자": "홍길동" }
    })
}

#[tokio::test]
async fn http_routes_enforce_auth_root_read_only_and_missing_files() {
    let (dir, _doc) = fixture(CONTRACT);
    let (app, token) = hardened(dir.path(), true);
    let t = Some(token.as_str());

    let (status, _) = send(
        &app,
        request("GET", "/api/outline?path=contract.docx", None, None),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    for route in ["outline", "get", "revisions", "comments"] {
        let uri = format!("/api/{route}?path=..%2Fcontract.docx");
        let (status, body) = send(&app, request("GET", &uri, t, None)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route}: {body}");

        let uri = format!("/api/{route}?path=missing.docx");
        let (status, body) = send(&app, request("GET", &uri, t, None)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{route}: {body}");
    }

    let fill = fill_body("contract.docx", "out.docx");
    let (status, body) = send(&app, request("POST", "/api/fill", t, Some(fill))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.to_string().contains("--read-only"), "{body}");
    assert!(!dir.path().join("out.docx").exists());

    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
    let (status, body) = send(&app, request("POST", "/mcp", t, Some(list.clone()))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(tool_names(&body), READ_TOOLS);

    let (writable, token) = hardened(dir.path(), false);
    let t = Some(token.as_str());
    let (_, body) = send(&writable, request("POST", "/mcp", t, Some(list))).await;
    assert_eq!(tool_names(&body).len(), 5);

    for fill in [
        fill_body("../contract.docx", "out.docx"),
        fill_body("contract.docx", "../out.docx"),
    ] {
        let (status, body) = send(&writable, request("POST", "/api/fill", t, Some(fill))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    }
    let malformed =
        json!({ "path": "contract.docx", "output_path": "out.docx", "vars": { "회사명": 3 } });
    let (status, _) = send(&writable, request("POST", "/api/fill", t, Some(malformed))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(&writable, request("GET", "/api/query", t, None)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------- end to end (contract_kr.docx)

#[test]
fn contract_kr_ops_read_outline_body_revisions_and_comments() {
    let (_dir, doc) = fixture(CONTRACT);

    let outline = ops::outline(&doc).unwrap();
    assert_eq!(outline.paragraph_count, 6);
    assert_eq!(outline.body_paragraph_count, 4);
    assert_eq!(outline.table_count, 1);
    assert_eq!(outline.revision_count, 3);
    assert_eq!(outline.comment_count, 1);
    assert!(!outline.digitally_signed);

    let body = ops::content_lines(&ops::get(&doc, None).unwrap());
    assert_eq!(body[0], "본 계약은 {{회사명}}과(와) 체결합니다.");
    assert_eq!(body[1], "지급 기한은 15일 이내입니다.");
    assert!(
        body.contains(&"대표자 | {{대표자}}".to_string()),
        "{body:?}"
    );

    let cell = ops::get(&doc, Some("/body/tbl[1]/tr[1]/tc[2]")).unwrap();
    assert_eq!(ops::content_lines(&cell), ["{{대표자}}"]);
    assert!(ops::get(&doc, Some("/body/p[99]")).is_err());
    assert!(ops::get(&doc, Some("/body/x")).is_err());

    let revisions = ops::revisions(&doc).unwrap();
    let mut seen: Vec<(&str, &str, &str)> = revisions
        .iter()
        .map(|r| (r.id.as_str(), r.path.as_str(), r.text.as_str()))
        .collect();
    seen.sort_unstable();
    assert_eq!(
        seen,
        [
            ("20", "/body/p[2]", "15일"),
            ("21", "/body/p[2]", "30일"),
            ("22", "/body/p[3]", "토큰}}"),
        ]
    );

    let comments = ops::comments(&doc).unwrap();
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].id, "30");
    assert_eq!(comments[0].author.as_deref(), Some("박PM"));
    assert_eq!(comments[0].text, "재무팀 승인 완료");
    assert_eq!(comments[0].anchor_path.as_deref(), Some("/body/p[2]"));

    assert!(ops::outline(Path::new(SIGNED)).unwrap().digitally_signed);
}

#[test]
fn contract_kr_cli_fill_writes_output_and_refuses_same_file_and_boundary_tokens() {
    let (dir, doc) = fixture(CONTRACT);
    let doc_s = doc.to_str().unwrap();
    let out = dir.path().join("out.docx");
    let out_s = out.to_str().unwrap();
    let vars = write_vars(
        dir.path(),
        json!({ "회사명": "바이트파운드리", "대표자": "홍길동", "없는키": "-" }),
    );
    let vars_s = vars.to_str().unwrap();

    let filled = docx(&["fill", doc_s, "--data", vars_s, "-o", out_s, "--json"]);
    let result = stdout_json(&filled);
    assert!(filled.status.success(), "{result}");
    assert_eq!(
        result["replacements"].as_array().unwrap().len(),
        2,
        "{result}"
    );
    assert_eq!(result["unmatched_keys"], json!(["없는키"]));
    assert!(result["output"].as_str().unwrap().ends_with("out.docx"));

    let p1 = docx(&["get", out_s, "/body/p[1]"]);
    assert_eq!(
        String::from_utf8_lossy(&p1.stdout).trim(),
        "본 계약은 바이트파운드리과(와) 체결합니다."
    );
    let cell = stdout_json(&docx(&["get", out_s, "/body/tbl[1]/tr[1]/tc[2]", "--json"]));
    assert!(cell.to_string().contains("홍길동"), "{cell}");
    assert_eq!(fs::read(&doc).unwrap(), fs::read(CONTRACT).unwrap());

    let same = docx(&["fill", doc_s, "--data", vars_s, "-o", doc_s, "--json"]);
    assert_eq!(same.status.code(), Some(1));
    assert_eq!(stdout_json(&same)["ok"], false);
    assert_eq!(fs::read(&doc).unwrap(), fs::read(CONTRACT).unwrap());

    let boundary_vars = write_vars(dir.path(), json!({ "회사명": "x", "경계토큰": "y" }));
    let blocked = dir.path().join("blocked.docx");
    let crossed = docx(&[
        "fill",
        doc_s,
        "--data",
        boundary_vars.to_str().unwrap(),
        "-o",
        blocked.to_str().unwrap(),
    ]);
    assert_eq!(crossed.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&crossed.stderr).contains("경계토큰"));
    assert!(!blocked.exists());

    let (_signed_dir, signed) = fixture(SIGNED);
    let signed_out = dir.path().join("signed_out.docx");
    assert!(ops::fill(&signed, &signed_out, &ops::load_vars_file(&vars).unwrap()).is_err());
    assert!(!signed_out.exists());

    let listed = docx(&["revisions", doc_s, "list"]);
    assert_eq!(String::from_utf8_lossy(&listed.stdout).lines().count(), 3);
    let comments = stdout_json(&docx(&["comments", doc_s, "list", "--json"]));
    assert_eq!(comments[0]["initials"], "PM");
    let outline = docx(&["outline", doc_s]);
    assert!(String::from_utf8_lossy(&outline.stdout).contains("revisions 3"));
}

#[tokio::test]
async fn contract_kr_mcp_reads_and_fills_inside_root() {
    let (dir, _doc) = fixture(CONTRACT);
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());

    let outline = mcp_call(
        &handler,
        false,
        "docx_outline",
        json!({ "path": "contract.docx" }),
    )
    .await;
    assert_eq!(
        outline["result"]["structuredContent"]["comment_count"], 1,
        "{outline}"
    );
    let revisions = mcp_call(
        &handler,
        false,
        "docx_revisions_list",
        json!({ "path": "contract.docx" }),
    )
    .await;
    assert_eq!(
        revisions["result"]["structuredContent"]["revisions"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let comments = mcp_call(
        &handler,
        false,
        "docx_comments_list",
        json!({ "path": "contract.docx" }),
    )
    .await;
    assert_eq!(
        comments["result"]["structuredContent"]["comments"][0]["id"],
        "30"
    );

    let fill = mcp_call(
        &handler,
        false,
        "docx_fill",
        fill_body("contract.docx", "out.docx"),
    )
    .await;
    assert!(!tool_failed(&fill), "{fill}");
    let p1 = mcp_call(
        &handler,
        false,
        "docx_get",
        json!({ "path": "out.docx", "target": "/body/p[1]" }),
    )
    .await;
    assert_eq!(
        p1["result"]["structuredContent"]["text"], "본 계약은 바이트파운드리과(와) 체결합니다.",
        "{p1}"
    );

    let same = mcp_call(
        &handler,
        false,
        "docx_fill",
        fill_body("contract.docx", "contract.docx"),
    )
    .await;
    assert!(tool_failed(&same), "{same}");
}

#[tokio::test]
async fn contract_kr_http_reads_and_fills() {
    let (dir, _doc) = fixture(CONTRACT);
    let (app, token) = hardened(dir.path(), false);
    let t = Some(token.as_str());

    let (status, body) = send(
        &app,
        request("GET", "/api/outline?path=contract.docx", t, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["table_count"], 1);

    let (status, body) = send(&app, request("GET", "/api/get?path=contract.docx", t, None)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["kind"], "body");
    let uri = "/api/get?path=contract.docx&target=%2Fbody%2Fp%5B2%5D";
    let (_, body) = send(&app, request("GET", uri, t, None)).await;
    assert_eq!(body["text"], "지급 기한은 15일 이내입니다.", "{body}");
    let uri = "/api/get?path=contract.docx&target=%2Fbody%2Fp%5B99%5D";
    let (status, _) = send(&app, request("GET", uri, t, None)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let uri = "/api/get?path=contract.docx&target=nope";
    let (status, _) = send(&app, request("GET", uri, t, None)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, body) = send(
        &app,
        request("GET", "/api/revisions?path=contract.docx", t, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_array().unwrap().len(), 3);
    let (status, body) = send(
        &app,
        request("GET", "/api/comments?path=contract.docx", t, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body[0]["anchor_path"], "/body/p[2]");

    let same = fill_body("contract.docx", "contract.docx");
    let (status, body) = send(&app, request("POST", "/api/fill", t, Some(same))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let fill = fill_body("contract.docx", "out.docx");
    let (status, body) = send(&app, request("POST", "/api/fill", t, Some(fill))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let output = body["output"].as_str().unwrap();
    assert!(
        output.ends_with("out.docx") && !output.starts_with(r"\\?\"),
        "{output}"
    );
    assert_eq!(body["replacements"].as_array().unwrap().len(), 2);
}

// ---------------------------------------------------------------- TUI

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn screen(terminal: &Terminal<TestBackend>) -> String {
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    // Wide Hangul glyphs leave a blank trailing cell in the test buffer.
    out.replace(' ', "")
}

#[test]
fn tui_renders_document_toggles_drawers_and_searches() {
    let (_dir, doc) = fixture(CONTRACT);
    let mut app = App::open(&doc, SemanticStyles::new(editorial_dark())).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let text = screen(&terminal);
    assert!(text.contains("contract.docx"), "{text}");
    assert!(text.contains("revisions3·comments1"), "{text}");
    assert!(text.contains("지급기한은"), "{text}");

    app.handle_key(key(KeyCode::Char('c')));
    assert_eq!(app.drawer, Some(Drawer::Comments));
    terminal.draw(|f| app.draw(f)).unwrap();
    assert!(screen(&terminal).contains("#30박PM:재무팀승인완료"));
    app.handle_key(key(KeyCode::Enter));
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 3,
        row: 2,
        modifiers: KeyModifiers::NONE,
    };
    app.handle_mouse(click);
    assert_eq!(app.selected, 0);

    app.handle_key(key(KeyCode::Char('o')));
    assert_eq!(app.drawer, Some(Drawer::Outline));
    terminal.draw(|f| app.draw(f)).unwrap();
    app.handle_key(key(KeyCode::Char('o')));
    assert_eq!(app.drawer, None);
    // Korean 2-beolsik: ㅊ is the c key.
    app.handle_key(key(KeyCode::Char('ㅊ')));
    assert_eq!(app.drawer, Some(Drawer::Comments));
    app.handle_key(key(KeyCode::Char('c')));
    assert_eq!(app.drawer, None);

    // Hangul typed after `/` is search text, not commands.
    app.handle_key(key(KeyCode::Char('/')));
    for ch in "기한".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    assert_eq!(app.search_input.as_deref(), Some("기한"));
    assert_eq!(app.state.search_query, "기한");
    terminal.draw(|f| app.draw(f)).unwrap();
    app.handle_key(key(KeyCode::Enter));
    assert!(app.search_input.is_none());
    assert!(!app.state.search_match_lines.is_empty());
    app.handle_key(key(KeyCode::Char('n')));
    app.handle_key(key(KeyCode::Char('G')));
    app.handle_key(key(KeyCode::Char('g')));
    assert_eq!(app.state.scroll, 0);

    app.handle_key(key(KeyCode::Char('?')));
    assert!(app.help);
    terminal.draw(|f| app.draw(f)).unwrap();
    app.handle_key(key(KeyCode::Esc));
    assert!(!app.help && !app.quit);

    // Korean 2-beolsik: ㅂ is the q key.
    app.handle_key(key(KeyCode::Char('ㅂ')));
    assert!(app.quit);
}

#[test]
fn tui_real_font_preview_renders_sixel_and_switches_fonts() {
    use bitefoundry_media::{FitBox, TerminalGraphicsCaps, TerminalImageProtocol};
    use docx_cli::preview;

    let (_dir, doc_path) = fixture(CONTRACT);
    let doc = ops::open(&doc_path).unwrap();

    // Verify SVG generation for all 3 font presets includes real desktop font stacks & escaped content.
    for role in preview::PREVIEW_FONTS {
        let svg = preview::build_document_svg("contract_kr.docx", &doc, role);
        let text = std::str::from_utf8(&svg).unwrap();
        assert!(text.contains("<svg "));
        assert!(text.contains("지급 기한은"));
        assert!(text.contains("재무팀 승인 완료"));
    }

    // Verify real resvg + fontdb rasterization into Sixel payload (Windows Terminal path).
    let sixel_caps = TerminalGraphicsCaps {
        protocol: TerminalImageProtocol::Sixel,
        cell_px: (10, 20),
        cell_px_exact: true,
    };
    let rendered = preview::render_document_preview(
        "contract_kr.docx",
        &doc,
        preview::PREVIEW_FONTS[0],
        FitBox::scrollable(90, 24, 100),
        (24, 24, 28),
        sixel_caps,
    )
    .unwrap();
    assert_eq!(rendered.protocol, TerminalImageProtocol::Sixel);
    let payload = rendered.pixel_payload.as_deref().unwrap();
    assert!(payload.starts_with("\x1bP") && payload.ends_with("\x1b\\"));
    assert!(rendered.width_px > 100 && rendered.height_px > 100);

    // Verify TUI modal toggle (`p`), font switching (`f` / `Right`), and clean close (`Esc`).
    let mut app = App::open(&doc_path, SemanticStyles::new(editorial_dark())).unwrap();
    app.graphics_caps = TerminalGraphicsCaps {
        protocol: TerminalImageProtocol::Halfblock,
        cell_px: (10, 20),
        cell_px_exact: true,
    };
    let mut terminal = Terminal::new(TestBackend::new(100, 28)).unwrap();
    app.handle_key(key(KeyCode::Char('p')));
    assert!(app.preview.is_some());
    assert!(app.preview.as_ref().unwrap().title.contains("Display Sans"));
    terminal.draw(|f| app.draw(f)).unwrap();
    assert!(screen(&terminal).contains("DisplaySans"));

    app.handle_key(key(KeyCode::Char('f')));
    assert_eq!(app.preview.as_ref().unwrap().index, 1);
    assert!(app
        .preview
        .as_ref()
        .unwrap()
        .title
        .contains("Editorial Serif"));
    terminal.draw(|f| app.draw(f)).unwrap();
    assert!(screen(&terminal).contains("EditorialSerif"));

    app.handle_key(key(KeyCode::Esc));
    assert!(app.preview.is_none());
    assert!(!app.quit);
}
