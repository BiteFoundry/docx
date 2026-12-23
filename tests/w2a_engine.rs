//! Wave 2A slice 2A-1: mail-merge publication order, Markdown pictures and syntax, content
//! control deletion, style run patches, image deletion, PDF page ranges, signed fills and the MCP
//! tool catalogue.

use std::{fs, path::Path};

use bitefoundry_docx::{
    BodyBlock, CleanMarkdownOptions, GetContent, InlineSegment, MdBlock, MdInline,
};
use bitefoundry_mcp::{handle_json_line, McpHandler};
use docx_cli::{
    mcp::{self, DocxMcp},
    md_import::parse_markdown,
    merge_cli::{self, MergeParams, Record},
    ops::{self, PathScope},
};
use serde_json::{json, Value};

// Minimal valid 1x1 RGB PNG.
const PNG_1X1: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

async fn mcp_call(handler: &DocxMcp, name: &str, args: Value) -> Value {
    let line = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": name, "arguments": args }
    })
    .to_string();
    let reply = handle_json_line(&line, &mcp::config(false), handler)
        .await
        .unwrap();
    serde_json::from_str(&reply).unwrap()
}

fn tool_failed(reply: &Value) -> bool {
    reply["error"].is_object() || reply["result"]["isError"] == true
}

async fn mcp_ok(handler: &DocxMcp, name: &str, args: Value) -> Value {
    let reply = mcp_call(handler, name, args).await;
    assert!(!tool_failed(&reply), "{name}: {reply}");
    reply["result"].clone()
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

/// Pictures among the body's paragraphs.
fn pictures(path: &Path) -> usize {
    let GetContent::Body { blocks } = ops::get(path, None).unwrap() else {
        panic!("not a body");
    };
    let in_paragraph = |b: &BodyBlock| match b {
        BodyBlock::Paragraph(p) => p
            .segments
            .iter()
            .filter(|s| matches!(s, InlineSegment::Image { .. }))
            .count(),
        _ => 0,
    };
    blocks.iter().map(in_paragraph).sum()
}

fn markdown(path: &Path) -> String {
    ops::open(path)
        .unwrap()
        .to_clean_markdown(&CleanMarkdownOptions::default())
}

fn records(names: &[&str]) -> Vec<Record> {
    let record = |name: &&str| [("name".to_string(), name.to_string())].into();
    names.iter().map(record).collect()
}

#[test]
fn merge_publishes_each_document_before_its_pdf_and_stops_at_a_failed_pdf() {
    let dir = tempfile::tempdir().unwrap();
    let letter = dir.path().join("letter.docx");
    ops::import_md_str("Dear {{name}}\n", &letter).unwrap();
    let people = records(&["Ann", "Bob", "Cy"]);

    // a directory where the second PDF goes makes that PDF fail
    let out = dir.path().join("out");
    fs::create_dir_all(out.join("0002.pdf")).unwrap();
    let params = MergeParams {
        pdf: true,
        ..Default::default()
    };
    let err = merge_cli::run_merge(&letter, None, &people, &out, &params).unwrap_err();
    assert!(format!("{err:#}").contains("record 2"), "{err:#}");
    // record 2's document went out before its PDF; record 3 and every staged copy did not
    assert_eq!(
        names(&out),
        ["0001.docx", "0001.pdf", "0002.docx", "0002.pdf"]
    );
    assert!(out.join("0002.pdf").is_dir());

    let only = dir.path().join("only");
    let params = MergeParams {
        pdf_only: true,
        ..Default::default()
    };
    merge_cli::run_merge(&letter, None, &people, &only, &params).unwrap();
    assert_eq!(names(&only), ["0001.pdf", "0002.pdf", "0003.pdf"]);

    // a template is made a document once, and the records merge into .docx files
    let template = dir.path().join("letter.dotx");
    fs::copy(&letter, &template).unwrap();
    let made = dir.path().join("made");
    let result =
        merge_cli::run_merge(&template, None, &people[..1], &made, &Default::default()).unwrap();
    assert_eq!(result.total_placeholders, 1);
    assert_eq!(names(&made), ["0001.docx"]);
    assert!(markdown(&made.join("0001.docx")).contains("Dear Ann"));
}

#[test]
fn merge_refuses_a_pdf_that_would_replace_the_data_file() {
    let dir = tempfile::tempdir().unwrap();
    let letter = dir.path().join("letter.docx");
    ops::import_md_str("Dear {{name}}\n", &letter).unwrap();
    let out = dir.path().join("out");
    fs::create_dir_all(&out).unwrap();
    let data = out.join("0001.pdf");
    fs::write(&data, "[]").unwrap();
    let params = MergeParams {
        pdf: true,
        ..Default::default()
    };
    let people = records(&["Ann"]);
    let err = merge_cli::run_merge(&letter, Some(&data), &people, &out, &params).unwrap_err();
    assert!(format!("{err:#}").contains("data file"), "{err:#}");
    assert_eq!(names(&out), ["0001.pdf"]);
}

#[test]
fn markdown_file_import_embeds_pictures_inside_its_folder_only() {
    let dir = tempfile::tempdir().unwrap();
    let notes = dir.path().join("notes");
    fs::create_dir(&notes).unwrap();
    fs::write(notes.join("pic.png"), PNG_1X1).unwrap();
    fs::write(dir.path().join("secret.png"), PNG_1X1).unwrap();
    let absolute = dir.path().join("secret.png");
    let md = format!(
        "![inside](pic.png)\n\n![up](../secret.png)\n\n![abs](<{}>)\n\n![web](https://example.com/a.png)\n",
        absolute.display()
    );
    fs::write(notes.join("notes.md"), &md).unwrap();

    let out = dir.path().join("notes.docx");
    ops::import_md(&notes.join("notes.md"), &out).unwrap();
    assert_eq!(pictures(&out), 1);
    let text = markdown(&out);
    for alt in ["up", "abs", "web"] {
        assert!(text.contains(alt), "{alt}: {text}");
    }

    // the same text given inline reads no file at all
    let inline = dir.path().join("inline.docx");
    ops::import_md_str(&md, &inline).unwrap();
    assert_eq!(pictures(&inline), 0);
}

#[test]
fn markdown_reads_task_lists_math_superscript_and_subscript() {
    let doc = parse_markdown(
        "- [x] done\n- [ ] open\n  - plain\n\nlow ~2~ high ^2^ and $a+b$\n\n$$c$$\n",
    );
    let MdBlock::List { items, .. } = &doc.blocks[0] else {
        panic!("{:?}", doc.blocks);
    };
    assert_eq!(items[0].checked, Some(true));
    assert_eq!(items[1].checked, Some(false));
    let MdBlock::List { items: inner, .. } = &items[1].blocks[1] else {
        panic!("{:?}", items[1].blocks);
    };
    assert_eq!(inner[0].checked, None);
    let MdBlock::Paragraph(inlines) = &doc.blocks[1] else {
        panic!("{:?}", doc.blocks);
    };
    let sub = MdInline::Subscript(vec![MdInline::Text("2".into())]);
    assert!(inlines.contains(&sub), "{inlines:?}");
    let sup = MdInline::Superscript(vec![MdInline::Text("2".into())]);
    assert!(inlines.contains(&sup), "{inlines:?}");
    let math = MdInline::Math {
        latex: "a+b".into(),
        display: false,
    };
    assert!(inlines.contains(&math), "{inlines:?}");
    let MdBlock::Paragraph(display) = &doc.blocks[2] else {
        panic!("{:?}", doc.blocks);
    };
    let math = MdInline::Math {
        latex: "c".into(),
        display: true,
    };
    assert_eq!(display, &vec![math]);
}

#[tokio::test]
async fn sdt_set_deletes_a_control_keeping_or_dropping_its_content() {
    let dir = tempfile::tempdir().unwrap();
    let doc = dir.path().join("form.docx");
    ops::import_md_str("Intro\n", &doc).unwrap();
    for tag in ["keep", "drop"] {
        let params = ops::SdtInsertParams {
            kind: "plain_text".into(),
            tag: Some(tag.into()),
            text: Some(format!("{tag} me")),
            ..Default::default()
        };
        ops::sdt_insert(&doc, None, params).unwrap();
    }
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let with_value =
        json!({ "path": "form.docx", "selector": "tag:keep", "action": "delete", "text": "x" });
    assert!(tool_failed(
        &mcp_call(&handler, "docx_sdt_set", with_value).await
    ));

    let keep = json!({ "path": "form.docx", "selector": "tag:keep", "action": "delete" });
    mcp_ok(&handler, "docx_sdt_set", keep).await;
    let drop = json!({ "path": "form.docx", "selector": "tag:drop", "action": "delete", "keep_content": false });
    mcp_ok(&handler, "docx_sdt_set", drop).await;
    assert!(ops::sdts(&doc).unwrap().sdts.is_empty());
    let text = markdown(&doc);
    assert!(
        text.contains("keep me") && !text.contains("drop me"),
        "{text}"
    );
}

#[test]
fn style_run_patch_changes_only_the_properties_it_names() {
    let dir = tempfile::tempdir().unwrap();
    let doc = dir.path().join("styles.docx");
    ops::import_md_str("Body\n", &doc).unwrap();
    let upsert = |params: Value| ops::style_upsert(&doc, None, serde_json::from_value(params)?);
    upsert(json!({ "style_id": "Note", "name": "Note", "run_patch": { "font": "Arial" } }))
        .unwrap();
    upsert(json!({ "style_id": "Note", "run_patch": { "bold": true } })).unwrap();
    let own = ops::open(&doc)
        .unwrap()
        .style_own_run_props("Note", false)
        .unwrap();
    assert_eq!(own.font.as_deref(), Some("Arial"));
    assert_eq!(own.bold, Some(true));

    let both = json!({ "style_id": "Note", "run_props": { "bold": false }, "run_patch": { "italic": true } });
    let err = upsert(both).unwrap_err();
    assert!(format!("{err:#}").contains("not both"), "{err:#}");
}

#[tokio::test]
async fn image_delete_pdf_pages_and_signed_fill_over_mcp() {
    let dir = tempfile::tempdir().unwrap();
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());

    let doc = dir.path().join("pic.docx");
    ops::import_md_str("Para\n", &doc).unwrap();
    let png = dir.path().join("pic.png");
    fs::write(&png, PNG_1X1).unwrap();
    ops::insert_image(&doc, &png, None, Default::default()).unwrap();
    assert_eq!(pictures(&doc), 1);
    let delete = json!({ "path": "pic.docx", "action": "delete", "target": "/body/p[1]" });
    mcp_ok(&handler, "docx_image_insert", delete).await;
    assert_eq!(pictures(&doc), 0);

    let long = dir.path().join("long.docx");
    let lines: String = (1..=120).map(|n| format!("Line {n}\n\n")).collect();
    ops::import_md_str(&lines, &long).unwrap();
    let all = ops::export_pdf_as(&long, &dir.path().join("all.pdf"), Default::default(), None);
    assert!(all.unwrap().pages > 1);
    let first = json!({ "path": "long.docx", "output_path": "first.pdf", "pages": "1" });
    let first = mcp_ok(&handler, "docx_export_pdf", first).await;
    assert_eq!(first["structuredContent"]["pages"], 1, "{first}");

    fs::copy(
        "tests/fixtures/signed_doc.docx",
        dir.path().join("signed.docx"),
    )
    .unwrap();
    let fill = |strip: bool| json!({ "path": "signed.docx", "output_path": "filled.docx", "vars": {}, "strip_signatures": strip });
    assert!(tool_failed(
        &mcp_call(&handler, "docx_fill", fill(false)).await
    ));
    mcp_ok(&handler, "docx_fill", fill(true)).await;
    let filled = ops::open(&dir.path().join("filled.docx")).unwrap();
    assert!(!filled.outline().digitally_signed);
}

