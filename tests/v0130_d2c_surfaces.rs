//! Cross-interface round trips for the v0.10 and v0.11 engine operations.
use axum::{body::Body, http::Request};
use bitefoundry_docx::{DocxDocument, EditOptions};
use bitefoundry_mcp::McpHandler;
use docx_cli::{
    mcp::DocxMcp,
    ops::{self, PathScope},
    serve,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};
use tower::ServiceExt;

#[path = "support/mcp.rs"]
mod mcp_support;
use mcp_support::mcp_request;

const FILE: &str = "list.docx";
const P: &str = "/body/p[1]";

fn blank() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    ops::create_new(&dir.path().join(FILE)).unwrap();
    dir
}

fn cli(root: &Path, args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_docx"))
        .current_dir(root)
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

struct Api {
    mcp: DocxMcp,
    router: axum::Router,
}

impl Api {
    fn new(root: &Path) -> Self {
        let scope = PathScope::new(Some(root)).unwrap();
        Self {
            mcp: DocxMcp::new(scope.clone()),
            router: serve::build_router(scope, false),
        }
    }
    async fn call(&self, name: &str, mut args: Value) -> Value {
        args["path"] = json!(FILE);
        self.mcp(name, args.clone())
            .await
            .unwrap_or_else(|e| panic!("{name} {args}: {e}"))
    }
    /// The structured result of one tool call, or the text of its error.
    async fn mcp(&self, name: &str, args: Value) -> Result<Value, String> {
        let request = mcp_request(name, args);
        let tool = request["name"].as_str().unwrap();
        match self.mcp.call_tool(tool, request["arguments"].clone()).await {
            Ok(output) if !output.is_error => Ok(output.structured_content.unwrap()),
            Ok(output) => Err(output.text),
            Err(e) => Err(format!("{e:?}")),
        }
    }
    async fn http(&self, route: &str, body: Option<Value>) -> Value {
        let req = if let Some(mut body) = body {
            body["path"] = json!(FILE);
            Request::post(format!("/api/{route}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap()
        } else {
            let sep = if route.contains('?') { '&' } else { '?' };
            Request::get(format!("/api/{route}{sep}path={FILE}"))
                .body(Body::empty())
                .unwrap()
        };
        let response = self.router.clone().oneshot(req).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert!(
            status.is_success(),
            "{route} {status}: {}",
            String::from_utf8_lossy(&bytes)
        );
        serde_json::from_slice(&bytes).unwrap()
    }
}

#[test]
fn bare_files_and_list_subcommands_preserve_their_json_shapes() {
    let dir = blank();
    let root = dir.path();
    fs::copy(root.join(FILE), root.join("update")).unwrap();
    for group in ["styles", "fields", "charts"] {
        let legacy = cli(root, &[group, FILE]);
        assert_eq!(legacy, cli(root, &[group, "list", FILE]));
        assert_eq!(legacy, cli(root, &[group, "./update"]));
        match group {
            "styles" => assert!(legacy.is_array()),
            "fields" => assert!(legacy["fields"].is_array()),
            _ => assert!(legacy["charts"].is_array()),
        }
    }
}

#[tokio::test]
async fn styles_defaults_and_partial_metadata_survive_reopening() {
    let dir = blank();
    let root = dir.path();
    let api = Api::new(root);
    cli(
        root,
        &[
            "styles",
            "upsert",
            FILE,
            "--style-id",
            "AccentA",
            "--is-character",
            "--run-props",
            r#"{"bold":true}"#,
        ],
    );
    api.call(
        "edit/style_upsert",
        json!({"style_id":"Hanging","para_props":{"align":"right"}}),
    )
    .await;
    api.http(
        "styles/upsert",
        Some(json!({"style_id":"AccentB","is_character":true,"name":"Accent B"})),
    )
    .await;
    cli(root, &["styles", "defaults", FILE, "--font", "TestFont"]);
    api.call("edit/doc_defaults", json!({"font_size_half_pt":26}))
        .await;
    api.http("styles/defaults", Some(json!({"color":"ABCDEF"})))
        .await;
    let detail = cli(root, &["styles", "list", FILE, "--detail"]);
    assert_eq!(
        detail,
        api.call("inspect/list_styles", json!({"detail":true}))
            .await
    );
    assert_eq!(detail, api.http("styles?detail=true", None).await);
    assert_eq!(detail["styles"], cli(root, &["styles", FILE]));
    assert!(detail["char_styles"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == "AccentA"));
    assert!(detail["styles"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == "Hanging"));
    assert_eq!(detail["doc_defaults"]["font"], "TestFont");
    assert_eq!(detail["doc_defaults"]["font_size_half_pt"], 26);
    assert_eq!(detail["doc_defaults"]["color"], "ABCDEF");
    let date = "2026-12-01T00:00:00Z";
    cli(
        root,
        &[
            "properties",
            "set",
            FILE,
            "--title",
            "First",
            "--creator",
            "Kim",
            "--subject",
            "Draft",
            "--keywords",
            "Memo",
            "--created",
            date,
            "--modified",
            date,
        ],
    );
    api.call("edit/properties_set", json!({"title":"Second"}))
        .await;
    api.http("properties", Some(json!({"clear_subject":true})))
        .await;
    let info = cli(root, &["info", FILE]);
    assert_eq!(info, cli(root, &["properties", "get", FILE]));
    assert_eq!(info, api.http("properties", None).await);
    let props = &info["core_properties"];
    assert_eq!(props["title"], "Second");
    assert!(props["subject"].is_null());
    assert_eq!(props["creator"], "Kim");
    assert_eq!(props["keywords"], "Memo");
    assert_eq!(props["created"], date);
    assert_eq!(props["modified"], date);
    assert_eq!(
        api.call("inspect/outline", json!({"include_properties":true}))
            .await["core_properties"],
        *props
    );
    cli(root, &["properties", "set", FILE, "--clear-title"]);
    assert!(cli(root, &["info", FILE])["core_properties"]["title"].is_null());
}

#[tokio::test]
async fn protection_and_saved_tracking_require_explicit_changes() {
    let dir = blank();
    let root = dir.path();
    let api = Api::new(root);
    cli(root, &["track-revisions", "set", FILE, "--enabled", "true"]);
    assert_eq!(cli(root, &["info", FILE])["track_revisions"], true);
    api.call("edit/track_revisions_set", json!({"enabled":false}))
        .await;
    assert_eq!(api.http("properties", None).await["track_revisions"], false);
    api.http("track-revisions", Some(json!({"enabled":true})))
        .await;
    cli(root, &["protection", "set", FILE, "--kind", "read_only"]);
    let original = fs::read(root.join(FILE)).unwrap();
    for args in [
        json!({"path":FILE,"clear":true}),
        json!({"path":FILE,"kind":"comments"}),
    ] {
        let error = api.mcp("edit/protection_set", args).await.unwrap_err();
        assert!(error.contains("requires force_unprotect"), "{error}");
    }
    assert_eq!(original, fs::read(root.join(FILE)).unwrap());
    api.call(
        "edit/protection_set",
        json!({"kind":"comments","force_unprotect":true}),
    )
    .await;
    assert_eq!(cli(root, &["info", FILE])["protection"]["kind"], "comments");
    api.http(
        "protection",
        Some(json!({"kind":"none","force_unprotect":true})),
    )
    .await;
    assert!(cli(root, &["info", FILE])["protection"].is_null());
}

#[tokio::test]
async fn bookmarks_and_field_refresh_work_on_drafts_and_files() {
    let dir = blank();
    let root = dir.path();
    let api = Api::new(root);
    cli(root, &["set", FILE, P, "--text", "Alpha"]);
    cli(
        root,
        &[
            "bookmarks",
            "add",
            FILE,
            "--name",
            "Word",
            "--start-path",
            P,
            "--start-char",
            "0",
            "--end-char",
            "5",
        ],
    );
    let marks = cli(root, &["bookmarks", "list", FILE]);
    assert_eq!(
        marks,
        api.call("inspect/list_bookmarks", json!({})).await["bookmarks"]
    );
    assert_eq!(marks, api.http("bookmarks", None).await);
    api.call(
        "edit/bookmark",
        json!({"action":"add","name":"Other","start_path":P}),
    )
    .await;
    api.http(
        "bookmarks/edit",
        Some(json!({"action":"delete","name":"Other"})),
    )
    .await;
    cli(root, &["insert", FILE, "--after", P, "--text", "Result "]);
    let second = "/body/p[2]";
    cli(
        root,
        &[
            "fields",
            "insert",
            FILE,
            "--target",
            second,
            "--instruction",
            "REF Word",
            "--cached-result",
            "stale",
        ],
    );
    let doc = ops::open(&root.join(FILE)).unwrap();
    let (bytes, count) = ops::update_fields_draft_bytes(&doc, &EditOptions::default()).unwrap();
    assert_eq!(count, 1);
    let draft = DocxDocument::from_bytes(bytes, Default::default()).unwrap();
    assert_eq!(draft.fields()[0].cached_result, "Alpha");
    assert_eq!(doc.fields()[0].cached_result, "stale");
    assert_eq!(cli(root, &["fields", "update", FILE])["updated"], 1);
    let field = json!({"target":second,"instruction":"REF Word","cached_result":"stale"});
    api.call("edit/insert_field", field.clone()).await;
    api.http("fields/update", Some(json!({}))).await;
    api.http("fields/insert", Some(field)).await;
    api.call("edit/fields_update", json!({})).await;
    let fields = cli(root, &["fields", FILE]);
    let fields = fields["fields"].as_array().unwrap();
    assert_eq!(fields.len(), 3);
    assert!(fields.iter().all(|f| f["cached_result"] == "Alpha"));
    cli(root, &["bookmarks", "delete", FILE, "--name", "Word"]);
    assert_eq!(cli(root, &["bookmarks", "list", FILE]), json!([]));
}

#[tokio::test]
async fn page_decorations_sections_and_rich_story_edits() {
    let dir = blank();
    let root = dir.path();
    let api = Api::new(root);
    cli(root, &["set", FILE, P, "--text", "Body"]);
    cli(root, &["insert", FILE, "--after", P, "--text", "Next"]);
    cli(
        root,
        &[
            "page-setup",
            FILE,
            "--after",
            P,
            "--break-type",
            "continuous",
        ],
    );
    assert_eq!(
        cli(root, &["page-setup", "get", FILE])["sections"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    api.http(
        "page-setup",
        Some(json!({"section_index":0,"delete_section_break":true})),
    )
    .await;
    api.call("edit/page_setup",json!({"page_background":"112233","vertical_align":"center","line_numbering":{"count_by":2,"start":1,"restart":"new_page"},"page_borders":{"top":{"style":"single","color":"112233"}}})).await;
    let page = cli(root, &["page-setup", "get", FILE]);
    assert_eq!(page, api.call("inspect/get_page_setup", json!({})).await);
    assert_eq!(page, api.http("page-setup", None).await);
    assert_eq!(page["sections"].as_array().unwrap().len(), 1);
    let section = &page["sections"][0];
    assert_eq!(page["page_background"], "112233");
    assert_eq!(section["vertical_align"], "center");
    assert_eq!(section["line_numbering"]["count_by"], 2);
    assert_eq!(section["page_borders"]["top"]["color"], "112233");
    cli(root, &["header", FILE, "--text", "Header"]);
    cli(root, &["notes", FILE, "add", P, "Note"]);
    let id = cli(root, &["notes", FILE, "list"])[0]["id"]
        .as_i64()
        .unwrap();
    let edits = |prefix: &str, value: &str| json!([{"op":"set_paragraph","target":format!("/{prefix}/p[1]"),"runs":[{"text":value,"bold":true}]}]);
    cli(
        root,
        &["header", FILE, "--edits", &edits("hdr", "CLI").to_string()],
    );
    cli(
        root,
        &[
            "notes",
            FILE,
            "edit",
            &id.to_string(),
            "--edits",
            &edits("footnote", "CLI").to_string(),
        ],
    );
    api.call(
        "edit/header_footer",
        json!({"kind":"header","edits":edits("hdr","MCP")}),
    )
    .await;
    api.call(
        "edit/notes_edit",
        json!({"id":id,"action":"edit","edits":edits("footnote","MCP")}),
    )
    .await;
    api.http(
        "header-footer",
        Some(json!({"kind":"header","edits":edits("hdr","Final header")})),
    )
    .await;
    api.http(
        "notes/edit",
        Some(json!({"id":id,"action":"edit","edits":edits("footnote","Final note")})),
    )
    .await;
    let page = api.http("page-setup", None).await;
    assert!(
        page["sections"][0]["header_refs"]
            .to_string()
            .contains("Final header"),
        "{page}"
    );
    assert!(api.http("notes", None).await[0]["text"]
        .as_str()
        .unwrap()
        .contains("Final note"));
}

#[tokio::test]
async fn physical_table_formats_and_run_and_list_options() {
    let dir = blank();
    let root = dir.path();
    let api = Api::new(root);
    cli(
        root,
        &[
            "set",
            FILE,
            P,
            "--text",
            "Test",
            "--double-strike",
            "false",
            "--letter-spacing-twips",
            "0",
            "--highlight",
            "none",
            "--east-asia-font",
            "Test",
            "--underline-style",
            "wave",
        ],
    );
    for kind in [
        "bullet",
        "decimal",
        "ganada",
        "lower_letter",
        "upper_letter",
        "lower_roman",
        "upper_roman",
        "chosung",
        "korean_counting",
        "decimal_enclosed_circle",
    ] {
        api.call("edit/insert_paragraph",json!({"after":P,"list":kind,"list_start":0,"runs":[{"text":"test","double_strike":true,"letter_spacing_twips":15}]})).await;
    }
    cli(
        root,
        &["table", FILE, "insert", "--rows", "2", "--cols", "2"],
    );
    let table = "/body/tbl[1]";
    cli(
        root,
        &[
            "table",
            FILE,
            table,
            "set-props",
            "--align",
            "left",
            "--indent-dxa",
            "120",
            "--shading",
            "FFFF00",
            "--cell-margins",
            r#"{"left":0}"#,
            "--width-pct",
            "80",
        ],
    );
    api.call("edit/table",json!({"action":"row_props","target":table,"row":1,"height":{"rule":"exact","val_twips":500}})).await;
    api.http("table",Some(json!({"action":"style_cell","cell_path":"/body/tbl[1]/tr[1]/tc[1]","margins":{"top":0},"text_direction":"tb_rl","no_wrap":true}))).await;
    let doc = ops::open(&root.join(FILE)).unwrap();
    let formats = ops::load_body_table_formats(&doc).unwrap();
    assert_eq!(formats.len(), 1);
    assert_eq!(formats[table].indent_dxa, Some(120));
    assert_eq!(formats[table].cell_margins.unwrap().left, Some(0));
    let fmt = serde_json::to_value(formats).unwrap();
    assert_eq!(fmt[table]["rows"][0]["height"]["rule"], "exact");
    let cell = &fmt[table]["rows"][0]["cells"][0];
    assert_eq!(cell["margins"]["top"], 0);
    assert_eq!(cell["no_wrap"], true);
    assert_eq!(cell["text_direction"], "tb_rl");
    assert_eq!(
        cli(root, &["get", FILE, "--include-table-format"])["table_formats"],
        fmt
    );
    assert_eq!(
        api.call("get", json!({"include_table_format":true})).await["table_formats"],
        fmt
    );
    assert_eq!(
        api.http("get?include_table_format=true", None).await["table_formats"],
        fmt
    );
    api.call("edit/table",json!({"action":"merge","target":table,"start_row":1,"end_row":1,"start_col":1,"end_col":2})).await;
    api.call(
        "edit/table",
        json!({"action":"add_col","target":table,"at":2}),
    )
    .await;
    api.call(
        "edit/table",
        json!({"action":"delete_col","target":table,"at":2}),
    )
    .await;
}

#[tokio::test]
async fn gif_replacement_textboxes_comments_and_equation_deletion() {
    let dir = blank();
    let root = dir.path();
    let api = Api::new(root);
    image::RgbImage::from_pixel(8, 6, image::Rgb([200, 0, 0]))
        .save(root.join("pic.gif"))
        .unwrap();
    cli(root, &["set", FILE, P, "--text", "AB"]);
    cli(
        root,
        &["image", FILE, "inline", P, "pic.gif", "--at-char", "1"],
    );
    api.call(
        "edit/image",
        json!({"action":"replace","target":P,"image_path":"pic.gif"}),
    )
    .await;
    api.http(
        "batch",
        Some(json!({"ops":[{"op":"replace_image","target":P,"image_path":"pic.gif"}]})),
    )
    .await;
    api.call(
        "edit/comments_edit",
        json!({"action":"add","target":P,"text":"draft"}),
    )
    .await;
    let id = api.http("comments", None).await[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    cli(root, &["comments", FILE, "edit", &id, "--text", "approved"]);
    assert_eq!(api.http("comments", None).await[0]["text"], "approved");
    cli(root, &["equation", FILE, "insert", P, "--latex", "x"]);
    let eq = cli(root, &["equation", FILE, "list"])["equations"][0]["target"].clone();
    api.call("edit/equation_edit", json!({"action":"delete","target":eq}))
        .await;
    assert_eq!(api.http("equations", None).await["equations"], json!([]));
    for wrap in ["tight", "through", "behind_text"] {
        cli(
            root,
            &[
                "textbox",
                FILE,
                "insert",
                P,
                "--width-mm",
                "35",
                "--height-mm",
                "12",
                "--text",
                "Draft",
                "--wrap",
                wrap,
            ],
        );
        let target = api.http("textboxes", None).await["textboxes"][0]["target"].clone();
        api.http("textbox", Some(json!({"action":"delete","target":target})))
            .await;
        assert_eq!(api.http("textboxes", None).await["textboxes"], json!([]));
    }
}

#[tokio::test]
async fn original_markup_on_pdf_png_and_merge() {
    let dir = blank();
    let root = dir.path();
    let api = Api::new(root);
    cli(root, &["set", FILE, P, "--text", "before"]);
    cli(
        root,
        &["set", FILE, P, "--text", "after", "--track-changes"],
    );
    cli(
        root,
        &["render", FILE, "--out-dir", "cli", "--markup", "original"],
    );
    api.call("export/png", json!({"out_dir":"mcp","markup":"original"}))
        .await;
    api.http(
        "render/png",
        Some(json!({"out_dir":"http","markup":"original"})),
    )
    .await;
    let png = |dir: &str| fs::read(root.join(dir).join("page-001.png")).unwrap();
    assert_eq!(png("cli"), png("mcp"));
    assert_eq!(png("cli"), png("http"));
    cli(
        root,
        &["export", FILE, "-o", "cli.pdf", "--markup", "original"],
    );
    api.call(
        "export/pdf",
        json!({"output_path":"mcp.pdf","markup":"original"}),
    )
    .await;
    api.http(
        "export/pdf",
        Some(json!({"output_path":"http.pdf","markup":"original"})),
    )
    .await;
    fs::write(root.join("records.json"), r#"[{"name":"Kim"}]"#).unwrap();
    cli(
        root,
        &[
            "merge",
            FILE,
            "--data",
            "records.json",
            "--out-dir",
            "merge-cli",
            "--pdf-only",
            "--markup",
            "original",
        ],
    );
    let records = json!([{"name":"Kim"}]);
    api.call(
        "edit/merge",
        json!({"records":records,"out_dir":"merge-mcp","pdf_only":true,"markup":"original"}),
    )
    .await;
    api.http(
        "merge",
        Some(json!({"records":records,"out_dir":"merge-http","pdf_only":true,"markup":"original"})),
    )
    .await;
    for name in ["cli", "mcp", "http"] {
        for path in [format!("{name}.pdf"), format!("merge-{name}/0001.pdf")] {
            assert!(fs::read(root.join(path)).unwrap().starts_with(b"%PDF"));
        }
    }
}

#[tokio::test]
async fn missing_charts_never_write_a_copy_or_change_the_source() {
    let dir = blank();
    let root = dir.path();
    let api = Api::new(root);
    let before = fs::read(root.join(FILE)).unwrap();
    let target = "/body/p[1]/chart[1]";
    for action in ["update", "delete"] {
        let mut body = json!({"path":FILE,"output_path":"copy.docx","target":target});
        let mut args = vec![
            "charts",
            action,
            FILE,
            "--target",
            target,
            "-o",
            "copy.docx",
            "--json",
        ];
        if action == "update" {
            body["title"] = json!("Changed");
            args.extend(["--title", "Changed"]);
        }
        let out = Command::new(env!("CARGO_BIN_EXE_docx"))
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(serde_json::from_slice::<Value>(&out.stdout).unwrap()["error"].is_object());
        let err = api
            .mcp(&format!("edit/{action}_chart"), body.clone())
            .await
            .unwrap_err();
        assert!(format!("{err:?}").contains("chart"), "{err:?}");
        let req = Request::post(format!("/api/charts/{action}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let status = api.router.clone().oneshot(req).await.unwrap().status();
        assert!(status.is_client_error());
        assert!(!root.join("copy.docx").exists());
        assert_eq!(fs::read(root.join(FILE)).unwrap(), before);
    }
}

#[tokio::test]
async fn explicit_run_resets_count_as_formatting_and_no_signatures_are_stripped_by_default() {
    let dir = blank();
    let root = dir.path();
    let api = Api::new(root);
    for mut edit in [
        json!({"double_strike":false}),
        json!({"letter_spacing_twips":0}),
        json!({"highlight":"none"}),
    ] {
        edit["path"] = json!(FILE);
        edit["target"] = json!(P);
        let error = api.mcp("edit/set_paragraph", edit).await.unwrap_err();
        assert!(format!("{error:?}").contains("need text"), "{error:?}");
    }
    let file = root.join(FILE);
    fs::copy("tests/fixtures/signed_doc.docx", &file).unwrap();
    let original = fs::read(&file).unwrap();
    for (tool, params) in [
        ("edit/properties_set", json!({"path":FILE,"title":"New"})),
        (
            "edit/track_revisions_set",
            json!({"path":FILE,"enabled":true}),
        ),
        (
            "edit/protection_set",
            json!({"path":FILE,"kind":"read_only","force_unprotect":true}),
        ),
        ("edit/fields_update", json!({"path":FILE})),
    ] {
        let error = api.mcp(tool, params).await.unwrap_err();
        assert!(error.contains("signed"), "{tool}: {error}");
        assert_eq!(fs::read(&file).unwrap(), original);
    }
}
