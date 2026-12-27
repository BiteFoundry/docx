//! v0.13.0 Wave 3 cross-surface E2E test:
//! Canvas interactive authoring (typography, F7 character style, TableFormat, page decorations,
//! GIF inline image, rich EditHeaderFooter, UpdateChart, bookmark + REF field + live Refresh Fields,
//! Document Properties, file-level trackRevisions) -> Save -> Reopen -> PNG & PDF export
//! (`NoMarkup` + `Original`) -> CLI, MCP (58 tools), and HTTP readback agreement.

use std::{fs, path::Path, process::Command};

use axum::{body::Body, http::Request};
use bitefoundry_docx::{types::*, DocxDocument, OpcConfig};
use bitefoundry_mcp::McpHandler;
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use docx_cli::{
    canvas::{
        layout::{runs_from_paragraph, MarkupView},
        CanvasApp, CanvasLaunch,
    },
    mcp::DocxMcp,
    ops::{self, PathScope},
    serve,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

#[path = "support/mcp.rs"]
mod mcp_support;
use mcp_support::mcp_request;

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const NS: &str = concat!(
    r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
    r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
    r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" "#,
    r#"xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" "#,
    r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#,
);
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const WML: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

fn zip(parts: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let (mut out, mut dir) = (Vec::new(), Vec::new());
    for (name, data) in parts {
        let offset = out.len() as u32;
        let mut entry = Vec::new();
        for field in [20u16, 0, 0, 0, 0x21] {
            entry.extend(field.to_le_bytes());
        }
        entry.extend(crc32(data).to_le_bytes());
        entry.extend((data.len() as u32).to_le_bytes());
        entry.extend((data.len() as u32).to_le_bytes());
        entry.extend((name.len() as u16).to_le_bytes());
        entry.extend(0u16.to_le_bytes());
        out.extend(b"PK\x03\x04");
        out.extend(&entry);
        out.extend(name.as_bytes());
        out.extend(data);
        dir.extend(b"PK\x01\x02");
        dir.extend(20u16.to_le_bytes());
        dir.extend(&entry);
        dir.extend([0u8; 10]);
        dir.extend(offset.to_le_bytes());
        dir.extend(name.as_bytes());
    }
    let (start, count) = (out.len() as u32, parts.len() as u16);
    out.extend(&dir);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend(count.to_le_bytes());
    out.extend(count.to_le_bytes());
    out.extend((dir.len() as u32).to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

fn seed_chart_docx() -> DocxDocument {
    let chart_xml = format!(
        r#"{HEAD}<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><c:chart><c:title><c:tx><c:rich><a:p><a:r><a:t>Initial Sales</a:t></a:r></a:p></c:rich></c:tx></c:title><c:plotArea><c:barChart><c:barDir val="col"/><c:ser><c:tx><c:strRef><c:strCache><c:ptCount val="1"/><c:pt idx="0"><c:v>North</c:v></c:pt></c:strCache></c:strRef></c:tx><c:cat><c:strRef><c:strCache><c:ptCount val="3"/><c:pt idx="0"><c:v>Q1</c:v></c:pt><c:pt idx="1"><c:v>Q2</c:v></c:pt><c:pt idx="2"><c:v>Q3</c:v></c:pt></c:strCache></c:strRef></c:cat><c:val><c:numRef><c:numCache><c:formatCode>General</c:formatCode><c:ptCount val="3"/><c:pt idx="0"><c:v>10</c:v></c:pt><c:pt idx="1"><c:v>20</c:v></c:pt><c:pt idx="2"><c:v>30</c:v></c:pt></c:numCache></c:numRef></c:val></c:ser></c:barChart></c:plotArea></c:chart></c:chartSpace>"#
    );
    let body = concat!(
        r#"<w:p><w:r><w:t>Alpha 한글 Summary</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Ref: </w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Chart: </w:t></w:r><w:r><w:drawing><wp:inline><wp:extent cx="3657600" cy="2743200"/><wp:docPr id="1" name="Chart 1"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/chart"><c:chart r:id="rId1"/></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
        r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/></w:sectPr>"#
    );
    let rels =
        |inner: &str| format!(r#"{HEAD}<Relationships xmlns="{RELS_NS}">{inner}</Relationships>"#);
    let types = format!(
        r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="{WML}.document.main+xml"/></Types>"#
    );
    let bytes = zip(&[
        ("[Content_Types].xml", types.into_bytes()),
        (
            "_rels/.rels",
            rels(&format!(
                r#"<Relationship Id="rId1" Type="{REL}/officeDocument" Target="word/document.xml"/>"#
            ))
            .into_bytes(),
        ),
        (
            "word/_rels/document.xml.rels",
            rels(&format!(
                r#"<Relationship Id="rId1" Type="{REL}/chart" Target="charts/chart1.xml"/>"#
            ))
            .into_bytes(),
        ),
        (
            "word/document.xml",
            format!("{HEAD}<w:document {NS}><w:body>{body}</w:body></w:document>").into_bytes(),
        ),
        ("word/charts/chart1.xml", chart_xml.into_bytes()),
    ]);
    let doc = DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap();
    let (seeded, _) = doc
        .apply_edits_bytes(
            &[DocEdit::SetHeaderFooter {
                section_index: None,
                kind: HeaderFooterKind::Header,
                slot: HeaderFooterSlot::Default,
                action: HeaderFooterAction::Set {
                    text_runs: vec![
                        StyledRunInput {
                            text: "Draft".into(),
                            bold: true,
                            ..Default::default()
                        },
                        StyledRunInput {
                            text: " — ISO 29500".into(),
                            ..Default::default()
                        },
                    ],
                    align: None,
                    page_numbers: None,
                },
            }],
            &EditOptions::default(),
        )
        .unwrap();
    DocxDocument::from_bytes(seeded, OpcConfig::default()).unwrap()
}

fn key(app: &mut CanvasApp, code: KeyCode) {
    app.handle_key(KeyEvent::from(code));
}

fn cmd(app: &mut CanvasApp, name: &str) {
    app.status.clear();
    key(app, KeyCode::F(9));
    app.paste(name);
    key(app, KeyCode::Enter);
    assert!(app.panel.is_none(), "{name}: {}", app.status);
}

fn submit(app: &mut CanvasApp, input: &str) {
    assert!(app.prompt.is_some(), "expected prompt: {}", app.status);
    app.paste(input);
    key(app, KeyCode::Enter);
    assert!(!app.status.contains("failed"), "{input}: {}", app.status);
}

#[path = "support/forms.rs"]
mod forms;
use docx_cli::canvas::chrome_contract::RibbonCommand as Cmd;
fn form(app: &mut CanvasApp, cmd: Cmd, fields: &[(&str, &str)]) {
    app.dispatch_command(cmd);
    forms::submit_form(app, fields);
}

fn cli_json(root: &Path, args: &[&str]) -> Value {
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

#[tokio::test]
async fn v0130_canvas_to_exports_and_all_surfaces_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let gif_path = dir.path().join("badge.gif");
    image::RgbaImage::from_pixel(8, 6, image::Rgba([0x1D, 0x4E, 0xD8, 0xFF]))
        .save(&gif_path)
        .unwrap();

    let mut app = CanvasApp::new(
        seed_chart_docx(),
        CanvasLaunch {
            path: None,
            author: "release-qa".into(),
            caps: TerminalGraphicsCaps {
                protocol: TerminalImageProtocol::Sixel,
                cell_px: (10, 20),
                cell_px_exact: true,
            },
            pending_edits: vec![],
            hangul_mode: false,
            dirty: false,
            view_state: None,
        },
        (130, 35),
    );

    // 1. Typography + F7 character style on paragraph 1.
    form(
        &mut app,
        Cmd::UpsertStyle,
        &[
            ("ID", "Accent"),
            ("Kind", "Character"),
            ("Bold", "Yes"),
            ("Name", "Accent"),
        ],
    );
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
    cmd(&mut app, "Double Strikethrough");
    cmd(&mut app, "Underline Style");
    key(&mut app, KeyCode::Enter);
    form(&mut app, Cmd::LetterSpacing, &[("Spacing", "40")]);
    app.dispatch_command(Cmd::EastAsianFont);
    app.paste("Malgun Gothic");
    app.handle_key(KeyEvent::new(
        crossterm::event::KeyCode::Enter,
        crossterm::event::KeyModifiers::CONTROL,
    ));
    key(&mut app, KeyCode::F(7));
    app.paste("Accent");
    key(&mut app, KeyCode::Enter);

    // 2. Bookmark on p[1] + REF field on p[2] + unsaved edit + Refresh Fields.
    key(&mut app, KeyCode::Home);
    app.active = 0;
    app.doc.para_mut(0).unwrap().select(0, "Alpha 한글".len());
    form(&mut app, Cmd::AddBookmark, &[("Name", "Summary")]);
    app.active = 1;
    key(&mut app, KeyCode::End);
    form(
        &mut app,
        Cmd::InsertField,
        &[("Field", "REF"), ("Cached text", "stale")],
    );
    app.active = 0;
    app.doc.para_mut(0).unwrap().set_caret(5);
    key(&mut app, KeyCode::Char('!'));
    cmd(&mut app, "Refresh Fields");

    // 3. GIF inline image on p[1].
    app.doc.para_mut(0).unwrap().set_caret(0);
    form(
        &mut app,
        Cmd::InlineImage,
        &[("Path", gif_path.to_str().unwrap())],
    );

    // 4. Table + TableFormat + RowHeight + CellMargins/NoWrap.
    app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::ALT));
    submit(&mut app, "2x2");
    form(
        &mut app,
        Cmd::TableProperties,
        &[
            ("Alignment", "Center"),
            ("Indent", "2.12"),
            ("Top", "1.41"),
            ("Right", "1.41"),
            ("Bottom", "1.41"),
            ("Left", "1.41"),
            ("Shading", "EEF2FF"),
        ],
    );
    app.dispatch_command(Cmd::FirstRow);
    form(
        &mut app,
        Cmd::RowHeight,
        &[("Height", "6.35"), ("Rule", "Exact")],
    );
    form(
        &mut app,
        Cmd::CellMargins,
        &[
            ("Top", "0"),
            ("Right", "0.35"),
            ("Bottom", "0.53"),
            ("Left", "0.71"),
            ("No wrap", "Yes"),
        ],
    );

    // 5. Page decorations (background, border, vertical align, line numbering).
    form(
        &mut app,
        Cmd::PageDecorations,
        &[
            ("Page background", "F8FAFC"),
            ("Borders", "1D4ED8"),
            ("Vertical alignment", "Center"),
            ("Line numbers", "true"),
        ],
    );

    // 6. Rich EditHeaderFooter (preserves bold + sibling run).
    app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::ALT));
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
    app.paste("Final");
    key(&mut app, KeyCode::Esc);

    // 7. UpdateChart + Document Properties + File <w:trackRevisions/>.
    let path = app.docx().charts()[0].para_path.clone();
    app.active=app.doc.blocks.iter().position(|b|matches!(b,docx_cli::canvas::layout::CanvasBlock::Paragraph(p) if p.orig_path.as_deref()==Some(&path))).unwrap();
    app.dispatch_command(Cmd::UpdateChart);
    chart(&mut app, "Q4 Actuals", &["Oct", "Nov", "Dec"]);
    form(
        &mut app,
        Cmd::Properties,
        &[("Title", "v0.13.0 Launch"), ("Author", "BiteFoundry")],
    );
    cmd(&mut app, "File Track");

    // 8. Save & Reopen from disk.
    let doc_path = dir.path().join("report.docx");
    app.save(doc_path.clone());
    assert!(!app.dirty(), "{}", app.status);

    let reopened = DocxDocument::open(&doc_path).unwrap();
    assert_eq!(reopened.page_background(), Some("F8FAFC"));
    assert_eq!(
        reopened.core_properties().title.as_deref(),
        Some("v0.13.0 Launch")
    );
    assert_eq!(
        reopened.core_properties().creator.as_deref(),
        Some("BiteFoundry")
    );
    assert!(reopened.track_revisions());
    assert_eq!(reopened.fields()[0].cached_result, "Alpha! 한글");
    assert_eq!(reopened.charts()[0].title.as_deref(), Some("Q4 Actuals"));
    assert_eq!(reopened.charts()[0].categories, ["Oct", "Nov", "Dec"]);
    let BodyBlock::Paragraph(hdr_p) = &reopened.sections()[0].header_refs[0].blocks[0] else {
        panic!("expected header paragraph");
    };
    let hdr_runs = runs_from_paragraph(hdr_p);
    assert_eq!(hdr_runs[0].text, "Final");
    assert!(hdr_runs[0].bold);
    assert_eq!(hdr_runs[1].text, " — ISO 29500");

    // 9. PNG & PDF export under both NoMarkup and Original.
    for (label, markup) in [
        ("none", MarkupView::NoMarkup),
        ("orig", MarkupView::Original),
    ] {
        let png_dir = dir.path().join(format!("png-{label}"));
        let rendered = ops::render_pages(&doc_path, &png_dir, None, markup).unwrap();
        assert!(!rendered.pages.is_empty());
        let png_bytes = fs::read(&rendered.pages[0].path).unwrap();
        assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

        let pdf_path = dir.path().join(format!("out-{label}.pdf"));
        let pdf_out = ops::export_pdf_as(&doc_path, &pdf_path, markup, None).unwrap();
        assert!(pdf_out.pages >= 1);
        assert!(fs::read(&pdf_path).unwrap().starts_with(b"%PDF-"));
    }

    // 10. CLI, MCP, and HTTP readback agreement on the saved document.
    let scope = PathScope::new(Some(dir.path())).unwrap();
    let mcp = DocxMcp::new(scope.clone());
    assert_eq!(mcp.tools().len(), 6);
    let call = |name: &str, args: Value| {
        let (mcp, request) = (mcp.clone(), mcp_request(name, args));
        async move {
            let tool = request["name"].as_str().unwrap();
            let output = mcp.call_tool(tool, request["arguments"].clone()).await;
            output.unwrap().structured_content.unwrap()
        }
    };
    let router = serve::build_router(scope, false);

    let cli_setup = cli_json(dir.path(), &["page-setup", "get", "report.docx"]);
    let mcp_setup = call("inspect/get_page_setup", json!({ "path": "report.docx" })).await;
    let http_setup = router
        .clone()
        .oneshot(
            Request::get("/api/page-setup?path=report.docx")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(http_setup.status().is_success());
    let http_setup: Value =
        serde_json::from_slice(&http_setup.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(cli_setup, mcp_setup);
    assert_eq!(cli_setup, http_setup);
    assert_eq!(cli_setup["page_background"], "F8FAFC");

    let cli_bm = cli_json(dir.path(), &["bookmarks", "list", "report.docx"]);
    let mcp_bm = call("inspect/list_bookmarks", json!({ "path": "report.docx" })).await;
    let http_bm = router
        .clone()
        .oneshot(
            Request::get("/api/bookmarks?path=report.docx")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(http_bm.status().is_success());
    let http_bm: Value =
        serde_json::from_slice(&http_bm.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(cli_bm, http_bm);
    assert_eq!(cli_bm, mcp_bm["bookmarks"]);
    assert_eq!(cli_bm[0]["name"], "Summary");
    assert_eq!(cli_bm[0]["text"], "Alpha! 한글");

    let cli_charts = cli_json(dir.path(), &["charts", "list", "report.docx"]);
    let mcp_charts = call("inspect/list_charts", json!({ "path": "report.docx" })).await;
    assert_eq!(cli_charts, mcp_charts);
    assert_eq!(cli_charts["charts"][0]["title"], "Q4 Actuals");

    let mcp_get = call(
        "get",
        json!({ "path": "report.docx", "include_table_format": true }),
    )
    .await;
    assert_eq!(
        mcp_get["table_formats"]["/body/tbl[1]"]["shading"],
        "EEF2FF"
    );
    assert_eq!(
        mcp_get["table_formats"]["/body/tbl[1]"]["rows"][0]["height"]["val_twips"],
        360
    );
}

include!("support/chart.rs");