#[tokio::test]
async fn mcp_catalogue_marks_destructive_tools_and_keeps_steps_lean() {
    let handler = DocxMcp::new(PathScope::default());
    let tools = handler.tools();
    assert_eq!(tools.len(), 58);
    let tool = |name: &str| tools.iter().find(|t| t.name == name).unwrap();
    for name in [
        "docx_delete_block",
        "docx_chart_delete",
        "docx_sanitize",
        "docx_revisions_review",
        "docx_batch",
        "docx_table_edit",
        "docx_notes_edit",
        "docx_comments_edit",
        "docx_bookmark_edit",
        "docx_protection_set",
        "docx_header_footer",
        "docx_image_insert",
        "docx_sdt_set",
    ] {
        let t = tool(name);
        assert!(t.annotations.destructive_hint, "{name}");
        assert_eq!(t.annotations.idempotent_hint, Some(false), "{name}");
        assert!(!t.requires_confirm, "{name}");
    }
    assert!(!tool("docx_set_paragraph").annotations.destructive_hint);
    for t in tools {
        let schema = t.input_schema.to_string();
        assert!(!schema.contains(r#""required":[]"#), "{}", t.name);
    }

    let steps = |name: &str, key: &str| tool(name).input_schema["properties"][key]["items"].clone();
    let ops_of = |items: &Value| -> Vec<String> {
        let names = items["properties"]["op"]["enum"].as_array().unwrap();
        names
            .iter()
            .map(|n| n.as_str().unwrap().to_string())
            .collect()
    };
    let (body, story) = (
        steps("docx_batch", "ops"),
        steps("docx_header_footer", "edits"),
    );
    assert!(ops_of(&body).contains(&"update_chart".to_string()));
    for chart in ["update_chart", "delete_chart"] {
        assert!(!ops_of(&story).contains(&chart.to_string()), "{chart}");
    }
    assert_eq!(steps("docx_notes_edit", "edits"), story);
    for items in [&body, &story] {
        let text = items["properties"]["runs"].to_string();
        assert!(!text.contains(r#""description":"#), "{text}");
        assert!(!text.contains(r#""default":"#), "{text}");
    }

    // All 15 tools lifted out of TDQS B/C keep 100% top-level parameter descriptions.
    for name in [
        "docx_properties_set",
        "docx_style_upsert",
        "docx_notes_list",
        "docx_page_setup_get",
        "docx_page_setup",
        "docx_fields_update",
        "docx_bookmarks_list",
        "docx_sdt_list",
        "docx_bookmark_edit",
        "docx_charts_list",
        "docx_fields_list",
        "docx_watermark_get",
        "docx_textbox_set",
        "docx_equations_list",
        "docx_textboxes_list",
    ] {
        let t = tool(name);
        assert!(
            t.description.contains("docx_"),
            "{name} should name a sibling tool for routing guidance"
        );
        let props = t.input_schema["properties"].as_object().unwrap();
        for (prop, schema) in props {
            assert!(
                schema
                    .get("description")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty()),
                "{name}.{prop} missing description"
            );
        }
    }

    let catalog = json!({"tools": bitefoundry_mcp::tool_catalog(tools, false)}).to_string();
    println!("catalog: {} bytes", catalog.len());
    assert!(catalog.len() <= 92_000, "{} bytes", catalog.len());
    if let Some(python) = std::env::var_os("DOCX_TEST_TIKTOKEN_PYTHON") {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let mut child = Command::new(python)
            .arg("-c")
            .arg("import sys, tiktoken; print(len(tiktoken.get_encoding('o200k_base').encode(sys.stdin.buffer.read().decode('utf8'))))")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(catalog.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        let tokens: usize = std::str::from_utf8(&out.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        println!("catalog: {tokens} o200k_base tokens");
        assert!(tokens <= 22_000, "{tokens} tokens");
    }
}

#[tokio::test]
async fn annotated_markdown_also_comes_as_structured_content() {
    let dir = tempfile::tempdir().unwrap();
    ops::import_md_str("# Title\n\nBody\n", &dir.path().join("a.docx")).unwrap();
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let args = json!({ "path": "a.docx", "format": "annotated_md" });
    let result = mcp_ok(&handler, "docx_get", args).await;
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("Title"), "{text}");
    assert_eq!(result["structuredContent"]["markdown"], text);
}
