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
use bitefoundry_docx::VertAlign;
use bitefoundry_mcp::{
    assert_mcp_schema_portable, assert_tool_annotations_contract, handle_json_line, McpHandler,
};
use bitefoundry_serve::{harden_router, HardenedServeConfig, ServeOptions};
use bitefoundry_theme::{editorial_dark, SemanticStyles};
use clap::Parser;
use docx_cli::{
    cli::{Cells, Cli, Command, ImageAction, TableAction},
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

#[path = "support/mcp.rs"]
mod mcp_support;
use mcp_support::mcp_request;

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

/// Writes a small valid PNG and returns its path.
fn write_png(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    image::RgbImage::from_pixel(8, 4, image::Rgb([200, 30, 30]))
        .save(&path)
        .unwrap();
    path
}

/// Cell count of each row of the table at `target`.
fn table_shape(doc: &Path, target: &str) -> Vec<usize> {
    let table = serde_json::to_value(ops::get(doc, Some(target)).unwrap()).unwrap();
    table["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["cells"].as_array().unwrap().len())
        .collect()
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
    let line = rpc(1, "tools/call", mcp_request(name, args));
    let reply = handle_json_line(&line, &mcp::config(read_only), handler)
        .await
        .unwrap();
    serde_json::from_str(&reply).unwrap()
}

/// A call with the arguments as they are.
async fn raw_call(handler: &DocxMcp, tool: &str, args: Value) -> Value {
    let line = rpc(1, "tools/call", json!({ "name": tool, "arguments": args }));
    let reply = handle_json_line(&line, &mcp::config(false), handler).await;
    serde_json::from_str(&reply.unwrap()).unwrap()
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

/// Every read-only call, as `mcp_request` names them.
const READS: [&str; 19] = [
    "inspect/outline",
    "get",
    "inspect/list_revisions",
    "inspect/list_comments",
    "inspect/stats",
    "inspect/diff",
    "inspect/list_notes",
    "inspect/list_styles",
    "inspect/export_md",
    "inspect/export_rtf",
    "inspect/list_fields",
    "inspect/list_sdt",
    "inspect/get_watermark",
    "inspect/list_textboxes",
    "inspect/list_equations",
    "inspect/list_charts",
    "inspect/search",
    "inspect/list_bookmarks",
    "inspect/get_page_setup",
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
            force_unprotect: false,
            strip_signatures: false,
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
        Some(Command::Mcp {
            read_only,
            root,
            max_output_chars,
        }) => {
            assert!(read_only);
            assert_eq!(root.as_deref(), Some(Path::new("docs")));
            assert_eq!(max_output_chars, None);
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

    assert!(parse(&["accept", "c.docx"]).is_err());
}

#[test]
fn cli_parses_bare_launch_editor_flags_new_and_set() {
    let bare = parse(&[]).unwrap();
    assert!(bare.file.is_none() && bare.command.is_none());
    assert!(!bare.text_ui && bare.author.is_none() && !bare.wants_json());

    let open = parse(&["file.docx", "--text-ui", "--author", "Alice"]).unwrap();
    assert_eq!(open.file.as_deref(), Some(Path::new("file.docx")));
    assert!(open.text_ui && open.command.is_none());
    assert_eq!(open.author.as_deref(), Some("Alice"));
    match parse(&["open", "c.docx", "--text-ui", "--author", "Bob"])
        .unwrap()
        .command
    {
        Some(Command::Open {
            text_ui: true,
            author,
            ..
        }) => assert_eq!(author.as_deref(), Some("Bob")),
        other => panic!("unexpected {other:?}"),
    }

    let new = parse(&["new", "out.docx", "--no-open", "--json"]).unwrap();
    assert!(new.wants_json());
    match new.command {
        Some(Command::New(args)) => {
            assert!(args.no_open && args.json && !args.text_ui && args.from.is_none());
            assert_eq!(args.file.as_deref(), Some(Path::new("out.docx")));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(matches!(
        parse(&["new"]).unwrap().command,
        Some(Command::New(args)) if args.file.is_none() && !args.no_open && !args.json
    ));

    let set = parse(&[
        "set",
        "file.docx",
        "/body/p[1]",
        "--text",
        "hi",
        "--font",
        "Batang",
        "--size",
        "14",
        "--bold",
        "--json",
    ])
    .unwrap();
    assert!(set.wants_json());
    match set.command {
        Some(Command::Set(args)) => {
            assert_eq!(args.file, Path::new("file.docx"));
            assert_eq!(
                (args.target.as_str(), args.text.as_deref()),
                ("/body/p[1]", Some("hi"))
            );
            assert_eq!(args.font.as_deref(), Some("Batang"));
            assert_eq!(args.size, Some(14.0));
            assert_eq!(args.color, None);
            assert!(args.bold && !args.italic && !args.underline && !args.strip_signatures);
            assert_eq!(args.output, None);
            assert!(args.json);
        }
        other => panic!("unexpected {other:?}"),
    }
    // Since v0.3.0 `--text` is optional, so a `set` that changes nothing fails when it runs.
    let nothing = docx(&["set", "file.docx", "/body/p[1]", "--json"]);
    assert_eq!(nothing.status.code(), Some(1));
    let nothing = stdout_json(&nothing).to_string();
    assert!(nothing.contains("nothing to set"), "{nothing}");

    // `new --no-open` and `new --json` create a file, so they need its path.
    let no_path = docx(&["new", "--json"]);
    assert_eq!(no_path.status.code(), Some(1));
    assert_eq!(stdout_json(&no_path)["ok"], false);
    assert_eq!(docx(&["new", "--no-open"]).status.code(), Some(1));
}

#[test]
fn cli_parses_table_and_image_commands() {
    let insert = parse(&[
        "table",
        "a.docx",
        "insert",
        "--after",
        "/body/p[1]",
        "--rows",
        "2",
        "--cols",
        "3",
        "-o",
        "out.docx",
        "--json",
    ])
    .unwrap();
    assert!(insert.wants_json());
    match insert.command {
        Some(Command::Table(args)) => {
            assert_eq!(args.file, Path::new("a.docx"));
            assert_eq!(args.table_path, None);
            assert!(!args.strip_signatures && args.json);
            assert_eq!(args.output.as_deref(), Some(Path::new("out.docx")));
            match args.action {
                TableAction::Insert {
                    after,
                    rows: 2,
                    cols: 3,
                } => assert_eq!(after.as_deref(), Some("/body/p[1]")),
                other => panic!("unexpected {other:?}"),
            }
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(parse(&["table", "a.docx", "insert", "--rows", "2"]).is_err());

    let table = |args: &[&str]| {
        let all = [&["table", "a.docx", "/body/tbl[1]"], args].concat();
        match parse(&all).unwrap().command {
            Some(Command::Table(args)) => {
                assert_eq!(args.table_path.as_deref(), Some("/body/tbl[1]"));
                (args.action, args.strip_signatures, args.json)
            }
            other => panic!("unexpected {other:?}"),
        }
    };
    match table(&["add-row", "--at", "2", "--cells", r#"["A","B"]"#]).0 {
        TableAction::AddRow { at: Some(2), cells } => {
            assert_eq!(cells, Cells(vec!["A".into(), "B".into()]));
        }
        other => panic!("unexpected {other:?}"),
    }
    match table(&["add-row"]).0 {
        TableAction::AddRow { at: None, cells } => assert!(cells.0.is_empty()),
        other => panic!("unexpected {other:?}"),
    }
    assert!(matches!(
        table(&["del-row", "2", "--json"]),
        (TableAction::DelRow { row: 2 }, false, true)
    ));
    assert!(matches!(
        table(&["add-col", "--at", "1"]).0,
        TableAction::AddCol { at: Some(1) }
    ));
    assert!(matches!(
        table(&["add-col"]).0,
        TableAction::AddCol { at: None }
    ));
    assert!(matches!(
        table(&["del-col", "3", "--strip-signatures"]),
        (TableAction::DelCol { col: 3 }, true, false)
    ));
    for bad in [
        &["add-row", "--cells", "A,B"][..],
        &["add-row", "--cells", "[1]"],
        &["del-row"],
        &["del-col", "x"],
        &["merge"],
    ] {
        let all = [&["table", "a.docx", "/body/tbl[1]"], bad].concat();
        assert!(parse(&all).is_err(), "{bad:?}");
    }

    let image = parse(&[
        "image",
        "a.docx",
        "insert",
        "logo.png",
        "--after",
        "/body/p[2]",
        "--width-mm",
        "80",
        "--alt",
        "Logo",
        "--strip-signatures",
        "-o",
        "out.docx",
        "--json",
    ])
    .unwrap();
    assert!(image.wants_json());
    match image.command {
        Some(Command::Image {
            file,
            action:
                ImageAction::Insert {
                    image,
                    after,
                    width_mm,
                    alt,
                },
            strip_signatures: true,
            output,
            json: true,
            ..
        }) => {
            assert_eq!(file, Path::new("a.docx"));
            assert_eq!(image, Path::new("logo.png"));
            assert_eq!(after.as_deref(), Some("/body/p[2]"));
            assert_eq!(width_mm, Some(80.0));
            assert_eq!(alt.as_deref(), Some("Logo"));
            assert_eq!(output.as_deref(), Some(Path::new("out.docx")));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(parse(&["image", "a.docx", "insert"]).is_err());
}

#[test]
fn cli_table_and_image_reject_bad_arguments_without_writing() {
    let (dir, doc) = fixture(CONTRACT);
    let doc_s = doc.to_str().unwrap();
    let png = write_png(dir.path(), "logo.png");
    let png_s = png.to_str().unwrap();
    let missing_png = dir.path().join("none.png");
    for args in [
        &["table", doc_s, "/body/p[1]", "add-row", "--json"][..],
        &["table", doc_s, "add-row", "--json"],
        &["table", doc_s, "/body/tbl[1]", "del-row", "0", "--json"],
        &[
            "table", doc_s, "insert", "--rows", "0", "--cols", "2", "--json",
        ],
        &[
            "table", doc_s, "insert", "--rows", "1", "--cols", "1", "--after", "nope", "--json",
        ],
        &["image", doc_s, "insert", png_s, "--width-mm", "0", "--json"],
        &[
            "image",
            doc_s,
            "insert",
            png_s,
            "--width-mm",
            "501",
            "--json",
        ],
        &["image", doc_s, "insert", png_s, "--after", "nope", "--json"],
        &[
            "image",
            doc_s,
            "insert",
            missing_png.to_str().unwrap(),
            "--json",
        ],
    ] {
        let out = docx(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert_eq!(stdout_json(&out)["ok"], false, "{args:?}");
    }
    assert_eq!(fs::read(&doc).unwrap(), fs::read(CONTRACT).unwrap());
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

/// `tools/list` over HTTP, with what `initialize` says.
async fn http_tools(read_only: bool) -> (Value, Value) {
    let app = serve::build_router(PathScope::default(), read_only);
    let mut replies = Vec::new();
    for (method, params) in [
        (
            "initialize",
            json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } }),
        ),
        ("tools/list", json!({})),
    ] {
        let post = Request::post("/mcp")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(rpc(1, method, params)))
            .unwrap();
        replies.push(send(&app, post).await.1);
    }
    (replies.pop().unwrap(), replies.pop().unwrap())
}

#[tokio::test]
async fn mcp_exposes_six_portable_tools_and_read_only_hides_and_refuses_writes() {
    let handler = DocxMcp::new(PathScope::default());
    assert_mcp_schema_portable(handler.tools(), handler.catalog());
    assert_tool_annotations_contract(
        handler.tools(),
        &[
            ("docx_help", true, false, Some(true), false),
            ("docx_get", true, false, Some(true), false),
            ("docx_inspect", true, false, Some(true), false),
            ("docx_new", false, false, Some(false), false),
            ("docx_edit", false, true, Some(false), false),
            ("docx_export", false, true, Some(false), false),
        ],
    );
    for tool in handler.tools() {
        let typo = json!({ "name": tool.name, "arguments": { "unknown_key": true } });
        let line = rpc(1, "tools/call", typo);
        let typo = handle_json_line(&line, &mcp::config(false), &handler).await;
        assert!(
            typo.unwrap().contains("unsupported argument"),
            "{}",
            tool.name
        );
    }

    let list = rpc(1, "tools/list", json!({}));
    let hello = rpc(
        1,
        "initialize",
        json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } }),
    );
    for (read_only, names, most) in [
        (
            false,
            &[
                "docx_help",
                "docx_get",
                "docx_inspect",
                "docx_new",
                "docx_edit",
                "docx_export",
            ][..],
            6_900,
        ),
        (true, &["docx_help", "docx_get", "docx_inspect"], 2_500),
    ] {
        let config = mcp::config(read_only);
        let mut stdio = Vec::new();
        for line in [&list, &hello] {
            let reply = handle_json_line(line, &config, &handler).await.unwrap();
            stdio.push(serde_json::from_str::<Value>(&reply).unwrap());
        }
        assert_eq!(tool_names(&stdio[0]), names);
        let chars = stdio[0]["result"].to_string().chars().count();
        println!("tools/list, read_only {read_only}: {chars} chars");
        assert!(chars <= most, "{chars} chars");
        let (http, http_hello) = http_tools(read_only).await;
        assert_eq!(http["result"], stdio[0]["result"]);
        for hello in [&stdio[1], &http_hello] {
            assert_eq!(hello["result"]["instructions"], mcp::INSTRUCTIONS);
        }
    }
    for name in ["docx_new", "docx_edit", "docx_export"] {
        let call = rpc(1, "tools/call", json!({ "name": name, "arguments": {} }));
        let denied = handle_json_line(&call, &mcp::config(true), &handler).await;
        let denied: Value = serde_json::from_str(&denied.unwrap()).unwrap();
        assert!(
            tool_failed(&denied) && denied.to_string().contains("read-only"),
            "{name}: {denied}"
        );
    }

    let (dir, doc) = fixture(CONTRACT);
    let out = dir.path().join("out.docx");
    let blocked = mcp_call(
        &handler,
        true,
        "edit/fill",
        json!({ "path": doc, "output_path": out, "vars": { "회사명": "x" } }),
    )
    .await;
    assert!(tool_failed(&blocked), "{blocked}");
    assert!(!out.exists());

    let blocked = mcp_call(&handler, true, "new", json!({ "output_path": out })).await;
    assert!(tool_failed(&blocked), "{blocked}");
    assert!(!out.exists());
    let blocked = mcp_call(
        &handler,
        true,
        "edit/set_paragraph",
        json!({ "path": doc, "target": "/body/p[1]", "text": "x" }),
    )
    .await;
    assert!(tool_failed(&blocked), "{blocked}");
    let png = write_png(dir.path(), "logo.png");
    for (tool, args) in [
        (
            "edit/table",
            json!({ "path": doc, "action": "insert_table", "rows": 1, "cols": 1 }),
        ),
        ("edit/image", json!({ "path": doc, "image_path": png })),
        (
            "edit/compare",
            json!({ "old_path": doc, "new_path": doc, "output_path": out }),
        ),
        (
            "edit/revisions_review",
            json!({ "path": doc, "action": "accept_all" }),
        ),
        (
            "edit/comments_edit",
            json!({ "path": doc, "action": "add", "target": "/body/p[1]", "text": "x" }),
        ),
        ("edit/page_setup", json!({ "path": doc, "paper": "letter" })),
        (
            "edit/header_footer",
            json!({ "path": doc, "kind": "header", "text": "x" }),
        ),
        (
            "edit/notes_edit",
            json!({ "path": doc, "action": "add", "target": "/body/p[1]", "text": "x" }),
        ),
        (
            "export/pdf",
            json!({ "path": doc, "output_path": dir.path().join("out.pdf") }),
        ),
        ("edit/sanitize", json!({ "path": doc, "output_path": out })),
        ("new", json!({ "output_path": out, "markdown": "# 제목" })),
        (
            "export/md",
            json!({ "path": doc, "output_path": dir.path().join("out.md") }),
        ),
        (
            "export/rtf",
            json!({ "path": doc, "output_path": dir.path().join("out.rtf") }),
        ),
        (
            "edit/merge",
            json!({ "path": doc, "records": [{ "회사명": "x" }], "out_dir": dir.path().join("merged") }),
        ),
        ("edit/toc_update", json!({ "path": doc })),
    ] {
        let blocked = mcp_call(&handler, true, tool, args).await;
        assert!(tool_failed(&blocked), "{tool}: {blocked}");
    }
    assert!(!dir.path().join("out.pdf").exists() && !out.exists());
    assert!(!dir.path().join("out.md").exists() && !dir.path().join("out.rtf").exists());
    assert!(!dir.path().join("merged").exists());
    assert_eq!(fs::read(&doc).unwrap(), fs::read(CONTRACT).unwrap());
    let styles = mcp_call(
        &handler,
        true,
        "inspect/list_styles",
        json!({ "path": doc }),
    )
    .await;
    assert!(!tool_failed(&styles), "{styles}");
}

#[tokio::test]
async fn mcp_rejects_paths_outside_root_and_bad_arguments() {
    let root = tempfile::tempdir().unwrap();
    let handler = DocxMcp::new(PathScope::new(Some(root.path())).unwrap());

    for tool in READS {
        let args = match tool {
            "inspect/search" => json!({"query":"x","dir":"../x"}),
            "inspect/diff" => json!({ "old_path": "../x.docx", "new_path": "y.docx" }),
            _ => json!({ "path": "../x.docx" }),
        };
        let escaped = mcp_call(&handler, false, tool, args).await;
        assert!(tool_failed(&escaped), "{tool}");
        assert!(escaped.to_string().contains("outside --root"), "{escaped}");
    }

    let fill = |path: &str, output: &str| json!({ "path": path, "output_path": output, "vars": { "회사명": "x" } });
    for args in [
        fill("../in.docx", "out.docx"),
        fill("in.docx", "../out.docx"),
    ] {
        let escaped = mcp_call(&handler, false, "edit/fill", args).await;
        assert!(escaped.to_string().contains("outside --root"), "{escaped}");
    }

    let escaped = mcp_call(
        &handler,
        false,
        "new",
        json!({ "output_path": "../new.docx" }),
    )
    .await;
    assert!(escaped.to_string().contains("outside --root"), "{escaped}");
    for (tool, args) in [
        (
            "new",
            json!({ "output_path": "new.docx", "from_template": "../t.dotx" }),
        ),
        (
            "edit/sanitize",
            json!({ "path": "../in.docx", "output_path": "out.docx" }),
        ),
        (
            "edit/sanitize",
            json!({ "path": "in.docx", "output_path": "../out.docx" }),
        ),
    ] {
        let escaped = mcp_call(&handler, false, tool, args).await;
        assert!(escaped.to_string().contains("outside --root"), "{escaped}");
    }
    assert!(!root.path().join("new.docx").exists());
    let set = |path: &str, output: Option<&str>| {
        let mut args = json!({ "path": path, "target": "/body/p[1]", "text": "x" });
        if let Some(output) = output {
            args["output_path"] = json!(output);
        }
        args
    };
    for args in [set("../in.docx", None), set("in.docx", Some("../out.docx"))] {
        let escaped = mcp_call(&handler, false, "edit/set_paragraph", args).await;
        assert!(escaped.to_string().contains("outside --root"), "{escaped}");
    }
    ops::create_new(&root.path().join("in.docx")).unwrap();
    let table =
        |path: &str| json!({ "path": path, "action": "insert_table", "rows": 1, "cols": 1 });
    let image = |path: &str, image: &str| json!({ "path": path, "image_path": image });
    let with_output = |mut args: Value| {
        args["output_path"] = json!("../out.docx");
        args
    };
    for (tool, args) in [
        ("edit/table", table("../in.docx")),
        ("edit/table", with_output(table("in.docx"))),
        ("edit/image", image("../in.docx", "logo.png")),
        ("edit/image", image("in.docx", "../logo.png")),
        ("edit/image", with_output(image("in.docx", "logo.png"))),
    ] {
        let escaped = mcp_call(&handler, false, tool, args.clone()).await;
        assert!(tool_failed(&escaped), "{tool} {args}");
        assert!(
            escaped.to_string().contains("outside --root"),
            "{tool} {args}: {escaped}"
        );
    }
    for (tool, mut args) in [
        ("edit/table", table("in.docx")),
        ("edit/image", image("in.docx", "logo.png")),
    ] {
        args["dry_run"] = json!(true);
        let unknown_arg = mcp_call(&handler, false, tool, args).await;
        assert!(tool_failed(&unknown_arg), "{tool}: {unknown_arg}");
    }
    let bad_action = mcp_call(
        &handler,
        false,
        "edit/table",
        json!({ "path": "in.docx", "action": "merge_cells" }),
    )
    .await;
    assert!(tool_failed(&bad_action), "{bad_action}");

    let mut unknown_arg = set("in.docx", None);
    unknown_arg["colour"] = json!("FF0000");
    let unknown_arg = mcp_call(&handler, false, "edit/set_paragraph", unknown_arg).await;
    assert!(tool_failed(&unknown_arg), "{unknown_arg}");

    let bad_vars = mcp_call(
        &handler,
        false,
        "edit/fill",
        json!({ "path": "in.docx", "output_path": "out.docx", "vars": { "회사명": 3 } }),
    )
    .await;
    assert!(
        bad_vars.to_string().contains("expected string"),
        "{bad_vars}"
    );

    let unknown_arg = mcp_call(
        &handler,
        false,
        "inspect/outline",
        json!({ "path": "in.docx", "dry_run": true }),
    )
    .await;
    assert!(tool_failed(&unknown_arg));
}

#[tokio::test]
async fn docx_help_describes_every_operation_within_the_output_limit() {
    let handler = DocxMcp::new(PathScope::default());
    let overview = mcp_call(&handler, true, "help", json!({})).await;
    let overview = overview["result"]["structuredContent"]["categories"].to_string();
    for spec in handler.catalog().specs() {
        assert!(
            overview.contains(&format!("\"op\":\"{}\"", spec.op)),
            "{}",
            spec.op
        );
        let help = mcp_call(&handler, true, "help", json!({ "op": spec.op })).await;
        let text = help["result"]["content"][0]["text"].as_str().unwrap();
        // The text is cut at 32,000 characters, which would lose the schemas after the cut.
        let whole: Value = serde_json::from_str(text).unwrap();
        assert_eq!(whole, help["result"]["structuredContent"], "{}", spec.op);
        for schema in [&spec.params_schema, &spec.root_requirements] {
            assert_eq!(schema["additionalProperties"], false, "{}", spec.op);
        }
    }
    let unknown = mcp_call(&handler, true, "help", json!({ "op": "set-paragraph" })).await;
    assert!(tool_failed(&unknown), "{unknown}");
    assert!(unknown.to_string().contains("valid ops"), "{unknown}");
}

#[tokio::test]
async fn an_edit_request_is_applied_in_order_and_saved_once_or_not_at_all() {
    let (dir, doc) = fixture(CONTRACT);
    let original = fs::read(&doc).unwrap();
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let edit =
        |ops: Value| json!({ "path": "contract.docx", "output_path": "out.docx", "ops": ops });
    let call = |args: Value| {
        let reply = raw_call(&handler, "docx_edit", args);
        async { reply.await["result"].clone() }
    };
    let text = |text: &str| json!({ "op": "set_paragraph", "params": { "target": "/body/p[1]", "text": text } });
    let gone = json!({ "op": "delete_block", "params": { "target": "/body/p[999]" } });
    let title = json!({ "op": "properties_set", "params": { "title": "계약" } });

    // The first op that fails is named, whether it is applied with its neighbours or alone, and
    // also when an op after it cannot even be built.
    let no_image = json!({ "op": "insert_image", "params": { "image_path": "missing.png" } });
    for (ops, index) in [
        (json!([gone, text("a")]), 0),
        (json!([text("a"), text("b"), gone, text("c"), gone]), 2),
        (json!([text("a"), title, text("b"), gone]), 3),
        (json!([text("a"), gone, title]), 1),
        (json!([text("a"), gone, no_image]), 1),
        (json!([text("a"), no_image, gone]), 1),
        (json!([text("a"), { "op": "toc_update" }]), 1),
    ] {
        let failed = call(edit(ops.clone())).await;
        assert_eq!(failed["isError"], true, "{ops}: {failed}");
        let error = &failed["structuredContent"]["error"];
        assert_eq!(error["code"], "op_failed", "{ops}: {failed}");
        assert_eq!(error["op_index"], index, "{ops}: {failed}");
        assert_eq!(error["op"], ops[index]["op"], "{failed}");
    }
    // A request that does not fit the schemas names its op too, before the document is read.
    for (item, message) in [
        (
            json!({ "op": "set_paragraph", "params": { "target": 3 } }),
            "expected string",
        ),
        (
            json!({ "op": "set_paragraph", "target": "/body/p[1]" }),
            "put it inside 'params'",
        ),
        (
            json!({ "op": "table", "action": "merge_cells" }),
            "valid actions",
        ),
        (json!({ "op": "outline" }), "call docx_inspect"),
        (
            json!({ "op": "header_footer", "params": { "kind": "header", "edits": [{ "op": "table", "action": "add_row", "params": { "at": 1 } }] } }),
            "edits[0]: params: missing required key 'target'",
        ),
        (
            json!({ "op": "header_footer", "params": { "kind": "header", "edits": [{ "op": "delete_chart", "params": { "target": "/hdr/p[1]" } }] } }),
            "is not one of",
        ),
    ] {
        let invalid = call(edit(json!([text("a"), item]))).await;
        let error = &invalid["structuredContent"]["error"];
        assert_eq!(error["code"], "invalid_params", "{invalid}");
        assert_eq!(error["op_index"], 1, "{invalid}");
        assert!(
            error["message"].as_str().unwrap().contains(message),
            "{invalid}"
        );
    }
    for alone in ["compare", "sanitize", "merge", "index"] {
        let mixed = call(edit(json!([text("a"), { "op": alone }]))).await;
        assert!(
            mixed.to_string().contains("must be the only item"),
            "{mixed}"
        );
    }
    let names = |dir: &Path| fs::read_dir(dir).unwrap().count();
    assert_eq!(names(dir.path()), 1);
    assert_eq!(fs::read(&doc).unwrap(), original);

    // Edits, a fill, properties and a table of contents share one save.
    let ops = json!([
        { "op": "insert_paragraph", "params": { "text": "{{who}} 귀하", "heading_level": 1 } },
        { "op": "fill", "params": { "vars": { "who": "김하나", "none": "x" } } },
        title,
        { "op": "header_footer", "params": { "kind": "header", "text": "머리글" } },
        { "op": "header_footer", "params": { "kind": "header", "edits": [
            { "op": "set_paragraph", "params": { "target": "/hdr/p[1]", "text": "새 머리글" } },
            { "op": "table", "action": "insert_table", "params": { "after": "/hdr/p[1]", "rows": 1, "cols": 2 } }
        ] } },
        { "op": "toc_insert" }
    ]);
    let done = call(edit(ops)).await;
    let result = &done["structuredContent"];
    assert_eq!(result["results"][0]["op_index"], 1, "{done}");
    assert_eq!(
        result["results"][0]["unmatched_keys"],
        json!(["none"]),
        "{done}"
    );
    assert_eq!(result["results"][1]["op"], "toc_insert", "{done}");
    assert_eq!(fs::read(&doc).unwrap(), original);
    let saved = dir.path().join("out.docx");
    let outline = json!(ops::outline(&saved).unwrap());
    assert!(outline.to_string().contains("김하나 귀하"), "{outline}");
    let properties = ops::properties(&saved).unwrap();
    assert_eq!(properties["core_properties"]["title"], "계약");
    assert!(json!(ops::fields(&saved).unwrap())["toc"].is_object());
    let setup = ops::page_setup_get(&saved).unwrap();
    assert!(json!(setup).to_string().contains("새 머리글"), "{setup:?}");

    // In place, a fill is an edit like the others.
    let in_place = json!({ "path": "out.docx", "ops": [
        { "op": "insert_paragraph", "params": { "text": "{{when}}" } },
        { "op": "fill", "params": { "vars": { "when": "오늘" } } }
    ] });
    let done = call(in_place).await;
    assert_ne!(done["isError"], true, "{done}");
    assert_eq!(names(dir.path()), 2);
}

#[tokio::test]
async fn track_changes_refuses_the_ops_that_cannot_record_what_they_change() {
    let (dir, doc) = fixture(CONTRACT);
    let original = fs::read(&doc).unwrap();
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let text = json!({ "op": "set_paragraph", "params": { "target": "/body/p[1]", "text": "a" } });
    for op in [
        json!({ "op": "fill", "params": { "vars": { "회사명": "x" } } }),
        json!({ "op": "fields_update" }),
        json!({ "op": "toc_update" }),
        json!({ "op": "toc_insert" }),
    ] {
        for (ops, index) in [(json!([op]), 0), (json!([text, op, text]), 1)] {
            for output in [None, Some("out.docx")] {
                let mut args =
                    json!({ "path": "contract.docx", "track_changes": true, "ops": ops });
                if let Some(output) = output {
                    args["output_path"] = json!(output);
                }
                let refused = raw_call(&handler, "docx_edit", args).await;
                assert_eq!(refused["result"]["isError"], true, "{refused}");
                let error = &refused["result"]["structuredContent"]["error"];
                assert_eq!(error["code"], "op_failed", "{refused}");
                assert_eq!(error["op_index"], index, "{refused}");
                assert_eq!(error["op"], op["op"], "{refused}");
                assert!(error["message"].as_str().unwrap().contains("track_changes"));
            }
        }
        assert_eq!(fs::read(&doc).unwrap(), original);
        assert!(!dir.path().join("out.docx").exists());
    }
}

/// The `num_id` of each list paragraph of the body, in order.
fn list_ids(doc: &Path) -> Vec<i64> {
    let body = json!(ops::get(doc, None).unwrap());
    let blocks = body["blocks"].as_array().unwrap().iter();
    blocks
        .filter_map(|block| block["list"]["num_id"].as_i64())
        .collect()
}

#[tokio::test]
async fn a_negative_list_num_id_is_one_list_for_the_whole_request() {
    let dir = tempfile::tempdir().unwrap();
    let doc = dir.path().join("in.docx");
    ops::create_new(&doc).unwrap();
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let title = json!({ "op": "properties_set", "params": { "title": "t" } });
    let fill = json!({ "op": "fill", "params": { "vars": {} } });
    // Each goes before the ones already there, so the ids read back in reverse.
    let item = |group: i32| json!({ "op": "insert_paragraph", "params": { "text": "i", "list": "decimal", "list_num_id": group } });
    let mut restart = item(-1);
    restart["params"]["list_start"] = json!(5);
    let own = json!({ "op": "insert_paragraph", "params": { "text": "i", "list": "bullet" } });
    let header =
        json!({ "op": "header_footer", "params": { "kind": "header", "edits": [own, item(-3)] } });
    // Which items share a list, by the order in which the lists first appear.
    for (ops, groups) in [
        (json!([item(-1), title, item(-1)]), vec![0, 0]),
        (
            json!([
                item(-1),
                item(-2),
                title,
                item(-2),
                own,
                item(-1),
                fill,
                item(-2)
            ]),
            vec![0, 1, 1, 2, 0, 1],
        ),
        // A restart is a new list, which the items after it continue.
        (
            json!([item(-1), title, restart, item(-1), fill, item(-1)]),
            vec![0, 1, 1, 1],
        ),
        // A list that starts in a header goes on in the body.
        (
            json!([item(-1), title, header, item(-3), title, item(-3), item(-1)]),
            vec![0, 1, 1, 0],
        ),
        // The paragraph the list started with is gone by the time it is continued.
        (
            json!([item(-1), item(-1), { "op": "delete_block", "params": { "target": "/body/p[1]" } }, title, item(-1)]),
            vec![0, 0],
        ),
    ] {
        let args = json!({ "path": "in.docx", "output_path": "out.docx", "ops": ops });
        let done = raw_call(&handler, "docx_edit", args).await;
        assert!(!tool_failed(&done), "{done}");
        let mut ids = list_ids(&dir.path().join("out.docx"));
        ids.reverse();
        let mut seen = Vec::new();
        let found: Vec<usize> = ids
            .iter()
            .map(|id| {
                seen.iter().position(|s| s == id).unwrap_or_else(|| {
                    seen.push(*id);
                    seen.len() - 1
                })
            })
            .collect();
        assert_eq!(found, groups, "{ops}");
    }
}

#[tokio::test]
async fn an_op_that_goes_alone_fails_with_its_index_on_both_transports() {
    let (dir, _doc) = fixture(CONTRACT);
    let root = dir.path().join("root");
    fs::create_dir(&root).unwrap();
    fs::copy(CONTRACT, root.join("in.docx")).unwrap();
    fs::copy(CONTRACT, root.join("letter.dotm")).unwrap();
    let handler = DocxMcp::new(PathScope::new(Some(&root)).unwrap());
    let (app, token) = hardened(&root, false);
    let merge = |path: &str, out: &str| json!({ "path": path, "ops": [{ "op": "merge", "params": { "out_dir": out, "records": [{ "a": "b" }] } }] });
    let compare = |new: &str, out: &str| json!({ "output_path": out, "ops": [{ "op": "compare", "params": { "old_path": "in.docx", "new_path": new } }] });
    let sanitize = |path: &str, out: &str| json!({ "path": path, "output_path": out, "confirm": true, "ops": [{ "op": "sanitize" }] });
    for (args, message) in [
        (merge("letter.dotm", "out"), "allow_macro_loss"),
        (merge("in.docx", "../out"), "outside --root"),
        (merge("../contract.docx", "out"), "outside --root"),
        (merge("in.docx", "in.docx"), "in.docx"),
        (compare("../contract.docx", "out.docx"), "outside --root"),
        (compare("in.docx", "../out.docx"), "outside --root"),
        (sanitize("in.docx", "../out.docx"), "outside --root"),
        (sanitize("missing.docx", "out.docx"), "missing.docx"),
        (
            json!({ "dir": "..", "ops": [{ "op": "index" }] }),
            "outside --root",
        ),
    ] {
        let rpc = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "docx_edit", "arguments": args } });
        let (status, http) = send(&app, request("POST", "/mcp", Some(&token), Some(rpc))).await;
        assert_eq!(status, StatusCode::OK, "{http}");
        for reply in [raw_call(&handler, "docx_edit", args.clone()).await, http] {
            assert_eq!(reply["result"]["isError"], true, "{args}: {reply}");
            let content = &reply["result"]["structuredContent"];
            assert_eq!(content["ok"], false, "{args}: {reply}");
            let error = &content["error"];
            assert_eq!(error["code"], "op_failed", "{args}: {reply}");
            assert_eq!(error["op_index"], 0, "{args}: {reply}");
            assert_eq!(error["op"], args["ops"][0]["op"], "{args}: {reply}");
            assert!(error["hint"].is_string(), "{args}: {reply}");
            let said = error["message"].as_str().unwrap();
            assert!(said.contains(message), "{args}: {reply}");
        }
    }
    assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
    assert!(!dir.path().join("out").exists() && !dir.path().join("out.docx").exists());
}

#[tokio::test]
async fn a_small_output_limit_costs_a_failure_its_schema_and_not_its_message() {
    let handler = DocxMcp::new(PathScope::default());
    let args = json!({ "path": "a.docx", "output_path": "b.docx", "ops": [{ "op": "sanitize", "params": { "remove_all": true } }] });
    let line = rpc(
        1,
        "tools/call",
        json!({ "name": "docx_edit", "arguments": args }),
    );
    for (limit, schema) in [(600, false), (32_000, true)] {
        let config = mcp::config_with(false, Some(limit));
        let handler = handler.clone().with_max_output_chars(limit);
        let reply = handle_json_line(&line, &config, &handler).await.unwrap();
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        let error = &reply["result"]["structuredContent"]["error"];
        assert_eq!(error["op_index"], 0, "{reply}");
        assert!(
            error["message"].as_str().unwrap().contains("remove_all"),
            "{reply}"
        );
        assert!(error["hint"].is_string(), "{reply}");
        assert_eq!(error["schema"].is_object(), schema, "{reply}");
    }
}

#[tokio::test]
async fn edits_need_consent_for_protection_signatures_and_what_cannot_be_undone() {
    let (dir, doc) = fixture(CONTRACT);
    fs::copy(SIGNED, dir.path().join("signed.docx")).unwrap();
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let text = json!({ "op": "set_paragraph", "params": { "target": "/body/p[1]", "text": "a" } });
    let protect = |kind: &str| json!({ "op": "protection_set", "params": { "kind": kind } });

    // Only sanitize takes confirm, and it needs it for a copy that loses anything.
    let clean = json!({ "path": "contract.docx", "output_path": "clean.docx", "ops": [{ "op": "sanitize" }] });
    let mut no = clean.clone();
    no["confirm"] = json!(false);
    for args in [clean.clone(), no] {
        let refused = raw_call(&handler, "docx_edit", args).await;
        let error = &refused["result"]["structuredContent"]["error"];
        assert_eq!(error["op_index"], 0, "{refused}");
        assert!(refused.to_string().contains("confirm"), "{refused}");
        assert!(!dir.path().join("clean.docx").exists());
    }
    let mut keep = json!({ "remove_properties": false, "remove_rsids": false, "remove_hidden_text": false, "remove_comments": false, "accept_revisions": false });
    let mut copy = clean.clone();
    copy["ops"][0]["params"] = keep.clone();
    let copied = raw_call(&handler, "docx_edit", copy.clone()).await;
    assert!(!tool_failed(&copied), "{copied}");
    let copied = dir.path().join("clean.docx");
    assert_eq!(
        ops::properties(&copied).unwrap(),
        ops::properties(&doc).unwrap()
    );
    fs::remove_file(&copied).unwrap();
    for option in ["remove_thumbnail", "accept_revisions"] {
        keep[option] = json!(true);
        copy["ops"][0]["params"] = keep.clone();
        let refused = raw_call(&handler, "docx_edit", copy.clone()).await;
        assert!(refused.to_string().contains("confirm"), "{refused}");
        assert!(!copied.exists());
        copy["confirm"] = json!(true);
        let done = raw_call(&handler, "docx_edit", copy.clone()).await;
        assert!(!tool_failed(&done), "{done}");
        fs::remove_file(&copied).unwrap();
        copy.as_object_mut().unwrap().remove("confirm");
        keep[option] = json!(false);
    }

    let signed = fs::read(SIGNED).unwrap();
    for ops in [
        json!([text]),
        json!([{ "op": "fill", "params": { "vars": {} } }]),
        json!([{ "op": "toc_insert" }]),
        json!([{ "op": "raw_set", "params": { "part_path": "word/document.xml", "xpath": "//w:body/w:p[1]", "action": "remove" } }]),
        json!([{ "op": "replace", "params": { "find": "e", "replace": "a" } }]),
    ] {
        let refused = raw_call(
            &handler,
            "docx_edit",
            json!({ "path": "signed.docx", "ops": ops }),
        )
        .await;
        let error = &refused["result"]["structuredContent"]["error"];
        assert!(
            error["message"].as_str().unwrap().contains("signed"),
            "{refused}"
        );
    }
    assert_eq!(fs::read(dir.path().join("signed.docx")).unwrap(), signed);
    let stripped = json!({ "path": "signed.docx", "output_path": "stripped.docx", "strip_signatures": true, "ops": [text, protect("comments")] });
    let stripped = raw_call(&handler, "docx_edit", stripped).await;
    assert_eq!(
        stripped["result"]["structuredContent"]["signature_stripped"], true,
        "{stripped}"
    );

    // An op after protection_set neither gets past the new protection nor takes it off.
    let kind = |doc: &Path| json!(ops::outline(doc).unwrap())["protection"]["kind"].clone();
    let after = json!({ "path": "contract.docx", "ops": [protect("read_only"), text] });
    let refused = raw_call(&handler, "docx_edit", after).await;
    assert_eq!(
        refused["result"]["structuredContent"]["error"]["op_index"], 1,
        "{refused}"
    );
    assert!(kind(&doc).is_null());
    let first = json!({ "path": "contract.docx", "ops": [text, protect("read_only")] });
    assert!(!tool_failed(&raw_call(&handler, "docx_edit", first).await));
    assert_eq!(kind(&doc), "read_only");
    for ops in [
        json!([text]),
        json!([protect("forms")]),
        json!([{ "op": "fields_update" }]),
    ] {
        let refused = raw_call(
            &handler,
            "docx_edit",
            json!({ "path": "contract.docx", "ops": ops }),
        )
        .await;
        let error = &refused["result"]["structuredContent"]["error"];
        assert!(
            error["message"].as_str().unwrap().contains("protect"),
            "{refused}"
        );
    }
    let forced = json!({ "path": "contract.docx", "force_unprotect": true, "ops": [text, protect("forms")] });
    assert!(!tool_failed(&raw_call(&handler, "docx_edit", forced).await));
    assert_eq!(kind(&doc), "forms");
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

fn set_body(path: &str, target: &str, output: Option<&str>) -> Value {
    let mut body = json!({ "path": path, "target": target, "text": "변경된 문단" });
    if let Some(output) = output {
        body["output_path"] = json!(output);
    }
    body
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

    for route in [
        "outline",
        "stats",
        "get",
        "revisions",
        "comments",
        "notes",
        "styles",
        "fields",
    ] {
        let uri = format!("/api/{route}?path=..%2Fcontract.docx");
        let (status, body) = send(&app, request("GET", &uri, t, None)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route}: {body}");

        let uri = format!("/api/{route}?path=missing.docx");
        let (status, body) = send(&app, request("GET", &uri, t, None)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{route}: {body}");
    }

    let fill = fill_body("contract.docx", "out.docx");
    let sanitize = json!({ "path": "contract.docx", "output_path": "out.docx" });
    for (route, body) in [("/api/fill", fill), ("/api/sanitize", sanitize)] {
        let (status, body) = send(&app, request("POST", route, t, Some(body))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route}");
        assert!(body.to_string().contains("--read-only"), "{body}");
    }
    assert!(!dir.path().join("out.docx").exists());
    let styles = request("GET", "/api/styles?path=contract.docx", t, None);
    assert_eq!(send(&app, styles).await.0, StatusCode::OK);

    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
    let (status, body) = send(&app, request("POST", "/mcp", t, Some(list.clone()))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(tool_names(&body), ["docx_help", "docx_get", "docx_inspect"]);

    let (writable, token) = hardened(dir.path(), false);
    let t = Some(token.as_str());
    let (_, body) = send(&writable, request("POST", "/mcp", t, Some(list))).await;
    assert_eq!(tool_names(&body).len(), 6);

    for fill in [
        fill_body("../contract.docx", "out.docx"),
        fill_body("contract.docx", "../out.docx"),
    ] {
        for route in ["/api/fill", "/api/sanitize"] {
            let post = request("POST", route, t, Some(fill.clone()));
            let (status, body) = send(&writable, post).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{route}: {body}");
        }
    }
    let from = json!({ "output_path": "new.docx", "from_template": "../contract.docx" });
    let (status, body) = send(&writable, request("POST", "/api/new", t, Some(from))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(!dir.path().join("new.docx").exists());
    let malformed =
        json!({ "path": "contract.docx", "output_path": "out.docx", "vars": { "회사명": 3 } });
    let (status, _) = send(&writable, request("POST", "/api/fill", t, Some(malformed))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(&writable, request("GET", "/api/query", t, None)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn http_new_and_set_enforce_read_only_root_missing_files_and_bad_input() {
    let (dir, doc) = fixture(CONTRACT);
    let (app, token) = hardened(dir.path(), true);
    let t = Some(token.as_str());
    let new = json!({ "output_path": "new.docx" });
    let set = set_body("contract.docx", "/body/p[1]", None);
    for (route, body) in [("/api/new", new), ("/api/set", set)] {
        let (status, reply) = send(&app, request("POST", route, t, Some(body))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route}: {reply}");
        assert!(reply.to_string().contains("--read-only"), "{reply}");
    }

    let (app, token) = hardened(dir.path(), false);
    let t = Some(token.as_str());
    let post = |route: &'static str, body: Value| send_owned(app.clone(), route, t, body);

    let (status, _) = post("/api/new", json!({ "output_path": "../new.docx" })).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    for escaped in [
        set_body("../contract.docx", "/body/p[1]", None),
        set_body("contract.docx", "/body/p[1]", Some("../out.docx")),
    ] {
        let (status, reply) = post("/api/set", escaped).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    }
    let (status, _) = post("/api/set", set_body("missing.docx", "/body/p[1]", None)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = post("/api/new", json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = post("/api/new", json!({ "output_path": "contract.docx" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "existing file is kept");
    let (status, _) = post("/api/set", json!({ "path": "contract.docx" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let mut bad_size = set_body("contract.docx", "/body/p[1]", None);
    bad_size["size_pt"] = json!("big");
    let (status, _) = post("/api/set", bad_size).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    for target in ["/body/tbl[1]", "nope"] {
        let (status, reply) = post("/api/set", set_body("contract.docx", target, None)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{target}: {reply}");
    }

    assert!(!dir.path().join("new.docx").exists());
    assert_eq!(fs::read(&doc).unwrap(), fs::read(CONTRACT).unwrap());
}

#[tokio::test]
async fn http_table_and_image_enforce_read_only_root_missing_files_and_bad_input() {
    let (dir, doc) = fixture(CONTRACT);
    write_png(dir.path(), "logo.png");
    let table =
        |path: &str| json!({ "path": path, "action": "insert_table", "rows": 2, "cols": 2 });
    let image = |path: &str, image: &str| json!({ "path": path, "image_path": image });
    let with = |mut body: Value, key: &str, value: Value| {
        body[key] = value;
        body
    };

    let (app, token) = hardened(dir.path(), true);
    let t = Some(token.as_str());
    for (route, body) in [
        ("/api/table", table("contract.docx")),
        ("/api/image", image("contract.docx", "logo.png")),
    ] {
        let (status, reply) = send(&app, request("POST", route, t, Some(body))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route}: {reply}");
        assert!(reply.to_string().contains("--read-only"), "{reply}");
    }

    let (app, token) = hardened(dir.path(), false);
    let t = Some(token.as_str());
    let out = || json!("../out.docx");
    let cases = [
        // outside --root
        (
            "/api/table",
            table("../contract.docx"),
            StatusCode::FORBIDDEN,
        ),
        (
            "/api/table",
            with(table("contract.docx"), "output_path", out()),
            StatusCode::FORBIDDEN,
        ),
        (
            "/api/image",
            image("../contract.docx", "logo.png"),
            StatusCode::FORBIDDEN,
        ),
        (
            "/api/image",
            image("contract.docx", "../logo.png"),
            StatusCode::FORBIDDEN,
        ),
        (
            "/api/image",
            with(image("contract.docx", "logo.png"), "output_path", out()),
            StatusCode::FORBIDDEN,
        ),
        // missing files
        ("/api/table", table("none.docx"), StatusCode::NOT_FOUND),
        (
            "/api/image",
            image("none.docx", "logo.png"),
            StatusCode::NOT_FOUND,
        ),
        (
            "/api/image",
            image("contract.docx", "none.png"),
            StatusCode::NOT_FOUND,
        ),
        // bad arguments
        (
            "/api/table",
            json!({ "path": "contract.docx" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/table",
            json!({ "path": "contract.docx", "action": "merge_cells" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/table",
            json!({ "path": "contract.docx", "action": "insert_table", "rows": 0, "cols": 2 }),
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/table",
            json!({ "path": "contract.docx", "action": "insert_table", "rows": 2 }),
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/table",
            with(table("contract.docx"), "after", json!("nope")),
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/table",
            json!({ "path": "contract.docx", "action": "add_row" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/table",
            json!({ "path": "contract.docx", "action": "add_row", "target": "/body/p[1]" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/table",
            json!({ "path": "contract.docx", "action": "delete_row", "target": "/body/tbl[1]" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/table",
            json!({ "path": "contract.docx", "action": "delete_col", "target": "/body/tbl[1]", "at": 0 }),
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/image",
            json!({ "path": "contract.docx" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/image",
            with(image("contract.docx", "logo.png"), "width_mm", json!(0)),
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/image",
            with(
                image("contract.docx", "logo.png"),
                "width_mm",
                json!("wide"),
            ),
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/image",
            with(image("contract.docx", "logo.png"), "after", json!("nope")),
            StatusCode::BAD_REQUEST,
        ),
    ];
    for (route, body, expected) in cases {
        let (status, reply) = send(&app, request("POST", route, t, Some(body.clone()))).await;
        assert_eq!(status, expected, "{route} {body}: {reply}");
    }
    let broken = Request::builder()
        .method("POST")
        .uri("/api/table")
        .header(header::HOST, "127.0.0.1:8788")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{ not json"))
        .unwrap();
    assert_eq!(send(&app, broken).await.0, StatusCode::BAD_REQUEST);

    assert!(!dir.path().parent().unwrap().join("out.docx").exists());
    assert_eq!(fs::read(&doc).unwrap(), fs::read(CONTRACT).unwrap());
}

async fn send_owned(
    app: Router,
    route: &str,
    token: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    send(&app, request("POST", route, token, Some(body))).await
}

// ---------------------------------------------------------------- v0.2.1: --ko, stats, set formatting

#[test]
fn cli_parses_ko_stats_and_set_formatting_flags() {
    assert!(!parse(&["c.docx"]).unwrap().ko);
    assert!(parse(&["--ko"]).unwrap().ko);
    assert!(parse(&["c.docx", "--ko"]).unwrap().ko);
    assert!(matches!(
        parse(&["open", "c.docx", "--ko"]).unwrap().command,
        Some(Command::Open { ko: true, .. })
    ));
    assert!(matches!(
        parse(&["new", "--ko"]).unwrap().command,
        Some(Command::New(args)) if args.ko
    ));
    assert!(matches!(
        parse(&["new", "c.docx"]).unwrap().command,
        Some(Command::New(args)) if !args.ko
    ));

    let stats = parse(&["stats", "c.docx", "--json"]).unwrap();
    assert!(stats.wants_json());
    assert!(matches!(
        stats.command,
        Some(Command::Stats { json: true, .. })
    ));

    let set = parse(&[
        "set",
        "c.docx",
        "/body/p[1]",
        "--text",
        "hi",
        "--highlight",
        "yellow",
        "--vert-align",
        "superscript",
        "--space-before-pt",
        "6",
        "--space-after-pt",
        "12.5",
        "--line-spacing",
        "1.5",
        "--indent-left-pt",
        "-18",
        "--track-changes",
    ])
    .unwrap();
    match set.command {
        Some(Command::Set(args)) => {
            assert_eq!(args.highlight.as_deref(), Some("yellow"));
            assert_eq!(args.vert_align, Some(VertAlign::Superscript));
            assert_eq!(
                (args.space_before_pt, args.space_after_pt),
                (Some(6.0), Some(12.5))
            );
            assert_eq!(
                (args.line_spacing, args.indent_left_pt),
                (Some(1.5), Some(-18.0))
            );
            assert!(args.track_changes);
        }
        other => panic!("unexpected {other:?}"),
    }
    let plain = parse(&["set", "c.docx", "/body/p[1]", "--text", "hi"]).unwrap();
    match plain.command {
        Some(Command::Set(args)) => {
            assert!(
                args.highlight.is_none()
                    && args.vert_align.is_none()
                    && args.line_spacing.is_none()
                    && !args.track_changes
            );
        }
        other => panic!("unexpected {other:?}"),
    }
    let bad = ["set", "c.docx", "/body/p[1]", "--text", "x", "--vert-align"];
    assert!(parse(&[&bad[..], &["sideways"]].concat()).is_err());
    assert!(parse(&[&bad[..], &["subscript"]].concat()).is_ok());
}

#[tokio::test]
async fn stats_agree_across_ops_cli_mcp_and_http() {
    let (dir, doc) = fixture(CONTRACT);
    let doc_s = doc.to_str().unwrap();
    let stats = ops::stats(&doc).unwrap();
    assert_eq!(stats, ops::open(&doc).unwrap().stats());
    assert!(stats.paragraphs > 0 && stats.words > 0 && stats.hangul_chars > 0 && stats.tables > 0);
    assert!(stats.chars_with_spaces > stats.chars_without_spaces);
    let expected = serde_json::to_value(stats).unwrap();

    let json = docx(&["stats", doc_s, "--json"]);
    assert!(json.status.success());
    assert_eq!(stdout_json(&json), expected);
    let text = docx(&["stats", doc_s]);
    let text = String::from_utf8_lossy(&text.stdout);
    for count in [
        format!("paragraphs {}", stats.paragraphs),
        format!("words {}", stats.words),
        format!("characters {}", stats.chars_with_spaces),
        format!("({} without spaces)", stats.chars_without_spaces),
        format!("Hangul {}", stats.hangul_chars),
        format!("tables {}", stats.tables),
    ] {
        assert!(text.contains(&count), "{count}: {text}");
    }
    let missing = docx(&["stats", "missing.docx", "--json"]);
    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(stdout_json(&missing)["ok"], false);

    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let args = json!({ "path": "contract.docx" });
    let reply = mcp_call(&handler, true, "inspect/stats", args).await;
    assert_eq!(reply["result"]["structuredContent"], expected, "{reply}");
    let outside = json!({ "path": "../contract.docx" });
    assert!(tool_failed(
        &mcp_call(&handler, true, "inspect/stats", outside).await
    ));

    let (app, token) = hardened(dir.path(), true);
    let t = Some(token.as_str());
    for (path, status) in [
        ("contract.docx", StatusCode::OK),
        ("..%2Fcontract.docx", StatusCode::FORBIDDEN),
        ("missing.docx", StatusCode::NOT_FOUND),
    ] {
        let uri = format!("/api/stats?path={path}");
        let (got, body) = send(&app, request("GET", &uri, t, None)).await;
        assert_eq!(got, status, "{path}: {body}");
        if status == StatusCode::OK {
            assert_eq!(body, expected);
        }
    }
}

/// The formatting fields every interface sends with a `set`.
fn formatting() -> Value {
    json!({
        "highlight": "yellow",
        "vert_align": "superscript",
        "space_before_pt": 6,
        "space_after_pt": 12.5,
        "line_spacing": 1.5,
        "indent_left_pt": 18,
        "track_changes": true
    })
}

fn with_formatting(mut body: Value, extra: Value) -> Value {
    let fields = body.as_object_mut().unwrap();
    fields.extend(extra.as_object().unwrap().clone());
    body
}

#[tokio::test]
async fn cli_mcp_and_http_set_formatting_and_reject_out_of_range_values_without_writing() {
    let (dir, doc) = fixture(CONTRACT);
    let doc_s = doc.to_str().unwrap();
    let cli_out = dir.path().join("cli-fmt.docx");
    let set = docx(&[
        "set",
        doc_s,
        "/body/p[1]",
        "--text",
        "서식 문단",
        "--highlight",
        "yellow",
        "--vert-align",
        "superscript",
        "--space-before-pt",
        "6",
        "--space-after-pt",
        "12.5",
        "--line-spacing",
        "1.5",
        "--indent-left-pt",
        "18",
        "--track-changes",
        "-o",
        cli_out.to_str().unwrap(),
        "--json",
    ]);
    let result = stdout_json(&set);
    assert!(set.status.success(), "{result}");
    assert_eq!(result["applied"], 1);
    let p1 = serde_json::to_value(ops::get(&cli_out, Some("/body/p[1]")).unwrap()).unwrap();
    assert_eq!(p1["text"], "서식 문단", "{p1}");

    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let base = set_body("contract.docx", "/body/p[1]", Some("mcp-fmt.docx"));
    let args = with_formatting(base.clone(), formatting());
    let set = mcp_call(&handler, false, "edit/set_paragraph", args).await;
    assert!(!tool_failed(&set), "{set}");
    assert_eq!(set["result"]["structuredContent"]["applied"], 1, "{set}");

    let (app, token) = hardened(dir.path(), false);
    let t = Some(token.as_str());
    let base_http = set_body("contract.docx", "/body/p[1]", Some("http-fmt.docx"));
    let body = with_formatting(base_http, formatting());
    let (status, body) = send(&app, request("POST", "/api/set", t, Some(body))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["applied"], 1);

    for (flag, field, value) in [
        ("--space-before-pt", "space_before_pt", -1.0),
        ("--space-before-pt", "space_before_pt", 1584.5),
        ("--space-after-pt", "space_after_pt", 1585.0),
        ("--line-spacing", "line_spacing", 0.4),
        ("--line-spacing", "line_spacing", 10.5),
        ("--indent-left-pt", "indent_left_pt", -720.5),
        ("--indent-left-pt", "indent_left_pt", 721.0),
    ] {
        let text = value.to_string();
        let cli = docx(&[
            "set",
            doc_s,
            "/body/p[1]",
            "--text",
            "x",
            &format!("{flag}={text}"),
            "--json",
        ]);
        assert_eq!(cli.status.code(), Some(1), "{flag} {text}");
        assert_eq!(stdout_json(&cli)["ok"], false);

        let bad = json!({ field: value });
        let out = set_body("contract.docx", "/body/p[1]", Some("bad.docx"));
        let args = with_formatting(out, bad);
        let reply = mcp_call(&handler, false, "edit/set_paragraph", args.clone()).await;
        assert!(tool_failed(&reply), "{field} {value}: {reply}");
        let (status, body) = send(&app, request("POST", "/api/set", t, Some(args))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field} {value}: {body}");
    }
    let bad_align = with_formatting(base, json!({ "vert_align": "sideways" }));
    let reply = mcp_call(&handler, false, "edit/set_paragraph", bad_align).await;
    assert!(tool_failed(&reply), "{reply}");
    assert!(!dir.path().join("bad.docx").exists());
    assert_eq!(fs::read(&doc).unwrap(), fs::read(CONTRACT).unwrap());
}

// ---------------------------------------------------------------- new + set (engine: W2A-1)

fn set_params(target: &str, text: &str) -> ops::SetParagraphParams {
    ops::SetParagraphParams {
        target: target.to_string(),
        text: Some(text.to_string()),
        ..ops::SetParagraphParams::default()
    }
}

#[test]
fn set_paragraph_rejects_bad_targets_and_sizes_without_writing() {
    let (_dir, doc) = fixture(CONTRACT);
    for target in ["/body", "/body/tbl[1]", "/body/tbl[1]/tr[1]/tc[2]", "nope"] {
        assert!(
            ops::set_paragraph(&doc, None, set_params(target, "x")).is_err(),
            "{target}"
        );
    }
    for size_pt in [0.0, 1600.5, f32::NAN] {
        let params = ops::SetParagraphParams {
            size_pt: Some(size_pt),
            ..set_params("/body/p[1]", "x")
        };
        let err = ops::set_paragraph(&doc, None, params).unwrap_err();
        assert!(err.to_string().contains("font size"), "{err}");
    }
    assert_eq!(fs::read(&doc).unwrap(), fs::read(CONTRACT).unwrap());
    assert!(!ops::default_author().is_empty());
}

#[test]
fn blank_document_is_created_then_saved_twice() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("new.docx");
    assert!(ops::create_new(&out).unwrap().output.ends_with("new.docx"));
    let blank = fs::read(&out).unwrap();
    assert!(ops::create_new(&out).is_err(), "existing file is kept");
    assert_eq!(fs::read(&out).unwrap(), blank);
    assert!(!ops::outline(&out).unwrap().digitally_signed);

    let first = ops::set_paragraph(&out, None, set_params("/body/p[1]", "첫 저장")).unwrap();
    assert_eq!(first.outcome.applied, 1);
    assert_eq!(first.outcome.tracked_revisions_added, 0);
    let p1 = ops::get(&out, Some("/body/p[1]")).unwrap();
    assert_eq!(ops::content_lines(&p1), ["첫 저장"]);

    let styled = ops::SetParagraphParams {
        font: Some("Batang".to_string()),
        size_pt: Some(14.0),
        color: Some("1F4E79".to_string()),
        bold: true,
        ..set_params("/body/p[1]", "두 번째 저장")
    };
    ops::set_paragraph(&out, None, styled).unwrap();
    let p1 = ops::get(&out, Some("/body/p[1]")).unwrap();
    assert_eq!(ops::content_lines(&p1), ["두 번째 저장"]);
    let json = serde_json::to_string(&p1).unwrap();
    for expected in [
        "\"font\":\"Batang\"",
        "\"font_size_half_pt\":28",
        "\"color\":\"1F4E79\"",
        "\"bold\":true",
    ] {
        assert!(json.contains(expected), "{expected}: {json}");
    }
}

#[test]
fn contract_kr_set_paragraph_tracks_revised_paragraphs_and_failed_saves_change_nothing() {
    let (dir, doc) = fixture(CONTRACT);
    let original = fs::read(CONTRACT).unwrap();

    // A missing target fails the whole save: neither the source nor the output is written.
    let copy = dir.path().join("copy.docx");
    assert!(ops::set_paragraph(&doc, Some(&copy), set_params("/body/p[99]", "x")).is_err());
    assert!(!copy.exists());
    assert!(ops::set_paragraph(&doc, None, set_params("/body/p[99]", "x")).is_err());
    assert_eq!(fs::read(&doc).unwrap(), original);

    // -o leaves the source alone; a plain paragraph gets no tracked change.
    let plain = ops::set_paragraph(&doc, Some(&copy), set_params("/body/p[1]", "새 문단")).unwrap();
    assert!(plain.output.ends_with("copy.docx"));
    assert_eq!(plain.outcome.tracked_revisions_added, 0);
    assert_eq!(fs::read(&doc).unwrap(), original);
    let p1 = ops::get(&copy, Some("/body/p[1]")).unwrap();
    assert_eq!(ops::content_lines(&p1), ["새 문단"]);
    assert_eq!(ops::outline(&copy).unwrap().revision_count, 3);

    // /body/p[2] already has tracked changes, so the edit is tracked under the given author.
    let tracked = ops::SetParagraphParams {
        author: Some("Alice".to_string()),
        ..set_params("/body/p[2]", "지급 기한은 45일 이내입니다.")
    };
    let tracked = ops::set_paragraph(&doc, None, tracked).unwrap();
    assert!(tracked.outcome.tracked_revisions_added > 0);
    let revisions = ops::revisions(&doc).unwrap();
    assert!(revisions.len() > 3);
    assert!(revisions
        .iter()
        .any(|r| r.author.as_deref() == Some("Alice")));
    assert_eq!(ops::comments(&doc).unwrap()[0].id, "30");

    // A signed document is refused untouched unless signatures are stripped.
    let (_signed_dir, signed) = fixture(SIGNED);
    assert!(ops::set_paragraph(&signed, None, set_params("/body/p[1]", "x")).is_err());
    assert_eq!(fs::read(&signed).unwrap(), fs::read(SIGNED).unwrap());
    let strip = ops::SetParagraphParams {
        strip_signatures: true,
        ..set_params("/body/p[1]", "x")
    };
    assert!(
        ops::set_paragraph(&signed, None, strip)
            .unwrap()
            .outcome
            .signature_stripped
    );
    assert!(!ops::outline(&signed).unwrap().digitally_signed);
}

#[tokio::test]
async fn cli_mcp_and_http_create_and_set_documents() {
    let (dir, _doc) = fixture(CONTRACT);

    let cli_new = dir.path().join("cli.docx");
    let cli_new_s = cli_new.to_str().unwrap();
    let created = docx(&["new", cli_new_s, "--no-open", "--json"]);
    let result = stdout_json(&created);
    assert!(created.status.success(), "{result}");
    assert!(result["output"].as_str().unwrap().ends_with("cli.docx"));
    let set = docx(&[
        "set",
        cli_new_s,
        "/body/p[1]",
        "--text",
        "hi",
        "--font",
        "Batang",
        "--size",
        "14",
        "--bold",
        "--json",
    ]);
    let result = stdout_json(&set);
    assert!(set.status.success(), "{result}");
    assert_eq!(result["applied"], 1);
    let p1 = docx(&["get", cli_new_s, "/body/p[1]"]);
    assert_eq!(String::from_utf8_lossy(&p1.stdout).trim(), "hi");
    let missing = docx(&["set", cli_new_s, "/body/p[9]", "--text", "x", "--json"]);
    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(stdout_json(&missing)["ok"], false);

    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let new = mcp_call(&handler, false, "new", json!({ "output_path": "mcp.docx" })).await;
    assert!(!tool_failed(&new), "{new}");
    let set = mcp_call(
        &handler,
        false,
        "edit/set_paragraph",
        json!({
            "path": "contract.docx",
            "target": "/body/p[1]",
            "text": "MCP 문단",
            "output_path": "mcp-set.docx",
            "size_pt": 14,
            "bold": true
        }),
    )
    .await;
    assert!(!tool_failed(&set), "{set}");
    assert_eq!(set["result"]["structuredContent"]["applied"], 1, "{set}");
    let p1 = mcp_call(
        &handler,
        false,
        "get",
        json!({ "path": "mcp-set.docx", "target": "/body/p[1]" }),
    )
    .await;
    assert_eq!(
        p1["result"]["structuredContent"]["text"], "MCP 문단",
        "{p1}"
    );

    let (app, token) = hardened(dir.path(), false);
    let t = Some(token.as_str());
    let new = json!({ "output_path": "http.docx" });
    let (status, body) = send(&app, request("POST", "/api/new", t, Some(new))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let output = body["output"].as_str().unwrap();
    assert!(
        output.ends_with("http.docx") && !output.starts_with(r"\\?\"),
        "{output}"
    );
    let set = set_body("contract.docx", "/body/p[1]", Some("http-set.docx"));
    let (status, body) = send(&app, request("POST", "/api/set", t, Some(set))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["applied"], 1);
    let uri = "/api/get?path=http-set.docx&target=%2Fbody%2Fp%5B1%5D";
    let (_, body) = send(&app, request("GET", uri, t, None)).await;
    assert_eq!(body["text"], "변경된 문단", "{body}");
    let missing = set_body("contract.docx", "/body/p[99]", Some("http-miss.docx"));
    let (status, _) = send(&app, request("POST", "/api/set", t, Some(missing))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!dir.path().join("http-miss.docx").exists());
    assert_eq!(
        fs::read(dir.path().join("contract.docx")).unwrap(),
        fs::read(CONTRACT).unwrap()
    );
}

/// Needs the engine's Milestone 2B table / image handlers (`bitefoundry-docx`).
#[tokio::test]
async fn cli_mcp_and_http_edit_tables_and_insert_images() {
    let dir = tempfile::tempdir().unwrap();
    let png = write_png(dir.path(), "logo.png");
    let png_s = png.to_str().unwrap();

    // CLI
    let doc = dir.path().join("cli.docx");
    let doc_s = doc.to_str().unwrap();
    assert!(docx(&["new", doc_s, "--no-open"]).status.success());
    let ok = |args: &[&str]| {
        let out = docx(args);
        let result = stdout_json(&out);
        assert!(out.status.success(), "{args:?}: {result}");
        assert_eq!(result["applied"], 1, "{args:?}: {result}");
        result
    };
    let table = |rest: &[&str]| ok(&[&["table", doc_s], rest, &["--json"]].concat());
    let inserted = table(&["insert", "--rows", "2", "--cols", "3"]);
    assert_eq!(inserted["created_paths"][0], "/body/tbl[1]", "{inserted}");
    assert_eq!(table_shape(&doc, "/body/tbl[1]"), [3, 3]);
    table(&["/body/tbl[1]", "add-row", "--cells", r#"["A","B","C"]"#]);
    assert_eq!(table_shape(&doc, "/body/tbl[1]"), [3, 3, 3]);
    let lines = ops::content_lines(&ops::get(&doc, Some("/body/tbl[1]")).unwrap());
    assert_eq!(lines[2], "A | B | C");
    table(&["/body/tbl[1]", "del-row", "1"]);
    assert_eq!(table_shape(&doc, "/body/tbl[1]"), [3, 3]);
    table(&["/body/tbl[1]", "add-col"]);
    assert_eq!(table_shape(&doc, "/body/tbl[1]"), [4, 4]);
    table(&["/body/tbl[1]", "del-col", "1"]);
    assert_eq!(table_shape(&doc, "/body/tbl[1]"), [3, 3]);
    let lines = ops::content_lines(&ops::get(&doc, Some("/body/tbl[1]")).unwrap());
    assert_eq!(lines[1], "B | C | ");

    let copy = dir.path().join("cli-copy.docx");
    let text = docx(&[
        "table",
        doc_s,
        "insert",
        "--rows",
        "1",
        "--cols",
        "1",
        "-o",
        copy.to_str().unwrap(),
    ]);
    let line = String::from_utf8_lossy(&text.stdout).into_owned();
    assert!(text.status.success(), "{line}");
    assert!(
        line.starts_with("Updated ")
            && line.contains("cli-copy.docx")
            && line.contains("/body/tbl["),
        "{line}"
    );
    assert_eq!(ops::outline(&copy).unwrap().table_count, 2);
    assert_eq!(ops::outline(&doc).unwrap().table_count, 1);

    ok(&[
        "image",
        doc_s,
        "insert",
        png_s,
        "--width-mm",
        "80",
        "--json",
    ]);
    let missing = docx(&["table", doc_s, "/body/tbl[9]", "add-row", "--json"]);
    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(stdout_json(&missing)["ok"], false);

    // MCP
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let new = json!({ "output_path": "mcp.docx" });
    assert!(!tool_failed(&mcp_call(&handler, false, "new", new).await));
    let mcp_doc = dir.path().join("mcp.docx");
    for (tool, args) in [
        (
            "edit/table",
            json!({ "path": "mcp.docx", "action": "insert_table", "rows": 2, "cols": 2 }),
        ),
        (
            "edit/table",
            json!({ "path": "mcp.docx", "action": "add_row", "target": "/body/tbl[1]", "cells": ["가", "나"] }),
        ),
        (
            "edit/table",
            json!({ "path": "mcp.docx", "action": "add_col", "target": "/body/tbl[1]" }),
        ),
        (
            "edit/table",
            json!({ "path": "mcp.docx", "action": "delete_row", "target": "/body/tbl[1]", "at": 1 }),
        ),
        (
            "edit/table",
            json!({ "path": "mcp.docx", "action": "delete_col", "target": "/body/tbl[1]", "at": 3 }),
        ),
        (
            "edit/image",
            json!({ "path": "mcp.docx", "image_path": "logo.png", "width_mm": 80, "output_path": "mcp-image.docx" }),
        ),
    ] {
        let reply = mcp_call(&handler, false, tool, args.clone()).await;
        assert!(!tool_failed(&reply), "{tool} {args}: {reply}");
        assert_eq!(
            reply["result"]["structuredContent"]["applied"], 1,
            "{reply}"
        );
    }
    assert_eq!(table_shape(&mcp_doc, "/body/tbl[1]"), [2, 2]);
    let lines = ops::content_lines(&ops::get(&mcp_doc, Some("/body/tbl[1]")).unwrap());
    assert_eq!(lines[1], "가 | 나");
    assert!(dir.path().join("mcp-image.docx").is_file());

    // HTTP
    let (app, token) = hardened(dir.path(), false);
    let t = Some(token.as_str());
    let new = json!({ "output_path": "http.docx" });
    let (status, _) = send(&app, request("POST", "/api/new", t, Some(new))).await;
    assert_eq!(status, StatusCode::OK);
    let http_doc = dir.path().join("http.docx");
    for (route, body) in [
        (
            "/api/table",
            json!({ "path": "http.docx", "action": "insert_table", "rows": 2, "cols": 2 }),
        ),
        (
            "/api/table",
            json!({ "path": "http.docx", "action": "add_row", "target": "/body/tbl[1]", "cells": ["A", "B"] }),
        ),
        (
            "/api/table",
            json!({ "path": "http.docx", "action": "add_col", "target": "/body/tbl[1]" }),
        ),
        (
            "/api/image",
            json!({ "path": "http.docx", "image_path": "logo.png", "width_mm": 80, "output_path": "http-image.docx" }),
        ),
    ] {
        let (status, reply) = send(&app, request("POST", route, t, Some(body.clone()))).await;
        assert_eq!(status, StatusCode::OK, "{route} {body}: {reply}");
        assert_eq!(reply["applied"], 1, "{reply}");
        let output = reply["output"].as_str().unwrap();
        assert!(!output.starts_with(r"\\?\"), "{output}");
    }
    assert_eq!(table_shape(&http_doc, "/body/tbl[1]"), [3, 3, 3]);
    assert!(dir.path().join("http-image.docx").is_file());

    let before = fs::read(&http_doc).unwrap();
    let missing = json!({ "path": "http.docx", "action": "add_row", "target": "/body/tbl[9]", "output_path": "http-miss.docx" });
    let (status, reply) = send(&app, request("POST", "/api/table", t, Some(missing))).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
    let text = dir.path().join("notes.txt");
    fs::write(&text, "not an image").unwrap();
    let not_image = json!({ "path": "http.docx", "image_path": "notes.txt" });
    let (status, reply) = send(&app, request("POST", "/api/image", t, Some(not_image))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    assert!(!dir.path().join("http-miss.docx").exists());
    assert_eq!(fs::read(&http_doc).unwrap(), before);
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
    let (dir, doc) = fixture(CONTRACT);
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());

    let outline = mcp_call(
        &handler,
        false,
        "inspect/outline",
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
        "inspect/list_revisions",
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
        "inspect/list_comments",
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
        "edit/fill",
        fill_body("contract.docx", "out.docx"),
    )
    .await;
    assert!(!tool_failed(&fill), "{fill}");
    let p1 = mcp_call(
        &handler,
        false,
        "get",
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
        "edit/fill",
        fill_body("contract.docx", "contract.docx"),
    )
    .await;
    // Over MCP a fill is an edit like any other, which can be made in place.
    assert!(!tool_failed(&same), "{same}");
    assert_eq!(
        serde_json::to_value(ops::get(&doc, None).unwrap()).unwrap(),
        serde_json::to_value(ops::get(&dir.path().join("out.docx"), None).unwrap()).unwrap()
    );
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
fn tui_f6_requests_the_canvas_only_when_the_terminal_supports_it() {
    let (_dir, doc) = fixture(CONTRACT);
    let styles = || SemanticStyles::new(editorial_dark());
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();

    let opened = || ops::open(&doc).unwrap();
    let mut app = App::from_doc("contract.docx".to_string(), opened(), styles(), true, true);
    terminal.draw(|f| app.draw(f)).unwrap();
    let text = screen(&terminal);
    assert!(text.contains("[modified]"), "{text}");
    assert!(text.contains("F6canvas"), "{text}");

    // Unsaved canvas edits: the first `q` asks, any other key cancels, `q` twice quits.
    app.handle_key(key(KeyCode::Char('q')));
    assert!(!app.quit);
    terminal.draw(|f| app.draw(f)).unwrap();
    assert!(screen(&terminal).contains("Unsavededits"));
    app.handle_key(key(KeyCode::Char('j')));
    app.handle_key(key(KeyCode::Char('q')));
    assert!(!app.quit);
    app.handle_key(key(KeyCode::Char('q')));
    assert!(app.quit);

    let mut app = App::from_doc("contract.docx".to_string(), opened(), styles(), true, false);
    assert!(!app.switch_to_canvas);
    app.handle_key(key(KeyCode::F(6)));
    assert!(app.switch_to_canvas && !app.quit);

    // SSH / non-pixel fallback: F6 does nothing and is not advertised.
    let mut app = App::from_doc(
        "contract.docx".to_string(),
        opened(),
        styles(),
        false,
        false,
    );
    app.handle_key(key(KeyCode::F(6)));
    assert!(!app.switch_to_canvas && !app.quit);
    terminal.draw(|f| app.draw(f)).unwrap();
    let text = screen(&terminal);
    assert!(
        !text.contains("F6canvas") && !text.contains("[modified]"),
        "{text}"
    );
    app.handle_key(key(KeyCode::Char('q')));
    assert!(app.quit);
}

// ---------------------------------------------------------------- render pages / PDF markup

#[tokio::test]
async fn render_and_pdf_markup_are_the_same_on_cli_mcp_and_http() {
    // ASCII document so `docx_export_pdf` succeeds on CI hosts without CJK fonts.
    let dir = tempfile::tempdir().unwrap();
    let doc = dir.path().join("contract.docx");
    ops::create_new(&doc).unwrap();
    let seed = docx(&[
        "set",
        doc.to_str().unwrap(),
        "/body/p[1]",
        "--text",
        "Supply Agreement: payment is due in sixty days.",
    ]);
    assert!(
        seed.status.success(),
        "{}",
        String::from_utf8_lossy(&seed.stderr)
    );
    let png = |name: &str| dir.path().join(name).join("page-001.png");

    // CLI: --markup defaults to none on both commands and takes only the four names.
    match parse(&["render", "a.docx", "--out-dir", "pages", "--pages", "1,3-5"])
        .unwrap()
        .command
    {
        Some(Command::Render(args)) => {
            assert_eq!(args.pages.as_deref(), Some("1,3-5"));
            assert_eq!((args.markup.as_str(), args.json), ("none", false));
        }
        other => panic!("{other:?}"),
    }
    match parse(&["export", "a.docx", "-o", "a.pdf"]).unwrap().command {
        Some(Command::Export(args)) => assert_eq!(args.markup, "none"),
        other => panic!("{other:?}"),
    }
    assert!(parse(&["render", "a.docx"]).is_err());
    assert!(parse(&["export", "a.docx", "-o", "a.pdf", "--markup", "red"]).is_err());
    let out = docx(&[
        "render",
        doc.to_str().unwrap(),
        "--out-dir",
        dir.path().join("cli").to_str().unwrap(),
        "--pages",
        "1",
        "--json",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let cli: Value = serde_json::from_slice(&out.stdout).unwrap();
    let cli_png = fs::read(png("cli")).unwrap();
    assert_eq!(cli["pages"][0]["bytes_written"], cli_png.len());

    // MCP: the same page, inside --root only, and not at all under --read-only.
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let render =
        |out_dir: &str| json!({ "path": "contract.docx", "out_dir": out_dir, "pages": "1" });
    let reply = mcp_call(&handler, false, "export/png", render("mcp")).await;
    let result = &reply["result"]["structuredContent"];
    assert_eq!(result["total_pages"], cli["total_pages"], "{reply}");
    assert_eq!(result["pages"][0]["width_px"], cli["pages"][0]["width_px"]);
    assert_eq!(fs::read(png("mcp")).unwrap(), cli_png);
    let blocked = mcp_call(&handler, true, "export/png", render("blocked")).await;
    assert!(tool_failed(&blocked), "{blocked}");
    assert!(!dir.path().join("blocked").exists());
    for args in [
        render("../escaped"),
        json!({ "path": "../contract.docx", "out_dir": "pages" }),
    ] {
        let escaped = mcp_call(&handler, false, "export/png", args).await;
        assert!(escaped.to_string().contains("outside --root"), "{escaped}");
    }
    for args in [
        json!({ "path": "contract.docx", "out_dir": "bad", "pages": "99" }),
        json!({ "path": "contract.docx", "out_dir": "bad", "markup": "red" }),
        json!({ "path": "contract.docx", "out_dir": "bad", "dpi": 300 }),
    ] {
        let refused = mcp_call(&handler, false, "export/png", args).await;
        assert!(tool_failed(&refused), "{refused}");
    }
    assert!(!dir.path().join("bad").exists());
    let pdf = |markup: Value| json!({ "path": "contract.docx", "output_path": "m.pdf", "markup": markup });
    let reply = mcp_call(&handler, false, "export/pdf", pdf(json!("all"))).await;
    assert!(!tool_failed(&reply), "{reply}");
    let refused = mcp_call(&handler, false, "export/pdf", pdf(json!("red"))).await;
    assert!(tool_failed(&refused), "{refused}");

    // HTTP: the same page again; 403 under --read-only and outside --root; 400 for bad input.
    let (app, token) = hardened(dir.path(), true);
    let post = request(
        "POST",
        "/api/render/png",
        Some(token.as_str()),
        Some(render("ro")),
    );
    let (status, body) = send(&app, post).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.to_string().contains("--read-only"), "{body}");
    assert!(!dir.path().join("ro").exists());

    let (app, token) = hardened(dir.path(), false);
    let t = Some(token.as_str());
    let post = |route: &'static str, body: Value| send_owned(app.clone(), route, t, body);
    let (status, body) = post("/api/render/png", render("http")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["pages"][0]["page"], 1);
    assert_eq!(fs::read(png("http")).unwrap(), cli_png);
    let (status, _) = post("/api/render/png", render("../escaped")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let missing = json!({ "path": "missing.docx", "out_dir": "pages" });
    assert_eq!(
        post("/api/render/png", missing).await.0,
        StatusCode::NOT_FOUND
    );
    let mut out_of_range = render("bad");
    out_of_range["pages"] = json!("99");
    let (status, body) = post("/api/render/png", out_of_range).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body.to_string().contains("page 99 is out of range"),
        "{body}"
    );
    let (status, body) = post("/api/export/pdf", pdf(json!("simple"))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        post("/api/export/pdf", pdf(json!("red"))).await.0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn every_http_write_honors_read_only_before_deserializing_params() {
    let dir = tempfile::tempdir().unwrap();
    let (app, token) = hardened(dir.path(), true);
    let routes = [
        "/api/fill",
        "/api/new",
        "/api/set",
        "/api/insert",
        "/api/delete",
        "/api/batch",
        "/api/table",
        "/api/image",
        "/api/compare",
        "/api/revisions/review",
        "/api/comments/edit",
        "/api/notes/edit",
        "/api/page-setup",
        "/api/properties",
        "/api/styles/upsert",
        "/api/styles/defaults",
        "/api/track-revisions",
        "/api/protection",
        "/api/bookmarks/edit",
        "/api/fields/insert",
        "/api/fields/update",
        "/api/charts/update",
        "/api/charts/delete",
        "/api/header-footer",
        "/api/export/pdf",
        "/api/render/png",
        "/api/sanitize",
        "/api/import/md",
        "/api/export/md",
        "/api/export/rtf",
        "/api/merge",
        "/api/toc/update",
        "/api/toc/insert",
        "/api/sdt",
        "/api/sdt/insert",
        "/api/watermark",
        "/api/columns",
        "/api/textbox",
        "/api/equation",
    ];
    assert_eq!(routes.len(), 39);
    for route in routes {
        let (status, body) =
            send(&app, request("POST", route, Some(&token), Some(json!({})))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route}: {body}");
        assert!(body.to_string().contains("--read-only"), "{route}: {body}");
    }
}

#[tokio::test]
async fn auxiliary_files_obey_root_inside_each_ordered_edit_list() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    fs::create_dir(&root).unwrap();
    let file = root.join("in.docx");
    ops::create_new(&file).unwrap();
    let before = fs::read(&file).unwrap();
    let handler = DocxMcp::new(PathScope::new(Some(&root)).unwrap());
    let (app, token) = hardened(&root, false);
    let mut cases = vec![(
        Some("edit/update_chart"),
        "/api/charts/update",
        json!({"target":"/body/p[1]/chart[1]","xlsx_path":"../data.xlsx"}),
    )];
    for op in [
        json!({"op":"insert_image","image_path":"../image.gif"}),
        json!({"op":"insert_inline_image","target":"/body/p[1]","image_path":"../image.gif"}),
        json!({"op":"replace_image","target":"/body/p[1]","image_path":"../image.gif"}),
        json!({"op":"update_chart","target":"/body/p[1]/chart[1]","xlsx_path":"../data.xlsx"}),
    ] {
        let steps = json!([{"op":"insert_paragraph","text":"do not save"},op]);
        cases.push((Some("edit/batch"), "/api/batch", json!({"ops":steps})));
        // `docx_edit` does not take charts in a story at all; the HTTP routes do.
        let story = |tool| (op["op"] != "update_chart").then_some(tool);
        cases.extend([
            (
                story("edit/header_footer"),
                "/api/header-footer",
                json!({"kind":"header","edits":steps}),
            ),
            (
                story("edit/notes_edit"),
                "/api/notes/edit",
                json!({"kind":"footnote","id":1,"action":"edit","edits":steps}),
            ),
        ]);
    }
    for (tool, route, mut body) in cases {
        body["path"] = json!("in.docx");
        body["output_path"] = json!("out.docx");
        if let Some(tool) = tool {
            let reply = mcp_call(&handler, false, tool, body.clone()).await;
            assert!(
                tool_failed(&reply) && reply.to_string().contains("outside --root"),
                "{tool}: {reply}"
            );
        }
        let (status, reply) = send(&app, request("POST", route, Some(&token), Some(body))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route}: {reply}");
        assert!(reply.to_string().contains("outside --root"), "{reply}");
    }
    for op in [
        json!({"op":"insert_paragraph","text":"hello","typo":1}),
        json!({"op":"set_paragraph","target":"/body/p[1]","runs":[{"text":"x","typo":1}]}),
        json!({"op":"delete_block","target":"/body/p[1]","path":"file.docx"}),
        json!({"op":"table","action":"insert_table","rows":1,"cols":1,"typo":1}),
    ] {
        let reply = mcp_call(
            &handler,
            false,
            "edit/batch",
            json!({"path":"in.docx","ops":[op]}),
        )
        .await;
        assert!(
            tool_failed(&reply)
                && reply["result"]["structuredContent"]["error"]["op_index"] == 0
                && reply.to_string().contains("unknown key"),
            "{reply}"
        );
    }
    assert_eq!(fs::read(file).unwrap(), before);
    assert!(!root.join("out.docx").exists());
}
